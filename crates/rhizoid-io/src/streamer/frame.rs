//! Object framing: byte counts, versions, class tags and references.
//!
//! Every positional value here (class tags, object references) counts from
//! the start of the key, which is what [`RBuffer::key_position`] and
//! [`WBuffer::key_position`] return.

use std::collections::HashMap;

use crate::core::buffer::{RBuffer, WBuffer};
use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result};

/// Bit 30 marks a byte count (`kByteCountMask`).
pub(crate) const BYTE_COUNT_MASK: u32 = 0x4000_0000;
/// A class name follows (`kNewClassTag`).
pub(crate) const NEW_CLASS_TAG: u32 = 0xFFFF_FFFF;
/// Bit 31 marks a reference to an already-seen class (`kClassMask`).
pub(crate) const CLASS_MASK: u32 = 0x8000_0000;
/// Added to every map position so that none equals the null tag (`kMapOffset`).
pub(crate) const MAP_OFFSET: u32 = 2;
/// OR-ed into the version of member-wise collections (`kStreamedMemberWise`).
pub(crate) const MEMBER_WISE: i16 = 0x4000;
/// The longest class name accepted after `kNewClassTag`.
const MAX_CLASS_NAME: usize = 4096;
/// `TObject::kIsReferenced`: a process-ID index follows the bits.
const IS_REFERENCED: u32 = 0x10;
/// `kHasUUID`: a `TRef` to an object of a UUID names it, not a process ID.
pub(crate) const HAS_UUID: u32 = 0x20;
/// `kIsOnHeap | kNotDeleted`, which ROOT ≤ 6.28 and uproot write.
pub(crate) const TOBJECT_DEFAULT_BITS: u32 = 0x0300_0000;

/// An object header: optional byte count, then the version.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Header {
    pub(crate) version: i16,
    /// Where the object ends in the buffer, when it has a byte count.
    pub(crate) end: Option<usize>,
    /// The checksum of the layout of its class it was written with, which
    /// an object of a class without a `ClassDef` writes after a version 0.
    pub(crate) checksum: Option<u32>,
}

/// Reads an object header. The byte count is optional: without bit 30 the
/// first two bytes are the version.
pub(crate) fn read_header(r: &mut RBuffer<'_>) -> Result<Header> {
    let start = r.position();
    // Too short for a byte count, and not the start of one: a version
    // alone, as ROOT writes an object of no members, split (CMS's
    // `edm::RefCore::CheckTransientOnWrite`).
    let bare = r.remaining() < 4 && r.clone().read_u8().is_ok_and(|b| b & 0x40 == 0);
    let word = if bare { 0 } else { r.peek_u32()? };
    let end = if word & BYTE_COUNT_MASK == 0 {
        None
    } else {
        r.skip(4)?;
        let count = usize::try_from(word & !BYTE_COUNT_MASK)
            .map_err(|_| Error::malformed("byte count too large"))?;
        let end = start
            .checked_add(4)
            .and_then(|at| at.checked_add(count))
            .filter(|&end| count >= 2 && end <= r.len());
        let Some(end) = end else {
            return Err(Error::malformed(format!(
                "byte count {count} runs past the end of the object"
            )));
        };
        Some(end)
    };
    let version = r.read_i16()?;
    // Foreign classes (no ClassDef) write version 0 + a checksum.
    let checksum =
        if version <= 0 && end.is_some_and(|e| e.checked_sub(start).is_some_and(|n| n >= 10)) {
            Some(r.read_u32()?)
        } else {
            None
        };
    Ok(Header {
        version,
        end,
        checksum,
    })
}

/// What to do when an object's byte count disagrees with what was read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum OnMismatch {
    /// Reposition to the declared end and record a diagnostic, as ROOT does.
    Reposition,
    /// Fail with `ErrorKind::Strict`.
    Fail,
}

