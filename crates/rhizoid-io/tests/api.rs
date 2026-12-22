//! The API's contract beyond round trips: paths, cycles and directories
//! (a directory listed inside itself is walked once);
//! what each call refuses, and with which error; read limits; edge values
//! (empty writers, long and non-ASCII strings); reproducible output; and
//! handles shared across threads.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};

use rhizoid_io::io::{FileOffset, ReadAt};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Graph, Hist1, Named};
use rhizoid_io::read::EntrySelection;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    ErrorKind, File, FileWriter, ReadLimits, ReadOptions, Root, Strictness, UpdateOptions,
    WriteOptions,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-api-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("mkdir");
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hist(name: &str, fill: f64) -> Hist1<f64> {
    Hist1::<f64>::new(
        name,
        "a histogram",
        Axis::uniform(3, 0.0, 3.0).expect("axis"),
    )
    .with_values_flow(vec![0.0, fill, 0.0, 0.0, 0.0])
    .expect("cells")
}

fn kind<T: std::fmt::Debug>(r: rhizoid_io::Result<T>) -> ErrorKind {
    r.expect_err("an error").kind()
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    id: i32,
    x: f32,
    #[root(count = "n")]
    hits: Vec<f64>,
    label: String,
}

fn events(n: i32) -> Vec<Event> {
    (0..n)
        .map(|i| Event {
            id: i,
            x: 0.5 * f32::from(i16::try_from(i).expect("small")),
            hits: (0..i % 4).map(f64::from).collect(),
            label: format!("event {i}"),
        })
        .collect()
}

fn write_data(path: &Path) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    f.put("h", &hist("h", 1.0)).expect("write");
    f.put("h", &hist("h", 2.0)).expect("write");
    f.put(
        "g",
        &Graph::new("g", "a graph", vec![1.0, 2.0], vec![3.0, 4.0]).expect("write"),
    )
    .expect("write");
    f.mkdir("a/b")
        .expect("write")
        .put("n", &Named::new("n", "nested"))
        .expect("write");
    let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("write");
    t.extend(events(50)).expect("write");
    t.finish().expect("write");
    let mut nt = f
        .rntuple::<Event>("nt", RNTupleOptions::new())
        .expect("write");
    nt.extend(events(50)).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
}

#[test]
fn paths_name_cycles_and_directories() {
    let dir = TempDir::new("paths");
    let path = dir.path("paths.root");
    write_data(&path);
    let file = File::open(&path, ReadOptions::new()).expect("open");

    // Writing a name twice makes a new cycle; the plain name is the highest.
    let cycles: Vec<u16> = file
        .keys()
        .filter(|k| k.name() == "h")
        .map(|k| k.cycle())
        .collect();
    assert_eq!(cycles.len(), 2, "{cycles:?}");
    assert_eq!(file.get::<Hist1<f64>>("h").expect("h").values()[0], 2.0);
    assert_eq!(file.get::<Hist1<f64>>("h;1").expect("h;1").values()[0], 1.0);
    assert_eq!(file.get::<Hist1<f64>>("h;2").expect("h;2").values()[0], 2.0);

    // Nested directories, by path and step by step.
    assert_eq!(file.get::<Named>("a/b/n").expect("a/b/n").title(), "nested");
    let b = file.root().subdir("a").expect("a").subdir("b").expect("b");
    assert_eq!(b.path(), "a/b");
    assert_eq!(b.get::<Named>("n").expect("n").title(), "nested");
    assert!(
        file.root()
            .keys()
            .any(|k| k.name() == "a" && k.is_directory())
    );

    // What a path can fail with.
    assert_eq!(kind(file.get_dyn("nothing")), ErrorKind::NotFound);
    assert_eq!(kind(file.get_dyn("h;9")), ErrorKind::NotFound);
    assert_eq!(kind(file.get_dyn("a/nothing/n")), ErrorKind::NotFound);
    assert_eq!(kind(file.get_dyn("a")), ErrorKind::InvalidPath);
    assert!(
        file.root().subdir("h").is_err(),
        "an object is not a directory"
    );
    assert_eq!(kind(file.get::<Graph>("h")), ErrorKind::ClassMismatch);
}

/// The key header at `at` of a file's bytes: its length is at byte 14.
fn key_header(bytes: &[u8], at: usize) -> Vec<u8> {
    let len = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
    bytes[at..at + len].to_vec()
}

