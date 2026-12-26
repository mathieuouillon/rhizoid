//! Files merged, and objects copied from one file to another, without
//! decompressing what they hold. With `RHIZOID_ROOT`, ROOT reads them.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::{Column, Scalars};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    DynObject, ErrorKind, File, FileWriter, MergeOptions, ReadOptions, Repeated, Root,
    UpdateOptions, Value, WriteOptions,
};

#[path = "support/corpus.rs"]
mod corpus;

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "MgHit", version = 1)]
struct Hit {
    id: i32,
    e: [f32; 2],
    #[root(std_string)]
    name: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    #[root(count = "n")]
    pt: Vec<f32>,
    label: String,
    words: Vec<String>,
    hit: Hit,
    hits: Vec<Hit>,
}

#[derive(Root, Default)]
#[root(class = "MgOne", version = 1)]
struct One {
    a: i32,
}

#[derive(Root, Default)]
#[root(class = "MgOne", version = 1)]
struct OtherOne {
    b: f64,
}

fn event(file: usize, i: usize) -> Event {
    let int = |n: usize| i32::try_from(n).expect("small");
    let hit = |k: usize| Hit {
        id: int(k),
        e: [0.5, 1.5],
        name: "h".repeat(k + file),
    };
    Event {
        run: int(file),
        pt: vec![0.25; (i * file) % 5],
        label: "l".repeat(i % 7 + 10 * file),
        words: vec!["w".to_owned(); i % 3],
        hit: hit(i % 4),
        hits: (0..i % 4).map(hit).collect(),
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-merge-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn kind<T>(r: rhizoid_io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

/// What ROOT prints of the file at `path`, if there is a ROOT; it must not
/// complain of more than the dictionaries it has not. The file is closed
/// before ROOT ends.
fn root(path: &Path, body: &str) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!("{{ TFile f(\"{}\"); {body} }}", path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    for line in stderr.lines().filter(|l| !l.contains("no dictionary")) {
        assert!(
            !line.contains("Error") && !line.contains("Warning"),
            "{stderr}"
        );
    }
    Some(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// Files of these many events each; the events of all of them.
fn files(dir: &Dir, sizes: &[usize]) -> (Vec<PathBuf>, Vec<Event>) {
    let mut paths = Vec::new();
    let mut all = Vec::new();
    for (file, &size) in sizes.iter().enumerate() {
        let path = dir.path(&format!("in{file}.root"));
        let events: Vec<Event> = (0..size).map(|i| event(file, i)).collect();
        let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
        let options = TreeOptions::new().cluster_entries(20 + file as u64);
        let mut tree = f.tree::<Event>("t", options).expect("write");
        tree.extend(&events).expect("write");
        tree.finish().expect("write");
        let options = RNTupleOptions::new().cluster_bytes(2000);
        let mut ntuple = f.rntuple::<Event>("d/nt", options).expect("write");
        ntuple.extend(&events).expect("write");
        ntuple.finish().expect("write");
        f.put("d/same", &Named::new("same", "in all"))
            .expect("write");
        f.finish().expect("write");
        paths.push(path);
        all.extend(events);
    }
    (paths, all)
}

fn rows<H>(rows: rhizoid_io::Result<H>) -> Vec<Event>
where
    H: Iterator<Item = rhizoid_io::Result<Event>>,
{
    let rows = rows.expect("rows");
    rows.map(|r| r.expect("a row")).collect()
}

#[test]
fn trees_and_rntuples_become_one() {
    let dir = Dir::new("one");
    let (paths, all) = files(&dir, &[50, 0, 33, 1]);
    let to = dir.path("out.root");
    let len = rhizoid_io::merge(&paths, &to, MergeOptions::new()).expect("merged");
    assert_eq!(len, std::fs::metadata(&to).expect("out").len());
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("t").expect("tree");
    assert_eq!(rows(tree.rows::<Event>()), all);
    let clusters: Vec<u64> = tree.clusters().iter().map(|c| c.end).collect();
    assert_eq!(clusters, [20, 40, 50, 72, 83, 84]);
    let ntuple = file.rntuple("d/nt").expect("rntuple");
    assert_eq!(rows(ntuple.rows::<Event>()), all);
    // Any entry, across the files.
    let some = tree.column::<String>("label").expect("label");
    let wanted: Vec<_> = all[45..60].iter().map(|e| e.label.clone()).collect();
    assert_eq!(some.read(45..60).expect("read"), wanted);
    let ids = ntuple.read("hits._0.id", 48..52).expect("read");
    assert_eq!(ids.len(), 4);
    assert_eq!(file.get::<Named>("d/same").expect("same").title(), "in all");
    assert_eq!(file.keys().count(), 2);

    let body = "auto t = f.Get<TTree>(\"t\"); long n = 0; \
         for (int i = 0; i < t->GetEntries(); ++i) n += t->GetEntry(i); \
         t->Draw(\"run\", \"\", \"goff\"); double s = 0; \
         for (int i = 0; i < t->GetSelectedRows(); ++i) s += t->GetV1()[i]; \
         t->Draw(\"pt\", \"\", \"goff\"); long npt = t->GetSelectedRows(); \
         auto c = t->GetClusterIterator(0); int clusters = 0; \
         while (c() < t->GetEntries()) ++clusters; \
         printf(\"%lld %g %ld %d %g;\", t->GetEntries(), s, npt, clusters, t->GetMaximum(\"n\"));";
    if let Some(out) = root(&to, body) {
        let npt: usize = all.iter().map(|e| e.pt.len()).sum();
        let longest = all.iter().map(|e| e.pt.len()).max().expect("some");
        assert!(out.contains(&format!("84 69 {npt} 6 {longest};")), "{out}");
    }
    // Merged again, and extended.
    let twice = dir.path("twice.root");
    rhizoid_io::merge([&to, &to], &twice, MergeOptions::new()).expect("merged");
    let f = FileWriter::update(&twice, UpdateOptions::new()).expect("extended");
    let extend = rhizoid_io::IfExists::Extend;
    let mut tree = f
        .tree::<Event>("t", TreeOptions::new().if_exists(extend))
        .expect("extended");
    tree.fill(event(9, 1)).expect("extended");
    tree.finish().expect("extended");
    let options = RNTupleOptions::new().if_exists(extend);
    let mut ntuple = f.rntuple::<Event>("d/nt", options).expect("extended");
    ntuple.fill(event(9, 1)).expect("extended");
    ntuple.finish().expect("extended");
    f.finish().expect("extended");
    let file = File::open(&twice, ReadOptions::new()).expect("open");
    let wanted = [all.clone(), all, vec![event(9, 1)]].concat();
    assert_eq!(rows(file.tree("t").expect("tree").rows::<Event>()), wanted);
    let ntuple = file.rntuple("d/nt").expect("rntuple");
    assert_eq!(rows(ntuple.rows::<Event>()), wanted);
}

/// Every column of every tree and `RNTuple` of the fixtures, twice.
#[test]
fn what_others_wrote_is_merged() {
    let dir = Dir::new("others");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let (mut merged, mut columns, mut refused) = (0, 0, Vec::new());
    for entry in std::fs::read_dir(&data).expect("data") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|e| e != "root") {
            continue;
        }
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let to = dir.path("out.root");
        let first = MergeOptions::new().repeated(Repeated::First);
        if let Err(e) = rhizoid_io::merge([&path, &path], &to, first) {
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{}: {e}", path.display());
            refused.push(format!("{}: {e}", path.display()));
            continue;
        }
        merged += 1;
        let out = File::open(&to, ReadOptions::new()).expect("open");
        assert!(out.check().expect("check").is_ok(), "{}", path.display());
        let twice = |read: Column, all: Column, name: &str| {
            let n = read.len();
            assert_eq!(all.len(), 2 * n, "{}: {name}", path.display());
            let text = |c: &Column, i: usize| format!("{:?}", c.get(i));
            for i in 0..n {
                assert_eq!(text(&all, i), text(&read, i), "{name} {i}");
                assert_eq!(text(&all, n + i), text(&read, i), "{name} {i}");
            }
        };
        for key in file.keys() {
            match key.class_name() {
                "TTree" | "TNtuple" => {
                    let a = file.tree(key.name()).expect("tree");
                    let b = out.tree(key.name()).expect("tree");
                    assert_eq!(b.len(), 2 * a.len());
                    for branch in a.readable_branches() {
                        let name = branch.unique_name();
                        let Ok(read) = a.read(name, ..) else { continue };
                        twice(read, b.read(name, ..).expect(name), name);
                        columns += 1;
                    }
                }
                "ROOT::RNTuple" => {
                    let a = file.rntuple(key.name()).expect("rntuple");
                    let b = out.rntuple(key.name()).expect("rntuple");
                    assert_eq!(b.len(), 2 * a.len());
                    for field in a.fields() {
                        let name = field.name();
                        let Ok(read) = a.read(name, ..) else { continue };
                        twice(read, b.read(name, ..).expect(name), name);
                        columns += 1;
                    }
                }
                _ => {}
            }
        }
        let body = "for (auto k : *f.GetListOfKeys()) { auto t = dynamic_cast<TTree*>(f.Get(k->GetName())); \
             if (t) printf(\"%s %lld;\", t->GetName(), t->GetEntries()); }";
        if path.ends_with("root_tree.root") || path.ends_with("uproot_trees.root") {
            assert!(root(&to, body).is_none_or(|out| out.contains(';')));
        }
    }
    assert!(
        merged > 10 && columns > 100,
        "{merged} {columns} {refused:?}"
    );
    // What `hadd` merges is merged: baskets in another file or in a tree's
    // object, blobs in several keys.
    for name in [
        "root_unread_elsewhere.root",
        "root_in_memory.root",
        "root_odd_layout.root",
        "root_ntuple_chunked.root",
        "root_tree_references.root",
        "root_ntuple_extended.root",
    ] {
        assert!(!refused.iter().any(|r| r.contains(name)), "{refused:?}");
    }
}

#[test]
fn what_is_repeated_is_as_asked() {
    let dir = Dir::new("repeated");
    let axis = || Axis::uniform(2, 0.0, 1.0).expect("axis");
    let mut paths = Vec::new();
    for i in 1..=3_u8 {
        let path = dir.path(&format!("h{i}.root"));
        let cells = vec![f64::from(i); 4];
        let h = Hist1::<f64>::new("h", "h", axis());
        let h = h.with_values_flow(cells).expect("cells");
        let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
        f.put("h", &h).expect("write");
        f.finish().expect("write");
        paths.push(path);
    }
    let to = dir.path("out.root");
    assert_eq!(
        kind(rhizoid_io::merge(&paths, &to, MergeOptions::new())),
        ErrorKind::AlreadyExists
    );
    let cells = |name: &str| {
        let h: Hist1<f64> = File::open(&to, ReadOptions::new())
            .expect("open")
            .get(name)
            .expect(name);
        h.values()[0]
    };
    let options = MergeOptions::new().repeated(Repeated::First);
    rhizoid_io::merge(&paths, &to, options).expect("merged");
    assert_eq!(cells("h").to_bits(), 1.0_f64.to_bits());
    let options = MergeOptions::new().repeated(Repeated::Cycles);
    rhizoid_io::merge(&paths, &to, options).expect("merged");
    let all = ["h;1", "h;2", "h;3"].map(cells);
    assert!(
        all.iter()
            .zip([1.0, 2.0, 3.0])
            .all(|(a, b)| a.to_bits() == f64::to_bits(b))
    );
    let body = "printf(\"%g;\", f.Get<TH1D>(\"h;2\")->GetBinContent(1));";
    assert!(root(&to, body).is_none_or(|out| out.contains("2;")));
}

#[test]
fn what_does_not_go_together_is_refused() {
    let dir = Dir::new("refused");
    let path = |name: &str| dir.path(name);
    let to = path("out.root");
    let tree = |name: &str, column: Column| {
        let f = FileWriter::create(path(name), WriteOptions::new()).expect("write");
        f.put_tree("t", [("x", column)], TreeOptions::new())
            .expect("write");
        f.finish().expect("write");
    };
    tree("floats.root", vec![0.5_f32].into());
    tree("doubles.root", vec![0.5_f64].into());
    tree("lists.root", vec![vec![0.5_f32]].into());
    tree("signed.root", vec![-1_i32].into());
    tree("unsigned.root", vec![4_000_000_000_u32].into());
    let f = FileWriter::create(path("two.root"), WriteOptions::new()).expect("write");
    f.put_tree(
        "t",
        [("x", vec![0.5_f32].into()), ("y", vec![1].into())],
        TreeOptions::new(),
    )
    .expect("write");
    f.finish().expect("write");
    let f = FileWriter::create(path("note.root"), WriteOptions::new()).expect("write");
    f.put("t", &Named::new("t", "")).expect("write");
    f.finish().expect("write");
    for (other, wanted) in [
        ("doubles.root", ErrorKind::InvalidInput),
        ("lists.root", ErrorKind::InvalidInput),
        ("two.root", ErrorKind::InvalidInput),
        ("note.root", ErrorKind::ClassMismatch),
    ] {
        let merged =
            rhizoid_io::merge([path("floats.root"), path(other)], &to, MergeOptions::new());
        let e = merged.expect_err(other);
        assert_eq!(e.kind(), wanted, "{e}");
        assert!(e.to_string().contains(other), "{e}");
    }
    // Of one leaf class, in one order and in the other.
    for (first, second, here, before) in [
        ("signed.root", "unsigned.root", 1, 0),
        ("unsigned.root", "signed.root", 0, 1),
    ] {
        let merged = rhizoid_io::merge([path(first), path(second)], &to, MergeOptions::new());
        let e = merged.expect_err("an int and an unsigned int");
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
        let said = format!(
            "`x` (TLeafI) has the `fIsUnsigned` `{here}` here, and `{before}` in the files before"
        );
        assert!(e.to_string().contains(&said), "{e}");
    }
    let twice = rhizoid_io::merge(["unsigned.root"; 2].map(path), &to, MergeOptions::new());
    twice.expect("the same type");
    for (name, column) in [
        ("a.root", Column::from(vec![1_i32])),
        ("b.root", vec![1.5_f64].into()),
    ] {
        let f = FileWriter::create(path(name), WriteOptions::new()).expect("write");
        f.put_rntuple("nt", [("x", column)], RNTupleOptions::new())
            .expect("write");
        f.finish().expect("write");
    }
    let merged = rhizoid_io::merge([path("a.root"), path("b.root")], &to, MergeOptions::new());
    assert_eq!(kind(merged), ErrorKind::InvalidInput);
    // One class version, two descriptions.
    let f = FileWriter::create(path("one.root"), WriteOptions::new()).expect("write");
    f.put("one", &One::default()).expect("write");
    f.finish().expect("write");
    let f = FileWriter::create(path("other.root"), WriteOptions::new()).expect("write");
    f.put("other", &OtherOne::default()).expect("write");
    f.finish().expect("write");
    let merged = rhizoid_io::merge(
        [path("one.root"), path("other.root")],
        &to,
        MergeOptions::new(),
    );
    assert_eq!(kind(merged), ErrorKind::Unsupported);
    let none: [PathBuf; 0] = [];
    assert_eq!(
        kind(rhizoid_io::merge(none, &to, MergeOptions::new())),
        ErrorKind::InvalidInput
    );
    let itself = rhizoid_io::merge([path("a.root")], path("a.root"), MergeOptions::new());
    assert_eq!(kind(itself), ErrorKind::InvalidInput);
}

/// A file of a directory that is in itself, as no writer makes.
#[test]
fn directories_in_themselves_are_refused() {
    let dir = Dir::new("loop");
    let (from, to) = (dir.path("in.root"), dir.path("out.root"));
    let f = FileWriter::create(&from, WriteOptions::new()).expect("write");
    f.mkdir("sub").map(drop).expect("write");
    f.finish().expect("write");
    let mut bytes = std::fs::read(&from).expect("read");
    // Directory records: a version (5), two dates, the sizes of the keys and
    // of the name, and where the directory, its parent and its keys are.
    let begin = 100_i32.to_be_bytes();
    let records: Vec<usize> = (0..bytes.len() - 30)
        .filter(|&at| {
            let parent = &bytes[at + 22..at + 26];
            bytes[at..at + 2] == [0, 5] && (parent == begin || bytes[at + 18..at + 22] == begin)
        })
        .collect();
    assert_eq!(records.len(), 2, "{records:?}");
    let (root, sub) = (records[0], records[1]);
    for (field, len) in [(10, 4), (26, 4)] {
        bytes.copy_within(root + field..root + field + len, sub + field);
    }
    std::fs::write(&from, &bytes).expect("write");
    let merged = rhizoid_io::merge([&from], &to, MergeOptions::new());
    let e = merged.expect_err("a directory in itself");
    assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
}

#[test]
fn objects_are_copied() {
    let dir = Dir::new("copy");
    let (paths, all) = files(&dir, &[40]);
    let from = File::open(&paths[0], ReadOptions::new()).expect("open");
    let to = dir.path("out.root");
    let zstd = WriteOptions::new().compression(rhizoid_io::Compression::NONE);
    let f = FileWriter::create(&to, zstd).expect("create");
    f.put("kept", &Named::new("kept", "")).expect("copied");
    f.copy_from(&from, "t").expect("copied");
    f.mkdir("sub")
        .expect("copied")
        .copy_from(&from, "d/nt;1")
        .expect("copied");
    f.copy_from(&from, "d").expect("copied");
    for (path, wanted) in [
        ("t", ErrorKind::AlreadyExists),
        ("d", ErrorKind::AlreadyExists),
        ("none", ErrorKind::NotFound),
        ("d/nt;7", ErrorKind::NotFound),
        ("none/t", ErrorKind::NotFound),
    ] {
        assert_eq!(kind(f.copy_from(&from, path)), wanted, "{path}");
    }
    f.finish().expect("copied");
    let check = |copied: &[&str]| {
        let file = File::open(&to, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        assert_eq!(rows(file.tree("t").expect("tree").rows::<Event>()), all);
        for path in copied {
            let ntuple = file.rntuple(path).expect(path);
            assert_eq!(rows(ntuple.rows::<Event>()), all);
        }
        assert_eq!(file.get::<Named>("d/same").expect("same").title(), "in all");
        // As it was compressed, in a file that is not.
        let disk = |f: &File| f.tree("t").expect("tree").branches()[0].compressed_bytes();
        assert_eq!(disk(&file), disk(&from));
    };
    check(&["sub/nt", "d/nt"]);
    // Into a file that is there.
    let f = FileWriter::update(&to, UpdateOptions::new()).expect("update");
    f.mkdir("later")
        .expect("update")
        .copy_from(&from, "d/nt")
        .expect("update");
    f.finish().expect("update");
    check(&["sub/nt", "d/nt", "later/nt"]);
    let body = "auto t = f.Get<TTree>(\"t\"); for (int i = 0; i < t->GetEntries(); ++i) t->GetEntry(i); \
         printf(\"%lld;\", t->GetEntries());";
    assert!(root(&to, body).is_none_or(|out| out.contains("40;")));
}

/// A tree copied from a later cycle of its name is the first of its name
/// where it goes (`tests/data/root_cycles.root` has `t;1` and `t;2`).
#[test]
fn a_copy_is_the_first_cycle() {
    let dir = Dir::new("cycle");
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_cycles.root");
    let from = File::open(from, ReadOptions::new()).expect("open");
    let to = dir.path("out.root");
    let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
    f.copy_from(&from, "t;2").expect("copy");
    f.finish().expect("copy");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    let keys: Vec<(String, u16)> = file
        .keys()
        .map(|k| (k.name().to_owned(), k.cycle()))
        .collect();
    assert_eq!(keys, [("t".to_owned(), 1)]);
    assert_eq!(
        file.tree("t").expect("tree").len(),
        from.tree("t;2").expect("tree").len()
    );
}

/// So is an `RNTuple`: one extended by an update is the second cycle of
/// its name, and its copy the first.
#[test]
fn a_copy_of_an_rntuple_is_the_first_cycle() {
    let dir = Dir::new("ntuple-cycle");
    let from = dir.path("from.root");
    let f = FileWriter::create(&from, WriteOptions::new()).expect("create");
    let mut nt = f
        .rntuple::<Event>("nt", RNTupleOptions::new())
        .expect("create");
    nt.extend((0..5).map(|i| event(0, i))).expect("create");
    nt.finish().expect("create");
    f.finish().expect("create");
    let f = FileWriter::update(&from, UpdateOptions::new()).expect("extend");
    let extend = RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend);
    let mut nt = f.rntuple::<Event>("nt", extend).expect("extend");
    nt.extend((5..8).map(|i| event(0, i))).expect("extend");
    nt.finish().expect("extend");
    f.finish().expect("extend");
    let from = File::open(&from, ReadOptions::new()).expect("open");
    let cycles: Vec<u16> = from.keys().map(|k| k.cycle()).collect();
    assert_eq!(cycles, [2]);

    let to = dir.path("out.root");
    let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
    f.copy_from(&from, "nt").expect("copy");
    f.finish().expect("copy");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    let keys: Vec<(String, u16)> = file
        .keys()
        .map(|k| (k.name().to_owned(), k.cycle()))
        .collect();
    assert_eq!(keys, [("nt".to_owned(), 1)]);
    let ntuple = file.rntuple("nt").expect("rntuple");
    let all: Vec<Event> = (0..8).map(|i| event(0, i)).collect();
    assert_eq!(rows(ntuple.rows::<Event>()), all);
}

/// What ROOT reads of a file, a line per tree and `RNTuple` (the last
/// cycle of each key): its entries, then, for each leaf of numbers, how
/// many values it has and their sum; for an `RNTuple`, every entry read,
/// and the same of its fields of numbers and of lists of floats.
/// `None` without `RHIZOID_ROOT`.
fn root_sums(dir: &Dir, path: &Path) -> Option<Vec<String>> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let script = dir.path("root_sums.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <RVersion.h>
#include <TFile.h>
#include <TKey.h>
#include <TLeaf.h>
#include <TTree.h>
#include <cstdio>
#include <string>
#include <vector>
// ROOT 6.34 has the RNTuple classes in ROOT::Experimental, later versions
// in ROOT.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void root_sums(const char *p) {
  TFile f(p);
  TIter keys(f.GetListOfKeys());
  TKey *key;
  while ((key = (TKey *)keys())) {
    if (key->GetCycle() != f.GetKey(key->GetName())->GetCycle()) continue;
    if (std::string(key->GetClassName()) == "ROOT::RNTuple") {
      auto r = RNT::RNTupleReader::Open(key->GetName(), p);
      printf("SUMS %s %llu", key->GetName(), (unsigned long long)r->GetNEntries());
      for (unsigned long long i = 0; i < r->GetNEntries(); ++i) r->LoadEntry(i);
      // The fields of numbers and of lists of floats, as `Draw` sums a tree's.
      const auto &d = r->GetDescriptor();
      for (const auto &field : d.GetTopLevelFields()) {
        std::string name = field.GetFieldName(), type = field.GetTypeName();
        long n = 0;
        double s = 0;
        if (type == "std::int32_t") {
          auto v = r->GetView<int>(name);
          for (unsigned long long i = 0; i < r->GetNEntries(); ++i) { s += v(i); ++n; }
        } else if (type == "float") {
          auto v = r->GetView<float>(name);
          for (unsigned long long i = 0; i < r->GetNEntries(); ++i) { s += v(i); ++n; }
        } else if (type == "std::vector<float>") {
          auto v = r->GetView<std::vector<float>>(name);
          for (unsigned long long i = 0; i < r->GetNEntries(); ++i)
            for (float x : v(i)) { s += x; ++n; }
        } else {
          continue;
        }
        printf(" %s %ld %.17g", name.c_str(), n, s);
      }
      printf("\n");
      continue;
    }
    TTree *t = dynamic_cast<TTree *>(key->ReadObj());
    if (!t) continue;
    printf("SUMS %s %lld", t->GetName(), t->GetEntries());
    TIter leaves(t->GetListOfLeaves());
    TLeaf *l;
    while ((l = (TLeaf *)leaves())) {
      if (l->InheritsFrom("TLeafC") || l->InheritsFrom("TLeafElement")) continue;
      t->Draw(l->GetFullName(), "", "goff");
      double s = 0;
      for (Long64_t i = 0; i < t->GetSelectedRows(); ++i) s += t->GetV1()[i];
      printf(" %s %lld %.17g", l->GetName(), t->GetSelectedRows(), s);
    }
    printf("\n");
  }
}
"#,
    )
    .expect("macro");
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert!(
        !stderr.contains("Error") && !stderr.contains("Warning"),
        "{}: {stderr}",
        path.display()
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    Some(
        stdout
            .lines()
            .filter_map(|l| l.strip_prefix("SUMS "))
            .map(str::to_owned)
            .collect(),
    )
}

/// Checks that ROOT reads in `merged` what it reads in `alone`, `times`
/// over: as many entries and values, and sums as large; but in the trees
/// named `skip`.
fn root_reads_times(dir: &Dir, (alone, merged): (&Path, &Path), times: u32, skip: &[&str]) {
    let (Some(alone), Some(merged)) = (root_sums(dir, alone), root_sums(dir, merged)) else {
        return;
    };
    assert_eq!(alone.len(), merged.len(), "{alone:?} {merged:?}");
    for (a, m) in alone.iter().zip(&merged) {
        let (a, m): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), m.split(' ').collect());
        assert_eq!(a.len(), m.len(), "{a:?} {m:?}");
        assert_eq!(a[0], m[0]);
        if skip.contains(&a[0]) {
            continue;
        }
        let count = |s: &str| s.parse::<u64>().expect("a count");
        assert_eq!(count(a[1]) * u64::from(times), count(m[1]), "{a:?} {m:?}");
        for (a, m) in a[2..].chunks(3).zip(m[2..].chunks(3)) {
            assert_eq!(a[0], m[0]);
            assert_eq!(count(a[1]) * u64::from(times), count(m[1]), "{a:?} {m:?}");
            let sum = |s: &str| s.parse::<f64>().expect("a sum");
            let (want, got) = (sum(a[2]) * f64::from(times), sum(m[2]));
            assert!(
                (want - got).abs() <= 1e-9 * want.abs().max(1.0),
                "{a:?} {m:?}"
            );
        }
    }
}

