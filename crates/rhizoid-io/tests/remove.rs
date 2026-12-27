//! Removing from a file: what is removed is gone and its space is free;
//! everything else reads as it did, before and after the space is reused.

use std::path::{Path, PathBuf};

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist2, Named};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{DiagnosticKind, ErrorKind, File, FileWriter, Root};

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
    let f = FileWriter::create(path).expect("write");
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
    let before = File::open(&path).expect("open").check().expect("check");
    assert!(before.is_ok() && before.gaps == 0, "{before:?}");
    let size = std::fs::metadata(&path).expect("stat").len();

    let f = FileWriter::update(&path).expect("update");
    f.remove("a").expect("update");
    f.remove("b;1").expect("update");
    f.remove("gone").expect("update");
    f.remove("nt_gone").expect("update");
    f.remove("dir").expect("update");
    f.finish().expect("update");

    let file = File::open(&path).expect("open");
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
        let f = FileWriter::update(&path).expect("update");
        for i in 0..20 {
            f.put(
                &format!("new{round}_{i}"),
                &Named::new("new", "in the gaps"),
            )
            .expect("update");
        }
        f.finish().expect("update");
    }
    let file = File::open(&path).expect("open");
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
        let f = FileWriter::update(&path).expect("open");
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
    let f = FileWriter::update(&path).expect("open");
    f.mkdir("dir/deep")
        .expect("write")
        .put("late", &Named::new("late", "t"))
        .expect("write");
    let e = f.remove("dir").expect_err("written to");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);

    // An update aborted removes nothing.
    let f = FileWriter::update(&path).expect("open");
    f.remove("gone").expect("remove");
    f.abort().expect("abort");
    assert_eq!(std::fs::read(&path).expect("read"), original);

    // In a directory, and in a file being created.
    let f = FileWriter::update(&path).expect("update");
    f.remove("dir/m").expect("update");
    f.finish().expect("update");
    let file = File::open(&path).expect("open");
    assert!(!file.contains("dir/m") && file.contains("dir/deep/n"));
    assert!(file.check().expect("check").is_ok());

    let fresh = dir.0.join("fresh.root");
    let f = FileWriter::create(&fresh).expect("create");
    f.put("x", &Named::new("x", "t")).expect("create");
    f.put("y", &Named::new("y", "t")).expect("create");
    f.remove("x").expect("create");
    f.finish().expect("create");
    let file = File::open(&fresh).expect("open");
    assert!(!file.contains("x") && file.contains("y"));
    assert!(file.check().expect("check").is_ok());
}

/// Trees ROOT wrote: `t`, `backup` and `d/t` are on the same baskets, and
/// those of `elsewhere` are in another file, at the places of `kept`'s in
/// this one (`tests/cross/root_shared_baskets.C`).
const SHARED: &[u8] = include_bytes!("data/root_shared_baskets.root");

/// Updates the file at `path`, then writes over all its free space.
fn update_and_fill(path: &Path, change: impl FnOnce(&FileWriter) -> rhizoid_io::Result<()>) {
    let f = FileWriter::update(path).expect("update");
    change(&f).expect("change");
    f.finish().expect("update");
    let f = FileWriter::update(path).expect("fill");
    for i in 0..200 {
        f.put(&format!("fill/{i}"), &Named::new("fill", "in the gaps"))
            .expect("fill");
    }
    f.finish().expect("fill");
}

/// The bytes of the file's gaps.
fn gap_bytes(path: &Path) -> u64 {
    let file = File::open(path).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    report.gap_bytes
}

/// How long the baskets are that `t`, `backup` and `d/t` are on.
fn shared_bytes() -> u64 {
    let file = File::from_source(SHARED.to_vec()).expect("open");
    file.tree("t").expect("t").branches()[0].compressed_bytes()
}

