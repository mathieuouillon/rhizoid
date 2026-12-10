//! Several cycles of a name: rhizoid lists them as ROOT does, the newest
//! first, wherever it writes a key list (a new file, an update, a
//! subdirectory, `compact`, `merge`), because ROOT's `Get("h")` reads the
//! first key of the name it finds. With `RHIZOID_ROOT`, ROOT reads the
//! newest cycle of each name (`tests/cross/root_newest_cycle.C`).

use std::path::{Path, PathBuf};

use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    Directory, File, FileWriter, IfExists, MergeOptions, ReadOptions, Repeated, Root,
    UpdateOptions, WriteOptions,
};

/// A directory of the test's files, removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-cycles-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }

    fn out(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// The keys of a directory in the order of its key list (`name;cycle`).
fn order(dir: &Directory) -> Vec<String> {
    dir.keys()
        .map(|k| format!("{};{}", k.name(), k.cycle()))
        .collect()
}

/// The title of what `name` names, as our reader reads it.
fn title(dir: &Directory, name: &str) -> String {
    let n: Named = dir.get(name).expect("named");
    n.title().to_owned()
}

/// The order of keys of the root directory and of `d`.
fn orders(path: &Path) -> (Vec<String>, Vec<String>) {
    let file = File::open(path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{}: {report:?}", path.display());
    let d = file.root().subdir("d").expect("d");
    (order(&file.root()), order(&d))
}

/// Writes a `Named` of `title` as `name` in directory `dir` (`""`: the top).
fn put(f: &FileWriter, dir: &str, name: &str, title: &str) -> rhizoid_io::Result<()> {
    let n = Named::new(name, title);
    if dir.is_empty() {
        f.put(name, &n)
    } else {
        f.mkdir(dir)?.put(name, &n)
    }
}

/// Writes `a` twice at the top and in `d`, with `b` between.
fn two_cycles(path: &Path) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    put(&f, "", "a", "first").expect("write");
    put(&f, "", "b", "only").expect("write");
    put(&f, "d", "a", "first in d").expect("write");
    put(&f, "", "a", "second").expect("write");
    put(&f, "d", "a", "second in d").expect("write");
    f.finish().expect("write");
}

/// ROOT's view of a file, at the top and in directory `sub`: its key lists
/// and what `Get` returns.
fn root_reads(path: &Path, sub: &str) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_newest_cycle.C");
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\", \"{sub}\")",
            script.display(),
            // A C++ string: `\\` would be an escape.
            path.display().to_string().replace('\\', "/")
        ))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "ROOT failed: {stderr}");
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(
            !(line.contains("Error in <") || line.contains("Warning in <")),
            "ROOT complained on {}: {line}",
            path.display()
        );
    }
    Some(stdout)
}

/// ROOT lists the keys of the top and of `d` as `keys` says, and `Get`
/// returns the titles of `gets` (`"path/name title"`).
fn root_agrees(path: &Path, keys: &[&str], gets: &[&str]) {
    let Some(read) = root_reads(path, "d") else {
        return;
    };
    for line in keys.iter().map(|k| format!("KEYS {k}")) {
        assert!(
            read.lines().any(|l| l == line),
            "{}: {line}\n{read}",
            path.display()
        );
    }
    for line in gets.iter().map(|g| format!("GET {g}")) {
        assert!(
            read.lines().any(|l| l == line),
            "{}: {line}\n{read}",
            path.display()
        );
    }
}

#[test]
fn new_files_list_the_newest_cycle_first() {
    let dir = Dir::new("create");
    let path = dir.out("created.root");
    two_cycles(&path);
    let (top, d) = orders(&path);
    assert_eq!(top, ["a;2", "a;1", "b;1", "d;1"]);
    assert_eq!(d, ["a;2", "a;1"]);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(title(&file.root(), "a"), "second");
    assert_eq!(title(&file.root(), "a;1"), "first");
    assert_eq!(
        title(&file.root().subdir("d").expect("d"), "a"),
        "second in d"
    );
    root_agrees(
        &path,
        &[" a;2 a;1 b;1 d;1", "d a;2 a;1"],
        &["/a second", "/b only", "d/a second in d"],
    );
}

#[test]
fn updates_list_the_newest_cycle_first() {
    let dir = Dir::new("update");
    let path = dir.out("updated.root");
    two_cycles(&path);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    put(&f, "", "a", "third").expect("update");
    put(&f, "d", "a", "third in d").expect("update");
    put(&f, "", "b", "again").expect("update");
    // A cycle removed leaves the others in their order.
    f.remove("a;2").expect("update");
    f.finish().expect("update");
    let (top, d) = orders(&path);
    assert_eq!(top, ["a;3", "a;1", "b;2", "b;1", "d;1"]);
    assert_eq!(d, ["a;3", "a;2", "a;1"]);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.contains("a;2"));
    assert_eq!(title(&file.root(), "a"), "third");
    assert_eq!(title(&file.root(), "b"), "again");
    assert_eq!(
        title(&file.root().subdir("d").expect("d"), "a"),
        "third in d"
    );
    root_agrees(
        &path,
        &[" a;3 a;1 b;2 b;1 d;1", "d a;3 a;2 a;1"],
        &["/a third", "/b again", "d/a third in d"],
    );
}

