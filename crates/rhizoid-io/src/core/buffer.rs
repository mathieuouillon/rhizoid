//! Big-endian cursors over untrusted bytes: [`RBuffer`] reads, [`WBuffer`] writes.
//!
//! Every read is bounds-checked and returns `Result`; nothing indexes a slice
//! directly.

use rhizoid_source::FileOffset;

use super::error::{Context, Error, Result};

/// A big-endian read cursor.
///
/// `origin` is the position of `data[0]` counted from the start of the key
/// that holds it: ROOT's class tags and back-references count from there
///, so the constructor requires it. `base` is the file offset of
/// `data[0]`, used only in error messages.
#[derive(Debug, Clone)]
pub(crate) struct RBuffer<'a> {
    data: &'a [u8],
    /// `data`, and what is after it where it was cut ([`until`](Self::until)).
    whole: &'a [u8],
    pos: usize,
    origin: u32,
    base: Option<FileOffset>,
}

impl<'a> RBuffer<'a> {
    /// Creates a cursor. `origin` is where `data` starts within its key.
    pub(crate) fn new(data: &'a [u8], origin: u32) -> Self {
        Self {
            data,
            whole: data,
            pos: 0,
            origin,
            base: None,
        }
    }

    /// Records the file offset of `data[0]`, for error messages.
    #[must_use]
    pub(crate) fn at(mut self, base: FileOffset) -> Self {
        self.base = Some(base);
        self
    }

    /// Current position counted from the start of the key (`origin + pos`).
    pub(crate) fn key_position(&self) -> Result<u32> {
        u32::try_from(self.pos)
            .ok()
            .and_then(|p| p.checked_add(self.origin))
            .ok_or_else(|| Error::limit_exceeded("buffer position exceeds 32 bits"))
    }

