//! Objects without a Rust model: [`DynObject`], [`Value`], [`Scalars`].

use super::refs::ObjectRef;
use super::undecoded::{Named, Undecoded};
use super::{Scalar, StreamerSet};
use core::fmt;
use core::num::NonZeroU32;
use std::sync::Arc;

use crate::core::error::{Context, Error, Result};

/// An object of any class, decoded from the class description in the file.
///
/// Members are looked up by their on-disk names (`fEntries`), through base
/// classes too. To write one, build it with [`DynObject::new`] and
/// [`with`](DynObject::with): members not set are written as zero or empty,
/// and members are matched to the class description by name, whichever
/// base they belong to.
///
/// An object read by a decoder of a hand-written streamer
/// ([`Decoders`](crate::streamer::Decoders)), or one holding such an
/// object, cannot be written.
///
/// Two objects are equal when their classes, versions, bases, members and
/// [ids](DynObject::id) are: a [`Value::Ref`] is equal to another naming the
/// same id, so two values read from the same objects are equal, and one
/// built in code (without ids) is not equal to one read. Ids count the
/// objects read before: to compare objects read from different places,
/// compare their [`with_canonical_ids`](DynObject::with_canonical_ids).
/// Equality ignores the [layout](DynObject::layout_checksum) an object was
/// read with.
#[derive(Clone, PartialEq)]
pub struct DynObject {
    /// Shared with the class description and the other objects of the
    /// class, as member names are: decoded objects are many.
    class: Arc<str>,
    version: i16,
    bases: Vec<DynObject>,
    members: Vec<(Arc<str>, Value)>,
    source: Bookkeeping,
    id: Id,
}

/// The id [`Value::Ref`]s name an object by, plus one, to fit in a
/// `DynObject`'s padding.
#[derive(Clone, Copy, Default, PartialEq)]
struct Id(Option<NonZeroU32>);

impl Id {
    fn new(id: Option<u32>) -> Self {
        Self(id.and_then(|id| NonZeroU32::new(id.wrapping_add(1))))
    }

    fn get(self) -> Option<u32> {
        self.0.map(|id| id.get() - 1)
    }
}

/// The class descriptions of the file an object was read from: writing it
/// back uses them, so classes the crate does not describe itself (a fitted
/// `TF1`) are written as the file had them; or why a class of the program
/// has none. Not part of the object's value.
#[derive(Clone)]
enum Source {
    None,
    Set(Arc<StreamerSet>),
    Undescribed(Arc<str>),
}

/// What an object keeps beside its value (its source, whether a decoder
/// read it), boxed: most objects (those inside others)
/// have none, and decoded objects are many.
#[derive(Clone, Default)]
struct Bookkeeping(Option<Box<Kept>>);

/// The bookkeeping of an object that has some.
#[derive(Clone)]
struct Kept {
    source: Source,
    /// Whether a decoder of a hand-written streamer read it.
    decoded: bool,
    /// The checksum of the layout it was read with, of a class described
    /// with two at its version: what it is written with again.
    layout: Option<u32>,
    /// Where it was in the key it was read from, if something undecoded there
    /// may point to it.
    named: Option<Named>,
}

impl PartialEq for Bookkeeping {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Bookkeeping {
    fn source(&self) -> &Source {
        self.0.as_ref().map_or(&Source::None, |b| &b.source)
    }

