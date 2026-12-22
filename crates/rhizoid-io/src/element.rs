//! [`Element`]: what a row, and anything inside a row, can be.
//!
//! An element says what its type is ([`FieldType`]) and goes to and from
//! columns. Written, it is pushed into its builder: a typed, columnar
//! buffer that gives a [`Column`] back. A `Vec<f32>` pushes into a vector
//! of `f32` and a vector of offsets; a struct into a builder for each of
//! its fields; an enum into one for each of its variants. Nothing is boxed,
//! converted or looked up by name on the way: pushing a row is a handful of
//! pushes onto vectors, found at compile time. Read, all the entries of a
//! column are made at once.
//!
//! Writers take columns and readers give them. They do not know the Rust
//! type at the other end: columns given at run time go the same
//! way.
//!
//! An element also goes to and from a [`Value`], for what is not columns:
//! an object under a key, and the objects a tree assembles from its split
//! branches. There numbers convert, and what a file does not have is zero
//! or empty, as ROOT's schema evolution does.

use core::hash::{BuildHasher, Hash};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::class;
use crate::columnar::{
    Bitset, Column, FieldType, NativeType, Owned, Record, Strings, other_kind, widens,
};
use crate::core::error::{Context, Error, Result};
use crate::objects::{Named, Object};
use crate::streamer::{DynObject, FromDyn, RootClass, Scalar, Scalars, StreamerInfo, ToDyn, Value};

/// What a file can store: numbers, `bool`, `String`, `Vec`, arrays,
/// `Option`, maps, sets and tuples of elements, and the structs and enums
/// that derive [`Root`](macro@crate::Root). An `RNTuple` also stores the
/// atomics of numbers and `bool` (`AtomicI32` is a `std::atomic<int>`),
/// a [`Bitset<N>`] (a `std::bitset<N>`) and an [`Owned<T>`] (a
/// `std::unique_ptr<T>`).
///
/// A file's fields nest to an end: a type that holds itself has no field.
/// `#[derive(Root)]` refuses one that names itself; two types that hold
/// each other are not caught, and making their [`FieldType`] overflows
/// the stack.
///
/// A `Vec` also reads a `TClonesArray` that is not split into branches; a
/// `Vec` of `Option`s, one with empty slots.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be stored in a file",
    note = "numbers, `bool` and their atomics, `String`, `Bitset<N>`, and `Vec`, `[T; N]`, `Option`, `Owned`, maps, sets and tuples of these can, and so can the structs and enums that derive `Root`; `usize` and `isize` have no size of their own: use `u64` and `i64`"
)]
pub trait Element: Sized {
    /// The columnar buffer entries of this type are pushed into.
    #[doc(hidden)]
    type Builder: Builder<Item = Self>;
    /// The type, as files describe it.
    fn field_type() -> FieldType;
    /// The entries of a column.
    #[doc(hidden)]
    fn from_column(column: Column) -> Result<Vec<Self>>;
    /// The entries of a column of lists of it: `items`, cut at `offsets`.
    #[doc(hidden)]
    fn from_lists(offsets: &[usize], items: Column) -> Result<Vec<Vec<Self>>> {
        let mut items = Self::from_column(items)?.into_iter();
        Ok(offsets
            .windows(2)
            .map(|w| match w {
                [a, b] => items.by_ref().take(b.saturating_sub(*a)).collect(),
                _ => Vec::new(),
            })
            .collect())
    }
    /// The column of these entries.
    #[doc(hidden)]
    fn into_column(entries: Vec<Self>) -> Column {
        let mut builder = Self::Builder::default();
        for entry in &entries {
            builder.push(entry);
        }
        builder.take()
    }
    /// The value an object holds it as.
    #[doc(hidden)]
    fn to_value(&self) -> Value;
    /// The value an object holds several of it as.
    #[doc(hidden)]
    fn list_value(items: &[Self]) -> Value {
        Value::List(items.iter().map(Self::to_value).collect())
    }
    /// What an object holds, as it.
    #[doc(hidden)]
    fn from_value(value: &Value) -> Result<Self>;
    /// The value of a member the file does not have.
    #[doc(hidden)]
    fn missing() -> Self;
    /// How many values it holds, for a list.
    #[doc(hidden)]
    fn count(&self) -> usize {
        1
    }
}

/// A row of a tree or an `RNTuple`: a struct that derives
/// [`Root`](macro@crate::Root), one column for each of its fields, or a
/// tuple of up to 16 elements, whose columns are named where it is used.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a row",
    note = "a row is a struct that derives `Root`, or a tuple"
)]
pub trait Row: Element {
    /// How many values each field holds, for lists.
    #[doc(hidden)]
    fn counts(&self, out: &mut Vec<usize>);
}

/// A tuple, as a row: its columns are named where it is used, one name for
/// each of its elements.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a tuple row",
    note = "a struct that derives `Root` names its own columns: use `rows`"
)]
pub trait TupleRow: Row {
    /// As many names: `[&str; N]` for a tuple of `N`.
    type Names<'n>: AsRef<[&'n str]> + Copy;
}

/// A struct that derives [`Root`](macro@crate::Root), as a ROOT class.
///
/// [`FileWriter::put`](crate::FileWriter::put) writes one with the class's
/// description, and [`File::get`](crate::File::get) reads it back from any
/// version of the class: members are matched by name, in the class, then
/// in each base in turn, its own members before its bases; the first found
/// is read (a derived class's member hides a base's, as in C++). Those
/// missing from the file are zero or empty, those the struct does not have
/// are skipped, and numbers convert between types.
pub trait Root: Row + RootClass + FromDyn + ToDyn {
    /// The class's description, with its checksum.
    ///
    /// # Errors
    ///
    /// `Unsupported` for a struct with a member that objects and trees do
    /// not stream: an `Option`, an `Owned`, an atomic, a bitset, an enum,
    /// an array of anything but numbers. It is a row and a record all the
    /// same, and is not written with `put`; in an `RNTuple`, its field
    /// names the class's version and checksum.
    fn streamer_info() -> Result<Arc<StreamerInfo>> {
        match Self::field_type() {
            FieldType::Record(record) => class::info(&record, class::Holder::Streamer),
            other => Err(Error::unsupported(format!("{other} is not a class"))),
        }
    }
}

/// Whether values of a type hold references as they are: `Value`, at any
/// depth of collections and options. Others take copies of what they
/// refer to.
pub(crate) fn keeps_references(t: &FieldType) -> bool {
    match t {
        FieldType::Any => true,
        FieldType::Vec(item)
        | FieldType::Optional(item)
        | FieldType::Owned(item)
        | FieldType::Array { item, .. }
        | FieldType::Set { item, .. } => keeps_references(item),
        FieldType::Map { key, value, .. } => keeps_references(key) || keeps_references(value),
        FieldType::Tuple(items) => items.iter().any(keeps_references),
        _ => false,
    }
}

/// The entries of a column of objects, as `T` holds them: what they refer
/// to copied in place (a reference to an object around it null), unless
/// `T` keeps references.
fn from_entries<T: Element>(values: &[Value]) -> Result<Vec<T>> {
    if keeps_references(&T::field_type()) {
        return values.iter().map(T::from_value).collect();
    }
    values
        .iter()
        .map(|v| T::from_value(&*crate::streamer::refs::typed(v)?))
        .collect()
}

fn mismatch(expected: &str, found: &Value) -> Error {
    found.mismatch(expected)
}

/// A typed, columnar buffer of elements. Not part of the API.
#[doc(hidden)]
pub trait Builder: Default {
    /// What it buffers.
    type Item;
    /// Appends one.
    fn push(&mut self, item: &Self::Item);
    /// Appends several: one copy for the types that can be copied at once.
    fn extend(&mut self, items: &[Self::Item]) {
        for item in items {
            self.push(item);
        }
    }
    /// How many were appended since the last [`take`](Self::take).
    fn len(&self) -> usize;
    /// Whether none was.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// About how many bytes they take.
    fn bytes(&self) -> usize;
    /// What was appended, as a column; the builder is left empty.
    fn take(&mut self) -> Column;
}

// Numbers and `bool`.

/// A vector of numbers.
#[doc(hidden)]
#[derive(Debug)]
pub struct ScalarBuilder<T>(Vec<T>);

