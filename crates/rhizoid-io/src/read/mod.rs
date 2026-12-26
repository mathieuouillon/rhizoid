//! Reading trees, `RNTuple`s and chains of them, which all read the same
//! way: a column ([`ColumnReader`]), several in batches ([`Reader`]) or
//! typed rows ([`Rows`]), of the columns a [`Projection`] names and the
//! entries an [`EntrySelection`] holds.
//!
//! | | [`Tree`] | [`RNTuple`] | [`Chain`](crate::Chain), [`RNTupleChain`](crate::RNTupleChain) | async |
//! |---|---|---|---|---|
//! | one column, typed | `column::<T>(name)?.read(..)?` | the same | the same | `….read(..).await?` |
//! | one column, untyped | `read(name, ..)?` | the same | the same | `….await?` |
//! | several columns, typed | `read_columns::<(A, B)>([a, b], ..)?` | the same | the same | `….await?` |
//! | batches | `reader()…build()?` | the same | the same | a stream |
//! | rows | `rows::<Event>()?`, `rows_of::<(A, B)>([a, b])?` | the same | the same | a stream |
//! | entries | `len()` | `len()` | `num_entries()?`, which opens files | `len()` |
//! | what is in it | `branches()`, `find_branch(name)` | `fields()`, `find_field(path)` | of `part(i)?` | as its tree or `RNTuple` |
//!
//! ```
//! use rhizoid_io::read::EntrySelection;
//! use rhizoid_io::{File, ReadOptions};
//! # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
//! let file = File::open(path, ReadOptions::new())?;
//! let tree = file.tree("events")?;
//!
//! // Entries 0..10 and 590..610 of two branches, one batch per cluster.
//! let selection = EntrySelection::from_ranges([0..10, 590..610]);
//! for batch in tree.reader().projection(["f32", "jet_pt"]).selection(selection).build()? {
//!     let batch = batch?;
//!     let f32s: Vec<f32> = batch.get::<f32>("f32")?;
//!     assert_eq!(f32s.len(), batch.len());
//! }
//! # Ok::<(), rhizoid_io::Error>(())
//! ```

use core::fmt;
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::num::NonZeroU64;
use core::ops::{Range, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};
use std::sync::Arc;

use rhizoid_source::{FileOffset, ReadAt};

pub(crate) mod chain;
pub(crate) mod prefetch;
#[cfg(feature = "rayon")]
mod together;

pub use chain::{ChainOf, ChainReader, ChainReaderBuilder, ChainRows, Part};

use crate::columnar::FieldType;
use crate::columnar::{Batch, Column, ColumnType, ColumnTypes, Interpretation};
use crate::core::error::{Context, Error, ErrorKind, Result};
use crate::core::names::{is_pattern, matches};
use crate::element::{Row, TupleRow, row_fields, rows_of};
use crate::file::{Beside, File};
use crate::ntuple::RNTuple;
use crate::tree::{Branch, Tree};

/// Which entries to read: sorted, disjoint runs, built from ranges or entry
/// lists and combined with [`union`](Self::union),
/// [`intersect`](Self::intersect) and [`and_then`](Self::and_then).
///
/// Every read accepts `impl Into<EntrySelection>`, so `..`, `0..1000`,
/// `5..=9` and `100..` work wherever a selection does. A selection is
/// checked against the branch or tree when it is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntrySelection {
    /// Sorted, disjoint, non-empty, before `tail`.
    ranges: Vec<Range<u64>>,
    /// Every entry from this one on.
    tail: Option<u64>,
    /// A range given backwards, reported when the selection is used.
    invalid: Option<(u64, u64)>,
}

impl Default for EntrySelection {
    /// Every entry.
    fn default() -> Self {
        Self::all()
    }
}

/// `(start, end)` intervals; `u64::MAX` ends an open tail.
type Intervals = Vec<(u64, u64)>;

impl EntrySelection {
    /// Every entry.
    pub fn all() -> Self {
        Self {
            ranges: Vec::new(),
            tail: Some(0),
            invalid: None,
        }
    }

    /// No entry.
    pub fn none() -> Self {
        Self {
            ranges: Vec::new(),
            tail: None,
            invalid: None,
        }
    }

    /// The entries of `ranges`, in any order, overlapping or not.
    pub fn from_ranges(ranges: impl IntoIterator<Item = Range<u64>>) -> Self {
        let mut invalid = None;
        let intervals: Intervals = ranges
            .into_iter()
            .filter_map(|r| {
                if r.start > r.end {
                    invalid.get_or_insert((r.start, r.end));
                }
                (r.start < r.end).then_some((r.start, r.end))
            })
            .collect();
        Self {
            invalid,
            ..Self::from_intervals(intervals)
        }
    }

    /// The listed entries (a ROOT `TEntryList`, or the output of a cut), in
    /// any order.
    pub fn from_entry_list(entries: &[u64]) -> Self {
        Self::from_intervals(entries.iter().map(|&e| (e, e.saturating_add(1))).collect())
    }

    fn intervals(&self) -> Intervals {
        let mut v: Intervals = self.ranges.iter().map(|r| (r.start, r.end)).collect();
        if let Some(t) = self.tail {
            v.push((t, u64::MAX));
        }
        v
    }

    fn from_intervals(mut v: Intervals) -> Self {
        v.retain(|(a, b)| a < b);
        v.sort_unstable();
        let mut merged: Intervals = Vec::with_capacity(v.len());
        for (a, b) in v {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        let tail = match merged.last() {
            Some(&(a, u64::MAX)) => {
                merged.pop();
                Some(a)
            }
            _ => None,
        };
        Self {
            ranges: merged.into_iter().map(|(a, b)| a..b).collect(),
            tail,
            invalid: None,
        }
    }

    /// The entries in either selection.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mut v = self.intervals();
        v.extend(other.intervals());
        Self {
            invalid: self.invalid.or(other.invalid),
            ..Self::from_intervals(v)
        }
    }

    /// The entries in both selections.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        let (a, b) = (self.intervals(), other.intervals());
        let (mut i, mut j, mut out) = (0, 0, Vec::new());
        while let (Some(&(a0, a1)), Some(&(b0, b1))) = (a.get(i), b.get(j)) {
            let (lo, hi) = (a0.max(b0), a1.min(b1));
            if lo < hi {
                out.push((lo, hi));
            }
            if a1 < b1 { i += 1 } else { j += 1 }
        }
        Self {
            invalid: self.invalid.or(other.invalid),
            ..Self::from_intervals(out)
        }
    }

    /// Selects among the entries this selection keeps: entry `k` of `other`
    /// is the `k`-th entry selected here (parquet's `RowSelection::and_then`).
    #[must_use]
    pub fn and_then(&self, other: &Self) -> Self {
        let mut outer = self.intervals().into_iter().peekable();
        let mut out = Vec::new();
        // One walk over the outer intervals, counting selected entries: the
        // next of the others starts where the last one ended, or after.
        let mut seen = 0_u64;
        for (r0, r1) in other.intervals() {
            while let Some(&(a, b)) = outer.peek() {
                let after = seen.saturating_add(b - a);
                let (lo, hi) = (r0.max(seen), r1.min(after));
                if lo < hi {
                    let end = if b == u64::MAX && hi == r1 && r1 == u64::MAX {
                        u64::MAX
                    } else {
                        a + (hi - seen)
                    };
                    out.push((a + (lo - seen), end));
                }
                if after >= r1 {
                    break;
                }
                seen = after;
                outer.next();
            }
        }
        Self {
            invalid: self.invalid.or(other.invalid),
            ..Self::from_intervals(out)
        }
    }

    /// The number of entries selected among `0..total`.
    pub fn selected(&self, total: u64) -> u64 {
        self.intervals()
            .iter()
            .map(|&(a, b)| b.min(total).saturating_sub(a))
            .sum()
    }

    /// Whether it may have entries from `start` on.
    pub(crate) fn reaches(&self, start: u64) -> bool {
        self.invalid.is_some()
            || self.tail.is_some()
            || self.ranges.last().is_some_and(|r| r.end > start)
    }

    /// The entries of it in `span`, counted from its start.
    pub(crate) fn within(&self, span: Range<u64>) -> Result<Self> {
        let start = span.start;
        let runs = self.intersect(&Self::from(span)).resolve(u64::MAX)?;
        Ok(Self::from_ranges(
            runs.into_iter().map(|r| r.start - start..r.end - start),
        ))
    }

    /// The runs within `0..total`.
    pub(crate) fn resolve(&self, total: u64) -> Result<Vec<Range<u64>>> {
        if let Some((a, b)) = self.invalid {
            return Err(Error::invalid_input(format!(
                "entries {a}..{b} go backwards"
            )));
        }
        let mut out = self.ranges.clone();
        if let Some(r) = out.last().filter(|r| r.end > total) {
            return Err(Error::invalid_input(format!(
                "entries {}..{} are outside 0..{total}",
                r.start, r.end
            )));
        }
        if let Some(t) = self.tail {
            if t > total {
                return Err(Error::invalid_input(format!(
                    "entry {t} is outside 0..{total}"
                )));
            }
            if t < total {
                out.push(t..total);
            }
        }
        Ok(out)
    }
}

