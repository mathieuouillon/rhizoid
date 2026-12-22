//! Writing `RNTuple`s: [`RNTupleWriter`].
//!
//! The layout is what ROOT 6.42's `RNTupleWriter` writes for the same
//! fields (format 1.1.0.2, `tests/cross/root_ntuple.C`): the header
//! envelope first; then, cluster by cluster, one `RBlob` holding the
//! cluster's pages, each compressed on its own and followed by its XXH3
//! checksum; at the end, the page list, the attribute sets (see
//! `attributes`), the footer envelope and the anchor (`ROOT::RNTuple`),
//! the only key in the directory.
//!
//! Fields: numbers and `bool` (one column each, split encodings as ROOT
//! chooses them), `std::array<T, N>` (`[T; N]`), `std::vector<T>`
//! (`Vec<T>`, an offset column and the items), `std::string` (offsets and
//! characters), `std::bitset<N>` (`N` bits of one column), `std::atomic<T>`
//! (no column, its number the sub-field `_0`), `std::unique_ptr<T>` (an
//! offset column, as `std::optional<T>`), and the records, variants,
//! maps, sets and tuples of `schema`.

mod attributes;
pub(crate) use attributes::{SetState, set_header};
mod schema;

use core::fmt;
use core::ops::Range;
use std::borrow::Borrow;

use super::format::{AttributeSet, COLLECTION, ClusterGroup, FOOTER, HEADER, LEAF, PAGE_LIST};
use super::pages::kind;
use crate::IfExists;
use crate::class;
use crate::columnar::{Column, FieldType};
use crate::compress::{self, Compression};
use crate::core::error::{Context, Error, Result};
use crate::core::key::KeyHeader;
use crate::element::{Builder, Row, field_columns, named_fields};
use crate::streamer::Scalar;
use crate::tree::write::{Target, first_reaching};

use crate::write::{WritableFile, check_name};

/// The format version written: ROOT 6.42's.
pub(crate) const FORMAT_VERSION: [u16; 4] = [1, 1, 0, 2];
/// The largest key ROOT writes by default (`fMaxKeySize`, 1 GiB); a larger
/// blob is in several keys (see [`format::chunks`](super::format::chunks)).
pub(crate) const MAX_KEY_SIZE: u64 = 0x4000_0000;

fn too_large() -> Error {
    Error::limit_exceeded("RNTuple too large")
}

/// Options for an `RNTuple`.
#[derive(Clone, Debug)]
pub struct RNTupleOptions {
    description: String,
    names: Option<Vec<String>>,
    cluster_bytes: usize,
    page_bytes: usize,
    compression: Option<Compression>,
    if_exists: IfExists,
    max_key_size: u64,
    precisions: Vec<(String, FloatPrecision)>,
}

/// How a `float` field is stored, in fewer bits than its 32: ROOT's
/// reduced-precision column types, which ROOT 6.34 and later read. ROOT
/// also stores `double` fields so, as floats; rhizoid does `float`s only.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum FloatPrecision {
    /// IEEE half precision, 16 bits, rounded to the nearest (`Real16`, as
    /// ROOT's `SetHalfPrecision`).
    Half,
    /// The first `bits` bits of each float, 10 to 31: its sign, exponent,
    /// and as much of its mantissa as fits, cut (`Real32Trunc`, as
    /// `SetTruncated`).
    Truncated {
        /// Bits a value takes.
        bits: u8,
    },
    /// Each float of `min` to `max` as one of `2^bits` evenly spaced values,
    /// `bits` 1 to 32 (`Real32Quant`, as `SetQuantized`). `min` and `max`
    /// are taken as floats; each must be finite as a float, and `min` below
    /// `max`, as ROOT asks. A value outside them is an error when written.
    Quantized {
        /// The least value.
        min: f64,
        /// The greatest value.
        max: f64,
        /// Bits a value takes.
        bits: u8,
    },
}

/// A column's type, its bits and the range of its values, if quantized.
type ColumnOf = (u16, u16, Option<(f64, f64)>);

impl FloatPrecision {
    /// The column type, bits and value range it is stored with.
    fn column(self) -> Result<ColumnOf> {
        let bad = |what: String| Err(Error::invalid_input(what));
        match self {
            // Not split: ROOT 6.42 does not read `SplitReal16`.
            Self::Half => Ok((kind::REAL16, 16, None)),
            Self::Truncated { bits } if (10..=31).contains(&bits) => {
                Ok((kind::REAL32_TRUNC, u16::from(bits), None))
            }
            Self::Truncated { bits } => {
                bad(format!("truncated floats of {bits} bits, not 10 to 31"))
            }
            Self::Quantized { min, max, bits } => {
                if !(1..=32).contains(&bits) {
                    return bad(format!("quantized floats of {bits} bits, not 1 to 32"));
                }
                // As floats, as ROOT takes them.
                let (low, high) = (narrow(min), narrow(max));
                let (min, max) = (f64::from(low), f64::from(high));
                // ROOT checks that the bounds are 0 or normal as doubles,
                // which a subnormal float is: so they must be finite. It
                // would divide by an empty range.
                let fit = |x: f64| x == 0.0 || x.is_normal();
                if !(fit(min) && fit(max) && min < max) {
                    return bad(format!(
                        "quantized floats of {low} to {high}: the bounds must be finite \
                         floats, the first below the second"
                    ));
                }
                Ok((kind::REAL32_QUANT, u16::from(bits), Some((min, max))))
            }
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a float's range, as ROOT takes it"
)]
fn narrow(x: f64) -> f32 {
    x as f32
}

impl Default for RNTupleOptions {
    fn default() -> Self {
        Self {
            description: String::new(),
            names: None,
            cluster_bytes: 64 << 20,
            page_bytes: 1 << 20,
            compression: None,
            if_exists: IfExists::Refuse,
            max_key_size: MAX_KEY_SIZE,
            precisions: Vec::new(),
        }
    }
}

impl RNTupleOptions {
    /// The default options: no description, clusters of 64 MiB, pages of
    /// 1 MiB, the fields named after the row's.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Names the fields, one for each field of the row, in order: what a
    /// tuple row needs, having no field names.
    #[must_use]
    pub fn column_names<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.names = Some(names.into_iter().map(Into::into).collect());
        self
    }

    /// The field names given, taken out.
    pub(crate) fn take_names(&mut self) -> Option<Vec<String>> {
        self.names.take()
    }

    /// What to do about an `RNTuple` of the same name, in an update. The
    /// default is to refuse; see [`TreeOptions::if_exists`](crate::tree::TreeOptions::if_exists).
    #[must_use]
    pub fn if_exists(mut self, what: IfExists) -> Self {
        self.if_exists = what;
        self
    }

    /// Compresses the pages this way. The default is the file's
    /// compression.
    #[must_use]
    pub fn compression(mut self, c: Compression) -> Self {
        self.compression = Some(c);
        self
    }

    /// Sets the description. The default is empty.
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// The uncompressed size of the entries buffered before a cluster is
    /// written. The default is 64 MiB, and at most 512 MiB; memory use is
    /// about this much per `RNTuple` being written.
    #[must_use]
    pub fn cluster_bytes(mut self, bytes: usize) -> Self {
        self.cluster_bytes = bytes.clamp(1, 512 << 20);
        self
    }

    /// The largest uncompressed page. The default is 1 MiB, ROOT's.
    #[must_use]
    pub fn page_bytes(mut self, bytes: usize) -> Self {
        self.page_bytes = bytes.clamp(8, 64 << 20);
        self
    }

    /// Stores the `float` field at `path` in fewer bits (see
    /// [`FloatPrecision`]): a field's path as reads take it, `x`, or
    /// `muons._0.pt` for a member of the items of a collection. A path of
    /// no `float` field is an error when the `RNTuple` is made.
    #[must_use]
    pub fn float_precision(mut self, path: impl Into<String>, precision: FloatPrecision) -> Self {
        let path = path.into();
        self.precisions.retain(|(p, _)| *p != path);
        self.precisions.push((path, precision));
        self
    }

    /// The most bytes a key holds (ROOT's internal
    /// `RNTupleWriteOptionsManip::SetMaxKeySize`): a cluster
    /// larger than this is written in several blobs, and a page or an
    /// envelope larger than this in several keys, as ROOT writes them. It
    /// is at least 1 KiB and at most 1 GiB, the default, ROOT's. An
    /// `RNTuple` being extended keeps its own.
    #[must_use]
    pub fn max_key_size(mut self, bytes: u64) -> Self {
        self.max_key_size = bytes.clamp(1 << 10, MAX_KEY_SIZE);
        self
    }
}

/// A little-endian builder of envelopes, frames and records.
#[derive(Default)]
struct Le(Vec<u8>);

impl Le {
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn string(&mut self, s: &str) -> Result<()> {
        self.u32(u32::try_from(s.len()).map_err(|_| Error::limit_exceeded("string too long"))?);
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }

    /// A record frame: `i64` size (itself included), then the record.
    fn record(&mut self, f: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let start = self.0.len();
        self.i64(0);
        f(self)?;
        self.patch(start, false)
    }

    /// A list frame: `i64` negative size, `u32` count, then the items.
    fn list<T>(
        &mut self,
        items: impl ExactSizeIterator<Item = T>,
        mut f: impl FnMut(&mut Self, T) -> Result<()>,
    ) -> Result<()> {
        let start = self.0.len();
        self.i64(0);
        self.u32(u32::try_from(items.len()).map_err(|_| too_large())?);
        for item in items {
            f(self, item)?;
        }
        self.patch(start, true)
    }

    fn patch(&mut self, start: usize, list: bool) -> Result<()> {
        let size = i64::try_from(self.0.len() - start).map_err(|_| too_large())?;
        let size = if list { -size } else { size };
        self.0[start..start + 8].copy_from_slice(&size.to_le_bytes());
        Ok(())
    }

    /// A locator: `i32` size, `u64` offset.
    fn locator(&mut self, nbytes: u64, offset: u64) -> Result<()> {
        self.i32(i32::try_from(nbytes).map_err(|_| too_large())?);
        self.u64(offset);
        Ok(())
    }

    /// Wraps `body` into an envelope: preamble (type, length), body, XXH3.
    fn envelope(kind: u16, body: &[u8]) -> Vec<u8> {
        let len = body.len() as u64 + 16;
        let mut out = Vec::with_capacity(body.len() + 16);
        out.extend_from_slice(&(u64::from(kind) | len << 16).to_le_bytes());
        out.extend_from_slice(body);
        let checksum = xxhash_rust::xxh3::xxh3_64(&out);
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }
}

