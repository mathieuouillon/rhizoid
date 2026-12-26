//! [`AsyncTree`] and [`AsyncRNTuple`]: the sync handles' metadata, with
//! async reads.

use core::fmt;
use core::ops::Range;
use std::sync::Arc;

use rhizoid_source::AsyncReadAt;

use super::{AsyncSource, RowStream, detached, drive};
use crate::columnar::{Column, ColumnType, ColumnTypes, FieldType};
use crate::core::error::Result;
use crate::element::{Row, TupleRow};
use crate::ntuple::{Field, RNTuple};
use crate::read::{
    ColumnReader, EntrySelection, Readable, ReaderBuilder, SyncReadable, Wanted, check_columns,
    sealed, wanted_of,
};
use crate::tree::{Branch, ReadStats, Tree};

/// Reads one column through `handle`: the bytes the plan names first, in
/// one request, then whatever the decoding still misses.
async fn read_column<H: SyncReadable, S: AsyncSource>(
    handle: &H,
    source: &S,
    name: &str,
    wanted: Wanted,
    selection: EntrySelection,
    read: impl Fn(&H, &str, EntrySelection) -> Result<Column>,
) -> Result<Column> {
    let runs = selection.resolve(handle.num_entries_()).unwrap_or_default();
    let first = handle.plan(name, wanted, &runs);
    // Whether a fetch came before the next run: before all but a first of
    // which nothing is planned.
    let mut fetched = !first.is_empty();
    drive(source, handle.file_().len(), first, |s| {
        if core::mem::replace(&mut fetched, true) {
            handle.count_requests(1);
        }
        read(&handle.with_source(s), name, selection.clone())
    })
    .await
}

/// Reads several columns, each as its own type, checked before anything is
/// fetched.
async fn read_columns<H: SyncReadable, S: AsyncSource, T: ColumnTypes>(
    handle: &H,
    source: &S,
    names: &[&str],
    selection: EntrySelection,
) -> Result<T::Output> {
    check_columns::<H, T>(handle, names)?;
    let mut columns = Vec::with_capacity(names.len());
    for (name, (_, _, values)) in names.iter().zip(T::each()) {
        let wanted = wanted_of(values);
        let read = |h: &H, n: &str, s: EntrySelection| {
            let runs = s.resolve(h.num_entries_())?;
            h.read_column(n, wanted, &runs)
        };
        columns.push(read_column(handle, source, name, wanted, selection.clone(), read).await?);
    }
    T::from_columns(columns)
}

/// A `TTree` of an [`AsyncFile`](super::AsyncFile): metadata as in
/// [`Tree`], reads `async`. Cheap to clone.
#[derive(Clone)]
pub struct AsyncTree<S = Arc<dyn AsyncReadAt>> {
    tree: Tree,
    source: S,
}

impl<S> fmt::Debug for AsyncTree<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AsyncTree").field(&self.tree).finish()
    }
}

impl<S: AsyncSource> AsyncTree<S> {
    pub(crate) fn new(tree: &Tree, source: S) -> Self {
        Self {
            tree: tree.with_source(detached()),
            source,
        }
    }

    pub(crate) fn sync(&self) -> &Tree {
        &self.tree
    }

    pub(crate) fn source(&self) -> &S {
        &self.source
    }

    /// The tree's name.
    pub fn name(&self) -> &str {
        self.tree.name()
    }

    /// The tree's title.
    pub fn title(&self) -> &str {
        self.tree.title()
    }

    /// The number of entries.
    pub fn len(&self) -> u64 {
        self.tree.len()
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The top-level branches.
    pub fn branches(&self) -> &[Branch] {
        self.tree.branches()
    }

    /// Every branch that holds values (not groups), depth first.
    pub fn readable_branches(&self) -> Vec<&Branch> {
        self.tree.readable_branches()
    }

    /// A branch by name, at any depth: of branches of one name, the first
    /// (see [`Tree::find_branch`]).
    pub fn find_branch(&self, name: &str) -> Option<&Branch> {
        self.tree.find_branch(name)
    }

    /// The branch that counts each of these columns, of those that have one
    /// (see [`Tree::counters`]).
    ///
    /// # Errors
    ///
    /// As [`Tree::counters`].
    pub fn counters<N: AsRef<str>>(
        &self,
        columns: impl IntoIterator<Item = N>,
    ) -> Result<Vec<(String, String)>> {
        self.tree.counters(columns)
    }

    /// The entry ranges of the clusters.
    pub fn clusters(&self) -> &[Range<u64>] {
        self.tree.clusters()
    }

    /// What reading through this handle has cost so far.
    pub fn read_stats(&self) -> ReadStats {
        self.tree.read_stats()
    }

    /// A typed reader of a branch; the type is checked here, once.
    ///
    /// # Errors
    ///
    /// As [`Tree::column`].
    pub fn column<T: ColumnType>(&self, name: &str) -> Result<ColumnReader<'_, T, Self>> {
        ColumnReader::new(self, self, name)
    }

