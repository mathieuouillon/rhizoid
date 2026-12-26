//! The writing API: [`FileWriter`] and [`DirWriter`].

use core::fmt;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rhizoid_source::WriteAt;

use super::{UpdateOptions, WritableFile, WriteOptions};
use crate::ColumnWriter;
use crate::columnar::Batch;
use crate::columnar::{Column, FieldType};
use crate::core::error::{Context, Diagnostic, Error, Result, ResultExt};
use crate::element::Row;
use crate::file::File;
use crate::ntuple::{RNTupleOptions, RNTupleWriter};
use crate::streamer::ToDyn;
use crate::tree::write::Target;
use crate::tree::{TreeOptions, TreeWriter};

/// A file being written: a new one ([`create`](Self::create),
/// [`create_in`](Self::create_in)) or an existing one being added to
/// ([`update`](Self::update), [`update_in`](Self::update_in),
/// [`update_xrootd`](Self::update_xrootd)).
///
/// Its methods take `&self`, so several trees and `RNTuple`s are filled
/// side by side; their writers borrow the file, so none outlives it.
/// [`finish`](Self::finish) completes the file: it writes what describes
/// the rest (key lists, class descriptions, the header) and, for an update,
/// commits it. Every tree and `RNTuple` writer must be finished first: one
/// dropped before its `finish` makes the file's `finish` fail.
/// [`abort`](Self::abort) ends the writing without completing the file.
///
/// A file dropped without `finish` or `abort` performs no I/O: dropping
/// it only releases what it holds (its lock, its connection). A new file
/// left so reads as "not closed", which readers (ROOT, and this crate)
/// recover; with [`replace_on_finish`](WriteOptions::replace_on_finish) it
/// is `.NAME.rhizoid-new`, and the file it was to replace is untouched. An
/// update left so is not undone, and the file reads as it was:
/// updated in place, it keeps what the update appended, past the end it
/// refers to, until the next committed update, which gives that space
/// back; with [`copy_on_write`](UpdateOptions::copy_on_write), the copy
/// `.NAME.rhizoid-update` stays next to it, until the next
/// `copy_on_write` update removes it. Only `abort` undoes an update.
///
/// ```
/// use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
/// use rhizoid_io::objects::Named;
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-writer-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("out.root");
///
/// #[derive(rhizoid_io::Root)]
/// struct Hit {
///     x: f32,
/// }
/// #[derive(rhizoid_io::Root)]
/// struct Track {
///     pt: f64,
/// }
///
/// let file = FileWriter::create(&path, WriteOptions::new())?;
/// let mut hits = file.tree::<Hit>("hits", TreeOptions::new())?;
/// let mut tracks = file.tree::<Track>("tracks", TreeOptions::new())?;
/// hits.fill(&Hit { x: 1.0 })?;
/// tracks.fill(&Track { pt: 20.5 })?;
/// hits.finish()?;
/// tracks.finish()?;
/// file.mkdir("meta")?.put("run", &Named::new("run", "2026A"))?;
/// file.finish()?;
///
/// let file = File::open(&path, ReadOptions::new())?;
/// assert_eq!(file.tree("hits")?.len(), 1);
/// assert_eq!(file.get::<Named>("meta/run")?.title(), "2026A");
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[must_use = "a FileWriter must be finished with `finish()` for its file to be complete"]
pub struct FileWriter {
    file: Mutex<Option<WritableFile>>,
}

impl fmt::Debug for FileWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileWriter")
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
}

/// A directory of a file being written: from [`FileWriter::mkdir`] or
/// [`DirWriter::mkdir`]. What it writes goes into that directory.
#[derive(Clone, Copy)]
pub struct DirWriter<'f> {
    file: &'f Mutex<Option<WritableFile>>,
    dir: usize,
}

impl fmt::Debug for DirWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirWriter")
            .field("path", &self.path())
            .finish_non_exhaustive()
    }
}

fn with<T>(
    file: &Mutex<Option<WritableFile>>,
    f: impl FnOnce(&mut WritableFile) -> Result<T>,
) -> Result<T> {
    f(file
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
        .ok_or_else(|| Error::invalid_input("the file is closed"))?)
}