    /// Current position in `data`.
    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    /// Moves to `pos` in `data` (at most its length).
    pub(crate) fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() {
            return Err(self.eof(pos - self.pos.min(pos)));
        }
        self.pos = pos;
        Ok(())
    }

    /// The same cursor, ending at `end` (at most its length): what an object
    /// of a known extent is read from.
    pub(crate) fn until(&self, end: usize) -> Self {
        let mut c = self.clone();
        c.data = self.data.get(..end).unwrap_or(self.data);
        c
    }

    /// The bytes from `start` to the current position.
    pub(crate) fn since(&self, start: usize) -> &'a [u8] {
        self.data.get(start..self.pos).unwrap_or_default()
    }

    /// The file offset of the current position, when known.
    pub(crate) fn file_offset(&self) -> Option<FileOffset> {
        self.here()
    }

    /// All the bytes, read or not, those after the [end](Self::until) of this
    /// cursor too, and where the first is in its key.
    pub(crate) fn whole(&self) -> (&'a [u8], u32) {
        (self.whole, self.origin)
    }

    /// Reads the next `u32` without consuming it.
    pub(crate) fn peek_u32(&self) -> Result<u32> {
        let mut c = self.clone();
        c.read_u32()
    }

    /// Length of the whole buffer.
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    /// Bytes left to read.
    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn here(&self) -> Option<FileOffset> {
        let pos = u64::try_from(self.pos).ok()?;
        self.base?.checked_add(pos)
    }

    #[cold]
    fn eof(&self, needed: usize) -> Error {
        let e = Error::unexpected_eof(format!(
            "unexpected end of buffer (needed {needed}, had {})",
            self.remaining()
        ));
        match self.here() {
            Some(o) => e.with_context(Context::Offset(o)),
            None => e,
        }
    }

    /// Takes the next `n` bytes.
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or_else(|| self.eof(n))?;
        let s = self.data.get(self.pos..end).ok_or_else(|| self.eof(n))?;
        self.pos = end;
        Ok(s)
    }

    /// Skips `n` bytes.
    pub(crate) fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let s = self.take(N)?;
        <[u8; N]>::try_from(s).map_err(|_| self.eof(N))
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8> {
        Ok(u8::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_i16(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_i8(&mut self) -> Result<i8> {
        Ok(i8::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_be_bytes(self.array()?))
    }
    pub(crate) fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_be_bytes(self.array()?))
    }

    /// Reads a NUL-terminated string (class names after `kNewClassTag`).
    pub(crate) fn read_cstring(&mut self, max: usize) -> Result<String> {
        let rest = self.data.get(self.pos..).unwrap_or_default();
        let window = rest.get(..max.min(rest.len())).unwrap_or_default();
        let n = window
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| Error::malformed("unterminated class name"))?;
        let s = String::from_utf8_lossy(self.take(n)?).into_owned();
        self.skip(1)?;
        Ok(s)
    }

    /// Reads a non-negative `i32` (a length or count on disk) as `u32`.
    pub(crate) fn read_len32(&mut self, what: &'static str) -> Result<u32> {
        let at = self.here();
        let v = self.read_i32()?;
        u32::try_from(v).map_err(|_| {
            let e = Error::malformed(format!("negative {what} ({v})"));
            match at {
                Some(o) => e.with_context(Context::Offset(o)),
                None => e,
            }
        })
    }

    /// Reads a file offset stored in 4 (`large == false`) or 8 bytes.
    pub(crate) fn read_seek(&mut self, large: bool) -> Result<FileOffset> {
        let at = self.here();
        let v: i64 = if large {
            self.read_i64()?
        } else {
            i64::from(self.read_i32()?)
        };
        let v = u64::try_from(v).map_err(|_| {
            let e = Error::malformed(format!("negative file offset ({v})"));
            match at {
                Some(o) => e.with_context(Context::Offset(o)),
                None => e,
            }
        })?;
        Ok(FileOffset::new(v))
    }

    /// Reads a ROOT string: one length byte, or 255 followed by an `i32`
    /// length. Invalid UTF-8 is replaced, as names are nearly always ASCII.
    pub(crate) fn read_string(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(self.read_string_bytes()?).into_owned())
    }

    /// A count, or a length, of what is in memory.
    pub(crate) fn read_count(&mut self, what: &'static str) -> Result<usize> {
        usize::try_from(self.read_len32(what)?)
            .map_err(|_| Error::malformed(format!("{what} does not fit in memory")))
    }

    /// The bytes of a ROOT string.
    pub(crate) fn read_string_bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.read_u8()?;
        let len = if n == 255 {
            self.read_count("string length")?
        } else {
            usize::from(n)
        };
        self.take(len)
    }
}

/// Appends values, each as its bytes: in chunks, so that the loop is
/// vectorised.
pub(crate) fn push_chunks<T: Copy, const S: usize>(
    values: &[T],
    out: &mut Vec<u8>,
    bytes: impl Fn(T) -> [u8; S],
) {
    let start = out.len();
    out.resize(start + values.len() * S, 0);
    let (chunks, _) = out
        .get_mut(start..)
        .unwrap_or_default()
        .as_chunks_mut::<S>();
    for (chunk, value) in chunks.iter_mut().zip(values) {
        *chunk = bytes(*value);
    }
}

/// A big-endian write buffer.
///
/// `origin` is where `data[0]` will sit within its key, mirroring
/// [`RBuffer`]: class tags written into the buffer count from the key start.
#[derive(Debug, Default, Clone)]
pub(crate) struct WBuffer {
    data: Vec<u8>,
    origin: u32,
    /// Where tags naming a place in the buffer were written (an object's,
    /// a class's): what moves with the buffer, in a basket.
    map_refs: Vec<usize>,
}