/// What ROOT's `hadd` merges and rhizoid once refused: a branch whose
/// baskets are in another file (`TBranch::SetFile`), trees saved with
/// baskets in their objects, and `RNTuple` blobs in several keys. The
/// merged file holds all of it: in a directory of its own, rhizoid reads
/// every value twice, no branch names another file, and ROOT reads what it
/// reads of each fixture, twice.
#[test]
fn what_hadd_merges_is_merged() {
    let dir = Dir::new("hadd");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    for name in [
        "root_unread_elsewhere.root",
        "root_in_memory.root",
        "root_odd_layout.root",
        "root_ntuple_chunked.root",
    ] {
        // Of the trees whose offsets are made from counts, ROOT reads some
        // `y` of the fixture itself as other values than were written (see
        // `offsets_from_counts` in `tests/odd.rs`), which depend on where
        // baskets end: their values are compared by rhizoid only.
        let skip: &[&str] = if name == "root_odd_layout.root" {
            &["features"]
        } else {
            &[]
        };
        let from = data.join(name);
        let to = dir.path(name);
        rhizoid_io::merge([&from, &from], &to, MergeOptions::new()).expect(name);
        let (alone, merged) = (
            File::open(&from, ReadOptions::new()).expect("open"),
            File::open(&to, ReadOptions::new()).expect("open"),
        );
        assert!(merged.check().expect("check").is_ok(), "{name}");
        for key in alone.keys() {
            if let Ok(tree) = alone.tree(key.name()) {
                let all = merged.tree(key.name()).expect("tree");
                assert_eq!(all.len(), 2 * tree.len(), "{name}");
                for branch in tree.readable_branches() {
                    let b = branch.unique_name();
                    let (one, two) = (tree.read(b, ..).expect(b), all.read(b, ..).expect(b));
                    let n = one.len();
                    for i in 0..2 * n {
                        let (x, y) = (format!("{:?}", two.get(i)), format!("{:?}", one.get(i % n)));
                        assert_eq!(x, y, "{name} {b} {i}");
                    }
                }
                let object = merged.get_dyn(key.name()).expect("tree object");
                let text = format!("{object:?}");
                assert!(
                    !text.contains("_baskets.root"),
                    "{name}: another file is named"
                );
            }
        }
        root_reads_times(&dir, (&from, &to), 2, skip);
        // With a file whose baskets are all ordinary ones, in either order.
        for (order, out) in [([&from, &to], "ft"), ([&to, &from], "tf")] {
            let thrice = dir.path(&format!("{out}_{name}"));
            rhizoid_io::merge(order, &thrice, MergeOptions::new()).expect(name);
            let file = File::open(&thrice, ReadOptions::new()).expect("open");
            assert!(file.check().expect("check").is_ok(), "{name}");
            for key in alone.keys() {
                if let Ok(tree) = alone.tree(key.name()) {
                    let all = file.tree(key.name()).expect("tree");
                    assert_eq!(all.len(), 3 * tree.len(), "{name}");
                    for branch in tree.readable_branches() {
                        let b = branch.unique_name();
                        let (one, three) = (tree.read(b, ..).expect(b), all.read(b, ..).expect(b));
                        let n = one.len();
                        for i in 0..3 * n {
                            let (x, y) = (
                                format!("{:?}", three.get(i)),
                                format!("{:?}", one.get(i % n)),
                            );
                            assert_eq!(x, y, "{name} {b} {i}");
                        }
                    }
                }
            }
            root_reads_times(&dir, (&from, &thrice), 3, skip);
        }
    }
}