    fn get(&mut self) -> &mut Kept {
        self.0.get_or_insert_with(|| {
            Box::new(Kept {
                source: Source::None,
                decoded: false,
                layout: None,
                named: None,
            })
        })
    }
}

/// Dropped iteratively: objects nest hundreds deep (a geometry), deeper
/// than a small thread's stack holds of the recursive drop.
impl Drop for DynObject {
    fn drop(&mut self) {
        let leaf = |v: &Value| !matches!(v, Value::Object(_) | Value::List(_));
        if self.bases.is_empty() && self.members.iter().all(|(_, v)| leaf(v)) {
            return;
        }
        let mut values: Vec<Value> = Vec::new();
        let take = |o: &mut DynObject, values: &mut Vec<Value>| {
            values.extend(o.bases.drain(..).map(|b| Value::Object(Box::new(b))));
            values.extend(
                o.members
                    .iter_mut()
                    .filter(|(_, v)| !leaf(v))
                    .map(|(_, v)| core::mem::replace(v, Value::Null)),
            );
        };
        take(self, &mut values);
        while let Some(v) = values.pop() {
            match v {
                // Emptied first, then dropped: no deeper than here.
                Value::Object(mut o) => take(&mut o, &mut values),
                Value::List(items) => values.extend(items),
                _ => {}
            }
        }
    }
}

// The derived output, without `source`, which is not part of the value.
#[allow(
    clippy::missing_fields_in_debug,
    reason = "`source` and `decoded` are bookkeeping, not part of the object"
)]
impl fmt::Debug for DynObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("DynObject");
        if let Some(id) = self.id.get() {
            d.field("id", &id);
        }
        d.field("class", &self.class)
            .field("version", &self.version)
            .field("bases", &self.bases)
            .field("members", &self.members)
            .finish()
    }
}

impl DynObject {
    /// An empty object of `class`, to be written with the newest class
    /// description known.
    pub fn new(class: impl Into<String>) -> Self {
        Self::with_version(Arc::<str>::from(class.into()), 0)
    }

    fn empty(class: Arc<str>) -> Self {
        Self {
            class,
            version: 0,
            bases: Vec::new(),
            members: Vec::new(),
            source: Bookkeeping::default(),
            id: Id::default(),
        }
    }

    /// The id references to this object name it by: objects read behind a
    /// pointer have one, numbered in the order they were read (the key's
    /// own object is 0).
    pub fn id(&self) -> Option<u32> {
        self.id.get()
    }

    /// Sets the id [`Value::Ref`]s name this object by when it is written
    /// (up to `u32::MAX - 1`; `u32::MAX` is none).
    pub fn set_id(&mut self, id: Option<u32>) -> &mut Self {
        self.id = Id::new(id);
        self
    }

    /// [`set_id`](Self::set_id), by value, for building.
    #[must_use]
    pub fn with_id(mut self, id: u32) -> Self {
        self.id = Id::new(Some(id));
        self
    }

    /// Notes that a decoder of a hand-written streamer read the object.
    pub(crate) fn set_decoded(&mut self) {
        self.source.get().decoded = true;
    }

    /// Whether a decoder of a hand-written streamer read the object.
    pub(crate) fn is_decoded(&self) -> bool {
        self.source.0.as_ref().is_some_and(|b| b.decoded)
    }

    /// Notes where the object was in its key, which something undecoded
    /// there may name.
    pub(crate) fn set_named(&mut self, named: Named) {
        self.source.get().named = Some(named);
    }

    /// Where the object was in its key, if something undecoded there may
    /// name it.
    pub(crate) fn named(&self) -> Option<&Named> {
        self.source.0.as_ref().and_then(|b| b.named.as_ref())
    }

    /// Notes the checksum of the layout the object was read with, of a
    /// class described with two at its version.
    pub(crate) fn set_layout_checksum(&mut self, checksum: u32) {
        self.source.get().layout = Some(checksum);
    }

    /// The checksum of the description the object was read with, when its
    /// file describes its class with two layouts at its version (files
    /// written by two builds of a class). Such an object is written with
    /// that description again; at version 1 or less, after a version 0
    /// and the checksum, as ROOT writes it, so that a reader tells the
    /// layouts apart.
    ///
    /// Equality ignores it, as it ignores the file an object was read from:
    /// two objects of equal members, one read with such a layout and one
    /// built in code, compare equal and may be written with other
    /// descriptions.
    pub fn layout_checksum(&self) -> Option<u32> {
        self.source.0.as_ref().and_then(|b| b.layout)
    }

    /// The descriptions of the file the object was read from.
    pub(crate) fn source(&self) -> Option<&Arc<StreamerSet>> {
        match self.source.source() {
            Source::Set(set) => Some(set),
            Source::None | Source::Undescribed(_) => None,
        }
    }

