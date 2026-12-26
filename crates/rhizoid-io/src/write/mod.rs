//! Writing files: [`FileWriter`].
//!
//! Objects are written with [`put`](FileWriter::put), trees with
//! [`tree`](FileWriter::tree), `RNTuple`s with [`rntuple`](FileWriter::rntuple),
//! into the root directory or a subdirectory ([`mkdir`](FileWriter::mkdir)).
//! [`FileWriter::update`] adds to an existing file with one commit point:
//! the file reads as before until the update is complete.

mod columns;
mod compact;
mod merge;
mod replace;
mod scope;
mod update;
mod used;

use core::fmt;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use rhizoid_source::{FileOffset, WriteAt};

pub use columns::ColumnWriter;
#[cfg(feature = "_fuzz")]
pub(crate) use compact::copy;
pub use compact::{CompactOptions, compact};
#[cfg(feature = "_fuzz")]
pub(crate) use merge::twice;
pub use merge::{MergeOptions, Repeated, merge};
use replace::{Replacement, replace};
pub use scope::{DirWriter, FileWriter};
pub use update::UpdateOptions;

use crate::class;
use crate::compress::{self, Compression};
use crate::core::buffer::WBuffer;
use crate::core::directory::{
    DirectoryRecord, FreeSegment, encode_free_list, encode_key_list, free_list_len,
};
use crate::core::error::{Context, Diagnostic, Error, ErrorKind, Result, at_path};
use crate::core::header::FileHeader;
use crate::core::key::{KeyForm, KeyHeader};
use crate::core::names;
use crate::core::time::{Datime, Uuid};
use crate::streamer::{self, DynObject, Encoder, StreamerInfo, StreamerSet, Value};
use crate::tree::write::BASKET_SIZE;
use crate::url_hint::{PathUse, hint_url};

/// The basket header after the key: version, `fBufferSize`,
/// `fNevBufSize`, `fNevBuf`, `fLast`, and a flag byte.
const BASKET_HEADER_LEN: u16 = 19;

/// The ROOT version the files we write claim, matching the compatibility
/// target: readable by ROOT ≥ 6.26.
const CLAIMED_ROOT_VERSION: i32 = 62_600;

/// The class of a subdirectory's key and key list.
const DIRECTORY_CLASS: &str = "TDirectory";

/// An `RNTuple` envelope written: where its bytes start, how many are
/// stored, and its length unpacked.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EnvelopeRecord {
    pub(crate) offset: u64,
    pub(crate) nbytes: u64,
    pub(crate) len: u64,
}

/// A basket's object, laid out and compressed, before it has a place in
/// the file: of nothing but its branch's and tree's names, so that many
/// are made at once.
pub(crate) struct PreparedBasket<'a> {
    /// Whether its key has 8-byte offsets, as the baskets written here
    /// have; one a tree's object kept may have a short key.
    large: bool,
    /// The byte of `fIOBits` its key ends with, as ROOT gives baskets one
    /// (a byte more, of padding, when they have no feature); none in those
    /// written here. Of features, its entry offsets are made from counts,
    /// and not stored.
    io_bits: Option<u8>,
    key_len: u16,
    obj_len: u32,
    /// `fLast`: where its entries end, counted from the key's start.
    last: i32,
    object: Cow<'a, [u8]>,
    compressed: Option<Vec<u8>>,
}

impl<'a> PreparedBasket<'a> {
    /// The entries and, for entries of variable size, their offsets
    /// (`starts`, less the first of them `base`; counted from the key's
    /// start; the last is written as 0, as ROOT does: readers take the end
    /// from `fLast`), compressed, under a key named `branch` and titled
    /// `tree`, `large` or not, its key ending with a byte of `fIOBits` or
    /// not.
    pub(crate) fn new(
        (branch, tree, large, io_bits): (&str, &str, bool, Option<u8>),
        data: &'a [u8],
        starts: Option<(&[usize], usize)>,
        compression: Compression,
    ) -> Result<Self> {
        let too_large = || Error::limit_exceeded("basket too large");
        let key_len = u16::try_from(KeyHeader::encoded_len("TBasket", branch, tree, large))
            .ok()
            .and_then(|k| k.checked_add(BASKET_HEADER_LEN + u16::from(io_bits.is_some())))
            .ok_or_else(|| {
                Error::limit_exceeded("a name, a title and a class too long for a key")
            })?;
        let last = i32::try_from(usize::from(key_len) + data.len()).map_err(|_| too_large())?;
        // Entries of one size are the object as they are; others are
        // followed by their offsets.
        let object = match starts {
            None => Cow::Borrowed(data),
            Some((starts, base)) => {
                let mut object = Vec::with_capacity(data.len() + 4 * (starts.len() + 2));
                object.extend_from_slice(data);
                let n = i32::try_from(starts.len() + 1).map_err(|_| too_large())?;
                object.extend_from_slice(&n.to_be_bytes());
                for &s in starts {
                    let at = i32::try_from(usize::from(key_len) + (s - base))
                        .map_err(|_| too_large())?;
                    object.extend_from_slice(&at.to_be_bytes());
                }
                object.extend_from_slice(&0i32.to_be_bytes());
                Cow::Owned(object)
            }
        };
        let obj_len = u32::try_from(object.len()).map_err(|_| too_large())?;
        let compressed = compress::compress_basket(compression, &object)?;
        Ok(Self {
            large,
            io_bits,
            key_len,
            obj_len,
            last,
            object,
            compressed,
        })
    }

    /// The length of its key, the basket's header included.
    pub(crate) fn key_len(&self) -> u16 {
        self.key_len
    }

    /// The bytes stored after its key.
    fn stored(&self) -> &[u8] {
        self.compressed.as_deref().unwrap_or(&self.object)
    }
}

/// A basket record written.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BasketRecord {
    pub(crate) seek: u64,
    pub(crate) key_len: u16,
    pub(crate) obj_len: u32,
    pub(crate) nbytes: u32,
}

/// What to do about a tree or an `RNTuple` of the same name that the
/// directory has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum IfExists {
    /// Refuse (`AlreadyExists`): the default.
    #[default]
    Refuse,
    /// Extend it: the new entries follow its own. It must have the same
    /// branches or fields, and have been there when the update began: what
    /// the update itself wrote is not extended (`AlreadyExists`). One that
    /// is not there is written as new.
    ///
    /// A tree that holds an object of a class that is read but not written
    /// here (a `TMap`, a `TClonesArray` or a `TRefArray` in its user
    /// information) cannot be extended (`Unsupported`).
    ///
    /// A tree keeps its title, unless [`TreeOptions::title`] gives another,
    /// and its weight, aliases, friends, user information and settings, but
    /// two: the entries of a cluster (`fAutoFlush`) and the compression of
    /// its branches (`fCompress`) become those of the new entries, which
    /// ROOT follows if it fills the tree further. Given no entries, the tree
    /// is left as it is, its title and index too.
    ///
    /// Its index (`TTree::BuildIndex`) is dropped, as it does not have the
    /// new entries: build it again with ROOT. Its table of references
    /// (`TTree::BranchRef`) is kept, and says of the new entries that their
    /// references name no branch.
    ///
    /// [`TreeOptions::title`]: crate::TreeOptions::title
    Extend,
    /// Add these branches to it, for the entries it has: as many must be
    /// written. It must have been there when the update began (`NotFound`,
    /// `AlreadyExists`). An `RNTuple` has no such thing (`Unsupported`).
    AddBranches,
}

/// Options for writing a new file: set some, then [`create`](Self::create)
/// it with them. [`FileWriter::create`] and [`FileWriter::create_in`] use
/// the default ones.
#[derive(Clone, Debug)]
pub struct WriteOptions {
    compression: Compression,
    reproducible: bool,
    title: String,
    deep: streamer::Deep,
    replace_on_finish: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            compression: Compression::default(),
            reproducible: false,
            title: String::new(),
            deep: streamer::Deep::write(false),
            replace_on_finish: false,
        }
    }
}

impl WriteOptions {
    /// The default options: zlib level 2, the time and a random UUID, no
    /// title.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the default compression. The default is zlib level 2, which
    /// compresses as well as ROOT's default (level 1 of the C zlib).
    #[must_use]
    pub fn compression(mut self, c: Compression) -> Self {
        self.compression = c;
        self
    }

    /// Writes ROOT's `kReproducible` values (datime 1, zero UUIDs), so that
    /// outputs compare byte for byte. The default is `false`.
    ///
    /// On `wasm32-unknown-unknown` without the `async` feature, which has
    /// neither a clock nor random numbers, these values are always written.
    /// With it, JavaScript gives the time and the random numbers.
    #[must_use]
    pub fn reproducible(mut self, yes: bool) -> Self {
        self.reproducible = yes;
        self
    }

    /// Sets the file's title. The default is empty.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Whether [`create`](Self::create) leaves the file already at its path
    /// as it is until [`finish`](FileWriter::finish), which puts the new one
    /// in its place. For a job that is run again: if it fails, the output of
    /// the run before is still there. The default is `false`: `create`
    /// empties the file at once.
    ///
    /// The new file is written beside the file `NAME`, as
    /// `.NAME.rhizoid-new`, and `finish` syncs it and renames it over
    /// `NAME`: whoever opens `NAME` finds the old file or the new one, whole.
    /// It needs room for both. If `finish` fails, or on
    /// [`abort`](FileWriter::abort), the new file is removed, and nothing of
    /// it can be recovered, unless the error says that it is in place (its
    /// directory could not be synced), or that it is kept: it was whole, and
    /// only the rename failed. A writer dropped without either, or
    /// ended by a panic or a kill, leaves it there, not closed: the next run
    /// with this option writes over it, or you can remove it.
    ///
    /// - If there is no file at the path, there is none until `finish`.
    /// - The new file has the permissions of the one it replaces.
    /// - Both files are locked meanwhile: a second writer of the same path
    ///   is refused (`Io`), whether it has this option or not, if there is a
    ///   file there. If there is none, only one with this option is: if one
    ///   without it still writes there at `finish`, `finish` fails (`Io`),
    ///   and a file it has finished is replaced. On Windows, the lock keeps
    ///   readers of the old file out too.
    /// - Where files cannot be locked (some network filesystems), it writes
    ///   all the same, as `create` does without it, and nothing keeps two
    ///   writers of one path apart: run one at a time.
    /// - A symbolic link stays, and the file it names is replaced. A link
    ///   to a file that is not there, and what is not a regular file (a
    ///   directory, `/dev/null`, a pipe), are refused (`InvalidInput`).
    /// - [`create_in`](Self::create_in) refuses this option (`Unsupported`): a
    ///   sink has no other file to write.
    ///
    /// ```
    /// use rhizoid_io::objects::Named;
    /// use rhizoid_io::{File, WriteOptions};
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-replace-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("out.root");
    /// let options = WriteOptions::new().replace_on_finish(true);
    /// let first = options.clone().create(&path)?;
    /// first.put("run", &Named::new("run", "first"))?;
    /// first.finish()?;
    ///
    /// // The job runs again, and fails.
    /// let second = options.create(&path)?;
    /// second.put("run", &Named::new("run", "second"))?;
    /// second.abort()?;
    ///
    /// let run: Named = File::open(&path)?.get("run")?;
    /// assert_eq!(run.title(), "first");
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    #[must_use]
    pub fn replace_on_finish(mut self, yes: bool) -> Self {
        self.replace_on_finish = yes;
        self
    }

