//! Objects as bytes and back: class descriptions ([`StreamerInfo`]),
//! the dynamic representation ([`DynObject`]), and the traits typed models
//! implement.
//!
//! Reading interprets the class description stored in the file, so any
//! class ROOT wrote can be read without a Rust model. Writing uses the
//! descriptions embedded in this crate (captured from ROOT-written files)
//! and stores the ones it used in the file, as ROOT does.

mod custom;
mod decode;
mod encode;
mod frame;
pub(crate) mod info;
mod known;
pub(crate) mod refs;
mod stack;
pub(crate) mod value;

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

pub use custom::{Decoders, ObjectHeader, ObjectReader};
pub use info::{ElementKind, Packing, StreamerElement, StreamerInfo};

pub(crate) use decode::{
    CppType, Decoder, MAX_DIAGNOSTICS, Watched, names_collection, pair_value, read_array,
    read_array_into, sequence_of, split_template, weight,
};
pub(crate) use encode::{Encoder, REFERENCE, Used};
pub(crate) use frame::{
    BYTE_COUNT_MASK, CLASS_MASK, MAP_OFFSET, MEMBER_WISE, OnMismatch, finish, named_places,
    read_header, words,
};
pub(crate) use info::{
    Fallback, LayoutKey, Said, Scalar, StreamerSet, append_to_list, decode_list, decode_rules,
    encode_list, read_with, where_they_differ,
};
#[cfg(all(test, feature = "_fuzz", not(target_arch = "wasm32")))]
pub(crate) use stack::counting_steps;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use stack::on_small_stack;
pub(crate) use stack::{Deep, deeper};

pub(crate) use value::{DynObject, Scalars, Value};

use crate::core::error::Result;

/// A Rust type that models a ROOT class.
pub trait RootClass {
    /// The ROOT class name, as written in keys and class tags.
    const CLASS_NAME: &'static str;
}

/// Builds a typed model from an object decoded from its class description.
///
/// This is the evolution path of [`File::get`](crate::File::get): it works
/// for every version of the class whose members it reads by name.
pub trait FromDyn: Sized {
    /// Converts the object.
    ///
    /// # Errors
    ///
    /// `ClassMismatch` if the object is of another class; `NotFound` or
    /// `TypeMismatch` if a member is missing or of an unexpected type.
    fn from_dyn(obj: &DynObject) -> Result<Self>;

    /// Converts what a key holds: an object, or the `std::vector`,
    /// `std::map` or `std::string` that `TFile::WriteObject` wrote.
    ///
    /// # Errors
    ///
    /// As [`from_dyn`](Self::from_dyn); `TypeMismatch` for a collection
    /// where an object is expected, and the reverse.
    ///
    /// References to objects read before are copies of them here
    /// ([`Value::expanded`]), and a reference to an object around it (a
    /// slice's pie) null; but for `Value`, `DynObject` and collections of
    /// `Value`, which keep them.
    fn from_stored(value: &Value) -> Result<Self> {
        match &*refs::typed(value)? {
            Value::Object(object) => Self::from_dyn(object),
            other => Err(crate::Error::type_mismatch(format!(
                "the key holds {}, not an object: ask for a `Value`, or a `Vec`, a map or a \
                     `String` of what it holds",
                other.type_name()
            ))),
        }
    }
}

/// Anything, as it is.
impl FromDyn for Value {
    fn from_dyn(obj: &DynObject) -> Result<Self> {
        Ok(Self::Object(Box::new(obj.clone())))
    }
    fn from_stored(value: &Value) -> Result<Self> {
        Ok(value.clone())
    }
}

/// Collections, which are stored without being objects.
macro_rules! stored_collections {
    ($([$($generics:tt)*] $t:ty;)*) => {$(
        impl<$($generics)*> FromDyn for $t {
            fn from_dyn(obj: &DynObject) -> Result<Self> {
                Err(crate::Error::type_mismatch(format!("the key holds an object of class {}, not a collection", obj.class()),
                ))
            }
            fn from_stored(value: &Value) -> Result<Self> {
                let keeps = crate::element::keeps_references(
                    &<Self as crate::Element>::field_type(),
                );
                let value = if keeps { Cow::Borrowed(value) } else { refs::typed(value)? };
                match &*value {
                    Value::Object(object) => Self::from_dyn(object),
                    value => <Self as crate::Element>::from_value(value),
                }
            }
        }
    )*};
}

stored_collections!(
    [] String;
    [T: crate::Element] Vec<T>;
    [T: crate::Element + Ord] std::collections::BTreeSet<T>;
    [T: crate::Element + Eq + core::hash::Hash, S: core::hash::BuildHasher + Default] std::collections::HashSet<T, S>;
    [K: crate::Element + Ord, V: crate::Element] std::collections::BTreeMap<K, V>;
    [K: crate::Element + Eq + core::hash::Hash, V: crate::Element, S: core::hash::BuildHasher + Default] std::collections::HashMap<K, V, S>;
);

