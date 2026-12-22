//! From a record type to a ROOT class description: what `put` writes an
//! object with, what a tree splits a record into branches by, and what an
//! `RNTuple` of records stores beside them for ROOT.
//!
//! There is one description of a type, its [`Record`]; the class
//! description ROOT knows (`TStreamerInfo`) is made from it, checksum
//! included.

use std::borrow::Cow;
use std::sync::Arc;

use crate::columnar::{FieldType, Member, Record, Role};
use crate::core::error::{Error, Result};
use crate::streamer::{self, StreamerElement, StreamerInfo, StreamerSet, where_they_differ};

/// The classes of ROOT's own that a class here may derive from, and the
/// titles ROOT gives such a base.
const BASES: [(&str, &str); 2] = [
    ("TObject", "Basic ROOT object"),
    ("TNamed", "The basis for a named object (name, title)"),
];

/// What the objects of a class are written in, which decides what its
/// description may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holder {
    /// Objects streamed whole (`put`) or split into a tree's branches: the
    /// description streams them, so it has only members rhizoid streams.
    /// The classes of the `std::pair`s of maps and tuples are described too.
    Streamer,
    /// The fields of an `RNTuple`, which stream the objects themselves: the
    /// description is what ROOT stores for the class beside them, `std::atomic`,
    /// `std::bitset`, `std::optional`, `std::unique_ptr` and `std::variant`
    /// members included, and collections, arrays, pairs, tuples, optional
    /// values and pointers of these, as ROOT describes them. The `std::pair`s
    /// of maps and tuples are not described: ROOT stores no description of
    /// them beside an `RNTuple`.
    RNTuple,
}

/// The format version of the descriptions ROOT writes.
fn format_version() -> i16 {
    streamer::builtin()
        .latest("TNamed")
        .map_or(9, |i| i.format_version())
}

/// Whether the class derives from `TObject`: it is then a `kObject` member
/// of other classes, else `kAny`.
fn inherits_tobject(record: &Record) -> bool {
    record.name == "TObject"
        || record.members.iter().any(|m| match &m.ty {
            FieldType::Record(base) => m.role == Role::Base && inherits_tobject(base),
            _ => false,
        })
}

/// The bytes ROOT says an object of the class takes.
fn size(record: &Record, info: &StreamerInfo) -> i32 {
    let tobject = if inherits_tobject(record) { 16 } else { 0 };
    info.elements()
        .iter()
        .map(StreamerElement::size)
        .fold(tobject, i32::saturating_add)
}

/// A template's name: `class<a,b>`, with a space before a closing `>`
/// that follows another.
fn template(class: &str, args: &[String]) -> String {
    let args = args.join(",");
    let space = if args.ends_with('>') { " " } else { "" };
    format!("{class}<{args}{space}>")
}

/// The name of a template of types, each named by `name`.
fn template_of(
    class: &str,
    args: &[&FieldType],
    name: impl Fn(&FieldType) -> Option<String>,
) -> Option<String> {
    let args: Vec<String> = args.iter().map(|a| name(a)).collect::<Option<_>>()?;
    Some(template(class, &args))
}

/// The class and the types of a collection's template: `vector`, `set`
/// and `map` and their unordered kin.
fn collection_template(ty: &FieldType) -> Option<(&'static str, Vec<&FieldType>)> {
    match ty {
        FieldType::Vec(item) => Some(("vector", vec![&**item])),
        FieldType::Set { item, ordered } => Some((
            if *ordered { "set" } else { "unordered_set" },
            vec![&**item],
        )),
        FieldType::Map {
            key,
            value,
            ordered,
        } => Some((
            if *ordered { "map" } else { "unordered_map" },
            vec![&**key, &**value],
        )),
        _ => None,
    }
}

/// ROOT's name of a type (`vector<vector<float> >`, `map<string,int>`), of
/// the types that have one: no arrays, empty tuples or variants, or
/// records without a name. A `std::unique_ptr<T>` is named as
/// ROOT hashes it, deleter included (`unique_ptr<T,default_delete<T> >`,
/// `TDataMember::GetTrueTypeName`).
pub(crate) fn type_name(ty: &FieldType) -> Option<String> {
    if let Some((class, args)) = collection_template(ty) {
        return template_of(class, &args, type_name);
    }
    match ty {
        FieldType::Scalar(s) => Some(StreamerElement::scalar_info(*s).2.to_owned()),
        FieldType::String => Some("string".to_owned()),
        FieldType::Atomic(s) => Some(format!("atomic<{}>", StreamerElement::scalar_info(*s).2)),
        FieldType::Bitset(len) => Some(format!("bitset<{len}>")),
        FieldType::Optional(item) => template_of("optional", &[item], type_name),
        FieldType::Owned(item) => {
            let item = type_name(item)?;
            let deleter = template("default_delete", std::slice::from_ref(&item));
            Some(template("unique_ptr", &[item, deleter]))
        }
        FieldType::Tuple(items) => match items.as_slice() {
            [first, second] => template_of("pair", &[first, second], type_name),
            [] => None,
            items => template_of("tuple", &items.iter().collect::<Vec<_>>(), type_name),
        },
        FieldType::Variant(items) if !items.is_empty() => {
            template_of("variant", &items.iter().collect::<Vec<_>>(), type_name)
        }
        FieldType::Record(record) if !record.name.is_empty() => Some(record.name.clone()),
        _ => None,
    }
}

/// The name ROOT stores a collection under in a class description, its
/// own and that of the collections in it: a `std::unique_ptr` item as a
/// pointer (`vector<Inner*>`, `vector<vector<float*> >`,
/// `TClassEdit::GetNameForIO`); else its [`type_name`].
fn stored_name(ty: &FieldType) -> Option<String> {
    let Some((class, args)) = collection_template(ty) else {
        return type_name(ty);
    };
    template_of(class, &args, |arg| match arg {
        FieldType::Owned(item) => Some(format!("{}*", type_name(item)?)),
        arg => stored_name(arg),
    })
}

/// Whether a type is, or holds outside the classes in it, a type `leaf`
/// says yes to.
fn holds(ty: &FieldType, leaf: &dyn Fn(&FieldType) -> bool) -> bool {
    leaf(ty)
        || match ty {
            FieldType::Array { item, .. }
            | FieldType::Vec(item)
            | FieldType::Optional(item)
            | FieldType::Owned(item)
            | FieldType::Set { item, .. } => holds(item, leaf),
            FieldType::Map { key, value, .. } => holds(key, leaf) || holds(value, leaf),
            FieldType::Tuple(items) | FieldType::Variant(items) => {
                items.iter().any(|item| holds(item, leaf))
            }
            FieldType::Scalar(_)
            | FieldType::String
            | FieldType::Atomic(_)
            | FieldType::Bitset(_)
            | FieldType::Record(_)
            | FieldType::Any => false,
        }
}

/// Whether a type holds, outside the classes in it, what rhizoid streams
/// in no object: a `std::atomic`, `std::bitset`, `std::optional`,
/// `std::unique_ptr` or `std::variant`. Only an `RNTuple`, which streams
/// its fields itself, holds a class with such a member.
fn holds_unstreamed(ty: &FieldType) -> bool {
    holds(ty, &|t| {
        matches!(
            t,
            FieldType::Atomic(_)
                | FieldType::Bitset(_)
                | FieldType::Optional(_)
                | FieldType::Owned(_)
                | FieldType::Variant(_)
        )
    })
}

/// Whether a type holds a `std::unique_ptr` (the classes in it aside).
fn holds_owned(ty: &FieldType) -> bool {
    holds(ty, &|t| matches!(t, FieldType::Owned(_)))
}

/// Whether a C++ type of this one can be copied: it holds no `std::atomic`
/// and no `std::unique_ptr` (the classes in it aside).
fn copyable(ty: &FieldType) -> bool {
    !holds(ty, &|t| {
        matches!(t, FieldType::Atomic(_) | FieldType::Owned(_))
    })
}