/// Those of `runs` (sorted) that have a part in `span`, or are empty inside
/// it: found without a walk over the runs before it, or after it.
pub(crate) fn touching<'a>(
    runs: &'a [Range<u64>],
    span: &'a Range<u64>,
) -> impl Iterator<Item = &'a Range<u64>> + use<'a> {
    runs.get(runs.partition_point(|r| r.end <= span.start)..)
        .unwrap_or_default()
        .iter()
        .take_while(|r| r.start < span.end)
}

/// The parts of `runs` (sorted, disjoint) that are in `span`.
pub(crate) fn inside<'a>(
    runs: &'a [Range<u64>],
    span: &'a Range<u64>,
) -> impl Iterator<Item = Range<u64>> + use<'a> {
    touching(runs, span).map(|r| r.start.max(span.start)..r.end.min(span.end))
}

impl From<Range<u64>> for EntrySelection {
    fn from(r: Range<u64>) -> Self {
        Self::from_ranges(core::iter::once(r))
    }
}

impl From<RangeInclusive<u64>> for EntrySelection {
    fn from(r: RangeInclusive<u64>) -> Self {
        let (a, b) = r.into_inner();
        Self::from_ranges(core::iter::once(a..b.saturating_add(1).max(a)))
    }
}

impl From<RangeFrom<u64>> for EntrySelection {
    fn from(r: RangeFrom<u64>) -> Self {
        Self {
            ranges: Vec::new(),
            tail: Some(r.start),
            invalid: None,
        }
    }
}

impl From<RangeTo<u64>> for EntrySelection {
    fn from(r: RangeTo<u64>) -> Self {
        Self::from_ranges(core::iter::once(0..r.end))
    }
}

impl From<RangeToInclusive<u64>> for EntrySelection {
    fn from(r: RangeToInclusive<u64>) -> Self {
        Self::from_ranges(core::iter::once(0..r.end.saturating_add(1)))
    }
}

impl From<RangeFull> for EntrySelection {
    fn from(_: RangeFull) -> Self {
        Self::all()
    }
}

impl From<&EntrySelection> for EntrySelection {
    fn from(s: &EntrySelection) -> Self {
        s.clone()
    }
}

impl From<Vec<Range<u64>>> for EntrySelection {
    fn from(v: Vec<Range<u64>>) -> Self {
        Self::from_ranges(v)
    }
}

/// Which branches to read, by name. A group (a split object) stands for
/// its readable sub-branches, here; a column or a read of it reads it
/// whole. In a name, `*` stands for any letters and `?`
/// for one: `"Muon_*"` is every branch whose name starts with `Muon_`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Projection {
    /// `None` = every readable branch.
    names: Option<Vec<String>>,
}

impl Projection {
    /// Every readable branch.
    pub fn all() -> Self {
        Self { names: None }
    }

    /// The named branches.
    pub fn names<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Self {
        let mut out: Vec<String> = Vec::new();
        for n in names {
            if !out.iter().any(|o| o == n.as_ref()) {
                out.push(n.as_ref().to_owned());
            }
        }
        Self { names: Some(out) }
    }

    /// Adds the branches of `other`.
    pub fn union(&mut self, other: &Self) {
        match (&mut self.names, &other.names) {
            (Some(mine), Some(theirs)) => {
                for n in theirs {
                    if !mine.contains(n) {
                        mine.push(n.clone());
                    }
                }
            }
            _ => self.names = None,
        }
    }

    /// Keeps only the branches also in `other`.
    pub fn intersect(&mut self, other: &Self) {
        match (&mut self.names, &other.names) {
            (Some(mine), Some(theirs)) => mine.retain(|n| theirs.contains(n)),
            (None, Some(theirs)) => self.names = Some(theirs.clone()),
            (_, None) => {}
        }
    }
}

impl<const N: usize> From<[&str; N]> for Projection {
    fn from(names: [&str; N]) -> Self {
        Self::names(names)
    }
}

impl From<&[&str]> for Projection {
    fn from(names: &[&str]) -> Self {
        Self::names(names)
    }
}

impl<const N: usize> From<&[&str; N]> for Projection {
    fn from(names: &[&str; N]) -> Self {
        Self::names(names)
    }
}

impl From<&str> for Projection {
    fn from(name: &str) -> Self {
        Self::names([name])
    }
}

impl From<Vec<String>> for Projection {
    fn from(names: Vec<String>) -> Self {
        Self::names(names)
    }
}

/// The most batches one read is planned as: how many entries there are is
/// what the file claims.
const MAX_BATCHES: u64 = 1 << 24;

/// How many entries a batch holds.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum BatchSize {
    /// One cluster per batch: every basket is read once, whole. The default.
    #[default]
    Cluster,
    /// At most this many selected entries per batch. A read of more than
    /// 2^24 batches is `LimitExceeded`.
    Entries(NonZeroU64),
}

impl BatchSize {
    /// At most `n` entries per batch (at least 1).
    pub fn entries(n: u64) -> Self {
        Self::Entries(NonZeroU64::new(n).unwrap_or(NonZeroU64::MIN))
    }
}

/// Reads several columns, each as its own type, over a selection.
pub(crate) fn read_columns<H: SyncReadable, T: ColumnTypes>(
    handle: &H,
    names: &T::Names<'_>,
    selection: &EntrySelection,
) -> Result<T::Output> {
    let runs = selection.resolve(handle.num_entries_())?;
    let names = names.as_ref();
    check_columns::<H, T>(handle, names)?;
    let columns = requests::<T>(names);
    T::from_columns(prefetch::at_once(handle, &columns, &runs, |handle| {
        read_each(handle, &columns, &runs)
    })?)
}

/// The columns `names`, each read as its type of `T`.
fn requests<T: ColumnTypes>(names: &[&str]) -> Vec<Request> {
    let request = |(name, (_, _, values)): (&&str, _)| Request {
        name: (*name).to_owned(),
        wanted: wanted_of(values),
    };
    names.iter().zip(T::each()).map(request).collect()
}

