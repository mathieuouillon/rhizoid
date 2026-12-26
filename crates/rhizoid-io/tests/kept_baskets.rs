//! Batches of a tree that end inside baskets: each is what a read of its
//! entries is, and each basket is fetched and unpacked once.

use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use rhizoid_io::io::{Counted, FileOffset, ReadAt};
use rhizoid_io::read::{BatchSize, EntrySelection};
use rhizoid_io::tree::{Tree, TreeOptions};
use rhizoid_io::{
    Chain, Compression, ErrorKind, File, FileWriter, ReadLimits, ReadOptions, Root, WriteOptions,
};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    xyz: [f32; 3],
    pt: Vec<f64>,
    label: String,
}

fn event(i: u16) -> Event {
    Event {
        run: i32::from(i),
        xyz: [0.5, 1.5, f32::from(i)],
        pt: (0..i % 4).map(|k| f64::from(i) + f64::from(k)).collect(),
        label: format!("e{i}"),
    }
}

const ENTRIES: u16 = 900;
/// The branches of an `Event`, the counter of `pt` included.
const BRANCHES: u64 = 5;
/// The baskets of each, one for each cluster.
const CLUSTERS: u64 = 3;

fn path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rhizoid-kept-{name}-{}.root", std::process::id()))
}

/// Writes a file of a tree `t` of `Event`s, `entries` of them in three
/// clusters.
fn write(name: &str, compression: Compression, entries: u16) -> PathBuf {
    let path = path(name);
    let options = WriteOptions::new().compression(compression);
    let f = FileWriter::create(&path, options).expect("create");
    let options = TreeOptions::new().cluster_entries(u64::from(entries).div_ceil(CLUSTERS));
    let mut t = f.tree::<Event>("t", options).expect("tree");
    t.extend((0..entries).map(event)).expect("write");
    t.finish().expect("write");
    f.finish().expect("finish");
    path
}

/// The bytes of such a file.
fn file(name: &str, compression: Compression) -> Vec<u8> {
    let path = write(name, compression, ENTRIES);
    let bytes = std::fs::read(&path).expect("read");
    std::fs::remove_file(&path).ok();
    bytes
}

fn in_memory(bytes: &[u8], options: ReadOptions) -> Tree {
    let file = File::from_source(bytes.to_vec(), options).expect("open");
    file.tree("t").expect("tree")
}

fn events(tree: &Tree, size: u64) -> Vec<Event> {
    let reader = tree.reader().batch_size(BatchSize::entries(size));
    let rows = reader.rows::<Event>().expect("rows");
    rows.collect::<Result<_, _>>().expect("read")
}

#[test]
fn baskets_cut_by_batches_are_read_once() {
    let wanted: Vec<Event> = (0..ENTRIES).map(event).collect();
    for compression in [Compression::NONE, Compression::zlib::<1>()] {
        let path = write("once", compression, ENTRIES);
        let bytes = std::fs::read(&path).expect("read");
        // What whole baskets take, that of the counter of `pt` included.
        let mut whole = None;
        for size in [300, 1, 7, 64, 333] {
            // The batches that a basket begins in.
            let mut fetching = vec![0, 300 / size, 600 / size];
            fetching.dedup();
            let fetching = u64::try_from(fetching.len()).expect("few");
            // From a disk, a column at a time.
            let file = File::open(&path, ReadOptions::new()).expect("open");
            let tree = file.tree("t").expect("tree");
            for batch in tree
                .reader()
                .batch_size(BatchSize::entries(size))
                .build()
                .expect("reader")
            {
                batch.expect("read");
            }
            let stats = tree.read_stats();
            assert_eq!(stats.baskets, BRANCHES * CLUSTERS, "batches of {size}");
            assert_eq!(stats.requests, BRANCHES * fetching, "batches of {size}");

            // From elsewhere, a batch at a time: no request for one that is
            // inside the baskets kept.
            let source = Counted::new(bytes.clone());
            let count = source.stats_handle();
            let file = File::from_source(source, ReadOptions::new()).expect("open");
            let tree = file.tree("t").expect("tree");
            let before = count();
            assert_eq!(events(&tree, size), wanted, "batches of {size}");
            let after = count();
            assert_eq!(after.calls - before.calls, fetching, "batches of {size}");
            let bytes = after.bytes - before.bytes;
            assert_eq!(*whole.get_or_insert(bytes), bytes, "batches of {size}");
            // Without the counter, which the rows do not ask for.
            assert_eq!(tree.read_stats().baskets, (BRANCHES - 1) * CLUSTERS);
        }
        // Of a chain, those of each file.
        let part = in_memory(&bytes, ReadOptions::new());
        let chain = Chain::new([part.clone(), part.clone()]).expect("chain");
        let reader = chain.reader().batch_size(BatchSize::entries(70));
        let rows: Vec<Event> = reader
            .rows::<Event>()
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("read");
        assert_eq!(rows, [wanted.clone(), wanted.clone()].concat());
        assert_eq!(part.read_stats().baskets, 2 * (BRANCHES - 1) * CLUSTERS);
        std::fs::remove_file(&path).ok();
    }
}