    /// Whether objects that nest deeper than the caller's thread holds (a
    /// geometry's volumes and nodes, hundreds deep) are written on threads
    /// of rhizoid's own. The default is `false`.
    ///
    /// Off, writing objects inside objects goes 256 KiB below where it
    /// starts on the stack of the thread that calls it, and one level more:
    /// past that, it fails with
    /// [`ErrorKind::LimitExceeded`](crate::ErrorKind::LimitExceeded) and a
    /// message that names this option, and starts no thread. A thread of
    /// less than 512 KiB should set this option. Whether objects fit can
    /// depend on the build: frames are larger in a debug build.
    ///
    /// On, past 64 KiB of the caller's stack, the write continues on a
    /// thread it starts, named `rhizoid-deep`, with a stack of 16 MiB, and
    /// on another one past 12 MiB of that one. A thread is started for each
    /// step that crosses that depth (each value of a collection there
    /// starts one), with no limit: the objects are the caller's. Each ends
    /// before the write returns. If no thread can be had, the write
    /// continues where it is. On `wasm32`, which has no threads, this does
    /// nothing.
    #[must_use]
    pub fn deep_threads(mut self, yes: bool) -> Self {
        self.deep = streamer::Deep::write(yes);
        self
    }

    /// Creates a file with these options, as [`FileWriter::create`] does
    /// with the default ones.
    ///
    /// # Errors
    ///
    /// As [`FileWriter::create`]. With
    /// [`replace_on_finish`](Self::replace_on_finish), `InvalidInput` for a
    /// path that is not a regular file's (a directory, a device, a pipe, a
    /// link to a file that is not there).
    pub fn create(self, path: impl AsRef<Path>) -> Result<FileWriter> {
        WritableFile::create(path.as_ref(), self).map(FileWriter::from_file)
    }

    /// Starts a file in any [`WriteAt`] sink with these options, as
    /// [`FileWriter::create_in`] does with the default ones.
    ///
    /// # Errors
    ///
    /// As [`FileWriter::create_in`]; `Unsupported` with
    /// [`replace_on_finish`](Self::replace_on_finish), which is for files
    /// created at a path.
    pub fn create_in(
        self,
        sink: impl WriteAt + 'static,
        name: impl Into<String>,
    ) -> Result<FileWriter> {
        if self.replace_on_finish {
            return Err(Error::unsupported(
                "`replace_on_finish` writes a local file, then renames it over the one it \
                 replaces, which a sink cannot do: leave the option out (a sink that sends the \
                 file whole at `finish` replaces nothing before), or write the file here with \
                 `WriteOptions::create`, and send it once it is finished",
            ));
        }
        WritableFile::to_sink(Box::new(sink), name, self).map(FileWriter::from_file)
    }

    /// The same options, writing as `deep` says: an update's, a merge's, a
    /// compaction's, whose errors name their own option.
    pub(crate) fn with_deep(mut self, deep: streamer::Deep) -> Self {
        self.deep = deep;
        self
    }
}

/// Where a record may be written.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Place {
    /// In free space if some holds it, else at the end of the file.
    Anywhere,
    /// At the end of the file (the free list, which says where that is).
    End,
}

/// A directory of a file being written: its record, its keys, and whether
/// this session changed it.
#[derive(Clone, Debug)]
pub(crate) struct DirState {
    pub(crate) name: String,
    pub(crate) title: String,
    pub(crate) parent: Option<usize>,
    pub(crate) record: DirectoryRecord,
    /// A subdirectory's own key (its record follows the key header).
    pub(crate) key: Option<KeyHeader>,
    pub(crate) keys: Vec<KeyHeader>,
    /// The names of `keys`, and perhaps of some removed: a name that is not
    /// there is not looked for among them, however many they are.
    pub(super) names: HashSet<String>,
    /// Changed by this session.
    pub(crate) dirty: bool,
    /// Created by this session (its records are not yet referenced).
    pub(crate) new: bool,
    /// Removed by this session: nothing more is written into it.
    pub(crate) gone: bool,
}

impl DirState {
    /// Lists a key, in the order ROOT keeps them: a name's cycles together,
    /// the highest first. ROOT's `Get("h")` reads the first key of the name
    /// in the list, which `TDirectoryFile::AppendKey` makes the newest by
    /// putting each new cycle before the older ones; a newer cycle listed
    /// after an older one would not be what ROOT reads.
    fn list(&mut self, key: KeyHeader) {
        let at = if self.names.contains(&key.name) {
            let same = |k: &KeyHeader| k.name == key.name;
            let cycle = key.cycle.unsigned_abs();
            let older = (self.keys.iter()).position(|k| same(k) && k.cycle.unsigned_abs() < cycle);
            // A cycle older than those listed (as `compact` copies them)
            // goes after them.
            older.or_else(|| {
                self.keys
                    .iter()
                    .rposition(same)
                    .map(|i| i.saturating_add(1))
            })
        } else {
            self.names.insert(key.name.clone());
            None
        };
        match at {
            Some(at) => self.keys.insert(at, key),
            None => self.keys.push(key),
        }
    }

    /// Where the directory record is.
    fn record_at(&self) -> Result<FileOffset> {
        let at = match &self.key {
            Some(k) => k.seek_key.checked_add(u64::from(k.key_len)),
            None => self
                .record
                .seek_dir
                .checked_add(u64::from(self.record.nbytes_name)),
        };
        at.ok_or_else(|| Error::malformed("directory record past the end"))
    }
}

/// A file being written, behind [`FileWriter`](super::FileWriter): its
/// methods take `&mut self`, and the writer shares it. Dropping it
/// performs no I/O: an update is undone only by `abort`.
pub(crate) struct WritableFile {
    sink: Box<dyn WriteAt>,
    /// The file it is, for the errors of the sink.
    file: Option<Context>,
    options: WriteOptions,
    name: String,
    end: FileOffset,
    nbytes_name: u32,
    uuid: Uuid,
    pub(crate) dirs: Vec<DirState>,
    classes: Classes,
    /// The descriptions objects were written with.
    infos: Vec<Arc<StreamerInfo>>,
    /// Those of `infos` every object of which written here says the
    /// checksum of its layout: a second layout of their class at their
    /// version may be written beside them.
    said: Vec<Arc<StreamerInfo>>,
    /// Those of the records of `RNTuple`s.
    records: Vec<Arc<StreamerInfo>>,
    /// The descriptions of the files objects were read from.
    sources: Vec<Arc<StreamerSet>>,
    /// The trees and the `RNTuple`s whose writers were dropped before
    /// `finish`, by directory and name: the file refuses to close.
    dropped: Vec<(usize, String)>,
    /// The trees and the `RNTuple`s being written, by directory and name.
    open: Vec<(usize, String)>,
    /// The file as it was, in update mode.
    update: Option<Box<update::UpdateState>>,
    /// The file created at a path, locked until it is closed.
    lock: Option<update::LockGuard>,
    /// With `replace_on_finish`: the new file and the one it replaces.
    replacement: Option<Replacement>,
    /// Whether the sink was closed (`WriteAt::close`): it is closed once.
    sink_closed: bool,
}

impl fmt::Debug for WritableFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WritableFile")
            .field("name", &self.name)
            .field("end", &self.end)
            .field("update", &self.update.is_some())
            .finish_non_exhaustive()
    }
}

fn invalid_path(name: &str) -> Error {
    Error::invalid_path(format!("invalid key name `{name}`"))
}

/// The error of a tree or an `RNTuple` of which a cluster was not written.
#[cold]
pub(crate) fn incomplete(what: &str, name: &str) -> Error {
    Error::invalid_input(format!(
        "{what} `{name}`: a cluster was not written (its error was returned then), and what \
         is there is not whole"
    ))
}

/// The error of a file that was not closed.
#[cold]
fn not_closed() -> Error {
    Error::unsupported(
        "the file was not closed, or is damaged, and is not written from: `File::open` recovers \
         it, to read its objects and rows and write them to a new file",
    )
}

/// Refuses a name that no key can have.
pub(crate) fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains(['/', ';']) {
        return Err(invalid_path(name));
    }
    Ok(())
}