impl<T> Default for ScalarBuilder<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: NativeType> Builder for ScalarBuilder<T>
where
    Scalars: From<Vec<T>>,
{
    type Item = T;
    fn push(&mut self, item: &T) {
        self.0.push(*item);
    }
    fn extend(&mut self, items: &[T]) {
        self.0.extend_from_slice(items);
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn bytes(&self) -> usize {
        size_of_val(self.0.as_slice())
    }
    fn take(&mut self) -> Column {
        Column::Values(Scalars::from(core::mem::take(&mut self.0)))
    }
}

/// The numbers of an array as another type: what a class's member was when
/// the file was written, read as what it is now.
fn converted<T: Element>(array: &Scalars) -> Result<Vec<T>> {
    (0..array.len())
        .map(|i| T::from_value(&array.get(i).unwrap_or(Value::Null)))
        .collect()
}

macro_rules! scalar_elements {
    ($($t:ty => $v:ident, $from:expr;)*) => {$(
        impl Element for $t {
            type Builder = ScalarBuilder<$t>;
            fn field_type() -> FieldType {
                FieldType::Scalar(Scalar::$v)
            }
            fn from_column(column: Column) -> Result<Vec<Self>> {
                match column {
                    Column::Values(Scalars::$v(values)) => Ok(values),
                    Column::Values(other) if widens(other.scalar(), Scalar::$v) => {
                        Ok(<$t as NativeType>::from_array(other).unwrap_or_default())
                    }
                    Column::Values(other) => converted(&other),
                    Column::Objects(values) => from_entries::<Self>(&values),
                    other => Err(other_kind(&other, stringify!($t))),
                }
            }
            fn from_lists(offsets: &[usize], items: Column) -> Result<Vec<Vec<Self>>> {
                let items = Self::from_column(items)?;
                Ok(offsets
                    .windows(2)
                    .map(|w| match w {
                        [a, b] => items.get(*a..*b).unwrap_or_default().to_vec(),
                        _ => Vec::new(),
                    })
                    .collect())
            }
            fn into_column(entries: Vec<Self>) -> Column {
                Column::Values(Scalars::$v(entries))
            }
            fn to_value(&self) -> Value {
                Value::$v(*self)
            }
            fn list_value(items: &[Self]) -> Value {
                Value::Array(Scalars::$v(items.to_vec()))
            }
            fn from_value(value: &Value) -> Result<Self> {
                let from: fn(&Value) -> Result<$t> = $from;
                from(value)
            }
            fn missing() -> Self {
                <$t>::default()
            }
        }
    )*};
}

fn integer<T: TryFrom<i128>>(value: &Value, name: &str) -> Result<T> {
    let n = match value {
        Value::U64(n) => i128::from(*n),
        other => i128::from(
            other
                .as_i64()
                .ok_or_else(|| mismatch("an integer", other))?,
        ),
    };
    T::try_from(n).map_err(|_| Error::type_mismatch(format!("{n} does not fit {name}")))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "schema evolution narrows doubles to floats, as ROOT does"
)]
fn narrowed(value: &Value) -> Result<f32> {
    match value {
        Value::F32(x) => Ok(*x),
        other => {
            let x = other.as_f64().ok_or_else(|| mismatch("a number", other))?;
            let narrow = x as f32;
            if narrow.is_infinite() && x.is_finite() {
                return Err(Error::type_mismatch(format!("{x} does not fit f32")));
            }
            Ok(narrow)
        }
    }
}

scalar_elements!(
    bool => Bool, |v| v.as_i64().map(|n| n != 0).ok_or_else(|| mismatch("a bool", v));
    i8 => I8, |v| integer(v, "i8");
    u8 => U8, |v| integer(v, "u8");
    i16 => I16, |v| integer(v, "i16");
    u16 => U16, |v| integer(v, "u16");
    i32 => I32, |v| integer(v, "i32");
    u32 => U32, |v| integer(v, "u32");
    i64 => I64, |v| integer(v, "i64");
    u64 => U64, |v| integer(v, "u64");
    f32 => F32, narrowed;
    f64 => F64, |v| v.as_f64().ok_or_else(|| mismatch("a number", v));
);

// Atomics: the value each holds when it is pushed.

/// A vector of the values of atomics. Not part of the API.
#[doc(hidden)]
#[derive(Debug)]
pub struct AtomicBuilder<T>(ScalarBuilder<T>);

impl<T> Default for AtomicBuilder<T> {
    fn default() -> Self {
        Self(ScalarBuilder::default())
    }
}

