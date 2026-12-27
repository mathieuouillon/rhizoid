//! Compression: ROOT's 9-byte block framing and its codecs.
//!
//! Each block is `tag[2] method[1] compressed_size[3] uncompressed_size[3]`
//! (sizes little-endian), then the payload, as ROOT's `R__zipMultipleAlgorithm`
//! writes it:
//!
//! | Setting | Tag, method | Payload |
//! |---|---|---|
//! | zlib, 1xx (0xx: the global default, zlib) | `ZL` 8 | zlib stream (header and Adler-32) |
//! | LZMA, 2xx | `XZ` 0 | `.xz` stream (LZMA2, CRC32 check; dictionary at most a quarter of the block) |
//! | old, 3xx | `CS` 8 | raw deflate (RFC 1951) |
//! | LZ4, 4xx | `L4` 1 | XXH64 of the block (big-endian, seed 0), then an LZ4 block |
//! | Zstandard, 5xx | `ZS` 1 | zstd frame |
//!
//! Every codec is pure Rust, decoded and encoded.

use std::io::{Read, Write};

use crate::core::error::{Error, ErrorKind, Result};

/// The codecs, as errors name them: ROOT's name, then the crate's.
const ZLIB: &str = "zlib (zlib-rs)";
const OLD_ROOT: &str = "ROOT's old deflate (zlib-rs)";
const LZ4: &str = "LZ4 (lz4_flex)";
const XZ: &str = "LZMA (lzma-rust2)";
const ZSTD: &str = "Zstandard (structured-zstd)";
/// Where a codec's bug is reported.
const ISSUES: &str = "https://github.com/mathieuouillon/rhizoid/issues";

/// A codec's decoder: a block's payload, its size once decoded, where to append it.
type Decoder = fn(&[u8], usize, &mut Vec<u8>) -> Result<()>;

/// The largest block: sizes are stored in 3 bytes.
const MAX_BLOCK: usize = 0xFF_FFFF;
const HEADER: usize = 9;
/// The most memory, in KiB, an xz stream may ask for: the dictionary of the
/// largest preset (64 MiB), and the decoder's own.
const XZ_MEMORY: u32 = 65 << 10;
/// Objects this small are never compressed, as in ROOT.
const MIN_COMPRESS: usize = 256;

/// A compression algorithm, as numbered in ROOT's settings.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Algorithm {
    /// zlib (deflate), algorithm 1; also 0, "use the global default".
    Zlib,
    /// LZMA (xz), algorithm 2.
    Lzma,
    /// ROOT's old algorithm (Chernyaev and Smirnov's deflate), algorithm 3:
    /// raw deflate, tagged `CS`.
    OldRoot,
    /// LZ4, algorithm 4.
    Lz4,
    /// Zstandard, algorithm 5.
    Zstd,
}

impl Algorithm {
    fn code(self) -> i32 {
        match self {
            Self::Zlib => 1,
            Self::Lzma => 2,
            Self::OldRoot => 3,
            Self::Lz4 => 4,
            Self::Zstd => 5,
        }
    }
}

/// A compression setting: an algorithm and a level, or none.
///
/// Fields are private, so an invalid setting cannot be constructed.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Compression {
    algorithm: Option<Algorithm>,
    level: u8,
}

impl Compression {
    /// No compression.
    pub const NONE: Self = Self {
        algorithm: None,
        level: 0,
    };

    /// zlib at level `L` (1–9), checked at compile time. ROOT's default is 1.
    pub const fn zlib<const L: u8>() -> Self {
        const { assert!(L >= 1 && L <= 9, "zlib level must be in 1..=9") };
        Self {
            algorithm: Some(Algorithm::Zlib),
            level: L,
        }
    }

    /// LZ4 at level `L` (1–9), checked at compile time.
    pub const fn lz4<const L: u8>() -> Self {
        const { assert!(L >= 1 && L <= 9, "lz4 level must be in 1..=9") };
        Self {
            algorithm: Some(Algorithm::Lz4),
            level: L,
        }
    }

    /// Zstandard at level `L` (1–9), checked at compile time. ROOT's
    /// recommended general-purpose setting is level 5 (505).
    ///
    /// As in ROOT, level `L` is the Zstandard library's level `2 L`; the
    /// encoder is pure Rust, and its files are as small as ROOT's: within
    /// 0.2 % on the baskets and pages of the test corpus.
    pub const fn zstd<const L: u8>() -> Self {
        const { assert!(L >= 1 && L <= 9, "zstd level must be in 1..=9") };
        Self {
            algorithm: Some(Algorithm::Zstd),
            level: L,
        }
    }

    /// LZMA at level `L` (1–9), checked at compile time: the smallest files,
    /// the slowest to write and read. ROOT's "smallest" setting is 207.
    pub const fn lzma<const L: u8>() -> Self {
        const { assert!(L >= 1 && L <= 9, "lzma level must be in 1..=9") };
        Self {
            algorithm: Some(Algorithm::Lzma),
            level: L,
        }
    }

    /// A setting chosen at run time.
    ///
    /// # Errors
    ///
    /// `ErrorKind::InvalidInput` if the level is not in `0..=9` (`0` means
    /// none).
    pub fn new(algorithm: Algorithm, level: u8) -> Result<Self> {
        match level {
            0 => Ok(Self::NONE),
            1..=9 => Ok(Self {
                algorithm: Some(algorithm),
                level,
            }),
            _ => Err(Error::invalid_input(format!(
                "compression level {level} is not in 0..=9"
            ))),
        }
    }

