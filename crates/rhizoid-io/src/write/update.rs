//! Update mode: adding to an existing file with one commit point.
//!
//! Nothing the old file references is written over before the commit. New
//! records go past the old end of the file. A directory that changed is
//! written **copy-on-write**: a new key list, and for a subdirectory a new
//! key holding its record, at new places; its parent then changes too, up
//! to the root. The commit is two ordered writes, each inside one 512-byte
//! sector: the header (which only grows `fEND` and points at a superset of
//! the old `StreamerInfo` and a free list that frees nothing of this
//! session), then the root directory record. Before the first, the file
//! reads as it was; between them, it still does (the old root directory
//! under the new header); after the second, it reads as updated.
//!
//! What the session made garbage (old key lists, directory keys,
//! `StreamerInfo`, free list, replaced tree cycles) is listed as free only
//! after that, by a second header write that can only lose it (a leak),
//! never give it away while it is referenced.
//!
//! Space the old file lists as free, where the records bear it out, is
//! reused: an object, a key list or the class descriptions goes into the
//! first free segment that holds it, and what is left of the segment is
//! marked as a gap again. The old file refers to none of it, so it reads
//! as before; a file updated many times stays near the size of what it
//! holds.

use std::path::{Path, PathBuf};

use rhizoid_source::{FileOffset, WriteAt};

use super::{Classes, DIRECTORY_CLASS, DirState, WritableFile, WriteOptions};
use crate::compress::Compression;
use crate::core::buffer::{RBuffer, WBuffer};
use crate::core::directory::{DirectoryRecord, FreeSegment};
use crate::core::error::{Context, Error, ErrorKind, Result, at_path};
use crate::core::header::FileHeader;
use crate::core::key::{KeyForm, KeyHeader};
use crate::core::walk::{Step, walk};
use crate::file::{ReadOptions, Strictness};
use crate::streamer::{self, Deep, StreamerInfo};

/// The size of a sector written atomically: each commit write must lie
/// inside one.
const SECTOR: u64 = 512;

/// Options for [`FileWriter::update`](super::FileWriter::update),
/// [`update_in`](super::FileWriter::update_in) and
/// [`update_xrootd`](super::FileWriter::update_xrootd).
#[derive(Clone, Copy, Debug, Default)]
pub struct UpdateOptions {
    copy_on_write: bool,
    compression: Option<Compression>,
    reproducible: bool,
    deep_threads: bool,
}

impl UpdateOptions {
    /// The default options: in place, the file's own compression.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies the update to a copy of the file, then renames the copy over
    /// the original (and, on POSIX, syncs the directory). For irreplaceable
    /// files, and for storage that does not write 512-byte sectors
    /// atomically (network and FUSE filesystems). It needs room for a copy.
    /// The default is `false`.
    ///
    /// The copy is `.NAME.rhizoid-update`, next to the file `NAME`. `finish`
    /// renames it over the file, and [`abort`](super::FileWriter::abort)
    /// removes it. An update dropped without either (or ended by a panic)
    /// leaves it there, and the file as it was: remove it, or let the next
    /// `copy_on_write` update of the file remove it, and make a new one.
    #[must_use]
    pub fn copy_on_write(mut self, yes: bool) -> Self {
        self.copy_on_write = yes;
        self
    }

    /// The compression of what this update writes. The default is the
    /// file's own setting when it can be written (zlib, LZ4), else zlib
    /// level 2.
    #[must_use]
    pub fn compression(mut self, c: Compression) -> Self {
        self.compression = Some(c);
        self
    }

    /// Writes ROOT's `kReproducible` values (datimes 1, zero UUIDs) in the
    /// records this update adds. The default is `false`.
    #[must_use]
    pub fn reproducible(mut self, yes: bool) -> Self {
        self.reproducible = yes;
        self
    }

    /// Whether objects that nest deeper than the caller's thread holds (a
    /// geometry's volumes and nodes, hundreds deep) are read and written on
    /// threads of rhizoid's own: those of the file as it was, and those
    /// this update writes. The default is `false`.
    ///
    /// Off, reading or writing objects inside objects goes 256 KiB below
    /// where it starts on the stack of the thread that calls it, and one
    /// level more: past that, it fails with
    /// [`ErrorKind::LimitExceeded`](crate::ErrorKind::LimitExceeded) and a
    /// message that names this option, and starts no thread. Whether a file
    /// fits can depend on the build: frames are larger in a debug build. On, it
    /// starts threads as [`ReadOptions::deep_threads`](crate::ReadOptions::deep_threads)
    /// says; reading one object of the file starts at most as many as the
    /// default [`ReadLimits::max_deep_threads`](crate::ReadLimits::max_deep_threads)
    /// allows, and writing one any number. On `wasm32`, which has no
    /// threads, this does nothing.
    #[must_use]
    pub fn deep_threads(mut self, yes: bool) -> Self {
        self.deep_threads = yes;
        self
    }
}

/// What an update knows of the file as it was.
pub(crate) struct UpdateState {
    /// The file as it was: every read of old content goes through it.
    pub(crate) reader: crate::File,
    /// The old header.
    pub(crate) header: FileHeader,
    /// The old end of the file: records before it are old.
    pub(crate) old_end: FileOffset,
    /// The old free list's segments inside the file, checked against the
    /// records (the tail segment from `fEND` is rebuilt).
    pub(crate) free: Vec<FreeSegment>,
    /// The old free list record.
    pub(crate) free_record: (FileOffset, u32),
    /// Records this session makes garbage, freed once committed.
    pub(crate) freed: Vec<(FileOffset, u32)>,
    /// The class descriptions the file has, by name and version.
    pub(crate) old_infos: Vec<(String, i32)>,
    /// The keys of this session that go on from an old one, by where they
    /// are: what they list is also the old one's.
    pub(crate) continued: Vec<(FileOffset, KeyHeader)>,
    /// Where this session wrote into space the old file listed as free:
    /// before the old end, yet not the old file's.
    pub(crate) reused: Vec<FileOffset>,
    /// For `copy_on_write`: the copy being updated and the original.
    pub(crate) rename: Option<(PathBuf, PathBuf)>,
    /// The size of the file updated in place, until its header is written:
    /// an abort before that gives back what it appended.
    undo: Option<u64>,
    /// The size of the file (or of its copy) when the update opened: past
    /// its end, it may hold what an update not committed left, which the
    /// commit gives back.
    opened_len: Option<u64>,
    /// The locked original, released when the update is dropped (on
    /// Windows, by a `copy_on_write` commit just before its rename, which
    /// Windows refuses for a locked file).
    lock: Option<LockGuard>,
}

impl UpdateState {
    /// Takes `nbytes` from the first free segment that holds them, for a
    /// record whose key has the form of `large`: where they are, and how
    /// many bytes of the segment are left after them (none, or enough for
    /// a gap marker).
    pub(crate) fn take_free(&mut self, nbytes: u32, large: bool) -> Option<(FileOffset, u32)> {
        let n = u64::from(nbytes);
        let (i, rest) = self.free.iter().enumerate().find_map(|(i, s)| {
            let len = (s.last.get() - s.first.get()).checked_add(1)?;
            let rest = u32::try_from(len.checked_sub(n)?).ok()?;
            (s.first.is_large() == large
                && (rest == 0 || (rest >= 4 && i32::try_from(rest).is_ok())))
            .then_some((i, rest))
        })?;
        let at = self.free.get(i)?.first;
        if rest == 0 {
            self.free.remove(i);
        } else if let Some(s) = self.free.get_mut(i) {
            s.first = at.checked_add(n)?;
        }
        self.reused.push(at);
        Some((at, rest))
    }
}

impl UpdateState {
    /// Undoes an update not committed: removes the copy of a
    /// `copy_on_write` update, or gives a file updated in place, through
    /// `sink`, its size back. Nothing is left to undo afterwards, even on
    /// error.
    ///
    /// # Errors
    ///
    /// `Io` if the copy cannot be removed or the file cannot be truncated.
    pub(crate) fn abort(&mut self, sink: &mut dyn WriteAt) -> Result<()> {
        if let Some((copy, _)) = self.rename.take() {
            std::fs::remove_file(&copy).map_err(|e| at_path("remove the update's copy", &copy, e))
        } else if let Some(len) = self.undo.take() {
            sink.set_len(len).map_err(|e| {
                Error::new(
                    ErrorKind::Io,
                    format!(
                        "cannot give the file back its size of {len} bytes, undoing the update: \
                         {e}; the file reads as it was, with what the update appended past the \
                         end it refers to"
                    ),
                )
                .with_source(e)
            })
        } else {
            Ok(())
        }
    }
}

/// Holds the file's lock, and releases it explicitly when dropped: on Unix
/// a lock goes with the open file, which a child process forked at that
/// moment by another thread still holds until it execs.
pub(super) struct LockGuard(pub(super) std::fs::File);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn locked(path: &Path) -> Error {
    Error::new(
        ErrorKind::Io,
        format!(
            "`{}` is being written by another writer (it is locked)",
            path.display()
        ),
    )
    .naming(Context::file(path))
}

