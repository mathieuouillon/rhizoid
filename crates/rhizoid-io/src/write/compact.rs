//! [`compact`]: a file rewritten without the space its updates left.
//!
//! Records are copied as they are stored, compressed bytes and all: nothing
//! is decoded and encoded again but what names a place in the file. Those
//! are few: a tree's branches name their baskets, an `RNTuple`'s anchor
//! its header and footer, its footer its page lists, and a page list its
//! pages. Each is rewritten in place, in the bytes it was read from, so
//! everything around it stays what the file's writer made it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::compress::{self, Compression};
use crate::core::buffer::RBuffer;
use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result};
use crate::core::key::KeyHeader;
use crate::file::{Directory, File, ReadOptions};
use crate::ntuple::format;
use crate::streamer::{
    self, Decoder, Deep, DynObject, Scalar, Scalars, StreamerSet, Value, Watched,
};
use crate::tree::basket::Basket;
use crate::tree::stored::{
    StoredBasket, basket_tables, check_not_more, int, ints, items, stored_baskets, text, whole,
};
use crate::tree::{BasketRef, Loc, basket_refs, member_named};
use crate::url_hint::PathUse;
use rhizoid_source::FileOffset;

use super::merge::{Named, There, each_branch, has, processes_of};
use super::used::{Pointers, baskets_in, branch_tags, branches_in, hidden, names_a_branch};
use super::{BasketRecord, PreparedBasket, WritableFile, WriteOptions};

/// The member of a branch that names its baskets.
const BASKET_SEEKS: &str = "fBasketSeek";

/// Options for compacting a file: set some, then
/// [`compact`](Self::compact) with them. The function [`compact`] uses the
/// default ones.
#[derive(Clone, Debug, Default)]
pub struct CompactOptions {
    read: ReadOptions,
}

impl CompactOptions {
    /// The default options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How the file is read: its limits, the places that the files its
    /// trees' branches keep baskets in may be read from
    /// ([`ReadOptions::other_files`]), and whether objects nested deep are
    /// read, walked and written on threads of rhizoid's own
    /// ([`ReadOptions::deep_threads`]), as many as their
    /// [`ReadLimits::max_deep_threads`](crate::ReadLimits::max_deep_threads)
    /// allows for reading one object, and any number for walking and
    /// writing what was read; the default ones by default. Those
    /// baskets are copied into the new file.
    #[must_use]
    pub fn read(mut self, options: ReadOptions) -> Self {
        self.read = options;
        self
    }

    /// Copies the file at `from` to `to` without its free space, with these
    /// options, as [`compact`] does with the default ones.
    ///
    /// # Errors
    ///
    /// As [`compact`].
    pub fn compact(self, from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<u64> {
        let (from, to) = (from.as_ref(), to.as_ref());
        // It would take the place of the file being read.
        if let (Ok(a), Ok(b)) = (from.canonicalize(), to.canonicalize())
            && a == b
        {
            return Err(Error::invalid_input(
                "a file is compacted into another file, not into itself",
            ));
        }
        let deep = Deep::compact(self.read.deep().threads());
        let file = File::open_local(from, PathUse::CopyFrom, self.read.with_deep(deep))?;
        let in_file = |e: Error| e.with_context(Context::file(from));
        super::replace(to, |create| copy(&file, create).map_err(in_file))
    }
}

/// Copies the file at `from` to `to` without its free space, with the
/// default options ([`CompactOptions::compact`] does it with others): the
/// gaps that removed and replaced objects left, and the records nothing
/// refers to any more. Returns the length of the new file.
///
/// Objects, trees and `RNTuple`s (with their attribute sets) keep their
/// names, cycles, titles, times and bytes: the baskets and pages are not
/// decompressed, so this is fast, and the new file holds what the old one
/// did. An object is, to see whether it holds a tree, as a list may: that
/// tree's baskets are copied too. Two things
/// are written again, as ROOT's `hadd` writes them: a tree whose branches
/// keep baskets in another file (`TBranch::SetFile`) has them in the new
/// file, copied as they are stored ([`CompactOptions::read`] says where
/// that file may be read from); and an `RNTuple` blob in several keys is
/// in as many new ones. `from` is not changed; to replace it, rename the
/// new file over it.
///
/// ```
/// use rhizoid_io::objects::Named;
/// use rhizoid_io::{File, FileWriter};
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-compact-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # std::env::set_current_dir(&dir)?;
///
/// let f = FileWriter::create("run.root")?;
/// f.put("note", &Named::new("note", "first"))?;
/// f.finish()?;
/// for i in 0..20 {
///     let f = FileWriter::update("run.root")?;
///     f.put("note", &Named::new("note", format!("draft {i}")))?;
///     f.finish()?;
/// }
/// let before = std::fs::metadata("run.root")?.len();
/// let after = rhizoid_io::compact("run.root", "small.root")?;
/// assert!(after <= before);
///
/// let note: Named = File::open("small.root")?.get("note")?;
/// assert_eq!(note.title(), "draft 19");
/// # std::env::set_current_dir(std::env::temp_dir())?;
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// `InvalidInput` if `to` is `from`; those of [`File::open`], of
/// [`FileWriter::create`](crate::FileWriter::create), and of opening a file that a branch keeps
/// its baskets in ([`OtherFiles`](crate::OtherFiles)); `Unsupported`
/// for an `RNTuple` whose attribute sets cannot be read, for an object with
/// a part that is not decoded and may hold a tree, or with a tree that keeps
/// baskets in another file, for a tree that does and holds another tree, for a file that
/// was not closed, for a branch with more entries than its tree or with
/// entries in no basket, and for a tree with references that keeps
/// baskets in another file with processes (`TProcessID`s) that its own has
/// not; `Malformed` for a
/// tree that names a basket where its file has none; `LimitExceeded` for a record with a short key, or a basket a tree
/// of ROOT 3's layout names in 32 bits, that would move past 2 GiB, and for an object past
/// [`ReadLimits::max_object_bytes`](crate::ReadLimits::max_object_bytes),
/// which may hold a tree. An object that is damaged is copied as it is
/// stored. On an
/// error `to` is as it was, unless the error says that the new file is in
/// place (its directory could not be synced). If only the last rename fails,
/// the new file, whole, is kept beside it, and the error says where.
pub fn compact(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<u64> {
    CompactOptions::new().compact(from, to)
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
        .compression(Compression::try_from(header.compression_setting()).unwrap_or_default())
        // What is written was read under the limit on threads of the read;
        // writes have none.
        .with_deep(file.deep().unlimited());
    let mut mover = Mover::new(file)?;
    let mut out = create(options)?;
    // Every class description of the file goes with its records: which of
    // them the data inside baskets and pages needs is not looked into.
    let set = file.streamer_set()?;
    out.sources.push(Arc::clone(&set));
    out.register_infos(&set.iter().cloned().collect::<Vec<_>>());
    mover.directory(&mut out, &file.root(), 0)?;
    out.close()
}

/// A file being copied into another.
pub(super) struct Mover {
    pub(super) file: File,
    /// Where every record of `file` starts, and its length, in order.
    records: Vec<(u64, u32)>,
    /// Where the records copied so far went, by where they were.
    moved: HashMap<u64, u64>,
    /// Where the `RNTuple` blobs written again so far went, by where their
    /// data was.
    rewritten: HashMap<u64, u64>,
    /// The directories copied or being copied, by where their keys are: a
    /// crafted file may put a directory inside itself.
    entered: HashSet<u64>,
    /// The most bytes a key of the `RNTuple` being copied holds: a blob
    /// larger is in several keys, the first naming the others at its end.
    pub(super) max_key: u64,
    /// The files that branches of its trees keep their baskets in, by the
    /// name the branches give, opened as `file`'s options allow.
    beside: HashMap<String, Mover>,
    /// What is added to the numbers of the processes (`TProcessID`s) that
    /// references in the records copied name, in their keys: those of the
    /// files merged before, as `hadd` counts them (`TKey::fPidOffset`).
    pub(super) pid_offset: u16,
    /// Its processes (`TProcessID`s) by number, and those of the file it is
    /// copied into, if what is copied goes among those of other files (see
    /// [`among_others`](Self::among_others)).
    pub(super) processes: Arc<BTreeMap<u16, KeyHeader>>,
    pub(super) there: Option<There>,
}

/// An object read to be copied: what it is, where the places of baskets are
/// in it, of every tree it is or holds, and what its references name.
pub(super) struct Decoded {
    read: Value,
    watched: Vec<Watched>,
    processes: Named,
}

impl Decoded {
    /// Whether the baskets of its trees may name processes, or a part of it
    /// that is not decoded.
    fn may_refer(&self, set: &StreamerSet) -> bool {
        let Value::Object(read) = &self.read else {
            return true;
        };
        self.processes.is_none() || holds_opaque(read) || baskets_may_refer(read, set)
    }
}

/// Puts `bytes` at `at` in `buffer`.
pub(super) fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) -> Result<()> {
    buffer
        .get_mut(at..)
        .and_then(|rest| rest.get_mut(..bytes.len()))
        .map(|spot| spot.copy_from_slice(bytes))
        .ok_or_else(|| Error::malformed("a place past the end of its object"))
}

impl Mover {
    pub(super) fn new(file: &File) -> Result<Self> {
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
            file: file.clone(),
            records: file.records()?,
            moved: HashMap::new(),
            rewritten: HashMap::new(),
            entered: HashSet::new(),
            max_key: 0,
            beside: HashMap::new(),
            pid_offset: 0,
            processes: Arc::default(),
            there: None,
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
                .key(out, dir, key, at, key.cycle)
                .map_err(|e| e.with_context(Context::Key(dir.full_path(&key.name))))?;
            out.list_key(at, moved);
        }
        Ok(())
    }

