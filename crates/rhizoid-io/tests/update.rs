//! Subdirectories and update mode: what a file holds after an update,
//! checked with our reader and, with `RHIZOID_ROOT`, with ROOT 6.42, which
//! must read our updated files without a warning and update them itself
//! afterwards (`tests/cross/root_dirs.C`). The crash harness is in
//! `crash.rs`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Scalars;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::tree::{TreeOptions, TreeWriter};
use rhizoid_io::{
    Directory, DynObject, ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, Value,
    WriteOptions,
};

#[path = "support/corpus.rs"]
mod corpus;
mod support;

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhizoid-update-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join(name)
}

fn copy_of(fixture: &str, name: &str) -> PathBuf {
    let path = out(name);
    std::fs::copy(data(fixture), &path).expect("copy");
    path
}

/// Everything a file holds, as we read it: every directory and key
/// (`path;cycle class`), every `TNamed`'s title, every tree's entries.
fn dump(path: &Path) -> String {
    fn walk(dir: &Directory, out: &mut String) {
        let mut keys: Vec<(String, u16, String)> = dir
            .keys()
            .map(|k| (k.name().to_owned(), k.cycle(), k.class_name().to_owned()))
            .collect();
        keys.sort();
        for (name, cycle, class) in keys {
            let full = if dir.path().is_empty() {
                name.clone()
            } else {
                format!("{}/{name}", dir.path())
            };
            let _ = writeln!(out, "KEY {full};{cycle} {class}");
            match class.as_str() {
                "TDirectory" | "TDirectoryFile" => {
                    walk(&dir.subdir(&name).expect("subdir"), out);
                }
                "TNamed" => {
                    let n: Named = dir.get(&format!("{name};{cycle}")).expect("named");
                    let _ = writeln!(out, "NAMED {full} {}", n.title());
                }
                "TTree" => {
                    let t = dir.tree(&format!("{name};{cycle}")).expect("tree");
                    let x: Vec<i32> = t.column::<i32>("x").expect("x").read(..).expect("read");
                    let _ = writeln!(out, "TREE {full} {x:?} {:?}", t.clusters());
                }
                _ => {
                    dir.get_dyn(&format!("{name};{cycle}")).expect("object");
                }
            }
        }
    }
    let file = File::open(path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{}: {report:?}", path.display());
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    let mut s = String::new();
    walk(&file.root(), &mut s);
    s
}

#[test]
fn subdirectories_are_written_and_read_back() {
    let path = out("dirs.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("n", &Named::new("n", "top")).expect("write");
    let a = f.mkdir("a").expect("write");
    a.put("n", &Named::new("n", "in a")).expect("write");
    a.mkdir("b")
        .expect("write")
        .put("n", &Named::new("n", "in a/b"))
        .expect("write");
    f.mkdir("c").expect("write");
    // mkdir finds what exists.
    f.mkdir("a/b")
        .expect("write")
        .put("m", &Named::new("m", "also in a/b"))
        .expect("write");
    f.finish().expect("write");
    assert_eq!(
        dump(&path),
        "KEY a;1 TDirectory\nKEY a/b;1 TDirectory\nKEY a/b/m;1 TNamed\nNAMED a/b/m also in a/b\n\
         KEY a/b/n;1 TNamed\nNAMED a/b/n in a/b\nKEY a/n;1 TNamed\nNAMED a/n in a\nKEY c;1 TDirectory\n\
         KEY n;1 TNamed\nNAMED n top\n"
    );
}

#[test]
fn we_read_roots_directories_empty_ones_included() {
    let s = dump(&data("root_dirs.root"));
    assert!(s.contains("KEY c;1 TDirectory\n"), "{s}");
    assert!(s.contains("NAMED a/b/n in a/b\n"), "{s}");
}

/// An update adds to the root, to existing subdirectories (moved
/// copy-on-write) and to new ones, keeping all that was there.
fn update_dirs(path: &Path) {
    let f = FileWriter::update(path, UpdateOptions::new()).expect("update");
    f.put("added", &Named::new("added", "at the top"))
        .expect("update");
    f.mkdir("a/b")
        .expect("update")
        .put("u", &Named::new("u", "updated a/b"))
        .expect("update");
    f.mkdir("e/f")
        .expect("update")
        .put("u", &Named::new("u", "new e/f"))
        .expect("update");
    f.put("n", &Named::new("n", "top, cycle 2"))
        .expect("update");
    f.finish().expect("update");
}

const ADDED: &str = "KEY a/b/u;1 TNamed\nNAMED a/b/u updated a/b\n";

#[test]
fn updates_keep_what_was_there() {
    for fixture in ["root_dirs.root", "ours"] {
        let path = if fixture == "ours" {
            let p = out("ours_dirs.root");
            let f = FileWriter::create(&p, WriteOptions::new()).expect("write");
            f.put("n", &Named::new("n", "top")).expect("write");
            f.mkdir("a/b")
                .expect("write")
                .put("n", &Named::new("n", "in a/b"))
                .expect("write");
            f.mkdir("c").expect("write");
            f.finish().expect("write");
            p
        } else {
            copy_of(fixture, "root_dirs_updated.root")
        };
        let before = dump(&path);
        update_dirs(&path);
        let after = dump(&path);
        for line in before.lines() {
            assert!(after.contains(line), "{fixture}: lost {line}\n{after}");
        }
        for line in [
            "KEY added;1 TNamed",
            "NAMED added at the top",
            "KEY e;1 TDirectory",
            "KEY e/f;1 TDirectory",
            "NAMED e/f/u new e/f",
            "KEY n;2 TNamed",
            "NAMED n top, cycle 2",
        ] {
            assert!(after.contains(line), "{fixture}: missing {line}\n{after}");
        }
        assert!(after.contains(ADDED), "{after}");
        // A second update finds what the first one moved.
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("second update");
        f.mkdir("a/b")
            .expect("second update")
            .put("v", &Named::new("v", "second"))
            .expect("second update");
        f.finish().expect("second update");
        let again = dump(&path);
        assert!(again.contains("NAMED a/b/v second"), "{again}");
        assert!(again.contains(ADDED), "{again}");
    }
}

#[test]
fn a_failed_update_changes_nothing() {
    let path = copy_of("root_dirs.root", "failed.root");
    let original = std::fs::read(&path).expect("read");
    let before = dump(&path);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    f.put("x", &Named::new("x", "never committed"))
        .expect("put");
    f.mkdir("a/z").expect("mkdir");
    f.abort().expect("abort");
    // What the update appended is given back: the file is as it was.
    let after = std::fs::read(&path).expect("read");
    assert_eq!(after, original);
    assert_eq!(dump(&path), before);
}

/// Only `abort` undoes an update. Dropped without `finish` or `abort`, an
/// update in place does no I/O: the file keeps what it appended, past the
/// end the file refers to, and reads as it was. `abort`, after a body
/// that failed, then gives it back the size it had when it was opened;
/// the next committed update gives back the rest.
#[test]
fn a_dropped_update_is_not_undone() {
    let path = copy_of("root_dirs.root", "dropped_in_place.root");
    let original = std::fs::read(&path).expect("read");
    let before = dump(&path);
    let w = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    // Many bytes, which compression does not make few.
    let long: String = (0..20_000_u32)
        .map(|i| {
            char::from(b'a' + u8::try_from(i.wrapping_mul(2_654_435_761) >> 27).unwrap_or(0) % 26)
        })
        .collect();
    w.put("y", &Named::new("y", &long)).expect("put");
    drop(w);
    let left = std::fs::read(&path).expect("read");
    assert!(left.len() > original.len(), "what was appended stays");
    assert!(
        left[..original.len()] == original[..],
        "the file's own bytes"
    );
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    assert!(!file.contains("y"));
    drop(file);
    assert_eq!(dump(&path), before);

    // The lock went with the writer. A body that fails, then `abort`:
    // the file gets back the size it had when it was opened (what was
    // left past its end is written over, from the end the file refers
    // to), and reads as it was.
    let w = FileWriter::update(&path, UpdateOptions::new()).expect("unlocked");
    let body = || -> rhizoid_io::Result<()> {
        w.put("z", &Named::new("z", "aborted"))?;
        Err(rhizoid_io::Error::custom("the body failed"))
    };
    assert!(body().is_err());
    w.abort().expect("abort");
    let aborted = std::fs::read(&path).expect("read");
    assert_eq!(aborted.len(), left.len());
    assert!(
        aborted[..original.len()] == original[..],
        "the file's own bytes"
    );
    assert_eq!(dump(&path), before);

    // An update committed afterwards reads whole, and the file ends where
    // it says it does: what was left past its end is given back.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("n", &Named::new("n", "after")).expect("update");
    f.finish().expect("update");
    let len = std::fs::metadata(&path).expect("stat").len();
    assert!(len < left.len() as u64, "{len} bytes, {} left", left.len());
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.header().end().get(), len);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    assert!(!file.contains("y"));
    assert_eq!(file.get::<Named>("n").expect("n").title(), "after");
}

/// The copy of a `copy_on_write` update is made new: what is at its name,
/// a copy an earlier update left or a link, is removed, not written
/// through, and the link's target is untouched.
#[test]
fn a_copy_is_made_new_whatever_is_at_its_name() {
    let path = copy_of("root_dirs.root", "stale_cow.root");
    let copy = path.with_file_name(".stale_cow.root.rhizoid-update");
    let options = UpdateOptions::default().copy_on_write(true);
    std::fs::write(&copy, b"left by an update dropped before").expect("stale copy");
    let f = FileWriter::update(&path, options).expect("open");
    f.put("x", &Named::new("x", "over a stale copy"))
        .expect("update");
    f.finish().expect("update");
    assert!(!copy.exists());
    assert!(dump(&path).contains("NAMED x over a stale copy"));

    #[cfg(unix)]
    {
        let target = out("stale_cow_target.bin");
        std::fs::write(&target, b"not to be written").expect("target");
        std::os::unix::fs::symlink(&target, &copy).expect("link");
        let f = FileWriter::update(&path, options).expect("open");
        f.put("y", &Named::new("y", "not through a link"))
            .expect("update");
        f.finish().expect("update");
        assert!(
            std::fs::symlink_metadata(&copy).is_err(),
            "the link is gone"
        );
        assert_eq!(
            std::fs::read(&target).expect("target"),
            b"not to be written"
        );
        assert!(dump(&path).contains("NAMED y not through a link"));
    }

    // What cannot be removed is said, and the file is left as it was.
    let before = std::fs::read(&path).expect("read");
    std::fs::create_dir(&copy).expect("a directory at the copy's name");
    let e = FileWriter::update(&path, options).expect_err("a directory is not removed");
    assert!(
        e.to_string()
            .contains("remove the copy an earlier update left"),
        "{e}"
    );
    assert_eq!(std::fs::read(&path).expect("read"), before);
    std::fs::remove_dir(&copy).expect("remove the directory");
}

/// A `copy_on_write` update dropped without `finish` or `abort` leaves
/// its copy, `.NAME.rhizoid-update`, and the file untouched; the next
/// `copy_on_write` update writes over the copy, and removes it.
#[test]
fn a_dropped_copy_on_write_update_leaves_its_copy() {
    let path = copy_of("root_dirs.root", "dropped_cow.root");
    let copy = path.with_file_name(".dropped_cow.root.rhizoid-update");
    let original = std::fs::read(&path).expect("read");
    let options = UpdateOptions::default().copy_on_write(true);
    let w = FileWriter::update(&path, options).expect("open");
    w.put("y", &Named::new("y", "dropped")).expect("put");
    drop(w);
    assert!(copy.exists(), "the copy is left");
    assert_eq!(std::fs::read(&path).expect("read"), original);

    let f = FileWriter::update(&path, options).expect("unlocked");
    f.put("n", &Named::new("n", "after")).expect("update");
    f.finish().expect("update");
    assert!(!copy.exists());
    let after = dump(&path);
    assert!(after.contains("NAMED n after"), "{after}");
    assert!(!after.contains("dropped"), "{after}");
}

/// `abort` removes the copy of a `copy_on_write` update, and reports it
/// when that fails, naming the copy.
#[test]
fn abort_removes_the_copy_and_says_when_it_cannot() {
    let path = copy_of("root_dirs.root", "abort_cow.root");
    let copy = path.with_file_name(".abort_cow.root.rhizoid-update");
    let before = dump(&path);
    let options = UpdateOptions::default().copy_on_write(true);
    let w = FileWriter::update(&path, options).expect("open");
    w.put("x", &Named::new("x", "aborted")).expect("put");
    assert!(copy.exists());
    w.abort().expect("abort");
    assert!(!copy.exists());
    assert_eq!(dump(&path), before);

    let w = FileWriter::update(&path, options).expect("open");
    std::fs::remove_file(&copy).expect("remove the copy");
    let e = w.abort().expect_err("no copy to remove");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    let gone = std::fs::remove_file(&copy).expect_err("no copy");
    assert_eq!(
        e.to_string(),
        format!(
            "cannot remove the update's copy `{}`: {gone}",
            copy.display()
        )
    );
    assert_eq!(dump(&path), before);
}

/// What an update does that is undone: a directory, a tree of several
/// clusters, finished, and a dropped writer.
fn undone_work(f: &FileWriter) -> rhizoid_io::Result<()> {
    f.mkdir("made/here")?;
    let mut t = f.tree::<X>("clusters", TreeOptions::new().cluster_entries(1))?;
    t.extend((0..5).map(|x| X { x }))?;
    t.finish()?;
    let mut t = f.tree::<X>("made/dropped", TreeOptions::new())?;
    t.fill(X { x: 1 })?;
    drop(t);
    Ok(())
}

/// A writer dropped in an update fails it, in place or on a copy: the file
/// is as it was, byte for byte, the copy is gone, and the file can be
/// updated again.
#[test]
fn dropped_writers_leave_an_update_undone() {
    let message = "the writer of `made/dropped` was dropped before `finish`, so it is not in \
                   the file, and the update was not committed; call `finish` on every writer \
                   before finishing the file";
    for copy_on_write in [false, true] {
        let name = format!("dropped_{copy_on_write}.root");
        let path = copy_of("root_dirs.root", &name);
        let copy = path.with_file_name(format!(".{name}.rhizoid-update"));
        let original = std::fs::read(&path).expect("read");
        let options = UpdateOptions::default().copy_on_write(copy_on_write);

        // With `finish`.
        let w = FileWriter::update(&path, options).expect("open");
        undone_work(&w).expect("work");
        assert_eq!(copy.exists(), copy_on_write);
        let e = w.finish().expect_err("dropped");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(e.object_path(), Some("made/dropped"));
        assert_eq!(e.to_string(), message);
        assert!(!copy.exists());
        assert_eq!(std::fs::read(&path).expect("read"), original);

        // And with `abort`, which is not an error.
        let w = FileWriter::update(&path, options).expect("open again");
        undone_work(&w).expect("work");
        w.abort().expect("abort");
        assert!(!copy.exists());
        assert_eq!(std::fs::read(&path).expect("read"), original);

        // The lock is released each time.
        let f = FileWriter::update(&path, options).expect("open again");
        f.put("n", &Named::new("n", "after")).expect("update");
        f.finish().expect("update");
        assert!(dump(&path).contains("NAMED n after"));
    }
}

/// A panic during an update, with a writer open: nothing is
/// committed, nor undone (nothing runs in a `Drop`), and the lock is
/// released. The file reads as it was; a `copy_on_write` update leaves
/// its copy, and the file untouched.
#[test]
fn a_panic_in_an_update_leaves_the_file_reading_as_it_was() {
    for copy_on_write in [false, true] {
        let name = format!("panicked_{copy_on_write}.root");
        let path = copy_of("root_dirs.root", &name);
        let copy = path.with_file_name(format!(".{name}.rhizoid-update"));
        let original = std::fs::read(&path).expect("read");
        let before = dump(&path);
        let options = UpdateOptions::default().copy_on_write(copy_on_write);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let f = FileWriter::update(&path, options).expect("open");
            f.put("x", &Named::new("x", "never")).expect("put");
            let mut t = f.tree::<X>("t", TreeOptions::new()).expect("tree");
            t.fill(X { x: 1 }).expect("fill");
            assert!(t.is_empty(), "the panic, before the writers are finished");
        }));
        assert!(panicked.is_err());
        assert_eq!(copy.exists(), copy_on_write);
        if copy_on_write {
            assert_eq!(std::fs::read(&path).expect("read"), original);
            std::fs::remove_file(&copy).expect("remove the copy");
        }
        assert_eq!(dump(&path), before);
        FileWriter::update(&path, UpdateOptions::new())
            .expect("unlocked")
            .abort()
            .expect("abort");
    }
}

