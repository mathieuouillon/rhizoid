//! `TBasket` records: a key whose header carries the basket fields,
//! then the (compressed) entries, then the entry offsets.

use bytes::Bytes;

use crate::compress;
use crate::core::buffer::RBuffer;
use crate::core::error::{Error, Result};
use crate::core::key::KeyHeader;

/// A decoded basket: the entry bytes and where each entry starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Basket {
    /// The entry bytes (up to `fLast`).
    pub(crate) data: Bytes,
    /// `entries + 1` positions in `data`, when entries vary in size.
    pub(crate) offsets: Option<Vec<usize>>,
    /// `fNevBuf`: the number of entries.
    pub(crate) entries: usize,
    /// `fNevBufSize`: the size of a fixed-size entry.
    pub(crate) entry_size: usize,
    /// Bytes after decompression.
    pub(crate) uncompressed: usize,
    /// The key length: where `data` starts within the basket's buffer.
    pub(crate) key_len: usize,
    /// `fDisplacement`: where each entry was in the buffer it was written
    /// in, counted from its key's start, when ROOT moved it since. Tags in
    /// the entry count from there.
    pub(crate) displacements: Option<Vec<u32>>,
    /// The key of a basket the tree object keeps, which ROOT writes it
    /// under: what the entries count from is as long as it.
    pub(crate) key: Option<Box<KeyHeader>>,
    /// `fIOBits` of a basket the tree object keeps whose entry offsets are
    /// not stored but made from counts (`TIOFeatures`), 0 if it has none;
    /// `None` for other baskets.
    pub(crate) io_bits: Option<u8>,
}

/// Reads the displacements after the entry offsets, if any: a count, no
/// fewer than the entries, then one position for each entry.
fn displacements(r: &mut RBuffer<'_>, entries: usize) -> Result<Option<Vec<u32>>> {
    if r.remaining() < 4 || entries == 0 {
        return Ok(None);
    }
    let n = r.read_count("displacement count")?;
    if n < entries || n.saturating_mul(4) > r.remaining() {
        let of = if entries == 1 { "entry" } else { "entries" };
        return Err(Error::malformed(format!(
            "a basket of {entries} {of} lists {n} displacements in {} bytes, where it needs one \
             of 4 bytes for each entry: the file is damaged",
            r.remaining()
        )));
    }
    (0..entries)
        .map(|_| r.read_u32())
        .collect::<Result<_>>()
        .map(Some)
}

impl Basket {
    /// What it takes in memory, decoded.
    pub(crate) fn held_bytes(&self) -> u64 {
        let offsets = self.offsets.as_ref().map_or(0, Vec::len);
        let displacements = self.displacements.as_ref().map_or(0, Vec::len);
        let tables = offsets
            .saturating_mul(size_of::<usize>())
            .saturating_add(displacements.saturating_mul(size_of::<u32>()));
        u64::try_from(self.uncompressed.saturating_add(tables)).unwrap_or(u64::MAX)
    }

    /// Where entry `i` counts its tags from: where it was written, from its
    /// key's start (`SetBufferDisplacement`).
    pub(crate) fn entry_origin(&self, i: usize) -> Result<u32> {
        if let Some(d) = &self.displacements {
            return d.get(i).copied().ok_or_else(out_of_range);
        }
        u32::try_from(self.key_len + self.entry_start(i)?)
            .map_err(|_| Error::malformed("basket too large"))
    }

    /// Where entry `i` starts, when all are of one size.
    fn fixed(&self, i: usize) -> Result<usize> {
        i.checked_mul(self.entry_size).ok_or_else(out_of_range)
    }

    /// Where entry `i` starts in `data`.
    pub(crate) fn entry_start(&self, i: usize) -> Result<usize> {
        match &self.offsets {
            Some(o) => o.get(i).copied().ok_or_else(out_of_range),
            None => self.fixed(i),
        }
    }

