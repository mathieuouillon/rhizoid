//! The class dictionary: [`StreamerInfo`] and its elements, with the
//! hand-written bootstrap codec for the `StreamerInfo` list.

use core::fmt;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::core::buffer::{RBuffer, WBuffer};
use crate::core::error::{Context, Diagnostic, Error, Result, ResultExt};

use super::decode::{Commas, MAX_DEPTH, read_link_option, split_template};
use super::frame::{
    self, ClassMap, ClassTags, OnMismatch, TOBJECT_DEFAULT_BITS, Tag, begin_object, read_header,
    read_tag, read_tobject, write_tagged, write_tobject,
};

/// A basic value type, as stored in a member or an array.
#[derive(Copy, Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Scalar {
    /// `Bool_t` (1 byte).
    Bool,
    /// `Char_t`.
    I8,
    /// `UChar_t`.
    U8,
    /// `Short_t`.
    I16,
    /// `UShort_t`.
    U16,
    /// `Int_t` and counters.
    I32,
    /// `UInt_t` and `TObject` bits.
    U32,
    /// `Long_t` and `Long64_t` (always 8 bytes on disk).
    I64,
    /// `ULong_t` and `ULong64_t`.
    U64,
    /// `Float_t`.
    F32,
    /// `Double_t`.
    F64,
    /// `Float16_t`, with its packing.
    Float16(Packing),
    /// `Double32_t`, with its packing.
    Double32(Packing),
}

impl Scalar {
    fn from_code(code: i32, title: &str) -> Option<Self> {
        Some(match code {
            1 => Self::I8,
            2 => Self::I16,
            3 | 6 => Self::I32,
            4 | 16 => Self::I64,
            5 => Self::F32,
            8 => Self::F64,
            9 => Self::Double32(Packing::from_title(title, false)),
            11 => Self::U8,
            12 => Self::U16,
            13 | 15 => Self::U32,
            14 | 17 => Self::U64,
            18 => Self::Bool,
            19 => Self::Float16(Packing::from_title(title, true)),
            _ => return None,
        })
    }

    /// Maps a C++ type name to a scalar (for STL value types).
    pub(crate) fn from_type_name(name: &str) -> Option<Self> {
        Some(match name {
            "bool" | "Bool_t" => Self::Bool,
            "char" | "Char_t" | "signed char" | "int8_t" => Self::I8,
            "unsigned char" | "UChar_t" | "uint8_t" => Self::U8,
            "short" | "Short_t" | "int16_t" => Self::I16,
            "unsigned short" | "UShort_t" | "uint16_t" => Self::U16,
            "int" | "Int_t" | "int32_t" => Self::I32,
            "unsigned int" | "unsigned" | "UInt_t" | "uint32_t" => Self::U32,
            "long" | "Long_t" | "long long" | "Long64_t" | "int64_t" => Self::I64,
            "unsigned long" | "ULong_t" | "unsigned long long" | "ULong64_t" | "uint64_t" => {
                Self::U64
            }
            "float" | "Float_t" => Self::F32,
            "double" | "Double_t" => Self::F64,
            "Double32_t" => Self::Double32(Packing::None),
            "Float16_t" => Self::Float16(Packing::Bits(12)),
            _ => return None,
        })
    }

    /// Bytes on disk.
    pub(crate) fn size(self) -> usize {
        match self {
            Self::Bool | Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
            Self::Float16(p) | Self::Double32(p) => match p {
                Packing::None | Packing::Range { .. } => 4,
                Packing::Bits(_) => 3,
            },
        }
    }
}

/// How a `Float16_t` or `Double32_t` is stored.
#[derive(Copy, Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Packing {
    /// A plain `float` (`Double32_t` without range or bits).
    None,
    /// `u32(0.5 + factor·(x − min))`, clamped to `[min, max]`.
    Range {
        /// Lower bound.
        min: f64,
        /// Upper bound.
        max: f64,
        /// `2^bits / (max − min)`.
        factor: f64,
    },
    /// A 1-byte exponent and a mantissa truncated to this many bits.
    Bits(u32),
}

impl Packing {
    /// Ports `TStreamerElement::GetRange`: `[min, max]` or `[min, max, bits]`
    /// in the member's comment.
    pub(crate) fn from_title(title: &str, float16: bool) -> Self {
        let default = if float16 { Self::Bits(12) } else { Self::None };
        let Some((min, max, bits)) = parse_range(title) else {
            return default;
        };
        let bigint = if bits < 32 {
            f64::from(1_u32 << bits)
        } else {
            f64::from(u32::MAX)
        };
        if min < max {
            Self::Range {
                min,
                max,
                factor: bigint / (max - min),
            }
        } else if bits < 15 {
            Self::Bits(bits)
        } else {
            default
        }
    }
}

fn parse_range(title: &str) -> Option<(f64, f64, u32)> {
    fn bracket(s: &str) -> Option<&str> {
        let left = s.find('[')?;
        let rest = s.get(left + 1..)?;
        let right = rest.find(']')?;
        rest.get(..right)
    }
    let mut inner = bracket(title)?;
    if !inner.contains(',') {
        // The first bracket was an array dimension; the range is the next one.
        let after = title.split_once(']')?.1;
        inner = bracket(after)?;
        if !inner.contains(',') {
            return None;
        }
    }
    let mut parts = inner.split(',');
    let min = parse_bound(parts.next()?)?;
    let max = parse_bound(parts.next()?)?;
    let bits = match parts.next() {
        Some(b) => b
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|b| (2..=32).contains(b))
            .unwrap_or(32),
        None => 32,
    };
    Some((min, max, bits))
}

/// A bound: a number, or a multiple or fraction of `pi` as ROOT allows.
fn parse_bound(s: &str) -> Option<f64> {
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    let Some(at) = s.find("pi") else {
        return s.parse().ok();
    };
    let (before, after) = (s.get(..at)?, s.get(at + 2..)?);
    let sign = if before.starts_with('-') { -1.0 } else { 1.0 };
    let factor = match before.trim_start_matches('-').trim_end_matches('*') {
        "" => 1.0,
        f => f.parse::<f64>().ok()?,
    };
    let divisor = match after.strip_prefix('/') {
        Some(d) => d.parse::<f64>().ok()?,
        None if after.is_empty() => 1.0,
        None => return None,
    };
    Some(sign * factor * core::f64::consts::PI / divisor)
}

/// What a member is, and so how it is streamed.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ElementKind {
    /// A base class, streamed by its own streamer, with its version.
    Base {
        /// The base class's version.
        version: i32,
    },
    /// A basic value.
    Scalar(Scalar),
    /// A fixed-size array (`Int_t fX[3]`), flattened.
    FixedArray {
        /// The element type.
        scalar: Scalar,
        /// The total number of values.
        len: u32,
    },
    /// An array sized by an earlier member (`//[fN]`), preceded by a
    /// 1-byte presence flag.
    VarArray {
        /// The element type.
        scalar: Scalar,
        /// The member holding the length.
        count: String,
    },
    /// An embedded object with its own header (`kObject`, `kTObject`,
    /// `kTNamed`), or a `//->` pointer (`kObjectp`), which is streamed the
    /// same way.
    Object,
    /// An embedded object of a non-`TObject` class (`kAny`, and `kAnyp`
    /// for `//->` pointers).
    ObjectAny,
    /// A pointer that may be null (`kObjectP`, `kAnyP`), written with a
    /// class tag.
    ObjectPointer,
    /// As many objects as an earlier member says (`T* fX; //[fN]`, or
    /// `T** fX`), one after another behind a header (`kStreamLoop`).
    Loop {
        /// The member holding the number of objects.
        count: String,
    },
    /// A `TString`.
    TString,
    /// A `std::string`.
    StdString,
    /// A `char*`: `i32` length and bytes.
    CharStar,
    /// An STL collection.
    Stl {
        /// The container (`vector`, `map`, …).
        container: String,
        /// The value type as written in the file.
        value_type: String,
    },
    /// A fixed-size array of objects, strings or collections
    /// (`TNamed fX[2]`, `std::string fX[2]`, `std::array<std::vector<int>,
    /// 2>`): its items one after another, behind one header if `framed`.
    Array {
        /// The number of items.
        len: u32,
        /// What each item is.
        item: Box<ElementKind>,
        /// Whether one header (byte count and version) is around them all:
        /// for `TString`, `TObject` and `TNamed` items, and for strings and
        /// collections streamed by the collection machinery.
        framed: bool,
    },
    /// A kind this version cannot stream (the type code is kept).
    Unsupported(i32),
}

/// The ROOT class of an element description (`TStreamerBase`, …).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ElementClass {
    Base,
    BasicType,
    BasicPointer,
    Loop,
    Object,
    ObjectPointer,
    ObjectAny,
    ObjectAnyPointer,
    String,
    Stl,
    StlString,
    Artificial,
}

impl ElementClass {
    const ALL: [Self; 12] = [
        Self::Base,
        Self::BasicType,
        Self::BasicPointer,
        Self::Loop,
        Self::Object,
        Self::ObjectPointer,
        Self::ObjectAny,
        Self::ObjectAnyPointer,
        Self::String,
        Self::Stl,
        Self::StlString,
        Self::Artificial,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Base => "TStreamerBase",
            Self::BasicType => "TStreamerBasicType",
            Self::BasicPointer => "TStreamerBasicPointer",
            Self::Loop => "TStreamerLoop",
            Self::Object => "TStreamerObject",
            Self::ObjectPointer => "TStreamerObjectPointer",
            Self::ObjectAny => "TStreamerObjectAny",
            Self::ObjectAnyPointer => "TStreamerObjectAnyPointer",
            Self::String => "TStreamerString",
            Self::Stl => "TStreamerSTL",
            Self::StlString => "TStreamerSTLstring",
            Self::Artificial => "TStreamerArtificial",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// The `TObject` and `TNamed` part of a dictionary entry, kept so that a
/// description re-encodes byte for byte.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Named {
    version: i16,
    unique_id: u32,
    bits: u32,
    name: String,
    title: String,
}

impl Named {
    fn decode(r: &mut RBuffer<'_>) -> Result<Self> {
        let h = read_header(r)?;
        let (unique_id, bits, _) = read_tobject(r)?;
        let name = r.read_string()?;
        let title = r.read_string()?;
        frame::finish(r, h.end, "TNamed", OnMismatch::Fail, &mut Vec::new())?;
        Ok(Self {
            version: h.version,
            unique_id,
            bits,
            name,
            title,
        })
    }

    fn encode(&self, w: &mut WBuffer) -> Result<()> {
        let s = begin_object(w, self.version);
        write_tobject(w, self.unique_id, self.bits, None);
        w.write_string(&self.name)?;
        w.write_string(&self.title)?;
        w.patch_byte_count(s)
    }
}

/// One member of a class description (`TStreamerElement`).
#[derive(Clone, Debug, PartialEq)]
pub struct StreamerElement {
    class: ElementClass,
    version: i16,
    element_version: i16,
    stl_version: i16,
    named: Named,
    type_code: i32,
    size: i32,
    array_length: i32,
    array_dim: i32,
    max_index: [i32; 5],
    type_name: String,
    base_version: i32,
    count_version: i32,
    count_name: String,
    count_class: String,
    stl_type: i32,
    ctype: i32,
    kind: ElementKind,
}

/// `t` with ROOT's own names of C++ types (`Int_t`) as the types they stand
/// for, the same on every platform (not `Longptr_t`). `Long64_t` and
/// `ULong64_t` are hashed under these names, and `Double32_t` and
/// `Float16_t` are types of their own to ROOT. `const Option_t`, twice
/// const, is `const char`.
fn resolve_typedefs(t: &str) -> String {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(t.len());
    // Each name with the character after it, or that alone.
    for piece in t.split_inclusive(|c| !word(c)) {
        let name = piece.trim_end_matches(|c| !word(c));
        // Another scope's is another type.
        let scoped = out.ends_with("::");
        let is_const = out
            .strip_suffix("const ")
            .is_some_and(|before| !before.ends_with(word));
        out.push_str(match name {
            _ if scoped => name,
            "Bool_t" => "bool",
            "Char_t" | "Text_t" => "char",
            "UChar_t" | "Byte_t" => "unsigned char",
            "Short_t" | "Version_t" | "Font_t" | "Style_t" | "Marker_t" | "Width_t" | "Color_t"
            | "SCoord_t" => "short",
            "UShort_t" => "unsigned short",
            "Int_t" | "Seek_t" | "Ssiz_t" => "int",
            "UInt_t" => "unsigned int",
            "Long_t" => "long",
            "ULong_t" => "unsigned long",
            "Float_t" | "Real_t" | "Angle_t" | "Size_t" => "float",
            "Double_t" | "Axis_t" | "Stat_t" | "Coord_t" => "double",
            "LongDouble_t" => "long double",
            "Option_t" if is_const => "char",
            "Option_t" => "const char",
            name => name,
        });
        out.push_str(piece.strip_prefix(name).unwrap_or_default());
    }
    out
}

impl StreamerElement {
    /// The member's name (for a base class, the base class's name).
    pub fn name(&self) -> &str {
        &self.named.name
    }

    /// The member's comment, which carries ranges and counts.
    pub fn title(&self) -> &str {
        &self.named.title
    }

    /// The C++ type name.
    pub fn type_name(&self) -> &str {
        &self.type_name
    }

    /// The type with what its name leaves out: the length of an array, or
    /// the member that counts it.
    pub(crate) fn full_type(&self) -> String {
        match &self.kind {
            ElementKind::VarArray { count, .. } | ElementKind::Loop { count } => {
                format!("{}[{count}]", self.type_name)
            }
            _ if self.array_length > 1 => format!("{}[{}]", self.type_name, self.array_length),
            _ => self.type_name.clone(),
        }
    }

    /// ROOT's type code (`TStreamerElement::fType`), with `Bool_t` members
    /// stored as `kUChar` reported as `kBool`, as ROOT does.
    pub fn type_code(&self) -> i32 {
        if self.type_code == 11 && matches!(self.type_name.as_str(), "Bool_t" | "bool") {
            18
        } else {
            self.type_code
        }
    }