impl WBuffer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A buffer whose first byte sits at `origin` within its key.
    pub(crate) fn with_origin(origin: u32) -> Self {
        Self {
            data: Vec::new(),
            origin,
            map_refs: Vec::new(),
        }
    }

    /// Writes a tag that names a place in the buffer, counted from its
    /// origin: an object's, or a class's (with its mask bit).
    pub(crate) fn write_map_ref(&mut self, tag: u32) {
        self.map_refs.push(self.data.len());
        self.write_u32(tag);
    }

    /// Writes such a tag over the four bytes at `at` (a position in this
    /// buffer).
    pub(crate) fn patch_map_ref(&mut self, at: usize, tag: u32) -> Result<()> {
        self.patch_u32(at, tag)?;
        self.map_refs.push(at);
        Ok(())
    }

    /// What was written.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data
    }

    /// Where the first byte is in its key.
    pub(crate) fn origin(&self) -> u32 {
        self.origin
    }

    /// Where such tags were written, in the buffer.
    pub(crate) fn map_refs(&self) -> &[usize] {
        &self.map_refs
    }

    /// Current position counted from the start of the key.
    pub(crate) fn key_position(&self) -> Result<u32> {
        u32::try_from(self.data.len())
            .ok()
            .and_then(|p| p.checked_add(self.origin))
            .ok_or_else(|| Error::limit_exceeded("object exceeds 4 GiB"))
    }

    /// Overwrites four bytes at `at` (a position in this buffer).
    pub(crate) fn patch_u32(&mut self, at: usize, v: u32) -> Result<()> {
        self.data
            .get_mut(at..at + 4)
            .ok_or_else(|| Error::malformed("patch slot out of range"))?
            .copy_from_slice(&v.to_be_bytes());
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    pub(crate) fn into_inner(self) -> Vec<u8> {
        self.data
    }

    pub(crate) fn write_bytes(&mut self, b: &[u8]) {
        self.data.extend_from_slice(b);
    }
    pub(crate) fn write_u8(&mut self, v: u8) {
        self.data.push(v);
    }
    pub(crate) fn write_i16(&mut self, v: i16) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_u16(&mut self, v: u16) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_i64(&mut self, v: i64) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_i8(&mut self, v: i8) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_f32(&mut self, v: f32) {
        self.write_bytes(&v.to_be_bytes());
    }
    pub(crate) fn write_f64(&mut self, v: f64) {
        self.write_bytes(&v.to_be_bytes());
    }

    /// Writes a NUL-terminated string.
    pub(crate) fn write_cstring(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
        self.write_u8(0);
    }

    /// Writes a length or count as a non-negative `i32`.
    pub(crate) fn write_len32(&mut self, v: u32) -> Result<()> {
        let v = i32::try_from(v)
            .map_err(|_| Error::limit_exceeded("value too large for a 32-bit field"))?;
        self.write_i32(v);
        Ok(())
    }

    /// Writes a file offset in 4 or 8 bytes.
    pub(crate) fn write_seek(&mut self, v: FileOffset, large: bool) -> Result<()> {
        if large {
            let v =
                i64::try_from(v.get()).map_err(|_| Error::limit_exceeded("offset too large"))?;
            self.write_i64(v);
        } else {
            let v = i32::try_from(v.get())
                .map_err(|_| Error::limit_exceeded("offset needs the 8-byte form"))?;
            self.write_i32(v);
        }
        Ok(())
    }

    /// Writes a ROOT string (1-byte length, or 255 + `i32` length).
    pub(crate) fn write_string(&mut self, s: &str) -> Result<()> {
        let bytes = s.as_bytes();
        match u8::try_from(bytes.len()) {
            Ok(n) if n < 255 => self.write_u8(n),
            _ => {
                self.write_u8(255);
                let n = u32::try_from(bytes.len())
                    .map_err(|_| Error::limit_exceeded("string too long"))?;
                self.write_len32(n)?;
            }
        }
        self.write_bytes(bytes);
        Ok(())
    }

    /// Writes zero bytes.
    pub(crate) fn write_zeros(&mut self, n: usize) {
        self.data.resize(self.data.len() + n, 0);
    }

    /// Writes an object header (byte count + version) and back-patches the byte
    /// count after `body` runs, so it cannot be forgotten.
    pub(crate) fn object(
        &mut self,
        version: i16,
        body: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let start = self.data.len();
        self.write_u32(0);
        self.write_i16(version);
        body(self)?;
        self.patch_byte_count(start)
    }

    /// Fills the byte-count slot reserved at `start` with the number of bytes
    /// written after it, `| 0x40000000`.
    pub(crate) fn patch_byte_count(&mut self, start: usize) -> Result<()> {
        let count = self.data.len() - start - 4;
        let count = u32::try_from(count)
            .ok()
            .filter(|c| *c < 0x3FFF_FFFE)
            .ok_or_else(|| Error::limit_exceeded("object too large for a byte count"))?;
        self.patch_u32(start, count | 0x4000_0000)
    }
}