/// Reads one column as `T`, of a tree, an `RNTuple`, a chain or their async
/// handles; made by [`Tree::column`], [`RNTuple::column`], …
pub struct ColumnReader<'h, T, H> {
    handle: &'h H,
    name: String,
    _type: PhantomData<fn() -> T>,
}

impl<T, H> fmt::Debug for ColumnReader<'_, T, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColumnReader")
            .field("column", &self.name)
            .finish_non_exhaustive()
    }
}

impl<'h, T: ColumnType, H> ColumnReader<'h, T, H> {
    /// A reader of `name` of `handle`, whose type `of` gives.
    pub(crate) fn new(handle: &'h H, of: &impl Readable, name: &str) -> Result<Self> {
        check_type(of, name, T::accepts, &T::describe(), T::VALUES)?;
        Ok(Self {
            handle,
            name: name.to_owned(),
            _type: PhantomData,
        })
    }

    /// The column read.
    pub fn name(&self) -> &str {
        &self.name
    }

    #[cfg(feature = "async")]
    pub(crate) fn handle(&self) -> &'h H {
        self.handle
    }
}

impl<T: ColumnType, H: SyncReadable> ColumnReader<'_, T, H> {
    /// Reads a selection of entries: `..` for all of them, a range, or an
    /// [`EntrySelection`].
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a selection of entries that are not there; read,
    /// decompression and format errors.
    pub fn read(&self, selection: impl Into<EntrySelection>) -> Result<T::Output> {
        let runs = self.handle.runs_of(&self.name, &selection.into())?;
        T::from_column(
            self.handle
                .read_column(&self.name, wanted_of(T::VALUES), &runs)?,
        )
    }
}

/// Checks that a type reads a column.
fn check_type(
    handle: &impl Readable,
    name: &str,
    accepts: fn(&Interpretation) -> bool,
    describe: &str,
    values: bool,
) -> Result<()> {
    let found = handle.interpretation_of(name, wanted_of(values))?;
    if accepts(&found) {
        return Ok(());
    }
    Err(not_held(handle, name, &found, describe))
}

/// The error of a column of another type than the one wanted.
#[cold]
fn not_held(
    handle: &impl Readable,
    name: &str,
    found: &Interpretation,
    wanted: impl fmt::Display,
) -> Error {
    Error::type_mismatch(format!("the column holds {found}, not {wanted}"))
        .with_context(Context::Column(name.to_owned()))
        .with_context(Context::Key(handle.path_().to_owned()))
}

/// What a type is read as: values, or the column's own kind.
pub(crate) fn wanted_of(values: bool) -> Wanted {
    if values { Wanted::Values } else { Wanted::Own }
}

/// Checks that each type reads its column, before anything is read.
pub(crate) fn check_columns<H: Readable, T: ColumnTypes>(handle: &H, names: &[&str]) -> Result<()> {
    for (name, (accepts, describe, values)) in names.iter().zip(T::each()) {
        check_type(handle, name, accepts, &describe, values)?;
    }
    Ok(())
}

/// Configures a read of several columns (branches of a [`Tree`], fields of
/// an [`RNTuple`]) over a selection of entries; made by [`Tree::reader`]
/// and [`RNTuple::reader`], and by their async twins. Its steps never fail:
/// a projection or a selection the tree does not bear out is reported by
/// the call that ends the chain (`build`, `rows`, `par_batches`).
///
/// One builder serves sync and async reading (as parquet's
/// `ArrowReaderBuilder` does): the setters exist once, and `build` gives an
/// iterator of batches for a sync handle and a stream for an async one.
#[derive(Clone, Debug)]
#[must_use]
pub struct ReaderBuilder<H> {
    handle: H,
    columns: Vec<String>,
    /// What each is read as; empty when all are read as they are.
    wanted: Vec<Wanted>,
    /// The fields of the row read that no column is read for.
    absent: Vec<usize>,
    selection: Vec<Range<u64>>,
    batch_size: BatchSize,
    offset: u64,
    limit: Option<u64>,
    /// The first step that failed, reported when the reader is built.
    failed: Option<Arc<Error>>,
}

pub(crate) mod sealed {
    /// Seals [`Readable`](super::Readable) and the async source traits.
    pub trait Sealed {}
}

/// What a [`ReaderBuilder`] reads: a [`Tree`] or an [`RNTuple`], or their
/// async handles. Sealed; its methods are internal.
pub trait Readable: sealed::Sealed + Clone {
    #[doc(hidden)]
    fn path_(&self) -> &str;
    #[doc(hidden)]
    fn num_entries_(&self) -> u64;
    #[doc(hidden)]
    fn clusters_(&self) -> &[Range<u64>];
    /// Every column read by default.
    #[doc(hidden)]
    fn every_column(&self) -> Vec<String>;
    /// The columns a name stands for (a group: its sub-branches), checked
    /// to be readable.
    #[doc(hidden)]
    fn expand(&self, name: &str) -> Result<Vec<String>>;
    /// What a column holds.
    #[doc(hidden)]
    fn field_type_of(&self, name: &str) -> Result<FieldType>;
    /// How a column reads.
    #[doc(hidden)]
    fn interpretation_of(&self, name: &str, wanted: Wanted) -> Result<Interpretation>;
}

/// What a column is read as.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// What the branch or field reads as on its own.
    Own,
    /// What an element of a nested type reads: of a tree, the objects its
    /// split branches make.
    Nested,
    /// One value an entry.
    Values,
}

impl Wanted {
    /// What a row's field of this type reads.
    fn by(ty: &FieldType) -> Self {
        match ty {
            FieldType::Any => Self::Values,
            ty if ty.is_flat() => Self::Own,
            _ => Self::Nested,
        }
    }
}

/// A column to read: its name, and what it is read as.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub(crate) name: String,
    pub(crate) wanted: Wanted,
}

/// A [`Readable`] that reads synchronously from its source.
pub trait SyncReadable: Readable + Sync {
    /// Reads one column over sorted, disjoint runs of entries.
    #[doc(hidden)]
    fn read_column(&self, name: &str, wanted: Wanted, runs: &[Range<u64>]) -> Result<Column>;
    /// The same handle, reading through `source`.
    #[doc(hidden)]
    #[must_use]
    fn with_source(&self, source: Arc<dyn ReadAt>) -> Self;
    /// The same handle, for a reader: from each batch to the next, it keeps
    /// what they share, decoded.
    #[doc(hidden)]
    #[must_use]
    fn keeping(&self) -> Self;
    /// The handle a batch is planned and read with, of one that is
    /// [`keeping`](Self::keeping). No batch follows the `last`.
    #[doc(hidden)]
    #[must_use]
    fn next_batch(&self, _last: bool) -> Self {
        self.clone()
    }
    /// The runs of entries of a column that a selection holds.
    #[doc(hidden)]
    fn runs_of(&self, _name: &str, selection: &EntrySelection) -> Result<Vec<Range<u64>>> {
        selection.resolve(self.num_entries_())
    }
    /// The byte ranges reading `name` as `wanted` over `runs` fetches.
    #[doc(hidden)]
    fn plan(&self, name: &str, wanted: Wanted, runs: &[Range<u64>]) -> Vec<Range<FileOffset>>;
    /// The same, in steps: what step `step` fetches, which may read what
    /// the ones before it fetched to say where it is. `None` past the last;
    /// an error if the source fails.
    #[doc(hidden)]
    fn plan_step(
        &self,
        name: &str,
        wanted: Wanted,
        runs: &[Range<u64>],
        step: usize,
    ) -> Result<Option<Vec<Range<FileOffset>>>> {
        Ok((step == 0).then(|| self.plan(name, wanted, runs)))
    }
    /// The source to fetch the bytes of several columns from in one call, if
    /// it is one where that may be quicker.
    #[doc(hidden)]
    fn batch_source(&self) -> Option<Arc<dyn ReadAt>>;
    /// Counts `n` requests made for a handle of
    /// [`with_source`](Self::with_source), where they are counted.
    #[doc(hidden)]
    fn count_requests(&self, _n: u64) {}
    /// The file it is in.
    #[doc(hidden)]
    fn file_(&self) -> &File;
    /// The same handle, to read one of several columns with
    /// (see `File::apart`).
    #[doc(hidden)]
    #[must_use]
    fn apart(&self, beside: Option<&Beside>) -> Self;
}