    /// The algorithm, or `None` for no compression.
    pub fn algorithm(self) -> Option<Algorithm> {
        self.algorithm
    }

    /// The level (0 = none).
    pub fn level(self) -> u8 {
        self.level
    }

    /// ROOT's integer form, `algorithm * 100 + level`.
    pub fn setting(self) -> i32 {
        self.algorithm
            .map_or(0, |a| a.code() * 100 + i32::from(self.level))
    }
}

impl Default for Compression {
    /// zlib level 2. ROOT's default is level 1 of the C zlib: zlib-rs at
    /// level 2 compresses as well as that and is faster, while its level 1
    /// leaves much data as it is.
    fn default() -> Self {
        Self::zlib::<2>()
    }
}

impl TryFrom<i32> for Compression {
    type Error = Error;

    /// Parses ROOT's `algorithm * 100 + level` form (e.g. `505` = Zstandard 5).
    fn try_from(setting: i32) -> Result<Self> {
        let (alg, level) = (setting / 100, setting % 100);
        let algorithm = match alg {
            0 | 1 => Algorithm::Zlib,
            2 => Algorithm::Lzma,
            3 => Algorithm::OldRoot,
            4 => Algorithm::Lz4,
            5 => Algorithm::Zstd,
            _ => {
                return Err(Error::invalid_input(format!(
                    "unknown compression setting {setting}"
                )));
            }
        };
        let level = u8::try_from(level)
            .map_err(|_| Error::invalid_input(format!("bad compression setting {setting}")))?;
        Self::new(algorithm, level)
    }
}

fn le24(b: &[u8]) -> usize {
    b.iter()
        .rev()
        .fold(0usize, |acc, &x| (acc << 8) | usize::from(x))
}

/// Decompresses a record's data into exactly `obj_len` bytes, walking the
/// 9-byte block headers.
pub(crate) fn decompress(data: &[u8], obj_len: usize) -> Result<Vec<u8>> {
    decompress_with(data, obj_len, false)
}

/// Decompresses data a checksum of its own already vouches for (an
/// `RNTuple` page's XXH3): zlib's Adler-32 of it is not computed again.
pub(crate) fn decompress_verified(data: &[u8], obj_len: usize) -> Result<Vec<u8>> {
    decompress_with(data, obj_len, true)
}

fn decompress_with(data: &[u8], obj_len: usize, verified: bool) -> Result<Vec<u8>> {
    let too_large = |n: usize| Error::limit_exceeded(format!("cannot allocate {n} bytes"));
    // Room for one block at once; for more as the blocks are found: a
    // record of a few bytes cannot reserve the gigabyte it claims.
    let mut out = Vec::new();
    out.try_reserve_exact(obj_len.min(MAX_BLOCK))
        .map_err(|_| too_large(obj_len))?;
    let mut pos = 0usize;
    while out.len() < obj_len {
        let header = data
            .get(pos..pos + HEADER)
            .ok_or_else(|| Error::unexpected_eof("truncated compression block header"))?;
        let (tag, method) = ([header[0], header[1]], header[2]);
        let c_size = le24(&header[3..6]);
        let u_size = le24(&header[6..9]);
        let payload = data
            .get(pos + HEADER..pos + HEADER + c_size)
            .ok_or_else(|| Error::unexpected_eof("truncated compression block"))?;
        if out.len() + u_size > obj_len {
            return Err(Error::decompress("blocks decompress to more than ObjLen"));
        }
        out.try_reserve(u_size).map_err(|_| too_large(obj_len))?;
        let start = out.len();
        let (codec, decode): (&str, Decoder) = match &tag {
            b"ZL" if verified => (ZLIB, zlib_decode_unchecked),
            b"ZL" => (ZLIB, zlib_decode),
            b"L4" => (LZ4, lz4_decode),
            b"ZS" => (ZSTD, zstd_decode),
            b"XZ" => (XZ, xz_decode),
            b"CS" => (OLD_ROOT, deflate_decode),
            _ => {
                return Err(Error::new(
                    ErrorKind::UnknownCompression,
                    format!(
                        "unknown compression tag {:?} (method {method})",
                        String::from_utf8_lossy(&tag)
                    ),
                ));
            }
        };
        guarded(ErrorKind::Decompress, codec, || {
            decode(payload, u_size, &mut out)
        })?;
        if out.len() - start != u_size {
            return Err(Error::decompress(format!(
                "block decompressed to {} bytes, expected {u_size}",
                out.len() - start
            )));
        }
        pos += HEADER + c_size;
    }
    Ok(out)
}

fn zlib_decode(payload: &[u8], _u_size: usize, out: &mut Vec<u8>) -> Result<()> {
    inflate(payload, out, true, "zlib")
}

/// A zlib stream without checking its Adler-32: its deflate data, after
/// its two-byte header (ROOT sets no preset dictionary), its four-byte
/// trailer not read.
fn zlib_decode_unchecked(payload: &[u8], u_size: usize, out: &mut Vec<u8>) -> Result<()> {
    match payload {
        // A header of no preset dictionary (FDICT, 0x20) whose check
        // bits hold.
        [cmf, flg, deflate @ ..]
            if cmf & 0x0F == 8
                && flg & 0x20 == 0
                && (u16::from(*cmf) << 8 | u16::from(*flg)) % 31 == 0 =>
        {
            inflate(deflate, out, false, "zlib")
        }
        _ => zlib_decode(payload, u_size, out),
    }
}

