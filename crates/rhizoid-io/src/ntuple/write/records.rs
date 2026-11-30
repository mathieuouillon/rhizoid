//! Fields described by a type, not by a flat buffer: objects of user
//! classes, variants, and collections, optional values and maps of
//! anything.
//!
//! Each becomes the fields ROOT makes for the C++ type. A class is a
//! record with a sub-field for each member (a base class is the sub-field
//! `:_N`); a `std::vector` and a `std::optional` are collections with one
//! sub-field `_0`; a `std::map` is a collection of `std::pair` records; a
//! `std::variant` is a switch column, which says for each entry which
//! alternative it holds and where, and a sub-field `_N` for each, holding
//! only the entries that picked it.
//!
//! The entries are kept as the values they were given as. When a cluster
//! is written, each field's tree of nodes is walked once per entry, and
//! every node appends to its own columns.

use super::{COLLECTION, ColumnSpec, FieldSpec, LEAF, Source, column_kind, kind, type_name};
use crate::core::buffer::WBuffer;
use crate::core::error::{Error, ErrorKind, Result};
use crate::ntuple::format::{RECORD, VARIANT};
use crate::ntuple::untagged_object as untagged;
use crate::streamer::{
    self, DynObject, ElementKind, Scalar, StreamerInfo, Value, write_array, write_scalar,
};
use crate::user::{AlternativeSpec, ClassSpec};

/// How deep types may hold types.
const MAX_DEPTH: u32 = 32;

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message)
}

/// Where a record's sub-field finds its value in the record's object.
#[derive(Clone, Debug)]
enum Access {
    /// A member, by name.
    Member(String),
    /// The part of a base class (the object itself, if it was built flat).
    Base(String),
}

/// What a node of a field's tree is, and so what it appends.
#[derive(Clone, Debug)]
enum Kind {
    /// A number: one column.
    Leaf(Scalar),
    /// A string: its end offsets, then its characters.
    Text,
    /// Any number of items: their end offsets.
    Collection(Box<Node>),
    /// None or one item: a collection of that.
    Optional(Box<Node>),
    /// So many items, with no column of its own.
    Array(usize, Box<Node>),
    /// An object, with no column of its own.
    Record(Vec<(Access, Node)>),
    /// One of several: the switch.
    Variant(Vec<Node>),
}

/// A node of a field's tree, and its first column among the field's.
#[derive(Clone, Debug)]
struct Node {
    kind: Kind,
    column: usize,
}

/// A row field written through its tree: the tree, and which of the
/// `RNTuple`'s columns are its own.
#[derive(Clone, Debug)]
pub(super) struct Tree {
    root: Node,
    /// How many columns it has.
    columns: usize,
}

/// A column being filled for a cluster.
#[derive(Debug, Default)]
pub(super) struct Filling {
    /// The elements, little-endian.
    pub(super) bytes: Vec<u8>,
    /// For offsets: the end of the last one. For a switch: unused.
    end: u64,
    /// For a switch: how many entries picked each alternative so far.
    picked: Vec<u64>,
}

