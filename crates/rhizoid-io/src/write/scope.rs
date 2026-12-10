//! The writing API: [`FileWriter`], [`DirWriter`], [`create`], [`update`].

use core::fmt;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rhizoid_source::WriteAt;

use super::{UpdateOptions, WritableFile, WriteOptions};
use crate::ColumnWriter;
use crate::columnar::Batch;
use crate::columnar::{Column, FieldType};
use crate::core::error::{Context, Error, Result, ResultExt};
use crate::element::Row;
use crate::file::File;
use crate::ntuple::{RNTupleOptions, RNTupleWriter};
use crate::streamer::ToDyn;
use crate::tree::write::Target;
use crate::tree::{TreeOptions, TreeWriter};

/// A file being written: a new one ([`create`](Self::create)) or an
/// existing one being added to ([`update`](Self::update)).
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
/// recover. An update left so is not undone, and the file reads as it was:
/// updated in place, it keeps what the update appended, past the end it
/// refers to, until the next committed update, which gives that space
/// back; with [`copy_on_write`](UpdateOptions::copy_on_write), the copy
/// `.NAME.rhizoid-update` stays next to it, until the next
/// `copy_on_write` update removes it. Only `abort` undoes an update.
///
/// ```
/// use rhizoid_io::FileWriter;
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
/// let file = FileWriter::create(&path)?;
/// let mut hits = file.tree::<Hit>("hits")?;
/// let mut tracks = file.tree::<Track>("tracks")?;
/// hits.fill(&Hit { x: 1.0 })?;
/// tracks.fill(&Track { pt: 20.5 })?;
/// hits.finish()?;
/// tracks.finish()?;
/// file.mkdir("meta")?.put("run", &Named::new("run", "2026A"))?;
/// file.finish()?;
///
/// let file = rhizoid_io::File::open(&path)?;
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
        with(self.file, |f| f.put_dyn(at.dir, name, &object))
    }

    /// Copies what `from` has under `path` into this directory, under its own
    /// name: an object, a tree, an `RNTuple`, or a directory and all that is
    /// in it. The last cycle of a name is copied, unless `path` says which
    /// (`"h;1"`); of a directory, all cycles are.
    ///
    /// Nothing is decompressed and compressed again: baskets, pages and
    /// objects keep their bytes, so this is fast. An `RNTuple` comes with
    /// its attribute sets, and the descriptions of the classes of `from`
    /// come with it.
    ///
    /// ```
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-copy-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # std::env::set_current_dir(&dir)?;
    /// # rhizoid_io::create("all.root", |f| {
    /// #     f.put_tree("data/Events", [("x", vec![0.5_f32, 1.5].into())])?;
    /// #     f.put_tree("Runs", [("run", vec![1].into())])
    /// # })?;
    /// let all = rhizoid_io::File::open("all.root")?;
    /// rhizoid_io::create("events.root", |f| f.copy_from(&all, "data/Events"))?;
    ///
    /// assert_eq!(rhizoid_io::File::open("events.root")?.tree("Events")?.len(), 2);
    /// # std::env::set_current_dir(std::env::temp_dir())?;
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `NotFound`; `AlreadyExists` if this directory has the name;
    /// `Unsupported` for what [`compact`](crate::compact) refuses, and for
    /// classes that both files describe, but differently; read and I/O
    /// errors.
    pub fn copy_from(&self, from: &File, path: &str) -> Result<()> {
        with(self.file, |f| f.copy_from(self.dir, from, path))
    }

    /// Removes an object from this directory: every cycle of `name`, which
    /// may be a path (`"a/b/h"`), or one (`"h;2"`). In an update, what only
    /// it referred to becomes free space, which this update and later ones
    /// write into: a tree's baskets, an `RNTuple`'s pages, and everything in
    /// and under a directory. Like the rest of an update, nothing is removed until it
    /// is committed.
    ///
    /// The file does not get smaller: its free space is reused.
    ///
    /// ```
    /// use rhizoid_io::objects::Named;
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-remove-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("f.root");
    /// rhizoid_io::create(&path, |f| {
    ///     f.put("old", &Named::new("old", "to go"))?;
    ///     f.put("kept", &Named::new("kept", "to stay"))
    /// })?;
    /// rhizoid_io::update(&path, |f| f.remove("old"))?;
    ///
    /// let file = rhizoid_io::File::open(&path)?;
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
    pub fn tree<R: Row>(&self, name: &str) -> Result<TreeWriter<'f, R>> {
        self.tree_with(name, TreeOptions::default())
    }

    /// [`tree`](Self::tree) with options: a title, the size of clusters and
    /// baskets, the branch names of a tuple row.
    ///
    /// # Errors
    ///
    /// As [`tree`](Self::tree).
    pub fn tree_with<R: Row>(&self, name: &str, options: TreeOptions) -> Result<TreeWriter<'f, R>> {
        let (at, name) = self.place_tree(name, &options)?;
        TreeWriter::new(Target::scope(self.file, at.dir), name, options)
    }

    /// Starts a tree whose branches are named and typed here, written a
    /// batch of columns at a time; see [`ColumnWriter`].
    ///
    /// # Errors
    ///
    /// `Unsupported` for a column of a type a tree has no branch for; as
    /// [`tree`](Self::tree).
    pub fn tree_columns(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
    ) -> Result<ColumnWriter<'f>> {
        self.tree_columns_with(name, columns, TreeOptions::default())
    }

    /// [`tree_columns`](Self::tree_columns) with options.
    ///
    /// # Errors
    ///
    /// As [`tree_columns`](Self::tree_columns).
    pub fn tree_columns_with(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: TreeOptions,
    ) -> Result<ColumnWriter<'f>> {
        let (at, name) = self.place_tree(name, &options)?;
        ColumnWriter::tree(Target::scope(self.file, at.dir), name, columns, options)
    }

    /// Writes a whole tree of these columns, a branch for each, named and
    /// typed as they are.
    ///
    /// ```
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-put-tree-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("t.root");
    /// let (x, pt) = (vec![0.5_f32, 1.5], vec![vec![41.5_f64], vec![]]);
    /// rhizoid_io::create(&path, |f| f.put_tree("Events", [("x", x.into()), ("pt", pt.into())]))?;
    /// # let tree = rhizoid_io::File::open(&path)?.tree("Events")?;
    /// # assert_eq!((tree.len(), tree.column::<f32>("x")?.read(..)?), (2, vec![0.5, 1.5]));
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `InvalidInput` for columns of different lengths, or two of one name;
    /// `Unsupported` for one of a type a tree has no branch for; as
    /// [`tree`](Self::tree).
    /// Whatever the error, nothing of the tree is in the file, and its
    /// name is free again.
    pub fn put_tree<S: Into<String>>(
        &self,
        name: &str,
        columns: impl IntoIterator<Item = (S, Column)>,
    ) -> Result<()> {
        let batch = Batch::from_columns(columns)?;
        let mut writer = self.tree_columns(name, &types_of(&batch)?)?;
        // A call that fails leaves nothing behind: the name is free again.
        if let Err(e) = writer.write(&batch) {
            writer.discard();
            return Err(e);
        }
        writer.finish()
    }

    /// Writes a whole `RNTuple` of these columns, a field for each; see
    /// [`put_tree`](Self::put_tree).
    ///
    /// # Errors
    ///
    /// As [`put_tree`](Self::put_tree) and [`rntuple`](Self::rntuple).
    pub fn put_rntuple<S: Into<String>>(
        &self,
        name: &str,
        columns: impl IntoIterator<Item = (S, Column)>,
    ) -> Result<()> {
        let batch = Batch::from_columns(columns)?;
        let mut writer = self.rntuple_columns(name, &types_of(&batch)?)?;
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
    ) -> Result<ColumnWriter<'f>> {
        self.rntuple_columns_with(name, columns, RNTupleOptions::default())
    }

    /// [`rntuple_columns`](Self::rntuple_columns) with options.
    ///
    /// # Errors
    ///
    /// As [`rntuple_columns`](Self::rntuple_columns).
    pub fn rntuple_columns_with(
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
    pub fn rntuple<R: Row>(&self, name: &str) -> Result<RNTupleWriter<'f, R>> {
        self.rntuple_with(name, RNTupleOptions::default())
    }

    /// [`rntuple`](Self::rntuple) with options: a description, the size of
    /// clusters and pages, the field names of a tuple row.
    ///
    /// # Errors
    ///
    /// As [`rntuple`](Self::rntuple).
    pub fn rntuple_with<R: Row>(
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

    /// Creates (or truncates) a file, with the default options; see
    /// [`WriteOptions::create`] for others.
    ///
    /// The file is locked until it is finished, against other writers.
    ///
    /// # Errors
    ///
    /// I/O errors creating or writing the file; `Io` if another writer holds
    /// it, which is then left as it is.
    pub fn create(path: impl AsRef<Path>) -> Result<Self> {
        WriteOptions::new().create(path)
    }

    /// Opens an existing file to add to it: objects, directories, trees and
    /// `RNTuple`s, new or extended. Nothing the file refers
    /// to changes until [`finish`](Self::finish) commits; see [`update`]
    /// for what that promises, and [`UpdateOptions::update`] for options.
    ///
    /// # Errors
    ///
    /// As [`update`].
    pub fn update(path: impl AsRef<Path>) -> Result<Self> {
        UpdateOptions::new().update(path)
    }

    /// Starts a file in any [`WriteAt`] sink, under the given file name,
    /// with the default options; see [`WriteOptions::to_sink`] for others.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink.
    pub fn to_sink(sink: Box<dyn WriteAt>, name: impl Into<String>) -> Result<Self> {
        WriteOptions::new().to_sink(sink, name)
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
    pub fn tree<R: Row>(&self, name: &str) -> Result<TreeWriter<'_, R>> {
        self.root().tree(name)
    }

    /// [`tree`](Self::tree) with options; see [`DirWriter::tree_with`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::tree`].
    pub fn tree_with<R: Row>(&self, name: &str, options: TreeOptions) -> Result<TreeWriter<'_, R>> {
        self.root().tree_with(name, options)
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
    ) -> Result<ColumnWriter<'_>> {
        self.root().tree_columns(name, columns)
    }

    /// [`tree_columns`](Self::tree_columns) with options.
    ///
    /// # Errors
    ///
    /// As [`DirWriter::tree_columns`].
    pub fn tree_columns_with(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: TreeOptions,
    ) -> Result<ColumnWriter<'_>> {
        self.root().tree_columns_with(name, columns, options)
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
    ) -> Result<()> {
        self.root().put_tree(name, columns)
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
    ) -> Result<()> {
        self.root().put_rntuple(name, columns)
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
    ) -> Result<ColumnWriter<'_>> {
        self.root().rntuple_columns(name, columns)
    }

    /// [`rntuple_columns`](Self::rntuple_columns) with options.
    ///
    /// # Errors
    ///
    /// As [`DirWriter::rntuple_columns`].
    pub fn rntuple_columns_with(
        &self,
        name: &str,
        columns: &[(&str, FieldType)],
        options: RNTupleOptions,
    ) -> Result<ColumnWriter<'_>> {
        self.root().rntuple_columns_with(name, columns, options)
    }

    /// Starts an `RNTuple` of `R` entries, a `#[derive(Root)]` type, in the
    /// root directory; see [`DirWriter::rntuple`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::rntuple`].
    pub fn rntuple<R: Row>(&self, name: &str) -> Result<RNTupleWriter<'_, R>> {
        self.root().rntuple(name)
    }

    /// [`rntuple`](Self::rntuple) with options; see
    /// [`DirWriter::rntuple_with`].
    ///
    /// # Errors
    ///
    /// As [`DirWriter::rntuple`].
    pub fn rntuple_with<R: Row>(
        &self,
        name: &str,
        options: RNTupleOptions,
    ) -> Result<RNTupleWriter<'_, R>> {
        self.root().rntuple_with(name, options)
    }

    /// Completes the file: writes the key lists, the class descriptions
    /// and the header, and syncs; for an update, commits it.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink. On such an error a new file stays marked
    /// "not closed", and an update is undone, as [`abort`](Self::abort)
    /// does.
    ///
    /// `InvalidInput` naming each tree or `RNTuple` whose writer was
    /// dropped before its `finish`. The file is then not completed, as
    /// `abort` does: a new file is left "not closed" (nothing is synced, so
    /// a sink that uploads on sync, such as an object store's, uploads
    /// nothing), and an update is undone. [`File::open`] recovers what was
    /// finished in a new file, with a diagnostic.
    pub fn finish(self) -> Result<()> {
        self.file
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or_else(|| Error::invalid_input("the file is closed"))?
            .close()
    }

    /// Ends the writing without completing the file. An update is undone:
    /// the copy of a [`copy_on_write`](UpdateOptions::copy_on_write)
    /// update is removed, and a file updated in place gets its size back
    /// (through the sink, for [`UpdateOptions::update_in`]; on the server,
    /// for [`UpdateOptions::update_xrootd`]), so it reads as it was. A new
    /// file is left as it is, marked "not closed", and not synced: a sink
    /// that uploads on sync uploads nothing. Then the sink is closed
    /// ([`WriteAt::close`]): a file on an XRootD server is let go at once.
    ///
    /// ```
    /// use rhizoid_io::FileWriter;
    /// use rhizoid_io::objects::Named;
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-abort-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("out.root");
    /// # rhizoid_io::create(&path, |f| f.put("a", &Named::new("a", "")))?;
    ///
    /// let file = FileWriter::update(&path)?;
    /// file.put("b", &Named::new("b", ""))?;
    /// file.abort()?;
    ///
    /// assert!(rhizoid_io::File::open(&path)?.get::<Named>("b").is_err());
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `Io` if the update cannot be undone (the copy removed, or the file
    /// truncated), or the sink cannot be closed; both, the undoing first,
    /// if neither can. The error names the file. A file that cannot be
    /// given its size back still reads as it was: what the update appended
    /// is past the end it refers to, until the next committed update.
    pub fn abort(self) -> Result<()> {
        self.file
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or_else(|| Error::invalid_input("the file is closed"))?
            .abort()
    }

    /// Runs `body` on the file, then finishes it, returning `body`'s
    /// result: what [`create`] and [`update`] do, for a file opened with
    /// options.
    ///
    /// If `body` returns an error, `scope` calls [`abort`](Self::abort):
    /// a new file is left "not closed" (what was finished in it is
    /// recovered by [`File::open`], with a diagnostic), and an update is
    /// undone. The error returned is `body`'s; an error undoing an update
    /// is lost there (`body`'s error is of any type), so call `abort`
    /// yourself to see it. If `body` panics, nothing is aborted: the file
    /// is dropped, as the type's documentation says, and an update is not
    /// undone, though the file reads as it was (what it appended stays
    /// past its end, or, with `copy_on_write`, its copy is left).
    ///
    /// # Errors
    ///
    /// `body`'s own error, or an error finishing the file.
    pub fn scope<T, E>(
        self,
        body: impl FnOnce(&Self) -> core::result::Result<T, E>,
    ) -> core::result::Result<T, E>
    where
        E: From<Error>,
    {
        match body(&self) {
            Ok(v) => {
                self.finish()?;
                Ok(v)
            }
            Err(e) => {
                // The body's error is the one to report, and `E` cannot
                // say a second one: the file is neither completed nor
                // committed.
                let _ = self.abort();
                Err(e)
            }
        }
    }
}