/// A basket is unpacked once for the entries picked of it too.
#[test]
fn entries_picked_across_batches_read_each_basket_once() {
    let tree = in_memory(&file("picked", Compression::NONE), ReadOptions::new());
    let list: Vec<u64> = (5..ENTRIES.into()).step_by(7).collect();
    let picked = EntrySelection::from_entry_list(&list);
    let reader = tree.reader().selection(picked);
    let rows = reader.batch_size(BatchSize::entries(10)).rows::<Event>();
    let runs: Vec<u64> = rows
        .expect("rows")
        .map(|e| u64::try_from(e.expect("read").run).expect("positive"))
        .collect();
    assert_eq!(runs, list);
    assert_eq!(tree.read_stats().baskets, (BRANCHES - 1) * CLUSTERS);
}

#[cfg(feature = "async")]
#[test]
fn streams_fetch_each_basket_once() {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use futures_core::Stream;

    /// Bytes in memory are never pending.
    fn ready<F: Future>(f: F) -> F::Output {
        let out = match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(out) => Some(out),
            Poll::Pending => None,
        };
        out.expect("ready")
    }

    let bytes = file("streams", Compression::zlib::<1>());
    let sync = in_memory(&bytes, ReadOptions::new());
    let source = Counted::new(bytes);
    let count = source.stats_handle();
    let file = ready(File::open_async(source, ReadOptions::new())).expect("open");
    let tree = ready(file.tree("t")).expect("tree");
    let size = BatchSize::entries(64);
    let wanted = || {
        let batches = sync.reader().batch_size(size).build().expect("reader");
        batches.map(|b| format!("{:?}", b.expect("read")))
    };
    let before = count();
    let mut stream = pin!(tree.reader().batch_size(size).build().expect("reader"));
    for wanted in wanted() {
        let batch = ready(std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)));
        let batch = batch.expect("a batch").expect("read");
        assert_eq!(format!("{batch:?}"), wanted);
    }
    assert_eq!(count().calls - before.calls, CLUSTERS);
    assert_eq!(tree.read_stats().baskets, BRANCHES * CLUSTERS);

    // Decoded late, and in the other order: what was not there yet when
    // their bytes were fetched, they do not count on.
    let mut stream = tree.reader().batch_size(size).build().expect("reader");
    let mut fetched = Vec::new();
    while let Some(batch) = ready(stream.next_cluster()).expect("fetch") {
        fetched.push(batch);
    }
    let decoded = fetched.into_iter().rev();
    let mut decoded: Vec<_> = decoded
        .map(|b| format!("{:?}", b.decode().expect("decoded")))
        .collect();
    decoded.reverse();
    assert_eq!(decoded, wanted().collect::<Vec<_>>());
}

/// The trees ROOT and uproot wrote, small ones: split objects, collections,
/// arrays counted by other branches and without offsets of their own,
/// baskets in the tree's object. Each batch is what its columns read alone,
/// or the error of the first that fails; and takes a request at most.
#[test]
fn batches_of_every_kind_of_branch_are_their_entries() {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let (mut trees, mut failed) = (0, 0);
    for entry in std::fs::read_dir(data).expect("fixtures") {
        let path = entry.expect("an entry").path();
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let source = Counted::new(bytes);
        let count = source.stats_handle();
        let Ok(file) = File::from_source(source, ReadOptions::new()) else {
            continue;
        };
        let keys: Vec<String> = file
            .keys()
            .map(|k| format!("{};{}", k.name(), k.cycle()))
            .collect();
        for key in keys {
            let Ok(tree) = file.tree(&key) else { continue };
            if tree.len() > 400 || tree.reader().columns().len() > 100 {
                continue;
            }
            trees += 1;
            for size in [1, 3, 50] {
                let size = BatchSize::entries(size);
                let Ok(mut batches) = tree.reader().batch_size(size).build() else {
                    continue;
                };
                let names = batches.columns().to_vec();
                let several = names.len() > 1;
                let mut start = 0;
                loop {
                    let before = count().calls;
                    let Some(batch) = batches.next() else { break };
                    let calls = count().calls - before;
                    let end = tree.len().min(
                        start
                            + match size {
                                BatchSize::Entries(n) => n.get(),
                                _ => 0,
                            },
                    );
                    let at = format!("{} {key} {start}..{end}", path.display());
                    let alone = |name: &str| {
                        let one = tree.reader().projection([name]).selection(start..end);
                        let batch = one
                            .batch_size(size)
                            .build()
                            .expect("reader")
                            .next()
                            .expect("a batch");
                        batch.map(|b| b.column(name).expect("the column").clone())
                    };
                    match batch {
                        Ok(batch) => {
                            assert!(calls <= 1 || !several, "{at}: {calls} requests");
                            for (name, column) in batch.columns() {
                                let wanted = alone(name).expect("read");
                                assert_eq!(
                                    format!("{column:?}"),
                                    format!("{wanted:?}"),
                                    "{name} of {at}"
                                );
                            }
                        }
                        Err(e) => {
                            let first = names.iter().find_map(|name| alone(name).err());
                            let first = first.expect("an error");
                            assert_eq!(e.to_string(), first.to_string(), "{at}");
                            failed += 1;
                        }
                    }
                    start = end;
                }
                assert_eq!(start, tree.len());
            }
        }
    }
    assert!(trees > 50, "{trees} trees");
    assert!(failed > 0, "no error was compared");
}