    /// Why the object's class has no description, if that is known.
    pub(crate) fn undescribed(&self) -> Option<&Arc<str>> {
        match self.source.source() {
            Source::Undescribed(why) => Some(why),
            Source::None | Source::Set(_) => None,
        }
    }

    /// Records why the object's class has no description.
    pub(crate) fn set_undescribed(&mut self, why: Arc<str>) {
        self.source.get().source = Source::Undescribed(why);
    }

    /// Records the descriptions of the file the object was read from.
    pub(crate) fn set_source(&mut self, set: Arc<StreamerSet>) {
        self.source.get().source = Source::Set(set);
    }

    /// The object without its bases and members.
    pub(crate) fn clone_shallow(&self) -> Self {
        Self {
            class: self.class.clone(),
            version: self.version,
            bases: Vec::new(),
            members: Vec::new(),
            source: self.source.clone(),
            id: self.id,
        }
    }

    pub(crate) fn with_version(class: impl Into<Arc<str>>, version: i16) -> Self {
        let mut o = Self::empty(class.into());
        o.version = version;
        o
    }

    /// The class name.
    pub fn class(&self) -> &str {
        &self.class
    }

    /// The class version it was read with (0 for objects built in code).
    pub fn version(&self) -> i16 {
        self.version
    }

    /// The base-class parts, in streaming order.
    pub fn bases(&self) -> &[DynObject] {
        &self.bases
    }

    /// The base-class part of class `class`, searched through every level.
    pub fn base(&self, class: &str) -> Option<&DynObject> {
        self.bases.iter().find_map(|b| {
            if &*b.class == class {
                Some(b)
            } else {
                b.base(class)
            }
        })
    }

    /// This class's own members (not those of its bases), in streaming order.
    pub fn members(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.members.iter().map(|(n, v)| (&**n, v))
    }

    /// A member by name, searched in this class, then in its bases.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.members
            .iter()
            .find_map(|(n, v)| (&**n == name).then_some(v))
            .or_else(|| self.bases.iter().find_map(|b| b.get(name)))
    }

    /// A member by name, as [`get`](Self::get), or a `NotFound` error naming
    /// the class.
    ///
    /// # Errors
    ///
    /// `NotFound` if no member has that name.
    pub fn member(&self, name: &str) -> Result<&Value> {
        self.get(name)
            .ok_or_else(|| Error::not_found(format!("class {} has no member {name}", self.class)))
    }

    /// A member by name, as [`get`](Self::get), to change in place.
    pub(crate) fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        if let Some(i) = self.members.iter().position(|(n, _)| &**n == name) {
            return self.members.get_mut(i).map(|(_, v)| v);
        }
        self.bases.iter_mut().find_map(|b| b.get_mut(name))
    }

    /// Sets a member: replaces it where it is (in this class or a base), or
    /// adds it to this class.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        let name: Arc<str> = Arc::from(name.into());
        let value = value.into();
        match self.get_mut(&name) {
            Some(slot) => *slot = value,
            None => self.members.push((name, value)),
        }
        self
    }

    /// [`set`](Self::set), by value, for building.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.set(name, value);
        self
    }

    /// Adds a base-class part, for building.
    #[must_use]
    pub fn with_base(mut self, base: DynObject) -> Self {
        self.bases.push(base);
        self
    }

    pub(crate) fn push_base(&mut self, base: DynObject) {
        self.bases.push(base);
    }

    /// Makes room for members.
    pub(crate) fn reserve_members(&mut self, n: usize) {
        self.members.reserve_exact(n);
    }

    /// Makes room for bases and members.
    pub(crate) fn reserve_parts(&mut self, bases: usize, members: usize) {
        self.bases.reserve_exact(bases);
        self.members.reserve_exact(members);
    }

    /// The room for bases and members.
    #[cfg(test)]
    pub(crate) fn capacities(&self) -> (usize, usize) {
        (self.bases.capacity(), self.members.capacity())
    }

    pub(crate) fn push_member(&mut self, name: impl Into<Arc<str>>, value: Value) {
        self.members.push((name.into(), value));
    }

    pub(crate) fn members_mut(&mut self) -> &mut [(Arc<str>, Value)] {
        &mut self.members
    }

    pub(crate) fn bases_mut(&mut self) -> &mut [DynObject] {
        &mut self.bases
    }

    /// Its bases and its own members, to change both.
    pub(crate) fn parts_mut(&mut self) -> (&mut [DynObject], &mut [(Arc<str>, Value)]) {
        (&mut self.bases, &mut self.members)
    }

    pub(crate) fn own_members(&self) -> &[(Arc<str>, Value)] {
        &self.members
    }

    /// A numeric member as `f64`.
    ///
    /// # Errors
    ///
    /// `NotFound`, or `TypeMismatch` if the member is not numeric.
    pub fn f64(&self, name: &str) -> Result<f64> {
        self.member(name)?
            .try_into()
            .map_err(|e: Error| e.with_context(Context::member(name, &*self.class)))
    }

    /// A string member.
    ///
    /// # Errors
    ///
    /// `NotFound`, or `TypeMismatch` if the member is not a string.
    pub fn str(&self, name: &str) -> Result<&str> {
        let v = self.member(name)?;
        v.as_str().ok_or_else(|| {
            v.mismatch("a string")
                .with_context(Context::member(name, &*self.class))
        })
    }
}

