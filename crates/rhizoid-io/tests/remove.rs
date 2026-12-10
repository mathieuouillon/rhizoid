//! Removing from a file: what is removed is gone and its space is free;
//! everything else reads as it did, before and after the space is reused.

use std::path::{Path, PathBuf};

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    #[root(count = "n")]
    pt: Vec<f64>,
}

fn events(n: i32) -> Vec<Event> {
    (0..n)
        .map(|i| Event {
            run: i,
            pt: (0..i % 5).map(f64::from).collect(),
        })
        .collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-remove-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A file of objects, trees and `RNTuple`s, at the top and in directories.
fn sample(path: &Path) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    f.put("a", &Named::new("a", "first")).expect("write");
    f.put("b", &Named::new("b", "one")).expect("write");
    f.put("b", &Named::new("b", "two")).expect("write");
    let small = TreeOptions::new().cluster_entries(50).basket_bytes(256);
    let mut t = f.tree::<Event>("gone", small.clone()).expect("write");
    t.extend(events(1000)).expect("write");
    t.finish().expect("write");
    let mut t = f.tree::<Event>("kept", small.clone()).expect("write");
    t.extend(events(300)).expect("write");
    t.finish().expect("write");
    for name in ["nt_gone", "nt_kept"] {
        let mut nt = f
            .rntuple::<Event>(name, RNTupleOptions::new())
            .expect("write");
        nt.extend(events(200)).expect("write");
        nt.finish().expect("write");
    }
    let deep = f.mkdir("dir/deep").expect("write");
    deep.put("n", &Named::new("n", "deep")).expect("write");
    let mut t = deep.tree::<Event>("t", small).expect("write");
    t.extend(events(400)).expect("write");
    t.finish().expect("write");
    f.mkdir("dir")
        .expect("write")
        .put("m", &Named::new("m", "in dir"))
        .expect("write");
    f.mkdir("other")
        .expect("write")
        .put("o", &Named::new("o", "stays"))
        .expect("write");
    f.finish().expect("write");
}

/// What stays reads as written.
fn kept_is_intact(file: &File) {
    assert_eq!(file.get::<Named>("b").expect("b").title(), "two");
    let tree = file.tree("kept").expect("kept");
    let rows: Vec<Event> = tree
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(rows, events(300));
    let rows: Vec<Event> = file
        .rntuple("nt_kept")
        .expect("nt")
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(rows, events(200));
    assert_eq!(file.get::<Named>("other/o").expect("o").title(), "stays");
}

#[test]
fn what_is_removed_is_gone_and_its_space_is_free() {
    let dir = Dir::new("gone");
    let path = dir.0.join("f.root");
    sample(&path);
    let before = File::open(&path, ReadOptions::new())
        .expect("open")
        .check()
        .expect("check");
    assert!(before.is_ok() && before.gaps == 0, "{before:?}");
    let size = std::fs::metadata(&path).expect("stat").len();

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("a").expect("update");
    f.remove("b;1").expect("update");
    f.remove("gone").expect("update");
    f.remove("nt_gone").expect("update");
    f.remove("dir").expect("update");
    f.finish().expect("update");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics().len(), 0, "{:?}", file.diagnostics());
    for path in ["a", "b;1", "gone", "nt_gone", "dir", "dir/m", "dir/deep/t"] {
        assert!(!file.contains(path), "{path}");
    }
    assert!(file.contains("b;2") && file.contains("other/o"));
    kept_is_intact(&file);
    let after = file.check().expect("check");
    assert!(after.is_ok(), "{after:?}");
    // The trees' baskets and the RNTuple's pages are free, not only keys:
    // far fewer records, and most of the file a gap.
    assert!(after.records + 30 < before.records, "{before:?} {after:?}");
    assert!(after.gap_bytes > size / 3, "{after:?} of {size}");

    // Later updates write into that space, and what stayed still reads.
    for round in 0..3 {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        for i in 0..20 {
            f.put(
                &format!("new{round}_{i}"),
                &Named::new("new", "in the gaps"),
            )
            .expect("update");
        }
        f.finish().expect("update");
    }
    let file = File::open(&path, ReadOptions::new()).expect("open");
    kept_is_intact(&file);
    assert_eq!(
        file.get::<Named>("new2_19").expect("new").title(),
        "in the gaps"
    );
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    let grown = std::fs::metadata(&path).expect("stat").len();
    assert!(grown < size + size / 10, "{size} to {grown}");
}

#[test]
fn removals_are_refused_or_undone() {
    let dir = Dir::new("refused");
    let path = dir.0.join("f.root");
    sample(&path);
    let original = std::fs::read(&path).expect("read");

    let kind = |name: &'static str| {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
        let e = f.remove(name).expect_err(name);
        f.abort().expect("abort");
        e.kind()
    };
    assert_eq!(kind("nope"), ErrorKind::NotFound);
    assert_eq!(kind("b;7"), ErrorKind::NotFound);
    assert_eq!(kind("b;x"), ErrorKind::InvalidPath);
    assert_eq!(kind("dir/nope"), ErrorKind::NotFound);
    assert_eq!(kind("dri/m"), ErrorKind::NotFound);
    // A directory this update has written to.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    f.mkdir("dir/deep")
        .expect("write")
        .put("late", &Named::new("late", "t"))
        .expect("write");
    let e = f.remove("dir").expect_err("written to");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);

    // An update aborted removes nothing.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    f.remove("gone").expect("remove");
    f.abort().expect("abort");
    assert_eq!(std::fs::read(&path).expect("read"), original);

    // In a directory, and in a file being created.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("dir/m").expect("update");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.contains("dir/m") && file.contains("dir/deep/n"));
    assert!(file.check().expect("check").is_ok());

    let fresh = dir.0.join("fresh.root");
    let f = FileWriter::create(&fresh, WriteOptions::new()).expect("create");
    f.put("x", &Named::new("x", "t")).expect("create");
    f.put("y", &Named::new("y", "t")).expect("create");
    f.remove("x").expect("create");
    f.finish().expect("create");
    let file = File::open(&fresh, ReadOptions::new()).expect("open");
    assert!(!file.contains("x") && file.contains("y"));
    assert!(file.check().expect("check").is_ok());
}