/// What a node is given to append.
#[derive(Clone, Copy)]
enum Given<'v> {
    Value(&'v Value),
    Object(&'v DynObject),
    /// Nothing: zeros, and collections of nothing.
    Absent,
}

impl<'v> Given<'v> {
    fn of(value: Option<&'v Value>) -> Self {
        match value {
            None | Some(Value::Null) => Self::Absent,
            Some(Value::Object(object)) => Self::Object(object),
            Some(value) => Self::Value(value),
        }
    }

    fn mismatch(self, expected: &str) -> Error {
        match self {
            Self::Value(value) => value.mismatch(expected),
            Self::Object(object) => Error::new(
                ErrorKind::InvalidInput,
                format!("expected {expected}, found an object of {}", object.class()),
            ),
            Self::Absent => Error::new(
                ErrorKind::InvalidInput,
                format!("expected {expected}, found nothing"),
            ),
        }
    }
}

fn column(columns: &mut [Filling], at: usize) -> Result<&mut Filling> {
    columns
        .get_mut(at)
        .ok_or_else(|| Error::malformed("a field with fewer columns than its tree"))
}

/// Appends `bytes`, big-endian elements of `width` bytes, little-endian.
fn append(into: &mut Filling, mut bytes: Vec<u8>, width: usize) {
    if width > 1 {
        for element in bytes.chunks_exact_mut(width) {
            element.reverse();
        }
    }
    into.bytes.extend_from_slice(&bytes);
}

impl Node {
    /// Appends what `given` holds to the columns of this node and of those
    /// under it.
    fn push(&self, given: Given<'_>, columns: &mut [Filling]) -> Result<()> {
        match &self.kind {
            Kind::Leaf(scalar) => {
                let mut w = WBuffer::new();
                match given {
                    Given::Value(value) => write_scalar(&mut w, *scalar, Some(value))?,
                    Given::Absent => write_scalar(&mut w, *scalar, None)?,
                    Given::Object(_) => return Err(given.mismatch("a number")),
                }
                append(column(columns, self.column)?, w.into_inner(), scalar.size());
            }
            Kind::Text => {
                let text = match given {
                    Given::Value(Value::String(s)) => s.as_str(),
                    Given::Absent => "",
                    _ => return Err(given.mismatch("a string")),
                };
                let chars = column(columns, self.column + 1)?;
                chars.bytes.extend_from_slice(text.as_bytes());
                self.offset(columns, text.len())?;
            }
            Kind::Collection(item) => {
                let n = item.push_all(given, None, columns)?;
                self.offset(columns, n)?;
            }
            Kind::Optional(item) => {
                let n = usize::from(!matches!(given, Given::Absent));
                if n == 1 {
                    item.push(given, columns)?;
                }
                self.offset(columns, n)?;
            }
            Kind::Array(len, item) => {
                item.push_all(given, Some(*len), columns)?;
            }
            Kind::Record(members) => {
                let object = match given {
                    Given::Object(object) => Some(object),
                    Given::Absent => None,
                    Given::Value(_) => return Err(given.mismatch("an object")),
                };
                for (access, node) in members {
                    let member = match (object, access) {
                        (None, _) => Given::Absent,
                        (Some(o), Access::Member(name)) => Given::of(o.get(name)),
                        // An object built flat has its bases' members itself.
                        (Some(o), Access::Base(class)) => Given::Object(o.base(class).unwrap_or(o)),
                    };
                    node.push(member, columns)?;
                }
            }
            Kind::Variant(alternatives) => {
                let Given::Object(entry) = given else {
                    return Err(given.mismatch("an entry of a variant"));
                };
                let (index, value) = untagged(entry)?;
                let slot = usize::try_from(index).map_err(|_| super::too_large())?;
                let node = alternatives.get(slot).ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidInput,
                        format!("alternative {index} of {}", alternatives.len()),
                    )
                })?;
                let switch = column(columns, self.column)?;
                if switch.picked.len() <= slot {
                    switch.picked.resize(slot + 1, 0);
                }
                // The index of the entry among those that picked the
                // alternative, then the alternative, from 1: 0 holds nothing.
                switch
                    .bytes
                    .extend_from_slice(&switch.picked[slot].to_le_bytes());
                switch.bytes.extend_from_slice(&(index + 1).to_le_bytes());
                switch.picked[slot] += 1;
                node.push(Given::of(Some(value)), columns)?;
            }
        }
        Ok(())
    }

    /// Appends an end offset `n` after the last to this node's column.
    fn offset(&self, columns: &mut [Filling], n: usize) -> Result<()> {
        let offsets = column(columns, self.column)?;
        offsets.end += n as u64;
        let end = offsets.end;
        offsets.bytes.extend_from_slice(&end.to_le_bytes());
        Ok(())
    }

    /// Appends every item of the collection `given` is to this node, the
    /// item's: how many there were. With `exactly`, there must be that many
    /// (and that many of nothing are written for nothing).
    fn push_all(
        &self,
        given: Given<'_>,
        exactly: Option<usize>,
        columns: &mut [Filling],
    ) -> Result<usize> {
        let wrong = |found: usize| {
            Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "{found} values, where {} are expected",
                    exactly.unwrap_or(0)
                ),
            )
        };
        match given {
            // Numbers in an array go in one piece.
            Given::Value(Value::Array(array)) => {
                if exactly.is_some_and(|n| n != array.len()) {
                    return Err(wrong(array.len()));
                }
                if let Kind::Leaf(scalar) = &self.kind {
                    let mut w = WBuffer::new();
                    write_array(&mut w, *scalar, Some(&Value::Array(array.clone())), None)?;
                    append(column(columns, self.column)?, w.into_inner(), scalar.size());
                } else {
                    for i in 0..array.len() {
                        self.push(Given::of(array.get(i).as_ref()), columns)?;
                    }
                }
                Ok(array.len())
            }
            Given::Value(Value::List(items)) => {
                if exactly.is_some_and(|n| n != items.len()) {
                    return Err(wrong(items.len()));
                }
                for item in items {
                    self.push(Given::of(Some(item)), columns)?;
                }
                Ok(items.len())
            }
            Given::Absent => {
                for _ in 0..exactly.unwrap_or(0) {
                    self.push(Given::Absent, columns)?;
                }
                Ok(exactly.unwrap_or(0))
            }
            _ => Err(given.mismatch("a collection")),
        }
    }
}