/// A typed array, as stored in the file.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Scalars {
    /// `Bool_t[]`.
    Bool(Vec<bool>),
    /// `Char_t[]`.
    I8(Vec<i8>),
    /// `UChar_t[]`.
    U8(Vec<u8>),
    /// `Short_t[]`.
    I16(Vec<i16>),
    /// `UShort_t[]`.
    U16(Vec<u16>),
    /// `Int_t[]`.
    I32(Vec<i32>),
    /// `UInt_t[]`.
    U32(Vec<u32>),
    /// `Long64_t[]`.
    I64(Vec<i64>),
    /// `ULong64_t[]`.
    U64(Vec<u64>),
    /// `Float_t[]` (and `Float16_t[]`).
    F32(Vec<f32>),
    /// `Double_t[]` (and `Double32_t[]`).
    F64(Vec<f64>),
}

macro_rules! for_each_array {
    ($a:expr, $v:ident => $e:expr) => {
        match $a {
            Scalars::Bool($v) => $e,
            Scalars::I8($v) => $e,
            Scalars::U8($v) => $e,
            Scalars::I16($v) => $e,
            Scalars::U16($v) => $e,
            Scalars::I32($v) => $e,
            Scalars::U32($v) => $e,
            Scalars::I64($v) => $e,
            Scalars::U64($v) => $e,
            Scalars::F32($v) => $e,
            Scalars::F64($v) => $e,
        }
    };
}
pub(crate) use for_each_array;

impl Scalars {
    /// `n` zeros of a type.
    pub(crate) fn zeros(s: Scalar, n: usize) -> Self {
        match s {
            Scalar::Bool => Scalars::Bool(vec![false; n]),
            Scalar::I8 => Scalars::I8(vec![0; n]),
            Scalar::U8 => Scalars::U8(vec![0; n]),
            Scalar::I16 => Scalars::I16(vec![0; n]),
            Scalar::U16 => Scalars::U16(vec![0; n]),
            Scalar::I32 => Scalars::I32(vec![0; n]),
            Scalar::U32 => Scalars::U32(vec![0; n]),
            Scalar::I64 => Scalars::I64(vec![0; n]),
            Scalar::U64 => Scalars::U64(vec![0; n]),
            Scalar::F32 | Scalar::Float16(_) => Scalars::F32(vec![0.0; n]),
            _ => Scalars::F64(vec![0.0; n]),
        }
    }

    /// The number of values.
    pub fn len(&self) -> usize {
        for_each_array!(self, v => v.len())
    }