    /// Reads a branch over a selection of entries, untyped; see
    /// [`Tree::read`]. The baskets are fetched in one request.
    ///
    /// # Errors
    ///
    /// As [`Tree::read`], plus the source's errors.
    pub async fn read(&self, name: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        read_column(
            &self.tree,
            &self.source,
            name,
            Wanted::Own,
            selection.into(),
            |t: &Tree, n: &str, s: EntrySelection| t.read(n, s),
        )
        .await
    }

    /// A reader of several branches: the same builder as [`Tree::reader`],
    /// whose `build` gives a stream of batches.
    pub fn reader(&self) -> ReaderBuilder<Self> {
        ReaderBuilder::new(self.clone())
    }

    /// Typed rows, as a [`Stream`](futures_core::Stream); see
    /// [`Tree::rows`].
    ///
    /// # Errors
    ///
    /// As [`Tree::rows`].
    pub fn rows<R: Row>(&self) -> Result<RowStream<Self, R>> {
        self.reader().rows::<R>()
    }

    /// Typed rows of a tuple; see [`Tree::rows_of`].
    ///
    /// # Errors
    ///
    /// As [`Tree::rows_of`].
    pub fn rows_of<R: TupleRow>(&self, names: R::Names<'_>) -> Result<RowStream<Self, R>> {
        self.reader().rows_of::<R>(names)
    }

    /// Reads several columns, each as its own type; see
    /// [`Tree::read_columns`].
    ///
    /// # Errors
    ///
    /// As [`Tree::read_columns`], plus the source's errors.
    pub async fn read_columns<T: ColumnTypes>(
        &self,
        names: T::Names<'_>,
        selection: impl Into<EntrySelection>,
    ) -> Result<T::Output> {
        read_columns::<_, _, T>(&self.tree, &self.source, names.as_ref(), selection.into()).await
    }
}

impl<T: ColumnType, S: AsyncSource> ColumnReader<'_, T, AsyncTree<S>> {
    /// Reads a selection of entries.
    ///
    /// # Errors
    ///
    /// As [`Tree::read`], plus the source's errors.
    pub async fn read(&self, selection: impl Into<EntrySelection>) -> Result<T::Output> {
        let names = [self.name()];
        let (column,) = self.handle().read_columns::<(T,)>(names, selection).await?;
        Ok(column)
    }
}

impl<S: AsyncSource> sealed::Sealed for AsyncTree<S> {}

impl<S: AsyncSource> Readable for AsyncTree<S> {
    fn path_(&self) -> &str {
        self.tree.path_()
    }

    fn num_entries_(&self) -> u64 {
        self.tree.num_entries_()
    }
    fn clusters_(&self) -> &[Range<u64>] {
        self.tree.clusters_()
    }
    fn every_column(&self) -> Vec<String> {
        self.tree.every_column()
    }
    fn expand(&self, name: &str) -> Result<Vec<String>> {
        self.tree.expand(name)
    }
    fn field_type_of(&self, name: &str) -> Result<FieldType> {
        self.tree.field_type_of(name)
    }
    fn interpretation_of(
        &self,
        name: &str,
        wanted: Wanted,
    ) -> Result<crate::columnar::Interpretation> {
        self.tree.interpretation_of(name, wanted)
    }
}

/// An `RNTuple` of an [`AsyncFile`](super::AsyncFile): metadata as in
/// [`RNTuple`], reads `async`. Cheap to clone.
#[derive(Clone)]
pub struct AsyncRNTuple<S = Arc<dyn AsyncReadAt>> {
    ntuple: RNTuple,
    source: S,
}

impl<S> fmt::Debug for AsyncRNTuple<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AsyncRNTuple").field(&self.ntuple).finish()
    }
}

impl<S: AsyncSource> AsyncRNTuple<S> {
    pub(crate) fn new(ntuple: &RNTuple, source: S) -> Self {
        Self {
            ntuple: ntuple.with_source(detached()),
            source,
        }
    }

    pub(crate) fn sync(&self) -> &RNTuple {
        &self.ntuple
    }

    pub(crate) fn source(&self) -> &S {
        &self.source
    }

    /// The `RNTuple`'s name.
    pub fn name(&self) -> &str {
        self.ntuple.name()
    }