impl Tree {
    /// The columns of the field over `entries`, in the field's order.
    pub(super) fn fill(&self, entries: &[Value]) -> Result<Vec<Filling>> {
        let mut columns: Vec<Filling> = (0..self.columns).map(|_| Filling::default()).collect();
        for entry in entries {
            // A variant's entry is an object that is not Null; whatever is
            // Null at the top is an optional value that holds nothing.
            self.root.push(Given::of(Some(entry)), &mut columns)?;
        }
        Ok(columns)
    }
}

/// The fields and columns being made.
pub(super) struct Schema<'s> {
    pub(super) fields: &'s mut Vec<FieldSpec>,
    pub(super) columns: &'s mut Vec<ColumnSpec>,
}

/// The C++ type ROOT names a type with.
fn cpp_type(shape: &AlternativeSpec) -> String {
    let list =
        |shapes: &[AlternativeSpec]| shapes.iter().map(cpp_type).collect::<Vec<_>>().join(",");
    match shape {
        AlternativeSpec::Scalar(scalar) => type_name(plain(*scalar)).to_owned(),
        AlternativeSpec::String => "std::string".to_owned(),
        AlternativeSpec::Class(class) => class.clone(),
        AlternativeSpec::Vec(item) => format!("std::vector<{}>", cpp_type(item)),
        AlternativeSpec::Array(n, item) => format!("std::array<{},{n}>", cpp_type(item)),
        AlternativeSpec::Optional(item) => format!("std::optional<{}>", cpp_type(item)),
        AlternativeSpec::Map {
            key,
            value,
            ordered,
        } => format!(
            "std::{}<{},{}>",
            if *ordered { "map" } else { "unordered_map" },
            cpp_type(key),
            cpp_type(value)
        ),
        AlternativeSpec::Variant(alternatives) => format!("std::variant<{}>", list(alternatives)),
        AlternativeSpec::Set { item, ordered } => format!(
            "std::{}<{}>",
            if *ordered { "set" } else { "unordered_set" },
            cpp_type(item)
        ),
        AlternativeSpec::Tuple(items) => format!(
            "std::{}<{}>",
            if items.len() == 2 { "pair" } else { "tuple" },
            list(items)
        ),
    }
}

impl Schema<'_> {
    /// The field of row field `row`, named `name`, of the type `shape`,
    /// whose classes `spec` describes.
    pub(super) fn field(
        &mut self,
        name: &str,
        shape: &AlternativeSpec,
        spec: &ClassSpec,
        row: usize,
    ) -> Result<Tree> {
        let first = self.columns.len();
        let mut made = Making {
            schema: self,
            spec,
            row,
            first,
        };
        let root = made
            .node(None, name, shape, 0)
            .map_err(|e| e.with_context(crate::Context::Key(name.to_owned())))?;
        Ok(Tree {
            root,
            columns: self.columns.len() - first,
        })
    }
}

/// One row field's fields and columns being made.
struct Making<'m, 's> {
    schema: &'m mut Schema<'s>,
    spec: &'m ClassSpec,
    row: usize,
    /// The index of the row field's first column.
    first: usize,
}

impl Making<'_, '_> {
    /// A field under `parent` (itself, for the row's own field): its id.
    fn add(
        &mut self,
        parent: Option<u32>,
        role: u16,
        name: &str,
        type_name: String,
    ) -> Result<u32> {
        let id = u32::try_from(self.schema.fields.len()).map_err(|_| super::too_large())?;
        self.schema.fields.push(FieldSpec {
            parent: parent.unwrap_or(id),
            role,
            name: name.to_owned(),
            type_name,
            repetition: 0,
            class: None,
        });
        Ok(id)
    }

    /// A column of field `field`: its place among the row field's columns.
    fn column(&mut self, field: u32, kind: (u16, u16)) -> usize {
        let local = self.schema.columns.len() - self.first;
        self.schema.columns.push(ColumnSpec {
            kind: kind.0,
            bits: kind.1,
            field,
            source: Source::Typed {
                field: self.row,
                column: local,
            },
            written: 0,
        });
        local
    }

    fn described(&self, class: &str) -> Option<&StreamerInfo> {
        self.spec
            .infos
            .iter()
            .find(|i| i.class_name() == class)
            .map(AsRef::as_ref)
    }