#[derive(Clone, Debug)]
struct FieldSpec {
    parent: u32,
    role: u16,
    name: String,
    type_name: String,
    repetition: u64,
    /// For a record of a class: its version and its checksum.
    class: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug)]
struct ColumnSpec {
    kind: u16,
    bits: u16,
    /// Of quantized floats: their least and greatest value.
    range: Option<(f64, f64)>,
    field: u32,
    /// Elements written in earlier clusters.
    written: u64,
}

#[derive(Clone, Copy, Debug)]
struct PageRecord {
    elements: u32,
    nbytes: u64,
    offset: u64,
}

#[derive(Debug)]
struct ClusterRecord {
    first_entry: u64,
    entries: u64,
    /// Per column: its pages and the index of its first element.
    columns: Vec<(Vec<PageRecord>, u64)>,
}

use crate::write::EnvelopeRecord as Written;

/// The column type ROOT 6.42 writes for a value, and its bits.
fn column_kind(s: Scalar) -> (u16, u16) {
    match s {
        Scalar::Bool => (kind::BIT, 1),
        Scalar::I8 => (kind::INT8, 8),
        Scalar::U8 => (kind::UINT8, 8),
        Scalar::I16 => (kind::SPLIT_INT16, 16),
        Scalar::U16 => (kind::SPLIT_UINT16, 16),
        Scalar::I32 => (kind::SPLIT_INT32, 32),
        Scalar::U32 => (kind::SPLIT_UINT32, 32),
        Scalar::I64 => (kind::SPLIT_INT64, 64),
        Scalar::U64 => (kind::SPLIT_UINT64, 64),
        Scalar::F32 => (kind::SPLIT_REAL32, 32),
        _ => (kind::SPLIT_REAL64, 64),
    }
}

/// The C++ type ROOT names a value with.
fn type_name(s: Scalar) -> &'static str {
    match s {
        Scalar::Bool => "bool",
        Scalar::I8 => "std::int8_t",
        Scalar::U8 => "std::uint8_t",
        Scalar::I16 => "std::int16_t",
        Scalar::U16 => "std::uint16_t",
        Scalar::I32 => "std::int32_t",
        Scalar::U32 => "std::uint32_t",
        Scalar::I64 => "std::int64_t",
        Scalar::U64 => "std::uint64_t",
        Scalar::F32 => "float",
        _ => "double",
    }
}

/// The bytes an element of column `c` takes in memory, as it is filled:
/// reduced-precision floats are floats.
fn memory_width(c: &ColumnSpec) -> usize {
    match c.kind {
        kind::REAL16 | kind::REAL32_TRUNC | kind::REAL32_QUANT => 4,
        _ => usize::from(c.bits.div_ceil(8)).max(1),
    }
}

/// The page of the floats `le` of a reduced-precision column, or `None`
/// for another column.
fn encode_reduced(c: &ColumnSpec, le: &[u8]) -> Option<Result<Vec<u8>>> {
    let floats = le.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b));
    Some(Ok(match c.kind {
        kind::REAL16 => floats.flat_map(|x| f32_to_half(x).to_le_bytes()).collect(),
        kind::REAL32_TRUNC => {
            let shift = 32 - u32::from(c.bits);
            pack_bits(floats.map(|x| u64::from(x.to_bits() >> shift)), c.bits)
        }
        kind::REAL32_QUANT => {
            let (min, max) = c.range?;
            let steps = f64::from(u32::try_from((1_u64 << c.bits) - 1).unwrap_or(u32::MAX));
            let scale = steps / (max - min);
            let mut q = Vec::with_capacity(le.len() / 4);
            for x in floats {
                let x = f64::from(x);
                if !(min <= x && x <= max) {
                    return Some(Err(Error::invalid_input(format!(
                        "{x} is outside the quantized range {min} to {max}"
                    ))));
                }
                // ROOT's rounding: half up.
                q.push(quantized(0.5 + (x - min) * scale));
            }
            pack_bits(q.into_iter(), c.bits)
        }
        _ => return None,
    }))
}

/// A quantized value, of 0 to `2^bits - 1`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a value of the quantized range, in it"
)]
fn quantized(x: f64) -> u64 {
    x as u64
}

/// Values of `bits` bits each, packed from the lowest bit of the first
/// byte, little-endian.
fn pack_bits(values: impl Iterator<Item = u64>, bits: u16) -> Vec<u8> {
    let width = usize::from(bits);
    let mut out = Vec::new();
    let (mut acc, mut held) = (0_u128, 0_usize);
    for v in values {
        acc |= u128::from(v & ((1_u64 << width) - 1)) << held;
        held += width;
        while held >= 8 {
            out.push(u8::try_from(acc & 0xFF).unwrap_or_default());
            acc >>= 8;
            held -= 8;
        }
    }
    if held > 0 {
        out.push(u8::try_from(acc & 0xFF).unwrap_or_default());
    }
    out
}

/// IEEE single to half precision, rounded to the nearest, ties to even,
/// as ROOT's `FloatToHalf`: too large is infinite.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the bits of a half, each shifted into 16"
)]
fn f32_to_half(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let abs = bits & 0x7FFF_FFFF;
    let rounded =
        |v: u16, guard: u32, sticky: bool| v + u16::from(guard == 1 && (sticky || v & 1 == 1));
    if abs >= 0x7F80_0000 {
        let nan = if abs > 0x7F80_0000 {
            // Quiet: bit 9 set, the payload's other top bits kept.
            0x200 | ((abs >> 13) & 0x1FF) as u16
        } else {
            0
        };
        return sign | 0x7C00 | nan;
    }
    if abs >= 0x4780_0000 {
        return sign | 0x7C00;
    }
    if abs >= 0x3880_0000 {
        let v = sign | ((((abs >> 23) - 112) << 10) as u16) | (((abs >> 13) & 0x3FF) as u16);
        return rounded(v, (abs >> 12) & 1, abs & 0xFFF != 0);
    }
    if abs >= 0x3300_0000 {
        let i = 125 - (abs >> 23);
        let m = (abs & 0x7F_FFFF) | 0x80_0000;
        return rounded(
            sign | ((m >> (i + 1)) as u16),
            (m >> i) & 1,
            m & ((1 << i) - 1) != 0,
        );
    }
    sign
}

/// The page bytes of `n` elements of `width` bytes, little-endian in
/// `le`, encoded for column `kind`.
fn encode_page(kind: u16, width: usize, le: &[u8]) -> Vec<u8> {
    let n = le.len().checked_div(width).unwrap_or(0);
    match kind {
        kind::BIT => {
            let mut out = vec![0u8; n.div_ceil(8)];
            for (i, &b) in le.iter().enumerate() {
                if b != 0 {
                    out[i / 8] |= 1 << (i % 8);
                }
            }
            out
        }
        // A switch is stored as it is: its index, then its tag.
        kind::INT8 | kind::UINT8 | kind::CHAR | kind::SWITCH => le.to_vec(),
        kind::SPLIT_INT16 => planes(&zigzag16(le)),
        kind::SPLIT_INT32 => planes(&zigzag32(le)),
        kind::SPLIT_INT64 => planes(&zigzag64(le)),
        kind::SPLIT_INDEX64 => {
            // Delta-encoded within the page.
            let ends = le.as_chunks::<8>().0;
            let mut steps = Vec::with_capacity(ends.len());
            let mut prev = 0u64;
            for e in ends {
                let v = u64::from_le_bytes(*e);
                steps.push(v.wrapping_sub(prev).to_le_bytes());
                prev = v;
            }
            planes(&steps)
        }
        _ => match width {
            2 => planes(le.as_chunks::<2>().0),
            4 => planes(le.as_chunks::<4>().0),
            _ => planes(le.as_chunks::<8>().0),
        },
    }
}

/// The page of `n` 64-bit unsigned integers of column type `kind`
/// (`UInt64` or `SplitUInt64`), uncompressed in `raw`, each made larger by
/// `shift`: what a merge does to the entry numbers an attribute set's
/// `_rangeStart` gives. `None` for another column type.
pub(crate) fn shifted_page(kind: u16, raw: &[u8], n: usize, shift: u64) -> Result<Option<Vec<u8>>> {
    if !matches!(kind, kind::UINT64 | kind::SPLIT_UINT64) {
        return Ok(None);
    }
    let super::pages::Decoded::Values(crate::streamer::Scalars::U64(values)) =
        super::pages::decode(kind, 64, None, raw, n)?
    else {
        return Err(Error::malformed(
            "a page of 64-bit integers decoded to other values",
        ));
    };
    let mut le = Vec::with_capacity(values.len() * 8);
    for v in values {
        let v = v
            .checked_add(shift)
            .ok_or_else(|| Error::limit_exceeded("an entry number past 2^64"))?;
        le.extend_from_slice(&v.to_le_bytes());
    }
    // `encode_page` splits every column of eight bytes: it is of the
    // column types this writer writes, which `UInt64` is not.
    Ok(Some(if kind == kind::UINT64 {
        le
    } else {
        encode_page(kind, 8, &le)
    }))
}