/// Converts a value into the object written to a file.
pub trait ToDyn {
    /// The object to write; its class must have a known description.
    fn to_dyn(&self) -> DynObject;
}

impl FromDyn for DynObject {
    fn from_dyn(obj: &DynObject) -> Result<Self> {
        Ok(obj.clone())
    }
    /// As it is: references stay references.
    fn from_stored(value: &Value) -> Result<Self> {
        match value {
            Value::Object(object) => Ok((**object).clone()),
            other => Err(other.mismatch("an object")),
        }
    }
}

impl ToDyn for DynObject {
    fn to_dyn(&self) -> DynObject {
        self.clone()
    }
}

/// An empty array of the type `s` decodes to.
pub(crate) fn empty_array(s: Scalar) -> Scalars {
    match s {
        Scalar::Bool => Scalars::Bool(Vec::new()),
        Scalar::I8 => Scalars::I8(Vec::new()),
        Scalar::U8 => Scalars::U8(Vec::new()),
        Scalar::I16 => Scalars::I16(Vec::new()),
        Scalar::U16 => Scalars::U16(Vec::new()),
        Scalar::I32 => Scalars::I32(Vec::new()),
        Scalar::U32 => Scalars::U32(Vec::new()),
        Scalar::I64 => Scalars::I64(Vec::new()),
        Scalar::U64 => Scalars::U64(Vec::new()),
        Scalar::F32 | Scalar::Float16(_) => Scalars::F32(Vec::new()),
        Scalar::F64 | Scalar::Double32(_) => Scalars::F64(Vec::new()),
    }
}

/// The class descriptions of files written by ROOT 6.42
/// (`tests/cross/root_make.C`, `root_tree.C`, `root_function_kinds.C` and
/// others, merged by the test `regenerate_builtin`): every class the data models and the tree writer
/// write, and their dependencies.
const BUILTIN: &[u8] = include_bytes!("builtin.bin");
/// The key length of the record the descriptions were captured from; class
/// tags in [`BUILTIN`] count from the start of that key.
const BUILTIN_ORIGIN: u32 = 64;

/// The built-in class descriptions, decoded once.
pub(crate) fn builtin() -> &'static StreamerSet {
    static SET: OnceLock<StreamerSet> = OnceLock::new();
    SET.get_or_init(|| {
        decode_list(BUILTIN, BUILTIN_ORIGIN)
            .map(|(infos, _)| StreamerSet::new(infos))
            .unwrap_or_default()
    })
}

/// The descriptions to store for `classes`: each, then what it depends on,
/// without duplicates. A class takes the description it was written with
/// (`written`), else the newest in the first of `sets` that has one.
pub(crate) fn closure(
    written: &[Arc<StreamerInfo>],
    sets: &[&StreamerSet],
    classes: &[String],
) -> Vec<Arc<StreamerInfo>> {
    let mut out: Vec<Arc<StreamerInfo>> = Vec::new();
    let mut stack: Vec<String> = classes.iter().rev().cloned().collect();
    while let Some(class) = stack.pop() {
        if out.iter().any(|i| i.class_name() == class) {
            continue;
        }
        // Every version written (objects of two versions of a class may
        // share a file), else the newest known.
        let mut found: Vec<&Arc<StreamerInfo>> =
            written.iter().filter(|i| i.class_name() == class).collect();
        if found.is_empty() {
            found.extend(sets.iter().find_map(|s| s.latest(&class)));
        }
        let mut deps: Vec<String> = Vec::new();
        for info in found {
            deps.extend(info.dependencies().map(str::to_owned));
            out.push(Arc::clone(info));
        }
        stack.extend(deps.into_iter().rev());
    }
    out
}

/// The class-description list and objects decoded with it, for the fuzz
/// targets. The first byte chooses: a list (its descriptions then decode
/// the same bytes as objects), or an object of a built-in class; and, by
/// its top bit, whether objects nested deep go on on threads of their own
/// or stop with an error (both are fuzzed; neither overflows).
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_decode(data: &[u8]) {
    const CLASSES: [&str; 12] = [
        "TH1D",
        "TH2F",
        "TProfile",
        "TGraphAsymmErrors",
        "TF1",
        "TTree",
        "TBranchElement",
        "TLeafF",
        "TList",
        "TObjArray",
        "TNamed",
        "TObjString",
    ];
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    // An eighth of the threads an untrusted file's object may start: up
    // to 8 classes are decoded, each a recursion of its own, and the whole
    // input should take no more than one such object.
    let most = crate::ReadLimits::untrusted().max_deep_threads / 8;
    let deep = Deep::read(mode & 0x80 != 0).at_most(most);
    let decode = |set: &StreamerSet, class: &str| {
        let mut d = Decoder::new(set, builtin(), OnMismatch::Reposition).deep(deep);
        let _ = d.object(&mut crate::core::buffer::RBuffer::new(rest, 0), class);
    };
    if mode & 1 == 0 {
        if let Ok((infos, _)) = decode_list(rest, 0) {
            let names: Vec<String> = infos
                .iter()
                .take(8)
                .map(|i| i.class_name().to_owned())
                .collect();
            let set = StreamerSet::new(infos);
            for class in &names {
                decode(&set, class);
            }
        }
    } else {
        let class = CLASSES[usize::from(mode >> 1) % CLASSES.len()];
        decode(&StreamerSet::default(), class);
    }
}

