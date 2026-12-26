//! Trees, or `RNTuple`s, of several files read as one: [`Chain`].

use core::fmt;
use core::iter::FusedIterator;
use core::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::{
    BatchSize, ColumnReader, EntrySelection, Projection, Reader, ReaderBuilder, Request, Rows,
    SyncReadable, Wanted, check_columns, prefetch::at_once, requests, wanted_of,
};
use crate::columnar::Batch;
use crate::columnar::{Column, ColumnType, ColumnTypes, FieldType};
use crate::core::error::{Context, Error, Result, at_path};
use crate::core::names::{is_pattern, matches};
use crate::element::{Row, TupleRow};
use crate::file::{File, ReadOptions};
use crate::ntuple::RNTuple;
use crate::tree::Tree;
use crate::url_hint::{PathUse, hint_url};

/// What a chain is made of: a [`Tree`] or an [`RNTuple`]. Sealed.
pub trait Part: SyncReadable + fmt::Debug + Send + Sync + 'static {
    #[doc(hidden)]
    fn open_in(file: &File, name: &str) -> Result<Self>;
}

impl Part for Tree {
    fn open_in(file: &File, name: &str) -> Result<Self> {
        file.tree(name)
    }
}

impl Part for RNTuple {
    fn open_in(file: &File, name: &str) -> Result<Self> {
        file.rntuple(name)
    }
}

/// Trees, or `RNTuple`s, of the same columns, in several files, read as
/// one: its entries are those of the first, then of the second, and so on
/// (ROOT's `TChain`). [`Chain`] is one of trees, [`RNTupleChain`] one of
/// `RNTuple`s.
///
/// The first file is opened when the chain is made, for its columns; the
/// others as they are reached, and no more than a few are kept open: rows
/// and batches of any number of files are read in order. What needs to
/// know how many entries there are, such as
/// [`num_entries`](Self::num_entries), opens each of them once. What is read
/// in parallel keeps all of its files open.
///
/// ```
/// use rhizoid_io::{Chain, FileWriter, Root, TreeOptions};
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-chain-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
///
/// #[derive(Root)]
/// struct Event {
///     run: i32,
/// }
///
/// for run in 1..3 {
///     let f = FileWriter::create(dir.join(format!("run{run}.root")))?;
///     let mut t = f.tree::<Event>("Events", TreeOptions::new())?;
///     t.extend(&[Event { run }, Event { run }])?;
///     t.finish()?;
///     f.finish()?;
/// }
///
/// let chain = Chain::glob(dir.join("run*.root"), "Events")?;
/// for event in chain.rows::<Event>()? {
///     assert!(event?.run > 0);
/// }
/// assert_eq!(chain.num_entries()?, 4);
/// assert_eq!(chain.column::<i32>("run")?.read(1..3)?, [1, 2]);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
pub struct ChainOf<H> {
    inner: Arc<Inner<H>>,
}

/// The trees of several files, read as one.
pub type Chain = ChainOf<Tree>;

/// The `RNTuple`s of several files, read as one.
pub type RNTupleChain = ChainOf<RNTuple>;

type Open<H> = Box<dyn Fn(usize) -> Result<H> + Send + Sync>;

struct Inner<H> {
    open: Open<H>,
    /// What each part is called in messages.
    labels: Vec<String>,
    /// How many entries each has, once known.
    lens: Vec<OnceLock<u64>>,
    first: H,
    /// The last one opened, but for the first.
    last: Mutex<Option<(usize, H)>>,
}

impl<H> Clone for ChainOf<H> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<H> fmt::Debug for ChainOf<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chain")
            .field("parts", &self.inner.labels.len())
            .finish_non_exhaustive()
    }
}

impl<H: Part> ChainOf<H> {
    /// A chain of `n` parts, each opened by `open` when it is reached, and
    /// possibly again: from any source.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for no part at all; the errors of `open` for the
    /// first.
    pub fn from_fn(
        n: usize,
        open: impl Fn(usize) -> Result<H> + Send + Sync + 'static,
    ) -> Result<Self> {
        let labels = (0..n).map(|i| format!("part {i} of the chain")).collect();
        Self::labelled(labels, Box::new(open))
    }