    /// How the member is streamed.
    pub fn kind(&self) -> &ElementKind {
        &self.kind
    }

    /// Whether this is a base class (`TStreamerElement::IsBase`): a
    /// `TStreamerBase`, or an STL element named as its type (a class
    /// deriving from a collection).
    pub(crate) fn is_base(&self) -> bool {
        match self.class {
            ElementClass::Base => true,
            ElementClass::Stl => {
                let short = self.type_name.trim().trim_start_matches("std::");
                self.named.name == self.type_name || self.named.name == short
            }
            _ => false,
        }
    }

    /// Whether ROOT's dictionary has this member as an enum, or an array of
    /// enums: the type code of an `int` (3), or of an array of them (23),
    /// under a type name that is not of an integer.
    fn is_enum(&self) -> bool {
        let t = self.type_name.trim();
        matches!(self.type_code, 3 | 23)
            && !matches!(
                t.strip_prefix("const ").unwrap_or(t),
                "int" | "Int_t" | "Ssiz_t" | "Seek_t" | "signed int" | "unsigned int"
            )
    }

    /// The type name ROOT hashes: its own names of C++ types (`Int_t`) as
    /// the types they stand for, `long long` as `Long64_t`, collections
    /// without `std::` and default arguments.
    fn checksum_type_name(&self) -> String {
        let t = self.type_name.trim();
        let is_stl = matches!(self.class, ElementClass::Stl | ElementClass::StlString)
            || [
                "vector<",
                "list<",
                "deque<",
                "set<",
                "map<",
                "multiset<",
                "multimap<",
            ]
            .iter()
            .any(|p| t.trim_start_matches("std::").starts_with(p));
        let t = resolve_typedefs(t)
            .replace("unsigned long long", "ULong64_t")
            .replace("long long", "Long64_t");
        if is_stl { t.replace("std::", "") } else { t }
    }

    /// The class named by an object, pointer or base member, without `*`.
    pub(crate) fn class_name(&self) -> &str {
        self.type_name.trim_end_matches('*').trim()
    }

    fn classify(&mut self) {
        let kind = self.kind_of();
        self.kind = self.arrayed(kind);
    }

    /// The kind of an array of `kind` (`fArrayLength` items, or a code past
    /// `kOffsetL` of objects), if it is one of items that are not numbers.
    fn arrayed(&self, kind: ElementKind) -> ElementKind {
        let offset = (81..=88).contains(&self.type_code);
        let Ok(len) = u32::try_from(self.array_length) else {
            return kind;
        };
        if len <= 1 && !offset {
            return kind;
        }
        // A collection, of a class of no `TObject` (kAny), is its type's.
        let t = self.type_name.trim().trim_start_matches("std::");
        let kind = match (kind, t.find('<'), t.rfind('>')) {
            (ElementKind::ObjectAny, Some(l), Some(r)) if l < r => ElementKind::Stl {
                container: t.get(..l).unwrap_or_default().trim().to_owned(),
                value_type: t.get(l + 1..r).unwrap_or_default().trim().to_owned(),
            },
            (kind, ..) => kind,
        };
        match kind {
            ElementKind::Object
            | ElementKind::ObjectAny
            | ElementKind::ObjectPointer
            | ElementKind::TString
            | ElementKind::StdString
            | ElementKind::Stl { .. } => ElementKind::Array {
                len,
                item: Box::new(kind),
                framed: matches!(self.type_code, 85..=87 | 300 | 500),
            },
            other => other,
        }
    }

    /// The type of the items of a collection: as named, but a name of no
    /// type rhizoid knows, that the description says is stored as a number
    /// (an enum, `fCtype`), is that number's type.
    fn item_type(&self, named: &str) -> String {
        let known = Scalar::from_type_name(named).is_some()
            || named.contains(['<', '*', ','])
            || matches!(named, "string" | "std::string" | "TString");
        let number = match self.ctype {
            _ if known => None,
            1 => Some("char"),
            2 => Some("short"),
            3 => Some("int"),
            4 | 16 => Some("Long64_t"),
            11 => Some("unsigned char"),
            12 => Some("unsigned short"),
            13 => Some("unsigned int"),
            14 | 17 => Some("ULong64_t"),
            _ => None,
        };
        number.unwrap_or(named).to_owned()
    }

    /// The enum this member names, if it is one: an `int` whose type is
    /// named as a class (`reco::Muon::MuonTrackType bestTrackType_`), or
    /// the items of a collection that are (`fCtype`).
    fn enum_name(&self) -> Option<&str> {
        // ROOT streams enums as `kInt` (and arrays of them as
        // `kOffsetL + kInt`).
        const INT: i32 = 3;
        const INTS: i32 = 23;
        let class_like = |t: &str| {
            !t.is_empty()
                && Scalar::from_type_name(t).is_none()
                && !t.contains(['<', '>', '*', ',', '['])
                && !matches!(t, "string" | "std::string" | "TString")
        };
        // As `CppType` names it: without `std::`.
        let t = self.type_name.trim().trim_start_matches("std::");
        match &self.kind {
            ElementKind::Scalar(_) | ElementKind::FixedArray { .. }
                if matches!(self.type_code, INT | INTS) && class_like(t) =>
            {
                Some(t)
            }
            ElementKind::Stl { .. } if self.ctype == INT => {
                let (_, item) = split_template(t)?;
                let item = item.trim_start_matches("std::");
                class_like(item).then_some(item)
            }
            _ => None,
        }
    }

    /// The type of a collection, as it is read: its items' as
    /// [`item_type`](Self::item_type) says.
    pub(crate) fn read_type(&self) -> String {
        match &self.kind {
            ElementKind::Stl {
                container,
                value_type,
            } => match split_template(self.type_name.trim().trim_start_matches("std::")) {
                // As the file names it, where its items are as named.
                Some((_, named)) if named == value_type => self.type_name.clone(),
                _ => format!("{container}<{value_type}>"),
            },
            _ => self.type_name.clone(),
        }
    }

    fn kind_of(&self) -> ElementKind {
        match self.class {
            ElementClass::Base => ElementKind::Base {
                version: self.base_version,
            },
            ElementClass::StlString => ElementKind::StdString,
            ElementClass::Stl => {
                let t = self.type_name.trim().trim_start_matches("std::");
                match (t.find('<'), t.rfind('>')) {
                    _ if t == "string" || self.type_code == 365 => ElementKind::StdString,
                    (Some(l), Some(r)) if l < r => ElementKind::Stl {
                        container: t.get(..l).unwrap_or_default().trim().to_owned(),
                        value_type: self.item_type(t.get(l + 1..r).unwrap_or_default().trim()),
                    },
                    _ => ElementKind::Unsupported(self.type_code),
                }
            }
            _ => {
                let title = self.named.title.as_str();
                match self.type_code() {
                    7 => ElementKind::CharStar,
                    // Some writers mark fixed arrays only by fArrayLength,
                    // keeping the basic code (ROOT adds kOffsetL = 20).
                    c @ 1..=19 => match (
                        Scalar::from_code(c, title),
                        u32::try_from(self.array_length),
                    ) {
                        (Some(scalar), Ok(len)) if len > 1 => {
                            ElementKind::FixedArray { scalar, len }
                        }
                        (Some(scalar), _) => ElementKind::Scalar(scalar),
                        (None, _) => ElementKind::Unsupported(c),
                    },
                    c @ 21..=39 => match (
                        Scalar::from_code(c - 20, title),
                        u32::try_from(self.array_length),
                    ) {
                        (Some(scalar), Ok(len)) => ElementKind::FixedArray { scalar, len },
                        _ => ElementKind::Unsupported(c),
                    },
                    c @ 41..=59 => match Scalar::from_code(c - 40, title) {
                        Some(scalar) if !self.count_name.is_empty() => ElementKind::VarArray {
                            scalar,
                            count: self.count_name.clone(),
                        },
                        _ => ElementKind::Unsupported(c),
                    },
                    // `//->` pointers (kObjectp, kAnyp) are never null and
                    // are streamed in place, without a class tag.
                    // And arrays of them (kOffsetL + the code): see `arrayed`.
                    61 | 63 | 66 | 67 | 81 | 83 | 86 | 87 => ElementKind::Object,
                    62 | 68 | 82 | 88 => ElementKind::ObjectAny,
                    64 | 69 => ElementKind::ObjectPointer,
                    65 | 85 => ElementKind::TString,
                    365 => ElementKind::StdString,
                    501 if self.array_length <= 1 && !self.count_name.is_empty() => {
                        ElementKind::Loop {
                            count: self.count_name.clone(),
                        }
                    }
                    c => ElementKind::Unsupported(c),
                }
            }
        }
    }

    fn decode(r: &mut RBuffer<'_>, class_name: &str) -> Result<Self> {
        let class = ElementClass::from_name(class_name).ok_or_else(|| {
            Error::unsupported(format!("unknown streamer element class {class_name}"))
        })?;
        let outer = read_header(r)?;
        let mut stl_version = 0;
        let has_element_header = !matches!(class, ElementClass::StlString);
        let inner_end = if has_element_header {
            None
        } else {
            // TStreamerSTLstring wraps a TStreamerSTL.
            let h = read_header(r)?;
            stl_version = h.version;
            h.end
        };
        let eh = read_header(r)?;
        let named = Named::decode(r)?;
        let type_code = r.read_i32()?;
        let size = r.read_i32()?;
        let array_length = r.read_i32()?;
        let array_dim = r.read_i32()?;
        let mut max_index = [0; 5];
        if eh.version == 1 {
            let n = r.read_len32("fMaxIndex length")?;
            for i in 0..n {
                let v = r.read_i32()?;
                if let Some(slot) = max_index.get_mut(usize::try_from(i).unwrap_or(usize::MAX)) {
                    *slot = v;
                }
            }
        } else {
            for slot in &mut max_index {
                *slot = r.read_i32()?;
            }
        }
        let type_name = r.read_string()?;
        frame::finish(
            r,
            eh.end,
            "TStreamerElement",
            OnMismatch::Fail,
            &mut Vec::new(),
        )?;
        let mut e = Self {
            class,
            version: outer.version,
            element_version: eh.version,
            stl_version,
            named,
            type_code,
            size,
            array_length,
            array_dim,
            max_index,
            type_name,
            base_version: 0,
            count_version: 0,
            count_name: String::new(),
            count_class: String::new(),
            stl_type: 0,
            ctype: 0,
            kind: ElementKind::Unsupported(type_code),
        };
        match class {
            ElementClass::Base if outer.version > 2 => e.base_version = r.read_i32()?,
            ElementClass::BasicPointer | ElementClass::Loop => {
                e.count_version = r.read_i32()?;
                e.count_name = r.read_string()?;
                e.count_class = r.read_string()?;
            }
            ElementClass::Stl | ElementClass::StlString => {
                e.stl_type = r.read_i32()?;
                e.ctype = r.read_i32()?;
            }
            _ => {}
        }
        frame::finish(
            r,
            inner_end,
            "TStreamerSTL",
            OnMismatch::Fail,
            &mut Vec::new(),
        )?;
        frame::finish(
            r,
            outer.end,
            class.name(),
            OnMismatch::Fail,
            &mut Vec::new(),
        )?;
        e.classify();
        Ok(e)
    }

    fn encode(&self, w: &mut WBuffer) -> Result<()> {
        let outer = begin_object(w, self.version);
        let inner =
            (self.class == ElementClass::StlString).then(|| begin_object(w, self.stl_version));
        let s = begin_object(w, self.element_version);
        self.named.encode(w)?;
        w.write_i32(self.type_code);
        w.write_i32(self.size);
        w.write_i32(self.array_length);
        w.write_i32(self.array_dim);
        if self.element_version == 1 {
            w.write_i32(5);
        }
        for v in self.max_index {
            w.write_i32(v);
        }
        w.write_string(&self.type_name)?;
        w.patch_byte_count(s)?;
        match self.class {
            ElementClass::Base if self.version > 2 => w.write_i32(self.base_version),
            ElementClass::BasicPointer | ElementClass::Loop => {
                w.write_i32(self.count_version);
                w.write_string(&self.count_name)?;
                w.write_string(&self.count_class)?;
            }
            ElementClass::Stl | ElementClass::StlString => {
                w.write_i32(self.stl_type);
                w.write_i32(self.ctype);
            }
            _ => {}
        }
        if let Some(i) = inner {
            w.patch_byte_count(i)?;
        }
        w.patch_byte_count(outer)
    }
}

/// Descriptions built for user classes, element by element, as ROOT 6.42
/// writes them (checked against ACLiC-compiled classes).
impl StreamerElement {
    fn blank(
        class: ElementClass,
        version: i16,
        name: &str,
        type_code: i32,
        size: i32,
        type_name: &str,
    ) -> Self {
        Self {
            class,
            version,
            element_version: 4,
            stl_version: 0,
            named: Named {
                version: 1,
                unique_id: 0,
                bits: 0,
                name: name.to_owned(),
                title: String::new(),
            },
            type_code,
            size,
            array_length: 0,
            array_dim: 0,
            max_index: [0; 5],
            type_name: type_name.to_owned(),
            base_version: 0,
            count_version: 0,
            count_name: String::new(),
            count_class: String::new(),
            stl_type: 0,
            ctype: 0,
            kind: ElementKind::Unsupported(type_code),
        }
    }

    fn done(mut self) -> Self {
        self.classify();
        self
    }

    /// ROOT's type code, size and type name of a scalar.
    pub(crate) fn scalar_info(s: Scalar) -> (i32, i32, &'static str) {
        match s {
            Scalar::Bool => (18, 1, "bool"),
            Scalar::I8 => (1, 1, "char"),
            Scalar::U8 => (11, 1, "unsigned char"),
            Scalar::I16 => (2, 2, "short"),
            Scalar::U16 => (12, 2, "unsigned short"),
            Scalar::I32 => (3, 4, "int"),
            Scalar::U32 => (13, 4, "unsigned int"),
            Scalar::I64 => (16, 8, "Long64_t"),
            Scalar::U64 => (17, 8, "ULong64_t"),
            Scalar::F32 | Scalar::Float16(_) => (5, 4, "float"),
            Scalar::F64 | Scalar::Double32(_) => (8, 8, "double"),
        }
    }

