//! Removing from a file: what is removed is gone and its space is free;
//! everything else reads as it did, before and after the space is reused.

use std::path::{Path, PathBuf};

use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, Root};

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
    rhizoid_io::create(path, |f| {
        f.put("a", &Named::new("a", "first"))?;
        f.put("b", &Named::new("b", "one"))?;
        f.put("b", &Named::new("b", "two"))?;
        let small = TreeOptions::new().cluster_entries(50).basket_bytes(256);
        let mut t = f.tree_with::<Event>("gone", small.clone())?;
        t.extend(events(1000))?;
        t.finish()?;
        let mut t = f.tree_with::<Event>("kept", small.clone())?;
        t.extend(events(300))?;
        t.finish()?;
        for name in ["nt_gone", "nt_kept"] {
            let mut nt = f.rntuple::<Event>(name)?;
            nt.extend(events(200))?;
            nt.finish()?;
        }
        let deep = f.mkdir("dir/deep")?;
        deep.put("n", &Named::new("n", "deep"))?;
        let mut t = deep.tree_with::<Event>("t", small)?;
        t.extend(events(400))?;
        t.finish()?;
        f.mkdir("dir")?.put("m", &Named::new("m", "in dir"))?;
        f.mkdir("other")?.put("o", &Named::new("o", "stays"))
    })
    .expect("write");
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

    rhizoid_io::update(&path, |f| {
        f.remove("a")?;
        f.remove("b;1")?;
        f.remove("gone")?;
        f.remove("nt_gone")?;
        f.remove("dir")
    })
    .expect("update");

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
        rhizoid_io::update(&path, |f| {
            for i in 0..20 {
                f.put(
                    &format!("new{round}_{i}"),
                    &Named::new("new", "in the gaps"),
                )?;
            }
            Ok::<(), rhizoid_io::Error>(())
        })
        .expect("update");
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
        rhizoid_io::update(&path, move |f| f.remove(name))
            .expect_err(name)
            .kind()
    };
    assert_eq!(kind("nope"), ErrorKind::NotFound);
    assert_eq!(kind("b;7"), ErrorKind::NotFound);
    assert_eq!(kind("b;x"), ErrorKind::InvalidPath);
    assert_eq!(kind("dir/nope"), ErrorKind::NotFound);
    assert_eq!(kind("dri/m"), ErrorKind::NotFound);
    // A directory this update has written to.
    let e = rhizoid_io::update(&path, |f| {
        f.mkdir("dir/deep")?.put("late", &Named::new("late", "t"))?;
        f.remove("dir")
    })
    .expect_err("written to");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);

    // An update that fails removes nothing.
    rhizoid_io::update(&path, |f| {
        f.remove("gone")?;
        Err::<(), _>(rhizoid_io::Error::custom("the body failed"))
    })
    .expect_err("body");
    assert_eq!(std::fs::read(&path).expect("read"), original);

    // In a directory, and in a file being created.
    rhizoid_io::update(&path, |f| f.remove("dir/m")).expect("update");
    let file = File::open(&path).expect("open");
    assert!(!file.contains("dir/m") && file.contains("dir/deep/n"));
    assert!(file.check().expect("check").is_ok());

    let fresh = dir.0.join("fresh.root");
    rhizoid_io::create(&fresh, |f| {
        f.put("x", &Named::new("x", "t"))?;
        f.put("y", &Named::new("y", "t"))?;
        f.remove("x")
    })
    .expect("create");
    let file = File::open(&fresh).expect("open");
    assert!(!file.contains("x") && file.contains("y"));
    assert!(file.check().expect("check").is_ok());
}