    fn labelled(labels: Vec<String>, open: Open<H>) -> Result<Self> {
        let Some(label) = labels.first() else {
            return Err(Error::invalid_input("a chain needs at least one file"));
        };
        let first = open(0).map_err(|e| e.with_context(Context::File(label.clone())))?;
        let lens: Vec<OnceLock<u64>> = labels.iter().map(|_| OnceLock::new()).collect();
        if let Some(len) = lens.first() {
            let _ = len.set(first.num_entries_());
        }
        Ok(Self {
            inner: Arc::new(Inner {
                open,
                labels,
                lens,
                first,
                last: Mutex::new(None),
            }),
        })
    }

    /// A chain of trees, or `RNTuple`s, already open, in this order.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for none at all.
    pub fn new(parts: impl IntoIterator<Item = H>) -> Result<Self> {
        let parts: Vec<H> = parts.into_iter().collect();
        Self::from_fn(parts.len(), move |i| {
            parts
                .get(i)
                .cloned()
                .ok_or_else(|| Error::malformed("a part past the last"))
        })
    }

    /// The tree or `RNTuple` at `name` in each of the local files at
    /// `paths`, each opened with the default options:
    /// [`ReadOptions::open_chain`] opens them with others.
    ///
    /// # Errors
    ///
    /// Those of opening the first file, and as [`new`](Self::new). The
    /// others are opened when they are reached; the error of one that
    /// fails names it.
    pub fn open<P: Into<PathBuf>>(paths: impl IntoIterator<Item = P>, name: &str) -> Result<Self> {
        ReadOptions::new().open_chain(paths, name)
    }

    /// The same, of the local files whose paths match `pattern`, in the
    /// order of their names: in each part of the path, `*` stands for any
    /// letters and `?` for one. There is nothing else (`**`, `{a,b}`).
    /// [`ReadOptions::glob_chain`] opens them with other options.
    ///
    /// # Errors
    ///
    /// `NotFound` if no file matches; `Io` for a directory that cannot be
    /// listed; as [`open`](Self::open).
    pub fn glob(pattern: impl AsRef<Path>, name: &str) -> Result<Self> {
        ReadOptions::new().glob_chain(pattern, name)
    }

    /// How many trees or `RNTuple`s there are.
    pub fn num_parts(&self) -> usize {
        self.inner.labels.len()
    }