    /// The checksum of the layout of a base, as the description of the
    /// class it is a base of says it (`fBaseCheckSum`, which ROOT keeps in
    /// `fMaxIndex[1]`); `None` for a member, or a base of none.
    pub(crate) fn base_checksum(&self) -> Option<u32> {
        if self.class != ElementClass::Base {
            return None;
        }
        self.max_index
            .get(1)
            .map(|&sum| sum.cast_unsigned())
            .filter(|&sum| sum != 0)
    }

    /// A base class (`TStreamerBase`).
    pub(crate) fn new_base(class: &str, version: i32, title: &str) -> Self {
        let code = match class {
            "TObject" => 66,
            "TNamed" => 67,
            _ => 0,
        };
        let mut e = Self::blank(ElementClass::Base, 3, class, code, 0, "BASE");
        title.clone_into(&mut e.named.title);
        e.base_version = version;
        e.done()
    }

    /// A scalar member (`TStreamerBasicType`).
    pub(crate) fn new_scalar(name: &str, s: Scalar) -> Self {
        let (code, size, type_name) = Self::scalar_info(s);
        Self::blank(ElementClass::BasicType, 2, name, code, size, type_name).done()
    }

    /// An `int` member counting a `//[fN]` array (`kCounter`).
    pub(crate) fn new_counter(name: &str) -> Self {
        Self::blank(ElementClass::BasicType, 2, name, 6, 4, "int").done()
    }

    /// A fixed array of scalars (`T name[len]`).
    pub(crate) fn new_fixed_array(name: &str, s: Scalar, len: i32) -> Self {
        let (code, size, type_name) = Self::scalar_info(s);
        let mut e = Self::blank(
            ElementClass::BasicType,
            2,
            name,
            code + 20,
            size.saturating_mul(len),
            type_name,
        );
        e.array_length = len;
        e.array_dim = 1;
        e.max_index[0] = len;
        e.done()
    }

    /// A `//[count]` array of scalars (`T* name; //[count]`).
    pub(crate) fn new_var_array(
        name: &str,
        s: Scalar,
        count: &str,
        class: &str,
        version: i32,
    ) -> Self {
        let (code, size, type_name) = Self::scalar_info(s);
        let mut e = Self::blank(
            ElementClass::BasicPointer,
            2,
            name,
            code + 40,
            size,
            &format!("{type_name}*"),
        );
        e.named.title = format!("[{count}]");
        e.count_version = version;
        count.clone_into(&mut e.count_name);
        class.clone_into(&mut e.count_class);
        e.done()
    }

    /// A `TString` member.
    pub(crate) fn new_tstring(name: &str) -> Self {
        Self::blank(ElementClass::String, 2, name, 65, 24, "TString").done()
    }

    /// A `std::string` member.
    pub(crate) fn new_std_string(name: &str) -> Self {
        let mut e = Self::blank(ElementClass::StlString, 2, name, 500, 32, "string");
        e.stl_version = 3;
        e.stl_type = 365;
        e.ctype = 365;
        e.done()
    }

    /// A `std::string` as a `pair` description holds it: `kSTLstring`
    /// (365), streamed without a header.
    pub(crate) fn new_pair_string(name: &str) -> Self {
        let mut e = Self::blank(ElementClass::StlString, 2, name, 365, 32, "string");
        e.stl_type = 365;
        e.ctype = 365;
        e.done()
    }

    /// A member that is an STL collection, of a type code of its own, as
    /// its items are (61 for strings and classes).
    pub(crate) fn new_stl(name: &str, class: &str, size: i32, (stl, item): (i32, i32)) -> Self {
        let mut e = Self::blank(ElementClass::Stl, 3, name, 500, size, class);
        e.stl_type = stl;
        e.ctype = item;
        e.done()
    }

    /// An object member of class `class`: `kObject` for classes deriving
    /// from `TObject`, else `kAny`.
    pub(crate) fn new_object(name: &str, class: &str, size: i32, tobject: bool) -> Self {
        let (kind, code) = if tobject {
            (ElementClass::Object, 61)
        } else {
            (ElementClass::ObjectAny, 62)
        };
        Self::blank(kind, 2, name, code, size, class).done()
    }

    /// `len` of the member side by side (`T name[len]`), as ROOT describes
    /// an array of objects or of collections: `kOffsetL` past an object's
    /// type code (a collection keeps its own), and the size of all of them.
    pub(crate) fn into_array(mut self, len: i32) -> Self {
        if matches!(self.type_code, 61 | 62) {
            self.type_code += 20;
        }
        self.size = self.size.saturating_mul(len);
        self.array_length = len;
        self.array_dim = 1;
        self.max_index[0] = len;
        self.done()
    }

    /// A pointer member to an object of `class`, as ROOT describes a
    /// `std::unique_ptr`: `kObjectP` for classes deriving from `TObject`,
    /// else `kAnyP`.
    pub(crate) fn new_pointer(name: &str, class: &str, tobject: bool) -> Self {
        // kObjectP (64) and kAnyP (69), at their classes' versions.
        let (kind, version, code) = if tobject {
            (ElementClass::ObjectPointer, 2, 64)
        } else {
            (ElementClass::ObjectAnyPointer, 1, 69)
        };
        Self::blank(kind, version, name, code, 8, &format!("{class}*")).done()
    }

    /// A pointer member to a `std::string`, as ROOT describes a
    /// `std::unique_ptr<std::string>`: `kSTLp` (71) of `ROOT::kSTLstring`
    /// (365), the size a `std::string`'s, as [`Self::new_std_string`] says
    /// it (libstdc++'s).
    pub(crate) fn new_string_pointer(name: &str) -> Self {
        let mut e = Self::blank(ElementClass::StlString, 2, name, 71, 32, "string*");
        e.stl_version = 3;
        e.stl_type = 365;
        e.ctype = 365;
        e.done()
    }

    /// A member streamed by its class's own streamer (`kStreamer`, 500), as
    /// ATLAS's containers that describe themselves as collections.
    #[cfg(test)]
    pub(crate) fn new_streamed(name: &str, class: &str) -> Self {
        Self::blank(ElementClass::ObjectAny, 2, name, 500, 8, class).done()
    }

    /// A fixed array of collections of a class (`std::vector<Hit> fX[len]`),
    /// as ROOT describes one: `kSTL` with an array length.
    #[cfg(test)]
    pub(crate) fn new_stl_array(name: &str, class: &str, len: i32) -> Self {
        let mut e = Self::blank(ElementClass::Stl, 3, name, 500, 24 * len, class);
        e.stl_type = 1;
        e.ctype = 61;
        e.array_length = len;
        e.array_dim = 1;
        e.max_index[0] = len;
        e.done()
    }

    /// A fixed array of `TString`s (`TString fX[len]`), as ROOT describes
    /// one: `kOffsetL + kTString`.
    #[cfg(test)]
    pub(crate) fn new_tstring_array(name: &str, len: i32) -> Self {
        let mut e = Self::blank(ElementClass::String, 2, name, 85, 24 * len, "TString");
        e.array_length = len;
        e.array_dim = 1;
        e.max_index[0] = len;
        e.done()
    }

    /// A `//[count]` array of objects of a class (`T* fX; //[fN]`), as ROOT
    /// describes one: a `TStreamerLoop` (`kStreamLoop`).
    #[cfg(test)]
    pub(crate) fn new_loop(name: &str, class: &str, count: &str) -> Self {
        let mut e = Self::blank(ElementClass::Loop, 2, name, 501, 8, &format!("{class}*"));
        e.named.title = format!("[{count}]");
        count.clone_into(&mut e.count_name);
        e.done()
    }

    /// The same member under another type name and code: an `int` named
    /// as an enum, a pointer (`T<U>*`, kObjectP or kAnyP), a pointer to a
    /// collection (kSTLp).
    #[cfg(feature = "_fuzz")]
    pub(crate) fn with_type(mut self, type_name: &str, code: i32) -> Self {
        type_name.clone_into(&mut self.type_name);
        self.type_code = code;
        self.done()
    }

    /// The member's size in memory, as described.
    pub(crate) fn size(&self) -> i32 {
        self.size
    }

    /// The collection's kind and its items' type code (`fSTLtype`,
    /// `fCtype`), and the array's length and dimensions: for tests.
    #[cfg(test)]
    pub(crate) fn stl_and_array(&self) -> ((i32, i32), (i32, i32)) {
        (
            (self.stl_type, self.ctype),
            (self.array_length, self.array_dim),
        )
    }
}

impl StreamerInfo {
    /// The description of a user class, with its checksum computed from
    /// it: `base_checksum` gives each base's checksum, which the base's
    /// element also says (`fBaseCheckSum`, in `fMaxIndex[1]`; 0 for a base
    /// it gives none of), as ROOT's do.
    pub(crate) fn new_class(
        format_version: i16,
        class: &str,
        version: i32,
        elements: Vec<StreamerElement>,
        base_checksum: impl Fn(&str, i32) -> Option<u32>,
    ) -> Self {
        let mut info = Self {
            version: format_version,
            named: Named {
                version: 1,
                unique_id: 0,
                bits: 0x0001_0000,
                name: class.to_owned(),
                title: String::new(),
            },
            checksum: 0,
            class_version: version,
            elements,
        };
        info.checksum = info.compute_checksum(&base_checksum);
        for el in &mut info.elements {
            if el.class == ElementClass::Base {
                let sum = base_checksum(el.name(), el.base_version).unwrap_or(0);
                el.max_index[1] = sum.cast_signed();
            }
        }
        info
    }

    /// The description with `elements` in place of those its checksum was
    /// computed from: ROOT hashes some members by their type, and stores
    /// another element for them, or none (a `std::unique_ptr`). Each base
    /// in `elements` takes the checksum (`fBaseCheckSum`) of the base of
    /// that name in the description.
    pub(crate) fn storing(mut self, mut elements: Vec<StreamerElement>) -> Self {
        for el in elements
            .iter_mut()
            .filter(|e| e.class == ElementClass::Base)
        {
            let said = self
                .elements
                .iter()
                .find(|old| old.class == ElementClass::Base && old.name() == el.name());
            if let Some(old) = said {
                el.max_index[1] = old.max_index[1];
            }
        }
        self.elements = elements;
        self
    }
}

/// The counter of a `//[fN]` comment (`fN`): the text inside a bracket
/// that opens the comment, after spaces and `*`
/// (`TVirtualStreamerInfo::GetElementCounterStart`).
fn counter_of(title: &str) -> Option<&str> {
    let start = title.find(|c: char| c != '*' && !c.is_whitespace())?;
    let rest = title.get(start..)?.strip_prefix('[')?;
    rest.find(']').and_then(|end| rest.get(..end))
}

/// The checksum of a `std::pair` of numbers and strings: ROOT describes no
/// pair that it has only written in collections.
pub(crate) fn pair_checksum(first: &str, second: &str) -> Option<u32> {
    let member = |name: &str, t: &str| {
        let t = t.trim().trim_start_matches("std::");
        if t == "string" {
            return Some(StreamerElement::new_pair_string(name));
        }
        Scalar::from_type_name(t).map(|s| StreamerElement::new_scalar(name, s))
    };
    let elements = vec![member("first", first)?, member("second", second)?];
    let class = format!("pair<{},{}>", first.trim(), second.trim());
    Some(StreamerInfo::new_class(9, &class, 1, elements, |_, _| None).checksum)
}

/// Whether two C++ types are streamed alike. One type has several spellings
/// (`long` and `Long64_t`), and the collections of one kind are stored alike.
/// Both names are read in one pass, as they are as long as the file makes
/// them. Types that nest deeper than [`MAX_DEPTH`], or have too many
/// arguments to parse, are alike only if spelled alike: none are read.
fn is_same_type(a: &str, b: &str, is_class: &dyn Fn(&str) -> bool) -> bool {
    if a == b {
        return true;
    }
    let plain = |s: &str| {
        s.replace("std::", "")
            .replace("basic_string<char>", "string")
    };
    let (a, b) = (plain(a), plain(b));
    if is_same_spelling(&a, &b) {
        return true;
    }
    match (Commas::of(&a), Commas::of(&b)) {
        (Some(a_commas), Some(b_commas)) => {
            let mut left = vec![(a.as_str(), b.as_str(), 0)];
            // Part by part, not by recursion: names are as deep as the file
            // makes them.
            while let Some((a, b, depth)) = left.pop() {
                let parts = same_outside((a, &a_commas), (b, &b_commas), depth, is_class);
                let Some((a, b)) = parts else {
                    return false;
                };
                left.extend(a.into_iter().zip(b).map(|(a, b)| (a, b, depth + 1)));
            }
            true
        }
        _ => false,
    }
}

/// Whether two names are the same but for their spaces.
fn is_same_spelling(a: &str, b: &str) -> bool {
    a.bytes()
        .filter(|&c| c != b' ')
        .eq(b.bytes().filter(|&c| c != b' '))
}

/// The arguments of two types, parts of names with these commas and `depth`
/// templates deep, as many of each, that must be streamed alike for the types
/// to be; `None` if they are not, whatever these are.
fn same_outside<'t>(
    (a, a_commas): (&'t str, &Commas),
    (b, b_commas): (&'t str, &Commas),
    depth: u32,
    is_class: &dyn Fn(&str) -> bool,
) -> Option<(Vec<&'t str>, Vec<&'t str>)> {
    const LISTS: [&str; 9] = [
        "vector",
        "list",
        "deque",
        "forward_list",
        "set",
        "multiset",
        "unordered_set",
        "unordered_multiset",
        "ROOT::VecOps::RVec",
    ];
    const MAPS: [&str; 4] = ["map", "multimap", "unordered_map", "unordered_multimap"];
    let (a, b) = (without_const(a), without_const(b));
    let (Some((a_class, a_args)), Some((b_class, b_args)), true) =
        (split_template(a), split_template(b), depth < MAX_DEPTH)
    else {
        let same = is_same_spelling(a, b) || is_same_name(a, b, is_class);
        return same.then(Default::default);
    };
    let both = |names: &[&str]| names.contains(&a_class) && names.contains(&b_class);
    if !is_same_spelling(a_class, b_class) && !both(&LISTS) && !both(&MAPS) {
        return None;
    }
    // What follows the arguments: a pointer, or a class inside.
    let (a_rest, b_rest) = (a.rsplit('>').next(), b.rsplit('>').next());
    if !is_same_spelling(a_rest.unwrap_or_default(), b_rest.unwrap_or_default()) {
        return None;
    }
    let (a_args, b_args) = (stored_args(a_args, a_commas), stored_args(b_args, b_commas));
    (a_args.len() == b_args.len()).then_some((a_args, b_args))
}

/// A type without the `const` before it.
fn without_const(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix("const ").unwrap_or(s).trim()
}

/// The arguments of a template that change what is stored. An allocator or
/// a comparison spelled out is the default one, as is the coordinate system
/// of a vector of `ROOT::Math`: CMS's files of 2010 describe
/// `reco::LeafCandidate` with `vertex_` of
/// `PositionVector3D<Cartesian3D<Double32_t> >` and of the same with
/// `DefaultCoordinateSystemTag` spelled out, at one version.
fn stored_args<'t>(args: &'t str, commas: &Commas) -> Vec<&'t str> {
    let mut args = commas.split(args);
    args.retain(|arg| {
        let arg = without_const(arg);
        !arg.starts_with("allocator<")
            && !arg.starts_with("less<")
            && !matches!(
                arg,
                "ROOT::Math::DefaultCoordinateSystemTag" | "DefaultCoordinateSystemTag"
            )
    });
    args
}