/// Whether ROOT makes a dictionary of a class with a member of this type
/// (6.42's `rootcling`). It copies the items of a collection as stored
/// ([`stored_name`]: a `std::unique_ptr` item as a pointer), so none is a
/// `std::atomic` or holds a `std::unique_ptr` other than as the item
/// itself (`vector<atomic<int> >`, `vector<optional<unique_ptr<T> > >`);
/// but not those of a collection behind a pointer or in an optional value
/// (`unique_ptr<vector<atomic<int> > >`). And an array holds no
/// `std::unique_ptr`: `rootcling` takes it for one of a custom deleter.
fn root_has_dictionary(ty: &FieldType) -> bool {
    let item = |item: &FieldType| match item {
        FieldType::Owned(item) => root_has_dictionary(item),
        item @ (FieldType::Vec(_) | FieldType::Set { .. } | FieldType::Map { .. }) => {
            root_has_dictionary(item)
        }
        item => copyable(item) && root_has_dictionary(item),
    };
    match ty {
        FieldType::Vec(of) | FieldType::Set { item: of, .. } => item(of),
        FieldType::Map { key, value, .. } => item(key) && item(value),
        FieldType::Array { item, .. } => !holds_owned(item) && root_has_dictionary(item),
        FieldType::Optional(held) | FieldType::Owned(held) => match collection_template(held) {
            Some((_, items)) => items.into_iter().all(root_has_dictionary),
            None => root_has_dictionary(held),
        },
        FieldType::Tuple(items) | FieldType::Variant(items) => {
            items.iter().all(root_has_dictionary)
        }
        FieldType::Scalar(_)
        | FieldType::String
        | FieldType::Atomic(_)
        | FieldType::Bitset(_)
        | FieldType::Record(_)
        | FieldType::Any => true,
    }
}

/// The record of a type that is one object: a record, or the `std::pair`
/// or `std::tuple` a tuple is.
pub(crate) fn record(ty: &FieldType) -> Option<Cow<'_, Record>> {
    match ty {
        FieldType::Record(record) => Some(Cow::Borrowed(record)),
        FieldType::Tuple(items) => match items.as_slice() {
            [first, second] => pair(first, second).map(Cow::Owned),
            items => tuple(ty, items).map(Cow::Owned),
        },
        _ => None,
    }
}

/// The record of a `std::tuple`, with the members ROOT gives it: none of
/// one that holds what rhizoid streams in no object ([`holds_unstreamed`]).
fn tuple(ty: &FieldType, items: &[FieldType]) -> Option<Record> {
    if holds_unstreamed(ty) {
        return None;
    }
    let record = Record::new(type_name(ty)?).version(1);
    let members = items.iter().enumerate();
    Some(members.fold(record, |record, (i, ty)| match ty {
        FieldType::String => record.std_string(format!("_{i}")),
        ty => record.member(format!("_{i}"), ty.clone()),
    }))
}

/// Why a `std::tuple` is written only split into branches, or in an
/// `RNTuple`. The error adds what to do.
pub(crate) const TUPLES: &str = "ROOT reads one only as the C++ library it was built with lays \
     it out, backwards on Linux (libstdc++) and forwards on macOS (libc++), so one of them \
     would read wrong values";

/// Whether a type holds a `std::tuple`, to any depth. ROOT reads one split
/// into branches, and not one streamed as an object: without a dictionary
/// it reads that only in the order of its own C++ library ([`TUPLES`]).
pub(crate) fn holds_tuple(ty: &FieldType) -> bool {
    match ty {
        FieldType::Scalar(_)
        | FieldType::Atomic(_)
        | FieldType::Bitset(_)
        | FieldType::String
        | FieldType::Any => false,
        FieldType::Array { item, .. }
        | FieldType::Vec(item)
        | FieldType::Optional(item)
        | FieldType::Owned(item)
        | FieldType::Set { item, .. } => holds_tuple(item),
        FieldType::Map { key, value, .. } => holds_tuple(key) || holds_tuple(value),
        FieldType::Tuple(items) => items.len() != 2 || items.iter().any(holds_tuple),
        FieldType::Variant(items) => items.iter().any(holds_tuple),
        FieldType::Record(record) => record.members.iter().any(|m| holds_tuple(&m.ty)),
    }
}

/// Whether the tuples in an object split into branches are split too.
pub(crate) fn splits_tuples(ty: &FieldType) -> bool {
    match ty {
        FieldType::Tuple(items) => items.iter().all(splits_tuples),
        FieldType::Record(record) => record.members.iter().all(|m| splits_tuples(&m.ty)),
        ty => !holds_tuple(ty),
    }
}

/// The record of a `std::pair`: none of one that holds what rhizoid
/// streams in no object ([`holds_unstreamed`]).
pub(crate) fn pair(first: &FieldType, second: &FieldType) -> Option<Record> {
    if holds_unstreamed(first) || holds_unstreamed(second) {
        return None;
    }
    let class = type_name(&FieldType::Tuple(vec![first.clone(), second.clone()]))?;
    let record = Record::new(class);
    let record =
        [("first", first), ("second", second)]
            .into_iter()
            .fold(record, |record, (name, ty)| match ty {
                FieldType::String => record.std_string(name),
                ty => record.member(name, ty.clone()),
            });
    Some(record.version(1))
}

/// The element of a member that is an STL collection, under its
/// [`stored_name`]. Its items' type code is a number's, a number's behind
/// a pointer (`kOffsetP` past it, for a `std::unique_ptr`), an object's
/// behind a pointer (`kObjectp`, 63), or an object's (61; a map's always).
pub(crate) fn collection(name: &str, ty: &FieldType) -> Option<StreamerElement> {
    let (code, size, item) = match ty {
        FieldType::Vec(item) => (1, 24, &**item),
        FieldType::Set { item, ordered } => (if *ordered { 6 } else { 10 }, 48, &**item),
        FieldType::Map { ordered, .. } => (if *ordered { 4 } else { 12 }, 48, ty),
        _ => return None,
    };
    let of = match item {
        FieldType::Scalar(scalar) => StreamerElement::scalar_info(*scalar).0,
        FieldType::Owned(item) => match &**item {
            FieldType::Scalar(scalar) => StreamerElement::scalar_info(*scalar).0 + 40,
            _ => 63,
        },
        _ => 61,
    };
    let class = stored_name(ty)?;
    Some(StreamerElement::new_stl(name, &class, size, (code, of)))
}

/// The bytes and the alignment of an object of a type, as ROOT says them on
/// a 64-bit Linux machine (`std::string` of libstdc++), if rhizoid knows
/// them: a class's are those of its members, without a virtual table.
/// Only the size of a `std::optional` element is made from it: ROOT does
/// not read that size back, but writes it.
fn layout(ty: &FieldType) -> Option<(i32, i32)> {
    let up = |size: i32, align: i32| size.checked_add(align - 1).map(|s| s / align * align);
    match ty {
        FieldType::Scalar(scalar) | FieldType::Atomic(scalar) => {
            let size = StreamerElement::scalar_info(*scalar).1;
            Some((size, size))
        }
        FieldType::String => Some((32, 8)),
        FieldType::Vec(_) => Some((24, 8)),
        FieldType::Set { .. } | FieldType::Map { .. } => Some((48, 8)),
        FieldType::Owned(_) => Some((8, 8)),
        FieldType::Bitset(len) => Some((bitset_size(*len)?, 8)),
        FieldType::Optional(item) => {
            let (size, align) = layout(item)?;
            Some((up(size.checked_add(1)?, align)?, align))
        }
        FieldType::Array { len, item } => {
            let (size, align) = layout(item)?;
            Some((size.checked_mul(i32::try_from(*len).ok()?)?, align))
        }
        // Its items side by side, as a class's members.
        FieldType::Tuple(items) => {
            let (mut size, mut align) = (0, 1);
            for item in items {
                let (bytes, alignment) = layout(item)?;
                size = up(size, alignment)?.checked_add(bytes)?;
                align = align.max(alignment);
            }
            Some((up(size, align)?, align))
        }
        FieldType::Record(record) => {
            let (mut size, mut align) = (0, 1);
            for member in &record.members {
                let (bytes, alignment) = match (&member.ty, member.role) {
                    // ROOT's bases: `TObject`, and `TNamed`'s two `TString`s more.
                    (FieldType::Record(base), Role::Base) if base.name == "TObject" => (16, 8),
                    (FieldType::Record(base), Role::Base) if base.name == "TNamed" => (64, 8),
                    // A `TString`.
                    (FieldType::String, role) if role != Role::StdString => (24, 8),
                    (ty, _) => layout(ty)?,
                };
                size = up(size, alignment)?.checked_add(bytes)?;
                align = align.max(alignment);
            }
            Some((up(size, align)?, align))
        }
        // Its largest item, then the index of the one it holds: a byte
        // below 255 items, else two.
        FieldType::Variant(items) => {
            let (mut size, mut align) = (0, 1);
            for item in items {
                let (bytes, alignment) = layout(item)?;
                size = size.max(bytes);
                align = align.max(alignment);
            }
            let index = if items.len() < 255 { 1 } else { 2 };
            let align = align.max(index);
            Some((up(up(size, index)?.checked_add(index)?, align)?, align))
        }
        FieldType::Any => None,
    }
}

