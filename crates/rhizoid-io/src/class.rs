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
    /// `std::bitset`, `std::optional` and `std::unique_ptr` members included,
    /// as ROOT describes them. No pairs.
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

/// ROOT's name of a type (`vector<vector<float> >`, `map<string,int>`), of
/// the types that have one: no arrays, optional values or variants.
pub(crate) fn type_name(ty: &FieldType) -> Option<String> {
    let template = |class: &str, args: &[&FieldType]| {
        let args: Vec<String> = args.iter().map(|a| type_name(a)).collect::<Option<_>>()?;
        let args = args.join(",");
        let space = if args.ends_with('>') { " " } else { "" };
        Some(format!("{class}<{args}{space}>"))
    };
    match ty {
        FieldType::Scalar(s) => Some(StreamerElement::scalar_info(*s).2.to_owned()),
        FieldType::String => Some("string".to_owned()),
        FieldType::Vec(item) => template("vector", &[item]),
        FieldType::Set { item, ordered } => {
            template(if *ordered { "set" } else { "unordered_set" }, &[item])
        }
        FieldType::Map {
            key,
            value,
            ordered,
        } => template(
            if *ordered { "map" } else { "unordered_map" },
            &[key, value],
        ),
        FieldType::Tuple(items) => match items.as_slice() {
            [first, second] => template("pair", &[first, second]),
            [] => None,
            items => template("tuple", &items.iter().collect::<Vec<_>>()),
        },
        FieldType::Record(record) if !record.name.is_empty() => Some(record.name.clone()),
        _ => None,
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

/// The record of a `std::tuple`, with the members ROOT gives it.
fn tuple(ty: &FieldType, items: &[FieldType]) -> Option<Record> {
    let record = Record::new(type_name(ty)?).version(1);
    let members = items.iter().enumerate();
    Some(members.fold(record, |record, (i, ty)| match ty {
        FieldType::String => record.std_string(format!("_{i}")),
        ty => record.member(format!("_{i}"), ty.clone()),
    }))
}

/// Whether a type holds a `std::tuple`, to any depth. ROOT reads one split
/// into branches, and not one streamed as an object: where the C++ library
/// lays it out backwards it knows no description by the checksum.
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

/// The record of a `std::pair`.
pub(crate) fn pair(first: &FieldType, second: &FieldType) -> Option<Record> {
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

/// The element of a member that is an STL collection.
pub(crate) fn collection(name: &str, ty: &FieldType) -> Option<StreamerElement> {
    let (code, size, item) = match ty {
        FieldType::Vec(item) => (1, 24, &**item),
        FieldType::Set { item, ordered } => (if *ordered { 6 } else { 10 }, 48, &**item),
        FieldType::Map { ordered, .. } => (if *ordered { 4 } else { 12 }, 48, ty),
        _ => return None,
    };
    let of = match item {
        FieldType::Scalar(scalar) => StreamerElement::scalar_info(*scalar).0,
        _ => 61,
    };
    let class = type_name(ty)?;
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
        FieldType::Tuple(_) | FieldType::Record(_) => {
            let record = record(ty)?;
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
        FieldType::Variant(_) | FieldType::Any => None,
    }
}

/// The bytes of a `std::bitset<len>`: words of 64 bits.
fn bitset_size(len: usize) -> Option<i32> {
    i32::try_from(len.div_ceil(64).max(1).checked_mul(8)?).ok()
}

/// The name ROOT hashes a `std::unique_ptr<T>` member by, deleter
/// included (`TDataMember::GetTrueTypeName`).
fn owned_name(item: &FieldType) -> Option<String> {
    let item = type_name(item)?;
    let space = if item.ends_with('>') { " " } else { "" };
    Some(format!("unique_ptr<{item},default_delete<{item}{space}> >"))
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
        (
            FieldType::Atomic(_)
            | FieldType::Bitset(_)
            | FieldType::Optional(_)
            | FieldType::Owned(_),
            _,
        ) if holder == Holder::RNTuple => return unstreamed(record, member),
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
/// for a member that rhizoid does not stream: an object of a class with no
/// dictionary (`std::atomic`, `std::optional`), a bitset, a pointer
/// (`std::unique_ptr`), or none (a `std::unique_ptr` of a number, which
/// ROOT leaves out). `Unsupported` for a type rhizoid has no ROOT name for
/// yet, and for a class in it that has no description.
fn unstreamed(record: &Record, member: &Member) -> Result<Option<StreamerElement>> {
    let name = member.name.as_str();
    let ty = &member.ty;
    let missing = || no_description(record, member);
    // The classes held are described too, as ROOT has them beside this one.
    if let FieldType::Optional(item) | FieldType::Owned(item) = ty {
        infos(item, Holder::RNTuple, &mut Vec::new())?;
    }
    Ok(Some(match ty {
        FieldType::Atomic(scalar) => {
            let (_, size, item) = StreamerElement::scalar_info(*scalar);
            StreamerElement::new_object(name, &format!("atomic<{item}>"), size, false)
        }
        // `ROOT::kSTLbitset`, of no item type.
        FieldType::Bitset(len) => StreamerElement::new_stl(
            name,
            &format!("bitset<{len}>"),
            bitset_size(*len).ok_or_else(missing)?,
            (8, 0),
        ),
        FieldType::Optional(item) => {
            let (item, (size, _)) = (
                type_name(item).ok_or_else(missing)?,
                layout(ty).ok_or_else(missing)?,
            );
            let space = if item.ends_with('>') { " " } else { "" };
            StreamerElement::new_object(name, &format!("optional<{item}{space}>"), size, false)
        }
        FieldType::Owned(item) => match &**item {
            FieldType::Scalar(_) => return Ok(None),
            FieldType::String => StreamerElement::new_string_pointer(name),
            item => {
                let tobject = matches!(item, FieldType::Record(r) if inherits_tobject(r));
                StreamerElement::new_pointer(name, &type_name(item).ok_or_else(missing)?, tobject)
            }
        },
        _ => return Err(no_description(record, member)),
    }))
}

/// The class description of a record type, for objects in `holder`.
///
/// `Unsupported` for one with a member rhizoid does not describe there: a
/// variant, an atomic, bitset, optional or owned value outside an
/// `RNTuple`, a collection of these, …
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
    // ROOT hashes a `std::unique_ptr` member as its type, which is not
    // the element it stores (the pointer, or none).
    let mut elements = Vec::with_capacity(record.members.len());
    let mut hashed = Vec::with_capacity(record.members.len());
    for member in &record.members {
        let element = element(record, member, holder)?;
        let hash = match &member.ty {
            FieldType::Owned(item) if holder == Holder::RNTuple => {
                let class = owned_name(item).ok_or_else(|| no_description(record, member))?;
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

    /// What rhizoid has no ROOT name for yet, in an `RNTuple` too, and a
    /// class held by a pointer that has no description: the class has no
    /// description, and its field no version.
    #[test]
    fn record_members_without_description_are_named() {
        let late = Record::new("Late").member("fV", FieldType::Variant(vec![scalar(Scalar::I32)]));
        let pointer = holding("Pointer", FieldType::Owned(boxed(FieldType::Record(late))));
        let e = info(&pointer, Holder::RNTuple).expect_err("no description");
        assert_eq!(
            e.to_string(),
            "class Late: a member `fV` of type a variant of i32 has no ROOT class description"
        );
        assert_eq!(field_class(&pointer), None);
        let variant = FieldType::Variant(vec![scalar(Scalar::I32)]);
        let record = holding("Late", FieldType::Optional(boxed(variant)));
        let e = info(&record, Holder::RNTuple).expect_err("no name");
        assert_eq!(
            e.to_string(),
            "class Late: a member `fM` of type Option<a variant of i32> has no ROOT class description"
        );
        assert_eq!(field_class(&record), None);
    }
}
