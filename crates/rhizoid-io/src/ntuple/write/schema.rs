//! From field types to the fields and columns of an `RNTuple`, and from
//! columns of values to the elements of those columns.
//!
//! Each type becomes the fields ROOT makes for its C++ counterpart. A
//! number is a field with one column; a string, its end offsets and its
//! characters; a `std::bitset<N>`, `N` bits of one column; a
//! `std::atomic<T>`, a field with no column of its own and the number as
//! its sub-field `_0`. A `std::vector`, a `std::set`, a `std::optional`
//! and a `std::unique_ptr` are collections with one sub-field `_0`; a `std::map` is a collection of
//! `std::pair` records; a record has a sub-field for each member (a base
//! class is the sub-field `:_N`); a `std::variant` is a switch column,
//! which says for each entry which alternative it holds and where, and a
//! sub-field `_N` for each, holding only the entries that picked it.
//!
//! The same tree of nodes is then walked with a cluster's columns, each
//! node taking its own: no value is looked at one by one but offsets.

use super::{
    COLLECTION, ColumnSpec, FieldSpec, FloatPrecision, LEAF, column_kind, kind, type_name,
};
use crate::class;
use crate::columnar::{Column, FieldType};
use crate::core::buffer::push_chunks;
use crate::core::error::{Context, Error, Result};
use crate::ntuple::format::{RECORD, VARIANT};
use crate::streamer::{Scalar, Scalars};

/// How deep types may hold types.
const MAX_DEPTH: u32 = 32;

/// What a node of a field's tree is, and so which columns it fills.
#[derive(Clone, Debug)]
enum Kind {
    /// A number: one column.
    Leaf(Scalar),
    /// Bits: so many of one column for each.
    Bits(usize),
    /// What it wraps, with no column of its own.
    Wrapper(Box<Node>),
    /// A string: its end offsets, then its characters.
    Text,
    /// Any number of items: their end offsets.
    Collection(Box<Node>),
    /// So many items, with no column of its own.
    Array(usize, Box<Node>),
    /// Members side by side, with no column of its own.
    Record(Vec<Node>),
    /// One of several: the switch.
    Variant(Vec<Node>),
}

/// A node of a field's tree, and its first column among the `RNTuple`'s.
#[derive(Clone, Debug)]
pub(super) struct Node {
    kind: Kind,
    column: usize,
}

/// The number an `RNTuple` stores: it has no packed floats.
fn plain(scalar: Scalar) -> Scalar {
    match scalar {
        Scalar::Float16(_) => Scalar::F32,
        Scalar::Double32(_) => Scalar::F64,
        other => other,
    }
}

/// The C++ type ROOT names a type with: none (`""`) for a record that has
/// no name, and for what holds one.
pub(super) fn cpp_type(ty: &FieldType) -> Result<String> {
    // A template of the names of its arguments, if they all have one.
    let of = |template: &str, items: &[&FieldType], rest: &str| -> Result<String> {
        let names = items
            .iter()
            .map(|item| cpp_type(item))
            .collect::<Result<Vec<_>>>()?;
        if names.iter().any(String::is_empty) {
            return Ok(String::new());
        }
        Ok(format!("std::{template}<{}{rest}>", names.join(",")))
    };
    let ordered = |ordered: bool, name: &'static str, other: &'static str| {
        if ordered { name } else { other }
    };
    match ty {
        FieldType::Scalar(scalar) => Ok(type_name(plain(*scalar)).to_owned()),
        FieldType::String => Ok("std::string".to_owned()),
        FieldType::Array { len, item } => of("array", &[item], &format!(",{len}")),
        FieldType::Vec(item) => of("vector", &[item], ""),
        FieldType::Optional(item) => of("optional", &[item], ""),
        FieldType::Owned(item) => of("unique_ptr", &[item], ""),
        FieldType::Atomic(scalar) => Ok(format!("std::atomic<{}>", type_name(plain(*scalar)))),
        FieldType::Bitset(len) => Ok(format!("std::bitset<{len}>")),
        FieldType::Set { item, ordered: o } => of(ordered(*o, "set", "unordered_set"), &[item], ""),
        FieldType::Map {
            key,
            value,
            ordered: o,
        } => of(ordered(*o, "map", "unordered_map"), &[key, value], ""),
        FieldType::Tuple(items) => {
            let items: Vec<&FieldType> = items.iter().collect();
            of(if items.len() == 2 { "pair" } else { "tuple" }, &items, "")
        }
        FieldType::Record(record) => Ok(record.name.clone()),
        FieldType::Variant(items) => {
            let items: Vec<&FieldType> = items.iter().collect();
            of("variant", &items, "")
        }
        FieldType::Any => Err(Error::unsupported("a `Value` is read, and not written")),
    }
}