/// A directory whose key list names, as its subdirectory, itself is
/// walked once: the walk does not go into it again, nor 256 deep.
#[test]
fn a_directory_inside_itself_is_walked_once() -> rhizoid_io::Result<()> {
    let dir = TempDir::new("itself");
    let path = dir.path("itself.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.mkdir("a/a")?;
    f.finish()?;

    let file = File::open(&path, ReadOptions::new())?;
    let outer = file.root().key("a", None).expect("a").offset();
    let inner = file
        .root()
        .subdir("a")?
        .key("a", None)
        .expect("a/a")
        .offset();
    let (outer, record) = (
        usize::try_from(outer.get()).expect("offset"),
        usize::try_from(inner.get()).expect("offset"),
    );
    let mut bytes = std::fs::read(&path)?;
    let outer = key_header(&bytes, outer);
    let inner = key_header(&bytes, record);
    assert_eq!(outer.len(), inner.len());
    // The key list of `a` holds the header of `a/a`: made the header of
    // `a`, it names `a` inside itself.
    let at = bytes
        .windows(inner.len())
        .enumerate()
        .filter(|&(i, w)| i != record && w == inner.as_slice())
        .map(|(i, _)| i)
        .next()
        .expect("the key list of `a`");
    bytes[at..at + outer.len()].copy_from_slice(&outer);
    std::fs::write(&path, &bytes)?;

    let file = File::open(&path, ReadOptions::new())?;
    let paths = file
        .root()
        .walk()
        .map(|d| d.map(|d| d.path().to_owned()))
        .collect::<rhizoid_io::Result<Vec<_>>>()?;
    assert_eq!(paths, ["", "a"]);
    Ok(())
}

/// A row type whose names are in no tree written here.
#[derive(Root, Debug)]
struct Other {
    energy: f64,
}

#[test]
fn trees_and_rntuples_refuse_misuse() {
    let dir = TempDir::new("misuse");
    let path = dir.path("misuse.root");
    write_data(&path);
    let file = File::open(&path, ReadOptions::new()).expect("open");

    // A tree is not an RNTuple, and the other way round.
    assert!(file.tree("nt").is_err());
    assert!(file.rntuple("t").is_err());
    assert!(file.tree("h").is_err());
    assert_eq!(kind(file.tree("missing")), ErrorKind::NotFound);
    assert_eq!(kind(file.rntuple("missing")), ErrorKind::NotFound);

    let t = file.tree("t").expect("tree");
    assert_eq!(kind(t.column::<f32>("id")), ErrorKind::TypeMismatch);
    assert_eq!(kind(t.column::<i32>("missing")), ErrorKind::NotFound);
    assert_eq!(kind(t.read("missing", ..)), ErrorKind::NotFound);
    assert_eq!(kind(t.read("id", 40..60)), ErrorKind::InvalidInput);
    assert_eq!(kind(t.read("id", 60..)), ErrorKind::InvalidInput);
    assert_eq!(t.read("id", 50..50).map(|c| c.len()).expect("empty"), 0);

    let nt = file.rntuple("nt").expect("rntuple");
    assert_eq!(kind(nt.column::<f32>("id")), ErrorKind::TypeMismatch);
    assert_eq!(kind(nt.column::<i32>("missing")), ErrorKind::NotFound);
    assert_eq!(kind(nt.read("id", 0..51)), ErrorKind::InvalidInput);

    // A row type whose names are not in the tree.
    assert!(t.rows::<Other>().is_err());
    assert!(nt.rows::<Other>().is_err());
}

#[test]
fn trees_and_rntuples_read_back_typed_and_untyped() {
    let dir = TempDir::new("back");
    let path = dir.path("back.root");
    write_data(&path);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let want = events(50);
    let t = file.tree("t").expect("tree");
    let rows: Vec<Event> = t
        .rows::<Event>()
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(rows, want);
    let nt = file.rntuple("nt").expect("rntuple");
    let rows: Vec<Event> = nt
        .rows::<Event>()
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(rows, want);
    // Typed columns over a range, from both.
    let ids: Vec<i32> = t
        .column::<i32>("id")
        .expect("id")
        .read(10..20)
        .expect("read");
    assert_eq!(ids, (10..20).collect::<Vec<_>>());
    let ids: Vec<i32> = nt
        .column::<i32>("id")
        .expect("id")
        .read(10..20)
        .expect("read");
    assert_eq!(ids, (10..20).collect::<Vec<_>>());
}

#[test]
fn read_limits_refuse_large_objects() {
    let dir = TempDir::new("limits");
    let path = dir.path("limits.root");
    let big = Hist1::<f64>::new("big", "", Axis::uniform(10_000, 0.0, 1.0).expect("axis"));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("big", &big).expect("write");
    f.finish().expect("write");
    let tight = ReadOptions::default().limits(ReadLimits::untrusted().max_object_bytes(1024));
    let file = File::open(&path, tight).expect("open");
    assert_eq!(kind(file.get_dyn("big")), ErrorKind::LimitExceeded);
    // The default limits read it.
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(
        file.get::<Hist1<f64>>("big").expect("big").values().len(),
        10_000
    );
}

/// A small file that decompresses to much reads a little at a time: one
/// read is bounded by the limits and by the file's size.
#[test]
fn read_limits_bound_what_a_read_decodes_to() {
    #[derive(Root)]
    struct Zeros {
        x: Vec<f64>,
    }
    let dir = TempDir::new("budget");
    let path = dir.path("zeros.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Zeros>("t", TreeOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Zeros>("nt", RNTupleOptions::new())
        .expect("write");
    for _ in 0..2000 {
        t.fill(&Zeros { x: vec![0.0; 1000] }).expect("write");
        nt.fill(&Zeros { x: vec![0.0; 1000] }).expect("write");
    }
    t.finish().expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    // 16 MB each, in a file of some hundred kB; 8 times 1 MiB at once.
    let tight = ReadOptions::default().limits(ReadLimits::new().max_object_bytes(1 << 20));
    let file = File::open(&path, tight).expect("open");
    assert!(file.len() < 120_000, "{}", file.len());
    let tree = file.tree("t").expect("tree");
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(kind(tree.read("x", ..)), ErrorKind::LimitExceeded);
    assert_eq!(kind(nt.read("x", ..)), ErrorKind::LimitExceeded);
    assert_eq!(tree.read("x", 0..100).expect("some").len(), 100);
    assert_eq!(nt.read("x", 0..100).expect("some").len(), 100);
    // The default limits read it all.
    let file = File::open(&path, ReadOptions::new()).expect("open");
    for n in [
        file.tree("t").and_then(|t| t.read("x", ..)),
        file.rntuple("nt").and_then(|t| t.read("x", ..)),
    ] {
        assert_eq!(n.expect("all").len(), 2000);
    }
}

#[derive(Root)]
struct Zero {
    x: f64,
}

/// A tree of `n` zeros, in clusters of `cluster`, a basket each.
fn zeros(dir: &TempDir, n: usize, cluster: u64) -> PathBuf {
    let path = dir.path(&format!("zeros{n}.root"));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = TreeOptions::new()
        .cluster_entries(cluster)
        .basket_bytes(1 << 20);
    let mut t = f.tree::<Zero>("t", options).expect("write");
    t.extend((0..n).map(|_| Zero { x: 0.0 })).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    path
}

/// A basket larger than the object limit is refused, and the read ends
/// with it.
#[test]
fn baskets_past_the_object_limit_are_refused() {
    let dir = TempDir::new("big-basket");
    // One basket of 160 000 bytes.
    let path = zeros(&dir, 20_000, 20_000);
    let tight = ReadOptions::default().limits(ReadLimits::new().max_object_bytes(100_000));
    let tree = File::open(&path, tight)
        .expect("open")
        .tree("t")
        .expect("tree");
    // 0xe2 is where a file's first record is: the basket, written before
    // anything else, after the header and the key of the file itself.
    assert_eq!(
        tree.read("x", ..).expect_err("too large").to_string(),
        "basket of 160000 bytes exceeds the 100000-byte limit \
         (at offset 0xe2, in column `x`, in key `t`)"
    );
}

/// A read spends its budget once for each basket it decodes, however many
/// runs it takes from it: a run that starts where a basket ends, or ends
/// where one starts, takes nothing from it.
#[test]
fn a_read_spends_its_budget_once_per_basket() {
    let dir = TempDir::new("spent");
    // Eight baskets of 400 000 bytes, in a file of some kB: one read may
    // decode eight times the object limit plus 64 times the file's size.
    let path = zeros(&dir, 400_000, 50_000);
    let tight = || ReadOptions::default().limits(ReadLimits::new().max_object_bytes(400_000));
    let file = File::open(&path, tight()).expect("open");
    assert!(file.len() < 20_000, "{}", file.len());
    let tree = file.tree("t").expect("tree");
    let first = EntrySelection::from_ranges((0..8).map(|k| k * 50_000..k * 50_000 + 1));
    assert_eq!(tree.read("x", first).expect("first of each").len(), 8);
    let last = EntrySelection::from_ranges((1..=8).map(|k| k * 50_000 - 1..k * 50_000));
    assert_eq!(tree.read("x", last).expect("last of each").len(), 8);
    // Twelve baskets are more.
    let path = zeros(&dir, 600_000, 50_000);
    let file = File::open(&path, tight()).expect("open");
    assert!(file.len() < 20_000, "{}", file.len());
    let e = file
        .tree("t")
        .expect("tree")
        .read("x", ..)
        .expect_err("twelve");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded);
    // 0x11e8 is where the first basket past the budget is.
    assert_eq!(
        e.to_string(),
        "the read decodes to more than the limits allow: read fewer entries at a time \
         (at offset 0x11e8, in column `x`, in key `t`)"
    );
}

#[test]
fn empty_writers_and_edge_strings_round_trip() {
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Text {
        s: String,
    }
    let dir = TempDir::new("edges");
    let path = dir.path("edges.root");
    let texts: Vec<Text> = [
        "",
        "a",
        "é ü ✓ 漢字",
        &"x".repeat(254),
        &"y".repeat(255),
        &"z".repeat(256),
        &"w".repeat(70_000),
    ]
    .iter()
    .map(|s| Text { s: (*s).to_owned() })
    .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.tree::<Event>("empty_tree", TreeOptions::new())
        .expect("write")
        .finish()
        .expect("write");
    f.rntuple::<Event>("empty_nt", RNTupleOptions::new())
        .expect("write")
        .finish()
        .expect("write");
    let mut t = f.tree::<Text>("texts", TreeOptions::new()).expect("write");
    t.extend(&texts).expect("write");
    t.finish().expect("write");
    let mut nt = f
        .rntuple::<Text>("texts_nt", RNTupleOptions::new())
        .expect("write");
    nt.extend(&texts).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    assert_eq!(file.tree("empty_tree").expect("tree").len(), 0);
    assert_eq!(file.rntuple("empty_nt").expect("nt").len(), 0);
    assert_eq!(
        file.tree("empty_tree")
            .expect("tree")
            .rows::<Event>()
            .expect("rows")
            .count(),
        0
    );
    let back: Vec<Text> = file
        .tree("texts")
        .expect("tree")
        .rows::<Text>()
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(back, texts);
    let back: Vec<Text> = file
        .rntuple("texts_nt")
        .expect("nt")
        .rows::<Text>()
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(back, texts);
}

#[test]
fn reproducible_files_are_byte_identical() {
    let dir = TempDir::new("repro");
    // The same file name in two directories: the name is part of the file.
    let write = |sub: &str| {
        std::fs::create_dir_all(dir.path(sub)).expect("mkdir");
        let path = dir.path(sub).join("same.root");
        let f =
            FileWriter::create(&path, WriteOptions::default().reproducible(true)).expect("open");
        f.put("h", &hist("h", 1.0)).expect("write");
        f.mkdir("d")
            .expect("write")
            .put("n", &Named::new("n", "t"))
            .expect("write");
        let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("write");
        t.extend(events(100)).expect("write");
        t.finish().expect("write");
        let mut nt = f
            .rntuple::<Event>("nt", RNTupleOptions::new())
            .expect("write");
        nt.extend(events(100)).expect("write");
        nt.finish().expect("write");
        f.finish().expect("write");
        std::fs::read(path).expect("read")
    };
    let (a, b) = (write("a"), write("b"));
    assert!(a == b, "two reproducible writes differ");
}

#[test]
fn handles_are_shared_across_threads() {
    let dir = TempDir::new("threads");
    let path = dir.path("threads.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Event>("t", TreeOptions::default().cluster_entries(500))
        .expect("write");
    t.extend(events(5_000)).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let want: Vec<Event> = events(5_000);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|k| {
                let (file, tree) = (file.clone(), tree.clone());
                s.spawn(move || {
                    // Each thread reads a different window, and all of it.
                    let lo = k * 500;
                    let ids: Vec<i32> = tree
                        .column::<i32>("id")
                        .expect("id")
                        .read(lo..lo + 500)
                        .expect("read");
                    let rows: Vec<Event> = file
                        .tree("t")
                        .expect("tree")
                        .rows::<Event>()
                        .expect("rows")
                        .map(|r| r.expect("row"))
                        .collect();
                    (lo, ids, rows)
                })
            })
            .collect();
        for h in handles {
            let (lo, ids, rows) = h.join().expect("thread");
            let lo = i32::try_from(lo).expect("small");
            assert_eq!(ids, (lo..lo + 500).collect::<Vec<_>>());
            assert_eq!(rows, want);
        }
    });
}