    /// Copies what a key of `dir` names, and the records it refers to, into
    /// directory `at`, as a cycle of its name.
    pub(super) fn key(
        &mut self,
        out: &mut WritableFile,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
        cycle: i16,
    ) -> Result<KeyHeader> {
        let moved = KeyHeader {
            cycle,
            ..key.clone()
        };
        match key.class_name.as_str() {
            "ROOT::RNTuple" | "ROOT::Experimental::RNTuple" => self.rntuple(out, &moved, at),
            class if self.is_tree(class) => self.tree(out, dir, key, at, cycle),
            _ => self.object(out, &moved, at),
        }
    }

    /// Copies an object that is no tree, under `key`, into directory `at`:
    /// as it is stored, but for one that holds a tree (a list may), whose
    /// baskets are copied before it, and their places rewritten in it, and
    /// for the numbers of the processes its references name.
    fn object(&mut self, out: &mut WritableFile, key: &KeyHeader, at: usize) -> Result<KeyHeader> {
        let mut key = key.clone();
        match self.file.read_object(&key, &key.name) {
            Ok(mut object) if names_a_branch(&object) => {
                let decoded = self.decode(&key, &object, false)?;
                self.keep_references(out, &mut key, &mut object, &decoded)?;
                let Value::Object(read) = decoded.read else {
                    return Err(hidden(&key.class_name));
                };
                in_this_file(&read, &branch_tags(&object, key.key_len))?;
                let compression = self.compression_of(&key, out)?;
                self.move_baskets(out, at, (&key.name, &mut object), decoded.watched)?;
                return out.copy_object(at, &key, &object, compression);
            }
            Ok(mut object) if self.there.is_some() => {
                let named = self.named(&key, &object)?;
                if self.rename_processes(out, &mut key, &mut object, named)? {
                    let compression = self.compression_of(&key, out)?;
                    return out.copy_object(at, &key, &object, compression);
                }
            }
            Ok(_) => {}
            // Damaged: it cannot be read in the copy either, whatever it held.
            Err(e) if self.is_damage(&e, &key)? => {}
            Err(e) => return Err(e),
        }
        let (_, moved) = self.record(out, at, key.seek_key.get(), Some(key.cycle))?;
        moved.ok_or_else(|| Error::malformed("two keys of a directory name the same record"))
    }

    /// Whether `e`, the error of reading the object of `key`, says that it is
    /// damaged: not one of the source, nor one of an object that is larger
    /// than the limit, unless what is stored is not as large as it says.
    fn is_damage(&self, e: &Error, key: &KeyHeader) -> Result<bool> {
        if e.source_failed() {
            return Ok(false);
        }
        Ok(match e.kind() {
            ErrorKind::Malformed
            | ErrorKind::UnexpectedEof
            | ErrorKind::Decompress
            | ErrorKind::UnknownCompression => true,
            ErrorKind::LimitExceeded if key.is_compressed() => {
                let stored = self.file.stored_record(key.seek_key, key.nbytes)?;
                let data = stored.get(usize::from(key.key_len)..).unwrap_or_default();
                compress::unpacked_len(data) != Some(u64::from(key.obj_len))
            }
            _ => false,
        })
    }

    /// Reads `object`, that of `key`; with `only_places`, without the items of
    /// the collections in it.
    fn decode(&self, key: &KeyHeader, object: &[u8], only_places: bool) -> Result<Decoded> {
        let (set, registered) = (self.file.streamer_set()?, self.file.decoders());
        let mut decoder = Decoder::new(&set, streamer::builtin(), self.file.on_mismatch())
            .deep(self.file.deep())
            .decoders(&registered)
            .watching(BASKET_SEEKS)
            .only_places(only_places);
        let mut r = RBuffer::new(object, u32::from(key.key_len));
        let read = decoder.key(&mut r, &key.class_name)?;
        let (watched, processes) = decoder.into_watched();
        Ok(Decoded {
            read,
            watched,
            processes,
        })
    }

    /// Where the references in `object`, that of `key`, name processes, or
    /// `None` if it is not all decoded.
    ///
    /// # Errors
    ///
    /// Those of the source.
    pub(super) fn named(&self, key: &KeyHeader, object: &[u8]) -> Result<Named> {
        match self.decode(key, object, true) {
            Ok(decoded) => Ok(decoded.processes),
            Err(e) if e.source_failed() => Err(e),
            Err(_) => Ok(None),
        }
    }

    /// Makes the references in `object`, that of `key`, `decoded`, a tree or
    /// an object that holds one, name their objects' processes in `out`,
    /// which are written if it has them not. The numbers in the baskets of its
    /// trees stay as they are, as ROOT takes them, whatever a basket's key
    /// adds to them.
    ///
    /// # Errors
    ///
    /// `Unsupported` if its baskets may hold references, and the processes of
    /// the file have other numbers in `out`.
    fn keep_references(
        &mut self,
        out: &mut WritableFile,
        key: &mut KeyHeader,
        object: &mut [u8],
        decoded: &Decoded,
    ) -> Result<()> {
        let Some(there) = &self.there else {
            return Ok(());
        };
        let others = there.has_any();
        if !self.processes.is_empty()
            && decoded.may_refer(&*self.file.streamer_set()?)
            && !self.keep_numbers(out)?
        {
            return Err(Error::unsupported(format!(
                "a {} whose baskets may hold references, of a file whose processes \
                 (`TProcessID`s) have other numbers in the file it is copied into, which has \
                 others: ROOT would find other objects by them. Copy it first, before what \
                 brings those, or into a file of its own",
                key.class_name
            )));
        }
        if let Value::Object(read) = &decoded.read
            && others
        {
            self.refuse_lost(read)?;
        }
        if decoded.processes.is_some() {
            self.rename_processes(out, key, object, decoded.processes.clone())?;
        }
        Ok(())
    }

    /// Checks that the baskets of the trees in `object` hold no `TRef`, or
    /// `TRefArray`, whose process is lost, to go where there are others. ROOT
    /// writes one with each: a file without any has lost it. A collection of
    /// them (31 and 41 are the members of its items), or a pointer to one,
    /// may be empty, and is not refused.
    ///
    /// # Errors
    ///
    /// `Unsupported` if they do.
    pub(super) fn refuse_lost(&mut self, object: &DynObject) -> Result<()> {
        if !self.processes.is_empty() {
            return Ok(());
        }
        let set = self.file.streamer_set()?;
        // The files the baskets of such branches are in: "" is the tree's.
        let mut files = HashSet::new();
        any_in(object, |part| {
            if let Part::Object(o) = part
                && o.class() == "TBranchElement"
                && may_refer(o, &set)
                && matches!(branch_type(o, &set).as_str(), "TRef" | "TRefArray")
                && !matches!(int(o, "fType"), 31 | 41)
            {
                files.insert(text(o, "fFileName"));
            }
            false
        });
        for file in files {
            if file.is_empty() || processes_of(self.beside(file)?.file.root().raw_keys()).is_empty()
            {
                return Err(Error::unsupported(format!(
                    "a {} whose baskets hold references, of a file without the processes \
                     (`TProcessID`s) that they name: they name nothing there, and would name \
                     objects of the others in the new file. Leave the tree in a file of its own",
                    object.class()
                )));
            }
        }
        Ok(())
    }

