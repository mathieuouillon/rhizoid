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
use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, Result};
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
/// Objects, trees and `RNTuple`s (with their attribute sets) keep their
/// names, cycles, titles, times and bytes: data is not decompressed, so this is fast, and the new file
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
/// another file, an `RNTuple` whose attribute sets cannot be read) and for
/// a file that was not closed; `LimitExceeded` for a
/// record with a short key that would move past 2 GiB. On an error `to` is
/// as it was.
pub fn compact(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<u64> {
    let (from, to) = (from.as_ref(), to.as_ref());
    // It would take the place of the file being read.
    if let (Ok(a), Ok(b)) = (from.canonicalize(), to.canonicalize())
        && a == b
    {
        return Err(Error::invalid_input(
            "a file is compacted into another file, not into itself",
        ));
    }
    let file = File::open(from)?;
    let in_file = |e: Error| e.with_context(Context::file(from));
    super::replace(to, |create| copy(&file, create).map_err(in_file))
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
    let mut mover = Mover::new(file)?;
    let mut out = create(options)?;
    // Every class description of the file goes with its records: which of
    // them the data inside baskets and pages needs is not looked into.
    let set = file.streamer_set()?;
    out.sources.push(std::sync::Arc::clone(&set));
    out.register_infos(&set.iter().cloned().collect::<Vec<_>>());
    mover.directory(&mut out, &file.root(), 0)?;
    out.close()
}

/// A file being copied into another.
pub(super) struct Mover<'f> {
    pub(super) file: &'f File,
    /// Where every record of `file` starts, and its length, in order.
    records: Vec<(u64, u32)>,
    /// Where the records copied so far went, by where they were.
    moved: HashMap<u64, u64>,
    /// The directories copied or being copied, by where their keys are: a
    /// crafted file may put a directory inside itself.
    entered: HashSet<u64>,
    /// The most bytes a key of the `RNTuple` being copied holds: a blob in
    /// several keys names them inside itself, which a copy does not move.
    pub(super) max_key: u64,
}

/// Puts `bytes` at `at` in `buffer`.
pub(super) fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) -> Result<()> {
    buffer
        .get_mut(at..)
        .and_then(|rest| rest.get_mut(..bytes.len()))
        .map(|spot| spot.copy_from_slice(bytes))
        .ok_or_else(|| Error::malformed("a place past the end of its object"))
}

impl<'f> Mover<'f> {
    pub(super) fn new(file: &'f File) -> Result<Self> {
        // A file whose keys alone are damaged is copied from what the records
        // say; not one whose records, or class descriptions, are not whole.
        let header = file.header();
        let recovered = |d: &Diagnostic| d.kind() == DiagnosticKind::Recovered;
        if (file.len() < header.end().get() || header.seek_info.get() == 0)
            && file.diagnostics().iter().any(recovered)
        {
            return Err(super::not_closed());
        }
        Ok(Self {
            file,
            records: file.records()?,
            moved: HashMap::new(),
            entered: HashSet::new(),
            max_key: 0,
        })
    }