macro_rules! atomic_elements {
    ($($(#[$cfg:meta])* $atomic:ident => $t:ty, $v:ident;)*) => {$(
        $(#[$cfg])*
        impl Builder for AtomicBuilder<$t> {
            type Item = core::sync::atomic::$atomic;
            fn push(&mut self, item: &Self::Item) {
                // Its value now: writing orders nothing else.
                self.0.push(&item.load(core::sync::atomic::Ordering::Relaxed));
            }
            fn len(&self) -> usize {
                self.0.len()
            }
            fn bytes(&self) -> usize {
                self.0.bytes()
            }
            fn take(&mut self) -> Column {
                self.0.take()
            }
        }

        $(#[$cfg])*
        impl Element for core::sync::atomic::$atomic {
            type Builder = AtomicBuilder<$t>;
            fn field_type() -> FieldType {
                FieldType::Atomic(Scalar::$v)
            }
            fn from_column(column: Column) -> Result<Vec<Self>> {
                Ok(<$t>::from_column(column)?.into_iter().map(Self::new).collect())
            }
            fn to_value(&self) -> Value {
                Value::$v(self.load(core::sync::atomic::Ordering::Relaxed))
            }
            fn from_value(value: &Value) -> Result<Self> {
                <$t>::from_value(value).map(Self::new)
            }
            fn missing() -> Self {
                Self::new(<$t>::default())
            }
        }
    )*};
}

atomic_elements!(
    AtomicBool => bool, Bool;
    AtomicI8 => i8, I8;
    AtomicU8 => u8, U8;
    AtomicI16 => i16, I16;
    AtomicU16 => u16, U16;
    AtomicI32 => i32, I32;
    AtomicU32 => u32, U32;
    #[cfg(target_has_atomic = "64")] AtomicI64 => i64, I64;
    #[cfg(target_has_atomic = "64")] AtomicU64 => u64, U64;
);

// Owned values: an optional value, behind a pointer.

/// A buffer of owned values. Not part of the API.
#[doc(hidden)]
#[derive(Debug)]
pub struct OwnedBuilder<T: Element>(Lists<T::Builder>);

impl<T: Element> Default for OwnedBuilder<T> {
    fn default() -> Self {
        Self(Lists::default())
    }
}

impl<T: Element> Builder for OwnedBuilder<T> {
    type Item = Owned<T>;
    fn push(&mut self, item: &Owned<T>) {
        if let Some(value) = &item.0 {
            self.0.items.push(value);
        }
        self.0.end();
    }
    fn len(&self) -> usize {
        self.0.ends.len()
    }
    fn bytes(&self) -> usize {
        self.0.bytes()
    }
    fn take(&mut self) -> Column {
        self.0.take()
    }
}

/// An owned value is an optional one (a list of none or one) that C++
/// holds through a pointer.
impl<T: Element> Element for Owned<T> {
    type Builder = OwnedBuilder<T>;
    fn field_type() -> FieldType {
        FieldType::Owned(Box::new(T::field_type()))
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        let values = Option::<T>::from_column(column)?;
        Ok(values.into_iter().map(|v| Owned(v.map(Box::new))).collect())
    }
    fn to_value(&self) -> Value {
        self.0.as_deref().map_or(Value::Null, T::to_value)
    }
    fn from_value(value: &Value) -> Result<Self> {
        Ok(Owned(Option::<T>::from_value(value)?.map(Box::new)))
    }
    fn missing() -> Self {
        Owned(None)
    }
}

// Bitsets.

/// A buffer of bitsets. Not part of the API.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct BitsetBuilder<const N: usize>(ArrayBuilder<bool, N>);

impl<const N: usize> Builder for BitsetBuilder<N> {
    type Item = Bitset<N>;
    fn push(&mut self, item: &Bitset<N>) {
        self.0.push(&item.0);
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn bytes(&self) -> usize {
        self.0.bytes()
    }
    fn take(&mut self) -> Column {
        self.0.take()
    }
}

impl<const N: usize> Element for Bitset<N> {
    type Builder = BitsetBuilder<N>;
    fn field_type() -> FieldType {
        FieldType::Bitset(N)
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        Ok(<[bool; N]>::from_column(column)?
            .into_iter()
            .map(Bitset)
            .collect())
    }
    fn to_value(&self) -> Value {
        self.0.to_value()
    }
    fn from_value(value: &Value) -> Result<Self> {
        <[bool; N]>::from_value(value).map(Bitset)
    }
    fn missing() -> Self {
        Self::default()
    }
}

// Strings.

#[doc(hidden)]
#[derive(Debug, Default)]
pub struct StringBuilder(Strings);

impl Builder for StringBuilder {
    type Item = String;
    fn push(&mut self, item: &String) {
        self.0.push(item);
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn bytes(&self) -> usize {
        self.0.text().len() + 5 * self.0.len()
    }
    fn take(&mut self) -> Column {
        Column::Strings(core::mem::take(&mut self.0))
    }
}

impl Element for String {
    type Builder = StringBuilder;
    fn field_type() -> FieldType {
        FieldType::String
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        match column {
            Column::Strings(strings) => Ok(strings.iter().map(str::to_owned).collect()),
            Column::Objects(values) => from_entries::<Self>(&values),
            other => Err(other_kind(&other, "String")),
        }
    }
    fn to_value(&self) -> Value {
        Value::String(self.clone())
    }
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::String(s) => Ok(s.clone()),
            Value::Null => Ok(Self::new()),
            other => Err(mismatch("a string", other)),
        }
    }
    fn missing() -> Self {
        Self::new()
    }
}

// Objects decoded by their class's description.

#[doc(hidden)]
#[derive(Debug, Default)]
pub struct ValueBuilder(Vec<Value>);

impl Builder for ValueBuilder {
    type Item = Value;
    fn push(&mut self, item: &Value) {
        self.0.push(item.clone());
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn bytes(&self) -> usize {
        size_of_val(self.0.as_slice())
    }
    fn take(&mut self) -> Column {
        Column::Objects(core::mem::take(&mut self.0))
    }
}

/// Read, and not written: a value has no type of its own.
impl Element for Value {
    type Builder = ValueBuilder;
    fn field_type() -> FieldType {
        FieldType::Any
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        match column {
            Column::Objects(values) => Ok(values),
            other => Ok(other.values()),
        }
    }
    fn to_value(&self) -> Value {
        self.clone()
    }
    fn from_value(value: &Value) -> Result<Self> {
        Ok(value.clone())
    }
    fn missing() -> Self {
        Self::Null
    }
}

// Lists: vectors, optional values, sets, maps.

/// Entries of any number of items: where each entry ends, and the items.
#[derive(Debug, Default)]
struct Lists<B> {
    ends: Vec<usize>,
    items: B,
}

/// Ends as offsets, the ends left empty.
fn offsets(ends: &mut Vec<usize>) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(ends.len() + 1);
    offsets.push(0);
    offsets.append(ends);
    offsets
}

impl<B: Builder> Lists<B> {
    /// Ends the entry whose items were just pushed.
    fn end(&mut self) {
        self.ends.push(self.items.len());
    }

    fn bytes(&self) -> usize {
        self.items.bytes() + 4 * self.ends.len()
    }

    /// The entries as a column: of numbers, the jagged column readers
    /// know; of anything else, a list.
    fn take(&mut self) -> Column {
        let offsets = offsets(&mut self.ends);
        match self.items.take() {
            Column::Values(values) => Column::Jagged { offsets, values },
            items => Column::List {
                offsets,
                items: Box::new(items),
            },
        }
    }
}

/// The offsets and the items of a column of lists of `T`.
fn lists<T: Element>(column: Column) -> Result<(Vec<usize>, Column)> {
    match column {
        Column::Jagged {
            mut offsets,
            values,
        } => {
            // Values in groups, where the items are arrays of them.
            if let FieldType::Array { len, .. } = T::field_type()
                && len > 0
            {
                for offset in &mut offsets {
                    *offset /= len;
                }
                return Ok((offsets, Column::Fixed { len, values }));
            }
            Ok((offsets, Column::Values(values)))
        }
        Column::List { offsets, items } => Ok((offsets, *items)),
        other => Err(other_kind(&other, "lists")),
    }
}

/// The items of a list read as a value.
fn items(value: &Value) -> Result<Vec<Value>> {
    match value {
        Value::List(items) => Ok(items.clone()),
        Value::Array(array) => Ok((0..array.len()).filter_map(|i| array.get(i)).collect()),
        Value::Null => Ok(Vec::new()),
        other => Err(mismatch("a list", other)),
    }
}

/// Entries of a column of lists, each made of its items' iterator.
fn collected<T: Element, C: FromIterator<T>>(column: Column) -> Result<Vec<C>> {
    let (offsets, items) = lists::<T>(column)?;
    let mut items = T::from_column(items)?.into_iter();
    Ok(offsets
        .windows(2)
        .map(|w| match w {
            [a, b] => items.by_ref().take(b.saturating_sub(*a)).collect(),
            _ => core::iter::empty().collect(),
        })
        .collect())
}

#[doc(hidden)]
#[derive(Debug)]
pub struct VecBuilder<T: Element>(Lists<T::Builder>);

impl<T: Element> Default for VecBuilder<T> {
    fn default() -> Self {
        Self(Lists::default())
    }
}

impl<T: Element> Builder for VecBuilder<T> {
    type Item = Vec<T>;
    fn push(&mut self, item: &Vec<T>) {
        self.0.items.extend(item);
        self.0.end();
    }
    fn len(&self) -> usize {
        self.0.ends.len()
    }
    fn bytes(&self) -> usize {
        self.0.bytes()
    }
    fn take(&mut self) -> Column {
        self.0.take()
    }
}

impl<T: Element> Element for Vec<T> {
    type Builder = VecBuilder<T>;
    fn field_type() -> FieldType {
        FieldType::Vec(Box::new(T::field_type()))
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        if let Column::Objects(values) = column {
            return from_entries::<Self>(&values);
        }
        let (offsets, items) = lists::<T>(column)?;
        T::from_lists(&offsets, items)
    }
    fn to_value(&self) -> Value {
        T::list_value(self)
    }
    fn from_value(value: &Value) -> Result<Self> {
        // ROOT's own list of objects of one class.
        let value = match value {
            Value::Object(list) if list.class() == "TClonesArray" => {
                list.get("fObjects").unwrap_or(&Value::Null)
            }
            value => value,
        };
        items(value)?.iter().map(T::from_value).collect()
    }
    fn missing() -> Self {
        Self::new()
    }
    fn count(&self) -> usize {
        self.len()
    }
}

#[doc(hidden)]
#[derive(Debug)]
pub struct OptionBuilder<T: Element>(Lists<T::Builder>);

impl<T: Element> Default for OptionBuilder<T> {
    fn default() -> Self {
        Self(Lists::default())
    }
}

impl<T: Element> Builder for OptionBuilder<T> {
    type Item = Option<T>;
    fn push(&mut self, item: &Option<T>) {
        if let Some(value) = item {
            self.0.items.push(value);
        }
        self.0.end();
    }
    fn len(&self) -> usize {
        self.0.ends.len()
    }
    fn bytes(&self) -> usize {
        self.0.bytes()
    }
    fn take(&mut self) -> Column {
        self.0.take()
    }
}

/// An optional value is a list of none or one.
impl<T: Element> Element for Option<T> {
    type Builder = OptionBuilder<T>;
    fn field_type() -> FieldType {
        FieldType::Optional(Box::new(T::field_type()))
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        if let Column::Objects(values) = column {
            return from_entries::<Self>(&values);
        }
        // Values that every entry has.
        if column.levels() <= T::field_type().levels() {
            return Ok(T::from_column(column)?.into_iter().map(Some).collect());
        }
        let (offsets, items) = lists::<T>(column)?;
        let mut items = T::from_column(items)?.into_iter();
        offsets
            .windows(2)
            .map(|w| match w {
                [a, b] if a == b => Ok(None),
                [a, b] if b.saturating_sub(*a) == 1 => Ok(items.next()),
                _ => Err(Error::type_mismatch(
                    "lists of several values, read as optional values",
                )),
            })
            .collect()
    }
    fn to_value(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_value)
    }
    fn from_value(value: &Value) -> Result<Self> {
        let list = matches!(value, Value::Null | Value::List(_) | Value::Array(_));
        if !list {
            return T::from_value(value).map(Some);
        }
        match items(value)?.as_slice() {
            [] => Ok(None),
            [one] => T::from_value(one).map(Some),
            _ => Err(mismatch("an optional value", value)),
        }
    }
    fn missing() -> Self {
        None
    }
}

/// Sets: lists of their items, in the order the set gives them.
#[doc(hidden)]
#[derive(Debug)]
pub struct SetBuilder<T: Element, C> {
    lists: Lists<T::Builder>,
    set: core::marker::PhantomData<fn(&C)>,
}

impl<T: Element, C> Default for SetBuilder<T, C> {
    fn default() -> Self {
        Self {
            lists: Lists::default(),
            set: core::marker::PhantomData,
        }
    }
}

impl<T: Element, C> Builder for SetBuilder<T, C>
where
    for<'c> &'c C: IntoIterator<Item = &'c T>,
{
    type Item = C;
    fn push(&mut self, item: &C) {
        for value in item {
            self.lists.items.push(value);
        }
        self.lists.end();
    }
    fn len(&self) -> usize {
        self.lists.ends.len()
    }
    fn bytes(&self) -> usize {
        self.lists.bytes()
    }
    fn take(&mut self) -> Column {
        self.lists.take()
    }
}

/// Maps: lists of pairs, a column of keys and one of values.
#[doc(hidden)]
#[derive(Debug)]
pub struct MapBuilder<K: Element, V: Element, C> {
    ends: Vec<usize>,
    keys: K::Builder,
    values: V::Builder,
    map: core::marker::PhantomData<fn(&C)>,
}

impl<K: Element, V: Element, C> Default for MapBuilder<K, V, C> {
    fn default() -> Self {
        Self {
            ends: Vec::new(),
            keys: K::Builder::default(),
            values: V::Builder::default(),
            map: core::marker::PhantomData,
        }
    }
}

impl<K: Element, V: Element, C> Builder for MapBuilder<K, V, C>
where
    for<'c> &'c C: IntoIterator<Item = (&'c K, &'c V)>,
{
    type Item = C;
    fn push(&mut self, item: &C) {
        for (key, value) in item {
            self.keys.push(key);
            self.values.push(value);
        }
        self.ends.push(self.keys.len());
    }
    fn len(&self) -> usize {
        self.ends.len()
    }
    fn bytes(&self) -> usize {
        self.keys.bytes() + self.values.bytes() + 4 * self.ends.len()
    }
    fn take(&mut self) -> Column {
        let offsets = offsets(&mut self.ends);
        Column::List {
            offsets,
            items: Box::new(Column::Struct {
                name: String::new(),
                len: self.keys.len(),
                fields: vec![
                    ("_0".to_owned(), self.keys.take()),
                    ("_1".to_owned(), self.values.take()),
                ],
            }),
        }
    }
}

/// Where member `i` of a pair or a tuple is among these: the one named
/// `_i`, and the one at `i` where not all are named `_0`, `_1`, … (`first`
/// and `second`, the members of a class). ROOT on Linux lists those of a
/// `std::tuple` last first, as libstdc++ lays it out.
pub(crate) fn tuple_at<N: AsRef<str>, T>(members: &[(N, T)], i: usize) -> Option<usize> {
    let index = |(name, _): &(N, T)| tuple_index(name.as_ref());
    let at = members.get(i)?;
    if index(at) == Some(i) || members.iter().any(|m| index(m).is_none()) {
        return Some(i);
    }
    members.iter().position(|m| index(m) == Some(i))
}

/// The position `i` a tuple's member named `_i` is at.
pub(crate) fn tuple_index(name: &str) -> Option<usize> {
    name.strip_prefix('_')?.parse().ok()
}

/// Says which members a tuple has, when it has no member `i`.
fn no_member<N: AsRef<str>, T>(members: &[(N, T)], i: usize) -> Error {
    let names: Vec<&str> = members.iter().map(|(name, _)| name.as_ref()).collect();
    Error::type_mismatch(format!(
        "a tuple without a member `_{i}`: its members are [{}]",
        names.join(", ")
    ))
}

/// Takes the column of member `i` of a tuple's records ([`tuple_at`]).
fn take_member(fields: &mut [(String, Column)], i: usize) -> Result<Column> {
    match tuple_at(fields, i).and_then(|at| fields.get_mut(at)) {
        Some((_, column)) => Ok(core::mem::replace(column, Column::Objects(Vec::new()))),
        None => Err(no_member(fields, i)),
    }
}

/// Member `i` of a pair or a tuple read as an object ([`tuple_at`]), or
/// as a list of these `items`.
fn tuple_member<'v>(value: &'v Value, items: &'v [Value], i: usize) -> Result<&'v Value> {
    let Some(object) = value.as_object() else {
        return items
            .get(i)
            .ok_or_else(|| mismatch("a longer tuple", value));
    };
    let members = object.own_members();
    tuple_at(members, i)
        .and_then(|at| members.get(at))
        .map(|(_, member)| member)
        .ok_or_else(|| no_member(members, i))
}

macro_rules! set_elements {
    ($([$($generics:tt)*] $set:ty, $ordered:literal;)*) => {$(
        impl<$($generics)*> Element for $set {
            type Builder = SetBuilder<T, Self>;
            fn field_type() -> FieldType {
                FieldType::Set {
                    item: Box::new(T::field_type()),
                    ordered: $ordered,
                }
            }
            fn from_column(column: Column) -> Result<Vec<Self>> {
                if let Column::Objects(values) = column {
                    return from_entries::<Self>(&values);
                }
                collected::<T, Self>(column)
            }
            fn to_value(&self) -> Value {
                Value::List(self.iter().map(T::to_value).collect())
            }
            fn from_value(value: &Value) -> Result<Self> {
                items(value)?.iter().map(T::from_value).collect()
            }
            fn missing() -> Self {
                Self::default()
            }
        }
    )*};
}

set_elements!(
    [T: Element + Ord] BTreeSet<T>, true;
    [T: Element + Eq + Hash, S: BuildHasher + Default] HashSet<T, S>, false;
);

macro_rules! map_elements {
    ($([$($generics:tt)*] $map:ty, $ordered:literal;)*) => {$(
        impl<$($generics)*> Element for $map {
            type Builder = MapBuilder<K, V, Self>;
            fn field_type() -> FieldType {
                FieldType::Map {
                    key: Box::new(K::field_type()),
                    value: Box::new(V::field_type()),
                    ordered: $ordered,
                }
            }
            fn from_column(column: Column) -> Result<Vec<Self>> {
                if let Column::Objects(values) = column {
                    return from_entries::<Self>(&values);
                }
                collected::<(K, V), Self>(column)
            }
            fn to_value(&self) -> Value {
                // An entry is a pair, as one is read.
                let pair = |(key, value): (&K, &V)| {
                    crate::streamer::pair_value("", key.to_value(), value.to_value())
                };
                Value::List(self.iter().map(pair).collect())
            }
            fn from_value(value: &Value) -> Result<Self> {
                items(value)?.iter().map(<(K, V)>::from_value).collect()
            }
            fn missing() -> Self {
                Self::default()
            }
        }
    )*};
}

map_elements!(
    [K: Element + Ord, V: Element] BTreeMap<K, V>, true;
    [K: Element + Eq + Hash, V: Element, S: BuildHasher + Default] HashMap<K, V, S>, false;
);

// Arrays.

#[doc(hidden)]
#[derive(Debug)]
pub struct ArrayBuilder<T: Element, const N: usize> {
    items: T::Builder,
    entries: usize,
}

impl<T: Element, const N: usize> Default for ArrayBuilder<T, N> {
    fn default() -> Self {
        Self {
            items: T::Builder::default(),
            entries: 0,
        }
    }
}

impl<T: Element, const N: usize> Builder for ArrayBuilder<T, N> {
    type Item = [T; N];
    fn push(&mut self, item: &[T; N]) {
        self.items.extend(item);
        self.entries += 1;
    }
    fn len(&self) -> usize {
        self.entries
    }
    fn bytes(&self) -> usize {
        self.items.bytes()
    }
    fn take(&mut self) -> Column {
        self.entries = 0;
        match self.items.take() {
            Column::Values(values) => Column::Fixed { len: N, values },
            items => Column::Array {
                len: N,
                items: Box::new(items),
            },
        }
    }
}

impl<T: Element, const N: usize> Element for [T; N] {
    type Builder = ArrayBuilder<T, N>;
    fn field_type() -> FieldType {
        FieldType::Array {
            len: N,
            item: Box::new(T::field_type()),
        }
    }
    /// An array of another length is cut, or filled with missing values.
    fn from_column(column: Column) -> Result<Vec<Self>> {
        let entries = column.len();
        let (len, items) = match column {
            Column::Objects(values) => return from_entries::<Self>(&values),
            Column::Fixed { len, values } => (len, Column::Values(values)),
            Column::Array { len, items } => (len, *items),
            other => return Err(other_kind(&other, &Self::field_type().to_string())),
        };
        let mut items = T::from_column(items)?.into_iter();
        Ok((0..entries)
            .map(|_| {
                let mut own = items.by_ref().take(len);
                let array = core::array::from_fn(|_| own.next().unwrap_or_else(T::missing));
                own.for_each(drop);
                array
            })
            .collect())
    }
    fn to_value(&self) -> Value {
        T::list_value(self)
    }
    fn from_value(value: &Value) -> Result<Self> {
        let read: Vec<T> = items(value)?
            .iter()
            .map(T::from_value)
            .collect::<Result<_>>()?;
        let mut read = read.into_iter();
        Ok(core::array::from_fn(|_| {
            read.next().unwrap_or_else(T::missing)
        }))
    }
    fn missing() -> Self {
        core::array::from_fn(|_| T::missing())
    }
}

// Records.

/// The fields of a column of records, to be taken by name. Not part of the
/// API.
#[doc(hidden)]
#[derive(Debug)]
pub struct Fields {
    class: String,
    len: usize,
    columns: Vec<(String, Column)>,
    /// The base fields still to take.
    bases_left: usize,
}

/// A column of records of `class`, or of the objects read for them.
#[doc(hidden)]
#[derive(Debug)]
pub enum Records {
    /// Columns.
    Fields(Fields),
    /// Objects.
    Values(Vec<Value>),
}

/// What a column of records of `class` is.
#[doc(hidden)]
pub fn records(column: Column, class: &str) -> Result<Records> {
    match column {
        Column::Objects(values) => Ok(Records::Values(
            values
                .into_iter()
                .map(crate::streamer::refs::into_typed)
                .collect::<Result<_>>()?,
        )),
        // A row's columns are in a record of no name.
        Column::Struct { name, .. } if !name.is_empty() && name != class => Err(
            Error::class_mismatch(format!("the field is a {name}, not a {class}")),
        ),
        Column::Struct { len, fields, .. } => Ok(Records::Fields(Fields {
            class: class.to_owned(),
            len,
            columns: fields,
            bases_left: 0,
        })),
        other => Err(other_kind(&other, &format!("records of {class}"))),
    }
}

impl Fields {
    /// How many records there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Says how many base fields will be taken, after the others: until
    /// the last, what is read in a base is copied, not taken.
    pub fn bases(&mut self, n: usize) {
        self.bases_left = n;
    }

    /// The values of the field of the first of `names` found, or missing
    /// ones: the file's version of the record may not have it.
    ///
    /// # Errors
    ///
    /// Those of reading the column as `T`.
    pub fn take<T: Element>(&mut self, names: &[&str]) -> Result<std::vec::IntoIter<T>> {
        self.take_or(names, T::missing)
    }

    /// The same, with other missing values. A member is looked for in the
    /// record, then in each base (`:_N`) in turn, its own members before its
    /// bases. A base field (`:_N`) is found by its class, at any depth, or,
    /// a record of no class, by its place.
    ///
    /// # Errors
    ///
    /// Those of reading the column as `T`.
    pub fn take_or<T: Element>(
        &mut self,
        names: &[&str],
        missing: impl Fn() -> T,
    ) -> Result<std::vec::IntoIter<T>> {
        let base = !names.is_empty() && names.iter().all(|n| n.starts_with(":_"));
        if base {
            self.bases_left = self.bases_left.saturating_sub(1);
        }
        let class = match T::field_type() {
            FieldType::Record(record) if base => Some(record.name().to_owned()),
            _ => None,
        };
        let want = match &class {
            Some(class) => Want::Base(class),
            None => Want::Member(names),
        };
        let mut found = locate(&self.columns, &want);
        // A record of no class (a row's) or a base of any type, by its place.
        if found.is_none() && base {
            let unnamed = |c: &Column| class.is_none() || class_of(c).is_none();
            found = names
                .iter()
                .find_map(|n| self.columns.iter().position(|(f, c)| f == n && unnamed(c)))
                .map(|at| Found::Column(vec![at]));
        }
        let values = match found {
            None => (0..self.len).map(|_| missing()).collect(),
            Some(Found::Objects(path)) => {
                let Column::Objects(values) = column_at(&self.columns, &path) else {
                    unreachable!("a path to objects")
                };
                per_object(values, &want, &self.class, &missing)?
            }
            Some(Found::Column(path)) => {
                let owner = owner_at(&self.columns, &path)
                    .unwrap_or(&self.class)
                    .to_owned();
                // A base field still to take may need what is in a base.
                let (name, column) = if self.bases_left > 0 && (base || path.len() > 1) {
                    let (name, column) = entry_at(&self.columns, &path);
                    (name.to_owned(), column.clone())
                } else {
                    remove_at(&mut self.columns, &path)
                };
                let name = class.as_deref().unwrap_or(&name);
                T::from_column(column).map_err(|e| {
                    let e = e.with_context(Context::member(name, owner.as_str()));
                    // A member found in a base gets a hint that it is the
                    // base's (none when it is the record's own); a base
                    // field gets none.
                    if base {
                        e
                    } else {
                        in_a_base(e, name, &owner, &self.class)
                    }
                })?
            }
        };
        Ok(values.into_iter())
    }
}

/// What a field reads in a record.
enum Want<'a> {
    /// The first of these members.
    Member(&'a [&'a str]),
    /// The base of this class.
    Base(&'a str),
}

/// Where a field's values are: the indices of the column through the
/// bases, or of a base of objects read whole, to look into one by one.
enum Found {
    Column(Vec<usize>),
    Objects(Vec<usize>),
}

impl Found {
    fn path_mut(&mut self) -> &mut Vec<usize> {
        match self {
            Self::Column(path) | Self::Objects(path) => path,
        }
    }
}

/// The class of a column of records or of objects.
fn class_of(column: &Column) -> Option<&str> {
    match column {
        Column::Struct { name, .. } if !name.is_empty() => Some(name),
        Column::Objects(values) => values
            .iter()
            .find_map(Value::as_object)
            .map(DynObject::class),
        _ => None,
    }
}

/// Where a field is among `columns`: a member in the record, then in each
/// base in turn, its own members before its bases; a base, the bases in
/// turn, each before its own bases (as [`DynObject::base`]).
fn locate(columns: &[(String, Column)], want: &Want<'_>) -> Option<Found> {
    if let Want::Member(names) = want {
        let own = names
            .iter()
            .find_map(|n| columns.iter().position(|(f, _)| f == n));
        if let Some(at) = own {
            return Some(Found::Column(vec![at]));
        }
    }
    columns
        .iter()
        .enumerate()
        .find_map(|(at, (field, column))| {
            if !field.starts_with(":_") {
                return None;
            }
            let mut found = match (want, column) {
                (Want::Base(class), c) if class_of(c) == Some(class) => Found::Column(Vec::new()),
                (_, Column::Struct { fields, .. }) => locate(fields, want)?,
                (_, Column::Objects(values)) => {
                    let has = |o: &DynObject| match want {
                        Want::Member(names) => find_member(o, names).is_some(),
                        Want::Base(class) => o.base(class).is_some(),
                    };
                    values
                        .iter()
                        .filter_map(Value::as_object)
                        .any(has)
                        .then(|| Found::Objects(Vec::new()))?
                }
                _ => return None,
            };
            found.path_mut().insert(0, at);
            Some(found)
        })
}

/// The name and the column at `path`.
fn entry_at<'c>(columns: &'c [(String, Column)], path: &[usize]) -> (&'c str, &'c Column) {
    let mut columns = columns;
    let mut entry = None;
    for &at in path {
        let (name, column) = &columns[at];
        entry = Some((name.as_str(), column));
        if let Column::Struct { fields, .. } = column {
            columns = fields;
        }
    }
    entry.expect("a path")
}