    /// The bytes of entry `i` (counted within the basket).
    pub(crate) fn entry(&self, i: usize) -> Result<&[u8]> {
        let range = match &self.offsets {
            Some(o) => {
                *o.get(i).ok_or_else(out_of_range)?..*o.get(i + 1).ok_or_else(out_of_range)?
            }
            None => self.fixed(i)?..self.fixed(i + 1)?,
        };
        self.data.get(range).ok_or_else(out_of_range)
    }

    /// The bytes of entries `lo..hi`, back to back.
    pub(crate) fn entries(&self, lo: usize, hi: usize) -> Result<&[u8]> {
        let range = match &self.offsets {
            Some(o) => *o.get(lo).ok_or_else(out_of_range)?..*o.get(hi).ok_or_else(out_of_range)?,
            None => self.fixed(lo)?..self.fixed(hi)?,
        };
        self.data.get(range).ok_or_else(out_of_range)
    }
}

#[cold]
fn out_of_range() -> Error {
    Error::malformed("entry outside its basket")
}

/// `kGenerateOffsetMap` of `fIOBits`: entry offsets are made from what counts
/// the entries' values.
const GENERATED_OFFSETS: u8 = 1;

/// The flag of a basket without entry offsets, but for tens that say what
/// else the tree's object holds of it.
const NO_OFFSETS: u8 = 2;

/// Added to the flag when the offsets are to be made from counts.
const OFFSETS_NOT_STORED: u8 = 80;

/// With more than this in the flag of a basket embedded in its tree's
/// object, displacements follow the offsets. On disk, ROOT writes them
/// with a flag of 0: there, they are those that fill what follows.
const DISPLACED: u8 = 40;

/// What `TBasket::Streamer` adds to a key header.
struct Fields {
    entry_size: usize,
    io_bits: u8,
    entries: usize,
    /// Where the entries end, from the start of the key (`fLast`).
    last: usize,
    flag: u8,
}

impl Fields {
    /// Reads them, at the end of a header of `key_len` bytes.
    fn decode(r: &mut RBuffer<'_>, key_len: usize) -> Result<Self> {
        r.read_i16()?; // TBasket version
        r.read_i32()?; // fBufferSize
        let mut entry_size = r.read_i32()?;
        let mut io_bits = 0;
        // A negative one announces `fIOBits`.
        if entry_size < 0 {
            entry_size = entry_size
                .checked_neg()
                .ok_or_else(|| Error::malformed("fNevBufSize"))?;
            io_bits = r.read_u8()?;
        }
        let fields = Self {
            entry_size: usize::try_from(entry_size).map_err(|_| Error::malformed("fNevBufSize"))?,
            io_bits,
            entries: r.read_count("fNevBuf")?,
            last: r.read_count("fLast")?,
            flag: r.read_u8()?,
        };
        if r.position() > key_len {
            return Err(Error::malformed("basket fields run past the key"));
        }
        Ok(fields)
    }

    /// The bytes of the entries, of a key of so many.
    fn border(&self, key_len: usize) -> Result<usize> {
        self.last.checked_sub(key_len).ok_or_else(|| {
            Error::malformed(format!("fLast {} before the end of the key", self.last))
        })
    }
}

/// Whether a basket's record is compressed, by its key header: fewer bytes
/// stored than its object holds. What cannot be told is taken as so.
pub(crate) fn is_compressed(record: &[u8]) -> bool {
    let word = |at: usize| {
        record
            .get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_be_bytes)
    };
    let key_len = record
        .get(14..16)
        .and_then(|b| b.try_into().ok())
        .map(u16::from_be_bytes);
    match (word(0), word(6), key_len) {
        (Some(nbytes), Some(obj_len), Some(key_len)) => {
            nbytes.saturating_sub(u32::from(key_len)) != obj_len
        }
        _ => true,
    }
}

/// What a basket's object says it holds once decompressed, by its key
/// header (`ObjLen`); what cannot be told, as much as can be.
pub(crate) fn declared_len(record: &[u8]) -> u64 {
    record
        .get(6..10)
        .and_then(|b| b.try_into().ok())
        .map_or(u64::MAX, |b| u64::from(u32::from_be_bytes(b)))
}