/// Whether two types spelled otherwise, not both of templates, are streamed
/// alike.
fn is_same_name(a: &str, b: &str, is_class: &dyn Fn(&str) -> bool) -> bool {
    let enumerator = |s: &str| {
        split_template(s).is_none()
            && !matches!(s, "string" | "TString" | "size_t")
            && !s.contains([' ', '*'])
            && !is_class(s)
    };
    match (Scalar::from_type_name(a), Scalar::from_type_name(b)) {
        (Some(a), Some(b)) => a == b,
        // Enums named otherwise (`Track::EType`, `EType`).
        (None, None) => enumerator(a) && enumerator(b),
        // Enums are stored as `int`.
        (Some(Scalar::I32), None) => enumerator(b),
        (None, Some(Scalar::I32)) => enumerator(a),
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// Of each stored member of a description, its kind (as `Debug` shows it),
/// array length and type: [`StreamerInfo::layout_key`].
pub(crate) type LayoutKey<'a> = Vec<(String, i32, &'a str)>;

/// The description of one version of a class (`TStreamerInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct StreamerInfo {
    version: i16,
    named: Named,
    checksum: u32,
    class_version: i32,
    elements: Vec<StreamerElement>,
}

impl StreamerInfo {
    /// The class's name.
    pub fn class_name(&self) -> &str {
        &self.named.name
    }

    /// The class version described.
    pub fn class_version(&self) -> i32 {
        self.class_version
    }

    /// The class checksum.
    pub fn checksum(&self) -> u32 {
        self.checksum
    }

    /// The version of the description's own format (`TStreamerInfo`'s).
    pub(crate) fn format_version(&self) -> i16 {
        self.version
    }

    /// The members, bases first, in streaming order.
    pub fn elements(&self) -> &[StreamerElement] {
        &self.elements
    }

    /// Whether it is of the version of the class that `other` is of.
    pub(crate) fn is_same_version(&self, other: &Self) -> bool {
        self.class_name() == other.class_name() && self.class_version == other.class_version
    }

    /// Whether objects of this description and of `other` are the same
    /// bytes: one layout, for reading and writing alike. Members may be
    /// named otherwise, enums too, STL types spelled otherwise, and an
    /// object member be `kObject` in one and `kAny` in the other. `is_class`
    /// says which names are of classes: the others may be of enums.
    pub(crate) fn is_laid_out_as(&self, other: &Self, is_class: &dyn Fn(&str) -> bool) -> bool {
        self.first_difference(other, is_class).is_none()
    }

    /// What [`first_difference`](Self::first_difference) looks at of each
    /// stored member: its kind, array length and type, as they are. Two
    /// descriptions of one key are laid out alike as any third is, whether
    /// or not "laid out alike" chains from one to another (it does not:
    /// `vector<int>` is alike `vector<longlong>`, an enum, which is alike
    /// `vector<long long>`).
    pub(crate) fn layout_key(&self) -> LayoutKey<'_> {
        self.elements
            .iter()
            .filter(|el| el.class != ElementClass::Artificial)
            .map(|el| (format!("{:?}", el.kind), el.array_length, el.type_name()))
            .collect()
    }

    /// Where the layouts first differ: the member of each, if it has one.
    pub(crate) fn first_difference<'a>(
        &'a self,
        other: &'a Self,
        is_class: &dyn Fn(&str) -> bool,
    ) -> Option<(Option<&'a StreamerElement>, Option<&'a StreamerElement>)> {
        use ElementKind as Kind;
        let same = |a: &str, b: &str| is_same_type(a, b, is_class);
        // Names are not stored: members are matched by place.
        let alike = |a: &StreamerElement, b: &StreamerElement| {
            let same_type = || same(&a.type_name, &b.type_name);
            a.array_length.max(1) == b.array_length.max(1)
                && match (&a.kind, &b.kind) {
                    // A base's part says its own version.
                    (Kind::Base { .. }, Kind::Base { .. }) => true,
                    // `kObject` and `kAny` stream an object alike; a loop is
                    // counted by a member that may be named otherwise.
                    (Kind::Stl { .. }, Kind::Stl { .. })
                    | (Kind::Object | Kind::ObjectAny, Kind::Object | Kind::ObjectAny)
                    | (Kind::Loop { .. }, Kind::Loop { .. }) => same_type(),
                    // Counted by members named otherwise.
                    (Kind::VarArray { scalar: x, .. }, Kind::VarArray { scalar: y, .. }) => x == y,
                    (Kind::ObjectPointer, kind) => a.kind == *kind && same_type(),
                    (kind, other) => kind == other,
                }
        };
        let stored = |el: &&StreamerElement| el.class != ElementClass::Artificial;
        let mut ours = self.elements.iter().filter(stored);
        let mut theirs = other.elements.iter().filter(stored);
        loop {
            match (ours.next(), theirs.next()) {
                (None, None) => return None,
                (Some(a), Some(b)) if alike(a, b) => {}
                differ => return Some(differ),
            }
        }
    }

    /// A member of this description that `other`, of the same class, has in
    /// a base this one does not derive from: the base written as its own
    /// members. Unlike other changes between versions, ROOT does not read
    /// one such layout in the other: without the class's dictionary, it
    /// reads the objects of one empty. Returns the member and the base's
    /// name. `in_class(class, member)` says whether a class, or a base of
    /// it, has a member of that name.
    pub(crate) fn base_as_members<'a>(
        &'a self,
        other: &'a Self,
        in_class: &dyn Fn(&str, &str) -> bool,
    ) -> Option<(&'a StreamerElement, &'a str)> {
        let stored = |el: &&StreamerElement| el.class != ElementClass::Artificial;
        let ours = || self.elements.iter().filter(stored);
        let theirs = || other.elements.iter().filter(stored);
        let has_base = |name: &str| ours().any(|a| a.is_base() && a.name() == name);
        let their_own = |name: &str| theirs().any(|b| !b.is_base() && b.name() == name);
        theirs()
            .filter(|b| b.is_base() && !has_base(b.name()))
            .find_map(|base| {
                let member = ours().find(|a| {
                    !a.is_base() && !their_own(a.name()) && in_class(base.name(), a.name())
                })?;
                Some((member, base.name()))
            })
    }

    /// The class checksum as ROOT's dictionary has it
    /// (`TClass::GetCheckSum`, latest variant), computed from the
    /// description, given the checksums
    /// of the base classes (`base_checksum(name, version)`; for `None`, the
    /// one this description says the base had, else 0).
    ///
    /// It hashes, with `id = 3·id + c`: the class name; each base's name
    /// and checksum; then each member's name, an extra 1 for enums, its
    /// type name, its array dimensions, and the counter of a `//[fN]`
    /// array. ROOT compares it with the checksum of its own dictionary
    /// before trusting a description.
    ///
    /// The checksum a file holds is the dictionary's, which a description
    /// does not always give: a `std::array` member is described as a C
    /// array, a `std::unique_ptr` as a pointer, and a class ROOT reads as a
    /// collection (`DataVector<T>`) by one element, `This`, that the
    /// dictionary does not count.
    pub fn compute_checksum(&self, base_checksum: impl Fn(&str, i32) -> Option<u32>) -> u32 {
        fn hash(id: u32, s: &str) -> u32 {
            // ROOT hashes `char`s, which are signed.
            s.bytes().fold(id, |id, b| {
                id.wrapping_mul(3)
                    .wrapping_add(i32::from(b.cast_signed()).cast_unsigned())
            })
        }
        let class = self.class_name();
        let mut id = hash(0, class);
        let is_collection = class.starts_with("pair<")
            || [
                "vector<",
                "list<",
                "deque<",
                "set<",
                "multiset<",
                "map<",
                "multimap<",
            ]
            .iter()
            .any(|p| class.trim_start_matches("std::").starts_with(p));
        if !is_collection {
            for el in self.elements.iter().filter(|e| e.is_base()) {
                id = hash(id, el.name());
                if el.class == ElementClass::Base {
                    let sum = base_checksum(el.name(), el.base_version)
                        .or_else(|| el.base_checksum())
                        .unwrap_or(0);
                    id = id.wrapping_mul(3).wrapping_add(sum);
                }
            }
        }
        for el in self.elements.iter().filter(|e| !e.is_base()) {
            if el.is_enum() {
                id = id.wrapping_mul(3).wrapping_add(1);
            }
            id = hash(id, el.name());
            id = hash(id, &el.checksum_type_name());
            let dims = usize::try_from(el.array_dim.clamp(0, 5)).unwrap_or(0);
            for &m in el.max_index.iter().take(dims) {
                id = id.wrapping_mul(3).wrapping_add(m.cast_unsigned());
            }
            if let Some(counter) = counter_of(el.title()) {
                id = hash(id, counter);
            }
        }
        id
    }

    /// The classes this one needs: its bases and the classes of its object
    /// and pointer members.
    pub(crate) fn dependencies(&self) -> impl Iterator<Item = &str> {
        self.elements.iter().filter_map(|e| {
            // An array of objects or pointers depends on their class.
            let kind = match &e.kind {
                ElementKind::Array { item, .. } => item.as_ref(),
                kind => kind,
            };
            match kind {
                ElementKind::Base { .. } => Some(e.name()),
                ElementKind::Object
                | ElementKind::ObjectAny
                | ElementKind::ObjectPointer
                | ElementKind::Loop { .. } => Some(e.class_name()),
                _ => None,
            }
        })
    }

    fn decode(r: &mut RBuffer<'_>, classes: &mut ClassMap) -> Result<Self> {
        let header = read_header(r)?;
        let named = Named::decode(r)?;
        let checksum = r.read_u32()?;
        let class_version = r.read_i32()?;
        let elements = match read_tag(r, classes)? {
            Tag::Null => Vec::new(),
            Tag::Ref(_) => return Err(Error::malformed("shared element array")),
            Tag::Object { class, end, .. } if class == "TObjArray" => {
                let array = read_header(r)?;
                if array.version > 2 {
                    read_tobject(r)?;
                }
                if array.version > 1 {
                    r.read_string()?;
                }
                let n = r.read_len32("element count")?;
                r.read_i32()?; // fLowerBound
                let mut elements = Vec::new();
                for _ in 0..n {
                    match read_tag(r, classes)? {
                        Tag::Object { class, end, .. } => {
                            let element = StreamerElement::decode(r, &class)
                                .context(Context::Class(class.clone()))?;
                            frame::finish(r, end, &class, OnMismatch::Fail, &mut Vec::new())?;
                            elements.push(element);
                        }
                        Tag::Null | Tag::Ref(_) => {
                            return Err(Error::malformed("null or shared streamer element"));
                        }
                    }
                }
                frame::finish(r, array.end, "TObjArray", OnMismatch::Fail, &mut Vec::new())?;
                frame::finish(r, end, "TObjArray", OnMismatch::Fail, &mut Vec::new())?;
                elements
            }
            Tag::Object { class, .. } => {
                return Err(Error::malformed(format!(
                    "element list of class {class}, expected TObjArray"
                )));
            }
        };
        frame::finish(
            r,
            header.end,
            "TStreamerInfo",
            OnMismatch::Fail,
            &mut Vec::new(),
        )?;
        Ok(Self {
            version: header.version,
            named,
            checksum,
            class_version,
            elements,
        })
    }

    fn encode(&self, w: &mut WBuffer, tags: &mut ClassTags) -> Result<()> {
        let s = begin_object(w, self.version);
        self.named.encode(w)?;
        w.write_u32(self.checksum);
        w.write_i32(self.class_version);
        write_tagged(w, tags, "TObjArray", |w, tags| {
            let a = begin_object(w, 3);
            write_tobject(w, 0, TOBJECT_DEFAULT_BITS, None);
            w.write_string("")?;
            w.write_len32(
                u32::try_from(self.elements.len())
                    .map_err(|_| Error::limit_exceeded("too many elements"))?,
            )?;
            w.write_i32(0);
            for e in &self.elements {
                write_tagged(w, tags, e.class.name(), |w, _| e.encode(w))?;
            }
            w.patch_byte_count(a)
        })?;
        w.patch_byte_count(s)
    }
}

