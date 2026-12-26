//! Columns: what reading a branch of a tree or a field of an `RNTuple`
//! produces, and what writing one takes.
//!
//! Reading untyped gives a [`Column`]. Reading typed picks the Rust type at
//! compile time ([`ColumnType`]: a [`NativeType`] such as `f32`, a fixed
//! array `[T; N]`, `Vec<T>`, or `String`) and checks once, when the
//! branch is opened, that it matches what the branch holds.

use core::fmt;

use crate::core::error::{Error, Result};
use crate::element::Element;
pub use crate::streamer::info::Scalar;
pub use crate::streamer::value::Scalars;

mod batch;
mod layout;
mod ops;
mod strings;

pub use batch::Batch;
pub(crate) use layout::Interpretation;
pub(crate) use ops::{budget_of, other_kind};
pub use strings::Strings;

/// The type of a field: what a row holds under one name, to any depth. It
/// is what a typed row describes itself with, and what columns given at
/// run time are checked against.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum FieldType {
    /// A number or a `bool`.
    Scalar(Scalar),
    /// A string (`std::string`).
    String,
    /// So many of one type (`std::array<T, N>`).
    Array {
        /// How many.
        len: usize,
        /// Of what.
        item: Box<FieldType>,
    },
    /// Any number of one type (`std::vector<T>`).
    Vec(Box<FieldType>),
    /// None or one (`std::optional<T>`).
    Optional(Box<FieldType>),
    /// None or one, owned through a pointer (`std::unique_ptr<T>`): an
    /// [`Owned<T>`]. Its column is an [`Optional`](Self::Optional)'s.
    /// Written to `RNTuple`s only.
    Owned(Box<FieldType>),
    /// A number or a `bool` that threads load and store whole
    /// (`std::atomic<T>`): `AtomicI32`, … Its column is the number's.
    /// Written to `RNTuple`s only.
    Atomic(Scalar),
    /// So many bits (`std::bitset<N>`): a [`Bitset<N>`]. Its column is
    /// [`Column::Fixed`] of `N` `bool`s each, bit 0 first. Written to
    /// `RNTuple`s only.
    Bitset(usize),
    /// A set (`std::set<T>`, or `std::unordered_set<T>` when not ordered).
    Set {
        /// Of what.
        item: Box<FieldType>,
        /// Whether its items are kept in order.
        ordered: bool,
    },
    /// A map (`std::map<K, V>`, or `std::unordered_map<K, V>`).
    Map {
        /// From what.
        key: Box<FieldType>,
        /// To what.
        value: Box<FieldType>,
        /// Whether its keys are kept in order.
        ordered: bool,
    },
    /// Several types side by side, without names (`std::pair`,
    /// `std::tuple`).
    Tuple(Vec<FieldType>),
    /// A record: a struct of named members, or a class.
    Record(Record),
    /// One of several types (`std::variant`).
    Variant(Vec<FieldType>),
    /// An object decoded by its class's description: read, not written.
    Any,
}

/// `N` bits (`std::bitset<N>`): bit `i` is `self.0[i]`. A row's field
/// of this type is written as a `std::bitset<N>`, where `[bool; N]` is a
/// `std::array<bool, N>`; either reads both.
///
/// ```
/// use std::sync::atomic::AtomicU32;
/// use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, Root, WriteOptions};
/// use rhizoid_io::columnar::{Bitset, Owned};
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-bitset-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("hits.root");
///
/// // std::atomic<std::uint32_t>, std::bitset<70>, std::unique_ptr<float>.
/// #[derive(Root)]
/// struct Hit {
///     seen: AtomicU32,
///     wires: Bitset<70>,
///     time: Owned<f32>,
/// }
///
/// let mut wires = [false; 70];
/// wires[69] = true;
/// let f = FileWriter::create(&path, WriteOptions::new())?;
/// let mut w = f.rntuple::<Hit>("hits", RNTupleOptions::new())?;
/// w.fill(Hit { seen: AtomicU32::new(2), wires: Bitset(wires), time: Owned(None) })?;
/// w.finish()?;
/// f.finish()?;
///
/// let ntuple = File::open(&path, ReadOptions::new())?.rntuple("hits")?;
/// let hit = ntuple.rows::<Hit>()?.next().expect("one hit")?;
/// assert_eq!((hit.wires, hit.time), (Bitset(wires), Owned(None)));
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Bitset<const N: usize>(pub [bool; N]);

impl<const N: usize> Default for Bitset<N> {
    fn default() -> Self {
        Self([false; N])
    }
}

/// None or one `T`, owned through a pointer (`std::unique_ptr<T>`): `None`
/// is a null pointer. A row's field of this type is written as a
/// `std::unique_ptr<T>`, where an `Option<T>` is a `std::optional<T>`;
/// either reads both.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Owned<T>(pub Option<Box<T>>);

impl<T> Default for Owned<T> {
    fn default() -> Self {
        Self(None)
    }
}

/// A record type: a struct of named members, or a class.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub(crate) name: String,
    /// The class version.
    pub(crate) version: i16,
    pub(crate) members: Vec<Member>,
}

/// What a member of a record is to its class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// The part of a base class.
    Base,
    Member,
    /// A string that is a `std::string`, not a `TString`.
    StdString,
    /// An `int` counting the arrays that name it.
    Counter,
}

/// A member of a [`Record`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Member {
    pub(crate) name: String,
    pub(crate) role: Role,
    pub(crate) ty: FieldType,
    /// For an array counted by another member (`//[fN]`), or in a tree by
    /// a branch: its name.
    pub(crate) count: Option<String>,
    /// Other names it is read from.
    pub(crate) aliases: Vec<String>,
    /// Whether what is read may lack it.
    pub(crate) default: bool,
}

