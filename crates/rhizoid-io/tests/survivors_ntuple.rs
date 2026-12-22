//! `RNTuple` writing: what an attribute set takes of its `RNTuple`'s
//! options, how its entries are cut into clusters, whether writers and
//! `RNTuple`s are empty, and the schema extensions an update refuses.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::ntuple::FloatPrecision;
use rhizoid_io::{
    ErrorKind, File, FileWriter, IfExists, RNTupleOptions, ReadOptions, Root, UpdateOptions,
    WriteOptions,
};

#[derive(Root, Clone, Debug, PartialEq)]
struct Hit {
    x: f32,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Tag {
    tag: i32,
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "rhizoid-survivors-ntuple-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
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

/// An attribute set has no description and stores no float in fewer bits,
/// whatever its `RNTuple`'s options say; a writer is empty until filled,
/// and so is an `RNTuple` of no entry.
#[test]
fn attribute_sets_take_neither_description_nor_precisions() {
    let dir = Dir::new("options");
    let path = dir.path("t.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new()
        .description("hits")
        .float_precision("x", FloatPrecision::Half);
    let mut w = f.rntuple::<Hit>("nt", options).expect("write");
    assert!(w.is_empty());
    w.fill(Hit { x: 0.5 }).expect("fill");
    assert!(!w.is_empty());
    assert_eq!(w.len(), 1);
    w.attribute_set::<Tag>("runs").expect("a set of no float");
    w.attribute("runs", 0..1, &Tag { tag: 7 })
        .expect("attribute");
    w.finish().expect("finish");
    let none = f
        .rntuple::<Hit>("none", RNTupleOptions::new())
        .expect("write");
    assert!(none.is_empty());
    none.finish().expect("finish");
    f.finish().expect("finish");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.description(), "hits");
    assert!(!nt.is_empty());
    let runs = nt.attributes("runs").expect("runs");
    assert_eq!(runs.description(), "");
    assert_eq!(runs.len(), 1);
    assert!(file.rntuple("none").expect("none").is_empty());
}

/// An attribute set's entries are written a cluster at a time, once they
/// take the `RNTuple`'s cluster size: 16 bytes of range and 4 of an `i32`
/// each, so five of them for 100 bytes.
#[test]
fn attribute_entries_are_cut_into_clusters_by_size() {
    let dir = Dir::new("clusters");
    let path = dir.path("t.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new().column_names(["x"]).cluster_bytes(100);
    let mut w = f.rntuple::<(i32,)>("nt", options).expect("write");
    for i in 0..10 {
        w.fill((i,)).expect("fill");
    }
    w.attribute_set::<Tag>("runs").expect("set");
    for i in 0..10_i32 {
        let at = u64::try_from(i).expect("small");
        w.attribute("runs", at..at + 1, &Tag { tag: i })
            .expect("attribute");
    }
    w.finish().expect("finish");
    f.finish().expect("finish");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    let runs = file
        .rntuple("nt")
        .expect("nt")
        .attributes("runs")
        .expect("runs");
    assert_eq!(runs.len(), 10);
    assert_eq!(runs.clusters(), [0..5, 5..10]);
}

/// An `RNTuple` with a schema extension (`root_ntuple_extended.root`, its
/// header of the field `x` only) is not extended by an update.
#[test]
fn ntuples_with_a_schema_extension_are_not_extended() {
    let dir = Dir::new("extension");
    let path = dir.path("t.root");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_extended.root"
        ),
        &path,
    )
    .expect("copy");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let options = RNTupleOptions::new()
        .column_names(["x"])
        .if_exists(IfExists::Extend);
    let Err(e) = f.rntuple::<(i32,)>("nt", options) else {
        unreachable!("an RNTuple with a schema extension was extended");
    };
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(
        e.to_string().contains(
            "RNTuple `nt` has a schema extension or alias columns: extending it is not supported"
        ),
        "{e}"
    );
}
