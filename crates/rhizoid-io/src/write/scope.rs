//! The writing API: [`FileWriter`], [`DirWriter`], [`create`], [`update`].

use core::fmt;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rhizoid_source::WriteAt;

use super::{UpdateOptions, WritableFile, WriteOptions, row_names};
use crate::columnar::Interpretation;
use crate::core::error::{Error, Result};
use crate::ntuple::{RNTupleOptions, RNTupleWriter};
use crate::streamer::ToDyn;
use crate::tree::write::Target;
use crate::tree::{ColumnWriter, TreeOptions, TreeWriter};
use crate::user::Row;

/// A file being written: a new one ([`create`](Self::create)) or an
/// existing one being added to ([`update`](Self::update)).
///
/// Its methods take `&self`, so several trees and `RNTuple`s are filled
/// side by side; their writers borrow the file, so none outlives it.
/// [`finish`](Self::finish) completes the file: it writes what describes
/// the rest (key lists, class descriptions, the header) and, for an update,
/// commits it. Trees and `RNTuple`s not finished are finished then.
///
/// Dropping a `FileWriter` performs no I/O. A new file dropped unfinished
/// reads as "not closed", which readers (ROOT, and this crate) recover; an
/// update dropped uncommitted leaves the file as it was.
///
/// ```
/// use rhizoid_io::FileWriter;
/// use rhizoid_io::objects::Named;
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-writer-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("out.root");
///
/// #[derive(rhizoid_io::Row)]
/// struct Hit {
///     x: f32,
/// }
/// #[derive(rhizoid_io::Row)]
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
        .ok_or_else(|| Error::malformed("file already closed"))?)
}