fn column_at<'c>(columns: &'c [(String, Column)], path: &[usize]) -> &'c Column {
    entry_at(columns, path).1
}

/// The class of the record that holds the column at `path`, if a base's.
fn owner_at<'c>(columns: &'c [(String, Column)], path: &[usize]) -> Option<&'c str> {
    let (_, parent) = path.split_last()?;
    if parent.is_empty() {
        return None;
    }
    class_of(column_at(columns, parent))
}

/// Takes the column at `path`, the others keeping their places.
fn remove_at(columns: &mut Vec<(String, Column)>, path: &[usize]) -> (String, Column) {
    match path {
        [at] => columns.remove(*at),
        [at, rest @ ..] => match &mut columns[*at].1 {
            Column::Struct { fields, .. } => remove_at(fields, rest),
            _ => unreachable!("a path through records"),
        },
        [] => unreachable!("a path"),
    }
}

/// A field's values in a base of objects read whole, looked up in each.
fn per_object<T: Element>(
    values: &[Value],
    want: &Want<'_>,
    class: &str,
    missing: &impl Fn() -> T,
) -> Result<Vec<T>> {
    values
        .iter()
        .map(|value| {
            let Some(o) = value.as_object() else {
                return Ok(missing());
            };
            match want {
                Want::Member(names) => match find_member(o, names) {
                    None => Ok(missing()),
                    Some((owner, name, v)) => T::from_value(v).map_err(|e| {
                        let e = e.with_context(Context::member(name, owner.class()));
                        in_a_base(e, name, owner.class(), class)
                    }),
                },
                Want::Base(base) => match o.base(base) {
                    None => Ok(missing()),
                    Some(part) => T::from_value(&Value::Object(Box::new(part.clone()))),
                },
            }
        })
        .collect()
}