/// Decodes a basket record (key and data), allowing at most `max_bytes`
/// after decompression.
pub(crate) fn decode(record: &Bytes, max_bytes: u64) -> Result<Basket> {
    let mut cursor = RBuffer::new(record, 0);
    let key = KeyHeader::decode(&mut cursor)?;
    let key_len = usize::from(key.key_len);
    let fields = Fields::decode(&mut cursor, key_len)?;
    let nbytes = usize::try_from(key.nbytes).map_err(|_| Error::malformed("Nbytes"))?;
    // A basket of no entries, flushed as its key alone.
    if nbytes == key_len && fields.entries == 0 {
        return Ok(Basket {
            data: Bytes::new(),
            offsets: None,
            entries: 0,
            entry_size: fields.entry_size,
            uncompressed: 0,
            key_len,
            displacements: None,
            key: None,
            io_bits: None,
        });
    }
    if nbytes <= key_len {
        return Err(Error::unsupported(
            "baskets embedded in the tree object are not supported yet",
        ));
    }
    if u64::from(key.obj_len) > max_bytes {
        return Err(Error::limit_exceeded(format!(
            "basket of {} bytes exceeds the {max_bytes}-byte limit",
            key.obj_len
        )));
    }
    let stored = record
        .get(key_len..nbytes)
        .ok_or_else(|| Error::malformed("basket record is truncated"))?;
    let obj_len = usize::try_from(key.obj_len).map_err(|_| Error::malformed("ObjLen"))?;
    let mut raw = if stored.len() == obj_len {
        // As it was read, not a copy of it.
        record.slice(key_len..nbytes)
    } else {
        Bytes::from(compress::decompress(stored, obj_len)?)
    };
    let border = fields.border(key_len)?;
    let tail = raw
        .get(border..)
        .ok_or_else(|| Error::malformed(format!("fLast {} outside the basket", fields.last)))?;
    let (offsets, displaced) = if tail.is_empty() {
        (None, None)
    } else {
        let steps = fields.io_bits & GENERATED_OFFSETS != 0;
        let mut tail = RBuffer::new(tail, 0);
        let offsets = entry_offsets(&mut tail, fields.entries, border, key_len, steps)?;
        // ROOT writes displacements after the offsets (`fNevBuf + 1` of
        // them), its flag saying nothing of them (0): those that fill what
        // is left exactly.
        let fits = tail
            .peek_u32()
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .is_some_and(|n| n >= fields.entries && n.checked_mul(4) == Some(tail.remaining() - 4));
        let displaced = if fits {
            displacements(&mut tail, fields.entries)?
        } else {
            None
        };
        (Some(offsets), displaced)
    };
    let uncompressed = raw.len();
    raw.truncate(border);
    Ok(Basket {
        data: raw,
        offsets,
        entries: fields.entries,
        entry_size: fields.entry_size,
        uncompressed,
        key_len,
        displacements: displaced,
        key: None,
        io_bits: None,
    })
}