/// Inflates `payload` (a zlib stream, or raw deflate) into the room `out`
/// has after its bytes, in one call: no zeroed buffer, no growth. The
/// caller reserved `u_size` bytes, and checks that it got as many; a stream
/// that does not end in that room is an error.
fn inflate(payload: &[u8], out: &mut Vec<u8>, zlib: bool, what: &str) -> Result<()> {
    let mut d = flate2::Decompress::new(zlib);
    match d.decompress_vec(payload, out, flate2::FlushDecompress::Finish) {
        Ok(flate2::Status::StreamEnd) => Ok(()),
        Ok(_) => Err(Error::decompress(format!(
            "{what} stream is longer than its block, or cut short"
        ))),
        Err(e) => Err(Error::decompress(format!("{what} stream is corrupt")).with_source(e)),
    }
}

/// ROOT's old algorithm: raw deflate, no zlib header or checksum.
fn deflate_decode(payload: &[u8], u_size: usize, out: &mut Vec<u8>) -> Result<()> {
    let mut dec = flate2::read::DeflateDecoder::new(payload)
        .take(u64::try_from(u_size).unwrap_or(u64::MAX) + 1);
    dec.read_to_end(out)
        .map_err(|e| Error::decompress("deflate (CS) stream is corrupt").with_source(e))?;
    Ok(())
}

fn lz4_decode(payload: &[u8], u_size: usize, out: &mut Vec<u8>) -> Result<()> {
    let (checksum, block) = payload
        .split_at_checked(8)
        .ok_or_else(|| Error::unexpected_eof("truncated LZ4 checksum"))?;
    let expected = u64::from_be_bytes(
        checksum
            .try_into()
            .map_err(|_| Error::malformed("bad LZ4 checksum"))?,
    );
    if crate::CHECKSUMS && xxhash_rust::xxh64::xxh64(block, 0) != expected {
        return Err(Error::decompress("LZ4 block checksum mismatch"));
    }
    let start = out.len();
    out.resize(start + u_size, 0);
    let n = lz4_flex::block::decompress_into(block, &mut out[start..])
        .map_err(|e| Error::decompress("LZ4 block is corrupt").with_source(e))?;
    out.truncate(start + n);
    Ok(())
}

/// The first zstd frame of `payload`, decoded into `u_size` bytes of `out`,
/// where its matches are copied from too: the window a frame claims (up to
/// terabytes) is never allocated, as it is by the crate's streaming decoder.
fn zstd_decode(payload: &[u8], u_size: usize, out: &mut Vec<u8>) -> Result<()> {
    use structured_zstd::decoding::errors::FrameDecoderError;
    use structured_zstd::decoding::{FrameDecoder, find_frame_compressed_size};
    // Bytes after the frame are not looked at. Where a frame does not end,
    // the decoder says what is wrong with it.
    let frame = find_frame_compressed_size(payload)
        .ok()
        .and_then(|len| payload.get(..len))
        .unwrap_or(payload);
    let start = out.len();
    out.resize(start + u_size, 0);
    let n = FrameDecoder::new()
        .decode_all(frame, &mut out[start..])
        .map_err(|e| {
            let what = match e {
                FrameDecoderError::TargetTooSmall => {
                    format!("zstd frame holds more than its block's {u_size} bytes")
                }
                _ => "zstd frame is corrupt".to_owned(),
            };
            Error::decompress(what).with_source(e)
        })?;
    out.truncate(start + n);
    Ok(())
}

fn xz_decode(payload: &[u8], u_size: usize, out: &mut Vec<u8>) -> Result<()> {
    lzma_rust2::XzReader::new_mem_limit(payload, false, XZ_MEMORY)
        .take(u64::try_from(u_size).unwrap_or(u64::MAX) + 1)
        .read_to_end(out)
        .map_err(|e| Error::decompress("xz stream is corrupt").with_source(e))?;
    Ok(())
}

/// Compresses `block` as Zstandard at `level` and decompresses it again.
///
/// # Panics
///
/// If what comes back is not `block`: the fuzz target's finding.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_zstd(level: u8, block: &[u8]) {
    let frame = zstd_encode(block, level);
    let mut back = Vec::new();
    let decoded = zstd_decode(&frame, block.len(), &mut back);
    assert!(decoded.is_ok(), "level {level}: {decoded:?}");
    assert!(back == block, "level {level}: {} bytes differ", block.len());
}

/// What a zstd frame decodes to, if it is one of `u_size` bytes.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_zstd_frame(frame: &[u8], u_size: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    zstd_decode(frame, u_size, &mut out).ok()?;
    (out.len() == u_size).then_some(out)
}

/// The setting that compresses as `stored` was: its algorithm, by the tag
/// of its first block, at the level ROOT recommends for it (a block does
/// not say which it was made at). `None` for data that is not compressed.
pub(crate) fn setting_of(stored: &[u8]) -> Option<Compression> {
    let (algorithm, level) = match stored.get(..2)? {
        // zlib-rs at level 2 is the C library at ROOT's level 1.
        b"ZL" => return Some(Compression::default()),
        b"CS" => (Algorithm::OldRoot, 1),
        b"XZ" => (Algorithm::Lzma, 7),
        b"L4" => (Algorithm::Lz4, 4),
        b"ZS" => (Algorithm::Zstd, 5),
        _ => return None,
    };
    Compression::new(algorithm, level).ok()
}