impl Record {
    /// A record type named `name`, with no member yet.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: 1,
            members: Vec::new(),
        }
    }

    /// The same, a class of this version. The default is 1.
    #[must_use]
    pub fn version(mut self, version: i16) -> Self {
        self.version = version;
        self
    }

    fn push(mut self, name: impl Into<String>, role: Role, ty: FieldType) -> Self {
        self.members.push(Member {
            name: name.into(),
            role,
            ty,
            count: None,
            aliases: Vec::new(),
            default: false,
        });
        self
    }

    /// The same, the last member read also from these names, and left out
    /// where there is none of them, if `default`. Not part of the API.
    #[doc(hidden)]
    #[must_use]
    pub fn also(mut self, aliases: &[&str], default: bool) -> Self {
        if let Some(member) = self.members.last_mut() {
            member.aliases = aliases.iter().map(|&a| a.to_owned()).collect();
            member.default = default;
        }
        self
    }

    /// The same, with one more member.
    #[must_use]
    pub fn member(self, name: impl Into<String>, ty: FieldType) -> Self {
        self.push(name, Role::Member, ty)
    }

    /// The same, with one more base class, of the record type `ty`.
    #[must_use]
    pub fn base(self, ty: FieldType) -> Self {
        let n = self.members.iter().filter(|m| m.role == Role::Base).count();
        self.push(format!(":_{n}"), Role::Base, ty)
    }

    /// The same, with one more string, a `std::string` where the class
    /// would have a `TString`.
    #[must_use]
    pub fn std_string(self, name: impl Into<String>) -> Self {
        self.push(name, Role::StdString, FieldType::String)
    }

    /// The same, with one more `int`, counting the arrays that name it.
    #[must_use]
    pub fn counter(self, name: impl Into<String>) -> Self {
        self.push(name, Role::Counter, FieldType::Scalar(Scalar::I32))
    }

    /// The same, with one more array, of as many values as `count` says.
    #[must_use]
    pub fn counted(
        mut self,
        name: impl Into<String>,
        ty: FieldType,
        count: impl Into<String>,
    ) -> Self {
        self = self.push(name, Role::Member, ty);
        if let Some(member) = self.members.last_mut() {
            member.count = Some(count.into());
        }
        self
    }

    /// The record's name: its class, for a class.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The members' names and types, base classes included.
    pub fn members(&self) -> impl Iterator<Item = (&str, &FieldType)> {
        self.members.iter().map(|m| (m.name.as_str(), &m.ty))
    }
}

impl FieldType {
    /// Whether a column of it is flat: numbers, strings, and arrays of
    /// numbers of any or a fixed length.
    pub(crate) fn is_flat(&self) -> bool {
        match self {
            Self::Scalar(_) | Self::Atomic(_) | Self::Bitset(_) | Self::String => true,
            Self::Array { item, .. } => matches!(**item, Self::Scalar(_)),
            Self::Vec(item) => match &**item {
                Self::Scalar(_) | Self::Atomic(_) | Self::Bitset(_) => true,
                Self::Array { item, .. } => matches!(**item, Self::Scalar(_)),
                _ => false,
            },
            _ => false,
        }
    }

    /// How many lists deep it is.
    pub(crate) fn levels(&self) -> usize {
        match self {
            Self::Vec(item) | Self::Set { item, .. } | Self::Optional(item) | Self::Owned(item) => {
                1 + item.levels()
            }
            Self::Map { .. } => 1,
            Self::Array { item, .. } => item.levels(),
            _ => 0,
        }
    }

    /// Whether a branch or field laid out like this can be read as it.
    pub(crate) fn reads(&self, i: &Interpretation) -> bool {
        let same = |a: &Self, b: Scalar| matches!(a, Self::Scalar(s) if widens(b, *s));
        match (self, i) {
            (Self::Scalar(_), Interpretation::Primitive(s)) => same(self, *s),
            (Self::Atomic(item), Interpretation::Primitive(s)) => widens(*s, *item),
            (Self::Bitset(len), Interpretation::FixedArray { scalar, len: n }) => {
                len == n && *scalar == Scalar::Bool
            }
            (Self::String, Interpretation::Strings)
            | (Self::Any, Interpretation::Objects { .. }) => true,
            (Self::Array { len, item }, Interpretation::FixedArray { scalar, len: n }) => {
                len == n && same(item, *scalar)
            }
            (Self::Vec(item), Interpretation::Jagged { scalar, inner }) => match &**item {
                Self::Array { len, item } => len == inner && same(item, *scalar),
                item => same(item, *scalar),
            },
            // A value that every entry has, read as one they may not have.
            (Self::Optional(item) | Self::Owned(item), i) if item.reads(i) => true,
            (
                Self::Optional(item) | Self::Owned(item) | Self::Set { item, .. },
                Interpretation::Jagged { scalar, .. },
            ) => same(item, *scalar),
            // A list of arrays is flat in a tree, and nested in an RNTuple.
            (Self::Vec(item), Interpretation::Objects { .. }) => !matches!(**item, Self::Scalar(_)),
            (ty, Interpretation::Objects { .. }) => !ty.is_flat(),
            _ => false,
        }
    }
}

