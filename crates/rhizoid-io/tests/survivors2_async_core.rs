//! What the other tests left unpinned in the async API (found by mutation
//! testing): the file's title, an `RNTuple`'s description, what a read
//! through an async tree costs, how many batches a stream has left, and
//! the entries of a fetched batch.

#![cfg(feature = "async")]

use std::future::Future;
use std::io;
use std::ops::Range;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use bytes::Bytes;
use futures_core::Stream;
use futures_core::future::BoxFuture;
use rhizoid_io::io::{AsyncReadAt, FileOffset, MemorySink, ReadAt};
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, WriteOptions};

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// A minimal executor: polls on this thread, parking while pending.
fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

/// A future that is pending once, then ready.
struct PendingOnce(bool);

impl Future for PendingOnce {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Bytes in memory whose reads are each pending once before they are
/// served, as a remote source's are.
struct Slow(Vec<u8>);

impl AsyncReadAt for Slow {
    fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
        Box::pin(std::future::ready(ReadAt::len(&self.0)))
    }
    fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
        let out = ReadAt::read_at(&self.0, range);
        Box::pin(async move {
            PendingOnce(false).await;
            out
        })
    }
}

/// A file titled "a title", with a tree of three entries and an `RNTuple`
/// described as "hits".
fn file() -> Vec<u8> {
    let sink = MemorySink::new();
    let options = WriteOptions::new().title("a title");
    let f = FileWriter::create_in(sink.clone(), "survivors2.root", options).expect("create");
    f.put_tree(
        "t",
        [("x", vec![1.0_f64, 2.0, 3.0].into())],
        TreeOptions::new(),
    )
    .expect("a tree");
    f.put_rntuple(
        "nt",
        [("x", vec![1.0_f64, 2.0, 3.0].into())],
        RNTupleOptions::new().description("hits"),
    )
    .expect("an RNTuple");
    f.finish().expect("finish");
    sink.take()
}

#[test]
fn async_handles_give_the_title_and_the_description() {
    let file = block_on(File::open_async(file(), ReadOptions::new())).expect("open");
    assert_eq!(file.title(), "a title");
    let nt = block_on(file.rntuple("nt")).expect("rntuple");
    assert_eq!(nt.description(), "hits");
}

#[test]
fn reads_through_an_async_tree_are_counted() {
    let file = block_on(File::open_async(file(), ReadOptions::new())).expect("open");
    let tree = block_on(file.tree("t")).expect("tree");
    let before = tree.read_stats();
    block_on(tree.read("x", ..)).expect("read");
    let after = tree.read_stats();
    assert!(after.requests > before.requests, "{after:?}");
    assert!(after.baskets > before.baskets, "{after:?}");
    assert!(after.bytes_read > before.bytes_read, "{after:?}");
    assert!(
        after.bytes_decompressed > before.bytes_decompressed,
        "{after:?}"
    );
}

/// A stream of three batches says how many are left, the one being
/// fetched included.
#[test]
fn a_stream_says_how_many_batches_are_left() {
    let source = Slow(file());
    let file = block_on(File::open_async(source, ReadOptions::new())).expect("open");
    let tree = block_on(file.tree("t")).expect("tree");
    let mut stream = tree
        .reader()
        .batch_size(BatchSize::entries(1))
        .build()
        .expect("reader");
    assert_eq!(stream.size_hint(), (3, Some(3)));

    // The first poll starts fetching the first batch, and waits for it.
    let mut cx = Context::from_waker(Waker::noop());
    assert!(Pin::new(&mut stream).poll_next(&mut cx).is_pending());
    assert_eq!(stream.size_hint(), (3, Some(3)));

    let first = block_on(std::future::poll_fn(|cx| {
        Pin::new(&mut stream).poll_next(cx)
    }));
    assert_eq!(first.expect("a batch").expect("read").len(), 1);
    assert_eq!(stream.size_hint(), (2, Some(2)));
    let mut left = 0;
    while let Some(b) = block_on(std::future::poll_fn(|cx| {
        Pin::new(&mut stream).poll_next(cx)
    })) {
        b.expect("read");
        left += 1;
    }
    assert_eq!(left, 2);
    assert_eq!(stream.size_hint(), (0, Some(0)));
}

/// The batches `next_cluster` fetches name their entries: one each, in
/// order.
#[test]
fn fetched_batches_name_their_entries() {
    let file = block_on(File::open_async(file(), ReadOptions::new())).expect("open");
    let tree = block_on(file.tree("t")).expect("tree");
    let mut stream = tree
        .reader()
        .batch_size(BatchSize::entries(1))
        .build()
        .expect("reader");
    let mut entries = Vec::new();
    while let Some(c) = block_on(stream.next_cluster()).expect("fetch") {
        let mine: Vec<u64> = c.entry_ranges().iter().cloned().flatten().collect();
        assert_eq!(mine.len(), 1, "{:?}", c.entry_ranges());
        entries.extend(mine);
    }
    assert_eq!(entries, [0, 1, 2]);
}