impl fmt::Display for StreamerInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} (version {}, checksum {:#010x})",
            self.class_name(),
            self.class_version,
            self.checksum
        )?;
        for e in &self.elements {
            let what = match &e.kind {
                ElementKind::Base { version } => format!("base, version {version}"),
                k => format!("{k:?}"),
            };
            write!(f, "  {:<24} {:<28} {what}", e.type_name, e.name())?;
            if !e.title().is_empty() {
                write!(f, "  // {}", e.title())?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}

/// Decodes the `StreamerInfo` list (a `TList` of `TStreamerInfo`, plus
/// optional schema rules, which are skipped).
pub(crate) fn decode_list(
    data: &[u8],
    origin: u32,
) -> Result<(Vec<StreamerInfo>, Vec<Diagnostic>)> {
    let mut r = RBuffer::new(data, origin);
    let mut diagnostics = Vec::new();
    let h = read_header(&mut r)?;
    read_tobject(&mut r)?;
    r.read_string()?;
    let n = r.read_len32("StreamerInfo count")?;
    let mut classes = ClassMap::default();
    let mut infos = Vec::new();
    for _ in 0..n {
        match read_tag(&mut r, &mut classes)? {
            Tag::Object { class, end, .. } if class == "TStreamerInfo" => {
                let info = StreamerInfo::decode(&mut r, &mut classes);
                match info {
                    Ok(info) => infos.push(info),
                    Err(e) => {
                        // One undecodable entry must not hide the others.
                        let Some(end) = end else { return Err(e) };
                        diagnostics.push(Diagnostic::new(
                            crate::DiagnosticKind::Irregular,
                            format!("skipped a class description: {e}"),
                            None,
                        ));
                        r.seek(end)?;
                    }
                }
                frame::finish(
                    &mut r,
                    end,
                    &class,
                    OnMismatch::Reposition,
                    &mut diagnostics,
                )?;
            }
            Tag::Object { end: Some(end), .. } => r.seek(end)?,
            Tag::Object {
                class, end: None, ..
            } => {
                return Err(Error::malformed(format!(
                    "entry of class {class} without a byte count"
                )));
            }
            Tag::Null | Tag::Ref(_) => {}
        }
        read_link_option(&mut r, h.version)?;
    }
    frame::finish(
        &mut r,
        h.end,
        "TList",
        OnMismatch::Reposition,
        &mut diagnostics,
    )?;
    Ok((infos, diagnostics))
}

/// The schema rules of a `StreamerInfo` list: the strings of the `TList`
/// ROOT puts after the class descriptions (`listOfRules`), one rule each,
/// as `#pragma read` gives it (`sourceClass="…" … code="{…}"`).
pub(crate) fn decode_rules(data: &[u8], origin: u32, deep: super::Deep) -> Result<Vec<String>> {
    let mut r = RBuffer::new(data, origin);
    let h = read_header(&mut r)?;
    read_tobject(&mut r)?;
    r.read_string()?;
    let n = r.read_len32("StreamerInfo count")?;
    let mut classes = ClassMap::default();
    let mut rules = Vec::new();
    for _ in 0..n {
        let start = r.position();
        match read_tag(&mut r, &mut classes)? {
            Tag::Object { class, end, .. } if class == "TList" => {
                let none = StreamerSet::default();
                let mut d =
                    super::decode::Decoder::new(&none, super::builtin(), OnMismatch::Reposition)
                        .deep(deep);
                let list = d.object(&mut r, "TList")?;
                if list.str("fName").ok() != Some("listOfRules") {
                    if let Some(end) = end {
                        r.seek(end)?;
                    }
                    continue;
                }
                let items = list.get("fObjects").and_then(super::Value::as_list);
                for item in items.unwrap_or_default() {
                    if let Some(rule) = item.as_object().and_then(|o| o.str("fString").ok()) {
                        rules.push(rule.to_owned());
                    }
                }
                if let Some(end) = end {
                    r.seek(end)?;
                }
            }
            Tag::Object { end: Some(end), .. } => r.seek(end)?,
            Tag::Object { class, .. } => {
                return Err(Error::malformed(format!(
                    "entry of class {class} without a byte count at {start}"
                )));
            }
            Tag::Null | Tag::Ref(_) => {}
        }
        read_link_option(&mut r, h.version)?;
    }
    Ok(rules)
}

/// Encodes a `StreamerInfo` list.
pub(crate) fn encode_list(infos: &[&StreamerInfo], origin: u32) -> Result<Vec<u8>> {
    let mut w = WBuffer::with_origin(origin);
    let mut tags = ClassTags::default();
    let s = begin_object(&mut w, 5);
    write_tobject(&mut w, 0, TOBJECT_DEFAULT_BITS, None);
    w.write_string("")?;
    w.write_len32(
        u32::try_from(infos.len()).map_err(|_| Error::limit_exceeded("too many classes"))?,
    )?;
    for info in infos {
        write_tagged(&mut w, &mut tags, "TStreamerInfo", |w, tags| {
            info.encode(w, tags)
        })?;
        w.write_string("")?;
    }
    w.patch_byte_count(s)?;
    Ok(w.into_inner())
}

/// Appends descriptions to an encoded `StreamerInfo` list (a `TList`), whose
/// key header is `origin` bytes long: the old entries stay byte for byte,
/// at the same positions, so their class tags stay valid.
pub(crate) fn append_to_list(old: &[u8], infos: &[&StreamerInfo], origin: u32) -> Result<Vec<u8>> {
    let mut r = RBuffer::new(old, origin);
    let count = r.read_u32()?;
    if count & 0x4000_0000 == 0 {
        return Err(Error::malformed("StreamerInfo list without a byte count"));
    }
    // What follows the list in its record (uproot leaves room for it to
    // grow) is not the list's.
    let len = (count & 0x3FFF_FFFF) as usize;
    let old = len
        .checked_add(4)
        .and_then(|end| old.get(..end))
        .ok_or_else(|| Error::malformed("StreamerInfo list longer than its record"))?;
    r.read_i16()?; // TList version
    read_tobject(&mut r)?;
    r.read_string()?; // fName
    let n_at = r.position();
    let n = r.read_u32()?;
    let mut w = WBuffer::with_origin(origin);
    w.write_bytes(old);
    let added =
        u32::try_from(infos.len()).map_err(|_| Error::limit_exceeded("too many classes"))?;
    w.patch_u32(
        n_at,
        n.checked_add(added)
            .ok_or_else(|| Error::limit_exceeded("too many classes"))?,
    )?;
    let mut tags = ClassTags::default();
    for info in infos {
        write_tagged(&mut w, &mut tags, "TStreamerInfo", |w, tags| {
            info.encode(w, tags)
        })?;
        w.write_string("")?;
    }
    w.patch_byte_count(0)?;
    Ok(w.into_inner())
}

/// What says which layout of its class an object was written with: the
/// checksum of the description, where the object or what holds it says
/// one.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Said {
    /// Nothing: a version alone.
    Nothing,
    /// The object, after a version 0 (a class without a `ClassDef`).
    Object(u32),
    /// Its branch (`TBranchElement::fCheckSum`).
    Branch(u32),
    /// The description of the class it is a base of (`fBaseCheckSum`).
    Base(u32),
}

impl Said {
    /// The checksum said, if any.
    pub(crate) fn checksum(self) -> Option<u32> {
        match self {
            Self::Nothing => None,
            Self::Object(sum) | Self::Branch(sum) | Self::Base(sum) => Some(sum),
        }
    }

    /// What says it, in the words of an error.
    fn says(self) -> String {
        match self {
            Self::Nothing => "nothing says which".to_owned(),
            Self::Object(sum) => format!("the object says checksum {sum:#010x}, which is neither"),
            Self::Branch(sum) => format!("its branch says checksum {sum:#010x}, which is neither"),
            Self::Base(sum) => format!(
                "the description of the class it is a base of says checksum {sum:#010x}, \
                 which is neither"
            ),
        }
    }
}

/// Which description to read an object with when its class is not
/// described at the version it says.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// None.
    Exact,
    /// The newest version described.
    Newest,
}

/// The description an object of `class` at `version` was written with, of
/// the first of `sets` that describes it:
/// the one of the checksum the object, or what holds it, says (of any
/// version: an object of a class without a `ClassDef` says version 0),
/// else the one of `version`, else, with [`Fallback::Newest`], the one
/// of the newest version. A checksum that no description has is passed
/// over, as when none is said.
///
/// The checksum is used whenever one is said, of any class, where ROOT
/// uses a branch's only for classes without a `ClassDef`: a description
/// of that checksum lays out the object's bytes either way.
///
/// An error if the class has two layouts at the version and the
/// checksum does not tell which: read with the wrong one, its values
/// would be wrong. Descriptions that lay out the same bytes (a member
/// renamed, an enum named otherwise) are one layout, read with the
/// first.
pub(crate) fn read_with<'s>(
    sets: &[&'s StreamerSet],
    class: &str,
    version: i32,
    said: Said,
    fallback: Fallback,
) -> Result<Option<&'s Arc<StreamerInfo>>> {
    if let Some(sum) = said.checksum()
        && let Some(info) = sets.iter().find_map(|set| set.with_checksum(class, sum))
    {
        return Ok(Some(info));
    }
    for set in sets {
        if let Some(info) = set.at_version(class, version, said)? {
            return Ok(Some(info));
        }
    }
    if fallback == Fallback::Newest {
        for set in sets {
            if let Some(newest) = set.latest(class) {
                return set.at_version(class, newest.class_version, said);
            }
        }
    }
    Ok(None)
}

/// How two descriptions' members differ, where they first do: "with `a:
/// int` in one and `b: double` in the other".
pub(crate) fn where_they_differ(
    a: Option<&StreamerElement>,
    b: Option<&StreamerElement>,
) -> String {
    let member = |el: Option<&StreamerElement>| {
        el.map_or_else(
            || String::from("no such member"),
            |el| format!("`{}: {}`", el.name(), el.full_type()),
        )
    };
    format!("with {} in one and {} in the other", member(a), member(b))
}

/// The error for an object of a class described with two layouts at its
/// version, when what it says does not tell which it was written with.
#[cold]
fn cannot_tell_layout(
    first: &StreamerInfo,
    other: &StreamerInfo,
    said: Said,
    is_class: &dyn Fn(&str) -> bool,
) -> Error {
    let (a, b) = first.first_difference(other, is_class).unwrap_or_default();
    Error::unsupported(format!(
        "class {} version {} is described with two layouts (checksums {:#010x} and {:#010x}), \
         {}, and {}, so rhizoid cannot tell which this object was written with: it is not \
         read, as with the wrong layout its values would be wrong; ROOT reads it right only \
         with the dictionary of the class as it was written",
        first.class_name(),
        first.class_version,
        first.checksum,
        other.checksum,
        where_they_differ(a, b),
        said.says(),
    ))
}

/// Class descriptions indexed by class name and version.
#[derive(Debug, Default)]
pub(crate) struct StreamerSet {
    infos: Vec<Arc<StreamerInfo>>,
    /// Where each description is in `infos`, by its address.
    places: HashMap<usize, usize>,
    by_class: HashMap<String, Vec<usize>>,
    /// The same, by [`short_name`]: how members may name their classes.
    by_short: HashMap<String, Vec<usize>>,
    /// The enums the descriptions' members are of: they have none.
    enums: HashSet<String>,
    /// For each description, if its class has two layouts at its version,
    /// one that lays out other bytes than the first description there:
    /// worked out when first asked.
    other_layouts: OnceLock<Vec<Option<usize>>>,
    /// Whether the descriptions were made from types here, not read from a
    /// file: they are checked against those of files before they are
    /// written.
    made: bool,
}

/// A class's name without what its members' names of it may differ by:
/// the default coordinate system of `ROOT::Math`'s vectors, which a member
/// names its class without (`PositionVector3D<Cartesian3D<Double32_t> >`),
/// and the spaces before a `>`. The name itself when it has neither.
fn short_name(class: &str) -> Cow<'_, str> {
    const TAG: &str = ",ROOT::Math::DefaultCoordinateSystemTag";
    if !class.contains(TAG) && !class.contains(" >") {
        return Cow::Borrowed(class);
    }
    Cow::Owned(class.replace(TAG, "").replace(" >", ">"))
}

impl StreamerSet {
    /// A set of descriptions already shared.
    pub(crate) fn from_arcs(infos: Vec<Arc<StreamerInfo>>) -> Self {
        let mut set = Self::default();
        for info in infos {
            set.by_class
                .entry(info.class_name().to_owned())
                .or_default()
                .push(set.infos.len());
            if let Cow::Owned(short) = short_name(info.class_name()) {
                set.by_short.entry(short).or_default().push(set.infos.len());
            }
            set.enums.extend(
                info.elements()
                    .iter()
                    .filter_map(StreamerElement::enum_name)
                    .map(str::to_owned),
            );
            let address = Arc::as_ptr(&info).addr();
            set.places.entry(address).or_insert(set.infos.len());
            set.infos.push(info);
        }
        set
    }

    pub(crate) fn new(infos: Vec<StreamerInfo>) -> Self {
        Self::from_arcs(infos.into_iter().map(Arc::new).collect())
    }

    /// A set of descriptions made from types here.
    pub(crate) fn made(infos: Vec<Arc<StreamerInfo>>) -> Self {
        Self {
            made: true,
            ..Self::from_arcs(infos)
        }
    }

    /// Whether the descriptions were made from types here.
    pub(crate) fn is_made(&self) -> bool {
        self.made
    }

    /// The descriptions of `class`, by its name, or by its short name.
    fn indices(&self, class: &str) -> Option<&Vec<usize>> {
        self.by_class
            .get(class)
            .or_else(|| match short_name(class) {
                Cow::Borrowed(_) => self.by_short.get(class),
                Cow::Owned(short) => self
                    .by_class
                    .get(&short)
                    .or_else(|| self.by_short.get(&short)),
            })
    }

    /// Whether `class` is described, and with no members at every version.
    pub(crate) fn only_empty(&self, class: &str) -> bool {
        self.indices(class).is_some_and(|at| {
            at.iter()
                .filter_map(|&i| self.infos.get(i))
                .all(|info| info.elements().is_empty())
        })
    }

