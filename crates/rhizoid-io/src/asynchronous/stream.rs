//! [`BatchStream`]: batches of an async tree or `RNTuple`, and
//! [`ClusterReader`]: one batch's bytes, decoded wherever the caller likes.

use core::fmt;
use core::future::Future;
use core::ops::Range;
use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::sync::Arc;

use futures_core::Stream;
use rhizoid_source::FileOffset;

use super::{AsyncRNTuple, AsyncSource, AsyncTree, MAX_ROUNDS};
use crate::columnar::Batch;
use crate::core::error::{Error, ErrorKind, Result};
use crate::element::{Row, TupleRow, rows_of};
use crate::ntuple::RNTuple;
use crate::read::prefetch::{Prefetched, normalize, within};
use crate::read::{Readable, ReaderBuilder, Request, SyncReadable, read_batch};
use crate::tree::Tree;

/// An async handle a [`BatchStream`] reads: [`AsyncTree`] or
/// [`AsyncRNTuple`]. Sealed; its items are internal.
pub trait AsyncReadable: Readable + Unpin {
    #[doc(hidden)]
    type Sync: SyncReadable + Unpin;
    #[doc(hidden)]
    type Source: AsyncSource;
    #[doc(hidden)]
    fn parts(&self) -> (&Self::Sync, &Self::Source);
}

impl<S: AsyncSource> AsyncReadable for AsyncTree<S> {
    type Sync = Tree;
    type Source = S;
    fn parts(&self) -> (&Tree, &S) {
        (self.sync(), self.source())
    }
}

impl<S: AsyncSource> AsyncReadable for AsyncRNTuple<S> {
    type Sync = RNTuple;
    type Source = S;
    fn parts(&self) -> (&RNTuple, &S) {
        (self.sync(), self.source())
    }
}

impl<S: AsyncSource> ReaderBuilder<AsyncTree<S>> {
    /// The reader: a [`Stream`] of batches, each fetched in one request
    /// and then decoded.
    ///
    /// # Errors
    ///
    /// The error of the first step of the builder that failed.
    pub fn build(self) -> Result<BatchStream<AsyncTree<S>>> {
        Ok(BatchStream::new(self.checked()?))
    }

    /// Typed rows: the columns `R` names, entry by entry, fetched one
    /// batch at a time.
    ///
    /// # Errors
    ///
    /// As [`with_row`](Self::with_row).
    pub fn rows<R: Row>(self) -> Result<RowStream<AsyncTree<S>, R>> {
        RowStream::new(self.with_row::<R>().checked()?)
    }

    /// Typed rows of a tuple of fields, read from the named columns.
    ///
    /// # Errors
    ///
    /// As [`with_row_names`](Self::with_row_names).
    pub fn rows_of<R: TupleRow>(self, names: R::Names<'_>) -> Result<RowStream<AsyncTree<S>, R>> {
        RowStream::new(self.with_row_names::<R>(names.as_ref()).checked()?)
    }
}

impl<S: AsyncSource> ReaderBuilder<AsyncRNTuple<S>> {
    /// The reader: a [`Stream`] of batches, each fetched in one request
    /// and then decoded.
    ///
    /// # Errors
    ///
    /// The error of the first step of the builder that failed.
    pub fn build(self) -> Result<BatchStream<AsyncRNTuple<S>>> {
        Ok(BatchStream::new(self.checked()?))
    }

    /// Typed rows: the columns `R` names, entry by entry, fetched one
    /// batch at a time.
    ///
    /// # Errors
    ///
    /// As [`with_row`](Self::with_row).
    pub fn rows<R: Row>(self) -> Result<RowStream<AsyncRNTuple<S>, R>> {
        RowStream::new(self.with_row::<R>().checked()?)
    }

    /// Typed rows of a tuple of fields, read from the named columns.
    ///
    /// # Errors
    ///
    /// As [`with_row_names`](Self::with_row_names).
    pub fn rows_of<R: TupleRow>(
        self,
        names: R::Names<'_>,
    ) -> Result<RowStream<AsyncRNTuple<S>, R>> {
        RowStream::new(self.with_row_names::<R>(names.as_ref()).checked()?)
    }
}

/// A batch being read.
struct Reading<H> {
    runs: Vec<Range<u64>>,
    /// Its fetched bytes, and the handle that reads them.
    store: Arc<Prefetched>,
    handle: H,
    /// The round it is in.
    round: usize,
}

enum State<H, F> {
    Idle,
    Fetching {
        batch: Reading<H>,
        ranges: Vec<Range<FileOffset>>,
        fetch: F,
    },
}