/// Checks that the cursor sits at the end declared by `header`.
pub(crate) fn finish(
    r: &mut RBuffer<'_>,
    end: Option<usize>,
    class: &str,
    on_mismatch: OnMismatch,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<()> {
    let Some(end) = end else { return Ok(()) };
    let at = r.position();
    if at == end {
        return Ok(());
    }
    let message = format!("byte count mismatch (object ends at {end}, read up to {at})");
    match on_mismatch {
        OnMismatch::Fail => {
            Err(Error::new(ErrorKind::Strict, message)
                .with_context(Context::Class(class.to_owned())))
        }
        OnMismatch::Reposition => {
            diagnostics.push(Diagnostic::new(
                DiagnosticKind::Irregular,
                format!("{message} in class {class}"),
                r.file_offset(),
            ));
            r.seek(end)
        }
    }
}

/// The classes seen so far in one key's buffer, by map position.
#[derive(Debug, Default)]
pub(crate) struct ClassMap(HashMap<u32, String>);

/// What `ReadObjectAny` found.
#[derive(Debug)]
pub(crate) enum Tag {
    /// A null pointer.
    Null,
    /// A reference to an object read earlier, by map position.
    Ref(u32),
    /// A new object of `class` follows.
    Object {
        class: String,
        /// The map position under which the object is registered.
        position: u32,
        /// Where the object ends, when the tag carried a byte count.
        end: Option<usize>,
    },
}

/// The map position of what starts at `at` (a position in the key):
/// `LimitExceeded` past 32 bits.
pub(crate) fn map_position(at: u32) -> Result<u32> {
    at.checked_add(MAP_OFFSET)
        .ok_or_else(|| Error::limit_exceeded("buffer position exceeds 32 bits"))
}

/// Reads the class tag in front of a pointed-to object (`ReadObjectAny`).
pub(crate) fn read_tag(r: &mut RBuffer<'_>, classes: &mut ClassMap) -> Result<Tag> {
    let beg = r.position();
    let beg_key = r.key_position()?;
    let word = r.read_u32()?;
    let (tag, tag_key, end) = if word & BYTE_COUNT_MASK == 0 || word == NEW_CLASS_TAG {
        (word, None, None)
    } else {
        let tag_key = r.key_position()?;
        let count = usize::try_from(word & !BYTE_COUNT_MASK)
            .map_err(|_| Error::malformed("byte count too large"))?;
        let end = beg
            .checked_add(4)
            .and_then(|at| at.checked_add(count))
            .filter(|&end| end <= r.len())
            .ok_or_else(|| {
                Error::malformed(format!(
                    "byte count {count} runs past the end of the buffer"
                ))
            })?;
        (r.read_u32()?, Some(tag_key), Some(end))
    };
    let position = map_position(beg_key)?;
    if tag & CLASS_MASK == 0 {
        return Ok(if tag == 0 { Tag::Null } else { Tag::Ref(tag) });
    }
    let class = if tag == NEW_CLASS_TAG {
        r.read_cstring(MAX_CLASS_NAME)?
    } else {
        let at = tag & !CLASS_MASK;
        let known = classes.0.get(&at).cloned();
        known
            .or_else(|| class_named_at(r, at))
            .ok_or_else(|| Error::malformed(format!("reference to unknown class tag {at}")))?
    };
    // The byte count covers the tag and the class name: one that ends
    // before them would put the object's end behind its start. Checked
    // before the class is mapped, so that a refused tag maps nothing.
    let at = r.position();
    if let Some(end) = end.filter(|&end| end < at) {
        return Err(Error::malformed(format!(
            "the byte count of an object of class {class} ends at {end}, \
             inside its class tag, which ends at {at}"
        )));
    }
    if tag == NEW_CLASS_TAG
        && let Some(at) = tag_key
    {
        classes.0.insert(map_position(at)?, class.clone());
    }
    Ok(Tag::Object {
        class,
        position,
        end,
    })
}

/// The class named at the map position `at`, before where `r` is: in an
/// object that was passed over, not decoded.
fn class_named_at(r: &RBuffer<'_>, at: u32) -> Option<String> {
    let back = r
        .key_position()
        .ok()?
        .checked_sub(at.checked_sub(MAP_OFFSET)?)?;
    let mut r = r.clone();
    r.seek(r.position().checked_sub(usize::try_from(back).ok()?)?)
        .ok()?;
    let named = r.read_u32().ok()? == NEW_CLASS_TAG;
    named.then(|| r.read_cstring(MAX_CLASS_NAME).ok()).flatten()
}

/// The 32-bit number at each byte of `bytes`.
pub(crate) fn words(bytes: &[u8]) -> impl Iterator<Item = u32> {
    let words = bytes.windows(4).filter_map(<[u8]>::first_chunk);
    words.map(|w| u32::from_be_bytes(*w))
}

/// What the object of a key, which has `key_len` bytes, names by its place in
/// the key, by the tag or the number that says it again: each class (and 0),
/// and each object behind a pointer, its class and which it is of those.
pub(crate) fn named_places(object: &[u8], key_len: u32) -> HashMap<u32, (&str, usize)> {
    let place = |at: usize| {
        let at = u32::try_from(at).ok()?.checked_add(key_len)?;
        map_position(at).ok()
    };
    let mut places = HashMap::new();
    for (at, _) in words(object)
        .enumerate()
        .filter(|&(_, word)| word == NEW_CLASS_TAG)
    {
        let rest = object.get(at + 4..).unwrap_or_default();
        let len = rest
            .iter()
            .take(MAX_CLASS_NAME)
            .take_while(|b| matches!(b, b' '..=b'~'));
        let (name, end) = rest.split_at(len.count());
        if let (Some(place), Ok(class), [0, ..]) = (place(at), str::from_utf8(name), end) {
            places.insert(place | CLASS_MASK, (class, 0));
        }
    }
    // An object starts with its byte count, then the tag of its class.
    let mut counts = HashMap::new();
    for (at, (count, tag)) in words(object).zip(words(object).skip(4)).enumerate() {
        if count & (BYTE_COUNT_MASK | CLASS_MASK) != BYTE_COUNT_MASK || tag & CLASS_MASK == 0 {
            continue;
        }
        let tag = if tag == NEW_CLASS_TAG {
            place(at + 4).map(|place| place | CLASS_MASK)
        } else {
            Some(tag)
        };
        let class = tag.and_then(|tag| places.get(&tag).copied());
        if let (Some(place), Some((class, _))) = (place(at), class) {
            let count = counts.entry(class).or_insert(0);
            places.insert(place, (class, *count));
            *count += 1;
        }
    }
    places
}

/// The classes written so far in one key's buffer.
#[derive(Debug, Default)]
pub(crate) struct ClassTags(HashMap<String, u32>);

/// A write context that carries the class tags of its buffer.
pub(crate) trait HasClassTags {
    fn class_tags(&mut self) -> &mut ClassTags;
}

impl HasClassTags for ClassTags {
    fn class_tags(&mut self) -> &mut ClassTags {
        self
    }
}

/// Writes a pointed-to object (`WriteObjectAny`): byte count, class tag or
/// class reference, then `body`, which writes the object itself.
pub(crate) fn write_tagged<C: HasClassTags>(
    w: &mut WBuffer,
    cx: &mut C,
    class: &str,
    body: impl FnOnce(&mut WBuffer, &mut C) -> Result<()>,
) -> Result<()> {
    let start = w.len();
    w.write_u32(0);
    let known = cx.class_tags().0.get(class).copied();
    if let Some(at) = known {
        w.write_map_ref(at | CLASS_MASK);
    } else {
        let at = map_position(w.key_position()?)?;
        w.write_u32(NEW_CLASS_TAG);
        w.write_cstring(class);
        cx.class_tags().0.insert(class.to_owned(), at);
    }
    body(w, cx)?;
    w.patch_byte_count(start)
}

/// Starts an object with a byte-count slot and a version; returns the slot
/// position for [`WBuffer::patch_byte_count`].
pub(crate) fn begin_object(w: &mut WBuffer, version: i16) -> usize {
    let start = w.len();
    w.write_u32(0);
    w.write_i16(version);
    start
}

/// A process ID's index, and where it is in the buffer.
type Placed = (u16, usize);

/// Reads a `TObject`: its unique ID, its bits, and, of an object a `TRef`
/// or a `TRefArray` refers to (`kIsReferenced`), the index of its process
/// ID in the file (`pidf`), and where that is in the buffer.
pub(crate) fn read_tobject(r: &mut RBuffer<'_>) -> Result<(u32, u32, Option<Placed>)> {
    let h = read_header(r)?;
    let unique_id = r.read_u32()?;
    let bits = r.read_u32()?;
    let pid = if bits & IS_REFERENCED != 0 {
        let at = r.position();
        Some((r.read_u16()?, at))
    } else {
        None
    };
    if let Some(end) = h.end {
        r.seek(end)?;
    }
    Ok((unique_id, bits, pid))
}

/// Writes a `TObject` (version 1): one that references name with the number
/// of its process, `process`, if the file has that. Else the referenced bit
/// is cleared.
pub(crate) fn write_tobject(w: &mut WBuffer, unique_id: u32, bits: u32, process: Option<u16>) {
    w.write_i16(1);
    w.write_u32(unique_id);
    match process.filter(|_| bits & IS_REFERENCED != 0) {
        Some(process) => {
            w.write_u32(bits);
            w.write_u16(process);
        }
        None => w.write_u32(bits & !IS_REFERENCED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number of a process is written, and the bit that says so, only of
    /// an object that references name: it reads back, and nothing is after.
    #[test]
    fn only_referenced_objects_name_a_process() {
        for (bits, process, wanted) in [
            (IS_REFERENCED, Some(3), (IS_REFERENCED, Some(3))),
            (0x0300_0010, Some(3), (0x0300_0010, Some(3))),
            (0x0300_0010, None, (0x0300_0000, None)),
            (0x0300_0000, Some(3), (0x0300_0000, None)),
            (0, Some(3), (0, None)),
        ] {
            let mut w = WBuffer::new();
            write_tobject(&mut w, 7, bits, process);
            let bytes = w.into_inner();
            let mut r = RBuffer::new(&bytes, 0);
            let (id, bits, process) = read_tobject(&mut r).expect("read");
            assert_eq!((id, (bits, process.map(|(n, _)| n))), (7, wanted));
            assert_eq!(r.remaining(), 0);
        }
    }

    /// Too short for a byte count, a version alone is read; the start of
    /// a byte count cut short, or a count past the end, is not.
    #[test]
    fn versions_alone_are_read_and_cut_counts_are_not() {
        let read = |bytes: &[u8]| read_header(&mut RBuffer::new(bytes, 0));
        let h = read(&[0, 3]).expect("a version alone");
        assert_eq!((h.version, h.end), (3, None));
        assert_eq!(
            read(&[0x40, 0]).expect_err("cut").kind(),
            ErrorKind::UnexpectedEof
        );
        assert_eq!(
            read(&[0x40, 0, 0]).expect_err("cut").kind(),
            ErrorKind::UnexpectedEof
        );
        let e = read(&[0x40, 0, 0, 2]).expect_err("past the end");
        assert_eq!(e.kind(), ErrorKind::Malformed);
    }

    /// A foreign class (version 0) writes a checksum after its version, if
    /// its object is long enough to hold one, wherever the object starts.
    #[test]
    fn foreign_headers_read_their_checksum_when_they_have_one() {
        let object = |count: u32, tail: &[u8]| {
            let mut b = vec![0xEE; 8]; // what precedes the object
            b.extend_from_slice(&(count | BYTE_COUNT_MASK).to_be_bytes());
            b.extend_from_slice(&0_i16.to_be_bytes());
            b.extend_from_slice(tail);
            b
        };
        let header = |bytes: &[u8]| {
            let mut r = RBuffer::new(bytes, 0);
            r.skip(8).expect("skip");
            let h = read_header(&mut r).expect("header");
            (h.version, h.end, h.checksum, r.position())
        };
        // Version and two bytes of data: no checksum.
        assert_eq!(header(&object(4, &[1, 2])), (0, Some(16), None, 14));
        // Version, checksum, two bytes of data.
        assert_eq!(
            header(&object(8, &[9, 8, 7, 6, 1, 2])),
            (0, Some(20), Some(0x0908_0706), 18)
        );
        // Just long enough to hold one: version and checksum, no data.
        assert_eq!(
            header(&object(6, &[9, 9, 9, 9])),
            (0, Some(18), Some(0x0909_0909), 18)
        );
    }

    /// A byte count covers at least the version: 2 is the least.
    #[test]
    fn byte_counts_cover_the_version() {
        let h = read_header(&mut RBuffer::new(&[0x40, 0, 0, 2, 0, 1], 0)).expect("2");
        assert_eq!((h.version, h.end), (1, Some(6)));
        let e = read_header(&mut RBuffer::new(&[0x40, 0, 0, 1, 0, 1], 0)).expect_err("1");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            "byte count 1 runs past the end of the object"
        );
    }

    #[test]
    fn tags_round_trip_with_class_references() {
        let origin = 64;
        let mut w = WBuffer::with_origin(origin);
        let mut cx = ClassTags::default();
        for v in [7, 8] {
            write_tagged(&mut w, &mut cx, "TFoo", |w, _| {
                let s = begin_object(w, 3);
                w.write_i32(v);
                w.patch_byte_count(s)
            })
            .expect("write");
        }
        w.write_u32(0);
        let bytes = w.into_inner();
        // The second object refers to the class by its tag.
        let names = bytes.windows(4).filter(|w| w == b"TFoo").count();
        assert_eq!(names, 1);
        let mut r = RBuffer::new(&bytes, origin);
        let mut classes = ClassMap::default();
        for v in [7, 8] {
            let Tag::Object { class, end, .. } = read_tag(&mut r, &mut classes).expect("tag")
            else {
                unreachable!("expected an object");
            };
            assert_eq!(class, "TFoo");
            let h = read_header(&mut r).expect("header");
            assert_eq!(h.version, 3);
            assert_eq!(r.read_i32().expect("value"), v);
            assert_eq!(Some(r.position()), end);
        }
        assert!(matches!(read_tag(&mut r, &mut classes), Ok(Tag::Null)));
    }

    #[test]
    fn mismatched_byte_counts_reposition_or_fail() {
        // Byte count says 8 bytes follow; the reader consumes only the version.
        let bytes = [0x40, 0, 0, 8, 0, 1, 0, 0, 0, 0, 0, 0];
        let mut r = RBuffer::new(&bytes, 0);
        let h = read_header(&mut r).expect("header");
        let mut diags = Vec::new();
        finish(&mut r, h.end, "TFoo", OnMismatch::Reposition, &mut diags).expect("lenient");
        assert_eq!(r.position(), 12);
        assert_eq!(diags.len(), 1);

        let mut r = RBuffer::new(&bytes, 0);
        let h = read_header(&mut r).expect("header");
        let e = finish(&mut r, h.end, "TFoo", OnMismatch::Fail, &mut diags).expect_err("strict");
        assert_eq!(e.kind(), ErrorKind::Strict);
    }

    #[test]
    fn byte_counts_past_the_end_are_malformed() {
        let bytes = [0x40, 0, 1, 0, 0, 1];
        let e = read_header(&mut RBuffer::new(&bytes, 0)).expect_err("too long");
        assert_eq!(e.kind(), ErrorKind::Malformed);
    }

    /// A tag's byte count covers its class name: one that ends inside it
    /// would end the object before it starts.
    #[test]
    fn tag_byte_counts_ending_inside_the_class_name_are_malformed() {
        let tag = |count: u32| {
            let mut b = (count | BYTE_COUNT_MASK).to_be_bytes().to_vec();
            b.extend_from_slice(&NEW_CLASS_TAG.to_be_bytes());
            b.extend_from_slice(b"TFoo\0");
            b.extend_from_slice(&[0; 8]);
            b
        };
        let read = |bytes: &[u8]| read_tag(&mut RBuffer::new(bytes, 0), &mut ClassMap::default());
        // The tag and the name end 13 bytes in, 9 after the count.
        for count in [0, 4, 8] {
            let mut classes = ClassMap::default();
            let e = read_tag(&mut RBuffer::new(&tag(count), 0), &mut classes)
                .expect_err("inside the tag");
            assert_eq!(e.kind(), ErrorKind::Malformed, "{count}: {e}");
            assert_eq!(
                e.to_string(),
                format!(
                    "the byte count of an object of class TFoo ends at {}, inside its \
                     class tag, which ends at 13",
                    4 + count
                )
            );
            // A refused tag maps no class.
            assert!(classes.0.is_empty());
        }
        for count in [9, 17] {
            let Ok(Tag::Object { end, .. }) = read(&tag(count)) else {
                unreachable!("an object of byte count {count}");
            };
            assert_eq!(end, Some(4 + usize::try_from(count).expect("small")));
        }
        // Through a reference to the class read first: the tag alone is 8
        // bytes after the count of the second object, at 13.
        let mut bytes = tag(9);
        bytes.truncate(13);
        bytes.extend_from_slice(&(3 | BYTE_COUNT_MASK).to_be_bytes());
        bytes.extend_from_slice(&(6 | CLASS_MASK).to_be_bytes());
        bytes.extend_from_slice(&[0; 8]);
        let mut r = RBuffer::new(&bytes, 0);
        let mut classes = ClassMap::default();
        read_tag(&mut r, &mut classes).expect("the first");
        let e = read_tag(&mut r, &mut classes).expect_err("inside the reference");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            "the byte count of an object of class TFoo ends at 20, inside its class tag, \
             which ends at 21"
        );
    }

    /// The places in a key that its bytes may name again: of a class, and of
    /// each object of it, by its name or by its tag; not of data like them.
    #[test]
    fn places_named_in_a_key_are_found() {
        let mut w = WBuffer::with_origin(100);
        w.write_u32(NEW_CLASS_TAG);
        w.write_bytes(b"\x80\xff\0");
        w.write_u32(7);
        let mut tags = ClassTags::default();
        for _ in 0..2 {
            write_tagged(&mut w, &mut tags, "TFoo", |w, _| {
                w.write_u32(BYTE_COUNT_MASK | 6);
                Ok(())
            })
            .expect("write");
        }
        // The first object is at 11, its class at 15; it has 17 bytes. A
        // number before that tag is no object, nor a count before the
        // number of one.
        let foo = |at: u32, which| (at + 100 + MAP_OFFSET, ("TFoo", which));
        let class = (foo(15, 0).0 | CLASS_MASK, ("TFoo", 0));
        for data in [7, class.0, BYTE_COUNT_MASK | 4, foo(11, 0).0] {
            w.write_u32(data);
        }
        let bytes = w.into_inner();
        let found = named_places(&bytes, 100);
        assert_eq!(found, HashMap::from([foo(11, 0), class, foo(28, 1)]));
    }

    /// Map positions past 32 bits, of the tag or of its class, are
    /// `LimitExceeded`.
    #[test]
    fn map_positions_past_32_bits_are_limit_exceeded() {
        let mut tag = (9 | BYTE_COUNT_MASK).to_be_bytes().to_vec();
        tag.extend_from_slice(&NEW_CLASS_TAG.to_be_bytes());
        tag.extend_from_slice(b"TFoo\0");
        let refs = [0, 0, 0, 0x40, 0, 0, 0, 0];
        // The tag's own position; the class's, 4 bytes on.
        for (bytes, origin) in [
            (&refs[..], u32::MAX),
            (&tag[..], u32::MAX - 1),
            (&tag[..], u32::MAX - 5),
        ] {
            let e = read_tag(&mut RBuffer::new(bytes, origin), &mut ClassMap::default())
                .expect_err("past 32 bits");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{origin}");
            assert_eq!(e.to_string(), "buffer position exceeds 32 bits");
        }
        // Just below, both fit.
        let at = read_tag(
            &mut RBuffer::new(&tag, u32::MAX - 6),
            &mut ClassMap::default(),
        );
        assert!(matches!(at, Ok(Tag::Object { .. })), "{at:?}");
        assert_eq!(map_position(u32::MAX - 2).expect("fits"), u32::MAX);
    }
}