    /// Whether there are no values.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The value at `i` as `f64` (exact for every type but 64-bit integers
    /// beyond 2^53).
    #[expect(
        clippy::cast_precision_loss,
        reason = "documented: 64-bit integers convert like `as f64`"
    )]
    pub fn get_f64(&self, i: usize) -> Option<f64> {
        Some(match self {
            Self::Bool(v) => f64::from(u8::from(*v.get(i)?)),
            Self::I8(v) => f64::from(*v.get(i)?),
            Self::U8(v) => f64::from(*v.get(i)?),
            Self::I16(v) => f64::from(*v.get(i)?),
            Self::U16(v) => f64::from(*v.get(i)?),
            Self::I32(v) => f64::from(*v.get(i)?),
            Self::U32(v) => f64::from(*v.get(i)?),
            Self::I64(v) => *v.get(i)? as f64,
            Self::U64(v) => *v.get(i)? as f64,
            Self::F32(v) => f64::from(*v.get(i)?),
            Self::F64(v) => *v.get(i)?,
        })
    }

    /// The value at `i`.
    pub fn get(&self, i: usize) -> Option<Value> {
        Some(match self {
            Self::Bool(v) => Value::Bool(*v.get(i)?),
            Self::I8(v) => Value::I8(*v.get(i)?),
            Self::U8(v) => Value::U8(*v.get(i)?),
            Self::I16(v) => Value::I16(*v.get(i)?),
            Self::U16(v) => Value::U16(*v.get(i)?),
            Self::I32(v) => Value::I32(*v.get(i)?),
            Self::U32(v) => Value::U32(*v.get(i)?),
            Self::I64(v) => Value::I64(*v.get(i)?),
            Self::U64(v) => Value::U64(*v.get(i)?),
            Self::F32(v) => Value::F32(*v.get(i)?),
            Self::F64(v) => Value::F64(*v.get(i)?),
        })
    }

    /// Every value, a [`Value`] each: the element type matched once, not
    /// once a value.
    pub(crate) fn into_values(self) -> Vec<Value> {
        macro_rules! each {
            ($($v:ident),*) => {
                match self {
                    $(Self::$v(v) => v.into_iter().map(Value::$v).collect(),)*
                }
            };
        }
        each!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64)
    }

    /// All values as `f64`.
    pub fn to_f64_vec(&self) -> Vec<f64> {
        (0..self.len()).filter_map(|i| self.get_f64(i)).collect()
    }

    /// The element type's name, for messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::I8(_) => "i8",
            Self::U8(_) => "u8",
            Self::I16(_) => "i16",
            Self::U16(_) => "u16",
            Self::I32(_) => "i32",
            Self::U32(_) => "u32",
            Self::I64(_) => "i64",
            Self::U64(_) => "u64",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
        }
    }
}

/// One member's value.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// A null pointer.
    Null,
    /// `Bool_t`.
    Bool(bool),
    /// `Char_t`.
    I8(i8),
    /// `UChar_t`.
    U8(u8),
    /// `Short_t`.
    I16(i16),
    /// `UShort_t`.
    U16(u16),
    /// `Int_t`.
    I32(i32),
    /// `UInt_t`.
    U32(u32),
    /// `Long64_t`.
    I64(i64),
    /// `ULong64_t`.
    U64(u64),
    /// `Float_t` (and `Float16_t`).
    F32(f32),
    /// `Double_t` (and `Double32_t`).
    F64(f64),
    /// `TString`, `std::string` or `char*`.
    String(String),
    /// An array of a basic type.
    Array(Scalars),
    /// A collection of values (`TList`, `std::vector<T>` of non-basic `T`, …).
    List(Vec<Value>),
    /// An object.
    Object(Box<DynObject>),
    /// A pointer to an object read before it in the same key (or tree
    /// entry), or to one that contains it: the object is where it was read
    /// first, and [`ObjectIndex`](crate::ObjectIndex) finds it.
    Ref(ObjectRef),
    /// A member, or the object of a key, this version cannot decode, kept
    /// as its bytes, and written back with them.
    ///
    /// Bytes that say a class by its place in the key, as ROOT does from the
    /// second time on, say it by its new place where they are written. Those
    /// with a number that may be the place of another object, a pointer to
    /// it, are written only where that object is at the same place: else the
    /// write is refused with `Unsupported`, as nothing tells a pointer from
    /// an integer, or from four bytes of other data that happen to be such a
    /// number. Not noticed are a pointer to the key's own object (the
    /// number 1), which is to that of the key it is written in, and in a
    /// tree, pointers to its branches, its leaves and the list of its user
    /// info; nor a class said by its place without the byte count ROOT
    /// writes before it, which may be any number. The number of a process in
    /// a reference (`TRef`) stays that of the file it was read from. A
    /// pointer of another object to one inside these bytes is read as null.
    /// Where several pointers name these bytes, each has a copy of them, and
    /// is written with its own.
    Opaque {
        /// The member's class or type name.
        class: String,
        /// The streamed bytes, header included.
        bytes: Undecoded,
    },
}

