//! Fields of user classes: a record field with a sub-field for each
//! member, as ROOT writes the fields of a class with a dictionary. A base
//! class is a sub-field named `:_N`, an embedded object a record of its
//! own, and a `Vec` of objects a collection of records.
//!
//! A variant field (`std::variant`) is a switch column, which says for
//! each entry which alternative it holds and where, and a sub-field `_N`
//! for each alternative, holding only the entries that picked it.
//!
//! The entries are kept as the objects they were given as; each column
//! takes its elements out of them when a cluster is written.

use super::{COLLECTION, ColumnSpec, FieldSpec, LEAF, Source, column_kind, kind, type_name};
use crate::core::buffer::WBuffer;
use crate::core::error::{Error, ErrorKind, Result};
use crate::ntuple::format::{RECORD, VARIANT};
use crate::ntuple::untagged;
use crate::streamer::{
    self, DynObject, ElementKind, Scalar, StreamerInfo, Value, write_array, write_scalar,
};
use crate::user::{AlternativeSpec, ClassSpec};

/// How deep classes may hold classes.
const MAX_DEPTH: u32 = 32;

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message)
}

/// One step from an entry's object to the object that owns a member.
#[derive(Clone, Debug)]
pub(super) enum Step {
    /// Into a base class.
    Base(String),
    /// Into an embedded object.
    Member(String),
}

/// What a column holds of a member.
#[derive(Clone, Copy, Debug)]
pub(super) enum What {
    /// How many objects each entry has, as end offsets.
    Count,
    /// The member's values: one, or `len` of them for a fixed array, or
    /// all those of a vector.
    Values { scalar: Scalar, len: Option<usize> },
    /// The lengths of the member, a vector or a string, as end offsets.
    Lengths,
    /// The member's characters.
    Chars,
    /// Which alternative each entry of a variant holds, and which of that
    /// alternative's elements it is.
    Switch,
}

/// A column of a field of a user class: where its elements are in the
/// objects of the field.
#[derive(Clone, Debug)]
pub(super) struct Member {
    /// The row field the objects are buffered in.
    pub(super) field: usize,
    /// Whether an entry is a list of objects, not one.
    pub(super) many: bool,
    /// For an alternative of a variant: which one. Only the entries that
    /// hold it have elements.
    only: Option<u32>,
    path: Vec<Step>,
    name: String,
    what: What,
}

/// The fields and columns being made.
pub(super) struct Schema<'s> {
    pub(super) fields: &'s mut Vec<FieldSpec>,
    pub(super) columns: &'s mut Vec<ColumnSpec>,
    pub(super) members: &'s mut Vec<Member>,
}

/// Where the members of a class go: the field they are under, and how the
/// objects holding them are reached.
#[derive(Clone)]
struct Place<'p> {
    parent: u32,
    field: usize,
    many: bool,
    only: Option<u32>,
    path: &'p [Step],
}