/// The bytes of a `std::bitset<len>`: words of 64 bits.
fn bitset_size(len: usize) -> Option<i32> {
    i32::try_from(len.div_ceil(64).max(1).checked_mul(8)?).ok()
}

/// One member's element: `None` for one ROOT describes by no element (a
/// `std::unique_ptr` of a number, in an `RNTuple`).
fn element(record: &Record, member: &Member, holder: Holder) -> Result<Option<StreamerElement>> {
    let name = member.name.as_str();
    let none = || Err(no_description(record, member));
    if let Some(count) = &member.count {
        let counted = record
            .members
            .iter()
            .any(|m| m.role == Role::Counter && m.name == *count);
        let FieldType::Vec(item) = &member.ty else {
            return none();
        };
        let (true, FieldType::Scalar(scalar)) = (counted, &**item) else {
            return Err(Error::unsupported(format!(
                "class {}: `{name}` is counted by `{count}`, which is not an `i32` member",
                record.name
            )));
        };
        let version = i32::from(record.version);
        return Ok(Some(StreamerElement::new_var_array(
            name,
            *scalar,
            count,
            &record.name,
            version,
        )));
    }
    if holds_unstreamed(&member.ty) {
        return match holder {
            Holder::RNTuple => unstreamed(record, member),
            Holder::Streamer => none(),
        };
    }
    Ok(Some(match (&member.ty, member.role) {
        (FieldType::Record(base), Role::Base) => {
            let title = BASES
                .iter()
                .find(|(class, _)| *class == base.name)
                .map_or("", |(_, title)| title);
            StreamerElement::new_base(&base.name, i32::from(base.version), title)
        }
        (_, Role::Counter) => StreamerElement::new_counter(name),
        (FieldType::Scalar(scalar), _) => StreamerElement::new_scalar(name, *scalar),
        (FieldType::String, Role::StdString) => StreamerElement::new_std_string(name),
        (FieldType::String, _) => StreamerElement::new_tstring(name),
        (FieldType::Array { len, item }, _) => match &**item {
            FieldType::Scalar(scalar) => StreamerElement::new_fixed_array(
                name,
                *scalar,
                i32::try_from(*len).unwrap_or(i32::MAX),
            ),
            _ => return none(),
        },
        (ty @ (FieldType::Vec(_) | FieldType::Set { .. } | FieldType::Map { .. }), _) => {
            match collection(name, ty) {
                Some(element) => element,
                None => return none(),
            }
        }
        (FieldType::Record(class), _) => {
            let info = info(class, holder)?;
            StreamerElement::new_object(
                name,
                &class.name,
                size(class, &info),
                inherits_tobject(class),
            )
        }
        (ty @ FieldType::Tuple(_), _) => {
            let Some(class) = self::record(ty) else {
                return none();
            };
            let info = info(&class, holder)?;
            StreamerElement::new_object(name, &class.name, size(&class, &info), false)
        }
        _ => return none(),
    }))
}

/// The error of a member that no ROOT class has.
#[cold]
fn no_description(record: &Record, member: &Member) -> Error {
    Error::unsupported(format!(
        "class {}: a member `{}` of type {} has no ROOT class description",
        record.name, member.name, member.ty
    ))
}

/// The element ROOT stores, in a class description beside an `RNTuple`,
/// for a member that rhizoid does not stream ([`holds_unstreamed`]): an
/// object of a class with no dictionary (`std::atomic`, `std::optional`,
/// `std::variant`, and a `std::pair` or `std::tuple` of these), a bitset,
/// a pointer (`std::unique_ptr`), a collection, an array of one of these
/// but a pointer, or none (a `std::unique_ptr` of a number, which ROOT
/// leaves out). `Unsupported` for a type ROOT makes no dictionary for
/// ([`root_has_dictionary`]), for an array of arrays, and for a class in
/// it that has no description.
fn unstreamed(record: &Record, member: &Member) -> Result<Option<StreamerElement>> {
    let ty = &member.ty;
    let missing = || no_description(record, member);
    if !root_has_dictionary(ty) {
        return Err(missing());
    }
    // The classes held are described too, as ROOT has them beside this one.
    infos(ty, Holder::RNTuple, &mut Vec::new())?;
    let name = member.name.as_str();
    let element = match ty {
        FieldType::Owned(item) => match &**item {
            FieldType::Scalar(_) => return Ok(None),
            FieldType::String => Some(StreamerElement::new_string_pointer(name)),
            item => {
                let tobject = matches!(item, FieldType::Record(r) if inherits_tobject(r));
                type_name(item).map(|class| StreamerElement::new_pointer(name, &class, tobject))
            }
        },
        // `T name[len]`: `kOffsetL` past an object's type code. Not of
        // arrays (`T name[2][3]`), which rhizoid does not describe.
        FieldType::Array { len, item } => match **item {
            FieldType::Array { .. } | FieldType::Owned(_) => None,
            ref item => i32::try_from(*len)
                .ok()
                .zip(one_unstreamed(name, item))
                .map(|(len, element)| element.into_array(len)),
        },
        ty => one_unstreamed(name, ty),
    };
    element.map(Some).ok_or_else(missing)
}

/// The element of one object or collection [`unstreamed`] describes, not
/// a pointer nor an array: `None` if rhizoid has no name or size for it.
fn one_unstreamed(name: &str, ty: &FieldType) -> Option<StreamerElement> {
    match ty {
        FieldType::Vec(_) | FieldType::Set { .. } | FieldType::Map { .. } => collection(name, ty),
        FieldType::Atomic(scalar) => {
            let size = StreamerElement::scalar_info(*scalar).1;
            Some(StreamerElement::new_object(
                name,
                &type_name(ty)?,
                size,
                false,
            ))
        }
        // `ROOT::kSTLbitset`, of no item type.
        FieldType::Bitset(len) => Some(StreamerElement::new_stl(
            name,
            &type_name(ty)?,
            bitset_size(*len)?,
            (8, 0),
        )),
        FieldType::Optional(_) | FieldType::Variant(_) | FieldType::Tuple(_) => Some(
            StreamerElement::new_object(name, &type_name(ty)?, layout(ty)?.0, false),
        ),
        _ => None,
    }
}

/// The class description of a record type, for objects in `holder`.
///
/// `Unsupported` for one with a member rhizoid does not describe there: a
/// variant, an atomic, bitset, optional or owned value, or anything
/// holding one, outside an `RNTuple`; in one, what ROOT makes no dictionary for
/// ([`root_has_dictionary`]), …
pub(crate) fn info(record: &Record, holder: Holder) -> Result<Arc<StreamerInfo>> {
    if BASES.iter().any(|(class, _)| *class == record.name) {
        return streamer::builtin()
            .latest(&record.name)
            .cloned()
            .ok_or_else(|| Error::malformed("a class without its description"));
    }
    if record.name.is_empty() {
        return Err(Error::unsupported("a record without a name is not a class"));
    }
    // ROOT hashes a member as its type, which is not the name of the
    // element it stores for a `std::unique_ptr` (the pointer, or none) nor
    // for a collection of them (of pointers). An array holds none: `element`
    // refuses one that does.
    let mut elements = Vec::with_capacity(record.members.len());
    let mut hashed = Vec::with_capacity(record.members.len());
    for member in &record.members {
        let element = element(record, member, holder)?;
        let hash = match &member.ty {
            ty if holds_owned(ty) && holder == Holder::RNTuple => {
                let class = type_name(ty).ok_or_else(|| no_description(record, member))?;
                Some(StreamerElement::new_object(&member.name, &class, 8, false))
            }
            _ => element.clone(),
        };
        elements.extend(element);
        hashed.extend(hash);
    }
    // The checksum takes those of the bases in.
    let mut bases = Vec::new();
    for member in &record.members {
        if let (Role::Base, FieldType::Record(base)) = (member.role, &member.ty) {
            bases.push(info(base, holder)?);
        }
    }
    let checksum = |name: &str, _: i32| {
        bases
            .iter()
            .find(|b| b.class_name() == name)
            .map(|b| b.checksum())
            .or_else(|| streamer::builtin().latest(name).map(|b| b.checksum()))
    };
    let info = StreamerInfo::new_class(
        format_version(),
        &record.name,
        i32::from(record.version),
        hashed,
        checksum,
    );
    Ok(Arc::new(info.storing(elements)))
}