/// The fields and columns being made.
pub(super) struct Schema<'s> {
    pub(super) fields: &'s mut Vec<FieldSpec>,
    pub(super) columns: &'s mut Vec<ColumnSpec>,
    /// Floats stored in fewer bits, by path; which of them were used.
    pub(super) precisions: &'s [(String, FloatPrecision)],
    pub(super) applied: &'s mut Vec<bool>,
}

impl Schema<'_> {
    /// The field named `name`, of the type `ty`, at the top of the
    /// `RNTuple`, and everything under it.
    pub(super) fn field(&mut self, name: &str, ty: &FieldType) -> Result<Node> {
        self.node(None, name, ty, 0)
            .map_err(|e| e.with_context(Context::Column(name.to_owned())))
    }

    /// A field under `parent` (itself, at the top): its id.
    fn add(&mut self, parent: Option<u32>, role: u16, name: &str, ty: String) -> Result<u32> {
        let id = u32::try_from(self.fields.len()).map_err(|_| super::too_large())?;
        self.fields.push(FieldSpec {
            parent: parent.unwrap_or(id),
            role,
            name: name.to_owned(),
            type_name: ty,
            repetition: 0,
            class: None,
        });
        Ok(id)
    }

    /// A column of field `field`: its index.
    fn column(&mut self, field: u32, kind: (u16, u16)) -> usize {
        self.columns.push(ColumnSpec {
            kind: kind.0,
            bits: kind.1,
            range: None,
            field,
            written: 0,
        });
        self.columns.len() - 1
    }

    /// The path of field `id`, as reads take it.
    fn path(&self, mut id: u32) -> String {
        let mut names = Vec::new();
        while let Some(f) = self.fields.get(id as usize) {
            names.push(f.name.as_str());
            if f.parent == id {
                break;
            }
            id = f.parent;
        }
        names.reverse();
        names.join(".")
    }

    /// The column of a scalar field: of fewer bits, if one is asked of it.
    fn scalar_column(&mut self, id: u32, scalar: Scalar) -> Result<usize> {
        let path = self.path(id);
        let Some(i) = self.precisions.iter().position(|(p, _)| *p == path) else {
            return Ok(self.column(id, column_kind(scalar)));
        };
        if scalar != Scalar::F32 {
            return Err(Error::invalid_input(format!(
                "field `{path}` is not a float: it cannot be stored in fewer bits"
            )));
        }
        let (kind, bits, range) = self.precisions[i].1.column()?;
        self.applied[i] = true;
        let column = self.column(id, (kind, bits));
        self.columns[column].range = range;
        Ok(column)
    }

    /// A collection field named `name` of the C++ type `ty`, whose items
    /// are of the type `item`.
    fn collection(
        &mut self,
        parent: Option<u32>,
        name: &str,
        ty: String,
        item: &FieldType,
        depth: u32,
    ) -> Result<Node> {
        let id = self.add(parent, COLLECTION, name, ty)?;
        let column = self.column(id, (kind::SPLIT_INDEX64, 64));
        let item = self.node(Some(id), "_0", item, depth + 1)?;
        Ok(Node {
            kind: Kind::Collection(Box::new(item)),
            column,
        })
    }

    /// A record field with a sub-field for each of `members`.
    fn record<'m>(
        &mut self,
        id: u32,
        members: impl Iterator<Item = (&'m str, &'m FieldType)>,
        depth: u32,
    ) -> Result<Node> {
        let mut nodes = Vec::new();
        for (name, ty) in members {
            nodes.push(self.node(Some(id), name, ty, depth + 1)?);
        }
        Ok(Node {
            kind: Kind::Record(nodes),
            column: 0,
        })
    }

    /// A bitset field of `len` bits: so many elements of a bit column.
    fn bitset(&mut self, parent: Option<u32>, name: &str, ty: String, len: usize) -> Result<Node> {
        // A bitset of none would have no repetition: it would be a `bool`.
        if len == 0 {
            return Err(Error::unsupported(
                "a `std::bitset<0>`, which an RNTuple has no field for: leave the field out",
            ));
        }
        let id = self.add(parent, LEAF, name, ty)?;
        if let Some(field) = self.fields.last_mut() {
            field.repetition = len as u64;
        }
        Ok(Node {
            kind: Kind::Bits(len),
            column: self.column(id, column_kind(Scalar::Bool)),
        })
    }

    fn node(
        &mut self,
        parent: Option<u32>,
        name: &str,
        ty: &FieldType,
        depth: u32,
    ) -> Result<Node> {
        if depth > MAX_DEPTH {
            return Err(Error::unsupported("types nested too deep"));
        }
        let cpp = cpp_type(ty)?;
        Ok(match ty {
            FieldType::Scalar(scalar) => {
                let scalar = plain(*scalar);
                let id = self.add(parent, LEAF, name, cpp)?;
                Node {
                    kind: Kind::Leaf(scalar),
                    column: self.scalar_column(id, scalar)?,
                }
            }
            FieldType::String => {
                let id = self.add(parent, LEAF, name, cpp)?;
                let column = self.column(id, (kind::SPLIT_INDEX64, 64));
                self.column(id, (kind::CHAR, 8));
                Node {
                    kind: Kind::Text,
                    column,
                }
            }
            FieldType::Array { len, item } => {
                // An array of none would have no repetition: it would read
                // as its item. Format 1.1.0.2 forbids it.
                if *len == 0 {
                    return Err(Error::unsupported(format!(
                        "a `{cpp}`, of no item, which an RNTuple has no field for: leave the \
                         field out"
                    )));
                }
                let id = self.add(parent, LEAF, name, cpp)?;
                if let Some(field) = self.fields.last_mut() {
                    field.repetition = *len as u64;
                }
                let item = self.node(Some(id), "_0", item, depth + 1)?;
                Node {
                    kind: Kind::Array(*len, Box::new(item)),
                    column: 0,
                }
            }
            FieldType::Atomic(scalar) => {
                let id = self.add(parent, LEAF, name, cpp)?;
                let item = self.node(Some(id), "_0", &FieldType::Scalar(*scalar), depth + 1)?;
                Node {
                    kind: Kind::Wrapper(Box::new(item)),
                    column: 0,
                }
            }
            FieldType::Bitset(len) => self.bitset(parent, name, cpp, *len)?,
            FieldType::Vec(item)
            | FieldType::Optional(item)
            | FieldType::Owned(item)
            | FieldType::Set { item, .. } => self.collection(parent, name, cpp, item, depth)?,
            FieldType::Map { key, value, .. } => {
                // A collection of pairs, as ROOT makes a map's field.
                let pair = FieldType::Tuple(vec![(**key).clone(), (**value).clone()]);
                self.collection(parent, name, cpp, &pair, depth)?
            }
            FieldType::Tuple(items) => {
                let id = self.add(parent, RECORD, name, cpp)?;
                let names: Vec<String> = (0..items.len()).map(|i| format!("_{i}")).collect();
                let members = names.iter().map(String::as_str).zip(items);
                self.record(id, members, depth)?
            }
            FieldType::Record(record) => {
                // ROOT has no field for a class that streams itself.
                if record.name == "TNamed" {
                    return Err(Error::unsupported(
                        "a TNamed (as a base class or a member), which an RNTuple has no field for",
                    ));
                }
                let id = self.add(parent, RECORD, name, cpp)?;
                if let Some(field) = self.fields.last_mut() {
                    field.class = class::field_class(record);
                }
                self.record(id, record.members(), depth)?
            }
            FieldType::Variant(alternatives) => {
                if alternatives.is_empty() {
                    return Err(Error::unsupported("a variant of nothing"));
                }
                let id = self.add(parent, VARIANT, name, cpp)?;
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
            FieldType::Any => {
                return Err(Error::unsupported("a `Value` is read, and not written"));
            }
        })
    }
}