impl Schema<'_> {
    fn next(&self) -> Result<u32> {
        u32::try_from(self.fields.len()).map_err(|_| super::too_large())
    }

    fn field(&mut self, parent: u32, role: u16, name: &str, type_name: String) -> Result<u32> {
        let id = self.next()?;
        self.fields.push(FieldSpec {
            parent,
            role,
            name: name.to_owned(),
            type_name,
            repetition: 0,
            class: None,
        });
        Ok(id)
    }

    fn column(&mut self, field: u32, kind: (u16, u16), at: &Place<'_>, name: &str, what: What) {
        self.members.push(Member {
            field: at.field,
            many: at.many,
            only: at.only,
            path: at.path.to_vec(),
            name: name.to_owned(),
            what,
        });
        self.columns.push(ColumnSpec {
            kind: kind.0,
            bits: kind.1,
            field,
            source: Source::Member(self.members.len() - 1),
            written: 0,
        });
    }

    /// The field of row field `field`, named `name`: an object of the
    /// class of `spec`, or (`many`) a collection of them.
    pub(super) fn object(
        &mut self,
        name: &str,
        spec: &ClassSpec,
        field: usize,
        many: bool,
    ) -> Result<()> {
        let info = spec
            .infos
            .first()
            .ok_or_else(|| unsupported(format!("field {name}: a class with no description")))?;
        let class = info.class_name().to_owned();
        let me = self.next()?;
        let mut at = Place {
            parent: me,
            field,
            many,
            only: None,
            path: &[],
        };
        if many {
            self.field(me, COLLECTION, name, format!("std::vector<{class}>"))?;
            self.column(me, (kind::SPLIT_INDEX64, 64), &at, "", What::Count);
            at.parent = self.record(me, "_0", info)?;
        } else {
            self.record(me, name, info)?;
        }
        self.members_of(spec, info, &at, 0)
            .map_err(|e| e.with_context(crate::Context::Key(name.to_owned())))
    }

    /// The field of row field `field`, named `name`: a variant of the
    /// alternatives of `spec`.
    pub(super) fn variant(&mut self, name: &str, spec: &ClassSpec, field: usize) -> Result<()> {
        let alternatives = spec
            .alternatives
            .as_deref()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| unsupported(format!("field {name}: a variant of nothing")))?;
        let types: Vec<&str> = alternatives
            .iter()
            .map(|alternative| match alternative {
                AlternativeSpec::Scalar(scalar) => type_name(plain(*scalar)),
                AlternativeSpec::String => "std::string",
                AlternativeSpec::Class(class) => class,
            })
            .collect();
        let me = self.next()?;
        let mut at = Place {
            parent: me,
            field,
            many: false,
            only: None,
            path: &[],
        };
        self.field(
            me,
            VARIANT,
            name,
            format!("std::variant<{}>", types.join(",")),
        )?;
        self.column(me, (kind::SWITCH, 96), &at, "", What::Switch);
        for (index, alternative) in alternatives.iter().enumerate() {
            at.only = Some(u32::try_from(index).map_err(|_| super::too_large())?);
            let sub = format!("_{index}");
            match alternative {
                AlternativeSpec::Scalar(scalar) => self.leaf(&at, &sub, plain(*scalar))?,
                AlternativeSpec::String => self.string(&at, &sub)?,
                AlternativeSpec::Class(class) => {
                    let info = spec
                        .infos
                        .iter()
                        .find(|i| i.class_name() == class)
                        .ok_or_else(|| {
                            unsupported(format!("field {name}: class {class} is not described"))
                        })?;
                    let inside = Place {
                        parent: self.record(me, &sub, info)?,
                        ..at.clone()
                    };
                    self.members_of(spec, info, &inside, 0)
                        .map_err(|e| e.with_context(crate::Context::Key(name.to_owned())))?;
                }
            }
        }
        Ok(())
    }

    /// A field of a string, and its two columns.
    fn string(&mut self, at: &Place<'_>, name: &str) -> Result<()> {
        let id = self.field(at.parent, LEAF, name, "std::string".to_owned())?;
        self.column(id, (kind::SPLIT_INDEX64, 64), at, name, What::Lengths);
        self.column(id, (kind::CHAR, 8), at, name, What::Chars);
        Ok(())
    }

    /// A record field of the class of `info`.
    fn record(&mut self, parent: u32, name: &str, info: &StreamerInfo) -> Result<u32> {
        let id = self.field(parent, RECORD, name, info.class_name().to_owned())?;
        if let Some(field) = self.fields.last_mut() {
            field.class = Some((
                u32::try_from(info.class_version()).unwrap_or(0),
                info.checksum(),
            ));
        }
        Ok(id)
    }

    /// The sub-fields of the members of the class of `info`.
    fn members_of(
        &mut self,
        spec: &ClassSpec,
        info: &StreamerInfo,
        at: &Place<'_>,
        depth: u32,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(unsupported("classes nested too deep"));
        }
        let class = info.class_name();
        let described = |name: &str| spec.infos.iter().find(|i| i.class_name() == name);
        let mut bases = 0;
        for el in info.elements() {
            let name = el.name();
            let no = |what: &str| {
                unsupported(format!(
                    "member {name} of {class} is {what}, which an RNTuple has no field for"
                ))
            };
            match el.kind() {
                ElementKind::Base { .. } => {
                    let field = format!(":_{bases}");
                    bases += 1;
                    let mut path = at.path.to_vec();
                    path.push(Step::Base(name.to_owned()));
                    let mut inside = Place {
                        path: &path,
                        ..at.clone()
                    };
                    if name == "TObject" {
                        // ROOT's field of a TObject: its two numbers. ROOT
                        // reads it only as the version it knows.
                        inside.parent = match streamer::builtin().latest(name) {
                            Some(info) => self.record(at.parent, &field, info)?,
                            None => self.field(at.parent, RECORD, &field, name.to_owned())?,
                        };
                        for member in ["fUniqueID", "fBits"] {
                            self.leaf(&inside, member, Scalar::U32)?;
                        }
                        continue;
                    }
                    let base = described(name).ok_or_else(|| no("a base class not described"))?;
                    inside.parent = self.record(at.parent, &field, base)?;
                    self.members_of(spec, base, &inside, depth + 1)?;
                }
                ElementKind::Scalar(scalar) => {
                    self.leaf(at, name, plain(*scalar))?;
                }
                ElementKind::FixedArray { scalar, len } => {
                    let scalar = plain(*scalar);
                    let n = usize::try_from(*len).map_err(|_| no("too long an array"))?;
                    let ty = format!("std::array<{},{n}>", type_name(scalar));
                    let array = self.field(at.parent, LEAF, name, ty)?;
                    if let Some(field) = self.fields.last_mut() {
                        field.repetition = u64::from(*len);
                    }
                    let item = self.field(array, LEAF, "_0", type_name(scalar).to_owned())?;
                    let what = What::Values {
                        scalar,
                        len: Some(n),
                    };
                    self.column(item, column_kind(scalar), at, name, what);
                }
                ElementKind::Stl {
                    container,
                    value_type,
                } => {
                    let scalar = Scalar::from_type_name(value_type)
                        .filter(|_| container == "vector")
                        .map(plain)
                        .ok_or_else(|| no(&format!("a {}", el.type_name())))?;
                    let ty = format!("std::vector<{}>", type_name(scalar));
                    let vector = self.field(at.parent, COLLECTION, name, ty)?;
                    self.column(vector, (kind::SPLIT_INDEX64, 64), at, name, What::Lengths);
                    let item = self.field(vector, LEAF, "_0", type_name(scalar).to_owned())?;
                    let what = What::Values { scalar, len: None };
                    self.column(item, column_kind(scalar), at, name, what);
                }
                ElementKind::StdString => self.string(at, name)?,
                ElementKind::Object | ElementKind::ObjectAny => {
                    let inner = described(el.class_name())
                        .ok_or_else(|| no(&format!("a {}", el.class_name())))?;
                    let mut path = at.path.to_vec();
                    path.push(Step::Member(name.to_owned()));
                    let inside = Place {
                        parent: self.record(at.parent, name, inner)?,
                        path: &path,
                        ..at.clone()
                    };
                    self.members_of(spec, inner, &inside, depth + 1)?;
                }
                ElementKind::TString => return Err(no("a TString (use a std::string)")),
                ElementKind::VarArray { .. } => {
                    return Err(no("an array behind a pointer (use a std::vector)"));
                }
                _ => return Err(no(&format!("a {}", el.type_name()))),
            }
        }
        Ok(())
    }

    /// A field of one number, and its column.
    fn leaf(&mut self, at: &Place<'_>, name: &str, scalar: Scalar) -> Result<()> {
        let id = self.field(at.parent, LEAF, name, type_name(scalar).to_owned())?;
        let what = What::Values {
            scalar,
            len: Some(1),
        };
        self.column(id, column_kind(scalar), at, name, what);
        Ok(())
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

/// The object that owns a member, from an entry's object.
fn owner<'o>(object: &'o DynObject, path: &[Step]) -> Result<&'o DynObject> {
    let mut here = object;
    for step in path {
        here = match step {
            // An object built flat has its bases' members itself.
            Step::Base(class) => here.base(class).unwrap_or(here),
            Step::Member(name) => match here.get(name) {
                Some(Value::Object(inner)) => inner,
                _ => {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        format!("member {name} of {} is not an object", here.class()),
                    ));
                }
            },
        };
    }
    Ok(here)
}