/// Whether `file` is the one that a path names, `named`. Elsewhere than on
/// Unix nothing tells, and it is taken to be.
fn is_same(file: &std::fs::File, named: &std::fs::Metadata) -> std::io::Result<bool> {
    let held = file.metadata()?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        held.dev() == named.dev() && held.ino() == named.ino()
    };
    #[cfg(not(unix))]
    let same = {
        let _ = (held, named);
        true
    };
    Ok(same)
}

/// Opens a file with `open`, and locks it against other writers. Where files
/// cannot be locked, it comes with the error of locking it, and the caller
/// says whether it goes on. `named` looks at what is at its path, and `file`
/// is the path the errors name.
pub(super) fn open_locked(
    file: &Path,
    named: impl Fn() -> std::io::Result<std::fs::Metadata>,
    open: impl Fn() -> Result<std::fs::File>,
) -> Result<(LockGuard, Option<std::io::Error>)> {
    // Between its opening and its locking, a writer that ended may have
    // renamed another file over it, or removed it: what is written into it
    // would be lost, so the path is opened again. Writers that keep doing so
    // are, to this one, a lock.
    for _ in 0..8 {
        let opened = open()?;
        let lock = match opened.try_lock() {
            Ok(()) => LockGuard(opened),
            Err(std::fs::TryLockError::WouldBlock) => return Err(locked(file)),
            Err(std::fs::TryLockError::Error(e)) => return Ok((LockGuard(opened), Some(e))),
        };
        let same = match named() {
            Ok(named) => is_same(&lock.0, &named),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        };
        if same.map_err(|e| at_path("look at", file, e))? {
            return Ok((lock, None));
        }
    }
    Err(locked(file))
}

/// Opens the file there is at `path`, to `what` it ("update", "replace").
pub(super) fn open_there(path: &Path, what: &str) -> Result<std::fs::File> {
    std::fs::File::options()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| at_path(what, path, e))
}

/// Opens and locks the file at `path` for update. One that cannot be locked
/// is refused: two updates at once would damage it.
fn lock(path: &Path) -> Result<LockGuard> {
    let open = || open_there(path, "update");
    match open_locked(path, || path.metadata(), open)? {
        (lock, None) => Ok(lock),
        (_, Some(e)) => Err(unlockable(path, e)),
    }
}

/// The error of a file to update that cannot be locked.
fn unlockable(path: &Path, e: std::io::Error) -> Error {
    at_path("lock", path, e).hinting(
        "an update locks the file against other writers, which its filesystem may not support: \
         copy the file to a local disk, update it there, and copy it back",
    )
}

/// Creates the copy a `copy_on_write` update works on, readable by no one
/// else until it has the original's permissions. What is at its name (the
/// copy of an update dropped before, or a link) is removed first, not
/// opened: a link's target is not written to.
fn create_copy(copy: &Path, original: &std::fs::File) -> Result<std::fs::File> {
    match std::fs::remove_file(copy) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(at_path("remove the copy an earlier update left", copy, e));
        }
        _ => {}
    }
    let mut options = std::fs::File::options();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let sink = options.open(copy)?;
    // The copy replaces the original: it is as private, or as shared.
    sink.set_permissions(original.metadata()?.permissions())?;
    Ok(sink)
}

/// Copies what follows the position of `from` to that of `to`. On Linux,
/// [`std::io::copy`] of a file to a file is the system call
/// `copy_file_range`, and fails when a signal interrupts it, against its
/// documentation. Both positions are then past what was copied, and the
/// next call goes on from there: how many bytes the last one copied is not
/// the length of the copy.
fn copy_rest(mut from: &std::fs::File, to: &mut std::fs::File) -> std::io::Result<()> {
    uninterrupted(|| std::io::copy(&mut from, to).map(drop))
}

/// Calls `call` again for as long as a signal interrupts it.
fn uninterrupted<T>(mut call: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match call() {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            done => return done,
        }
    }
}

/// Opens a file read through `source` and written through `sink` for
/// update: an abort gives it its size back through the sink.
pub(super) fn open_in(
    source: impl rhizoid_source::ReadAt + 'static,
    mut sink: Box<dyn WriteAt>,
    options: UpdateOptions,
) -> Result<WritableFile> {
    let len = source.len()?;
    let reader = reader(source, options.deep_threads)?;
    // Of the length the file has: nothing changes, unless the sink cannot
    // write into a file there is.
    sink.set_len(len).map_err(|e| {
        if e.kind() == std::io::ErrorKind::Unsupported {
            return Error::unsupported(
                "update needs a sink that writes into the file in place, and can give it its \
                 size back (`WriteAt::set_len`): one that sends whole files, such as \
                 `HttpSink` or an object store's, would replace the file with what the update \
                 wrote; a file on an XRootD server is updated with `FileWriter::update_xrootd`",
            );
        }
        Error::from(e).hinting(format!(
            "giving the sink the file's size of {len} bytes, opening the update"
        ))
    })?;
    let mut file = open_sink(reader, sink, options, false)?;
    if let Some(u) = file.update.as_mut() {
        u.undo = Some(len);
        u.opened_len = Some(len);
    }
    Ok(file)
}

/// Opens a file on an XRootD server for update.
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub(super) fn open_xrootd(
    url: &str,
    xrootd: crate::io::XrootdOptions,
    options: UpdateOptions,
) -> Result<WritableFile> {
    let in_file = |e: Error| e.with_context(Context::File(url.to_owned()));
    if options.copy_on_write {
        return Err(in_file(Error::unsupported(
            "`copy_on_write` updates a copy of a local file, then renames it over the \
             original; a file on an XRootD server is updated in place (to update a copy, copy \
             the file here, update it, and write it back with `FileWriter::create_in` and an `XrootdSink`)",
        )));
    }
    let (sink, source) = crate::io::xrootd_sink::XrootdSink::open_update(url, xrootd)
        .map_err(|e| in_file(e.into()))?;
    let len = rhizoid_source::ReadAt::len(&source)?;
    let source = crate::io::ReadCache::new(crate::io::Coalesce::new(
        source,
        crate::io::CoalesceOptions::new(),
    ));
    let mut file = reader(source, options.deep_threads)
        .and_then(|reader| open_sink(reader, Box::new(sink), options, false))
        .map_err(in_file)?;
    file.file = Some(Context::File(url.to_owned()));
    if let Some(u) = file.update.as_mut() {
        u.undo = Some(len);
        u.opened_len = Some(len);
    }
    Ok(file)
}

/// Opens `path` for update.
pub(super) fn open(path: &Path, options: UpdateOptions) -> Result<WritableFile> {
    // The original is locked for the whole session, whichever file is
    // written.
    let original = lock(path).map_err(|e| not_a_url(path, e))?;
    let in_file = |e: Error| e.with_context(Context::file(path));
    if options.copy_on_write {
        let name = path
            .file_name()
            .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
        let copy = path.with_file_name(format!(".{name}.rhizoid-update"));
        // Copied through the locked handle (Windows keeps others out).
        let prepared = (|| {
            let mut sink = create_copy(&copy, &original.0)?;
            copy_rest(&original.0, &mut sink)?;
            let len = sink.metadata()?.len();
            sink.sync_all()?;
            let reader = reader(std::fs::File::open(&copy)?, options.deep_threads)?;
            open_sink(reader, Box::new(sink), options, true).map(|file| (file, len))
        })();
        let (mut file, len) = match prepared.map_err(in_file) {
            Ok(done) => done,
            Err(e) => {
                let _ = std::fs::remove_file(&copy);
                return Err(e);
            }
        };
        file.file = Some(Context::file(path));
        if let Some(u) = file.update.as_mut() {
            u.rename = Some((copy, path.to_path_buf()));
            u.lock = Some(original);
            u.opened_len = Some(len);
        }
        return Ok(file);
    }
    // Reads and writes go through the locked handle: Windows' locks keep
    // every other handle out.
    let len = original.0.metadata()?.len();
    let sink = original.0.try_clone()?;
    let mut file = reader(original.0.try_clone()?, options.deep_threads)
        .and_then(|reader| open_sink(reader, Box::new(sink), options, false))
        .map_err(in_file)?;
    file.file = Some(Context::file(path));
    if let Some(u) = file.update.as_mut() {
        u.undo = Some(len);
        u.opened_len = Some(len);
        u.lock = Some(original);
    }
    Ok(file)
}

/// The error of a path that cannot be opened, which says what to do when
/// it is a URL.
fn not_a_url(path: &Path, e: Error) -> Error {
    if path.to_str().is_some_and(|p| p.contains("://")) {
        return e.hinting(
            "a URL is not a path: a file on an XRootD server (`root://`) is updated with \
             `FileWriter::update_xrootd`; one on an HTTP server cannot be, as HTTP has no standard way \
             to write part of a file (copy it here, update it, and send it back)",
        );
    }
    e
}

fn strict() -> ReadOptions {
    ReadOptions::default().strictness(Strictness::Strict)
}

