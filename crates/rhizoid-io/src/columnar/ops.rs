//! Operations on columns of any kind, nested ones included: parts of them,
//! one after another, some of their entries, and their entries as values.

use core::cell::Cell;
use core::ops::Range;

use super::{Column, Strings, extend_array};
use crate::core::error::{Error, Result};
use crate::ntuple::slice;
use crate::streamer::{self, DynObject, Scalar, Scalars, Value};

/// What an operation may still take, counted before it is taken: the sizes
/// and the offsets of a column read from a file are the file's claims.
pub(crate) type Budget<'b> = dyn Fn(usize) -> Result<()> + 'b;

/// A budget of `bytes`.
pub(crate) fn budget_of(bytes: u64) -> impl Fn(usize) -> Result<()> {
    let left = Cell::new(bytes);
    move |bytes| {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        left.set(left.get().checked_sub(bytes).ok_or_else(|| {
            Error::limit_exceeded(
                "the values take more than the limits allow: read fewer entries at a time",
            )
        })?);
        Ok(())
    }
}

impl Scalars {
    /// The type of its values.
    pub(crate) fn scalar(&self) -> Scalar {
        match self {
            Self::Bool(_) => Scalar::Bool,
            Self::I8(_) => Scalar::I8,
            Self::U8(_) => Scalar::U8,
            Self::I16(_) => Scalar::I16,
            Self::U16(_) => Scalar::U16,
            Self::I32(_) => Scalar::I32,
            Self::U32(_) => Scalar::U32,
            Self::I64(_) => Scalar::I64,
            Self::U64(_) => Scalar::U64,
            Self::F32(_) => Scalar::F32,
            Self::F64(_) => Scalar::F64,
        }
    }

    /// The values at `indices`.
    fn gather(&self, indices: &[usize]) -> Self {
        macro_rules! each {
            ($($v:ident),*) => {
                match self {
                    $(Self::$v(v) => Self::$v(
                        indices.iter().filter_map(|&i| v.get(i).copied()).collect(),
                    ),)*
                }
            };
        }
        each!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64)
    }
}

/// Items `range` of entries whose ends are `offsets`: what each entry's
/// items are, counted from the first item wanted, and which items those are.
fn part(offsets: &[usize], range: &Range<usize>) -> (Vec<usize>, Range<usize>) {
    let at = |i: usize| offsets.get(i).copied().unwrap_or(0);
    let (first, last) = (at(range.start), at(range.end));
    let own = (range.start..=range.end).map(|i| at(i) - first).collect();
    (own, first..last)
}

impl Column {
    /// Whether it is as its kind says it is, to any depth: offsets that
    /// start at 0, never go back and end with the items, and fields of as
    /// many entries. Readers give such columns; a caller may not.
    pub(crate) fn is_sound(&self) -> bool {
        self.fault().is_none()
    }