/// Where the entries of a basket start, and where the last one ends. With
/// offsets to be made from counts, but stored, they are how far each is from
/// the one before (`steps`).
fn entry_offsets(
    r: &mut RBuffer<'_>,
    entries: usize,
    border: usize,
    key_len: usize,
    steps: bool,
) -> Result<Vec<usize>> {
    // A count, then entries + 1 positions counted from the key start;
    // the last one is not reliable, so the border replaces it.
    let n = r.read_count("offset count")?;
    if n < entries || n.saturating_mul(4) > r.remaining() {
        return Err(Error::malformed(format!(
            "basket of {entries} entries has {n} entry offsets"
        )));
    }
    let stored = r.take(n * 4)?.as_chunks::<4>().0;
    let mut offsets = Vec::with_capacity(entries + 1);
    if !steps {
        // Checked together: none is past the last if they are in order. What
        // is wrong is found below, one by one.
        offsets.extend(stored.iter().take(entries).map(|raw| {
            let at = usize::try_from(i32::from_be_bytes(*raw)).ok();
            at.and_then(|p| p.checked_sub(key_len))
                .unwrap_or(usize::MAX)
        }));
        if offsets.is_sorted() && offsets.last().is_none_or(|&last| last <= border) {
            offsets.push(border);
            return Ok(offsets);
        }
        offsets.clear();
    }
    let mut previous = 0_usize;
    for (i, raw) in stored.iter().take(entries).enumerate() {
        let at = usize::try_from(i32::from_be_bytes(*raw)).ok();
        let at = match (steps, i) {
            (true, 0) => Some(0),
            (true, _) => at.and_then(|step| previous.checked_add(step)),
            (false, _) => at.and_then(|p| p.checked_sub(key_len)),
        };
        let at = at
            .filter(|&p| p <= border)
            .ok_or_else(|| Error::malformed("entry offset outside the basket"))?;
        if at < previous {
            return Err(Error::malformed("entry offsets go backwards"));
        }
        previous = at;
        offsets.push(at);
    }
    offsets.push(border);
    Ok(offsets)
}

/// Decodes a basket embedded in the tree object (`TBranch::fBaskets`), as
/// `TBasket::Streamer` writes it: the key with the basket fields, the entry
/// offsets when entries vary in size, then the buffer (a copy of the key,
/// then the entries up to `fLast`). Embedded baskets are never compressed.
pub(crate) fn decode_embedded(bytes: &[u8]) -> Result<Basket> {
    let mut cursor = RBuffer::new(bytes, 0);
    let key = KeyHeader::decode_fields(&mut cursor)?;
    let key_len = usize::from(key.key_len);
    let fields = Fields::decode(&mut cursor, key_len)?;
    cursor.seek(key_len)?;
    let border = fields.border(key_len)?;
    // ROOT stores none behind a flag of 0, either.
    let stored =
        fields.flag > 0 && fields.flag < OFFSETS_NOT_STORED && fields.flag % 10 != NO_OFFSETS;
    let offsets = if stored && fields.entries > 0 {
        Some(entry_offsets(
            &mut cursor,
            fields.entries,
            border,
            key_len,
            false,
        )?)
    } else {
        None
    };
    // Where entries were written, of objects that others refer to.
    let displaced = if stored && fields.flag > DISPLACED {
        displacements(&mut cursor, fields.entries)?
    } else {
        None
    };
    cursor.skip(key_len)?; // the buffer starts with a copy of the key
    let data = Bytes::copy_from_slice(cursor.take(border)?);
    Ok(Basket {
        uncompressed: data.len(),
        data,
        offsets,
        entries: fields.entries,
        entry_size: fields.entry_size,
        key_len,
        displacements: displaced,
        key: Some(Box::new(key)),
        io_bits: (fields.flag >= OFFSETS_NOT_STORED).then_some(fields.io_bits),
    })
}

#[cfg(test)]
pub(super) mod tests {
    use rhizoid_source::FileOffset;

    use super::*;

    fn decode(record: &[u8], max_bytes: u64) -> Result<Basket> {
        super::decode(&Bytes::copy_from_slice(record), max_bytes)
    }

    use crate::core::buffer::WBuffer;
    use crate::core::error::ErrorKind;
    use crate::core::key::KeyForm;
    use crate::core::time::Datime;

    /// The basket fields: version, fBufferSize, fNevBufSize, fNevBuf, fLast
    /// and a flag byte.
    const FIELDS: usize = 2 + 4 + 4 + 4 + 4 + 1;

    /// The key length; a negative entry size adds the fIOBits byte.
    fn key_len(entry_size: i32) -> usize {
        KeyHeader::encoded_len("TBasket", "x", "t", true) + FIELDS + usize::from(entry_size < 0)
    }

    fn small(n: usize) -> u32 {
        u32::try_from(n).expect("small")
    }