    /// Its description.
    pub fn description(&self) -> &str {
        self.ntuple.description()
    }

    /// What wrote it.
    pub fn written_by(&self) -> &str {
        self.ntuple.written_by()
    }

    /// The format version: epoch, major, minor, patch.
    pub fn format_version(&self) -> [u16; 4] {
        self.ntuple.format_version()
    }

    /// The number of entries.
    pub fn len(&self) -> u64 {
        self.ntuple.len()
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The entry ranges of the clusters.
    pub fn clusters(&self) -> &[Range<u64>] {
        self.ntuple.clusters()
    }

    /// The top-level fields.
    pub fn fields(&self) -> Vec<Field<'_>> {
        self.ntuple.fields()
    }

    /// A field by name; sub-fields of records by dotted path.
    pub fn find_field(&self, path: &str) -> Option<Field<'_>> {
        self.ntuple.find_field(path)
    }

    /// A typed reader of a field; the type is checked here, once.
    ///
    /// # Errors
    ///
    /// As [`RNTuple::column`].
    pub fn column<T: ColumnType>(&self, name: &str) -> Result<ColumnReader<'_, T, Self>> {
        ColumnReader::new(self, self, name)
    }

    /// Reads a field over a selection of entries, untyped; see
    /// [`RNTuple::read`]. The pages are fetched in one request.
    ///
    /// # Errors
    ///
    /// As [`RNTuple::read`], plus the source's errors.
    pub async fn read(&self, path: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        read_column(
            &self.ntuple,
            &self.source,
            path,
            Wanted::Own,
            selection.into(),
            |n: &RNTuple, p: &str, s: EntrySelection| n.read(p, s),
        )
        .await
    }

    /// A reader of several fields: the same builder as
    /// [`RNTuple::reader`], whose `build` gives an
    /// stream of batches.
    pub fn reader(&self) -> ReaderBuilder<Self> {
        ReaderBuilder::new(self.clone())
    }

    /// Typed rows, as a [`Stream`](futures_core::Stream); see
    /// [`RNTuple::rows`].
    ///
    /// # Errors
    ///
    /// As [`RNTuple::rows`].
    pub fn rows<R: Row>(&self) -> Result<RowStream<Self, R>> {
        self.reader().rows::<R>()
    }

    /// Typed rows of a tuple; see [`RNTuple::rows_of`].
    ///
    /// # Errors
    ///
    /// As [`RNTuple::rows_of`].
    pub fn rows_of<R: TupleRow>(&self, names: R::Names<'_>) -> Result<RowStream<Self, R>> {
        self.reader().rows_of::<R>(names)
    }

    /// Reads several columns, each as its own type; see
    /// [`RNTuple::read_columns`].
    ///
    /// # Errors
    ///
    /// As [`RNTuple::read_columns`], plus the source's errors.
    pub async fn read_columns<T: ColumnTypes>(
        &self,
        names: T::Names<'_>,
        selection: impl Into<EntrySelection>,
    ) -> Result<T::Output> {
        read_columns::<_, _, T>(&self.ntuple, &self.source, names.as_ref(), selection.into()).await
    }
}

impl<T: ColumnType, S: AsyncSource> ColumnReader<'_, T, AsyncRNTuple<S>> {
    /// Reads a selection of entries.
    ///
    /// # Errors
    ///
    /// As [`RNTuple::read`], plus the source's errors.
    pub async fn read(&self, selection: impl Into<EntrySelection>) -> Result<T::Output> {
        let names = [self.name()];
        let (column,) = self.handle().read_columns::<(T,)>(names, selection).await?;
        Ok(column)
    }
}

impl<S: AsyncSource> sealed::Sealed for AsyncRNTuple<S> {}

impl<S: AsyncSource> Readable for AsyncRNTuple<S> {
    fn path_(&self) -> &str {
        self.ntuple.path_()
    }

    fn num_entries_(&self) -> u64 {
        self.ntuple.num_entries_()
    }
    fn clusters_(&self) -> &[Range<u64>] {
        self.ntuple.clusters_()
    }
    fn every_column(&self) -> Vec<String> {
        self.ntuple.every_column()
    }
    fn expand(&self, name: &str) -> Result<Vec<String>> {
        self.ntuple.expand(name)
    }
    fn field_type_of(&self, name: &str) -> Result<FieldType> {
        self.ntuple.field_type_of(name)
    }
    fn interpretation_of(
        &self,
        name: &str,
        wanted: Wanted,
    ) -> Result<crate::columnar::Interpretation> {
        self.ntuple.interpretation_of(name, wanted)
    }
}