/// The byte-plane split: byte `b` of element `i` goes to `b·n + i`. A plane
/// at a time, of elements of a fixed size, so that the loop is vectorised:
/// The byte-plane split: byte `b` of element `i` goes to `b·n + i`. A plane
/// at a time, of elements of a fixed size, so that the loop is vectorised:
/// this is much of the time of writing a column.
fn planes<const S: usize>(elements: &[[u8; S]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(elements.len() * S);
    for b in 0..S {
        out.extend(elements.iter().map(|e| e[b]));
    }
    out
}

/// Zigzag-encoded little-endian signed integers.
macro_rules! zigzag {
    ($name:ident, $int:ty, $size:literal) => {
        fn $name(le: &[u8]) -> Vec<[u8; $size]> {
            let encode = |e: &[u8; $size]| {
                let v = <$int>::from_le_bytes(*e);
                ((v << 1) ^ (v >> (<$int>::BITS - 1))).to_le_bytes()
            };
            le.as_chunks::<$size>().0.iter().map(encode).collect()
        }
    };
}

zigzag!(zigzag16, i16, 2);
zigzag!(zigzag32, i32, 4);
zigzag!(zigzag64, i64, 8);

/// An `RNTuple` being written, independent of its entry type.
#[derive(Debug)]
pub(crate) struct NTupleState {
    name: String,
    options: RNTupleOptions,
    fields: Vec<FieldSpec>,
    columns: Vec<ColumnSpec>,
    /// The tree of each top-level field: what fills its columns.
    nodes: Vec<schema::Node>,
    /// A last cluster handed over by the writer's `finish`, written with
    /// the `RNTuple`.
    kept: Option<Vec<Column>>,
    entries: u64,
    cluster_start: u64,
    clusters: Vec<ClusterRecord>,
    header: Written,
    header_checksum: u64,
    /// Whether a cluster was not written: what is there is not whole.
    failed: bool,
    /// The directory it is written in.
    dir: usize,
    /// The `RNTuple` this one continues (update mode).
    extends: Option<Extends>,
    /// Its attribute sets, in the order they were made.
    sets: Vec<SetState>,
}

/// What an `RNTuple` being extended had: its key (replaced at finish) and
/// its cluster groups (kept, the new clusters a group after them), but any
/// of no cluster.
#[derive(Debug)]
struct Extends {
    key: KeyHeader,
    groups: Vec<ClusterGroup>,
    first_new: u64,
}

impl NTupleState {
    /// An `RNTuple` named `name` in directory `dir`, of these fields.
    pub(crate) fn new(
        file: &mut WritableFile,
        name: &str,
        options: RNTupleOptions,
        fields: &[(String, FieldType)],
        dir: usize,
    ) -> Result<Self> {
        check_name(name)?;
        // An RNTuple the file had: these entries continue it.
        file.check_dir(dir)?;
        file.check_open(dir, name)?;
        if options.if_exists == IfExists::AddBranches {
            return Err(Error::unsupported(
                "`IfExists::AddBranches` is for trees: fields are not added to an `RNTuple`",
            ));
        }
        let existing = file.find_key(dir, name).cloned();
        if let Some(key) = &existing {
            let old = key.class_name == "ROOT::RNTuple" && file.is_old(key.seek_key);
            if options.if_exists == IfExists::Refuse || !old {
                return Err(file.taken(dir, key, "ROOT::RNTuple", options.if_exists));
            }
        }
        let mut state = Self::build(name, options, fields, dir)?;
        if let Some(key) = existing {
            state.continue_from(file, key)?;
            return Ok(state);
        }
        state.write_header(file)?;
        Ok(state)
    }

    /// An `RNTuple` named `name` of these fields, to be written in
    /// directory `dir`: its fields and columns, nothing written yet.
    fn build(
        name: &str,
        options: RNTupleOptions,
        fields: &[(String, FieldType)],
        dir: usize,
    ) -> Result<Self> {
        let mut specs: Vec<FieldSpec> = Vec::new();
        let mut columns: Vec<ColumnSpec> = Vec::new();
        let mut applied = vec![false; options.precisions.len()];
        let mut nodes = Vec::with_capacity(fields.len());
        for (i, (name, ty)) in fields.iter().enumerate() {
            if name.is_empty() || name.contains(['.', '/']) {
                return Err(Error::invalid_input(format!("invalid field name `{name}`")));
            }
            if fields[..i].iter().any(|(earlier, _)| earlier == name) {
                return Err(Error::invalid_input(format!(
                    "two fields are named `{name}`"
                )));
            }
            let mut schema = schema::Schema {
                fields: &mut specs,
                columns: &mut columns,
                precisions: &options.precisions,
                applied: &mut applied,
            };
            nodes.push(schema.field(name, ty)?);
        }
        if let Some((path, _)) = options
            .precisions
            .iter()
            .zip(&applied)
            .find(|(_, a)| !**a)
            .map(|(p, _)| p)
        {
            return Err(Error::invalid_input(format!(
                "RNTuple `{name}` has no float field `{path}`"
            )));
        }
        Ok(Self {
            name: name.to_owned(),
            options,
            fields: specs,
            columns,
            nodes,
            failed: false,
            kept: None,
            entries: 0,
            cluster_start: 0,
            clusters: Vec::new(),
            header: Written {
                offset: 0,
                nbytes: 0,
                len: 0,
            },
            header_checksum: 0,
            dir,
            extends: None,
            sets: Vec::new(),
        })
    }

    /// Writes the header envelope.
    fn write_header(&mut self, file: &mut WritableFile) -> Result<()> {
        let header = self.header_envelope()?;
        self.header_checksum = u64::from_le_bytes(
            header[header.len() - 8..]
                .try_into()
                .map_err(|_| Error::malformed("envelope"))?,
        );
        self.header = file.append_envelope(self.dir, &header, self.options.max_key_size)?;
        Ok(())
    }

    fn header_envelope(&self) -> Result<Vec<u8>> {
        let mut b = Le::default();
        b.u64(0); // feature flags
        b.string(&self.name)?;
        b.string(&self.options.description)?;
        b.string(&format!("rhizoid-io {}", env!("CARGO_PKG_VERSION")))?;
        b.list(self.fields.iter(), |b, f| {
            b.record(|b| {
                b.u32(0); // field version
                b.u32(f.class.map_or(0, |(version, _)| version)); // type version
                b.u32(f.parent);
                b.u16(f.role);
                // Flags: a repetition follows (1), a type checksum does (4).
                b.u16(u16::from(f.repetition > 0) | (u16::from(f.class.is_some()) << 2));
                b.string(&f.name)?;
                b.string(&f.type_name)?;
                b.string("")?; // type alias
                b.string("")?; // description
                if f.repetition > 0 {
                    b.u64(f.repetition);
                }
                if let Some((_, checksum)) = f.class {
                    b.u32(checksum);
                }
                Ok(())
            })
        })?;
        b.list(self.columns.iter(), |b, c| {
            b.record(|b| {
                b.u16(c.kind);
                b.u16(c.bits);
                b.u32(c.field);
                // Flags: 0x02, a value range follows.
                b.u16(if c.range.is_some() { 0x02 } else { 0 });
                b.u16(0); // representation
                if let Some((min, max)) = c.range {
                    b.0.extend_from_slice(&min.to_le_bytes());
                    b.0.extend_from_slice(&max.to_le_bytes());
                }
                Ok(())
            })
        })?;
        b.list(core::iter::empty::<()>(), |_, ()| Ok(()))?; // alias columns
        b.list(core::iter::empty::<()>(), |_, ()| Ok(()))?; // extra type information
        Ok(Le::envelope(HEADER, &b.0))
    }

    /// The number of entries so far.
    pub(crate) fn entries(&self) -> u64 {
        self.entries
    }

    /// Makes attribute set `name` of the fields `fields`: its header is
    /// written now, its entries with this `RNTuple`.
    pub(crate) fn attribute_set(
        &mut self,
        file: &mut WritableFile,
        name: &str,
        fields: Vec<(String, FieldType)>,
    ) -> Result<()> {
        let key = if name.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{name}", self.name)
        };
        let made = (|| {
            if self.extends.is_some() {
                return Err(Error::unsupported(format!(
                    "RNTuple `{}` is being extended: attribute sets are written with a new RNTuple only",
                    self.name
                )));
            }
            if self.sets.iter().any(|s| s.name() == name) {
                return Err(Error::already_exists(format!(
                    "RNTuple `{}` has an attribute set `{name}` already",
                    self.name
                )));
            }
            SetState::new(file, self.dir, name, fields, &self.options)
        })();
        self.sets
            .push(made.map_err(|e| e.with_context(Context::Key(key)))?);
        Ok(())
    }

    /// Adds to attribute set `name` an entry: the range `entries` of
    /// this `RNTuple`'s, of which `filled` are filled so far, and the
    /// values `values`, a column of one entry for each of the set's fields
    /// `fields`.
    pub(crate) fn attribute(
        &mut self,
        file: &mut WritableFile,
        (name, entries, filled): (&str, Range<u64>, u64),
        fields: &[(String, FieldType)],
        values: Vec<Column>,
    ) -> Result<()> {
        let Some(set) = self.sets.iter_mut().find(|s| s.name() == name) else {
            return Err(Error::not_found(format!(
                "RNTuple `{}` has no attribute set `{name}`: make it first, with `attribute_set`",
                self.name
            )));
        };
        let key = format!("{}/{name}", self.name);
        let in_set = |e: Error| e.with_context(Context::Key(key.clone()));
        if set.fields() != fields {
            let types = |fields: &[(String, FieldType)]| {
                let fields: Vec<String> =
                    fields.iter().map(|(n, ty)| format!("{n}: {ty}")).collect();
                format!("({})", fields.join(", "))
            };
            return Err(in_set(Error::type_mismatch(format!(
                "the attribute set holds {}, not {}",
                types(set.fields()),
                types(fields)
            ))));
        }
        if entries.start > entries.end {
            return Err(in_set(Error::invalid_input(format!(
                "entries {}..{}: a range cannot end before its start",
                entries.start, entries.end
            ))));
        }
        if entries.end > filled {
            return Err(in_set(Error::invalid_input(format!(
                "entries {}..{} of an RNTuple of {filled} entries so far: a range is of entries \
                 filled before it, as ROOT's `CommitRange` takes them",
                entries.start, entries.end
            ))));
        }
        set.add(
            file,
            &[entries.start],
            &[entries.end - entries.start],
            values,
        )
        .map_err(in_set)
    }

    /// The state of an `RNTuple` of these fields: a new one or, in update
    /// mode, one the file has, to be continued.
    pub(crate) fn start(
        target: &mut Target<'_>,
        name: &str,
        fields: &[(String, FieldType)],
        options: RNTupleOptions,
    ) -> Result<Self> {
        let dir = target.dir;
        let types: Vec<&FieldType> = fields.iter().map(|(_, ty)| ty).collect();
        let infos = class::known_infos(&types, class::Holder::RNTuple);
        target.with(|f| {
            f.of_key(dir, name, f.check_records(&infos))?;
            let state = Self::new(f, name, options, fields, dir);
            let state = f.of_key(dir, name, state)?;
            f.open_name(dir, name);
            f.register_records(&infos);
            Ok(state)
        })
    }

    /// How many entries, of `n` buffered that take `bytes(k)` up to the
    /// `k`th, make a cluster; `None` while they do not.
    pub(crate) fn cluster(&self, n: usize, bytes: impl Fn(usize) -> usize) -> Option<usize> {
        first_reaching(n, self.options.cluster_bytes, bytes)
    }

    /// Keeps a last cluster to write when the `RNTuple` is finished: what
    /// its writer has buffered.
    pub(crate) fn keep(&mut self, columns: Vec<Column>) {
        // A column writer that was given nothing has no columns at all.
        self.kept = (!columns.is_empty()).then_some(columns);
    }

    /// Continues the `RNTuple` of `key` (update mode): the same fields and
    /// columns, none added after its header; its header and clusters are
    /// kept, its entries the first ones.
    #[expect(
        clippy::too_many_lines,
        reason = "each of what an extension needs, checked in turn"
    )]
    fn continue_from(&mut self, file: &WritableFile, key: KeyHeader) -> Result<()> {
        let reader = file
            .reader()
            .ok_or_else(|| Error::malformed("an old RNTuple outside update mode"))?;
        let dir = reader.root().subdir(&file.dir_path(self.dir))?;
        let anchor = dir.read_raw(&format!("{};{}", self.name, key.cycle))?;
        let old = super::metadata(reader, &anchor)?;
        let mismatch = |what: &str| {
            Error::invalid_input(format!(
                "RNTuple `{}` cannot be extended with these rows: {what}",
                self.name
            ))
        };
        let ours = super::format::Header::decode(&self.header_envelope()?)?;
        let fields = |s: &super::format::Schema| -> Vec<_> {
            s.fields
                .iter()
                .map(|f| {
                    (
                        f.parent,
                        f.role,
                        f.name.clone(),
                        f.type_name.clone(),
                        f.repetition,
                        f.source,
                    )
                })
                .collect()
        };
        let columns = |s: &super::format::Schema| -> Vec<_> {
            s.columns
                .iter()
                .map(|c| {
                    let range = c.range.map(|(min, max)| (min.to_bits(), max.to_bits()));
                    (
                        c.kind,
                        c.bits,
                        c.field,
                        c.representation,
                        c.first_element,
                        range,
                    )
                })
                .collect()
        };
        let (now, had) = (fields(&ours.schema), fields(&old.header.schema));
        if now != had {
            // Their names and types, where they first differ.
            let at = now.iter().zip(&had).take_while(|(a, b)| a == b).count();
            let named = |f: Option<&(_, _, String, String, _, _)>| {
                f.map_or("none".to_owned(), |(_, _, name, ty, ..)| {
                    format!("`{name}`, {ty}")
                })
            };
            return Err(mismatch(&format!(
                "the field {} where it has {}",
                named(now.get(at)),
                named(had.get(at))
            )));
        }
        if columns(&ours.schema) != columns(&old.header.schema) {
            return Err(mismatch("the same fields in other columns"));
        }
        if !old.footer.attribute_sets.is_empty() || old.footer.attribute_error.is_some() {
            return Err(Error::unsupported(format!(
                "RNTuple `{}` has attribute sets: extending it is not supported",
                self.name
            )));
        }
        let extension = &old.footer.extension;
        if !(extension.fields.is_empty()
            && extension.columns.is_empty()
            && extension.aliases.is_empty()
            && old.header.schema.aliases.is_empty())
        {
            return Err(Error::unsupported(format!(
                "RNTuple `{}` has a schema extension or alias columns: extending it is not supported",
                self.name
            )));
        }
        let entries = old.clusters.last().map_or(0, |c| c.first_entry + c.entries);
        for (i, c) in self.columns.iter_mut().enumerate() {
            c.written = old
                .clusters
                .iter()
                .filter_map(|cluster| {
                    let pages = cluster.columns.get(i)?;
                    Some(pages.first_element? + pages.pages.iter().map(|p| p.elements).sum::<u64>())
                })
                .max()
                .unwrap_or(0);
        }
        self.entries = entries;
        self.cluster_start = entries;
        self.header = Written {
            offset: old.anchor.seek_header,
            nbytes: old.anchor.nbytes_header,
            len: old.anchor.len_header,
        };
        self.header_checksum = old.header.checksum;
        // Its keys stay as large as they were: no larger than a key's
        // size, a signed 32-bit number, can be.
        if old.anchor.max_key_size > u64::from(i32::MAX.unsigned_abs()) - (1 << 16) {
            return Err(Error::unsupported(format!(
                "RNTuple `{}` of keys of up to {} bytes",
                self.name, old.anchor.max_key_size
            )));
        }
        // 0: no key is too large, as the blobs there may be.
        self.options.max_key_size = old.anchor.max_key_size;
        // A group of no cluster, as rhizoid 2.0.0 and the `hadd` of ROOT
        // before 6.42 wrote for no entry, holds nothing, and format 1.1.0.1
        // forbids it.
        let mut groups = old.footer.groups;
        groups.retain(|g| g.num_clusters > 0);
        self.extends = Some(Extends {
            key,
            groups,
            first_new: entries,
        });
        Ok(())
    }

    /// Writes one cluster: a column for each top-level field, all of as
    /// many entries.
    pub(crate) fn write(&mut self, file: &mut WritableFile, columns: &[Column]) -> Result<()> {
        self.check_written()?;
        let written = self.write_cluster(file, columns);
        self.failed = written.is_err();
        file.of_key(self.dir, &self.name, written)
    }

    /// Its directory and its name.
    pub(crate) fn place(&self) -> (usize, &str) {
        (self.dir, &self.name)
    }

    /// Refuses to go on after a cluster that was not written.
    fn check_written(&self) -> Result<()> {
        if self.failed {
            return Err(crate::write::incomplete("RNTuple", &self.name));
        }
        Ok(())
    }

    fn write_cluster(&mut self, file: &mut WritableFile, columns: &[Column]) -> Result<()> {
        if columns.len() != self.nodes.len() {
            return Err(Error::invalid_input(format!(
                "{} columns for an RNTuple of {} fields",
                columns.len(),
                self.nodes.len()
            )));
        }
        // The elements of every column of the RNTuple, little-endian.
        let mut elements: Vec<Vec<u8>> = vec![Vec::new(); self.columns.len()];
        let mut entries: Option<usize> = None;
        for ((node, column), field) in self.nodes.iter().zip(columns).zip(0..) {
            let n = node
                .fill(column, &mut elements)
                .map_err(|e| e.with_context(Context::Column(self.top_name(field))))?;
            if entries.is_some_and(|e| e != n) {
                return Err(Error::invalid_input(format!(
                    "field {} has {n} entries, others {}",
                    self.top_name(field),
                    entries.unwrap_or(0)
                )));
            }
            entries = Some(n);
        }
        let entries = entries.unwrap_or(0) as u64;
        if entries == 0 {
            return Ok(());
        }
        // Pages, column by column, uncompressed.
        let mut pages: Vec<(usize, u32, Vec<u8>)> = Vec::new();
        for ((ci, c), le) in self.columns.iter().enumerate().zip(&elements) {
            let width = memory_width(c);
            let per_page = if c.kind == kind::BIT {
                self.options.page_bytes * 8
            } else {
                (self.options.page_bytes / width).max(1)
            };
            for chunk in le.chunks(per_page * width) {
                let n = u32::try_from(chunk.len() / width).map_err(|_| too_large())?;
                let page = encode_reduced(c, chunk)
                    .unwrap_or_else(|| Ok(encode_page(c.kind, width, chunk)))
                    .map_err(|e| e.with_context(Context::Column(self.column_path(c.field))))?;
                pages.push((ci, n, page));
            }
        }
        let setting = self.compression(file);
        let compressed = compress_pages(setting, &pages)?;
        let placed = self.write_pages(file, &pages, &compressed)?;
        let mut columns: Vec<(Vec<PageRecord>, u64)> = self
            .columns
            .iter()
            .map(|c| (Vec::new(), c.written))
            .collect();
        for ((ci, n, _), (offset, nbytes)) in pages.iter().zip(placed) {
            columns[*ci].0.push(PageRecord {
                elements: *n,
                nbytes,
                offset,
            });
            self.columns[*ci].written += u64::from(*n);
        }
        self.clusters.push(ClusterRecord {
            first_entry: self.cluster_start,
            entries,
            columns,
        });
        self.entries += entries;
        self.cluster_start = self.entries;
        Ok(())
    }

    /// Writes compressed pages, each followed by its checksum, in blobs of
    /// whole pages, as many as fit in a key; a page larger than a key alone,
    /// in several. Where each page went, and its size.
    fn write_pages(
        &self,
        file: &mut WritableFile,
        pages: &[(usize, u32, Vec<u8>)],
        compressed: &[Vec<u8>],
    ) -> Result<Vec<(u64, u64)>> {
        let max_key = self.options.max_key_size;
        // The pages of each blob, and its size: a page joins the blob before
        // it if both fit in a key.
        let mut blobs: Vec<(usize, u64)> = Vec::new();
        for p in compressed {
            let stored = p.len() as u64 + 8;
            match blobs.last_mut() {
                Some((n, size)) if *size + stored <= max_key => {
                    *n += 1;
                    *size += stored;
                }
                _ => blobs.push((1, stored)),
            }
        }
        let mut placed = Vec::with_capacity(pages.len());
        let mut start = 0;
        for (n, size) in blobs {
            let end = start + n;
            let mut blob = Vec::with_capacity(usize::try_from(size).map_err(|_| too_large())?);
            let mut offsets = Vec::with_capacity(end - start);
            for p in &compressed[start..end] {
                offsets.push((blob.len() as u64, p.len() as u64));
                blob.extend_from_slice(p);
                blob.extend_from_slice(&xxhash_rust::xxh3::xxh3_64(p).to_le_bytes());
            }
            let obj_len: usize = pages[start..end].iter().map(|(_, _, raw)| raw.len()).sum();
            let obj_len = u32::try_from(obj_len).map_err(|_| too_large())?;
            let at = file.append_chunked(self.dir, &blob, obj_len, max_key)?;
            placed.extend(offsets.into_iter().map(|(offset, n)| (at + offset, n)));
            start = end;
        }
        Ok(placed)
    }

    /// How its pages are compressed.
    fn compression(&self, file: &WritableFile) -> Compression {
        let own = self.options.compression;
        own.unwrap_or_else(|| file.compression_setting_value())
    }

    /// The path of field `id`, as reads take it.
    fn column_path(&self, mut id: u32) -> String {
        let mut names = Vec::new();
        while let Some(f) = self.fields.get(id as usize) {
            names.push(f.name.as_str());
            if f.parent == id {
                break;
            }
            id = f.parent;
        }
        names.reverse();
        names.join(".")
    }

    /// The name of top-level field `i`.
    fn top_name(&self, i: usize) -> String {
        self.fields
            .iter()
            .zip(0u32..)
            .filter(|(field, id)| field.parent == *id)
            .nth(i)
            .map_or_else(String::new, |(field, _)| field.name.clone())
    }

    /// Writes the last cluster, the page list, its attribute sets, the
    /// footer and the anchor.
    pub(crate) fn finish(mut self, file: &mut WritableFile) -> Result<()> {
        file.close_name(self.dir, &self.name);
        self.check_written()?;
        if let Some(columns) = self.kept.take() {
            self.write(file, &columns)?;
        }
        if self
            .extends
            .as_ref()
            .is_some_and(|e| e.first_new == self.entries)
        {
            return Ok(()); // nothing added: the RNTuple stays as it was
        }
        // The groups of the RNTuple continued, then the new clusters', if
        // any: format 1.1.0.1 forbids a group of no cluster, and ROOT writes
        // none for an RNTuple of no entry.
        let mut groups = self
            .extends
            .as_ref()
            .map(|e| e.groups.clone())
            .unwrap_or_default();
        if !self.clusters.is_empty() {
            groups.push(self.page_list(file)?);
        }
        // Its attribute sets, as ROOT writes them: after its own clusters,
        // before the footer that links to them.
        let mut sets = Vec::with_capacity(self.sets.len());
        for set in core::mem::take(&mut self.sets) {
            let key = format!("{}/{}", self.name, set.name());
            sets.push(
                set.finish(file)
                    .map_err(|e| e.with_context(Context::Key(key)))?,
            );
        }
        let footer = file.append_envelope(
            self.dir,
            &footer(self.header_checksum, &groups, &sets, &[])?,
            self.options.max_key_size,
        )?;
        file.put_anchor(
            self.dir,
            &self.name,
            &anchor(self.header, footer, self.options.max_key_size),
        )?;
        if let Some(e) = self.extends.take() {
            file.continue_key(self.dir, &e.key);
        }
        Ok(())
    }

    /// Writes the page list of the clusters written: the cluster group
    /// that links to it.
    fn page_list(&self, file: &mut WritableFile) -> Result<ClusterGroup> {
        let setting = self.compression(file).setting();
        let compression = u32::try_from(setting).unwrap_or(0);
        let mut b = Le::default();
        b.u64(self.header_checksum);
        b.list(self.clusters.iter(), |b, c| {
            b.record(|b| {
                b.u64(c.first_entry);
                b.u64(c.entries); // flags (top byte) 0
                Ok(())
            })
        })?;
        b.list(self.clusters.iter(), |b, c| {
            b.list(c.columns.iter(), |b, (pages, first)| {
                let start = b.0.len();
                b.i64(0);
                b.u32(u32::try_from(pages.len()).map_err(|_| too_large())?);
                for p in pages {
                    // Negative: the page is followed by its checksum.
                    b.i32(-i32::try_from(p.elements).map_err(|_| too_large())?);
                    b.locator(p.nbytes, p.offset)?;
                }
                b.i64(i64::try_from(*first).map_err(|_| too_large())?);
                b.u32(compression);
                b.patch(start, true)
            })
        })?;
        let page_list = file.append_envelope(
            self.dir,
            &Le::envelope(PAGE_LIST, &b.0),
            self.options.max_key_size,
        )?;
        let first_new = self.extends.as_ref().map_or(0, |e| e.first_new);
        Ok(ClusterGroup {
            first_entry: first_new,
            entries: self.entries - first_new,
            num_clusters: u32::try_from(self.clusters.len()).map_err(|_| too_large())?,
            page_list: super::format::EnvLink {
                len: page_list.len,
                locator: super::format::Locator::new(page_list.offset, page_list.nbytes),
            },
        })
    }
}