/// The names of a row's columns: those given, or the fields' own.
fn names_of<R: Row>(given: Option<Vec<String>>) -> Result<Vec<String>> {
    given.map_or_else(row_names::<R>, Ok)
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

    /// Writes an object into this directory under `name`. Writing the same
    /// name again adds a new cycle (`h;2` next to `h;1`), as ROOT does.
    ///
    /// The key's title is the object's title (`fTitle`), when it has one.
    ///
    /// # Errors
    ///
    /// `InvalidPath` for an empty name or one with `/` or `;`;
    /// `Unsupported` if the object's class has no known description;
    /// `InvalidInput` if a member does not fit it; I/O errors.
    pub fn put<T: ToDyn + ?Sized>(&self, name: &str, object: &T) -> Result<()> {
        let object = object.to_dyn();
        with(self.file, |f| f.put_dyn(self.dir, name, &object))
    }

    /// Removes an object from this directory: every cycle of `name`, or one
    /// (`"h;2"`). In an update, what only it referred to becomes free
    /// space, which this update and later ones write into: a tree's
    /// baskets, an `RNTuple`'s pages, and everything in and under a
    /// directory. Like the rest of an update, nothing is removed until it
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
    /// `NotFound` for a name the directory does not have; `InvalidPath`
    /// for a bad name or cycle; `InvalidInput` for a directory this update
    /// has written to; read and format errors of what is removed.
    pub fn remove(&self, name: &str) -> Result<()> {
        with(self.file, |f| f.remove(self.dir, name))
    }

    /// Creates a subdirectory and the missing ones above it (`"b/c"`), as
    /// `std::fs::create_dir_all` does, or finds it if it exists.
    ///
    /// # Errors
    ///
    /// `InvalidPath` for an empty component or one with `;`; `ClassMismatch`
    /// if a component names an object that is not a directory; I/O errors.
    pub fn mkdir(&self, path: &str) -> Result<DirWriter<'f>> {
        let dir = with(self.file, |f| f.mkdir_in(self.dir, path))?;
        Ok(DirWriter {
            file: self.file,
            dir,
        })
    }

    /// Starts a tree of `R` rows, a `#[derive(Row)]` type, in this
    /// directory; see [`TreeWriter`]. In an update, a tree of that name
    /// with the same branches is extended: its new entries follow the old
    /// ones.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a tuple row (name its branches with
    /// [`TreeOptions::branch_names`]), bad or duplicate branch names, or,
    /// in an update, an existing tree with other branches; `Unsupported`
    /// for fields that cannot be written (`Value`).
    pub fn tree<R: Row>(&self, name: &str) -> Result<TreeWriter<'f, R>> {
        self.tree_with(name, TreeOptions::default())
    }

    /// [`tree`](Self::tree) with options: a title, the size of clusters and
    /// baskets, the branch names of a tuple row.
    ///
    /// # Errors
    ///
    /// As [`tree`](Self::tree).
    pub fn tree_with<R: Row>(
        &self,
        name: &str,
        mut options: TreeOptions,
    ) -> Result<TreeWriter<'f, R>> {
        let names = names_of::<R>(options.take_names())?;
        TreeWriter::new(Target::scope(self.file, self.dir), name, &names, options)
    }

    /// Starts a tree whose branches are named and typed here, written a
    /// batch of columns at a time; see [`ColumnWriter`].
    ///
    /// # Errors
    ///
    /// `Unsupported` for a column that is not numbers, fixed or jagged
    /// arrays of them, or strings; as [`tree`](Self::tree).
    pub fn tree_columns(
        &self,
        name: &str,
        columns: &[(&str, Interpretation)],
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
        columns: &[(&str, Interpretation)],
        options: TreeOptions,
    ) -> Result<ColumnWriter<'f>> {
        ColumnWriter::tree(Target::scope(self.file, self.dir), name, columns, options)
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
        columns: &[(&str, Interpretation)],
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
        columns: &[(&str, Interpretation)],
        options: RNTupleOptions,
    ) -> Result<ColumnWriter<'f>> {
        ColumnWriter::rntuple(Target::scope(self.file, self.dir), name, columns, options)
    }

    /// Starts an `RNTuple` of `R` entries, a `#[derive(Row)]` type, in this
    /// directory; see [`RNTupleWriter`]. In an update, an `RNTuple` of that
    /// name the file has is continued: the entries follow its own.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a tuple row (name its fields with
    /// [`RNTupleOptions::field_names`]) or bad or duplicate field names, or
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
        mut options: RNTupleOptions,
    ) -> Result<RNTupleWriter<'f, R>> {
        let names = names_of::<R>(options.take_names())?;
        RNTupleWriter::new(Target::scope(self.file, self.dir), name, &names, options)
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
    /// # Errors
    ///
    /// I/O errors creating or writing the file.
    pub fn create(path: impl AsRef<Path>) -> Result<Self> {
        WriteOptions::new().create(path)
    }

    /// Opens an existing file to add to it: objects, directories, trees
    /// (an existing tree is extended), `RNTuple`s. Nothing the file refers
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

    /// Whether this is an update of an existing file.
    fn is_update(&self) -> bool {
        self.file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(WritableFile::is_update)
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

    /// Starts a tree of `R` rows, a `#[derive(Row)]` type, in the root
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
        columns: &[(&str, Interpretation)],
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
        columns: &[(&str, Interpretation)],
        options: TreeOptions,
    ) -> Result<ColumnWriter<'_>> {
        self.root().tree_columns_with(name, columns, options)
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
        columns: &[(&str, Interpretation)],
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
        columns: &[(&str, Interpretation)],
        options: RNTupleOptions,
    ) -> Result<ColumnWriter<'_>> {
        self.root().rntuple_columns_with(name, columns, options)
    }

    /// Starts an `RNTuple` of `R` entries, a `#[derive(Row)]` type, in the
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

    /// Completes the file: finishes the trees and `RNTuple`s left
    /// unfinished, writes the key lists, the class descriptions and the
    /// header, and syncs; for an update, commits it.
    ///
    /// # Errors
    ///
    /// I/O errors of the sink, and those of the writers finished here. On
    /// error a new file stays marked "not closed", and an update is not
    /// committed.
    pub fn finish(self) -> Result<()> {
        self.file
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or_else(|| Error::malformed("file already closed"))?
            .close()
    }

    /// Runs `body` on the file, then finishes it, returning `body`'s
    /// result: what [`create`] and [`update`] do, for a file opened with
    /// options.
    ///
    /// If `body` returns an error, a new file is still finished, so that
    /// what was written is readable, and an update is not committed; the
    /// error returned is `body`'s.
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
                if !self.is_update() {
                    // The body's error is the one to report.
                    let _ = self.finish();
                }
                Err(e)
            }
        }
    }
}

/// Creates a file, runs `body`, then finishes it, returning `body`'s
/// result.
///
/// If `body` returns an error, the file is still finished so that what was
/// written is readable, and `body`'s error is returned.
///
/// `body` may fail with any error a [`rhizoid_io::Error`](Error) converts
/// to, so `?` works in it on other errors too. Where nothing says which
/// (the result is unwrapped at once, say), name it:
/// `Ok::<(), rhizoid_io::Error>(())`.
///
/// # Errors
///
/// `body`'s own error, or an error creating or finishing the file.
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
/// returning `body`'s result: objects, directories, trees (an existing tree
/// is extended), `RNTuple`s.
///
/// **All or nothing**: the file reads as it was until the update is
/// complete. If `body` returns an error or panics, or the commit fails,
/// nothing is committed, and the file gets its size back. The file is
/// locked against other writers while it is updated. See [`UpdateOptions`]
/// for files on storage without atomic sector writes.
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