/// An `RNTuple` ROOT wrote on macOS merges with one of rhizoid's, in either
/// order: ROOT describes its anchor with `unsigned long long` members there,
/// and with `unsigned long` on Linux, which rhizoid writes. The merged file
/// has one description, and ROOT reads it.
#[test]
fn rntuples_of_macos_and_linux_merge() {
    let dir = Dir::new("platforms");
    let ours = dir.path("ours.root");
    let f = FileWriter::create(&ours, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new().column_names(["x"]);
    let mut w = f.rntuple::<(i32,)>("t", options).expect("write");
    w.extend([(1,), (2,)].iter()).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let theirs = data("root_ntuple_empty.root");
    let anchors = |path: &Path| -> Vec<u32> {
        let file = File::open(path, ReadOptions::new()).expect("open");
        let infos = file.streamer_infos().expect("descriptions");
        let anchors = infos.iter().filter(|i| i.class_name() == "ROOT::RNTuple");
        anchors
            .map(rhizoid_io::streamer::StreamerInfo::checksum)
            .collect()
    };
    let (macos, linux) = (vec![0x4ba2_1bf5], vec![0x28e6_32ec]);
    assert_eq!((anchors(&theirs), anchors(&ours)), (macos, linux));
    for (name, from) in [("a.root", [&theirs, &ours]), ("b.root", [&ours, &theirs])] {
        let to = dir.path(name);
        rhizoid_io::merge(from, &to, MergeOptions::new()).expect(name);
        assert_eq!(anchors(&to), anchors(from[0]), "{name}");
        let file = File::open(&to, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok(), "{name}");
        let nt = file.rntuple("t").expect("t");
        let x = nt.column::<i32>("x").expect("x");
        assert_eq!(x.read(..).expect("x"), [1, 2], "{name}");
        if let Some(sums) = root_sums(&dir, &to) {
            assert_eq!(sums, ["t 2 x 2 3"], "{name}");
        }
    }
}

/// `RNTuple`s whose blobs are in keys of other sizes merge, in either
/// order, into keys of ROOT's default size, as `hadd` writes them: a blob
/// that was in several keys is in one.
#[test]
fn rntuples_of_other_keys_merge() {
    let dir = Dir::new("keys");
    let rows: Vec<(i32, Vec<f32>)> = (0..6)
        .map(|e| {
            (
                e,
                (0..1000)
                    .map(|k| f32::from(u16::try_from(e * k % 997).expect("small")))
                    .collect(),
            )
        })
        .collect();
    let write = |name: &str, max_key: u64| {
        let path = dir.path(name);
        let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
        let options = RNTupleOptions::new()
            .column_names(["n", "x"])
            .compression(rhizoid_io::Compression::NONE)
            .page_bytes(4096)
            .max_key_size(max_key);
        let mut w = f.rntuple::<(i32, Vec<f32>)>("nt", options).expect("write");
        w.extend(&rows).expect("write");
        w.finish().expect("write");
        f.finish().expect("write");
        path
    };
    let (small, large) = (write("small.root", 1024), write("large.root", 1 << 30));
    for (order, name) in [([&small, &large], "sl.root"), ([&large, &small], "ls.root")] {
        let to = dir.path(name);
        rhizoid_io::merge(order, &to, MergeOptions::new()).expect("merged");
        let file = File::open(&to, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok(), "{name}");
        let read: Vec<(i32, Vec<f32>)> = file
            .rntuple("nt")
            .expect("nt")
            .rows_of::<(i32, Vec<f32>)>(["n", "x"])
            .expect("rows")
            .map(Result::unwrap)
            .collect();
        assert_eq!(read, [rows.clone(), rows.clone()].concat(), "{name}");
        assert_eq!(max_key_size(&file), Some(1 << 30), "{name}");
        root_reads_times(&dir, (&small, &to), 2, &[]);
    }
    // A compacted file keeps its own size of keys.
    let compacted = dir.path("compacted.root");
    rhizoid_io::compact(&small, &compacted, rhizoid_io::CompactOptions::new()).expect("compacted");
    assert_eq!(
        max_key_size(&File::open(&compacted, ReadOptions::new()).expect("open")),
        Some(1024)
    );
    root_reads_times(&dir, (&small, &compacted), 1, &[]);
}

/// The largest key an `RNTuple` `nt`'s anchor allows.
fn max_key_size(file: &File) -> Option<u64> {
    let anchor = file.get_dyn("nt").expect("anchor");
    match anchor.get("fMaxKeySize")? {
        Value::U64(n) => Some(*n),
        _ => None,
    }
}

/// Trees of ROOT 3's layout, as Geant4's g4tools writes them (counts in
/// doubles, basket places in 32 bits, an empty basket in the tree's
/// object), merge, and keep that layout (scikit-hep-testdata's files, in
/// `RHIZOID_CORPUS`, else skipped, unless `RHIZOID_CORPUS_REQUIRED` is set). ROOT's `hadd`
/// merges them too.
#[test]
fn trees_of_g4tools_merge() {
    let dir = Dir::new("g4tools");
    for name in ["uproot-issue-250.root", "uproot-from-geant4.root"] {
        let Some(from) = corpus::file(name, &[]) else {
            continue;
        };
        let (merged_to, compacted_to) = (dir.path(name), dir.path(&format!("c_{name}")));
        rhizoid_io::merge([&from, &from], &merged_to, MergeOptions::new()).expect(name);
        rhizoid_io::compact(&from, &compacted_to, rhizoid_io::CompactOptions::new()).expect(name);
        let alone = File::open(&from, ReadOptions::new()).expect("open");
        for (to, times) in [(&merged_to, 2_usize), (&compacted_to, 1)] {
            let out = File::open(to, ReadOptions::new()).expect("open");
            assert!(out.check().expect("check").is_ok(), "{name}");
            for key in alone.keys().filter(|k| k.class_name() == "TTree") {
                let (tree, all) = (
                    alone.tree(key.name()).expect("tree"),
                    out.tree(key.name()).expect("tree"),
                );
                assert_eq!(
                    usize::try_from(all.len()).expect("small"),
                    times * usize::try_from(tree.len()).expect("small"),
                    "{name}"
                );
                for branch in tree.readable_branches() {
                    let b = branch.unique_name();
                    let (one, read) = (tree.read(b, ..).expect(b), all.read(b, ..).expect(b));
                    let n = one.len();
                    assert_eq!(read.len(), times * n, "{b}");
                    for i in 0..times * n {
                        let (x, y) = (
                            format!("{:?}", read.get(i)),
                            format!("{:?}", one.get(i % n)),
                        );
                        assert_eq!(x, y, "{name} {b} {i}");
                    }
                }
                // The layout is kept: counts in doubles, tables in 32 bits.
                let object = out.get_dyn(key.name()).expect("tree object");
                assert!(
                    matches!(object.get("fEntries"), Some(Value::F64(_))),
                    "{name}"
                );
                let mut tables = 0;
                in_32_bits(&object, &mut tables);
                assert!(tables > 0, "{name}");
            }
            root_reads_times(&dir, (&from, to), u32::try_from(times).expect("small"), &[]);
        }
    }
}

/// Checks that the branches under `o` keep their basket tables in 32
/// bits, counting them in `tables`.
fn in_32_bits(o: &DynObject, tables: &mut usize) {
    let branches = o
        .get("fBranches")
        .and_then(Value::as_object)
        .and_then(|a| a.get("fObjects"))
        .and_then(Value::as_list)
        .unwrap_or_default();
    for branch in branches.iter().filter_map(Value::as_object) {
        for member in ["fBasketSeek", "fBasketEntry"] {
            assert!(
                matches!(branch.get(member), Some(Value::Array(Scalars::I32(_)))),
                "{member}: {:?}",
                branch.get(member)
            );
        }
        *tables += 1;
        in_32_bits(branch, tables);
    }
}

/// The fixtures of `tests/cross/root_branch_ref.C`, `root_short_branch.C`
/// and `root_ntuple_extended.C`.
fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// What ROOT finds, of each entry of tree `t` of the file at `path`, by
/// following the reference `to_named` alone (`TBranchRef::Notify` reads the
/// branch the table names): the name of the object, or `-`. Entries last
/// first, so that no object read before is found instead.
fn root_follows(dir: &Dir, path: &Path) -> Option<Vec<String>> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let script = dir.path("follow.C");
    std::fs::write(
        &script,
        r#"void follow(const char *path) {
   TFile *f = TFile::Open(path);
   TTree *t = (TTree *)f->Get("t");
   TRef *to = 0;
   t->SetBranchAddress("to_named", &to);
   for (Long64_t e = t->GetEntries() - 1; e >= 0; --e) {
      t->GetBranch("to_named")->GetEntry(e);
      TObject *o = to->GetObject();
      printf("LINE %lld %s\n", e, o ? o->GetName() : "-");
   }
}
"#,
    )
    .expect("script");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines: Vec<(u64, String)> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("LINE "))
        .filter_map(|l| {
            let (e, name) = l.split_once(' ')?;
            Some((e.parse().ok()?, name.to_owned()))
        })
        .collect();
    lines.sort();
    Some(lines.into_iter().map(|(_, name)| name).collect())
}