/// A footer envelope linking to the attribute sets `sets` (whose locators
/// are of their anchors' objects), with the schema extension `extension`,
/// a record as a footer stores it: none if it is empty.
pub(crate) fn footer(
    header_checksum: u64,
    groups: &[ClusterGroup],
    sets: &[AttributeSet],
    extension: &[u8],
) -> Result<Vec<u8>> {
    let mut b = Le::default();
    b.u64(0); // feature flags
    b.u64(header_checksum);
    if extension.is_empty() {
        b.record(|b| {
            // The schema extension: nothing added after the header.
            for _ in 0..4 {
                b.list(core::iter::empty::<()>(), |_, ()| Ok(()))?;
            }
            Ok(())
        })?;
    } else {
        b.0.extend_from_slice(extension);
    }
    b.list(groups.iter(), |b, g| {
        b.record(|b| {
            b.u64(g.first_entry);
            b.u64(g.entries); // flags (top byte) 0
            b.u32(g.num_clusters);
            b.u64(g.page_list.len);
            b.locator(g.page_list.locator.nbytes, g.page_list.locator.offset)
        })
    })?;
    b.list(sets.iter(), |b, set| {
        b.record(|b| {
            b.u16(set.version.0);
            b.u16(set.version.1);
            b.u32(set.anchor_len);
            b.locator(set.locator.nbytes, set.locator.offset)?;
            b.string(&set.name)
        })
    })?;
    Ok(Le::envelope(FOOTER, &b.0))
}