/// On-disk size of a ROOT string.
pub(crate) fn string_len(s: &str) -> usize {
    if s.len() < 255 {
        1 + s.len()
    } else {
        5 + s.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;
    use proptest::prelude::*;

    #[test]
    fn the_file_offset_follows_the_cursor() {
        let data = [0u8; 8];
        assert_eq!(RBuffer::new(&data, 0).file_offset(), None);
        let mut r = RBuffer::new(&data, 0).at(FileOffset::new(100));
        assert_eq!(r.file_offset(), Some(FileOffset::new(100)));
        r.skip(3).expect("three bytes");
        assert_eq!(r.file_offset(), Some(FileOffset::new(103)));
    }

    /// A string of 255 bytes or more takes the long form: 5 bytes of
    /// length, as written.
    #[test]
    fn string_lengths_match_what_is_written() {
        for n in [0, 1, 254, 255, 256] {
            let s = "a".repeat(n);
            let mut w = WBuffer::new();
            w.write_string(&s).expect("write");
            assert_eq!(string_len(&s), w.into_inner().len(), "{n} bytes");
        }
        assert_eq!(string_len(&"a".repeat(254)), 255);
        assert_eq!(string_len(&"a".repeat(255)), 260);
    }

    #[test]
    fn short_reads_are_errors_with_offsets() {
        let data = [0u8, 1, 2];
        let mut r = RBuffer::new(&data, 0).at(FileOffset::new(100));
        r.skip(1).expect("one byte");
        let e = r.read_u32().expect_err("too short");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(e.offset(), Some(FileOffset::new(101)));
    }

    #[test]
    fn negative_lengths_are_malformed() {
        let data = (-5i32).to_be_bytes();
        let mut r = RBuffer::new(&data, 0);
        assert_eq!(
            r.read_len32("Nbytes").expect_err("negative").kind(),
            ErrorKind::Malformed
        );
    }

    #[test]
    fn object_patches_byte_count() {
        let mut w = WBuffer::new();
        w.object(3, |w| {
            w.write_i32(7);
            Ok(())
        })
        .expect("write");
        assert_eq!(w.into_inner(), vec![0x40, 0, 0, 6, 0, 3, 0, 0, 0, 7]);
    }

    proptest! {
        #[test]
        fn strings_round_trip(s in ".{0,600}") {
            let mut w = WBuffer::new();
            w.write_string(&s).expect("write");
            let bytes = w.into_inner();
            prop_assert_eq!(bytes.len(), string_len(&s));
            let mut r = RBuffer::new(&bytes, 0);
            prop_assert_eq!(r.read_string().expect("read"), s);
            prop_assert_eq!(r.remaining(), 0);
        }

        #[test]
        fn seeks_round_trip(v in 0u64..=i64::MAX as u64, large: bool) {
            let mut w = WBuffer::new();
            let fits = large || v <= u64::from(i32::MAX.unsigned_abs());
            let res = w.write_seek(FileOffset::new(v), large);
            prop_assert_eq!(res.is_ok(), fits);
            if fits {
                let bytes = w.into_inner();
                let mut r = RBuffer::new(&bytes, 0);
                prop_assert_eq!(r.read_seek(large).expect("read").get(), v);
            }
        }
    }
}