/// The descriptions of the classes a type holds, each after the class it
/// is in; ROOT's own are left out. A class has one for each of its versions
/// and layouts: see [`check_layouts`]. Those of the pairs (and the maps' ones)
/// are among them in a [`Holder::Streamer`]: trees and objects hold them,
/// an `RNTuple` does not.
pub(crate) fn infos(
    ty: &FieldType,
    holder: Holder,
    out: &mut Vec<Arc<StreamerInfo>>,
) -> Result<()> {
    let pairs = holder == Holder::Streamer;
    let add = |record: &Record, out: &mut Vec<Arc<StreamerInfo>>| {
        if BASES.iter().any(|(class, _)| *class == record.name) {
            return Ok(());
        }
        let info = info(record, holder)?;
        let same =
            |i: &Arc<StreamerInfo>| i.is_same_version(&info) && i.is_laid_out_as(&info, &|_| true);
        if !out.iter().any(same) {
            out.push(info);
        }
        Ok::<_, Error>(())
    };
    match ty {
        FieldType::Scalar(_)
        | FieldType::Atomic(_)
        | FieldType::Bitset(_)
        | FieldType::String
        | FieldType::Any => Ok(()),
        FieldType::Array { item, .. }
        | FieldType::Vec(item)
        | FieldType::Optional(item)
        | FieldType::Owned(item)
        | FieldType::Set { item, .. } => infos(item, holder, out),
        FieldType::Map { key, value, .. } => {
            if pairs && let Some(record) = pair(key, value) {
                add(&record, out)?;
            }
            infos(key, holder, out)?;
            infos(value, holder, out)
        }
        FieldType::Tuple(items) | FieldType::Variant(items) => {
            if pairs && let Some(record) = record(ty) {
                add(&record, out)?;
            }
            items.iter().try_for_each(|item| infos(item, holder, out))
        }
        FieldType::Record(record) => {
            // Its members too, of a class that is there already: theirs may
            // be other classes of the same name.
            add(record, out)?;
            record
                .members
                .iter()
                .try_for_each(|member| infos(&member.ty, holder, out))
        }
    }
}

/// [`infos`] of the classes that have a description, the others left out.
pub(crate) fn known_infos(types: &[&FieldType], holder: Holder) -> Vec<Arc<StreamerInfo>> {
    let mut all: Vec<Arc<StreamerInfo>> = Vec::new();
    for ty in types {
        let mut own = all.clone();
        if infos(ty, holder, &mut own).is_ok() {
            all = own;
        }
    }
    all
}

/// Refuses two layouts of one version of a class: what is written in one
/// would be read in the other.
pub(crate) fn check_layouts(infos: &[Arc<StreamerInfo>]) -> Result<()> {
    for (n, info) in infos.iter().enumerate() {
        let mut others = infos.iter().take(n);
        if let Some(other) =
            others.find(|i| i.is_same_version(info) && !i.is_laid_out_as(info, &|_| true))
        {
            return Err(two_layouts(other, info));
        }
    }
    Ok(())
}

/// The error of a class in two layouts at one version.
#[cold]
pub(crate) fn two_layouts(first: &StreamerInfo, other: &StreamerInfo) -> Error {
    let (a, b) = first.first_difference(other, &|_| true).unwrap_or_default();
    Error::unsupported(format!(
        "class {} version {} has two layouts, {}: a class that changed needs another \
         `version`, and another class another `class` name",
        first.class_name(),
        first.class_version(),
        where_they_differ(a, b)
    ))
}

/// The error of a class that has as its own member what another of its
/// descriptions, `known` (this file's, or ROOT's if `roots`), has in a base.
#[cold]
pub(crate) fn base_as_members(
    info: &StreamerInfo,
    member: &StreamerElement,
    base: &str,
    known: &StreamerInfo,
    roots: bool,
) -> Error {
    let (whose, why) = if roots {
        ("ROOT's", "to ROOT, that is another layout of its own class")
    } else {
        (
            "this file's",
            "without the class's dictionary, ROOT reads the objects of one of the two layouts \
             empty (with the dictionary of the layout with the base, it reads both right)",
        )
    };
    let model = match base {
        "TObject" => " (`rhizoid_io::objects::Object`)",
        "TNamed" => " (`rhizoid_io::objects::Named`)",
        _ => "",
    };
    Error::unsupported(format!(
        "class {} version {} has `{}: {}` as a member of its own, where {whose} description \
         of version {} has it in its base {base}: {why}; model the base as a field of class \
         {base} marked `#[root(base)]`{model}, not as its members",
        info.class_name(),
        info.class_version(),
        member.name(),
        member.full_type(),
        known.class_version(),
    ))
}

/// The error of a class made here with a base, `based`, where this file's
/// description of it, `flat`, read from a file, has that base's `member`
/// as its own.
#[cold]
pub(crate) fn members_as_base(
    based: &StreamerInfo,
    member: &StreamerElement,
    base: &str,
    flat: &StreamerInfo,
) -> Error {
    Error::unsupported(format!(
        "class {} version {} has the base {base}, where this file's description of version {} \
         has the base's member `{}: {}` as its own: without the class's dictionary, ROOT reads \
         the objects of one of the two layouts empty (with the dictionary of the layout with \
         the base, it reads both right); write the base's members as fields of its own, as \
         the file does, not a `#[root(base)]` field of class {base}, or write it to \
         another file or under another `class` name",
        based.class_name(),
        based.class_version(),
        flat.class_version(),
        member.name(),
        member.full_type(),
    ))
}

/// The error of a class of ROOT's described otherwise at its version.
#[cold]
pub(crate) fn not_roots_layout(
    roots: &StreamerInfo,
    other: &StreamerInfo,
    is_class: &dyn Fn(&str) -> bool,
) -> Error {
    let (a, b) = roots.first_difference(other, is_class).unwrap_or_default();
    let member = |el: Option<&StreamerElement>| {
        el.map_or_else(
            || String::from("no such member"),
            |el| format!("`{}: {}`", el.name(), el.full_type()),
        )
    };
    Error::unsupported(format!(
        "class {} version {} is ROOT's, laid out otherwise here: {} in ROOT's, {} here; ROOT \
         reads its own classes in its layout: lay it out as ROOT does, or give it another \
         `class` name",
        roots.class_name(),
        roots.class_version(),
        member(a),
        member(b),
    ))
}

/// The error of objects read with two layouts of a class at one version,
/// written to one file where not all of them can say which.
#[cold]
pub(crate) fn two_layouts_read(first: &StreamerInfo, other: &StreamerInfo) -> Error {
    let (a, b) = first.first_difference(other, &|_| true).unwrap_or_default();
    Error::unsupported(format!(
        "class {} version {} has two layouts here, {}: objects of both are written to one \
         file only when each says the checksum of its layout (at version 1 or less, as \
         objects read with one of two layouts do), and some of these do not; write them to \
         separate files",
        first.class_name(),
        first.class_version(),
        where_they_differ(a, b)
    ))
}

/// The descriptions an object of the type is written with, if it has one.
pub(crate) fn descriptions(ty: &FieldType) -> Result<Arc<StreamerSet>> {
    let mut all = Vec::new();
    infos(ty, Holder::Streamer, &mut all)?;
    check_layouts(&all)?;
    Ok(Arc::new(StreamerSet::made(all)))
}