/// What holds a member's value in an entry.
enum Holder<'v> {
    /// An object: the member is found in it by its path and name.
    Object(&'v DynObject),
    /// The value itself: an alternative of a variant that is a number or a
    /// string.
    Value(&'v Value),
}

/// What holds the member in `entry`: one object, each of a list, or what
/// a variant holds if it holds the member's alternative.
fn holders<'v>(member: &Member, entry: &'v Value) -> Result<Vec<Holder<'v>>> {
    if let Some(only) = member.only {
        let (index, value) = untagged(entry)?;
        return Ok(match value {
            _ if index != only => Vec::new(),
            Value::Object(object) => vec![Holder::Object(object)],
            value => vec![Holder::Value(value)],
        });
    }
    match (entry, member.many) {
        (Value::Object(object), false) => Ok(vec![Holder::Object(object)]),
        (Value::List(items), true) => items
            .iter()
            .map(|item| {
                item.as_object()
                    .map(Holder::Object)
                    .ok_or_else(|| item.mismatch("an object"))
            })
            .collect(),
        (other, false) => Err(other.mismatch("an object")),
        (other, true) => Err(other.mismatch("a list of objects")),
    }
}

/// The elements of a member's column in the buffered `entries`,
/// little-endian, and their width.
pub(super) fn elements(member: &Member, entries: &[Value]) -> Result<(Vec<u8>, usize)> {
    let width = match member.what {
        What::Count | What::Lengths => 8,
        What::Values { scalar, .. } => scalar.size(),
        What::Chars => 1,
        What::Switch => 12,
    };
    let mut out = Vec::new();
    if matches!(member.what, What::Switch) {
        // How many entries picked each alternative so far: the index of
        // the next one's element in that alternative's columns.
        let mut picked: Vec<u64> = Vec::new();
        for entry in entries {
            let (index, _) = untagged(entry)?;
            let slot = usize::try_from(index).map_err(|_| super::too_large())?;
            if picked.len() <= slot {
                picked.resize(slot + 1, 0);
            }
            out.extend_from_slice(&picked[slot].to_le_bytes());
            // Tag 0 is a variant that holds nothing.
            out.extend_from_slice(&(index + 1).to_le_bytes());
            picked[slot] += 1;
        }
        return Ok((out, width));
    }
    let mut end = 0u64;
    let mut offset = |out: &mut Vec<u8>, n: usize| {
        end += n as u64;
        out.extend_from_slice(&end.to_le_bytes());
    };
    for entry in entries {
        let holders = holders(member, entry)?;
        if matches!(member.what, What::Count) {
            offset(&mut out, holders.len());
            continue;
        }
        for holder in holders {
            let value = match holder {
                Holder::Object(object) => owner(object, &member.path)?.get(&member.name),
                Holder::Value(value) => Some(value),
            };
            match (member.what, value) {
                (What::Values { scalar, len }, value) => {
                    let mut w = WBuffer::new();
                    match (value, len) {
                        (Some(Value::Array(_)), _) | (_, None) => {
                            write_array(&mut w, scalar, value, len)?;
                        }
                        (value, Some(1)) => write_scalar(&mut w, scalar, value)?,
                        // A fixed array that is absent is zeros.
                        (_, Some(_)) => write_array(&mut w, scalar, None, len)?,
                    }
                    let mut bytes = w.into_inner();
                    if width > 1 {
                        for element in bytes.chunks_exact_mut(width) {
                            element.reverse();
                        }
                    }
                    out.extend_from_slice(&bytes);
                }
                (What::Lengths, Some(Value::Array(array))) => offset(&mut out, array.len()),
                (What::Lengths, Some(Value::String(s))) => offset(&mut out, s.len()),
                (What::Lengths, None | Some(Value::Null)) => offset(&mut out, 0),
                (What::Chars, Some(Value::String(s))) => out.extend_from_slice(s.as_bytes()),
                // A string that is absent has no characters; counts and
                // switches were written above.
                (What::Chars, None | Some(Value::Null)) | (What::Count | What::Switch, _) => {}
                (What::Lengths, Some(other)) => return Err(other.mismatch("an array")),
                (What::Chars, Some(other)) => return Err(other.mismatch("a string")),
            }
        }
    }
    Ok((out, width))
}

/// About how many bytes the objects of an entry take in a cluster.
pub(super) fn weight(value: &Value) -> usize {
    streamer::weight(value).bytes
}