    /// Whether `class` is `TTree` or derives from it, through any number of
    /// bases, by the descriptions of the file and of ROOT.
    pub(super) fn is_tree(&self, class: &str) -> bool {
        if matches!(class, "TTree" | "TNtuple" | "TNtupleD") {
            return true;
        }
        // Read before anything is copied: an error here was returned then.
        let Ok(set) = self.file.streamer_set() else {
            return false;
        };
        // Each class is looked into once: damaged descriptions may make one
        // a base of itself.
        let mut seen = HashSet::from([class]);
        let mut left = vec![class];
        while let Some(class) = left.pop() {
            let described = set.of_class(class);
            for info in described.chain(streamer::builtin().of_class(class)) {
                for element in info.elements() {
                    if !matches!(element.kind(), streamer::ElementKind::Base { .. }) {
                        continue;
                    }
                    if element.name() == "TTree" {
                        return true;
                    }
                    if seen.insert(element.name()) {
                        left.push(element.name());
                    }
                }
            }
        }
        false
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
        let key = out.copy_record(dir, stored, cycle, self.pid_offset)?;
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

    /// Copies a tree, the key `key` of `dir`, into directory `at` as cycle
    /// `cycle`: its baskets, then its object, with the places of the
    /// baskets rewritten in it. A tree whose branches keep baskets in
    /// another file is written again, with those baskets in this one.
    fn tree(
        &mut self,
        out: &mut WritableFile,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
        cycle: i16,
    ) -> Result<KeyHeader> {
        let mut moved_key = KeyHeader {
            cycle,
            ..key.clone()
        };
        let mut object = self.file.read_object(key, &key.name)?;
        let decoded = self.decode(key, &object, false)?;
        self.keep_references(out, &mut moved_key, &mut object, &decoded)?;
        let Value::Object(mut read) = decoded.read else {
            return Err(hidden(&key.class_name));
        };
        let compression = self.compression_of(key, out)?;
        // A walk of what was read: no limit on threads, as for writes.
        if names_another_file(&mut read, self.file.deep().unlimited())? {
            let (mut tree, pointers) = self.tree_alone(dir, key)?;
            let entries = tree_entries(&tree)?;
            self.tree_baskets(out, at, &mut tree, entries)?;
            self.renumber(out, &mut tree)?;
            let how = (u32::from(key.key_len), Some(&pointers));
            let encoded = out.encode_dyn(at, &key.name, &tree, how)?;
            return out.copy_object(at, &moved_key, &encoded, compression);
        }
        in_this_file(&read, &branch_tags(&object, key.key_len))?;
        self.move_baskets(out, at, (&key.name, &mut object), decoded.watched)?;
        out.copy_object(at, &moved_key, &object, compression)
    }

    /// The tree under `key` of `dir`, read to be written again with its
    /// baskets elsewhere (see [`tree_baskets`](Self::tree_baskets)), and what
    /// its undecoded parts point to.
    ///
    /// # Errors
    ///
    /// `Unsupported` for a tree that holds another, in its user info: it
    /// would be written again as it is read, its baskets left behind.
    pub(super) fn tree_alone(
        &self,
        dir: &Directory,
        key: &KeyHeader,
    ) -> Result<(DynObject, Pointers)> {
        let mut tree = dir.get_dyn_undecoded(&format!("{};{}", key.name, key.cycle))?;
        let mut own = 0;
        each_branch(&mut tree, self.file.deep().unlimited(), &mut |branch| {
            let seeks = ints(branch, BASKET_SEEKS).into_iter();
            own += seeks.filter(|&seek| seek > 0).count();
            Ok(())
        })?;
        let all = match baskets_in(&tree, None) {
            // What a decoder reads may be in what is kept as it is stored.
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                let object = self.file.read_object(key, &key.name)?;
                let tags = branch_tags(&object, key.key_len);
                match self.file.object_at(key, key.name.clone(), true)? {
                    (Value::Object(read), _) => baskets_in(&read, Some(&tags))?,
                    _ => return Err(e),
                }
            }
            all => all?,
        };
        if all.len() > own {
            return Err(Error::unsupported(
                "a tree that holds another tree (in its `fUserInfo`), whose baskets are not \
                 copied when the tree that holds it is written again, to be merged or to have \
                 baskets it keeps in several files in one. Take the other tree out of it with \
                 ROOT",
            ));
        }
        let pointers = if holds_opaque(&tree) {
            let object = self.file.read_object(key, &key.name)?;
            Pointers::of(&tree, &object, key.key_len)
        } else {
            Pointers::default()
        };
        Ok((tree, pointers))
    }

    /// Copies the baskets that `object`, named `name`, lists at `watched`
    /// into directory `at`, and rewrites their places in it.
    fn move_baskets(
        &mut self,
        out: &mut WritableFile,
        at: usize,
        (name, object): (&str, &mut [u8]),
        watched: Vec<Watched>,
    ) -> Result<()> {
        // Every branch's array of basket places, big-endian: 64-bit, or
        // 32-bit in a tree of ROOT 3's layout (Geant4's g4tools writes
        // them).
        let mut places = Vec::new();
        for array in watched {
            let width = match array.scalar {
                Scalar::I64 => 8,
                Scalar::I32 => 4,
                _ => {
                    return Err(Error::unsupported(
                        "a tree whose basket places are neither 32- nor 64-bit",
                    ));
                }
            };
            places.extend((0..array.len).map(|i| (array.at + width * i, width)));
        }
        let seek_at = |object: &[u8], (at, width): (usize, usize)| {
            let bytes = object.get(at..).and_then(|rest| rest.get(..width));
            let seek = match bytes {
                Some(&[a, b, c, d]) => Some(u64::from(u32::from_be_bytes([a, b, c, d]))),
                Some(bytes) => bytes.first_chunk::<8>().map(|b| u64::from_be_bytes(*b)),
                None => None,
            };
            seek.ok_or_else(|| Error::malformed("a basket place past the end of its tree"))
        };
        let mut seeks = Vec::with_capacity(places.len());
        for &place in &places {
            seeks.push(seek_at(object, place)?);
        }
        // Zero is no basket: one still in memory, or not written yet.
        let wanted: Vec<u64> = seeks.iter().copied().filter(|&seek| seek != 0).collect();
        for &seek in &wanted {
            if !self.is_record(seek) {
                return Err(Error::malformed(format!(
                    "a tree with a basket at {seek}, where this file has no record"
                )));
            }
        }
        let moved = self.records(out, at, &wanted)?;
        for (&(place, width), seek) in places.iter().zip(&seeks) {
            let Some(&to) = moved.get(seek) else { continue };
            if width == 4 {
                let to = i32::try_from(to).map_err(|_| past_32_bits(name))?;
                put(object, place, &to.to_be_bytes())?;
            } else {
                put(object, place, &to.to_be_bytes())?;
            }
        }
        Ok(())
    }

    /// How the object of `key` is compressed, to write it again so,
    /// whatever `out`'s own setting is.
    pub(super) fn compression_of(
        &self,
        key: &KeyHeader,
        out: &WritableFile,
    ) -> Result<Compression> {
        if !key.is_compressed() {
            return Ok(Compression::NONE);
        }
        let stored = self.file.stored_record(key.seek_key, key.nbytes)?;
        Ok(stored
            .get(usize::from(key.key_len)..)
            .and_then(compress::setting_of)
            .unwrap_or_else(|| out.compression_setting_value()))
    }

    /// Copies the baskets on disk of `plans` into directory `at`: those of
    /// this file in one sweep, then those of each other file. Returns
    /// where each went, by the file it was in (`None` for this one).
    fn copy_planned(
        &mut self,
        out: &mut WritableFile,
        at: usize,
        plans: &[Plan],
    ) -> Result<Vec<Moved>> {
        let mut here = Vec::new();
        // By the name of the file, with the first branch that names it.
        let mut there: Vec<(&str, &str, Vec<u64>)> = Vec::new();
        for plan in plans {
            match plan {
                Plan::Places(seeks) => here.extend(seeks),
                Plan::Listed {
                    name: branch,
                    file,
                    refs,
                } => {
                    let seeks = refs.iter().filter_map(|r| match r.loc {
                        Loc::Disk { seek, .. } => Some(seek.get()),
                        Loc::Embedded(_) => None,
                    });
                    match file.as_deref() {
                        None => here.extend(seeks),
                        Some(name) => match there.iter_mut().find(|(n, _, _)| *n == name) {
                            Some((_, _, all)) => all.extend(seeks),
                            None => there.push((name, branch, seeks.collect())),
                        },
                    }
                }
            }
        }
        if let Some(seek) = here.iter().find(|&&seek| !self.is_record(seek)) {
            return Err(Error::malformed(format!(
                "a tree with a basket at {seek}, where this file has no record"
            )));
        }
        let mut moved = vec![(None, self.records(out, at, &here)?)];
        for (name, branch, seeks) in there {
            let in_branch = |e: Error| e.with_context(Context::Column(branch.to_owned()));
            let pid_offset = self.pid_offset;
            let other = self.beside(name).map_err(in_branch)?;
            other.pid_offset = pid_offset;
            if let Some(seek) = seeks.iter().find(|&&seek| !other.is_record(seek)) {
                return Err(Error::malformed(format!(
                    "a tree with a basket at {seek} of `{name}`, where that file has no record"
                )));
            }
            let records = other.records(out, at, &seeks);
            let records = records.map_err(|e| e.with_context(Context::File(name.to_owned())))?;
            moved.push((Some(name.to_owned()), records));
        }
        Ok(moved)
    }