/// What the nested targets may decode to: small, so that going past it
/// shows.
#[cfg(feature = "_fuzz")]
const FUZZ_BUDGET: u64 = 8 << 20;

/// A generated type name.
#[cfg(feature = "_fuzz")]
fn fuzz_type(c: &mut crate::__fuzz::Choices<'_>, classes: &[String], depth: usize) -> String {
    if depth > 6 || c.below(3) == 0 {
        return match c.below(7) {
            0 => "int".to_owned(),
            1 => "char".to_owned(),
            2 => "string".to_owned(),
            3 => "TString".to_owned(),
            // An enum the members name (see `fuzz_classes`).
            4 => "E0".to_owned(),
            _ => classes[c.below(classes.len())].clone(),
        };
    }
    let inner = fuzz_type(c, classes, depth + 1);
    match c.below(9) {
        0 => format!("map<{inner},{}>", fuzz_type(c, classes, depth + 1)),
        1 => format!("set<{inner}>"),
        2 => {
            let n = c.one_of(&[2, 30, 63, 64, 65, 2000]);
            format!("{}{inner}{}", "vector<".repeat(n), ">".repeat(n))
        }
        // A class of a template that nothing describes.
        3 => format!("T<{inner}>"),
        // A pointer to one, or to a collection (kSTLp).
        4 => format!("T<{inner}>*"),
        5 => format!("vector<{inner}>*"),
        _ => format!("vector<{inner}>"),
    }
}

/// Generated classes, the first one's name first. Some sets are of bases
/// only, each class of those after it: many parts, and an end.
#[cfg(feature = "_fuzz")]
fn fuzz_classes(c: &mut crate::__fuzz::Choices<'_>) -> (Vec<String>, StreamerSet) {
    let bases = c.below(4) == 0;
    let classes: Vec<String> = (0..=c.below(8))
        .map(|i| format!("C{i}{}", "x".repeat(c.one_of(&[0, 0, 0, 100, 60_000]))))
        .collect();
    let infos = classes.iter().enumerate().map(|(k, class)| {
        if bases {
            let after = classes.get(k + 1..).unwrap_or_default();
            let elements = (0..c.below(8).min(8 * after.len()))
                .map(|_| StreamerElement::new_base(&after[c.below(after.len())], 1, ""));
            return StreamerInfo::new_class(9, class, 1, elements.collect(), |_, _| None);
        }
        let elements = (0..c.below(6))
            .map(|i| {
                let name = format!("f{i}{}", "m".repeat(c.one_of(&[0, 0, 0, 100, 60_000])));
                let other = &classes[c.below(classes.len())];
                match c.below(13) {
                    0 => StreamerElement::new_base(other, 1, ""),
                    // An enum, and a collection of them.
                    9 => StreamerElement::new_scalar(&name, Scalar::I32).with_type("E0", 3),
                    10 => StreamerElement::new_stl(&name, "vector<E0>", 24, (1, 3)),
                    // A pointer to a class of a template, and to a
                    // collection.
                    11 => StreamerElement::new_object(&name, other, 8, c.below(2) == 0)
                        .with_type(&format!("T<{other}>*"), c.one_of(&[64, 69])),
                    // As ROOT describes one, a collection; as another
                    // writer might, a member whose bytes are kept.
                    12 => {
                        let class = format!("vector<{}>*", fuzz_type(c, &classes, 0));
                        if c.below(2) == 0 {
                            StreamerElement::new_stl(&name, &class, 8, (1, 61))
                                .with_type(&class, 71)
                        } else {
                            StreamerElement::new_object(&name, &class, 8, false)
                                .with_type(&class, 71)
                        }
                    }
                    1 => StreamerElement::new_object(&name, other, 8, false),
                    2 => StreamerElement::new_object(&name, other, 8, true),
                    3 | 4 => {
                        let class = format!("vector<{}>", fuzz_type(c, &classes, 0));
                        StreamerElement::new_stl(&name, &class, 24, (1, 61))
                    }
                    5 => StreamerElement::new_scalar(&name, Scalar::I32),
                    6 => StreamerElement::new_fixed_array(
                        &name,
                        Scalar::F64,
                        c.one_of(&[1, 3, 1000, i32::MAX]),
                    ),
                    7 => StreamerElement::new_var_array(&name, Scalar::I8, "f0", class, 1),
                    _ => StreamerElement::new_tstring(&name),
                }
            })
            .collect();
        StreamerInfo::new_class(9, class, 1, elements, |_, _| None)
    });
    let set = StreamerSet::new(infos.collect());
    (classes, set)
}