impl sealed::Sealed for Tree {}

impl Readable for Tree {
    fn path_(&self) -> &str {
        self.path()
    }

    fn num_entries_(&self) -> u64 {
        self.len()
    }
    fn clusters_(&self) -> &[Range<u64>] {
        self.clusters()
    }
    fn every_column(&self) -> Vec<String> {
        self.readable_branches()
            .iter()
            .map(|b| b.unique_name().to_owned())
            .collect()
    }
    fn interpretation_of(&self, name: &str, wanted: Wanted) -> Result<Interpretation> {
        if wanted != Wanted::Own || self.reads_whole(name) {
            return self.objects_interpretation(name);
        }
        self.branch_or_err(name)?.interpretation().cloned()
    }
    fn field_type_of(&self, name: &str) -> Result<FieldType> {
        self.branch_or_err(name)?.field_type()
    }
    fn expand(&self, name: &str) -> Result<Vec<String>> {
        let b = self.branch_or_err(name)?;
        // A group's members that hold none of the tree's entries are left
        // out, as from the tree's columns; a branch named that holds none,
        // or a group all of whose members do, is refused now, not when read.
        let expanded = if b.is_group() {
            let all = b.readable();
            let held: Vec<&Branch> = all
                .iter()
                .copied()
                .filter(|m| !self.holds_none_of(m))
                .collect();
            if held.is_empty() && !all.is_empty() {
                return Err(self.none_held(b));
            }
            held
        } else if self.holds_none_of(b) {
            return Err(self.none_held(b));
        } else {
            vec![b]
        };
        expanded
            .into_iter()
            .map(|b| {
                b.interpretation()?;
                Ok(b.unique_name().to_owned())
            })
            .collect()
    }
}

impl SyncReadable for Tree {
    fn read_column(&self, name: &str, wanted: Wanted, runs: &[Range<u64>]) -> Result<Column> {
        if wanted != Wanted::Own || self.reads_whole(name) {
            return self.read_objects(name, wanted == Wanted::Values, runs);
        }
        self.read_runs(self.branch_or_err(name)?, runs)
    }
    fn runs_of(&self, name: &str, selection: &EntrySelection) -> Result<Vec<Range<u64>>> {
        self.runs(self.branch_or_err(name)?, selection)
    }
    fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Tree::with_source(self, source)
    }
    fn keeping(&self) -> Self {
        Tree::keeping(self)
    }
    fn next_batch(&self, last: bool) -> Self {
        Tree::next_batch(self, last)
    }
    fn plan(&self, name: &str, wanted: Wanted, runs: &[Range<u64>]) -> Vec<Range<FileOffset>> {
        // As `read_column` reads it.
        let whole = wanted != Wanted::Own || self.reads_whole(name);
        let branch = if whole {
            self.objects_branch(name).ok()
        } else {
            self.find_branch(name)
        };
        branch
            .map(|b| Tree::plan(self, b, whole, runs))
            .unwrap_or_default()
    }
    fn batch_source(&self) -> Option<Arc<dyn ReadAt>> {
        self.file().batch_source()
    }
    fn count_requests(&self, n: u64) {
        Tree::count_requests(self, n);
    }
    fn file_(&self) -> &File {
        self.file()
    }
    fn apart(&self, beside: Option<&Beside>) -> Self {
        Tree::apart(self, beside)
    }
}

impl Tree {
    /// A reader of every readable branch over every entry, one batch per
    /// cluster; narrow it with the builder's methods.
    pub fn reader(&self) -> ReaderBuilder<Self> {
        ReaderBuilder::new(self.clone())
    }
}

impl<H: Readable> ReaderBuilder<H> {
    pub(crate) fn new(handle: H) -> Self {
        let total = handle.num_entries_();
        Self {
            columns: handle.every_column(),
            wanted: Vec::new(),
            absent: Vec::new(),
            selection: if total > 0 {
                core::iter::once(0..total).collect()
            } else {
                Vec::new()
            },
            handle,
            batch_size: BatchSize::Cluster,
            offset: 0,
            limit: None,
            failed: None,
        }
    }

    /// Applies a step that may fail, unless one has failed already: its
    /// error is kept for the end of the chain.
    fn step(mut self, step: impl FnOnce(&mut Self) -> Result<()>) -> Self {
        if self.failed.is_none()
            && let Err(e) = step(&mut self)
        {
            self.failed = Some(Arc::new(e));
        }
        self
    }

    /// The builder, or the error of the first step that failed.
    pub(crate) fn checked(self) -> Result<Self> {
        if let Some(e) = &self.failed {
            return Err(e.replicate());
        }
        if let BatchSize::Entries(n) = self.batch_size {
            let selected = self.selection.iter().map(|r| r.end - r.start).sum::<u64>();
            let read = selected
                .saturating_sub(self.offset)
                .min(self.limit.unwrap_or(u64::MAX));
            if read.div_ceil(n.get()) > MAX_BATCHES {
                return Err(Error::limit_exceeded(format!(
                    "{read} entries in batches of {n}: more than {MAX_BATCHES} of them"
                )));
            }
        }
        Ok(self)
    }