/// The names and the types of a batch's columns.
fn types_of(batch: &Batch) -> Result<Vec<(&str, FieldType)>> {
    batch
        .columns()
        .map(|(name, column)| {
            let ty = FieldType::try_from(column).context(Context::Column(name.to_owned()))?;
            Ok((name, ty))
        })
        .collect()
}

impl<'f> DirWriter<'f> {
    /// The directory's path from the root (`""` for the root).
    pub fn path(&self) -> String {
        self.file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|f| f.dir_path(self.dir))
            .unwrap_or_default()
    }

    /// The directory a path names, made if it is not there, and the name in
    /// it: `"a/b/h"` is `h` in `a/b`.
    fn place<'n>(&self, path: &'n str) -> Result<(DirWriter<'f>, &'n str)> {
        match path.rsplit_once('/') {
            Some((dir, name)) if !name.is_empty() => {
                // No directory is made for a name that cannot be.
                super::check_name(name)?;
                Ok((self.mkdir(dir)?, name))
            }
            _ => Ok((*self, path)),
        }
    }

    /// The same, of a directory that must be there.
    fn place_there<'n>(&self, path: &'n str) -> Result<(DirWriter<'f>, &'n str)> {
        match path.rsplit_once('/') {
            Some((dir, name)) if !name.is_empty() => {
                let dir = with(self.file, |f| f.find_dir(self.dir, dir))?;
                let file = self.file;
                Ok((DirWriter { file, dir }, name))
            }
            _ => Ok((*self, path)),
        }
    }

    /// Where a tree goes: for one that must be there, no directory is made.
    fn place_tree<'n>(
        &self,
        path: &'n str,
        options: &TreeOptions,
    ) -> Result<(DirWriter<'f>, &'n str)> {
        if options.adds_branches() {
            self.place_there(path)
        } else {
            self.place(path)
        }
    }

    /// Writes an object into this directory under `name`, which may be a
    /// path (`"a/b/h"`): the directories it names are made. Writing the
    /// same name again adds a new cycle (`h;2` next to `h;1`), as ROOT
    /// does.
    ///
    /// The key's title is the object's title (`fTitle`), when it has one.
    ///
    /// # Errors
    ///
    /// `InvalidPath` for an empty name or one with `;`; as
    /// [`mkdir`](Self::mkdir) for a path; `AlreadyExists` for a directory of
    /// the name, or a tree or an `RNTuple` being written; `Unsupported` if
    /// the object's class has no known description, if the file has the
    /// class in another layout at the same version, or for an object a
    /// decoder of a hand-written streamer read, or one holding it (copy its
    /// key with [`copy_from`](Self::copy_from)); `InvalidInput` if a member
    /// does not fit it; I/O errors.
    pub fn put<T: ToDyn + ?Sized>(&self, name: &str, object: &T) -> Result<()> {
        let (at, name) = self.place(name)?;
        let object = object.to_dyn();
        with(self.file, |f| f.put_object(at.dir, name, &object))
    }

    /// Copies what `from` has under `path` into this directory, under its own
    /// name: an object, a tree, an `RNTuple`, or a directory and all that is
    /// in it. The last cycle of a name is copied, unless `path` says which
    /// (`"h;1"`); of a directory, all cycles are.
    ///
    /// Baskets and pages are not decompressed and compressed again, so this
    /// is fast; objects keep their bytes, but for what is said below. An `RNTuple` comes with
    /// its attribute sets, and the descriptions of the classes of `from`
    /// come with it.
    ///
    /// What names a place or a process of `from` is rewritten: a tree in an
    /// object comes with its baskets, and references (`TRef`, `TRefArray`)
    /// name their objects' processes (`TProcessID`s), which come too, each
    /// once. A reference to an object of a process that `from` has not names
    /// nothing, as there; those in a tree's baskets keep their numbers. If
    /// `from` has no process and this file has, a tree with a branch of `TRef`
    /// or `TRefArray` is refused, and one with collections of them, which may
    /// be empty, is copied: lost references in these may name other objects. A
    /// process copied into the root directory has the next number free there
    /// (`ProcessID1`), and one that is there is not copied.
    ///
    /// ```
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-copy-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # std::env::set_current_dir(&dir)?;
    /// # let f = FileWriter::create("all.root", WriteOptions::new())?;
    /// # f.put_tree("data/Events", [("x", vec![0.5_f32, 1.5].into())], TreeOptions::new())?;
    /// # f.put_tree("Runs", [("run", vec![1].into())], TreeOptions::new())?;
    /// # f.finish()?;
    /// use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
    ///
    /// let all = File::open("all.root", ReadOptions::new())?;
    /// let f = FileWriter::create("events.root", WriteOptions::new())?;
    /// f.copy_from(&all, "data/Events")?;
    /// f.finish()?;
    ///
    /// assert_eq!(File::open("events.root", ReadOptions::new())?.tree("Events")?.len(), 2);
    /// # std::env::set_current_dir(std::env::temp_dir())?;
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `NotFound`; `AlreadyExists` if this directory has the name;
    /// `Unsupported` for what [`compact`](crate::compact) refuses, for an
    /// object not all decoded that may refer to a process whose number is
    /// another here, for a tree whose baskets may hold references and whose
    /// file's processes have other numbers here (ROOT takes those in a
    /// basket as they are), and for classes that both files describe, but
    /// differently; read and I/O errors.
    pub fn copy_from(&self, from: &File, path: &str) -> Result<()> {
        with(self.file, |f| f.copy_from(self.dir, from, path))
    }

    /// Removes an object from this directory: every cycle of `name`, which
    /// may be a path (`"a/b/h"`), or one (`"h;2"`). In an update, what only
    /// it referred to becomes free space, which later updates write into: a
    /// tree's baskets, an `RNTuple`'s pages, and everything in and under a
    /// directory. Like the rest of an update, nothing is removed until it is
    /// committed.
    ///
    /// Baskets that another tree of the file uses too stay, whatever its name
    /// and directory (ROOT's `t.Write(); t.Write("backup")` makes two trees on
    /// the same baskets), and if it is in a list or another object. To know
    /// which are used, finishing an update that removed a tree or an
    /// `RNTuple` reads every object left in the file and decompresses it, but
    /// not the baskets, nor the pages. Of a directory, this call reads all the
    /// directories in it, and the trees and `RNTuple`s. When it cannot tell, the file keeps the
    /// bytes, unused: no basket and no page is freed if an object cannot be
    /// read, or may hold a tree and is of a class that is not decoded, and
    /// nothing at all if a directory cannot be read. Nor is what is at the
    /// places of the baskets that a tree left in the file has in another file,
    /// which may be this one.
    ///
    /// The file does not get smaller: its free space is reused.
    ///
    /// ```
    /// use rhizoid_io::objects::Named;
    /// use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-remove-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("f.root");
    /// let f = FileWriter::create(&path, WriteOptions::new())?;
    /// f.put("old", &Named::new("old", "to go"))?;
    /// f.put("kept", &Named::new("kept", "to stay"))?;
    /// f.finish()?;
    /// let f = FileWriter::update(&path, UpdateOptions::new())?;
    /// f.remove("old")?;
    /// f.finish()?;
    ///
    /// let file = File::open(&path, ReadOptions::new())?;
    /// assert!(!file.contains("old") && file.contains("kept"));
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `NotFound` for a name the directory does not have; `ClassMismatch`
    /// for a path through what is not a directory; `InvalidPath` for a bad
    /// name or cycle; `InvalidInput` for a directory this update has written
    /// to, and for a tree or an `RNTuple` being written; read and format
    /// errors of what is removed.
    pub fn remove(&self, name: &str) -> Result<()> {
        let (at, name) = self.place_there(name)?;
        with(self.file, |f| f.remove(at.dir, name))
    }

    /// Creates a subdirectory and the missing ones above it (`"b/c"`), as
    /// `std::fs::create_dir_all` does, or finds it if it exists.
    ///
    /// # Errors
    ///
    /// `InvalidPath` for a component with `;` (empty ones are passed over);
    /// `ClassMismatch`
    /// if a component names an object that is not a directory; I/O errors.
    pub fn mkdir(&self, path: &str) -> Result<DirWriter<'f>> {
        let dir = with(self.file, |f| f.mkdir_in(self.dir, path))?;
        Ok(DirWriter {
            file: self.file,
            dir,
        })
    }

    /// Starts a tree of `R` rows, a `#[derive(Root)]` type, in this
    /// directory; see [`TreeWriter`]. In an update, to extend the tree of
    /// that name or add branches to it, see [`TreeOptions::if_exists`].
    ///
    /// # Errors
    ///
    /// `AlreadyExists` for a name that is taken; `InvalidInput` for a tuple row (name its branches with
    /// [`TreeOptions::column_names`]), bad or duplicate branch names, or,
    /// in an update, an existing tree with other branches; `NotFound` to add
    /// branches to a tree that is not there; `Unsupported` for fields that
    /// cannot be written (`Value`), for a class the file has otherwise at
    /// the same version, and for an existing tree whose entries are not all
    /// in baskets.
    pub fn tree<R: Row>(&self, name: &str, options: TreeOptions) -> Result<TreeWriter<'f, R>> {
        let (at, name) = self.place_tree(name, &options)?;
        TreeWriter::new(Target::scope(self.file, at.dir), name, options)
    }

    /// Starts a tree whose branches are named and typed here, written a
    /// batch of columns at a time; see [`ColumnWriter`].
    ///
    /// # Errors
    ///
    /// `Unsupported` for a column of a type a tree has no branch for; those
    /// of [`TreeOptions::counters`]; as [`tree`](Self::tree).
    pub fn tree_columns(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: TreeOptions,
    ) -> Result<ColumnWriter<'f>> {
        let (at, name) = self.place_tree(name, &options)?;
        ColumnWriter::tree(Target::scope(self.file, at.dir), name, columns, options)
    }

    /// Writes a whole tree of these columns, a branch for each, named and
    /// typed as they are, with `options` (its compression, basket size,
    /// what to do if the name is taken), as [`tree_columns`](Self::tree_columns).
    ///
    /// ```
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-put-tree-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("t.root");
    /// use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
    ///
    /// let (x, pt) = (vec![0.5_f32, 1.5], vec![vec![41.5_f64], vec![]]);
    /// let f = FileWriter::create(&path, WriteOptions::new())?;
    /// f.put_tree("Events", [("x", x.into()), ("pt", pt.into())], TreeOptions::new())?;
    /// f.finish()?;
    /// # let tree = File::open(&path, ReadOptions::new())?.tree("Events")?;
    /// # assert_eq!((tree.len(), tree.column::<f32>("x")?.read(..)?), (2, vec![0.5, 1.5]));
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `InvalidInput` for columns of different lengths, two of one name, or
    /// lists that disagree with their counter; as
    /// [`tree_columns`](Self::tree_columns).
    /// Whatever the error, nothing of the tree is in the file, and its
    /// name is free again.
    pub fn put_tree<S: Into<String>>(
        &self,
        name: &str,
        columns: impl IntoIterator<Item = (S, Column)>,
        options: TreeOptions,
    ) -> Result<()> {
        let batch = Batch::from_columns(columns)?;
        let mut writer = self.tree_columns(name, &types_of(&batch)?, options)?;
        // A call that fails leaves nothing behind: the name is free again.
        if let Err(e) = writer.write(&batch) {
            writer.discard();
            return Err(e);
        }
        writer.finish()
    }

    /// Writes a whole `RNTuple` of these columns, a field for each, with
    /// `options`; see [`put_tree`](Self::put_tree).
    ///
    /// # Errors
    ///
    /// As [`put_tree`](Self::put_tree) and [`rntuple`](Self::rntuple).
    pub fn put_rntuple<S: Into<String>>(
        &self,
        name: &str,
        columns: impl IntoIterator<Item = (S, Column)>,
        options: RNTupleOptions,
    ) -> Result<()> {
        let batch = Batch::from_columns(columns)?;
        let mut writer = self.rntuple_columns(name, &types_of(&batch)?, options)?;
        // A call that fails leaves nothing behind: the name is free again.
        if let Err(e) = writer.write(&batch) {
            writer.discard();
            return Err(e);
        }
        writer.finish()
    }

    /// Starts an `RNTuple` whose fields are named and typed here, written
    /// a batch of columns at a time; see [`ColumnWriter`].
    ///
    /// # Errors
    ///
    /// As [`tree_columns`](Self::tree_columns) and
    /// [`rntuple`](Self::rntuple).
    pub fn rntuple_columns(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: RNTupleOptions,
    ) -> Result<ColumnWriter<'f>> {
        let (at, name) = self.place(name)?;
        ColumnWriter::rntuple(Target::scope(self.file, at.dir), name, columns, options)
    }

    /// Starts an `RNTuple` of `R` entries, a `#[derive(Root)]` type, in this
    /// directory; see [`RNTupleWriter`]. In an update, to continue the
    /// `RNTuple` of that name, see [`RNTupleOptions::if_exists`].
    ///
    /// # Errors
    ///
    /// `AlreadyExists` for a name that is taken; `InvalidInput` for a tuple row (name its fields with
    /// [`RNTupleOptions::column_names`]) or bad or duplicate field names, or
    /// for an `RNTuple` the file has with other fields; `Unsupported` for
    /// fields that cannot be written (`Value`), or for an `RNTuple` the
    /// file has with a schema extension; I/O errors writing the header.
    pub fn rntuple<R: Row>(
        &self,
        name: &str,
        options: RNTupleOptions,
    ) -> Result<RNTupleWriter<'f, R>> {
        let (at, name) = self.place(name)?;
        RNTupleWriter::new(Target::scope(self.file, at.dir), name, options)
    }
}