/// The version and the checksum an `RNTuple` names a record's class with:
/// those of a class whose members are the fields the record is written as.
/// A `TString` and an array behind a pointer are not (they are written as
/// a `std::string` and a `std::vector`), so a class with one is a record
/// of its name, and no more.
pub(crate) fn field_class(record: &Record) -> Option<(u32, u32)> {
    let plain = record
        .members
        .iter()
        .all(|m| m.count.is_none() && !(m.ty == FieldType::String && m.role != Role::StdString));
    let info = info(record, Holder::RNTuple).ok().filter(|_| plain)?;
    Some((u32::try_from(info.class_version()).ok()?, info.checksum()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;
    use crate::streamer::Scalar;

    fn scalar(s: Scalar) -> FieldType {
        FieldType::Scalar(s)
    }

    #[test]
    fn records_are_described_with_their_dependencies() {
        let inner = Record::new("Inner").member("fX", scalar(Scalar::F32));
        let outer = Record::new("Outer")
            .version(3)
            .member("fInner", FieldType::Record(inner.clone()))
            .member(
                "fAll",
                FieldType::Vec(Box::new(FieldType::Record(inner.clone()))),
            )
            .std_string("fLabel");
        let mut all = Vec::new();
        infos(
            &FieldType::Record(outer.clone()),
            Holder::Streamer,
            &mut all,
        )
        .expect("described");
        let names: Vec<&str> = all.iter().map(|i| i.class_name()).collect();
        assert_eq!(names, ["Outer", "Inner"]);
        assert_eq!(all[0].class_version(), 3);
        assert_eq!(all[0].elements().len(), 3);
        assert_eq!(
            field_class(&outer),
            Some((3, info(&outer, Holder::Streamer).expect("info").checksum()))
        );
    }

    /// The checksum ROOT 6.40 gives the class.
    #[test]
    fn tuples_are_described_as_root_does() {
        let ty = FieldType::of::<(i32, f32, String)>();
        let record = record(&ty).expect("a tuple");
        let info = info(&record, Holder::Streamer).expect("described");
        assert_eq!(info.class_name(), "tuple<int,float,string>");
        assert_eq!(info.checksum(), 0x18b9_9014);
        assert!(self::record(&FieldType::Tuple(Vec::new())).is_none());
    }

    #[test]
    fn what_a_class_cannot_have_is_named() {
        let optional = Record::new("Late")
            .member("fMaybe", FieldType::Optional(Box::new(scalar(Scalar::I32))));
        let e = info(&optional, Holder::Streamer).expect_err("no such member");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.to_string().contains("fMaybe"), "{e}");
        let counted =
            Record::new("Late").counted("fPt", FieldType::Vec(Box::new(scalar(Scalar::F32))), "fN");
        let e = info(&counted, Holder::Streamer).expect_err("no such counter");
        assert!(e.to_string().contains("fN"), "{e}");
        // An `RNTuple` streams it, and names its class.
        assert!(field_class(&optional).is_some());
    }

    /// A `TString`, or an array behind a pointer, is another field in an
    /// `RNTuple` than in the class: the record is not the class's.
    #[test]
    fn a_record_of_other_fields_is_not_its_class() {
        let titled = Record::new("Titled").member("fTag", FieldType::String);
        assert!(info(&titled, Holder::Streamer).is_ok());
        assert_eq!(field_class(&titled), None);
        let pointer = Record::new("Pointer").counter("fN").counted(
            "fPt",
            FieldType::Vec(Box::new(scalar(Scalar::F32))),
            "fN",
        );
        assert!(info(&pointer, Holder::Streamer).is_ok());
        assert_eq!(field_class(&pointer), None);
    }

    fn boxed(ty: FieldType) -> Box<FieldType> {
        Box::new(ty)
    }

    /// `struct Inner { float fX; ClassDef(Inner, 3) };`
    fn inner() -> FieldType {
        FieldType::Record(
            Record::new("Inner")
                .version(3)
                .member("fX", scalar(Scalar::F32)),
        )
    }

    /// The class `name`, version 2, of one member `fM` of the type.
    fn holding(name: &str, ty: FieldType) -> Record {
        Record::new(name).version(2).member("fM", ty)
    }

    /// The checksums ROOT 6.42 gives classes of such members, compiled by
    /// `ACLiC` (`TClass::GetCheckSum`), and so in an `RNTuple`: those
    /// `tests/cross/root_record_checksums.C` prints. Members
    /// declared `std::atomic<Int_t>` and so on, as rhizoid names numbers.
    #[test]
    fn record_members_have_root_s_checksums() {
        use Scalar::{Bool, F32, F64, I8, I16, I32, I64, U8, U16, U32, U64};
        let atomics = [
            ("CAB", Bool, 0x0412_809a),
            ("CAC", I8, 0x045b_7b3b),
            ("CAUC", U8, 0xdf18_9497),
            ("CAS", I16, 0x1ac1_a9eb),
            ("CAUS", U16, 0xbf15_5d5f),
            ("CAI", I32, 0x575b_20ce),
            ("CAUI", U32, 0xcbc6_02e6),
            ("CAL", I64, 0x30c4_2a0b),
            ("CAUL", U64, 0x7882_68cb),
            ("CAF", F32, 0x0fa3_4ed0),
            ("CAD", F64, 0x29c8_3d81),
        ]
        .map(|(name, s, sum)| (name, FieldType::Atomic(s), sum));
        let bitsets = [
            ("CB1", 1, 0x097b_d643),
            ("CB64", 64, 0x546c_5f8d),
            ("CB65", 65, 0x5474_7b81),
            ("CB128", 128, 0xef20_914f),
        ]
        .map(|(name, len, sum)| (name, FieldType::Bitset(len), sum));
        let vec = |ty| FieldType::Vec(boxed(ty));
        let pair = FieldType::Tuple(vec![scalar(I32), scalar(F32)]);
        let items = [
            ("F", scalar(F32), 0x7118_9906, 0),
            ("L", scalar(I64), 0x1a14_03cc, 0x35af_0f62),
            ("In", inner(), 0x721d_822d, 0x20f8_ff4c),
            ("S", FieldType::String, 0xf4b4_0fff, 0xa79c_723f),
            ("V", vec(scalar(F32)), 0xc907_f726, 0x28ae_d53e),
            ("VV", vec(vec(scalar(I32))), 0x5b38_f060, 0),
            ("P", pair.clone(), 0x7037_9d5c, 0),
            ("B", scalar(Bool), 0x2f00_09b4, 0x91ab_f3f1),
            ("I", scalar(I32), 0, 0x368b_4813),
        ];
        let mut all: Vec<(String, FieldType, u32)> = atomics
            .into_iter()
            .chain(bitsets)
            .map(|(name, ty, sum)| (name.to_owned(), ty, sum))
            .collect();
        for (name, item, owned, optional) in items {
            if owned != 0 {
                all.push((
                    format!("CU{name}"),
                    FieldType::Owned(boxed(item.clone())),
                    owned,
                ));
            }
            if optional != 0 {
                all.push((
                    format!("CO{name}"),
                    FieldType::Optional(boxed(item)),
                    optional,
                ));
            }
        }
        all.push((
            "D4".to_owned(),
            FieldType::Optional(boxed(pair)),
            0x166d_db82,
        ));
        let map = FieldType::Map {
            key: boxed(scalar(I32)),
            value: boxed(scalar(F32)),
            ordered: true,
        };
        let set = FieldType::Set {
            item: boxed(scalar(I32)),
            ordered: true,
        };
        all.push(("D2".to_owned(), FieldType::Owned(boxed(map)), 0xc1fc_2704));
        all.push(("D3".to_owned(), FieldType::Owned(boxed(set)), 0xd981_91f3));
        for (name, ty, sum) in all {
            let record = holding(&name, ty);
            assert_eq!(
                field_class(&record).map(|(v, sum)| (v, format!("{sum:#010x}"))),
                Some((2, format!("{sum:#010x}"))),
                "{name}"
            );
            // None of them is streamed.
            let ty = &record.members[0].ty;
            assert_eq!(
                info(&record, Holder::Streamer)
                    .map(|_| ())
                    .expect_err(&name)
                    .to_string(),
                format!("class {name}: a member `fM` of type {ty} has no ROOT class description"),
            );
        }
    }

    /// The elements ROOT 6.42 stores for such members: an object of a
    /// class with no dictionary, a bitset, a pointer, or nothing
    /// (`tests/cross/root_record_checksums.C`). A `std::string`'s size is
    /// libstdc++'s, as for other members, where macOS's ROOT says 24.
    #[test]
    fn record_members_are_described_as_root_does() {
        let object = Record::new("TObject").version(1);
        let hit = Record::new("Hit")
            .version(1)
            .base(FieldType::Record(object.clone()))
            .member("fId", scalar(Scalar::I32));
        let mix = Record::new("CMix")
            .version(7)
            .member("fA", scalar(Scalar::I32))
            .member("fB", FieldType::Atomic(Scalar::I32))
            .member("fC", FieldType::Bitset(12))
            .member("fD", FieldType::Owned(boxed(inner())))
            .member("fE", FieldType::Owned(boxed(scalar(Scalar::F32))))
            .member("fF", scalar(Scalar::F32));
        let derived = Record::new("D5")
            .version(4)
            .base(FieldType::Record(object))
            .member("fA", FieldType::Atomic(Scalar::I32))
            .member("fB", FieldType::Bitset(3));
        let strings = Record::new("D7")
            .version(1)
            .member("fS", FieldType::Owned(boxed(FieldType::String)))
            .member(
                "fV",
                FieldType::Owned(boxed(FieldType::Vec(boxed(FieldType::String)))),
            );
        let pointer = holding("D1", FieldType::Owned(boxed(FieldType::Record(hit))));
        let optional = holding(
            "D4",
            FieldType::Optional(boxed(FieldType::Tuple(vec![
                scalar(Scalar::I32),
                scalar(Scalar::F32),
            ]))),
        );
        for (record, sum, elements) in [
            (
                mix,
                0x9063_93e1_u32,
                vec![
                    ("fA", 3, "int", 4),
                    ("fB", 62, "atomic<int>", 4),
                    ("fC", 500, "bitset<12>", 8),
                    ("fD", 69, "Inner*", 8),
                    ("fF", 5, "float", 4),
                ],
            ),
            (
                derived,
                0xefe5_7ef8,
                vec![
                    ("TObject", 66, "BASE", 0),
                    ("fA", 62, "atomic<int>", 4),
                    ("fB", 500, "bitset<3>", 8),
                ],
            ),
            (
                strings,
                0x80f0_5e48,
                vec![("fS", 71, "string*", 32), ("fV", 69, "vector<string>*", 8)],
            ),
            (pointer, 0x3524_22bf, vec![("fM", 64, "Hit*", 8)]),
            (
                optional,
                0x166d_db82,
                vec![("fM", 62, "optional<pair<int,float> >", 12)],
            ),
        ] {
            let info = info(&record, Holder::RNTuple).expect("described");
            assert_eq!(
                format!("{:#010x}", info.checksum()),
                format!("{sum:#010x}"),
                "{}",
                record.name
            );
            let ours: Vec<_> = info
                .elements()
                .iter()
                .map(|e| (e.name(), e.type_code(), e.type_name(), e.size()))
                .collect();
            assert_eq!(ours, elements, "{}", record.name);
        }
    }

    /// Collections, pairs, tuples, arrays, optional values and pointers of
    /// such members, and variants: the checksums and elements ROOT 6.42
    /// gives the classes `N*` of `tests/cross/root_record_checksums.C`.
    /// ROOT stores a collection of `std::unique_ptr`s as one of pointers,
    /// and hashes it by its type; its collections' type code is 300 in
    /// memory and 500 in a file. Sizes are libstdc++'s, where macOS's ROOT
    /// says 24 for a `std::string`, a set or a map, and 40 for an unordered
    /// one.
    #[test]
    #[expect(clippy::too_many_lines, reason = "one row per class of ROOT's")]
    fn record_collections_are_described_as_root_does() {
        use Scalar::{Bool, F32, F64, I32, I64};
        let hit = FieldType::Record(
            Record::new("Hit")
                .version(1)
                .base(FieldType::Record(Record::new("TObject").version(1)))
                .member("fId", scalar(I32)),
        );
        let vec = |ty| FieldType::Vec(boxed(ty));
        let owned = |ty| FieldType::Owned(boxed(ty));
        let optional = |ty| FieldType::Optional(boxed(ty));
        let array = |len, ty| FieldType::Array {
            len,
            item: boxed(ty),
        };
        let set = |ty, ordered| FieldType::Set {
            item: boxed(ty),
            ordered,
        };
        let map = |key, value, ordered| FieldType::Map {
            key: boxed(key),
            value: boxed(value),
            ordered,
        };
        let int_or_float = FieldType::Variant(vec![scalar(I32), scalar(F32)]);
        let one = |class, ty: FieldType, sum: u32, code: i32, name: &str, size: i32| {
            (
                class,
                vec![("fM", ty)],
                sum,
                vec![("fM", code, name.to_owned(), size)],
            )
        };
        let mut classes = vec![
            one(
                "N1",
                vec(owned(inner())),
                0x7a94_ec40,
                500,
                "vector<Inner*>",
                24,
            ),
            one(
                "N2",
                vec(owned(scalar(F32))),
                0xc4dd_4b03,
                500,
                "vector<float*>",
                24,
            ),
            one(
                "N3",
                vec(owned(scalar(I64))),
                0x4e98_c90e,
                500,
                "vector<Long64_t*>",
                24,
            ),
            one(
                "N4",
                vec(owned(scalar(Bool))),
                0x82e6_3c93,
                500,
                "vector<bool*>",
                24,
            ),
            one(
                "N5",
                vec(owned(hit.clone())),
                0x6a3e_ef98,
                500,
                "vector<Hit*>",
                24,
            ),
            one(
                "N6",
                vec(owned(FieldType::String)),
                0x55c3_8e63,
                500,
                "vector<string*>",
                24,
            ),
            one(
                "N7",
                vec(owned(vec(scalar(I32)))),
                0x855c_dc32,
                500,
                "vector<vector<int>*>",
                24,
            ),
            one(
                "N8",
                vec(owned(owned(inner()))),
                0x49bf_d89b,
                500,
                "vector<unique_ptr<Inner,default_delete<Inner> >*>",
                24,
            ),
            one(
                "N9",
                vec(vec(owned(scalar(F32)))),
                0x8e46_ac89,
                500,
                "vector<vector<float*> >",
                24,
            ),
            one(
                "N10",
                vec(FieldType::Bitset(8)),
                0xd6f7_2542,
                500,
                "vector<bitset<8> >",
                24,
            ),
            one(
                "N11",
                vec(optional(scalar(I32))),
                0xcaa0_8e79,
                500,
                "vector<optional<int> >",
                24,
            ),
            one(
                "N12",
                vec(int_or_float.clone()),
                0x079e_1713,
                500,
                "vector<variant<int,float> >",
                24,
            ),
            one(
                "N13",
                vec(owned(int_or_float.clone())),
                0x45ac_7b5b,
                500,
                "vector<variant<int,float>*>",
                24,
            ),
            one(
                "N14",
                set(owned(scalar(F32)), true),
                0x7177_0ddf,
                500,
                "set<float*>",
                48,
            ),
            one(
                "N15",
                set(optional(scalar(I32)), true),
                0x6a6f_aa5a,
                500,
                "set<optional<int> >",
                48,
            ),
            one(
                "N16",
                set(optional(scalar(I32)), false),
                0xb9ff_821e,
                500,
                "unordered_set<optional<int> >",
                48,
            ),
            one(
                "N17",
                map(scalar(I32), owned(inner()), true),
                0xa5b7_9f69,
                500,
                "map<int,Inner*>",
                48,
            ),
            one(
                "N18",
                map(FieldType::String, owned(FieldType::String), true),
                0x19db_62b8,
                500,
                "map<string,string*>",
                48,
            ),
            one(
                "N19",
                map(scalar(I32), FieldType::Bitset(4), true),
                0x722f_fe71,
                500,
                "map<int,bitset<4> >",
                48,
            ),
            one(
                "N20",
                map(scalar(I32), optional(scalar(F32)), false),
                0x15e5_8e15,
                500,
                "unordered_map<int,optional<float> >",
                48,
            ),
            one(
                "N21",
                FieldType::Tuple(vec![scalar(I32), owned(inner())]),
                0x8fb6_a2f8,
                62,
                "pair<int,unique_ptr<Inner,default_delete<Inner> > >",
                16,
            ),
            one(
                "N22",
                FieldType::Tuple(vec![owned(scalar(F32)), scalar(I32)]),
                0xfd29_3ce3,
                62,
                "pair<unique_ptr<float,default_delete<float> >,int>",
                16,
            ),
            one(
                "N23",
                FieldType::Tuple(vec![optional(scalar(I32)), FieldType::Bitset(3)]),
                0x29b0_f7ab,
                62,
                "pair<optional<int>,bitset<3> >",
                16,
            ),
            one(
                "N24",
                FieldType::Tuple(vec![
                    scalar(I32),
                    optional(scalar(F32)),
                    FieldType::Bitset(3),
                ]),
                0xd404_37ce,
                62,
                "tuple<int,optional<float>,bitset<3> >",
                24,
            ),
            one(
                "N25",
                FieldType::Tuple(vec![scalar(I32), scalar(F32), owned(inner())]),
                0x990d_226a,
                62,
                "tuple<int,float,unique_ptr<Inner,default_delete<Inner> > >",
                16,
            ),
            one(
                "N27",
                array(2, optional(scalar(I32))),
                0x943c_ccb5,
                82,
                "optional<int>",
                16,
            ),
            one(
                "N28",
                array(2, int_or_float.clone()),
                0x4a83_f149,
                82,
                "variant<int,float>",
                16,
            ),
            one(
                "N30",
                optional(owned(inner())),
                0xab6a_b8bf,
                62,
                "optional<unique_ptr<Inner,default_delete<Inner> > >",
                16,
            ),
            one(
                "N31",
                optional(FieldType::Bitset(8)),
                0x35bf_a092,
                62,
                "optional<bitset<8> >",
                16,
            ),
            one(
                "N32",
                optional(FieldType::Atomic(I32)),
                0xa5e8_cbb2,
                62,
                "optional<atomic<int> >",
                8,
            ),
            one(
                "N33",
                optional(optional(scalar(I32))),
                0xabf7_d9ba,
                62,
                "optional<optional<int> >",
                12,
            ),
            one(
                "N34",
                optional(int_or_float.clone()),
                0xf796_725e,
                62,
                "optional<variant<int,float> >",
                12,
            ),
            one(
                "N35",
                optional(vec(owned(inner()))),
                0xf354_e913,
                62,
                "optional<vector<unique_ptr<Inner,default_delete<Inner> > > >",
                32,
            ),
            one(
                "N36",
                owned(optional(scalar(I32))),
                0x257a_85d5,
                69,
                "optional<int>*",
                8,
            ),
            one(
                "N37",
                owned(FieldType::Bitset(8)),
                0x6197_dc38,
                69,
                "bitset<8>*",
                8,
            ),
            one(
                "N38",
                owned(FieldType::Atomic(I32)),
                0xda64_e7d7,
                69,
                "atomic<int>*",
                8,
            ),
            one(
                "N39",
                owned(owned(inner())),
                0x3196_0e42,
                69,
                "unique_ptr<Inner,default_delete<Inner> >*",
                8,
            ),
            one(
                "N40",
                owned(int_or_float.clone()),
                0xac81_885e,
                69,
                "variant<int,float>*",
                8,
            ),
            one(
                "N41",
                owned(vec(owned(inner()))),
                0x5ea1_22bb,
                69,
                "vector<unique_ptr<Inner,default_delete<Inner> > >*",
                8,
            ),
            one(
                "N42",
                owned(FieldType::Tuple(vec![
                    scalar(I32),
                    scalar(F32),
                    scalar(F64),
                ])),
                0xc6bf_4306,
                69,
                "tuple<int,float,double>*",
                8,
            ),
            one(
                "N44",
                owned(vec(FieldType::Atomic(I32))),
                0xa830_1f90,
                69,
                "vector<atomic<int> >*",
                8,
            ),
            one(
                "N45",
                optional(vec(FieldType::Atomic(I32))),
                0xcdc4_12a1,
                62,
                "optional<vector<atomic<int> > >",
                32,
            ),
            one(
                "N46",
                array(2, vec(FieldType::Bitset(8))),
                0x0d2e_4845,
                500,
                "vector<bitset<8> >",
                48,
            ),
            one(
                "N47",
                array(
                    2,
                    FieldType::Tuple(vec![optional(scalar(I32)), scalar(I32)]),
                ),
                0x3f35_56ac,
                82,
                "pair<optional<int>,int>",
                24,
            ),
            one(
                "N48",
                array(2, map(scalar(I32), optional(scalar(F32)), true)),
                0x4d46_512c,
                500,
                "map<int,optional<float> >",
                96,
            ),
            one(
                "N43",
                int_or_float,
                0x9355_6bfe,
                62,
                "variant<int,float>",
                8,
            ),
        ];
        classes.push((
            "N26",
            vec![
                ("fA", array(2, FieldType::Atomic(Bool))),
                ("fB", array(2, FieldType::Atomic(F64))),
                ("fC", array(3, FieldType::Bitset(70))),
            ],
            0xa8bd_63b4,
            vec![
                ("fA", 82, "atomic<bool>".to_owned(), 2),
                ("fB", 82, "atomic<double>".to_owned(), 16),
                ("fC", 500, "bitset<70>".to_owned(), 48),
            ],
        ));
        classes.push((
            "N29",
            vec![
                ("fM", array(2, optional(FieldType::String))),
                ("fN", optional(FieldType::Bitset(3))),
            ],
            0x80b6_0e91,
            vec![
                ("fM", 82, "optional<string>".to_owned(), 80),
                ("fN", 62, "optional<bitset<3> >".to_owned(), 16),
            ],
        ));
        // The collections' kinds and items' codes, and the arrays' lengths,
        // where ROOT prints them ("stl 1 of 45", "length 2"): the class, its
        // member, (stl, of), length.
        let stl_and_array = [
            ("N1", "fM", (1, 63), 0),
            ("N2", "fM", (1, 45), 0),
            ("N3", "fM", (1, 56), 0),
            ("N4", "fM", (1, 58), 0),
            ("N5", "fM", (1, 63), 0),
            ("N6", "fM", (1, 63), 0),
            ("N7", "fM", (1, 63), 0),
            ("N8", "fM", (1, 63), 0),
            ("N9", "fM", (1, 61), 0),
            ("N10", "fM", (1, 61), 0),
            ("N11", "fM", (1, 61), 0),
            ("N12", "fM", (1, 61), 0),
            ("N13", "fM", (1, 63), 0),
            ("N14", "fM", (6, 45), 0),
            ("N15", "fM", (6, 61), 0),
            ("N16", "fM", (10, 61), 0),
            ("N17", "fM", (4, 61), 0),
            ("N18", "fM", (4, 61), 0),
            ("N19", "fM", (4, 61), 0),
            ("N20", "fM", (12, 61), 0),
            ("N26", "fA", (0, 0), 2),
            ("N26", "fB", (0, 0), 2),
            ("N26", "fC", (8, 0), 3),
            ("N27", "fM", (0, 0), 2),
            ("N28", "fM", (0, 0), 2),
            ("N29", "fM", (0, 0), 2),
            ("N46", "fM", (1, 61), 2),
            ("N47", "fM", (0, 0), 2),
            ("N48", "fM", (4, 61), 2),
        ];
        for (name, members, sum, elements) in classes {
            let record = members
                .into_iter()
                .fold(Record::new(name).version(2), |r, (m, ty)| r.member(m, ty));
            let described = info(&record, Holder::RNTuple).expect(name);
            let ours: Vec<_> = described
                .elements()
                .iter()
                .map(|e| (e.name(), e.type_code(), e.type_name().to_owned(), e.size()))
                .collect();
            assert_eq!(ours, elements, "{name}");
            for e in described.elements() {
                let (stl, length) = stl_and_array
                    .iter()
                    .find(|(class, member, ..)| *class == name && *member == e.name())
                    .map_or(((0, 0), 0), |&(_, _, stl, length)| (stl, length));
                let dim = i32::from(length != 0);
                assert_eq!(e.stl_and_array(), (stl, (length, dim)), "{name}");
            }
            assert_eq!(
                field_class(&record).map(|(v, sum)| (v, format!("{sum:#010x}"))),
                Some((2, format!("{sum:#010x}"))),
                "{name}"
            );
            // None of them is streamed.
            let first = &record.members[0];
            assert_eq!(
                info(&record, Holder::Streamer)
                    .map(|_| ())
                    .expect_err(name)
                    .to_string(),
                format!(
                    "class {name}: a member `{}` of type {} has no ROOT class description",
                    first.name, first.ty
                ),
            );
        }
    }

    /// What ROOT makes no dictionary of, in an `RNTuple` too, and a class
    /// held by a pointer that has no description: the class has no
    /// description, and its field no version.
    #[test]
    fn record_members_without_description_are_named() {
        let late = Record::new("Late").member("fV", FieldType::Any);
        let pointer = holding("Pointer", FieldType::Owned(boxed(FieldType::Record(late))));
        let e = info(&pointer, Holder::RNTuple).expect_err("no description");
        assert_eq!(
            e.to_string(),
            "class Late: a member `fV` of type Value has no ROOT class description"
        );
        assert_eq!(field_class(&pointer), None);
        // Collections of what C++ cannot copy, arrays of pointers, of arrays.
        let atomics = FieldType::Vec(boxed(FieldType::Atomic(Scalar::I32)));
        let optional = FieldType::Optional(boxed(FieldType::Owned(boxed(inner()))));
        let pair = FieldType::Tuple(vec![
            scalar(Scalar::I32),
            FieldType::Owned(boxed(scalar(Scalar::F32))),
        ]);
        let array = |item| FieldType::Array {
            len: 2,
            item: boxed(item),
        };
        let atomic_values = FieldType::Map {
            key: boxed(scalar(Scalar::I32)),
            value: boxed(FieldType::Atomic(Scalar::I32)),
            ordered: true,
        };
        let optional_pointers = FieldType::Set {
            item: boxed(optional.clone()),
            ordered: true,
        };
        for ty in [
            atomics.clone(),
            FieldType::Vec(boxed(optional.clone())),
            FieldType::Vec(boxed(pair)),
            atomic_values,
            optional_pointers,
            array(FieldType::Owned(boxed(inner()))),
            array(optional),
            // ROOT hashes an array of these without the deleter.
            array(FieldType::Vec(boxed(FieldType::Owned(boxed(inner()))))),
            array(array(FieldType::Atomic(Scalar::I32))),
        ] {
            let record = holding("Late", ty.clone());
            let e = info(&record, Holder::RNTuple).expect_err("no dictionary");
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
            assert_eq!(
                e.to_string(),
                format!("class Late: a member `fM` of type {ty} has no ROOT class description")
            );
            assert_eq!(field_class(&record), None);
        }
    }

    /// The sizes `sizeof` gives on 64-bit Linux: ROOT's bases `TObject`
    /// (16 bytes) and `TNamed` (64), a `TString` (24) and a `std::string`
    /// (32) of libstdc++, each followed by a member, padded to 8.
    #[test]
    fn records_are_as_large_as_in_cpp() {
        let base = |name| FieldType::Record(Record::new(name));
        let sized = |record: Record| layout(&FieldType::Record(record));
        let object = Record::new("O")
            .base(base("TObject"))
            .member("fI", scalar(Scalar::I32));
        assert_eq!(sized(object), Some((24, 8)));
        let named = Record::new("N")
            .base(base("TNamed"))
            .member("fD", scalar(Scalar::F64));
        assert_eq!(sized(named), Some((72, 8)));
        let tstring = Record::new("T")
            .member("fS", FieldType::String)
            .member("fI", scalar(Scalar::I32));
        assert_eq!(sized(tstring), Some((32, 8)));
        let std_string = Record::new("S")
            .std_string("fS")
            .member("fI", scalar(Scalar::I32));
        assert_eq!(sized(std_string), Some((40, 8)));
        // Another base is its members: none here.
        let other = Record::new("B")
            .base(base("Empty"))
            .member("fI", scalar(Scalar::I32));
        assert_eq!(sized(other), Some((4, 4)));
    }

    /// What ROOT has no name for: a variant of nothing, a record of no name.
    #[test]
    fn nameless_types_have_no_root_name() {
        assert_eq!(type_name(&FieldType::Variant(Vec::new())), None);
        assert_eq!(type_name(&FieldType::Record(Record::new(""))), None);
        assert_eq!(
            type_name(&FieldType::Variant(vec![scalar(Scalar::I32)])).as_deref(),
            Some("variant<int>")
        );
        assert_eq!(
            type_name(&FieldType::Record(Record::new("Hit"))).as_deref(),
            Some("Hit")
        );
    }

    /// A class derives from `TObject` through its bases only: a member of
    /// class `TObject`, or a base that is not one, does not make it one.
    #[test]
    fn only_bases_make_a_tobject() {
        let tobject = || FieldType::Record(Record::new("TObject"));
        let plain = Record::new("Plain").member("fX", scalar(Scalar::I32));
        assert!(!inherits_tobject(
            &Record::new("Derived").base(FieldType::Record(plain))
        ));
        assert!(!inherits_tobject(
            &Record::new("Holder").member("fObject", tobject())
        ));
        assert!(inherits_tobject(&Record::new("Object").base(tobject())));
    }

    /// `rootcling` makes no dictionary of a `vector<atomic<int> >`: its
    /// items cannot be copied.
    #[test]
    fn collections_of_atomics_have_no_dictionary() {
        let atomic = FieldType::Atomic(Scalar::I32);
        assert!(!root_has_dictionary(&FieldType::Vec(boxed(atomic))));
        assert!(root_has_dictionary(&FieldType::Vec(boxed(scalar(
            Scalar::I32
        )))));
    }

    /// A tuple of other than two items is a `std::tuple`; of two, a
    /// `std::pair`, unless one of them is a tuple.
    #[test]
    fn tuples_of_three_are_tuples() {
        let three = FieldType::Tuple(vec![
            scalar(Scalar::I32),
            scalar(Scalar::F32),
            scalar(Scalar::I32),
        ]);
        assert!(holds_tuple(&three));
        let two = FieldType::Tuple(vec![scalar(Scalar::I32), scalar(Scalar::F32)]);
        assert!(!holds_tuple(&two));
    }

    /// A map holds a tuple when its key is one, even if its value is not.
    #[test]
    fn maps_with_tuple_keys_hold_tuples() {
        let three = FieldType::Tuple(vec![
            scalar(Scalar::I32),
            scalar(Scalar::F32),
            scalar(Scalar::I32),
        ]);
        let map = FieldType::Map {
            key: boxed(three),
            value: boxed(scalar(Scalar::I32)),
            ordered: true,
        };
        assert!(holds_tuple(&map));
    }

    /// `rootcling` makes no dictionary of an array of `std::unique_ptr`,
    /// though it makes one of the pointer alone.
    #[test]
    fn arrays_of_unique_pointers_have_no_dictionary() {
        let owned = FieldType::Owned(boxed(scalar(Scalar::I32)));
        assert!(root_has_dictionary(&owned));
        let array = FieldType::Array {
            len: 2,
            item: boxed(owned),
        };
        assert!(!root_has_dictionary(&array));
    }

    /// A pair with an optional value on either side is not streamed as an
    /// object: it has no record.
    #[test]
    fn pairs_of_unstreamed_items_have_no_record() {
        let number = scalar(Scalar::I32);
        let optional = FieldType::Optional(boxed(scalar(Scalar::I32)));
        assert!(pair(&number, &optional).is_none());
        assert!(pair(&optional, &number).is_none());
        let both = pair(&number, &scalar(Scalar::F32)).expect("a pair");
        assert_eq!(both.name, "pair<int,float>");
    }

    /// A variant's index takes one byte below 255 alternatives, two from
    /// 255 on: a variant of bytes is then twice as large.
    #[test]
    fn variant_indexes_grow_at_255_alternatives() {
        let bytes = |n: usize| FieldType::Variant(vec![scalar(Scalar::U8); n]);
        assert_eq!(layout(&bytes(2)), Some((2, 1)));
        assert_eq!(layout(&bytes(254)), Some((2, 1)));
        assert_eq!(layout(&bytes(255)), Some((4, 2)));
    }

    /// An array is counted by a counter member only: a plain `int` of the
    /// name is not one.
    #[test]
    fn arrays_are_counted_by_counters_only() {
        let counted = Record::new("Late")
            .member("fN", scalar(Scalar::I32))
            .counted("fPt", FieldType::Vec(boxed(scalar(Scalar::F32))), "fN");
        let e = info(&counted, Holder::Streamer).expect_err("fN counts nothing");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.to_string().contains("is counted by `fN`"), "{e}");
        let other = Record::new("Late").counter("fM").counted(
            "fPt",
            FieldType::Vec(boxed(scalar(Scalar::F32))),
            "fN",
        );
        let e = info(&other, Holder::Streamer).expect_err("fM counts nothing named fN");
        assert!(e.to_string().contains("is counted by `fN`"), "{e}");
    }
}