    /// Which columns to read: branch names for a tree (a group stands for
    /// its sub-branches), field names for an `RNTuple`.
    ///
    /// An unknown column (`NotFound`), or one this version cannot read
    /// (`Unsupported`), is reported when the reader is built.
    pub fn projection(self, projection: impl Into<Projection>) -> Self {
        let projection = projection.into();
        self.step(|b| {
            b.wanted.clear();
            b.absent.clear();
            let Some(names) = projection.names else {
                b.columns = b.handle.every_column();
                return Ok(());
            };
            let mut out: Vec<String> = Vec::new();
            for name in &names {
                let there = match b.handle.expand(name) {
                    // A pattern, unless it is a name that is there.
                    Err(e) if e.kind() == ErrorKind::NotFound && is_pattern(name) => {
                        let mut all = b.handle.every_column();
                        all.retain(|c| matches(name, c));
                        if all.is_empty() {
                            return Err(Error::not_found(format!("no column matches `{name}`")));
                        }
                        all
                    }
                    expanded => expanded?,
                };
                for c in there {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
            b.columns = out;
            Ok(())
        })
    }

    /// Keeps, of the columns projected, those that `keep` is true of, by name
    /// and type.
    ///
    /// ```
    /// use rhizoid_io::columnar::{FieldType, Scalar};
    /// use rhizoid_io::{File, ReadOptions};
    /// # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
    /// # let tree = File::open(path, ReadOptions::new())?.tree("events")?;
    /// let floats = tree.reader().retain(|_, ty| *ty == FieldType::Scalar(Scalar::F32));
    /// assert!(floats.columns().contains(&"f32".to_owned()));
    /// assert!(!floats.columns().contains(&"jet_pt".to_owned()));
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// `InvalidInput`, when the reader is built, after
    /// [`with_row`](Self::with_row): a row needs its columns.
    pub fn retain(self, mut keep: impl FnMut(&str, &FieldType) -> bool) -> Self {
        self.step(|b| {
            if !b.wanted.is_empty() || !b.absent.is_empty() {
                return Err(Error::invalid_input(
                    "`retain` would take columns from a row",
                ));
            }
            let mut kept = Vec::with_capacity(b.columns.len());
            for name in core::mem::take(&mut b.columns) {
                if keep(&name, &b.handle.field_type_of(&name)?) {
                    kept.push(name);
                }
            }
            b.columns = kept;
            Ok(())
        })
    }

    /// Which entries to read. A selection of entries the tree or `RNTuple`
    /// does not have (`InvalidInput`) is reported when the reader is built.
    pub fn selection(self, selection: impl Into<EntrySelection>) -> Self {
        let selection = selection.into();
        self.step(|b| {
            b.selection = selection.resolve(b.handle.num_entries_())?;
            Ok(())
        })
    }

    /// How many entries a batch holds. The default is one cluster.
    pub fn batch_size(mut self, size: BatchSize) -> Self {
        self.batch_size = size;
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

    /// The fields of the row it reads that no column is read for.
    #[cfg(any(feature = "async", feature = "rayon"))]
    pub(crate) fn absent(&self) -> &[usize] {
        &self.absent
    }

    /// What it reads.
    pub(crate) fn handle(&self) -> &H {
        &self.handle
    }

    /// The columns that will be read, in order.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Reads the columns `R` names (`#[derive(Root)]`), checking once that
    /// each field can read its column. For tuples, see
    /// [`with_row_names`](Self::with_row_names).
    ///
    /// Reported when the reader is built: `NotFound` for a missing column;
    /// `TypeMismatch` if a field cannot read its column; `InvalidInput` if
    /// `R` names no columns (a tuple).
    pub fn with_row<R: Row>(self) -> Self {
        let names: Vec<String> = row_fields::<R>().into_iter().map(|f| f.name).collect();
        if names.iter().any(String::is_empty) {
            return self.step(|_| {
                Err(Error::invalid_input(
                    "a tuple row names no columns: use `rows_of` with the names",
                ))
            });
        }
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.with_row_names::<R>(&names)
    }

    /// As [`with_row`](Self::with_row), with the columns named here.
    ///
    /// Reported when the reader is built: as [`with_row`](Self::with_row),
    /// and `InvalidInput` if there are not as many names as fields.
    pub fn with_row_names<R: Row>(self, names: &[&str]) -> Self {
        self.step(|b| b.set_row_names::<R>(names))
    }

    fn set_row_names<R: Row>(&mut self, names: &[&str]) -> Result<()> {
        let fields = row_fields::<R>();
        if names.len() != fields.len() {
            return Err(Error::invalid_input(format!(
                "{} column names for a row of {} fields",
                names.len(),
                fields.len()
            )));
        }
        let mut columns = Vec::with_capacity(fields.len());
        let mut wanted = Vec::with_capacity(fields.len());
        let mut absent = Vec::new();
        for (at, (name, field)) in names.iter().zip(&fields).enumerate() {
            let by = Wanted::by(&field.ty);
            // The first of its names that there is.
            let found = core::iter::once(*name)
                .chain(field.aliases.iter().map(String::as_str))
                .map(|name| (name, self.handle.interpretation_of(name, by)))
                .find(|(_, i)| !matches!(i, Err(e) if e.kind() == ErrorKind::NotFound));
            let (name, interpretation) = match found {
                Some((name, interpretation)) => (name, interpretation?),
                None if field.default => {
                    absent.push(at);
                    continue;
                }
                // The error names the field's own.
                None => (*name, self.handle.interpretation_of(name, by)?),
            };
            if !field.ty.reads(&interpretation) {
                return Err(not_held(&self.handle, name, &interpretation, &field.ty));
            }
            columns.push(name.to_owned());
            wanted.push(by);
        }
        self.columns = columns;
        self.wanted = wanted;
        self.absent = absent;
        Ok(())
    }

    /// The handle, the columns and the runs of each batch.
    pub(crate) fn into_plan(self) -> (H, Vec<Request>, Vec<Vec<Range<u64>>>) {
        let plan = self.plan();
        // Columns named by a projection are read as they are.
        let wanted = self
            .wanted
            .into_iter()
            .chain(core::iter::repeat(Wanted::Own));
        let columns = self
            .columns
            .into_iter()
            .zip(wanted)
            .map(|(name, wanted)| Request { name, wanted })
            .collect();
        (self.handle, columns, plan)
    }

    /// The runs of each batch.
    fn plan(&self) -> Vec<Vec<Range<u64>>> {
        // Offset and limit apply to selected entries.
        let mut skip = self.offset;
        let mut left = self.limit.unwrap_or(u64::MAX);
        let mut runs = Vec::new();
        for r in &self.selection {
            let start = r.start + skip.min(r.end - r.start);
            skip -= start - r.start;
            let end = start + left.min(r.end - start);
            left -= end - start;
            if start < end {
                runs.push(start..end);
            }
        }
        match self.batch_size {
            BatchSize::Cluster => {
                let mut clusters: Vec<Range<u64>> = self.handle.clusters_().to_vec();
                let covered = clusters.last().map_or(0, |c| c.end);
                if runs.last().is_some_and(|r| r.end > covered) {
                    clusters.push(covered..u64::MAX);
                }
                clusters
                    .iter()
                    .filter(|c| !c.is_empty())
                    .map(|c| inside(&runs, c).collect::<Vec<_>>())
                    .filter(|b| !b.is_empty())
                    .collect()
            }
            BatchSize::Entries(n) => {
                let n = n.get();
                let (mut out, mut batch, mut size) = (Vec::new(), Vec::new(), 0_u64);
                for mut r in runs {
                    while r.start < r.end {
                        let take = (n - size).min(r.end - r.start);
                        batch.push(r.start..r.start + take);
                        r.start += take;
                        size += take;
                        if size == n {
                            out.push(core::mem::take(&mut batch));
                            size = 0;
                        }
                    }
                }
                if !batch.is_empty() {
                    out.push(batch);
                }
                out
            }
        }
    }
}

impl<H: SyncReadable> ReaderBuilder<H> {
    /// The reader: an iterator of batches, read on demand.
    ///
    /// The bytes of a batch of several columns are fetched together, before
    /// any is decoded, and are in memory until all are: those of one batch
    /// at a time. A file on a local disk ([`File::open`](crate::File::open))
    /// is read a column at a time. An `RNTuple`'s cluster read in part takes
    /// one more request for each level of collections or strings.
    ///
    /// The basket (or page) of each column that a batch ends inside of is
    /// kept, unpacked, for the next batch: one for each branch or `RNTuple`
    /// column read. A batch holds those of the one before until it ends,
    /// beside those it keeps: two for a branch where it goes from one basket
    /// to the next. All the baskets kept take no more than
    /// [`ReadLimits::max_object_bytes`](crate::ReadLimits::max_object_bytes)
    /// together: past that, one is read again. The last batch keeps none.
    ///
    /// With the `rayon` feature, the columns of a batch are read in parallel
    /// on the current pool, where that is quicker: each thread then holds
    /// the stored bytes of its column and one basket of it (or all its
    /// pages) unpacked, where one column at a time is held without it. The
    /// baskets unpacked at once take no more than `max_object_bytes`
    /// together, as without it: a column whose basket does not fit beside
    /// the others is read again, alone. The batches, and the error of one
    /// that fails, are the same.
    ///
    /// A thread that waits for the columns of a batch may begin other work of
    /// the pool. If you read several files or trees in parallel on it
    /// yourself, a thread may so begin another file and hold both. The
    /// `par_batches` of a [`Chain`](crate::Chain), with as many batches as
    /// threads or more, does so only where a column has several compressed
    /// baskets (or pages) in a batch: a thread then waits for them.
    ///
    /// # Errors
    ///
    /// The error of the first step that failed: `NotFound` or
    /// `Unsupported` for a column of the projection,
    /// `InvalidInput` for a selection of entries that are not
    /// there, `TypeMismatch` for a row that cannot read a column.
    pub fn build(self) -> Result<Reader<H>> {
        let (handle, columns, plan) = self.checked()?.into_plan();
        Ok(Reader {
            handle: handle.keeping(),
            names: columns.iter().map(|c| c.name.clone()).collect(),
            columns,
            plan: plan.into_iter(),
        })
    }

    /// Typed rows: the columns `R` names, entry by entry, read one
    /// batch at a time. A projection made before is replaced.
    ///
    /// # Errors
    ///
    /// As [`with_row`](Self::with_row).
    pub fn rows<R: Row>(self) -> Result<Rows<H, R>> {
        self.with_row::<R>().into_rows()
    }

    /// Typed rows of a tuple of fields, read from the named columns:
    /// `rows_of::<(f32, Vec<f32>)>(["MET_pt", "Muon_pt"])`.
    ///
    /// # Errors
    ///
    /// As [`with_row_names`](Self::with_row_names).
    pub fn rows_of<R: TupleRow>(self, names: R::Names<'_>) -> Result<Rows<H, R>> {
        self.with_row_names::<R>(names.as_ref()).into_rows()
    }

    /// The rows of a builder that reads a row's columns.
    pub(crate) fn into_rows<R: Row>(self) -> Result<Rows<H, R>> {
        let absent = self.absent.clone();
        Ok(Rows::new(self.build()?, absent))
    }

    /// The batches, read in parallel on the current rayon pool, in
    /// order. Each is fetched as [`build`](Self::build) says: about as many
    /// are in memory at once as there are threads. The columns of each are read
    /// one after the other, unless there are fewer batches than threads.
    /// A thread that waits for the baskets (or pages) of a column that has
    /// several compressed in a batch may begin another batch, and hold both.
    ///
    /// Of a tree, no basket is kept for the next batch, which another thread
    /// may read: one that several batches hold parts of is unpacked for each.
    /// Batches of a cluster, the default, or of several baskets read best.
    ///
    /// # Errors
    ///
    /// As [`build`](Self::build).
    #[cfg(feature = "rayon")]
    pub fn par_batches(
        self,
    ) -> Result<impl rayon::iter::IndexedParallelIterator<Item = Result<Batch>>>
    where
        H: Send + Sync,
    {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        let (handle, columns, plan) = self.checked()?.into_plan();
        let left = threads_left(plan.len());
        Ok(plan
            .into_par_iter()
            .map(move |runs| fetch_beside(&handle, &columns, runs, left)))
    }

    /// Typed rows, read in parallel on the current rayon pool, a batch at a
    /// time: in order when collected.
    ///
    /// # Errors
    ///
    /// As [`rows`](Self::rows).
    #[cfg(feature = "rayon")]
    pub fn par_rows<R: Row + Send>(
        self,
    ) -> Result<impl rayon::iter::ParallelIterator<Item = Result<R>>>
    where
        H: Send + Sync,
    {
        self.with_row::<R>().into_par_rows()
    }

    /// Typed rows of a tuple, as [`rows_of`](Self::rows_of), in parallel as
    /// [`par_rows`](Self::par_rows).
    ///
    /// # Errors
    ///
    /// As [`rows_of`](Self::rows_of).
    #[cfg(feature = "rayon")]
    pub fn par_rows_of<R: TupleRow + Send>(
        self,
        names: R::Names<'_>,
    ) -> Result<impl rayon::iter::ParallelIterator<Item = Result<R>>>
    where
        H: Send + Sync,
    {
        self.with_row_names::<R>(names.as_ref()).into_par_rows()
    }

    #[cfg(feature = "rayon")]
    fn into_par_rows<R: Row + Send>(
        self,
    ) -> Result<impl rayon::iter::ParallelIterator<Item = Result<R>>>
    where
        H: Send + Sync,
    {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        let absent = self.absent.clone();
        let (handle, columns, plan) = self.checked()?.into_plan();
        let left = threads_left(plan.len());
        Ok(plan.into_par_iter().flat_map_iter(move |runs| {
            rows_in(fetch_beside(&handle, &columns, runs, left), &absent)
        }))
    }
}

/// The rows of a batch, or its error.
#[cfg(feature = "rayon")]
pub(crate) fn rows_in<R: Row>(
    batch: Result<Batch>,
    absent: &[usize],
) -> impl Iterator<Item = Result<R>> + use<R> {
    let rows = batch.and_then(|batch| batch_rows(batch, absent));
    let (rows, error) = match rows {
        Ok(rows) => (rows, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    rows.into_iter().map(Ok).chain(error.map(Err))
}

/// The rows of a batch.
fn batch_rows<R: Row>(batch: Batch, absent: &[usize]) -> Result<Vec<R>> {
    let len = batch.len();
    let columns = batch.into_columns().into_iter().map(|(_, c)| c).collect();
    rows_of::<R>(len, columns, absent)
}

/// Each of `columns` over `runs`: several at once with the `rayon` feature,
/// where that is quicker, else one after the other.
fn read_each<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: &[Range<u64>],
) -> Result<Vec<Column>> {
    #[cfg(feature = "rayon")]
    if let Some(read) = together::read_each(handle, columns, runs) {
        return read;
    }
    read_in_turn(handle, columns, runs)
}

/// Each of `columns` over `runs`, one after the other.
fn read_in_turn<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: &[Range<u64>],
) -> Result<Vec<Column>> {
    columns
        .iter()
        .map(|c| handle.read_column(&c.name, c.wanted, runs))
        .collect()
}

/// Reads one batch, its bytes fetched first, in one request.
fn fetch_batch<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: Vec<Range<u64>>,
    last: bool,
) -> Result<Batch> {
    prefetch::at_once(&handle.next_batch(last), columns, &runs.clone(), |handle| {
        read_batch(handle, columns, runs)
    })
}

/// Whether so many batches read in parallel are fewer than the threads, so
/// that some are left to read the columns of each in parallel too. With
/// more, a thread waiting for the columns of one would begin another, and
/// hold both, as one waiting for the baskets of a column still may.
#[cfg(feature = "rayon")]
fn threads_left(batches: usize) -> bool {
    batches < rayon::current_num_threads()
}

/// As [`fetch_batch`], one of several batches read in parallel: its columns
/// one after the other, unless there are [`threads_left`].
#[cfg(feature = "rayon")]
fn fetch_beside<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: Vec<Range<u64>>,
    threads_left: bool,
) -> Result<Batch> {
    if threads_left {
        return fetch_batch(handle, columns, runs, true);
    }
    prefetch::at_once(handle, columns, &runs.clone(), |handle| {
        Ok(batch_of(
            columns,
            read_in_turn(handle, columns, &runs)?,
            runs,
        ))
    })
}

/// Reads one batch: every column over `runs`.
pub(crate) fn read_batch<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: Vec<Range<u64>>,
) -> Result<Batch> {
    Ok(batch_of(columns, read_each(handle, columns, &runs)?, runs))
}