    /// The descriptions of `class`, one a version or more.
    pub(crate) fn of_class(&self, class: &str) -> impl Iterator<Item = &Arc<StreamerInfo>> {
        let at = self.by_class.get(class).into_iter().flatten();
        at.filter_map(|&i| self.infos.get(i))
    }

    /// The versions `class` is described at, in order.
    pub(crate) fn versions(&self, class: &str) -> Vec<i32> {
        let mut out: Vec<i32> = self
            .indices(class)
            .into_iter()
            .flatten()
            .filter_map(|&i| self.infos.get(i))
            .map(|info| info.class_version())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether `name` is an enum, as the descriptions use it, and not a
    /// class they describe.
    pub(crate) fn is_enum(&self, name: &str) -> bool {
        self.enums.contains(name) && !self.by_class.contains_key(name)
    }

    /// The description of `class` at `version`.
    pub(crate) fn get(&self, class: &str, version: i32) -> Option<&Arc<StreamerInfo>> {
        self.indices(class)?
            .iter()
            .filter_map(|&i| self.infos.get(i))
            .find(|info| info.class_version == version)
    }

    /// The first description of `class` at `version`; an error if another
    /// there lays out other bytes.
    fn at_version(
        &self,
        class: &str,
        version: i32,
        said: Said,
    ) -> Result<Option<&Arc<StreamerInfo>>> {
        let Some(first) = self
            .indices(class)
            .into_iter()
            .flatten()
            .copied()
            .find(|&i| {
                self.infos
                    .get(i)
                    .is_some_and(|info| info.class_version == version)
            })
        else {
            return Ok(None);
        };
        let other = self.other_layouts().get(first).copied().flatten();
        match (self.infos.get(first), other.and_then(|o| self.infos.get(o))) {
            (Some(first), Some(other)) => Err(cannot_tell_layout(first, other, said, &|name| {
                self.is_class(name)
            })),
            (first, _) => Ok(first),
        }
    }

    /// Whether `name` is a class: one this set, or ROOT's, describes. The
    /// others a member names may be of enums.
    fn is_class(&self, name: &str) -> bool {
        self.describes(name) || super::builtin().describes(name)
    }

    /// For each description, if its class has two layouts at its version,
    /// the first found that lays out other bytes than the first description
    /// there. Each is compared with the one compared before it, not with
    /// every other: a file may describe a class thousands of times, with
    /// types of long names, and reading one object asks this.
    fn other_layouts(&self) -> &[Option<usize>] {
        struct Version<'a> {
            /// The description compared last, laid out as the first one.
            last: &'a StreamerInfo,
            other: Option<usize>,
        }
        self.other_layouts.get_or_init(|| {
            let is_class = |name: &str| self.is_class(name);
            let mut out = vec![None; self.infos.len()];
            for at in self.by_class.values() {
                let infos = || at.iter().filter_map(|&i| Some((i, &**self.infos.get(i)?)));
                let mut versions: HashMap<i32, Version<'_>> = HashMap::new();
                for (i, info) in infos() {
                    let seen = versions.entry(info.class_version).or_insert(Version {
                        last: info,
                        other: None,
                    });
                    if seen.other.is_some() || seen.last.checksum == info.checksum {
                        continue;
                    }
                    if seen.last.is_laid_out_as(info, &is_class) {
                        seen.last = info;
                    } else {
                        seen.other = Some(i);
                    }
                }
                for (i, info) in infos() {
                    if let Some(slot) = out.get_mut(i) {
                        *slot = versions.get(&info.class_version).and_then(|v| v.other);
                    }
                }
            }
            out
        })
    }

    /// Whether `info`, of this set, has another layout at its version: what
    /// its objects need to say when they are written.
    pub(crate) fn has_other_layout(&self, info: &StreamerInfo) -> bool {
        self.places
            .get(&core::ptr::from_ref(info).addr())
            .is_some_and(|&i| self.other_layouts().get(i).copied().flatten().is_some())
    }

    /// Whether a class has two layouts at one version.
    pub(crate) fn has_two_layouts(&self) -> bool {
        self.other_layouts().iter().any(Option::is_some)
    }

    /// Whether `info` is of this set: itself, not another like it.
    pub(crate) fn holds(&self, info: &StreamerInfo) -> bool {
        self.places.contains_key(&core::ptr::from_ref(info).addr())
    }

    /// Whether `class` is described, at any version.
    pub(crate) fn describes(&self, class: &str) -> bool {
        self.indices(class).is_some_and(|at| !at.is_empty())
    }

    /// The highest version of `class` described (of two layouts at it, the
    /// first): what an object built in code is written with. Reading goes
    /// through [`read_with`](Self::read_with).
    pub(crate) fn latest(&self, class: &str) -> Option<&Arc<StreamerInfo>> {
        let infos = || {
            self.indices(class)
                .into_iter()
                .flatten()
                .filter_map(|&i| self.infos.get(i))
        };
        let version = infos().map(|info| info.class_version).max()?;
        infos().find(|info| info.class_version == version)
    }

    /// The description, of any class, with this checksum: how a collection
    /// of a class that is not described says what its items are.
    pub(crate) fn by_checksum(&self, checksum: u32) -> Option<&Arc<StreamerInfo>> {
        self.infos.iter().find(|info| info.checksum() == checksum)
    }