#[test]
fn the_writer_refuses_what_it_cannot_write() {
    let dir = TempDir::new("refuse");
    // A refused object leaves the file as it was, and an aborted file is
    // still readable.
    let path = dir.path("refuse.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("ok", &Named::new("ok", "kept")).expect("put");
    let r = f.put("a/", &Named::new("a/", "a path of no name"));
    assert!(r.is_err(), "a key name that ends with a slash");
    f.abort().expect("abort");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.get::<Named>("ok").expect("ok").title(), "kept");

    for bad in ["", "x;1"] {
        let path = dir.path("bad.root");
        let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
        let r = f.put(bad, &Named::new(bad, ""));
        assert!(r.is_err(), "key name {bad:?}");
        f.abort().expect("abort");
    }
    let path = dir.path("twice.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let a = f.tree::<Event>("t", TreeOptions::new());
    let b = f.tree::<Event>("t", TreeOptions::new());
    // Two trees of one name: refused, or two cycles that both read.
    let both = if let (Ok(mut a), Ok(mut b)) = (a, b) {
        a.fill(&events(1)[0]).expect("fill");
        b.fill(&events(1)[0]).expect("fill");
        a.finish().expect("finish");
        b.finish().expect("finish");
        true
    } else {
        false
    };
    if both {
        f.finish().expect("finish");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        assert_eq!(file.keys().filter(|k| k.name() == "t").count(), 2);
    } else {
        f.abort().expect("abort");
    }
}

/// Every handle and value of the API can cross threads; a writer can be
/// moved to one. (An auto trait lost is a breaking change: this keeps it
/// from happening by accident.)
#[test]
fn public_types_are_send_and_sync() {
    fn send_sync<T: Send + Sync + 'static>() {}
    fn send<T: Send + 'static>() {}
    send_sync::<rhizoid_io::Error>();
    send_sync::<rhizoid_io::columnar::Column>();
    send_sync::<rhizoid_io::DynObject>();
    send_sync::<rhizoid_io::Value>();
    send_sync::<rhizoid_io::columnar::Scalars>();
    send_sync::<File>();
    send_sync::<rhizoid_io::Directory>();
    send_sync::<rhizoid_io::Tree>();
    send_sync::<rhizoid_io::RNTuple>();
    send_sync::<rhizoid_io::CheckReport>();
    send_sync::<ReadOptions>();
    send_sync::<Hist1<f64>>();
    send_sync::<Axis>();
    send_sync::<Graph>();
    send_sync::<Named>();
    send::<FileWriter>();
}

/// A file's writers share it: directories, and several trees filled side
/// by side.
#[test]
fn writers_share_their_file() {
    #[derive(Root, Debug, PartialEq)]
    struct A {
        x: i32,
    }
    #[derive(Root, Debug, PartialEq)]
    struct B {
        y: f32,
    }
    let dir = TempDir::new("shared");
    let path = dir.path("shared.root");
    let file = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let sub = file.mkdir("sub").expect("mkdir");
    let mut a = file.tree::<A>("a", TreeOptions::new()).expect("a");
    let mut b = sub.tree::<B>("b", TreeOptions::new()).expect("b");
    for i in 0..3_u8 {
        a.fill(&A { x: i32::from(i) }).expect("fill");
        b.fill(&B { y: f32::from(i) }).expect("fill");
        sub.put(&format!("n{i}"), &Named::new("n", "t"))
            .expect("put");
    }
    assert_eq!((a.len(), b.len()), (3, 3));
    assert!(!a.is_empty());
    a.finish().expect("a");
    b.finish().expect("b");
    file.finish().expect("finish");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.tree("a").expect("a").len(), 3);
    assert_eq!(file.tree("sub/b").expect("b").len(), 3);
    assert!(file.contains("sub/n2") && file.contains("sub") && !file.contains("sub/n3"));
    assert!(file.contains("a;1") && !file.contains("a;2") && !file.contains("nowhere/a"));
    let paths: Vec<String> = file
        .root()
        .walk()
        .map(|d| d.expect("dir").path().to_owned())
        .collect();
    assert_eq!(paths, ["", "sub"]);
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// An object or `RNTuple` envelope as large as the limit is read; one byte
/// larger is refused.
#[test]
fn read_limits_take_what_is_as_large() {
    let dir = TempDir::new("as-large");
    let path = dir.path("big.root");
    let big = Hist1::<f64>::new("big", "", Axis::uniform(10_000, 0.0, 1.0).expect("axis"));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("big", &big).expect("write");
    f.finish().expect("write");
    let len = File::open(&path, ReadOptions::new())
        .expect("open")
        .keys()
        .next()
        .expect("key")
        .object_len();
    let limited = |n: u32| {
        ReadOptions::default().limits(ReadLimits::untrusted().max_object_bytes(u64::from(n)))
    };
    let file = File::open(&path, limited(len)).expect("open");
    assert!(file.get_dyn("big").is_ok());
    let file = File::open(&path, limited(len - 1)).expect("open");
    assert_eq!(kind(file.get_dyn("big")), ErrorKind::LimitExceeded);

    // The largest of this RNTuple's envelopes is its header.
    let path = data("root_ntuple.root");
    let anchor = File::open(&path, ReadOptions::new())
        .expect("open")
        .get_dyn("t")
        .expect("anchor");
    let header = anchor
        .get("fLenHeader")
        .and_then(|v| match v {
            rhizoid_io::Value::U64(n) => u32::try_from(*n).ok(),
            _ => None,
        })
        .expect("fLenHeader");
    assert!(
        File::open(&path, limited(header))
            .expect("open")
            .rntuple("t")
            .is_ok()
    );
    let file = File::open(&path, limited(header - 1)).expect("open");
    assert_eq!(kind(file.rntuple("t")), ErrorKind::LimitExceeded);
}

/// An `RNTuple`'s header stored as it is, and a page in several keys, as
/// large as the limit are read; one byte larger, refused.
#[test]
fn read_limits_take_stored_headers_and_pages_as_large() {
    let dir = TempDir::new("as-large-stored");
    let path = dir.path("nt.root");
    let f = FileWriter::create(
        &path,
        WriteOptions::default().compression(rhizoid_io::Compression::NONE),
    )
    .expect("create");
    let options = RNTupleOptions::new()
        .description("d".repeat(3000))
        .column_names(["x"])
        .page_bytes(4096)
        .max_key_size(1024);
    let mut w = f.rntuple::<(Vec<f32>,)>("nt", options).expect("rntuple");
    w.fill(&(vec![0.5; 1024],)).expect("fill");
    w.finish().expect("finish");
    f.finish().expect("close");
    let size = |name: &str| {
        let anchor = File::open(&path, ReadOptions::new())
            .expect("open")
            .get_dyn("nt")
            .expect("anchor");
        anchor
            .get(name)
            .and_then(|v| match v {
                rhizoid_io::Value::U64(n) => Some(*n),
                _ => None,
            })
            .expect(name)
    };
    let header = size("fLenHeader");
    assert_eq!(size("fNBytesHeader"), header, "stored as it is");
    let limited =
        |n: u64| ReadOptions::default().limits(ReadLimits::untrusted().max_object_bytes(n));
    let file = File::open(&path, limited(header)).expect("open");
    assert!(file.rntuple("nt").is_ok());
    let file = File::open(&path, limited(header - 1)).expect("open");
    let e = file.rntuple("nt").expect_err("over the limit");
    assert_eq!(
        e.to_string(),
        format!("RNTuple metadata of {header} bytes (in key `nt`)")
    );
    // The page of 1024 floats, with its checksum.
    let page = 4096 + 8;
    let file = File::open(&path, limited(page)).expect("open");
    assert_eq!(
        file.rntuple("nt")
            .expect("nt")
            .read("x", ..)
            .expect("x")
            .len(),
        1
    );
    let file = File::open(&path, limited(page - 1)).expect("open");
    let e = file
        .rntuple("nt")
        .expect("nt")
        .read("x", ..)
        .expect_err("over the limit");
    assert_eq!(
        e.to_string(),
        "a page of 4104 bytes (in column `x`, in key `nt`)"
    );
}

/// A source that fails one read, and lists those asked of it.
struct Failing {
    bytes: Vec<u8>,
    fail: Option<core::ops::Range<FileOffset>>,
    asked: std::sync::Arc<std::sync::Mutex<Vec<core::ops::Range<FileOffset>>>>,
}

impl ReadAt for Failing {
    fn len(&self) -> std::io::Result<u64> {
        ReadAt::len(&self.bytes)
    }
    fn read_at(
        &self,
        range: core::ops::Range<FileOffset>,
    ) -> std::io::Result<rhizoid_source::Bytes> {
        if self.fail.as_ref() == Some(&range) {
            return Err(std::io::Error::other("this read fails"));
        }
        self.asked.lock().expect("lock").push(range.clone());
        self.bytes.read_at(range)
    }
}

/// A read that fails is reported as it failed, recovery or not: never as
/// damage the strict reader refuses to recover from.
#[test]
fn failed_reads_are_not_damage() {
    let dir = TempDir::new("failed-reads");
    let path = dir.path("keys.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("n", &Named::new("n", "a title")).expect("write");
    f.finish().expect("write");
    let bytes = std::fs::read(&path).expect("read");
    let source = |fail| Failing {
        bytes: bytes.clone(),
        fail,
        asked: std::sync::Arc::default(),
    };
    let strict = || ReadOptions::default().strictness(Strictness::Strict);
    let all = source(None);
    let asked = std::sync::Arc::clone(&all.asked);
    File::from_source(all, strict()).expect("open");
    let asked = asked.lock().expect("lock").clone();
    assert!(asked.len() > 1);
    for range in asked {
        let e = File::from_source(source(Some(range.clone())), strict()).expect_err("fails");
        assert_ne!(e.kind(), ErrorKind::Strict, "{range:?}: {e}");
    }
}

/// A missing file is missing, whatever its name holds.
#[test]
fn missing_files_named_with_an_object_are_missing() {
    let dir = TempDir::new("missing");
    let target = format!("{}:t", dir.path("none.root").display());
    let e = File::open(&target, ReadOptions::new()).expect_err("missing");
    assert!(!e.to_string().contains("opened by the file"), "{e}");
}

/// Rows of no names need some.
#[test]
fn tuple_rows_need_names() {
    let dir = TempDir::new("tuple-names");
    let path = dir.path("t.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let e = f
        .tree::<(i32, f64)>("t", TreeOptions::new())
        .expect_err("no names");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(e.to_string().contains("column_names"), "{e}");
    let e = f
        .rntuple::<(i32, f64)>("n", RNTupleOptions::new())
        .expect_err("no names");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(e.to_string().contains("column_names"), "{e}");
}

/// A path that ends in `/` names nothing: refused as it is, and no
/// directory is made for it.
#[test]
fn paths_of_no_name_are_refused_whole() {
    let dir = TempDir::new("no-name");
    let path = dir.path("no-name.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let e = f.put("d/", &Named::new("n", "t")).expect_err("no name");
    assert!(e.to_string().contains("`d/`"), "{e}");
    f.mkdir("e").expect("write");
    let e = f.remove("e/").expect_err("no name");
    assert!(e.to_string().contains("`e/`"), "{e}");
    f.finish().expect("write");
    let names: Vec<String> = File::open(&path, ReadOptions::new())
        .expect("open")
        .keys()
        .map(|k| k.name().to_owned())
        .collect();
    assert_eq!(names, ["e"]);
}

/// Where the root directory's record is in a file rhizoid writes: after
/// the key at fBEGIN (100), its name and its title.
fn root_record(bytes: &[u8]) -> usize {
    let key_len = usize::from(u16::from_be_bytes([bytes[114], bytes[115]]));
    let name = 100 + key_len;
    let title = name + 1 + usize::from(bytes[name]);
    title + 1 + usize::from(bytes[title])
}

/// The key at fBEGIN says how long its object is: the name, the title and
/// the directory's record, which is as long whatever the title.
#[test]
fn the_first_key_holds_what_it_says() {
    let dir = TempDir::new("first-key");
    let record = |title: &str| {
        let path = dir.path(&format!("first-{}.root", title.len()));
        let f = FileWriter::create(&path, WriteOptions::new().title(title)).expect("create");
        f.put("n", &Named::new("n", "t")).expect("write");
        f.finish().expect("write");
        let bytes = std::fs::read(&path).expect("read");
        let obj_len = u32::from_be_bytes([bytes[106], bytes[107], bytes[108], bytes[109]]);
        let named =
            root_record(&bytes) - 100 - usize::from(u16::from_be_bytes([bytes[114], bytes[115]]));
        usize::try_from(obj_len).expect("small") - named
    };
    let short = record("t");
    assert!(short > 0);
    assert_eq!(record("a title of some length, longer"), short);
}

/// An update reads the root directory's record where the header says it
/// is, and refuses a file whose record says it is elsewhere.
#[test]
fn records_that_say_they_are_elsewhere_are_not_updated() {
    let dir = TempDir::new("elsewhere-record");
    let path = dir.path("moved.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("n", &Named::new("n", "t")).expect("write");
    f.finish().expect("write");
    let mut bytes = std::fs::read(&path).expect("read");
    let record = root_record(&bytes);
    let large = i16::from_be_bytes([bytes[record], bytes[record + 1]]) > 1000;
    let seek_dir = record + 2 + 4 + 4 + 4 + 4;
    if large {
        bytes[seek_dir..seek_dir + 8].copy_from_slice(&101_u64.to_be_bytes());
    } else {
        bytes[seek_dir..seek_dir + 4].copy_from_slice(&101_u32.to_be_bytes());
    }
    std::fs::write(&path, &bytes).expect("write");
    let e = FileWriter::update(&path, UpdateOptions::new()).expect_err("moved");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("does not say where it is"), "{e}");
}

/// An update writes again the directories it changes, and those above
/// them, and not the others: a directory that holds only another one it
/// does not change keeps its record as it was.
#[test]
fn updates_write_only_the_directories_they_change() {
    let dir = TempDir::new("untouched");
    let path = dir.path("dirs.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("a/n", &Named::new("n", "t")).expect("write");
    f.put("c/d/n", &Named::new("n", "t")).expect("write");
    f.finish().expect("write");
    let records = || {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let top = file.root();
        (top.read_raw("a").expect("a"), top.read_raw("c").expect("c"))
    };
    let (a, c) = records();
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    // `c/d` is opened, and not changed.
    f.mkdir("c/d").expect("update");
    f.put("a/m", &Named::new("m", "t")).expect("update");
    f.finish().expect("update");
    let (a_after, c_after) = records();
    assert_ne!(a_after, a);
    assert_eq!(c_after, c);
}

/// Numbers read as values are counted against the file's limits, as the
/// same numbers in an `RNTuple` are.
#[test]
fn numbers_read_as_values_keep_to_the_limits() {
    #[derive(Root)]
    struct X {
        x: f64,
    }
    let dir = TempDir::new("value-limits");
    let path = dir.path("x.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<X>("t", TreeOptions::new()).expect("write");
    let mut nt = f.rntuple::<X>("nt", RNTupleOptions::new()).expect("write");
    for _ in 0..300_000 {
        t.fill(&X { x: 0.0 }).expect("write");
        nt.fill(&X { x: 0.0 }).expect("write");
    }
    t.finish().expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let tight = ReadOptions::default().limits(ReadLimits::new().max_object_bytes(1 << 18));
    let file = File::open(&path, tight).expect("open");
    let tree = file.tree("t").expect("tree");
    let nt = file.rntuple("nt").expect("nt");
    let tree_read = tree.column::<rhizoid_io::Value>("x").expect("x").read(..);
    let nt_read = nt.column::<rhizoid_io::Value>("x").expect("x").read(..);
    assert_eq!(kind(tree_read), ErrorKind::LimitExceeded);
    assert_eq!(kind(nt_read), ErrorKind::LimitExceeded);
    // A few read.
    assert_eq!(
        tree.column::<rhizoid_io::Value>("x")
            .expect("x")
            .read(0..10)
            .expect("some")
            .len(),
        10
    );
}