/// What is wrong with an entry of a basket kept is the error it is read
/// alone, the basket's place included.
#[test]
fn errors_in_kept_baskets_say_where() {
    let mut bytes = file("damaged", Compression::NONE);
    // The length of the string of entry 250, past the end of its entry.
    let at = bytes.windows(5).position(|w| w == b"\x04e250");
    bytes[at.expect("the string")] = 200;
    let tree = in_memory(&bytes, ReadOptions::new());
    let wanted = tree.read("label", 200..300).expect_err("damaged");
    assert!(wanted.to_string().contains("offset"), "{wanted}");
    let reader = tree.reader().batch_size(BatchSize::entries(100));
    let batches: Vec<_> = reader.build().expect("reader").collect();
    let e = batches[2].as_ref().expect_err("damaged");
    assert_eq!(e.to_string(), wanted.to_string());
    let read = batches.iter().filter(|b| b.is_ok()).count();
    assert_eq!((read, batches.len()), (8, 9));
}

/// The baskets kept take no more together than an object may; those past it
/// are read again.
#[test]
fn baskets_kept_are_within_the_object_limit() {
    let path = write("limit", Compression::zlib::<1>(), 9000);
    let bytes = std::fs::read(&path).expect("read");
    std::fs::remove_file(&path).ok();
    let wanted: Vec<Event> = (0..9000).map(event).collect();
    let baskets = |limit: u64| {
        let limits = ReadLimits::new().max_object_bytes(limit);
        let tree = in_memory(&bytes, ReadOptions::new().limits(limits));
        assert_eq!(events(&tree, 64), wanted);
        tree.read_stats().baskets
    };
    // Room for all; then for the largest, but not for the others beside it.
    let (all, some) = (baskets(1 << 20), baskets(70_000));
    let batches = 9000_u64.div_ceil(64);
    assert!(all < batches, "{all}");
    assert!(some > all + batches, "{some}, of {all}");
    assert!(some < 3 * batches, "{some}: none was kept");

    let limits = ReadLimits::new().max_object_bytes(20_000);
    let tree = in_memory(&bytes, ReadOptions::new().limits(limits));
    let reader = tree.reader().batch_size(BatchSize::entries(64));
    let mut batches = reader.build().expect("reader");
    let e = batches.next().expect("a batch").expect_err("too large");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded);
}

/// A source that gives all it is asked for at once as parts of one buffer,
/// and counts the buffers still held.
struct OneBuffer {
    bytes: Vec<u8>,
    held: Arc<AtomicUsize>,
}

struct Buffer(Vec<u8>, Arc<AtomicUsize>);

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.1.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ReadAt for OneBuffer {
    fn len(&self) -> io::Result<u64> {
        ReadAt::len(&self.bytes)
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        self.bytes.read_at(range)
    }
    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        let all = self.bytes.read_ranges(ranges)?;
        self.held.fetch_add(1, Ordering::Relaxed);
        let buffer = Buffer(all.concat(), Arc::clone(&self.held));
        let mut left = Bytes::from_owner(buffer);
        Ok(all.iter().map(|part| left.split_to(part.len())).collect())
    }
}

/// A basket that is not compressed is a part of what the source gave with
/// it: kept, it does not hold the rest in memory.
#[test]
fn what_came_with_a_kept_basket_is_not_kept() {
    let held = Arc::new(AtomicUsize::new(0));
    let source = OneBuffer {
        bytes: file("buffers", Compression::NONE),
        held: Arc::clone(&held),
    };
    let file = File::from_source(source, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let reader = tree.reader().batch_size(BatchSize::entries(100));
    for batch in reader.build().expect("reader") {
        batch.expect("read");
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }
    assert_eq!(tree.read_stats().baskets, BRANCHES * CLUSTERS);
}