/// Bytes an object may be made of: small counts, headers, zeros, and what
/// the input says.
#[cfg(feature = "_fuzz")]
fn fuzz_bytes(c: &mut crate::__fuzz::Choices<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    while !c.is_done() && out.len() < 1 << 16 {
        match c.below(8) {
            0 => out.extend_from_slice(&[0; 4]),
            1 => out.resize(out.len() + c.one_of(&[1, 16, 1000, 30_000]), 0),
            2 => out.extend_from_slice(&u32::from(c.byte()).to_be_bytes()),
            3 => {
                let n = c.one_of(&[0xFFFF_u32, 0x0010_0000, 0x3FFF_FFFF, 0x7FFF_FFFF]);
                out.extend_from_slice(&n.to_be_bytes());
            }
            // A header: a byte count and version 1.
            4 | 5 => out.extend_from_slice(&[0x40, 0, 0, c.byte(), 0, 1]),
            6 => {
                let n = c.one_of(&[10, 1000]);
                out.extend([0x40, 0, 0, 2, 0, 1].repeat(n));
            }
            _ => out.push(c.byte()),
        }
    }
    out
}

/// A list of objects, some of them references to those before: their
/// positions, and how deep it is.
#[cfg(feature = "_fuzz")]
fn fuzz_list(
    c: &mut crate::__fuzz::Choices<'_>,
    out: &mut Vec<u8>,
    seen: &mut Vec<u32>,
    classes: &[String],
    depth: usize,
) {
    fn framed(out: &mut Vec<u8>, f: impl FnOnce(&mut Vec<u8>)) {
        let at = out.len();
        out.extend_from_slice(&[0; 4]);
        f(out);
        let n = u32::try_from(out.len() - at - 4).unwrap_or(0) | 0x4000_0000;
        out[at..at + 4].copy_from_slice(&n.to_be_bytes());
    }
    framed(out, |out| {
        out.extend_from_slice(&5_u16.to_be_bytes());
        out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0]); // TObject
        out.push(0); // the name
        let count = out.len();
        out.extend_from_slice(&[0; 4]);
        let mut n = 0_u32;
        let most = c.one_of(&[1, 2, 3, 60]);
        while n < most && !(c.is_done() && n > 1) && out.len() < 1 << 17 {
            n += 1;
            match c.below(4) {
                0 if !seen.is_empty() => {
                    let at = seen[c.below(seen.len())];
                    out.extend_from_slice(&at.to_be_bytes());
                }
                1 | 2 if depth < 100 && !c.is_done() => {
                    let at = u32::try_from(out.len() + 2).unwrap_or(0);
                    framed(out, |out| {
                        out.extend_from_slice(&u32::MAX.to_be_bytes());
                        out.extend_from_slice(b"TList\0");
                        fuzz_list(c, out, seen, classes, depth + 1);
                    });
                    seen.push(at);
                }
                3 => {
                    let at = u32::try_from(out.len() + 2).unwrap_or(0);
                    framed(out, |out| {
                        out.extend_from_slice(&u32::MAX.to_be_bytes());
                        out.extend_from_slice(classes[c.below(classes.len())].as_bytes());
                        out.extend_from_slice(&[0; 64]);
                    });
                    seen.push(at);
                }
                _ => out.extend_from_slice(&seen.last().copied().unwrap_or(0).to_be_bytes()),
            }
            out.push(0); // its option
        }
        out[count..count + 4].copy_from_slice(&n.to_be_bytes());
    });
}