/// The batch of `columns` over `runs`, `read` as they are.
fn batch_of(columns: &[Request], read: Vec<Column>, runs: Vec<Range<u64>>) -> Batch {
    let names = columns.iter().map(|c| c.name.clone());
    Batch::new(runs, names.zip(read).collect())
}

/// Batches of entries, read one at a time; made by
/// [`ReaderBuilder::build`] for a sync handle.
#[derive(Debug)]
pub struct Reader<H> {
    handle: H,
    names: Vec<String>,
    columns: Vec<Request>,
    plan: std::vec::IntoIter<Vec<Range<u64>>>,
}

impl<H> Reader<H> {
    /// The columns each batch holds, in order.
    pub fn columns(&self) -> &[String] {
        &self.names
    }
}

impl<H: SyncReadable> Iterator for Reader<H> {
    type Item = Result<Batch>;

    fn next(&mut self) -> Option<Result<Batch>> {
        let runs = self.plan.next()?;
        let last = self.plan.len() == 0;
        Some(fetch_batch(&self.handle, &self.columns, runs, last))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.plan.size_hint()
    }
}

impl<H: SyncReadable> ExactSizeIterator for Reader<H> {}

/// Typed rows, read one batch at a time; made by `rows` and `rows_of` of a
/// [`ReaderBuilder`], a [`Tree`] or an [`RNTuple`].
pub struct Rows<H, R> {
    reader: Reader<H>,
    absent: Vec<usize>,
    batch: std::vec::IntoIter<R>,
}