/// `root_dirs.root` (ROOT's) has `n;1` at the top and in `a`: a new cycle
/// goes before it, where ROOT itself puts it.
#[test]
fn updates_of_roots_files_list_the_newest_cycle_first() {
    let dir = Dir::new("theirs");
    let path = dir.out("theirs.root");
    std::fs::copy(data("root_dirs.root"), &path).expect("copy");
    let (top_before, a_before) = {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let a = order(&file.root().subdir("a").expect("a"));
        (order(&file.root()), a)
    };
    assert_eq!(top_before.first().map(String::as_str), Some("n;1"));
    assert_eq!(a_before.first().map(String::as_str), Some("n;1"));
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    put(&f, "", "n", "top, cycle 2").expect("update");
    put(&f, "a", "n", "in a, cycle 2").expect("update");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let a = file.root().subdir("a").expect("a");
    let newest_first = |before: &[String]| {
        let mut want = vec!["n;2".to_owned()];
        want.extend_from_slice(before);
        want
    };
    let (top, inside) = (newest_first(&top_before), newest_first(&a_before));
    assert_eq!(order(&file.root()), top);
    assert_eq!(order(&a), inside);
    assert_eq!(title(&file.root(), "n"), "top, cycle 2");
    assert_eq!(title(&a, "n"), "in a, cycle 2");
    if let Some(read) = root_reads(&path, "a") {
        for line in [
            format!("KEYS  {}", top.join(" ")),
            format!("KEYS a {}", inside.join(" ")),
            "GET /n top, cycle 2".to_owned(),
            "GET a/n in a, cycle 2".to_owned(),
        ] {
            assert!(read.lines().any(|l| l == line), "{line}\n{read}");
        }
    }
}

/// `compact` keeps the order; `merge` lists the cycles it makes newest
/// first.
#[test]
fn copies_list_the_newest_cycle_first() {
    let dir = Dir::new("copies");
    let path = dir.out("to_copy.root");
    two_cycles(&path);
    let compacted = dir.out("compacted.root");
    rhizoid_io::compact(&path, &compacted, rhizoid_io::CompactOptions::new()).expect("compact");
    let (top, d) = orders(&compacted);
    assert_eq!(top, ["a;2", "a;1", "b;1", "d;1"]);
    assert_eq!(d, ["a;2", "a;1"]);
    root_agrees(
        &compacted,
        &[" a;2 a;1 b;1 d;1", "d a;2 a;1"],
        &["/a second", "d/a second in d"],
    );

    // Merged, each file gives the last cycle of a name, as a new cycle.
    let other = dir.out("other.root");
    let f = FileWriter::create(&other, WriteOptions::new()).expect("write");
    put(&f, "", "a", "other").expect("write");
    put(&f, "d", "a", "other in d").expect("write");
    f.finish().expect("write");
    let merged = dir.out("merged.root");
    rhizoid_io::merge(
        [&path, &other],
        &merged,
        MergeOptions::new().repeated(Repeated::Cycles),
    )
    .expect("merge");
    let (top, d) = orders(&merged);
    assert_eq!(top, ["a;2", "a;1", "b;1", "d;1"]);
    assert_eq!(d, ["a;2", "a;1"]);
    let file = File::open(&merged, ReadOptions::new()).expect("open");
    let (root, d) = (file.root(), file.root().subdir("d").expect("d"));
    assert_eq!(title(&root, "a"), "other");
    assert_eq!(title(&root, "a;1"), "second");
    assert_eq!(title(&d, "a"), "other in d");
    assert_eq!(title(&d, "a;1"), "second in d");
    root_agrees(
        &merged,
        &[" a;2 a;1 b;1 d;1", "d a;2 a;1"],
        &["/a other", "d/a other in d"],
    );
}

#[derive(Root, Debug, PartialEq, Clone)]
struct X {
    x: i32,
}

/// A tree extended in an update is a new cycle, listed first: what it goes
/// on from is that cycle's, not that of the key listed last, which a later
/// removal must not free.
#[test]
fn extended_trees_are_listed_first() {
    let dir = Dir::new("extend");
    let path = dir.out("extend.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<X>("t", TreeOptions::new()).expect("write");
    t.extend((0..20).map(|x| X { x }).collect::<Vec<_>>())
        .expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
    put(&f, "", "b", "after t").expect("extend");
    let mut t = f
        .tree::<X>("t", TreeOptions::new().if_exists(IfExists::Extend))
        .expect("extend");
    t.extend((20..30).map(|x| X { x }).collect::<Vec<_>>())
        .expect("extend");
    t.finish().expect("extend");
    f.remove("b").expect("extend");
    f.finish().expect("extend");
    // Small objects go into what was freed.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("fill");
    for i in 0..20 {
        put(&f, "", &format!("n{i}"), "x").expect("fill");
    }
    f.finish().expect("fill");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(order(&file.root()).first().map(String::as_str), Some("t;2"));
    let x: Vec<i32> = (file.tree("t").expect("t").column::<i32>("x").expect("x"))
        .read(..)
        .expect("read");
    assert_eq!(x, (0..30).collect::<Vec<_>>());
}