    /// The key, `nbytes` and `obj_len` given, with the basket fields.
    fn key(entry_size: i32, entries: u32, payload: usize, nbytes: u32, obj_len: u32) -> Vec<u8> {
        let len = key_len(entry_size);
        let mut key = KeyHeader::for_record(
            KeyForm::AlwaysLarge,
            FileOffset::new(1000),
            FileOffset::new(100),
            "TBasket",
            "x",
            "t",
            obj_len,
            0,
            0,
            Datime::REPRODUCIBLE,
        )
        .expect("key");
        key.key_len = u16::try_from(len).expect("small");
        key.nbytes = nbytes;
        let mut w = WBuffer::new();
        key.encode(&mut w).expect("encode");
        w.write_i16(3);
        w.write_i32(32000);
        w.write_i32(entry_size);
        if entry_size < 0 {
            w.write_u8(0);
        }
        w.write_u32(entries);
        w.write_u32(small(len + payload));
        w.write_u8(0);
        let bytes = w.into_inner();
        assert_eq!(bytes.len(), len);
        bytes
    }

    /// A stored (uncompressed) basket record: the entries, then `tail`.
    fn record(entry_size: i32, entries: u32, payload: &[u8], tail: &[u8]) -> Vec<u8> {
        let data = small(payload.len() + tail.len());
        let nbytes = small(key_len(entry_size)) + data;
        let mut bytes = key(entry_size, entries, payload.len(), nbytes, data);
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(tail);
        bytes
    }

    /// An offset block: `count`, then positions counted from the key start.
    fn offsets(key_len: usize, count: u32, at: &[usize]) -> Vec<u8> {
        let mut w = WBuffer::new();
        w.write_u32(count);
        for &p in at {
            w.write_i32(i32::try_from(key_len + p).expect("small"));
        }
        w.into_inner()
    }

    const PAYLOAD: &[u8] = b"abcdefgh";

    fn check_varying(b: &Basket) {
        assert_eq!(b.offsets, Some(vec![0, 3, 3, 8]));
        assert_eq!(b.data, PAYLOAD);
        assert_eq!(b.entry(0).expect("entry"), b"abc");
        assert_eq!(b.entry(1).expect("entry"), b"");
        assert_eq!(b.entry(2).expect("entry"), b"defgh");
        assert_eq!(b.entries(1, 3).expect("entries"), b"defgh");
        assert_eq!(b.entry_start(2).expect("start"), 3);
        assert!(b.entry(3).is_err());
    }

    /// Entries of one size are found by it; a negative size is followed by
    /// the fIOBits byte.
    #[test]
    fn fixed_size_entries_are_found_by_their_size() {
        let payload: Vec<u8> = (0..12).collect();
        for size in [4, -4] {
            let b = decode(&record(size, 3, &payload, &[]), 1 << 20).expect("decode");
            assert_eq!((b.entries, b.entry_size, &b.offsets), (3, 4, &None));
            assert_eq!(b.key_len, key_len(size));
            assert_eq!(b.uncompressed, 12);
            assert_eq!(b.entry_start(2).expect("start"), 8);
            assert_eq!(b.entry(1).expect("entry"), &payload[4..8]);
            assert_eq!(b.entry(2).expect("entry"), &payload[8..12]);
            assert_eq!(b.entries(1, 3).expect("entries"), &payload[4..12]);
            assert_eq!(b.entries(0, 1).expect("entries"), &payload[..4]);
            assert!(b.entry(3).is_err());
        }
    }

    /// Entries of 3, 0 and 5 bytes, found by their offsets: as many as
    /// entries, one more (as ROOT writes), or more bytes than they need.
    #[test]
    fn varying_entries_are_found_by_their_offsets() {
        let kl = key_len(0);
        for (count, at) in [
            (3, &[0, 3, 3][..]),
            (4, &[0, 3, 3, 8][..]),
            (3, &[0, 3, 3, 8][..]),
        ] {
            let tail = offsets(kl, count, at);
            let b = decode(&record(0, 3, PAYLOAD, &tail), 1 << 20).expect("decode");
            check_varying(&b);
            assert_eq!(b.uncompressed, PAYLOAD.len() + tail.len());
        }
        // Fewer offsets than entries, more than the bytes hold, going
        // backwards, or past the entries.
        for (count, at) in [
            (2, &[0, 3, 3][..]),
            (9, &[0, 3, 3][..]),
            (3, &[0, 5, 3][..]),
            (3, &[0, 3, 9][..]),
        ] {
            let tail = offsets(kl, count, at);
            let e = decode(&record(0, 3, PAYLOAD, &tail), 1 << 20).expect_err("bad offsets");
            assert_eq!(e.kind(), ErrorKind::Malformed, "{count} {at:?}: {e}");
        }
    }