impl Value {
    /// The variant's name, for messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::I8(_) => "i8",
            Self::U8(_) => "u8",
            Self::I16(_) => "i16",
            Self::U16(_) => "u16",
            Self::I32(_) => "i32",
            Self::U32(_) => "u32",
            Self::I64(_) => "i64",
            Self::U64(_) => "u64",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::List(_) => "list",
            Self::Object(_) => "object",
            Self::Ref(_) => "reference",
            Self::Opaque { .. } => "opaque",
        }
    }

    /// A number as `f64` (integers beyond 2^53 lose precision).
    #[expect(
        clippy::cast_precision_loss,
        reason = "documented: 64-bit integers convert like `as f64`"
    )]
    pub fn as_f64(&self) -> Option<f64> {
        Some(match *self {
            Self::Bool(v) => f64::from(u8::from(v)),
            Self::I8(v) => f64::from(v),
            Self::U8(v) => f64::from(v),
            Self::I16(v) => f64::from(v),
            Self::U16(v) => f64::from(v),
            Self::I32(v) => f64::from(v),
            Self::U32(v) => f64::from(v),
            Self::I64(v) => v as f64,
            Self::U64(v) => v as f64,
            Self::F32(v) => f64::from(v),
            Self::F64(v) => v,
            _ => return None,
        })
    }

    /// An integer (or `bool`) as `i64`; `None` for floats and for `u64`
    /// values above `i64::MAX`.
    pub fn as_i64(&self) -> Option<i64> {
        Some(match *self {
            Self::Bool(v) => i64::from(v),
            Self::I8(v) => i64::from(v),
            Self::U8(v) => i64::from(v),
            Self::I16(v) => i64::from(v),
            Self::U16(v) => i64::from(v),
            Self::I32(v) => i64::from(v),
            Self::U32(v) => i64::from(v),
            Self::I64(v) => v,
            Self::U64(v) => i64::try_from(v).ok()?,
            _ => return None,
        })
    }

    /// A string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    /// An array.
    pub fn as_array(&self) -> Option<&Scalars> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    /// A list.
    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Self::List(l) => Some(l),
            _ => None,
        }
    }

    /// An object; `None` for a [`Ref`](Self::Ref) to one, which an
    /// [`ObjectIndex`](crate::ObjectIndex) (`obj.index()`) resolves.
    pub fn as_object(&self) -> Option<&DynObject> {
        match self {
            Self::Object(o) => Some(o),
            _ => None,
        }
    }

    /// A reference to another object.
    pub fn as_object_ref(&self) -> Option<&ObjectRef> {
        match self {
            Self::Ref(r) => Some(r),
            _ => None,
        }
    }

    /// Whether this is a null pointer.
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    #[cold]
    pub(crate) fn mismatch(&self, expected: &str) -> Error {
        match self {
            Self::Ref(r) => Error::type_mismatch(format!(
                "expected {expected}, found a reference ({r}): `expanded()` copies the \
                 objects referred to in place"
            )),
            _ => Error::type_mismatch(format!("expected {expected}, found {}", self.type_name())),
        }
    }
}

/// Calls `f` on each object in `value`, its bases and the objects in its
/// members included.
pub(crate) fn each_object(value: &mut Value, f: &mut dyn FnMut(&mut DynObject)) {
    let mut values = vec![value];
    let mut objects: Vec<&mut DynObject> = Vec::new();
    loop {
        if let Some(o) = objects.pop() {
            f(o);
            let (bases, members) = o.parts_mut();
            objects.extend(bases.iter_mut());
            values.extend(members.iter_mut().map(|(_, v)| v));
        } else if let Some(v) = values.pop() {
            match v {
                Value::Object(o) => objects.push(o),
                Value::List(items) => values.extend(items.iter_mut()),
                _ => {}
            }
        } else {
            return;
        }
    }
}

