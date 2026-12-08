//! From a record type to a ROOT class description: what `put` writes an
//! object with, and what a tree splits a record into branches by.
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
        .sum::<i32>()
        + tobject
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

/// One member's element.
fn element(record: &Record, member: &Member) -> Result<StreamerElement> {
    let name = member.name.as_str();
    let none = || {
        Err(Error::unsupported(format!(
            "class {}: a member `{name}` of type {} has no ROOT class description",
            record.name, member.ty
        )))
    };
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
        return Ok(StreamerElement::new_var_array(
            name,
            *scalar,
            count,
            &record.name,
            version,
        ));
    }
    Ok(match (&member.ty, member.role) {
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
            let info = info(class)?;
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
            let info = info(&class)?;
            StreamerElement::new_object(name, &class.name, size(&class, &info), false)
        }
        _ => return none(),
    })
}

/// The class description of a record type.
///
/// `Unsupported` for one with a member ROOT has no class member for: an
/// optional value, a variant, …
pub(crate) fn info(record: &Record) -> Result<Arc<StreamerInfo>> {
    if BASES.iter().any(|(class, _)| *class == record.name) {
        return streamer::builtin()
            .latest(&record.name)
            .cloned()
            .ok_or_else(|| Error::malformed("a class without its description"));
    }
    if record.name.is_empty() {
        return Err(Error::unsupported("a record without a name is not a class"));
    }
    let elements = record
        .members
        .iter()
        .map(|member| element(record, member))
        .collect::<Result<Vec<_>>>()?;
    // The checksum takes those of the bases in.
    let mut bases = Vec::new();
    for member in &record.members {
        if let (Role::Base, FieldType::Record(base)) = (member.role, &member.ty) {
            bases.push(info(base)?);
        }
    }
    let checksum = |name: &str, _: i32| {
        bases
            .iter()
            .find(|b| b.class_name() == name)
            .map(|b| b.checksum())
            .or_else(|| streamer::builtin().latest(name).map(|b| b.checksum()))
    };
    Ok(Arc::new(StreamerInfo::new_class(
        format_version(),
        &record.name,
        i32::from(record.version),
        elements,
        checksum,
    )))
}

/// The descriptions of the classes a type holds, each after the class it
/// is in; ROOT's own are left out. A class has one for each of its versions
/// and layouts: see [`check_layouts`]. Those of the pairs (and the maps' ones)
/// are among them if wanted: trees and objects hold them, an `RNTuple`
/// does not.
pub(crate) fn infos(ty: &FieldType, pairs: bool, out: &mut Vec<Arc<StreamerInfo>>) -> Result<()> {
    let add = |record: &Record, out: &mut Vec<Arc<StreamerInfo>>| {
        if BASES.iter().any(|(class, _)| *class == record.name) {
            return Ok(());
        }
        let info = info(record)?;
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
        | FieldType::Set { item, .. } => infos(item, pairs, out),
        FieldType::Map { key, value, .. } => {
            if pairs && let Some(record) = pair(key, value) {
                add(&record, out)?;
            }
            infos(key, pairs, out)?;
            infos(value, pairs, out)
        }
        FieldType::Tuple(items) | FieldType::Variant(items) => {
            if pairs && let Some(record) = record(ty) {
                add(&record, out)?;
            }
            items.iter().try_for_each(|item| infos(item, pairs, out))
        }
        FieldType::Record(record) => {
            // Its members too, of a class that is there already: theirs may
            // be other classes of the same name.
            add(record, out)?;
            record
                .members
                .iter()
                .try_for_each(|member| infos(&member.ty, pairs, out))
        }
    }
}

/// [`infos`] of the classes that have a description, the others left out.
pub(crate) fn known_infos(types: &[&FieldType], pairs: bool) -> Vec<Arc<StreamerInfo>> {
    let mut all: Vec<Arc<StreamerInfo>> = Vec::new();
    for ty in types {
        let mut own = all.clone();
        if infos(ty, pairs, &mut own).is_ok() {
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
             empty",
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
         the objects of one of the two layouts empty; write the base's members as fields of its \
         own, as the file does, not a `#[root(base)]` field of class {base}, or write it to \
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
    infos(ty, true, &mut all)?;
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
    let info = info(record).ok().filter(|_| plain)?;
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
        infos(&FieldType::Record(outer.clone()), true, &mut all).expect("described");
        let names: Vec<&str> = all.iter().map(|i| i.class_name()).collect();
        assert_eq!(names, ["Outer", "Inner"]);
        assert_eq!(all[0].class_version(), 3);
        assert_eq!(all[0].elements().len(), 3);
        assert_eq!(
            field_class(&outer),
            Some((3, info(&outer).expect("info").checksum()))
        );
    }

    /// The checksum ROOT 6.40 gives the class.
    #[test]
    fn tuples_are_described_as_root_does() {
        let ty = FieldType::of::<(i32, f32, String)>();
        let record = record(&ty).expect("a tuple");
        let info = info(&record).expect("described");
        assert_eq!(info.class_name(), "tuple<int,float,string>");
        assert_eq!(info.checksum(), 0x18b9_9014);
        assert!(self::record(&FieldType::Tuple(Vec::new())).is_none());
    }

    #[test]
    fn what_a_class_cannot_have_is_named() {
        let optional = Record::new("Late")
            .member("fMaybe", FieldType::Optional(Box::new(scalar(Scalar::I32))));
        let e = info(&optional).expect_err("no such member");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.to_string().contains("fMaybe"), "{e}");
        let counted =
            Record::new("Late").counted("fPt", FieldType::Vec(Box::new(scalar(Scalar::F32))), "fN");
        let e = info(&counted).expect_err("no such counter");
        assert!(e.to_string().contains("fN"), "{e}");
        assert_eq!(field_class(&optional), None);
    }

    /// A `TString`, or an array behind a pointer, is another field in an
    /// `RNTuple` than in the class: the record is not the class's.
    #[test]
    fn a_record_of_other_fields_is_not_its_class() {
        let titled = Record::new("Titled").member("fTag", FieldType::String);
        assert!(info(&titled).is_ok());
        assert_eq!(field_class(&titled), None);
        let pointer = Record::new("Pointer").counter("fN").counted(
            "fPt",
            FieldType::Vec(Box::new(scalar(Scalar::F32))),
            "fN",
        );
        assert!(info(&pointer).is_ok());
        assert_eq!(field_class(&pointer), None);
    }
}