/// The names `root_branch_ref.C` gives the objects of tag `tag`, of `n`
/// entries.
fn named(tag: u32, n: u32) -> Vec<String> {
    (0..n).map(|e| format!("named {tag}:{e}")).collect()
}

/// A tree with a table of references (`TBranchRef`) merges as `hadd` merges
/// it: the table's baskets with the others, and the processes of each file
/// (`TProcessID`s) after those of the files before. ROOT follows every
/// reference of the merged tree, of a file's baskets in another file too.
/// A tree without a table after one with merges; not the other way round.
#[test]
fn trees_with_tables_of_references_merge() {
    let dir = Dir::new("table");
    let (one, other, elsewhere) = (
        data("root_branch_ref.root"),
        data("root_branch_ref_other.root"),
        data("root_branch_ref_elsewhere.root"),
    );
    // Of two processes: each file's is written, numbered after those of
    // the files before.
    let to = dir.path("refs.root");
    rhizoid_io::merge([&one, &other], &to, MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    assert_eq!(file.tree("t").expect("tree").len(), 6);
    let keys: Vec<String> = file
        .keys()
        .map(|k| format!("{} {} {}", k.class_name(), k.name(), k.title()))
        .collect();
    let title = |path: &Path| {
        let file = File::open(path, ReadOptions::new()).expect("open");
        let key = file
            .keys()
            .find(|k| k.name() == "ProcessID0")
            .expect("process");
        key.title().to_owned()
    };
    let (a, b) = (title(&one), title(&other));
    assert_ne!(a, b);
    assert_eq!(
        keys,
        [
            format!("TProcessID ProcessID0 {a}"),
            format!("TProcessID ProcessID1 {b}"),
            "TTree t ".to_owned()
        ]
    );
    let mut want = named(1, 3);
    want.extend(named(4, 3));
    if let Some(found) = root_follows(&dir, &to) {
        assert_eq!(found, want);
    }

    // Of a file whose baskets are in another, and whose table's basket is
    // in the tree's object, twice.
    let to = dir.path("twice.root");
    rhizoid_io::merge([&elsewhere, &elsewhere], &to, MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("t").expect("tree");
    let es = tree.column::<i32>("e").expect("e").read(..).expect("e");
    assert_eq!(es, (0..400).chain(0..400).collect::<Vec<_>>());
    // Each tree brings its file's process, as ROOT's `hadd` writes it:
    // again, of the same file.
    let keys: Vec<String> = file
        .keys()
        .map(|k| format!("{} {}", k.class_name(), k.name()))
        .collect();
    assert_eq!(
        keys,
        ["TProcessID ProcessID0", "TProcessID ProcessID1", "TTree t"]
    );
    let mut want = named(2, 400);
    want.extend(named(2, 400));
    if let Some(found) = root_follows(&dir, &to) {
        assert_eq!(found, want);
    }

    // Compacted, the tree holds the baskets it kept in another file, and
    // ROOT follows its references.
    let to = dir.path("compacted.root");
    rhizoid_io::compact(&elsewhere, &to, rhizoid_io::CompactOptions::new()).expect("compact");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    // It reads with no other file allowed, its process kept.
    let es = file
        .tree("t")
        .expect("tree")
        .column::<i32>("e")
        .expect("e")
        .read(..);
    assert_eq!(es.expect("e"), (0..400).collect::<Vec<_>>());
    assert!(file.keys().any(|k| k.class_name() == "TProcessID"));
    if let Some(found) = root_follows(&dir, &to) {
        assert_eq!(found, named(2, 400));
    }
}

/// A tree without a table of references may follow trees with one; one
/// with a table may not follow one without.
#[test]
fn trees_without_tables_follow_those_with() {
    let dir = Dir::new("table_none");
    let (one, other, none) = (
        data("root_branch_ref.root"),
        data("root_branch_ref_other.root"),
        data("root_branch_ref_none.root"),
    );
    // Without a table after: those references, as in their file, name no
    // branch.
    let to = dir.path("then_none.root");
    rhizoid_io::merge([&one, &none], &to, MergeOptions::new()).expect("merge");
    let mut want = named(1, 3);
    want.extend(["-"; 3].map(str::to_owned));
    if let Some(found) = root_follows(&dir, &to) {
        assert_eq!(found, want);
    }
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    assert_eq!(file.tree("t").expect("tree").len(), 6);
    // More without one: the table, short, takes no entries from them.
    let to = dir.path("then_nones.root");
    rhizoid_io::merge([&one, &none, &none], &to, MergeOptions::new()).expect("merge");
    want.extend(["-"; 3].map(str::to_owned));
    if let Some(found) = root_follows(&dir, &to) {
        assert_eq!(found, want);
    }
    // One with a table after: ROOT would look its references up in the
    // table's basket of the files before.
    let e = rhizoid_io::merge(
        [&one, &none, &other],
        dir.path("then_one.root"),
        MergeOptions::new(),
    )
    .expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        format!(
            "the tree's table of references (`TBranchRef`) holds 3 entries of the 6 in the \
             files before, some of whose trees have none, and this file's tree has one: ROOT \
             would look up the references of this file's entries from the table's basket \
             that starts before them (ROOT's `hadd` merges them so). Merge the files whose \
             trees have no table last (in key `t`, in file `{}`)",
            other.display()
        )
    );
    let e = rhizoid_io::merge(
        [&none, &one],
        dir.path("none_first.root"),
        MergeOptions::new(),
    )
    .expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        format!(
            "the tree has a table of references (`TBranchRef`, made by `TTree::BranchRef`) \
             here and none in the files before: ROOT's `hadd` starts the table at this \
             file's first entry, and ROOT then finds it for no entry, of this file or of \
             the others. Merge the files whose trees have one first (in key `t`, in file `{}`)",
            one.display()
        )
    );
}