/// Batches of entries of an async tree or `RNTuple`, as a [`Stream`]; made
/// by [`ReaderBuilder::build`].
///
/// Each batch's bytes (every basket or page its columns need) are fetched
/// in one `read_ranges` call, then decoded. To decode on other threads
/// while the next batch is fetched, take batches with
/// [`next_cluster`](Self::next_cluster) instead.
///
/// The basket or page of each column that a batch ends inside of is kept,
/// as [the sync reader](ReaderBuilder::build) keeps it, and is not fetched
/// again; by batches taken with `next_cluster`, if the one before was
/// decoded when the next is asked for.
pub struct BatchStream<H: AsyncReadable> {
    handle: H,
    /// The sync handle, keeping what one batch shares with the next.
    sync: H::Sync,
    columns: Arc<[Request]>,
    names: Arc<[String]>,
    plan: std::vec::IntoIter<Vec<Range<u64>>>,
    state: State<H::Sync, <H::Source as AsyncSource>::Fetch>,
}

impl<H: AsyncReadable> fmt::Debug for BatchStream<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchStream")
            .field("columns", &self.names)
            .field("batches_left", &self.plan.len())
            .finish_non_exhaustive()
    }
}

impl<H: AsyncReadable> BatchStream<H> {
    fn new(builder: ReaderBuilder<H>) -> Self {
        let names = builder.columns().to_vec();
        let (handle, columns, plan) = builder.into_plan();
        Self {
            sync: handle.parts().0.keeping(),
            handle,
            names: names.into(),
            columns: columns.into(),
            plan: plan.into_iter(),
            state: State::Idle,
        }
    }

    /// The columns read, in order.
    pub fn columns(&self) -> &[String] {
        &self.names
    }

    /// Starts fetching `ranges` for `batch`.
    fn start(&mut self, batch: Reading<H::Sync>, ranges: Vec<Range<FileOffset>>) {
        self.sync.count_requests(1);
        let fetch = self.handle.parts().1.fetch(ranges.clone());
        self.state = State::Fetching {
            batch,
            ranges,
            fetch,
        };
    }