/// The first of `names` among an object's own members, then in each base
/// in turn, its own members before its bases, with the part that holds it.
pub(crate) fn find_member<'a>(
    object: &'a DynObject,
    names: &[&str],
) -> Option<(&'a DynObject, &'a str, &'a Value)> {
    let own = names.iter().find_map(|n| {
        object
            .own_members()
            .iter()
            .find(|(m, _)| &**m == *n)
            .map(|(m, v)| (object, &**m, v))
    });
    own.or_else(|| object.bases().iter().find_map(|b| find_member(b, names)))
}

/// An error of reading a field from a member of a base, which may share
/// its name by chance.
#[cold]
fn in_a_base(e: Error, member: &str, base: &str, class: &str) -> Error {
    if base == class {
        return e;
    }
    e.hinting(format!(
        "{member} is a member of {base}, a base of {class}: \
         `#[root(rename = \"…\")]` the field to read another member"
    ))
}

/// Tuples: a builder for each member, the members named `_0`, `_1`, … as
/// ROOT names those of a `std::pair` and a `std::tuple`.
macro_rules! tuple_elements {
    ($(($builder:ident: $($t:ident $i:tt),+))*) => {$(
        #[doc(hidden)]
        #[derive(Debug)]
        pub struct $builder<$($t: Element),+>($($t::Builder),+);

        impl<$($t: Element),+> Default for $builder<$($t),+> {
            fn default() -> Self {
                Self($($t::Builder::default()),+)
            }
        }

        impl<$($t: Element),+> Builder for $builder<$($t),+> {
            type Item = ($($t,)+);
            fn push(&mut self, item: &Self::Item) {
                $(self.$i.push(&item.$i);)+
            }
            fn len(&self) -> usize {
                self.0.len()
            }
            fn bytes(&self) -> usize {
                0 $(+ self.$i.bytes())+
            }
            fn take(&mut self) -> Column {
                Column::Struct {
                    name: String::new(),
                    len: self.0.len(),
                    fields: vec![$((concat!("_", stringify!($i)).to_owned(), self.$i.take())),+],
                }
            }
        }

        #[diagnostic::do_not_recommend]
        impl<$($t: Element),+> Element for ($($t,)+) {
            type Builder = $builder<$($t),+>;
            fn field_type() -> FieldType {
                FieldType::Tuple(vec![$($t::field_type()),+])
            }
            #[allow(non_snake_case, reason = "one iterator per type parameter")]
            fn from_column(column: Column) -> Result<Vec<Self>> {
                // A pair is of any type that has its members.
                let (len, mut fields) = match column {
                    Column::Objects(values) => {
                        return from_entries::<Self>(&values);
                    }
                    Column::Struct { len, fields, .. } => (len, fields),
                    other => return Err(other_kind(&other, "tuples")),
                };
                $(
                    let mut $t = $t::from_column(take_member(&mut fields, $i)?)?.into_iter();
                )+
                let mut out = Vec::with_capacity(len);
                while let ($(Some($t),)+) = ($($t.next(),)+) {
                    out.push(($($t,)+));
                }
                Ok(out)
            }
            fn to_value(&self) -> Value {
                Value::Object(Box::new(
                    DynObject::new("")
                        $(.with(concat!("_", stringify!($i)), self.$i.to_value()))+,
                ))
            }
            fn from_value(value: &Value) -> Result<Self> {
                let items = match value.as_object() {
                    Some(_) => Vec::new(),
                    None => items(value)?,
                };
                Ok(($($t::from_value(tuple_member(value, &items, $i)?)?,)+))
            }
            fn missing() -> Self {
                ($($t::missing(),)+)
            }
        }

        #[diagnostic::do_not_recommend]
        impl<$($t: Element),+> TupleRow for ($($t,)+) {
            type Names<'n> = [&'n str; [$($i),+].len()];
        }

        impl<$($t: Element),+> Row for ($($t,)+) {
            fn counts(&self, out: &mut Vec<usize>) {
                $(out.push(self.$i.count());)+
            }
        }
    )*};
}