/// As Rust names the type.
impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, items: &[Self]| {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{item}")?;
            }
            Ok(())
        };
        match self {
            Self::Scalar(s) => f.write_str(scalar_name(*s)),
            Self::String => f.write_str("String"),
            Self::Array { len, item } => write!(f, "[{item}; {len}]"),
            Self::Vec(item) => write!(f, "Vec<{item}>"),
            Self::Optional(item) => write!(f, "Option<{item}>"),
            Self::Owned(item) => write!(f, "Owned<{item}>"),
            Self::Atomic(s) => match decoded(*s) {
                // Rust has no atomic float.
                s @ (Scalar::F32 | Scalar::F64) => write!(f, "Atomic<{}>", scalar_name(s)),
                Scalar::Bool => f.write_str("AtomicBool"),
                s => write!(f, "Atomic{}", scalar_name(s).to_uppercase()),
            },
            Self::Bitset(len) => write!(f, "Bitset<{len}>"),
            Self::Set { item, ordered } => {
                write!(
                    f,
                    "{}<{item}>",
                    if *ordered { "BTreeSet" } else { "HashSet" }
                )
            }
            Self::Map {
                key,
                value,
                ordered,
            } => write!(
                f,
                "{}<{key}, {value}>",
                if *ordered { "BTreeMap" } else { "HashMap" }
            ),
            Self::Tuple(items) => {
                f.write_str("(")?;
                list(f, items)?;
                f.write_str(")")
            }
            Self::Record(record) => f.write_str(&record.name),
            Self::Variant(items) => {
                f.write_str("a variant of ")?;
                list(f, items)
            }
            Self::Any => f.write_str("Value"),
        }
    }
}

impl FieldType {
    /// The type of a Rust type, as the fields of a row have.
    ///
    /// ```
    /// use rhizoid_io::columnar::{FieldType, Scalar};
    ///
    /// assert_eq!(FieldType::of::<f32>(), FieldType::Scalar(Scalar::F32));
    /// assert_eq!(FieldType::of::<Vec<f32>>().to_string(), "Vec<f32>");
    /// ```
    pub fn of<T: Element>() -> Self {
        T::field_type()
    }
}

/// The entries as a column: numbers as they are, anything else as a row
/// would hold it.
///
/// ```
/// use rhizoid_io::columnar::Column;
///
/// let pt = Column::from(vec![vec![41.5_f32, 20.25], vec![]]);
/// assert_eq!(pt.len(), 2);
/// ```
impl<T: Element> From<Vec<T>> for Column {
    fn from(entries: Vec<T>) -> Self {
        T::into_column(entries)
    }
}

impl<T: NativeType + Element> From<JaggedVec<T>> for Column {
    fn from(entries: JaggedVec<T>) -> Self {
        let (offsets, values) = entries.into_parts();
        match T::into_column(values) {
            Self::Values(values) => Self::Jagged { offsets, values },
            items => Self::List {
                offsets,
                items: Box::new(items),
            },
        }
    }
}

impl From<Scalars> for Column {
    fn from(values: Scalars) -> Self {
        Self::Values(values)
    }
}

impl From<Strings> for Column {
    fn from(strings: Strings) -> Self {
        Self::Strings(strings)
    }
}

impl TryFrom<&Column> for FieldType {
    type Error = Error;

    /// The type a column is written as: of records without a name whose
    /// fields are `_0`, `_1`, …, a tuple.
    ///
    /// # Errors
    ///
    /// `Unsupported` for a column of values decoded one by one, which have
    /// no type of their own.
    fn try_from(column: &Column) -> Result<Self> {
        let boxed = |items: &Column| Self::try_from(items).map(Box::new);
        Ok(match column {
            Column::Values(a) => Self::Scalar(a.scalar()),
            Column::Fixed { len, values } => Self::Array {
                len: *len,
                item: Box::new(Self::Scalar(values.scalar())),
            },
            Column::Jagged { values, .. } => Self::Vec(Box::new(Self::Scalar(values.scalar()))),
            Column::Strings(_) => Self::String,
            Column::List { items, .. } => Self::Vec(boxed(items)?),
            Column::Array { len, items } => Self::Array {
                len: *len,
                item: boxed(items)?,
            },
            Column::Struct { name, fields, .. } => {
                let tuple = name.is_empty()
                    && fields
                        .iter()
                        .enumerate()
                        .all(|(i, (field, _))| *field == format!("_{i}"));
                if tuple {
                    let items = fields.iter().map(|(_, c)| Self::try_from(c));
                    return Ok(Self::Tuple(items.collect::<Result<_>>()?));
                }
                let mut record = Record::new(name.as_str());
                for (field, c) in fields {
                    let ty = Self::try_from(c)?;
                    record = if field.starts_with(":_") {
                        record.base(ty)
                    } else {
                        record.member(field.as_str(), ty)
                    };
                }
                Self::Record(record)
            }
            Column::Union { alternatives, .. } => Self::Variant(
                alternatives
                    .iter()
                    .map(Self::try_from)
                    .collect::<Result<_>>()?,
            ),
            Column::Objects(_) => {
                return Err(Error::unsupported(
                    "a column of values has no type to write them as",
                ));
            }
        })
    }
}

/// The type values are decoded to (`Double32_t` → `f64`, `Float16_t` → `f32`).
pub(crate) fn decoded(s: Scalar) -> Scalar {
    match s {
        Scalar::Double32(_) => Scalar::F64,
        Scalar::Float16(_) => Scalar::F32,
        s => s,
    }
}

/// Whether every value of `from` is one of `to`, as `From` is implemented
/// for Rust's numbers.
pub(crate) fn widens(from: Scalar, to: Scalar) -> bool {
    use Scalar::{F32, F64, I8, I16, I32, I64, U8, U16, U32, U64};
    let (from, to) = (decoded(from), decoded(to));
    from == to
        || match from {
            U8 => matches!(to, U16 | U32 | U64 | I16 | I32 | I64 | F32 | F64),
            I8 => matches!(to, I16 | I32 | I64 | F32 | F64),
            U16 => matches!(to, U32 | U64 | I32 | I64 | F32 | F64),
            I16 => matches!(to, I32 | I64 | F32 | F64),
            U32 => matches!(to, U64 | I64 | F64),
            I32 => matches!(to, I64 | F64),
            F32 => to == F64,
            _ => false,
        }
}

fn scalar_name(s: Scalar) -> &'static str {
    match decoded(s) {
        Scalar::Bool => "bool",
        Scalar::I8 => "i8",
        Scalar::U8 => "u8",
        Scalar::I16 => "i16",
        Scalar::U16 => "u16",
        Scalar::I32 => "i32",
        Scalar::U32 => "u32",
        Scalar::I64 => "i64",
        Scalar::U64 => "u64",
        Scalar::F32 => "f32",
        _ => "f64",
    }
}