impl<H, R> fmt::Debug for Rows<H, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rows")
            .field("columns", &self.reader.columns)
            .finish_non_exhaustive()
    }
}

impl<H, R> Rows<H, R> {
    fn new(reader: Reader<H>, absent: Vec<usize>) -> Self {
        Self {
            reader,
            absent,
            batch: Vec::new().into_iter(),
        }
    }
}

impl<H: SyncReadable, R: Row> Iterator for Rows<H, R> {
    type Item = Result<R>;

    fn next(&mut self) -> Option<Result<R>> {
        loop {
            if let Some(row) = self.batch.next() {
                return Some(Ok(row));
            }
            let batch = match self.reader.next()? {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            };
            match batch_rows(batch, &self.absent) {
                Ok(rows) => self.batch = rows.into_iter(),
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

impl<H: SyncReadable, R: Row> FusedIterator for Rows<H, R> {}

impl Tree {
    /// A typed reader of a branch; the type is checked here, once. `name`
    /// is a branch's name, its [`unique_name`](crate::tree::Branch::unique_name)
    /// or its [`path`](crate::tree::Branch::path) (see [`Tree::find_branch`]).
    ///
    /// # Errors
    ///
    /// `NotFound`; `Unsupported` for a branch this version cannot read;
    /// `TypeMismatch` if it does not read as `T` (see [`ColumnType`]).
    pub fn column<T: ColumnType>(&self, name: &str) -> Result<ColumnReader<'_, T, Self>> {
        ColumnReader::new(self, self, name)
    }

    /// Typed rows: `tree.rows::<Event>()` for a `#[derive(Root)]` type.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::with_row`].
    pub fn rows<R: Row>(&self) -> Result<Rows<Self, R>> {
        self.reader().rows::<R>()
    }

    /// Typed rows of a tuple:
    /// `tree.rows_of::<(f32, Vec<f32>)>(["MET_pt", "Muon_pt"])`.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::with_row_names`].
    pub fn rows_of<R: TupleRow>(&self, names: R::Names<'_>) -> Result<Rows<Self, R>> {
        self.reader().rows_of::<R>(names)
    }

    /// Reads several branches over a selection of entries, each as its own
    /// type; every type is checked before anything is read.
    ///
    /// Their compressed bytes are fetched together, and are in memory until
    /// all are decoded; but those of a file on a local disk
    /// ([`File::open`](crate::File::open)), read a branch at a time.
    ///
    /// ```
    /// use rhizoid_io::{File, ReadOptions};
    /// # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
    /// # let tree = File::open(path, ReadOptions::new())?.tree("events")?;
    /// let (x, pt) = tree.read_columns::<(f32, Vec<f32>)>(["f32", "jet_pt"], 0..10)?;
    /// assert_eq!((x.len(), pt.len()), (10, 10));
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// `NotFound`, `Unsupported` or `TypeMismatch` for a branch, as
    /// [`Tree::column`]; as [`Tree::read`].
    pub fn read_columns<T: ColumnTypes>(
        &self,
        names: T::Names<'_>,
        selection: impl Into<EntrySelection>,
    ) -> Result<T::Output> {
        read_columns::<_, T>(self, &names, &selection.into())
    }
}

impl RNTuple {
    /// A typed reader of a field; the type is checked here, once.
    ///
    /// # Errors
    ///
    /// `NotFound`; `Unsupported` for a field this version cannot read;
    /// `TypeMismatch` if it does not read as `T` (see [`ColumnType`]).
    pub fn column<T: ColumnType>(&self, name: &str) -> Result<ColumnReader<'_, T, Self>> {
        ColumnReader::new(self, self, name)
    }

    /// Typed rows: `ntuple.rows::<Event>()` for a `#[derive(Root)]` type.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::with_row`].
    pub fn rows<R: Row>(&self) -> Result<Rows<Self, R>> {
        self.reader().rows::<R>()
    }

    /// Typed rows of a tuple, from the named fields.
    ///
    /// # Errors
    ///
    /// As [`ReaderBuilder::with_row_names`].
    pub fn rows_of<R: TupleRow>(&self, names: R::Names<'_>) -> Result<Rows<Self, R>> {
        self.reader().rows_of::<R>(names)
    }

    /// Reads several fields over a selection of entries, each as its own
    /// type; see [`Tree::read_columns`].
    ///
    /// # Errors
    ///
    /// As [`RNTuple::column`] and [`RNTuple::read`].
    pub fn read_columns<T: ColumnTypes>(
        &self,
        names: T::Names<'_>,
        selection: impl Into<EntrySelection>,
    ) -> Result<T::Output> {
        read_columns::<_, T>(self, &names, &selection.into())
    }
}

impl<H: SyncReadable> FusedIterator for Reader<H> {}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "selections of one run")]
mod tests {
    use super::*;

    /// A reader reads at most 2^24 batches: as many is fine, one more is
    /// refused when it is built.
    #[test]
    fn readers_read_at_most_so_many_batches() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let tree = File::open(path, crate::ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("t");
        let builder = |entries: u64, offset: u64| {
            ReaderBuilder {
                handle: tree.clone(),
                columns: Vec::new(),
                wanted: Vec::new(),
                absent: Vec::new(),
                selection: vec![0..entries],
                batch_size: BatchSize::Entries(NonZeroU64::MIN),
                offset,
                limit: None,
                failed: None,
            }
            .checked()
        };
        assert!(builder(MAX_BATCHES, 0).is_ok());
        let Err(e) = builder(MAX_BATCHES + 1, 0) else {
            unreachable!("one more is refused")
        };
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert!(builder(MAX_BATCHES + 1, 1).is_ok());
    }

