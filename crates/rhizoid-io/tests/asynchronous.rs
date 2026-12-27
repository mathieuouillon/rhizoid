//! Every file reads the same through the async API as
//! through the sync one — objects, every branch and field, batch streams
//! and `next_cluster` — over several async sources; reads of a column take
//! one request; broken files fail the same way.

#![cfg(feature = "async")]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use rhizoid_io::asynchronous::AsyncSource;
use rhizoid_io::io::{Coalesce, CoalesceOptions, Counted, Inline};
use rhizoid_io::read::{BatchSize, EntrySelection};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    AsyncFile, Compression, File, FileWriter, ReadOptions, Root, Value, WriteOptions,
};

#[path = "support/corpus.rs"]
mod corpus;

const FIXTURES: [&str; 8] = [
    "uproot_trees.root",
    "uproot_hists.root",
    "uproot_rntuple.root",
    "root_twin_names.root",
    // Split objects, collections of them and of pointers (`TBranchSTL`),
    // and leaves that another branch counts.
    "root_user_tree.root",
    "root_unread.root",
    "root_outside_count.root",
    "root_outside_lists.root",
];

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// Every fixture, then every corpus file when `RHIZOID_CORPUS` is set.
fn files() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = FIXTURES.iter().map(|n| data(n)).collect();
    out.extend(corpus::root_files().unwrap_or_default());
    out
}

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

fn next<S: futures_core::Stream + Unpin>(s: &mut S) -> Option<S::Item> {
    block_on(std::future::poll_fn(|cx| {
        std::pin::Pin::new(&mut *s).poll_next(cx)
    }))
}

const ENTRIES: u64 = 2000;

fn is_tree(class: &str) -> bool {
    matches!(class, "TTree" | "TNtuple" | "TNtupleD")
}