    /// Part `i`, opened if it is not.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for one past the last; those of opening it.
    pub fn part(&self, i: usize) -> Result<H> {
        if i == 0 {
            return Ok(self.inner.first.clone());
        }
        let label = self.inner.labels.get(i).ok_or_else(|| {
            Error::invalid_input(format!("part {i} of a chain of {}", self.num_parts()))
        })?;
        let last = || {
            self.inner
                .last
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some((at, part)) = &*last()
            && *at == i
        {
            return Ok(part.clone());
        }
        let part =
            (self.inner.open)(i).map_err(|e| e.with_context(Context::File(label.clone())))?;
        if let Some(len) = self.inner.lens.get(i) {
            let _ = len.set(part.num_entries_());
        }
        *last() = Some((i, part.clone()));
        Ok(part)
    }

    /// How many entries part `i` has.
    fn len_of(&self, i: usize) -> Result<u64> {
        match self.inner.lens.get(i).and_then(OnceLock::get) {
            Some(len) => Ok(*len),
            None => Ok(self.part(i)?.num_entries_()),
        }
    }

    /// The number of entries: the sum of the parts'. Opens those that have
    /// not been yet.
    ///
    /// # Errors
    ///
    /// Those of opening a file; `LimitExceeded` for more entries than 64
    /// bits count.
    pub fn num_entries(&self) -> Result<u64> {
        Ok(self.entries_of(self.num_parts().saturating_sub(1))?.end)
    }

    /// The entries of the chain that part `i` holds. Opens the parts before
    /// it, and it, if they have not been yet.
    ///
    /// # Errors
    ///
    /// As [`num_entries`](Self::num_entries); `InvalidInput` for a part
    /// past the last.
    pub fn entries_of(&self, i: usize) -> Result<Range<u64>> {
        let mut start = 0;
        for before in 0..i {
            start = after(start, self.len_of(before)?)?;
        }
        Ok(start..after(start, self.len_of(i)?)?)
    }

    /// The error for part `i`, naming it.
    fn at(&self, i: usize, e: Error) -> Error {
        match self.inner.labels.get(i) {
            Some(label) => e.with_context(Context::File(label.clone())),
            None => e,
        }
    }

    /// Reads a column over a selection of entries of the chain, without
    /// naming its type; see [`Tree::read`] and [`RNTuple::read`].
    ///
    /// # Errors
    ///
    /// Those of reading it from each part, and of opening them;
    /// `TypeMismatch` if a part holds it with another type than the first.
    pub fn read(&self, name: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        self.read_as(name, Wanted::Own, selection.into())
    }

    fn read_as(&self, name: &str, wanted: Wanted, selection: EntrySelection) -> Result<Column> {
        let name = name.to_owned();
        let read = self.read_each(&[Request { name, wanted }], selection)?;
        let column = read.into_iter().next();
        column.ok_or_else(|| Error::malformed("a column that was not read"))
    }

    /// Each of `columns` over a selection of entries, file after file.
    fn read_each(&self, columns: &[Request], selection: EntrySelection) -> Result<Vec<Column>> {
        let types = |part: &H| {
            let of = |c: &Request| part.interpretation_of(&c.name, c.wanted);
            columns.iter().map(of).collect::<Result<Vec<_>>>()
        };
        let expected = types(&self.inner.first)?;
        let mut out: Option<Vec<Column>> = None;
        let mut walk = Walk::new(self.clone(), selection);
        while let Some((i, part, _, local)) = walk.next()? {
            let runs = local.resolve(part.num_entries_())?;
            // The first part is read even for nothing: an empty selection
            // still has the column's type.
            if runs.is_empty() && out.is_some() {
                continue;
            }
            let found = types(&part).map_err(|e| self.at(i, e))?;
            for ((c, found), expected) in columns.iter().zip(&found).zip(&expected) {
                if found != expected {
                    return Err(self.at(i, differs(&part, &c.name, found, expected)));
                }
            }
            let read = at_once(&part, columns, &runs, |part| {
                super::read_each(part, columns, &runs)
            });
            let read = read.map_err(|e| self.at(i, e))?;
            match out.as_mut() {
                Some(all) => {
                    for (all, column) in all.iter_mut().zip(read) {
                        all.append(column)?;
                    }
                }
                None => out = Some(read),
            }
        }
        out.ok_or_else(|| Error::malformed("a chain of no part"))
    }

    /// Reads several columns over a selection of entries, each as its own
    /// type, file after file; see [`Tree::read_columns`].
    ///
    /// # Errors
    ///
    /// `TypeMismatch` for a column of another type; as [`read`](Self::read).
    pub fn read_columns<T: ColumnTypes>(
        &self,
        names: T::Names<'_>,
        selection: impl Into<EntrySelection>,
    ) -> Result<T::Output> {
        let selection = selection.into();
        let names = names.as_ref();
        check_columns::<H, T>(&self.inner.first, names)?;
        T::from_columns(self.read_each(&requests::<T>(names), selection)?)
    }

    /// A typed reader of a column, checked against the first part: reading
    /// gives the errors of the others.
    ///
    /// # Errors
    ///
    /// As [`Tree::column`], for the first part.
    pub fn column<T: ColumnType>(&self, name: &str) -> Result<ColumnReader<'_, T, Self>> {
        ColumnReader::new(self, &self.inner.first, name)
    }

