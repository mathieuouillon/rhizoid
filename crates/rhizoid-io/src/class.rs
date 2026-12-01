//! From a record type to a ROOT class description: what `put` writes an
//! object with, and what a tree splits a record into branches by.
//!
//! There is one description of a type, its [`Record`]; the class
//! description ROOT knows (`TStreamerInfo`) is made from it, checksum
//! included.

use std::sync::Arc;

use crate::columnar::{FieldType, Member, Record, Role};
use crate::core::error::{Error, ErrorKind, Result};
use crate::streamer::{self, StreamerElement, StreamerInfo, StreamerSet};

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

/// One member's element.
fn element(record: &Record, member: &Member) -> Result<StreamerElement> {
    let name = member.name.as_str();
    let none = || {
        Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "class {}: a member `{name}` of type {} has no ROOT class description",
                record.name, member.ty
            ),
        ))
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
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "class {}: `{name}` is counted by `{count}`, which is not an `i32` member",
                    record.name
                ),
            ));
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
        (FieldType::Vec(item), _) => match &**item {
            FieldType::Scalar(scalar) => {
                let (code, _, of) = StreamerElement::scalar_info(*scalar);
                StreamerElement::new_vector(name, of, code)
            }
            FieldType::String => StreamerElement::new_vector(name, "string", 61),
            FieldType::Record(item) => StreamerElement::new_vector(name, &item.name, 61),
            _ => return none(),
        },
        (FieldType::Record(class), _) => {
            let info = info(class)?;
            StreamerElement::new_object(
                name,
                &class.name,
                size(class, &info),
                inherits_tobject(class),
            )
        }
        _ => return none(),
    })
}

/// The class description of a record type.
///
/// `Unsupported` for one with a member ROOT has no class member for: an
/// optional value, a map, a variant, …
pub(crate) fn info(record: &Record) -> Result<Arc<StreamerInfo>> {
    if BASES.iter().any(|(class, _)| *class == record.name) {
        return streamer::builtin()
            .latest(&record.name)
            .cloned()
            .ok_or_else(|| Error::malformed("a class without its description"));
    }
    if record.name.is_empty() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "a record without a name is not a class",
        ));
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
/// is in; ROOT's own are left out.
pub(crate) fn infos(ty: &FieldType, out: &mut Vec<Arc<StreamerInfo>>) -> Result<()> {
    match ty {
        FieldType::Scalar(_) | FieldType::String | FieldType::Any => Ok(()),
        FieldType::Array { item, .. }
        | FieldType::Vec(item)
        | FieldType::Optional(item)
        | FieldType::Set { item, .. } => infos(item, out),
        FieldType::Map { key, value, .. } => {
            infos(key, out)?;
            infos(value, out)
        }
        FieldType::Tuple(items) | FieldType::Variant(items) => {
            items.iter().try_for_each(|item| infos(item, out))
        }
        FieldType::Record(record) => {
            if BASES.iter().any(|(class, _)| *class == record.name)
                || out.iter().any(|i| i.class_name() == record.name)
            {
                return Ok(());
            }
            out.push(info(record)?);
            record
                .members
                .iter()
                .try_for_each(|member| infos(&member.ty, out))
        }
    }
}

/// [`infos`] of the classes that have a description, the others left out.
pub(crate) fn known_infos(types: &[&FieldType]) -> Vec<Arc<StreamerInfo>> {
    let mut all: Vec<Arc<StreamerInfo>> = Vec::new();
    for ty in types {
        let mut own = all.clone();
        if infos(ty, &mut own).is_ok() {
            all = own;
        }
    }
    all
}

/// The descriptions an object of the type is written with, if it has one.
pub(crate) fn descriptions(ty: &FieldType) -> Result<Arc<StreamerSet>> {
    let mut all = Vec::new();
    infos(ty, &mut all)?;
    Ok(Arc::new(StreamerSet::from_arcs(all)))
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
        infos(&FieldType::Record(outer.clone()), &mut all).expect("described");
        let names: Vec<&str> = all.iter().map(|i| i.class_name()).collect();
        assert_eq!(names, ["Outer", "Inner"]);
        assert_eq!(all[0].class_version(), 3);
        assert_eq!(all[0].elements().len(), 3);
        assert_eq!(
            field_class(&outer),
            Some((3, info(&outer).expect("info").checksum()))
        );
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