/// Lists one after another, each referring `fan` times to the one before:
/// in the bytes of a list of them.
#[cfg(feature = "_fuzz")]
fn fuzz_chain(c: &mut crate::__fuzz::Choices<'_>) -> Vec<u8> {
    let frame = |body: &[u8]| {
        let n = u32::try_from(body.len()).unwrap_or(0) | 0x4000_0000;
        [&n.to_be_bytes(), body].concat()
    };
    let list = |items: &[u8], n: usize| {
        let n = u32::try_from(n).unwrap_or(0).to_be_bytes();
        let head = [0, 5, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        frame(&[&head, &n[..], items].concat())
    };
    let levels = 1 + c.below(48);
    let mut items = Vec::new();
    let mut before = 0_u32;
    for _ in 0..levels {
        let fan = c.one_of(&[1, 2, 3, 50]);
        // After the outer list's header (21 bytes), from the key's start.
        let at = u32::try_from(21 + items.len() + 2).unwrap_or(0);
        let inner: Vec<u8> = (0..fan)
            .flat_map(|_| [&before.to_be_bytes()[..], &[0]].concat())
            .collect();
        let object = [&[0xFF; 4], &b"TList\0"[..], &list(&inner, fan)].concat();
        items.extend(frame(&object));
        items.push(0);
        before = at;
    }
    list(&items, levels)
}

/// Generated classes and objects, for the fuzz targets: whatever they are,
/// they decode to no more than the budget. Objects nested deep go on on
/// threads of their own, or stop with an error, as the data chooses. What
/// the read of the objects ended in, for tests.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_nested(data: &[u8]) -> Result<()> {
    let mut c = crate::__fuzz::Choices(data);
    // Threads or not, by the last byte, which the choices also read: drawn
    // as a choice, it would shift every input found before it (as
    // `tests/data/fuzz/nested-a-thread-per-value.bin`, which ends with a
    // byte below 0x80, and reads on threads as when it was found).
    // On threads, as many as an untrusted file's object may start.
    let deep = Deep::read(data.last().is_none_or(|b| b & 0x80 == 0))
        .at_most(crate::ReadLimits::untrusted().max_deep_threads);
    let (classes, set) = fuzz_classes(&mut c);
    let decoder = || {
        Decoder::new(&set, builtin(), OnMismatch::Reposition)
            .deep(deep)
            .within(FUZZ_BUDGET)
    };
    let (bytes, value) = match c.below(5) {
        0 => {
            let bytes = fuzz_bytes(&mut c);
            let mut r = crate::core::buffer::RBuffer::new(&bytes, 0);
            let v = decoder().object(&mut r, &classes[0]);
            (bytes.len(), v.map(|o| Value::Object(Box::new(o))))
        }
        1 => {
            // One by one, or member by member.
            let mut t = fuzz_type(&mut c, &classes, 0);
            let mut bytes = fuzz_bytes(&mut c);
            let header = c.one_of(&[false, true]);
            if header {
                // Items of a class named by its checksum: version 0, then
                // the checksum of their class, or one of no class.
                if c.below(2) == 0 {
                    let class = &classes[c.below(classes.len())];
                    t = format!("vector<{class}>");
                    let sum = set.latest(class).map_or(0, |i| i.checksum());
                    let sum = c.one_of(&[sum, sum ^ 1]);
                    bytes.splice(..0, [&[0, 0][..], &sum.to_be_bytes()].concat());
                }
                bytes.splice(..0, [0x40, 10]);
                let n = u32::try_from(bytes.len()).unwrap_or(0) | 0x4000_0000;
                bytes.splice(..0, n.to_be_bytes());
            }
            let mut r = crate::core::buffer::RBuffer::new(&bytes, 0);
            let v = decoder().value_of_type(&mut r, &t, header);
            (bytes.len(), v)
        }
        2 => {
            // Many objects, or values, of one type.
            let t = format!("vector<{}>", fuzz_type(&mut c, &classes, 5));
            let count = c.one_of(&[10_u32, 1000, 60_000]);
            let item: &[u8] = c.one_of(&[&[0x40, 0, 0, 2, 0, 1][..], &[0], &[0; 4], &[0, 1]]);
            let mut bytes = count.to_be_bytes().to_vec();
            bytes.extend(item.repeat(usize::try_from(count).unwrap_or(0)));
            let mut r = crate::core::buffer::RBuffer::new(&bytes, 0);
            let v = decoder().value_of_type(&mut r, &t, false);
            (bytes.len(), v)
        }
        3 => {
            let bytes = fuzz_chain(&mut c);
            let mut r = crate::core::buffer::RBuffer::new(&bytes, 0);
            let v = decoder().object(&mut r, "TList");
            (bytes.len(), v.map(|o| Value::Object(Box::new(o))))
        }
        _ => {
            let mut bytes = Vec::new();
            fuzz_list(&mut c, &mut bytes, &mut Vec::new(), &classes, 0);
            let mut r = crate::core::buffer::RBuffer::new(&bytes, 0);
            let v = decoder().object(&mut r, "TList");
            (bytes.len(), v.map(|o| Value::Object(Box::new(o))))
        }
    };
    let read = value.map(|v| {
        // Arrays and strings hold the bytes they were read from, up to
        // eight bytes a value.
        let most = usize::try_from(FUZZ_BUDGET).unwrap_or(0) + 16 * bytes + (1 << 16);
        let takes = weight(&v).bytes;
        assert!(takes <= most, "{bytes} bytes decoded to {takes}");
    });
    crate::tree::fuzz_build(&set, &classes[0], FUZZ_BUDGET);
    read
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With `RHIZOID_BLESS=1`, rebuilds `builtin.bin` from the files ROOT
    /// writes (`tests/cross/root_make.C`, `root_tree.C`, `root_classes.C`,
    /// `root_function_kinds.C`): their descriptions,
    /// merged and encoded at [`BUILTIN_ORIGIN`].
    #[test]
    fn regenerate_builtin() {
        if std::env::var_os("RHIZOID_BLESS").is_none() {
            return;
        }
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let mut all: Vec<StreamerInfo> = Vec::new();
        // From the split tree, only the branch classes (not its user classes).
        let only = |name: &str, class: &str| {
            name != "root_user_tree.root" || matches!(class, "TBranchElement" | "TLeafElement")
        };
        for name in [
            "root_hists.root",
            "root_tree.root",
            "root_ntuple.root",
            "root_user_tree.root",
            "root_classes.root",
            "root_function_kinds.root",
        ] {
            let file = crate::File::open(data.join(name), crate::ReadOptions::new())
                .expect("ROOT-written file");
            for info in file.streamer_infos().expect("descriptions") {
                if !only(name, info.class_name()) {
                    continue;
                }
                let seen = all.iter().any(|i| {
                    i.class_name() == info.class_name() && i.class_version() == info.class_version()
                });
                if !seen {
                    all.push(info);
                }
            }
        }
        let refs: Vec<&StreamerInfo> = all.iter().collect();
        let bytes = encode_list(&refs, BUILTIN_ORIGIN).expect("encode");
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/streamer/builtin.bin");
        std::fs::write(out, bytes).expect("write builtin.bin");
    }

    /// Objects encoded with the built-in descriptions decode back to the
    /// same model (strict: any byte-count mismatch fails).
    mod round_trip {
        use proptest::prelude::*;

        use super::*;
        use crate::core::buffer::{RBuffer, WBuffer};
        use crate::objects::{Axis, Hist1, Named, StringObject};
        use crate::streamer::info::Packing;
        use crate::streamer::refs::ObjectRef;

        fn trip(obj: &DynObject) -> DynObject {
            let mut w = WBuffer::with_origin(100);
            Encoder::new(builtin()).top(&mut w, obj).expect("encode");
            let bytes = w.into_inner();
            let set = StreamerSet::default();
            let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail);
            d.object(&mut RBuffer::new(&bytes, 100), obj.class())
                .expect("decode")
        }

        fn encode(obj: &DynObject) -> Result<Vec<u8>> {
            let mut w = WBuffer::with_origin(100);
            Encoder::new(builtin())
                .deep(Deep::write(true))
                .top(&mut w, obj)?;
            Ok(w.into_inner())
        }

        /// Lists in lists, `levels` deep, of ids from `first`, the
        /// innermost holding `innermost`.
        fn chain(levels: u32, first: u32, innermost: Vec<Value>) -> DynObject {
            let list = |items: Vec<Value>, id: u32| {
                DynObject::new("TList")
                    .with_id(id)
                    .with("fName", format!("l{id}"))
                    .with("fObjects", Value::List(items))
            };
            let mut inner = list(innermost, first + levels - 1);
            for id in (first..first + levels - 1).rev() {
                inner = list(vec![Value::from(inner)], id);
            }
            inner
        }

        fn up(id: u32) -> Value {
            Value::Ref(ObjectRef::new(id, "TList"))
        }

        /// Lists in lists, `levels` deep, the innermost holding a pointer
        /// to the outermost (the key's object) and one to its parent.
        fn nested_lists(levels: usize) -> DynObject {
            let n = u32::try_from(levels).expect("levels");
            chain(n, 0, vec![up(0), up(n - 2)])
        }

        /// Two lists of lists, `levels` deep, the innermost of the second
        /// holding a pointer to the first: copied, as deep again.
        fn twice_as_deep(levels: u32) -> DynObject {
            let first = chain(levels, 1, Vec::new());
            let second = chain(levels, 1000, vec![up(1)]);
            DynObject::new("TList").with("fObjects", Value::List(vec![first.into(), second.into()]))
        }

        fn read_key(bytes: &[u8]) -> Result<Value> {
            let set = StreamerSet::default();
            let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail).deep(Deep::read(true));
            d.key(&mut RBuffer::new(bytes, 100), "TList")
        }

        /// Geometries nest a hundred objects deep and more, past what a
        /// small thread's stack holds as it is: read, written, copied and
        /// dropped as deep as the limit on a thread of 256 KiB; compared
        /// and printed on a test thread. Pointers back to the objects
        /// around are read and written as references.
        #[test]
        fn objects_nest_as_deep_as_the_limit() {
            let levels = usize::try_from(decode::MAX_DEPTH).expect("small") - 1;
            let deep = nested_lists(levels);
            let (bytes, back, again) = on_small_stack(move || {
                let bytes = encode(&deep).expect("encode");
                let back = read_key(&bytes).expect("as deep as the limit");
                let Value::Object(back) = back else {
                    unreachable!("an object")
                };
                let again = encode(&back).expect("again");
                (bytes, back, again)
            });
            assert_eq!(again, bytes);
            assert!(format!("{back:?}").contains("l7"));
            let copy = back.clone();
            assert_eq!(copy, back);
            drop(back);
            let index = copy.index();
            assert_eq!(index.len(), levels);
            let last = index.get(u32::try_from(levels - 1).expect("small"));
            let refs = last
                .and_then(|l| l.get("fObjects"))
                .and_then(Value::as_list);
            let n = u32::try_from(levels).expect("small");
            assert_eq!(refs, Some(&[up(0), up(n - 2)][..]));
            let e = copy.expanded().expect_err("a cycle");
            assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
            // Copies as deep, made on the small thread too.
            let half = u32::try_from(levels / 2).expect("small") - 1;
            let shared = twice_as_deep(half);
            let copies = on_small_stack(move || shared.expanded().map(Cow::into_owned));
            let copies = copies.expect("as deep as the limit");
            let items = copies.get("fObjects").and_then(Value::as_list);
            assert_eq!(items.map(<[Value]>::len), Some(2));
            // Deeper than the limit: refused, written and copied.
            let e = encode(&nested_lists(levels + 2)).expect_err("too deep");
            assert_eq!(e.kind(), crate::ErrorKind::LimitExceeded, "{e}");
            let e = twice_as_deep(half + 2).expanded().expect_err("too deep");
            assert_eq!(e.kind(), crate::ErrorKind::LimitExceeded, "{e}");
        }

        fn refused(obj: &DynObject, member: &str) {
            let err = encode(obj).expect_err("refused");
            assert_eq!(err.kind(), crate::ErrorKind::InvalidInput, "{err}");
            assert!(err.to_string().contains(member), "{member}: {err}");
        }

        #[test]
        fn malformed_objects_are_refused_naming_the_member() {
            use crate::objects::Graph;
            // An array whose count member says otherwise.
            let mut g = Graph::new("g", "t", vec![1.0, 2.0, 3.0], vec![4.0, 5.0, 6.0])
                .expect("graph")
                .to_dyn();
            g.set("fNpoints", 5_i32);
            refused(&g, "fX");
            let mut g = g.clone();
            g.set("fNpoints", "three");
            refused(&g, "fNpoints");
            // A string member holding a number.
            let n = Named::new("n", "t").to_dyn().with("fName", 3_i32);
            refused(&n, "fName");
            // A map entry that is not a pair of a key and a value.
            let f = DynObject::new("TFormula").with("fParams", Value::List(vec![Value::I32(1)]));
            refused(&f, "fParams");
            // An array where a number is expected, and the other way round.
            let h = Hist1::<f64>::new("h", "t", Axis::uniform(2, 0.0, 1.0).expect("axis"))
                .to_dyn()
                .with("fEntries", Value::Array(Scalars::F64(vec![1.0])));
            refused(&h, "fEntries");
            // Every member valid: written.
            assert!(encode(&Named::new("n", "t").to_dyn()).is_ok());
        }

        /// One value written packed, then read back.
        fn packed(p: Packing, v: f64) -> f64 {
            let mut w = WBuffer::with_origin(0);
            encode::write_packed(&mut w, p, v);
            let bytes = w.into_inner();
            let mut r = RBuffer::new(&bytes, 0);
            let back = decode::read_packed(&mut r, p).expect("read");
            assert_eq!(r.remaining(), 0, "{p:?} read what it wrote");
            back
        }

        #[test]
        fn packing_edge_values() {
            let p = Packing::from_title("[0, 10, 8]", false);
            assert_eq!(packed(p, 0.0), 0.0);
            // Outside the range: clamped, as ROOT does.
            assert_eq!(packed(p, -5.0), 0.0);
            assert!((packed(p, 99.0) - 10.0).abs() < 0.05);
            let f16 = Packing::from_title("", true);
            assert_eq!(packed(f16, 0.0), 0.0);
            assert_eq!(packed(f16, 1.0), 1.0);
            assert_eq!(packed(f16, -2.0), -2.0);
            assert_eq!(packed(Packing::None, 0.1), f64::from(0.1_f32));
            // Few or no mantissa bits: rough, but never a panic.
            for bits in 0..2 {
                let p = Packing::from_title(&format!("[0, 0, {bits}]"), false);
                assert!(packed(p, 3.0).is_finite());
            }
        }

        proptest! {
            #[test]
            fn range_packing_keeps_values_within_a_step(
                min in -1e6_f64..1e6,
                width in 1e-3_f64..1e6,
                bits in 2_u32..=32,
                at in -0.5_f64..1.5,
            ) {
                let max = min + width;
                let p = Packing::from_title(&format!("[{min:e}, {max:e}, {bits}]"), false);
                let Packing::Range { factor, .. } = p else {
                    return Err(TestCaseError::fail(format!("{p:?}")));
                };
                let v = min + at * width;
                let back = packed(p, v);
                let want = v.clamp(min, max);
                // Half a step of rounding, one of saturation, and f64 noise.
                let step = 1.0 / factor;
                prop_assert!(
                    (back - want).abs() <= step + 1e-9 * (min.abs() + max.abs()),
                    "{v} came back {back} ({p:?})"
                );
            }

            #[test]
            fn bit_packing_keeps_the_sign_and_nbits_of_mantissa(
                magnitude in 1e-30_f32..1e30,
                negative in any::<bool>(),
                bits in 2_u32..15,
            ) {
                let p = Packing::from_title(&format!("[0, 0, {bits}]"), false);
                prop_assert_eq!(p, Packing::Bits(bits));
                let v = f64::from(if negative { -magnitude } else { magnitude });
                let back = packed(p, v);
                prop_assert_eq!(back.is_sign_negative(), negative);
                let relative = ((back - v) / v).abs();
                prop_assert!(
                    relative <= 2_f64.powi(-i32::try_from(bits).expect("small")),
                    "{v} came back {back} with {bits} bits"
                );
            }

            #[test]
            fn named_objects_and_strings(name in ".{0,300}", title in ".{0,300}") {
                let n = Named::new(name.clone(), title.clone());
                prop_assert_eq!(Named::from_dyn(&trip(&n.to_dyn())).expect("model"), n);
                let s = StringObject::new(title.clone());
                let back = StringObject::from_dyn(&trip(&s.to_dyn())).expect("model");
                prop_assert_eq!(back.as_str(), title.as_str());
            }

            #[test]
            fn histograms_keep_every_cell(
                bins in 1_u32..40,
                min in -1e6_f64..1e6,
                width in 1e-3_f64..1e6,
                cells in prop::collection::vec(any::<f64>(), 42),
                entries in any::<f64>(),
            ) {
                let axis = Axis::uniform(bins, min, min + width).expect("axis");
                let n = usize::try_from(bins).expect("small") + 2;
                let mut h = Hist1::<f64>::new("h", "t", axis)
                    .with_values_flow(cells[..n].to_vec())
                    .expect("cells");
                h.stats_mut().entries = entries;
                let back = Hist1::<f64>::from_dyn(&trip(&h.to_dyn())).expect("model");
                let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
                prop_assert_eq!(bits(back.values_flow()), bits(h.values_flow()));
                prop_assert_eq!(bits(&back.edges()), bits(&h.edges()));
                prop_assert_eq!(back.stats().entries.to_bits(), entries.to_bits());
            }
        }
    }

    #[test]
    fn builtin_descriptions_round_trip() {
        let (infos, diags) = decode_list(BUILTIN, BUILTIN_ORIGIN).expect("decode");
        assert_eq!(diags, []);
        let names: Vec<&str> = infos.iter().map(StreamerInfo::class_name).collect();
        for class in [
            "TH1C",
            "TH1S",
            "TH1I",
            "TH1L",
            "TH1F",
            "TH1D",
            "TH2C",
            "TH2D",
            "TH3C",
            "TH3D",
            "TH1",
            "TH2",
            "TH3",
            "TProfile",
            "TProfile2D",
            "TProfile3D",
            "TGraph",
            "TGraphErrors",
            "TGraphAsymmErrors",
            "TF1",
            "TFormula",
            "TNamed",
            "TAxis",
            "TObjString",
        ] {
            assert!(names.contains(&class), "{class} missing from {names:?}");
        }
        // Compare decoded descriptions, and check our encoding is a fixed
        // point.
        let refs: Vec<&StreamerInfo> = infos.iter().collect();
        let ours = encode_list(&refs, 70).expect("encode");
        let (again, diags) = decode_list(&ours, 70).expect("decode ours");
        assert_eq!(diags, []);
        assert_eq!(again, infos);
        let refs: Vec<&StreamerInfo> = again.iter().collect();
        assert_eq!(encode_list(&refs, 70).expect("encode again"), ours);
        assert_eq!(builtin().len(), infos.len());
    }

    #[test]
    fn closure_follows_bases_and_members() {
        let set = builtin();
        let infos = closure(&[], &[set], &["TH1D".to_owned()]);
        let names: Vec<&str> = infos.iter().map(|i| i.class_name()).collect();
        assert_eq!(names.first(), Some(&"TH1D"));
        for class in [
            "TH1",
            "TNamed",
            "TObject",
            "TAttLine",
            "TAxis",
            "TAttAxis",
            "THashList",
        ] {
            assert!(names.contains(&class), "{class} missing from {names:?}");
        }
    }
}