macro_rules! value_from {
    ($($t:ty => $v:ident),* $(,)?) => {$(
        impl From<$t> for Value {
            fn from(v: $t) -> Self { Self::$v(v) }
        }
        impl From<Vec<$t>> for Scalars {
            fn from(v: Vec<$t>) -> Self { Self::$v(v) }
        }
        impl From<Vec<$t>> for Value {
            fn from(v: Vec<$t>) -> Self { Self::Array(Scalars::$v(v)) }
        }
    )*};
}
value_from!(bool => Bool, i8 => I8, u8 => U8, i16 => I16, u16 => U16, i32 => I32, u32 => U32,
    i64 => I64, u64 => U64, f32 => F32, f64 => F64);

impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<Scalars> for Value {
    fn from(v: Scalars) -> Self {
        Self::Array(v)
    }
}

impl From<DynObject> for Value {
    fn from(v: DynObject) -> Self {
        Self::Object(Box::new(v))
    }
}

impl From<ObjectRef> for Value {
    fn from(v: ObjectRef) -> Self {
        Self::Ref(v)
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Self::List(v)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}

impl TryFrom<&Value> for f64 {
    type Error = Error;
    fn try_from(v: &Value) -> Result<Self> {
        v.as_f64().ok_or_else(|| v.mismatch("a number"))
    }
}

impl TryFrom<&Value> for i64 {
    type Error = Error;
    fn try_from(v: &Value) -> Result<Self> {
        v.as_i64().ok_or_else(|| v.mismatch("an integer"))
    }
}

macro_rules! try_from_int {
    ($($t:ty),*) => {$(
        impl TryFrom<&Value> for $t {
            type Error = Error;
            fn try_from(v: &Value) -> Result<Self> {
                v.as_i64()
                    .and_then(|i| <$t>::try_from(i).ok())
                    .ok_or_else(|| v.mismatch(concat!("an integer that fits ", stringify!($t))))
            }
        }
    )*};
}
try_from_int!(i32, u32, i16, u16, u8, usize);

impl TryFrom<&Value> for bool {
    type Error = Error;
    fn try_from(v: &Value) -> Result<Self> {
        match v {
            Value::Bool(b) => Ok(*b),
            _ => v
                .as_i64()
                .map(|i| i != 0)
                .ok_or_else(|| v.mismatch("a bool")),
        }
    }
}

impl TryFrom<&Value> for String {
    type Error = Error;
    fn try_from(v: &Value) -> Result<Self> {
        v.as_str()
            .map(str::to_owned)
            .ok_or_else(|| v.mismatch("a string"))
    }
}

impl TryFrom<&Value> for Vec<f64> {
    type Error = Error;
    fn try_from(v: &Value) -> Result<Self> {
        match v {
            Value::Array(a) => Ok(a.to_f64_vec()),
            Value::Null => Ok(Vec::new()),
            _ => Err(v.mismatch("an array")),
        }
    }
}

impl fmt::Display for Value {
    /// A compact rendering: arrays longer than 8 values are elided.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::I8(v) => write!(f, "{v}"),
            Self::U8(v) => write!(f, "{v}"),
            Self::I16(v) => write!(f, "{v}"),
            Self::U16(v) => write!(f, "{v}"),
            Self::I32(v) => write!(f, "{v}"),
            Self::U32(v) => write!(f, "{v}"),
            Self::I64(v) => write!(f, "{v}"),
            Self::U64(v) => write!(f, "{v}"),
            Self::F32(v) => write!(f, "{v}"),
            Self::F64(v) => write!(f, "{v}"),
            Self::String(s) => write!(f, "{s:?}"),
            Self::Array(a) => {
                write!(f, "[{}; {}] [", a.type_name(), a.len())?;
                for i in 0..a.len().min(8) {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    for_each_array!(a, v => if let Some(x) = v.get(i) { write!(f, "{x}")?; });
                }
                if a.len() > 8 {
                    f.write_str(", …")?;
                }
                f.write_str("]")
            }
            Self::List(l) => write!(f, "list of {}", l.len()),
            Self::Object(o) => write!(f, "{}", o.class()),
            Self::Ref(r) => write!(f, "{r}"),
            Self::Opaque { class, bytes } => {
                write!(f, "<{class}: {} undecoded bytes>", bytes.len())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;

    /// Booleans and small unsigned integers are numbers too; integers are
    /// true when not 0; a null array is empty.
    #[test]
    fn small_values_convert_as_numbers() {
        assert_eq!(Value::Bool(true).as_f64(), Some(1.0));
        assert_eq!(Value::Bool(false).as_f64(), Some(0.0));
        assert_eq!(Value::U8(7).as_f64(), Some(7.0));
        assert_eq!(Value::U16(300).as_f64(), Some(300.0));
        assert!(bool::try_from(&Value::I32(5)).expect("bool"));
        assert!(!bool::try_from(&Value::I32(0)).expect("bool"));
        assert!(bool::try_from(&Value::Bool(true)).expect("bool"));
        assert_eq!(
            Vec::<f64>::try_from(&Value::Null).expect("empty"),
            Vec::<f64>::new()
        );
    }

    /// Arrays are shown with their first 8 values, separated by commas,
    /// and an ellipsis only past 8.
    #[test]
    fn arrays_are_shown_up_to_8_values() {
        let shown = |n: i32| {
            let text = Value::Array(Scalars::I32((1..=n).collect())).to_string();
            let start = text.find("] [").expect("values") + 2;
            text.get(start..).expect("values").to_owned()
        };
        assert_eq!(shown(3), "[1, 2, 3]");
        assert_eq!(shown(8), "[1, 2, 3, 4, 5, 6, 7, 8]");
        assert_eq!(shown(9), "[1, 2, 3, 4, 5, 6, 7, 8, …]");
    }

    #[test]
    fn members_are_found_through_bases() {
        let named = DynObject::new("TNamed")
            .with("fName", "h")
            .with("fTitle", "t");
        let mut h = DynObject::new("TH1").with_base(named).with("fEntries", 3.0);
        assert_eq!(h.str("fName").expect("name"), "h");
        assert_eq!(h.f64("fEntries").expect("entries"), 3.0);
        h.set("fTitle", "new");
        assert_eq!(
            h.base("TNamed").and_then(|b| b.get("fTitle")),
            Some(&Value::from("new"))
        );
        assert_eq!(
            h.member("fNope").expect_err("missing").kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            i32::try_from(&Value::I64(1 << 40))
                .expect_err("overflow")
                .kind(),
            ErrorKind::TypeMismatch
        );
    }

    /// Objects nested far deeper than a small thread's stack holds of a
    /// recursive drop are dropped: through members, bases, and lists.
    #[test]
    fn deep_objects_drop_on_a_small_stack() {
        const DEEP: usize = 20_000;
        let mut members = DynObject::new("Leaf");
        let mut bases = DynObject::new("Leaf");
        let mut lists = DynObject::new("Leaf");
        for _ in 0..DEEP {
            members = DynObject::new("Node").with("next", members);
            bases = DynObject::new("Node").with_base(bases);
            lists = DynObject::new("Node").with("next", Value::List(vec![lists.into()]));
        }
        crate::streamer::on_small_stack(move || drop((members, bases, lists)));
    }

    /// A value of another type than asked for says what it is; a
    /// reference, how to follow it.
    #[test]
    fn mismatches_say_what_was_found() {
        let e = f64::try_from(&Value::from("x")).expect_err("a string");
        assert_eq!(e.to_string(), "expected a number, found string");
        let r = Value::Ref(ObjectRef::new(3, "TPie"));
        let e = f64::try_from(&r).expect_err("a reference");
        assert_eq!(
            e.to_string(),
            "expected a number, found a reference (→ TPie #3): `expanded()` copies the objects \
             referred to in place"
        );
    }
}