/// The bytes that `stored` says it decompresses to, by the headers of its
/// blocks: `None` if it is not blocks from end to end.
pub(crate) fn unpacked_len(mut stored: &[u8]) -> Option<u64> {
    let mut all = 0_u64;
    while !stored.is_empty() {
        let header = stored.get(..HEADER)?;
        all = all.checked_add(u64::try_from(le24(&header[6..9])).ok()?)?;
        stored = stored.get(HEADER + le24(&header[3..6])..)?;
    }
    Some(all)
}

/// Compresses an object's data with ROOT's policy: nothing at level 0
/// or for `ObjLen ≤ 256`, and the whole object raw if any block fails to
/// shrink. Returns `None` when the data must be stored raw.
pub(crate) fn compress(setting: Compression, data: &[u8]) -> Result<Option<Vec<u8>>> {
    if data.len() <= MIN_COMPRESS {
        return Ok(None);
    }
    compress_basket(setting, data)
}

/// Compresses a basket's data: as [`compress`], but whatever its size, as
/// `TBasket::WriteBuffer` does.
pub(crate) fn compress_basket(setting: Compression, data: &[u8]) -> Result<Option<Vec<u8>>> {
    // A setting with an algorithm has a level of 1 to 9; empty data,
    // which nothing shrinks, is stored raw by the size check below.
    let Some(algorithm) = setting.algorithm else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(data.len() / 2);
    for block in data.chunks(MAX_BLOCK) {
        let level = setting.level;
        let (tag, method, body) = match algorithm {
            Algorithm::Zlib => (
                *b"ZL",
                8u8,
                guarded_encode(ZLIB, || zlib_encode(block, level))?,
            ),
            Algorithm::Lz4 => (*b"L4", 1u8, guarded_encode(LZ4, || Ok(lz4_encode(block)))?),
            Algorithm::Zstd => (
                *b"ZS",
                1u8,
                guarded_encode(ZSTD, || Ok(zstd_encode(block, level)))?,
            ),
            Algorithm::OldRoot => (
                *b"CS",
                8u8,
                guarded_encode(OLD_ROOT, || deflate_encode(block, level))?,
            ),
            Algorithm::Lzma => (
                *b"XZ",
                0u8,
                guarded_encode(XZ, || lzma_encode(block, level))?,
            ),
        };
        // Not smaller: stored raw (then never past `MAX_BLOCK` either).
        if body.len() >= block.len() {
            return Ok(None);
        }
        out.extend_from_slice(&tag);
        out.push(method);
        out.extend_from_slice(&le24_bytes(body.len()));
        out.extend_from_slice(&le24_bytes(block.len()));
        out.extend_from_slice(&body);
    }
    // Readers take a record whose stored size equals its object size for
    // uncompressed (`fNbytes - fKeylen < fObjLen` means compressed), so
    // the compressed form must be strictly smaller, headers included.
    if out.len() >= data.len() {
        return Ok(None);
    }
    Ok(Some(out))
}

fn guarded_encode(
    codec: &'static str,
    encode: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    guarded(ErrorKind::Compress, codec, encode)
}

/// Runs a codec, and makes its panic an error of `kind`: the codecs are
/// other crates', and a bug of theirs (or a stream that trips one) must
/// not end the program. What the codec wrote before panicking is dropped
/// by the caller, which returns the error. Nothing is caught when the
/// program is built with `panic = "abort"`: it then ends there.
fn guarded<T>(kind: ErrorKind, codec: &'static str, run: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|payload| {
        let why = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".to_owned());
        let doing = if kind == ErrorKind::Compress {
            "compressing"
        } else {
            "decompressing"
        };
        Err(Error::new(
            kind,
            format!(
                "the {codec} codec panicked {doing} a block ({why}): a bug in the codec, \
                 caught; please report it at {ISSUES}, with the file or data that caused it"
            ),
        ))
    })
}

fn le24_bytes(n: usize) -> [u8; 3] {
    let b = n.to_le_bytes();
    [b[0], b[1], b[2]]
}

/// A codec's own error while compressing (writing to memory cannot fail
/// otherwise).
fn encode_failed(e: std::io::Error) -> Error {
    Error::new(ErrorKind::Compress, "a codec failed to compress a block").with_source(e)
}

fn zlib_encode(block: &[u8], level: u8) -> Result<Vec<u8>> {
    let mut enc =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(u32::from(level)));
    enc.write_all(block).map_err(encode_failed)?;
    enc.finish().map_err(encode_failed)
}

fn deflate_encode(block: &[u8], level: u8) -> Result<Vec<u8>> {
    let mut enc =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(u32::from(level)));
    enc.write_all(block).map_err(encode_failed)?;
    enc.finish().map_err(encode_failed)
}

/// An `.xz` stream as ROOT's `R__zipLZMA` writes it: LZMA2 at preset `level`,
/// a CRC32 check, and a dictionary no larger than a quarter of the block
/// (at least the minimum): presets' dictionaries (up to 64 MiB) are
/// costly for small blocks.
fn lzma_encode(block: &[u8], level: u8) -> Result<Vec<u8>> {
    let mut options = lzma_rust2::XzOptions::with_preset(u32::from(level));
    options.set_check_sum_type(lzma_rust2::CheckType::Crc32);
    let quarter = u32::try_from(block.len() / 4)
        .unwrap_or(u32::MAX)
        .max(lzma_rust2::DICT_SIZE_MIN);
    let dict = &mut options.lzma_options.dict_size;
    *dict = (*dict).min(quarter);
    let mut enc = lzma_rust2::XzWriter::new(Vec::with_capacity(block.len() / 2), options)
        .map_err(encode_failed)?;
    enc.write_all(block).map_err(encode_failed)?;
    enc.finish().map_err(encode_failed)
}