/// The values of a branch over a range of entries.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Column {
    /// One value per entry.
    Values(Scalars),
    /// `len` values per entry, back to back.
    Fixed {
        /// Values per entry.
        len: usize,
        /// The values.
        values: Scalars,
    },
    /// Entry `i` holds `values[offsets[i]..offsets[i + 1]]`.
    Jagged {
        /// `entries + 1` offsets into `values`, starting at 0.
        offsets: Vec<usize>,
        /// The values.
        values: Scalars,
    },
    /// One string per entry.
    Strings(Strings),
    /// One decoded value per entry.
    Objects(Vec<crate::Value>),
    /// Entry `i` holds items `offsets[i]..offsets[i + 1]` of a column of
    /// any kind: collections of strings, of records, of collections.
    List {
        /// `entries + 1` offsets into `items`, starting at 0.
        offsets: Vec<usize>,
        /// The items of every entry, back to back.
        items: Box<Column>,
    },
    /// `len` items per entry, of a column of any kind.
    Array {
        /// Items per entry.
        len: usize,
        /// The items of every entry, back to back.
        items: Box<Column>,
    },
    /// One record per entry: a column for each of its fields, all of as
    /// many entries.
    Struct {
        /// The record's type, as the file names it; may be empty.
        name: String,
        /// The number of entries.
        len: usize,
        /// The fields, by name, in order. Those of a base class are a
        /// record of their own, named `:_0`, `:_1`, …
        fields: Vec<(String, Column)>,
    },
    /// One of several alternatives per entry.
    Union {
        /// For each entry, which alternative it holds, counted from 1; 0
        /// is an entry that holds nothing.
        tags: Vec<u32>,
        /// A column for each alternative, holding in order the entries
        /// that picked it.
        alternatives: Vec<Column>,
    },
}

impl Column {
    /// The number of entries.
    pub fn len(&self) -> usize {
        match self {
            Self::Values(a) => a.len(),
            Self::Fixed { len, values } => values.len().checked_div(*len).unwrap_or(0),
            Self::Jagged { offsets, .. } | Self::List { offsets, .. } => {
                offsets.len().saturating_sub(1)
            }
            Self::Strings(s) => s.len(),
            Self::Objects(v) => v.len(),
            Self::Array { len, items } => items.len().checked_div(*len).unwrap_or(0),
            Self::Struct { len, .. } => *len,
            Self::Union { tags, .. } => tags.len(),
        }
    }

    /// What kind of column it is, for messages.
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::Values(a) | Self::Fixed { values: a, .. } | Self::Jagged { values: a, .. } => {
                a.type_name()
            }
            Self::Strings(_) => "strings",
            Self::Objects(_) => "objects",
            Self::List { .. } => "lists",
            Self::Array { .. } => "arrays",
            Self::Struct { .. } => "records",
            Self::Union { .. } => "variants",
        }
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The type to ask for to read it, or what kind of column it is.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Values(a) => scalar_name(a.scalar()).to_owned(),
            Self::Fixed { len, values } => format!("[{}; {len}]", scalar_name(values.scalar())),
            Self::Jagged { values, .. } => format!("Vec<{}>", scalar_name(values.scalar())),
            Self::Strings(_) => "String".to_owned(),
            other => other.kind_name().to_owned(),
        }
    }

    /// How many lists deep it is.
    pub(crate) fn levels(&self) -> usize {
        match self {
            Self::Jagged { .. } => 1,
            Self::List { items, .. } => 1 + items.levels(),
            Self::Array { items, .. } => items.levels(),
            _ => 0,
        }
    }
}

/// Variable-length entries, stored flat: entry `i` is
/// `values[offsets[i]..offsets[i + 1]]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JaggedVec<T> {
    offsets: Vec<usize>,
    values: Vec<T>,
}

impl<T> JaggedVec<T> {
    pub(crate) fn from_parts(offsets: Vec<usize>, values: Vec<T>) -> Result<Self> {
        let ok = offsets.first() == Some(&0)
            && offsets.last() == Some(&values.len())
            && offsets.is_sorted();
        if ok {
            Ok(Self { offsets, values })
        } else {
            Err(Error::malformed("inconsistent jagged offsets"))
        }
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entry `i`.
    pub fn get(&self, i: usize) -> Option<&[T]> {
        let (&a, &b) = (self.offsets.get(i)?, self.offsets.get(i + 1)?);
        self.values.get(a..b)
    }

    /// The entries, in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[T]> + '_ {
        self.offsets.windows(2).map(|w| match w {
            [a, b] => self.values.get(*a..*b).unwrap_or_default(),
            _ => &[],
        })
    }

    /// Every value, all entries back to back.
    pub fn values(&self) -> &[T] {
        &self.values
    }

    /// The `len() + 1` entry boundaries.
    pub fn offsets(&self) -> &[usize] {
        &self.offsets
    }

    /// The offsets and the values.
    pub fn into_parts(self) -> (Vec<usize>, Vec<T>) {
        (self.offsets, self.values)
    }
}

impl<'a, T> IntoIterator for &'a JaggedVec<T> {
    type Item = &'a [T];
    type IntoIter = Box<dyn ExactSizeIterator<Item = &'a [T]> + 'a>;
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A primitive type a column can hold. Sealed.
#[diagnostic::on_unimplemented(
    message = "a column cannot be read as `{Self}`",
    note = "it can as a number, `bool`, `String`, `[T; N]`, `Value`, and `Vec<T>` for lists of numbers; lists of anything else read as `Value`, or in rows (`rows_of`)"
)]
pub trait NativeType: sealed::Sealed + Copy + 'static {
    /// The on-disk type it reads.
    const SCALAR: Scalar;
    #[doc(hidden)]
    fn from_array(a: Scalars) -> Option<Vec<Self>>;
    /// Appends the value as stored (big-endian).
    #[doc(hidden)]
    fn put_be(self, out: &mut Vec<u8>);
}

