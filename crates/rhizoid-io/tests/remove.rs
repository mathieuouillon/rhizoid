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

/// Trees ROOT wrote: `t`, `backup` and `d/t` are on the same baskets, and
/// those of `elsewhere` are in another file, at the places of `kept`'s in
/// this one (`tests/cross/root_shared_baskets.C`).
const SHARED: &[u8] = include_bytes!("data/root_shared_baskets.root");

/// Updates the file at `path`, then writes over all its free space.
fn update_and_fill(path: &Path, change: impl FnOnce(&FileWriter) -> rhizoid_io::Result<()>) {
    let f = FileWriter::update(path, UpdateOptions::new()).expect("update");
    change(&f).expect("change");
    f.finish().expect("update");
    let f = FileWriter::update(path, UpdateOptions::new()).expect("fill");
    for i in 0..200 {
        f.put(&format!("fill/{i}"), &Named::new("fill", "in the gaps"))
            .expect("fill");
    }
    f.finish().expect("fill");
}

/// The bytes of the file's gaps.
fn gap_bytes(path: &Path) -> u64 {
    let file = File::open(path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    report.gap_bytes
}

/// How long the baskets are that `t`, `backup` and `d/t` are on.
fn shared_bytes() -> u64 {
    let file = File::from_source(SHARED.to_vec(), ReadOptions::new()).expect("open");
    file.tree("t").expect("t").branches()[0].compressed_bytes()
}

/// The trees that stay read as ROOT wrote them.
fn trees_are_whole(path: &Path, names: &[&str]) {
    let file = File::open(path, ReadOptions::new()).expect("open");
    for name in names {
        let (branch, step) = if *name == "kept" { ("y", 3) } else { ("x", 7) };
        let tree = file.tree(name).expect(name);
        let column = tree.column::<i32>(branch).expect(name);
        let values = column.read(..1000).expect(name);
        assert!(
            values.iter().copied().eq((0..1000).map(|e| step * e)),
            "{name}"
        );
    }
    assert!(file.check().expect("check").is_ok());
}

/// Removing a tree frees no basket that another key's tree is on, whatever
/// its name and its directory, and none at the places of the baskets it has
/// in another file.
#[test]
fn a_removed_tree_leaves_the_baskets_of_others() {
    let dir = Dir::new("shared");
    let path = dir.0.join("f.root");
    let all = ["kept", "t", "backup", "d/t"];
    for gone in [
        &["elsewhere"][..],
        &["t"],
        &["backup"],
        &["d/t"],
        &["d"],
        &["t", "backup"],
    ] {
        std::fs::write(&path, SHARED).expect("write");
        update_and_fill(&path, |f| gone.iter().try_for_each(|name| f.remove(name)));
        let stays = |name: &&str| !gone.iter().any(|g| name.starts_with(g));
        let left: Vec<&str> = all.iter().copied().filter(stays).collect();
        trees_are_whole(&path, &left);
    }
}

/// The places a branch gives for baskets in another file say nothing of
/// this one: `elsewhere` keeps none of `kept`'s baskets from being freed.
#[test]
fn baskets_in_another_file_use_nothing_of_this_one() {
    let dir = Dir::new("elsewhere");
    let path = dir.0.join("f.root");
    std::fs::write(&path, SHARED).expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let baskets = file.tree("kept").expect("kept").branches()[0].compressed_bytes();
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("kept").expect("remove");
    f.finish().expect("update");
    assert!(gap_bytes(&path) > baskets);
    trees_are_whole(&path, &["t", "backup", "d/t"]);
}

/// A tree written again in the update that removes it leaves its old
/// baskets free.
#[test]
fn a_tree_written_again_frees_its_old_baskets() {
    let dir = Dir::new("again");
    let path = dir.0.join("f.root");
    std::fs::write(&path, SHARED).expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let baskets = file.tree("kept").expect("kept").branches()[0].compressed_bytes();
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("kept").expect("remove");
    let y: Vec<i32> = (0..1000).map(|e| 3 * e).collect();
    f.put_tree("kept", [("y", y.into())], TreeOptions::new())
        .expect("write");
    f.finish().expect("update");
    assert!(gap_bytes(&path) > baskets);
    trees_are_whole(&path, &["kept", "t", "backup", "d/t"]);
}

/// The baskets are freed with the last tree on them, in the same update or
/// a later one.
#[test]
fn shared_baskets_are_freed_with_their_last_tree() {
    let dir = Dir::new("last");
    let path = dir.0.join("f.root");
    let baskets = shared_bytes();
    for at_once in [true, false] {
        std::fs::write(&path, SHARED).expect("write");
        for names in if at_once {
            vec![vec!["backup", "d", "t"]]
        } else {
            vec![vec!["backup"], vec!["d"], vec!["t"]]
        } {
            assert!(gap_bytes(&path) < baskets, "not yet");
            let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
            for name in names {
                f.remove(name).expect("remove");
            }
            f.finish().expect("update");
        }
        assert!(gap_bytes(&path) > baskets, "{}", gap_bytes(&path));
        trees_are_whole(&path, &["kept"]);
    }
}

/// What the update itself wrote counts too: a tree extended by it, one put
/// under another name, and a directory it wrote into.
#[test]
fn a_removed_tree_leaves_the_baskets_of_what_the_update_wrote() {
    #[derive(Root)]
    struct Row {
        x: i32,
    }
    let dir = Dir::new("session");
    let path = dir.0.join("f.root");
    std::fs::write(&path, SHARED).expect("write");
    update_and_fill(&path, |f| {
        let how = TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
        let mut t = f.tree::<Row>("d/t", how)?;
        t.fill(&Row { x: 1 })?;
        t.finish()?;
        f.remove("t")?;
        f.remove("backup")
    });
    trees_are_whole(&path, &["kept", "d/t"]);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.tree("d/t").expect("d/t").len(), 1001);

    std::fs::write(&path, SHARED).expect("write");
    let t = File::open(&path, ReadOptions::new()).and_then(|f| f.get_dyn("t"));
    let t = t.expect("t");
    update_and_fill(&path, |f| {
        f.put("renamed", &t)?;
        f.remove("t")?;
        f.remove("backup")?;
        f.remove("d")
    });
    trees_are_whole(&path, &["kept", "renamed"]);

    std::fs::write(&path, SHARED).expect("write");
    update_and_fill(&path, |f| {
        f.put("d/n", &Named::new("n", "makes `d` move"))?;
        f.remove("t")?;
        f.remove("backup")
    });
    trees_are_whole(&path, &["kept", "d/t"]);
}

