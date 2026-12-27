//! Several columns read together are fetched in one request, whatever their
//! number, and are what each reads alone.

use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rhizoid_io::columnar::{Batch, Column};
use rhizoid_io::io::{Counted, FileOffset, ReadAt, SourceStats};
use rhizoid_io::ntuple::{RNTuple, RNTupleOptions};
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::{Tree, TreeOptions};
use rhizoid_io::{Chain, Compression, ErrorKind, File, RNTupleChain, Root, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Hit {
    x: f32,
    y: f32,
    ids: Vec<i32>,
    tag: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    xyz: [f32; 3],
    pt: Vec<f64>,
    label: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Nested {
    run: i32,
    pt: Vec<f64>,
    label: String,
    hits: Vec<Hit>,
}

fn event(i: u16) -> Event {
    Event {
        run: i32::from(i),
        xyz: [0.5, 1.5, f32::from(i)],
        pt: (0..i % 4).map(|k| f64::from(i) + f64::from(k)).collect(),
        label: format!("e{i}"),
    }
}

fn nested(i: u16) -> Nested {
    let Event { run, pt, label, .. } = event(i);
    let hit = |k: u16| Hit {
        x: f32::from(i + k),
        y: f32::from(k),
        ids: (0..(i + k) % 3).map(i32::from).collect(),
        tag: format!("h{k}"),
    };
    Nested {
        run,
        pt,
        label,
        hits: (0..i % 5).map(hit).collect(),
    }
}

const ENTRIES: u16 = 900;
const CLUSTERS: u64 = 3;

/// The bytes of a file of a tree `t`, of three clusters, and an `RNTuple`
/// `n`, of small pages.
fn file(name: &str) -> Vec<u8> {
    let path = path(name);
    let options = WriteOptions::new().compression(Compression::NONE);
    let f = options.create(&path).expect("create");
    let options = TreeOptions::new().cluster_entries(300);
    let mut t = f.tree::<Event>("t", options).expect("tree");
    t.extend((0..ENTRIES).map(event)).expect("write");
    t.finish().expect("write");
    let options = RNTupleOptions::new().cluster_bytes(30_000).page_bytes(700);
    let mut n = f.rntuple::<Nested>("n", options).expect("rntuple");
    n.extend((0..ENTRIES).map(nested)).expect("write");
    n.finish().expect("write");
    f.finish().expect("finish");
    let bytes = std::fs::read(&path).expect("read");
    std::fs::remove_file(&path).ok();
    bytes
}

fn path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rhizoid-one-{name}-{}.root", std::process::id()))
}

/// The file opened from a source that counts, and what it counted.
fn counted(bytes: &[u8]) -> (File, impl Fn() -> SourceStats + use<>) {
    let source = Arc::new(Counted::new(bytes.to_vec()));
    let counts = Arc::clone(&source);
    let file = File::from_source(source).expect("open");
    (file, move || counts.stats())
}

/// What `read` gives, and how many calls it made.
fn calls<T>(stats: &impl Fn() -> SourceStats, read: impl FnOnce() -> T) -> (T, u64) {
    let before = stats().calls;
    let out = read();
    (out, stats().calls - before)
}

/// Each column of `batch`, as it reads alone.
fn alone(batch: &Batch, read: impl Fn(&str, Range<u64>) -> Column) {
    let runs = batch.entry_ranges();
    assert_eq!(runs.len(), 1);
    for (name, column) in batch.columns() {
        assert_eq!(*column, read(name, runs[0].clone()), "{name} of {runs:?}");
    }
}

#[test]
fn a_batch_of_a_tree_is_one_request() {
    let bytes = file("tree");
    let (f, stats) = counted(&bytes);
    let t: Tree = f.tree("t").expect("tree");
    assert_eq!(t.clusters().len() as u64, CLUSTERS);
    let apart = counted(&bytes).0.tree("t").expect("tree");
    let mut batches = t.reader().build().expect("reader");
    assert!(batches.columns().len() >= 4);
    for _ in 0..CLUSTERS {
        let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
        assert_eq!(n, 1);
        alone(&batch.expect("read"), |c, r| {
            apart.read(c, r).expect("read")
        });
    }
    assert!(batches.next().is_none());
    // The tree's own count says so too.
    assert_eq!(t.read_stats().requests, CLUSTERS);

    // Batches that end inside baskets, and entries picked.
    let size = BatchSize::entries(70);
    for batch in t.reader().batch_size(size).build().expect("reader") {
        let batch = batch.expect("read");
        alone(&batch, |c, r| apart.read(c, r).expect("read"));
    }
    let picked = rhizoid_io::read::EntrySelection::from_entry_list(&[3, 290, 310]);
    let read = |t: &Tree| {
        let (run, pt) = t
            .read_columns::<(i32, Vec<f64>)>(["run", "pt"], picked.clone())
            .expect("read");
        (run, format!("{pt:?}"))
    };
    let (got, n) = calls(&stats, || read(&t));
    assert_eq!((got.0.as_slice(), n), ([3, 290, 310].as_slice(), 1));
    assert_eq!(got, read(&apart));
}

#[test]
fn rows_of_a_tree_are_one_request_a_batch() {
    let (f, stats) = counted(&file("rows"));
    let t = f.tree("t").expect("tree");
    let wanted: Vec<Event> = (0..ENTRIES).map(event).collect();
    let (rows, n) = calls(&stats, || {
        let rows = t.rows::<Event>().expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read")
    });
    assert_eq!((rows, n), (wanted, CLUSTERS));
    let (n_rows, n) = calls(&stats, || {
        let rows = t.rows_of::<(i32, String)>(["run", "label"]).expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read").len()
    });
    assert_eq!((n_rows, n), (usize::from(ENTRIES), CLUSTERS));
}

#[cfg(feature = "rayon")]
#[test]
fn parallel_batches_are_one_request_each() {
    use rayon::iter::ParallelIterator;
    let bytes = file("parallel");
    let (f, stats) = counted(&bytes);
    let t = f.tree("t").expect("tree");
    let apart = counted(&bytes).0.tree("t").expect("tree");
    let (batches, n) = calls(&stats, || {
        let batches = t.reader().par_batches().expect("reader");
        batches.collect::<Result<Vec<_>, _>>().expect("read")
    });
    assert_eq!((batches.len() as u64, n), (CLUSTERS, CLUSTERS));
    for batch in &batches {
        alone(batch, |c, r| apart.read(c, r).expect("read"));
    }
    let wanted: Vec<Event> = (0..ENTRIES).map(event).collect();
    let (rows, n) = calls(&stats, || {
        let rows = t.reader().par_rows::<Event>().expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read")
    });
    assert_eq!((rows, n), (wanted, CLUSTERS));

    let ntuple = f.rntuple("n").expect("rntuple");
    let clusters = ntuple.clusters().len() as u64;
    let wanted: Vec<Nested> = (0..ENTRIES).map(nested).collect();
    let (rows, n) = calls(&stats, || {
        let rows = ntuple.reader().par_rows::<Nested>().expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read")
    });
    assert_eq!(n, clusters);
    assert_eq!(rows, wanted);

    let chain = Chain::new([t.clone(), t]).expect("chain");
    let (batches, n) = calls(&stats, || {
        let batches = chain.reader().par_batches().expect("reader");
        batches.collect::<Result<Vec<_>, _>>().expect("read").len()
    });
    assert_eq!((batches as u64, n), (2 * CLUSTERS, 2 * CLUSTERS));
    let (rows, n) = calls(&stats, || {
        let rows = chain.reader().par_rows::<Event>().expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read").len()
    });
    assert_eq!((rows, n), (2 * usize::from(ENTRIES), 2 * CLUSTERS));
}

#[test]
fn a_batch_of_an_rntuple_is_one_request() {
    let bytes = file("rntuple");
    let (f, stats) = counted(&bytes);
    let ntuple: RNTuple = f.rntuple("n").expect("rntuple");
    let clusters = ntuple.clusters().len();
    assert!(clusters > 1);
    let apart = counted(&bytes).0.rntuple("n").expect("rntuple");
    let mut batches = ntuple.reader().build().expect("reader");
    for _ in 0..clusters {
        let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
        assert_eq!(n, 1);
        alone(&batch.expect("read"), |c, r| {
            apart.read(c, r).expect("read")
        });
    }
    assert!(batches.next().is_none());
    // So is one of a single field, whatever it holds.
    for name in ["run", "pt", "label", "hits"] {
        let reader = ntuple.reader().projection([name]);
        let mut batches = reader.build().expect("reader");
        let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
        assert_eq!(n, 1, "{name}");
        alone(&batch.expect("read"), |c, r| {
            apart.read(c, r).expect("read")
        });
    }
    // A cluster alone: the last offsets of the one before are read too.
    let last = ntuple.clusters()[clusters - 1].clone();
    let reader = ntuple.reader().selection(last).build().expect("reader");
    let (batches, n) = calls(&stats, || {
        reader.collect::<Result<Vec<_>, _>>().expect("read").len()
    });
    assert_eq!((batches, n), (1, 1));
    let (rows, n) = calls(&stats, || {
        let rows = ntuple.rows::<Nested>().expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read")
    });
    let wanted: Vec<Nested> = (0..ENTRIES).map(nested).collect();
    assert_eq!((rows, n), (wanted, clusters as u64));
}

/// A part of a cluster: where the items of a collection are, its offsets
/// say. They are fetched together too, after them, a request for each level
/// collections nest; and no page is fetched that is not read.
#[test]
fn a_part_of_a_cluster_is_a_request_for_each_level() {
    let bytes = file("part");
    let (f, stats) = counted(&bytes);
    let ntuple = f.rntuple("n").expect("rntuple");
    let apart = |name: &str, r: Range<u64>| {
        let (f, stats) = counted(&bytes);
        let ntuple = f.rntuple("n").expect("rntuple");
        let before = stats().bytes;
        let column = ntuple.read(name, r).expect("read");
        (column, stats().bytes - before)
    };
    for entries in [100..120, 0..50, 270..500] {
        let before = stats().bytes;
        let reader = ntuple.reader().selection(entries.clone());
        // One batch, of clusters of which some are read in part.
        let mut batches = reader
            .batch_size(BatchSize::entries(1000))
            .build()
            .expect("reader");
        let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
        assert_eq!(n, 3, "{entries:?}: the entries, the hits, their ids");
        let bytes = stats().bytes - before;
        let mut each = 0;
        for (name, column) in batch.expect("read").columns() {
            let (wanted, bytes) = apart(name, entries.clone());
            assert_eq!(*column, wanted, "{name} of {entries:?}");
            each += bytes;
        }
        assert_eq!(bytes, each, "{entries:?}");
    }
    // Fields inside the items take as many.
    let names = ["hits._0.tag", "hits._0.ids"];
    let reader = ntuple.reader().projection(names).selection(100..120);
    let mut batches = reader.build().expect("reader");
    let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
    assert_eq!(n, 3);
    alone(&batch.expect("read"), |name, r| apart(name, r).0);
    // Without collections, one is enough.
    let (_, n) = calls(&stats, || {
        ntuple.read_columns::<(i32, i32)>(["run", "run"], 100..120)
    });
    assert_eq!(n, 1);
}

/// Entries picked one by one are planned together: in as many requests as a
/// range of them, and no page twice.
#[test]
fn scattered_entries_are_as_many_requests() {
    let bytes = file("scattered");
    let (f, stats) = counted(&bytes);
    let ntuple = f.rntuple("n").expect("rntuple");
    let apart = counted(&bytes).0.rntuple("n").expect("rntuple");
    for step in [2, 7, 90] {
        let list: Vec<u64> = (5..ENTRIES.into()).step_by(step).collect();
        let picked = rhizoid_io::read::EntrySelection::from_entry_list(&list);
        let reader = ntuple.reader().selection(picked.clone());
        let mut batches = reader
            .batch_size(BatchSize::entries(1000))
            .build()
            .expect("reader");
        let before = stats().bytes;
        let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
        assert_eq!(n, 3, "every {step}: the entries, the hits, their ids");
        assert!(stats().bytes - before <= bytes.len() as u64);
        for (name, column) in batch.expect("read").columns() {
            let wanted = apart.read(name, picked.clone()).expect("read");
            assert_eq!(*column, wanted, "{name}, every {step}");
        }
    }
}

#[derive(Root, Clone, Debug, PartialEq)]
enum Shape {
    Radius(f32),
    Label(String),
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Drawn {
    shape: Shape,
    behind: Shape,
}

/// A variant is a level too: which each entry holds, then the offsets of the
/// strings, then their bytes, of both fields at once.
#[test]
fn a_variant_is_a_level() {
    let path = path("variant");
    let options = WriteOptions::new().compression(Compression::NONE);
    let f = options.create(&path).expect("create");
    let options = RNTupleOptions::new().page_bytes(700);
    let mut n = f.rntuple::<Drawn>("n", options).expect("rntuple");
    // Two in three are numbers: those of an entry and its string are not at
    // one place among theirs.
    let shape = |i: u16| match i % 3 {
        2 => Shape::Label(format!("s{i}")),
        _ => Shape::Radius(i.into()),
    };
    let drawn = |i: u16| Drawn {
        shape: shape(i),
        behind: shape(i + 1),
    };
    n.extend((0..ENTRIES).map(drawn)).expect("write");
    n.finish().expect("write");
    f.finish().expect("finish");
    let (f, stats) = counted(&std::fs::read(&path).expect("read"));
    std::fs::remove_file(&path).ok();
    let ntuple = f.rntuple("n").expect("rntuple");
    // In one page of what each entry holds, and in several.
    for entries in [400..420, 100..400, 150..650] {
        let reader = ntuple.reader().selection(entries.clone());
        let (rows, n) = calls(&stats, || {
            let rows = reader.rows::<Drawn>().expect("rows");
            rows.collect::<Result<Vec<_>, _>>().expect("read")
        });
        let wanted: Vec<_> = (entries.start..entries.end)
            .map(|i| drawn(u16::try_from(i).expect("small")))
            .collect();
        assert_eq!((rows, n), (wanted, 3), "{entries:?}");
    }
    // The strings of both alone: the same levels.
    let names = ["shape._1", "behind._1"];
    let reader = ntuple.reader().projection(names).selection(400..420);
    let mut batches = reader.build().expect("reader");
    let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
    assert_eq!(n, 3);
    alone(&batch.expect("read"), |name, r| {
        ntuple.read(name, r).expect("read")
    });
}

/// Pages in several keys are read when they are decoded, not when they are
/// planned: but for the offsets among them, where a part of a cluster is
/// read, once for each level and once to see that there is no other.
#[test]
fn pages_in_several_keys_are_not_read_again_to_plan() {
    let path = path("keys");
    let options = WriteOptions::new().compression(Compression::NONE);
    let f = options.create(&path).expect("create");
    let options = RNTupleOptions::new()
        .column_names(["id", "hits"])
        .page_bytes(2000)
        .max_key_size(1024);
    let mut n = f.rntuple::<(u32, Vec<f32>)>("n", options).expect("rntuple");
    n.extend((0..ENTRIES).map(|i| (u32::from(i), vec![f32::from(i); 2])))
        .expect("write");
    n.finish().expect("write");
    f.finish().expect("finish");
    let (f, stats) = counted(&std::fs::read(&path).expect("read"));
    std::fs::remove_file(&path).ok();
    let ntuple = f.rntuple("n").expect("rntuple");
    let read = |entries: Range<u64>| {
        let mut each = 0;
        for name in ["id", "hits"] {
            each += calls(&stats, || ntuple.read(name, entries.clone()).expect("read")).1;
        }
        let reader = ntuple.reader().selection(entries);
        let mut batches = reader.build().expect("reader");
        let (batch, n) = calls(&stats, || batches.next().expect("a batch"));
        batch.expect("read");
        (n, each)
    };
    let (whole, each) = read(0..ENTRIES.into());
    assert!(whole <= each, "{whole} {each}");
    let (part, each) = read(1..800);
    assert!(part < 2 * each, "{part} {each}");
}

/// Batches that end inside pages: the page each column ends in is kept for
/// the next, and is not fetched again, though two fields read the offsets
/// of one collection.
#[test]
fn pages_kept_are_not_fetched_again() {
    let bytes = file("kept");
    let names = ["hits._0.x", "hits._0.y", "run"];
    let read = |size: BatchSize| {
        let (f, stats) = counted(&bytes);
        let ntuple = f.rntuple("n").expect("rntuple");
        let apart = counted(&bytes).0.rntuple("n").expect("rntuple");
        let before = stats();
        let reader = ntuple.reader().projection(names).batch_size(size);
        let mut most = 0;
        for batch in reader.build().expect("reader") {
            let batch = batch.expect("read");
            most = most.max(stats().calls);
            alone(&batch, |c, r| apart.read(c, r).expect("read"));
        }
        let after = stats();
        (after.bytes - before.bytes, after.calls - before.calls)
    };
    let (whole, _) = read(BatchSize::Cluster);
    for size in [7_u16, 64, 333] {
        let (cut, calls) = read(BatchSize::entries(size.into()));
        assert_eq!(cut, whole, "batches of {size}");
        // At most the offsets, then the items.
        let batches = u64::from(ENTRIES.div_ceil(size));
        assert!(calls <= 2 * batches, "{calls} calls of {batches} batches");
    }
}

type Three = (i32, Vec<f64>, String);

#[test]
fn columns_read_together_are_one_request() {
    let (f, stats) = counted(&file("columns"));
    let t = f.tree("t").expect("tree");
    let ntuple = f.rntuple("n").expect("rntuple");
    let names = ["run", "pt", "label"];
    let ((run, pt, label), n) = calls(&stats, || t.read_columns::<Three>(names, ..).expect("read"));
    assert_eq!((run.len(), n), (usize::from(ENTRIES), 1));
    let ((run_n, pt_n, label_n), n) = calls(&stats, || {
        ntuple.read_columns::<Three>(names, ..).expect("read")
    });
    assert_eq!(n, 1);
    assert_eq!(run, run_n);
    assert_eq!(pt.values(), pt_n.values());
    assert_eq!(label, label_n);
}

#[test]
fn chains_are_one_request_a_batch_of_a_part() {
    let (f, stats) = counted(&file("chain"));
    let t = f.tree("t").expect("tree");
    let chain = Chain::new([t.clone(), t]).expect("chain");
    let (batches, n) = calls(&stats, || {
        let batches = chain.reader().build().expect("reader");
        batches.map(|b| b.expect("read")).collect::<Vec<_>>()
    });
    assert_eq!((batches.len() as u64, n), (2 * CLUSTERS, 2 * CLUSTERS));
    let wanted: Vec<Event> = (0..ENTRIES).chain(0..ENTRIES).map(event).collect();
    let (rows, n) = calls(&stats, || {
        let rows = chain.rows::<Event>().expect("rows");
        rows.collect::<Result<Vec<_>, _>>().expect("read")
    });
    assert_eq!((rows, n), (wanted.clone(), 2 * CLUSTERS));

    // One for each part.
    let ((run, label), n) = calls(&stats, || {
        chain
            .read_columns::<(i32, String)>(["run", "label"], ..)
            .expect("read")
    });
    assert_eq!(n, 2);
    assert!(run.iter().eq(wanted.iter().map(|e| &e.run)));
    assert!(label.iter().eq(wanted.iter().map(|e| &e.label)));

    let ntuple = f.rntuple("n").expect("rntuple");
    let chain = RNTupleChain::new([ntuple.clone(), ntuple]).expect("chain");
    let ((run, _), n) = calls(&stats, || {
        chain
            .read_columns::<(i32, String)>(["run", "label"], ..)
            .expect("read")
    });
    assert_eq!((run.len(), n), (2 * usize::from(ENTRIES), 2));
}

/// A file on a local disk is read a range at a time whatever is asked: its
/// columns are read one after the other, and their bytes are not held
/// together.
#[test]
fn columns_of_a_local_file_are_read_one_by_one() {
    let path = path("local");
    std::fs::write(&path, file("local-bytes")).expect("write");
    let t = File::open(&path).expect("open").tree("t").expect("tree");
    t.read_columns::<(i32, String)>(["run", "label"], ..)
        .expect("read");
    assert_eq!(t.read_stats().requests, 2);
    std::fs::remove_file(&path).ok();
}

type Asked = Arc<Mutex<Vec<Range<FileOffset>>>>;

/// A source that remembers what it was asked for, and fails when told to.
struct Watched {
    bytes: Vec<u8>,
    asked: Asked,
    down: Arc<AtomicBool>,
}

impl ReadAt for Watched {
    fn len(&self) -> io::Result<u64> {
        ReadAt::len(&self.bytes)
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        if self.down.load(Ordering::Relaxed) {
            return Err(io::Error::other("the server is gone"));
        }
        self.asked.lock().expect("lock").push(range.clone());
        self.bytes.read_at(range)
    }
}

fn watched(bytes: Vec<u8>) -> (Tree, Asked, Arc<AtomicBool>) {
    let (asked, down) = (Arc::default(), Arc::default());
    let source = Watched {
        bytes,
        asked: Arc::clone(&asked),
        down: Arc::clone(&down),
    };
    let file = File::from_source(source).expect("open");
    (file.tree("t").expect("tree"), asked, down)
}

/// A basket a damaged file puts past its end is the error of its branch, as
/// when it is read alone; the columns without it are read.
#[test]
fn a_basket_past_the_end_is_the_error_of_its_branch() {
    let mut bytes = file("damaged");
    let (t, asked, _) = watched(bytes.clone());
    asked.lock().expect("lock").clear();
    t.read("label", ..).expect("read");
    // Where the tree says its three baskets are (`fBasketSeek`).
    let asked = asked.lock().expect("lock").clone();
    let seeks: Vec<u8> = asked
        .iter()
        .flat_map(|r| r.start.get().to_be_bytes())
        .collect();
    assert_eq!(seeks.len(), 24);
    let at = bytes
        .windows(24)
        .position(|w| w == seeks)
        .expect("the tree");
    let past = bytes.len() as u64 - 10;
    bytes[at + 8..at + 16].copy_from_slice(&past.to_be_bytes());

    let (t, ..) = watched(bytes);
    let wanted = t.read("label", 300..600).expect_err("past the end");
    assert_eq!(wanted.kind(), ErrorKind::UnexpectedEof);
    assert!(wanted.to_string().contains("in column `label`"), "{wanted}");
    let before = t.read_stats().requests;
    let batches: Vec<_> = t.reader().build().expect("reader").collect();
    // One each, and one for the basket left out of the second's.
    assert_eq!(t.read_stats().requests - before, CLUSTERS + 1);
    let read: Vec<bool> = batches.iter().map(Result::is_ok).collect();
    assert_eq!(read, [true, false, true]);
    let e = batches[1].as_ref().expect_err("past the end");
    assert_eq!(
        (e.kind(), e.to_string()),
        (wanted.kind(), wanted.to_string())
    );
    t.read_columns::<(i32, Vec<f64>)>(["run", "pt"], ..)
        .expect("the others");
}

/// A request for a batch that fails says of which tree it was.
#[test]
fn a_request_that_fails_names_the_tree() {
    let (t, _, down) = watched(file("down"));
    down.store(true, Ordering::Relaxed);
    let e = t
        .read_columns::<(i32, String)>(["run", "label"], ..)
        .expect_err("down");
    assert_eq!(e.kind(), ErrorKind::Io);
    assert_eq!(e.to_string(), "the server is gone (in key `t`)");
}

/// Columns of a chain read together open each of its files once.
#[test]
fn columns_of_a_chain_open_its_files_once() {
    let bytes = file("opens");
    let opened = Arc::new(Mutex::new(Vec::new()));
    let opens = Arc::clone(&opened);
    let chain = Chain::from_fn(3, move |i| {
        opens.lock().expect("lock").push(i);
        File::from_source(bytes.clone())?.tree("t")
    })
    .expect("chain");
    chain
        .read_columns::<(i32, String)>(["run", "label"], ..)
        .expect("read");
    assert_eq!(*opened.lock().expect("lock"), [0, 1, 2]);
}

/// Every `RNTuple` of the fixtures, in batches of clusters read in part: the
/// columns are what each reads alone, strings, variants and nested
/// collections among them, and the plan names all they need.
#[test]
fn every_rntuple_reads_the_same_together() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut read = 0;
    for entry in std::fs::read_dir(dir).expect("the fixtures") {
        let path = entry.expect("a fixture").path();
        if path.extension().is_none_or(|e| e != "root") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read");
        let Ok(on_disk) = File::open(&path) else {
            continue;
        };
        let ntuples: Vec<String> = on_disk
            .keys()
            .filter(|k| k.class_name() == "ROOT::RNTuple")
            .map(|k| k.name().to_owned())
            .collect();
        for name in ntuples {
            let (Ok(apart), (f, stats)) = (on_disk.rntuple(&name), counted(&bytes)) else {
                continue;
            };
            let ntuple = f.rntuple(&name).expect("rntuple");
            for (size, from) in [(1, 0), (2, 1), (7, 3)] {
                let from = apart.len().min(from);
                let reader = ntuple.reader().selection(from..);
                let reader = reader.batch_size(BatchSize::entries(size));
                let mut batches = reader.build().expect("reader");
                let columns = batches.columns().to_vec();
                loop {
                    let (batch, n) = calls(&stats, || batches.next());
                    let Some(Ok(batch)) = batch else { break };
                    let what = format!("{} {name} {:?}", path.display(), batch.entry_ranges());
                    // The class descriptions of objects are read once; and a
                    // page in several keys, a key at a time.
                    let chunked = path.ends_with("root_ntuple_chunked.root");
                    assert!(n <= 6 || chunked, "{what}: {n} calls for {columns:?}");
                    let run = batch.entry_ranges()[0].clone();
                    for (name, column) in batch.columns() {
                        let wanted = apart.read(name, run.clone()).expect("alone");
                        // As text: NaN is not equal to itself.
                        assert_eq!(
                            format!("{column:?}"),
                            format!("{wanted:?}"),
                            "{what} {name}"
                        );
                        read += 1;
                    }
                }
            }
        }
    }
    assert!(read > 500, "{read} columns");
}