/// Compresses every page, in parallel with the `rayon` feature.
fn compress_pages(setting: Compression, pages: &[(usize, u32, Vec<u8>)]) -> Result<Vec<Vec<u8>>> {
    let one = |raw: &Vec<u8>| -> Result<Vec<u8>> {
        Ok(compress::compress_basket(setting, raw)?.unwrap_or_else(|| raw.clone()))
    };
    #[cfg(feature = "rayon")]
    {
        use rayon::prelude::*;
        pages.par_iter().map(|(_, _, raw)| one(raw)).collect()
    }
    #[cfg(not(feature = "rayon"))]
    {
        pages.iter().map(|(_, _, raw)| one(raw)).collect()
    }
}

/// The anchor object (class version 2): big-endian, its byte count not
/// covering the XXH3 checksum of everything after the version that ends it.
fn anchor(header: Written, footer: Written, max_key_size: u64) -> Vec<u8> {
    let mut a = Vec::with_capacity(78);
    a.extend_from_slice(&(0x4000_0000u32 | 0x42).to_be_bytes());
    a.extend_from_slice(&2u16.to_be_bytes());
    for v in FORMAT_VERSION {
        a.extend_from_slice(&v.to_be_bytes());
    }
    for v in [
        header.offset,
        header.nbytes,
        header.len,
        footer.offset,
        footer.nbytes,
        footer.len,
        max_key_size,
    ] {
        a.extend_from_slice(&v.to_be_bytes());
    }
    let checksum = xxhash_rust::xxh3::xxh3_64(&a[6..]);
    a.extend_from_slice(&checksum.to_be_bytes());
    a
}

/// The fields of attribute set `set`, whose entries are values of `A`.
fn attribute_fields<A: Row>(set: &str) -> Result<Vec<(String, FieldType)>> {
    let fields = crate::element::row_fields::<A>();
    if fields.iter().any(|f| f.name.is_empty()) {
        return Err(Error::invalid_input(format!(
            "attribute set `{set}`: a tuple has no field names; \
             make the set's entries of a struct that derives `Root`"
        )));
    }
    Ok(fields.into_iter().map(|f| (f.name, f.ty)).collect())
}

/// Writes rows of `R` to an `RNTuple`, from
/// [`FileWriter::rntuple`](crate::FileWriter::rntuple) or
/// [`DirWriter::rntuple`](crate::DirWriter::rntuple).
///
/// Entries are buffered and written a cluster at a time; with the `rayon`
/// feature, a cluster's pages are compressed in parallel. Attribute sets
/// ([`attribute_set`](Self::attribute_set)) give values to ranges of its
/// entries. The `RNTuple` is
/// complete once [`finish`](Self::finish) returns. A writer dropped before
/// `finish` writes nothing more: the `RNTuple` is not in the file, its name
/// stays taken, and finishing the file fails with an error naming it.
///
/// ```
/// use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, WriteOptions};
///
/// #[derive(rhizoid_io::Root)]
/// struct Event {
///     run: i32,          // std::int32_t
///     xyz: [f32; 3],     // std::array<float,3>
///     e: Vec<f64>,       // std::vector<double>
///     label: String,     // std::string
/// }
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-nt-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("events.root");
/// let f = FileWriter::create(&path, WriteOptions::new())?;
/// let mut w = f.rntuple::<Event>("Events", RNTupleOptions::new())?;
/// for run in 0..3 {
///     w.fill(&Event { run, xyz: [1.0, 2.0, 3.0], e: vec![0.5; run as usize], label: "ev".into() })?;
/// }
/// w.finish()?;
/// f.finish()?;
/// let ntuple = File::open(&path, ReadOptions::new())?.rntuple("Events")?;
/// assert_eq!(ntuple.len(), 3);
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[must_use = "a writer writes nothing unless `finish()` is called, and the file's `finish` then fails"]
pub struct RNTupleWriter<'a, R: Row> {
    state: Option<NTupleState>,
    target: Target<'a>,
    /// The entries of the cluster being filled.
    rows: R::Builder,
    cluster_bytes: usize,
}

impl<R: Row> fmt::Debug for RNTupleWriter<'_, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("RNTupleWriter");
        if let Some(s) = &self.state {
            d.field("name", &s.name).field("entries", &self.len());
        }
        d.finish_non_exhaustive()
    }
}

impl<'a, R: Row> RNTupleWriter<'a, R> {
    pub(crate) fn new(
        mut target: Target<'a>,
        name: &str,
        mut options: RNTupleOptions,
    ) -> Result<Self> {
        let fields = named_fields::<R>(options.take_names())?;
        let fields: Vec<(String, FieldType)> = fields.into_iter().map(|f| (f.name, f.ty)).collect();
        let cluster_bytes = options.cluster_bytes;
        let state = NTupleState::start(&mut target, name, &fields, options)?;
        Ok(Self {
            state: Some(state),
            target,
            rows: R::Builder::default(),
            cluster_bytes,
        })
    }

    /// Writes the entries buffered as a cluster.
    fn flush(&mut self) -> Result<()> {
        let Some(state) = self.state.as_mut() else {
            return Ok(());
        };
        if self.rows.is_empty() {
            return Ok(());
        }
        let columns = field_columns(self.rows.take());
        self.target.with(|f| state.write(f, &columns))
    }

    /// Appends an entry.
    ///
    /// # Errors
    ///
    /// I/O errors writing a cluster.
    pub fn fill(&mut self, row: impl Borrow<R>) -> Result<()> {
        let row = row.borrow();
        if self.state.is_none() {
            return Err(Error::invalid_input("the writer is finished"));
        }
        self.rows.push(row);
        if self.rows.bytes() >= self.cluster_bytes {
            self.flush()?;
        }
        Ok(())
    }

    /// Appends entries.
    ///
    /// # Errors
    ///
    /// As [`fill`](Self::fill).
    pub fn extend<B: Borrow<R>>(&mut self, rows: impl IntoIterator<Item = B>) -> Result<()> {
        rows.into_iter().try_for_each(|r| self.fill(r))
    }