/// The cycle of what is written over `newest`, the newest of its name.
fn cycle_after(newest: Option<&KeyHeader>) -> Result<i16> {
    newest
        .map_or(0, |key| key.cycle.unsigned_abs())
        .checked_add(1)
        .and_then(|c| i16::try_from(c).ok())
        .ok_or_else(|| Error::limit_exceeded("too many cycles"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// Creates a file, or empties the one there is, unless another writer has
/// it. It is locked until it is closed, where files can be.
fn create_locked(path: &Path) -> Result<update::LockGuard> {
    let created = |e| at_path("create", path, e);
    let open = || open_or_make(path).map_err(created);
    let (lock, _) = update::open_locked(path, || path.metadata(), open)?;
    if lock.0.metadata().map_err(created)?.len() > 0 {
        lock.0.set_len(0).map_err(created)?;
    }
    Ok(lock)
}

/// Opens the file at `path` to write it, made if it is not there. It is not
/// emptied: another writer may have it.
fn open_or_make(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// The title ROOT gives the key of a list, which has none of its own: that of
/// its class (`TObject::GetTitle`), the comment after its `ClassDef`. Of the
/// lists that are written; the keys of other objects have their own title or
/// none.
fn title_of_class(class: &str) -> &'static str {
    match class {
        "TList" => "Doubly linked list",
        "THashList" => "Doubly linked list with hashtable for lookup",
        "TObjArray" => "An array of objects",
        _ => "",
    }
}

impl WritableFile {
    /// Whether objects nested deep are written on threads of rhizoid's
    /// own: the `deep_threads` of the write, the update, the merge.
    pub(crate) fn deep(&self) -> streamer::Deep {
        self.options.deep
    }

    /// Creates (or truncates) a file, or, with `replace_on_finish`, the one
    /// that takes its place.
    pub(crate) fn create(path: &Path, options: WriteOptions) -> Result<Self> {
        if options.replace_on_finish {
            let new = Replacement::new(path).map_err(|e| hint_url(path, PathUse::Create, e))?;
            let made = new
                .sink()
                .and_then(|sink| Self::to_sink(Box::new(sink), file_name(path), options));
            return match made {
                Ok(mut file) => {
                    file.file = Some(Context::file(path));
                    file.replacement = Some(new);
                    Ok(file)
                }
                Err(e) => Err(new.aborted(e)),
            };
        }
        let lock = create_locked(path).map_err(|e| hint_url(path, PathUse::Create, e))?;
        let sink = lock.0.try_clone()?;
        let mut file = Self::to_sink(Box::new(sink), file_name(path), options)?;
        file.file = Some(Context::file(path));
        file.lock = Some(lock);
        Ok(file)
    }

    /// Opens an existing file to add to it.
    pub(crate) fn update(path: &Path, options: UpdateOptions) -> Result<Self> {
        update::open(path, options)
    }

    /// Updates a file read through `source` and written through `sink`,
    /// which must be the same bytes (an in-memory file, a test double).
    /// The sink must support [`WriteAt::sync`] and [`WriteAt::set_len`];
    /// nothing is locked, and `copy_on_write` does not apply.
    ///
    /// # Errors
    ///
    /// As [`FileWriter::update`].
    pub(crate) fn update_in(
        source: impl rhizoid_source::ReadAt + 'static,
        sink: Box<dyn WriteAt>,
        options: UpdateOptions,
    ) -> Result<Self> {
        update::open_in(source, sink, options)
    }

    /// Starts a file in any [`WriteAt`] sink, under the given file name.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink.
    pub(crate) fn to_sink(
        sink: Box<dyn WriteAt>,
        name: impl Into<String>,
        options: WriteOptions,
    ) -> Result<Self> {
        let name = name.into();
        let now = if options.reproducible {
            Datime::REPRODUCIBLE
        } else {
            Datime::now()
        };
        let uuid = if options.reproducible {
            Uuid::NIL
        } else {
            Uuid::new_random()
        };
        let begin = FileOffset::BEGIN;
        // TFile key at fBEGIN: key, TNamed (name, title), directory record.
        let named_len = crate::core::buffer::string_len(&name)
            + crate::core::buffer::string_len(&options.title);
        let obj_len = u32::try_from(named_len + DirectoryRecord::LEN)
            .map_err(|_| Error::limit_exceeded("file name too long"))?;
        let key = KeyHeader::for_record(
            KeyForm::ByPosition,
            begin,
            FileOffset::new(0),
            "TFile",
            &name,
            &options.title,
            obj_len,
            obj_len,
            1,
            now,
        )?;
        let nbytes_name = u32::from(key.key_len)
            + u32::try_from(named_len).map_err(|_| Error::limit_exceeded("name too long"))?;
        let record = DirectoryRecord::new(now, nbytes_name, begin, FileOffset::new(0), uuid);
        let end = begin
            .checked_add(u64::from(key.nbytes))
            .ok_or_else(|| Error::limit_exceeded("file key too large"))?;
        let root = DirState {
            name: name.clone(),
            title: options.title.clone(),
            parent: None,
            record,
            key: None,
            keys: Vec::new(),
            names: HashSet::new(),
            dirty: true,
            new: true,
            gone: false,
        };
        let mut file = Self {
            sink,
            file: None,
            options,
            name,
            end,
            nbytes_name,
            uuid,
            dirs: vec![root],
            classes: Classes::default(),
            infos: Vec::new(),
            said: Vec::new(),
            records: Vec::new(),
            sources: Vec::new(),
            dropped: Vec::new(),
            open: Vec::new(),
            update: None,
            lock: None,
            replacement: None,
            sink_closed: false,
        };
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        w.write_string(&file.name)?;
        w.write_string(&file.options.title)?;
        file.dirs[0].record.encode(&mut w)?;
        // Header first with placeholders, rewritten at close.
        let header = file.header(FileOffset::new(0), 0, FileOffset::new(0), 0, 0)?;
        file.write_out(FileOffset::new(0), &header)?;
        file.write_out(begin, &w.into_inner())?;
        Ok(file)
    }

    /// Writes into the sink; an error names the file.
    fn write_out(&mut self, at: FileOffset, bytes: &[u8]) -> Result<()> {
        let written = self.sink.write_all_at(at, bytes);
        self.named(written)
    }

    /// The result of the sink; an error names the file.
    fn named(&self, done: std::io::Result<()>) -> Result<()> {
        done.map_err(|e| match &self.file {
            Some(file) => Error::from(e).with_context(file.clone()),
            None => e.into(),
        })
    }

    fn header(
        &self,
        seek_free: FileOffset,
        nbytes_free: u32,
        seek_info: FileOffset,
        nbytes_info: u32,
        nfree: u32,
    ) -> Result<Vec<u8>> {
        // An update keeps the file's version, fBEGIN and default compression.
        let (version, begin, compress) = match &self.update {
            Some(u) => (u.header.version, u.header.begin, u.header.compress),
            None => (
                CLAIMED_ROOT_VERSION,
                100,
                self.options.compression.setting(),
            ),
        };
        FileHeader {
            version,
            begin,
            end: self.end,
            seek_free,
            nbytes_free,
            nfree,
            nbytes_name: self.nbytes_name,
            units: 4,
            compress,
            seek_info,
            nbytes_info,
            uuid: self.uuid,
        }
        .encode()
    }

    fn now(&self) -> Datime {
        if self.options.reproducible {
            Datime::REPRODUCIBLE
        } else {
            Datime::now()
        }
    }

    pub(crate) fn mkdir_in(&mut self, from: usize, path: &str) -> Result<usize> {
        let mut at = from;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            check_name(part)?;
            at = self.child_dir(at, part)?;
        }
        Ok(at)
    }

    /// The directory a path from `from` names, which must be there.
    pub(crate) fn find_dir(&mut self, from: usize, path: &str) -> Result<usize> {
        self.check_dir(from)?;
        let mut at = from;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            check_name(part)?;
            at = self.existing_dir(at, part)?.ok_or_else(|| {
                let dirs = self.keys(at).filter(|k| k.is_directory());
                let dirs = dirs.map(|k| k.name.as_str());
                Error::not_found(format!(
                    "no directory `{}`{}",
                    self.path(at, part),
                    names::instead(part, dirs)
                ))
            })?;
        }
        Ok(at)
    }

    /// The subdirectory `name` of directory `parent`: loaded, found in the
    /// file (update mode), or created.
    fn child_dir(&mut self, parent: usize, name: &str) -> Result<usize> {
        self.check_dir(parent)?;
        self.check_open(parent, name)?;
        match self.existing_dir(parent, name)? {
            Some(dir) => Ok(dir),
            None => self.new_dir(parent, name, ""),
        }
    }

    /// The same, if it is there.
    fn existing_dir(&mut self, parent: usize, name: &str) -> Result<Option<usize>> {
        let loaded = |d: &DirState| d.parent == Some(parent) && d.name == name && !d.gone;
        if let Some(i) = self.dirs.iter().position(loaded) {
            return Ok(Some(i));
        }
        let Some(key) = self.find_key(parent, name).cloned() else {
            return Ok(None);
        };
        if !key.is_directory() {
            return Err(Error::class_mismatch(format!(
                "`{}` is a {}, not a directory",
                self.path(parent, name),
                key.class_name
            )));
        }
        let state = update::load_dir(self, parent, &key)?;
        self.dirs.push(state);
        Ok(Some(self.dirs.len() - 1))
    }

    /// Refuses a directory that was removed.
    pub(crate) fn check_dir(&self, dir: usize) -> Result<()> {
        if self.dirs[dir].gone {
            return Err(Error::invalid_input(format!(
                "directory `{}` was removed in this session",
                self.dir_path(dir)
            )));
        }
        Ok(())
    }

    /// A new subdirectory `name` of `parent`, with a title.
    pub(crate) fn mkdir_titled(&mut self, parent: usize, name: &str, title: &str) -> Result<usize> {
        check_name(name)?;
        self.new_dir(parent, name, title)
    }

    /// Lists `key` in directory `dir`.
    pub(crate) fn list_key(&mut self, dir: usize, key: KeyHeader) {
        self.dirs[dir].list(key);
        self.dirs[dir].dirty = true;
    }

    /// Where `key` goes, as a record of directory `dir` at the end of the
    /// file. Its form is kept, and with it its length: what a record holds
    /// may count positions from the start of its key.
    fn moved_key(&self, dir: usize, key: &KeyHeader) -> Result<KeyHeader> {
        let pdir = self.dirs[dir].record.seek_dir;
        if !key.is_large() && (self.end.is_large() || pdir.is_large()) {
            return Err(Error::limit_exceeded(format!(
                "the record of `{}` has a short key, and cannot move past 2 GiB",
                key.name
            )));
        }
        Ok(KeyHeader {
            seek_key: self.end,
            seek_pdir: pdir,
            ..key.clone()
        })
    }

    /// Copies a record of another file as it is stored, key and data, to
    /// the end of this one, as a record of directory `dir`: only where it
    /// is, where its directory is, and the numbers of the processes its
    /// references name, made larger by `pid_offset` in its key, change.
    /// Returns its new key.
    ///
    /// A short key has no room for that number (ROOT would make it long,
    /// moving what follows it, which a basket counts from its start): it is
    /// left as it is. Readers do not use it in a basket, ROOT included.
    pub(crate) fn copy_record(
        &mut self,
        dir: usize,
        mut record: Vec<u8>,
        cycle: Option<i16>,
        pid_offset: u16,
    ) -> Result<KeyHeader> {
        let key = KeyHeader::decode(&mut crate::core::buffer::RBuffer::new(&record, 0))?;
        if usize::try_from(key.nbytes).ok() != Some(record.len()) {
            return Err(Error::malformed(format!(
                "a record of {} bytes says {}",
                record.len(),
                key.nbytes
            )));
        }
        let mut key = self.moved_key(dir, &key)?;
        key.cycle = cycle.unwrap_or(key.cycle);
        if key.is_large() {
            key.pid_offset = key.pid_offset.checked_add(pid_offset).ok_or_else(|| {
                Error::limit_exceeded("more than 65535 processes (`TProcessID`s) in one file")
            })?;
        }
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        let header = w.into_inner();
        // A basket's key is longer than its header: what follows is kept.
        record
            .get_mut(..header.len())
            .filter(|_| header.len() <= usize::from(key.key_len))
            .ok_or_else(|| Error::malformed("a key longer than it says"))?
            .copy_from_slice(&header);
        self.write_at_end(&record, key.nbytes)?;
        Ok(key)
    }

    /// Writes `object` under the key a record of another file had: its
    /// class, name, title, cycle and time, and so its length, which the
    /// object may count positions from. Returns the new key.
    pub(crate) fn copy_object(
        &mut self,
        dir: usize,
        key: &KeyHeader,
        object: &[u8],
        compression: Compression,
    ) -> Result<KeyHeader> {
        let too_large = || Error::limit_exceeded("object too large");
        let stored = compress::compress(compression, object)?;
        let data = stored.as_deref().unwrap_or(object);
        let mut key = self.moved_key(dir, key)?;
        key.obj_len = u32::try_from(object.len()).map_err(|_| too_large())?;
        key.nbytes = u32::try_from(data.len())
            .ok()
            .and_then(|n| n.checked_add(u32::from(key.key_len)))
            .ok_or_else(too_large)?;
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        if w.len() != usize::from(key.key_len) {
            return Err(Error::unsupported(format!(
                "the key of `{}` holds more than a key",
                key.name
            )));
        }
        w.write_bytes(data);
        self.write_at_end(&w.into_inner(), key.nbytes)?;
        Ok(key)
    }

    /// Writes a new subdirectory's key, with its record (rewritten when the
    /// file closes), and lists it in its parent.
    fn new_dir(&mut self, parent: usize, name: &str, title: &str) -> Result<usize> {
        let now = self.now();
        let len = u32::try_from(DirectoryRecord::LEN).map_err(|_| Error::malformed("record"))?;
        let mut key = KeyHeader::for_record(
            KeyForm::ByPosition,
            self.end,
            self.dirs[parent].record.seek_dir,
            DIRECTORY_CLASS,
            name,
            title,
            len,
            len,
            1,
            now,
        )?;
        key.cycle = self.next_cycle(parent, name)?;
        let uuid = if self.options.reproducible {
            Uuid::NIL
        } else {
            Uuid::new_random()
        };
        let record = DirectoryRecord::new(
            now,
            u32::from(key.key_len),
            key.seek_key,
            self.dirs[parent].record.seek_dir,
            uuid,
        );
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        record.encode(&mut w)?;
        self.write_at_end(&w.into_inner(), key.nbytes)?;
        self.dirs[parent].list(key.clone());
        self.dirs[parent].dirty = true;
        self.dirs.push(DirState {
            name: name.to_owned(),
            title: title.to_owned(),
            parent: Some(parent),
            record,
            key: Some(key),
            keys: Vec::new(),
            names: HashSet::new(),
            dirty: true,
            new: true,
            gone: false,
        });
        Ok(self.dirs.len() - 1)
    }

    fn write_at_end(&mut self, bytes: &[u8], nbytes: u32) -> Result<()> {
        self.write_out(self.end, bytes)?;
        self.end = self
            .end
            .checked_add(u64::from(nbytes))
            .ok_or_else(|| Error::limit_exceeded("file too large"))?;
        Ok(())
    }

    /// The key of `name` in a directory, the highest cycle (ROOT's "keep"
    /// cycles are negative); of two of that cycle, the first listed, which
    /// is the one ROOT and the reader find.
    pub(crate) fn find_key(&self, dir: usize, name: &str) -> Option<&KeyHeader> {
        let dir = &self.dirs[dir];
        if !dir.names.contains(name) {
            return None;
        }
        let mut keys = dir.keys.iter().filter(|k| k.name == name);
        let first = keys.next()?;
        Some(keys.fold(first, |newest, k| {
            if k.cycle.unsigned_abs() > newest.cycle.unsigned_abs() {
                k
            } else {
                newest
            }
        }))
    }

    /// The path of a directory from the root, for messages.
    pub(crate) fn dir_path(&self, dir: usize) -> String {
        let mut parts = Vec::new();
        let mut at = Some(dir);
        while let Some(i) = at {
            if self.dirs[i].parent.is_some() {
                parts.push(self.dirs[i].name.as_str());
            }
            at = self.dirs[i].parent;
        }
        parts.reverse();
        parts.join("/")
    }

    /// Whether a record was in the file before this update (always false
    /// for a new file).
    pub(crate) fn is_old(&self, at: FileOffset) -> bool {
        self.update
            .as_ref()
            .is_some_and(|u| at < u.old_end && !u.reused.contains(&at))
    }

    /// Removes a key from a directory (an older cycle replaced by this
    /// session); its record is freed once the update is committed.
    pub(crate) fn drop_key(&mut self, dir: usize, key: &KeyHeader) {
        let d = &mut self.dirs[dir];
        if let Some(i) = d
            .keys
            .iter()
            .position(|k| (k.seek_key, &k.name, k.cycle) == (key.seek_key, &key.name, key.cycle))
        {
            d.keys.remove(i);
            d.dirty = true;
            if let Some(u) = self.update.as_mut()
                && key.seek_key < u.old_end
            {
                u.freed.push((key.seek_key, key.nbytes));
            }
        }
    }

    /// Replaces a key by the one just written, which goes on from it: what
    /// the old one lists is kept. The new key is the newest cycle of its
    /// name, which is listed before the older ones, not last.
    pub(crate) fn continue_key(&mut self, dir: usize, old: &KeyHeader) {
        let at = self.find_key(dir, &old.name).map(|k| k.seek_key);
        if let (Some(u), Some(at)) = (self.update.as_mut(), at) {
            u.continued.push((at, old.clone()));
        }
        self.drop_key(dir, old);
    }

    /// Whether directory `d` is under one of `keys` of directory `dir`, or
    /// that one: by its key, not by its name, which another cycle has too.
    fn is_under(&self, d: usize, dir: usize, keys: &[KeyHeader]) -> bool {
        let mut at = &self.dirs[d];
        while let Some(parent) = at.parent {
            if parent == dir
                && at.key.as_ref().is_some_and(|k| {
                    (keys.iter()).any(|key| (key.seek_key, key.cycle) == (k.seek_key, k.cycle))
                })
            {
                return true;
            }
            at = &self.dirs[parent];
        }
        false
    }

    /// Removes the keys of `name` in a directory (`"h"`: every cycle;
    /// `"h;2"`: that one), and frees what only they refer to.
    pub(crate) fn remove(&mut self, dir: usize, name: &str) -> Result<()> {
        let (base, cycle) = match name.split_once(';') {
            None => (name, None),
            Some((base, c)) => (
                base,
                Some(c.parse::<u16>().map_err(|_| invalid_path(name))?),
            ),
        };
        check_name(base)?;
        self.check_dir(dir)?;
        let path = self.path(dir, base);
        let within = format!("{path}/");
        let under = |file: &Self, d: usize| format!("{}/", file.dir_path(d)).starts_with(&within);
        if let Some((d, n)) =
            (self.open.iter()).find(|(d, n)| (*d == dir && n == base) || under(self, *d))
        {
            return Err(Error::invalid_input(format!(
                "{}, and is not removed",
                self.being_written(*d, n)
            )));
        }
        let (doomed, kept): (Vec<KeyHeader>, Vec<KeyHeader>) = self.dirs[dir]
            .keys
            .iter()
            .filter(|k| k.name == base)
            .cloned()
            .partition(|k| cycle.is_none_or(|c| k.cycle.unsigned_abs() == c));
        if doomed.is_empty() {
            let message = if let Some(cycle) = cycle.filter(|_| !kept.is_empty()) {
                let there: Vec<String> = kept.iter().map(|k| k.cycle.to_string()).collect();
                let there = there.join(", ");
                format!("no cycle {cycle} of `{path}` to remove; there is {there}")
            } else {
                let there = self.keys(dir).map(|k| k.name.as_str());
                format!("no key `{path}` to remove{}", names::instead(base, there))
            };
            return Err(Error::not_found(message));
        }
        // What the removed keys refer to. What a key that stays shares with
        // them is taken out when the update is committed.
        let refers = used::refers(self, dir, &doomed)?;
        for key in &doomed {
            self.drop_key(dir, key);
        }
        // What was loaded of a directory goes with it.
        if doomed.iter().any(KeyHeader::is_directory) {
            for d in 0..self.dirs.len() {
                if self.is_under(d, dir, &doomed) {
                    self.dirs[d].gone = true;
                }
            }
        }
        if let Some(u) = self.update.as_mut() {
            u.freed.extend(refers.keys);
            u.unshared.extend(refers.data);
        }
        Ok(())
    }

    /// Takes a name for a writer, until [`close_name`](Self::close_name).
    pub(crate) fn open_name(&mut self, dir: usize, name: &str) {
        self.open.push((dir, name.to_owned()));
    }

    /// Gives back the name of a writer that is finished.
    pub(crate) fn close_name(&mut self, dir: usize, name: &str) {
        if let Some(i) = self.open.iter().position(|(d, n)| *d == dir && n == name) {
            self.open.swap_remove(i);
        }
    }

    /// Refuses a name that a writer of this session has.
    pub(crate) fn check_open(&self, dir: usize, name: &str) -> Result<()> {
        if self.open.iter().any(|(d, n)| *d == dir && n == name) {
            return Err(Error::already_exists(self.being_written(dir, name))
                .naming(Context::Key(self.path(dir, name))));
        }
        Ok(())
    }

    /// What to say of a name that a writer has.
    #[cold]
    fn being_written(&self, dir: usize, name: &str) -> String {
        let path = self.path(dir, name);
        if self.dropped.iter().any(|(d, n)| *d == dir && n == name) {
            format!(
                "the writer of `{path}` was dropped before `finish`: `{path}` stays taken, nothing \
                 it wrote is in the file, and finishing the file fails; call `finish` on every \
                 writer"
            )
        } else {
            format!("`{path}` is being written in this session")
        }
    }

    /// The error for a name that a tree or an `RNTuple` cannot have.
    #[cold]
    pub(crate) fn taken(&self, dir: usize, key: &KeyHeader, class: &str, how: IfExists) -> Error {
        let (name, there) = (self.path(dir, &key.name), &key.class_name);
        let old = self.is_old(key.seek_key);
        let message = if there != class {
            format!("`{name}` is there already, a {there}, not a {class}")
        } else if how == IfExists::Refuse && old {
            format!(
                "`{name}` is there already, a {there}; `if_exists` in its options says to extend it"
            )
        } else if how == IfExists::Refuse {
            format!("`{name}` is there already, a {there}")
        } else {
            format!(
                "`{name}` was written in this session, and only what the file had before can be \
                 extended: fill it before it is finished, or extend it in another update"
            )
        };
        Error::already_exists(message).naming(Context::Key(name))
    }

    /// The keys of a directory.
    pub(crate) fn keys(&self, dir: usize) -> impl Iterator<Item = &KeyHeader> {
        self.dirs[dir].keys.iter()
    }

    /// The result of writing what has a name in a directory: an error says
    /// its path, unless it is that the name is not one.
    pub(crate) fn of_key<T>(&self, dir: usize, name: &str, done: Result<T>) -> Result<T> {
        done.map_err(|e| match e.kind() {
            ErrorKind::InvalidPath => e,
            _ => e.with_context(Context::Key(self.path(dir, name))),
        })
    }

    /// The path of what has a name in a directory.
    pub(crate) fn path(&self, dir: usize, name: &str) -> String {
        match self.dir_path(dir) {
            p if p.is_empty() => name.to_owned(),
            p => format!("{p}/{name}"),
        }
    }

    /// The reader of the file as it was, in update mode.
    pub(crate) fn reader(&self) -> Option<&crate::File> {
        self.update.as_ref().map(|u| &u.reader)
    }

    /// Records that the writer of a name was dropped before `finish`: the
    /// name stays taken, and the file refuses to close.
    pub(crate) fn writer_dropped(&mut self, dir: usize, name: &str) {
        self.dropped.push((dir, name.to_owned()));
    }

    fn old_infos(&self) -> Result<Option<Arc<StreamerSet>>> {
        self.reader().map(crate::File::streamer_set).transpose()
    }

    /// Refuses to write objects by a description of a version of a class
    /// that the file has in another layout. Members may be of enums, of
    /// which the file has only the name, where objects are `split`.
    ///
    /// Objects of keys (`keys`, what writing them used) are the exception:
    /// two layouts of a class at version 1 or less are written when every
    /// object of both says the checksum of its layout, as objects read with
    /// one of two layouts do and ROOT writes them.
    pub(crate) fn check_infos(
        &self,
        infos: &[Arc<StreamerInfo>],
        split: bool,
        keys: Option<&streamer::Used>,
    ) -> Result<()> {
        let old = self.old_infos()?;
        let is_class = |name: &str| {
            let mut sets = self.sources.iter().chain(&old).map(AsRef::as_ref);
            let mut infos = self.infos.iter().chain(infos);
            // Asked only of a name a member stored as an `int` has (an enum,
            // or a typedef of one): a built-in class is never stored so, so
            // only what is described here or in the file is a class.
            !split || sets.any(|set| set.describes(name)) || infos.any(|i| i.class_name() == name)
        };
        let source = keys.and_then(|used| used.source.as_ref());
        let read = |i: &Arc<StreamerInfo>| self.is_read(old.as_ref(), source.map(AsRef::as_ref), i);
        let made = self.made_here(old.as_ref(), infos, &read);
        let alike = |a: &StreamerInfo, b: &StreamerInfo| {
            core::ptr::eq(a, b) || a.is_laid_out_as(b, &is_class)
        };
        let known = self.known(old.as_ref(), infos);
        let unsaid = keys.map_or_else(HashSet::new, |used| identities(&used.unsaid));
        for info in infos {
            if made.contains(info.class_name()) {
                self.check_made(old.as_ref(), infos, info, &read)?;
            }
            let Some(known) = known.get(&version_of(info)) else {
                continue;
            };
            // Objects written to keys say the checksum of their layout at
            // version 1 or less (as ROOT writes them), unless written with
            // a version alone; those of trees never do. They go beside
            // another layout whose objects all say theirs too.
            let says =
                keys.is_some() && info.class_version() <= 1 && !unsaid.contains(&identity(info));
            let others = if says { &known.silent } else { &known.all };
            let Some(first) = others.each.iter().find(|i| !alike(i, info)) else {
                continue;
            };
            // Read with one of two layouts of its file.
            let read = source
                .into_iter()
                .chain(&self.sources)
                .any(|set| set.has_other_layout(info));
            return Err(if read {
                class::two_layouts_read(first, info)
            } else {
                class::two_layouts(first, info)
            });
        }
        Ok(())
    }

    /// Whether a description is one of a file (this one as it was, one
    /// objects were read or copied from, `source`) or ROOT's, and not made
    /// here from a type. A type's objects carry its descriptions too, in
    /// a set that says it was made.
    fn is_read(
        &self,
        old: Option<&Arc<StreamerSet>>,
        source: Option<&StreamerSet>,
        info: &Arc<StreamerInfo>,
    ) -> bool {
        let old = old.map(AsRef::as_ref);
        let sources = self.sources.iter().map(AsRef::as_ref);
        let mut sets = old.into_iter().chain(source).chain(sources);
        streamer::builtin().holds(info) || sets.any(|set| !set.is_made() && set.holds(info))
    }

    /// The classes of which a description was made here, among all those
    /// of the file and `more`: [`check_made`](Self::check_made) has nothing
    /// to say of the others.
    fn made_here<'s>(
        &'s self,
        old: Option<&'s Arc<StreamerSet>>,
        more: &'s [Arc<StreamerInfo>],
        read: &dyn Fn(&Arc<StreamerInfo>) -> bool,
    ) -> HashSet<&'s str> {
        let old = old.into_iter().flat_map(|set| set.iter());
        old.chain(&self.infos)
            .chain(&self.records)
            .chain(more)
            .filter(|i| !read(i))
            .map(|i| i.class_name())
            .collect()
    }

    /// The layouts this file has of the version of a class each of `infos`
    /// is of. All are gone over once, not once for each of `infos`: a file
    /// read may describe a class thousands of times.
    fn known<'s>(
        &'s self,
        old: Option<&'s Arc<StreamerSet>>,
        infos: impl IntoIterator<Item = &'s Arc<StreamerInfo>>,
    ) -> HashMap<(&'s str, i32), Known<'s>> {
        let mut out: HashMap<_, _> =
            (infos.into_iter().map(|i| (version_of(i), Known::default()))).collect();
        let said = identities(&self.said);
        for info in old
            .into_iter()
            .flat_map(|set| set.iter())
            .chain(&self.infos)
        {
            let Some(known) = out.get_mut(&version_of(info)) else {
                continue;
            };
            known.all.add(info);
            // Whether every object of it here says the checksum of its
            // layout: those written here, or, of the file as it was, if it
            // has another layout at that version already (as ROOT writes
            // them).
            let says = match old {
                Some(old) if old.holds(info) => {
                    info.class_version() <= 1 && old.has_other_layout(info)
                }
                _ => said.contains(&identity(info)),
            };
            if !says {
                known.silent.add(info);
            }
        }
        out
    }

    /// Refuses a description made here (not read from a file) that ROOT
    /// would take for another layout of its class: one at the version of a
    /// class of ROOT's own that lays it out otherwise, and one that has as
    /// its own member what another description of its class, at any version,
    /// has in a base it does not derive from: in this file (as it was,
    /// written, copied or in an `RNTuple` here, or `more`, written with
    /// it), or ROOT's. The reverse is refused too: a description made here
    /// with a base whose members another of its class, read from a file,
    /// has as its own. A description made here earlier is refused the same
    /// ways when `info` is read from a file. Descriptions read from files
    /// are ROOT's own layouts, and are written as they are.
    fn check_made(
        &self,
        old: Option<&Arc<StreamerSet>>,
        more: &[Arc<StreamerInfo>],
        info: &Arc<StreamerInfo>,
        read: &dyn Fn(&Arc<StreamerInfo>) -> bool,
    ) -> Result<()> {
        let builtin = streamer::builtin();
        let made = !read(info);
        let file = || {
            let old = old.into_iter().flat_map(|set| set.iter());
            old.chain(&self.infos).chain(&self.records).chain(more)
        };
        let of_class =
            |i: &&Arc<StreamerInfo>| i.class_name() == info.class_name() && !Arc::ptr_eq(i, info);
        // Those of the file to compare with: all for one made here, else
        // those made here.
        let mut known = file()
            .filter(of_class)
            .filter(|k| made || !read(k))
            .peekable();
        if known.peek().is_none() && !made {
            return Ok(());
        }
        // The descriptions of each class, gathered once: a file read may
        // describe thousands of classes, and `known` be thousands long.
        let mut by_class: HashMap<&str, Vec<&Arc<StreamerInfo>>> = HashMap::new();
        for i in file().chain(builtin.iter()) {
            by_class.entry(i.class_name()).or_default().push(i);
        }
        // The members of a class and of its bases, of each class asked of
        // once.
        let members = core::cell::RefCell::new(HashMap::<String, HashSet<&str>>::new());
        let in_class = |class: &str, member: &str| {
            if let Some(names) = members.borrow().get(class) {
                return names.contains(member);
            }
            let mut names = HashSet::new();
            // Each class once: bases of damaged files may loop.
            let mut seen: HashSet<&str> = HashSet::new();
            let mut todo = vec![class];
            while let Some(class) = todo.pop() {
                if !seen.insert(class) {
                    continue;
                }
                let infos = by_class.get(class).map_or(&[][..], Vec::as_slice);
                for el in infos.iter().flat_map(|i| i.elements()) {
                    if el.is_base() {
                        todo.push(el.name());
                    } else {
                        names.insert(el.name());
                    }
                }
            }
            let found = names.contains(member);
            members.borrow_mut().insert(class.to_owned(), names);
            found
        };
        // One of the two is made here; the other is made too, or read.
        for known in known {
            for (flat, based) in [(info, known), (known, info)] {
                if let Some((member, base)) = flat.base_as_members(based, &in_class) {
                    return Err(if read(flat) {
                        class::members_as_base(based, member, base, flat)
                    } else {
                        class::base_as_members(flat, member, base, based, false)
                    });
                }
            }
        }
        if !made {
            return Ok(());
        }
        for roots in builtin.iter().filter(of_class) {
            if let Some((member, base)) = info.base_as_members(roots, &in_class) {
                return Err(class::base_as_members(info, member, base, roots, true));
            }
        }
        // A class of ROOT's own at its version: ROOT reads it in its layout.
        // Its members' classes are ROOT's, or of the file.
        let described = |name: &str| by_class.contains_key(name);
        let roots = builtin.get(info.class_name(), info.class_version());
        if let Some(roots) = roots.filter(|r| !r.is_laid_out_as(info, &described)) {
            return Err(class::not_roots_layout(roots, info, &described));
        }
        Ok(())
    }

    /// Refuses descriptions of the records of an `RNTuple` that ROOT would
    /// take for other layouts of their classes: see [`Self::check_made`].
    /// The `RNTuple` is read by its own fields, but they are written for
    /// keys and trees.
    pub(crate) fn check_records(&self, infos: &[Arc<StreamerInfo>]) -> Result<()> {
        let old = self.old_infos()?;
        let read = |i: &Arc<StreamerInfo>| self.is_read(old.as_ref(), None, i);
        let made = self.made_here(old.as_ref(), infos, &read);
        for info in infos.iter().filter(|i| made.contains(i.class_name())) {
            self.check_made(old.as_ref(), infos, info, &read)?;
        }
        Ok(())
    }

    /// Refuses to copy records described by `set`, of which one is of a
    /// version of a class that the file describes otherwise. What is copied
    /// is not looked into: its description is the same, to the checksum.
    /// Records of a file that has two layouts of a class at version 1 or
    /// less say which (they are read by it): they are copied beside a
    /// layout of this file whose objects say theirs too.
    pub(super) fn check_copied(&self, set: &StreamerSet) -> Result<()> {
        let old = self.old_infos()?;
        let read = |i: &Arc<StreamerInfo>| self.is_read(old.as_ref(), Some(set), i);
        // What is copied is compared with descriptions made here, if any.
        let theirs: Vec<Arc<StreamerInfo>> = set.iter().cloned().collect();
        let made = self.made_here(old.as_ref(), &[], &read);
        let alike = |a: &StreamerInfo, b: &StreamerInfo| {
            a.checksum() == b.checksum() || is_same_anchor(a, b)
        };
        let known = self.known(old.as_ref(), &theirs);
        for info in &theirs {
            if made.contains(info.class_name()) {
                self.check_made(old.as_ref(), &theirs, info, &read)?;
            }
            let theirs_say = info.class_version() <= 1 && set.has_other_layout(info);
            let differs = |ours: &Layouts<'_>| ours.each.iter().any(|i| !alike(i, info));
            if !known.get(&version_of(info)).is_some_and(|known| {
                differs(if theirs_say {
                    &known.silent
                } else {
                    &known.all
                })
            }) {
                continue;
            }
            return Err(Error::unsupported(format!(
                "class {} version {} is described otherwise here already, or a base of it \
                 is: what is copied keeps its bytes, so it is not copied; read it, and write \
                 it again",
                info.class_name(),
                info.class_version()
            )));
        }
        Ok(())
    }

    /// Registers the descriptions of the records of an `RNTuple`, which
    /// describes its fields itself: for ROOT, unless the file has others of
    /// these versions.
    pub(crate) fn register_records(&mut self, infos: &[Arc<StreamerInfo>]) {
        self.records.extend(infos.iter().cloned());
    }

    /// Registers the descriptions of classes written, for the
    /// `StreamerInfo` record. Their objects may say only their version.
    pub(crate) fn register_infos(&mut self, infos: &[Arc<StreamerInfo>]) {
        let written = identities(infos);
        self.said.retain(|s| !written.contains(&identity(s)));
        for i in infos {
            self.classes.add(i.class_name());
        }
        let mut there = identities(&self.infos);
        let new: Vec<_> = (infos.iter().filter(|i| there.insert(identity(i))))
            .cloned()
            .collect();
        self.infos.extend(new);
    }

    /// The file's compression.
    pub(crate) fn compression_setting_value(&self) -> Compression {
        self.options.compression
    }

    /// Appends an `RBlob` record: a large key, cycle 1, no name,
    /// holding `stored` as is, with `ObjLen` = `obj_len`. Returns where
    /// `stored` starts.
    pub(crate) fn append_blob(&mut self, dir: usize, stored: &[u8], obj_len: u32) -> Result<u64> {
        let data_len =
            u32::try_from(stored.len()).map_err(|_| Error::limit_exceeded("blob too large"))?;
        let key = KeyHeader::for_record(
            KeyForm::AlwaysLarge,
            self.end,
            self.dirs[dir].record.seek_dir,
            "RBlob",
            "",
            "",
            obj_len,
            data_len,
            1,
            self.now(),
        )?;
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        let at = self.end.get() + u64::from(key.key_len);
        w.write_bytes(stored);
        self.write_at_end(&w.into_inner(), key.nbytes)?;
        Ok(at)
    }

    /// Appends the blob of an `RNTuple`, of keys of at most `max_key`
    /// bytes: in one, or in several (`RNTupleFileWriter::WriteBlob`): the
    /// others first, then the first, with where they are at its end. Where
    /// its data starts.
    pub(crate) fn append_chunked(
        &mut self,
        dir: usize,
        blob: &[u8],
        obj_len: u32,
        max_key: u64,
    ) -> Result<u64> {
        let nbytes = blob.len() as u64;
        let Some(n) = crate::ntuple::format::chunks(nbytes, max_key)? else {
            return self.append_blob(dir, blob, obj_len);
        };
        let max = usize::try_from(max_key).map_err(|_| Error::limit_exceeded("key size"))?;
        let tail = usize::try_from((n - 1) * 8).map_err(|_| Error::limit_exceeded("key size"))?;
        let (first, rest) = blob.split_at(max - tail);
        let mut head = Vec::with_capacity(max);
        head.extend_from_slice(first);
        for chunk in rest.chunks(max) {
            let len = u32::try_from(chunk.len()).map_err(|_| Error::limit_exceeded("key size"))?;
            let at = self.append_blob(dir, chunk, len)?;
            head.extend_from_slice(&at.to_le_bytes());
        }
        let len = u32::try_from(max).map_err(|_| Error::limit_exceeded("key size"))?;
        self.append_blob(dir, &head, len)
    }

    /// Appends an `RNTuple` envelope as an `RBlob`, compressed (whatever
    /// its size, as ROOT does) when that makes it smaller, in keys of at
    /// most `max_key` bytes.
    pub(crate) fn append_envelope(
        &mut self,
        dir: usize,
        envelope: &[u8],
        max_key: u64,
    ) -> Result<EnvelopeRecord> {
        let stored = compress::compress_basket(self.options.compression, envelope)?;
        let stored = stored.as_deref().unwrap_or(envelope);
        let len = u32::try_from(envelope.len())
            .map_err(|_| Error::limit_exceeded("envelope too large"))?;
        let offset = self.append_chunked(dir, stored, len, max_key)?;
        Ok(EnvelopeRecord {
            offset,
            nbytes: stored.len() as u64,
            len: u64::from(len),
        })
    }

    /// Writes an `RNTuple`'s anchor (`ROOT::RNTuple`, already encoded)
    /// into a directory under `name`.
    pub(crate) fn put_anchor(&mut self, dir: usize, name: &str, anchor: &[u8]) -> Result<()> {
        let class = "ROOT::RNTuple";
        self.classes.add(class);
        let cycle = self.next_cycle(dir, name)?;
        let key = self.append_record(dir, class, name, "", anchor, Compression::NONE, cycle)?;
        self.dirs[dir].list(key);
        self.dirs[dir].dirty = true;
        Ok(())
    }

    /// Writes the anchor of an attribute set named `name`, as ROOT does: a
    /// `ROOT::RNTuple` record of directory `dir` that no key list names.
    /// Where its object starts, and its size.
    pub(crate) fn append_attribute_anchor(
        &mut self,
        dir: usize,
        name: &str,
        anchor: &[u8],
    ) -> Result<(u64, u64)> {
        let key =
            self.append_record(dir, "ROOT::RNTuple", name, "", anchor, Compression::NONE, 1)?;
        let data = key.nbytes.saturating_sub(u32::from(key.key_len));
        Ok((key.seek_key.get() + u64::from(key.key_len), u64::from(data)))
    }

    pub(super) fn next_cycle(&self, dir: usize, name: &str) -> Result<i16> {
        cycle_after(self.find_key(dir, name))
    }

    /// Writes a basket [`PreparedBasket::new`] made at the end of the file:
    /// a large key with the basket header, then its object.
    pub(crate) fn place_basket(
        &mut self,
        (dir, branch, tree): (usize, &str, &str),
        prepared: &PreparedBasket<'_>,
        (nev_buf, nev_buf_size): (i32, i32),
    ) -> Result<BasketRecord> {
        let too_large = || Error::limit_exceeded("basket too large");
        let PreparedBasket {
            large,
            io_bits,
            key_len,
            obj_len,
            last,
            ..
        } = *prepared;
        let stored = prepared.stored();
        let data_len = u32::try_from(stored.len()).map_err(|_| too_large())?;
        // What a basket holds counts from its key's start: a short key
        // cannot grow past 2 GiB.
        if !large && self.end.is_large() {
            return Err(Error::limit_exceeded(format!(
                "a basket of branch `{branch}` has a short key, and cannot be written past 2 GiB"
            )));
        }
        let form = if large {
            KeyForm::AlwaysLarge
        } else {
            KeyForm::ByPosition
        };
        let mut key = KeyHeader::for_record(
            form,
            self.end,
            self.dirs[dir].record.seek_dir,
            "TBasket",
            branch,
            tree,
            obj_len,
            data_len,
            0,
            self.now(),
        )?;
        key.key_len = key_len;
        key.nbytes = u32::from(key_len)
            .checked_add(data_len)
            .ok_or_else(too_large)?;
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        w.write_i16(3);
        w.write_i32(BASKET_SIZE);
        match io_bits {
            // A negative size announces the features.
            Some(bits) if bits != 0 => {
                w.write_i32(nev_buf_size.checked_neg().ok_or_else(too_large)?);
                w.write_u8(bits);
            }
            _ => w.write_i32(nev_buf_size),
        }
        w.write_i32(nev_buf);
        w.write_i32(last);
        // ROOT's flag of a basket's header: 80 for offsets made from counts.
        w.write_u8(if matches!(io_bits, Some(bits) if bits != 0) {
            80
        } else {
            0
        });
        // Of no feature, the byte is padding at the key's end.
        if io_bits == Some(0) {
            w.write_u8(0);
        }
        debug_assert_eq!(w.len(), usize::from(key_len), "basket key length");
        w.write_bytes(stored);
        let seek = self.end;
        self.write_at_end(&w.into_inner(), key.nbytes)?;
        Ok(BasketRecord {
            seek: seek.get(),
            key_len,
            obj_len,
            nbytes: key.nbytes,
        })
    }

    pub(crate) fn put_dyn(&mut self, dir: usize, name: &str, object: &DynObject) -> Result<()> {
        self.put_encoded(dir, name, object, None)
    }

    /// [`put_dyn`](Self::put_dyn); with `again`, of a tree written again, that
    /// has the numbers the processes of its references have in this file, and
    /// whose undecoded parts have these pointers.
    pub(super) fn put_encoded(
        &mut self,
        dir: usize,
        name: &str,
        object: &DynObject,
        again: Option<&used::Pointers>,
    ) -> Result<()> {
        check_name(name)?;
        self.check_dir(dir)?;
        self.check_open(dir, name)?;
        // A directory would be out of reach behind an object of its name.
        let newest = self.find_key(dir, name);
        if newest.is_some_and(KeyHeader::is_directory) {
            return Err(Error::already_exists(format!(
                "`{}` is there already, a directory",
                self.path(dir, name)
            )));
        }
        let cycle = cycle_after(newest)?;
        let class = object.class();
        let title = object.get("fTitle").and_then(Value::as_str);
        let title = title.unwrap_or_else(|| title_of_class(class));
        let key_len = KeyHeader::encoded_len(class, name, title, self.end.is_large());
        let key_len = u32::try_from(key_len)
            .map_err(|_| Error::limit_exceeded("a name, a title and a class too long for a key"))?;
        let encoded = self.encode_dyn(dir, name, object, (key_len, again))?;
        let compression = self.options.compression;
        let key = self.append_record(dir, class, name, title, &encoded, compression, cycle)?;
        self.dirs[dir].list(key);
        self.dirs[dir].dirty = true;
        Ok(())
    }

    /// Writes an object of the caller's: [`put_dyn`](Self::put_dyn), but a
    /// tree read from the file being updated, or a list with one, comes
    /// without its baskets, and the update notes which it goes on using.
    pub(crate) fn put_object(&mut self, dir: usize, name: &str, object: &DynObject) -> Result<()> {
        self.put_dyn(dir, name, object)?;
        let at = self.find_key(dir, name).map(|k| k.seek_key);
        if let (Some(u), Some(at)) = (self.update.as_mut(), at) {
            let baskets = match object.class() {
                "ROOT::RNTuple" => None,
                _ => used::baskets_in(object, None).ok(),
            };
            if baskets.as_ref().is_none_or(|b| !b.is_empty()) {
                u.put_as_objects.push((at, baskets));
            }
        }
        Ok(())
    }

    /// Encodes `object`, the object of a key `key_len` bytes long to be
    /// named `name` in directory `dir`, and takes the class descriptions
    /// it uses; `again` as in [`put_encoded`](Self::put_encoded).
    pub(crate) fn encode_dyn(
        &mut self,
        dir: usize,
        name: &str,
        object: &DynObject,
        (key_len, again): (u32, Option<&used::Pointers>),
    ) -> Result<Vec<u8>> {
        let (bytes, used) = self.encoded(dir, name, object, (key_len, again))?;
        // Those whose every object here says its layout.
        let silent = identities(&used.unsaid);
        let (there, said) = (identities(&self.infos), identities(&self.said));
        let said: Vec<Arc<StreamerInfo>> = (used.infos.iter())
            .filter(|i| {
                let i = identity(i);
                !silent.contains(&i) && (!there.contains(&i) || said.contains(&i))
            })
            .cloned()
            .collect();
        for c in &used.classes {
            self.classes.add(c);
        }
        self.register_infos(&used.infos);
        self.said.extend(said);
        if let Some(s) = used.source
            && !self.sources.iter().any(|t| Arc::ptr_eq(&s, t))
        {
            self.sources.push(s);
        }
        Ok(bytes)
    }

    /// The same, but nothing is taken: whether `object` can be written.
    pub(crate) fn check_dyn(&self, dir: usize, name: &str, object: &DynObject) -> Result<()> {
        self.encoded(dir, name, object, (0, None)).map(drop)
    }

    fn encoded(
        &self,
        dir: usize,
        name: &str,
        object: &DynObject,
        (key_len, again): (u32, Option<&used::Pointers>),
    ) -> Result<(Vec<u8>, streamer::Used)> {
        let mut w = WBuffer::with_origin(key_len);
        let mut encoder = Encoder::new(streamer::builtin())
            .deep(self.options.deep)
            .keeping_references(again.is_some());
        encoder
            .top(&mut w, object)
            .map_err(|e| e.with_context(Context::Key(self.path(dir, name))))?;
        let used = encoder.into_used();
        self.check_infos(&used.infos, false, Some(&used))
            .map_err(|e| e.with_context(Context::Key(self.path(dir, name))))?;
        let bytes = w.into_inner();
        if let Some(pointers) = again {
            pointers
                .check(&bytes, key_len)
                .map_err(|e| e.with_context(Context::Key(self.path(dir, name))))?;
        }
        Ok((bytes, used))
    }

    /// Writes a record and returns its key: at the end of the file or, in
    /// an update, in space the file lists as free.
    #[expect(clippy::too_many_arguments, reason = "a key's fields")]
    fn append_record(
        &mut self,
        dir: usize,
        class: &str,
        name: &str,
        title: &str,
        object: &[u8],
        compression: Compression,
        cycle: i16,
    ) -> Result<KeyHeader> {
        self.write_record(
            dir,
            class,
            name,
            title,
            object,
            compression,
            cycle,
            Place::Anywhere,
        )
    }

    /// Writes a record at `place` and returns its key.
    #[expect(clippy::too_many_arguments, reason = "a key's fields")]
    fn write_record(
        &mut self,
        dir: usize,
        class: &str,
        name: &str,
        title: &str,
        object: &[u8],
        compression: Compression,
        cycle: i16,
        place: Place,
    ) -> Result<KeyHeader> {
        let stored = compress::compress(compression, object)?;
        let data = stored.as_deref().unwrap_or(object);
        let obj_len =
            u32::try_from(object.len()).map_err(|_| Error::limit_exceeded("object too large"))?;
        let data_len =
            u32::try_from(data.len()).map_err(|_| Error::limit_exceeded("object too large"))?;
        // A record in free space has a key of the form its callers
        // counted on, that of the end of the file.
        let large = self.end.is_large();
        let hole = match (place, self.update.as_mut()) {
            (Place::Anywhere, Some(u)) => {
                u32::try_from(KeyHeader::encoded_len(class, name, title, large))
                    .ok()
                    .and_then(|key_len| key_len.checked_add(data_len))
                    .and_then(|nbytes| u.take_free(nbytes, large))
            }
            _ => None,
        };
        let key = KeyHeader::for_record(
            KeyForm::ByPosition,
            hole.map_or(self.end, |(at, _)| at),
            self.dirs[dir].record.seek_dir,
            class,
            name,
            title,
            obj_len,
            data_len,
            cycle,
            self.now(),
        )?;
        let mut w = WBuffer::new();
        key.encode(&mut w)?;
        w.write_bytes(data);
        match hole {
            None => self.write_at_end(&w.into_inner(), key.nbytes)?,
            Some((at, rest)) => {
                self.write_out(at, &w.into_inner())?;
                // What is left of the segment is a gap again.
                if let (Ok(rest), Some(after)) =
                    (i32::try_from(rest), at.checked_add(u64::from(key.nbytes)))
                    && rest > 0
                {
                    self.write_out(after, &(-rest).to_be_bytes())?;
                }
            }
        }
        Ok(key)
    }

    /// Writes a directory's key list (if it has keys) and returns where it
    /// is and its size; `(0, 0)` for an empty directory, as ROOT writes it.
    fn write_key_list(&mut self, dir: usize, pdir: FileOffset) -> Result<(FileOffset, u32)> {
        let d = &self.dirs[dir];
        if d.keys.is_empty() && d.parent.is_some() {
            return Ok((FileOffset::new(0), 0));
        }
        let mut w = WBuffer::new();
        encode_key_list(&d.keys, &mut w)?;
        let (class, name, title) = if d.parent.is_some() {
            (DIRECTORY_CLASS, d.name.clone(), d.title.clone())
        } else {
            ("TFile", self.name.clone(), self.options.title.clone())
        };
        let mut key = self.append_record(
            dir,
            class,
            &name,
            &title,
            &w.into_inner(),
            Compression::NONE,
            1,
        )?;
        if key.seek_pdir != pdir {
            // A directory moved by an update: its list names the new place.
            key.seek_pdir = pdir;
            let mut w = WBuffer::new();
            key.encode(&mut w)?;
            self.write_out(key.seek_key, &w.into_inner())?;
        }
        Ok((key.seek_key, key.nbytes))
    }

    /// The class descriptions this session's objects need, with what they
    /// depend on.
    fn needed_infos(&self) -> Vec<Arc<StreamerInfo>> {
        let mut sets: Vec<&StreamerSet> = self.sources.iter().map(AsRef::as_ref).collect();
        sets.push(streamer::builtin());
        let (mut infos, mut classes) = (self.infos.clone(), self.classes.clone());
        for record in &self.records {
            if !infos.iter().any(|i| i.is_same_version(record)) {
                infos.push(Arc::clone(record));
            }
            classes.add(record.class_name());
        }
        streamer::closure(&infos, &sets, &classes.order)
    }

    /// The error for writers dropped before `finish`, if any were.
    fn unfinished(&self) -> Option<Error> {
        let names: Vec<String> = self
            .dropped
            .iter()
            .map(|(d, n)| format!("`{}`", self.path(*d, n)))
            .collect();
        let (first, rest) = names.split_first()?;
        let (whose, those) = if rest.is_empty() {
            (format!("the writer of {first} was"), "it is")
        } else {
            (
                format!("the writers of {} were", names.join(", ")),
                "they are",
            )
        };
        let outcome = if self.update.is_some() {
            "the update was not committed"
        } else if self.replacement.is_some() {
            "the new file was not finished"
        } else {
            "the file was left not closed (`File::open` recovers what was finished)"
        };
        let (dir, name) = self.dropped.first()?;
        Some(
            Error::invalid_input(format!(
                "{whose} dropped before `finish`, so {those} not in the file, and {outcome}; call \
                 `finish` on every writer before finishing the file"
            ))
            .naming(Context::Key(self.path(*dir, name))),
        )
    }

    /// The error `e` that ends the writing, after aborting it: with the
    /// error of aborting it, if that fails too.
    pub(crate) fn aborted(&mut self, e: Error) -> Error {
        let e = match &self.replacement {
            Some(new) => e.hinting(new.kept()),
            None => e,
        };
        match self.abort() {
            Ok(()) => e,
            Err(undo) => e.and(&undo),
        }
    }

    /// Ends the writing without completing the file: an update is undone
    /// (its copy removed, or the file given its size back); a new file
    /// is left as it is, "not closed", or removed with `replace_on_finish`.
    /// Then the sink is closed, if it was not: a sink that holds the file
    /// open on a server lets it go.
    ///
    /// # Errors
    ///
    /// `Io` if an update cannot be undone, the new file of
    /// `replace_on_finish` cannot be removed, or the sink cannot be closed;
    /// both, the undoing first, if neither can.
    pub(crate) fn abort(&mut self) -> Result<()> {
        let undone = match (self.update.as_mut(), self.replacement.take()) {
            (Some(u), _) => u.abort(self.sink.as_mut()),
            (None, Some(new)) => new.abort(),
            (None, None) => Ok(()),
        };
        // Both errors are of this file: it is named once, after both.
        let closed = self.close_unnamed().map_err(Error::from);
        let aborted = match (undone, closed) {
            (Ok(()), closed) => closed,
            (Err(undo), Ok(())) => Err(undo),
            (Err(undo), Err(close)) => Err(undo.and(&close)),
        };
        aborted.map_err(|e| match &self.file {
            Some(file) => e.with_context(file.clone()),
            None => e,
        })
    }

    /// Closes the sink (`WriteAt::close`), once: a second call does
    /// nothing.
    ///
    /// # Errors
    ///
    /// The sink's error closing, naming the file.
    pub(crate) fn close_sink(&mut self) -> Result<()> {
        let closed = self.close_unnamed();
        self.named(closed)
    }

    /// [`close_sink`](Self::close_sink), its error not naming the file.
    fn close_unnamed(&mut self) -> std::io::Result<()> {
        if std::mem::replace(&mut self.sink_closed, true) {
            return Ok(());
        }
        self.sink.close()
    }

    /// Writes the bookkeeping records and the final header, then syncs; in
    /// update mode, commits the update.
    ///
    /// For a new file the order is ROOT's: `StreamerInfo`, key lists
    /// and directory records, free list, header.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink. On error the writing is aborted: a new
    /// file stays marked "not closed" (or is removed, with
    /// `replace_on_finish`), an update is undone, and the sink is closed.
    ///
    /// `InvalidInput` if a writer was dropped before `finish`: the file is
    /// then neither completed nor synced (a new file stays "not closed",
    /// an update is undone), with the error of aborting it, if any.
    pub(crate) fn close(self) -> Result<()> {
        self.close_reported().map(drop)
    }

    /// As [`close`](Self::close), with what an update kept.
    pub(crate) fn close_reported(mut self) -> Result<Option<Diagnostic>> {
        if let Some(e) = self.unfinished() {
            return Err(self.aborted(e));
        }
        if self.update.is_some() {
            return update::commit(self);
        }
        let completed = self
            .complete()
            .and_then(|()| self.replacement.take().map_or(Ok(()), Replacement::commit));
        match completed {
            Ok(()) => Ok(None),
            Err(e) => Err(self.aborted(e)),
        }
    }

    /// Writes the bookkeeping records and the final header of a new file,
    /// then syncs and closes the sink.
    fn complete(&mut self) -> Result<()> {
        // StreamerInfo: the descriptions of every class written, and of
        // what they depend on.
        let (info_class, info_name, info_title) = ("TList", "StreamerInfo", "Doubly linked list");
        let info = if self.classes.order.is_empty() {
            empty_tlist()?
        } else {
            let origin =
                KeyHeader::encoded_len(info_class, info_name, info_title, self.end.is_large());
            let infos = self.needed_infos();
            let infos: Vec<&StreamerInfo> = infos.iter().map(AsRef::as_ref).collect();
            streamer::encode_list(
                &infos,
                u32::try_from(origin).map_err(|_| {
                    Error::limit_exceeded("a name, a title and a class too long for a key")
                })?,
            )?
        };
        let compression = self.options.compression;
        let info_key =
            self.append_record(0, info_class, info_name, info_title, &info, compression, 1)?;

        // Key lists, then directory records, rewritten in place.
        for dir in (0..self.dirs.len())
            .filter(|&d| !self.dirs[d].gone)
            .collect::<Vec<_>>()
        {
            let pdir = self.dirs[dir].record.seek_dir;
            let (seek, nbytes) = self.write_key_list(dir, pdir)?;
            let now = self.now();
            let d = &mut self.dirs[dir];
            d.record.seek_keys = seek;
            d.record.nbytes_keys = nbytes;
            d.record.modified = now;
            let mut w = WBuffer::new();
            d.record.encode(&mut w)?;
            let at = d.record_at()?;
            self.write_out(at, &w.into_inner())?;
        }

        // Free list: one segment from the end of the file to kStartBigFile.
        let (seek_free, nbytes_free, nfree) = self.write_free_list(&[])?;
        let header = self.header(
            seek_free,
            nbytes_free,
            info_key.seek_key,
            info_key.nbytes,
            nfree,
        )?;
        self.write_out(FileOffset::new(0), &header)?;
        let flushed = self.sink.flush();
        self.named(flushed)?;
        match self.sink.sync() {
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {}
            synced => self.named(synced)?,
        }
        self.close_sink()
    }

    /// Writes the free list at the end of the file: `segments`, then one
    /// from the end of the file (the free list included) to
    /// `kStartBigFile`. Returns where it is, its size and the segment
    /// count.
    fn write_free_list(&mut self, segments: &[FreeSegment]) -> Result<(FileOffset, u32, u32)> {
        let seek_free = self.end;
        let (name, title) = (self.name.clone(), self.options.title.clone());
        let tail = |first: FileOffset| FreeSegment {
            first,
            last: FileOffset::START_BIG_FILE.max(first),
        };
        let mut all = segments.to_vec();
        all.push(tail(seek_free));
        let key_len = KeyHeader::encoded_len("TFile", &name, &title, seek_free.is_large());
        let free_end = seek_free
            .checked_add(
                u64::try_from(key_len + free_list_len(&all))
                    .map_err(|_| Error::limit_exceeded("free list too large"))?,
            )
            .ok_or_else(|| Error::limit_exceeded("free list too large"))?;
        let last = all.len() - 1;
        all[last] = tail(free_end);
        let mut w = WBuffer::new();
        encode_free_list(&all, &mut w)?;
        let key = self.write_record(
            0,
            "TFile",
            &name,
            &title,
            &w.into_inner(),
            Compression::NONE,
            1,
            Place::End,
        )?;
        debug_assert_eq!(self.end, free_end, "free-list fixed point");
        Ok((
            key.seek_key,
            key.nbytes,
            u32::try_from(all.len()).map_err(|_| Error::limit_exceeded("free list too large"))?,
        ))
    }
}