    /// Copies the baskets of every branch of `tree`, a tree of `entries`
    /// read whole, into directory `at`, and rewrites the branches to list
    /// them where they went. Baskets of this file, and of the files its
    /// branches name, are copied as they are stored, and those branches
    /// name no other file any more. The baskets the tree's object keeps,
    /// saved before they were written, become baskets of their own,
    /// compressed as the new file is, as ROOT's `hadd` writes them.
    pub(super) fn tree_baskets(
        &mut self,
        out: &mut WritableFile,
        at: usize,
        tree: &mut DynObject,
        entries: i64,
    ) -> Result<()> {
        let all = u64::try_from(entries)
            .map_err(|_| Error::malformed(format!("a tree of {entries} entries")))?;
        let mut plans = Vec::new();
        // A walk of what was read: no limit on threads, as for writes.
        let deep = self.file.deep().unlimited();
        each_branch(tree, deep, &mut |branch| {
            plans.push(Plan::of(branch, entries, all)?);
            Ok(())
        })?;
        // ROOT finds the processes a basket's references name in the file
        // the basket is read from; those of another file are not copied, and
        // are found if the tree's has the same.
        let own = processes_of(self.file.root().raw_keys());
        for (name, file) in referring_elsewhere(tree, &*self.file.streamer_set()?) {
            let in_branch = |e: Error| e.with_context(Context::Column(name.to_owned()));
            let other = self.beside(file).map_err(in_branch)?;
            let there = processes_of(other.file.root().raw_keys());
            let same =
                |(n, key): (&u16, &KeyHeader)| own.get(n).is_some_and(|own| own.title == key.title);
            if !there.iter().all(same) {
                return Err(Error::unsupported(format!(
                    "a tree with references whose branch `{name}` keeps baskets in `{file}`, \
                     which has processes (`TProcessID`s) of its own: ROOT finds those that the \
                     baskets' references name in that file, and they are not copied. Read the \
                     tree with ROOT and write it again in one file"
                )));
            }
        }
        let moved = self.copy_planned(out, at, &plans)?;
        let moved_in = |file: Option<&str>, seek: u64| {
            moved
                .iter()
                .find(|(f, _)| f.as_deref() == file)
                .and_then(|(_, m)| m.get(&seek).copied())
                .ok_or_else(|| Error::malformed("a basket that was not copied"))
        };
        // What each branch lists now, with the bytes of the baskets written.
        let mut lists = Vec::with_capacity(plans.len());
        let mut added = (0_i64, 0_i64);
        for plan in plans {
            let list = match plan {
                Plan::Places(seeks) => {
                    let to: Result<Vec<u64>> = seeks.iter().map(|&s| moved_in(None, s)).collect();
                    Listing::Places(to?)
                }
                Plan::Listed { name, file, refs } => {
                    let mut baskets = Vec::with_capacity(refs.len());
                    let mut bytes = (0_i64, 0_i64);
                    for r in refs {
                        let entry = i64::try_from(r.entries.start)
                            .map_err(|_| Error::malformed("a basket's first entry"))?;
                        baskets.push(match &r.loc {
                            Loc::Disk { seek, bytes } => StoredBasket {
                                nbytes: i32::try_from(*bytes)
                                    .map_err(|_| Error::malformed("a basket's size"))?,
                                entry,
                                seek: i64::try_from(moved_in(file.as_deref(), seek.get())?)
                                    .map_err(|_| Error::limit_exceeded("file too large"))?,
                            },
                            Loc::Embedded(basket) => {
                                let (record, written) = write_kept(out, at, &name, basket)?;
                                bytes.0 = bytes.0.saturating_add(written);
                                bytes.1 = bytes.1.saturating_add(i64::from(record.nbytes));
                                StoredBasket::new(&record, entry)?
                            }
                        });
                    }
                    added.0 = added.0.saturating_add(bytes.0);
                    added.1 = added.1.saturating_add(bytes.1);
                    Listing::Listed(baskets, bytes)
                }
            };
            lists.push(list);
        }
        let mut lists = lists.into_iter();
        each_branch(tree, deep, &mut |branch| {
            let list = lists
                .next()
                .ok_or_else(|| Error::malformed("a branch that was not read"))?;
            list.rewrite(branch)
        })?;
        add_bytes(tree, added);
        Ok(())
    }

    /// The file `name` that a branch keeps its baskets in, opened as this
    /// file's options allow, once.
    fn beside(&mut self, name: &str) -> Result<&mut Mover> {
        if !self.beside.contains_key(name) {
            let file = self.file.beside(name)?;
            let mover =
                Mover::new(&file).map_err(|e| e.with_context(Context::File(name.to_owned())))?;
            self.beside.insert(name.to_owned(), mover);
        }
        self.beside
            .get_mut(name)
            .ok_or_else(|| Error::malformed("a file not opened"))
    }

    /// Whether a record starts at `offset`.
    pub(super) fn is_record(&self, offset: u64) -> bool {
        let at = self
            .records
            .binary_search_by_key(&offset, |&(start, _)| start);
        at.is_ok()
    }

    /// Whether a blob of `nbytes` of the `RNTuple` being copied is copied
    /// as the record it is in: when it is in one key, and fits one of
    /// `out_key` bytes.
    fn is_whole(&self, nbytes: u64, out_key: u64) -> Result<bool> {
        Ok(format::chunks(nbytes, self.max_key)?.is_none()
            && format::chunks(nbytes, out_key)?.is_none())
    }

    /// Copies a blob of `nbytes` at `offset` of the `RNTuple` being copied,
    /// into keys of at most `out_key` bytes: as the record it is in if it
    /// is whole, else read from its keys and written again in as many as it
    /// needs, as ROOT writes it (`ObjLen` `obj_len`). Where its data went.
    fn blob(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        (offset, nbytes, obj_len): (u64, u64, u32),
        out_key: u64,
    ) -> Result<u64> {
        if self.is_whole(nbytes, out_key)? {
            return Ok(self.record(out, dir, offset, None)?.0);
        }
        if let Some(&to) = self.rewritten.get(&offset) {
            return Ok(to);
        }
        let blob = crate::ntuple::read_blob(&self.file, offset, nbytes, self.max_key)?;
        let to = out.append_chunked(dir, &blob, obj_len, out_key)?;
        self.rewritten.insert(offset, to);
        Ok(to)
    }