    /// What is not as [`Self::is_sound`] wants it, for the caller who made
    /// the column: the first such part, in a sentence.
    pub(crate) fn fault(&self) -> Option<&'static str> {
        let offsets = |offsets: &[usize], items: usize| {
            let fit = offsets.first() == Some(&0)
                && offsets.last() == Some(&items)
                && offsets.windows(2).all(|w| matches!(w, [a, b] if a <= b));
            (!fit).then_some(
                "the offsets in the column do not fit its values: \
                 offsets start at 0, never go back, and end with the values",
            )
        };
        let arrays = |len: usize, items: usize| {
            (len == 0 || !items.is_multiple_of(len)).then_some(
                "the arrays in the column are not whole: \
                 their length is not 0, and divides the number of values",
            )
        };
        match self {
            Self::Values(_) | Self::Strings(_) | Self::Objects(_) => None,
            Self::Fixed { len, values } => arrays(*len, values.len()),
            Self::Jagged { offsets: o, values } => offsets(o, values.len()),
            Self::List { offsets: o, items } => offsets(o, items.len()).or_else(|| items.fault()),
            Self::Array { len, items } => arrays(*len, items.len()).or_else(|| items.fault()),
            Self::Struct { len, fields, .. } => fields.iter().find_map(|(_, field)| {
                if field.len() == *len {
                    field.fault()
                } else {
                    Some(
                        "the fields of a record in the column do not fit it: \
                         each has as many entries as the record",
                    )
                }
            }),
            Self::Union { tags, alternatives } => {
                let picked = |tag: u32| tags.iter().filter(|&&t| t == tag).count();
                let fit = alternatives
                    .iter()
                    .zip(1u32..)
                    .all(|(column, tag)| picked(tag) == column.len())
                    && tags
                        .iter()
                        .all(|&t| usize::try_from(t).is_ok_and(|t| t <= alternatives.len()));
                if fit {
                    alternatives.iter().find_map(Self::fault)
                } else {
                    Some(
                        "the tags in the column do not fit its alternatives: 0 is no value, \
                         1 the first alternative, and each holds a value for each of its tags",
                    )
                }
            }
        }
    }

    /// Entries `range` of it. The column must be sound, and have them.
    pub(crate) fn slice(&self, range: Range<usize>) -> Self {
        match self {
            Self::Values(a) => Self::Values(slice(a, range)),
            Self::Fixed { len, values } => Self::Fixed {
                len: *len,
                values: slice(values, range.start * len..range.end * len),
            },
            Self::Jagged { offsets, values } => {
                let (offsets, items) = part(offsets, &range);
                Self::Jagged {
                    offsets,
                    values: slice(values, items),
                }
            }
            Self::Strings(s) => Self::Strings(s.slice(range)),
            Self::Objects(v) => Self::Objects(v.get(range).unwrap_or_default().to_vec()),
            Self::List { offsets, items } => {
                let (offsets, of) = part(offsets, &range);
                Self::List {
                    offsets,
                    items: Box::new(items.slice(of)),
                }
            }
            Self::Array { len, items } => Self::Array {
                len: *len,
                items: Box::new(items.slice(range.start * len..range.end * len)),
            },
            Self::Struct { name, fields, .. } => Self::Struct {
                name: name.clone(),
                len: range.len(),
                fields: fields
                    .iter()
                    .map(|(name, field)| (name.clone(), field.slice(range.clone())))
                    .collect(),
            },
            Self::Union { tags, alternatives } => {
                let wanted = tags.get(range.clone()).unwrap_or_default();
                let before = tags.get(..range.start).unwrap_or_default();
                let count = |tags: &[u32], tag: u32| tags.iter().filter(|&&t| t == tag).count();
                Self::Union {
                    tags: wanted.to_vec(),
                    alternatives: alternatives
                        .iter()
                        .zip(1u32..)
                        .map(|(column, tag)| {
                            let first = count(before, tag);
                            column.slice(first..first + count(wanted, tag))
                        })
                        .collect(),
                }
            }
        }
    }

    /// The entries of `more` after its own; both must be of one shape.
    pub(crate) fn append(&mut self, more: Self) -> Result<()> {
        let join = |offsets: &mut Vec<usize>, more: &[usize]| {
            let base = offsets.last().copied().unwrap_or(0);
            offsets.extend(more.iter().skip(1).map(|o| o + base));
        };
        match (self, more) {
            (Self::Values(a), Self::Values(b)) => extend_array(a, b),
            (Self::Fixed { len, values }, Self::Fixed { len: n, values: b }) if *len == n => {
                extend_array(values, b)
            }
            (
                Self::Jagged { offsets, values },
                Self::Jagged {
                    offsets: o,
                    values: b,
                },
            ) => {
                join(offsets, &o);
                extend_array(values, b)
            }
            (Self::Strings(a), Self::Strings(b)) => {
                a.append(&b);
                Ok(())
            }
            (Self::Objects(a), Self::Objects(b)) => {
                a.extend(b);
                Ok(())
            }
            (
                Self::List { offsets, items },
                Self::List {
                    offsets: o,
                    items: b,
                },
            ) => {
                join(offsets, &o);
                items.append(*b)
            }
            (Self::Array { len, items }, Self::Array { len: n, items: b }) if *len == n => {
                items.append(*b)
            }
            (
                Self::Struct { len, fields, .. },
                Self::Struct {
                    len: n, fields: b, ..
                },
            ) if fields.len() == b.len() => {
                *len += n;
                fields
                    .iter_mut()
                    .zip(b)
                    .try_for_each(|((_, field), (_, more))| field.append(more))
            }
            (
                Self::Union { tags, alternatives },
                Self::Union {
                    tags: t,
                    alternatives: b,
                },
            ) if alternatives.len() == b.len() => {
                tags.extend(t);
                alternatives
                    .iter_mut()
                    .zip(b)
                    .try_for_each(|(column, more)| column.append(more))
            }
            _ => Err(Error::malformed("columns of different shapes")),
        }
    }

    /// The entries at `indices`, in that order, each counted in `budget`
    /// before it is copied: an entry may be wanted any number of times.
    pub(crate) fn gather(&self, indices: &[usize], budget: &Budget<'_>) -> Result<Self> {
        // The items of the entries wanted, and their new offsets.
        let items_of = |offsets: &[usize]| -> Result<(Vec<usize>, Vec<usize>)> {
            let at = |i: usize| offsets.get(i).copied().unwrap_or(0);
            let total = indices
                .iter()
                .try_fold(0usize, |n, &i| {
                    n.checked_add(at(i + 1).saturating_sub(at(i)))
                })
                .ok_or_else(|| Error::limit_exceeded("too many items"))?;
            budget((indices.len().saturating_add(total)).saturating_mul(size_of::<usize>()))?;
            let mut items = Vec::with_capacity(total);
            let mut own = Vec::with_capacity(indices.len() + 1);
            own.push(0);
            for &i in indices {
                items.extend(at(i)..at(i + 1));
                own.push(items.len());
            }
            Ok((own, items))
        };
        let repeated = |len: usize| -> Result<Vec<usize>> {
            let n = indices
                .len()
                .checked_mul(len)
                .ok_or_else(|| Error::limit_exceeded("too many items"))?;
            budget(n.saturating_mul(size_of::<usize>()))?;
            Ok(indices
                .iter()
                .flat_map(|&i| i * len..(i + 1) * len)
                .collect())
        };
        Ok(match self {
            Self::Values(a) => {
                budget(indices.len().saturating_mul(8))?;
                Self::Values(a.gather(indices))
            }
            Self::Fixed { len, values } => {
                let wanted = repeated(*len)?;
                Self::Fixed {
                    len: *len,
                    values: values.gather(&wanted),
                }
            }
            Self::Jagged { offsets, values } => {
                let (offsets, wanted) = items_of(offsets)?;
                Self::Jagged {
                    offsets,
                    values: values.gather(&wanted),
                }
            }
            Self::Strings(s) => {
                let mut out = Strings::new();
                for &i in indices {
                    let s = s.get(i).unwrap_or_default();
                    budget(size_of::<String>() + s.len())?;
                    out.push(s);
                }
                Self::Strings(out)
            }
            Self::Objects(v) => {
                let mut out = Vec::new();
                for &i in indices {
                    let v = v.get(i).unwrap_or(&Value::Null);
                    budget(size_of::<Value>() + streamer::weight(v).bytes)?;
                    out.push(v.clone());
                }
                Self::Objects(out)
            }
            Self::List { offsets, items } => {
                let (offsets, wanted) = items_of(offsets)?;
                Self::List {
                    offsets,
                    items: Box::new(items.gather(&wanted, budget)?),
                }
            }
            Self::Array { len, items } => Self::Array {
                len: *len,
                items: Box::new(items.gather(&repeated(*len)?, budget)?),
            },
            Self::Struct { name, fields, .. } => Self::Struct {
                name: name.clone(),
                len: indices.len(),
                fields: fields
                    .iter()
                    .map(|(name, field)| Ok((name.clone(), field.gather(indices, budget)?)))
                    .collect::<Result<_>>()?,
            },
            Self::Union { tags, alternatives } => union(tags, alternatives, indices, budget)?,
        })
    }

    /// About how many bytes entries `range` take in a file, before
    /// compression. The column must be sound, and have them.
    pub(crate) fn bytes(&self, range: &Range<usize>) -> usize {
        let items = |offsets: &[usize]| {
            let at = |i: usize| offsets.get(i).copied().unwrap_or(0);
            at(range.start)..at(range.end)
        };
        match self {
            Self::Values(a) => range.len() * a.scalar().size(),
            Self::Fixed { len, values } => range.len() * len * values.scalar().size(),
            Self::Jagged { offsets, values } => {
                4 * range.len() + items(offsets).len() * values.scalar().size()
            }
            Self::Strings(s) => 5 * range.len() + s.bytes(range),
            Self::Objects(v) => v
                .get(range.clone())
                .unwrap_or_default()
                .iter()
                .map(|v| streamer::weight(v).bytes)
                .sum(),
            Self::List { offsets, items: of } => 4 * range.len() + of.bytes(&items(offsets)),
            Self::Array { len, items } => items.bytes(&(range.start * len..range.end * len)),
            Self::Struct { fields, .. } => fields.iter().map(|(_, f)| f.bytes(range)).sum(),
            Self::Union { tags, alternatives } => {
                let wanted = tags.get(range.clone()).unwrap_or_default();
                let before = tags.get(..range.start).unwrap_or_default();
                let count = |tags: &[u32], tag: u32| tags.iter().filter(|&&t| t == tag).count();
                12 * range.len()
                    + alternatives
                        .iter()
                        .zip(1u32..)
                        .map(|(column, tag)| {
                            let first = count(before, tag);
                            column.bytes(&(first..first + count(wanted, tag)))
                        })
                        .sum::<usize>()
            }
        }
    }

    /// Its entries as values, each counted in `budget` before it is made:
    /// a record is an object, a list of numbers an array.
    pub(crate) fn into_values(self, budget: &Budget<'_>) -> Result<Vec<Value>> {
        if let Self::Objects(values) = self {
            return Ok(values);
        }
        let n = self.len();
        budget(n.saturating_mul(size_of::<Value>()))?;
        let lists = |offsets: &[usize], items: Vec<Value>| {
            let mut items = items.into_iter();
            offsets
                .windows(2)
                .map(|w| match w {
                    [a, b] => Value::List(items.by_ref().take(b.saturating_sub(*a)).collect()),
                    _ => Value::Null,
                })
                .collect::<Vec<_>>()
        };
        Ok(match self {
            Self::Objects(values) => values,
            Self::Values(a) => a.into_values(),
            Self::Fixed { len, values } => (0..n)
                .map(|i| Value::Array(slice(&values, i * len..(i + 1) * len)))
                .collect(),
            Self::Jagged { offsets, values } => offsets
                .windows(2)
                .map(|w| match w {
                    [a, b] => Value::Array(slice(&values, *a..*b)),
                    _ => Value::Null,
                })
                .collect(),
            Self::Strings(s) => s.iter().map(|s| Value::String(s.to_owned())).collect(),
            Self::List { offsets, items } => lists(&offsets, items.into_values(budget)?),
            Self::Array { len, items } => {
                let offsets: Vec<usize> = (0..=n).map(|i| i * len).collect();
                lists(&offsets, items.into_values(budget)?)
            }
            Self::Struct { name, fields, .. } => {
                budget(n.saturating_mul(size_of::<DynObject>() + name.len()))?;
                let mut objects: Vec<DynObject> = (0..n)
                    .map(|_| DynObject::with_version(name.as_str(), 0))
                    .collect();
                for (field, column) in fields {
                    budget(
                        n.saturating_mul(size_of::<(std::sync::Arc<str>, Value)>() + field.len()),
                    )?;
                    let shared: std::sync::Arc<str> = std::sync::Arc::from(field.as_str());
                    for (object, value) in objects.iter_mut().zip(column.into_values(budget)?) {
                        match value {
                            Value::Object(base) if field.starts_with(":_") => {
                                object.push_base(*base);
                            }
                            value => object.push_member(std::sync::Arc::clone(&shared), value),
                        }
                    }
                }
                objects
                    .into_iter()
                    .map(|o| Value::Object(Box::new(o)))
                    .collect()
            }
            Self::Union { tags, alternatives } => {
                let mut columns = alternatives
                    .into_iter()
                    .map(|column| Ok(column.into_values(budget)?.into_iter()))
                    .collect::<Result<Vec<_>>>()?;
                tags.iter()
                    .map(|&tag| {
                        usize::try_from(tag)
                            .ok()
                            .and_then(|tag| tag.checked_sub(1))
                            .and_then(|i| columns.get_mut(i))
                            .and_then(Iterator::next)
                            .unwrap_or(Value::Null)
                    })
                    .collect()
            }
        })
    }

    /// Entry `i` as one value, whatever the column holds: lists as
    /// [`Value::List`] (of numbers, as [`Value::Array`]), records as objects,
    /// a variant as what it holds. `None` past the last entry.
    ///
    /// The values of a whole column are faster to read as they are stored.
    pub fn get(&self, i: usize) -> Option<Value> {
        if i >= self.len() || !self.is_sound() {
            return None;
        }
        self.slice(i..i + 1).values().pop()
    }

    /// Its entries as values, with no limit: for columns made here.
    pub(crate) fn values(self) -> Vec<Value> {
        self.into_values(&|_| Ok(())).unwrap_or_default()
    }
}