/// An empty `TList`: byte count + version 5, `TObject`, name, `nobjects = 0`.
fn empty_tlist() -> Result<Vec<u8>> {
    let mut w = WBuffer::new();
    w.object(5, |w| {
        w.write_i16(1); // TObject version
        w.write_u32(0); // fUniqueID
        w.write_u32(0x0300_0000); // fBits: kIsOnHeap | kNotDeleted
        w.write_string("")?; // fName
        w.write_i32(0); // nobjects
        Ok(())
    })?;
    Ok(w.into_inner())
}

/// Whether two descriptions are of the `RNTuple` anchor, `ROOT::RNTuple`, and
/// of the same bytes. ROOT names its 64-bit members `unsigned long` on Linux
/// and `unsigned long long` on macOS, so the checksums differ where the
/// anchors do not.
fn is_same_anchor(a: &StreamerInfo, b: &StreamerInfo) -> bool {
    a.class_name() == "ROOT::RNTuple" && a.is_same_version(b) && a.is_laid_out_as(b, &|_| true)
}

/// The version of a class a description is of.
fn version_of(info: &StreamerInfo) -> (&str, i32) {
    (info.class_name(), info.class_version())
}

/// What tells a description from the others: its class, its version and
/// its checksum.
fn identity(info: &StreamerInfo) -> (&str, i32, u32) {
    (info.class_name(), info.class_version(), info.checksum())
}