    /// Polls until the next batch's planned bytes are fetched.
    fn poll_fetched(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Reading<H::Sync>>>> {
        loop {
            match core::mem::replace(&mut self.state, State::Idle) {
                State::Idle => {
                    let Some(runs) = self.plan.next() else {
                        return Poll::Ready(Ok(None));
                    };
                    let last = self.plan.len() == 0;
                    let len = self.sync.file_().len();
                    let store = Arc::new(Prefetched::new(len));
                    let handle = self
                        .sync
                        .next_batch(last)
                        .with_source(Arc::clone(&store) as _);
                    let plan = self
                        .columns
                        .iter()
                        .flat_map(|c| handle.plan(&c.name, c.wanted, &runs));
                    let ranges = normalize(within(plan.collect(), len));
                    let batch = Reading {
                        runs,
                        store,
                        handle,
                        round: 0,
                    };
                    if ranges.is_empty() {
                        return Poll::Ready(Ok(Some(batch)));
                    }
                    self.start(batch, ranges);
                }
                State::Fetching {
                    batch,
                    ranges,
                    mut fetch,
                } => match Pin::new(&mut fetch).poll(cx) {
                    Poll::Pending => {
                        self.state = State::Fetching {
                            batch,
                            ranges,
                            fetch,
                        };
                        return Poll::Pending;
                    }
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                    Poll::Ready(Ok(bytes)) => {
                        if let Err(e) = batch.store.insert(&ranges, bytes) {
                            return Poll::Ready(Err(e));
                        }
                        return Poll::Ready(Ok(Some(batch)));
                    }
                },
            }
        }
    }

    /// The next batch's bytes, fetched, as a [`ClusterReader`] to decode
    /// on any thread (with the default batch size, one cluster). `None`
    /// after the last batch.
    ///
    /// The bytes are those the plan names: every basket or page of the
    /// batch's columns in its entries, the baskets of counter branches, and
    /// for `RNTuple` columns below a collection, every page in the batch's
    /// clusters.
    ///
    /// # Errors
    ///
    /// The source's errors.
    pub async fn next_cluster(&mut self) -> Result<Option<ClusterReader<H::Sync>>> {
        let fetched = core::future::poll_fn(|cx| self.poll_fetched(cx)).await?;
        Ok(fetched.map(|batch| ClusterReader {
            handle: batch.handle,
            columns: Arc::clone(&self.columns),
            runs: batch.runs,
            store: batch.store,
        }))
    }
}

impl<H: AsyncReadable> Stream for BatchStream<H> {
    type Item = Result<Batch>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Batch>>> {
        let this = self.get_mut();
        loop {
            let mut batch = match ready!(this.poll_fetched(cx)) {
                Err(e) => return Poll::Ready(Some(Err(e))),
                Ok(None) => return Poll::Ready(None),
                Ok(Some(f)) => f,
            };
            let out = read_batch(&batch.handle, &this.columns, batch.runs.clone());
            match batch.store.missing_for(&out) {
                None => return Poll::Ready(Some(out)),
                Some(_) if batch.round + 1 >= MAX_ROUNDS => {
                    return Poll::Ready(Some(Err(Error::limit_exceeded(format!(
                        "a batch needed more than {MAX_ROUNDS} dependent requests"
                    )))));
                }
                Some(missing) => {
                    batch.round += 1;
                    this.start(batch, normalize(missing));
                }
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.plan.len() + usize::from(matches!(self.state, State::Fetching { .. }));
        (n, Some(n))
    }
}

/// Typed rows of an async tree or `RNTuple`, as a [`Stream`]; made by
/// `rows` and `rows_of` of its [`ReaderBuilder`], or of itself. The entries
/// of a batch are fetched in one request.
pub struct RowStream<H: AsyncReadable, R> {
    batches: BatchStream<H>,
    absent: Vec<usize>,
    rows: std::vec::IntoIter<R>,
}

impl<H: AsyncReadable, R> fmt::Debug for RowStream<H, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RowStream")
            .field("columns", &self.batches.names)
            .finish_non_exhaustive()
    }
}

impl<H: AsyncReadable, R> RowStream<H, R> {
    /// Of a builder that reads a row's columns.
    fn new(builder: ReaderBuilder<H>) -> Result<Self> {
        let absent = builder.absent().to_vec();
        Ok(Self {
            batches: BatchStream::new(builder.checked()?),
            absent,
            rows: Vec::new().into_iter(),
        })
    }
}

/// The rows are never pinned: they are given by value.
impl<H: AsyncReadable, R> Unpin for RowStream<H, R> {}

impl<H: AsyncReadable, R: Row> Stream for RowStream<H, R> {
    type Item = Result<R>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<R>>> {
        let this = self.get_mut();
        loop {
            if let Some(row) = this.rows.next() {
                return Poll::Ready(Some(Ok(row)));
            }
            match ready!(Pin::new(&mut this.batches).poll_next(cx)) {
                None => return Poll::Ready(None),
                Some(Err(e)) => return Poll::Ready(Some(Err(e))),
                Some(Ok(batch)) => {
                    let len = batch.len();
                    let columns = batch.into_columns().into_iter().map(|(_, c)| c).collect();
                    match rows_of::<R>(len, columns, &this.absent) {
                        Ok(rows) => this.rows = rows.into_iter(),
                        Err(e) => return Poll::Ready(Some(Err(e))),
                    }
                }
            }
        }
    }
}

/// One batch's bytes, fetched by [`BatchStream::next_cluster`]: decode it
/// with [`decode`](Self::decode) on any thread (`spawn_blocking`, rayon)
/// while the stream fetches the next one.
pub struct ClusterReader<H> {
    handle: H,
    columns: Arc<[Request]>,
    runs: Vec<Range<u64>>,
    store: Arc<Prefetched>,
}

impl<H> fmt::Debug for ClusterReader<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClusterReader")
            .field("entries", &self.runs)
            .field("columns", &self.columns)
            .finish_non_exhaustive()
    }
}

impl<H: SyncReadable> ClusterReader<H> {
    /// The entries of the batch, as runs.
    pub fn entry_ranges(&self) -> &[Range<u64>] {
        &self.runs
    }

    /// Decodes the batch. Synchronous: no I/O, only the bytes in hand.
    ///
    /// # Errors
    ///
    /// Decompression and format errors; `Io` if decoding needed bytes the
    /// plan did not fetch (reading the batch through the stream fetches
    /// them).
    pub fn decode(self) -> Result<Batch> {
        let out = read_batch(&self.handle, &self.columns, self.runs);
        match self.store.missing_for(&out) {
            None => out,
            Some(missing) => Err(Error::new(
                ErrorKind::Io,
                format!(
                    "decoding the batch needed {} byte ranges its plan did not fetch",
                    missing.len()
                ),
            )),
        }
    }
}