/// Reads a file that is to be updated: nothing of it is made up for. Its
/// objects nested deep are read as `deep_threads` says.
pub(super) fn reader(
    source: impl rhizoid_source::ReadAt + 'static,
    deep_threads: bool,
) -> Result<crate::File> {
    crate::File::from_source(source, strict().with_deep(Deep::update_read(deep_threads))).map_err(
        |e| {
            if e.kind() == ErrorKind::Strict {
                return super::not_closed().with_source(e);
            }
            e
        },
    )
}

/// Whether the records bear a free segment out: it lies inside one of
/// `gaps` (each from its start to past its end, in file order).
fn borne_out(gaps: &[(u64, u64)], s: &FreeSegment) -> bool {
    // The gap a segment starts in is found by bisection.
    gaps.partition_point(|&(a, _)| a <= s.first.get())
        .checked_sub(1)
        .and_then(|i| gaps.get(i))
        .is_some_and(|&(_, b)| s.first <= s.last && s.last.get() < b)
}

/// Checks that a record is before the end the header gives: what is written
/// after it would be over the record.
fn in_file(header: &FileHeader, at: FileOffset, nbytes: u32) -> Result<()> {
    if at
        .checked_add(u64::from(nbytes))
        .is_some_and(|end| end <= header.end)
    {
        return Ok(());
    }
    Err(Error::unsupported(format!(
        "a record at {at} is past the end of the file, {}",
        header.end
    )))
}

/// Checks that what is written over is what it is taken for.
fn check_places(header: &FileHeader, record: &DirectoryRecord, keys: &[KeyHeader]) -> Result<()> {
    // The record is written where it says it is, and what is past the end
    // the header gives is written over: both must be as they are.
    if record.seek_dir != header.begin() || record.nbytes_name != header.nbytes_name {
        return Err(Error::unsupported(
            "the root directory's record does not say where it is",
        ));
    }
    in_file(header, record.seek_keys, record.nbytes_keys)?;
    in_file(header, header.seek_free, header.nbytes_free)?;
    in_file(header, header.seek_info, header.nbytes_info)?;
    for key in keys {
        in_file(header, key.seek_key, key.nbytes)?;
    }
    Ok(())
}

/// Opens a file for update from a reader of its current bytes and a sink
/// writing to the same file. (Tests drive the crash harness through it.)
pub(crate) fn open_sink(
    reader: crate::File,
    sink: Box<dyn WriteAt>,
    options: UpdateOptions,
    copy_on_write: bool,
) -> Result<WritableFile> {
    if !reader.diagnostics().is_empty() {
        return Err(super::not_closed());
    }
    let header = reader.header().clone();
    let begin = header.begin();
    let record_at = begin
        .checked_add(u64::from(header.nbytes_name))
        .ok_or_else(|| Error::malformed("fNbytesName"))?;
    let len = DirectoryRecord::LEN as u64;
    if !copy_on_write && record_at.get() / SECTOR != (record_at.get() + len - 1) / SECTOR {
        return Err(Error::unsupported(
            "the root directory record crosses a 512-byte sector, so it cannot be committed \
             atomically: update with `UpdateOptions::copy_on_write(true)`",
        ));
    }
    let source = reader.source();
    let raw = source.read_at(record_at..FileOffset::new(record_at.get() + len))?;
    let record = DirectoryRecord::decode(&mut RBuffer::new(&raw, 0).at(record_at))?;
    let keys = reader.root().raw_keys().to_vec();
    check_places(&header, &record, &keys)?;

    // The free list, checked against the records: an interior segment is
    // kept only where the walk finds a gap (ROOT marks freed space).
    let old_free = reader.free_list()?;
    let mut gaps = Vec::new();
    let mut at = begin.get();
    walk(source, begin, header.end, &[], &mut |s| match s {
        Step::Gap { len } => {
            gaps.push((at, at.saturating_add(len)));
            at = at.saturating_add(len);
        }
        Step::Record(k) => at = at.saturating_add(u64::from(k.nbytes)),
    });
    let free = old_free
        .iter()
        .filter(|s| s.last < header.end)
        .filter(|s| borne_out(&gaps, s))
        .copied()
        .collect();

    let old_infos = reader
        .streamer_infos()?
        .iter()
        .map(|i| (i.class_name().to_owned(), i.class_version()))
        .collect();
    // New records are compressed as the file says (zlib 1 for a setting
    // this crate cannot parse, such as a level above 9).
    let compression = options
        .compression
        .unwrap_or_else(|| Compression::try_from(header.compress).unwrap_or_default());
    let write_options = WriteOptions {
        compression,
        reproducible: options.reproducible,
        title: reader.title().to_owned(),
        deep: Deep::update_write(options.deep_threads),
        replace_on_finish: false,
    };
    let root = DirState {
        name: reader.name().to_owned(),
        title: reader.title().to_owned(),
        parent: None,
        record,
        key: None,
        names: keys.iter().map(|k| k.name.clone()).collect(),
        keys,
        dirty: false,
        new: false,
        gone: false,
    };
    Ok(WritableFile {
        sink,
        file: None,
        options: write_options,
        name: reader.name().to_owned(),
        end: header.end,
        nbytes_name: header.nbytes_name,
        uuid: header.uuid,
        dirs: vec![root],
        classes: Classes::default(),
        infos: Vec::new(),
        records: Vec::new(),
        sources: Vec::new(),
        said: Vec::new(),
        dropped: Vec::new(),
        open: Vec::new(),
        lock: None,
        replacement: None,
        update: Some(Box::new(UpdateState {
            free_record: (header.seek_free, header.nbytes_free),
            old_end: header.end,
            header,
            free,
            freed: Vec::new(),
            old_infos,
            continued: Vec::new(),
            reused: Vec::new(),
            rename: None,
            undo: None,
            lock: None,
            opened_len: None,
            reader,
        })),
        sink_closed: false,
    })
}

/// Loads an existing subdirectory (its record and keys) from the file as
/// it was.
pub(super) fn load_dir(file: &WritableFile, parent: usize, key: &KeyHeader) -> Result<DirState> {
    let Some(u) = file.update.as_ref() else {
        return Err(Error::malformed("a directory missing from the session"));
    };
    let path = file.path(parent, &key.name);
    let (record, keys) = u.reader.root().dir_raw(&path)?;
    in_file(&u.header, record.seek_keys, record.nbytes_keys)?;
    for key in &keys {
        in_file(&u.header, key.seek_key, key.nbytes)?;
    }
    Ok(DirState {
        name: key.name.clone(),
        title: key.title.clone(),
        parent: Some(parent),
        record,
        key: Some(key.clone()),
        names: keys.iter().map(|k| k.name.clone()).collect(),
        keys,
        dirty: false,
        new: false,
        gone: false,
    })
}

/// The records of the old file that only a key refers to, besides its own:
/// a tree's baskets, an `RNTuple`'s blobs, and everything in and under a
/// directory. Of a key written by this session, those of the key it goes on
/// from, if any.
pub(super) fn records_of(
    file: &WritableFile,
    dir: usize,
    key: &KeyHeader,
) -> Result<Vec<(FileOffset, u32)>> {
    let Some(u) = file.update.as_ref() else {
        return Ok(Vec::new());
    };
    let key = if file.is_old(key.seek_key) {
        key
    } else {
        let continued = u.continued.iter().find(|(at, _)| *at == key.seek_key);
        match continued {
            Some((_, old)) => old,
            None => return Ok(Vec::new()),
        }
    };
    let here = u.reader.root().subdir(&file.dir_path(dir))?;
    let mut out = Vec::new();
    if key.is_directory() {
        let path = file.path(dir, &key.name);
        if (0..file.dirs.len()).any(|d| {
            let (open, state) = (file.dir_path(d), &file.dirs[d]);
            state.parent.is_some()
                && !state.gone
                && (state.dirty || state.new)
                && (open == path || open.starts_with(&format!("{path}/")))
        }) {
            return Err(Error::invalid_input(format!(
                "directory `{path}` was written to in this update: it cannot be removed"
            )));
        }
        for sub in here.subdir(&key.name)?.walk() {
            let sub = sub?;
            let relative = sub.path().strip_prefix(here.path()).unwrap_or(sub.path());
            let (record, keys) = here.dir_raw(relative.trim_start_matches('/'))?;
            out.push((record.seek_keys, record.nbytes_keys));
            for k in &keys {
                out.push((k.seek_key, k.nbytes));
                if !k.is_directory() {
                    out.extend(payload(&u.reader, &sub, k)?);
                }
            }
        }
    } else {
        out = payload(&u.reader, &here, key)?;
    }
    out.retain(|&(at, n)| at.get() != 0 && n > 0);
    Ok(out)
}