impl FileWriter {
    pub(super) fn from_file(file: WritableFile) -> Self {
        Self {
            file: Mutex::new(Some(file)),
        }
    }

    /// Creates a file, with `options` ([`WriteOptions::new`] for the default
    /// ones). A file already at `path` is emptied at once, and is lost even
    /// if the writing then fails; with
    /// [`WriteOptions::replace_on_finish`], it stays as it is until
    /// [`finish`](Self::finish) puts the new one in its place.
    ///
    /// The file is locked until it is finished, against other writers.
    ///
    /// # Errors
    ///
    /// I/O errors creating or writing the file; `Io` if another writer holds
    /// it, which is then left as it is. With `replace_on_finish`,
    /// `InvalidInput` for a path that is not a regular file's (a directory,
    /// a device, a pipe, a link to a file that is not there).
    pub fn create(path: impl AsRef<Path>, options: WriteOptions) -> Result<Self> {
        WritableFile::create(path.as_ref(), options).map(Self::from_file)
    }

    /// Starts a file in any [`WriteAt`] sink, under the given file name,
    /// with `options`.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink; `Unsupported` with
    /// [`WriteOptions::replace_on_finish`], which is for files created at a
    /// path.
    pub fn create_in(
        sink: impl WriteAt + 'static,
        name: impl Into<String>,
        options: WriteOptions,
    ) -> Result<Self> {
        if options.replace_on_finish {
            return Err(Error::unsupported(
                "`replace_on_finish` writes a local file, then renames it over the one it \
                 replaces, which a sink cannot do: leave the option out (a sink that sends the \
                 file whole at `finish` replaces nothing before), or write the file here with \
                 `FileWriter::create`, and send it once it is finished",
            ));
        }
        WritableFile::to_sink(Box::new(sink), name, options).map(Self::from_file)
    }