    /// Makes attribute set `name`, whose entries are values of `A`, each
    /// for a range of this `RNTuple`'s entries: an `RNTuple` of its own,
    /// which [`RNTuple::attributes`](crate::ntuple::RNTuple::attributes)
    /// reads, written as ROOT 6.42's `RNTupleWriter::CreateAttributeSet`
    /// writes one. Its fields are those of `A`, under `_userData`, after
    /// `_rangeStart` and `_rangeLen`. Its header is written now; its
    /// entries, given by [`attribute`](Self::attribute), with this
    /// `RNTuple`, by [`finish`](Self::finish).
    ///
    /// ROOT 6.42 marks its attribute sets a prototype, which may change:
    /// this writes the format it writes, schema version 1.0, which only
    /// ROOT 6.42 and later read.
    ///
    /// ```
    /// use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, WriteOptions};
    ///
    /// #[derive(rhizoid_io::Root)]
    /// struct Run {
    ///     run: i32,
    ///     tag: String,
    /// }
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-attrs-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("events.root");
    /// let f = FileWriter::create(&path, WriteOptions::new())?;
    /// let options = RNTupleOptions::new().column_names(["e"]);
    /// let mut w = f.rntuple::<(f32,)>("Events", options)?;
    /// w.attribute_set::<Run>("runs")?;
    /// for run in 1..=2 {
    ///     let first = w.len();
    ///     w.extend([(1.5,), (2.5,), (3.5,)])?;
    ///     w.attribute("runs", first..w.len(), &Run { run, tag: format!("run {run}") })?;
    /// }
    /// w.finish()?;
    /// f.finish()?;
    /// let events = File::open(&path, ReadOptions::new())?.rntuple("Events")?;
    /// let runs = events.attributes("runs")?;
    /// assert_eq!(runs.column::<u64>("_rangeStart")?.read(..)?, [0, 3]);
    /// assert_eq!(runs.column::<i32>("_userData.run")?.read(..)?, [1, 2]);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an empty name, one starting with `__` (ROOT keeps
    /// those) or holding `/` or `;` (which a key's name cannot), for a
    /// field of `A` of no name or one holding `.` or `/`, for one that has
    /// no C++ type name (a record without a class name, which ROOT 6.42
    /// refuses in an attribute set) and for a tuple `A`, whose fields have
    /// no names; `AlreadyExists` for a second set of one name;
    /// `Unsupported` when the `RNTuple` is being extended
    /// (`IfExists::Extend`) and for types an `RNTuple` field cannot have;
    /// the errors of [`rntuple`](crate::DirWriter::rntuple) for a class
    /// the file describes otherwise; I/O errors writing the header.
    pub fn attribute_set<A: Row>(&mut self, name: &str) -> Result<()> {
        let Some(state) = self.state.as_mut() else {
            return Err(Error::invalid_input("the writer is finished"));
        };
        let fields = attribute_fields::<A>(name)?;
        self.target.with(|f| state.attribute_set(f, name, fields))
    }

    /// Adds to attribute set `name` (see
    /// [`attribute_set`](Self::attribute_set)) an entry: `value`, for the
    /// entries `entries` of this `RNTuple`, which must be filled already
    /// (from 0 to [`len`](Self::len)), as ROOT's `CommitRange` takes
    /// them. Ranges may overlap, nest, be empty or come in any order; the
    /// set keeps them in the order they are added, as ROOT does.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a tuple `A` (as `attribute_set`), and for a
    /// range that ends before its start or past the entries filled;
    /// `NotFound` for a set not made; `TypeMismatch` if the fields of `A`
    /// (names and types) are not the set's; I/O errors writing a cluster
    /// of the set.
    pub fn attribute<A: Row>(&mut self, name: &str, entries: Range<u64>, value: &A) -> Result<()> {
        let filled = self.len();
        let Some(state) = self.state.as_mut() else {
            return Err(Error::invalid_input("the writer is finished"));
        };
        let fields = attribute_fields::<A>(name)?;
        let mut one = A::Builder::default();
        one.push(value);
        let values = field_columns(one.take());
        self.target
            .with(|f| state.attribute(f, (name, entries, filled), &fields, values))
    }

    /// The number of entries appended.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.state.as_ref().map_or(0, NTupleState::entries) + self.rows.len() as u64
    }

    /// Whether no entries were appended.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Writes the last cluster, the page list, the attribute sets (their
    /// last clusters, page lists, footers and anchors), the footer and the
    /// anchor.
    ///
    /// # Errors
    ///
    /// I/O errors, of a set's naming it (`nt/runs`); `InvalidInput` for an
    /// `RNTuple` or a set of which a cluster was not written.
    pub fn finish(mut self) -> Result<()> {
        self.flush()?;
        match self.state.take() {
            Some(state) => self.target.with(|f| state.finish(f)),
            None => Ok(()),
        }
    }
}