/// Keys, objects, and the first entries of every column, as text.
fn fingerprint(file: &File) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        match k.class_name() {
            c if is_tree(c) => {
                let tree = file.tree(&name).expect("tree");
                for b in tree.readable_branches() {
                    let col = tree.read(b.unique_name(), 0..b.len().min(ENTRIES));
                    out.push(format!(
                        "{}: {:?}",
                        b.unique_name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "ROOT::RNTuple" => {
                let nt = file.rntuple(&name).expect("rntuple");
                for f in nt.fields() {
                    let col = nt.read(f.name(), 0..nt.len().min(ENTRIES));
                    out.push(format!(
                        "{}: {:?}",
                        f.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "TDirectory" | "TDirectoryFile" => {}
            _ => out.push(format!(
                "{:?}",
                file.get_dyn(&name).map_err(|e| e.to_string())
            )),
        }
    }
    out
}

/// The same, through the async API.
async fn fingerprint_async<S: AsyncSource>(file: &AsyncFile<S>) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        match k.class_name() {
            c if is_tree(c) => {
                let tree = file.tree(&name).await.expect("tree");
                for b in tree.readable_branches() {
                    let col = tree.read(b.unique_name(), 0..b.len().min(ENTRIES)).await;
                    out.push(format!(
                        "{}: {:?}",
                        b.unique_name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "ROOT::RNTuple" => {
                let nt = file.rntuple(&name).await.expect("rntuple");
                for f in nt.fields() {
                    let col = nt.read(f.name(), 0..nt.len().min(ENTRIES)).await;
                    out.push(format!(
                        "{}: {:?}",
                        f.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "TDirectory" | "TDirectoryFile" => {}
            _ => out.push(format!(
                "{:?}",
                file.get_dyn(&name).await.map_err(|e| e.to_string())
            )),
        }
    }
    out
}

#[test]
fn every_file_reads_the_same_async() {
    for path in files() {
        let sync = ReadOptions::new()
            .deep_threads(true)
            .open(&path)
            .expect("sync");
        let expected = fingerprint(&sync);
        let bytes = std::fs::read(&path).expect("read");
        let name = path.display();

        let file = block_on(
            ReadOptions::new()
                .deep_threads(true)
                .open_async(bytes.clone()),
        )
        .expect("Vec<u8>");
        assert_eq!(
            block_on(fingerprint_async(&file)),
            expected,
            "{name}: Vec<u8>"
        );
        assert_eq!(
            file.diagnostics(),
            sync.diagnostics(),
            "{name}: diagnostics"
        );

        let file = block_on(
            ReadOptions::new()
                .deep_threads(true)
                .open_async(Coalesce::new(
                    Inline(std::fs::File::open(&path).expect("file")),
                    CoalesceOptions::new(),
                )),
        )
        .expect("Coalesce<Inline<File>>");
        assert_eq!(
            block_on(fingerprint_async(&file)),
            expected,
            "{name}: Coalesce<Inline<File>>"
        );

        let file = block_on(
            ReadOptions::new()
                .deep_threads(true)
                .open_local_async(Inline(bytes)),
        )
        .expect("local");
        assert_eq!(
            block_on(fingerprint_async(&file)),
            expected,
            "{name}: local"
        );
    }
}

#[derive(Root)]
struct Jets {
    #[root(count = "n")]
    pt: Vec<f32>,
}

/// A branch whose counter's basket lies past the end of the file reads as
/// it does synchronously: the counter is fetched with it, and not needed.
#[test]
fn a_damaged_counter_that_is_not_needed_is_not_fatal() {
    let path = std::env::temp_dir().join(format!("rhizoid-async-{}.root", std::process::id()));
    let options = WriteOptions::default().compression(Compression::NONE);
    let f = options.create(&path).expect("open");
    let mut w = f.tree::<Jets>("t", TreeOptions::new()).expect("write");
    w.extend(&[
        Jets { pt: vec![1.0, 2.0] },
        Jets { pt: vec![] },
        Jets { pt: vec![3.0] },
    ])
    .expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let mut bytes = std::fs::read(&path).expect("read");
    let tree: rhizoid_io::DynObject = File::open(&path).expect("open").get("t").expect("t");
    std::fs::remove_file(&path).expect("remove");
    // The counter's `fBasketSeek[0]`, in the tree object (after the basket,
    // whose key holds it too).
    let seek = tree
        .get("fBranches")
        .and_then(Value::as_object)
        .and_then(|a| a.get("fObjects"))
        .and_then(Value::as_list)
        .and_then(|l| l.first())
        .and_then(Value::as_object)
        .and_then(|b| b.get("fBasketSeek"))
        .and_then(Value::as_array)
        .and_then(|a| a.get(0))
        .and_then(|v| v.as_i64())
        .expect("fBasketSeek");
    let at = bytes
        .windows(8)
        .rposition(|w| w == seek.to_be_bytes())
        .expect("in the tree object");
    bytes[at..at + 8].copy_from_slice(&1_000_000_i64.to_be_bytes());

    let sync = File::from_source(bytes.clone()).expect("open");
    let t = sync.tree("t").expect("tree");
    let want = t
        .column::<Vec<f32>>("pt")
        .expect("pt")
        .read(..)
        .expect("sync");
    let counter = t.read("n", ..).expect_err("the counter").kind();
    let file = block_on(File::open_async(bytes)).expect("open");
    let t = block_on(file.tree("t")).expect("tree");
    let got = block_on(t.column::<Vec<f32>>("pt").expect("pt").read(..)).expect("async");
    assert_eq!(got, want);
    assert_eq!(
        block_on(t.read("n", ..)).expect_err("the counter").kind(),
        counter
    );
    let mut batches = t.reader().projection(["pt"]).build().expect("reader");
    let batch = next(&mut batches).expect("a batch").expect("read");
    assert_eq!(batch.len(), 3);
}

/// Recovering a file walks its records, however small: the walk reads ahead
/// instead of taking a request for each.
#[test]
fn recovery_takes_few_requests() {
    let whole = std::fs::read(data("uproot_trees.root")).expect("read");
    let size = i32::from_be_bytes([whole[100], whole[101], whole[102], whole[103]]);
    let first = 100 + usize::try_from(size).expect("size");
    // The first record, then 20000 gaps of one byte.
    let mut bytes = whole[..first].to_vec();
    bytes.resize(first + 20_000, 0xFF);
    let sync = File::from_source(bytes.clone()).expect("sync");
    let source = Counted::new(bytes);
    let stats = source.stats_handle();
    let file = block_on(File::open_async(source)).expect("async");
    assert_eq!(file.keys().count(), sync.keys().count());
    assert_eq!(file.diagnostics().len(), sync.diagnostics().len());
    let calls = stats().calls;
    assert!(calls < 40, "{calls} requests");
}

/// After opening a tree or `RNTuple`, reading a column takes one request
/// (none when every basket is inside the tree object).
#[test]
fn a_column_is_one_request() {
    let mut more = Vec::new();
    for path in files() {
        let source = Counted::new(std::fs::read(&path).expect("read"));
        let stats = source.stats_handle();
        let file = block_on(File::open_async(source)).expect("open");
        let name = path.display();
        for k in file
            .keys()
            .map(|k| {
                (
                    k.class_name().to_owned(),
                    format!("{};{}", k.name(), k.cycle()),
                )
            })
            .collect::<Vec<_>>()
        {
            if is_tree(&k.0) {
                let tree = block_on(file.tree(&k.1)).expect("tree");
                for b in tree.readable_branches() {
                    let before = stats().calls;
                    let n = b.len().min(ENTRIES);
                    if block_on(tree.read(b.name(), 0..n)).is_ok() {
                        let calls = stats().calls - before;
                        if calls > 1 {
                            more.push(format!("{name}: {} took {calls}", b.name()));
                        }
                    }
                    // As values, the objects of a split collection put
                    // together.
                    let before = stats().calls;
                    let Ok(column) = tree.column::<Value>(b.unique_name()) else {
                        continue;
                    };
                    if block_on(column.read(0..n)).is_ok() {
                        let calls = stats().calls - before;
                        if calls > 1 {
                            more.push(format!("{name}: {} as values took {calls}", b.name()));
                        }
                    }
                }
            } else if k.0 == "ROOT::RNTuple" {
                let nt = block_on(file.rntuple(&k.1)).expect("rntuple");
                for f in nt.fields() {
                    let before = stats().calls;
                    let n = nt.len().min(ENTRIES);
                    if block_on(nt.read(f.name(), 0..n)).is_ok() {
                        let calls = stats().calls - before;
                        if calls > 1 {
                            more.push(format!("{name}: {} took {calls}", f.name()));
                        }
                    }
                }
            }
        }
    }
    assert!(
        more.is_empty(),
        "more than one request:\n{}",
        more.join("\n")
    );
}

/// So does a part of one: of baskets without entry offsets
/// (`kGenerateOffsetMap`), what counts their entries is read over the whole
/// of each, though its own baskets end elsewhere.
#[test]
fn a_part_of_a_column_is_one_request() {
    let mut read = 0;
    for (name, tree) in [
        ("root_odd_layout.root", "features"),
        ("root_odd_objects.root", "pointers"),
    ] {
        let bytes = std::fs::read(data(name)).expect("read");
        let sync = File::from_source(bytes.clone()).expect("open");
        let sync = sync.tree(tree).expect("tree");
        let source = Counted::new(bytes);
        let stats = source.stats_handle();
        let file = block_on(File::open_async(source)).expect("open");
        let tree = block_on(file.tree(tree)).expect("tree");
        for b in tree.readable_branches() {
            let name = b.unique_name();
            for first in 0..b.len() {
                let part = first..b.len().min(first + 3);
                let before = stats().calls;
                let column = block_on(tree.read(name, part.clone())).expect("read");
                let calls = stats().calls - before;
                assert!(calls <= 1, "{name} {part:?} took {calls} requests");
                let wanted = sync.read(name, part).expect("read");
                assert_eq!(format!("{column:?}"), format!("{wanted:?}"), "{name}");
                read += calls;
            }
        }
    }
    assert!(read > 100, "{read} requests");
}

/// Typed rows of objects that split branches make: a batch is one request,
/// and one taken with `next_cluster` decodes without another.
#[test]
fn rows_of_objects_are_one_request_a_batch() {
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Hit", rename_all = "root")]
    struct Hit {
        id: i32,
        e: [f32; 3],
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "UserEvent", rename_all = "root")]
    struct UserEvent {
        run: i32,
        pt: Vec<f32>,
        hit: Hit,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Row {
        #[root(rename = "event.")]
        event: UserEvent,
        hits: Vec<Hit>,
    }
    let bytes = std::fs::read(data("root_user_tree.root")).expect("read");
    let sync = File::from_source(bytes.clone()).expect("open");
    let sync = sync.tree("t").expect("tree");
    let source = Counted::new(bytes);
    let stats = source.stats_handle();
    let file = block_on(File::open_async(source)).expect("open");
    let tree = block_on(file.tree("t")).expect("tree");

    let before = stats().calls;
    let mut stream = tree.rows::<Row>().expect("rows");
    let mut rows = 0;
    for wanted in sync.rows::<Row>().expect("rows") {
        let row = next(&mut stream).expect("a row").expect("read");
        assert_eq!(row, wanted.expect("read"));
        rows += 1;
    }
    assert!(next(&mut stream).is_none());
    assert_eq!((rows, stats().calls - before), (5, 1));
    assert_eq!(tree.read_stats().requests, 1, "the tree's own count");

    let size = BatchSize::entries(2);
    let wanted = sync.reader().with_row::<Row>().batch_size(size);
    let batches = tree.reader().with_row::<Row>().batch_size(size);
    let mut batches = batches.build().expect("reader");
    for (i, wanted) in wanted.build().expect("reader").enumerate() {
        let before = stats().calls;
        let batch = block_on(batches.next_cluster()).expect("fetch");
        let batch = batch.expect("a batch").decode().expect("decoded");
        assert_eq!(format!("{batch:?}"), format!("{:?}", wanted.expect("read")));
        // The first ends inside baskets that hold every entry, and are kept.
        let wanted = u64::from(i == 0);
        assert_eq!(stats().calls - before, wanted, "batch {i}");
    }
    assert!(block_on(batches.next_cluster()).expect("fetch").is_none());
}

/// A page in several keys says where the others are in the first: a batch
/// takes a request more for them, and reads the same.
#[test]
fn batches_of_pages_in_several_keys_read() {
    let bytes = std::fs::read(data("root_ntuple_chunked.root")).expect("read");
    let sync = File::from_source(bytes.clone()).expect("open");
    let sync = sync.rntuple("nt").expect("nt");
    let source = Counted::new(bytes);
    let stats = source.stats_handle();
    let file = block_on(File::open_async(source)).expect("open");
    let ntuple = block_on(file.rntuple("nt")).expect("nt");
    let mut batches = ntuple.reader().build().expect("reader");
    for wanted in sync.reader().build().expect("reader") {
        let before = stats().calls;
        let batch = next(&mut batches).expect("a batch").expect("read");
        assert!(stats().calls - before > 1, "one request is not enough");
        assert_eq!(format!("{batch:?}"), format!("{:?}", wanted.expect("read")));
    }
    assert!(next(&mut batches).is_none());
}

/// Batches of an `RNTuple` that end inside pages fetch each page once.
#[test]
fn pages_cut_by_batches_are_fetched_once() {
    #[derive(Root)]
    struct Point {
        x: f32,
        y: f64,
    }
    let path = std::env::temp_dir().join(format!("rhizoid-async-cut-{}.root", std::process::id()));
    let f = FileWriter::create(&path).expect("create");
    let mut n = f
        .rntuple::<Point>("n", rhizoid_io::ntuple::RNTupleOptions::new())
        .expect("rntuple");
    n.extend((0..1000_u16).map(|i| Point {
        x: i.into(),
        y: i.into(),
    }))
    .expect("write");
    n.finish().expect("write");
    f.finish().expect("write");
    let source = Counted::new(std::fs::read(&path).expect("read"));
    std::fs::remove_file(&path).ok();
    let stats = source.stats_handle();
    let file = block_on(File::open_async(source)).expect("open");
    let ntuple = block_on(file.rntuple("n")).expect("rntuple");
    let bytes = |size: BatchSize| {
        let before = stats().bytes;
        let mut stream = ntuple.reader().batch_size(size).build().expect("reader");
        let mut x = Vec::new();
        while let Some(batch) = next(&mut stream) {
            x.extend(batch.expect("read").get::<f32>("x").expect("x"));
        }
        assert!(x.into_iter().eq((0..1000_u16).map(f32::from)));
        stats().bytes - before
    };
    assert_eq!(bytes(BatchSize::entries(64)), bytes(BatchSize::Cluster));
}

/// The error of a batch is that of its first damaged column, as when they
/// are read in turn: what a later one misses, read at the same time, is
/// neither fetched nor said.
#[cfg(feature = "rayon")]
#[test]
fn what_a_later_column_misses_does_not_hide_an_error() {
    #[derive(Root)]
    struct Event {
        a: u8,
        c: u8,
        b: Vec<f64>,
    }
    let name = format!("rhizoid-async-misses-{}.root", std::process::id());
    let path = std::env::temp_dir().join(name);
    let options = WriteOptions::new().compression(Compression::NONE);
    let f = options.create(&path).expect("create");
    // The pages of `b` are in several keys: only reading them says so.
    let options = rhizoid_io::ntuple::RNTupleOptions::new().max_key_size(150_000);
    let mut n = f.rntuple::<Event>("n", options).expect("rntuple");
    n.extend((0..140_000_u32).map(|i| Event {
        a: u8::try_from(i % 251).expect("small"),
        c: 7,
        b: vec![0.5],
    }))
    .expect("write");
    n.finish().expect("write");
    f.finish().expect("write");
    let mut bytes = std::fs::read(&path).expect("read");
    std::fs::remove_file(&path).ok();
    let a: Vec<u8> = (0..=250).collect();
    let at = bytes.windows(a.len()).position(|w| w == a);
    bytes[at.expect("the first page of `a`") + 9] = 0;

    let read = |threads: usize, stream: bool| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build();
        let source = Counted::new(bytes.clone());
        let stats = source.stats_handle();
        let file = block_on(File::open_async(source)).expect("open");
        let ntuple = block_on(file.rntuple("n")).expect("rntuple");
        let size = BatchSize::entries(70_000);
        let mut batches = ntuple.reader().batch_size(size).build().expect("reader");
        let before = stats().calls;
        let e = pool.expect("a pool").install(|| {
            if stream {
                return next(&mut batches).expect("a batch").expect_err("damaged");
            }
            let batch = block_on(batches.next_cluster()).expect("fetch");
            batch.expect("a batch").decode().expect_err("damaged")
        });
        (e.to_string(), e.kind(), stats().calls - before)
    };
    for stream in [true, false] {
        let in_turn = read(1, stream);
        assert!(in_turn.0.contains("column `a`"), "{}", in_turn.0);
        assert_eq!(in_turn.2, 1);
        assert_eq!(read(8, stream), in_turn);
    }
}

/// Streams give the sync reader's batches, and so do the cluster readers.
#[test]
fn streams_match_the_sync_reader() {
    for path in files() {
        let sync = File::open(&path).expect("sync");
        let bytes = std::fs::read(&path).expect("read");
        let file = block_on(File::open_async(bytes)).expect("open");
        let name = path.display();
        let keys: Vec<(String, String)> = sync
            .keys()
            .map(|k| {
                (
                    k.class_name().to_owned(),
                    format!("{};{}", k.name(), k.cycle()),
                )
            })
            .collect();
        for (class, key) in keys {
            let sizes = [BatchSize::Cluster, BatchSize::entries(97)];
            if is_tree(&class) {
                let tree = sync.tree(&key).expect("tree");
                let atree = block_on(file.tree(&key)).expect("tree");
                let n = tree.len();
                let selection =
                    EntrySelection::from_ranges([0..n.min(150), n / 2..n.min(n / 2 + 300)]);
                for size in sizes {
                    let builder = || tree.reader().selection(selection.clone()).batch_size(size);
                    let abuilder = || atree.reader().selection(selection.clone()).batch_size(size);
                    let expected: Vec<String> = builder()
                        .build()
                        .expect("reader")
                        .map(|b| format!("{b:?}"))
                        .collect();
                    let mut stream = abuilder().build().expect("reader");
                    let mut got = Vec::new();
                    while let Some(b) = next(&mut stream) {
                        got.push(format!("{b:?}"));
                    }
                    assert_eq!(got, expected, "{name}:{key} stream");
                    let mut stream = abuilder().build().expect("reader");
                    let mut got = Vec::new();
                    while let Some(c) = block_on(stream.next_cluster()).expect("fetch") {
                        got.push(format!("{:?}", c.decode()));
                    }
                    assert_eq!(got, expected, "{name}:{key} next_cluster");
                }
            } else if class == "ROOT::RNTuple" {
                let nt = sync.rntuple(&key).expect("rntuple");
                let ant = block_on(file.rntuple(&key)).expect("rntuple");
                let n = nt.len();
                let selection =
                    EntrySelection::from_ranges([0..n.min(150), n / 2..n.min(n / 2 + 300)]);
                for size in sizes {
                    let builder = || nt.reader().selection(selection.clone()).batch_size(size);
                    let abuilder = || ant.reader().selection(selection.clone()).batch_size(size);
                    let expected: Vec<String> = builder()
                        .build()
                        .expect("reader")
                        .map(|b| format!("{b:?}"))
                        .collect();
                    let mut stream = abuilder().build().expect("reader");
                    let mut got = Vec::new();
                    while let Some(b) = next(&mut stream) {
                        got.push(format!("{b:?}"));
                    }
                    assert_eq!(got, expected, "{name}:{key} stream");
                    let mut stream = abuilder().build().expect("reader");
                    let mut got = Vec::new();
                    while let Some(c) = block_on(stream.next_cluster()).expect("fetch") {
                        got.push(format!("{:?}", c.decode()));
                    }
                    assert_eq!(got, expected, "{name}:{key} next_cluster");
                }
            }
        }
    }
}

/// Every accessor of the async handles answers as its sync twin: the file,
/// every directory and key, every tree's metadata and a column, every
/// `RNTuple`'s metadata and a field.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one walk, file to field, compared at each step"
)]
fn every_async_accessor_matches_sync() {
    fn keys<'a>(it: impl Iterator<Item = rhizoid_io::KeyInfo<'a>>) -> Vec<String> {
        it.map(|k| {
            format!(
                "{} {} {} {}",
                k.name(),
                k.class_name(),
                k.cycle(),
                k.is_directory()
            )
        })
        .collect()
    }
    for name in [
        "root_dirs.root",
        "root_hists.root",
        "root_tree.root",
        "root_ntuple.root",
        "uproot_trees.root",
        "uproot_rntuple.root",
    ] {
        let sync = File::open(data(name)).expect("open");
        let file = block_on(File::open_async(std::fs::read(data(name)).expect("read")))
            .expect("open async");
        assert_eq!(
            format!("{:?}", file.header()),
            format!("{:?}", sync.header()),
            "{name}"
        );
        assert_eq!((file.name(), file.title()), (sync.name(), sync.title()));
        assert_eq!((file.len(), file.is_empty()), (sync.len(), sync.is_empty()));
        assert_eq!(keys(file.keys()), keys(sync.keys()));
        assert_eq!(file.diagnostics(), sync.diagnostics());
        assert_eq!(
            format!("{:?}", block_on(file.check()).expect("check")),
            format!("{:?}", sync.check().expect("check")),
            "{name}"
        );
        assert_eq!(
            block_on(file.streamer_infos()).expect("infos").len(),
            sync.streamer_infos().expect("infos").len()
        );

        // Directories, depth first.
        let mut dirs = vec![(file.root(), sync.root())];
        while let Some((a, s)) = dirs.pop() {
            assert_eq!(a.path(), s.path());
            assert_eq!(keys(a.keys()), keys(s.keys()), "{name}:{}", s.path());
            let entries: Vec<(String, String, bool)> = s
                .keys()
                .map(|k| {
                    (
                        k.name().to_owned(),
                        k.class_name().to_owned(),
                        k.is_directory(),
                    )
                })
                .collect();
            for (key, class, is_dir) in entries {
                assert_eq!(
                    a.key(&key, None).map(|k| k.cycle()),
                    s.key(&key, None).map(|k| k.cycle())
                );
                assert_eq!(
                    block_on(a.read_raw(&key)).expect("raw"),
                    s.read_raw(&key).expect("raw"),
                    "{name}: {key}"
                );
                if is_dir {
                    dirs.push((
                        block_on(a.subdir(&key)).expect("subdir"),
                        s.subdir(&key).expect("subdir"),
                    ));
                    continue;
                }
                assert_eq!(
                    block_on(a.get_dyn(&key)).map(|o| o.class().to_owned()).ok(),
                    s.get_dyn(&key).map(|o| o.class().to_owned()).ok(),
                    "{name}: {key}"
                );
                if is_tree(&class) {
                    let (t, st) = (
                        block_on(a.tree(&key)).expect("tree"),
                        s.tree(&key).expect("tree"),
                    );
                    assert_eq!((t.name(), t.title()), (st.name(), st.title()));
                    assert_eq!(t.len(), st.len());
                    assert_eq!(t.clusters(), st.clusters());
                    let names = |b: &[rhizoid_io::tree::Branch]| -> Vec<String> {
                        b.iter().map(|b| b.name().to_owned()).collect()
                    };
                    assert_eq!(names(t.branches()), names(st.branches()));
                    let readable: Vec<String> = st
                        .readable_branches()
                        .iter()
                        .map(|b| b.name().to_owned())
                        .collect();
                    assert_eq!(
                        t.readable_branches()
                            .iter()
                            .map(|b| b.name().to_owned())
                            .collect::<Vec<_>>(),
                        readable
                    );
                    if let Some(first) = readable.first() {
                        assert!(t.find_branch(first).is_some());
                        assert_eq!(
                            block_on(t.read(first, ..)).expect("read"),
                            st.read(first, ..).expect("read"),
                            "{name}: {key}/{first}"
                        );
                    }
                    let _ = t.read_stats();
                }
                if class == "ROOT::RNTuple" {
                    let (n, sn) = (
                        block_on(a.rntuple(&key)).expect("rntuple"),
                        s.rntuple(&key).expect("rntuple"),
                    );
                    assert_eq!(
                        (n.name(), n.description(), n.written_by()),
                        (sn.name(), sn.description(), sn.written_by())
                    );
                    assert_eq!(n.format_version(), sn.format_version());
                    assert_eq!(n.len(), sn.len());
                    assert_eq!(n.clusters(), sn.clusters());
                    let fields: Vec<(String, String)> = sn
                        .fields()
                        .iter()
                        .map(|f| (f.name().to_owned(), f.type_name().to_owned()))
                        .collect();
                    assert_eq!(
                        n.fields()
                            .iter()
                            .map(|f| (f.name().to_owned(), f.type_name().to_owned()))
                            .collect::<Vec<_>>(),
                        fields
                    );
                    if let Some((first, ty)) = fields.first() {
                        assert_eq!(
                            n.find_field(first).map(|f| f.type_name().to_owned()),
                            Some(ty.clone())
                        );
                        assert_eq!(
                            block_on(n.read(first, ..)).expect("read"),
                            sn.read(first, ..).expect("read"),
                            "{name}: {key}/{first}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn async_handles_are_send() {
    fn send<T: Send>(_: &T) {}
    fn is<T: Send + Sync + 'static>() {}
    is::<AsyncFile>();
    is::<rhizoid_io::AsyncTree>();
    is::<rhizoid_io::AsyncRNTuple>();
    let bytes = std::fs::read(data("uproot_trees.root")).expect("read");
    let open = File::open_async(bytes);
    send(&open);
    let file = block_on(open).expect("open");
    let get = file.tree("events");
    send(&get);
    let tree = block_on(get).expect("tree");
    let read = tree.read("f32", ..);
    send(&read);
    block_on(read).expect("read");
    let mut stream = tree.reader().build().expect("reader");
    let cluster = stream.next_cluster();
    send(&cluster);
    let reader = block_on(cluster).expect("fetch").expect("one cluster");
    // A cluster reader decodes on another thread.
    let batch = std::thread::spawn(move || reader.decode())
        .join()
        .expect("thread");
    assert!(!batch.expect("decode").is_empty());
}

/// Typed rows and columns, of trees and `RNTuple`s, are those of the sync
/// readers.
#[test]
fn rows_match_the_sync_ones() {
    type Row = (i64, Vec<i32>, Vec<String>);
    #[derive(Root, Debug, PartialEq)]
    struct Event {
        i32: i32,
        xyz: [f32; 3],
        jet_pt: Vec<f64>,
        #[root(default)]
        absent: Option<String>,
    }
    let bytes = std::fs::read(data("uproot_trees.root")).expect("read");
    let sync = File::from_source(bytes.clone()).expect("open");
    let sync = sync.tree("events").expect("tree");
    let file = block_on(File::open_async(bytes)).expect("open");
    let tree = block_on(file.tree("events")).expect("tree");
    let mut stream = tree.rows::<Event>().expect("rows");
    let mut seen = 0;
    for wanted in sync.rows::<Event>().expect("rows") {
        let row = next(&mut stream).expect("a row").expect("read");
        assert_eq!(row, wanted.expect("read"));
        seen += 1;
    }
    assert!(next(&mut stream).is_none());
    assert_eq!(seen, 1001);
    let reader = tree.reader().selection(10..).limit(3);
    let mut pairs = reader.rows_of::<(i32, f32)>(["i32", "f32"]).expect("rows");
    let i32s = sync.column::<i32>("i32").expect("i32");
    let wanted = i32s.read(10..13).expect("read");
    for wanted in wanted {
        assert_eq!(next(&mut pairs).expect("a row").expect("read").0, wanted);
    }
    assert!(next(&mut pairs).is_none());
    let error = tree.rows_of::<(String,)>(["i32"]).expect_err("a number");
    assert_eq!(error.kind(), rhizoid_io::ErrorKind::TypeMismatch);
    let names = ["i32", "jet_pt"];
    let read = tree.read_columns::<(i64, Vec<f32>)>(names, 5..9);
    let (a, b) = block_on(read).expect("read");
    let (c, d) = sync
        .read_columns::<(i64, Vec<f32>)>(names, 5..9)
        .expect("read");
    assert_eq!((a, b), (c, d));
    let wrong = block_on(tree.read_columns::<(u8,)>(["i32"], ..)).expect_err("i32");
    assert_eq!(wrong.kind(), rhizoid_io::ErrorKind::TypeMismatch);

    let bytes = std::fs::read(data("root_ntuple_types.root")).expect("read");
    let sync = File::from_source(bytes.clone()).expect("open");
    let sync = sync.rntuple("nt").expect("rntuple");
    let file = block_on(File::open_async(bytes)).expect("open");
    let nt = block_on(file.rntuple("nt")).expect("rntuple");
    let names = ["point.n", "vp._0.n", "vs"];
    let mut stream = nt.rows_of::<Row>(names).expect("rows");
    for wanted in sync.rows_of::<Row>(names).expect("rows") {
        let row = next(&mut stream).expect("a row").expect("read");
        assert_eq!(row, wanted.expect("read"));
    }
    assert!(next(&mut stream).is_none());
}

#[path = "support/small_stack.rs"]
mod small_stack;

mod broken {
    use super::small_stack::{self, on_small_stack};
    use super::*;
    use proptest::prelude::*;

    fn summary(r: rhizoid_io::Result<(Vec<String>, usize)>) -> String {
        match r {
            Ok((keys, diagnostics)) => format!("ok {keys:?} {diagnostics}"),
            Err(e) => format!("err {:?}", e.kind()),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// A truncated or damaged file opens, recovers or fails exactly as
        /// it does through the sync API.
        #[test]
        fn broken_files_fail_alike(cut in 0usize..30_000, flips in proptest::collection::vec((0usize..30_000, any::<u8>()), 0..4)) {
            let mut bytes = std::fs::read(data("uproot_hists.root")).expect("read");
            for &(at, v) in &flips {
                if let Some(b) = bytes.get_mut(at) {
                    *b ^= v;
                }
            }
            bytes.truncate(bytes.len().saturating_sub(cut));
            let name = format!("broken file, cut {cut}, flips {flips:x?}");
            let (r#async, sync) = on_small_stack(name, move || {
                let sync = small_stack::options().open_source(bytes.clone())
                    .map(|f| (f.keys().map(|k| k.to_string()).collect(), f.diagnostics().len()));
                let r#async = block_on(small_stack::options().open_async(bytes))
                    .map(|f| (f.keys().map(|k| k.to_string()).collect(), f.diagnostics().len()));
                (summary(r#async), summary(sync))
            });
            prop_assert_eq!(r#async, sync);
        }
    }
}

/// The async HTTP source against the test server: every file, the
/// server's quirks and faults, and the over-read bound.
#[cfg(feature = "http")]
#[path = "support/mod.rs"]
mod support;

#[cfg(feature = "http")]
mod http {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use rhizoid_io::FileOffset;
    use rhizoid_io::io::{AsyncHttpSource, AsyncReadAt, HttpOptions};

    use super::support::server::Server;
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt")
    }

    fn fast() -> HttpOptions {
        HttpOptions::new().backoff(Duration::from_millis(1))
    }

    fn server(paths: &[PathBuf]) -> Server {
        Server::start(
            paths
                .iter()
                .map(|p| {
                    (
                        p.file_name().expect("name").to_string_lossy().into_owned(),
                        std::fs::read(p).expect("file"),
                    )
                })
                .collect(),
        )
    }

    async fn source(url: &str, options: HttpOptions) -> AsyncHttpSource {
        AsyncHttpSource::new(
            url,
            AsyncHttpSource::client_builder()
                .expect("builder")
                .build()
                .expect("client"),
            options,
        )
        .await
        .expect("source")
    }

    /// Every fixture and corpus file, through the async HTTP source as is,
    /// coalesced, against a server without multi-range answers, and one
    /// refusing `HEAD`.
    #[test]
    fn every_file_reads_the_same_over_http() {
        let paths = files();
        let server = server(&paths);
        let rt = runtime();
        for path in &paths {
            let expected = fingerprint(&File::open(path).expect("sync"));
            let url = server.url(&path.file_name().expect("name").to_string_lossy());
            let name = path.display();
            rt.block_on(async {
                let file = File::open_async(source(&url, fast()).await)
                    .await
                    .expect("open");
                assert_eq!(fingerprint_async(&file).await, expected, "{name}");
                let file = File::open_async(Coalesce::new(
                    AsyncHttpSource::new(
                        url.clone(),
                        AsyncHttpSource::client_builder()
                            .expect("client")
                            .build()
                            .expect("client"),
                        HttpOptions::new(),
                    )
                    .await
                    .expect("open"),
                    CoalesceOptions::new(),
                ))
                .await
                .expect("open");
                assert_eq!(
                    fingerprint_async(&file).await,
                    expected,
                    "{name}, coalesced"
                );
            });
        }
        let b = &server.behaviour;
        for path in &paths[..FIXTURES.len()] {
            let expected = fingerprint(&File::open(path).expect("sync"));
            let url = server.url(&path.file_name().expect("name").to_string_lossy());
            rt.block_on(async {
                b.multipart.store(false, Ordering::Relaxed);
                let file = File::open_async(source(&url, fast()).await)
                    .await
                    .expect("open");
                assert_eq!(fingerprint_async(&file).await, expected, "single ranges");
                b.multipart.store(true, Ordering::Relaxed);
                for status in [501, 416, 400] {
                    b.refuse_multi_range.store(status, Ordering::Relaxed);
                    b.multi_range_refused.store(0, Ordering::Relaxed);
                    let file = File::open_async(source(&url, fast().retries(0)).await)
                        .await
                        .expect("open");
                    assert_eq!(
                        fingerprint_async(&file).await,
                        expected,
                        "several ranges answered {status}"
                    );
                    assert!(
                        b.multi_range_refused.load(Ordering::Relaxed) <= 1,
                        "{status} asked again"
                    );
                    b.refuse_multi_range.store(0, Ordering::Relaxed);
                }
                b.no_head.store(true, Ordering::Relaxed);
                let file = File::open_async(source(&url, fast()).await)
                    .await
                    .expect("open");
                assert_eq!(fingerprint_async(&file).await, expected, "HEAD refused");
                b.no_head.store(false, Ordering::Relaxed);
            });
        }
    }

    fn at(a: u64, b: u64) -> Range<FileOffset> {
        FileOffset::new(a)..FileOffset::new(b)
    }

    use std::ops::Range;

    /// Several ranges go in one request to a server that answers several
    /// at once.
    #[test]
    fn several_ranges_go_in_one_request() {
        let path = data("uproot_hists.root");
        let whole = std::fs::read(&path).expect("read");
        let server = server(&[path]);
        let url = server.url("uproot_hists.root");
        let requests = || server.behaviour.requests.load(Ordering::Relaxed);
        runtime().block_on(async {
            let src = source(&url, fast()).await;
            let before = requests();
            let read = src
                .read_ranges(vec![at(0, 10), at(100, 120), at(500, 501)])
                .await
                .expect("read");
            assert_eq!(requests() - before, 1);
            let read: Vec<&[u8]> = read.iter().map(|b| &b[..]).collect();
            assert_eq!(read, [&whole[0..10], &whole[100..120], &whole[500..501]]);
        });
    }

    #[test]
    fn faults_are_retried_or_reported() {
        let server = server(&[data("uproot_hists.root")]);
        let url = server.url("uproot_hists.root");
        let b = &server.behaviour;
        runtime().block_on(async {
            // Two 503s, then success.
            b.fail_next.store(2, Ordering::Relaxed);
            let file = File::open_async(source(&url, fast()).await)
                .await
                .expect("retried");
            assert!(file.keys().count() > 0);

            // More failures than retries: an error naming the retries.
            b.fail_next.store(10, Ordering::Relaxed);
            let e = AsyncHttpSource::new(
                &url,
                AsyncHttpSource::client_builder()
                    .expect("builder")
                    .build()
                    .expect("client"),
                fast().retries(2),
            )
            .await
            .expect_err("gives up");
            assert!(e.to_string().contains("after 2 retries"), "{e}");
            b.fail_next.store(0, Ordering::Relaxed);

            // A truncated body is retried; a wrong Content-Range is refused.
            let src = source(&url, fast()).await;
            b.truncate_next.store(1, Ordering::Relaxed);
            assert_eq!(src.read_at(at(100, 200)).await.expect("retried").len(), 100);
            b.wrong_range_next.store(1, Ordering::Relaxed);
            let e = src.read_at(at(100, 200)).await.expect_err("mislabelled");
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");

            // The file changes on the server: refused, not mixed.
            *b.etag.lock().expect("etag") = "\"v2\"".to_owned();
            let e = src.read_at(at(100, 200)).await.expect_err("changed");
            assert!(e.to_string().contains("changed"), "{e}");
            *b.etag.lock().expect("etag") = "\"v1\"".to_owned();

            // A server that ignores ranges: refused, the body is not read.
            b.ignore_ranges.store(true, Ordering::Relaxed);
            let e = src.read_at(at(100, 200)).await.expect_err("no ranges");
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
            b.ignore_ranges.store(false, Ordering::Relaxed);

            let e = AsyncHttpSource::new(
                server.url("missing.root"),
                AsyncHttpSource::client_builder()
                    .expect("client")
                    .build()
                    .expect("client"),
                HttpOptions::new(),
            )
            .await
            .expect_err("404");
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        });
    }

    #[test]
    fn coalescing_stays_within_the_over_read_bound() {
        let server = server(&[data("uproot_trees.root")]);
        let url = server.url("uproot_trees.root");
        runtime().block_on(async {
            let inner = Counted::new(source(&url, fast()).await);
            let fetched = inner.stats_handle();
            let outer = Counted::new(Coalesce::new(inner, CoalesceOptions::new()));
            let needed = outer.stats_handle();
            let file = File::open_async(outer).await.expect("open");
            let tree = file.tree("events").await.expect("tree");
            for name in ["f32", "jet_pt", "u64", "xyz"] {
                tree.read(name, ..).await.expect("read");
            }
            let (n, f) = (needed(), fetched());
            assert!(
                f.bytes * 4 <= n.bytes * 5,
                "fetched {} for {} needed",
                f.bytes,
                n.bytes
            );
            // The server sent exactly what was fetched.
            assert_eq!(
                server.behaviour.range_bytes.load(Ordering::Relaxed),
                f.bytes
            );
        });
    }
}

/// A column read as what it does not hold names its tree or `RNTuple`,
/// read asynchronously as it is synchronously.
#[test]
fn async_errors_name_what_holds_the_column() {
    let bytes = std::fs::read(data("root_unread_elsewhere.root")).expect("read");
    let file = block_on(File::open_async(bytes)).expect("open");
    let tree = block_on(file.tree("elsewhere")).expect("tree");
    let e = tree.column::<String>("y").map(drop).expect_err("numbers");
    assert!(e.to_string().contains("in key `elsewhere`"), "{e}");

    let bytes = std::fs::read(data("root_ntuple_types.root")).expect("read");
    let file = block_on(File::open_async(bytes)).expect("open");
    let nt = block_on(file.rntuple("nt")).expect("rntuple");
    let e = nt
        .column::<String>("var._0")
        .map(drop)
        .expect_err("numbers");
    assert!(e.to_string().contains("in key `nt`"), "{e}");
}

/// Read as a `Value`, an object of a class neither the file nor rhizoid
/// describes is kept as its bytes through the async API, as through the
/// sync one.
#[test]
fn undescribed_objects_are_kept_async() {
    let path = std::env::temp_dir().join(format!("rhizoid-async-kept-{}.root", std::process::id()));
    let f = FileWriter::create(&path).expect("write");
    f.put("s", &rhizoid_io::objects::StringObject::new("kept"))
        .expect("write");
    f.finish().expect("write");
    let mut bytes = std::fs::read(&path).expect("read");
    for i in 0..bytes.len().saturating_sub(10) {
        if &bytes[i..i + 10] == b"TObjString" {
            bytes[i] = b'X';
        }
    }
    std::fs::remove_file(&path).ok();
    let sync = File::from_source(bytes.clone()).expect("sync");
    let file = block_on(File::open_local_async(Inline(bytes))).expect("async");
    let kept = block_on(file.get::<Value>("s")).expect("kept");
    assert!(matches!(&kept, Value::Opaque { class, .. } if class == "XObjString"));
    assert_eq!(kept, sync.get::<Value>("s").expect("kept"));
}

/// What such an object names by its place in its key is known of one read
/// through the async API too: put elsewhere, it is written as one read
/// through the sync one, and refused as it is.
#[test]
fn undecoded_objects_read_async_are_put_elsewhere() {
    let name = "root_undecoded_moved.root";
    let sync = File::open(data(name)).expect("open");
    let bytes = std::fs::read(data(name)).expect("read");
    let file = block_on(File::open_async(bytes)).expect("open");
    let path =
        std::env::temp_dir().join(format!("rhizoid-async-moved-{}.root", std::process::id()));
    let put = |object: &rhizoid_io::DynObject| {
        let f = FileWriter::create(&path).expect("create");
        f.put("a_longer_name", object)?;
        f.finish()?;
        File::open(&path)?.get_dyn("a_longer_name")
    };
    let sync_tag = sync.get_dyn("tag").expect("sync");
    let written = put(&sync_tag).expect("put");
    assert_eq!(
        put(&block_on(file.get_dyn("tag")).expect("async")).expect("put"),
        written
    );
    // Its class is said by another number.
    assert_ne!(written.get("fObjects"), sync_tag.get("fObjects"));
    let e = put(&block_on(file.get_dyn("many")).expect("async")).expect_err("refused");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
    std::fs::remove_file(&path).ok();
}