macro_rules! native {
    ($($t:ty => $v:ident from $($narrow:ident),*;)*) => {$(
        impl sealed::Sealed for $t {}
        impl NativeType for $t {
            const SCALAR: Scalar = Scalar::$v;
            fn from_array(a: Scalars) -> Option<Vec<Self>> {
                match a {
                    Scalars::$v(v) => Some(v),
                    $(Scalars::$narrow(v) => Some(v.into_iter().map(<$t>::from).collect()),)*
                    _ => None,
                }
            }
            fn put_be(self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_be_bytes());
            }
        }
    )*};
}
// The types each also reads, as `widens` says.
native!(
    i8 => I8 from;
    u8 => U8 from;
    i16 => I16 from I8, U8;
    u16 => U16 from U8;
    i32 => I32 from I8, U8, I16, U16;
    u32 => U32 from U8, U16;
    i64 => I64 from I8, U8, I16, U16, I32, U32;
    u64 => U64 from U8, U16, U32;
    f32 => F32 from I8, U8, I16, U16;
    f64 => F64 from I8, U8, I16, U16, I32, U32, F32;
);

impl sealed::Sealed for bool {}
impl NativeType for bool {
    const SCALAR: Scalar = Scalar::Bool;
    fn from_array(a: Scalars) -> Option<Vec<Self>> {
        match a {
            Scalars::Bool(v) => Some(v),
            _ => None,
        }
    }
    fn put_be(self, out: &mut Vec<u8>) {
        out.push(u8::from(self));
    }
}

/// What a branch can be read as. Sealed; implemented for every
/// [`NativeType`], `[T; N]`, `Vec<T>`, `String`, and
/// [`Value`](crate::Value) for branches of objects.
///
/// It is what one entry holds, and a read returns the [`Output`](Self::Output)
/// of many: a `Vec<f32>` for `f32`. Lists come back flat, as a [`JaggedVec`],
/// one slice for each entry: `tree.column::<Vec<f32>>(…)` reads a
/// `JaggedVec<f32>`.
///
/// A number reads as any type that holds all its values, too: an `i32` as an
/// `i64` or an `f64`, and not as an `f32`.
#[diagnostic::on_unimplemented(
    message = "a column cannot be read as `{Self}`",
    note = "it can as a number, `bool`, `String`, `[T; N]`, `Value`, and `Vec<T>` for lists of numbers; lists of anything else read as `Value`, or in rows (`rows_of`)"
)]
pub trait ColumnType: sealed::Sealed {
    /// What a read returns.
    type Output;
    #[doc(hidden)]
    fn accepts(i: &Interpretation) -> bool;
    #[doc(hidden)]
    fn describe() -> String;
    #[doc(hidden)]
    fn from_column(c: Column) -> Result<Self::Output>;
    /// Whether it is read from values, not from columns.
    #[doc(hidden)]
    const VALUES: bool = false;
}

/// Several types read at once: a tuple of up to 16 [`ColumnType`]s, as
/// `tree.read_columns::<(f32, Vec<f32>)>(["MET_pt", "Muon_pt"], ..)`
/// takes. Sealed.
///
/// It gives a column for each type. [`Tree::rows_of`](crate::Tree::rows_of)
/// takes the same tuple, and gives a row for each entry.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a tuple of column types",
    note = "one column is `(T,)`; each is a number, `bool`, `String`, `[T; N]`, `Value`, or `Vec<T>` for lists of numbers"
)]
pub trait ColumnTypes: sealed::Sealed {
    /// As many names: `[&str; N]` for a tuple of `N`.
    type Names<'n>: AsRef<[&'n str]> + Copy;
    /// What reading returns: a tuple of what each type gives.
    type Output;
    #[doc(hidden)]
    fn each() -> Vec<Each>;
    #[doc(hidden)]
    fn from_columns(columns: Vec<Column>) -> Result<Self::Output>;
}

/// What a type accepts, its name, and whether it is read from values.
#[doc(hidden)]
pub type Each = (fn(&Interpretation) -> bool, String, bool);

macro_rules! column_types {
    ($(($($t:ident $i:tt),+))*) => {$(
        impl<$($t: ColumnType),+> sealed::Sealed for ($($t,)+) {}
        impl<$($t: ColumnType),+> ColumnTypes for ($($t,)+) {
            type Names<'n> = [&'n str; [$($i),+].len()];
            type Output = ($($t::Output,)+);
            fn each() -> Vec<Each> {
                vec![$(($t::accepts, $t::describe(), $t::VALUES)),+]
            }
            fn from_columns(columns: Vec<Column>) -> Result<Self::Output> {
                let mut columns = columns.into_iter();
                Ok(($(
                    $t::from_column(
                        columns
                            .next()
                            .ok_or_else(|| Error::malformed("fewer columns than types"))?,
                    )?,
                )+))
            }
        }
    )*};
}

column_types!(
    (A 0)
    (A 0, B 1)
    (A 0, B 1, C 2)
    (A 0, B 1, C 2, D 3)
    (A 0, B 1, C 2, D 3, E 4)
    (A 0, B 1, C 2, D 3, E 4, F 5)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12, N 13)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12, N 13, O 14)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12, N 13, O 14, P 15)
);

/// The error for a column of another type than the one wanted.
#[cold]
fn mismatch(found: &str, wanted: &str) -> Error {
    Error::type_mismatch(format!("the column holds {found}, not {wanted}"))
}

/// The values as `T`, or the error that they are of the type named.
fn values_as<T: NativeType>(values: Scalars, found: &str, wanted: &str) -> Result<Vec<T>> {
    T::from_array(values).ok_or_else(|| mismatch(found, wanted))
}