/// What ROOT reads of branch `b` of tree `t`, entry by entry: its value,
/// or `-` where it has none.
fn root_reads_b(path: &Path) -> Option<Vec<String>> {
    let out = root(
        path,
        "TTree *t = f.Get<TTree>(\"t\"); int b = 0; t->SetBranchAddress(\"b\", &b); \
         for (Long64_t e = 0; e < t->GetEntries(); ++e) { \
           if (t->GetBranch(\"b\")->GetEntry(e) > 0) printf(\"LINE %d\\n\", b); \
           else printf(\"LINE -\\n\"); }",
    )?;
    Some(
        out.lines()
            .filter_map(|l| l.strip_prefix("LINE "))
            .map(str::to_owned)
            .collect(),
    )
}

/// A branch with fewer entries than its tree (filled alone) is compacted,
/// and merged when no file after it adds entries, as `hadd` writes it: its
/// entries are the tree's first, the others have none. Merged before
/// another file, `hadd` would make ROOT read values past its last basket's:
/// that is refused, saying so.
#[test]
fn branches_with_fewer_entries_merge_last() {
    let dir = Dir::new("short");
    let (short, full) = (
        data("root_short_branch.root"),
        data("root_short_branch_full.root"),
    );
    let b_of = |first: i32, n: i32| (0..n).map(move |e| (-(first + e)).to_string());
    let none = |n: usize| std::iter::repeat_n("-".to_owned(), n);

    // Compacted: the baskets it keeps in another file are copied in.
    let to = dir.path("compacted.root");
    rhizoid_io::compact(&short, &to, rhizoid_io::CompactOptions::new()).expect("compact");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.len(), 400);
    let b = tree.column::<i32>("b").expect("b").read(..300).expect("b");
    assert_eq!(b, (0..300).map(|e| -(100 + e)).collect::<Vec<_>>());
    let want: Vec<String> = b_of(100, 300).chain(none(100)).collect();
    if let Some(found) = root_reads_b(&to) {
        assert_eq!(found, want);
    }

    // Last: merged.
    let to = dir.path("last.root");
    rhizoid_io::merge([&full, &short], &to, MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.len(), 403);
    let a = tree.column::<i32>("a").expect("a").read(..).expect("a");
    let want_a: Vec<i32> = (900..903).chain(100..500).collect();
    assert_eq!(a, want_a);
    let b = tree.column::<i32>("b").expect("b").read(..303).expect("b");
    let want_b: Vec<i32> = (900..903).chain(100..400).map(|v| -v).collect();
    assert_eq!(b, want_b);
    let want: Vec<String> = b_of(900, 3)
        .chain(b_of(100, 300))
        .chain(none(100))
        .collect();
    if let Some(found) = root_reads_b(&to) {
        assert_eq!(found, want);
    }

    // Before another: refused.
    for (second, name) in [(&full, "full"), (&short, "short")] {
        let e = rhizoid_io::merge(
            [&short, second],
            dir.path(&format!("{name}.root")),
            MergeOptions::new(),
        )
        .expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            format!(
                "branch `b` has 300 entries of the tree's 400 in the files before, and this \
                 file adds more: ROOT reads an entry from the basket that starts before it, \
                 so entries 300 to 399 would read values past that basket's end (ROOT's \
                 `hadd` merges them so). Give the file whose branch is short last (in key \
                 `t`, in file `{}`)",
                second.display()
            )
        );
    }
}