tuple_elements!(
    (Tuple1Builder: A 0)
    (Tuple2Builder: A 0, B 1)
    (Tuple3Builder: A 0, B 1, C 2)
    (Tuple4Builder: A 0, B 1, C 2, D 3)
    (Tuple5Builder: A 0, B 1, C 2, D 3, E 4)
    (Tuple6Builder: A 0, B 1, C 2, D 3, E 4, F 5)
    (Tuple7Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6)
    (Tuple8Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
    (Tuple9Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8)
    (Tuple10Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9)
    (Tuple11Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10)
    (Tuple12Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11)
    (Tuple13Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12)
    (Tuple14Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12, N 13)
    (Tuple15Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12, N 13, O 14)
    (Tuple16Builder: A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11, M 12, N 13, O 14, P 15)
);

// ROOT's own classes, as bases of others.

/// The object of class `C` a value is.
fn object_of<C: RootClass + FromDyn>(value: &Value) -> Result<C> {
    match value {
        Value::Object(object) => C::from_dyn(object),
        other => Err(mismatch(
            &format!("an object of class {}", C::CLASS_NAME),
            other,
        )),
    }
}

/// `TObject`: its two numbers.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct ObjectBuilder {
    unique_id: Vec<u32>,
    bits: Vec<u32>,
}

impl Builder for ObjectBuilder {
    type Item = Object;
    fn push(&mut self, item: &Object) {
        self.unique_id.push(item.unique_id);
        self.bits.push(item.bits);
    }
    fn len(&self) -> usize {
        self.bits.len()
    }
    fn bytes(&self) -> usize {
        8 * self.bits.len()
    }
    fn take(&mut self) -> Column {
        let len = self.bits.len();
        let numbers = |v: &mut Vec<u32>| Column::Values(Scalars::U32(core::mem::take(v)));
        Column::Struct {
            name: "TObject".to_owned(),
            len,
            fields: vec![
                ("fUniqueID".to_owned(), numbers(&mut self.unique_id)),
                ("fBits".to_owned(), numbers(&mut self.bits)),
            ],
        }
    }
}

impl Element for Object {
    type Builder = ObjectBuilder;
    fn field_type() -> FieldType {
        FieldType::Record(
            Record::new("TObject")
                .member("fUniqueID", FieldType::Scalar(Scalar::U32))
                .member("fBits", FieldType::Scalar(Scalar::U32)),
        )
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        match records(column, "TObject")? {
            Records::Values(values) => from_entries::<Self>(&values),
            Records::Fields(mut fields) => {
                let ids = fields.take::<u32>(&["fUniqueID"])?;
                let bits = fields.take::<u32>(&["fBits"])?;
                Ok(ids
                    .zip(bits)
                    .map(|(unique_id, bits)| Self { unique_id, bits })
                    .collect())
            }
        }
    }
    fn to_value(&self) -> Value {
        Value::Object(Box::new(self.to_dyn()))
    }
    fn from_value(value: &Value) -> Result<Self> {
        object_of(value)
    }
    fn missing() -> Self {
        Self::default()
    }
}

/// `TNamed`: its `TObject`, its name and title.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct NamedBuilder {
    object: ObjectBuilder,
    name: StringBuilder,
    title: StringBuilder,
}

impl Builder for NamedBuilder {
    type Item = Named;
    fn push(&mut self, item: &Named) {
        self.object.push(&Object::default());
        self.name.0.push(item.name());
        self.title.0.push(item.title());
    }
    fn len(&self) -> usize {
        self.name.len()
    }
    fn bytes(&self) -> usize {
        self.object.bytes() + self.name.bytes() + self.title.bytes()
    }
    fn take(&mut self) -> Column {
        Column::Struct {
            name: "TNamed".to_owned(),
            len: self.name.len(),
            fields: vec![
                (":_0".to_owned(), self.object.take()),
                ("fName".to_owned(), self.name.take()),
                ("fTitle".to_owned(), self.title.take()),
            ],
        }
    }
}

impl Element for Named {
    type Builder = NamedBuilder;
    fn field_type() -> FieldType {
        FieldType::Record(
            Record::new("TNamed")
                .base(Object::field_type())
                .member("fName", FieldType::String)
                .member("fTitle", FieldType::String),
        )
    }
    fn from_column(column: Column) -> Result<Vec<Self>> {
        match records(column, "TNamed")? {
            Records::Values(values) => from_entries::<Self>(&values),
            Records::Fields(mut fields) => {
                let names = fields.take::<String>(&["fName"])?;
                let titles = fields.take::<String>(&["fTitle"])?;
                Ok(names
                    .zip(titles)
                    .map(|(name, title)| Self::new(name, title))
                    .collect())
            }
        }
    }
    fn to_value(&self) -> Value {
        Value::Object(Box::new(self.to_dyn()))
    }
    fn from_value(value: &Value) -> Result<Self> {
        object_of(value)
    }
    fn missing() -> Self {
        Self::default()
    }
}

/// The names and types of a row's fields, with the counters of its lists.
/// Those of a struct are its members'; a tuple's have names where it is
/// used, and none here.
pub(crate) fn row_fields<R: Row>() -> Vec<RowField> {
    let plain = |name: String, ty: FieldType| RowField {
        name,
        ty,
        count: None,
        counter: false,
        aliases: Vec::new(),
        default: false,
    };
    match R::field_type() {
        FieldType::Record(record) => record
            .members
            .into_iter()
            .map(|m| RowField {
                counter: m.role == crate::columnar::Role::Counter,
                name: m.name,
                ty: m.ty,
                count: m.count,
                aliases: m.aliases,
                default: m.default,
            })
            .collect(),
        FieldType::Tuple(items) => items
            .into_iter()
            .map(|ty| plain(String::new(), ty))
            .collect(),
        other => vec![plain(String::new(), other)],
    }
}

/// A field of a row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowField {
    pub(crate) name: String,
    pub(crate) ty: FieldType,
    /// What its values are counted by in a tree.
    pub(crate) count: Option<String>,
    /// Whether it counts others.
    pub(crate) counter: bool,
    /// Other names it is read from.
    pub(crate) aliases: Vec<String>,
    /// Whether what is read may lack it.
    pub(crate) default: bool,
}