    /// The description of `class` with this checksum, if it has one.
    pub(crate) fn with_checksum(&self, class: &str, checksum: u32) -> Option<&Arc<StreamerInfo>> {
        self.indices(class)?
            .iter()
            .filter_map(|&i| self.infos.get(i))
            .find(|info| info.checksum() == checksum)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Arc<StreamerInfo>> {
        self.infos.iter()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.infos.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;

    /// Types are compared by what is stored, not by how they are spelled.
    #[test]
    fn types_have_several_spellings() {
        let is_class = |name: &str| name == "Hit";
        let same = |a: &str, b: &str| {
            let one = is_same_type(a, b, &is_class);
            assert_eq!(one, is_same_type(b, a, &is_class), "{a} {b}");
            one
        };
        for (a, b) in [
            ("vector<long>", "std::vector<Long64_t>"),
            ("vector<signed char>", "vector<Char_t>"),
            ("map<int,unsigned long>", "map<Int_t, ULong64_t>"),
            ("vector<pair<int,int8_t> >", "vector<pair<int,char>>"),
            ("list<int>", "vector<int>"),
            ("vector<Color>", "vector<int>"),
            ("Tm<Long64_t>", "Tm<long long>"),
            ("Hit*", "Hit *"),
            (
                "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<Double32_t>,\
                 ROOT::Math::DefaultCoordinateSystemTag>",
                "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<Double32_t> >",
            ),
        ] {
            assert!(same(a, b), "{a} {b}");
        }
        for (a, b) in [
            ("vector<int>", "vector<float>"),
            ("vector<Double32_t>", "vector<double>"),
            ("vector<Hit>", "vector<int>"),
            ("vector<string>", "vector<int>"),
            ("map<int,int>", "vector<int>"),
            ("pair<int,int>", "pair<int,int,int>"),
            ("A<int>", "B<int>"),
            ("A<int>::B", "A<int>::C"),
            ("vector<Hit*>", "vector<Hit>"),
            ("vector<A<int>*>", "vector<A<int>>"),
            ("vector<size_t>", "vector<int>"),
            ("Hit", "Other"),
            (
                "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<Double32_t> >",
                "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<double> >",
            ),
            // A collection and a class of a template are not the same.
            ("vector<int>", "Box<int>"),
            ("map<int,int>", "Box<int,int>"),
        ] {
            assert!(!same(a, b), "{a} {b}");
        }
    }

    /// Types nested as deep as collections may be are compared by what is
    /// stored; deeper ones, however deep, only by their spelling, and the
    /// stack is not overflowed.
    #[test]
    fn types_nested_too_deep_are_alike_only_as_spelled() {
        // However little of the stack is left.
        #[cfg(not(target_arch = "wasm32"))]
        crate::streamer::on_small_stack(deep_types_compared);
        #[cfg(target_arch = "wasm32")]
        deep_types_compared();
    }

    fn deep_types_compared() {
        let is_class = |_: &str| false;
        let nested = |levels: usize, of: &str| {
            format!("{}{of}{}", "vector<".repeat(levels), ">".repeat(levels))
        };
        let most = usize::try_from(MAX_DEPTH).expect("small");
        for (levels, alike) in [(most, true), (most + 1, false), (100_000, false)] {
            let (a, b) = (nested(levels, "long"), nested(levels, "Long64_t"));
            assert_eq!(is_same_type(&a, &b, &is_class), alike, "{levels}");
            let spaced = a.replace('>', " >");
            assert!(is_same_type(&a, &spaced, &is_class), "{levels}");
        }
        let many = |of: &str| format!("A<{of}{}>", ",int".repeat(10_000));
        assert!(!is_same_type(&many("long"), &many("Long64_t"), &is_class));
    }

    /// Of the descriptions of a class at one version, the first is compared
    /// with the others through those laid out alike; another version and
    /// another class have their own.
    #[test]
    fn another_layout_is_found_among_those_alike() {
        let class = |class: &str, version, t: &str| {
            let member = StreamerElement::new_stl("f", t, 24, (1, 16));
            StreamerInfo::new_class(9, class, version, vec![member], |_, _| None)
        };
        let set = StreamerSet::new(vec![
            class("A", 1, "vector<long>"),
            class("A", 1, "vector<Long64_t>"),
            class("B", 1, "vector<float>"),
            class("A", 2, "vector<double>"),
            class("A", 1, "vector<float>"),
            class("A", 1, "list<Long64_t>"),
            class("A", 2, "list<double>"),
            // A third layout: the first other one is the one said.
            class("A", 1, "vector<short>"),
        ]);
        let other = Some(4);
        assert_eq!(
            set.other_layouts(),
            [other, other, None, None, other, other, None, other]
        );
        let has: Vec<bool> = set.iter().map(|i| set.has_other_layout(i)).collect();
        assert_eq!(has, [true, true, false, false, true, true, false, true]);
        assert!(set.has_two_layouts());
        let infos: Vec<_> = set.iter().cloned().collect();
        assert!(infos.iter().all(|i| set.holds(i)));
        // Another like it is not it.
        assert!(!set.holds(&StreamerInfo::clone(&infos[0])));
        let alike = StreamerSet::from_arcs(infos[..3].to_vec());
        assert!(!alike.has_two_layouts());
    }

    /// A `TList` of version 4, as Geant4's g4tools writes the
    /// `StreamerInfo` list, has an option after each entry too: only its
    /// long form came with version 5.
    #[test]
    fn version_4_lists_have_options() {
        let infos = [
            StreamerInfo::new_class(9, "A", 1, vec![], |_, _| None),
            StreamerInfo::new_class(9, "B", 2, vec![], |_, _| None),
        ];
        let refs: Vec<&StreamerInfo> = infos.iter().collect();
        let origin = 60;
        let mut bytes = encode_list(&refs, origin).expect("encode");
        bytes[4..6].copy_from_slice(&4_i16.to_be_bytes());
        let (read, diagnostics) = decode_list(&bytes, origin).expect("decode");
        let names: Vec<_> = read.iter().map(StreamerInfo::class_name).collect();
        assert_eq!(names, ["A", "B"]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    /// A base's element says the checksum the class's was computed with
    /// (`fBaseCheckSum`, in `fMaxIndex[1]`), and keeps it through
    /// `storing` and a round trip. A base that says 0 says none (no file
    /// at hand has one: this stands for an older ROOT's), and an element of
    /// version 2 has no `fBaseVersion`.
    #[test]
    fn bases_say_their_checksums() {
        let class = |sum: Option<u32>| {
            let elements = vec![
                StreamerElement::new_base("Base", 2, ""),
                StreamerElement::new_scalar("fB", Scalar::F32),
            ];
            let stored = elements.clone();
            StreamerInfo::new_class(9, "Derived", 1, elements, move |name, version| {
                (name == "Base" && version == 2).then_some(sum).flatten()
            })
            .storing(stored)
        };
        let round_trip = |info: &StreamerInfo| {
            let bytes = encode_list(&[info], 60).expect("encode");
            let (read, diagnostics) = decode_list(&bytes, 60).expect("decode");
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            read.into_iter().next().expect("one")
        };
        let said = class(Some(0x7399_2b7b));
        assert_eq!(said.elements()[0].base_checksum(), Some(0x7399_2b7b));
        assert_eq!(said.elements()[1].base_checksum(), None);
        let read = round_trip(&said);
        assert_eq!(read, said);
        assert_eq!(read.elements()[0].base_checksum(), Some(0x7399_2b7b));
        assert_eq!(read.elements()[0].kind(), &ElementKind::Base { version: 2 });
        assert_eq!(class(None).elements()[0].base_checksum(), None);
        let mut zero = class(Some(0x7399_2b7b));
        zero.elements[0].max_index[1] = 0;
        assert_eq!(round_trip(&zero).elements()[0].base_checksum(), None);
        let mut old = class(Some(0x7399_2b7b));
        old.elements[0].version = 2;
        let read = round_trip(&old);
        assert_eq!(read.elements()[0].base_checksum(), Some(0x7399_2b7b));
        assert_eq!(read.elements()[0].kind(), &ElementKind::Base { version: 0 });
    }

    /// Two object members are laid out alike when of the same class: a
    /// `kObject` member as a `kAny` one, not as one of another class.
    #[test]
    fn members_are_alike_by_kind_and_type() {
        let info =
            |el: StreamerElement| StreamerInfo::new_class(9, "Holder", 1, vec![el], |_, _| None);
        let is_class = |_: &str| true;
        let object = info(StreamerElement::new_object("fX", "Hit", 8, true));
        let any = info(StreamerElement::new_object("fX", "Hit", 8, false));
        let other = info(StreamerElement::new_object("fX", "Other", 8, true));
        assert!(object.is_laid_out_as(&object, &is_class));
        assert!(object.is_laid_out_as(&any, &is_class));
        assert!(!object.is_laid_out_as(&other, &is_class));
    }

    /// The items of a collection of a name rhizoid does not know, that the
    /// description stores as a number (`fCtype`), are that number; a known
    /// name is read as named, whatever `fCtype` says.
    #[test]
    fn items_stored_as_numbers_are_those_numbers() {
        let read = |t: &str, ctype| StreamerElement::new_stl("f", t, 24, (1, ctype)).read_type();
        for (ctype, number) in [
            (1, "char"),
            (2, "short"),
            (3, "int"),
            (4, "Long64_t"),
            (16, "Long64_t"),
            (11, "unsigned char"),
            (12, "unsigned short"),
            (13, "unsigned int"),
            (14, "ULong64_t"),
            (17, "ULong64_t"),
        ] {
            assert_eq!(
                read("vector<ns::E>", ctype),
                format!("vector<{number}>"),
                "{ctype}"
            );
        }
        assert_eq!(read("vector<ns::E>", 61), "vector<ns::E>");
        for known in [
            "vector<float>",
            "vector<Hit*>",
            "vector<string>",
            "vector<vector<E> >",
        ] {
            assert_eq!(read(known, 3), known);
        }
    }

    /// An object member with an array length of 2 or more is an array of
    /// them; of 1, the object alone.
    #[test]
    fn arrays_of_objects_start_at_two() {
        let objects = |len: i32| {
            let mut e =
                StreamerElement::blank(ElementClass::Object, 2, "fV", 61, 40 * len, "TVector3");
            e.array_length = len;
            e.array_dim = 1;
            e.max_index[0] = len;
            e.done().kind().clone()
        };
        assert!(
            matches!(objects(2), ElementKind::Array { len: 2, .. }),
            "{:?}",
            objects(2)
        );
        assert_eq!(objects(1), ElementKind::Object);
    }

    /// A member's type says the length of its array, or what counts it.
    #[test]
    fn full_types_say_their_length() {
        assert_eq!(
            StreamerElement::new_scalar("fX", Scalar::I32).full_type(),
            "int"
        );
        let fixed = |n| StreamerElement::new_fixed_array("fX", Scalar::I32, n).full_type();
        assert_eq!(fixed(3), "int[3]");
        assert_eq!(fixed(2), "int[2]");
        assert_eq!(fixed(1), "int");
        let counted = StreamerElement::new_var_array("fX", Scalar::I32, "fN", "Holder", 1);
        assert_eq!(counted.full_type(), "int*[fN]");
    }

    /// Those ROOT 6.40 writes before the pairs of a collection.
    #[test]
    fn pairs_have_their_checksums() {
        assert_eq!(pair_checksum("double", "double"), Some(0x00D7_BED2));
        assert_eq!(pair_checksum("int", "float"), Some(0x6903_2978));
        assert_eq!(pair_checksum("int", "string"), Some(0x24ED_66BA));
        assert_eq!(pair_checksum("int", "Hit"), None);
    }

    #[test]
    fn ranges_follow_get_range() {
        assert_eq!(Packing::from_title("no range", false), Packing::None);
        assert_eq!(Packing::from_title("no range", true), Packing::Bits(12));
        assert_eq!(Packing::from_title("[0,0,10]", false), Packing::Bits(10));
        assert_eq!(Packing::from_title("[0,0,20]", false), Packing::None);
        // Without a range, below 15 bits only (`GetRange`'s `nbits < 15`).
        assert_eq!(Packing::from_title("[0,0,14]", false), Packing::Bits(14));
        assert_eq!(Packing::from_title("[0,0,15]", false), Packing::None);
        match Packing::from_title("energy [0, 100, 16]", false) {
            Packing::Range { min, max, factor } => {
                assert_eq!((min, max), (0.0, 100.0));
                assert!((factor - 655.36).abs() < 1e-9);
            }
            p => unreachable!("{p:?}"),
        }
        // A dimension bracket first, then the range.
        assert!(matches!(
            Packing::from_title("[3][-pi,pi]", false),
            Packing::Range { min, .. } if (min + core::f64::consts::PI).abs() < 1e-12
        ));
        assert_eq!(parse_bound("2*pi/4"), Some(core::f64::consts::PI / 2.0));
        assert_eq!(parse_bound("-pi"), Some(-core::f64::consts::PI));
        assert_eq!(parse_bound("pi2"), None);
        // An empty range is no range: a bit count, with no factor.
        assert_eq!(Packing::from_title("[1,1,10]", false), Packing::Bits(10));
        assert_eq!(parse_range("[3][0,1,8]"), Some((0.0, 1.0, 8)));
        assert_eq!(parse_range("[3][4]"), None);
    }

    fn element(class: ElementClass, code: i32, name: &str, type_name: &str) -> StreamerElement {
        StreamerElement::blank(class, 4, name, code, 0, type_name).done()
    }

    /// Of two layouts of a class at one version, an object is read with
    /// the one of its checksum, and is refused if nothing says one of them.
    #[test]
    fn layouts_are_told_apart_by_their_checksums() {
        let track = |version, members: Vec<StreamerElement>| {
            StreamerInfo::new_class(9, "Track", version, members, |_, _| None)
        };
        let scalars = |members: &[(&str, Scalar)]| {
            members
                .iter()
                .map(|&(name, s)| StreamerElement::new_scalar(name, s))
                .collect()
        };
        let one = track(2, scalars(&[("fId", Scalar::I32), ("fPt", Scalar::F32)]));
        let two = track(2, scalars(&[("fPt", Scalar::F64), ("fId", Scalar::I32)]));
        let (a, b) = (one.checksum(), two.checksum());
        assert_ne!(a, b);
        let set = StreamerSet::new(vec![one.clone(), two, track(3, Vec::new())]);
        let read = |version, said, fallback| {
            read_with(&[&set], "Track", version, said, fallback)
                .map(|i| i.map(|i| (i.class_version(), i.checksum())))
        };
        let exact = |version, said| read(version, said, Fallback::Exact);
        assert_eq!(exact(2, Said::Object(a)).expect("one"), Some((2, a)));
        assert_eq!(exact(2, Said::Branch(b)).expect("two"), Some((2, b)));
        assert_eq!(exact(2, Said::Base(b)).expect("two"), Some((2, b)));
        // Of any version: an object of a class without a ClassDef says 0.
        assert_eq!(exact(0, Said::Object(b)).expect("two"), Some((2, b)));
        assert_eq!(
            exact(3, Said::Nothing).expect("one layout").map(|i| i.0),
            Some(3)
        );
        assert_eq!(exact(4, Said::Nothing).expect("none"), None);
        assert_eq!(
            read(4, Said::Nothing, Fallback::Newest)
                .expect("newest")
                .map(|i| i.0),
            Some(3)
        );
        let message = |said| exact(2, said).expect_err("two layouts").to_string();
        let refused = |says: &str| {
            format!(
                "class Track version 2 is described with two layouts (checksums {a:#010x} and \
                 {b:#010x}), with `fId: int` in one and `fPt: double` in the other, and {says}, \
                 so rhizoid cannot tell which this object was written with: it is not read, as \
                 with the wrong layout its values would be wrong; ROOT reads it right only with \
                 the dictionary of the class as it was written"
            )
        };
        assert_eq!(message(Said::Nothing), refused("nothing says which"));
        assert_eq!(
            message(Said::Object(7)),
            refused("the object says checksum 0x00000007, which is neither")
        );
        assert_eq!(
            message(Said::Branch(7)),
            refused("its branch says checksum 0x00000007, which is neither")
        );
        assert_eq!(
            message(Said::Base(7)),
            refused(
                "the description of the class it is a base of says checksum 0x00000007, which \
                 is neither"
            )
        );
        assert_eq!(
            exact(2, Said::Nothing).expect_err("two").kind(),
            ErrorKind::Unsupported
        );
        let own =
            |set: &StreamerSet, i: usize| set.iter().nth(i).map(Arc::clone).expect("a description");
        assert!(set.has_other_layout(&own(&set, 0)));
        assert!(set.has_other_layout(&own(&set, 1)));
        assert!(!set.has_other_layout(&own(&set, 2)));
        // Not of a description the set does not hold.
        assert!(!set.has_other_layout(&one));

        // Descriptions of the same bytes are one layout, read with the
        // first: copies, as of a checksum computed otherwise, of a member
        // renamed, of an enum named otherwise.
        let mut same = one.clone();
        same.checksum ^= 1;
        let renamed = track(
            2,
            scalars(&[("fNumber", Scalar::I32), ("fPt", Scalar::F32)]),
        );
        let enumerated = |name| {
            let color = StreamerElement::blank(ElementClass::BasicType, 4, "fColor", 3, 4, name);
            track(2, vec![color.done()])
        };
        for (first, other) in [
            (one.clone(), one.clone()),
            (one.clone(), same),
            (one.clone(), renamed),
            (enumerated("Color"), enumerated("Shade")),
        ] {
            let sum = first.checksum();
            let twins = StreamerSet::new(vec![first, other]);
            let found = read_with(&[&twins], "Track", 2, Said::Nothing, Fallback::Exact)
                .expect("one layout")
                .map(|i| i.checksum());
            assert_eq!(found, Some(sum));
            assert!(!twins.has_other_layout(&own(&twins, 0)));
        }

        // Another layout at another version only is no other layout.
        let versions = StreamerSet::new(vec![
            one.clone(),
            track(3, scalars(&[("fPt", Scalar::F64)])),
        ]);
        assert!(!versions.has_other_layout(&own(&versions, 0)));
        assert!(!versions.has_other_layout(&own(&versions, 1)));
    }

    /// `Bool_t` members stored as `kUChar` report `kBool`, as ROOT does.
    #[test]
    fn bools_stored_as_uchar_report_kbool() {
        let basic = |code, t| element(ElementClass::BasicType, code, "b", t).type_code();
        assert_eq!(basic(11, "Bool_t"), 18);
        assert_eq!(basic(11, "bool"), 18);
        assert_eq!(basic(11, "UChar_t"), 11);
        assert_eq!(basic(1, "Bool_t"), 1);
    }

    /// An STL element named as its type is a base: a class deriving from a
    /// collection.
    #[test]
    fn collections_named_as_their_type_are_bases() {
        let stl = |name, t| element(ElementClass::Stl, 300, name, t).is_base();
        assert!(stl("vector<int>", "vector<int>"));
        assert!(stl("vector<int>", "std::vector<int>"));
        assert!(!stl("fV", "vector<int>"));
        assert!(element(ElementClass::Base, 0, "TObject", "BASE").is_base());
        assert!(!element(ElementClass::Object, 61, "TObject", "TObject").is_base());
    }

    /// Collections are hashed without `std::`, `long long` as `Long64_t`,
    /// and ROOT's names of C++ types as what they stand for, whatever the
    /// element's class; as ROOT 6.42 resolves each.
    #[test]
    fn checksums_hash_collections_as_root_names_them() {
        let name = |class, t| element(class, 62, "m", t).checksum_type_name();
        assert_eq!(
            name(ElementClass::ObjectAny, "std::vector<long long>"),
            "vector<Long64_t>"
        );
        assert_eq!(
            name(ElementClass::Stl, "std::pair<unsigned long long,int>"),
            "pair<ULong64_t,int>"
        );
        assert_eq!(
            name(ElementClass::ObjectAny, "std::bitset<8>"),
            "std::bitset<8>"
        );
        for (types, resolved) in [
            ("Bool_t", "bool"),
            ("Char_t Text_t", "char"),
            ("UChar_t Byte_t", "unsigned char"),
            (
                "Short_t Version_t Font_t Style_t Marker_t Width_t Color_t SCoord_t",
                "short",
            ),
            ("UShort_t", "unsigned short"),
            ("Int_t Seek_t Ssiz_t", "int"),
            ("UInt_t", "unsigned int"),
            ("Long_t", "long"),
            ("ULong_t", "unsigned long"),
            ("Float_t Real_t Angle_t Size_t", "float"),
            ("Double_t Axis_t Stat_t Coord_t", "double"),
            ("LongDouble_t", "long double"),
            ("Option_t", "const char"),
            ("Long64_t", "Long64_t"),
            ("ULong64_t", "ULong64_t"),
            ("Double32_t", "Double32_t"),
            ("Float16_t", "Float16_t"),
        ] {
            for t in types.split(' ') {
                assert_eq!(name(ElementClass::BasicType, t), resolved, "{t}");
            }
        }
        for (t, resolved) in [
            ("long long", "Long64_t"),
            ("unsigned long long*", "ULong64_t*"),
            ("Int_t*", "int*"),
            ("Foo<Int_t>", "Foo<int>"),
            ("Foo<long long,UInt_t>", "Foo<Long64_t,unsigned int>"),
            ("MyInt_t", "MyInt_t"),
            ("Foo::Int_t", "Foo::Int_t"),
            ("const Option_t*", "const char*"),
            ("Foo<const Option_t*>", "Foo<const char*>"),
            (
                "Foo<Option_t*,const Option_t*>",
                "Foo<const char*,const char*>",
            ),
            ("myconst Option_t", "myconst const char"),
            ("", ""),
        ] {
            assert_eq!(name(ElementClass::ObjectAny, t), resolved, "{t}");
        }
    }

    /// A base whose checksum is not given takes the one the description
    /// says: `RooUniformBinning` of `uproot-issue-350.root`, whose base the
    /// file does not describe.
    #[test]
    fn a_base_s_checksum_is_the_one_the_description_says() {
        let mut base = element(ElementClass::Base, 0, "RooAbsBinning", "BASE");
        base.max_index[1] = 0x74ea_f448;
        let members = [("_xlo", "double"), ("_xhi", "double"), ("_nbins", "int")];
        let mut elements = vec![base];
        for (name, t) in members.into_iter().chain([("_binw", "double")]) {
            let code = if t == "int" { 3 } else { 8 };
            elements.push(element(ElementClass::BasicType, code, name, t));
        }
        let info =
            |elements| StreamerInfo::new_class(9, "RooUniformBinning", 1, elements, |_, _| None);
        assert_eq!(info(elements.clone()).checksum(), 0xe345_f542);
        let given = |sum| info(elements.clone()).compute_checksum(|_, _| Some(sum));
        assert_eq!(given(0x74ea_f448), 0xe345_f542);
        assert_ne!(given(1), 0xe345_f542);
    }

    /// An extra 1 for each enum, and each array of them, but not for a
    /// `const int`: the checksums ROOT 6.42's dictionary has of
    /// `struct CI { const int m; }`, `struct EA { E m[3]; }`,
    /// `struct E1 { E m; }` and `struct CE { const E m; }`, of `enum E`.
    #[test]
    fn enums_are_hashed_as_the_dictionary_does() {
        let sum = |class, code, t: &str, dim: Option<i32>| {
            let mut m = element(ElementClass::BasicType, code, "m", t);
            if let Some(len) = dim {
                (m.array_dim, m.array_length, m.max_index[0]) = (1, len, len);
            }
            StreamerInfo::new_class(9, class, 1, vec![m], |_, _| None).checksum()
        };
        assert_eq!(sum("CI", 3, "const int", None), 0x0127_0efb);
        assert_eq!(sum("EA", 23, "E", Some(3)), 0x0000_5ad2);
        assert_eq!(sum("E1", 3, "E", None), 0x0000_1c95);
        assert_eq!(sum("CE", 3, "const E", None), 0x0056_8b2a);
    }

    /// How members are read, by element class and type code.
    #[test]
    fn elements_are_classified_as_root_streams_them() {
        let kind = |class, code, t| element(class, code, "m", t).kind().clone();
        assert_eq!(
            kind(ElementClass::Stl, 300, "string"),
            ElementKind::StdString
        );
        assert_eq!(
            kind(ElementClass::Stl, 365, "std::basic_string<char>"),
            ElementKind::StdString
        );
        assert_eq!(
            kind(ElementClass::Stl, 300, "std::vector<int>"),
            ElementKind::Stl {
                container: "vector".to_owned(),
                value_type: "int".to_owned()
            }
        );
        assert_eq!(
            kind(ElementClass::Stl, 300, "bitset"),
            ElementKind::Unsupported(300)
        );
        // Brackets the wrong way round do not make a collection.
        assert_eq!(
            kind(ElementClass::Stl, 300, "vector>int<"),
            ElementKind::Unsupported(300)
        );
        // A basic code with an array length: a fixed array past one value.
        for (len, expected) in [
            (0, ElementKind::Scalar(Scalar::I32)),
            (1, ElementKind::Scalar(Scalar::I32)),
            (
                3,
                ElementKind::FixedArray {
                    scalar: Scalar::I32,
                    len: 3,
                },
            ),
        ] {
            let mut e = StreamerElement::blank(ElementClass::BasicType, 4, "m", 3, 4, "int");
            e.array_length = len;
            assert_eq!(e.done().kind(), &expected, "length {len}");
        }
        // A `//[fN]` array needs its counter.
        let mut e = StreamerElement::blank(ElementClass::BasicPointer, 4, "m", 43, 4, "int*");
        assert_eq!(e.clone().done().kind(), &ElementKind::Unsupported(43));
        e.count_name = "fN".to_owned();
        assert_eq!(
            e.done().kind(),
            &ElementKind::VarArray {
                scalar: Scalar::I32,
                count: "fN".to_owned()
            }
        );
    }

    /// Sizes in memory, as ROOT describes them.
    #[test]
    fn elements_have_their_size() {
        assert_eq!(StreamerElement::new_scalar("x", Scalar::I32).size(), 4);
        assert_eq!(
            StreamerElement::new_fixed_array("p", Scalar::F64, 3).size(),
            24
        );
        assert_eq!(
            StreamerElement::new_object("o", "TNamed", 40, true).size(),
            40
        );
    }

    /// The counter of a `//[fN]` array opens the comment, after spaces and
    /// `*`.
    #[test]
    fn counters_open_the_comment() {
        assert_eq!(counter_of("[fN] momenta"), Some("fN"));
        assert_eq!(counter_of("  *[n]"), Some("n"));
        assert_eq!(counter_of("momenta [fN]"), None);
        assert_eq!(counter_of(""), None);
    }

    /// The built-in descriptions are in the format ROOT 6.42 writes
    /// (`TStreamerInfo` version 10), and the listing
    /// shows each member with its comment.
    #[test]
    fn builtin_descriptions_are_root_6_s_and_list_their_members() {
        let named = crate::streamer::builtin().latest("TNamed").expect("TNamed");
        assert_eq!(named.format_version(), 10);
        let listing = named.to_string();
        assert!(
            listing.starts_with("TNamed (version 1, checksum 0x"),
            "{listing}"
        );
        assert!(listing.contains("fName"), "{listing}");
        assert!(listing.contains("  // object identifier"), "{listing}");
    }

    /// Appending needs a list with a byte count.
    #[test]
    fn descriptions_are_appended_only_to_counted_lists() {
        let named = crate::streamer::builtin().latest("TNamed").expect("TNamed");
        let mut w = WBuffer::new();
        w.write_u32(12);
        w.write_zeros(12);
        let e = append_to_list(&w.into_inner(), &[named.as_ref()], 0).expect_err("no count");
        assert_eq!(e.kind(), ErrorKind::Malformed);
    }

    /// Every C++ and ROOT spelling of a scalar type.
    #[test]
    fn type_names_map_to_scalars() {
        let table: [(&[&str], Scalar); 13] = [
            (&["bool", "Bool_t"], Scalar::Bool),
            (&["char", "Char_t", "signed char", "int8_t"], Scalar::I8),
            (&["unsigned char", "UChar_t", "uint8_t"], Scalar::U8),
            (&["short", "Short_t", "int16_t"], Scalar::I16),
            (&["unsigned short", "UShort_t", "uint16_t"], Scalar::U16),
            (&["int", "Int_t", "int32_t"], Scalar::I32),
            (
                &["unsigned int", "unsigned", "UInt_t", "uint32_t"],
                Scalar::U32,
            ),
            (
                &["long", "Long_t", "long long", "Long64_t", "int64_t"],
                Scalar::I64,
            ),
            (
                &[
                    "unsigned long",
                    "ULong_t",
                    "unsigned long long",
                    "ULong64_t",
                    "uint64_t",
                ],
                Scalar::U64,
            ),
            (&["float", "Float_t"], Scalar::F32),
            (&["double", "Double_t"], Scalar::F64),
            (&["Double32_t"], Scalar::Double32(Packing::None)),
            (&["Float16_t"], Scalar::Float16(Packing::Bits(12))),
        ];
        for (names, scalar) in table {
            for name in names {
                assert_eq!(Scalar::from_type_name(name), Some(scalar), "{name}");
            }
        }
        assert_eq!(Scalar::from_type_name("TString"), None);
    }

    /// A member may name a vector of `ROOT::Math` without its default
    /// coordinate system, and a class with spaces before its `>`s: the
    /// description, named with it and without them, is that class's.
    #[test]
    fn classes_are_found_by_their_short_names() {
        let full = "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<Double32_t>,\
                    ROOT::Math::DefaultCoordinateSystemTag>";
        let info = StreamerInfo::new_class(9, full, 1, Vec::new(), |_, _| None);
        let set = StreamerSet::new(vec![info]);
        for name in [
            full,
            "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<Double32_t> >",
            "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<Double32_t>>",
        ] {
            assert!(set.get(name, 1).is_some(), "{name}");
            assert!(set.latest(name).is_some(), "{name}");
        }
        assert!(
            set.get(
                "ROOT::Math::PositionVector3D<ROOT::Math::Cartesian3D<double> >",
                1
            )
            .is_none()
        );
        assert!(
            set.get(
                "ROOT::Math::DisplacementVector3D<ROOT::Math::Cartesian3D<Double32_t> >",
                1
            )
            .is_none()
        );
    }

    /// An `int` named as a class is an enum, alone or in a fixed array, as
    /// are the items of a collection stored as `int`s; an `int`, another
    /// number named as a class, or a collection of objects is not.
    #[test]
    fn enums_are_ints_named_as_classes() {
        let named = |mut e: StreamerElement, t: &str| {
            t.clone_into(&mut e.type_name);
            e
        };
        let elements = vec![
            named(
                StreamerElement::new_scalar("fType", Scalar::I32),
                "reco::Muon::TrackType",
            ),
            named(
                StreamerElement::new_fixed_array("fKinds", Scalar::I32, 3),
                "ns::Kind",
            ),
            StreamerElement::new_scalar("fN", Scalar::I32),
            named(StreamerElement::new_scalar("fX", Scalar::F32), "ns::Real"),
            StreamerElement::new_stl("fInts", "vector<int>", 24, (1, 3)),
            StreamerElement::new_stl("fThings", "vector<Thing>", 24, (1, 61)),
        ];
        let info = StreamerInfo::new_class(9, "Muon", 1, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        assert!(set.is_enum("reco::Muon::TrackType"));
        assert!(set.is_enum("ns::Kind"));
        for not in ["int", "ns::Real", "Thing"] {
            assert!(!set.is_enum(not), "{not}");
        }
    }

    /// A collection reads as the file names it, but items stored as numbers
    /// (an enum, `fCtype`) read as those numbers.
    #[test]
    fn collections_are_read_as_their_items_are() {
        let read = |t: &str, ctype| StreamerElement::new_stl("f", t, 24, (1, ctype)).read_type();
        assert_eq!(read("std::vector<Thing>", 61), "std::vector<Thing>");
        assert_eq!(read("vector<ns::Kind>", 3), "vector<int>");
    }

    /// A `TStreamerLoop` is a loop only with a counter and no array length
    /// past 1: else it is a member rhizoid does not read.
    #[test]
    fn loops_need_a_counter_and_no_length() {
        let counted = StreamerElement::new_loop("fItems", "Item", "fN");
        assert_eq!(
            counted.kind(),
            &ElementKind::Loop {
                count: "fN".to_owned()
            }
        );
        let uncounted = StreamerElement::new_loop("fItems", "Item", "");
        assert_eq!(uncounted.kind(), &ElementKind::Unsupported(501));
        let mut arrayed = StreamerElement::new_loop("fItems", "Item", "fN");
        arrayed.array_length = 2;
        let arrayed = arrayed.done();
        assert_eq!(arrayed.kind(), &ElementKind::Unsupported(501));
    }

    /// The description stored for one hashed otherwise keeps the checksum
    /// of each of its bases, found by name among the bases.
    #[test]
    fn bases_stored_keep_their_own_checksums() {
        let bases = vec![
            StreamerElement::new_base("A", 1, ""),
            StreamerElement::new_base("B", 1, ""),
        ];
        let sums = |name: &str, _| match name {
            "A" => Some(11),
            "B" => Some(22),
            _ => None,
        };
        let info = StreamerInfo::new_class(9, "Derived", 1, bases, sums)
            .storing(vec![StreamerElement::new_base("B", 1, "")]);
        assert_eq!(info.elements().len(), 1);
        assert_eq!(info.elements()[0].base_checksum(), Some(22));
    }

    /// Pointers to objects of two classes are laid out otherwise.
    #[test]
    fn pointers_to_other_classes_differ() {
        let holder = |class: &str| {
            StreamerInfo::new_class(
                9,
                "Holder",
                1,
                vec![StreamerElement::new_pointer("fP", class, false)],
                |_, _| None,
            )
        };
        let (alpha, beta) = (holder("Alpha"), holder("Beta"));
        let differ = alpha
            .first_difference(&beta, &|_| true)
            .map(|(a, b)| (a.map(StreamerElement::name), b.map(StreamerElement::name)));
        assert_eq!(differ, Some((Some("fP"), Some("fP"))));
        assert!(
            alpha
                .first_difference(&holder("Alpha"), &|_| true)
                .is_none()
        );
    }

    /// A member of a base another description has, which this one does
    /// not derive from, is found; members alone, on both sides, are not
    /// bases written as members.
    #[test]
    fn members_of_a_base_not_derived_from_are_found() {
        let ours = StreamerInfo::new_class(
            9,
            "Derived",
            1,
            vec![
                StreamerElement::new_base("Other", 1, ""),
                StreamerElement::new_scalar("fX", Scalar::I32),
            ],
            |_, _| None,
        );
        let theirs = StreamerInfo::new_class(
            9,
            "Derived",
            1,
            vec![StreamerElement::new_base("Parent", 1, "")],
            |_, _| None,
        );
        let found = ours
            .base_as_members(&theirs, &|_, _| true)
            .map(|(el, base)| (el.name(), base));
        assert_eq!(found, Some(("fX", "Parent")));
        let plain = |member: &str| {
            StreamerInfo::new_class(
                9,
                "Plain",
                1,
                vec![StreamerElement::new_scalar(member, Scalar::I32)],
                |_, _| None,
            )
        };
        let (ours, theirs) = (plain("fX"), plain("fY"));
        let found = ours
            .base_as_members(&theirs, &|_, _| true)
            .map(|(el, base)| (el.name(), base));
        assert_eq!(found, None);
    }

    /// Two descriptions of a class at one version whose member is of two
    /// other types are two layouts when one of the types is a class the set
    /// describes: it is not an enum, stored as an `int` like another.
    #[test]
    fn a_member_of_a_class_the_set_describes_is_no_enum() {
        let holder = |class: &str| {
            StreamerInfo::new_class(
                9,
                "Holder",
                1,
                vec![StreamerElement::new_object("fE", class, 8, false)],
                |_, _| None,
            )
        };
        let gizmo = StreamerInfo::new_class(
            9,
            "Gizmo",
            1,
            vec![StreamerElement::new_scalar("fN", Scalar::I32)],
            |_, _| None,
        );
        let set = StreamerSet::new(vec![holder("Gizmo"), holder("Widget"), gizmo]);
        assert!(set.has_two_layouts());
        // Neither described: both are taken to be enums, of one layout.
        let set = StreamerSet::new(vec![holder("Gadget"), holder("Widget")]);
        assert!(!set.has_two_layouts());
    }
}