/// What ROOT reads of the fields of `root_ntuple_extended.C`, entry by
/// entry, as `x:late/size of late_v/late_a`.
fn root_reads_extended(dir: &Dir, path: &Path) -> Option<Vec<String>> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let script = dir.path("extended.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <array>
#include <vector>
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void extended(const char *path) {
   auto r = RNT::RNTupleReader::Open("nt", path);
   auto x = r->GetView<int>("x");
   auto late = r->GetView<int>("late");
   auto v = r->GetView<std::vector<float>>("late_v");
   auto a = r->GetView<std::array<int, 2>>("late_a");
   for (auto i : r->GetEntryRange()) {
      float sum = 0;
      for (float f : v(i)) sum += f;
      printf("LINE %d:%d/%d/%g/%d,%d\n", x(i), late(i), (int)v(i).size(), sum, a(i)[0], a(i)[1]);
   }
}
"#,
    )
    .expect("script");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    Some(
        stdout
            .lines()
            .filter_map(|l| l.strip_prefix("LINE "))
            .map(str::to_owned)
            .collect(),
    )
}

/// The entries of `root_ntuple_extended.C`, its fields added at `start`.
fn extended(start: i32) -> Vec<String> {
    (0..8)
        .map(|i| {
            let late = i >= start;
            let (n, late_x) = if late { (i, 10 * i + 1) } else { (0, 0) };
            let a = if late { i } else { 0 };
            format!("{i}:{late_x}/{n}/{}/{a},{}", n * n, -a)
        })
        .collect()
}