/// A zstd frame at the Zstandard level ROOT asks for: twice ROOT's
/// (`R__zipZSTD`), so 2 to 18.
fn zstd_encode(block: &[u8], level: u8) -> Vec<u8> {
    let level = structured_zstd::encoding::CompressionLevel::Level(2 * i32::from(level));
    structured_zstd::encoding::compress_slice_to_vec(block, level)
}

fn lz4_encode(block: &[u8]) -> Vec<u8> {
    let compressed = lz4_flex::block::compress(block);
    let mut body = Vec::with_capacity(8 + compressed.len());
    body.extend_from_slice(&xxhash_rust::xxh64::xxh64(&compressed, 0).to_be_bytes());
    body.extend_from_slice(&compressed);
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    #[expect(clippy::panic, reason = "a codec's panic is what is caught")]
    fn a_codec_s_panic_is_an_error() {
        let e = guarded_encode(ZSTD, || panic!("index out of bounds")).expect_err("caught");
        assert_eq!(e.kind(), ErrorKind::Compress);
        assert!(
            e.to_string().contains(
                "the Zstandard (structured-zstd) codec panicked compressing a block (index out of \
                 bounds): a bug in the codec, caught; please report it at \
                 https://github.com/mathieuouillon/rhizoid/issues, with the file or data that \
                 caused it"
            ),
            "{e}"
        );
        let e = guarded(ErrorKind::Decompress, XZ, || -> Result<()> {
            panic!("{}", String::from("overflow"))
        })
        .expect_err("caught");
        assert_eq!(e.kind(), ErrorKind::Decompress);
        assert!(
            e.to_string()
                .contains("the LZMA (lzma-rust2) codec panicked decompressing a block (overflow)"),
            "{e}"
        );
        let fine = guarded(ErrorKind::Compress, LZ4, || Ok(7)).expect("passes through");
        assert_eq!(fine, 7);
    }

    fn sample(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| u8::try_from(i % 7).unwrap_or(0) * 3)
            .collect()
    }

    /// Bytes that look like a tree's: counters and slowly changing values,
    /// with no two stretches quite alike.
    fn tree_like(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_u32;
        (0..len / 8)
            .flat_map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let count = u32::try_from(i / 3).expect("small");
                let noise = (state >> 20) & 0xFF;
                [count.to_be_bytes(), (1000 + noise).to_be_bytes()].concat()
            })
            .collect()
    }

    fn zstd_round_trip(input: &[u8], level: u8) -> Vec<u8> {
        let frame = zstd_encode(input, level);
        let mut back = Vec::new();
        zstd_decode(&frame, input.len(), &mut back).expect("decodes");
        assert_eq!(back, input, "level {level}: {} bytes", input.len());
        assert_eq!(ruzstd_decode(&frame, input.len()).as_deref(), Some(input));
        frame
    }

    /// What ruzstd, a decoder with other code, reads of a frame: up to one
    /// byte more than `u_size`.
    fn ruzstd_decode(frame: &[u8], u_size: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        ruzstd::decoding::StreamingDecoder::new(frame)
            .ok()?
            .take(u64::try_from(u_size).expect("small") + 1)
            .read_to_end(&mut out)
            .ok()?;
        Some(out)
    }

    /// A block of `n` bytes of 7, the last of its frame: `n` and 7.
    fn zstd_run(n: u32) -> Vec<u8> {
        let [a, b, c, _] = (n << 3 | 0b011).to_le_bytes();
        vec![a, b, c, 7]
    }

    /// A zstd frame made by hand: its descriptor, the header's other
    /// fields, then its blocks.
    fn zstd_frame(descriptor: u8, fields: &[u8], blocks: &[u8]) -> Vec<u8> {
        [&[0x28, 0xB5, 0x2F, 0xFD, descriptor], fields, blocks].concat()
    }

    /// The error of a zstd payload read as a block of `u_size` bytes, with
    /// what the decoder says.
    fn zstd_error(payload: &[u8], u_size: usize) -> String {
        let e = zstd_decode(payload, u_size, &mut Vec::new()).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Decompress);
        let source = std::error::Error::source(&e).expect("the decoder's error");
        format!("{e}: {source}")
    }

    /// The window a frame claims is not allocated: one of 1 GiB reads, which
    /// a decoder that holds the window refuses (past 128 MiB), and larger
    /// claims are errors. The byte of the window is its power of two less
    /// 10, times 8.
    #[test]
    fn huge_zstd_windows_are_not_allocated() {
        for power in [10, 20, 27, 30] {
            let frame = zstd_frame(0, &[(power - 10) << 3], &zstd_run(1000));
            let mut out = vec![1, 2];
            zstd_decode(&frame, 1000, &mut out).expect("reads");
            assert_eq!(out, [&[1, 2][..], &[7; 1000]].concat(), "2^{power}");
        }
        for window in [0xB0, 0xFF] {
            let e = zstd_error(&zstd_frame(0, &[window], &zstd_run(1000)), 1000);
            assert!(e.starts_with("zstd frame is corrupt: "), "{e}");
        }
        // The same in one segment, whose window is its size: 1 TiB.
        let size = (1_u64 << 40).to_le_bytes();
        let e = zstd_error(&zstd_frame(0xE0, &size, &zstd_run(1000)), 1000);
        assert!(e.starts_with("zstd frame is corrupt: "), "{e}");
    }

    /// A frame is read into its block's room and no further, whatever size
    /// it declares, or none; one that is shorter is left to `decompress`.
    #[test]
    fn zstd_frames_of_another_size_are_refused() {
        let more = "zstd frame holds more than its block's 1000 bytes: ";
        let undeclared = zstd_frame(0, &[0x50], &zstd_run(1001));
        assert!(zstd_error(&undeclared, 1000).starts_with(more));
        let declared = |size: u32, run| {
            zstd_frame(
                0x80,
                &[&[0x50], &size.to_le_bytes()[..]].concat(),
                &zstd_run(run),
            )
        };
        assert!(zstd_error(&declared(1001, 1001), 1000).starts_with(more));
        assert!(zstd_error(&declared(0, 1001), 1000).starts_with(more));
        // A frame that breaks its own promise.
        let e = zstd_error(&declared(999, 1000), 1000);
        assert!(e.starts_with("zstd frame is corrupt: "), "{e}");

        let short = zstd_frame(0, &[0x50], &zstd_run(999));
        let mut block = b"ZS\x01".to_vec();
        block.extend(le24_bytes(short.len()));
        block.extend(le24_bytes(1000));
        block.extend(short);
        let e = decompress(&block, 1000).expect_err("short").to_string();
        assert_eq!(e, "block decompressed to 999 bytes, expected 1000");
    }

    /// Only a block's first frame is read, as ROOT writes one: what follows
    /// it is not looked at, and a skippable frame holds nothing.
    #[test]
    fn a_zstd_block_is_its_first_frame() {
        let half = zstd_frame(0, &[0x50], &zstd_run(500));
        let read = |payload: &[u8]| {
            let mut out = Vec::new();
            zstd_decode(payload, 1000, &mut out).expect("reads");
            out.len()
        };
        assert_eq!(read(&[&half[..], b"junk"].concat()), 500);
        assert_eq!(read(&[&half[..], &half].concat()), 500);
        let skipped = [0x50, 0x2A, 0x4D, 0x18, 2, 0, 0, 0, 1, 2];
        assert_eq!(read(&[&skipped[..], &half].concat()), 0);
        // One that says it is longer than the block, and a dictionary
        // nobody gave.
        zstd_error(&skipped[..9], 1000);
        zstd_error(&zstd_frame(1, &[0x50, 9], &zstd_run(1000)), 1000);
    }

    /// Damaged frames of every level: an error, or the bytes ruzstd reads,
    /// never a panic.
    #[test]
    fn damaged_zstd_frames_read_as_ruzstd_reads_them() {
        let input = tree_like(20_000);
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            usize::try_from(x % u64::try_from(n).expect("small")).expect("small")
        };
        let (mut read, mut refused) = (0, 0);
        for level in 1..=9 {
            let frame = zstd_encode(&input, level);
            for _ in 0..300 {
                let mut damaged = frame.clone();
                for _ in 0..=below(3) {
                    // Half of them where the headers and tables are.
                    let within = [damaged.len(), 200][below(2)];
                    damaged[below(within)] = below(256).to_le_bytes()[0];
                }
                if below(5) == 0 {
                    damaged.truncate(below(frame.len()));
                }
                let mut ours = Vec::new();
                match zstd_decode(&damaged, input.len(), &mut ours) {
                    Ok(()) if ours.len() == input.len() => {
                        read += 1;
                        let theirs = ruzstd_decode(&damaged, input.len());
                        assert!(theirs == Some(ours), "level {level}: {damaged:?}");
                    }
                    _ => refused += 1,
                }
            }
        }
        assert!(
            read > 100 && refused > 100,
            "{read} read, {refused} refused"
        );
    }

    /// Every level, on inputs from nothing to several Zstandard blocks
    /// (128 KiB each), reads back, and with ruzstd, another decoder, too.
    #[test]
    fn zstd_round_trips_at_every_level() {
        let inputs = [
            Vec::new(),
            vec![7],
            b"abc".to_vec(),
            vec![0; 300_000],
            tree_like(2_000_000),
            (0..=255).cycle().take(70_000).collect(),
        ];
        for level in 1..=9 {
            for input in &inputs {
                zstd_round_trip(input, level);
            }
        }
    }

    /// ROOT's levels are the library's 2 to 18: higher ones search harder.
    #[test]
    fn higher_zstd_levels_compress_more() {
        let input = tree_like(400_000);
        let [one, five, nine] = [1, 5, 9].map(|l| zstd_round_trip(&input, l).len());
        assert!(five < one, "{five} vs {one}");
        assert!(nine < five, "{nine} vs {five}");
    }

    /// Each of ROOT's levels is the library's level twice as high, frame
    /// for frame (and the input is one on which levels give other frames).
    #[test]
    fn zstd_levels_are_twice_roots() {
        use structured_zstd::encoding::{CompressionLevel, compress_slice_to_vec};
        let input = tree_like(1 << 16);
        let at = |level: i32| compress_slice_to_vec(&input, CompressionLevel::Level(level));
        for level in 1..=9_u8 {
            let twice = at(2 * i32::from(level));
            assert!(zstd_encode(&input, level) == twice, "level {level}");
        }
        assert!(
            (1..=9).any(|level| at(2 * level) != at(level + 2)),
            "every level gives the same frame as another"
        );
    }

    /// The largest block ROOT's header holds, at the deepest level, and a
    /// second block after it.
    #[test]
    fn largest_zstd_blocks_round_trip() {
        let data = tree_like(MAX_BLOCK + 4097);
        let stored = compress_basket(Compression::zstd::<9>(), &data)
            .expect("ok")
            .expect("smaller");
        let second =
            usize::from(stored[3]) | usize::from(stored[4]) << 8 | usize::from(stored[5]) << 16;
        assert_eq!(&stored[HEADER + second..][..2], b"ZS", "two blocks");
        assert_eq!(decompress(&stored, data.len()).expect("decompress"), data);
    }

    #[test]
    fn stored_data_names_its_algorithm() {
        let data = sample(5000);
        for setting in WRITABLE {
            let stored = compress(setting, &data).expect("ok").expect("smaller");
            let found = setting_of(&stored).expect("compressed");
            assert_eq!(found.algorithm(), setting.algorithm());
            let again = compress(found, &data).expect("ok").expect("smaller");
            assert_eq!(decompress(&again, data.len()).expect("decompress"), data);
        }
        assert_eq!(setting_of(&data), None);
        assert_eq!(setting_of(b"Z"), None);
    }

    #[test]
    fn settings_keep_their_level() {
        assert_eq!(Compression::zlib::<4>().level(), 4);
        assert_eq!(Compression::NONE.level(), 0);
        assert_eq!(Compression::new(Algorithm::Lzma, 7).expect("7").level(), 7);
    }

    /// Nothing to compress, or nothing gained: stored as it is.
    #[test]
    fn baskets_that_do_not_shrink_stay_raw() {
        assert!(
            compress_basket(Compression::zlib::<1>(), &[])
                .expect("ok")
                .is_none()
        );
        // Incompressible bytes (a xorshift sequence).
        let mut x = 0x2545_F491_4F6C_DD1D_u64;
        let noise: Vec<u8> = (0..4096)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[0]
            })
            .collect();
        for c in [
            Compression::zlib::<9>(),
            Compression::lz4::<1>(),
            Compression::zstd::<1>(),
        ] {
            assert!(compress_basket(c, &noise).expect("ok").is_none(), "{c:?}");
        }
    }

    /// An xz stream is checked to its end: damage anywhere is an error, or
    /// changes nothing, and a dictionary larger than any encoder's is refused
    /// before it is allocated.
    #[test]
    fn damaged_xz_streams_are_refused() {
        let data = sample(3000);
        let xz = lzma_encode(&data, 1).expect("xz");
        // As `decompress` reads it: a block of another length is refused.
        let read = |xz: &[u8]| {
            let mut out = Vec::new();
            xz_decode(xz, data.len(), &mut out).is_ok_and(|()| out.len() == data.len())
        };
        assert!(read(&xz));
        for at in 0..xz.len() {
            let mut damaged = xz.clone();
            damaged[at] ^= 0xFF;
            assert!(!read(&damaged), "byte {at} of {}", xz.len());
            assert!(!read(&xz[..at]), "cut at {at}");
        }
        // The block header: its size, flags, the filter (LZMA2, one byte of
        // properties: the dictionary), padding and a CRC32.
        assert_eq!(xz[12..16], [2, 0, 0x21, 1]);
        let with_dictionary = |bits: u8| {
            let mut xz = xz.clone();
            xz[16] = bits;
            let crc = crc32(&xz[12..20]).to_le_bytes();
            xz[20..24].copy_from_slice(&crc);
            xz_decode(&xz, data.len(), &mut Vec::new())
        };
        // 64 MiB, the largest preset's, and 96 MiB.
        assert!(with_dictionary(28).is_ok(), "{:?}", with_dictionary(28));
        assert!(with_dictionary(29).is_err());
    }

    /// CRC-32, as xz stores it.
    fn crc32(data: &[u8]) -> u32 {
        !data.iter().fold(u32::MAX, |crc, b| {
            (0..8).fold(crc ^ u32::from(*b), |c, _| {
                if c & 1 == 1 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                }
            })
        })
    }

    /// A block that holds more than its header says is refused, not cut.
    #[test]
    fn blocks_longer_than_their_header_are_refused() {
        let data = sample(10_000);
        let old = Compression::new(Algorithm::OldRoot, 1).expect("CS");
        for c in [
            Compression::zlib::<1>(),
            old,
            Compression::lzma::<1>(),
            Compression::zstd::<1>(),
        ] {
            let mut block = compress_basket(c, &data).expect("ok").expect("compressed");
            assert!(decompress(&block, data.len()).is_ok(), "{c:?}");
            // The uncompressed size: bytes 6..9, little-endian.
            let short = data.len() - 1;
            block[6..9].copy_from_slice(&short.to_le_bytes()[..3]);
            assert!(decompress(&block, short).is_err(), "{c:?}");
        }
    }

    /// Of a page its own checksum vouches for, a bad Adler-32 is not
    /// looked at; a header ROOT never writes is still refused.
    #[test]
    fn verified_zlib_skips_only_the_adler_32() {
        let data = sample(5000);
        let block = compress(Compression::zlib::<1>(), &data)
            .expect("ok")
            .expect("compressible");
        let mut bad = block.clone();
        *bad.last_mut().expect("trailer") ^= 0xFF;
        assert!(decompress(&bad, data.len()).is_err());
        assert_eq!(
            decompress_verified(&bad, data.len()).expect("unchecked"),
            data
        );
        assert_eq!(decompress_verified(&block, data.len()).expect("good"), data);
        // CMF and FLG are bytes 9 and 10: method 9, a preset dictionary,
        // bad check bits.
        for (cmf, flg) in [(0x79, 0x18), (0x78, 0x20), (0x78, 0x02)] {
            let mut b = block.clone();
            (b[9], b[10]) = (cmf, flg);
            assert!(
                decompress_verified(&b, data.len()).is_err(),
                "{cmf:#x} {flg:#x}"
            );
        }
    }

    /// A block of nothing: a stream that ends with no room to write in.
    #[test]
    fn empty_zlib_blocks_decode() {
        let stream = zlib_encode(&[], 1).expect("encode");
        for verified in [false, true] {
            let mut out = Vec::new();
            if verified {
                zlib_decode_unchecked(&stream, 0, &mut out).expect("empty");
            } else {
                zlib_decode(&stream, 0, &mut out).expect("empty");
            }
            assert_eq!(out, [0_u8; 0]);
        }
    }

    #[test]
    fn small_objects_stay_raw() {
        assert!(
            compress(Compression::zlib::<1>(), &sample(256))
                .expect("ok")
                .is_none()
        );
        assert!(
            compress(Compression::NONE, &sample(10_000))
                .expect("ok")
                .is_none()
        );
    }

    #[test]
    fn every_algorithm_is_a_setting() {
        for algorithm in [
            Algorithm::Zlib,
            Algorithm::Lzma,
            Algorithm::OldRoot,
            Algorithm::Lz4,
            Algorithm::Zstd,
        ] {
            let s = Compression::new(algorithm, 5).expect("level 5");
            assert_eq!(Compression::try_from(s.setting()).expect("parse"), s);
            // Level 0 is no compression, whatever the algorithm.
            assert_eq!(
                Compression::new(algorithm, 0).expect("none"),
                Compression::NONE
            );
            let err = Compression::new(algorithm, 10).expect_err("level 10");
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn incompressible_data_stays_raw() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let noise: Vec<u8> = (0..4096)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[0]
            })
            .collect();
        assert!(
            compress(Compression::zlib::<9>(), &noise)
                .expect("ok")
                .is_none()
        );
    }

    #[test]
    fn settings_parse_like_root() {
        assert_eq!(
            Compression::try_from(505).expect("zstd").algorithm(),
            Some(Algorithm::Zstd)
        );
        assert_eq!(Compression::try_from(101).expect("zlib").setting(), 101);
        assert_eq!(Compression::try_from(0).expect("none"), Compression::NONE);
        assert!(Compression::try_from(250).is_err());
        assert!(Compression::new(Algorithm::Zlib, 12).is_err());
    }

    #[test]
    fn unknown_tag_is_reported() {
        let mut data = b"QQ\x08".to_vec();
        data.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0]);
        assert_eq!(
            decompress(&data, 1).expect_err("unknown").kind(),
            ErrorKind::UnknownCompression
        );
    }

    #[test]
    fn lz4_checksum_is_verified() {
        let data = sample(5000);
        let mut c = compress(Compression::lz4::<4>(), &data)
            .expect("ok")
            .expect("compressible");
        let last = c.len() - 1;
        c[last] ^= 0xFF;
        assert!(decompress(&c, data.len()).is_err());
    }

    /// Every setting the writer produces.
    const WRITABLE: [Compression; 6] = [
        Compression::lzma::<6>(),
        Compression::zlib::<1>(),
        Compression::zlib::<6>(),
        Compression::lz4::<1>(),
        Compression::zstd::<5>(),
        Compression {
            algorithm: Some(Algorithm::OldRoot),
            level: 6,
        },
    ];

    #[test]
    fn blocks_have_root_s_tags() {
        let data = sample(5000);
        let heads: [&[u8]; 6] = [
            b"XZ\x00", b"ZL\x08", b"ZL\x08", b"L4\x01", b"ZS\x01", b"CS\x08",
        ];
        for (setting, head) in WRITABLE.iter().zip(heads) {
            let c = compress(*setting, &data)
                .expect("ok")
                .expect("compressible");
            assert_eq!(&c[..3], head, "{setting:?}");
            assert_eq!(le24(&c[6..9]), data.len(), "{setting:?}");
            assert_eq!(le24(&c[3..6]) + HEADER, c.len(), "{setting:?}");
        }
    }

    /// Larger than a block: split at 16 MiB - 1, as ROOT does.
    #[test]
    fn large_objects_span_blocks() {
        let data = sample(MAX_BLOCK + 1000);
        for setting in [WRITABLE[4], WRITABLE[5]] {
            let c = compress(setting, &data).expect("ok").expect("compressible");
            assert_eq!(le24(&c[6..9]), MAX_BLOCK);
            assert_eq!(decompress(&c, data.len()).expect("decompress"), data);
        }
    }

    proptest! {
        #[test]
        fn every_writable_codec_round_trips(len in 257usize..70_000, which in 0usize..6) {
            let data = sample(len);
            let setting = WRITABLE[which];
            let c = compress(setting, &data).expect("ok").expect("compressible");
            prop_assert!(c.len() < data.len());
            prop_assert_eq!(decompress(&c, data.len()).expect("decompress"), data);
        }

        /// Baskets of any size: compressed only when strictly smaller,
        /// headers included, so readers never take them for raw.
        #[test]
        fn small_baskets_round_trip(
            data in proptest::collection::vec(prop_oneof![Just(0u8), Just(0xF9), any::<u8>()], 0..300),
            which in 0usize..6,
        ) {
            let setting = WRITABLE[which];
            if let Some(c) = compress_basket(setting, &data).expect("ok") {
                prop_assert!(c.len() < data.len());
                prop_assert_eq!(decompress(&c, data.len()).expect("decompress"), data);
            }
        }

        #[test]
        fn garbage_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..200), obj_len in 0usize..1000) {
            let _ = decompress(&bytes, obj_len);
        }
    }
}