/// Entries `indices` of variants: as many of each alternative's as are
/// wanted of it.
fn union(
    tags: &[u32],
    alternatives: &[Column],
    indices: &[usize],
    budget: &Budget<'_>,
) -> Result<Column> {
    budget(indices.len().saturating_mul(4))?;
    // Where each entry is among those of its alternative.
    let mut counts = vec![0usize; alternatives.len() + 1];
    let slot = |tag: u32| usize::try_from(tag).unwrap_or(usize::MAX);
    budget(tags.len().saturating_mul(size_of::<usize>()))?;
    let within: Vec<usize> = tags
        .iter()
        .map(|&tag| match counts.get_mut(slot(tag)) {
            Some(n) => {
                *n += 1;
                *n - 1
            }
            None => 0,
        })
        .collect();
    let wanted: Vec<u32> = indices
        .iter()
        .map(|&i| tags.get(i).copied().unwrap_or(0))
        .collect();
    let alternatives = alternatives
        .iter()
        .zip(1u32..)
        .map(|(column, tag)| {
            let own: Vec<usize> = indices
                .iter()
                .zip(&wanted)
                .filter(|&(_, &t)| t == tag)
                .filter_map(|(&i, _)| within.get(i).copied())
                .collect();
            column.gather(&own, budget)
        })
        .collect::<Result<_>>()?;
    Ok(Column::Union {
        tags: wanted,
        alternatives,
    })
}