fn identities(infos: &[Arc<StreamerInfo>]) -> HashSet<(&str, i32, u32)> {
    infos.iter().map(|i| identity(i)).collect()
}

/// The classes of the objects written, each once, in the order they were
/// first written.
#[derive(Clone, Default)]
struct Classes {
    order: Vec<String>,
    seen: HashSet<String>,
}

impl Classes {
    fn add(&mut self, class: &str) {
        if !self.seen.contains(class) {
            self.seen.insert(class.to_owned());
            self.order.push(class.to_owned());
        }
    }
}

/// The layouts a file has of a version of a class.
#[derive(Default)]
struct Known<'a> {
    all: Layouts<'a>,
    /// Of those of which an object in the file does not say its checksum.
    silent: Layouts<'a>,
}

/// Descriptions of a version of a class, one of each checksum and layout:
/// a file read may describe a class thousands of times, the same way. Each
/// is compared with what is written; one of the same checksum and
/// [`layout_key`](StreamerInfo::layout_key) as another would be compared
/// the same way.
#[derive(Default)]
struct Layouts<'a> {
    seen: HashSet<(u32, streamer::LayoutKey<'a>)>,
    each: Vec<&'a Arc<StreamerInfo>>,
}

impl<'a> Layouts<'a> {
    fn add(&mut self, info: &'a Arc<StreamerInfo>) {
        if self.seen.insert((info.checksum(), info.layout_key())) {
            self.each.push(info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, cycle: i16) -> KeyHeader {
        let at = FileOffset::new(100);
        KeyHeader::for_record(
            KeyForm::ByPosition,
            at,
            at,
            "TNamed",
            name,
            "",
            0,
            0,
            cycle,
            Datime::REPRODUCIBLE,
        )
        .expect("key")
    }

    /// An object that holds objects of thousands of layouts of a class, as
    /// a file may describe, is written in a time that grows as their
    /// number: 2000 took 1 s, and 11 s the second time, in a release build,
    /// eight times as long for twice as many (Apple M4 Pro, 2026-12-14).
    #[test]
    fn many_layouts_of_a_class_are_written_in_time() {
        use crate::streamer::StreamerElement;
        let infos: Vec<Arc<StreamerInfo>> = (0..3000_u32)
            .map(|i| {
                let scalar = |bit: u32| match i >> (2 * bit) & 3 {
                    0 => streamer::Scalar::I32,
                    1 => streamer::Scalar::F32,
                    2 => streamer::Scalar::F64,
                    _ => streamer::Scalar::I16,
                };
                let members = (0..7)
                    .map(|bit| StreamerElement::new_scalar(&format!("f{bit}"), scalar(bit)))
                    .collect();
                Arc::new(StreamerInfo::new_class(9, "T", 1, members, |_, _| None))
            })
            .collect();
        let objects = infos.iter().map(|info| {
            let mut object = DynObject::new("T");
            object.set_layout_checksum(info.checksum());
            Value::Object(Box::new(object))
        });
        let mut list = DynObject::new("TList").with("fObjects", Value::List(objects.collect()));
        list.set_source(Arc::new(StreamerSet::from_arcs(infos)));
        let path = std::env::temp_dir().join(format!("rhizoid-many-{}.root", std::process::id()));
        let start = std::time::Instant::now();
        let f = FileWriter::create(&path).expect("create");
        for name in ["one", "two", "three"] {
            f.put(name, &list).expect(name);
        }
        f.finish().expect("finish");
        let took = start.elapsed();
        std::fs::remove_file(&path).ok();
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    }

    /// Every layout of a version of a class is kept to be compared with,
    /// even one laid out alike another kept: "laid out alike" does not
    /// chain. In a tree, `longlong`, of no class, is an enum, stored as an
    /// `int`, and spelled as `long long` but for a space; `int` is not a
    /// `long long`. Descriptions of the same checksum and layout are kept
    /// once.
    #[test]
    fn layouts_are_kept_though_alike_does_not_chain() {
        use crate::streamer::StreamerElement;
        let of = |t: &str| {
            let member = StreamerElement::new_stl("v", t, 24, (1, 3));
            Arc::new(StreamerInfo::new_class(9, "T", 1, vec![member], |_, _| {
                None
            }))
        };
        let (enums, longs, ints) = (
            of("vector<longlong>"),
            of("vector<long long>"),
            of("vector<int>"),
        );
        let alike = |a: &StreamerInfo, b: &StreamerInfo| a.is_laid_out_as(b, &|_| false);
        assert!(alike(&enums, &longs) && alike(&ints, &enums));
        assert!(!alike(&ints, &longs));
        let again = of("vector<longlong>");
        let mut layouts = Layouts::default();
        for info in [&enums, &longs, &enums, &again] {
            layouts.add(info);
        }
        assert_eq!(layouts.each.len(), 2);
        let first = layouts.each.iter().find(|i| !alike(i, &ints));
        assert!(first.is_some_and(|i| Arc::ptr_eq(i, &longs)));
        // Another checksum of the same layout is another description.
        let other = Arc::new(StreamerInfo::new_class(
            9,
            "T",
            1,
            vec![StreamerElement::new_stl(
                "w",
                "vector<longlong>",
                24,
                (1, 3),
            )],
            |_, _| None,
        ));
        assert_ne!(other.checksum(), enums.checksum());
        layouts.add(&other);
        assert_eq!(layouts.each.len(), 3);
        // And another layout of the same checksum, as a damaged file has.
        let mut bytes = streamer::encode_list(&[&longs], 100).expect("encode");
        let checksum = longs.checksum().to_be_bytes();
        let at = bytes
            .windows(4)
            .position(|w| w == checksum)
            .expect("checksum");
        bytes[at..at + 4].copy_from_slice(&enums.checksum().to_be_bytes());
        let (mut read, _) = streamer::decode_list(&bytes, 100).expect("decode");
        let forged = Arc::new(read.remove(0));
        assert_eq!(forged.checksum(), enums.checksum());
        let mut layouts = Layouts::default();
        layouts.add(&enums);
        layouts.add(&forged);
        assert_eq!(layouts.each.len(), 2);
    }

    /// The anchors of ROOT on Linux and on macOS are one; another version
    /// of it, another layout, and another class of the same members are not.
    #[test]
    fn anchors_are_the_same_by_their_bytes() {
        let of = |set: &StreamerSet| {
            let anchor = set.iter().find(|i| i.class_name() == "ROOT::RNTuple");
            StreamerInfo::clone(anchor.expect("the anchor's"))
        };
        let linux = of(streamer::builtin());
        // Written by ROOT on macOS.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_empty.root");
        let file = crate::File::open(path).expect("open");
        let infos = file.streamer_infos().expect("descriptions");
        let macos = of(&StreamerSet::new(infos));
        assert_ne!(linux.checksum(), macos.checksum());
        assert!(is_same_anchor(&linux, &macos));
        let like = |class: &str, version, members: usize| {
            let members = linux.elements()[..members].to_vec();
            StreamerInfo::new_class(9, class, version, members, |_, _| None)
        };
        let (version, all) = (linux.class_version(), linux.elements().len());
        assert!(is_same_anchor(&linux, &like("ROOT::RNTuple", version, all)));
        for other in [
            like("ROOT::RNTuple", version + 1, all),
            like("ROOT::RNTuple", version, all - 1),
            like("Hit", version, all),
        ] {
            assert!(!is_same_anchor(&linux, &other), "{other:?}");
            assert!(!is_same_anchor(&other, &linux), "{other:?}");
        }
        let hit = like("Hit", version, all);
        assert!(!is_same_anchor(&hit, &hit));
    }

    fn listed(keys: &[(&str, i16)]) -> Vec<String> {
        let at = FileOffset::new(100);
        let record = DirectoryRecord::new(Datime::REPRODUCIBLE, 0, at, at, Uuid::NIL);
        let mut dir = DirState {
            name: String::new(),
            title: String::new(),
            parent: None,
            record,
            key: None,
            keys: Vec::new(),
            names: HashSet::new(),
            dirty: false,
            new: false,
            gone: false,
        };
        for &(name, cycle) in keys {
            dir.list(key(name, cycle));
        }
        dir.keys
            .iter()
            .map(|k| format!("{};{}", k.name, k.cycle))
            .collect()
    }

    /// A new cycle goes before the older ones of its name, where ROOT's
    /// `TDirectoryFile::AppendKey` puts it; other names keep their place.
    #[test]
    fn new_cycles_are_listed_before_older_ones() {
        assert_eq!(
            listed(&[("a", 1), ("b", 1), ("a", 2), ("c", 1), ("a", 3), ("b", 2)]),
            ["a;3", "a;2", "a;1", "b;2", "b;1", "c;1"]
        );
    }

    /// Of two keys of one name and one cycle, the one listed first stays
    /// first, and is the one found, as ROOT and the reader find it.
    #[test]
    fn of_two_keys_of_one_cycle_the_first_is_found() {
        let mut out = WritableFile::to_sink(Box::new(Vec::new()), "t.root", WriteOptions::new())
            .expect("file");
        let titled = |title: &str| {
            let mut k = key("a", 2);
            k.title = title.to_owned();
            k
        };
        out.dirs[0].list(key("a", 1));
        out.dirs[0].list(titled("first"));
        out.dirs[0].list(titled("second"));
        let listed: Vec<(&str, i16)> = out.dirs[0]
            .keys
            .iter()
            .filter(|k| k.name == "a")
            .map(|k| (k.title.as_str(), k.cycle))
            .collect();
        assert_eq!(listed, [("first", 2), ("second", 2), ("", 1)]);
        let found = out.find_key(0, "a").map(|k| k.title.clone());
        assert_eq!(found.as_deref(), Some("first"));
    }

    /// Cycles listed oldest last (as `compact` copies ROOT's lists) stay
    /// so, and one listed out of order goes among them by its number.
    #[test]
    fn older_cycles_are_listed_after_newer_ones() {
        assert_eq!(
            listed(&[("a", 3), ("b", 1), ("a", 1), ("a", 2)]),
            ["a;3", "a;2", "a;1", "b;1"]
        );
    }

    /// A copied record's key counts the processes written before its
    /// file's in a long key; a short key, with no room for it, is kept.
    #[test]
    fn copied_records_count_the_processes_before() {
        let mut out = WritableFile::to_sink(Box::new(Vec::new()), "t.root", WriteOptions::new())
            .expect("file");
        let record = |form, pid_offset| {
            let at = FileOffset::new(100);
            let mut key = KeyHeader::for_record(
                form,
                at,
                at,
                "TBasket",
                "x",
                "t",
                4,
                4,
                1,
                Datime::REPRODUCIBLE,
            )
            .expect("key");
            key.pid_offset = pid_offset;
            let mut w = WBuffer::new();
            key.encode(&mut w).expect("encode");
            w.write_bytes(&[1, 2, 3, 4]);
            w.into_inner()
        };
        let long = out.copy_record(0, record(KeyForm::AlwaysLarge, 2), None, 3);
        assert_eq!(long.expect("long").pid_offset, 5);
        let short = out.copy_record(0, record(KeyForm::ByPosition, 0), None, 3);
        assert_eq!(short.expect("short").pid_offset, 0);
        let e = out
            .copy_record(0, record(KeyForm::AlwaysLarge, u16::MAX), None, 1)
            .expect_err("too many");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert_eq!(
            e.to_string(),
            "more than 65535 processes (`TProcessID`s) in one file"
        );
    }
}