    /// Opens an existing file to add to it, with `options`
    /// ([`UpdateOptions::new`] for the default ones): objects, directories,
    /// trees and `RNTuple`s, new or extended
    /// ([`IfExists::Extend`](crate::IfExists::Extend)).
    ///
    /// **All or nothing**: the file reads as it was until
    /// [`finish`](Self::finish) commits the update. If the commit fails,
    /// nothing is committed, and the update is undone: the file gets its
    /// size back. [`abort`](Self::abort) undoes it too. A writer dropped
    /// without either commits nothing, and the file reads as it was, but
    /// nothing is undone (see [`FileWriter`]). The file is locked against
    /// other writers while it is updated. See [`UpdateOptions`] for files
    /// on storage without atomic sector writes.
    ///
    /// ```
    /// use rhizoid_io::objects::Named;
    /// use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-update-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("run.root");
    /// let file = FileWriter::create(&path, WriteOptions::new())?;
    /// file.put("first", &Named::new("first", "written first"))?;
    /// file.finish()?;
    ///
    /// let file = FileWriter::update(&path, UpdateOptions::new())?;
    /// file.put("second", &Named::new("second", "added later"))?;
    /// file.finish()?; // committed here
    ///
    /// let file = File::open(&path, ReadOptions::new())?;
    /// assert!(file.contains("first") && file.contains("second"));
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// I/O errors opening the file; `Unsupported` for a file that was not
    /// closed, or whose layout the update cannot commit atomically without
    /// [`UpdateOptions::copy_on_write`]; `Io` if another writer holds it; the
    /// system's error where files cannot be locked.
    pub fn update(path: impl AsRef<Path>, options: UpdateOptions) -> Result<Self> {
        WritableFile::update(path.as_ref(), options).map(Self::from_file)
    }