    /// The field named `name` under `parent`, of the type `shape`, and
    /// everything under it.
    #[expect(clippy::too_many_lines, reason = "one arm per kind of type")]
    fn node(
        &mut self,
        parent: Option<u32>,
        name: &str,
        shape: &AlternativeSpec,
        depth: u32,
    ) -> Result<Node> {
        if depth > MAX_DEPTH {
            return Err(unsupported("types nested too deep"));
        }
        let ty = cpp_type(shape);
        Ok(match shape {
            AlternativeSpec::Scalar(scalar) => self.leaf(parent, name, plain(*scalar))?,
            AlternativeSpec::String => self.text(parent, name)?,
            AlternativeSpec::Class(class) => {
                let info = self
                    .described(class)
                    .ok_or_else(|| unsupported(format!("class {class} is not described")))?
                    .clone();
                let id = self.record(parent, name, &info)?;
                self.members(id, &info, depth)?
            }
            AlternativeSpec::Tuple(items) => {
                let id = self.add(parent, RECORD, name, ty)?;
                let mut members = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let member = format!("_{index}");
                    let node = self.node(Some(id), &member, item, depth + 1)?;
                    members.push((Access::Member(member), node));
                }
                Node {
                    kind: Kind::Record(members),
                    column: 0,
                }
            }
            AlternativeSpec::Vec(item) | AlternativeSpec::Set { item, .. } => {
                let id = self.add(parent, COLLECTION, name, ty)?;
                let column = self.column(id, (kind::SPLIT_INDEX64, 64));
                let item = self.node(Some(id), "_0", item, depth + 1)?;
                Node {
                    kind: Kind::Collection(Box::new(item)),
                    column,
                }
            }
            AlternativeSpec::Optional(item) => {
                let id = self.add(parent, COLLECTION, name, ty)?;
                let column = self.column(id, (kind::SPLIT_INDEX64, 64));
                let item = self.node(Some(id), "_0", item, depth + 1)?;
                Node {
                    kind: Kind::Optional(Box::new(item)),
                    column,
                }
            }
            AlternativeSpec::Array(len, item) => {
                let id = self.add(parent, LEAF, name, ty)?;
                if let Some(field) = self.schema.fields.last_mut() {
                    field.repetition = *len as u64;
                }
                let item = self.node(Some(id), "_0", item, depth + 1)?;
                Node {
                    kind: Kind::Array(*len, Box::new(item)),
                    column: 0,
                }
            }
            AlternativeSpec::Map { key, value, .. } => {
                let id = self.add(parent, COLLECTION, name, ty)?;
                let column = self.column(id, (kind::SPLIT_INDEX64, 64));
                let pair = format!("std::pair<{},{}>", cpp_type(key), cpp_type(value));
                let pair = self.add(Some(id), RECORD, "_0", pair)?;
                let members = vec![
                    (
                        Access::Member("_0".to_owned()),
                        self.node(Some(pair), "_0", key, depth + 1)?,
                    ),
                    (
                        Access::Member("_1".to_owned()),
                        self.node(Some(pair), "_1", value, depth + 1)?,
                    ),
                ];
                let item = Node {
                    kind: Kind::Record(members),
                    column: 0,
                };
                Node {
                    kind: Kind::Collection(Box::new(item)),
                    column,
                }
            }
            AlternativeSpec::Variant(alternatives) => {
                if alternatives.is_empty() {
                    return Err(unsupported("a variant of nothing"));
                }
                let id = self.add(parent, VARIANT, name, ty)?;
                let column = self.column(id, (kind::SWITCH, 96));
                let mut nodes = Vec::with_capacity(alternatives.len());
                for (index, alternative) in alternatives.iter().enumerate() {
                    nodes.push(self.node(
                        Some(id),
                        &format!("_{index}"),
                        alternative,
                        depth + 1,
                    )?);
                }
                Node {
                    kind: Kind::Variant(nodes),
                    column,
                }
            }
        })
    }

    /// A field of one number, and its column.
    fn leaf(&mut self, parent: Option<u32>, name: &str, scalar: Scalar) -> Result<Node> {
        let id = self.add(parent, LEAF, name, type_name(scalar).to_owned())?;
        Ok(Node {
            kind: Kind::Leaf(scalar),
            column: self.column(id, column_kind(scalar)),
        })
    }

    /// A field of a string, and its two columns.
    fn text(&mut self, parent: Option<u32>, name: &str) -> Result<Node> {
        let id = self.add(parent, LEAF, name, "std::string".to_owned())?;
        let column = self.column(id, (kind::SPLIT_INDEX64, 64));
        self.column(id, (kind::CHAR, 8));
        Ok(Node {
            kind: Kind::Text,
            column,
        })
    }

    /// A record field of the class of `info`: its id.
    fn record(&mut self, parent: Option<u32>, name: &str, info: &StreamerInfo) -> Result<u32> {
        let id = self.add(parent, RECORD, name, info.class_name().to_owned())?;
        if let Some(field) = self.schema.fields.last_mut() {
            field.class = Some((
                u32::try_from(info.class_version()).unwrap_or(0),
                info.checksum(),
            ));
        }
        Ok(id)
    }

    /// The sub-fields of record `id`, of the class of `info`: its node.
    fn members(&mut self, id: u32, info: &StreamerInfo, depth: u32) -> Result<Node> {
        if depth > MAX_DEPTH {
            return Err(unsupported("classes nested too deep"));
        }
        let class = info.class_name();
        let mut members = Vec::new();
        let mut bases = 0;
        for el in info.elements() {
            let name = el.name();
            let no = |what: &str| {
                unsupported(format!(
                    "member {name} of {class} is {what}, which an RNTuple has no field for"
                ))
            };
            let member = |node: Node| (Access::Member(name.to_owned()), node);
            match el.kind() {
                ElementKind::Base { .. } => {
                    let field = format!(":_{bases}");
                    bases += 1;
                    let node = if name == "TObject" {
                        // ROOT's field of a TObject: its two numbers. ROOT
                        // reads it only as the version it knows.
                        let base = match streamer::builtin().latest(name) {
                            Some(info) => self.record(Some(id), &field, info)?,
                            None => self.add(Some(id), RECORD, &field, name.to_owned())?,
                        };
                        let mut numbers = Vec::new();
                        for number in ["fUniqueID", "fBits"] {
                            numbers.push((
                                Access::Member(number.to_owned()),
                                self.leaf(Some(base), number, Scalar::U32)?,
                            ));
                        }
                        Node {
                            kind: Kind::Record(numbers),
                            column: 0,
                        }
                    } else {
                        let base = self
                            .described(name)
                            .ok_or_else(|| no("a base class not described"))?
                            .clone();
                        let base_id = self.record(Some(id), &field, &base)?;
                        self.members(base_id, &base, depth + 1)?
                    };
                    members.push((Access::Base(name.to_owned()), node));
                }
                ElementKind::Scalar(scalar) => {
                    members.push(member(self.leaf(Some(id), name, plain(*scalar))?));
                }
                ElementKind::FixedArray { scalar, len } => {
                    let n = usize::try_from(*len).map_err(|_| no("too long an array"))?;
                    let shape = AlternativeSpec::Array(
                        n,
                        Box::new(AlternativeSpec::Scalar(plain(*scalar))),
                    );
                    members.push(member(self.node(Some(id), name, &shape, depth + 1)?));
                }
                ElementKind::Stl {
                    container,
                    value_type,
                } => {
                    let scalar = Scalar::from_type_name(value_type)
                        .filter(|_| container == "vector")
                        .map(plain)
                        .ok_or_else(|| no(&format!("a {}", el.type_name())))?;
                    let shape = AlternativeSpec::Vec(Box::new(AlternativeSpec::Scalar(scalar)));
                    members.push(member(self.node(Some(id), name, &shape, depth + 1)?));
                }
                ElementKind::StdString => members.push(member(self.text(Some(id), name)?)),
                ElementKind::Object | ElementKind::ObjectAny => {
                    let inner = self
                        .described(el.class_name())
                        .ok_or_else(|| no(&format!("a {}", el.class_name())))?
                        .clone();
                    let inner_id = self.record(Some(id), name, &inner)?;
                    members.push(member(self.members(inner_id, &inner, depth + 1)?));
                }
                ElementKind::TString => return Err(no("a TString (use a std::string)")),
                ElementKind::VarArray { .. } => {
                    return Err(no("an array behind a pointer (use a std::vector)"));
                }
                _ => return Err(no(&format!("a {}", el.type_name()))),
            }
        }
        Ok(Node {
            kind: Kind::Record(members),
            column: 0,
        })
    }
}

/// The number an `RNTuple` stores for a member: it has no packed floats.
fn plain(scalar: Scalar) -> Scalar {
    match scalar {
        Scalar::Float16(_) => Scalar::F32,
        Scalar::Double32(_) => Scalar::F64,
        other => other,
    }
}

/// About how many bytes the objects of an entry take in a cluster.
pub(super) fn weight(value: &Value) -> usize {
    streamer::weight(value).bytes
}