/// A row's fields named `names`, or by their own names.
pub(crate) fn named_fields<R: Row>(names: Option<Vec<String>>) -> Result<Vec<RowField>> {
    let mut fields = row_fields::<R>();
    match names {
        Some(names) if names.len() == fields.len() => {
            for (field, name) in fields.iter_mut().zip(names) {
                field.name = name;
            }
        }
        Some(names) => {
            return Err(Error::invalid_input(format!(
                "a row of {} fields needs {} names, not {}",
                fields.len(),
                fields.len(),
                names.len()
            )));
        }
        None if fields.iter().any(|f| f.name.is_empty()) => {
            return Err(Error::invalid_input(
                "a tuple row needs names: `TreeOptions::column_names` or `RNTupleOptions::column_names`",
            ));
        }
        None => {}
    }
    Ok(fields)
}

/// The columns of a row's fields, from the column of rows.
pub(crate) fn field_columns(rows: Column) -> Vec<Column> {
    match rows {
        Column::Struct { fields, .. } => fields.into_iter().map(|(_, column)| column).collect(),
        other => vec![other],
    }
}

/// `len` rows of `R`, whose fields' columns are `columns`, in order but for
/// those at `absent`.
pub(crate) fn rows_of<R: Row>(
    len: usize,
    columns: Vec<Column>,
    absent: &[usize],
) -> Result<Vec<R>> {
    let fields = row_fields::<R>()
        .into_iter()
        .enumerate()
        .filter(|(at, _)| !absent.contains(at))
        .map(|(_, field)| field.name)
        .zip(columns)
        .collect();
    R::from_column(Column::Struct {
        name: String::new(),
        len,
        fields,
    })
}

/// What the derive generates code against. Not part of the API.
#[doc(hidden)]
pub mod __private {
    pub use core::iter::Iterator;
    pub use core::option::Option::{self, None, Some};
    pub use core::result::Result::{self, Err, Ok};
    pub use std::boxed::Box;
    pub use std::string::String;
    pub use std::sync::{Arc, OnceLock};
    pub use std::vec::{IntoIter, Vec};

    pub use super::{Builder, Element, Fields, Records, Root, Row, records};
    pub use crate::columnar::{Column, FieldType, Record};
    pub use crate::streamer::value::{DynObject, Value};
    pub use crate::streamer::{FromDyn, RootClass, ToDyn};

    use super::{Context, Error, class, mismatch};
    use crate::streamer::StreamerSet;

    /// The descriptions an object is written with: none for a struct that
    /// is not a class.
    #[derive(Debug)]
    pub struct Descriptions(Result<Arc<StreamerSet>, Arc<str>>);

    /// The descriptions of `T` and of the classes it contains.
    #[must_use]
    pub fn descriptions<T: Element>() -> Descriptions {
        Descriptions(class::descriptions(&T::field_type()).map_err(|e| e.to_string().into()))
    }

    /// A new object of a class, to fill member by member.
    #[must_use]
    pub fn object(class: &str, version: i16) -> DynObject {
        DynObject::with_version(class, version)
    }

    /// Adds a member to an object, of its own class: a base's member of
    /// the same name is another.
    pub fn push_member(object: &mut DynObject, name: &str, value: impl Into<Value>) {
        object.push_member(name, value.into());
    }

    /// Adds a base part to an object.
    pub fn push_base(object: &mut DynObject, base: Value) {
        if let Value::Object(base) = base {
            object.push_base(*base);
        }
    }

    /// Marks the object as described by `d`, for writing.
    pub fn attach(object: &mut DynObject, d: &Descriptions) {
        match &d.0 {
            Ok(set) => object.set_source(Arc::clone(set)),
            Err(why) => object.set_undescribed(Arc::clone(why)),
        }
    }

    /// Checks the class of an object read.
    ///
    /// # Errors
    ///
    /// `ClassMismatch` for another class.
    pub fn expect_class(object: &DynObject, class: &str) -> Result<(), Error> {
        if object.class() == class {
            Ok(())
        } else {
            Err(Error::class_mismatch(format!(
                "the object is a {}, not a {class}",
                object.class()
            )))
        }
    }

    /// A member read by name (the first of `names` found, in the class or
    /// its bases), or its missing value when the file's version of the
    /// class does not have it.
    ///
    /// # Errors
    ///
    /// Those of reading the value as `T`.
    pub fn member<T: Element>(object: &DynObject, names: &[&str]) -> Result<T, Error> {
        member_or(object, names, T::missing)
    }

    /// The same, with another missing value.
    ///
    /// # Errors
    ///
    /// Those of reading the value as `T`.
    pub fn member_or<T: Element>(
        object: &DynObject,
        names: &[&str],
        missing: impl Fn() -> T,
    ) -> Result<T, Error> {
        match super::find_member(object, names) {
            None => Ok(missing()),
            Some((owner, name, value)) => T::from_value(value).map_err(|e| {
                let e = e.with_context(Context::member(name, owner.class()));
                super::in_a_base(e, name, owner.class(), object.class())
            }),
        }
    }

    /// A base part read, or its missing value.
    ///
    /// # Errors
    ///
    /// Those of reading the part.
    pub fn base<T: Element>(object: &DynObject) -> Result<T, Error> {
        let FieldType::Record(record) = T::field_type() else {
            return Ok(T::missing());
        };
        match object.base(record.name()) {
            Some(part) => T::from_value(&Value::Object(Box::new(part.clone()))),
            None => Ok(T::missing()),
        }
    }

    /// An object member read.
    ///
    /// # Errors
    ///
    /// `TypeMismatch` for another value; as `T::from_dyn`.
    pub fn object_from<T: FromDyn>(value: &Value, class: &str) -> Result<T, Error> {
        match value {
            Value::Object(object) => T::from_dyn(object),
            other => Err(mismatch(&format!("an object of class {class}"), other)),
        }
    }

    /// The length of an array as its counter.
    #[must_use]
    pub fn counter(len: usize) -> i32 {
        i32::try_from(len).unwrap_or(i32::MAX)
    }

    /// A struct's columns put together.
    #[must_use]
    pub fn record_column(name: &str, len: usize, fields: Vec<(&str, Column)>) -> Column {
        Column::Struct {
            name: String::from(name),
            len,
            fields: fields
                .into_iter()
                .map(|(name, column)| (String::from(name), column))
                .collect(),
        }
    }

    /// The tags and the alternatives of a column of variants.
    ///
    /// # Errors
    ///
    /// `TypeMismatch` for a column of anything else.
    pub fn variants(column: Column, of: &str) -> Result<(Vec<u32>, IntoIter<Column>), Error> {
        match column {
            Column::Union { tags, alternatives } => Ok((tags, alternatives.into_iter())),
            other => Err(crate::columnar::other_kind(
                &other,
                &format!("variants of `{of}`"),
            )),
        }
    }

    /// The entries that picked one alternative, which must be of its type:
    /// a number of another one is another alternative.
    ///
    /// # Errors
    ///
    /// `TypeMismatch` for another type; those of reading the column.
    pub fn alternative<T: Element>(column: Option<Column>) -> Result<IntoIter<T>, Error> {
        let Some(column) = column else {
            return Ok(Vec::new().into_iter());
        };
        if let (FieldType::Scalar(wanted), Column::Values(found)) = (T::field_type(), &column)
            && wanted != found.scalar()
        {
            return Err(Error::type_mismatch(format!(
                "the variant holds {}, where the enum has {}",
                found.type_name(),
                T::field_type()
            )));
        }
        T::from_column(column).map(Vec::into_iter)
    }

    /// The error for an entry whose tag no variant of the enum stands for.
    #[must_use]
    pub fn no_variant(tag: u32, of: &str, variants: usize) -> Error {
        let message = if tag == 0 {
            String::from("a variant that holds nothing (valueless by exception)")
        } else {
            format!(
                "alternative {} of a variant read as `{of}`, which has {variants}",
                tag - 1
            )
        };
        Error::type_mismatch(message)
    }

    /// The error for a value read as an enum.
    #[must_use]
    pub fn not_a_variant(value: &Value, of: &str) -> Error {
        mismatch(&format!("a variant of `{of}`"), value)
    }