/// The error for a column of another kind than the one wanted.
#[cold]
pub(crate) fn other_kind(column: &Column, wanted: &str) -> Error {
    Error::type_mismatch(format!("expected {wanted}, decoded {}", column.kind_name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A column of every kind, inside each other: five entries.
    fn every() -> Column {
        Column::Struct {
            name: "All".into(),
            len: 5,
            fields: vec![
                (
                    "n".into(),
                    Column::Values(Scalars::I32(vec![1, 2, 3, 4, 5])),
                ),
                (
                    "pair".into(),
                    Column::Fixed {
                        len: 2,
                        values: Scalars::U8((0..10).collect()),
                    },
                ),
                (
                    "pt".into(),
                    Column::Jagged {
                        offsets: vec![0, 2, 2, 3, 3, 6],
                        values: Scalars::F32(vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]),
                    },
                ),
                (
                    "names".into(),
                    Column::List {
                        offsets: vec![0, 0, 1, 3, 3, 4],
                        items: Box::new(Column::Strings(["a", "bb", "", "dddd"].into())),
                    },
                ),
                (
                    "grid".into(),
                    Column::Array {
                        len: 2,
                        items: Box::new(Column::Strings(
                            (0..10).map(|i| format!("g{i}")).collect(),
                        )),
                    },
                ),
                (
                    "seed".into(),
                    Column::Union {
                        tags: vec![1, 2, 0, 1, 2],
                        alternatives: vec![
                            Column::Values(Scalars::F64(vec![0.5, 1.5])),
                            Column::Strings(["x", "y"].into()),
                        ],
                    },
                ),
            ],
        }
    }

    #[test]
    fn parts_put_together_are_the_whole() {
        let whole = every();
        assert!(whole.is_sound());
        for cut in 0..=5 {
            let mut joined = whole.slice(0..cut);
            assert!(joined.is_sound(), "{cut}");
            joined.append(whole.slice(cut..5)).expect("one shape");
            assert_eq!(joined, whole, "{cut}");
            assert_eq!(
                whole.bytes(&(0..cut)) + whole.bytes(&(cut..5)),
                whole.bytes(&(0..5))
            );
        }
        let mut other = Column::Strings(Strings::new());
        assert!(other.append(whole).is_err());
    }

    #[test]
    fn gathered_entries_are_the_entries_asked_for() {
        let whole = every();
        for (picked, ranges) in [
            (vec![4, 0, 4, 2], vec![4..5, 0..1, 4..5, 2..3]),
            (vec![], vec![]),
            (vec![1, 1, 3], vec![1..2, 1..2, 3..4]),
        ] {
            let got = whole.gather(&picked, &|_| Ok(())).expect("gather");
            let mut expected = whole.slice(0..0);
            for range in ranges {
                expected.append(whole.slice(range)).expect("one shape");
            }
            assert_eq!(got, expected, "{picked:?}");
        }
    }

    #[test]
    fn gathering_and_values_stop_at_the_budget() {
        use std::cell::Cell;
        let whole = every();
        let limited = |left: usize| {
            let left = Cell::new(left);
            move |n: usize| {
                let rest = left
                    .get()
                    .checked_sub(n)
                    .ok_or_else(|| Error::limit_exceeded("budget"))?;
                left.set(rest);
                Ok(())
            }
        };
        let many = vec![4; 1000];
        assert!(whole.gather(&many, &limited(4000)).is_err());
        assert!(whole.gather(&many, &limited(10_000_000)).is_ok());
        assert!(whole.clone().into_values(&limited(100)).is_err());
        assert!(whole.into_values(&limited(100_000)).is_ok());
    }

    /// Records made values are counted before they are made: the entries,
    /// each object with its class name, each member with its name.
    #[test]
    fn records_are_counted_with_their_names() {
        let spent = std::cell::RefCell::new(Vec::new());
        let records = Column::Struct {
            name: "Rec".into(),
            len: 2,
            fields: vec![("x".into(), Column::Values(Scalars::I32(vec![1, 2])))],
        };
        let budget = |n: usize| {
            spent.borrow_mut().push(n);
            Ok(())
        };
        assert_eq!(records.into_values(&budget).expect("values").len(), 2);
        let value = size_of::<Value>();
        assert_eq!(
            *spent.borrow(),
            [
                2 * value,
                2 * (size_of::<DynObject>() + 3),
                2 * (size_of::<(std::sync::Arc<str>, Value)>() + 1),
                2 * value,
            ]
        );
    }

    #[test]
    fn values_are_what_the_columns_hold() {
        let values = every().values();
        let entry = |i: usize| values[i].as_object().expect("an object");
        assert_eq!(entry(0).class(), "All");
        assert_eq!(entry(4).get("n"), Some(&Value::I32(5)));
        assert_eq!(entry(1).get("pair"), Some(&vec![2u8, 3].into()));
        assert_eq!(
            entry(1).get("pt"),
            Some(&Value::Array(Scalars::F32(vec![])))
        );
        assert_eq!(
            entry(2).get("names"),
            Some(&Value::List(vec!["bb".into(), "".into()]))
        );
        assert_eq!(entry(0).get("seed"), Some(&Value::F64(0.5)));
        assert_eq!(entry(2).get("seed"), Some(&Value::Null));
        assert_eq!(entry(4).get("seed"), Some(&Value::String("y".into())));
        // A base class is a part of the object, not a member.
        let derived = Column::Struct {
            name: "Derived".into(),
            len: 1,
            fields: vec![(
                ":_0".into(),
                Column::Struct {
                    name: "Base".into(),
                    len: 1,
                    fields: vec![("x".into(), Column::Values(Scalars::I8(vec![3])))],
                },
            )],
        };
        let values = derived.values();
        let object = values[0].as_object().expect("an object");
        assert_eq!(object.bases().len(), 1);
        assert_eq!(object.bases()[0].class(), "Base");
    }

    #[test]
    fn unsound_columns_are_seen() {
        let jagged = |offsets: Vec<usize>| Column::Jagged {
            offsets,
            values: Scalars::I8(vec![1, 2, 3]),
        };
        assert!(jagged(vec![0, 1, 3]).is_sound());
        for bad in [vec![], vec![1, 3], vec![0, 2, 1, 3], vec![0, 2], vec![0, 4]] {
            assert!(!jagged(bad).is_sound());
        }
        let union = |tags: Vec<u32>| Column::Union {
            tags,
            alternatives: vec![Column::Values(Scalars::I8(vec![1, 2]))],
        };
        assert!(union(vec![1, 0, 1]).is_sound());
        for bad in [vec![1], vec![1, 2, 1], vec![1, 1, 1]] {
            assert!(!union(bad).is_sound());
        }
        let fields = Column::Struct {
            name: String::new(),
            len: 2,
            fields: vec![("a".into(), Column::Values(Scalars::I8(vec![1])))],
        };
        assert!(!fields.is_sound());
        let fixed = |len| Column::Fixed {
            len,
            values: Scalars::I8(vec![1, 2, 3]),
        };
        assert!(fixed(3).is_sound() && !fixed(2).is_sound() && !fixed(0).is_sound());
        // Arrays of items that are not a whole number of arrays.
        let arrays = |n: usize| Column::Array {
            len: 2,
            items: Box::new(Column::Values(Scalars::I8(vec![1; n]))),
        };
        assert!(arrays(4).is_sound() && !arrays(3).is_sound());
        // An unsound column has no entry to give.
        let short = Column::Struct {
            name: "R".into(),
            len: 2,
            fields: vec![("a".into(), Column::Values(Scalars::I8(vec![1])))],
        };
        assert_eq!(short.get(0), None);
    }

    /// Columns of objects join, and records and variants only of as many
    /// fields or alternatives.
    #[test]
    fn columns_join_only_of_one_shape() {
        let mut objects = Column::Objects(vec![Value::I32(1)]);
        objects
            .append(Column::Objects(vec![Value::I32(2)]))
            .expect("objects");
        assert_eq!(objects, Column::Objects(vec![Value::I32(1), Value::I32(2)]));
        let record = |fields: usize| Column::Struct {
            name: "R".into(),
            len: 1,
            fields: (0..fields)
                .map(|i| (format!("f{i}"), Column::Values(Scalars::I8(vec![1]))))
                .collect(),
        };
        assert!(record(1).append(record(2)).is_err());
        assert!(record(2).append(record(1)).is_err());
        let variant = |alternatives: usize| Column::Union {
            tags: vec![1],
            alternatives: (0..alternatives)
                .map(|i| Column::Values(Scalars::I8(if i == 0 { vec![1] } else { vec![] })))
                .collect(),
        };
        assert!(variant(1).append(variant(2)).is_err());
        assert!(variant(2).append(variant(1)).is_err());
    }

    /// What gathering counts against the budget: the offsets and items of
    /// lists, each string and each object with what it holds.
    #[test]
    fn gathering_counts_what_it_copies() {
        let spent = std::cell::RefCell::new(Vec::new());
        let budget = |n: usize| {
            spent.borrow_mut().push(n);
            Ok(())
        };
        let jagged = Column::Jagged {
            offsets: vec![0, 2, 5],
            values: Scalars::F32(vec![0.0; 5]),
        };
        jagged.gather(&[1], &budget).expect("gather");
        // One entry of three items.
        assert_eq!(*spent.borrow(), [(1 + 3) * size_of::<usize>()]);
        spent.borrow_mut().clear();
        let strings = Column::Strings(["abc"].into());
        strings.gather(&[0], &budget).expect("gather");
        assert_eq!(*spent.borrow(), [size_of::<String>() + 3]);
        spent.borrow_mut().clear();
        let value = Value::I32(7);
        let weight = streamer::weight(&value).bytes;
        assert!(weight > 0);
        Column::Objects(vec![value])
            .gather(&[0], &budget)
            .expect("gather");
        assert_eq!(*spent.borrow(), [size_of::<Value>() + weight]);
    }

    /// The bytes entries take: of arrays, their values; of variants, a tag
    /// each and what they hold.
    #[test]
    fn bytes_are_counted_by_entry() {
        let fixed = Column::Fixed {
            len: 3,
            values: Scalars::F64(vec![0.0; 9]),
        };
        assert_eq!(fixed.bytes(&(0..2)), 2 * 3 * 8);
        let variant = Column::Union {
            tags: vec![1, 2],
            alternatives: vec![
                Column::Values(Scalars::F64(vec![0.5])),
                Column::Strings(["xy"].into()),
            ],
        };
        // Tags, a number, and a string of two bytes after its length.
        assert_eq!(variant.bytes(&(0..2)), 12 * 2 + 8 + (5 + 2));
    }
}