/// While a tree or a directory that stays cannot be read, no basket is
/// freed: it may be on any. What only the removed keys had still is.
#[test]
fn nothing_is_freed_that_an_unreadable_tree_may_use() {
    let dir = Dir::new("unreadable");
    let path = dir.0.join("f.root");
    let file = File::from_source(SHARED.to_vec(), ReadOptions::new()).expect("open");
    let baskets = shared_bytes();
    let spoiled = |name: &str| {
        let at = file.root().key(name, None).expect(name).offset();
        let at = usize::try_from(at.get()).expect("small");
        let mut bytes = SHARED.to_vec();
        // The key says its length; the data is after it, and its first bytes
        // are the header of the compression, or the version of a directory.
        let key_len = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
        bytes[at + key_len..at + key_len + 60].fill(0xff);
        std::fs::write(&path, bytes).expect("write");
    };
    // `backup` is damaged: what `t` and `d/t` were on stays.
    spoiled("backup");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("t").expect("remove");
    f.remove("d").expect("remove");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.contains("t") && !file.contains("d") && file.contains("backup"));
    let free = file.check().expect("check").gap_bytes;
    assert!(free > 0 && free < baskets, "{free}");
    // So is `d`: what `t` and `backup` were on stays.
    spoiled("d");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("t").expect("remove");
    f.remove("backup").expect("remove");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let free = file.check().expect("check").gap_bytes;
    assert!(free > 0 && free < baskets, "{free}");
}