    /// A reader of every readable column (of the first part) over every
    /// entry, one batch per cluster; narrow it with the builder's methods.
    pub fn reader(&self) -> ChainReaderBuilder<H> {
        ChainReaderBuilder {
            chain: self.clone(),
            columns: Columns::Projected(Projection::all()),
            selection: EntrySelection::all(),
            batch_size: BatchSize::Cluster,
            offset: 0,
            limit: None,
        }
    }

    /// Typed rows, entry by entry; see [`Tree::rows`]. A field with
    /// `#[root(default)]` may be in some of the files only.
    ///
    /// # Errors
    ///
    /// As [`Tree::rows`], for the first file; the rows give those of the
    /// others.
    pub fn rows<R: Row>(&self) -> Result<ChainRows<H, R>> {
        self.reader().rows::<R>()
    }

    /// Typed rows of a tuple of fields, read from the named columns; see
    /// [`Tree::rows_of`].
    ///
    /// # Errors
    ///
    /// As [`rows`](Self::rows).
    pub fn rows_of<R: TupleRow>(&self, names: R::Names<'_>) -> Result<ChainRows<H, R>> {
        self.reader().rows_of::<R>(names)
    }
}

impl ReadOptions {
    /// A chain of local files opened with these options, as
    /// [`Chain::open`] makes one with the default ones.
    ///
    /// What it is made of is the type asked for:
    ///
    /// ```no_run
    /// use rhizoid_io::{Chain, ReadLimits, ReadOptions};
    ///
    /// let chain: Chain = ReadOptions::new()
    ///     .limits(ReadLimits::untrusted())
    ///     .open_chain(["run1.root", "run2.root"], "Events")?;
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Chain::open`].
    pub fn open_chain<H: Part>(
        self,
        paths: impl IntoIterator<Item = impl Into<PathBuf>>,
        name: &str,
    ) -> Result<ChainOf<H>> {
        let paths: Vec<PathBuf> = paths.into_iter().map(Into::into).collect();
        let labels = paths.iter().map(|p| p.display().to_string()).collect();
        let name = name.to_owned();
        ChainOf::labelled(
            labels,
            Box::new(move |i| {
                let path = paths
                    .get(i)
                    .ok_or_else(|| Error::malformed("a part past the last"))?;
                H::open_in(
                    &File::open_local(path, PathUse::Chain, self.clone())?,
                    &name,
                )
            }),
        )
    }

    /// A chain of the local files whose paths match `pattern`, opened with
    /// these options, as [`Chain::glob`] makes one with the default ones.
    ///
    /// # Errors
    ///
    /// As [`Chain::glob`].
    pub fn glob_chain<H: Part>(self, pattern: impl AsRef<Path>, name: &str) -> Result<ChainOf<H>> {
        let pattern = pattern.as_ref();
        let hinted = |e| hint_url(pattern, PathUse::Chain, e);
        let paths = matching(pattern).map_err(hinted)?;
        if paths.is_empty() {
            return Err(hinted(Error::not_found(format!(
                "no file matches `{}`",
                pattern.display()
            ))));
        }
        self.open_chain(paths, name)
    }
}

fn after(start: u64, len: u64) -> Result<u64> {
    start
        .checked_add(len)
        .ok_or_else(|| Error::limit_exceeded("too many entries"))
}

/// The files whose paths match a pattern, in order.
fn matching(pattern: &Path) -> Result<Vec<PathBuf>> {
    let mut found = vec![PathBuf::new()];
    let mut matched = false;
    for part in pattern.components() {
        let name = part.as_os_str();
        let Some(text) = name.to_str().filter(|text| is_pattern(text)) else {
            for path in &mut found {
                path.push(name);
            }
            continue;
        };
        let mut next = Vec::new();
        for dir in found {
            let listed = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir.as_path()
            };
            let entries = match std::fs::read_dir(listed) {
                Ok(entries) => entries,
                // A path that a pattern made, and that is no directory, or
                // is not there.
                Err(e)
                    if matched
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::NotADirectory | std::io::ErrorKind::NotFound
                        ) =>
                {
                    continue;
                }
                Err(e) => {
                    return Err(at_path("list", listed, e));
                }
            };
            for entry in entries {
                let name = entry?.file_name();
                if name.to_str().is_some_and(|n| matches(text, n)) {
                    next.push(dir.join(name));
                }
            }
        }
        next.sort();
        found = next;
        matched = true;
    }
    found.retain(|path| path.is_file());
    Ok(found)
}

/// The parts of a chain that a selection reaches, opened one after the
/// other.
struct Walk<H> {
    chain: ChainOf<H>,
    selection: EntrySelection,
    part: usize,
    /// Where the next part starts in the chain.
    start: u64,
    checked: bool,
}

impl<H: Part> Walk<H> {
    fn new(chain: ChainOf<H>, selection: EntrySelection) -> Self {
        Self {
            chain,
            selection,
            part: 0,
            start: 0,
            checked: false,
        }
    }

    /// The next part: its number, itself, where it starts, and the entries
    /// selected in it. `None` after the last the selection needs.
    fn next(&mut self) -> Result<Option<(usize, H, u64, EntrySelection)>> {
        let more = self.part == 0 || self.selection.reaches(self.start);
        if self.part == self.chain.num_parts() || !more {
            // The selection is checked against what the parts add up to.
            if !core::mem::replace(&mut self.checked, true) && self.part == self.chain.num_parts() {
                self.selection.resolve(self.start)?;
            }
            return Ok(None);
        }
        let i = self.part;
        let part = self.chain.part(i)?;
        let start = self.start;
        let end = after(start, part.num_entries_())?;
        self.part += 1;
        self.start = end;
        Ok(Some((i, part, start, self.selection.within(start..end)?)))
    }
}

/// What a chain's reader reads of each part.
enum Columns {
    Projected(Projection),
    Row(Vec<String>),
}

/// Configures a read of several columns of a chain, as
/// [`ReaderBuilder`] does of one tree; made by [`ChainOf::reader`]. A batch
/// holds entries of one file.
#[must_use]
pub struct ChainReaderBuilder<H> {
    chain: ChainOf<H>,
    columns: Columns,
    selection: EntrySelection,
    batch_size: BatchSize,
    offset: u64,
    limit: Option<u64>,
}

impl<H> fmt::Debug for ChainReaderBuilder<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainReaderBuilder")
            .field("chain", &self.chain)
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

impl<H: Part> ChainReaderBuilder<H> {
    /// Which columns to read; see [`ReaderBuilder::projection`].
    pub fn projection(mut self, projection: impl Into<Projection>) -> Self {
        self.columns = Columns::Projected(projection.into());
        self
    }

    /// Which entries of the chain to read. Those it does not have
    /// (`InvalidInput`) are reported after the last one it has.
    pub fn selection(mut self, selection: impl Into<EntrySelection>) -> Self {
        self.selection = selection.into();
        self
    }

    /// How many entries a batch holds. The default is one cluster.
    pub fn batch_size(mut self, size: BatchSize) -> Self {
        self.batch_size = size;
        self
    }

    /// Keeps, of the columns projected, those that `keep` is true of, by name
    /// and type in the first file; see [`ReaderBuilder::retain`].
    pub fn retain(mut self, keep: impl FnMut(&str, &FieldType) -> bool) -> Self {
        if let Columns::Projected(projection) = &self.columns {
            let first = ReaderBuilder::new(self.chain.inner.first.clone());
            let first = first.projection(projection.clone()).retain(keep).checked();
            // An error is the projection's, which building reports.
            if let Ok(first) = first {
                self.columns = Columns::Projected(Projection::names(first.columns()));
            }
        }
        self
    }

    /// Skips the first `n` selected entries.
    pub fn offset(mut self, n: u64) -> Self {
        self.offset = n;
        self
    }

    /// Reads at most `n` selected entries (after the offset).
    pub fn limit(mut self, n: u64) -> Self {
        self.limit = Some(n);
        self
    }

    fn parts(self) -> (Parts<H>, Columns) {
        let parts = Parts {
            walk: Walk::new(self.chain, self.selection),
            batch_size: self.batch_size,
            skip: self.offset,
            left: self.limit.unwrap_or(u64::MAX),
        };
        (parts, self.columns)
    }

    /// The reader: an iterator of batches, read on demand, file after
    /// file.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::build`], for the columns of the first file.
    pub fn build(self) -> Result<ChainReader<H>> {
        let (parts, columns) = self.parts();
        let Columns::Projected(projection) = columns else {
            return Err(Error::malformed("rows read as batches"));
        };
        let first = ReaderBuilder::new(parts.walk.chain.inner.first.clone());
        let names = first.projection(projection).checked()?.columns().to_vec();
        Ok(ChainReader {
            parts,
            names,
            current: None,
            failed: false,
        })
    }

    /// Typed rows: the columns `R` names, entry by entry.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::rows`], for the first file.
    pub fn rows<R: Row>(self) -> Result<ChainRows<H, R>> {
        self.typed::<R>(Vec::new())
    }

    /// Typed rows of a tuple of fields, read from the named columns.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::rows_of`], for the first file.
    pub fn rows_of<R: TupleRow>(self, names: R::Names<'_>) -> Result<ChainRows<H, R>> {
        self.typed::<R>(names.as_ref().iter().map(|&n| n.to_owned()).collect())
    }

    fn typed<R: Row>(mut self, names: Vec<String>) -> Result<ChainRows<H, R>> {
        self.columns = Columns::Row(names);
        let (parts, columns) = self.parts();
        let Columns::Row(names) = columns else {
            return Err(Error::malformed("batches read as rows"));
        };
        let first = ReaderBuilder::new(parts.walk.chain.inner.first.clone());
        let _ = row_of::<H, R>(first, &names).checked()?;
        Ok(ChainRows {
            parts,
            names,
            current: None,
            failed: false,
        })
    }

    /// The batches, read in parallel on the current rayon pool, in order.
    /// Every file is opened first.
    ///
    /// # Errors
    ///
    /// As [`build`](Self::build), for every file.
    #[cfg(feature = "rayon")]
    pub fn par_batches(
        self,
    ) -> Result<impl rayon::iter::IndexedParallelIterator<Item = Result<Batch>>> {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        let mut reader = self.build()?;
        let mut batches = Vec::new();
        while let Some((i, start, builder)) = reader.parts.next()? {
            let chain = &reader.parts.walk.chain;
            let names: Vec<&str> = reader.names.iter().map(String::as_str).collect();
            let builder = builder.projection(names.as_slice());
            let builder = builder.checked().map_err(|e| chain.at(i, e))?;
            same_types(chain, i, &builder, &reader.names)?;
            let (part, columns, plan) = builder.into_plan();
            let columns: Arc<[_]> = columns.into();
            batches.extend(
                plan.into_iter()
                    .map(|runs| (part.clone(), Arc::clone(&columns), runs, start)),
            );
        }
        let left = super::threads_left(batches.len());
        Ok(batches
            .into_par_iter()
            .map(move |(part, columns, runs, start)| {
                super::fetch_beside(&part, &columns, runs, left).map(|b| b.starting(start))
            }))
    }

    /// Typed rows, read in parallel on the current rayon pool, a batch at a
    /// time: in order when collected. Every file is opened first.
    ///
    /// # Errors
    ///
    /// As [`rows`](Self::rows), for every file.
    #[cfg(feature = "rayon")]
    pub fn par_rows<R: Row + Send>(
        self,
    ) -> Result<impl rayon::iter::ParallelIterator<Item = Result<R>>> {
        self.par_typed(Vec::new())
    }

    /// Typed rows of a tuple, as [`rows_of`](Self::rows_of), in parallel as
    /// [`par_rows`](Self::par_rows).
    ///
    /// # Errors
    ///
    /// As [`rows_of`](Self::rows_of), for every file.
    #[cfg(feature = "rayon")]
    pub fn par_rows_of<R: TupleRow + Send>(
        self,
        names: R::Names<'_>,
    ) -> Result<impl rayon::iter::ParallelIterator<Item = Result<R>>> {
        self.par_typed(names.as_ref().iter().map(|&n| n.to_owned()).collect())
    }

    #[cfg(feature = "rayon")]
    fn par_typed<R: Row + Send>(
        self,
        names: Vec<String>,
    ) -> Result<impl rayon::iter::ParallelIterator<Item = Result<R>>> {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        let mut rows = self.typed::<R>(names)?;
        let mut batches = Vec::new();
        while let Some((i, _, builder)) = rows.parts.next()? {
            let chain = &rows.parts.walk.chain;
            let builder = row_of::<H, R>(builder, &rows.names).checked();
            let builder = builder.map_err(|e| chain.at(i, e))?;
            let absent: Arc<[usize]> = builder.absent().into();
            let (part, columns, plan) = builder.into_plan();
            let columns: Arc<[_]> = columns.into();
            batches.extend(plan.into_iter().map(|runs| {
                (
                    part.clone(),
                    Arc::clone(&columns),
                    Arc::clone(&absent),
                    runs,
                )
            }));
        }
        let left = super::threads_left(batches.len());
        Ok(batches
            .into_par_iter()
            .flat_map_iter(move |(part, columns, absent, runs)| {
                super::rows_in(super::fetch_beside(&part, &columns, runs, left), &absent)
            }))
    }
}