/// The trees that stay read as ROOT wrote them.
fn trees_are_whole(path: &Path, names: &[&str]) {
    let file = File::open(path).expect("open");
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

/// The places a branch gives for baskets in another file are taken as used
/// here too, as that file may be this one: `kept`'s baskets are freed only
/// with `elsewhere`.
#[test]
fn baskets_in_another_file_may_be_in_this_one() {
    let dir = Dir::new("elsewhere");
    let path = dir.0.join("f.root");
    let file = File::from_source(SHARED.to_vec()).expect("open");
    let baskets = file.tree("kept").expect("kept").branches()[0].compressed_bytes();
    for (gone, free) in [(&["kept"][..], false), (&["kept", "elsewhere"], true)] {
        std::fs::write(&path, SHARED).expect("write");
        let f = FileWriter::update(&path).expect("update");
        for name in gone {
            f.remove(name).expect("remove");
        }
        f.finish().expect("update");
        assert_eq!(gap_bytes(&path) > baskets, free);
        trees_are_whole(&path, &["t", "backup", "d/t"]);
    }
}

/// A tree written again in the update that removes it leaves its old
/// baskets free.
#[test]
fn a_tree_written_again_frees_its_old_baskets() {
    let dir = Dir::new("again");
    let path = dir.0.join("f.root");
    std::fs::write(&path, SHARED).expect("write");
    let file = File::open(&path).expect("open");
    let baskets = file.tree("kept").expect("kept").branches()[0].compressed_bytes();
    let f = FileWriter::update(&path).expect("update");
    f.remove("kept").expect("remove");
    f.remove("elsewhere").expect("remove");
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
            let f = FileWriter::update(&path).expect("update");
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
    let file = File::open(&path).expect("open");
    assert_eq!(file.tree("d/t").expect("d/t").len(), 1001);

    std::fs::write(&path, SHARED).expect("write");
    let t = File::open(&path).and_then(|f| f.get_dyn("t"));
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

/// Of two trees extended by the update, the one it removes leaves the baskets
/// it had before free, and the other keeps its own.
#[test]
fn a_tree_extended_then_removed_frees_its_old_baskets() {
    #[derive(Root)]
    struct Row {
        x: i32,
    }
    let dir = Dir::new("extended");
    let path = dir.0.join("f.root");
    let numbers = || (0..1000).map(|e| e * 7919 % 1000);
    let f = FileWriter::create(&path).expect("create");
    for name in ["gone", "left"] {
        let x: Vec<i32> = numbers().collect();
        f.put_tree(name, [("x", x.into())], TreeOptions::new())
            .expect("write");
    }
    f.finish().expect("write");
    let file = File::open(&path).expect("open");
    let baskets = file.tree("gone").expect("gone").branches()[0].compressed_bytes();
    drop(file);
    let f = FileWriter::update(&path).expect("update");
    for name in ["gone", "left"] {
        let how = TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
        let mut t = f.tree::<Row>(name, how).expect("extend");
        t.fill(&Row { x: 1 }).expect("fill");
        t.finish().expect("extend");
    }
    f.remove("gone").expect("remove");
    f.finish().expect("update");
    let free = gap_bytes(&path);
    assert!(free > baskets, "{free} of {baskets}");
    let left = File::open(&path).expect("open").tree("left").expect("left");
    let x = left.column::<i32>("x").expect("x").read(..).expect("read");
    assert!(x.iter().copied().eq(numbers().chain([1])));
}

/// An object the update wrote right after the old file's end is not looked
/// for in the old file: what is removed beside it is free.
#[test]
fn an_object_written_at_the_old_end_keeps_nothing() {
    let dir = Dir::new("old-end");
    let path = dir.0.join("f.root");
    std::fs::write(&path, SHARED).expect("write");
    let f = FileWriter::update(&path).expect("update");
    let numbers: Vec<String> = (0..3000_u32).map(|i| (i * i).to_string()).collect();
    let title = numbers.concat();
    f.put("long", &Named::new("long", title.as_str()))
        .expect("put");
    f.remove("kept").expect("remove");
    f.remove("elsewhere").expect("remove");
    assert_eq!(f.finish_reported().expect("update"), None);
    let file = File::open(&path).expect("open");
    let at = file.root().key("long", None).expect("long").offset();
    assert_eq!(at.get(), SHARED.len() as u64, "at the old end");
    trees_are_whole(&path, &["t", "backup", "d/t"]);
}

/// While a tree that stays cannot be read, no basket is freed: it may be on
/// any. What only the removed keys had still is. While a directory cannot,
/// nothing is.
#[test]
fn nothing_is_freed_that_an_unreadable_tree_may_use() {
    let dir = Dir::new("unreadable");
    let path = dir.0.join("f.root");
    let file = File::from_source(SHARED.to_vec()).expect("open");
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
    // What is kept is said, with the reason: nothing, with nothing damaged.
    std::fs::write(&path, SHARED).expect("write");
    let f = FileWriter::update(&path).expect("update");
    f.remove("t").expect("remove");
    assert_eq!(f.finish_reported().expect("update"), None);
    // Nor for an object alone, however long its key is: its space is free.
    for len in [10, 5000, 30_000] {
        let f = FileWriter::create(&path).expect("create");
        for name in ["a", "b"] {
            f.put(name, &Named::new(name, "x".repeat(len)))
                .expect("put");
        }
        f.finish().expect("finish");
        let f = FileWriter::update(&path).expect("update");
        f.remove("a").expect("remove");
        assert_eq!(f.finish_reported().expect("update"), None, "{len}");
        let file = File::open(&path).expect("open");
        let free = file.check().expect("check").gap_bytes;
        assert!(free > u64::try_from(len).expect("small"), "{len}: {free}");
    }
    let says = |f: FileWriter, why: &str| {
        let kept = f.finish_reported().expect("update").expect("kept");
        assert_eq!(kept.kind(), DiagnosticKind::SpaceKept);
        let kept = kept.to_string();
        let (bytes, rest) = kept
            .strip_prefix("up to ")
            .and_then(|k| k.split_once(" bytes this update no longer needs are kept"))
            .expect("the bytes");
        assert!(rest.contains(why), "{kept}");
        bytes.parse::<u64>().expect("a number")
    };
    // `backup` is damaged: what `t` and `d/t` were on stays.
    spoiled("backup");
    let f = FileWriter::update(&path).expect("update");
    f.remove("t").expect("remove");
    f.remove("d").expect("remove");
    assert_eq!(says(f, "`backup`"), baskets);
    let file = File::open(&path).expect("open");
    assert!(!file.contains("t") && !file.contains("d") && file.contains("backup"));
    let free = file.check().expect("check").gap_bytes;
    assert!(free > 0 && free < baskets, "{free}");
    // So is `d`: what `t` and `backup` were on stays.
    spoiled("d");
    let f = FileWriter::update(&path).expect("update");
    f.remove("t").expect("remove");
    f.remove("backup").expect("remove");
    assert!(says(f, "`d`") > baskets, "the keys too");
    let file = File::open(&path).expect("open");
    assert!(!file.contains("t") && !file.contains("backup"));
    assert_eq!(file.check().expect("check").gap_bytes, 0);
}

/// More trees ROOT wrote (`tests/cross/root_shared_trees.C`): `n` and `n2`
/// are one `TNtuple`; `before` and `after` one tree, whose branch says in
/// `after` that its baskets are in the file of this name; `l` is also in the
/// list `list`, and in the list of the user's objects of the tree `info`.
const TREES: &[u8] = include_bytes!("data/root_shared_trees.root");

/// Whatever holds a tree keeps its baskets.
#[test]
fn a_removed_tree_leaves_the_baskets_of_trees_anywhere() {
    let dir = Dir::new("anywhere");
    let path = dir.0.join("root_shared_trees.root");
    let read = |path: &Path, name: &str| -> Vec<f64> {
        let file = File::open(path).expect("open");
        let tree = file.tree(name).expect(name);
        let x = tree
            .column::<f64>("x")
            .and_then(|x| x.read(..))
            .expect(name);
        x.clone()
    };
    let x: Vec<f64> = (0..1000).map(|e| f64::from(7 * e)).collect();
    // What goes, what stays on its baskets, and the baskets.
    for (gone, on_them, baskets_of) in [
        ("n", &["n2"][..], "n"),
        ("n2", &["n"], "n"),
        ("before", &["after"], "before"),
        ("after", &["before"], "before"),
        ("l", &["list", "info"], "l"),
        ("l", &["info", "list"], "l"),
    ] {
        std::fs::write(&path, TREES).expect("write");
        let file = File::open(&path).expect("open");
        let tree = file.tree(baskets_of).expect("tree");
        let (baskets, len) = (tree.branches()[0].compressed_bytes(), file.len());
        update_and_fill(&path, |f| f.remove(gone));
        for name in ["n", "n2", "before", "after", "l", "info"] {
            if name != gone {
                assert_eq!(read(&path, name), x, "{name} without {gone}");
            }
        }
        // Those of `l`, in the lists, are the bytes they were: nothing new
        // is before the old end but in the space of a few keys.
        let old = usize::try_from(len).expect("small");
        let now = std::fs::read(&path).expect("read");
        let changed = (TREES.iter().zip(&now[..old])).filter(|(a, b)| a != b);
        assert!((changed.count() as u64) < baskets, "{gone}");
        // They are free with the last tree on them, not before.
        let mut free = Vec::new();
        for i in 0..=on_them.len() {
            std::fs::write(&path, TREES).expect("write");
            let f = FileWriter::update(&path).expect("update");
            f.remove(gone).expect("remove");
            for name in &on_them[..i] {
                f.remove(name).expect("remove");
            }
            f.finish().expect("update");
            free.push(gap_bytes(&path));
        }
        let last = free[on_them.len()] - free[on_them.len() - 1];
        assert!(last > baskets, "{gone}: {free:?}, {baskets}");
    }
}

/// A list with a tree, read from the file and written to it again, keeps the
/// tree's baskets; one copied has baskets of its own, and the old are freed.
#[test]
fn a_removed_tree_leaves_the_baskets_of_a_list_the_update_wrote() {
    let dir = Dir::new("lists");
    let path = dir.0.join("f.root");
    let from = File::from_source(TREES.to_vec()).expect("open");
    let baskets = from.tree("l").expect("l").branches()[0].compressed_bytes();
    let list = from.get_dyn("list").expect("list");
    let mut free = Vec::new();
    for how in 0..3 {
        std::fs::write(&path, TREES).expect("write");
        let f = FileWriter::update(&path).expect("update");
        match how {
            0 => f.put("again", &list).expect("put"),
            1 => f
                .mkdir("d")
                .and_then(|d| d.copy_from(&from, "list"))
                .expect("copy"),
            _ => {}
        }
        for name in ["l", "list", "info"] {
            f.remove(name).expect("remove");
        }
        f.finish().expect("update");
        free.push(gap_bytes(&path));
        if how == 1 {
            let file = File::open(&path).expect("open");
            assert!(file.check().expect("check").is_ok());
            let copy = format!("{:?}", file.get_dyn("d/list").expect("list"));
            let places = copy
                .split_once("(\"fBasketSeek\", Array(I64([")
                .expect("places")
                .1;
            let first = places.split(',').next().and_then(|n| n.parse().ok());
            assert!(
                first.is_some_and(|at: usize| at >= TREES.len()),
                "{first:?}"
            );
        }
    }
    assert!(free[0] + baskets <= free[2], "{free:?}");
    // But for a few bytes: the keys of the directory.
    assert!(free[1] + baskets > free[2], "{free:?}");
}

/// What a session's file holds under a name.
#[derive(Clone, Debug, PartialEq)]
enum Holds {
    Tree(Vec<Event>),
    Ntuple(Vec<Event>),
    Object(String),
}

/// Random updates of one file, `seed` says which: trees, `RNTuple`s and
/// objects written, extended, written again under another name, copied from
/// the file itself and removed, alone or with their directory; some of the
/// updates aborted. After each, everything left is what it was.
#[expect(
    clippy::too_many_lines,
    reason = "one arm for each thing an update does"
)]
fn session(path: &Path, seed: u64) {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state >> 33).expect("small") % n
    };
    let small = || TreeOptions::new().cluster_entries(40).basket_bytes(256);
    let mut held = std::collections::BTreeMap::<String, Holds>::new();
    FileWriter::create(path)
        .and_then(FileWriter::finish)
        .expect("create");
    let mut names = 0;
    for round in 0..8 {
        let before = held.clone();
        // As it was: on Windows, the lock of the update keeps readers out.
        let bytes = std::fs::read(path).expect("read");
        let old = File::from_source(bytes).expect("open");
        let f = FileWriter::update(path).expect("update");
        // The directories written to, which are not removed after.
        let mut written: Vec<String> = Vec::new();
        for _ in 0..=below(6) {
            names += 1;
            let dir = ["", "d/", "d/e/", "g/"][below(4)];
            let new = format!("{dir}n{names}");
            let pick = |held: &std::collections::BTreeMap<String, Holds>, i: usize| {
                held.iter().nth(i).map(|(k, v)| (k.clone(), v.clone()))
            };
            let some = (!held.is_empty())
                .then(|| below(held.len()))
                .and_then(|i| pick(&held, i));
            let rows: Vec<Event> = events(300).split_off(below(300));
            let step = format!("seed {seed}, round {round}, `{new}`, {some:?}");
            match (below(12), some) {
                (0 | 1, _) => {
                    let mut t = f.tree::<Event>(&new, small()).expect(&step);
                    t.extend(rows.clone()).expect(&step);
                    t.finish().expect(&step);
                    held.insert(new, Holds::Tree(rows));
                }
                (2, _) => {
                    let options = RNTupleOptions::new();
                    let mut t = f.rntuple::<Event>(&new, options).expect(&step);
                    t.extend(rows.clone()).expect(&step);
                    t.finish().expect(&step);
                    held.insert(new, Holds::Ntuple(rows));
                }
                (3, _) => {
                    let title = "t".repeat(below(500));
                    f.put(&new, &Named::new("o", &title)).expect(&step);
                    held.insert(new, Holds::Object(title));
                }
                (4 | 5, Some((name, _))) if before.get(&name) == held.get(&name) => {
                    // On the same baskets, or copied with its own.
                    let copy = below(3) == 0;
                    if matches!(held[&name], Holds::Ntuple(_)) || (copy && !dir.is_empty()) {
                        continue;
                    }
                    if copy {
                        let to = format!("c{names}");
                        let made = f.mkdir(&to).and_then(|d| d.copy_from(&old, &name));
                        made.expect(&step);
                        let last = name.rsplit('/').next().expect("a name");
                        held.insert(format!("{to}/{last}"), held[&name].clone());
                        written.push(format!("{to}/"));
                    } else {
                        let object = old.get_dyn(&name).expect(&step);
                        f.put(&new, &object).expect(&step);
                        held.insert(new, held[&name].clone());
                    }
                }
                (6 | 7, Some((name, is))) if before.get(&name) == Some(&is) => {
                    let extend = rhizoid_io::IfExists::Extend;
                    let all = match is {
                        Holds::Tree(all) => {
                            let options = small().if_exists(extend);
                            let mut t = f.tree::<Event>(&name, options).expect(&step);
                            t.extend(rows.clone()).expect(&step);
                            t.finish().expect(&step);
                            Holds::Tree([all, rows].concat())
                        }
                        Holds::Ntuple(all) => {
                            let options = RNTupleOptions::new().if_exists(extend);
                            let mut t = f.rntuple::<Event>(&name, options).expect(&step);
                            t.extend(rows.clone()).expect(&step);
                            t.finish().expect(&step);
                            Holds::Ntuple([all, rows].concat())
                        }
                        Holds::Object(_) => continue,
                    };
                    held.insert(name.clone(), all);
                    written.push(name);
                }
                (8..=10, Some((name, _))) => {
                    f.remove(&name).expect(&step);
                    held.remove(&name);
                    written.push(name);
                }
                (11, _) => {
                    let gone = ["d/", "d/e/", "g/"][below(3)];
                    let name = gone.trim_end_matches('/');
                    if old.root().subdir(name).is_ok()
                        && !written.iter().any(|w| w.starts_with(gone))
                    {
                        f.remove(name).expect(&step);
                        held.retain(|name, _| !name.starts_with(gone));
                        written.extend(["d/", "d/e/", "g/"].map(str::to_owned));
                    }
                }
                _ => {}
            }
            written.push(dir.to_owned());
        }
        if below(6) == 0 {
            f.abort().expect("abort");
            held = before;
        } else {
            f.finish().expect("update");
        }
        let file = File::open(path).expect("open");
        for (name, holds) in &held {
            let at = format!("seed {seed}, round {round}, `{name}`");
            let read = match holds {
                Holds::Tree(_) => {
                    let tree = file.tree(name).expect(&at);
                    let rows = tree.rows::<Event>().and_then(Iterator::collect);
                    Holds::Tree(rows.expect(&at))
                }
                Holds::Ntuple(_) => {
                    let ntuple = file.rntuple(name).expect(&at);
                    let rows = ntuple.rows::<Event>().and_then(Iterator::collect);
                    Holds::Ntuple(rows.expect(&at))
                }
                Holds::Object(_) => {
                    let object = file.get::<Named>(name).expect(&at);
                    Holds::Object(object.title().to_owned())
                }
            };
            assert!(read == *holds, "{at} changed");
        }
        let report = file.check().expect("check");
        assert!(report.is_ok(), "seed {seed}, round {round}: {report:?}");
    }
}