/// An update of a sink is undone by `abort`, through the sink: the file
/// gets its size back. Dropped without `abort`, it is not (nothing is
/// written from a `Drop` to a sink): what it appended stays past the old
/// end, which the file does not refer to, so it reads as it was.
#[test]
fn abort_gives_a_sink_its_size_back_and_a_drop_does_not() {
    use rhizoid_io::WriteAt as _;
    use rhizoid_io::io::MemorySink;
    let original = std::fs::read(data("root_dirs.root")).expect("read");
    let mut sink = MemorySink::new();
    sink.write_all_at(rhizoid_io::FileOffset::new(0), &original)
        .expect("write");
    let w = FileWriter::update_in(original.clone(), sink.clone(), UpdateOptions::default())
        .expect("open");
    w.put("x", &Named::new("x", "appended")).expect("put");
    assert!(sink.len() > original.len(), "appended");
    w.abort().expect("abort");
    assert_eq!(sink.to_vec(), original, "undone");

    let w = FileWriter::update_in(original.clone(), sink.clone(), UpdateOptions::default())
        .expect("open");
    w.put("x", &Named::new("x", "appended")).expect("put");
    drop(w);
    let bytes = sink.to_vec();
    assert!(bytes.len() > original.len(), "appended, not undone");
    assert_eq!(bytes[..original.len()], original[..]);
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    assert!(!file.contains("x"));
}