    /// Reads an envelope of `len` bytes stored as `nbytes` at `offset`.
    pub(super) fn envelope(&self, offset: u64, nbytes: u64, len: u64) -> Result<Vec<u8>> {
        if len > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "RNTuple metadata of {len} bytes"
            )));
        }
        let stored = crate::ntuple::read_blob(&self.file, offset, nbytes, self.max_key)?;
        if nbytes == len {
            Ok(stored)
        } else {
            let len = usize::try_from(len).map_err(|_| Error::malformed("envelope length"))?;
            compress::decompress(&stored, len)
        }
    }

    /// Copies the pages of a page list, but those of column `skip`, into
    /// keys of at most `out_key` bytes, and reads it with their new places.
    pub(super) fn page_list(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        (link, checksum): (format::EnvLink, u64),
        skip: Option<usize>,
        out_key: u64,
    ) -> Result<(Vec<u8>, Vec<format::Cluster>)> {
        let mut list = self.envelope(link.locator.offset, link.locator.nbytes, link.len)?;
        let clusters = format::page_list(&list, checksum)?;
        // A page of no bytes is nowhere. A page's blob holds its checksum
        // after it.
        let pages: Vec<(format::Locator, u64)> = clusters
            .iter()
            .flat_map(|cluster| cluster.columns.iter().enumerate())
            .filter(|&(i, _)| Some(i) != skip)
            .flat_map(|(_, column)| &column.pages)
            .filter(|page| page.locator.nbytes > 0)
            .map(|page| {
                let checksum = if page.checksum { 8 } else { 0 };
                (page.locator, page.locator.nbytes.saturating_add(checksum))
            })
            .collect();
        let (mut whole, mut split) = (Vec::new(), Vec::new());
        for &(locator, nbytes) in &pages {
            if self.is_whole(nbytes, out_key)? {
                whole.push(locator);
            } else {
                split.push((locator, nbytes));
            }
        }
        let offsets: Vec<u64> = whole.iter().map(|locator| locator.offset).collect();
        let moved = self.records(out, dir, &offsets)?;
        for locator in &whole {
            let to = moved
                .get(&locator.offset)
                .ok_or_else(|| Error::malformed("a page that was not copied"))?;
            locator.rewrite(&mut list, *to, locator.nbytes)?;
        }
        for (locator, nbytes) in split {
            let obj_len =
                u32::try_from(nbytes).map_err(|_| Error::limit_exceeded("an RNTuple page"))?;
            let to = self.blob(out, dir, (locator.offset, nbytes, obj_len), out_key)?;
            locator.rewrite(&mut list, to, locator.nbytes)?;
        }
        Ok((list, clusters))
    }

    /// The bytes of a page of `len` bytes unpacked, checked against its
    /// checksum when it has one, and decompressed.
    pub(super) fn page(&self, page: &format::Page, len: u64) -> Result<Vec<u8>> {
        let nbytes = page.locator.nbytes;
        let stored = nbytes.saturating_add(if page.checksum { 8 } else { 0 });
        if len > self.file.max_object_bytes() || stored > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!("a page of {len} bytes")));
        }
        let offset = page.locator.offset;
        let bytes = crate::ntuple::read_blob(&self.file, offset, stored, self.max_key)?;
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
                "the checksum of the page at {offset} does not match"
            )));
        }
        let len = usize::try_from(len).map_err(|_| Error::malformed("a page size"))?;
        if data.len() >= len {
            Ok(data.get(..len).unwrap_or_default().to_vec())
        } else {
            compress::decompress(data, len)
        }
    }

    /// Copies the header of an `RNTuple` into keys of at most `out_key`
    /// bytes; where it went.
    pub(super) fn header(
        &mut self,
        out: &mut WritableFile,
        dir: usize,
        anchor: &format::Anchor,
        out_key: u64,
    ) -> Result<u64> {
        let len = u32::try_from(anchor.len_header)
            .map_err(|_| Error::limit_exceeded("an RNTuple header"))?;
        let blob = (anchor.seek_header, anchor.nbytes_header, len);
        self.blob(out, dir, blob, out_key)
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
        let seek_header = self.header(out, dir, anchor, self.max_key)?;
        for group in &read.groups {
            let link = group.page_list;
            let (mut list, _) = self.page_list(out, dir, (link, checksum), None, self.max_key)?;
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
        rewrite_anchor(object, seek_header, written, self.max_key)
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

/// What a branch's baskets become, read from it before any is copied.
enum Plan {
    /// Baskets of this file alone, the first so many of its table, there:
    /// only where they are changes.
    Places(Vec<u64>),
    /// Baskets listed again: on disk, in this file or in `file`, and kept
    /// in the tree's object.
    Listed {
        name: String,
        file: Option<String>,
        refs: Vec<BasketRef>,
    },
}

impl Plan {
    /// The plan of a branch of a tree of `entries`, `all` as a count.
    fn of(branch: &DynObject, entries: i64, all: u64) -> Result<Self> {
        let name = text(branch, "fName");
        let file = text(branch, "fFileName");
        let kept = items(branch, "fBaskets").iter().any(|b| !b.is_null());
        if file.is_empty() && !kept {
            let baskets = stored_baskets(branch)?;
            check_not_more(branch, !baskets.is_empty(), entries)?;
            let seeks = baskets.iter().map(|b| {
                u64::try_from(b.seek).map_err(|_| {
                    Error::malformed(format!("branch `{name}` has a basket at {}", b.seek))
                })
            });
            return Ok(Self::Places(seeks.collect::<Result<_>>()?));
        }
        let in_branch = |e: Error| e.with_context(Context::Column(name.to_owned()));
        let refs = basket_refs(branch, all).map_err(in_branch)?;
        check_not_more(branch, !refs.is_empty(), entries)?;
        // Of a branch whose entries are not all in baskets, the rest
        // would be lost.
        let own = int(branch, "fEntries");
        if let Some(last) = refs.last()
            && i64::try_from(last.entries.end).ok() != Some(own)
        {
            return Err(Error::unsupported(format!(
                "branch `{name}` has baskets for {} of its {own} entries: the others are in \
                 no basket, and would be lost. Read the tree with ROOT and write it again",
                last.entries.end
            )));
        }
        Ok(Self::Listed {
            name: name.to_owned(),
            file: (!file.is_empty()).then(|| file.to_owned()),
            refs,
        })
    }
}

/// Where the baskets of a file went: `None` for the file compacted or
/// merged, else the name a branch gives the other.
type Moved = (Option<String>, HashMap<u64, u64>);

/// What a branch lists once its baskets are copied.
enum Listing {
    /// Where the first so many of its table went.
    Places(Vec<u64>),
    /// Its baskets, and the bytes of those written: unpacked (key and
    /// object, as ROOT counts `fTotBytes`), and stored.
    Listed(Vec<StoredBasket>, (i64, i64)),
}

impl Listing {
    /// Rewrites the branch to list its baskets so: in this file, none kept
    /// in the tree's object. Where the next basket would start is where its
    /// own entries end, which may be before its tree's.
    fn rewrite(self, branch: &mut DynObject) -> Result<()> {
        match self {
            Self::Places(to) => {
                let mut table = ints(branch, BASKET_SEEKS);
                for (place, to) in table.iter_mut().zip(to) {
                    *place =
                        i64::try_from(to).map_err(|_| Error::limit_exceeded("file too large"))?;
                }
                let table = like(branch, BASKET_SEEKS, table)?;
                branch.set(BASKET_SEEKS, table);
            }
            Self::Listed(baskets, added) => {
                let n = baskets.len();
                let end = int(branch, "fEntries");
                let (bytes, starts, seeks) = basket_tables(&baskets, (n > 0).then_some(end));
                let number = |n: usize| {
                    i32::try_from(n).map_err(|_| Error::limit_exceeded("too many baskets"))
                };
                let (max, written) = (number(bytes.len())?, number(n)?);
                let starts = like(branch, "fBasketEntry", starts)?;
                let seeks = like(branch, BASKET_SEEKS, seeks)?;
                branch
                    .set("fMaxBaskets", max)
                    .set("fBasketBytes", Scalars::I32(bytes))
                    .set("fBasketEntry", starts)
                    .set(BASKET_SEEKS, seeks)
                    .set("fWriteBasket", written);
                if has(branch, "fFileName") {
                    branch.set("fFileName", "");
                }
                // A slot for each basket, and one more, none of them in
                // memory.
                if let Some(Value::Object(list)) = branch.get("fBaskets").cloned() {
                    let mut list = *list;
                    let slots = if n > 0 { n + 1 } else { 0 };
                    list.set("fObjects", Value::List(vec![Value::Null; slots]));
                    branch.set("fBaskets", Value::Object(Box::new(list)));
                }
                add_bytes(branch, added);
            }
        }
        Ok(())
    }
}

/// An array for a branch's table `member`, of the integers it has: of 32
/// bits in a tree of ROOT 3's layout, which `values` must fit.
pub(super) fn like(branch: &DynObject, member: &str, values: Vec<i64>) -> Result<Scalars> {
    if !matches!(branch.get(member), Some(Value::Array(Scalars::I32(_)))) {
        return Ok(Scalars::I64(values));
    }
    let narrow = values.into_iter().map(|v| {
        i32::try_from(v).map_err(|_| {
            Error::limit_exceeded(format!(
                "branch `{}` keeps {member} in 32 bits, as trees of ROOT 3's layout do, \
                 and {v} does not fit",
                text(branch, "fName")
            ))
        })
    });
    Ok(Scalars::I32(narrow.collect::<Result<_>>()?))
}

/// Adds the bytes of baskets written, unpacked and stored, to what a tree
/// or a branch counts of them.
fn add_bytes(o: &mut DynObject, (unpacked, stored): (i64, i64)) {
    for (member, more) in [("fTotBytes", unpacked), ("fZipBytes", stored)] {
        if more != 0 && has(o, member) {
            let sum = int(o, member).saturating_add(more);
            o.set(member, sum);
        }
    }
}

/// Writes a basket that a tree's object keeps, of branch `branch`, as a
/// basket of its own in directory `at`, as ROOT does: under the key it was
/// kept with, its name, title and length, which what entries refer to
/// counts from. Returns it, and its bytes unpacked.
fn write_kept(
    out: &mut WritableFile,
    at: usize,
    branch: &str,
    basket: &Basket,
) -> Result<(BasketRecord, i64)> {
    let refused = |why: &str| {
        Error::unsupported(format!(
            "branch `{branch}` keeps a basket in the tree's object {why}, which is not \
             written again"
        ))
    };
    if basket.displacements.is_some() {
        return Err(refused("whose entries were moved in it (`fDisplacement`)"));
    }
    let key = basket
        .key
        .as_deref()
        .ok_or_else(|| Error::malformed("a basket kept in a tree's object without its key"))?;
    let starts = match &basket.offsets {
        Some(offsets) => {
            let starts = offsets.get(..basket.entries);
            Some((starts.ok_or_else(|| Error::malformed("entry offsets"))?, 0))
        }
        None => None,
    };
    let compression = out.compression_setting_value();
    let prepare = |io_bits: Option<u8>| {
        let names = (
            key.name.as_str(),
            key.title.as_str(),
            key.is_large(),
            io_bits,
        );
        PreparedBasket::new(names, &basket.data, starts, compression)
    };
    let mut prepared = prepare(None)?;
    // ROOT's key ends with the byte of `fIOBits` (`TIOFeatures`), or one
    // of padding: it is kept, and the key as long.
    if basket.io_bits == Some(0) {
        return Err(refused(
            "whose entry offsets are made from counts, but whose `fIOBits` do not say how",
        ));
    }
    let io_bits = (usize::from(prepared.key_len()) + 1 == basket.key_len)
        .then_some(basket.io_bits.unwrap_or(0));
    if io_bits.is_some() {
        prepared = prepare(io_bits)?;
    } else if basket.io_bits.is_some() {
        return Err(refused(
            "whose entry offsets are made from counts, under an odd key",
        ));
    }
    if starts.is_some() && usize::from(prepared.key_len()) != basket.key_len {
        return Err(refused("with more in its key than rhizoid writes there"));
    }
    let count = |n: usize| i32::try_from(n).map_err(|_| Error::malformed("a basket's entries"));
    let shape = (count(basket.entries)?, count(basket.entry_size)?);
    let record = out.place_basket((at, &key.name, &key.title), &prepared, shape)?;
    let unpacked = i64::from(record.key_len) + i64::from(record.obj_len);
    Ok((record, unpacked))
}

/// Checks that no branch in `object`, at any depth, keeps its baskets in
/// another file (`tags` as in [`branches_in`]): those of a tree in a list, or in another tree, are not
/// brought into one.
fn in_this_file(object: &DynObject, tags: &HashSet<[u8; 4]>) -> Result<()> {
    for branch in branches_in(object, Some(tags))? {
        let file = text(branch, "fFileName");
        if !file.is_empty() {
            return Err(Error::unsupported(format!(
                "a {} that holds a tree whose branch `{}` keeps its baskets in `{file}`: only a \
                 tree under a key of its own is copied with baskets of another file",
                object.class(),
                text(branch, "fName")
            )));
        }
    }
    Ok(())
}

/// Whether a branch of a tree, read whole, keeps its baskets in another
/// file.
fn names_another_file(tree: &mut DynObject, deep: Deep) -> Result<bool> {
    let mut found = false;
    each_branch(tree, deep, &mut |branch| {
        found |= !text(branch, "fFileName").is_empty();
        Ok(())
    })?;
    Ok(found)
}

/// Whether `object`, or one of the objects in it, at any depth, is as `f`
/// says, or what is not decoded, of a class.
pub(super) fn any_in<'o>(object: &'o DynObject, mut f: impl FnMut(Part<'o>) -> bool) -> bool {
    let mut left: Vec<&Value> = Vec::new();
    let mut objects = vec![object];
    while let Some(o) = objects.pop() {
        if f(Part::Object(o)) {
            return true;
        }
        objects.extend(o.bases());
        left.extend(o.members().map(|(_, value)| value));
        while let Some(value) = left.pop() {
            match value {
                Value::Opaque { class, bytes } if f(Part::Opaque(class, bytes)) => return true,
                Value::Object(o) => objects.push(o),
                Value::List(items) => left.extend(items),
                _ => {}
            }
        }
    }
    false
}

/// A part of a value: see [`any_in`].
pub(super) enum Part<'a> {
    Object(&'a DynObject),
    /// The class of what is not decoded, and its bytes.
    Opaque(&'a str, &'a [u8]),
}

/// Whether what is not decoded, of `class`, may point to other objects: not a
/// tree's baskets and its index. These hold no reference (`TRef`) either that
/// is not looked for elsewhere.
pub(super) fn holds_pointers(class: &str) -> bool {
    !matches!(class, "TTreeIndex" | "TBasket")
}

/// Whether a part of `object` is not decoded, but for a tree's baskets and
/// its index.
pub(super) fn holds_opaque(object: &DynObject) -> bool {
    any_in(
        object,
        |part| matches!(part, Part::Opaque(class, _) if holds_pointers(class)),
    )
}

/// Whether the baskets of a branch in `object` may hold references.
fn baskets_may_refer(object: &DynObject, set: &StreamerSet) -> bool {
    any_in(
        object,
        |part| matches!(part, Part::Object(o) if may_refer(o, set)),
    )
}

/// The name of each branch of `tree` that keeps baskets in another file, and
/// that file's, if the baskets may hold references: all of them, in a tree
/// with a table of references (`TBranchRef`).
fn referring_elsewhere<'t>(tree: &'t DynObject, set: &StreamerSet) -> Vec<(&'t str, &'t str)> {
    let table = tree.get("fBranchRef").is_some_and(|v| !v.is_null());
    let mut found = Vec::new();
    any_in(tree, |part| {
        if let Part::Object(o) = part
            && let file = text(o, "fFileName")
            && !file.is_empty()
            && (table || may_refer(o, set))
        {
            found.push((text(o, "fName"), file));
        }
        false
    });
    found
}

/// Whether `o` is a branch whose own baskets may hold references: those of a
/// table of references, and of objects. Numbers, strings and collections of
/// them have none.
fn may_refer(o: &DynObject, set: &StreamerSet) -> bool {
    if o.class() != "TBranchElement" {
        return o.class().starts_with("TBranch") && o.class() != "TBranch";
    }
    // Only what has baskets has data: a split object's branch has none, and
    // its members' have.
    let empty = ints(o, "fBasketSeek").iter().all(|&seek| seek == 0)
        && items(o, "fBaskets").iter().all(Value::is_null);
    // A collection's own branch (3, 4) holds how many items it has.
    let counts = matches!(int(o, "fType"), 3 | 4);
    // Of the types, the basic ones are up to 60: 20 numbers, those in arrays
    // (`kOffsetL`) and behind pointers (`kOffsetP`). After the bits of an
    // object referred to (`kBits`, 15) is the number of its process. A
    // `TString` is 65.
    let kind = int(o, "fStreamerType");
    let basic = (1..61).contains(&kind);
    let bits = basic && kind % 20 == 15;
    let values = basic || kind == 65 || of_values(&branch_type(o, set));
    !(empty || counts) && (bits || !values)
}

/// The type of what `branch`, a `TBranchElement`, holds: its class, or, of a
/// member of a class, that member's type, empty if it is not described.
fn branch_type(branch: &DynObject, set: &StreamerSet) -> String {
    let class = text(branch, "fClassName");
    let (Ok(id @ 0..), Ok(version)) = (
        i32::try_from(int(branch, "fID")),
        i32::try_from(int(branch, "fClassVersion").abs()),
    ) else {
        return class.to_owned();
    };
    let sum = u32::try_from(int(branch, "fCheckSum")).unwrap_or(0);
    set.with_checksum(class, sum)
        .or_else(|| set.get(class, version))
        .and_then(|info| member_named(text(branch, "fName"), id, info))
        .map(|member| member.type_name().to_owned())
        .unwrap_or_default()
}

/// Whether the C++ type `class` is a collection of numbers or strings. The
/// length of an array or a bitset is a word of digits.
fn of_values(class: &str) -> bool {
    let words = class.split(|c: char| "<>, *".contains(c));
    let mut words = words.filter(|w| !w.is_empty()).peekable();
    words.peek().is_some()
        && words.all(|word| {
            matches!(
                word.strip_prefix("std::").unwrap_or(word),
                "vector"
                    | "list"
                    | "deque"
                    | "forward_list"
                    | "set"
                    | "multiset"
                    | "unordered_set"
                    | "unordered_multiset"
                    | "map"
                    | "multimap"
                    | "unordered_map"
                    | "unordered_multimap"
                    | "pair"
                    | "array"
                    | "bitset"
                    | "string"
                    | "bool"
                    | "char"
                    | "short"
                    | "int"
                    | "long"
                    | "signed"
                    | "unsigned"
                    | "float"
                    | "double"
                    | "Float16_t"
                    | "Double32_t"
                    | "Long64_t"
                    | "ULong64_t"
                    | "TString"
            ) || word.bytes().all(|b| b.is_ascii_digit())
        })
}

/// How many entries a tree has: an integer, or a whole double in trees of
/// ROOT 3's layout.
pub(super) fn tree_entries(tree: &DynObject) -> Result<i64> {
    let entries = tree.get("fEntries").and_then(whole);
    entries.ok_or_else(|| Error::unsupported("a tree that does not say how many entries it has"))
}

/// The error of a tree whose basket places are 32-bit, and whose baskets
/// would move past 2 GiB.
fn past_32_bits(tree: &str) -> Error {
    Error::limit_exceeded(format!(
        "tree `{tree}` keeps its basket places in 32 bits, as trees of ROOT 3's layout do, \
         and a basket would move past 2 GiB"
    ))
}

/// Rewrites an anchor to name where its header and footer are now, and
/// the most bytes its keys hold.
pub(super) fn rewrite_anchor(
    object: &mut [u8],
    seek_header: u64,
    footer: super::EnvelopeRecord,
    max_key: u64,
) -> Result<()> {
    // Seven big-endian numbers after its versions, then the checksum of
    // everything after the byte count and class version.
    let field = |i: usize| 14 + 8 * i;
    put(object, field(0), &seek_header.to_be_bytes())?;
    put(object, field(6), &max_key.to_be_bytes())?;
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

    /// A file to write to, in memory.
    fn in_memory() -> WritableFile {
        WritableFile::to_sink(
            Box::new(crate::io::MemorySink::new()),
            "out.root",
            WriteOptions::default(),
        )
        .expect("out")
    }

    /// An envelope as large as the limits allow is read, and one byte more
    /// is refused before anything is.
    #[test]
    fn envelopes_are_read_up_to_the_limit() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let most = 1 << 20;
        let limits = crate::ReadLimits::new().max_object_bytes(most);
        let file = ReadOptions::default()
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

    /// A tree's first branch that keeps a basket in its object, and that
    /// basket, of `root_in_memory.root`.
    fn kept_basket() -> Option<(String, Basket)> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_in_memory.root"
        );
        let file = File::open(path).expect("open");
        for key in file.keys() {
            let Ok(mut tree) = file.get_dyn(key.name()) else {
                continue;
            };
            let mut found = None;
            each_branch(&mut tree, Deep::read(true), &mut |branch| {
                for item in items(branch, "fBaskets") {
                    if let (None, Value::Opaque { bytes, .. }) = (&found, item) {
                        let basket = crate::tree::basket::decode_embedded(bytes)?;
                        found = Some((text(branch, "fName").to_owned(), basket));
                    }
                }
                Ok(())
            })
            .expect("branches");
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Baskets of numbers, of strings and of collections of them hold no
    /// references; those of objects and of a table of references may.
    #[test]
    fn baskets_of_objects_may_hold_references() {
        use crate::streamer::{StreamerElement, StreamerInfo};
        let set = StreamerSet::default();
        let may = |class: &str, (kind, streamer, of): (i32, i32, &str), seek: i64| {
            let table = DynObject::new("TBranch").with("fBasketSeek", Scalars::I64(vec![0, seek]));
            let branch = DynObject::new(class)
                .with_base(table)
                .with("fType", kind)
                .with("fID", -1)
                .with("fStreamerType", streamer)
                .with("fClassName", of);
            let list = Value::List(vec![Value::Null, Value::Object(Box::new(branch))]);
            let tree = DynObject::new("TTree").with("fBranches", list);
            baskets_may_refer(&tree, &set)
        };
        let element = "TBranchElement";
        assert!(may(element, (0, 61, "Event"), 100));
        assert!(!may(element, (0, 61, "Event"), 0), "no baskets");
        assert!(!may(element, (3, 61, "Event"), 100), "counts");
        assert!(!may(element, (4, 61, "Event"), 100), "counts");
        for (streamer, refers) in [
            (0, true),
            (1, false),
            (14, false),
            // After the bits of an object, the number of its process.
            (15, true),
            (16, false),
            (35, true),
            (55, true),
            (60, false),
            (61, true),
            (65, false),
            (66, true),
        ] {
            assert_eq!(may(element, (0, streamer, "Event"), 100), refers);
        }
        for (class, refers) in [
            ("vector<float>", false),
            ("std::map<std::string, vector<unsigned int> >", false),
            ("vector<Double32_t>", false),
            ("unordered_multimap<signed char,Float16_t>", false),
            ("array<bitset<8>,3>", false),
            ("vector<TRef>", true),
            ("array<TRef,3>", true),
            ("", true),
        ] {
            assert_eq!(may(element, (0, 300, class), 100), refers, "{class}");
        }
        // Of a member, the class is the one it is in.
        let elements = vec![
            StreamerElement::new_stl("fV", "vector<float>", 24, (1, 5)),
            StreamerElement::new_stl("fR", "vector<TRef>", 24, (1, 61)),
        ];
        let info = StreamerInfo::new_class(9, "Event", 2, elements, |_, _| None);
        let set = StreamerSet::new(vec![info]);
        let member = |name: &str, id: i32, version: i32| {
            let branch = DynObject::new("TBranchElement")
                .with_base(DynObject::new("TBranch").with("fBasketSeek", Scalars::I64(vec![9])))
                .with("fName", name)
                .with("fStreamerType", 300)
                .with("fClassName", "Event")
                .with("fClassVersion", version)
                .with("fID", id);
            baskets_may_refer(&branch, &set)
        };
        assert!(!member("e.fV", 0, 2));
        assert!(member("e.fR", 1, 2));
        assert!(member("e.fV", 0, 3), "not described");
        assert!(member("fV", -1, 2), "the object, whole");
        assert!(!may("TBranch", (0, 0, ""), 100));
        assert!(may("TBranchRef", (0, 0, ""), 0));
        assert!(may("TBranchObject", (0, 0, ""), 100));
    }

    /// What is not decoded may refer to a process, but for what is known to
    /// hold numbers.
    #[test]
    fn what_is_not_decoded_may_refer_to_others() {
        let decoded = |class: &str| Decoded {
            read: Value::Object(Box::new(DynObject::new("TList").with(
                "fObjects",
                Value::List(vec![Value::Opaque {
                    class: class.to_owned(),
                    bytes: Vec::new(),
                }]),
            ))),
            watched: Vec::new(),
            processes: Some(Vec::new()),
        };
        // A tree's basket is one of a branch, whose class says what is in it.
        let set = StreamerSet::default();
        for (class, refers) in [("Mine", true), ("TBasket", false), ("TTreeIndex", false)] {
            assert_eq!(decoded(class).may_refer(&set), refers, "{class}");
        }
        let mut one = decoded("TTreeIndex");
        one.processes = None;
        assert!(one.may_refer(&set));
    }

    /// A tree in a list that keeps baskets in another file is refused: only
    /// a tree under a key of its own has them brought into its file.
    #[test]
    fn trees_in_a_list_with_baskets_elsewhere_are_refused() {
        let list = |file: &str| {
            let branch = DynObject::new("TBranch")
                .with("fName", "x")
                .with("fFileName", file);
            let object = |o: DynObject| Value::Object(Box::new(o));
            let tree = DynObject::new("TTree").with("fBranches", Value::List(vec![object(branch)]));
            DynObject::new("TList").with("fObjects", Value::List(vec![object(tree)]))
        };
        in_this_file(&list(""), &HashSet::new()).expect("in this file");
        let e = in_this_file(&list("other.root"), &HashSet::new()).expect_err("elsewhere");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "a TList that holds a tree whose branch `x` keeps its baskets in `other.root`: only \
             a tree under a key of its own is copied with baskets of another file"
        );
    }

    /// What a basket kept in a tree's object cannot be written as is
    /// refused, with why.
    #[test]
    fn kept_baskets_rhizoid_cannot_write_are_refused() {
        let (branch, basket) = kept_basket().expect("a basket kept in a tree's object");
        let mut out = in_memory();
        let mut message = |basket: &Basket| {
            write_kept(&mut out, 0, &branch, basket)
                .map(drop)
                .expect_err("refused")
                .to_string()
        };
        let why = |why: &str| {
            format!(
                "branch `{branch}` keeps a basket in the tree's object {why}, which is not \
                 written again"
            )
        };
        let moved = Basket {
            displacements: Some(vec![0]),
            ..basket.clone()
        };
        assert_eq!(
            message(&moved),
            why("whose entries were moved in it (`fDisplacement`)")
        );
        let unsaid = Basket {
            io_bits: Some(0),
            ..basket.clone()
        };
        assert_eq!(
            message(&unsaid),
            why("whose entry offsets are made from counts, but whose `fIOBits` do not say how")
        );
        let odd = Basket {
            io_bits: Some(1),
            key_len: basket.key_len + 2,
            ..basket.clone()
        };
        assert_eq!(
            message(&odd),
            why("whose entry offsets are made from counts, under an odd key")
        );
        let keyless = Basket {
            key: None,
            ..basket.clone()
        };
        assert_eq!(
            message(&keyless),
            "a basket kept in a tree's object without its key"
        );
    }

    /// A branch of a tree of ROOT 3's layout keeps its tables in 32 bits:
    /// what does not fit is refused, with where.
    #[test]
    fn tables_of_32_bits_take_what_fits() {
        let mut branch = DynObject::new("TBranch");
        branch
            .set("fName", "x")
            .set("fBasketSeek", Value::Array(Scalars::I32(vec![100])));
        assert_eq!(
            like(&branch, "fBasketSeek", vec![1 << 20]).expect("fits"),
            Scalars::I32(vec![1 << 20])
        );
        let e = like(&branch, "fBasketSeek", vec![1 << 31]).expect_err("past 32 bits");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert_eq!(
            e.to_string(),
            "branch `x` keeps fBasketSeek in 32 bits, as trees of ROOT 3's layout do, \
             and 2147483648 does not fit"
        );
        let mut wide = DynObject::new("TBranch");
        wide.set("fBasketSeek", Value::Array(Scalars::I64(vec![100])));
        assert_eq!(
            like(&wide, "fBasketSeek", vec![1 << 31]).expect("wide"),
            Scalars::I64(vec![1 << 31])
        );
    }

    /// A branch in another file whose baskets hold fewer entries than it
    /// has is refused: the rest would be lost. One with fewer entries than
    /// its tree is copied; one with more is refused.
    #[test]
    fn branches_of_entries_in_no_basket_are_refused() {
        let elsewhere = |entries: i64| {
            let mut branch = DynObject::new("TBranch");
            branch
                .set("fName", "x")
                .set("fFileName", "other.root")
                .set("fEntries", entries)
                .set("fWriteBasket", 1_i32)
                .set("fBasketBytes", Value::Array(Scalars::I32(vec![10, 0])))
                .set("fBasketEntry", Value::Array(Scalars::I64(vec![0, 3])))
                .set("fBasketSeek", Value::Array(Scalars::I64(vec![100, 0])));
            branch
        };
        Plan::of(&elsewhere(3), 5, 5).expect("short");
        let e = Plan::of(&elsewhere(7), 5, 5).map(drop).expect_err("more");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(e.to_string(), "branch `x` has 7 entries of the tree's 5");
        let e = Plan::of(&elsewhere(5), 5, 5).map(drop).expect_err("fewer");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "branch `x` has baskets for 3 of its 5 entries: the others are in no basket, \
             and would be lost. Read the tree with ROOT and write it again"
        );
    }

    /// A class that derives from `TTree` is a tree, however many bases are
    /// between them and whichever of its bases it is. One of other bases is
    /// not, nor one that a damaged file makes a base of itself.
    #[test]
    fn classes_derived_from_trees_are_trees() {
        use crate::streamer::{StreamerElement, StreamerInfo};
        let dir = std::env::temp_dir().join(format!("rhizoid-is-tree-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("derived.root");
        let of = |name: &str, bases: &[&str]| {
            let base = |b: &&str| StreamerElement::new_base(b, 1, "");
            let elements = bases.iter().map(base).collect();
            Arc::new(StreamerInfo::new_class(9, name, 1, elements, |_, _| None))
        };
        let class = |name: &str, base: &str| of(name, &[base]);
        // `C0` derives from `TTree`, `C1` from `C0`, and so on.
        let mut infos = vec![class("C0", "TTree"), class("Named", "TNamed")];
        infos.push(of("Second", &["TNamed", "C1"]));
        infos.extend([class("Round", "Trip"), class("Trip", "Round")]);
        infos.extend((1..40).map(|i| class(&format!("C{i}"), &format!("C{}", i - 1))));
        let mut out = WritableFile::create(&path, WriteOptions::default()).expect("create");
        out.register_infos(&infos);
        out.close().expect("close");
        let file = File::open(&path).expect("open");
        let mover = Mover::new(&file).expect("mover");
        for tree in ["TTree", "TNtuple", "C0", "C1", "C8", "C39", "Second"] {
            assert!(mover.is_tree(tree), "{tree}");
        }
        for other in ["Named", "TNamed", "Unknown", "Round"] {
            assert!(!mover.is_tree(other), "{other}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An offset is in the record that starts at or before it if it is
    /// before that record's end: one past the last record is in none.
    #[test]
    fn offsets_past_a_record_are_in_none() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let file = File::open(path).expect("open");
        let mut mover = Mover::new(&file).expect("mover");
        let (start, nbytes) = *mover.records.last().expect("a record");
        let end = start + u64::from(nbytes);
        let mut out = in_memory();
        let e = mover.record(&mut out, 0, end, None).expect_err("past it");
        assert_eq!(e.to_string(), format!("offset {end} is in no record"));
        let (to, key) = mover
            .record(&mut out, 0, end - 1, None)
            .expect("its last byte");
        let key = key.expect("copied");
        assert_eq!(to, key.seek_key.get() + u64::from(nbytes) - 1);
    }

    /// A page as large as the limits allow, unpacked and stored, is read;
    /// one byte more of either is refused before anything is.
    #[test]
    fn pages_are_read_up_to_the_limit() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let most = 4096;
        let limits = crate::ReadLimits::new().max_object_bytes(most);
        let file = ReadOptions::default()
            .limits(limits)
            .open(path)
            .expect("open");
        let mover = Mover::new(&file).expect("mover");
        let page = |nbytes, len| {
            let page = format::Page {
                elements: 1,
                checksum: false,
                locator: format::Locator::new(100, nbytes),
            };
            mover.page(&page, len)
        };
        assert_eq!(page(most, most).expect("the limit").len(), 4096);
        for (nbytes, len) in [(10, most + 1), (most + 1, 10)] {
            let e = page(nbytes, len).expect_err("past the limit");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        }
    }

    /// An attribute set's anchor as large as the limits allow is tried, and
    /// one byte more is refused.
    #[test]
    fn attribute_anchors_are_read_up_to_the_limit() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_attributes.root"
        );
        let most = 1 << 20;
        let limits = crate::ReadLimits::new().max_object_bytes(most);
        let file = ReadOptions::default()
            .limits(limits)
            .open(path)
            .expect("open");
        let mut mover = Mover::new(&file).expect("mover");
        let mut out = in_memory();
        // `nt`'s own anchor, which is the object of a key, and is not
        // compressed: of another length, it cannot be decompressed.
        let root = file.root();
        let key = root.raw_keys().iter().find(|k| k.name == "nt").expect("nt");
        let mut message = |len: u64| {
            let set = format::AttributeSet {
                version: (1, 0),
                anchor_len: u32::try_from(len).expect("small"),
                locator: format::Locator::new(
                    key.seek_key.get() + u64::from(key.key_len),
                    u64::from(key.nbytes - u32::from(key.key_len)),
                ),
                name: "runs".to_owned(),
            };
            let e = mover.attribute_set(&mut out, 0, &set).expect_err("refused");
            (e.kind() == ErrorKind::LimitExceeded, e.to_string())
        };
        assert!(!message(most).0);
        assert_eq!(
            message(most + 1),
            (true, format!("an attribute anchor of {} bytes", most + 1))
        );
    }

    /// A page of no bytes is nowhere: a list that has one is copied, and
    /// says so still.
    #[test]
    fn pages_of_no_bytes_are_nowhere() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_attributes.root"
        );
        let dir = std::env::temp_dir().join(format!("rhizoid-no-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let to = dir.join("empty_page.root");
        let file = File::open(path).expect("open");
        let root = file.root();
        let key = root.raw_keys().iter().find(|k| k.name == "nt").expect("nt");
        let object = file.read_object(key, "nt").expect("anchor");
        let anchor = format::Anchor::decode(&object).expect("anchor");
        let mut mover = Mover::new(&file).expect("mover");
        mover.max_key = anchor.max_key_size;
        let header = mover
            .envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)
            .expect("header");
        let (_, checksum) = format::envelope(&header, format::HEADER).expect("header");
        let footer = mover
            .envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)
            .expect("footer");
        let footer = format::Footer::decode(&footer, checksum).expect("footer");
        let link = footer.groups.first().expect("a group").page_list;
        let mut list = mover
            .envelope(link.locator.offset, link.locator.nbytes, link.len)
            .expect("list");
        let clusters = format::page_list(&list, checksum).expect("list");
        let page = &clusters[0].columns[0].pages[0];
        page.locator.rewrite(&mut list, 0, 0).expect("rewrite");
        format::reseal(&mut list).expect("reseal");
        let mut bytes = std::fs::read(path).expect("read");
        let (at, len) = (bytes.len() as u64, list.len() as u64);
        bytes.extend_from_slice(&list);
        std::fs::write(&to, bytes).expect("write");

        let file = File::open(&to).expect("open");
        let mut mover = Mover::new(&file).expect("mover");
        mover.max_key = anchor.max_key_size;
        let link = format::EnvLink {
            len,
            locator: format::Locator::new(at, len),
        };
        let (mut copied, _) = mover
            .page_list(&mut in_memory(), 0, (link, checksum), None, u64::MAX)
            .expect("copied");
        format::reseal(&mut copied).expect("reseal");
        let clusters = format::page_list(&copied, checksum).expect("the copy");
        let locator = clusters[0].columns[0].pages[0].locator;
        assert_eq!((locator.offset, locator.nbytes), (0, 0));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A branch of `entries`, with one basket on disk of three.
    fn one_basket(entries: i64) -> DynObject {
        DynObject::new("TBranch")
            .with("fName", "x")
            .with("fFileName", "")
            .with("fEntries", entries)
            .with("fWriteBasket", 1_i32)
            .with("fBasketBytes", Scalars::I32(vec![10, 0]))
            .with("fBasketEntry", Scalars::I64(vec![0, 3]))
            .with("fBasketSeek", Scalars::I64(vec![100, 0]))
    }

    /// Only where its baskets are changes in a branch whose baskets are all
    /// on disk, in this file: empty slots of its list are no baskets kept.
    /// A branch that holds others is refused too if its own baskets are of
    /// more entries than the tree has.
    #[test]
    fn branches_list_their_baskets_again_only_if_they_must() {
        use crate::tree::stored::obj_array;
        let slots = obj_array(0, vec![Value::Null, Value::Null]);
        let branch = one_basket(3).with("fBaskets", slots);
        assert!(matches!(
            Plan::of(&branch, 3, 3).expect("plan"),
            Plan::Places(seeks) if seeks == [100]
        ));
        let held = obj_array(0, vec![DynObject::new("TBranch").into()]);
        for file in ["", "other.root"] {
            let branch = one_basket(7)
                .with("fFileName", file)
                .with("fBranches", held.clone());
            let e = Plan::of(&branch, 5, 5).map(drop).expect_err("more");
            assert_eq!(e.to_string(), "branch `x` has 7 entries of the tree's 5");
        }
    }

    /// A branch listed again has a slot for each basket and one more, and
    /// its table ends at its entries; one of no baskets has none, and no
    /// end, whatever entries it says it has.
    #[test]
    fn branches_listed_again_have_a_slot_more_than_baskets() {
        use crate::tree::stored::obj_array;
        let rewritten = |baskets: Vec<StoredBasket>| {
            let mut branch = one_basket(6).with("fBaskets", obj_array(0, vec![Value::Null; 7]));
            Listing::Listed(baskets, (0, 0))
                .rewrite(&mut branch)
                .expect("rewritten");
            let starts = ints(&branch, "fBasketEntry").into_iter().take(3);
            (
                int(&branch, "fWriteBasket"),
                starts.collect::<Vec<_>>(),
                items(&branch, "fBaskets").len(),
            )
        };
        let basket = |entry| StoredBasket {
            nbytes: 10,
            entry,
            seek: 200,
        };
        assert_eq!(rewritten(Vec::new()), (0, vec![0, 0, 0], 0));
        assert_eq!(rewritten(vec![basket(0)]), (1, vec![0, 6, 0], 2));
        assert_eq!(rewritten(vec![basket(0), basket(3)]), (2, vec![0, 3, 6], 3));
    }

    /// The bytes of baskets written are added to what an object counts of
    /// them, which it may not.
    #[test]
    fn bytes_written_are_added_where_they_are_counted() {
        let mut branch = DynObject::new("TBranch").with("fTotBytes", 100_i64);
        add_bytes(&mut branch, (20, 10));
        assert_eq!(branch.get("fTotBytes"), Some(&Value::I64(120)));
        assert_eq!(branch.get("fZipBytes"), None);
    }

    /// A basket kept in a tree's object counts, once written, for its key
    /// and its data unpacked.
    #[test]
    fn kept_baskets_count_their_keys() {
        let (branch, basket) = kept_basket().expect("a basket kept in a tree's object");
        let (record, unpacked) =
            write_kept(&mut in_memory(), 0, &branch, &basket).expect("written");
        assert!(record.obj_len > 1 && basket.key_len > 2);
        assert_eq!(
            unpacked,
            i64::try_from(basket.key_len).expect("small") + i64::from(record.obj_len)
        );
    }
}