/// `RNTuple`s whose schema was extended (fields added after the first
/// entries) merge, those of files that added them at other entries too:
/// the merged one has the first's extension, and the entries of each file
/// before its fields were added read as zeros and empty, in rhizoid and in
/// ROOT. Those of a file that added them after its last entry too, whose
/// page list has not their columns. (`hadd` writes zeros for them itself, as many as the entries for
/// an array of several values too, which ROOT 6.42 then cannot read.)
#[test]
fn rntuples_with_extended_schemas_merge() {
    let dir = Dir::new("extended");
    let (late, early, last) = (
        data("root_ntuple_extended.root"),
        data("root_ntuple_extended_early.root"),
        data("root_ntuple_extended_last.root"),
    );
    for (files, starts) in [
        ([&late, &early], [6, 2]),
        ([&early, &late], [2, 6]),
        ([&late, &late], [6, 6]),
        ([&last, &last], [8, 8]),
        ([&last, &early], [8, 2]),
        ([&early, &last], [2, 8]),
    ] {
        let to = dir.path("merged.root");
        rhizoid_io::merge(files, &to, MergeOptions::new()).expect("merge");
        let mut want = extended(starts[0]);
        want.extend(extended(starts[1]));
        let file = File::open(&to, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        let nt = file.rntuple("nt").expect("rntuple");
        assert_eq!(nt.len(), 16);
        let late = nt
            .column::<i32>("late")
            .expect("late")
            .read(..)
            .expect("late");
        let want_late: Vec<i32> = starts
            .iter()
            .flat_map(|&s| (0..8).map(move |i| if i >= s { 10 * i + 1 } else { 0 }))
            .collect();
        assert_eq!(late, want_late, "{starts:?}");
        // Each field reads as in its file.
        for field in ["x", "late", "late_v", "late_a"] {
            let all = nt.read(field, ..).expect(field);
            for (k, from) in files.iter().enumerate() {
                let alone = File::open(from, ReadOptions::new())
                    .expect("open")
                    .rntuple("nt")
                    .expect("rntuple");
                let one = alone.read(field, ..).expect(field);
                for i in 0..8 {
                    assert_eq!(
                        format!("{:?}", all.get(8 * k + i)),
                        format!("{:?}", one.get(i)),
                        "{starts:?} {field} {k} {i}"
                    );
                }
            }
        }
        if let Some(found) = root_reads_extended(&dir, &to) {
            assert_eq!(found, want, "{starts:?}");
        }
    }
    // Fields added before the first entry, and so in the extension with no
    // entry before them, are not those added after.
    let first = data("root_ntuple_extended_first.root");
    for files in [[&first, &late], [&late, &first]] {
        let e = rhizoid_io::merge(files, dir.path("refused.root"), MergeOptions::new())
            .expect_err("schemas");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            format!(
                "the fields or columns of the RNTuple are not those in the files before \
                 (a field added after the first entry, in the schema's extension, is not one \
                 there from the start): merge files of one schema (in key `nt`, in file `{}`)",
                files[1].display()
            )
        );
    }
}

