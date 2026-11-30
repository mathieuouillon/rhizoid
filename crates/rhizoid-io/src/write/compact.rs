//! [`compact`]: a file rewritten without the space its updates left.
//!
//! Records are copied as they are stored, compressed bytes and all: nothing
//! is decoded and encoded again but what names a place in the file. Those
//! are few: a tree's branches name their baskets, an `RNTuple`'s anchor
//! its header and footer, its footer its page lists, and a page list its
//! pages. Each is rewritten in place, in the bytes it was read from, so
//! everything around it stays what the file's writer made it.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::compress::{self, Compression};
use crate::core::buffer::RBuffer;
use crate::core::error::{Context, Error, ErrorKind, Result};
use crate::core::key::KeyHeader;
use crate::file::{Directory, File};
use crate::ntuple::format;
use crate::streamer::{self, Decoder, Scalar};
use rhizoid_source::FileOffset;

use super::{WritableFile, WriteOptions};

/// The member of a branch that names its baskets.
const BASKET_SEEKS: &str = "fBasketSeek";

/// Copies the file at `from` to `to` without its free space: the gaps that
/// removed and replaced objects left, and the records nothing refers to
/// any more. Returns the length of the new file.
///
/// Objects, trees and `RNTuple`s keep their names, cycles, titles, times
/// and bytes: data is not decompressed, so this is fast, and the new file
/// holds what the old one did. `from` is not changed; to replace it, rename
/// the new file over it.
///
/// ```
/// use rhizoid_io::objects::Named;
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-compact-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # std::env::set_current_dir(&dir)?;
///
/// rhizoid_io::create("run.root", |f| f.put("note", &Named::new("note", "first")))?;
/// for i in 0..20 {
///     rhizoid_io::update("run.root", |f| {
///         f.put("note", &Named::new("note", format!("draft {i}")))
///     })?;
/// }
/// let before = std::fs::metadata("run.root")?.len();
/// let after = rhizoid_io::compact("run.root", "small.root")?;
/// assert!(after <= before);
///
/// let note: Named = rhizoid_io::File::open("small.root")?.get("note")?;
/// assert_eq!(note.title(), "draft 19");
/// # std::env::set_current_dir(std::env::temp_dir())?;
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// `InvalidInput` if `to` is `from`; those of [`File::open`] and of
/// [`create`](crate::create); `Unsupported` for a tree or an `RNTuple`
/// whose places in the file cannot all be found (a tree with baskets in
/// another file, an `RNTuple` with attribute sets); `LimitExceeded` for a
/// record with a short key that would move past 2 GiB. On an error `to` is
/// left unfinished, and is not a file to read.
pub fn compact(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<u64> {
    let (from, to) = (from.as_ref(), to.as_ref());
    // Creating `to` empties it: it must not be the file being read.
    if let (Ok(a), Ok(b)) = (from.canonicalize(), to.canonicalize())
        && a == b
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "a file is compacted into another file, not into itself",
        ));
    }
    let file = File::open(from)?;
    copy(&file, |options| WritableFile::create(to, options))?;
    Ok(std::fs::metadata(to)?.len())
}

/// Copies `file` into the file `create` makes with the options given to
/// it: the title and the compression setting of `file`.
pub(crate) fn copy(
    file: &File,
    create: impl FnOnce(WriteOptions) -> Result<WritableFile>,
) -> Result<()> {
    let header = file.header();
    let options = WriteOptions::new()
        .title(file.title())
        .compression(Compression::try_from(header.compression_setting()).unwrap_or_default());
    let mut out = create(options)?;
    // Every class description of the file goes with its records: which of
    // them the data inside baskets and pages needs is not looked into.
    let set = file.streamer_set()?;
    out.sources.push(std::sync::Arc::clone(&set));
    out.register_infos(&set.iter().cloned().collect::<Vec<_>>());
    let mut mover = Mover {
        file,
        out,
        records: file.records()?,
        moved: HashMap::new(),
        entered: HashSet::new(),
    };
    mover.directory(&file.root(), 0)?;
    mover.out.close()
}

/// A file being copied into another.
struct Mover<'f> {
    file: &'f File,
    out: WritableFile,
    /// Where every record of `file` starts, and its length, in order.
    records: Vec<(u64, u32)>,
    /// Where the records copied so far went, by where they were.
    moved: HashMap<u64, u64>,
    /// The directories copied or being copied, by where their keys are: a
    /// crafted file may put a directory inside itself.
    entered: HashSet<u64>,
}

fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message)
}

/// Puts `bytes` at `at` in `buffer`.
fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) -> Result<()> {
    buffer
        .get_mut(at..)
        .and_then(|rest| rest.get_mut(..bytes.len()))
        .map(|spot| spot.copy_from_slice(bytes))
        .ok_or_else(|| Error::malformed("a place past the end of its object"))
}