    /// Copies the keys of `dir`, and its subdirectories, into directory
    /// `at` of the new file.
    pub(super) fn directory(
        &mut self,
        out: &mut WritableFile,
        dir: &Directory,
        at: usize,
    ) -> Result<()> {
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
                    let sub = out.mkdir_titled(at, &key.name, &key.title)?;
                    self.directory(out, &dir.subdir(&key.name)?, sub)?;
                }
                continue;
            }
            let moved = self
                .key(out, key, at, key.cycle)
                .map_err(|e| e.with_context(Context::Key(dir.full_path(&key.name))))?;
            out.list_key(at, moved);
        }
        Ok(())
    }

    /// Copies what a key names, and the records it refers to, into directory
    /// `at`, as a cycle of its name.
    pub(super) fn key(
        &mut self,
        out: &mut WritableFile,
        key: &KeyHeader,
        at: usize,
        cycle: i16,
    ) -> Result<KeyHeader> {
        let key = KeyHeader {
            cycle,
            ..key.clone()
        };
        match key.class_name.as_str() {
            "ROOT::RNTuple" | "ROOT::Experimental::RNTuple" => self.rntuple(out, &key, at),
            class if self.is_tree(class) => self.tree(out, &key, at),
            _ => {
                let (_, moved) = self.record(out, at, key.seek_key.get(), Some(cycle))?;
                moved
                    .ok_or_else(|| Error::malformed("two keys of a directory name the same record"))
            }
        }
    }

    /// Whether `class` is `TTree` or derives from it, by its description.
    pub(super) fn is_tree(&self, class: &str) -> bool {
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
    fn record(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        offset: u64,
        cycle: Option<i16>,
    ) -> Result<(u64, Option<KeyHeader>)> {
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
        let key = out.copy_record(dir, stored, cycle)?;
        let to = key.seek_key.get();
        self.moved.insert(start, to);
        Ok((to + within, Some(key)))
    }

    /// Copies what is at each of `offsets`, in the order it has in the old
    /// file, so that what was read in one sweep still is. Returns where
    /// each went.
    pub(super) fn records(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        offsets: &[u64],
    ) -> Result<HashMap<u64, u64>> {
        let mut sorted = offsets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        sorted
            .into_iter()
            .map(|offset| Ok((offset, self.record(out, dir, offset, None)?.0)))
            .collect()
    }

    /// Copies a tree: its baskets, then its object, with the places of the
    /// baskets rewritten in it.
    fn tree(&mut self, out: &mut WritableFile, key: &KeyHeader, dir: usize) -> Result<KeyHeader> {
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
                return Err(Error::unsupported(
                    "a tree whose basket places are not 64-bit",
                ));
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
            if !self.is_record(seek) {
                return Err(Error::unsupported(format!(
                    "a tree with a basket at {seek}, where this file has no record \
                     (baskets in another file?)"
                )));
            }
        }
        let moved = self.records(out, dir, &wanted)?;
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
                .unwrap_or_else(|| out.compression_setting_value())
        } else {
            Compression::NONE
        };
        out.copy_object(dir, key, &object, compression)
    }

    /// Whether a record starts at `offset`.
    pub(super) fn is_record(&self, offset: u64) -> bool {
        let at = self
            .records
            .binary_search_by_key(&offset, |&(start, _)| start);
        at.is_ok()
    }

    /// Refuses a blob of the `RNTuple` being copied in several keys.
    fn one_key(&self, nbytes: u64) -> Result<()> {
        match format::chunks(nbytes, self.max_key)? {
            None => Ok(()),
            Some(_) => Err(Error::unsupported(
                "an RNTuple with a blob in several keys (over its largest key)",
            )),
        }
    }

    /// Reads an envelope of `len` bytes stored as `nbytes` at `offset`.
    pub(super) fn envelope(&self, offset: u64, nbytes: u64, len: u64) -> Result<Vec<u8>> {
        self.one_key(nbytes)?;
        if len > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "RNTuple metadata of {len} bytes"
            )));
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

    /// Copies the pages of a page list, but those of column `skip`, and
    /// reads it with their new places.
    pub(super) fn page_list(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        (link, checksum): (format::EnvLink, u64),
        skip: Option<usize>,
    ) -> Result<(Vec<u8>, Vec<format::Cluster>)> {
        let mut list = self.envelope(link.locator.offset, link.locator.nbytes, link.len)?;
        let clusters = format::page_list(&list, checksum)?;
        for page in clusters
            .iter()
            .flat_map(|c| &c.columns)
            .flat_map(|c| &c.pages)
        {
            self.one_key(
                page.locator
                    .nbytes
                    .saturating_add(if page.checksum { 8 } else { 0 }),
            )?;
        }
        // A page of no bytes is nowhere.
        let pages: Vec<format::Locator> = clusters
            .iter()
            .flat_map(|cluster| cluster.columns.iter().enumerate())
            .filter(|&(i, _)| Some(i) != skip)
            .flat_map(|(_, column)| &column.pages)
            .map(|page| page.locator)
            .filter(|locator| locator.nbytes > 0)
            .collect();
        let offsets: Vec<u64> = pages.iter().map(|locator| locator.offset).collect();
        let moved = self.records(out, dir, &offsets)?;
        for locator in &pages {
            let to = moved
                .get(&locator.offset)
                .ok_or_else(|| Error::malformed("a page that was not copied"))?;
            locator.rewrite(&mut list, *to, locator.nbytes)?;
        }
        Ok((list, clusters))
    }

    /// The bytes of a page of `len` bytes unpacked, checked against its
    /// checksum when it has one, and decompressed.
    pub(super) fn page(&self, page: &format::Page, len: u64) -> Result<Vec<u8>> {
        let nbytes = page.locator.nbytes;
        let stored = nbytes.saturating_add(if page.checksum { 8 } else { 0 });
        self.one_key(stored)?;
        if len > self.file.max_object_bytes() || stored > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!("a page of {len} bytes")));
        }
        let at = FileOffset::new(page.locator.offset);
        let end = at
            .checked_add(stored)
            .ok_or_else(|| Error::malformed("a page position"))?;
        let bytes = self.file.source().read_at(at..end)?;
        let n = usize::try_from(nbytes).map_err(|_| Error::malformed("a page size"))?;
        let (data, sum) = bytes
            .split_at_checked(n)
            .ok_or_else(|| Error::unexpected_eof(format!("a page of {nbytes} bytes")))?;
        if page.checksum
            && crate::CHECKSUMS
            && sum.first_chunk::<8>().map(|s| u64::from_le_bytes(*s))
                != Some(xxhash_rust::xxh3::xxh3_64(data))
        {
            return Err(Error::malformed(format!(
                "the checksum of the page at {} does not match",
                page.locator.offset
            )));
        }
        let len = usize::try_from(len).map_err(|_| Error::malformed("a page size"))?;
        if data.len() >= len {
            Ok(data.get(..len).unwrap_or_default().to_vec())
        } else {
            compress::decompress(data, len)
        }
    }

    /// Copies the header of an `RNTuple`; where it went.
    pub(super) fn header(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        anchor: &format::Anchor,
    ) -> Result<u64> {
        Ok(self.record(out, dir, anchor.seek_header, None)?.0)
    }

    /// Copies an `RNTuple`: its header and pages as they are, then its
    /// page lists, its attribute sets, its footer and its anchor, each
    /// naming where what it refers to went.
    fn rntuple(
        &mut self,
        out: &mut WritableFile,
        key: &KeyHeader,
        dir: usize,
    ) -> Result<KeyHeader> {
        let mut object = self.file.read_object(key, &key.name)?;
        self.ntuple_of(out, dir, &mut object, Some(&key.name))?;
        out.copy_object(dir, key, &object, Compression::NONE)
    }

    /// Copies what the anchor `object` names, and rewrites it to name where
    /// that went. `name` is the `RNTuple`'s, for one that may have attribute
    /// sets; `None` for an attribute set, which has none.
    fn ntuple_of(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        object: &mut [u8],
        name: Option<&str>,
    ) -> Result<()> {
        let anchor = format::Anchor::decode(object)?;
        self.max_key = anchor.max_key_size;
        let header = self.envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)?;
        let (_, checksum) = format::envelope(&header, format::HEADER)?;
        let mut footer =
            self.envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)?;
        let read = format::Footer::decode(&footer, checksum)?;
        if let Some(why) = &read.attribute_error {
            return Err(Error::unsupported(format!(
                "an RNTuple whose attribute sets cannot be read: {why}"
            )));
        }
        if !read.attribute_sets.is_empty() {
            let Some(name) = name else {
                return Err(Error::malformed("an attribute set with attribute sets"));
            };
            // ROOT writes them before the footer that links to them.
            for set in &read.attribute_sets {
                let (offset, nbytes) = self
                    .attribute_set(out, dir, set)
                    .map_err(|e| e.with_context(Context::Key(format!("{name}/{}", set.name))))?;
                set.locator.rewrite(&mut footer, offset, nbytes)?;
            }
            self.max_key = anchor.max_key_size;
        }
        self.ntuple_parts(out, dir, object, (&anchor, checksum), (&read, footer))
    }

    /// Copies the header and the page lists of an `RNTuple` whose footer,
    /// `read` from `footer`, was, writes its footer, and rewrites its anchor.
    fn ntuple_parts(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        object: &mut [u8],
        (anchor, checksum): (&format::Anchor, u64),
        (read, mut footer): (&format::Footer, Vec<u8>),
    ) -> Result<()> {
        let (seek_header, _) = self.record(out, dir, anchor.seek_header, None)?;
        for group in &read.groups {
            let link = group.page_list;
            let (mut list, _) = self.page_list(out, dir, (link, checksum), None)?;
            format::reseal(&mut list)?;
            let written = out.append_envelope(dir, &list, self.max_key)?;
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
        let written = out.append_envelope(dir, &footer, self.max_key)?;
        rewrite_anchor(object, seek_header, written)
    }

    /// Copies an attribute set: what its anchor names, then its anchor,
    /// under a key like the one it had, that no directory lists. Where its
    /// anchor's object is now, and its size.
    fn attribute_set(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        set: &format::AttributeSet,
    ) -> Result<(u64, u64)> {
        let offset = set.locator.offset;
        let (start, nbytes) = self
            .records
            .partition_point(|&(start, _)| start <= offset)
            .checked_sub(1)
            .and_then(|i| self.records.get(i).copied())
            .ok_or_else(|| {
                Error::malformed(format!("an attribute anchor at {offset}, in no record"))
            })?;
        let stored = self.file.stored_record(FileOffset::new(start), nbytes)?;
        let key = KeyHeader::decode(&mut RBuffer::new(&stored, 0))?;
        let data = stored.get(usize::from(key.key_len)..).unwrap_or_default();
        if start.checked_add(u64::from(key.key_len)) != Some(offset)
            || data.len() as u64 != set.locator.nbytes
        {
            return Err(Error::unsupported(format!(
                "an attribute anchor of {} bytes at {offset} that is not the object of a key",
                set.locator.nbytes
            )));
        }
        let len = u64::from(set.anchor_len);
        if len > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "an attribute anchor of {len} bytes"
            )));
        }
        let mut object = if data.len() as u64 == len {
            data.to_vec()
        } else {
            let len = usize::try_from(len).map_err(|_| Error::malformed("an anchor length"))?;
            compress::decompress(data, len)?
        };
        self.ntuple_of(out, dir, &mut object, None)?;
        // Compressed as it was, whatever the file's own setting is.
        let compression = if data.len() as u64 == len {
            Compression::NONE
        } else {
            compress::setting_of(data).unwrap_or_else(|| out.compression_setting_value())
        };
        let moved = out.copy_object(dir, &key, &object, compression)?;
        let at = moved.seek_key.get() + u64::from(moved.key_len);
        let data = moved.nbytes.saturating_sub(u32::from(moved.key_len));
        Ok((at, u64::from(data)))
    }
}