/// The files are read as the options say: within their limits.
#[test]
fn files_are_read_as_the_options_say() {
    let dir = Dir::new("options");
    let (paths, _) = files(&dir, &[10]);
    let to = dir.path("out.root");
    let limits = rhizoid_io::ReadLimits::new().max_object_bytes(1000);
    let options = MergeOptions::new().read(ReadOptions::new().limits(limits));
    assert_eq!(
        kind(rhizoid_io::merge(&paths, &to, options)),
        ErrorKind::LimitExceeded
    );
    rhizoid_io::merge(&paths, &to, MergeOptions::new()).expect("merge");
}

#[derive(Root)]
struct Run {
    run: i32,
}

#[derive(Root)]
struct Tag {
    tag: i32,
}

/// The file at `path` with the key `from` renamed `to`, as cycle `cycle`
/// of it, where it is and where its directory lists it.
fn renamed(path: &Path, from: &str, (to, cycle): (&str, u8)) {
    assert_eq!(from.len(), to.len());
    let mut bytes = std::fs::read(path).expect("read");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let key = file.keys().find(|k| k.name() == from).expect("a key");
    let at = usize::try_from(key.offset().get()).expect("small");
    let len = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
    let old = bytes[at..at + len].to_vec();
    let mut new = old.clone();
    // Its cycle follows its length.
    new[17] = cycle;
    let name = old
        .windows(from.len())
        .rposition(|w| w == from.as_bytes())
        .expect("its name");
    new[name..name + to.len()].copy_from_slice(to.as_bytes());
    let places: Vec<usize> = (0..=bytes.len() - len)
        .filter(|&i| bytes[i..i + len] == old[..])
        .collect();
    assert_eq!(places.len(), 2, "where it is, and in its directory's list");
    for at in places {
        bytes[at..at + len].copy_from_slice(&new);
    }
    std::fs::write(path, bytes).expect("write");
}

/// The last cycle of an `RNTuple` is merged, and its attribute sets
/// compared with those of the other files, where its directory lists the
/// first cycle first, as ROOT does not.
#[test]
fn the_last_cycle_is_merged_wherever_it_is_listed() {
    let dir = Dir::new("last-cycle");
    let (one, other, to) = (dir.path("1.root"), dir.path("2.root"), dir.path("out.root"));
    let write = |f: &FileWriter, name: &str, tags: bool, rows: i32| {
        let mut nt = f
            .rntuple::<Run>(name, RNTupleOptions::new())
            .expect("write");
        nt.extend((0..rows).map(|run| Run { run })).expect("write");
        let all = 0..nt.len();
        if tags {
            nt.attribute_set::<Tag>("set").expect("write");
            nt.attribute("set", all, &Tag { tag: 7 }).expect("write");
        } else {
            nt.attribute_set::<Run>("set").expect("write");
            nt.attribute("set", all, &Run { run: 8 }).expect("write");
        }
        nt.finish().expect("write");
    };
    let f = FileWriter::create(&one, WriteOptions::new()).expect("write");
    write(&f, "na", false, 5);
    write(&f, "nb", true, 3);
    f.finish().expect("write");
    renamed(&one, "nb", ("na", 2));
    let f = FileWriter::create(&other, WriteOptions::new()).expect("write");
    write(&f, "na", false, 2);
    f.finish().expect("write");
    let cycles: Vec<u16> = File::open(&one, ReadOptions::new())
        .expect("open")
        .keys()
        .map(|k| k.cycle())
        .collect();
    assert_eq!(cycles, [1, 2]);

    rhizoid_io::merge([&one, &other], &to, MergeOptions::new()).expect("merge");
    let nt = File::open(&to, ReadOptions::new())
        .expect("open")
        .rntuple("na")
        .expect("na");
    assert_eq!(nt.len(), 5);
    let set = nt.attributes("set").expect("set");
    let of = |field: &str| {
        let column = set.column::<i32>(field).expect(field);
        column.read(..).expect(field)
    };
    assert_eq!(of("_userData.tag"), [7, 0]);
    assert_eq!(of("_userData.run"), [0, 8]);
}

/// A process (`TProcessID`) of a file is written as the first cycle of its
/// new name, whatever its cycle was.
#[test]
fn processes_are_first_cycles() {
    let dir = Dir::new("process-cycles");
    let (from, to) = (dir.path("from.root"), dir.path("out.root"));
    std::fs::copy(data("root_branch_ref.root"), &from).expect("copy");
    renamed(&from, "ProcessID0", ("ProcessID0", 3));
    rhizoid_io::merge([&from], &to, MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    let mut keys: Vec<String> = file
        .keys()
        .map(|k| format!("{};{}", k.name(), k.cycle()))
        .collect();
    keys.sort();
    assert_eq!(keys, ["ProcessID0;1", "t;1"]);
}

/// Branches whose titles alone differ (`TBranch::SetTitle`) are joined, and
/// keep the first file's, as ROOT's `hadd` (`TFileMerger`) does. ROOT
/// writes the files and merges them: without it, the unit test of `join`
/// is what says so.
#[test]
fn branches_of_other_titles_merge_as_hadd_merges_them() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("titles");
    let script = dir.path("titles.C");
    let source = r#"#include <TFile.h>
#include <TFileMerger.h>
#include <TTree.h>
#include <vector>
void titles(TString dir) {
   TFileMerger all(false);
   all.OutputFile(dir + "/hadd.root");
   for (int k = 0; k < 2; ++k) {
      TString path = dir + Form("/in%d.root", k);
      TFile f(path, "RECREATE");
      TTree t("t", "t");
      int x;
      std::vector<float> v;
      t.Branch("x", &x, "x/I")->SetTitle(k ? "energy in MeV" : "energy");
      t.Branch("v", &v)->SetTitle(k ? "jets, again" : "jets");
      for (x = 10 * k; x < 10 * k + 5; ++x) {
         v.assign(x % 3, x);
         t.Fill();
      }
      t.Write();
      f.Close();
      all.AddFile(path);
   }
   printf("MERGED %d\n", all.Merge());
}
"#;
    std::fs::write(&script, source).expect("script");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), dir.0.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("MERGED 1"), "{out:?}");

    let to = dir.path("merged.root");
    let from = [dir.path("in0.root"), dir.path("in1.root")];
    rhizoid_io::merge(from, &to, MergeOptions::new()).expect("merge");
    let all = |path: &Path| {
        let file = File::open(path, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        let tree = file.tree("t").expect("t");
        let titles = ["x", "v"].map(|b| tree.find_branch(b).expect(b).title().to_owned());
        let x = tree.column::<i32>("x").expect("x").read(..).expect("x");
        (titles, x, format!("{:?}", tree.read("v", ..).expect("v")))
    };
    let merged = all(&to);
    assert_eq!(merged.0, ["energy", "jets"]);
    assert_eq!(merged.1, [0, 1, 2, 3, 4, 10, 11, 12, 13, 14]);
    assert_eq!(merged, all(&dir.path("hadd.root")));
    let read = "TTree *t = f.Get<TTree>(\"t\"); \
                printf(\"SUMS %lld %g %lld\\n\", t->GetEntries(), t->GetMaximum(\"x\"), \
                t->Draw(\"v\", \"\", \"goff\"));";
    let found = root_lines(&to, read);
    assert_eq!(found, root_lines(&dir.path("hadd.root"), read));
    assert_eq!(found, ["10 14 10"]);
}

/// What ROOT prints after `SUMS` of the file at `path`.
fn root_lines(path: &Path, body: &str) -> Vec<String> {
    let out = root(path, body).expect("ROOT");
    let lines = out.lines().filter_map(|l| l.strip_prefix("SUMS "));
    lines.map(str::to_owned).collect()
}