/// `abort` of a new file leaves it as written, unfinished.
#[test]
fn abort_leaves_a_new_file_unfinished() {
    let path = out("abort_new.root");
    let w = FileWriter::create(&path, WriteOptions::new()).expect("create");
    w.put("x", &Named::new("x", "t")).expect("put");
    w.abort().expect("abort");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.diagnostics().is_empty(), "not closed, recovered");
    assert!(file.contains("x"));
}

#[test]
fn new_classes_join_the_streamer_info() {
    let path = out("union.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("n", &Named::new("n", "named")).expect("write");
    f.finish().expect("write");
    let h = Hist1::<f64>::new(
        "h",
        "a histogram",
        Axis::uniform(4, 0.0, 1.0).expect("axis"),
    )
    .with_values_flow(vec![0.0, 1.0, 2.0, 3.0, 4.0, 0.0])
    .expect("values");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("h", &h).expect("update");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let classes: Vec<String> = file
        .streamer_infos()
        .expect("infos")
        .iter()
        .map(|i| i.class_name().to_owned())
        .collect();
    for c in ["TNamed", "TH1D", "TH1", "TAxis"] {
        assert!(
            classes.iter().any(|x| x == c),
            "{c} missing from {classes:?}"
        );
    }
    let back: Hist1<f64> = file.get("h").expect("h");
    assert_eq!(back.values_flow(), h.values_flow());
}

#[derive(Root, Debug, PartialEq, Clone)]
struct X {
    x: i32,
}

#[derive(Root)]
struct Y {
    y: f32,
}

#[test]
fn trees_are_extended_as_a_new_cycle() {
    let path = out("extend.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<X>("t", TreeOptions::new()).expect("write");
    t.extend((0..20).map(|x| X { x }).collect::<Vec<_>>())
        .expect("write");
    t.finish().expect("write");
    let mut d = f
        .mkdir("d")
        .expect("write")
        .tree::<X>("t", TreeOptions::new())
        .expect("write");
    d.fill(&X { x: -1 }).expect("write");
    d.finish().expect("write");
    f.finish().expect("write");
    for (round, more) in [(1, 20..35), (2, 35..40)] {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        let mut t = f
            .tree::<X>(
                "t",
                TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
            )
            .expect("update");
        for x in more.clone() {
            t.fill(&X { x }).expect("update");
        }
        t.finish().expect("update");
        let extend = TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
        let mut d = f
            .mkdir("d")
            .expect("update")
            .tree::<X>("t", extend)
            .expect("update");
        d.fill(X { x: -1 - round }).expect("update");
        d.finish().expect("update");
        f.finish().expect("update");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let cycles: Vec<u16> = file
            .keys()
            .filter(|k| k.name() == "t")
            .map(|k| k.cycle())
            .collect();
        assert_eq!(
            cycles,
            [u16::try_from(round + 1).expect("cycle")],
            "the old cycle is replaced"
        );
        let t = file.tree("t").expect("tree");
        let x: Vec<i32> = t.column::<i32>("x").expect("x").read(..).expect("read");
        assert_eq!(x, (0..more.end).collect::<Vec<_>>());
        // The old entries are one cluster, each update's one more.
        let ends: Vec<u64> = t.clusters().iter().map(|c| c.end).collect();
        assert_eq!(
            ends,
            if round == 1 {
                vec![20, 35]
            } else {
                vec![20, 35, 40]
            }
        );
        let d = file.tree("d/t").expect("tree");
        let x: Vec<i32> = d.column::<i32>("x").expect("x").read(..).expect("read");
        assert_eq!(x, (0..=round).map(|r| -1 - r).collect::<Vec<_>>());
    }
    // Other rows do not fit.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f
        .tree::<Y>(
            "t",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect_err("other branches");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(!e.to_string().contains("dropped"), "{e}");
}

#[derive(Root, Debug, PartialEq, Clone)]
struct Labelled {
    x: i32,
    s: String,
}

fn labelled(xs: core::ops::Range<i32>, len: usize) -> Vec<Labelled> {
    xs.map(|x| Labelled {
        x,
        s: "s".repeat(len),
    })
    .collect()
}

fn member(o: &DynObject, name: &str) -> Value {
    o.get(name).cloned().unwrap_or(Value::Null)
}

/// The objects of a `TObjArray` member.
fn objects(o: &DynObject, name: &str) -> Vec<DynObject> {
    member(o, name)
        .as_object()
        .and_then(|a| a.get("fObjects"))
        .and_then(Value::as_list)
        .map(|l| l.iter().filter_map(Value::as_object).cloned().collect())
        .unwrap_or_default()
}

/// After each extension, the tree object describes its clusters (as
/// ranges, and `fAutoFlush` for what follows them) and the longest string
/// of a branch whose strings got shorter; its byte totals add up.
#[test]
fn extended_trees_keep_their_metadata() {
    let path = out("extend_meta.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Labelled>("t", TreeOptions::default().cluster_entries(8))
        .expect("write");
    t.extend(labelled(0..20, 5)).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let extend = |rows: Vec<Labelled>| {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        let mut t = f
            .tree::<Labelled>(
                "t",
                TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
            )
            .expect("update");
        t.extend(&rows).expect("update");
        t.finish().expect("update");
        f.finish().expect("update");
    };
    let tree = || -> DynObject {
        File::open(&path, ReadOptions::new())
            .expect("open")
            .get("t")
            .expect("tree")
    };
    let clusters = |t: &DynObject| {
        let n = usize::try_from(member(t, "fNClusterRange").as_i64().expect("n")).expect("n");
        let cut = |m: &str| -> Vec<i64> {
            let a = member(t, m);
            let a = a.as_array().expect("array");
            (0..n)
                .map(|i| a.get(i).and_then(|v| v.as_i64()).expect("i"))
                .collect()
        };
        (
            cut("fClusterRangeEnd"),
            cut("fClusterSize"),
            member(t, "fAutoFlush").as_i64(),
        )
    };
    // Clusters of 8: no range needed.
    assert_eq!(clusters(&tree()), (vec![], vec![], Some(8)));
    extend(labelled(20..30, 3));
    // The old clusters become a range; the new one follows.
    assert_eq!(clusters(&tree()), (vec![19], vec![8], Some(10)));
    extend(labelled(30..35, 2));
    assert_eq!(clusters(&tree()), (vec![19, 29], vec![8, 10], Some(5)));

    let s = objects(&tree(), "fBranches")
        .into_iter()
        .find(|b| b.get("fName").and_then(Value::as_str) == Some("s"))
        .expect("branch s");
    let leaf = objects(&s, "fLeaves").into_iter().next().expect("its leaf");
    assert_eq!(leaf.class(), "TLeafC");
    assert_eq!(
        member(&leaf, "fLen").as_i64(),
        Some(6),
        "the longest, 5, kept"
    );
    support::accounting::check_byte_totals(&path, "t");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    let read: Vec<Labelled> = file
        .tree("t")
        .expect("tree")
        .rows()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    let mut all = labelled(0..20, 5);
    all.extend(labelled(20..30, 3));
    all.extend(labelled(30..35, 2));
    assert_eq!(read, all);
}

#[derive(Root, Debug, PartialEq, Clone)]
struct Described {
    run: i32,
    #[root(count = "n")]
    x: Vec<f32>,
    label: String,
}

/// Adds rows to the tree `events` of `root_described_tree.root`.
fn extend_described(path: &Path, options: TreeOptions) {
    let f = FileWriter::update(path, UpdateOptions::new()).expect("update");
    let options = options.if_exists(rhizoid_io::IfExists::Extend);
    let mut t = f.tree::<Described>("events", options).expect("extend");
    for (run, items) in [(20, 4), (21, 1)] {
        t.fill(Described {
            run,
            x: vec![0.25; items],
            label: "new".to_owned(),
        })
        .expect("fill");
    }
    t.finish().expect("finish");
    f.finish().expect("commit");
}

/// What of the tree and its branches is not the same in `a` and `b`, by the
/// names of the members: `x.fEntries` for one of the branch `x`.
fn differences(a: &DynObject, b: &DynObject, at: &str, out: &mut Vec<String>) {
    for (o, p) in a.bases().iter().zip(b.bases()) {
        differences(o, p, at, out);
    }
    assert_eq!(a.members().count(), b.members().count(), "{at}");
    for ((name, v), (other, w)) in a.members().zip(b.members()) {
        assert_eq!(name, other);
        if ["fBranches", "fLeaves"].contains(&name) {
            let (a, b) = (objects(a, name), objects(b, name));
            assert_eq!(a.len(), b.len(), "{at}{name}");
            for (o, p) in a.iter().zip(&b) {
                assert_eq!(o.class(), p.class());
                let kind = if name == "fLeaves" { "leaf " } else { "" };
                let name = o.str("fName").expect("a name");
                differences(o, p, &format!("{at}{kind}{name}."), out);
            }
        } else if v.with_canonical_ids() != w.with_canonical_ids() {
            out.push(format!("{at}{name}"));
        }
    }
}

/// A tree that is extended keeps what describes it: only what counts its
/// entries, or lists their baskets, changes. Its index, which would say
/// that the new entries are not there, is left out, and its table of
/// references has a row for each new entry.
#[test]
fn extended_trees_keep_what_describes_them() {
    let path = copy_of("root_described_tree.root", "described.root");
    let tree = |path: &Path| {
        let file = File::open(path, ReadOptions::new()).expect("open");
        file.get_dyn("events").expect("events")
    };
    let before = tree(&path);
    assert!(!member(&before, "fTreeIndex").is_null());
    assert!(!member(&before, "fBranchRef").is_null());
    // Given no rows, it is not written again: it keeps its index too.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let options = TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
    f.tree::<Described>("events", options)
        .and_then(TreeWriter::finish)
        .expect("no rows");
    f.finish().expect("commit");
    assert_eq!(tree(&path), before);

    extend_described(&path, TreeOptions::new());

    let mut changed = Vec::new();
    differences(&before, &tree(&path), "", &mut changed);
    changed.sort_unstable();
    let mut expected: Vec<String> = [
        "fAutoFlush",
        "fBranchRef",
        "fClusterRangeEnd",
        "fClusterSize",
        "fEntries",
        "fNClusterRange",
        "fTotBytes",
        "fTreeIndex",
        "fZipBytes",
        // The largest count, 4 now.
        "n.leaf n.fMaximum",
        // What ROOT makes room for: no less than it was.
        "label.fEntryOffsetLen",
        "x.fEntryOffsetLen",
    ]
    .map(str::to_owned)
    .into();
    for branch in ["run", "n", "x", "label"] {
        for member in [
            "fBasketBytes",
            "fBasketEntry",
            "fBasketSeek",
            "fBaskets",
            "fEntries",
            "fEntryNumber",
            "fTotBytes",
            "fWriteBasket",
            "fZipBytes",
        ] {
            expected.push(format!("{branch}.{member}"));
        }
    }
    expected.sort_unstable();
    assert_eq!(changed, expected);
    support::accounting::check_byte_totals(&path, "events");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    let t = file.tree("events").expect("events");
    assert_eq!(t.title(), "a described tree");
    assert_eq!(t.alias("twice"), Some("2*run"));
    assert_eq!(t.friends().len(), 1);
    assert!(t.index().is_none());
    assert!(t.has_reference_table());
    let rows: Vec<Described> = t
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    let runs: Vec<(i32, usize, &str)> = rows
        .iter()
        .map(|r| (r.run, r.x.len(), r.label.as_str()))
        .collect();
    assert_eq!(
        runs,
        [
            (10, 0, "abc"),
            (9, 1, "longest"),
            (8, 2, "abc"),
            (20, 4, "new"),
            (21, 1, "new")
        ]
    );
    // A title that is given is the tree's.
    extend_described(&path, TreeOptions::new().title("another"));
    let titled = tree(&path);
    assert_eq!(titled.str("fTitle").expect("title"), "another");
    assert_eq!(titled.f64("fWeight").expect("weight"), 2.5);
}

/// A tree that holds an object of a class rhizoid does not write is refused
/// when it is to be extended, or given branches: before any row is taken,
/// not when it is finished. The update goes on without it.
#[test]
fn trees_that_cannot_be_written_again_are_refused_at_once() {
    let path = copy_of("root_mapped_tree.root", "refused.root");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    for how in [
        rhizoid_io::IfExists::Extend,
        rhizoid_io::IfExists::AddBranches,
    ] {
        let name = ["x", "y"][usize::from(how == rhizoid_io::IfExists::AddBranches)];
        let options = TreeOptions::new().if_exists(how).column_names([name]);
        let e = f
            .tree::<(i32,)>("mapped", options)
            .map(drop)
            .expect_err("a TMap");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "writing class TMap is not supported yet; a tree that is extended, or given \
             branches, is written again with all that it holds: write these to a new tree (in \
             class TMap, in member fUserInfo of TTree, in key `mapped`)"
        );
    }
    f.put("n", &Named::new("n", "beside it")).expect("put");
    f.finish().expect("commit");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.tree("mapped").expect("tree").len(), 1);
    assert!(file.keys().any(|k| k.name() == "n"));
}

/// A tree extended says how the baskets of the new entries are compressed
/// and how many entries a cluster of them has, counts the bytes of its
/// clusters written before the last, and keeps the room it made for entry
/// offsets.
#[test]
fn extended_trees_say_how_the_new_entries_are_written() {
    let path = out("extended_settings.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Labelled>("t", TreeOptions::new()).expect("write");
    t.extend(labelled(0..6, 5)).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let tree = || -> DynObject {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        file.get_dyn("t").expect("tree")
    };
    // More room than rhizoid makes, as in a tree of ROOT's.
    let mut old = tree();
    let mut list = member(&old, "fBranches")
        .as_object()
        .expect("a list")
        .clone();
    let branches = objects(&old, "fBranches").into_iter().map(|mut b| {
        if member(&b, "fEntryOffsetLen").as_i64().expect("room") > 0 {
            b.set("fEntryOffsetLen", 1000);
        }
        Value::Object(Box::new(b))
    });
    list.set("fObjects", Value::List(branches.collect()));
    old.set("fBranches", list);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("t", &old).expect("put");
    f.finish().expect("update");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let options = TreeOptions::new()
        .if_exists(rhizoid_io::IfExists::Extend)
        .cluster_entries(4)
        .compression(rhizoid_io::Compression::lzma::<5>());
    let mut t = f.tree::<Labelled>("t", options).expect("extend");
    t.extend(labelled(6..16, 5)).expect("extend");
    t.finish().expect("extend");
    f.finish().expect("update");

    let new = tree();
    assert_eq!(member(&new, "fAutoFlush").as_i64().expect("clusters"), 4);
    let mut flushed = 0;
    for b in objects(&new, "fBranches") {
        let name = b.str("fName").expect("a name");
        // ROOT's number of LZMA, level 5.
        assert_eq!(
            member(&b, "fCompress").as_i64().expect("setting"),
            205,
            "{name}"
        );
        let room = if name == "s" { 1000 } else { 0 };
        assert_eq!(
            member(&b, "fEntryOffsetLen").as_i64().expect("room"),
            room,
            "{name}"
        );
        // Clusters 0..6, 6..10, 10..14, 14..16: a basket of each.
        let bytes = member(&b, "fBasketBytes");
        let bytes = bytes.as_array().expect("sizes");
        assert_eq!(
            member(&b, "fWriteBasket").as_i64().expect("baskets"),
            4,
            "{name}"
        );
        flushed += (0..3)
            .map(|i| bytes.get(i).and_then(|v| v.as_i64()).expect("a size"))
            .sum::<i64>();
    }
    assert_eq!(
        member(&new, "fFlushedBytes").as_i64().expect("bytes"),
        flushed
    );
}

/// The number of rows of a tree's table of references.
fn table_rows(path: &Path) -> Option<i64> {
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree = file.get_dyn("events").expect("events");
    member(member(&tree, "fBranchRef").as_object()?, "fEntries").as_i64()
}

/// The table of references of a tree that is extended keeps its rows, and
/// has one for each new entry, of as many processes as it names and no
/// object: a file extended is merged with another, and extended again.
#[test]
fn extended_trees_have_a_row_of_references_for_each_entry() {
    let path = copy_of("root_described_tree.root", "table_rows.root");
    // Its table names two processes.
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let mut tree = file.get_dyn("events").expect("events");
    let mut bref = member(&tree, "fBranchRef")
        .as_object()
        .expect("a table")
        .clone();
    let mut table = member(&bref, "fRefTable")
        .as_object()
        .expect("its list")
        .clone();
    let guids = ["a", "b"].map(|g| Value::from(g.to_owned()));
    table.set("fProcessGUIDs", Value::List(guids.to_vec()));
    bref.set("fRefTable", table);
    tree.set("fBranchRef", bref);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("events", &tree).expect("put");
    f.finish().expect("commit");
    assert_eq!(table_rows(&path), Some(3));

    let plain = TreeOptions::new().compression(rhizoid_io::Compression::NONE);
    extend_described(&path, plain);
    assert_eq!(table_rows(&path), Some(5));
    support::accounting::check_byte_totals(&path, "events");
    let bytes = std::fs::read(&path).expect("read");
    let rows: Vec<u8> = [-2_i32, 0, 0, -2, 0, 0]
        .iter()
        .flat_map(|i| i.to_be_bytes())
        .collect();
    let found = bytes.windows(rows.len()).filter(|w| *w == rows).count();
    assert_eq!(found, 1, "the rows of the two new entries");
    // Baskets on disk are listed as they are.
    extend_described(&path, TreeOptions::new());
    assert_eq!(table_rows(&path), Some(7));
    support::accounting::check_byte_totals(&path, "events");

    let to = out("table_rows_merged.root");
    rhizoid_io::merge([&path, &path], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    assert_eq!(table_rows(&to), Some(14));
    support::accounting::check_byte_totals(&to, "events");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("events").expect("events");
    for entry in 0..14 {
        tree.references(entry).expect("a row");
    }
}

/// Many entries take rows in several baskets, none of them large.
#[test]
fn rows_of_references_are_cut_into_baskets() {
    let path = copy_of("root_described_tree.root", "table_baskets.root");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let options = TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
    let mut t = f.tree::<Described>("events", options).expect("extend");
    for run in 0..5000 {
        t.fill(Described {
            run,
            x: Vec::new(),
            label: String::new(),
        })
        .expect("fill");
    }
    t.finish().expect("finish");
    f.finish().expect("commit");
    support::accounting::check_byte_totals(&path, "events");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.get_dyn("events").expect("events");
    let table = member(&tree, "fBranchRef");
    let starts = member(table.as_object().expect("a table"), "fBasketEntry");
    let starts = starts.as_array().expect("starts");
    let starts: Vec<i64> = (0..4)
        .map(|i| starts.get(i).and_then(|v| v.as_i64()).expect("a start"))
        .collect();
    // ROOT's basket, then 32000 bytes of rows of 4 bytes and an offset.
    assert_eq!(starts, [0, 3, 4003, 5003]);
    let tree = file.tree("events").expect("events");
    for entry in [0, 3, 4002, 4003, 5002] {
        tree.references(entry).expect("a row");
    }
}

/// A table with fewer rows than its tree has entries, as after a merge with
/// a tree without one, stays as it is: a row would not be at its entry.
#[test]
fn a_short_table_of_references_takes_no_rows() {
    let path = copy_of("root_described_tree.root", "with_table.root");
    let without = copy_of("root_described_tree.root", "without_table.root");
    let file = File::open(&without, ReadOptions::new()).expect("open");
    let mut tree = file.get_dyn("events").expect("events");
    tree.set("fBranchRef", Value::Null);
    let f = FileWriter::update(&without, UpdateOptions::new()).expect("update");
    f.put("events", &tree).expect("put");
    f.finish().expect("commit");
    let to = out("short_table.root");
    rhizoid_io::merge([&path, &without], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    assert_eq!(table_rows(&to), Some(3));
    extend_described(&to, TreeOptions::new());
    assert_eq!(table_rows(&to), Some(3));
    support::accounting::check_byte_totals(&to, "events");
}

/// ROOT finds the rows of a table of references at their entries once its
/// tree is extended, adds its own after them, and finds those too. The
/// table is filled by hand: each of ROOT's entries puts the object 7 in the
/// branch `x`.
#[test]
fn root_finds_the_rows_of_references_of_an_extended_tree() {
    let Some(root_exe) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("root_rows.root");
    let script = out("root_rows.C");
    std::fs::write(
        &script,
        r#"void root_rows(const char *p, int step) {
  TFile f(p, step ? "UPDATE" : "RECREATE");
  auto t = step ? f.Get<TTree>("t") : new TTree("t", "");
  int x = 5;
  if (step) t->SetBranchAddress("x", &x);
  else { t->Branch("x", &x, "x/I"); t->BranchRef(); }
  auto b = t->GetBranchRef();
  // The process whose object it is, which the tree's title names.
  auto pid = TProcessID::GetSessionProcessID();
  if (!step) t->SetTitle(pid->GetTitle());
  else {
    // Added to ROOT's list: `TRefTable` looks a process up by its number
    // there, without checking it.
    pid = TProcessID::AddProcessID();
    pid->SetTitle(t->GetTitle());
  }
  if (step == 1) {
    printf("ROWS");
    for (Long64_t e = 0; e < t->GetEntries(); ++e) {
      b->GetEntry(e);
      auto parent = (TBranch *)b->GetRefTable()->GetParent(7, pid);
      printf(" %s", parent ? parent->GetName() : "-");
    }
    printf("\n");
    return;
  }
  for (int i = 0; i < 3; ++i) {
    t->GetBranch("x")->Fill();
    b->GetRefTable()->Clear();
    b->SetParent(t->GetBranch("x"), -1);
    b->GetRefTable()->Add(7, pid);
    b->Fill();
  }
  t->SetEntries(-1);
  t->Write("", TObject::kOverwrite);
}
"#,
    )
    .expect("macro");
    let run = |step: u8| {
        let out = std::process::Command::new(&root_exe)
            .args(["-b", "-q", "-l"])
            .arg(format!(
                "{}(\"{}\",{step})",
                script.display(),
                path.display()
            ))
            .output()
            .expect("run root");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        assert!(!stderr.contains("Error"), "{stderr}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(0);
    assert!(run(1).contains("ROWS x x x\n"));
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let options = TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
    let mut t = f.tree::<X>("t", options).expect("extend");
    t.extend(&[X { x: 1 }, X { x: 2 }]).expect("extend");
    t.finish().expect("finish");
    f.finish().expect("commit");
    let rows = run(1);
    assert!(rows.contains("ROWS x x x - -\n"), "{rows}");
    run(2);
    let rows = run(1);
    assert!(rows.contains("ROWS x x x - - x x x\n"), "{rows}");
    let to = out("root_rows_merged.root");
    rhizoid_io::merge([&path, &path], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    std::fs::rename(&to, &path).expect("rename");
    let rows = run(1);
    assert!(
        rows.contains("ROWS x x x - - x x x x x x - - x x x\n"),
        "{rows}"
    );
}

/// A class at version 1 that a file describes with another checksum, and
/// that an update needs a description of but writes no object of, is not
/// described again: objects that say only their version would be of either.
#[test]
fn classes_not_written_are_not_described_again() {
    let path = out("other_checksum.root");
    let options = WriteOptions::new().compression(rhizoid_io::Compression::NONE);
    let f = FileWriter::create(&path, options).expect("write");
    let add = |f: &FileWriter, name: &str| {
        let mut t = f.tree::<X>(name, TreeOptions::new()).expect("tree");
        t.fill(X { x: 1 }).expect("fill");
        t.finish().expect("finish");
    };
    add(&f, "t");
    f.finish().expect("write");
    let described = || -> Vec<(String, i32, u32)> {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let infos = file.streamer_infos().expect("infos");
        let all = infos
            .iter()
            .map(|i| (i.class_name().to_owned(), i.class_version(), i.checksum()));
        all.collect()
    };
    // Trees point to a table of references, which this one has not.
    let ours = described();
    let (_, version, checksum) = ours
        .iter()
        .find(|i| i.0 == "TBranchRef")
        .expect("a description of TBranchRef");
    assert_eq!(*version, 1);
    let mut bytes = std::fs::read(&path).expect("read");
    let own = checksum.to_be_bytes();
    let places: Vec<usize> = (0..bytes.len())
        .filter(|&at| bytes[at..].starts_with(&own))
        .collect();
    assert_eq!(places.len(), 1);
    bytes[places[0]..places[0] + 4].copy_from_slice(&0x1234_5678_u32.to_be_bytes());
    std::fs::write(&path, bytes).expect("write");
    let theirs = described();
    assert!(theirs.contains(&("TBranchRef".to_owned(), 1, 0x1234_5678)));

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    add(&f, "u");
    f.finish().expect("update");
    assert_eq!(described(), theirs);
}

/// A tree of one cluster cut into baskets is one cluster still once
/// extended, in baskets of another size.
#[test]
fn trees_cut_into_baskets_are_extended() {
    let path = out("extend_cut.root");
    let options = |n| TreeOptions::default().basket_bytes(n);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Labelled>("t", options(16)).expect("write");
    t.extend(labelled(0..20, 5)).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let mut t = f
        .tree::<Labelled>("t", options(9).if_exists(rhizoid_io::IfExists::Extend))
        .expect("update");
    t.extend(labelled(20..35, 3)).expect("update");
    t.finish().expect("update");
    f.finish().expect("update");
    support::accounting::check_byte_totals(&path, "t");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.clusters(), [0..20, 20..35]);
    let read: Vec<Labelled> = tree.rows().expect("rows").map(Result::unwrap).collect();
    let mut all = labelled(0..20, 5);
    all.extend(labelled(20..35, 3));
    assert_eq!(read, all);
}

/// Basket tables only as long as the baskets (ROOT's are longer) are
/// enough to extend a tree.
#[test]
fn basket_tables_as_long_as_the_baskets_will_do() {
    let path = out("short_tables.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<X>("t", TreeOptions::default().cluster_entries(8))
        .expect("write");
    t.extend((0..20).map(|x| X { x }).collect::<Vec<_>>())
        .expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    // Rewrite the tree object with its tables cut to its 3 baskets.
    let tree: DynObject = File::open(&path, ReadOptions::new())
        .expect("open")
        .get("t")
        .expect("tree");
    let branches = member(&tree, "fBranches");
    let branches = branches.as_object().expect("fBranches");
    let cut: Vec<Value> = objects(&tree, "fBranches")
        .into_iter()
        .map(|b| {
            let shorter = |m: &str| -> Value {
                match member(&b, m).as_array().expect("a table") {
                    Scalars::I32(a) => Scalars::I32(a[..3].to_vec()).into(),
                    Scalars::I64(a) => Scalars::I64(a[..3].to_vec()).into(),
                    a => unreachable!("{a:?}"),
                }
            };
            let b = b
                .clone()
                .with("fMaxBaskets", 3)
                .with("fBasketBytes", shorter("fBasketBytes"))
                .with("fBasketEntry", shorter("fBasketEntry"))
                .with("fBasketSeek", shorter("fBasketSeek"));
            Value::Object(Box::new(b))
        })
        .collect();
    let tree = tree.clone().with(
        "fBranches",
        Value::Object(Box::new(
            branches.clone().with("fObjects", Value::List(cut)),
        )),
    );
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("rewrite");
    f.put("t", &tree).expect("rewrite");
    f.finish().expect("rewrite");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
    let mut t = f
        .tree::<X>(
            "t",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("extend");
    t.extend((20..25).map(|x| X { x }).collect::<Vec<_>>())
        .expect("extend");
    t.finish().expect("extend");
    f.finish().expect("extend");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let x: Vec<i32> = file
        .tree("t")
        .expect("tree")
        .column::<i32>("x")
        .expect("x")
        .read(..)
        .expect("read");
    assert_eq!(x, (0..25).collect::<Vec<_>>());
}

/// `RNTuple`s are added and extended in update mode, at the top and in a
/// directory; rows of another shape do not continue one.
#[test]
fn rntuples_are_added_and_extended() {
    let path = out("ntuples.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut w = f.rntuple::<X>("nt", RNTupleOptions::new()).expect("write");
    w.fill(&X { x: 1 }).expect("write");
    w.finish().expect("write");
    let mut w = f
        .mkdir("sub")
        .expect("write")
        .rntuple::<X>("nt2", RNTupleOptions::new())
        .expect("write");
    w.fill(&X { x: 10 }).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    for (round, x) in [(1, 2), (2, 3)] {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        let mut w = f
            .rntuple::<X>(
                "nt",
                RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
            )
            .expect("update");
        w.extend(&[X { x }, X { x: x + 100 }]).expect("update");
        w.finish().expect("update");
        let mut w = f
            .mkdir("sub")
            .expect("update")
            .rntuple::<X>(
                "nt2",
                RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
            )
            .expect("update");
        w.fill(&X { x: 10 + x }).expect("update");
        w.finish().expect("update");
        f.finish().expect("update");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let cycles: Vec<u16> = file
            .keys()
            .filter(|k| k.name() == "nt")
            .map(|k| k.cycle())
            .collect();
        assert_eq!(cycles, [round + 1], "the old cycle is replaced");
    }
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let read = |p: &str| -> Vec<i32> {
        file.rntuple(p)
            .expect("rntuple")
            .rows::<X>()
            .expect("rows")
            .map(|r| r.expect("row").x)
            .collect()
    };
    assert_eq!(read("nt"), [1, 2, 102, 3, 103]);
    assert_eq!(read("sub/nt2"), [10, 12, 13]);
    let ends: Vec<u64> = file
        .rntuple("nt")
        .expect("rntuple")
        .clusters()
        .iter()
        .map(|c| c.end)
        .collect();
    assert_eq!(ends, [1, 3, 5], "a cluster per session");
    assert!(file.check().expect("check").is_ok());

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f
        .rntuple::<Y>(
            "nt",
            RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect_err("other fields");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    assert!(!e.to_string().contains("dropped"), "{e}");
    // Nothing added: the RNTuple stays as it was.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("empty");
    f.rntuple::<X>(
        "nt",
        RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
    )
    .expect("empty")
    .finish()
    .expect("empty");
    f.finish().expect("empty");
    assert_eq!(read("nt"), [1, 2, 102, 3, 103]);
}

#[test]
fn freed_space_is_listed_and_marked() {
    let path = copy_of("root_dirs.root", "freed.root");
    update_dirs(&path);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    // The old root key list, a/b's key and key list, a's, the old
    // StreamerInfo and the old free list are gaps now.
    assert!(report.gaps >= 3, "{report:?}");
    assert!(report.free_segments >= 2, "{report:?}");
}

#[test]
fn updates_lock_the_file() {
    let path = copy_of("root_dirs.root", "locked.root");
    let first = FileWriter::update(&path, UpdateOptions::new()).expect("first");
    let e = FileWriter::update(&path, UpdateOptions::new()).expect_err("second");
    assert!(e.to_string().contains("locked"), "{e}");
    drop(first);
    FileWriter::update(&path, UpdateOptions::new())
        .expect("free again")
        .finish()
        .expect("close");
}

#[test]
fn copy_on_write_replaces_the_file() {
    let path = copy_of("root_dirs.root", "cow.root");
    let f = FileWriter::update(&path, UpdateOptions::default().copy_on_write(true)).expect("open");
    f.put("cow", &Named::new("cow", "copied")).expect("update");
    f.finish().expect("update");
    assert!(dump(&path).contains("NAMED cow copied"));
    let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("dir"))
        .expect("list")
        .filter_map(Result::ok)
        // This file's copy only: another test may be updating its own.
        .filter(|e| e.file_name().to_string_lossy() == ".cow.root.rhizoid-update")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// A long file name pushes the root directory record across a 512-byte
/// sector: it cannot be committed in place, so only `copy_on_write` may
/// update the file.
/// A file updated many times reuses the space its updates free: it stays
/// near the size of the same content written at once, every update's key
/// list and free list notwithstanding.
#[test]
fn many_updates_reuse_the_space_they_free() {
    let h = Hist1::<f64>::new("h", "t", Axis::uniform(4, 0.0, 1.0).expect("axis"));
    let log = out("log.root");
    let f = FileWriter::create(&log, WriteOptions::new()).expect("create");
    f.put("h0", &h).expect("create");
    f.finish().expect("create");
    for i in 1..=120 {
        let f = FileWriter::update(&log, UpdateOptions::new()).expect("update");
        f.put(&format!("h{i}"), &h).expect("update");
        f.finish().expect("update");
    }
    let once = out("once.root");
    let f = FileWriter::create(&once, WriteOptions::new()).expect("create");
    for i in 0..=120 {
        f.put(&format!("h{i}"), &h).expect("create");
    }
    f.finish().expect("create");
    let (log_len, once_len) = (
        std::fs::metadata(&log).expect("log").len(),
        std::fs::metadata(&once).expect("once").len(),
    );
    assert!(
        log_len < 2 * once_len,
        "{log_len} bytes after 120 updates, {once_len} written at once"
    );
    let file = File::open(&log, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics().len(), 0, "{:?}", file.diagnostics());
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    // Every record is one the file refers to: 121 objects, the file's own,
    // the key list, the class descriptions and the free list.
    assert_eq!(report.records, 121 + 4, "{report:?}");
    for i in [0, 1, 60, 120] {
        let back: Hist1<f64> = file.get(&format!("h{i}")).expect("read");
        assert_eq!(back.values().len(), 4, "h{i}");
    }
}

/// A `copy_on_write` update of a file made here, whose only copy of a file
/// is the update's own: the nightly's `crash` job runs this test alone on
/// Linux, under `strace`, which answers the first `copy_file_range` as if a
/// signal had interrupted it.
#[test]
fn copy_on_write_copies_a_file_made_here() {
    let path = out("made_cow.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("a", &Named::new("a", "before")).expect("put");
    f.finish().expect("finish");
    let options = UpdateOptions::default().copy_on_write(true);
    let f = FileWriter::update(&path, options).expect("open");
    f.put("b", &Named::new("b", "after")).expect("put");
    f.finish().expect("finish");
    let held = dump(&path);
    assert!(held.contains("NAMED a before"), "{held}");
    assert!(held.contains("NAMED b after"), "{held}");
}

/// A failed `copy_on_write` update leaves no copy behind, and a successful
/// one leaves the file as private as it was.
#[test]
fn copy_on_write_keeps_permissions_and_cleans_up() {
    let path = copy_of("root_dirs.root", "private.root");
    let copy = path.with_file_name(".private.root.rhizoid-update");
    let options = UpdateOptions::default().copy_on_write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let before = dump(&path);
    let f = FileWriter::update(&path, options).expect("open");
    f.put("x", &Named::new("x", "never committed"))
        .expect("put");
    f.abort().expect("abort");
    assert!(!copy.exists(), "the copy of an aborted update is left");
    assert_eq!(dump(&path), before);

    let f = FileWriter::update(&path, options).expect("open");
    f.put("x", &Named::new("x", "committed")).expect("update");
    f.finish().expect("update");
    assert!(!copy.exists());
    assert!(dump(&path).contains("NAMED x committed"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn records_across_sectors_need_copy_on_write() {
    let path = out(&format!("{}.root", "l".repeat(170)));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("n", &Named::new("n", "top")).expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let at = 100 + u64::from(file.header().nbytes_name());
    assert_ne!(
        at / 512,
        (at + 59) / 512,
        "the record should cross a sector"
    );
    drop(file);
    let e = FileWriter::update(&path, UpdateOptions::new()).expect_err("not atomic in place");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert!(e.to_string().contains("copy_on_write"), "{e}");
    let f = FileWriter::update(&path, UpdateOptions::default().copy_on_write(true)).expect("open");
    f.put("m", &Named::new("m", "x")).expect("copy on write");
    f.finish().expect("copy on write");
    assert!(dump(&path).contains("NAMED m x"));
}

/// ROOT's dump of a file (`root_dirs.C`), checking it said nothing.
fn root(root: &str, file: &Path, action: &str) -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_dirs.C");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\", \"{action}\")",
            script.display(),
            file.display()
        ))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "ROOT failed on {}: {stderr}",
        file.display()
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(
            !(line.contains("Error in <") || line.contains("Warning in <")),
            "ROOT complained on {}: {line}",
            file.display()
        );
    }
    if action == "dump" {
        assert!(stdout.contains("FILE recovered 0"), "{stdout}");
    }
    let mut kept = String::new();
    for l in stdout.lines().filter(|l| !l.starts_with("Processing")) {
        kept.push_str(l);
        kept.push('\n');
    }
    kept
}

#[test]
fn root_reads_our_updates_and_updates_them_itself() {
    let Some(root_exe) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    for fixture in ["root_dirs.root", "ours"] {
        let path = if fixture == "ours" {
            let p = out("root_ours.root");
            let f = FileWriter::create(&p, WriteOptions::new()).expect("write");
            f.put("n", &Named::new("n", "top")).expect("write");
            let a = f.mkdir("a").expect("write");
            a.put("n", &Named::new("n", "in a")).expect("write");
            a.mkdir("b")
                .expect("write")
                .put("n", &Named::new("n", "in a/b"))
                .expect("write");
            f.mkdir("c").expect("write");
            f.finish().expect("write");
            p
        } else {
            copy_of(fixture, "root_theirs.root")
        };
        let before = root(&root_exe, &path, "dump");
        update_dirs(&path);
        let after = root(&root_exe, &path, "dump");
        for line in before.lines() {
            assert!(after.contains(line), "{fixture}: ROOT lost {line}\n{after}");
        }
        for line in [
            "NAMED a/b/u;1 updated a/b",
            "NAMED e/f/u;1 new e/f",
            "NAMED n;2 top, cycle 2",
        ] {
            assert!(
                after.contains(line),
                "{fixture}: ROOT misses {line}\n{after}"
            );
        }
        // Only `a` moves: `a/b` keeps a parent pointer (fSeekParent) to
        // where `a` was, which ROOT must not need.
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update a");
        f.mkdir("a")
            .expect("update a")
            .put("only_a", &Named::new("only_a", "a"))
            .expect("update a");
        f.finish().expect("update a");
        assert!(root(&root_exe, &path, "dump").contains("NAMED a/only_a;1 a"));
        // ROOT updates what we updated (writing into a/b); then both read
        // everything.
        root(&root_exe, &path, "update");
        let again = root(&root_exe, &path, "dump");
        for line in after
            .lines()
            .filter(|l| !l.starts_with("KEY a/b;") && !l.starts_with("KEY d"))
        {
            assert!(
                again.contains(line),
                "{fixture}: lost after ROOT's update: {line}\n{again}"
            );
        }
        assert!(
            again.contains("NAMED a/b/m;1 added by ROOT in a/b"),
            "{again}"
        );
        assert!(again.contains("NAMED d/m;1 added by ROOT in d"), "{again}");
        let ours = dump(&path);
        assert!(ours.contains("NAMED a/b/m added by ROOT in a/b"), "{ours}");
        assert!(ours.contains(ADDED), "{ours}");
        // And we update ROOT's update.
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("third update");
        f.mkdir("a/b")
            .expect("third update")
            .put("w", &Named::new("w", "third"))
            .expect("third update");
        f.finish().expect("third update");
        let last = root(&root_exe, &path, "dump");
        assert!(last.contains("NAMED a/b/w;1 third"), "{last}");
        assert!(
            last.contains("NAMED a/b/m;1 added by ROOT in a/b"),
            "{last}"
        );
    }
}

#[test]
fn root_reads_extended_trees_and_new_classes() {
    let Some(root_exe) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("root_extend.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<X>("t", TreeOptions::new()).expect("write");
    t.extend((0..20).map(|x| X { x }).collect::<Vec<_>>())
        .expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let h = Hist1::<f64>::new(
        "h",
        "a histogram",
        Axis::uniform(4, 0.0, 1.0).expect("axis"),
    );
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("h", &h).expect("update");
    let mut t = f
        .tree::<X>(
            "t",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("update");
    for x in 20..35 {
        t.fill(&X { x }).expect("update");
    }
    t.finish().expect("update");
    f.finish().expect("update");
    let script = out("root_extend.C");
    std::fs::write(
        &script,
        r#"void root_extend(const char *p) {
  auto f = TFile::Open(p);
  auto t = f->Get<TTree>("t");
  int x = 0, sum = 0;
  t->SetBranchAddress("x", &x);
  for (Long64_t i = 0; i < t->GetEntries(); ++i) { t->GetEntry(i); sum += x; }
  auto it = t->GetClusterIterator(0);
  printf("ENTRIES %lld SUM %d CLUSTERS", t->GetEntries(), sum);
  for (Long64_t s; (s = it()) < t->GetEntries();) printf(" %lld", it.GetNextEntry());
  auto h = f->Get<TH1D>("h");
  printf(" H %d\n", h->GetNbinsX());
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(&root_exe)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("Error") && !stderr.contains("Warning"),
        "{stderr}"
    );
    assert!(
        stdout.contains("ENTRIES 35 SUM 595 CLUSTERS 20 35 H 4"),
        "{stdout}{stderr}"
    );
}

/// ROOT finds what describes a tree that was extended, and every entry
/// through its alias and its friend; it fills it further.
#[test]
fn root_reads_what_describes_an_extended_tree() {
    let Some(root_exe) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = copy_of("root_described_tree.root", "root_described.root");
    extend_described(&path, TreeOptions::new());
    let script = out("root_described.C");
    std::fs::write(
        &script,
        r#"void root_described(const char *p) {
  TFile f(p, "UPDATE");
  auto t = f.Get<TTree>("events");
  auto show = [&] {
    auto info = t->GetUserInfo();
    printf("TREE %s, weight %g, index %d, note %s, lumi %g\n", t->GetTitle(), t->GetWeight(),
           t->GetTreeIndex() != nullptr, info->FindObject("note")->GetTitle(),
           ((TParameter<double> *)info->FindObject("lumi"))->GetVal());
    printf("READ");
    for (Long64_t e = 0; e < t->GetEntries(); ++e) {
      t->GetEntry(e);
      auto x = t->GetLeaf("x");
      printf(" %g", t->GetLeaf("run")->GetValue());
      for (int k = 0; k < x->GetLen(); ++k) printf("/%g", x->GetValue(k));
    }
    auto n = t->Draw("twice:calib.gain", "", "goff");
    printf("\nDRAW");
    for (int i = 0; i < n; ++i) printf(" %g/%g", t->GetV1()[i], t->GetV2()[i]);
    printf("\n");
  };
  show();
  int run = 30, n = 1;
  float x[4] = {7};
  char label[16] = "root";
  t->SetBranchAddress("run", &run);
  t->SetBranchAddress("n", &n);
  t->SetBranchAddress("x", x);
  t->SetBranchAddress("label", label);
  t->Fill();
  t->Write("", TObject::kOverwrite);
  t->ResetBranchAddresses();
  show();
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(&root_exe)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("Error") && !stderr.contains("Warning"),
        "{stderr}"
    );
    let described = "TREE a described tree, weight 2.5, index 0, note kept by hand, lumi 41.5\n";
    let read = "READ 10 9/1 8/2/2.5 20/0.25/0.25/0.25/0.25 21/0.25";
    let drawn = "DRAW 20/1 18/2 16/3 40/4 42/5";
    let ours = format!("{described}{read}\n{drawn}\n");
    let filled = format!("{described}{read} 30/7\n{drawn}");
    let at = stdout.find(&ours);
    assert!(at.is_some(), "{stdout}{stderr}");
    let rest = &stdout[at.unwrap_or(0) + ours.len()..];
    assert!(rest.starts_with(&filled), "{stdout}{stderr}");
}

/// A tree of ROOT 3's layout (`TTree` version 5, counts in doubles), as
/// Geant4's g4tools writes it (scikit-hep-testdata's
/// `uproot-issue-250.root`, in `RHIZOID_CORPUS`, else skipped, unless `RHIZOID_CORPUS_REQUIRED` is set),
/// is read, and neither extended nor added to: update mode refuses it.
#[test]
fn trees_of_root_3_are_not_extended() {
    use rhizoid_io::columnar::{FieldType, Scalar};
    let Some(source) = corpus::file("uproot-issue-250.root", &[]) else {
        return;
    };
    let path = std::env::temp_dir().join(format!("rhizoid-root3-{}.root", std::process::id()));
    std::fs::copy(&source, &path).expect("copy");
    let columns: Vec<(&str, FieldType)> = ["Eabs", "Egap", "Labs", "Lgap"]
        .into_iter()
        .map(|n| (n, FieldType::Scalar(Scalar::F64)))
        .collect();
    for how in [
        rhizoid_io::IfExists::Extend,
        rhizoid_io::IfExists::AddBranches,
    ] {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
        let e = f
            .tree_columns("B4", &columns, TreeOptions::new().if_exists(how))
            .expect_err("an old tree");
        f.abort().expect("abort");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert!(e.to_string().contains("old version of ROOT"), "{e}");
    }
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("B4")
        .expect("B4");
    assert_eq!(tree.len(), 1000);
    std::fs::remove_file(&path).ok();
}

/// A URL given to `FileWriter::update` says where remote files are
/// updated, and why not over HTTP.
#[test]
fn a_url_is_not_a_path_to_update() {
    let url = "https://example.org/run.root";
    let e = FileWriter::update(url, UpdateOptions::new()).expect_err("not a path");
    let message = e.to_string();
    assert!(
        message.starts_with(&format!("cannot update `{url}`: ")),
        "{e}"
    );
    assert!(
        message.ends_with(
            "; a URL is not a path: a file on an XRootD server (`root://`) is updated with \
             `FileWriter::update_xrootd`; one on an HTTP server cannot be, as HTTP has no standard way \
             to write part of a file (copy it here, update it, and send it back)"
        ),
        "{e}"
    );
}

/// An `HttpSink` sends whole files: given to an update, it would replace
/// the file with what the update wrote, so it is refused before anything
/// is sent.
#[cfg(feature = "http")]
#[test]
fn an_http_sink_does_not_update() {
    use rhizoid_io::io::{HttpOptions, HttpPool, HttpPoolOptions, HttpSink};
    let original = std::fs::read(data("root_dirs.root")).expect("read");
    let sink = HttpSink::new(
        "http://127.0.0.1:9/never.root",
        HttpPool::new(HttpPoolOptions::new()).expect("sink"),
        HttpOptions::new(),
    );
    let e = FileWriter::update_in(original, sink, UpdateOptions::new()).expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        "update needs a sink that writes into the file in place, and can give it its size back \
         (`WriteAt::set_len`): one that sends whole files, such as `HttpSink` or an object \
         store's, would replace the file with what the update wrote; a file on an XRootD server \
         is updated with `FileWriter::update_xrootd`"
    );
}