    /// A selection made of one with a range going backwards is refused,
    /// whatever it is combined with, on either side.
    #[test]
    #[expect(
        clippy::reversed_empty_ranges,
        reason = "a range going backwards is the point"
    )]
    fn backward_ranges_spoil_what_they_combine_with() {
        let bad = EntrySelection::from_ranges([5..3]);
        let good = EntrySelection::from_ranges([0..2]);
        for (a, b) in [(&bad, &good), (&good, &bad)] {
            for combined in [a.union(b), a.intersect(b), a.and_then(b)] {
                assert!(combined.resolve(10).is_err(), "{combined:?}");
            }
        }
        assert!(good.union(&good).resolve(10).is_ok());
    }

    fn runs(s: &EntrySelection, total: u64) -> Vec<Range<u64>> {
        s.resolve(total).expect("resolve")
    }

    /// The parts of runs in a span are cut at its ends; a run that only
    /// touches it has none in it.
    #[test]
    fn parts_of_runs_inside_a_span() {
        let runs = [0..3, 5..8, 10..12, 14..20];
        let cut = |span: Range<u64>| inside(&runs, &span).collect::<Vec<_>>();
        assert_eq!(cut(0..20), runs);
        assert_eq!(cut(6..11), [6..8, 10..11]);
        assert_eq!(cut(3..5), []);
        assert_eq!(cut(8..14), core::slice::from_ref(&(10..12)));
        assert_eq!(cut(16..18), core::slice::from_ref(&(16..18)));
        assert_eq!(cut(20..30), []);
    }

    #[test]
    fn selections_normalize_and_combine() {
        let s = EntrySelection::from_ranges([5..8, 0..2, 1..3, 8..9, 4..4]);
        assert_eq!(runs(&s, 10), [0..3, 5..9]);
        assert_eq!(s.selected(10), 7);
        assert_eq!(
            runs(&EntrySelection::from_entry_list(&[3, 1, 2, 7]), 10),
            [1..4, 7..8]
        );
        assert_eq!(runs(&EntrySelection::from(4..), 10), [4..10]);
        assert_eq!(runs(&EntrySelection::from(..), 0), []);

        let a = EntrySelection::from_ranges([0..4, 6..10]);
        let b = EntrySelection::from(3..7);
        assert_eq!(runs(&a.union(&b), 10), [0..10]);
        assert_eq!(runs(&a.intersect(&b), 10), [3..4, 6..7]);
        // The 2nd to 5th selected entries of `a`: 2, 3, 6, 7.
        assert_eq!(
            runs(&a.and_then(&EntrySelection::from(2..6)), 10),
            [2..4, 6..8]
        );
        assert_eq!(
            runs(
                &EntrySelection::from(5..).and_then(&EntrySelection::from(2..)),
                10
            ),
            [7..10]
        );
        assert_eq!(runs(&EntrySelection::all().intersect(&b), 10), [3..7]);
    }

    #[test]
    fn bad_selections_fail_when_used() {
        let (hi, lo) = (5, 3);
        let backwards = EntrySelection::from_ranges([hi..lo]);
        assert_eq!(
            backwards.resolve(10).expect_err("backwards").kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            EntrySelection::from(8..12)
                .resolve(10)
                .expect_err("beyond")
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            EntrySelection::from(11..)
                .resolve(10)
                .expect_err("tail")
                .kind(),
            ErrorKind::InvalidInput
        );
    }

    /// Selections against a model: the set of entries, as booleans.
    mod model {
        use super::*;
        use proptest::prelude::*;

        const N: u64 = 64;
        const WIDE: u64 = 256;

        /// A selection and the entries it holds below `WIDE`.
        fn selection() -> impl Strategy<Value = (EntrySelection, Vec<bool>)> {
            (
                prop::collection::vec((0..=N, 0..=N), 0..6),
                prop::collection::vec(0..N, 0..6),
                prop::option::of(0..=N),
            )
                .prop_map(|(ranges, list, tail)| {
                    let ranges: Vec<Range<u64>> = ranges
                        .into_iter()
                        .map(|(a, b)| a.min(b)..a.max(b))
                        .collect();
                    let mut set = vec![false; usize::try_from(WIDE).unwrap_or(0)];
                    let mut mark = |e: u64| {
                        if let Some(s) = set.get_mut(usize::try_from(e).unwrap_or(usize::MAX)) {
                            *s = true;
                        }
                    };
                    ranges.iter().flat_map(Clone::clone).for_each(&mut mark);
                    list.iter().copied().for_each(&mut mark);
                    let mut sel = EntrySelection::from_ranges(ranges)
                        .union(&EntrySelection::from_entry_list(&list));
                    if let Some(t) = tail {
                        (t..WIDE).for_each(&mut mark);
                        sel = sel.union(&EntrySelection::from(t..));
                    }
                    (sel, set)
                })
        }

        fn members(s: &EntrySelection, total: u64) -> Vec<bool> {
            let mut set = vec![false; usize::try_from(WIDE).unwrap_or(0)];
            for r in s.resolve(total).expect("resolve") {
                for e in r {
                    set[usize::try_from(e).expect("small")] = true;
                }
            }
            set
        }

        fn below(set: &[bool], n: u64) -> Vec<bool> {
            set.iter()
                .enumerate()
                .map(|(i, &x)| x && (i as u64) < n)
                .collect()
        }

        proptest! {
            #[test]
            fn runs_are_normal_and_hold_the_entries((s, set) in selection()) {
                let runs = s.resolve(N).expect("resolve");
                // Sorted, non-empty, and neither overlapping nor touching.
                for w in runs.windows(2) {
                    prop_assert!(w[0].end < w[1].start, "{runs:?}");
                }
                prop_assert!(runs.iter().all(|r| r.start < r.end));
                prop_assert_eq!(members(&s, N), below(&set, N));
                let count = below(&set, N).iter().filter(|&&x| x).count() as u64;
                prop_assert_eq!(s.selected(N), count);
            }

            #[test]
            fn union_and_intersection_are_the_set_operations(
                (a, sa) in selection(),
                (b, sb) in selection(),
            ) {
                let union: Vec<bool> = sa.iter().zip(&sb).map(|(x, y)| *x || *y).collect();
                let both: Vec<bool> = sa.iter().zip(&sb).map(|(x, y)| *x && *y).collect();
                prop_assert_eq!(members(&a.union(&b), N), below(&union, N));
                prop_assert_eq!(members(&a.intersect(&b), N), below(&both, N));
                prop_assert_eq!(a.union(&b), b.union(&a));
                prop_assert_eq!(a.intersect(&b), b.intersect(&a));
            }

            #[test]
            fn and_then_picks_among_the_selected(
                (a, sa) in selection(),
                (b, sb) in selection(),
            ) {
                // Entry k of `b` is the k-th entry `a` selects.
                let picked: Vec<u64> =
                    sa.iter().enumerate().filter(|(_, x)| **x).map(|(i, _)| i as u64).collect();
                let mut want = vec![false; usize::try_from(WIDE).unwrap_or(0)];
                for (k, _) in sb.iter().enumerate().filter(|(_, x)| **x) {
                    if let Some(&e) = picked.get(k) {
                        want[usize::try_from(e).expect("small")] = true;
                    }
                }
                prop_assert_eq!(members(&a.and_then(&b), WIDE), want);
            }
        }
    }

    #[test]
    fn projections_combine() {
        let mut p = Projection::from(["a", "b"]);
        p.union(&Projection::from(["b", "c"]));
        assert_eq!(p, Projection::names(["a", "b", "c"]));
        p.intersect(&Projection::from(["c", "a", "z"]));
        assert_eq!(p, Projection::names(["a", "c"]));
        let mut all = Projection::all();
        all.intersect(&Projection::from("x"));
        assert_eq!(all, Projection::from("x"));
    }

    /// Selections that hold no entry are none: those of no entry at all,
    /// and those that start at the last number there is.
    #[test]
    fn selections_of_nothing_are_none() {
        let none = EntrySelection::none();
        assert_eq!(none.selected(10), 0);
        assert_eq!(runs(&none, 10), Vec::<Range<u64>>::new());
        assert_eq!(EntrySelection::from_entry_list(&[u64::MAX]), none);
        let last = EntrySelection::from(u64::MAX..);
        assert_eq!(last.intersect(&EntrySelection::all()), none);
        assert_eq!(EntrySelection::all().and_then(&last), none);
    }
}