    /// The limit applies to the bytes after decompression, inclusively.
    #[test]
    fn baskets_past_the_limit_are_refused() {
        let payload: Vec<u8> = (0..12).collect();
        let r = record(4, 3, &payload, &[]);
        assert!(decode(&r, 12).is_ok());
        assert_eq!(
            decode(&r, 11).expect_err("too large").kind(),
            ErrorKind::LimitExceeded
        );
    }

    /// A record of its key alone is a basket of no entries (uproot-issue-750
    /// has one in the middle of each branch); with entries, it is not one
    /// that can be read.
    #[test]
    fn a_key_alone_is_a_basket_of_no_entries() {
        let alone = key(4, 0, 0, small(key_len(4)), 0);
        let b = decode(&alone, 1 << 20).expect("empty");
        assert_eq!((b.entries, b.data.len(), &b.offsets), (0, 0, &None));
        assert_eq!(b.key_len, key_len(4));
        let claims = key(4, 2, 0, small(key_len(4)), 0);
        assert_eq!(
            decode(&claims, 1 << 20).expect_err("entries").kind(),
            ErrorKind::Unsupported
        );
    }

    /// An embedded basket: the key (fNbytes 0), the offsets of varying
    /// entries, then a copy of the key and the entries.
    pub(crate) fn embedded(entry_size: i32, payload: &[u8], offsets: Option<Vec<u8>>) -> Vec<u8> {
        let head = key(entry_size, 3, payload.len(), 0, 0);
        let mut bytes = head.clone();
        let flag = head.len() - 1;
        bytes[flag] = if offsets.is_some() { 11 } else { 12 };
        bytes.extend(offsets.unwrap_or_default());
        bytes.extend_from_slice(&head);
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A key shorter than the fields it ends with.
    #[test]
    fn embedded_baskets_hold_their_fields() {
        let mut bytes = embedded(4, &[0; 12], None);
        let key_len = u16::try_from(key_len(0) - 1).expect("small");
        bytes[14..16].copy_from_slice(&key_len.to_be_bytes());
        let e = decode_embedded(&bytes).expect_err("a short key");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
    }

    #[test]
    fn embedded_baskets_decode() {
        let payload: Vec<u8> = (0..12).collect();
        let b = decode_embedded(&embedded(4, &payload, None)).expect("fixed");
        assert_eq!((b.entries, b.entry_size, &b.offsets), (3, 4, &None));
        assert_eq!(b.data, payload);
        assert_eq!(b.entry(1).expect("entry"), &payload[4..8]);

        let kl = key_len(0);
        for (count, at) in [(3, &[0, 3, 3][..]), (4, &[0, 3, 3, 8][..])] {
            let b = decode_embedded(&embedded(0, PAYLOAD, Some(offsets(kl, count, at))))
                .expect("varying");
            check_varying(&b);
            assert_eq!(b.key_len, kl);
        }
        for (count, at) in [
            (2, &[0, 3][..]),
            (30, &[0, 3, 3][..]),
            (3, &[0, 5, 3][..]),
            (3, &[0, 3, 9][..]),
        ] {
            let e = decode_embedded(&embedded(0, PAYLOAD, Some(offsets(kl, count, at))))
                .expect_err("bad offsets");
            assert_eq!(e.kind(), ErrorKind::Malformed, "{count} {at:?}: {e}");
        }
    }

    /// An embedded basket of three entries with `flag`, then `tail` before
    /// the copy of the key.
    fn embedded_flagged(entry_size: i32, payload: &[u8], flag: u8, tail: &[u8]) -> Vec<u8> {
        let head = key(entry_size, 3, payload.len(), 0, 0);
        let mut bytes = head.clone();
        let at = head.len() - 1;
        bytes[at] = flag;
        bytes.extend_from_slice(tail);
        bytes.extend_from_slice(&head);
        bytes.extend_from_slice(payload);
        bytes
    }

    /// Flags of 80 and more say the offsets are made, not stored; past 40,
    /// displacements follow stored offsets.
    #[test]
    fn embedded_flags_say_what_follows() {
        let payload: Vec<u8> = (0..12).collect();
        let b = decode_embedded(&embedded_flagged(4, &payload, 80, &[])).expect("made");
        assert_eq!((&b.offsets, &b.data[..]), (&None, &payload[..]));

        let mut tail = offsets(key_len(0), 3, &[0, 3, 3]);
        // Three displacements.
        tail.extend_from_slice(&3_u32.to_be_bytes());
        tail.extend_from_slice(&[0, 0, 0, 0xEE, 0, 0, 1, 0, 0, 0, 1, 1]);
        let b = decode_embedded(&embedded_flagged(0, PAYLOAD, 41, &tail)).expect("displaced");
        check_varying(&b);
        // Tags of a moved entry count from where it was written.
        assert_eq!(b.entry_origin(0).expect("first"), 0xEE);
        assert_eq!(b.entry_origin(1).expect("second"), 0x100);
        assert!(b.entry_origin(3).is_err());
        let b = decode_embedded(&embedded_flagged(
            0,
            PAYLOAD,
            1,
            &offsets(key_len(0), 3, &[0, 3, 3]),
        ));
        let b = b.expect("in place");
        assert_eq!(
            b.entry_origin(1).expect("second"),
            u32::try_from(b.key_len + 3).expect("small")
        );
    }

    /// Offsets kept as steps from the entry before.
    #[test]
    fn offsets_may_be_steps() {
        let mut w = WBuffer::new();
        w.write_u32(3);
        for step in [100, 120, 150] {
            w.write_i32(step);
        }
        let bytes = w.into_inner();
        let mut r = RBuffer::new(&bytes, 0);
        let at = entry_offsets(&mut r, 3, 300, 10, true).expect("steps");
        assert_eq!(at, [0, 120, 270, 300]);
    }

    /// Displacements follow the entry offsets when four bytes or more are
    /// left: a count, no fewer than the entries, then one for each entry.
    #[test]
    fn displacements_are_one_per_entry() {
        let read = |bytes: &[u8], entries| displacements(&mut RBuffer::new(bytes, 0), entries);
        // Fewer than four bytes, or no entries: none.
        assert_eq!(read(&[0, 0, 1], 1).expect("short"), None);
        assert_eq!(read(&[0, 0, 0, 1, 0, 0, 0, 7], 0).expect("no entry"), None);
        // A count of two, for two entries, or for one: one each.
        let two = [0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 1, 0];
        assert_eq!(read(&two, 2).expect("two"), Some(vec![7, 0x100]));
        assert_eq!(read(&two, 1).expect("one"), Some(vec![7]));
        // Fewer than the entries, or more than the bytes hold.
        let one = [0, 0, 0, 1, 0, 0, 0, 7, 0, 0, 1, 0];
        for (bytes, entries, message) in [
            (
                &one[..],
                2,
                "a basket of 2 entries lists 1 displacements in 8 bytes, where it needs one of 4 \
                 bytes for each entry: the file is damaged",
            ),
            (
                &one[..4],
                1,
                "a basket of 1 entry lists 1 displacements in 0 bytes, where it needs one of 4 \
                 bytes for each entry: the file is damaged",
            ),
        ] {
            let e = read(bytes, entries).expect_err("too few");
            assert_eq!(e.to_string(), message);
        }
    }
}