impl<R: Row> Drop for RNTupleWriter<'_, R> {
    fn drop(&mut self) {
        // No I/O, and nothing it buffered is written: the file only notes
        // the name, so that it refuses to close. A writer cannot outlive
        // its file, so `with` finds it open.
        if let Some(state) = self.state.take() {
            let (dir, name) = state.place();
            let _ = self.target.with(|f| {
                f.writer_dropped(dir, name);
                Ok(())
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Entry numbers moved by a merge read back moved, split or not; those
    /// moved past 2^64 are refused, and other column types are not moved.
    #[test]
    fn entry_numbers_are_moved() {
        let le: Vec<u8> = [1_u64, 2, 300]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        for (kind, page) in [
            (kind::UINT64, le.clone()),
            (kind::SPLIT_UINT64, encode_page(kind::SPLIT_UINT64, 8, &le)),
        ] {
            let moved = shifted_page(kind, &page, 3, 10)
                .expect("moved")
                .expect("u64");
            let read = decode(kind, 64, None, &moved, 3).expect("decode");
            assert_eq!(read, Decoded::Values(Scalars::U64(vec![11, 12, 310])));
            let e = shifted_page(kind, &page, 3, u64::MAX).expect_err("past 2^64");
            assert_eq!(
                (e.kind(), e.to_string()),
                (
                    crate::ErrorKind::LimitExceeded,
                    "an entry number past 2^64".to_owned()
                )
            );
        }
        assert_eq!(shifted_page(kind::INT64, &le, 3, 10).expect("int64"), None);
    }

    /// A footer whose attribute sets cannot be read, of a locator of an
    /// unknown type, still gives its cluster groups; why, it keeps.
    #[test]
    fn footers_of_unreadable_attribute_sets_read() {
        let good = footer(7, &[], &[], &[]).expect("footer");
        // Its body, without the list of attribute sets (12 bytes, empty).
        let mut body = Le(good[8..good.len() - 8 - 12].to_vec());
        body.list([()].into_iter(), |b, ()| {
            b.record(|b| {
                b.u16(1);
                b.u16(0);
                b.u32(78);
                b.i32(-(0x7F << 24) - 12); // a locator of type 127
                b.0.extend_from_slice(&[0; 12]);
                b.string("runs")
            })
        })
        .expect("list");
        let bad = Le::envelope(FOOTER, &body.0);
        let read = Footer::decode(&bad, 7).expect("decode");
        assert_eq!(read.attribute_sets, []);
        let why = read.attribute_error.expect("why");
        assert!(why.contains("locator type"), "{why}");
        assert_eq!(
            Footer::decode(&good, 7).expect("good").attribute_error,
            None
        );
    }

    /// Half precision as ROOT rounds it: to the nearest, ties to even; too
    /// large is infinite, too small zero; every half reads back as itself.
    #[test]
    fn floats_round_to_half_precision_as_root_does() {
        use super::super::pages::half_to_f32;
        // Every half but the NaNs.
        for h in (0..=0xFFFF_u16).filter(|h| h & 0x7C00 != 0x7C00 || h.trailing_zeros() >= 10) {
            assert_eq!(f32_to_half(half_to_f32(h)), h, "{h:#06x}");
        }
        assert_eq!(f32_to_half(1.0), 0x3C00);
        assert_eq!(f32_to_half(-2.5), 0xC100);
        assert_eq!(f32_to_half(65504.0), 0x7BFF);
        assert_eq!(f32_to_half(1.0e6), 0x7C00);
        assert_eq!(f32_to_half(1.0e-9), 0);
        // 1 + 2^-11 is halfway between 1 and the next half: to even, 1.
        assert_eq!(f32_to_half(1.0 + 2.0_f32.powi(-11)), 0x3C00);
        assert_eq!(f32_to_half(1.0 + 3.0 * 2.0_f32.powi(-11)), 0x3C02);
        assert!(half_to_f32(f32_to_half(f32::NAN)).is_nan());
    }

    /// Between subnormal halves, floats round to the nearest, ties to even;
    /// a NaN stays a quiet NaN that keeps the top of its payload and sign,
    /// as ROOT 6.42's `FloatToHalf` gives them (checked with ROOT).
    #[test]
    fn subnormal_halves_and_nans_round_as_root_does() {
        // Multiples of the smallest half, 2^-24.
        let tiny = |k: f32| k * 2.0_f32.powi(-24);
        for (value, half) in [
            (tiny(0.5), 0x0000),
            (tiny(0.75), 0x0001),
            (tiny(2.25), 0x0002),
            (tiny(2.5), 0x0002),
            (tiny(2.75), 0x0003),
            (tiny(3.5), 0x0004),
            (-tiny(3.5), 0x8004),
            (tiny(1000.5), 0x03E8),
            (tiny(1001.5), 0x03EA),
        ] {
            assert_eq!(f32_to_half(value), half, "{value:e}");
        }
        for (bits, half) in [
            (0x7FC0_0000_u32, 0x7E00_u16),
            (0x7FC0_0001, 0x7E00),
            (0x7FFF_FFFF, 0x7FFF),
            (0x7F80_0001, 0x7E00),
            (0x7F80_2000, 0x7E01),
            (0x7FFF_E000, 0x7FFF),
            (0xFFC0_0000, 0xFE00),
        ] {
            assert_eq!(f32_to_half(f32::from_bits(bits)), half, "{bits:#010x}");
        }
    }

    /// Packed bits read back as they were, of every width.
    #[test]
    fn packed_bits_read_back() {
        for bits in 1..=32_u16 {
            let mask = (1_u64 << bits) - 1;
            let values: Vec<u64> = (0..37_u64).map(|i| (i * 0x9E37_79B9) & mask).collect();
            let packed = pack_bits(values.iter().copied(), bits);
            assert_eq!(packed.len(), (values.len() * usize::from(bits)).div_ceil(8));
            let read = super::super::pages::bit_fields(&packed, values.len(), u32::from(bits))
                .expect("unpack");
            assert_eq!(read, values, "{bits}");
        }
    }
    use crate::ntuple::format::{Anchor, Cluster, Footer, Header, page_list};
    use crate::ntuple::pages::{Decoded, decode};
    use crate::streamer::Scalars;

    fn le<T: Copy>(v: &[T], f: impl Fn(T) -> Vec<u8>) -> Vec<u8> {
        v.iter().flat_map(|&x| f(x)).collect()
    }

    /// Pages hold `page_bytes` of a column's elements before encoding,
    /// the last page the rest; bits are counted as packed, 8 to a byte.
    #[test]
    fn pages_hold_page_bytes() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-pages-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("pages.root");
        let n: u64 = 20_000;
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("create");
        let options = RNTupleOptions::new()
            .page_bytes(1000)
            .column_names(["i", "b", "x"]);
        let mut w = f
            .rntuple::<(i32, bool, f64)>("t", options)
            .expect("rntuple");
        for i in 0..n {
            w.fill((i32::try_from(i).unwrap_or(0), i % 3 == 0, 0.5))
                .expect("fill");
        }
        w.finish().expect("finish");
        f.finish().expect("close");
        let m = meta(&path);
        assert_eq!(m.clusters.len(), 1);
        let columns = &m.header.schema.columns;
        for (c, pages) in columns.iter().zip(&m.clusters[0].columns) {
            let per_page = if c.kind == kind::BIT {
                8000
            } else {
                1000 / u64::from(c.bits / 8)
            };
            let counts: Vec<u64> = pages.pages.iter().map(|p| p.elements).collect();
            let (last, full) = counts.split_last().expect("a page");
            assert!(
                full.iter().all(|&e| e == per_page),
                "kind {}: {counts:?}",
                c.kind
            );
            assert!(*last <= per_page);
            assert_eq!(counts.iter().sum::<u64>(), n, "kind {}", c.kind);
        }
    }

    /// Pages share a key while they fit in it: eight pages of 120 bytes,
    /// each with its checksum of 8, fill a key of 1024 exactly; the ninth
    /// starts the next.
    #[test]
    fn pages_share_a_key_while_they_fit() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("keys.root");
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("create");
        let options = RNTupleOptions::new()
            .column_names(["x"])
            .compression(Compression::NONE)
            .page_bytes(120)
            .max_key_size(1024);
        let mut w = f.rntuple::<(f64,)>("t", options).expect("rntuple");
        for i in 0..360_u32 {
            w.fill((f64::from(i),)).expect("fill");
        }
        w.finish().expect("finish");
        f.finish().expect("close");
        let m = meta(&path);
        std::fs::remove_dir_all(&dir).ok();
        let pages = &m.clusters[0].columns[0].pages;
        let at: Vec<u64> = pages.iter().map(|p| p.locator.offset).collect();
        assert_eq!(at.len(), 24, "{at:?}");
        let steps: Vec<u64> = at.windows(2).map(|w| w[1] - w[0]).collect();
        for (i, step) in steps.iter().enumerate() {
            if i % 8 == 7 {
                assert!(*step > 128, "a new key: {steps:?}");
            } else {
                assert_eq!(*step, 128, "{steps:?}");
            }
        }
    }

    /// Every encoding is undone by the reader's decoder.
    #[test]
    fn pages_decode_to_what_was_encoded() {
        let i16s = [0i16, -1, 1, i16::MIN, i16::MAX, -300];
        let page = encode_page(
            kind::SPLIT_INT16,
            2,
            &le(&i16s, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(
            decode(kind::SPLIT_INT16, 16, None, &page, 6).expect("decode"),
            Decoded::Values(Scalars::I16(i16s.to_vec()))
        );
        let i32s = [0i32, -1, 1, i32::MIN, i32::MAX, -70_000];
        let page = encode_page(
            kind::SPLIT_INT32,
            4,
            &le(&i32s, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(
            decode(kind::SPLIT_INT32, 32, None, &page, 6).expect("decode"),
            Decoded::Values(Scalars::I32(i32s.to_vec()))
        );
        // Zigzag, then the first bytes of all, the second, …: 0, 1 and 2 here.
        assert_eq!(page[..3], [0, 1, 2]);
        let u16s = [0u16, 1, 258, u16::MAX];
        let page = encode_page(
            kind::SPLIT_UINT16,
            2,
            &le(&u16s, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(page, [0, 1, 2, 255, 0, 0, 1, 255]);
        let f32s = [0.25f32, -1.5, f32::MAX];
        let page = encode_page(
            kind::SPLIT_REAL32,
            4,
            &le(&f32s, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(
            decode(kind::SPLIT_REAL32, 32, None, &page, 3).expect("decode"),
            Decoded::Values(Scalars::F32(f32s.to_vec()))
        );
        let i64s = [0i64, -1, i64::MIN, i64::MAX, 12345];
        let page = encode_page(
            kind::SPLIT_INT64,
            8,
            &le(&i64s, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(
            decode(kind::SPLIT_INT64, 64, None, &page, 5).expect("decode"),
            Decoded::Values(Scalars::I64(i64s.to_vec()))
        );
        let offsets = [0u64, 3, 3, 10, 11];
        let page = encode_page(
            kind::SPLIT_INDEX64,
            8,
            &le(&offsets, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(
            decode(kind::SPLIT_INDEX64, 64, None, &page, 5).expect("decode"),
            Decoded::Values(Scalars::U64(offsets.to_vec()))
        );
        let bits = [true, false, false, true, true, false, true, false, true];
        let page = encode_page(kind::BIT, 1, &le(&bits, |x| vec![u8::from(x)]));
        assert_eq!(page.len(), 2);
        assert_eq!(
            decode(kind::BIT, 1, None, &page, 9).expect("decode"),
            Decoded::Values(Scalars::Bool(bits.to_vec()))
        );
        let f64s = [0.25f64, -1.5, f64::MAX];
        let page = encode_page(
            kind::SPLIT_REAL64,
            8,
            &le(&f64s, |x| x.to_le_bytes().to_vec()),
        );
        assert_eq!(
            decode(kind::SPLIT_REAL64, 64, None, &page, 3).expect("decode"),
            Decoded::Values(Scalars::F64(f64s.to_vec()))
        );
    }

    struct Meta {
        anchor: Anchor,
        header: Header,
        footer: Footer,
        clusters: Vec<Cluster>,
    }

    /// An `RNTuple`'s metadata, decoded.
    fn meta(path: &std::path::Path) -> Meta {
        let bytes = std::fs::read(path).expect("read");
        let file = crate::File::open(path, crate::ReadOptions::new()).expect("open");
        let anchor = Anchor::decode(&file.root().read_raw("t").expect("anchor")).expect("decode");
        let blob = |seek: u64, nbytes: u64, len: u64| -> Vec<u8> {
            let (seek, nbytes) = (
                usize::try_from(seek).expect("seek"),
                usize::try_from(nbytes).expect("n"),
            );
            let raw = &bytes[seek..seek + nbytes];
            let len = usize::try_from(len).expect("len");
            if raw.len() == len {
                raw.to_vec()
            } else {
                compress::decompress(raw, len).expect("decompress")
            }
        };
        let header = Header::decode(&blob(
            anchor.seek_header,
            anchor.nbytes_header,
            anchor.len_header,
        ))
        .expect("header");
        let footer = Footer::decode(
            &blob(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer),
            header.checksum,
        )
        .expect("footer");
        let mut clusters = Vec::new();
        for g in &footer.groups {
            let l = g.page_list;
            clusters.extend(
                page_list(
                    &blob(l.locator.offset, l.locator.nbytes, l.len),
                    header.checksum,
                )
                .expect("page list"),
            );
        }
        Meta {
            anchor,
            header,
            footer,
            clusters,
        }
    }

    fn data(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name)
    }

    /// The metadata is ROOT's, record for record: anchor version, every
    /// field and column of the header, the footer, and the clusters' pages
    /// (but where they are and how large they came out).
    fn same_meta(ours: &Meta, theirs: &Meta) {
        assert_eq!(ours.anchor.version, theirs.anchor.version);
        assert_eq!(ours.anchor.max_key_size, theirs.anchor.max_key_size);
        assert_eq!(ours.header.name, theirs.header.name);
        assert_eq!(ours.header.description, theirs.header.description);
        assert_eq!(ours.header.schema.fields, theirs.header.schema.fields);
        assert_eq!(ours.header.schema.columns, theirs.header.schema.columns);
        assert_eq!(ours.header.schema, theirs.header.schema);
        assert_eq!(ours.footer.extension, theirs.footer.extension);
        assert_eq!(ours.footer.groups.len(), theirs.footer.groups.len());
        assert_eq!(ours.clusters.len(), theirs.clusters.len());
        for (a, b) in ours.clusters.iter().zip(&theirs.clusters) {
            assert_eq!((a.first_entry, a.entries), (b.first_entry, b.entries));
            assert_eq!(a.columns.len(), b.columns.len());
            for (i, (x, y)) in a.columns.iter().zip(&b.columns).enumerate() {
                assert_eq!(x.first_element, y.first_element, "column {i}");
                let shape = |c: &crate::ntuple::format::ColumnPages| -> Vec<(u64, bool)> {
                    c.pages.iter().map(|p| (p.elements, p.checksum)).collect()
                };
                assert_eq!(shape(x), shape(y), "column {i}");
            }
        }
    }

    type Every = (
        bool,
        i8,
        u8,
        i16,
        u16,
        i32,
        u32,
        i64,
        u64,
        f32,
        f64,
        [f32; 3],
        Vec<f64>,
        String,
    );

    /// The entries of `tests/cross/root_ntuple.C`.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "the C++ casts"
    )]
    fn every(i: i32) -> Every {
        (
            i % 3 == 0,
            (-i) as i8,
            (200 + i) as u8,
            (-1000 * i) as i16,
            (60000 + i) as u16,
            -100_000 * i,
            4_000_000_000 + i as u32,
            -10_000_000_000 * i64::from(i),
            18_000_000_000_000_000_000 + i as u64,
            0.5 * i as f32,
            0.25 * f64::from(i),
            [0, 1, 2].map(|j| i as f32 + 0.125 * j as f32),
            (0..i % 5).map(|j| f64::from(i * 10 + j)).collect(),
            format!(
                "entry {i}{}",
                if i % 4 == 0 {
                    " is a longer string"
                } else {
                    ""
                }
            ),
        )
    }

    /// The metadata is ROOT 6.42's for the same fields and entries.
    #[test]
    fn metadata_matches_roots() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("ours.root");
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("write");
        let mut w = f
            .rntuple::<Every>(
                "t",
                RNTupleOptions::new().column_names([
                    "b", "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "f32", "f64", "xyz",
                    "jag", "str",
                ]),
            )
            .expect("write");
        for i in 0..20 {
            w.fill(every(i)).expect("write");
        }
        w.finish().expect("write");
        f.finish().expect("write");
        same_meta(&meta(&path), &meta(&data("root_ntuple.root")));
    }

    /// The fields of `tests/cross/root_ntuple_std.C`.
    type Std = (
        core::sync::atomic::AtomicI32,
        core::sync::atomic::AtomicBool,
        crate::columnar::Bitset<12>,
        crate::columnar::Bitset<70>,
        crate::columnar::Bitset<128>,
        crate::columnar::Owned<f32>,
        crate::columnar::Owned<String>,
        Vec<crate::columnar::Bitset<5>>,
        crate::columnar::Owned<Vec<f32>>,
    );

    /// The bits of `value`, the lowest first.
    fn bits<const N: usize>(value: usize) -> crate::columnar::Bitset<N> {
        crate::columnar::Bitset(core::array::from_fn(|k| value >> k & 1 == 1))
    }

    /// Entry `i` of `root_ntuple_std.C`.
    #[expect(clippy::cast_precision_loss, reason = "small integers")]
    fn std_entry(i: usize) -> Std {
        let int = i32::try_from(i).expect("small");
        (
            core::sync::atomic::AtomicI32::new(7 * int - 50),
            core::sync::atomic::AtomicBool::new(i % 2 == 1),
            bits(0x801 + i),
            crate::columnar::Bitset(core::array::from_fn(|k| (k + i).is_multiple_of(3))),
            crate::columnar::Bitset(core::array::from_fn(|k| (k * 5 + i) % 11 < 3)),
            crate::columnar::Owned((i % 3 != 1).then(|| Box::new(0.5 * i as f32))),
            crate::columnar::Owned((!i.is_multiple_of(4)).then(|| Box::new(format!("n{i}")))),
            (0..i % 3).map(|j| bits(i + j)).collect(),
            crate::columnar::Owned(
                (i % 2 == 1)
                    .then(|| Box::new((0..(i / 2) % 3).map(|j| 0.25 * (i + j) as f32).collect())),
            ),
        )
    }

    /// `std::atomic`, `std::bitset` and `std::unique_ptr` fields are what
    /// ROOT 6.42 writes for the same entries, record for record.
    #[test]
    fn std_metadata_matches_roots() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-std-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("ours.root");
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("write");
        let mut w = f
            .rntuple::<Std>(
                "t",
                RNTupleOptions::new().column_names([
                    "count", "on", "flags", "wide", "words", "hit", "label", "sets", "hits",
                ]),
            )
            .expect("write");
        for i in 0..20 {
            w.fill(std_entry(i)).expect("write");
        }
        w.finish().expect("write");
        f.finish().expect("write");
        same_meta(&meta(&path), &meta(&data("root_ntuple_std.root")));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Writes an `RNTuple` `t` of no entry, whose footer has one group that
    /// says it has `num_clusters`: its page list has none.
    fn write_with_group(path: &std::path::Path, num_clusters: u32) {
        let mut file = WritableFile::create(path, crate::WriteOptions::new()).expect("create");
        let fields = [("x".to_owned(), FieldType::Scalar(Scalar::I32))];
        let state = NTupleState::new(&mut file, "t", RNTupleOptions::new(), &fields, 0);
        let state = state.expect("state");
        let group = ClusterGroup {
            num_clusters,
            ..state.page_list(&mut file).expect("page list")
        };
        let max_key = state.options.max_key_size;
        let links = footer(state.header_checksum, &[group], &[], &[]).expect("footer");
        let links = file.append_envelope(0, &links, max_key).expect("footer");
        file.put_anchor(0, "t", &anchor(state.header, links, max_key))
            .expect("anchor");
        file.close_name(0, "t");
        file.close().expect("close");
    }

    /// No cluster group of no cluster is written (format 1.1.0.1 forbids
    /// them): an `RNTuple` of no entry has none, as ROOT 6.42 writes it
    /// (`tests/cross/root_ntuple_empty.C`), and reads as one of no entry;
    /// merged with others, it adds none. One a file has, as rhizoid 2.0.0
    /// and the `hadd` of ROOT before 6.42 wrote for no entry, is neither
    /// merged nor kept by an update that adds entries.
    #[test]
    fn groups_of_no_cluster_are_not_written() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-groups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let groups = |path: &std::path::Path| -> Vec<u32> {
            meta(path)
                .footer
                .groups
                .iter()
                .map(|g| g.num_clusters)
                .collect()
        };
        let theirs = data("root_ntuple_empty.root");
        assert_eq!(groups(&theirs), [0_u32; 0], "ROOT writes none");
        let write = |name: &str, rows: &[i32]| {
            let path = dir.join(name);
            let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("write");
            let mut w = f
                .rntuple::<(i32,)>("t", RNTupleOptions::new().column_names(["x"]))
                .expect("write");
            for &x in rows {
                w.fill((x,)).expect("write");
            }
            w.finish().expect("write");
            f.finish().expect("write");
            path
        };
        let empty = write("empty.root", &[]);
        assert_eq!(groups(&empty), [0_u32; 0]);
        let some = write("some.root", &[1, 2]);
        assert_eq!(groups(&some), [1]);
        let merged = dir.join("merged.root");
        crate::merge(
            [&empty, &some, &empty, &some],
            &merged,
            crate::MergeOptions::new(),
        )
        .expect("merge");
        assert_eq!(groups(&merged), [1, 1]);
        let none = dir.join("none.root");
        crate::merge([&theirs, &theirs], &none, crate::MergeOptions::new()).expect("merge");
        assert_eq!(groups(&none), [0_u32; 0]);
        // As rhizoid 2.0.0 wrote one of no entry: with a group of no cluster.
        let old = dir.join("old.root");
        write_with_group(&old, 0);
        assert_eq!(groups(&old), [0]);
        // One that says it has clusters its page list does not is damaged.
        let damaged = dir.join("damaged.root");
        write_with_group(&damaged, 3);
        let e = crate::merge(
            [&some, &damaged],
            dir.join("no.root"),
            crate::MergeOptions::new(),
        )
        .expect_err("damaged");
        assert_eq!(e.kind(), crate::ErrorKind::Malformed, "{e}");
        let around = dir.join("around.root");
        crate::merge(
            [&old, &some, &old, &some, &old],
            &around,
            crate::MergeOptions::new(),
        )
        .expect("merge");
        assert_eq!(groups(&around), [1, 1]);
        let extended = dir.join("extended.root");
        std::fs::copy(&old, &extended).expect("copy");
        let f = crate::FileWriter::update(&extended, crate::UpdateOptions::new()).expect("update");
        let options = RNTupleOptions::new()
            .column_names(["x"])
            .if_exists(IfExists::Extend);
        let mut w = f.rntuple::<(i32,)>("t", options).expect("extend");
        w.fill((7,)).expect("fill");
        w.finish().expect("finish");
        f.finish().expect("finish");
        assert_eq!(groups(&extended), [1]);
        for (path, want) in [
            (&merged, vec![1, 2, 1, 2]),
            (&none, vec![]),
            (&empty, vec![]),
            (&old, vec![]),
            (&around, vec![1, 2, 1, 2]),
            (&extended, vec![7]),
        ] {
            let x: Vec<i32> = crate::File::open(path, crate::ReadOptions::new())
                .expect("open")
                .rntuple("t")
                .expect("t")
                .column::<i32>("x")
                .expect("x")
                .read(..)
                .expect("read");
            assert_eq!(x, want, "{}", path.display());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The field of a class says its type checksum follows: it reads back
    /// with its version and checksum.
    #[test]
    fn class_fields_keep_their_checksum() {
        let record = crate::columnar::Record::new("P").member("x", FieldType::Scalar(Scalar::I32));
        let (version, checksum) = class::field_class(&record).expect("a class");
        let fields = [("p".to_owned(), FieldType::Record(record))];
        let state = NTupleState::build("t", RNTupleOptions::new(), &fields, 0).expect("schema");
        let header = Header::decode(&state.header_envelope().expect("header")).expect("decode");
        let p = &header.schema.fields[0];
        assert_eq!(p.name, "p");
        assert_eq!((p.type_version, p.checksum), (version, Some(checksum)));
    }

    /// Fields of other numbers of entries are refused, naming the field.
    #[test]
    fn fields_of_other_lengths_are_named() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-lengths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let mut file =
            WritableFile::create(&dir.join("t.root"), crate::WriteOptions::new()).expect("create");
        let fields = [
            ("a".to_owned(), FieldType::Scalar(Scalar::I32)),
            ("b".to_owned(), FieldType::Scalar(Scalar::I32)),
        ];
        let mut state = NTupleState::build("t", RNTupleOptions::new(), &fields, 0).expect("schema");
        let columns = [
            Column::Values(Scalars::I32(vec![1, 2])),
            Column::Values(Scalars::I32(vec![3])),
        ];
        let e = state
            .write_cluster(&mut file, &columns)
            .expect_err("other lengths");
        assert_eq!(e.to_string(), "field b has 1 entries, others 2");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An `RNTuple` continued by an update has a cluster group for the
    /// entries added, which starts after the old ones.
    #[test]
    fn groups_of_entries_added_count_those_only() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-added-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("t.root");
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("write");
        let mut w = f
            .rntuple::<(i32,)>("t", RNTupleOptions::new().column_names(["x"]))
            .expect("write");
        w.fill((1,)).expect("fill");
        w.fill((2,)).expect("fill");
        w.finish().expect("finish");
        f.finish().expect("finish");
        let f = crate::FileWriter::update(&path, crate::UpdateOptions::new()).expect("update");
        let options = RNTupleOptions::new()
            .column_names(["x"])
            .if_exists(IfExists::Extend);
        let mut w = f.rntuple::<(i32,)>("t", options).expect("extend");
        w.fill((3,)).expect("fill");
        w.finish().expect("finish");
        f.finish().expect("finish");
        let groups: Vec<(u64, u64)> = meta(&path)
            .footer
            .groups
            .iter()
            .map(|g| (g.first_entry, g.entries))
            .collect();
        assert_eq!(groups, [(0, 2), (2, 1)]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