    /// Updates a file read through `source` and written through `sink`,
    /// which must be the same bytes (an in-memory file, a test double):
    /// the sink is given the length of the source when the update opens,
    /// so a sink longer than the source loses its end.
    /// The sink must support [`WriteAt::sync`], and [`WriteAt::set_len`],
    /// which gives the file its size back when the update is aborted.
    /// Nothing is locked, and `copy_on_write` does not apply.
    ///
    /// # Errors
    ///
    /// As [`update`](Self::update). `Unsupported` for a sink that cannot
    /// be given a size: one that sends whole files, such as
    /// [`HttpSink`](crate::io::HttpSink), would replace the file with what
    /// the update wrote.
    pub fn update_in(
        source: impl rhizoid_source::ReadAt + 'static,
        sink: impl WriteAt + 'static,
        options: UpdateOptions,
    ) -> Result<Self> {
        WritableFile::update_in(source, Box::new(sink), options).map(Self::from_file)
    }

    /// Opens the file at `url` on an XRootD server (`root://`, or `roots://`
    /// with the `xrootd-tls` feature) to add to it in place, with `xrootd`'s
    /// options for the server and `options` for the update. It is read and
    /// written through one connection, which holds the file open until the
    /// writer is finished or aborted.
    ///
    /// ```no_run
    /// use rhizoid_io::io::XrootdOptions;
    /// use rhizoid_io::objects::Named;
    /// use rhizoid_io::{FileWriter, UpdateOptions};
    ///
    /// let url = "root://storage.example.org//store/user/run.root";
    /// let file = FileWriter::update_xrootd(url, XrootdOptions::new(), UpdateOptions::new())?;
    /// file.put("note", &Named::new("note", "added over XRootD"))?;
    /// file.finish()?; // committed here
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// The commit is a local update's: nothing the file refers to is
    /// written over before it, every step is synced (`kXR_sync`), and it
    /// is the write of 60 bytes. What differs:
    ///
    /// - The server keeps others out: an XRootD server lets one client have
    ///   a file open for writing, and no reader meanwhile. An update of a
    ///   file being read is refused, and so is a read of a file being
    ///   updated.
    /// - [`abort`](Self::abort) truncates the file on the
    ///   server (`kXR_truncate`). If the connection is lost, it cannot: the
    ///   file keeps what was appended, past the end it refers to, and
    ///   reads as it was. A writer dropped without `finish` or `abort` is
    ///   not undone either: nothing is sent from a `Drop`, which only ends
    ///   the connection (the server closes the file with it).
    /// - That a write of 60 bytes happens whole, or not at all, is the
    ///   server's storage to promise: a disk does; storage that spreads a
    ///   file over several servers may not.
    /// - `copy_on_write` is refused (`Unsupported`): the server has no copy
    ///   of a file to make.
    /// - Each read is a round trip. Opening walks the file, which takes about
    ///   one for each record that is large, or far from the one before.
    ///   [`finish`](Self::finish) reads every directory of the file, a level
    ///   at a time: about two for each level, and more past 8 MiB of
    ///   them, or 1,024 that lie apart.
    ///   After a tree or an `RNTuple` was removed it reads every object too,
    ///   8 MiB at a time, and a few times for each `RNTuple` left.
    ///   [`remove`](DirWriter::remove) of a directory takes about two for
    ///   each level in it: one directory is quicker to remove than what is
    ///   in it, name by name.
    ///
    /// # Errors
    ///
    /// As [`update`](Self::update); I/O errors of the server (the file is
    /// not there, it is open elsewhere, the login is refused), with the
    /// URL.
    #[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
    pub fn update_xrootd(
        url: &str,
        xrootd: crate::io::XrootdOptions,
        options: UpdateOptions,
    ) -> Result<Self> {
        super::update::open_xrootd(url, xrootd, options).map(Self::from_file)
    }