/// Creates a file, runs `body`, then finishes it, returning `body`'s
/// result.
///
/// If `body` returns an error, the file is not completed: it is left "not
/// closed", and `body`'s error is returned. [`File::open`] recovers the
/// objects put, and the trees and `RNTuple`s finished, before the error,
/// with a diagnostic; a tree or `RNTuple` whose writer the error dropped
/// before `finish` is not in the file.
///
/// `body` may fail with any error a [`rhizoid_io::Error`](Error) converts
/// to, so `?` works in it on other errors too. Where nothing says which
/// (the result is unwrapped at once, say), name it:
/// `Ok::<(), rhizoid_io::Error>(())`.
///
/// # Errors
///
/// `body`'s own error, or an error creating or finishing the file; `Io` if
/// another writer holds the file, which is then left as it is.
pub fn create<T, E>(
    path: impl AsRef<Path>,
    body: impl FnOnce(&FileWriter) -> core::result::Result<T, E>,
) -> core::result::Result<T, E>
where
    E: From<Error>,
{
    FileWriter::create(path)?.scope(body)
}

/// Opens an existing file, runs `body`, then commits what it added,
/// returning `body`'s result: objects, directories, trees, `RNTuple`s, and
/// entries of those there are ([`IfExists::Extend`](crate::IfExists::Extend)).
///
/// **All or nothing**: the file reads as it was until the update is
/// complete. If `body` returns an error, or the commit fails, nothing is
/// committed, and the update is aborted: the file gets its size back. If
/// `body` panics, nothing is committed either, and the file reads as it
/// was, but nothing is aborted: what the update appended stays past the
/// end the file refers to, until the next committed update; with
/// [`UpdateOptions::copy_on_write`], the file is untouched and its copy,
/// `.NAME.rhizoid-update`, is left (see [`FileWriter`]). The file is locked against
/// other writers while it is updated. See [`UpdateOptions`] for files on
/// storage without atomic sector writes.
///
/// # Errors
///
/// `body`'s own error; an error opening the file (`Unsupported` for a file
/// that was not closed, or whose layout the update cannot commit
/// atomically without [`UpdateOptions::copy_on_write`]; `Io` if another
/// writer holds it); or an error committing.
pub fn update<T, E>(
    path: impl AsRef<Path>,
    body: impl FnOnce(&FileWriter) -> core::result::Result<T, E>,
) -> core::result::Result<T, E>
where
    E: From<Error>,
{
    FileWriter::update(path)?.scope(body)
}