/// Rewrites an anchor to name where its header and footer are now.
pub(super) fn rewrite_anchor(
    object: &mut [u8],
    seek_header: u64,
    footer: super::EnvelopeRecord,
) -> Result<()> {
    // Six big-endian numbers after its versions, then the checksum of
    // everything after the byte count and class version.
    let field = |i: usize| 14 + 8 * i;
    put(object, field(0), &seek_header.to_be_bytes())?;
    put(object, field(3), &footer.offset.to_be_bytes())?;
    put(object, field(4), &footer.nbytes.to_be_bytes())?;
    put(object, field(5), &footer.len.to_be_bytes())?;
    let end = object
        .len()
        .checked_sub(8)
        .ok_or_else(|| Error::malformed("RNTuple anchor too short"))?;
    let sum = xxhash_rust::xxh3::xxh3_64(object.get(6..end).unwrap_or_default());
    put(object, end, &sum.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;

    /// An envelope as large as the limits allow is read, and one byte more
    /// is refused before anything is.
    #[test]
    fn envelopes_are_read_up_to_the_limit() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let most = 1 << 20;
        let limits = crate::ReadLimits::default().max_object_bytes(most);
        let file = crate::ReadOptions::default()
            .limits(limits)
            .open(path)
            .expect("open");
        let mover = Mover::new(&file).expect("mover");
        // Nothing is stored there: of the length allowed, it cannot be
        // decompressed; of one more, it is not tried.
        let kind = |len| {
            mover
                .envelope(0, 0, len)
                .map(drop)
                .expect_err("nothing")
                .kind()
        };
        assert_ne!(kind(most), ErrorKind::LimitExceeded);
        assert_eq!(kind(most + 1), ErrorKind::LimitExceeded);
    }
}