/// The values of an array, little-endian, a byte for a `bool`.
fn le_bytes(values: &Scalars, out: &mut Vec<u8>) {
    macro_rules! each {
        ($($v:ident: $t:ty),*) => {
            match values {
                Scalars::Bool(v) => out.extend(v.iter().map(|&b| u8::from(b))),
                $(Scalars::$v(v) => push_chunks(v, out, <$t>::to_le_bytes),)*
            }
        };
    }
    each!(I8: i8, U8: u8, I16: i16, U16: u16, I32: i32, U32: u32, I64: i64, U64: u64, F32: f32, F64: f64);
}

/// Offsets as a column's elements: the end of each entry, counted from the
/// first. They must start somewhere, never go back, and end at `items`.
fn ends(offsets: &[usize], items: usize, out: &mut Vec<u8>) -> Result<()> {
    let first = offsets.first().copied().unwrap_or(0);
    let ordered = offsets.is_sorted();
    if !ordered || offsets.last().is_some_and(|&last| last - first != items) || first != 0 {
        return Err(Error::invalid_input(
            "offsets that do not cover their items in order",
        ));
    }
    let ends = offsets.get(1..).unwrap_or_default();
    push_chunks(ends, out, |end| (end as u64).to_le_bytes());
    Ok(())
}