/// The baskets of a tree, or the blobs of an `RNTuple`, under `key` in
/// `dir` of the file as it was.
fn payload(
    reader: &crate::File,
    dir: &crate::Directory,
    key: &KeyHeader,
) -> Result<Vec<(FileOffset, u32)>> {
    let name = format!("{};{}", key.name, key.cycle.unsigned_abs());
    match key.class_name.as_str() {
        "TTree" | "TNtuple" | "TNtupleD" => Ok(dir.tree(&name)?.basket_records()),
        "ROOT::RNTuple" => {
            let meta = crate::ntuple::metadata(reader, &dir.read_raw(&name)?)?;
            // A blob's data is in a record: found among the records, by
            // where each starts.
            let mut blobs: Vec<(u64, u32)> = Vec::new();
            let h = reader.header();
            walk(reader.source(), h.begin(), h.end(), &[], &mut |s| {
                // Blobs, and the anchors of its attribute sets, which are
                // keys of no directory.
                if let Step::Record(k) = s
                    && (k.class_name == "RBlob" || k.class_name == "ROOT::RNTuple")
                {
                    blobs.push((k.seek_key.get(), k.nbytes));
                }
            });
            let mut out = Vec::new();
            for at in meta.blob_offsets(reader)? {
                let i = blobs.partition_point(|&(seek, _)| seek <= at);
                if let Some(&(seek, nbytes)) = i.checked_sub(1).and_then(|i| blobs.get(i))
                    && at < seek.saturating_add(u64::from(nbytes))
                    && !out.contains(&(FileOffset::new(seek), nbytes))
                {
                    out.push((FileOffset::new(seek), nbytes));
                }
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

/// How far a commit went: what the error of one that fails says of the
/// file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Nothing the file refers to was written: it reads as it was.
    Prepared,
    /// The commit writes were sent, and not all of them confirmed: the
    /// file reads as it was or as updated.
    Committing,
    /// The update is in the file.
    Committed,
    /// The update is in the file, which was being cut back to its end.
    Trimming,
    /// The update is in the file, synced, and the file was being closed.
    Closing,
    /// The copy of a `copy_on_write` update was renamed over the file, and
    /// the rename was not synced.
    Renamed,
}

impl Stage {
    /// What the error of a commit that failed at this stage adds.
    fn says(self) -> &'static str {
        match self {
            Self::Prepared => "the update was not committed: the file reads as it was",
            Self::Committing => {
                "it is not known whether the update was committed: the file reads as it was or \
                 as updated, whole either way; open it again to see which"
            }
            Self::Committed => {
                "the update was committed; only what it replaced is not all listed as free \
                 space, which later updates then leave unused (`compact` gets it back)"
            }
            Self::Trimming => {
                "the update was committed; only the bytes past the end the file refers to, \
                 which an update not committed left, were not given back (the next update \
                 gives them back)"
            }
            Self::Closing => {
                "the update was committed and synced; closing the file failed, which storage \
                 that settles a file when it is closed needs: open it again to check"
            }
            Self::Renamed => {
                "the update was committed, its copy renamed over the file; the directory was \
                 not synced, so a power cut may undo the rename"
            }
        }
    }
}

/// Commits an update; one that fails is undone at once, if it was not
/// committed, and its error says how far it went.
pub(super) fn commit(mut file: WritableFile) -> Result<()> {
    let mut stage = Stage::Prepared;
    let committed = commit_steps(&mut file, &mut stage);
    committed.map_err(|e| file.aborted(e.hinting(stage.says())))
}

/// The steps of [`commit`], saying in `stage` how far they went.
#[expect(clippy::too_many_lines, reason = "the commit protocol, step by step")]
fn commit_steps(file: &mut WritableFile, stage: &mut Stage) -> Result<()> {
    // Changes reach the root through every directory above them.
    for i in 0..file.dirs.len() {
        if file.dirs[i].dirty && !file.dirs[i].gone {
            let mut at = file.dirs[i].parent;
            while let Some(p) = at {
                file.dirs[p].dirty = true;
                at = file.dirs[p].parent;
            }
        }
    }
    if !file.dirs[0].dirty {
        // Nothing was added: the file stays as it is, and what was
        // appended (a directory made, then removed) goes.
        if let Some(len) = file.update.as_mut().and_then(|u| u.undo.take()) {
            let cut = file.sink.set_len(len);
            file.named(cut)?;
        }
        finish_rename(file, stage)?;
        return file.close_sink();
    }

    // PREPARE 1–2: every changed subdirectory that existed moves: reserve
    // its new key (parents first, so that children know where they are).
    let order = preorder(file);
    let mut moved: Vec<Option<KeyHeader>> = vec![None; file.dirs.len()];
    for &d in &order {
        let dir = &file.dirs[d];
        if dir.parent.is_none() || dir.new || !dir.dirty {
            continue;
        }
        let Some(old) = dir.key.clone() else { continue };
        let parent_seek = seek_dir(file, &moved, dir.parent.unwrap_or(0));
        let len = u32::try_from(DirectoryRecord::LEN).map_err(|_| Error::malformed("record"))?;
        let mut key = KeyHeader::for_record(
            KeyForm::ByPosition,
            file.end,
            parent_seek,
            DIRECTORY_CLASS,
            &dir.name,
            &dir.title,
            len,
            len,
            old.cycle,
            file.now(),
        )?;
        key.cycle = old.cycle;
        file.end = file
            .end
            .checked_add(u64::from(key.nbytes))
            .ok_or_else(|| Error::limit_exceeded("file too large"))?;
        moved[d] = Some(key);
    }

    // PREPARE 2–3: key lists and records, children first. Parents find
    // their moved children's entries by the keys they had.
    let original: Vec<Option<KeyHeader>> = file.dirs.iter().map(|d| d.key.clone()).collect();
    for &d in order.iter().rev() {
        if !file.dirs[d].dirty {
            continue;
        }
        let here = seek_dir(file, &moved, d);
        // Entries of moved children point at their new keys; every entry
        // names this directory's (new) place as its parent.
        let children: Vec<(usize, KeyHeader)> = (0..file.dirs.len())
            .filter(|&c| file.dirs[c].parent == Some(d))
            .filter_map(|c| moved[c].clone().map(|k| (c, k)))
            .collect();
        for (c, new_key) in children {
            if let Some(old) = original[c].clone()
                && let Some(entry) = file.dirs[d]
                    .keys
                    .iter_mut()
                    .find(|k| k.seek_key == old.seek_key)
            {
                *entry = new_key;
            }
        }
        for k in &mut file.dirs[d].keys {
            k.seek_pdir = here;
        }
        let old_list = (
            file.dirs[d].record.seek_keys,
            file.dirs[d].record.nbytes_keys,
        );
        let fresh = file.dirs[d].new;
        let (seek, nbytes) = file.write_key_list(d, here)?;
        if !fresh && old_list.0.get() != 0 {
            freed(file, old_list.0, old_list.1);
        }
        let now = file.now();
        let parent_seek = file.dirs[d]
            .parent
            .map_or(FileOffset::new(0), |p| seek_dir(file, &moved, p));
        let dir = &mut file.dirs[d];
        dir.record.seek_keys = seek;
        dir.record.nbytes_keys = nbytes;
        dir.record.modified = now;
        if dir.parent.is_none() {
            continue; // the root record is the commit write
        }
        dir.record.seek_parent = parent_seek;
        if let Some(new_key) = moved[d].clone() {
            // Copy-on-write: the record in the new key.
            let old = dir.key.replace(new_key.clone());
            dir.record.seek_dir = new_key.seek_key;
            dir.record.nbytes_name = u32::from(new_key.key_len);
            let mut w = WBuffer::new();
            new_key.encode(&mut w)?;
            dir.record.encode(&mut w)?;
            let bytes = w.into_inner();
            file.write_out(new_key.seek_key, &bytes)?;
            if let Some(old) = old {
                freed(file, old.seek_key, old.nbytes);
            }
        } else {
            // Created by this session: not referenced yet, rewritten in place.
            let mut w = WBuffer::new();
            dir.record.encode(&mut w)?;
            let at = dir.record_at()?;
            let bytes = w.into_inner();
            file.write_out(at, &bytes)?;
        }
    }

    // PREPARE 4: StreamerInfo = the old list and what this session adds.
    let (seek_info, nbytes_info) = streamer_info_union(file)?;

    // PREPARE 5: the free list frees nothing of this session.
    let (free, old_free) = {
        let u = file
            .update
            .as_ref()
            .ok_or_else(|| Error::malformed("update"))?;
        (u.free.clone(), u.free_record)
    };
    let (seek_free, nbytes_free, nfree) = file.write_free_list(&free)?;
    freed(file, old_free.0, old_free.1);
    let commit_list = (seek_free, nbytes_free);

    // PREPARE 6: every byte above is durable.
    sync(file)?;

    // COMMIT 7: the header, then 8: the root directory record. From here
    // on the file keeps what was appended to it, whatever happens.
    // A copy is committed by its rename: until then the file is as it was.
    // Under the new header the file still reads as it was: the root
    // directory record is the commit.
    let in_place = file.update.as_ref().is_some_and(|u| u.rename.is_none());
    let header = file.header(seek_free, nbytes_free, seek_info, nbytes_info, nfree)?;
    let mut w = WBuffer::new();
    file.dirs[0].record.encode(&mut w)?;
    let (record, at) = (w.into_inner(), file.dirs[0].record_at()?);
    // A header that may be written points at what was appended: it stays.
    if let Some(u) = file.update.as_mut() {
        u.undo = None;
    }
    file.write_out(FileOffset::new(0), &header)?;
    sync(file)?;
    if in_place {
        *stage = Stage::Committing;
    }
    file.write_out(at, &record)?;
    sync(file)?;
    if in_place {
        *stage = Stage::Committed;
    }

    // AFTER 9: what this session made garbage is free.
    release(file, &free, seek_info, nbytes_info, commit_list)?;
    // AFTER 10: a file longer than its end holds what an update not
    // committed (dropped, or not given its size back) appended. Nothing
    // refers to it, and this update wrote over what it needed of it: the
    // rest is given back. Committed, the file reads as updated whether or
    // not this is done.
    let end = file.end.get();
    if file
        .update
        .as_ref()
        .and_then(|u| u.opened_len)
        .is_some_and(|len| len > end)
    {
        if in_place {
            *stage = Stage::Trimming;
        }
        let cut = file.sink.set_len(end);
        file.named(cut)?;
        if in_place {
            *stage = Stage::Committed;
        }
    }
    finish_rename(file, stage)?;
    *stage = Stage::Closing;
    file.close_sink()
}

/// Where directory `d` is (or will be, once committed).
fn seek_dir(file: &WritableFile, moved: &[Option<KeyHeader>], d: usize) -> FileOffset {
    moved
        .get(d)
        .and_then(Option::as_ref)
        .map_or(file.dirs[d].record.seek_dir, |k| k.seek_key)
}

/// Directories, parents before children.
fn preorder(file: &WritableFile) -> Vec<usize> {
    let mut out = vec![0];
    let mut i = 0;
    while i < out.len() {
        let d = out[i];
        let child = |c: &usize| file.dirs[*c].parent == Some(d) && !file.dirs[*c].gone;
        out.extend((0..file.dirs.len()).filter(child));
        i += 1;
    }
    out
}

fn freed(file: &mut WritableFile, at: FileOffset, nbytes: u32) {
    if let Some(u) = file.update.as_mut()
        && at.get() != 0
        && nbytes > 0
        && at < u.old_end
    {
        u.freed.push((at, nbytes));
    }
}

fn sync(file: &mut WritableFile) -> Result<()> {
    let flushed = file.sink.flush();
    file.named(flushed)?;
    match file.sink.sync() {
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Err(Error::unsupported(
            "update needs a sink that can sync (its commit depends on it)",
        )),
        synced => file.named(synced),
    }
}

/// The `StreamerInfo` record after this session: the old one if it already
/// describes every class written, else the old list with the new
/// descriptions appended (its other entries, such as schema evolution
/// rules, kept byte for byte).
fn streamer_info_union(file: &mut WritableFile) -> Result<(FileOffset, u32)> {
    let u = file
        .update
        .as_ref()
        .ok_or_else(|| Error::malformed("update"))?;
    let (old_seek, old_nbytes) = (u.header.seek_info, u.header.nbytes_info);
    let needed = file.needed_infos();
    let new: Vec<&StreamerInfo> = needed
        .iter()
        .map(AsRef::as_ref)
        .filter(|i| {
            !u.old_infos
                .iter()
                .any(|(n, v)| n == i.class_name() && *v == i.class_version())
        })
        .collect();
    if new.is_empty() {
        return Ok((old_seek, old_nbytes));
    }
    let (info_class, info_name, info_title) = ("TList", "StreamerInfo", "Doubly linked list");
    let key_len = KeyHeader::encoded_len(info_class, info_name, info_title, file.end.is_large());
    let old = u.reader.raw_record(old_seek, old_nbytes)?;
    let damaged = |e: Error| {
        Error::unsupported(format!(
            "the file's list of class descriptions is damaged: {e}"
        ))
        .with_context(Context::Key(info_name.to_owned()))
    };
    let list = if old.key_len as usize == key_len {
        streamer::append_to_list(&old.object, &new, u32::try_from(key_len).unwrap_or(0))
            .map_err(damaged)?
    } else {
        // The key changed form (the file grew past 2 GB): re-encode, which
        // keeps only descriptions.
        let mut all: Vec<&StreamerInfo> = Vec::new();
        let kept = u.reader.streamer_infos()?;
        all.extend(kept.iter());
        all.extend(new.iter().copied());
        streamer::encode_list(&all, u32::try_from(key_len).unwrap_or(0))?
    };
    // What is appended to a list that is damaged may be lost, or lose it.
    let named = |list: &[u8], key_len: u32| -> Result<Vec<(String, i32)>> {
        let (infos, _) = streamer::decode_list(list, key_len)?;
        let named = |i: &StreamerInfo| (i.class_name().to_owned(), i.class_version());
        Ok(infos.iter().map(named).collect())
    };
    let mut all = named(&old.object, u32::from(old.key_len)).map_err(damaged)?;
    all.extend(
        new.iter()
            .map(|i| (i.class_name().to_owned(), i.class_version())),
    );
    if named(&list, u32::try_from(key_len).unwrap_or(0)).map_err(damaged)? != all {
        return Err(damaged(Error::malformed("some are lost")));
    }
    let compression = file.options.compression;
    let key = file.append_record(0, info_class, info_name, info_title, &list, compression, 1)?;
    freed(file, old_seek, old_nbytes);
    Ok((key.seek_key, key.nbytes))
}

/// Free segments sorted, those that overlap or touch merged.
fn merge(mut segments: Vec<FreeSegment>) -> Vec<FreeSegment> {
    segments.sort_by_key(|s| s.first);
    let mut merged: Vec<FreeSegment> = Vec::new();
    for s in segments {
        match merged.last_mut() {
            Some(m) if s.first.get() <= m.last.get().saturating_add(1) => {
                m.last = m.last.max(s.last);
            }
            _ => merged.push(s),
        }
    }
    merged
}

/// Writes ROOT's gap marker, a negative size, at the start of a free
/// segment, so that record walkers (ROOT's and ours) skip it.
fn mark(file: &mut WritableFile, s: &FreeSegment) -> Result<()> {
    let len = s.last.get() - s.first.get() + 1;
    if let Ok(n) = i32::try_from(len)
        && len >= 4
    {
        file.write_out(s.first, &(-n).to_be_bytes())?;
    }
    Ok(())
}

/// After the commit: marks what this session made garbage as free space
/// and lists it in a new free list, which a second header write makes
/// current. The list the commit wrote (`commit_list`) is garbage from then
/// on: the new one lists it too, and it is marked last, once nothing
/// refers to it.
fn release(
    file: &mut WritableFile,
    free: &[FreeSegment],
    seek_info: FileOffset,
    nbytes_info: u32,
    commit_list: (FileOffset, u32),
) -> Result<()> {
    let Some(u) = file.update.as_ref() else {
        return Ok(());
    };
    let segment = |at: FileOffset, n: u32| FreeSegment {
        first: at,
        last: FileOffset::new(at.get() + u64::from(n).max(1) - 1),
    };
    let mut segments: Vec<FreeSegment> = free.to_vec();
    segments.extend(u.freed.iter().map(|&(at, n)| segment(at, n)));
    let merged = merge(segments);
    if merged == free {
        return Ok(());
    }
    for s in &merged {
        mark(file, s)?;
    }
    let old_list = segment(commit_list.0, commit_list.1);
    let mut all = merged;
    all.push(old_list);
    let all = merge(all);
    let (seek, nbytes, nfree) = file.write_free_list(&all)?;
    sync(file)?;
    let header = file.header(seek, nbytes, seek_info, nbytes_info, nfree)?;
    file.write_out(FileOffset::new(0), &header)?;
    sync(file)?;
    // Lost, this write leaks the old list's bytes and nothing else: the
    // next update finds a record where a gap is listed, and leaves it.
    if let Some(s) = all
        .iter()
        .find(|s| s.first <= old_list.first && old_list.last <= s.last)
    {
        mark(file, s)?;
        sync(file)?;
    }
    Ok(())
}

/// For `copy_on_write`: the updated copy replaces the original.
fn finish_rename(file: &mut WritableFile, stage: &mut Stage) -> Result<()> {
    let Some((copy, original)) = file.update.as_ref().and_then(|u| u.rename.clone()) else {
        return Ok(());
    };
    sync(file)?;
    // Windows refuses to replace a file locked by another handle.
    #[cfg(windows)]
    if let Some(u) = file.update.as_mut() {
        u.lock = None;
    }
    std::fs::rename(&copy, &original)?;
    // The copy is the file now: nothing is left to remove.
    if let Some(u) = file.update.as_mut() {
        u.rename = None;
    }
    *stage = Stage::Renamed;
    Ok(sync_folder(&original)?)
}

/// Makes a rename to `path` last through a power cut: syncs its directory,
/// where that can be done (on Unix).
#[cfg(unix)]
pub(super) fn sync_folder(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(folder(path))?.sync_all()
}

/// The same, elsewhere: a directory is not synced.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "as on Unix")]
pub(super) fn sync_folder(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// The directory a file is in: the parent of a bare name is empty, which
/// names no directory.
pub(super) fn folder(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use rhizoid_source::ReadAt;

    use super::*;
    use crate::FileWriter;

    #[cfg(unix)]
    #[test]
    fn a_bare_name_is_in_the_current_directory() {
        assert_eq!(folder(Path::new("f.root")), Path::new("."));
        assert_eq!(folder(Path::new("a/f.root")), Path::new("a"));
        assert_eq!(folder(Path::new("/f.root")), Path::new("/"));
    }
    use crate::File;
    use crate::core::time::Datime;
    use crate::objects::{Axis, Graph, Hist1, Named};

    fn seg(first: u64, last: u64) -> FreeSegment {
        FreeSegment {
            first: FileOffset::new(first),
            last: FileOffset::new(last),
        }
    }

    /// A call a signal interrupts is made again, and only such a call.
    #[test]
    fn interrupted_calls_are_made_again() {
        use std::io::ErrorKind::{Interrupted, NotFound};

        let calls = |errors: &[std::io::ErrorKind]| {
            let mut made = 0;
            let out = uninterrupted(|| {
                made += 1;
                errors.get(made - 1).map_or(Ok(7), |&e| Err(e.into()))
            });
            (out.map_err(|e| e.kind()), made)
        };
        assert_eq!(calls(&[]), (Ok(7), 1));
        assert_eq!(calls(&[Interrupted, Interrupted]), (Ok(7), 3));
        assert_eq!(calls(&[Interrupted, NotFound]), (Err(NotFound), 2));
    }

    /// A copy goes on from where an interrupted one left both files.
    #[test]
    fn a_copy_goes_on_where_it_was() {
        use std::io::{Read as _, Seek as _};

        let dir = std::env::temp_dir();
        let name = |what: &str| dir.join(format!("rhizoid-{}-copy-{what}", std::process::id()));
        let (from, to) = (name("from"), name("to"));
        std::fs::write(&from, b"0123456789").expect("write");
        std::fs::write(&to, b"0123").expect("write");
        let mut original = std::fs::File::open(&from).expect("open");
        original.read_exact(&mut [0; 4]).expect("read");
        let mut copy = std::fs::File::options()
            .write(true)
            .open(&to)
            .expect("open");
        copy.seek(std::io::SeekFrom::Start(4)).expect("seek");
        copy_rest(&original, &mut copy).expect("copy");
        assert_eq!(std::fs::read(&to).expect("read"), b"0123456789");
        for path in [from, to] {
            std::fs::remove_file(path).expect("remove");
        }
    }

    /// A free segment is kept only inside a gap the records show.
    #[test]
    fn free_segments_are_borne_out_by_gaps() {
        let gaps = [(100, 200), (500, 510)];
        assert!(borne_out(&gaps, &seg(100, 199)));
        assert!(borne_out(&gaps, &seg(150, 160)));
        assert!(borne_out(&gaps, &seg(500, 509)));
        // One byte past its gap, before it, between two, or inverted.
        assert!(!borne_out(&gaps, &seg(100, 200)));
        assert!(!borne_out(&gaps, &seg(99, 150)));
        assert!(!borne_out(&gaps, &seg(300, 310)));
        assert!(!borne_out(&gaps, &seg(190, 505)));
        assert!(!borne_out(&gaps, &seg(160, 150)));
        assert!(!borne_out(&[], &seg(100, 199)));
    }

    /// A folder, removed when dropped.
    #[cfg(unix)]
    struct Folder(PathBuf);

    #[cfg(unix)]
    impl Folder {
        fn new(tag: &str) -> Self {
            let name = format!("rhizoid-{tag}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }
    }

    #[cfg(unix)]
    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// A file renamed over the one just opened, before it is locked, is
    /// opened instead; so is one made where it was removed.
    #[cfg(unix)]
    #[test]
    fn a_file_replaced_before_it_is_locked_is_opened_again() {
        let dir = Folder::new("replaced");
        let (path, other) = (dir.0.join("f.root"), dir.0.join("g.root"));
        for replaced in [true, false] {
            std::fs::write(&path, b"one").expect("write");
            std::fs::write(&other, b"two").expect("write");
            let opened = std::cell::Cell::new(0);
            let open = || {
                let file = super::super::open_or_make(&path)?;
                opened.set(opened.get() + 1);
                if opened.get() == 1 {
                    if replaced {
                        std::fs::rename(&other, &path)?;
                    } else {
                        std::fs::remove_file(&path)?;
                    }
                }
                Ok(file)
            };
            let (held, unlocked) = open_locked(&path, || path.metadata(), open).expect("locked");
            assert!(unlocked.is_none());
            assert_eq!(opened.get(), 2);
            assert!(is_same(&held.0, &path.metadata().expect("named")).expect("stat"));
            assert_eq!(
                lock(&path).err().expect("held").to_string(),
                locked(&path).to_string()
            );
            drop(held);
            assert!(lock(&path).is_ok());
        }
    }

    /// A file replaced each time it is opened ends as one that is locked,
    /// and a path that cannot be looked at as that error.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_held_is_refused() {
        let dir = Folder::new("held");
        let (path, other) = (dir.0.join("f.root"), dir.0.join("g.root"));
        std::fs::write(&path, b"one").expect("write");
        let opened = std::cell::Cell::new(0);
        let open = || {
            opened.set(opened.get() + 1);
            let file = open_there(&path, "update")?;
            std::fs::write(&other, b"two")?;
            std::fs::rename(&other, &path)?;
            Ok(file)
        };
        let e = open_locked(&path, || path.metadata(), open).err();
        let e = e.expect("replaced each time");
        assert_eq!(e.to_string(), locked(&path).to_string());
        assert_eq!(opened.get(), 8);

        let denied = || Err(std::io::ErrorKind::PermissionDenied.into());
        let e = open_locked(&path, denied, || open_there(&path, "update")).err();
        let e = e.expect("not looked at");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!("cannot look at `{}`: permission denied", path.display())
        );
    }

    /// Where a file cannot be locked, it is opened, with the error, which an
    /// update gives.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_cannot_be_locked_is_said() {
        use std::os::unix::fs::OpenOptionsExt;

        let dir = Folder::new("unlockable");
        let path = dir.0.join("f.root");
        std::fs::write(&path, b"one").expect("write");
        // Opened with O_PATH, a file can be looked at, and not locked.
        let mut options = std::fs::File::options();
        options.read(true).custom_flags(0o10_000_000);
        let opened = open_locked(&path, || path.metadata(), || Ok(options.open(&path)?));
        let (_, e) = opened.expect("opened");
        let e = e.expect("not locked");
        let io = e.to_string();
        assert_eq!(
            unlockable(&path, e).to_string(),
            format!(
                "cannot lock `{}`: {io}; an update locks the file against other writers, which \
                 its filesystem may not support: copy the file to a local disk, update it there, \
                 and copy it back",
                path.display()
            )
        );
    }

    /// An in-memory sink that can sync, whose bytes stay readable.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Shared {
        fn with(bytes: &[u8]) -> Self {
            Self(Arc::new(Mutex::new(bytes.to_vec())))
        }
        fn bytes(&self) -> Vec<u8> {
            self.0.lock().map(|v| v.clone()).unwrap_or_default()
        }
    }

    impl WriteAt for Shared {
        fn write_all_at(&mut self, at: FileOffset, buf: &[u8]) -> std::io::Result<()> {
            let mut v = self
                .0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?;
            v.write_all_at(at, buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn sync(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn set_len(&mut self, len: u64) -> std::io::Result<()> {
            let mut v = self
                .0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?;
            WriteAt::set_len(&mut *v, len)
        }
    }

    /// A file named `name`: an object at the top and one in `d`.
    fn base(name: &str) -> Vec<u8> {
        let sink = Shared::default();
        let w = FileWriter::create_in(sink.clone(), name, WriteOptions::new()).expect("create");
        w.put("n", &Named::new("n", "top")).expect("put");
        let d = w.mkdir("d").expect("mkdir");
        d.put("m", &Named::new("m", "in d")).expect("put");
        w.finish().expect("close");
        sink.bytes()
    }

    /// `bytes` updated in place by `change`.
    fn update(
        bytes: &[u8],
        options: UpdateOptions,
        change: impl FnOnce(&FileWriter) -> Result<()>,
    ) -> Result<Vec<u8>> {
        let sink = Shared::with(bytes);
        let w = FileWriter::update_in(bytes.to_vec(), sink.clone(), options)?;
        change(&w)?;
        w.finish()?;
        Ok(sink.bytes())
    }

    fn open(bytes: Vec<u8>) -> File {
        File::from_source(bytes, ReadOptions::new()).expect("open")
    }

    fn big() -> Hist1<f64> {
        Hist1::<f64>::new("big", "zeros", Axis::uniform(2000, 0.0, 1.0).expect("axis"))
    }

    #[test]
    fn update_options_are_honoured() {
        let options = UpdateOptions::default()
            .reproducible(true)
            .compression(Compression::lz4::<4>());
        let out = update(&base("opts.root"), options, |w| w.put("big", &big())).expect("update");
        let file = open(out.clone());
        let key = file
            .keys()
            .find(|k| k.name() == "big")
            .expect("the new key");
        assert_eq!(key.datime(), Datime::REPRODUCIBLE, "reproducible");
        // Its data is an LZ4 block: ROOT's block header starts with "L4".
        let at = usize::try_from(key.offset().get()).expect("small");
        let header =
            KeyHeader::decode(&mut RBuffer::new(&out[at..], 0).at(key.offset())).expect("key");
        let data = at + usize::from(header.key_len);
        assert_eq!(&out[data..data + 2], b"L4", "compressed with LZ4");
    }

    #[test]
    fn a_damaged_file_is_not_updated() {
        // Never closed: its header does not describe it (it needs recovery).
        let sink = Shared::default();
        drop(FileWriter::create_in(
            sink.clone(),
            "open.root",
            WriteOptions::new(),
        ));
        let e = update(&sink.bytes(), UpdateOptions::default(), |_| Ok(())).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    }

    #[test]
    fn a_sink_that_cannot_sync_is_refused() {
        struct NoSync(Shared);
        impl WriteAt for NoSync {
            fn write_all_at(&mut self, at: FileOffset, buf: &[u8]) -> std::io::Result<()> {
                self.0.write_all_at(at, buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn set_len(&mut self, len: u64) -> std::io::Result<()> {
                self.0.set_len(len)
            }
        }
        let bytes = base("nosync.root");
        let sink = Shared::with(&bytes);
        let e = FileWriter::update_in(
            bytes.clone(),
            Box::new(NoSync(sink.clone())),
            UpdateOptions::new(),
        )
        .and_then(|w| {
            w.put("k", &Named::new("k", "t"))?;
            w.finish()
        })
        .expect_err("no durability barrier");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            "update needs a sink that can sync (its commit depends on it); the update was not \
             committed: the file reads as it was"
        );
        assert_eq!(sink.bytes(), bytes, "given its size back");
    }

    /// A sink that cannot be given a size, as one that sends whole files,
    /// is refused before anything is written to it.
    #[test]
    fn a_sink_that_cannot_be_cut_is_refused() {
        struct Whole(Shared);
        impl WriteAt for Whole {
            fn write_all_at(&mut self, at: FileOffset, buf: &[u8]) -> std::io::Result<()> {
                self.0.write_all_at(at, buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn sync(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let bytes = base("whole.root");
        let sink = Shared::with(&bytes);
        let e = FileWriter::update_in(
            bytes.clone(),
            Box::new(Whole(sink.clone())),
            UpdateOptions::new(),
        )
        .expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            "update needs a sink that writes into the file in place, and can give it its size \
             back (`WriteAt::set_len`): one that sends whole files, such as `HttpSink` or an \
             object store's, would replace the file with what the update wrote; a file on an \
             XRootD server is updated with `FileWriter::update_xrootd`"
        );
        assert_eq!(sink.bytes(), bytes, "untouched");
    }

    /// An update whose file cannot be given its size back says so; a
    /// commit that fails and cannot be undone says both, keeping the
    /// first error's kind, context and source.
    #[test]
    fn an_update_that_cannot_be_undone_says_so() {
        /// A sink that cannot change its size, nor sync.
        struct Stuck(Shared);
        impl WriteAt for Stuck {
            fn write_all_at(&mut self, at: FileOffset, buf: &[u8]) -> std::io::Result<()> {
                self.0.write_all_at(at, buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn set_len(&mut self, len: u64) -> std::io::Result<()> {
                if len == self.0.bytes().len() as u64 {
                    return Ok(());
                }
                Err(std::io::Error::other("the connection was lost"))
            }
        }
        let bytes = base("undo.root");
        let undo = format!(
            "cannot give the file back its size of {} bytes, undoing the update: the connection \
             was lost; the file reads as it was, with what the update appended past the end it \
             refers to",
            bytes.len()
        );
        let named = crate::ToDyn::to_dyn(&Named::new("k", "t"));

        let sink = Shared::with(&bytes);
        let mut w = WritableFile::update_in(
            bytes.clone(),
            Box::new(Stuck(sink.clone())),
            UpdateOptions::new(),
        )
        .expect("open");
        w.put_dyn(0, "k", &named).expect("put");
        let e = w.abort().expect_err("not undone");
        assert_eq!(e.kind(), ErrorKind::Io);
        assert_eq!(e.to_string(), undo);
        assert!(std::error::Error::source(&e).is_some());
        let left = sink.bytes();
        assert!(left.len() > bytes.len() && left[..bytes.len()] == bytes[..]);
        assert!(!open(left).contains("k"), "it reads as it was");

        let sink = Shared::with(&bytes);
        let mut w = WritableFile::update_in(
            bytes.clone(),
            Box::new(Stuck(sink.clone())),
            UpdateOptions::new(),
        )
        .expect("open");
        w.put_dyn(0, "k", &named).expect("put");
        let e = w.close().expect_err("no sync, and no undo");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            format!(
                "update needs a sink that can sync (its commit depends on it); the update was \
                 not committed: the file reads as it was; and {undo}"
            )
        );
    }

    /// The root directory record must sit in one 512-byte sector to be
    /// committed in place: exactly, at the boundary.
    #[test]
    fn the_sector_boundary_is_exact() {
        let (mut refused, mut accepted) = (0, 0);
        for len in 140..=200 {
            let bytes = base(&"x".repeat(len));
            let file = open(bytes.clone());
            let at = file.header().begin().get() + u64::from(file.header().nbytes_name());
            let crosses = at / SECTOR != (at + DirectoryRecord::LEN as u64 - 1) / SECTOR;
            let result = update(&bytes, UpdateOptions::default(), |w| {
                w.put("k", &Named::new("k", "t"))
            });
            assert_eq!(
                result.is_err(),
                crosses,
                "name of {len} bytes: record at {at}"
            );
            if crosses {
                refused += 1;
            } else {
                accepted += 1;
            }
        }
        assert!(refused > 0 && accepted > 0, "the range spans the boundary");
    }

    /// The free list after updates: sorted, merged, each segment a gap the
    /// record walker finds, holding what the updates freed.
    #[test]
    fn the_free_list_is_exact() {
        let b0 = base("free.root");
        let change = |w: &FileWriter| {
            w.put("n", &Named::new("n", "again"))?;
            let d = w.mkdir("d")?;
            d.put("m", &Named::new("m", "again"))
        };
        let b1 = update(&b0, UpdateOptions::default(), change).expect("first update");
        let f1 = open(b1.clone());
        let record_at = f1
            .header()
            .begin()
            .checked_add(u64::from(f1.header().nbytes_name()))
            .expect("at");
        let raw = b1
            .read_at(record_at..FileOffset::new(record_at.get() + DirectoryRecord::LEN as u64))
            .expect("record");
        let root =
            DirectoryRecord::decode(&mut RBuffer::new(&raw, 0).at(record_at)).expect("record");
        let b2 = update(&b1, UpdateOptions::default(), change).expect("second update");
        let f2 = open(b2.clone());

        let mut free = f2.free_list().expect("free list");
        // ROOT's convention: the list ends with the rest of the file, from
        // its end to kStartBigFile.
        let rest = free.pop().expect("the rest of the file");
        assert_eq!(
            (rest.first, rest.last),
            (f2.header().end, FileOffset::START_BIG_FILE)
        );
        assert!(!free.is_empty(), "updates free space");
        for w in free.windows(2) {
            assert!(
                w[0].last.get() + 1 < w[1].first.get(),
                "sorted and merged: {free:?}"
            );
        }
        let end = f2.header().end;
        let (steps, stopped) = crate::core::walk::walk_all(&b2, f2.header().begin(), end, &[]);
        assert!(stopped.is_none(), "{stopped:?}");
        let mut gaps = Vec::new();
        let mut at = f2.header().begin().get();
        for s in steps {
            match s {
                Step::Gap { len } => {
                    gaps.push((at, at + len - 1));
                    at += len;
                }
                Step::Record(k) => at += u64::from(k.nbytes),
            }
        }
        for s in &free {
            assert!(s.last < end, "past the end of the file: {s:?}");
            assert!(
                gaps.iter()
                    .any(|&(a, b)| a == s.first.get() && b == s.last.get()),
                "{s:?} is no gap of the file: {gaps:?}"
            );
        }
        let freed: u64 = free.iter().map(|s| s.last.get() - s.first.get() + 1).sum();
        assert_eq!(freed, f2.check().expect("check").gap_bytes);
        // The first update's root key list is free space now.
        let first = root.seek_keys.get();
        let last = first + u64::from(root.nbytes_keys) - 1;
        assert!(
            free.iter()
                .any(|s| s.first.get() <= first && last <= s.last.get()),
            "the old key list [{first}, {last}] is not free: {free:?}"
        );
    }

    #[test]
    fn class_descriptions_join_without_duplicates() {
        let hist = |w: &FileWriter| {
            w.put(
                "h",
                &Hist1::<f64>::new("h", "t", Axis::uniform(2, 0.0, 1.0).expect("axis")),
            )
        };
        let b1 = update(&base("infos.root"), UpdateOptions::default(), hist).expect("update");
        let b2 = update(&b1, UpdateOptions::default(), |w| {
            hist(w)?;
            w.put("g", &Graph::new("g", "t", vec![1.0], vec![2.0])?)
        })
        .expect("update");
        let infos = open(b2).streamer_infos().expect("infos");
        let mut seen: Vec<(String, i32)> = infos
            .iter()
            .map(|i| (i.class_name().to_owned(), i.class_version()))
            .collect();
        for class in ["TH1D", "TGraph", "TNamed"] {
            assert!(
                seen.iter().any(|(c, _)| c == class),
                "{class} missing: {seen:?}"
            );
        }
        let n = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), n, "a description twice");
    }

    /// `base`, updated once: a file with free space inside it.
    fn with_gaps() -> Vec<u8> {
        let options = UpdateOptions::default().reproducible(true);
        update(&base("gaps.root"), options, |w| {
            w.put("x", &Named::new("x", "t"))
        })
        .expect("update")
    }

    fn updating(bytes: &[u8]) -> (WritableFile, Shared) {
        let sink = Shared::with(bytes);
        let w = WritableFile::update_in(
            bytes.to_vec(),
            Box::new(sink.clone()),
            UpdateOptions::default().reproducible(true),
        )
        .expect("open");
        (w, sink)
    }

    /// A free segment is taken whole, or with room left for a gap marker,
    /// by a record whose key has its form; what is written there is not
    /// the old file's.
    #[test]
    fn free_space_is_taken_whole_or_with_room_for_a_marker() {
        let (mut w, _sink) = updating(&with_gaps());
        let u = w.update.as_mut().expect("an update");
        assert!(!u.free.is_empty(), "the first update freed something");
        let old_end = u.old_end;
        assert!(old_end.get() > 1100, "{old_end}");
        u.free = vec![seg(1000, 1099)];
        // Two bytes would be left, or more than there are; or the key
        // would have the large form.
        assert_eq!(u.take_free(98, false), None);
        assert_eq!(u.take_free(101, false), None);
        assert_eq!(u.take_free(40, true), None);
        assert_eq!(u.take_free(40, false), Some((FileOffset::new(1000), 60)));
        assert_eq!(u.free, [seg(1040, 1099)]);
        assert_eq!(u.take_free(60, false), Some((FileOffset::new(1040), 0)));
        assert_eq!(u.free, []);

        assert!(w.is_old(FileOffset::new(100)));
        assert!(!w.is_old(FileOffset::new(1000)), "written by this session");
        assert!(!w.is_old(old_end), "past the old end");
    }

    /// A record written into free space is followed by a marker of what is
    /// left of the segment, before anything is committed.
    #[test]
    fn what_is_left_of_a_free_segment_is_marked() {
        let (mut w, sink) = updating(&with_gaps());
        let before = w.update.as_ref().expect("an update").free.clone();
        let small = crate::ToDyn::to_dyn(&Named::new("s", "small"));
        w.put_dyn(0, "s", &small).expect("put");
        let u = w.update.as_ref().expect("an update");
        assert_eq!(u.reused.len(), 1, "the object went into free space");
        let at = u.reused[0];
        let whole = before
            .iter()
            .find(|s| s.first == at)
            .expect("the segment taken");
        let left = u
            .free
            .iter()
            .find(|s| s.last == whole.last)
            .expect("what is left of it");
        assert!(left.first > at);
        let len = i32::try_from(left.last.get() - left.first.get() + 1).expect("small");
        let marker = usize::try_from(left.first.get()).expect("small");
        assert_eq!(sink.bytes()[marker..marker + 4], (-len).to_be_bytes());
    }

    /// An object written and removed in the same update is not freed: it
    /// was never in the file as it was, and its bytes, at the old end, are
    /// left as they are.
    #[test]
    fn what_an_update_writes_and_removes_is_not_freed() {
        let b0 = base("written-removed.root");
        let old_end = open(b0.clone()).header().end;
        let b1 = update(&b0, UpdateOptions::default(), |w| {
            w.put("x", &Named::new("x", "written, then removed"))?;
            w.remove("x")
        })
        .expect("update");
        let f1 = open(b1);
        assert!(f1.keys().all(|k| k.name() != "x"));
        let free = f1.free_list().expect("free list");
        assert!(
            !free.iter().any(|s| s.first <= old_end && old_end <= s.last),
            "{old_end} is listed as free: {:?}",
            free.iter()
                .map(|s| (s.first.get(), s.last.get()))
                .collect::<Vec<_>>()
        );
    }

    /// A directory made by an update stays where it was made: only old
    /// directories that changed move.
    #[test]
    fn a_directory_made_by_an_update_stays_where_it_was_made() {
        let b0 = base("made-here.root");
        let old_end = open(b0.clone()).header().end;
        let b1 = update(&b0, UpdateOptions::default(), |w| {
            let e = w.mkdir("e")?;
            e.put("k", &Named::new("k", "in e"))
        })
        .expect("update");
        let f1 = open(b1);
        let e = f1.keys().find(|k| k.name() == "e").expect("e");
        assert_eq!(e.header().seek_key, old_end);
        assert_eq!(f1.get::<Named>("e/k").expect("e/k").title(), "in e");
    }

    /// The key list of a directory an update moved names the directory's
    /// new place as its parent.
    #[test]
    fn the_key_list_of_a_moved_directory_names_its_new_place() {
        let b0 = base("moved-list.root");
        let before = open(b0.clone()).root().dir_raw("d").expect("d").0;
        let b1 = update(&b0, UpdateOptions::default(), |w| {
            let d = w.mkdir("d")?;
            d.put("m2", &Named::new("m2", "more in d"))
        })
        .expect("update");
        let f1 = open(b1.clone());
        let (record, _) = f1.root().dir_raw("d").expect("d");
        assert_ne!(record.seek_dir, before.seek_dir, "d moved");
        let at = record.seek_keys;
        let raw = b1
            .read_at(at..FileOffset::new(at.get() + u64::from(record.nbytes_keys)))
            .expect("key list");
        let key = KeyHeader::decode(&mut RBuffer::new(&raw, 0)).expect("key");
        assert_eq!(key.seek_pdir, record.seek_dir);
        assert_eq!(f1.get::<Named>("d/m2").expect("d/m2").title(), "more in d");
    }

    /// A tree whose table gives a basket of no size (a damaged one) is
    /// removed without that basket being listed as free: a record of no
    /// bytes is not freed.
    #[test]
    fn a_basket_of_no_size_is_not_freed() {
        let sink = Shared::default();
        let options = WriteOptions::new().compression(Compression::NONE);
        let w = FileWriter::create_in(sink.clone(), "no-size.root", options).expect("create");
        let mut t = w
            .tree::<(i64,)>("t", crate::TreeOptions::new().column_names(["x"]))
            .expect("tree");
        t.extend([(1_i64,), (2,), (3,)]).expect("fill");
        t.finish().expect("tree");
        w.finish().expect("close");
        let mut bytes = sink.bytes();
        let records = open(bytes.clone())
            .tree("t")
            .expect("tree")
            .basket_records();
        assert_eq!(records.len(), 1, "one basket: {records:?}");
        let (seek, nbytes) = records[0];
        // In the tree's key, uncompressed: the basket's size (4 bytes) in
        // `fBasketBytes`, before its position (8 bytes) in `fBasketSeek`.
        let key = open(bytes.clone())
            .keys()
            .find(|k| k.name() == "t")
            .expect("the tree's key")
            .header()
            .clone();
        let start = usize::try_from(key.seek_key.get()).expect("small");
        let end = start + usize::try_from(key.nbytes).expect("small");
        let find = |pattern: &[u8], within: &[u8]| -> Vec<usize> {
            within
                .windows(pattern.len())
                .enumerate()
                .filter(|(_, w)| *w == pattern)
                .map(|(i, _)| i)
                .collect()
        };
        let places = find(&seek.get().to_be_bytes(), &bytes[start..end]);
        assert_eq!(places.len(), 1, "the position is written once: {places:?}");
        let before = &bytes[start..start + places[0]];
        let size = *find(&nbytes.to_be_bytes(), before)
            .last()
            .expect("the size is written before the position");
        bytes[start + size..start + size + 4].fill(0);
        let records = open(bytes.clone())
            .tree("t")
            .expect("tree")
            .basket_records();
        assert_eq!(records, vec![(seek, 0)]);

        let out = update(&bytes, UpdateOptions::default(), |w| w.remove("t")).expect("update");
        let free = open(out).free_list().expect("free list");
        assert!(
            !free.iter().any(|s| s.first <= seek && seek <= s.last),
            "the basket of no size at {seek} is listed as free: {free:?}"
        );
    }
}