    /// The column of variants of these tags and alternatives.
    #[must_use]
    pub fn tags_column(tags: &mut Vec<u32>, alternatives: Vec<Column>) -> Column {
        Column::Union {
            tags: core::mem::take(tags),
            alternatives,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Column, DynObject, Element, Scalars, Value, records, tuple_at};

    #[test]
    fn only_lists_of_objects_are_read_as_their_items() {
        let clones =
            DynObject::new("TClonesArray").with("fObjects", Value::List(vec![Value::I32(4)]));
        assert_eq!(
            Vec::<i32>::from_value(&Value::Object(Box::new(clones))).ok(),
            Some(vec![4])
        );
        let other = DynObject::new("TNamed").with("fObjects", Value::List(vec![Value::I32(4)]));
        assert!(Vec::<i32>::from_value(&Value::Object(Box::new(other))).is_err());
    }

    #[test]
    fn optional_values_are_lists_of_at_most_one() {
        let lists = |offsets: Vec<usize>, values: Vec<i32>| Column::Jagged {
            offsets,
            values: Scalars::I32(values),
        };
        let read = Option::<i32>::from_column(lists(vec![0, 0, 1], vec![7])).ok();
        assert_eq!(read, Some(vec![None, Some(7)]));
        assert!(Option::<i32>::from_column(lists(vec![0, 2], vec![7, 8])).is_err());

        assert_eq!(
            Option::<i32>::from_value(&Value::I32(3)).ok(),
            Some(Some(3))
        );
        assert_eq!(Option::<i32>::from_value(&Value::Null).ok(), Some(None));
        assert_eq!(
            Option::<i32>::from_value(&Value::List(vec![Value::I32(3)])).ok(),
            Some(Some(3))
        );
    }

    /// Values keep the references they hold, as they are, in a list, a
    /// map or a tuple of them: a reference is not replaced by a copy.
    #[test]
    fn values_keep_their_references_in_collections() {
        use std::collections::BTreeMap;
        let named = Value::Object(Box::new(
            DynObject::new("TNamed").with_id(1).with("fName", "a"),
        ));
        let to = Value::Ref(crate::ObjectRef::new(1, "TNamed"));
        let both = vec![named.clone(), to.clone()];
        let objects = |v: Value| Column::Objects(vec![v]);
        let lists = Vec::<Value>::from_column(objects(Value::List(both.clone())));
        assert_eq!(lists.expect("lists"), std::slice::from_ref(&both));
        let map = BTreeMap::from([(1, named.clone()), (2, to.clone())]);
        let maps = BTreeMap::<i32, Value>::from_column(objects(map.to_value()));
        assert_eq!(maps.expect("maps"), [map]);
        let pair = (named.clone(), to.clone());
        let pairs = <(Value, Value)>::from_column(objects(pair.to_value()));
        assert_eq!(pairs.expect("pairs"), [pair]);
    }

    /// A tuple's members go by the names `_0`, `_1`, …, and by their places
    /// where one has another name.
    #[test]
    fn tuple_members_go_by_name() {
        let at = |names: &[&str]| -> Vec<Option<usize>> {
            let members: Vec<(&str, ())> = names.iter().map(|n| (*n, ())).collect();
            (0..names.len()).map(|i| tuple_at(&members, i)).collect()
        };
        assert_eq!(at(&["_0", "_1", "_2"]), [Some(0), Some(1), Some(2)]);
        assert_eq!(at(&["_2", "_1", "_0"]), [Some(2), Some(1), Some(0)]);
        assert_eq!(at(&["first", "second"]), [Some(0), Some(1)]);
        assert_eq!(at(&["_1", "x"]), [Some(0), Some(1)]);
        assert_eq!(at(&["_1", "_"]), [Some(0), Some(1)]);
        assert_eq!(at(&["_1", "_2"]), [None, Some(0)]);
        assert_eq!(at(&["_0", "_0"]), [Some(0), None]);
        assert_eq!(tuple_at::<&str, ()>(&[("_0", ())], 1), None);
        let many: Vec<(String, ())> = (0..11).rev().map(|i| (format!("_{i}"), ())).collect();
        assert_eq!(tuple_at(&many, 10), Some(0));
    }

    /// A member that is missing is said, and no other is read for it.
    #[test]
    fn a_tuple_without_a_member_is_refused() {
        let both = |names: [&str; 2]| {
            let object = names
                .iter()
                .zip([1, 2])
                .fold(DynObject::new("tuple<int,int>"), |o, (name, v)| {
                    o.with(*name, Value::I32(v))
                });
            let columns = Column::Struct {
                name: "tuple<int,int>".to_owned(),
                len: 1,
                fields: names
                    .iter()
                    .zip([1, 2])
                    .map(|(name, v)| ((*name).to_owned(), Column::Values(Scalars::I32(vec![v]))))
                    .collect(),
            };
            let value = <(i32, i32)>::from_value(&Value::Object(Box::new(object)));
            let column = <(i32, i32)>::from_column(columns).map(|v| v[0]);
            [value, column]
        };
        for read in both(["_1", "_0"]) {
            assert_eq!(read.expect("by name"), (2, 1));
        }
        for (names, missing) in [(["_0", "_2"], "`_1`"), (["_1", "_2"], "`_0`")] {
            for read in both(names) {
                let e = read.expect_err("a member is missing");
                assert_eq!(e.kind(), crate::ErrorKind::TypeMismatch, "{e}");
                let said = format!(
                    "a tuple without a member {missing}: its members are [{}]",
                    names.join(", ")
                );
                assert!(e.to_string().contains(&said), "{e}");
            }
        }
    }

    #[test]
    fn records_of_another_class_are_refused() {
        let of = |name: &str| Column::Struct {
            name: name.to_owned(),
            len: 0,
            fields: Vec::new(),
        };
        assert!(records(of("B"), "A").is_err());
        assert!(records(of("A"), "A").is_ok());
        assert!(records(of(""), "A").is_ok());
    }

    /// What a builder holds: how many entries, and about how many bytes,
    /// on which the writer of an `RNTuple` closes a cluster. A list's end
    /// takes 4 bytes, besides its items'; a string 5, besides its text.
    #[test]
    fn builders_count_their_entries_and_bytes() {
        use super::{Builder, Named, Object, Owned};
        use std::collections::{BTreeMap, BTreeSet};

        let mut numbers = <i32 as Element>::Builder::default();
        assert!(numbers.is_empty());
        numbers.push(&1);
        assert!(!numbers.is_empty());

        let mut owned = <Owned<i32> as Element>::Builder::default();
        owned.push(&Owned(Some(Box::new(1))));
        owned.push(&Owned(None));
        assert_eq!(owned.bytes(), 4 + 2 * 4);

        let mut optional = <Option<i32> as Element>::Builder::default();
        for item in [Some(1), None, Some(2)] {
            optional.push(&item);
        }
        assert_eq!(optional.bytes(), 2 * 4 + 3 * 4);

        let mut sets = <BTreeSet<i32> as Element>::Builder::default();
        for set in [BTreeSet::from([1, 2]), BTreeSet::from([3]), BTreeSet::new()] {
            sets.push(&set);
        }
        assert_eq!(sets.len(), 3);
        assert_eq!(sets.bytes(), 3 * 4 + 3 * 4);

        // Keys of 4 bytes, values of 8, and the ends of the maps.
        let mut maps = <BTreeMap<i32, f64> as Element>::Builder::default();
        for map in [
            BTreeMap::from([(1, 1.0), (2, 2.0)]),
            BTreeMap::new(),
            BTreeMap::from([(3, 3.0)]),
        ] {
            maps.push(&map);
        }
        assert_eq!(maps.len(), 3);
        assert_eq!(maps.bytes(), 3 * 4 + 3 * 8 + 3 * 4);

        let mut values = <Value as Element>::Builder::default();
        for value in [Value::I32(1), Value::Null, Value::I32(2)] {
            values.push(&value);
        }
        assert_eq!(values.len(), 3);
        assert_eq!(values.bytes(), 3 * size_of::<Value>());

        let mut objects = <Object as Element>::Builder::default();
        for _ in 0..3 {
            objects.push(&Object::default());
        }
        assert_eq!(objects.bytes(), 3 * 8);

        // Two `TObject`s, the names `ab` and `x`, the titles `cde` and ``.
        let mut named = <Named as Element>::Builder::default();
        named.push(&Named::new("ab", "cde"));
        named.push(&Named::new("x", ""));
        assert_eq!(named.len(), 2);
        assert_eq!(named.bytes(), 2 * 8 + (3 + 2 * 5) + (3 + 2 * 5));
    }

    /// Records read from columns say how many there are.
    #[test]
    fn fields_say_how_many_records_they_hold() {
        let fields = |len| super::Fields {
            class: "C".to_owned(),
            len,
            columns: Vec::new(),
            bases_left: 0,
        };
        assert!(fields(0).is_empty());
        assert!(!fields(3).is_empty());
        assert_eq!(fields(3).len(), 3);
    }

    /// A row counts one value for each field that is not a list, and the
    /// items of each list.
    #[test]
    fn rows_count_the_values_of_their_fields() {
        use super::Row;
        let mut counts = Vec::new();
        Row::counts(&(5_i32, vec![1_i32, 2, 3]), &mut counts);
        assert_eq!(counts, [1, 3]);
    }

    /// A tuple row takes one name for each of its fields, no fewer.
    #[test]
    fn tuple_rows_take_a_name_for_each_field() {
        use super::named_fields;
        use crate::core::error::ErrorKind;
        let e = named_fields::<(i32, f32)>(Some(vec!["a".to_owned()]))
            .expect_err("one name for two fields");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        let fields = named_fields::<(i32, f32)>(Some(vec!["a".to_owned(), "b".to_owned()]))
            .expect("two names");
        let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
    }

    /// Tag 0 is a variant that holds nothing; tag `n` is alternative `n - 1`.
    #[test]
    fn variant_tags_count_from_one() {
        use super::__private::no_variant;
        let e = no_variant(0, "E", 2).to_string();
        assert!(e.contains("valueless by exception"), "{e}");
        let e = no_variant(2, "E", 2).to_string();
        assert!(
            e.contains("alternative 1 of a variant read as `E`, which has 2"),
            "{e}"
        );
    }
}