/// Whatever updates do, what is left reads as it was.
#[test]
fn random_sessions_keep_what_is_left() {
    let dir = Dir::new("sessions");
    for seed in 0..12 {
        session(&dir.0.join("f.root"), seed);
    }
}

/// Objects that compress a thousandfold, as empty histograms do, are read
/// all the same: a tree's baskets are freed beside them.
#[test]
fn a_tree_beside_objects_that_compress_well_is_freed() {
    let dir = Dir::new("compressible");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path).expect("create");
    let x: Vec<i32> = (0..5000).map(|i| i * 7919 % 10_007).collect();
    f.put_tree(
        "t",
        [("x", rhizoid_io::prelude::Column::from(x))],
        TreeOptions::new(),
    )
    .expect("tree");
    // More than 64 MiB and 64 times the file.
    let axis = || Axis::uniform(2200, 0.0, 1.0).expect("axis");
    for name in ["h1", "h2"] {
        f.put(name, &Hist2::<f64>::new(name, "", axis(), axis()))
            .expect("put");
    }
    f.finish().expect("close");
    let f = FileWriter::update(&path).expect("update");
    f.remove("t").expect("remove");
    f.finish().expect("finish");
    let free = File::open(&path)
        .and_then(|f| f.check())
        .expect("check")
        .gap_bytes;
    assert!(free > 5000, "{free}");
}