/// The builder, of rows of `R` whose columns are `names`, or its own.
fn row_of<H: Part, R: Row>(builder: ReaderBuilder<H>, names: &[String]) -> ReaderBuilder<H> {
    if names.is_empty() {
        return builder.with_row::<R>();
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    builder.with_row_names::<R>(&names)
}

/// The error of a column of another type than in the first file.
#[cold]
fn differs(
    part: &impl super::Readable,
    name: &str,
    found: &super::Interpretation,
    first: &super::Interpretation,
) -> Error {
    Error::type_mismatch(format!(
        "the column holds {found} here, and {first} in the first file"
    ))
    .with_context(Context::Column(name.to_owned()))
    .with_context(Context::Key(part.path_().to_owned()))
}

/// Checks that the columns of part `i` are of the types of the first's.
fn same_types<H: Part>(
    chain: &ChainOf<H>,
    i: usize,
    part: &ReaderBuilder<H>,
    names: &[String],
) -> Result<()> {
    for name in names {
        let expected = chain.inner.first.interpretation_of(name, Wanted::Own)?;
        let found = part.handle().interpretation_of(name, Wanted::Own);
        let found = found.map_err(|e| chain.at(i, e))?;
        if found != expected {
            return Err(chain.at(i, differs(part.handle(), name, &found, &expected)));
        }
    }
    Ok(())
}

/// The parts of a chain as readers to be built: of the entries selected in
/// each, less those an offset and a limit leave out.
struct Parts<H> {
    walk: Walk<H>,
    batch_size: BatchSize,
    skip: u64,
    left: u64,
}

impl<H: Part> Parts<H> {
    /// The next part that has entries to read: its number, where it
    /// starts, and its reader.
    fn next(&mut self) -> Result<Option<(usize, u64, ReaderBuilder<H>)>> {
        while self.left > 0 {
            let Some((i, part, start, local)) = self.walk.next()? else {
                return Ok(None);
            };
            let selected = local.selected(part.num_entries_());
            let skipped = self.skip.min(selected);
            let taken = self.left.min(selected - skipped);
            self.skip -= skipped;
            self.left -= taken;
            if taken > 0 {
                let builder = ReaderBuilder::new(part)
                    .selection(local)
                    .batch_size(self.batch_size)
                    .offset(skipped)
                    .limit(taken);
                return Ok(Some((i, start, builder)));
            }
        }
        Ok(None)
    }
}

/// Batches of entries of a chain, read one at a time; made by
/// [`ChainReaderBuilder::build`].
pub struct ChainReader<H> {
    parts: Parts<H>,
    names: Vec<String>,
    current: Option<(usize, u64, Reader<H>)>,
    failed: bool,
}

impl<H> fmt::Debug for ChainReader<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainReader")
            .field("columns", &self.names)
            .finish_non_exhaustive()
    }
}