impl Node {
    /// Fills this node's columns, and those of the nodes under it, with
    /// what `column` holds: `out` has the elements of every column of the
    /// `RNTuple`, little-endian. Returns how many elements the node has.
    #[expect(clippy::too_many_lines, reason = "one arm per kind of column")]
    pub(super) fn fill(&self, column: &Column, out: &mut [Vec<u8>]) -> Result<usize> {
        let wrong = |expected: &str| {
            Error::invalid_input(format!(
                "a column of {} where {expected} are expected",
                column.kind_name()
            ))
        };
        match (&self.kind, column) {
            (Kind::Leaf(scalar), Column::Values(values)) => self.numbers(*scalar, values, out),
            (Kind::Wrapper(item), column) => item.fill(column, out),
            (Kind::Bits(len), Column::Fixed { len: found, values }) if len == found => {
                Self::whole(self.numbers(Scalar::Bool, values, out)?, *len)
            }
            (Kind::Text, Column::Strings(strings)) => {
                let mut end = 0u64;
                let mut offsets = Vec::with_capacity(8 * strings.len());
                let chars = slot(out, self.column + 1)?;
                for s in strings.iter() {
                    chars.extend_from_slice(s.as_bytes());
                    end += s.len() as u64;
                    offsets.extend_from_slice(&end.to_le_bytes());
                }
                slot(out, self.column)?.append(&mut offsets);
                Ok(strings.len())
            }
            (Kind::Collection(item), Column::Jagged { offsets, values }) => {
                // The numbers of one item: more than one for arrays and
                // bitsets.
                let (per, scalar, leaf) = match &item.kind {
                    Kind::Bits(len) => (*len, Scalar::Bool, &**item),
                    Kind::Array(len, of) => match of.number() {
                        Some((scalar, leaf)) => ((*len).max(1), scalar, leaf),
                        None => return Err(wrong("lists")),
                    },
                    _ => match item.number() {
                        Some((scalar, leaf)) => (1, scalar, leaf),
                        None => return Err(wrong("lists")),
                    },
                };
                let items = leaf.numbers(scalar, values, out)?;
                let own: Vec<usize> = offsets.iter().map(|o| o / per).collect();
                ends(&own, items / per, slot(out, self.column)?)?;
                Ok(offsets.len().saturating_sub(1))
            }
            (Kind::Collection(item), Column::List { offsets, items }) => {
                let n = item.fill(items, out)?;
                ends(offsets, n, slot(out, self.column)?)?;
                Ok(offsets.len().saturating_sub(1))
            }
            (Kind::Array(len, item), Column::Fixed { len: found, values }) if len == found => {
                let Some((scalar, leaf)) = item.number() else {
                    return Err(wrong("arrays"));
                };
                Self::whole(leaf.numbers(scalar, values, out)?, *len)
            }
            (Kind::Array(len, item), Column::Array { len: found, items }) if len == found => {
                Self::whole(item.fill(items, out)?, *len)
            }
            (Kind::Record(members), Column::Struct { len, fields, .. }) => {
                if members.len() != fields.len() {
                    return Err(Error::invalid_input(format!(
                        "a record of {} members where {} are expected",
                        fields.len(),
                        members.len()
                    )));
                }
                for (member, (name, field)) in members.iter().zip(fields) {
                    let n = member.fill(field, out)?;
                    if n != *len {
                        return Err(Error::invalid_input(format!(
                            "member {name} has {n} values in {len} records"
                        )));
                    }
                }
                Ok(*len)
            }
            (Kind::Variant(nodes), Column::Union { tags, alternatives }) => {
                if nodes.len() != alternatives.len() {
                    return Err(Error::invalid_input("a variant of other alternatives"));
                }
                let mut picked = vec![0u64; nodes.len()];
                let switch = slot(out, self.column)?;
                for &tag in tags {
                    // The index of the entry among those that picked its
                    // alternative, then the alternative, from 1.
                    let index = match usize::try_from(tag).ok().and_then(|t| t.checked_sub(1)) {
                        None => 0,
                        Some(alternative) => {
                            let count = picked.get_mut(alternative).ok_or_else(|| {
                                Error::invalid_input(format!(
                                    "alternative {tag} of a variant of {}",
                                    nodes.len()
                                ))
                            })?;
                            *count += 1;
                            *count - 1
                        }
                    };
                    switch.extend_from_slice(&index.to_le_bytes());
                    switch.extend_from_slice(&tag.to_le_bytes());
                }
                for ((node, alternative), count) in nodes.iter().zip(alternatives).zip(&picked) {
                    let n = node.fill(alternative, out)?;
                    if n as u64 != *count {
                        return Err(Error::invalid_input(
                            "a variant whose alternatives do not hold what its tags say",
                        ));
                    }
                }
                Ok(tags.len())
            }
            (Kind::Leaf(_), _) => Err(wrong("numbers")),
            (Kind::Bits(len), _) => Err(wrong(&format!("bitsets of {len}"))),
            (Kind::Text, _) => Err(wrong("strings")),
            (Kind::Collection(_), _) => Err(wrong("lists")),
            (Kind::Array(len, _), _) => Err(wrong(&format!("arrays of {len}"))),
            (Kind::Record(_), _) => Err(wrong("records")),
            (Kind::Variant(_), _) => Err(wrong("variants")),
        }
    }