impl<T: NativeType> ColumnType for T {
    type Output = Vec<T>;
    fn accepts(i: &Interpretation) -> bool {
        matches!(i, Interpretation::Primitive(s) if widens(*s, T::SCALAR))
    }
    fn describe() -> String {
        scalar_name(T::SCALAR).to_owned()
    }
    fn from_column(c: Column) -> Result<Vec<T>> {
        match c {
            Column::Values(a) => {
                let found = scalar_name(a.scalar());
                values_as(a, found, scalar_name(T::SCALAR))
            }
            c => Err(mismatch(&c.describe(), &Self::describe())),
        }
    }
}

impl<T: NativeType, const N: usize> sealed::Sealed for [T; N] {}
impl<T: NativeType, const N: usize> ColumnType for [T; N] {
    type Output = Vec<[T; N]>;
    fn accepts(i: &Interpretation) -> bool {
        matches!(i, Interpretation::FixedArray { scalar, len } if widens(*scalar, T::SCALAR) && *len == N)
    }
    fn describe() -> String {
        format!("[{}; {N}]", scalar_name(T::SCALAR))
    }
    fn from_column(c: Column) -> Result<Vec<[T; N]>> {
        match c {
            Column::Fixed { len, values } if len == N => {
                let found = scalar_name(values.scalar());
                let v = values_as::<T>(values, &format!("[{found}; {N}]"), &Self::describe())?;
                Ok(v.as_chunks::<N>().0.to_vec())
            }
            c => Err(mismatch(&c.describe(), &Self::describe())),
        }
    }
}

impl<T: NativeType> sealed::Sealed for Vec<T> {}
impl<T: NativeType> ColumnType for Vec<T> {
    type Output = JaggedVec<T>;
    fn accepts(i: &Interpretation) -> bool {
        matches!(i, Interpretation::Jagged { scalar, .. } if widens(*scalar, T::SCALAR))
    }
    fn describe() -> String {
        format!("Vec<{}>", scalar_name(T::SCALAR))
    }
    fn from_column(c: Column) -> Result<JaggedVec<T>> {
        match c {
            Column::Jagged { offsets, values } => {
                let found = scalar_name(values.scalar());
                let v = values_as::<T>(values, &format!("Vec<{found}>"), &Self::describe())?;
                JaggedVec::from_parts(offsets, v)
            }
            c => Err(mismatch(&c.describe(), &Self::describe())),
        }
    }
}

impl sealed::Sealed for String {}
impl ColumnType for String {
    type Output = Vec<String>;
    fn accepts(i: &Interpretation) -> bool {
        matches!(i, Interpretation::Strings)
    }
    fn describe() -> String {
        "String".to_owned()
    }
    fn from_column(c: Column) -> Result<Vec<String>> {
        match c {
            Column::Strings(s) => Ok(s.iter().map(str::to_owned).collect()),
            c => Err(mismatch(&c.describe(), "String")),
        }
    }
}

impl sealed::Sealed for crate::Value {}
impl ColumnType for crate::Value {
    type Output = Vec<crate::Value>;
    const VALUES: bool = true;
    /// Any column: what each entry holds, as a value.
    fn accepts(_: &Interpretation) -> bool {
        true
    }
    fn describe() -> String {
        "Value".to_owned()
    }
    fn from_column(c: Column) -> Result<Vec<crate::Value>> {
        match c {
            Column::Objects(v) => Ok(v),
            c => c.into_values(&budget_of(crate::file::DEFAULT_READ_BUDGET)),
        }
    }
}

/// Room for `n` more values, if there is memory for them.
pub(crate) fn reserve_array(dst: &mut Scalars, n: usize) {
    macro_rules! reserve {
        ($($v:ident),*) => {
            match dst {
                $(Scalars::$v(d) => drop(d.try_reserve_exact(n)),)*
            }
        };
    }
    reserve!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64);
}