impl<H: Part> ChainReader<H> {
    /// The columns each batch holds, in order.
    pub fn columns(&self) -> &[String] {
        &self.names
    }

    fn next_batch(&mut self) -> Result<Option<Batch>> {
        loop {
            if let Some((i, start, reader)) = &mut self.current
                && let Some(batch) = reader.next()
            {
                let chain = &self.parts.walk.chain;
                return batch
                    .map(|b| Some(b.starting(*start)))
                    .map_err(|e| chain.at(*i, e));
            }
            let Some((i, start, builder)) = self.parts.next()? else {
                return Ok(None);
            };
            let chain = &self.parts.walk.chain;
            let names: Vec<&str> = self.names.iter().map(String::as_str).collect();
            let builder = builder.projection(names.as_slice());
            let builder = builder.checked().map_err(|e| chain.at(i, e))?;
            same_types(chain, i, &builder, &self.names)?;
            self.current = Some((i, start, builder.build()?));
        }
    }
}

impl<H: Part> Iterator for ChainReader<H> {
    type Item = Result<Batch>;

    fn next(&mut self) -> Option<Result<Batch>> {
        if self.failed {
            return None;
        }
        let batch = self.next_batch().transpose();
        self.failed = matches!(batch, Some(Err(_)) | None);
        batch
    }
}