    /// The root directory.
    fn root(&self) -> DirWriter<'_> {
        DirWriter {
            file: &self.file,
            dir: 0,
        }
    }

    /// The file's name.
    pub fn name(&self) -> String {
        self.file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|f| f.name.clone())
            .unwrap_or_default()
    }

    /// Writes an object into the root directory; see [`DirWriter::put`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::put`].
    pub fn put<T: ToDyn + ?Sized>(&self, name: &str, object: &T) -> Result<()> {
        self.root().put(name, object)
    }

    /// Removes an object from the root directory; see [`DirWriter::remove`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::remove`].
    pub fn remove(&self, name: &str) -> Result<()> {
        self.root().remove(name)
    }

    /// Creates a directory and the missing ones above it (`"a/b"`), as
    /// `std::fs::create_dir_all` does, or finds it if it exists.
    ///
    /// # Errors
    ///
    /// As [`DirWriter::mkdir`].
    pub fn mkdir(&self, path: &str) -> Result<DirWriter<'_>> {
        self.root().mkdir(path)
    }

    /// Starts a tree of `R` rows, a `#[derive(Root)]` type, in the root
    /// directory; see [`DirWriter::tree`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::tree`].
    pub fn tree<R: Row>(&self, name: &str, options: TreeOptions) -> Result<TreeWriter<'_, R>> {
        self.root().tree(name, options)
    }

    /// Starts a tree of columns named and typed here, in the root
    /// directory; see [`DirWriter::tree_columns`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::tree_columns`].
    pub fn tree_columns(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: TreeOptions,
    ) -> Result<ColumnWriter<'_>> {
        self.root().tree_columns(name, columns, options)
    }

    /// Copies what `from` has under `path` into the root directory; see
    /// [`DirWriter::copy_from`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::copy_from`].
    pub fn copy_from(&self, from: &File, path: &str) -> Result<()> {
        self.root().copy_from(from, path)
    }

    /// Writes a whole tree of these columns into the root directory; see
    /// [`DirWriter::put_tree`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::put_tree`].
    pub fn put_tree<S: Into<String>>(
        &self,
        name: &str,
        columns: impl IntoIterator<Item = (S, Column)>,
        options: TreeOptions,
    ) -> Result<()> {
        self.root().put_tree(name, columns, options)
    }

    /// Writes a whole `RNTuple` of these columns into the root directory;
    /// see [`DirWriter::put_rntuple`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::put_rntuple`].
    pub fn put_rntuple<S: Into<String>>(
        &self,
        name: &str,
        columns: impl IntoIterator<Item = (S, Column)>,
        options: RNTupleOptions,
    ) -> Result<()> {
        self.root().put_rntuple(name, columns, options)
    }

    /// Starts an `RNTuple` of columns named and typed here, in the root
    /// directory; see [`DirWriter::rntuple_columns`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::rntuple_columns`].
    pub fn rntuple_columns(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: RNTupleOptions,
    ) -> Result<ColumnWriter<'_>> {
        self.root().rntuple_columns(name, columns, options)
    }

    /// Starts an `RNTuple` of `R` entries, a `#[derive(Root)]` type, in the
    /// root directory; see [`DirWriter::rntuple`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::rntuple`].
    pub fn rntuple<R: Row>(
        &self,
        name: &str,
        options: RNTupleOptions,
    ) -> Result<RNTupleWriter<'_, R>> {
        self.root().rntuple(name, options)
    }

    /// Completes the file: writes the key lists, the class descriptions
    /// and the header, and syncs; for an update, commits it; with
    /// [`WriteOptions::replace_on_finish`], renames the new file over the
    /// one it replaces.
    ///
    /// An update that changed something reads every directory of the file for
    /// this, to free only what nothing uses, and after the
    /// [removal](DirWriter::remove) of a tree or an `RNTuple`, every object
    /// too.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink, and in an update of the source. On such an
    /// error a new file stays marked "not closed", and an update is undone,
    /// as [`abort`](Self::abort) does. With `replace_on_finish`, the new file is removed, and the
    /// error says that the one it was to replace is as it was. If only the
    /// rename fails, the new file is whole, and stays beside it: the error
    /// says where. If the directory cannot be synced after the rename, the
    /// new file is in place, which the error says.
    ///
    /// `InvalidInput` naming each tree or `RNTuple` whose writer was
    /// dropped before its `finish`. The file is then not completed, as
    /// `abort` does: a new file is left "not closed" (nothing is synced, so
    /// a sink that uploads on sync, such as an object store's, uploads
    /// nothing), or removed with `replace_on_finish`, and an update is
    /// undone. [`File::open`] recovers what was finished in a new file left
    /// so, with a diagnostic.
    pub fn finish(self) -> Result<()> {
        self.finish_reported().map(drop)
    }

    /// As [`finish`](Self::finish), and says whether an update kept bytes it
    /// no longer needs, and why: something left in the file could not be
    /// read, and may use them ([`DiagnosticKind::SpaceKept`]). The file is
    /// whole all the same, only longer than it could be;
    /// [`compact`](crate::compact) makes one without them, if it can read
    /// the file. `None` if nothing was kept so, and for a new file.
    ///
    /// ```
    /// use rhizoid_io::{FileWriter, UpdateOptions, WriteOptions};
    /// use rhizoid_io::objects::Named;
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-kept-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("out.root");
    /// # let f = FileWriter::create(&path, WriteOptions::new())?;
    /// # f.put("a", &Named::new("a", ""))?;
    /// # f.finish()?;
    ///
    /// let file = FileWriter::update(&path, UpdateOptions::new())?;
    /// file.remove("a")?;
    /// if let Some(kept) = file.finish_reported()? {
    ///     eprintln!("{kept}");
    /// }
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`finish`](Self::finish).
    ///
    /// [`DiagnosticKind::SpaceKept`]: crate::DiagnosticKind::SpaceKept
    pub fn finish_reported(self) -> Result<Option<Diagnostic>> {
        self.file
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or_else(|| Error::invalid_input("the file is closed"))?
            .close_reported()
    }

    /// Ends the writing without completing the file. An update is undone:
    /// the copy of a [`copy_on_write`](UpdateOptions::copy_on_write)
    /// update is removed, and a file updated in place gets its size back
    /// (through the sink, for [`update_in`](Self::update_in); on the server,
    /// for [`update_xrootd`](Self::update_xrootd)), so it reads as it was. A new
    /// file is left as it is, marked "not closed", and not synced: a sink
    /// that uploads on sync uploads nothing; with
    /// [`WriteOptions::replace_on_finish`], it is removed, and the file it
    /// was to replace is as it was. Then the sink is closed
    /// ([`WriteAt::close`]): a file on an XRootD server is let go at once.
    ///
    /// ```
    /// use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};
    /// use rhizoid_io::objects::Named;
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-abort-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("out.root");
    /// # let f = FileWriter::create(&path, WriteOptions::new())?;
    /// # f.put("a", &Named::new("a", ""))?;
    /// # f.finish()?;
    ///
    /// let file = FileWriter::update(&path, UpdateOptions::new())?;
    /// file.put("b", &Named::new("b", ""))?;
    /// file.abort()?;
    ///
    /// assert!(File::open(&path, ReadOptions::new())?.get::<Named>("b").is_err());
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `Io` if the update cannot be undone (the copy removed, or the file
    /// truncated), the new file of `replace_on_finish` cannot be removed, or
    /// the sink cannot be closed; both, the undoing first, if neither can.
    /// The error names the file. A file that cannot be given its size back
    /// still reads as it was: what the update appended is past the end it
    /// refers to, until the next committed update.
    pub fn abort(self) -> Result<()> {
        self.file
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or_else(|| Error::invalid_input("the file is closed"))?
            .abort()
    }
}