    /// The number this node is, and the node of its column: itself, or
    /// what an atomic wraps.
    fn number(&self) -> Option<(Scalar, &Self)> {
        match &self.kind {
            Kind::Leaf(scalar) => Some((*scalar, self)),
            Kind::Wrapper(item) => match item.kind {
                Kind::Leaf(scalar) => Some((scalar, &**item)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Fills a number's column.
    fn numbers(&self, scalar: Scalar, values: &Scalars, out: &mut [Vec<u8>]) -> Result<usize> {
        if values.scalar() != scalar {
            return Err(Error::invalid_input(format!(
                "values of {} where {} are expected",
                values.type_name(),
                type_name(scalar)
            )));
        }
        le_bytes(values, slot(out, self.column)?);
        Ok(values.len())
    }

    /// How many arrays of `len` items `items` items make.
    fn whole(items: usize, len: usize) -> Result<usize> {
        match (items.checked_div(len), items.checked_rem(len)) {
            (Some(entries), Some(0)) => Ok(entries),
            (None, _) => Ok(0),
            _ => Err(Error::invalid_input(format!(
                "{items} items do not make arrays of {len}"
            ))),
        }
    }
}

fn slot(out: &mut [Vec<u8>], column: usize) -> Result<&mut Vec<u8>> {
    out.get_mut(column)
        .ok_or_else(|| Error::malformed("a field with fewer columns than its tree"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offsets start at 0, never go back, and end at the items: each of
    /// these alone refuses them.
    #[test]
    fn offsets_cover_their_items_in_order() {
        let ends_of = |offsets: &[usize], items| ends(offsets, items, &mut Vec::new());
        assert!(ends_of(&[0, 2, 5], 5).is_ok());
        assert!(ends_of(&[], 0).is_ok());
        assert!(ends_of(&[0, 3, 2, 5], 5).is_err());
        assert!(ends_of(&[0, 2, 5], 4).is_err());
        assert!(ends_of(&[1, 2, 5], 4).is_err());
        assert!(ends_of(&[1, 2, 5], 5).is_err());
        // Refused, not overflowed: the first offset is past 0.
        assert!(ends_of(&[usize::MAX], 0).is_err());
    }

    /// Items make arrays of a length, or none of none.
    #[test]
    fn items_make_whole_arrays() {
        assert_eq!(Node::whole(6, 3).expect("two"), 2);
        assert!(Node::whole(7, 3).is_err());
        assert_eq!(Node::whole(0, 0).expect("none"), 0);
        assert_eq!(Node::whole(4, 0).expect("none"), 0);
    }

    /// The node of field `ty`, and the columns of the schema.
    fn schema_of(ty: &FieldType) -> Result<(Node, usize)> {
        let (mut fields, mut columns, mut applied) = (Vec::new(), Vec::new(), Vec::new());
        let mut schema = Schema {
            fields: &mut fields,
            columns: &mut columns,
            precisions: &[],
            applied: &mut applied,
        };
        let node = schema.field("f", ty)?;
        Ok((node, columns.len()))
    }

    /// Types nested deeper than [`MAX_DEPTH`] are refused, through tuples,
    /// arrays, atomics and variants alike.
    #[test]
    fn types_nested_too_deep_are_refused() {
        let int = FieldType::Scalar(Scalar::I32);
        let tuple = |ty: FieldType| FieldType::Tuple(vec![ty]);
        let array = |ty: FieldType| FieldType::Array {
            len: 1,
            item: Box::new(ty),
        };
        let variant = |ty: FieldType| FieldType::Variant(vec![ty]);
        let nested = |n: u32, inner: FieldType, wrap: &dyn Fn(FieldType) -> FieldType| {
            (0..n).fold(inner, |ty, _| wrap(ty))
        };
        let refused = |ty: &FieldType| {
            let e = schema_of(ty).expect_err("too deep");
            assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
            assert!(e.to_string().contains("types nested too deep"), "{e}");
        };
        for wrap in [&tuple as &dyn Fn(FieldType) -> FieldType, &array, &variant] {
            // The number at depth 32, then at 33.
            assert!(schema_of(&nested(MAX_DEPTH, int.clone(), wrap)).is_ok());
            refused(&nested(MAX_DEPTH + 1, int.clone(), wrap));
        }
        // An atomic at depth 31 and 32: its number one deeper.
        let atomic = FieldType::Atomic(Scalar::I32);
        assert!(schema_of(&nested(MAX_DEPTH - 1, atomic.clone(), &tuple)).is_ok());
        refused(&nested(MAX_DEPTH, atomic, &tuple));
    }

    /// Fixed arrays and bitsets are filled from arrays of their own length
    /// only, and lists of them from their numbers, counted in numbers.
    #[test]
    fn arrays_are_filled_by_their_length() {
        let fill = |ty: &FieldType, column: &Column| {
            let (node, columns) = schema_of(ty).expect("schema");
            let mut out = vec![Vec::new(); columns];
            node.fill(column, &mut out).map(|n| (n, out))
        };
        let floats = |n: u16| Scalars::F32((0..n).map(f32::from).collect());
        let bools = |n: u16| Scalars::Bool((0..n).map(|i| i % 2 == 0).collect());
        let array = |len: usize, item: FieldType| FieldType::Array {
            len,
            item: Box::new(item),
        };
        let float = FieldType::Scalar(Scalar::F32);

        // Two arrays of three, given as three of two.
        let e = fill(
            &FieldType::Bitset(3),
            &Column::Fixed {
                len: 2,
                values: bools(6),
            },
        )
        .expect_err("bitsets of 2");
        assert!(e.to_string().contains("bitsets of 3"), "{e}");
        let e = fill(
            &array(3, float.clone()),
            &Column::Fixed {
                len: 2,
                values: floats(6),
            },
        )
        .expect_err("arrays of 2");
        assert!(e.to_string().contains("arrays of 3"), "{e}");
        let e = fill(
            &array(3, array(2, float.clone())),
            &Column::Array {
                len: 2,
                items: Box::new(Column::Fixed {
                    len: 2,
                    values: floats(12),
                }),
            },
        )
        .expect_err("arrays of 2");
        assert!(e.to_string().contains("arrays of 3"), "{e}");

        // Lists of bitsets of 3 and of arrays of 2: entries of 1 and 2 of
        // them, their offsets counted in numbers.
        let le_ends =
            |ends: &[u64]| -> Vec<u8> { ends.iter().flat_map(|e| e.to_le_bytes()).collect() };
        let (n, out) = fill(
            &FieldType::Vec(Box::new(FieldType::Bitset(3))),
            &Column::Jagged {
                offsets: vec![0, 3, 9],
                values: bools(9),
            },
        )
        .expect("bitsets");
        assert_eq!(n, 2);
        assert_eq!(out[0], le_ends(&[1, 3]));
        assert_eq!(out[1].len(), 9);
        let (n, out) = fill(
            &FieldType::Vec(Box::new(array(2, float))),
            &Column::Jagged {
                offsets: vec![0, 2, 6],
                values: floats(6),
            },
        )
        .expect("arrays");
        assert_eq!(n, 2);
        assert_eq!(out[0], le_ends(&[1, 3]));
        assert_eq!(out[1].len(), 6 * 4);
    }
}