impl<H: Part> FusedIterator for ChainReader<H> {}

/// Typed rows of a chain, read one batch at a time; made by `rows` and
/// `rows_of` of a chain, or of its [`ChainReaderBuilder`].
pub struct ChainRows<H, R> {
    parts: Parts<H>,
    names: Vec<String>,
    current: Option<(usize, Rows<H, R>)>,
    failed: bool,
}

impl<H, R> fmt::Debug for ChainRows<H, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainRows").finish_non_exhaustive()
    }
}

impl<H: Part, R: Row> ChainRows<H, R> {
    fn next_row(&mut self) -> Result<Option<R>> {
        loop {
            if let Some((i, rows)) = &mut self.current
                && let Some(row) = rows.next()
            {
                let chain = &self.parts.walk.chain;
                return row.map(Some).map_err(|e| chain.at(*i, e));
            }
            let Some((i, _, builder)) = self.parts.next()? else {
                return Ok(None);
            };
            let rows = row_of::<H, R>(builder, &self.names).into_rows();
            let rows = rows.map_err(|e| self.parts.walk.chain.at(i, e))?;
            self.current = Some((i, rows));
        }
    }
}

impl<H: Part, R: Row> Iterator for ChainRows<H, R> {
    type Item = Result<R>;

    fn next(&mut self) -> Option<Result<R>> {
        if self.failed {
            return None;
        }
        let row = self.next_row().transpose();
        self.failed = matches!(row, Some(Err(_)) | None);
        row
    }
}

impl<H: Part, R: Row> FusedIterator for ChainRows<H, R> {}

impl<T: ColumnType, H: Part> ColumnReader<'_, T, ChainOf<H>> {
    /// Reads the column over a selection of entries of the chain.
    ///
    /// # Errors
    ///
    /// As [`ChainOf::read`].
    pub fn read(&self, selection: impl Into<EntrySelection>) -> Result<T::Output> {
        let wanted = wanted_of(T::VALUES);
        T::from_column(self.handle.read_as(&self.name, wanted, selection.into())?)
    }
}

const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<Chain>();
    shared::<RNTupleChain>();
};