/// Appends `src` to `dst`; both must hold the same type.
pub(crate) fn extend_array(dst: &mut Scalars, src: Scalars) -> Result<()> {
    macro_rules! ext {
        ($($v:ident),*) => {
            match (dst, src) {
                $((Scalars::$v(d), Scalars::$v(s)) => { d.extend(s); Ok(()) })*
                _ => Err(Error::malformed("baskets of one branch decode to different types")),
            }
        };
    }
    ext!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every type is named as Rust names it, in messages and descriptions.
    #[test]
    fn scalars_are_named_as_rust_names_them() {
        let names: Vec<&str> = [
            Scalar::Bool,
            Scalar::I8,
            Scalar::U8,
            Scalar::I16,
            Scalar::U16,
            Scalar::I32,
            Scalar::U32,
            Scalar::I64,
            Scalar::U64,
            Scalar::F32,
            Scalar::F64,
        ]
        .into_iter()
        .map(scalar_name)
        .collect();
        assert_eq!(
            names,
            [
                "bool", "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "f32", "f64"
            ]
        );
        assert_eq!(<crate::Value as ColumnType>::describe(), "Value");
    }

    #[test]
    fn jagged_vecs_expose_their_entries() {
        let j = JaggedVec::from_parts(vec![0, 2, 2, 5], vec![1, 2, 3, 4, 5]).expect("ok");
        assert_eq!((j.len(), j.is_empty()), (3, false));
        assert_eq!(j.get(0), Some(&[1, 2][..]));
        assert_eq!(j.get(1), Some(&[][..]));
        assert_eq!(j.get(3), None);
        assert_eq!(j.iter().len(), 3);
        let rows: Vec<&[i32]> = (&j).into_iter().collect();
        assert_eq!(rows, [&[1, 2][..], &[], &[3, 4, 5]]);
        assert_eq!(
            (j.values(), j.offsets()),
            (&[1, 2, 3, 4, 5][..], &[0, 2, 2, 5][..])
        );
        assert_eq!(j.into_parts(), (vec![0, 2, 2, 5], vec![1, 2, 3, 4, 5]));
        let empty = JaggedVec::<f32>::from_parts(vec![0], Vec::new()).expect("empty");
        assert!(empty.is_empty());
    }

    #[test]
    fn columns_count_their_entries() {
        let values = Column::Values(Scalars::I32(vec![1, 2, 3]));
        let fixed = Column::Fixed {
            len: 2,
            values: Scalars::F32(vec![0.0; 6]),
        };
        let jagged = Column::Jagged {
            offsets: vec![0, 1, 1],
            values: Scalars::U8(vec![7]),
        };
        let strings = Column::Strings(["a"].into());
        let objects = Column::Objects(Vec::new());
        let degenerate = Column::Fixed {
            len: 0,
            values: Scalars::F32(Vec::new()),
        };
        let lens: Vec<usize> = [&values, &fixed, &jagged, &strings, &objects, &degenerate]
            .iter()
            .map(|c| c.len())
            .collect();
        assert_eq!(lens, [3, 3, 2, 1, 0, 0]);
        assert!(objects.is_empty() && degenerate.is_empty() && !values.is_empty());
    }

    #[test]
    fn interpretations_print_as_rust_types() {
        let cases = [
            (Interpretation::Primitive(Scalar::F32), "f32"),
            (
                Interpretation::FixedArray {
                    scalar: Scalar::I16,
                    len: 3,
                },
                "[i16; 3]",
            ),
            (
                Interpretation::Jagged {
                    scalar: Scalar::F64,
                    inner: 1,
                },
                "Vec<f64>",
            ),
            (
                Interpretation::Jagged {
                    scalar: Scalar::U8,
                    inner: 4,
                },
                "Vec<u8> (×4)",
            ),
            (Interpretation::Strings, "String"),
            (
                Interpretation::Objects {
                    class: "TLorentzVector".into(),
                },
                "Value (TLorentzVector)",
            ),
        ];
        for (i, text) in cases {
            assert_eq!(i.to_string(), text);
        }
    }

    #[test]
    fn jagged_vecs_check_their_offsets() {
        let j = JaggedVec::from_parts(vec![0, 2, 2, 3], vec![1, 2, 3]).expect("ok");
        assert_eq!(j.len(), 3);
        assert_eq!(j.get(0), Some(&[1, 2][..]));
        assert_eq!(j.get(1), Some(&[][..]));
        assert_eq!(j.iter().map(<[i32]>::len).collect::<Vec<_>>(), [2, 0, 1]);
        assert!(JaggedVec::from_parts(vec![0, 3, 2], vec![1, 2, 3]).is_err());
        // Ends right, out of order between.
        assert!(JaggedVec::from_parts(vec![0, 3, 2, 3], vec![1, 2, 3]).is_err());
        assert!(JaggedVec::<i32>::from_parts(vec![1], vec![]).is_err());
    }

    #[test]
    fn types_accept_their_interpretations() {
        assert!(f32::accepts(&Interpretation::Primitive(Scalar::F32)));
        // Wider types read all that narrower ones hold, and not the reverse.
        assert!(f64::accepts(&Interpretation::Primitive(Scalar::F32)));
        assert!(!f32::accepts(&Interpretation::Primitive(Scalar::F64)));
        assert!(!u32::accepts(&Interpretation::Primitive(Scalar::I32)));
        assert!(<[f32; 3]>::accepts(&Interpretation::FixedArray {
            scalar: Scalar::F32,
            len: 3
        }));
        assert!(!<[f32; 2]>::accepts(&Interpretation::FixedArray {
            scalar: Scalar::F32,
            len: 3
        }));
        assert!(Vec::<i32>::accepts(&Interpretation::Jagged {
            scalar: Scalar::I32,
            inner: 1
        }));
        assert!(String::accepts(&Interpretation::Strings));
        let fixed = Column::Fixed {
            len: 2,
            values: Scalars::F32(vec![1.0, 2.0, 3.0, 4.0]),
        };
        assert_eq!(
            <[f32; 2] as ColumnType>::from_column(fixed).expect("ok"),
            [[1.0, 2.0], [3.0, 4.0]]
        );
    }

    /// What `widens` says is what `from_array` does, for every two types,
    /// and what Rust's `From` does.
    #[test]
    fn numbers_widen_without_loss() {
        fn check<T: NativeType>(ones: &[Scalars]) -> usize {
            let mut read = 0;
            for one in ones {
                let widens = widens(one.scalar(), T::SCALAR);
                let values = T::from_array(one.clone());
                assert_eq!(values.is_some(), widens, "{:?}", (one, T::SCALAR));
                read += usize::from(widens);
            }
            read
        }
        let ones = [
            Scalars::Bool(vec![true]),
            Scalars::I8(vec![1]),
            Scalars::U8(vec![1]),
            Scalars::I16(vec![1]),
            Scalars::U16(vec![1]),
            Scalars::I32(vec![1]),
            Scalars::U32(vec![1]),
            Scalars::I64(vec![1]),
            Scalars::U64(vec![1]),
            Scalars::F32(vec![1.0]),
            Scalars::F64(vec![1.0]),
        ];
        let counts = [
            check::<bool>(&ones),
            check::<i8>(&ones),
            check::<u8>(&ones),
            check::<i16>(&ones),
            check::<u16>(&ones),
            check::<i32>(&ones),
            check::<u32>(&ones),
            check::<i64>(&ones),
            check::<u64>(&ones),
            check::<f32>(&ones),
            check::<f64>(&ones),
        ];
        assert_eq!(counts, [1, 1, 1, 3, 2, 5, 3, 7, 4, 5, 8]);
        assert_eq!(
            i64::from_array(Scalars::U32(vec![u32::MAX])),
            Some(vec![0xFFFF_FFFF])
        );
        assert_eq!(f64::from_array(Scalars::F32(vec![0.5])), Some(vec![0.5]));
    }

    /// Which types read as flat columns, how many lists deep they are, and
    /// that a `std::bitset` reads only as booleans of its own length.
    #[test]
    fn field_types_say_their_columns() {
        use Scalar::{Bool, F32, I32, U8};
        let boxed = Box::new;
        let array = |len, item| FieldType::Array {
            len,
            item: boxed(item),
        };
        let vec = |item| FieldType::Vec(boxed(item));
        let flat = [
            FieldType::Scalar(F32),
            FieldType::Atomic(I32),
            FieldType::Bitset(8),
            FieldType::String,
            array(3, FieldType::Scalar(F32)),
            vec(FieldType::Scalar(F32)),
            vec(FieldType::Atomic(I32)),
            vec(FieldType::Bitset(8)),
            vec(array(3, FieldType::Scalar(F32))),
        ];
        for ty in &flat {
            assert!(ty.is_flat(), "{ty}");
        }
        let nested = [
            array(3, FieldType::String),
            vec(FieldType::String),
            vec(vec(FieldType::Scalar(F32))),
            vec(array(3, FieldType::String)),
            FieldType::Optional(boxed(FieldType::Scalar(F32))),
            FieldType::Record(Record::new("R")),
        ];
        for ty in &nested {
            assert!(!ty.is_flat(), "{ty}");
        }

        let levels = [
            (FieldType::Scalar(F32), 0),
            (array(3, vec(FieldType::Scalar(F32))), 1),
            (vec(vec(FieldType::Scalar(F32))), 2),
            (vec(vec(vec(FieldType::Scalar(F32)))), 3),
            (
                FieldType::Map {
                    key: boxed(FieldType::Scalar(I32)),
                    value: boxed(vec(FieldType::Scalar(F32))),
                    ordered: true,
                },
                1,
            ),
            (
                FieldType::Set {
                    item: boxed(vec(FieldType::Scalar(F32))),
                    ordered: true,
                },
                2,
            ),
            (
                FieldType::Optional(boxed(FieldType::Owned(boxed(vec(FieldType::Scalar(F32)))))),
                3,
            ),
        ];
        for (ty, n) in &levels {
            assert_eq!(ty.levels(), *n, "{ty}");
        }

        let bits = FieldType::Bitset(8);
        let fixed = |scalar, len| Interpretation::FixedArray { scalar, len };
        assert!(bits.reads(&fixed(Bool, 8)));
        assert!(!bits.reads(&fixed(Bool, 4)));
        assert!(!bits.reads(&fixed(U8, 8)));
    }

    /// Arrays read only as arrays of their own length, alone or in lists.
    #[test]
    fn arrays_read_only_at_their_length() {
        let three = FieldType::Array {
            len: 3,
            item: Box::new(FieldType::Scalar(Scalar::F32)),
        };
        let fixed = |len| Interpretation::FixedArray {
            scalar: Scalar::F32,
            len,
        };
        assert!(three.reads(&fixed(3)));
        assert!(!three.reads(&fixed(4)));
        let lists = FieldType::Vec(Box::new(three));
        let jagged = |inner| Interpretation::Jagged {
            scalar: Scalar::F32,
            inner,
        };
        assert!(lists.reads(&jagged(3)));
        assert!(!lists.reads(&jagged(4)));
    }

    /// A record with a name is a record, even of fields named `_0`, `_1`.
    #[test]
    fn named_records_of_numbered_fields_are_records() {
        let column = Column::Struct {
            name: "P".into(),
            len: 1,
            fields: vec![("_0".into(), Column::Values(Scalars::I32(vec![1])))],
        };
        assert_eq!(
            FieldType::try_from(&column).expect("a type"),
            FieldType::Record(Record::new("P").member("_0", FieldType::Scalar(Scalar::I32)))
        );
        let tuple = Column::Struct {
            name: String::new(),
            len: 1,
            fields: vec![("_0".into(), Column::Values(Scalars::I32(vec![1])))],
        };
        assert_eq!(
            FieldType::try_from(&tuple).expect("a type"),
            FieldType::Tuple(vec![FieldType::Scalar(Scalar::I32)])
        );
    }

    /// What columns call themselves in messages, and how deep they are.
    #[test]
    fn columns_say_their_kind_and_depth() {
        let strings = || Box::new(Column::Strings(["a", "b"].into()));
        let list = Column::List {
            offsets: vec![0, 2],
            items: strings(),
        };
        let array = Column::Array {
            len: 2,
            items: strings(),
        };
        assert_eq!(list.kind_name(), "lists");
        assert_eq!(array.kind_name(), "arrays");
        assert_eq!(Column::Objects(Vec::new()).kind_name(), "objects");
        assert_eq!(Column::Strings(Strings::new()).kind_name(), "strings");
        assert_eq!(list.describe(), "lists");
        let arrays_of_lists = Column::Array {
            len: 1,
            items: Box::new(Column::Jagged {
                offsets: vec![0, 1],
                values: Scalars::F32(vec![1.0]),
            }),
        };
        assert_eq!(arrays_of_lists.levels(), 1);
        assert_eq!(list.levels(), 1);
    }

    /// A batch of columns has as many entries as they do, and none if they
    /// have none.
    #[test]
    fn batches_of_columns_count_their_entries() {
        let full = Batch::from_columns([("x", Column::Values(Scalars::I32(vec![1, 2, 3])))])
            .expect("batch");
        assert_eq!((full.len(), full.is_empty()), (3, false));
        assert_eq!(full.entry_ranges(), core::slice::from_ref(&(0..3)));
        let empty =
            Batch::from_columns([("x", Column::Values(Scalars::I32(Vec::new())))]).expect("batch");
        assert_eq!((empty.len(), empty.is_empty()), (0, true));
        assert_eq!(empty.entry_ranges(), []);
    }
}