impl Mover<'_> {
    /// Copies the keys of `dir`, and its subdirectories, into directory
    /// `at` of the new file.
    fn directory(&mut self, dir: &Directory, at: usize) -> Result<()> {
        let mut made = HashSet::new();
        for key in dir.raw_keys() {
            if key.is_directory() {
                // Cycles of a directory are one directory.
                if made.insert(key.name.clone()) {
                    if !self.entered.insert(key.seek_key.get()) {
                        return Err(Error::malformed(format!(
                            "directory `{}` is in the file twice, or inside itself",
                            dir.full_path(&key.name)
                        )));
                    }
                    let sub = self.out.mkdir_titled(at, &key.name, &key.title)?;
                    self.directory(&dir.subdir(&key.name)?, sub)?;
                }
                continue;
            }
            let moved = match key.class_name.as_str() {
                "ROOT::RNTuple" | "ROOT::Experimental::RNTuple" => self.rntuple(key, at),
                class if self.is_tree(class) => self.tree(key, at),
                _ => self.record(at, key.seek_key.get()).and_then(|(_, key)| {
                    key.ok_or_else(|| {
                        Error::malformed("two keys of a directory name the same record")
                    })
                }),
            }
            .map_err(|e| e.with_context(Context::Key(dir.full_path(&key.name))))?;
            self.out.list_key(at, moved);
        }
        Ok(())
    }

    /// Whether `class` is `TTree` or derives from it, by its description.
    fn is_tree(&self, class: &str) -> bool {
        fn derives(set: &streamer::StreamerSet, class: &str, depth: u32) -> bool {
            if class == "TTree" {
                return true;
            }
            let sets = [set, streamer::builtin()];
            depth < 8
                && sets.iter().any(|s| {
                    s.iter().filter(|i| i.class_name() == class).any(|info| {
                        info.elements().iter().any(|e| {
                            matches!(e.kind(), streamer::ElementKind::Base { .. })
                                && derives(set, e.name(), depth + 1)
                        })
                    })
                })
        }
        matches!(class, "TTree" | "TNtuple" | "TNtupleD")
            || self
                .file
                .streamer_set()
                .is_ok_and(|set| derives(&set, class, 0))
    }

    /// Copies the record holding the byte at `offset` of the old file, if
    /// it was not copied yet, as a record of directory `dir`. Returns where
    /// that byte is in the new file, and the record's new key if this call
    /// copied it.
    fn record(&mut self, dir: usize, offset: u64) -> Result<(u64, Option<KeyHeader>)> {
        let (start, nbytes) = self
            .records
            .partition_point(|&(start, _)| start <= offset)
            .checked_sub(1)
            .and_then(|i| self.records.get(i).copied())
            .filter(|&(start, nbytes)| offset - start < u64::from(nbytes))
            .ok_or_else(|| Error::malformed(format!("offset {offset} is in no record")))?;
        let within = offset - start;
        if let Some(to) = self.moved.get(&start) {
            return Ok((to + within, None));
        }
        let stored = self.file.stored_record(FileOffset::new(start), nbytes)?;
        let key = self.out.copy_record(dir, stored)?;
        let to = key.seek_key.get();
        self.moved.insert(start, to);
        Ok((to + within, Some(key)))
    }

    /// Copies what is at each of `offsets`, in the order it has in the old
    /// file, so that what was read in one sweep still is. Returns where
    /// each went.
    fn records(&mut self, dir: usize, offsets: &[u64]) -> Result<HashMap<u64, u64>> {
        let mut sorted = offsets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        sorted
            .into_iter()
            .map(|offset| Ok((offset, self.record(dir, offset)?.0)))
            .collect()
    }

    /// Copies a tree: its baskets, then its object, with the places of the
    /// baskets rewritten in it.
    fn tree(&mut self, key: &KeyHeader, dir: usize) -> Result<KeyHeader> {
        let mut object = self.file.read_object(key, &key.name)?;
        let set = self.file.streamer_set()?;
        let mut decoder =
            Decoder::new(&set, streamer::builtin(), self.file.on_mismatch()).watching(BASKET_SEEKS);
        decoder.object(
            &mut RBuffer::new(&object, u32::from(key.key_len)),
            &key.class_name,
        )?;
        // Every branch's array of basket places: 64-bit, big-endian.
        let mut places = Vec::new();
        for array in decoder.into_watched() {
            if array.scalar != Scalar::I64 {
                return Err(unsupported("a tree whose basket places are not 64-bit"));
            }
            places.extend((0..array.len).map(|i| array.at + 8 * i));
        }
        let seek_at = |object: &[u8], at: usize| {
            object
                .get(at..)
                .and_then(|rest| rest.first_chunk::<8>())
                .map(|bytes| u64::from_be_bytes(*bytes))
                .ok_or_else(|| Error::malformed("a basket place past the end of its tree"))
        };
        let mut seeks = Vec::with_capacity(places.len());
        for &at in &places {
            seeks.push(seek_at(&object, at)?);
        }
        // Zero is no basket: one still in memory, or not written yet.
        let wanted: Vec<u64> = seeks.iter().copied().filter(|&seek| seek != 0).collect();
        for &seek in &wanted {
            if !self.records.iter().any(|&(start, _)| start == seek) {
                return Err(unsupported(format!(
                    "a tree with a basket at {seek}, where this file has no record \
                     (baskets in another file?)"
                )));
            }
        }
        let moved = self.records(dir, &wanted)?;
        for (&at, seek) in places.iter().zip(&seeks) {
            if let Some(to) = moved.get(seek) {
                put(&mut object, at, &to.to_be_bytes())?;
            }
        }
        // Compressed as it was, whatever the file's own setting is.
        let compression = if key.is_compressed() {
            let stored = self.file.stored_record(key.seek_key, key.nbytes)?;
            stored
                .get(usize::from(key.key_len)..)
                .and_then(compress::setting_of)
                .unwrap_or_else(|| self.out.compression_setting_value())
        } else {
            Compression::NONE
        };
        self.out.copy_object(dir, key, &object, compression)
    }

    /// Reads an envelope of `len` bytes stored as `nbytes` at `offset`.
    fn envelope(&self, offset: u64, nbytes: u64, len: u64) -> Result<Vec<u8>> {
        if len > self.file.max_object_bytes() {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!("RNTuple metadata of {len} bytes"),
            ));
        }
        let at = FileOffset::new(offset);
        let end = at
            .checked_add(nbytes)
            .ok_or_else(|| Error::malformed("RNTuple envelope position"))?;
        let stored = self.file.source().read_at(at..end)?;
        if nbytes == len {
            Ok(stored.to_vec())
        } else {
            let len = usize::try_from(len).map_err(|_| Error::malformed("envelope length"))?;
            compress::decompress(&stored, len)
        }
    }

    /// Copies an `RNTuple`: its header and pages as they are, then its
    /// page lists, its footer and its anchor, each naming where what it
    /// refers to went.
    fn rntuple(&mut self, key: &KeyHeader, dir: usize) -> Result<KeyHeader> {
        let mut object = self.file.read_object(key, &key.name)?;
        let anchor = format::Anchor::decode(&object)?;
        let header = self.envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)?;
        let (_, checksum) = format::envelope(&header, format::HEADER)?;
        let mut footer =
            self.envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)?;
        let read = format::Footer::decode(&footer, checksum)?;
        if read.attribute_sets > 0 {
            return Err(unsupported("an RNTuple with attribute sets"));
        }
        let (seek_header, _) = self.record(dir, anchor.seek_header)?;

        for group in &read.groups {
            let link = group.page_list;
            let mut list = self.envelope(link.locator.offset, link.locator.nbytes, link.len)?;
            // A page of no bytes is nowhere.
            let pages: Vec<format::Locator> = format::page_list(&list, checksum)?
                .iter()
                .flat_map(|cluster| &cluster.columns)
                .flat_map(|column| &column.pages)
                .map(|page| page.locator)
                .filter(|locator| locator.nbytes > 0)
                .collect();
            let offsets: Vec<u64> = pages.iter().map(|locator| locator.offset).collect();
            let moved = self.records(dir, &offsets)?;
            for locator in &pages {
                let to = moved
                    .get(&locator.offset)
                    .ok_or_else(|| Error::malformed("a page that was not copied"))?;
                locator.rewrite(&mut list, *to, locator.nbytes)?;
            }
            format::reseal(&mut list)?;
            let written = self.out.append_envelope(dir, &list)?;
            // The link is the envelope's length, then its locator.
            let length_at = link
                .locator
                .at
                .checked_sub(8)
                .ok_or_else(|| Error::malformed("an envelope link at the start of a footer"))?;
            put(&mut footer, length_at, &written.len.to_le_bytes())?;
            link.locator
                .rewrite(&mut footer, written.offset, written.nbytes)?;
        }
        format::reseal(&mut footer)?;
        let written = self.out.append_envelope(dir, &footer)?;

        // The anchor: six big-endian numbers after its versions, then the
        // checksum of everything after the byte count and class version.
        let field = |i: usize| 14 + 8 * i;
        put(&mut object, field(0), &seek_header.to_be_bytes())?;
        put(&mut object, field(3), &written.offset.to_be_bytes())?;
        put(&mut object, field(4), &written.nbytes.to_be_bytes())?;
        put(&mut object, field(5), &written.len.to_be_bytes())?;
        let end = object
            .len()
            .checked_sub(8)
            .ok_or_else(|| Error::malformed("RNTuple anchor too short"))?;
        let sum = xxhash_rust::xxh3::xxh3_64(object.get(6..end).unwrap_or_default());
        put(&mut object, end, &sum.to_be_bytes())?;
        self.out.copy_object(dir, key, &object, Compression::NONE)
    }
}
