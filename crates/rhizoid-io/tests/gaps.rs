//! What a file has less of than it says: entries in no basket, strings
//! stored as nothing, clusters without baskets, records past the end. It is
//! read as ROOT reads it or refused, and never written over.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    ErrorKind, File, FileWriter, IfExists, ReadOptions, Root, UpdateOptions, WriteOptions,
};

const GAPS: &[u8] = include_bytes!("data/root_gaps.root");
const CYCLES: &[u8] = include_bytes!("data/root_cycles.root");
const DIRS: &[u8] = include_bytes!("data/root_dirs.root");
const LEAVES: &[u8] = include_bytes!("data/root_odd_leaves.root");
const CLUSTERS: &[u8] = include_bytes!("data/fuzz/tree-clusters-past-the-baskets.bin");

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-gaps-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("file");
        path
    }
    fn note(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        let f = FileWriter::create(&path, WriteOptions::new()).expect("file");
        f.put(name, &Named::new(name, "t")).expect("file");
        f.finish().expect("file");
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn keys(path: &Path) -> Vec<String> {
    let file = File::open(path, ReadOptions::new()).expect("a file");
    file.keys().map(|k| k.name().to_owned()).collect()
}

fn kind<T>(r: rhizoid_io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

/// ROOT stores no byte for an empty string of characters.
#[test]
fn empty_strings_are_read() {
    let file = File::from_source(GAPS.to_vec(), ReadOptions::new()).expect("file");
    let tree = file.tree("strings").expect("tree");
    let c = tree.column::<String>("c").expect("c").read(..);
    let lens: Vec<usize> = c.expect("read").iter().map(String::len).collect();
    assert_eq!(lens[..4], [0, 150, 300, 0]);
    assert_eq!((lens.len(), lens[99]), (100, 0));
    // In a list of leaves.
    let ll = tree.read("ll", ..).expect("read");
    for i in [0, 1, 7, 99] {
        let value = ll.get(i).expect("a value");
        let name = format!("{:?}", "l".repeat(i % 4));
        assert!(format!("{value:?}").contains(&name), "{value:?}");
    }
}

/// A branch made after its tree was filled: its entries are in no basket.
#[test]
fn entries_in_no_basket_are_refused() {
    #[derive(Root)]
    struct Late {
        x: i32,
        late: f32,
    }
    let dir = Dir::new("late");
    let path = dir.file("gaps.root", GAPS);
    let tree = File::open(&path, ReadOptions::new())
        .expect("file")
        .tree("gap")
        .expect("tree");
    assert_eq!(tree.read("x", ..).expect("x").len(), 100);
    // It holds none of the tree's entries: an empty selection reads; any
    // other says why it does not, and the tree's columns leave it out.
    assert!(tree.read("late", ..).expect("late").is_empty());
    let e = tree.read("late", 0..5).expect_err("entries it has not");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(
        e.to_string().contains("none of the tree's 100 entries"),
        "{e}"
    );
    let names: Vec<&str> = tree.readable_branches().iter().map(|b| b.name()).collect();
    assert_eq!(names, ["x"]);
    // Past a branch that holds entries: not that error.
    let e = tree.read("x", 0..200).expect_err("past the end");
    assert!(!e.to_string().contains("none of the tree's"), "{e}");
    let mut read = 0;
    for batch in tree.reader().build().expect("reader") {
        let batch = batch.expect("batch");
        read += batch.len();
    }
    assert_eq!(read, 100);
    let rows = tree
        .rows::<Late>()
        .and_then(Iterator::collect::<Result<Vec<_>, _>>);
    assert!(rows.is_err());
    // Neither merged nor extended: what comes after would be misplaced.
    let to = dir.0.join("out.root");
    assert_eq!(
        kind(rhizoid_io::merge(
            [&path, &path],
            &to,
            rhizoid_io::MergeOptions::new()
        )),
        ErrorKind::Unsupported
    );
    assert!(!to.exists());
    let extended = update_or_abort(&path, |f| {
        let options = TreeOptions::new().if_exists(IfExists::Extend);
        let mut t = f.tree::<Late>("gap", options)?;
        t.fill(Late { x: 2, late: 0.5 })?;
        t.finish()
    });
    assert_eq!(kind(extended), ErrorKind::Unsupported);
}

/// Steps of one entry, of 2^40 the header claims.
#[test]
fn clusters_are_no_more_than_baskets_make() {
    let file = File::from_source(CLUSTERS.to_vec(), ReadOptions::new()).expect("file");
    let name = file.keys().next().expect("a key").name().to_owned();
    let tree = file.tree(&name).expect("tree");
    assert!(tree.len() > 1 << 39);
    assert!(tree.clusters().len() < 1 << 20);
    assert_eq!(tree.clusters().last().map(|c| c.end), Some(tree.len()));
    let batches = tree.reader().batch_size(BatchSize::entries(1)).build();
    assert_eq!(kind(batches), ErrorKind::LimitExceeded);
}

/// The commit writes the root record where it says it is.
#[test]
fn records_that_are_elsewhere_are_not_updated() {
    let dir = Dir::new("record");
    for at in [239, 243] {
        let mut bytes = DIRS.to_vec();
        bytes[at] ^= 1;
        let path = dir.file("flip.root", &bytes);
        let before = keys(&path);
        let put = update_or_abort(&path, |f| f.put("n", &Named::new("n", "t")));
        assert_eq!(kind(put), ErrorKind::Unsupported, "{at}");
        assert_eq!(keys(&path), before);
        assert_eq!(std::fs::read(&path).expect("file"), bytes);
    }
}

/// A list of class descriptions that says it has none, with some after that:
/// what an update adds to it would not be found there.
#[test]
fn damaged_descriptions_are_not_added_to() {
    let dir = Dir::new("descriptions");
    let number = |bytes: &[u8], at: usize| {
        let field = bytes[at..at + 4].try_into().expect("four bytes");
        usize::try_from(u32::from_be_bytes(field)).expect("small")
    };
    let mut bytes = LEAVES.to_vec();
    let record = number(&bytes, 37); // fSeekInfo
    let key_len = number(&bytes, record + 12) & 0xFFFF;
    // After the list's header, its TObject and its empty name.
    let count = record + key_len + 6 + 10 + 1;
    assert!((1..100).contains(&number(&bytes, count)));
    bytes[count..count + 4].fill(0);
    let path = dir.file("damaged.root", &bytes);
    let axis = Axis::uniform(2, 0.0, 1.0).expect("axis");
    let hist = Hist1::<f64>::new("h", "h", axis);
    let put = update_or_abort(&path, |f| f.put("h", &hist));
    assert_eq!(kind(put), ErrorKind::Unsupported);
    assert_eq!(std::fs::read(&path).expect("file"), bytes);
}

/// What is past the end the header gives would be written over.
#[test]
fn records_past_the_end_are_not_updated() {
    let dir = Dir::new("end");
    let path = dir.note("n");
    let mut bytes = std::fs::read(&path).expect("file");
    let end = u32::from_be_bytes(bytes[12..16].try_into().expect("fEND"));
    bytes[12..16].copy_from_slice(&(end - 40).to_be_bytes());
    std::fs::write(&path, &bytes).expect("file");
    let put = update_or_abort(&path, |f| f.put("m", &Named::new("m", "t")));
    assert!(put.is_err());
    assert_eq!(std::fs::read(&path).expect("file"), bytes);
}

/// Merging and compacting replace a file once the new one is whole.
#[test]
fn files_are_replaced_whole() {
    let dir = Dir::new("replace");
    let (one, two) = (dir.note("one"), dir.note("two"));
    let before = std::fs::read(&two).expect("file");
    assert!(
        rhizoid_io::merge(
            [&one, &dir.0.join("none.root")],
            &two,
            rhizoid_io::MergeOptions::new()
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&two).expect("file"), before);
    rhizoid_io::merge([&one], &two, rhizoid_io::MergeOptions::new()).expect("merged");
    assert_eq!(keys(&two), ["one"]);
    assert_eq!(
        File::open(&two, ReadOptions::new()).expect("file").name(),
        "two"
    );
    rhizoid_io::compact(&one, &two, rhizoid_io::CompactOptions::new()).expect("compacted");
    assert_eq!(keys(&two), ["one"]);
    // Another name of the file read.
    #[cfg(unix)]
    {
        let link = dir.0.join("link");
        std::fs::hard_link(&one, &link).expect("link");
        rhizoid_io::merge([&one], &link, rhizoid_io::MergeOptions::new()).expect("merged");
        assert_eq!(
            (keys(&one), keys(&link)),
            (vec!["one".to_owned()], vec!["one".to_owned()])
        );
        // Through a symbolic link, what it names.
        let symbolic = dir.0.join("symbolic");
        std::os::unix::fs::symlink(&two, &symbolic).expect("link");
        rhizoid_io::compact(&one, &symbolic, rhizoid_io::CompactOptions::new()).expect("compacted");
        assert!(symbolic.is_symlink());
    }
    let left = std::fs::read_dir(&dir.0).expect("dir");
    let left = left.filter(|e| {
        let name = e.as_ref().expect("entry").file_name();
        name.to_string_lossy().contains("rhizoid-new")
    });
    assert_eq!(left.count(), 0);
}

/// A file being written is not emptied by another writer.
#[test]
fn files_being_written_are_locked() {
    let dir = Dir::new("lock");
    let path = dir.note("n");
    let update = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    assert!(FileWriter::create(&path, WriteOptions::new()).is_err());
    assert!(
        rhizoid_io::compact(dir.note("other"), &path, rhizoid_io::CompactOptions::new()).is_err()
    );
    update.put("m", &Named::new("m", "t")).expect("put");
    update.finish().expect("closed");
    assert_eq!(keys(&path), ["n", "m"]);
    let new = FileWriter::create(&path, WriteOptions::new()).expect("create");
    assert!(FileWriter::create(&path, WriteOptions::new()).is_err());
    new.finish().expect("closed");
    assert_eq!(keys(&path), [] as [String; 0]);
}

/// A child process that another thread starts has the files open until it
/// runs: a file that was closed is not locked by it.
#[cfg(unix)]
#[test]
fn children_do_not_keep_files_locked() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = Dir::new("children");
    let path = dir.0.join("f.root");
    let mut bytes = DIRS.to_vec();
    bytes[239] ^= 1;
    let damaged = dir.file("damaged.root", &bytes);
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::process::Command::new("true").status().ok();
                }
            });
        }
        let write = || {
            for _ in 0..100 {
                let f = FileWriter::create(&path, WriteOptions::new())?;
                f.put("n", &Named::new("n", "t"))?;
                f.finish()?;
                let f = FileWriter::update(&path, UpdateOptions::new())?;
                f.put("m", &Named::new("m", "t"))?;
                f.finish()?;
                rhizoid_io::compact(
                    &path,
                    dir.0.join("g.root"),
                    rhizoid_io::CompactOptions::new(),
                )?;
                // Nor one that was refused.
                let refused = FileWriter::update(&damaged, UpdateOptions::new());
                if kind(refused) != ErrorKind::Unsupported {
                    return Err(std::io::Error::other("locked").into());
                }
            }
            Ok::<_, rhizoid_io::Error>(())
        };
        let written = write();
        done.store(true, Ordering::Relaxed);
        written.expect("written");
    });
}

#[derive(Root, Clone, Copy)]
struct Run {
    run: i32,
}

/// Updates `path` with what `body` adds: commits it, or, if `body` fails,
/// aborts the update and returns `body`'s error.
fn update_or_abort(
    path: &Path,
    body: impl FnOnce(&FileWriter) -> rhizoid_io::Result<()>,
) -> rhizoid_io::Result<()> {
    let f = FileWriter::update(path, UpdateOptions::new())?;
    match body(&f) {
        Ok(()) => f.finish(),
        Err(e) => {
            f.abort()?;
            Err(e)
        }
    }
}

/// Creates `path` with what `body` writes: finishes it, or, if `body`
/// fails, aborts it and returns `body`'s error.
fn create_or_abort(
    path: impl AsRef<Path>,
    body: impl FnOnce(&FileWriter) -> rhizoid_io::Result<()>,
) -> rhizoid_io::Result<()> {
    let f = FileWriter::create(path, WriteOptions::new())?;
    match body(&f) {
        Ok(()) => f.finish(),
        Err(e) => {
            f.abort()?;
            Err(e)
        }
    }
}

/// The kind of the error of an update of `path`.
fn refused(
    path: &Path,
    body: impl FnOnce(&FileWriter) -> rhizoid_io::Result<()>,
) -> (ErrorKind, String) {
    let before = std::fs::read(path).expect("file");
    let e = update_or_abort(path, body).expect_err("refused");
    assert_eq!(std::fs::read(path).expect("file"), before);
    (e.kind(), e.to_string())
}

/// A tree, one in a directory, and an `RNTuple`, of one entry each.
fn written(path: &Path) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("written");
    for name in ["t", "d/t"] {
        let mut t = f.tree::<Run>(name, TreeOptions::new()).expect("written");
        t.fill(Run { run: 1 }).expect("written");
        t.finish().expect("written");
    }
    let mut n = f
        .rntuple::<Run>("n", RNTupleOptions::new())
        .expect("written");
    n.fill(Run { run: 1 }).expect("written");
    n.finish().expect("written");
    f.finish().expect("written");
}

/// A name is taken from when its writer is opened, and given back when it is
/// finished: what two writers, or a writer and a removal, would do to one
/// tree was lost.
#[test]
fn names_being_written_are_taken() {
    use rhizoid_io::ntuple::RNTupleOptions;
    let dir = Dir::new("open");
    let path = dir.0.join("f.root");
    written(&path);
    let taken = |body: fn(&FileWriter) -> rhizoid_io::Result<()>| refused(&path, body);
    for (body, kind) in [
        (
            (|f| {
                let _t = f.tree::<Run>("t", TreeOptions::new().if_exists(IfExists::Extend))?;
                f.remove("t")
            }) as fn(&FileWriter) -> rhizoid_io::Result<()>,
            ErrorKind::InvalidInput,
        ),
        (
            |f| {
                let how = RNTupleOptions::new().if_exists(IfExists::Extend);
                drop(f.rntuple::<Run>("n", how)?);
                f.remove("n")
            },
            ErrorKind::InvalidInput,
        ),
        (
            |f| {
                let _t = f.tree::<Run>("d/t", TreeOptions::new().if_exists(IfExists::Extend))?;
                f.remove("d")
            },
            ErrorKind::InvalidInput,
        ),
        (
            |f| {
                let how = || TreeOptions::new().if_exists(IfExists::Extend);
                let _t = f.tree::<Run>("t", how())?;
                f.tree::<Run>("t", how()).map(drop)
            },
            ErrorKind::AlreadyExists,
        ),
        (
            |f| {
                let _t = f.tree::<Run>("new", TreeOptions::new())?;
                f.rntuple::<Run>("new", RNTupleOptions::new()).map(drop)
            },
            ErrorKind::AlreadyExists,
        ),
        (
            |f| {
                drop(f.tree::<Run>("new", TreeOptions::new())?);
                f.put("new", &Named::new("new", ""))
            },
            ErrorKind::AlreadyExists,
        ),
        (
            |f| {
                let _t = f.tree::<Run>("new", TreeOptions::new())?;
                f.mkdir("new").map(drop)
            },
            ErrorKind::AlreadyExists,
        ),
        // A directory behind an object of its name is out of reach.
        (
            |f| f.put("d", &Named::new("d", "")),
            ErrorKind::AlreadyExists,
        ),
    ] {
        assert_eq!(taken(body).0, kind);
    }
}

/// One after the other, both are written.
#[test]
fn names_are_given_back() {
    use rhizoid_io::ntuple::RNTupleOptions;
    let dir = Dir::new("back");
    let path = dir.0.join("f.root");
    written(&path);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extended");
    let mut t = f
        .tree::<Run>("t", TreeOptions::new().if_exists(IfExists::Extend))
        .expect("extended");
    t.fill(Run { run: 2 }).expect("extended");
    t.finish().expect("extended");
    let mut n = f
        .rntuple::<Run>("n", RNTupleOptions::new().if_exists(IfExists::Extend))
        .expect("extended");
    n.fill(Run { run: 2 }).expect("extended");
    n.finish().expect("extended");
    f.finish().expect("extended");
    let file = File::open(&path, ReadOptions::new()).expect("file");
    assert_eq!(
        file.tree("t")
            .expect("t")
            .read("run", ..)
            .expect("run")
            .len(),
        2
    );
    assert_eq!(
        file.rntuple("n")
            .expect("n")
            .read("run", ..)
            .expect("run")
            .len(),
        2
    );
}

/// What is there is not extended for one of several reasons: the message
/// says which.
#[test]
fn extensions_that_cannot_be_say_why() {
    let dir = Dir::new("why");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("written");
    f.tree::<Run>("t", TreeOptions::new())
        .expect("written")
        .finish()
        .expect("written");
    f.rntuple::<Run>("n", RNTupleOptions::new())
        .expect("written")
        .finish()
        .expect("written");
    f.finish().expect("written");
    let how = |how| TreeOptions::new().if_exists(how);
    let (kind, message) = refused(&path, |f| f.tree::<Run>("t", TreeOptions::new()).map(drop));
    assert!(
        kind == ErrorKind::AlreadyExists && message.contains("`if_exists`"),
        "{message}"
    );
    let (_, message) = refused(&path, |f| {
        f.tree::<Run>("new", TreeOptions::new())?.finish()?;
        f.tree::<Run>("new", how(IfExists::Extend)).map(drop)
    });
    assert!(message.contains("another update"), "{message}");
    let (_, message) = refused(&path, |f| {
        f.tree::<Run>("n", how(IfExists::Extend)).map(drop)
    });
    assert!(message.contains("not a TTree"), "{message}");
    let (kind, message) = refused(&path, |f| {
        f.tree::<Run>("tt", how(IfExists::AddBranches)).map(drop)
    });
    assert!(
        kind == ErrorKind::NotFound && message.contains("did you mean `t`"),
        "{message}"
    );
}

/// A file that was not closed is read, and nothing else.
#[test]
fn files_not_closed_are_not_rewritten() {
    let dir = Dir::new("unclosed");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("n", &Named::new("n", "t")).expect("put");
    drop(f);
    assert_eq!(keys(&path), ["n"]);
    let to = dir.0.join("to.root");
    let (kind, message) = refused(&path, |_| Ok(()));
    assert!(
        kind == ErrorKind::Unsupported && message.contains("not closed"),
        "{message}"
    );
    for e in [
        rhizoid_io::compact(&path, &to, rhizoid_io::CompactOptions::new()).expect_err("refused"),
        rhizoid_io::merge([&path], &to, rhizoid_io::MergeOptions::new()).expect_err("refused"),
    ] {
        assert!(e.to_string().contains("not closed"), "{e}");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }
}

/// Clusters past the entries: extending them overflowed.
#[test]
fn clusters_past_the_entries_are_not_extended() {
    let dir = Dir::new("range");
    let path = dir.0.join("f.root");
    let plain = WriteOptions::new().compression(rhizoid_io::Compression::NONE);
    let f = FileWriter::create(&path, plain).expect("create");
    f.tree::<Run>("t", TreeOptions::new())
        .expect("t")
        .finish()
        .expect("finish");
    f.finish().expect("close");
    let extend = |path: &Path| {
        let f = FileWriter::update(path, UpdateOptions::new())?;
        let mut t = f.tree::<Run>("t", TreeOptions::new().if_exists(IfExists::Extend))?;
        for run in 0..77 {
            t.fill(Run { run })?;
        }
        t.finish()?;
        f.finish()
    };
    extend(&path).expect("extended");
    extend(&path).expect("extended");
    // The end of the first range of clusters, 76, then its size, 77.
    let mut bytes = std::fs::read(&path).expect("file");
    let ends = [76_i64.to_be_bytes(), 153_i64.to_be_bytes()].concat();
    let at = bytes.windows(16).rposition(|w| w == ends);
    let at = at.unwrap_or_else(|| {
        bytes
            .windows(8)
            .rposition(|w| w == 76_i64.to_be_bytes())
            .expect("a range")
    });
    bytes[at..at + 8].copy_from_slice(&i64::MAX.to_be_bytes());
    std::fs::write(&path, &bytes).expect("file");
    assert_eq!(kind(extend(&path)), ErrorKind::Malformed);
}

/// A directory that was removed is made again by what is written into it
/// then, and not by what still has it: that was lost.
#[test]
fn removed_directories_are_gone() {
    let dir = Dir::new("gone");
    let path = dir.0.join("f.root");
    let named = |name: &str| Named::new(name, "");
    let all = |path: &Path| -> Vec<String> {
        let file = File::open(path, ReadOptions::new()).expect("file");
        assert!(file.check().expect("check").is_ok());
        let mut out = Vec::new();
        for d in file.root().walk() {
            let d = d.expect("a directory");
            out.extend(d.keys().map(|k| format!("{}/{}", d.path(), k.name())));
        }
        out
    };
    let f = FileWriter::create(&path, WriteOptions::new()).expect("written");
    f.put("d/e/h", &named("h")).expect("written");
    f.remove("d").expect("written");
    f.put("d/k", &named("k")).expect("written");
    f.finish().expect("written");
    assert_eq!(all(&path), ["/d", "d/k"]);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("updated");
    f.put("w/h", &named("h")).expect("updated");
    f.remove("w").expect("updated");
    f.put("w/k", &named("k")).expect("updated");
    f.remove("d").expect("updated");
    f.put("d/l", &named("l")).expect("updated");
    f.finish().expect("updated");
    assert_eq!(all(&path), ["/w", "/d", "w/k", "d/l"]);
    // What has it is told.
    let (kind, message) = refused(&path, |f| {
        let d = f.mkdir("new/in")?;
        f.remove("new")?;
        d.put("k", &Named::new("k", ""))
    });
    assert!(
        kind == ErrorKind::InvalidInput && message.contains("removed"),
        "{message}"
    );
    // What failed, or only looked, did not write.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("removed");
    assert!(f.remove("d/nope").is_err() && f.remove("d/l;7").is_err());
    f.mkdir("w").map(drop).expect("removed");
    f.remove("w").expect("removed");
    f.remove("d").expect("removed");
    f.finish().expect("removed");
    assert_eq!(all(&path), [] as [String; 0]);
}

/// No directory is made for what is refused.
#[test]
fn refused_names_make_no_directory() {
    let dir = Dir::new("none");
    let path = dir.note("n");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("updated");
    let add = TreeOptions::new().if_exists(IfExists::AddBranches);
    assert!(f.tree::<Run>("a/t", add).is_err());
    assert!(f.put("b/x;1", &Named::new("x", "")).is_err());
    f.put("m", &Named::new("m", "")).expect("updated");
    f.finish().expect("updated");
    assert_eq!(keys(&path), ["n", "m"]);
    let (kind, _) = refused(&path, |f| {
        let add = RNTupleOptions::new().if_exists(IfExists::AddBranches);
        f.rntuple::<Run>("new", add).map(drop)
    });
    assert_eq!(kind, ErrorKind::Unsupported);
    let (_, message) = refused(&path, |f| f.remove("n;3"));
    assert!(message.contains("no cycle 3 of `n`"), "{message}");
}

/// A sink of which one write fails.
#[derive(Clone)]
struct Failing {
    bytes: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    left: std::sync::Arc<std::sync::atomic::AtomicI32>,
}

impl rhizoid_io::WriteAt for Failing {
    fn write_all_at(&mut self, at: rhizoid_io::FileOffset, b: &[u8]) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        if self.left.fetch_sub(1, Ordering::Relaxed) == 0 {
            return Err(std::io::Error::other("full"));
        }
        self.bytes.lock().expect("bytes").write_all_at(at, b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A writer that lost a cluster does not finish: it was as if it had not.
#[test]
fn writers_that_failed_do_not_finish() {
    #[derive(Root)]
    struct Two {
        x: i32,
        y: f64,
    }
    let mut failed = 0;
    for at in 0..40 {
        for (ntuple, dropped) in [(false, false), (true, false), (false, true), (true, true)] {
            let sink = Failing {
                bytes: std::sync::Arc::default(),
                left: std::sync::Arc::new(at.into()),
            };
            let Ok(f) = FileWriter::create_in(sink.clone(), "f.root", WriteOptions::new()) else {
                continue;
            };
            let rows = (0..6).map(|x| Two { x, y: f64::from(x) });
            let mut lost = false;
            let finished = if ntuple {
                let options = RNTupleOptions::new().cluster_bytes(24);
                let Ok(mut w) = f.rntuple::<Two>("t", options) else {
                    continue;
                };
                rows.for_each(|row| lost |= w.fill(row).is_err());
                if dropped {
                    drop(w);
                    Ok(())
                } else {
                    w.finish()
                }
            } else {
                let Ok(mut w) = f.tree::<Two>("t", TreeOptions::new().cluster_entries(2)) else {
                    continue;
                };
                rows.for_each(|row| lost |= w.fill(row).is_err());
                if dropped {
                    drop(w);
                    Ok(())
                } else {
                    w.finish()
                }
            };
            let closed = f.finish();
            failed += usize::from(lost);
            if dropped {
                // Whatever was lost, a dropped writer fails the file, which
                // is left not closed, without it.
                let e = closed.expect_err("a writer was dropped");
                assert_eq!(e.kind(), ErrorKind::InvalidInput, "{at} {ntuple}: {e}");
                let bytes = sink.bytes.lock().expect("bytes").clone();
                let file = File::from_source(bytes, ReadOptions::new()).expect("recovered");
                assert!(!file.diagnostics().is_empty(), "{at} {ntuple}");
                assert!(!file.contains("t"), "{at} {ntuple}");
            } else if lost {
                assert!(
                    finished.is_err() || closed.is_err(),
                    "{at} {ntuple} {dropped}"
                );
            }
        }
    }
    assert!(failed > 10, "{failed}");
}

/// A `put_tree` whose cluster cannot be written leaves nothing behind: its
/// name is free again, and the file is finished without it.
#[test]
fn failed_puts_leave_their_name_free() {
    use std::sync::atomic::Ordering;
    let sink = Failing {
        bytes: std::sync::Arc::default(),
        left: std::sync::Arc::new(i32::MAX.into()),
    };
    let f = FileWriter::create_in(sink.clone(), "f.root", WriteOptions::new()).expect("create");
    // The next write fails: the first cluster's, written by `write` as soon
    // as the entries reach the default 30 MB of a cluster.
    sink.left.store(0, Ordering::Relaxed);
    let x: Vec<i32> = (0..7_500_000).collect();
    let e = f
        .put_tree("t", [("x", x.into())], TreeOptions::new())
        .expect_err("no room");
    assert_eq!(e.kind(), ErrorKind::Io, "{e}");
    assert_eq!(e.to_string(), "full (in key `t`)");
    f.put_tree("t", [("x", vec![1_i32, 2].into())], TreeOptions::new())
        .expect("the name is free");
    f.finish().expect("finish");
    let bytes = sink.bytes.lock().expect("bytes").clone();
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    assert_eq!(file.tree("t").expect("t").len(), 2);
}

/// Only the keys are damaged: what the records say is copied.
#[test]
fn files_with_damaged_keys_are_copied() {
    let dir = Dir::new("keys");
    let path = dir.0.join("f.root");
    written(&path);
    let mut bytes = std::fs::read(&path).expect("file");
    let name_len = u32::from_be_bytes(bytes[28..32].try_into().expect("fNbytesName"));
    // The root directory's fSeekKeys, the last of its three places.
    let at = 100 + usize::try_from(name_len).expect("small") + 2 + 4 + 4 + 4 + 4 + 4 + 4;
    bytes[at..at + 4].copy_from_slice(&0x7FFF_0000_u32.to_be_bytes());
    std::fs::write(&path, &bytes).expect("file");
    assert_eq!(
        File::open(&path, ReadOptions::new())
            .expect("file")
            .diagnostics()
            .len(),
        1
    );
    let to = dir.0.join("to.root");
    rhizoid_io::compact(&path, &to, rhizoid_io::CompactOptions::new()).expect("compacted");
    assert_eq!(keys(&to), keys(&path));
    let e = FileWriter::update(&path, UpdateOptions::new()).expect_err("damaged");
    assert!(
        e.to_string().contains("f.root") && std::error::Error::source(&e).is_some(),
        "{e}"
    );
}

/// A segment as the free list stores it: its version, its first byte, its
/// last.
fn segment(first: u64, last: u64) -> [u8; 10] {
    let mut out = [0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    out[2..6].copy_from_slice(&u32::try_from(first).expect("small").to_be_bytes());
    out[6..].copy_from_slice(&u32::try_from(last).expect("small").to_be_bytes());
    out
}

/// What the free list the header names has: where in the file each segment
/// is, its first byte and its last.
fn free_list(bytes: &[u8]) -> Vec<(usize, u64, u64)> {
    let number = |at: usize| {
        let four = bytes[at..at + 4].try_into().expect("four");
        u32::from_be_bytes(four)
    };
    let small = |at: usize| usize::try_from(number(at)).expect("small");
    let (list, len) = (small(16), small(20));
    let key = usize::from(u16::from_be_bytes([bytes[list + 14], bytes[list + 15]]));
    (list + key..list + len)
        .step_by(10)
        .map(|at| (at, number(at + 2).into(), number(at + 6).into()))
        .collect()
}

/// Whether the free list of a file names a byte.
fn names(bytes: &[u8], at: u64) -> bool {
    free_list(bytes).iter().any(|s| s.1 <= at && at <= s.2)
}

/// Where the free list of a file names a segment.
fn listed_at(bytes: &[u8], first: u64, last: u64) -> usize {
    let segments = free_list(bytes);
    let found = segments.iter().find(|s| (s.1, s.2) == (first, last));
    found.expect("the free list names the space").0
}

/// A file of long objects, those of `gone` removed by an update; and where
/// each object is or was, in the order of `names`.
fn with_removed(path: &Path, names: &[&str], gone: &[&str]) -> Vec<u64> {
    let f = FileWriter::create(path, WriteOptions::new()).expect("create");
    for name in names {
        let text = "0123456789".repeat(20);
        f.put(name, &Named::new(*name, text)).expect("put");
    }
    f.finish().expect("finish");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let root = file.root();
    let at = |name: &&str| root.key(name, None).expect("key").offset().get();
    let places = names.iter().map(at).collect();
    let f = FileWriter::update(path, UpdateOptions::new()).expect("update");
    for name in gone {
        f.remove(name).expect("remove");
    }
    f.finish().expect("finish");
    places
}

/// A free list that names the same space twice is damaged: nothing it names
/// is written to. Two objects were written there, one over the other.
#[test]
fn space_listed_twice_is_not_written_to() {
    let dir = Dir::new("twice");
    let path = dir.0.join("f.root");
    let at = with_removed(&path, &["a", "x", "b", "y", "c"], &["x", "y"]);
    let mut bytes = std::fs::read(&path).expect("read");
    let second = listed_at(&bytes, at[3], at[4] - 1);
    bytes[second..second + 10].copy_from_slice(&segment(at[1], at[2] - 1));
    std::fs::write(&path, &bytes).expect("write");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    // As long as what was there: the space holds one of them.
    let (one, two) = ("9876543210".repeat(20), "1357924680".repeat(20));
    f.put("p", &Named::new("p", &one)).expect("put");
    f.put("q", &Named::new("q", &two)).expect("put");
    f.finish().expect("finish");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    for (name, title) in [("p", one), ("q", two)] {
        let read = file.get::<Named>(name).expect(name);
        assert_eq!(read, Named::new(name, title));
    }
    let small = |n: u64| usize::try_from(n).expect("small");
    let gap = small(at[1])..small(at[2]);
    let after = std::fs::read(&path).expect("read");
    assert_eq!(after[gap.clone()], bytes[gap], "written to");
    assert!(!names(&after, at[1]), "a damaged list is not kept");
}

/// A free list older than the file's end, as ROOT leaves in a file it saves
/// (`AutoSave("SaveSelf")`) and does not close, names what was written
/// since: it is not kept, or ROOT would write over that.
#[test]
fn a_free_list_that_is_not_current_is_not_kept() {
    let dir = Dir::new("old-list");
    let path = dir.0.join("f.root");
    let at = with_removed(&path, &["a", "x", "b", "y", "c"], &["x", "y"]);
    let mut bytes = std::fs::read(&path).expect("read");
    let small = |n: u64| usize::try_from(n).expect("small");
    bytes[small(at[1])..][..4].fill(0);
    listed_at(&bytes, at[3], at[4] - 1);
    // The end of the file moves, by a gap; the list does not say so.
    let end = u32::try_from(bytes.len()).expect("small");
    assert_eq!(bytes[12..16], end.to_be_bytes());
    bytes[12..16].copy_from_slice(&(end + 20).to_be_bytes());
    bytes.extend((-20_i32).to_be_bytes());
    bytes.extend([0; 16]);
    std::fs::write(&path, &bytes).expect("write");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("n", &Named::new("n", "")).expect("put");
    f.finish().expect("finish");
    let after = std::fs::read(&path).expect("read");
    assert!(!names(&after, at[1]) && !names(&after, at[3]));
}

/// A free segment that is a record, where the records can be followed, is
/// dropped from the list.
#[test]
fn a_record_that_is_listed_is_dropped_from_the_list() {
    let dir = Dir::new("record");
    let path = dir.0.join("f.root");
    let at = with_removed(&path, &["a", "x", "b", "y", "c"], &["x", "y"]);
    let mut bytes = std::fs::read(&path).expect("read");
    let second = listed_at(&bytes, at[3], at[4] - 1);
    bytes[second..second + 10].copy_from_slice(&segment(at[2], at[3] - 1));
    std::fs::write(&path, &bytes).expect("write");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("n", &Named::new("n", "")).expect("put");
    f.finish().expect("finish");
    let after = std::fs::read(&path).expect("read");
    assert!(!names(&after, at[2]), "the list names an object");
}

/// A free segment that goes on past where the records can be followed stays
/// in the list whole, and is not written to.
#[test]
fn a_segment_past_where_the_records_stop_is_kept() {
    let dir = Dir::new("part");
    let path = dir.0.join("f.root");
    let at = with_removed(&path, &["a", "x", "y", "b"], &["x", "y"]);
    let mut bytes = std::fs::read(&path).expect("read");
    listed_at(&bytes, at[1], at[3] - 1);
    let small = |n: u64| usize::try_from(n).expect("small");
    let marker = -i32::try_from(at[2] - at[1]).expect("small");
    bytes[small(at[1])..][..4].copy_from_slice(&marker.to_be_bytes());
    bytes[small(at[2])..][..4].fill(0);
    std::fs::write(&path, &bytes).expect("write");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("n", &Named::new("n", "")).expect("put");
    f.finish().expect("finish");
    let after = std::fs::read(&path).expect("read");
    listed_at(&after, at[1], at[3] - 1);
    let gap = small(at[1])..small(at[3]);
    assert_eq!(after[gap.clone()], bytes[gap], "written to");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
}

/// A free list that is damaged and names objects in use does not get them
/// written over, wherever it says the free space ends: in space with no
/// marker, nothing but the records says what is free.
#[test]
fn a_free_list_that_lies_frees_no_object() {
    let dir = Dir::new("lies");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(
        &path,
        WriteOptions::new().compression(rhizoid_io::Compression::NONE),
    )
    .expect("create");
    // Bytes that read as markers: 0xC3A9, again and again.
    let text = "\u{e9}".repeat(400);
    for name in ["a", "first", "b", "c"] {
        f.put(name, &Named::new(name, &text)).expect("put");
    }
    f.finish().expect("finish");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let root = file.root();
    let at = |name: &str| root.key(name, None).expect("key").offset().get();
    let (hole, b, c) = (at("first"), at("b"), at("c"));
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("first").expect("remove");
    f.finish().expect("finish");
    let mut bytes = std::fs::read(&path).expect("read");
    let small = |n: u64| usize::try_from(n).expect("small");
    bytes[small(hole)..small(hole) + 4].fill(0);
    let listed = listed_at(&bytes, hole, b - 1);
    for last in [b, b + 100, b + 101, b + 700, c - 1, c + 300] {
        bytes[listed..listed + 10].copy_from_slice(&segment(hole, last));
        std::fs::write(&path, &bytes).expect("write");
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        // Longer than the space there is.
        f.put("n", &Named::new("n", "n".repeat(1100))).expect("put");
        f.finish().expect("finish");
        let after = std::fs::read(&path).expect("read");
        let named = small(hole)..small(last) + 1;
        assert_eq!(after[named.clone()], bytes[named], "written to: {last}");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        for name in ["a", "b", "c"] {
            let read = file.get::<Named>(name).expect(name);
            assert_eq!(read, Named::new(name, &text), "{last}");
        }
    }
}

/// Free space without a marker, which ATLAS's files have and uproot leaves:
/// an update keeps it in the free list, and does not write there. It dropped
/// it and all the free space after it, and `check` then refused the file.
#[test]
fn free_space_without_a_marker_stays_free() {
    let dir = Dir::new("unmarked");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let text = "0123456789".repeat(20);
    let long = |name: &str| Named::new(name, &text);
    for name in ["a", "first", "b", "second", "c"] {
        f.put(name, &long(name)).expect("put");
    }
    f.finish().expect("finish");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let root = file.root();
    let gaps = ["first", "second"].map(|name| {
        let key = root.key(name, None).expect("key");
        usize::try_from(key.offset().get()).expect("small")
    });
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("first").expect("remove");
    f.remove("second").expect("remove");
    f.finish().expect("finish");
    let mut bytes = std::fs::read(&path).expect("read");
    let gaps = gaps.map(|at| {
        let marker = i32::from_be_bytes(bytes[at..at + 4].try_into().expect("four"));
        assert!(marker < -50, "a gap: {marker}");
        bytes[at..at + 4].fill(0);
        at..at + usize::try_from(-marker).expect("small")
    });
    std::fs::write(&path, &bytes).expect("write");
    let report = || {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        file.check().expect("check")
    };
    let before = report();
    assert!(before.is_ok(), "{before:?}");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("n", &Named::new("n", "")).expect("put");
    f.finish().expect("finish");
    let after = report();
    assert!(after.is_ok(), "{after:?}");
    assert!(
        after.gap_bytes >= before.gap_bytes,
        "the space is still free: {before:?} {after:?}"
    );
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("m", &Named::new("m", "")).expect("put");
    f.finish().expect("finish");
    assert!(report().is_ok());
    let written = std::fs::read(&path).expect("read");
    for gap in gaps {
        assert_eq!(written[gap.clone()], bytes[gap], "written to");
    }
    assert_eq!(keys(&path), ["a", "b", "c", "n", "m"]);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    for name in ["a", "b", "c"] {
        assert_eq!(file.get::<Named>(name).expect(name), long(name));
    }
}

/// A class has one layout a version in a file: objects of another one would
/// read as something else.
#[test]
fn a_class_has_one_layout_a_version() {
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Ev")]
    struct Old {
        x: f32,
        n: i32,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Ev")]
    struct New {
        x: f32,
        n: i32,
        extra: f64,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Ev", version = 2)]
    struct Newer {
        x: f32,
        n: i32,
        extra: f64,
    }
    #[derive(Root)]
    struct Row {
        evs: Vec<New>,
    }
    let dir = Dir::new("layouts");
    let path = dir.0.join("f.root");
    let (old, new) = (
        Old { x: 1.0, n: 2 },
        New {
            x: 1.0,
            n: 2,
            extra: 3.0,
        },
    );
    let newer = Newer {
        x: 1.0,
        n: 2,
        extra: 3.0,
    };
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("a", &old).expect("create");
    f.finish().expect("create");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f.put("b", &new).expect_err("another layout");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let text = e.to_string();
    assert!(
        text.contains("no such member in one and `extra: double` in the other"),
        "{text}"
    );
    let (kind_of, _) = refused(&path, |f| f.tree::<Row>("t", TreeOptions::new()).map(drop));
    assert_eq!(kind_of, ErrorKind::Unsupported);
    let fresh = dir.0.join("fresh.root");
    let e = create_or_abort(&fresh, |f| {
        f.put("a", &old)?;
        f.put("b", &new)
    });
    assert_eq!(kind(e), ErrorKind::Unsupported);

    // The same layout, and another version.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("c", &old).expect("update");
    f.put("d", &newer).expect("update");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.get::<Old>("c").expect("c"), old);
    assert_eq!(file.get::<Newer>("d").expect("d"), newer);
}

mod layouts {
    pub(crate) mod trk {
        #[derive(rhizoid_io::Root, Clone, Debug, PartialEq)]
        pub(crate) struct Wrap {
            pub(crate) h: Hit,
        }
        #[derive(rhizoid_io::Root, Clone, Debug, PartialEq)]
        pub(crate) struct Hit {
            pub(crate) id: i32,
        }
    }
    pub(crate) mod cal {
        #[derive(rhizoid_io::Root, Clone, Debug, PartialEq)]
        pub(crate) struct Wrap {
            pub(crate) h: Hit,
        }
        #[derive(rhizoid_io::Root, Clone, Debug, PartialEq)]
        pub(crate) struct Hit {
            pub(crate) cell: i16,
            pub(crate) e: f64,
        }
    }
    #[derive(rhizoid_io::Root, Clone, Debug, PartialEq)]
    #[root(class = "Hit", version = 2)]
    pub(crate) struct HitV2 {
        pub(crate) id: i32,
        pub(crate) t: f32,
    }
}

/// Two layouts of a class in one object or one row are refused too, and two
/// versions in one tree. An `RNTuple` describes its own fields: it may have
/// what it likes.
#[test]
fn a_row_has_one_layout_of_a_class() {
    use layouts::{HitV2, cal, trk};
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Both {
        a: trk::Hit,
        b: Vec<cal::Hit>,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Versions {
        a: trk::Hit,
        b: HitV2,
    }
    // Alike, but for what is in what they hold.
    #[derive(Root)]
    struct Wraps {
        a: trk::Wrap,
        b: cal::Wrap,
    }
    let dir = Dir::new("row-layouts");
    let path = dir.0.join("f.root");
    let both = Both {
        a: trk::Hit { id: 3 },
        b: vec![cal::Hit { cell: 4, e: 5.0 }],
    };
    let versions = Versions {
        a: trk::Hit { id: 3 },
        b: HitV2 { id: 4, t: 5.0 },
    };
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let e = f.put("o", &both).expect_err("two layouts in an object");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert!(e.to_string().contains("`id: int` in one"), "{e}");
    assert_eq!(
        kind(f.tree::<Both>("t", TreeOptions::new())),
        ErrorKind::Unsupported
    );
    let wraps = Wraps {
        a: trk::Wrap { h: both.a.clone() },
        b: cal::Wrap {
            h: both.b[0].clone(),
        },
    };
    assert_eq!(kind(f.put("o", &wraps)), ErrorKind::Unsupported);
    assert_eq!(
        kind(f.tree::<Wraps>("d/t", TreeOptions::new())),
        ErrorKind::Unsupported
    );
    let e = f
        .tree::<Versions>("t", TreeOptions::new())
        .expect_err("two versions in a tree");
    assert_eq!(e.object_path(), Some("t"));
    // An object's parts say their versions.
    f.put("o", &versions).expect("create");
    let mut n = f
        .rntuple::<Both>("n", RNTupleOptions::new())
        .expect("create");
    n.fill(&both).expect("create");
    n.finish().expect("create");
    f.finish().expect("create");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.get::<Versions>("o").expect("o"), versions);
    let rows = file.rntuple("n").expect("n");
    let rows: Vec<Both> = rows
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(rows, [both]);
}

/// Nor does a tree get a second version of a class in branches added to it.
#[test]
fn branches_added_have_the_versions_there_are() {
    use layouts::{HitV2, trk};
    #[derive(Root)]
    struct Old {
        a: Vec<trk::Hit>,
    }
    #[derive(Root)]
    struct New {
        b: Vec<HitV2>,
    }
    #[derive(Root)]
    struct Same {
        b: trk::Hit,
    }
    let dir = Dir::new("added-versions");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut t = f.tree::<Old>("t", TreeOptions::new()).expect("create");
    t.fill(Old {
        a: vec![trk::Hit { id: 1 }],
    })
    .expect("create");
    t.finish().expect("create");
    f.finish().expect("create");
    let add = || TreeOptions::new().if_exists(IfExists::AddBranches);
    let (kind_of, text) = refused(&path, |f| f.tree::<New>("t", add()).map(drop));
    assert_eq!(kind_of, ErrorKind::Unsupported);
    assert!(text.contains("versions 1 and 2"), "{text}");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("the same version");
    let mut t = f.tree::<Same>("t", add()).expect("the same version");
    t.fill(Same {
        b: trk::Hit { id: 2 },
    })
    .expect("the same version");
    t.finish().expect("the same version");
    f.finish().expect("the same version");
}

/// A field added to the records of an `RNTuple` is what its extension says.
#[test]
fn rntuples_say_which_field_is_new() {
    use layouts::{HitV2, trk};
    #[derive(Root)]
    struct Old {
        hits: Vec<trk::Hit>,
    }
    #[derive(Root)]
    struct New {
        hits: Vec<HitV2>,
    }
    let dir = Dir::new("rntuple-layouts");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut n = f
        .rntuple::<Old>("n", RNTupleOptions::new())
        .expect("create");
    n.fill(Old { hits: vec![] }).expect("create");
    n.finish().expect("create");
    f.finish().expect("create");
    let (kind_of, text) = refused(&path, |f| {
        let options = RNTupleOptions::new().if_exists(IfExists::Extend);
        f.rntuple::<New>("n", options).map(drop)
    });
    assert_eq!(kind_of, ErrorKind::InvalidInput);
    assert!(text.contains("`t`, float where it has none"), "{text}");
}

/// The baskets an older cycle of a tree shares with one that was extended, or
/// given branches, in the same update are not the removal's to free.
#[test]
fn removing_a_cycle_keeps_the_tree_that_goes_on_from_it() {
    #[derive(Root)]
    struct X {
        x: i32,
    }
    #[derive(Root)]
    struct Y {
        y: f64,
    }
    let dir = Dir::new("cycles");
    for (how, total) in [(IfExists::Extend, 160), (IfExists::AddBranches, 150)] {
        let path = dir.file("f.root", CYCLES);
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        let options = TreeOptions::new().if_exists(how);
        if how == IfExists::Extend {
            let mut t = f.tree::<X>("t", options).expect("update");
            for x in 150..160 {
                t.fill(X { x }).expect("update");
            }
            t.finish().expect("update");
        } else {
            let mut t = f.tree::<Y>("t", options).expect("update");
            for _ in 0..150 {
                t.fill(Y { y: 0.5 }).expect("update");
            }
            t.finish().expect("update");
        }
        f.remove("t;1").expect("update");
        f.finish().expect("update");
        // What is freed is written over.
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("another");
        f.put("n", &Named::new("n", "x".repeat(300)))
            .expect("another");
        f.finish().expect("another");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        assert!(!file.contains("t;1") && file.contains("t;3"));
        let tree = file.tree("t").expect("tree");
        let x = tree.column::<i32>("x").expect("x");
        let wanted: Vec<i32> = (0..total).collect();
        assert_eq!(x.read(..).expect("read"), wanted);
    }
}

/// What is too large for the format is `LimitExceeded`, wherever it is.
#[test]
fn names_too_long_to_write_are_past_the_limit() {
    let dir = Dir::new("long");
    for n in [40_000, 70_000] {
        let long = "n".repeat(n);
        let fails = |body: &dyn Fn(&FileWriter) -> rhizoid_io::Result<()>| {
            kind(create_or_abort(dir.0.join("f.root"), body))
        };
        let named = Named::new("n", "t");
        let of: [ErrorKind; 4] = [
            fails(&|f| f.put(&long, &named)),
            fails(&|f| f.put("n", &Named::new("n", long.clone()))),
            fails(&|f| f.mkdir(&long).map(drop)),
            fails(&|f| {
                let mut t = f.tree::<Run>(&long, TreeOptions::new())?;
                t.fill(Run { run: 1 })?;
                t.finish()
            }),
        ];
        assert_eq!(of, [ErrorKind::LimitExceeded; 4], "{n}");
    }
}

/// An error says which file, column, tree and member it is of, once, and
/// `context` has them all.
#[test]
fn errors_say_where() {
    use rhizoid_io::columnar::{Column, FieldType};

    use rhizoid_io::Context;
    let dir = Dir::new("where");
    let path = dir.0.join("f.root");
    written(&path);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("d/t").expect("tree");
    let e = tree.column::<String>("run").expect_err("a number");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert_eq!(e.object_path(), Some("d/t"));
    assert_eq!(
        e.to_string(),
        "the column holds i32, not String (in column `run`, in key `d/t`)"
    );
    let e = tree.read("run", 5..9).expect_err("past the end");
    assert_eq!(e.object_path(), Some("d/t"), "{e}");
    assert!(e.context().any(|c| *c == Context::Column("run".into())));

    let ntuple = file.rntuple("n").expect("ntuple");
    let e = ntuple.read("run", 5..9).expect_err("past the end");
    assert_eq!(e.object_path(), Some("n"), "{e}");
    assert!(e.context().any(|c| *c == Context::Column("run".into())));

    // Of what is written, too.
    let f = FileWriter::create(dir.0.join("w.root"), WriteOptions::new()).expect("open");
    let fields = [("x", FieldType::of::<i32>())];
    let text = Column::from(vec![String::from("a")]);
    for mut w in [
        f.tree_columns("d/t", &fields, TreeOptions::new())
            .expect("write"),
        f.rntuple_columns("d/n", &fields, RNTupleOptions::new())
            .expect("write"),
    ] {
        let e = w.write_columns(&[&text]).expect_err("text");
        assert!(e.object_path().is_some_and(|p| p.starts_with("d/")), "{e}");
        assert!(e.context().any(|c| *c == Context::Column("x".into())));
    }
    // A name whose writer was dropped is refused to `put` and to
    // `mkdir`, saying so (and naming it in the message, not again in
    // the context).
    let taken = "the writer of `d/t` was dropped before `finish`: `d/t` stays taken, \
                 nothing it wrote is in the file, and finishing the file fails; call \
                 `finish` on every writer";
    let e = f
        .mkdir("d")
        .expect("write")
        .put("t", &Named::new("t", "t"))
        .expect_err("taken");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(e.object_path(), Some("d/t"));
    assert_eq!(e.to_string(), taken);
    let e = f.mkdir("d/t").map(drop).expect_err("taken");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(e.object_path(), Some("d/t"));
    assert_eq!(e.to_string(), taken);
    let e = f.finish().expect_err("the writers were dropped");
    assert_eq!(e.object_path(), Some("d/t"), "{e}");
    assert_eq!(
        e.to_string(),
        "the writers of `d/t`, `d/n` were dropped before `finish`, so they are not in the \
         file, and the file was left not closed (`File::open` recovers what was finished); \
         call `finish` on every writer before finishing the file"
    );

    let missing = dir.0.join("none.root");
    let e = File::open(&missing, ReadOptions::new()).expect_err("no file");
    let named = Context::File(missing.display().to_string());
    assert!(e.context().any(|c| *c == named));
    assert_eq!(e.to_string().matches("none.root").count(), 1, "{e}");

    // What is not a directory.
    assert_eq!(kind(file.root().subdir("t")), ErrorKind::ClassMismatch);
    assert_eq!(kind(file.get_dyn("t/x")), ErrorKind::ClassMismatch);
    let e = file.root().subdir("dd").expect_err("no such directory");
    assert!(e.to_string().contains("did you mean `d`?"), "{e}");

    let (_, text) = refused(&path, |f| {
        #[derive(Root)]
        struct Other {
            run: f64,
        }
        let options = RNTupleOptions::new().if_exists(IfExists::Extend);
        f.rntuple::<Other>("n", options).map(drop)
    });
    assert!(
        text.contains("`run`, double where it has `run`, std::int32_t"),
        "{text}"
    );
}

/// uproot leaves room after the list of class descriptions in its record:
/// what is added goes into the list, not after the room.
#[test]
fn classes_are_added_to_files_of_uproot() {
    let dir = Dir::new("uproot");
    for bytes in [
        &include_bytes!("data/uproot_hists.root")[..],
        include_bytes!("data/uproot_rntuple.root"),
        include_bytes!("data/uproot_trees.root"),
    ] {
        let path = dir.file("f.root", bytes);
        let before = keys(&path);
        let axis = Axis::uniform(3, 0.0, 1.0).expect("axis");
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        f.put("zz_h", &Hist1::<f64>::new("zz_h", "t", axis))
            .expect("update");
        let mut t = f.tree::<Run>("zz_t", TreeOptions::new()).expect("update");
        t.fill(Run { run: 7 }).expect("update");
        t.finish().expect("update");
        f.finish().expect("update");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        assert_eq!(file.diagnostics(), []);
        assert_eq!(keys(&path).len(), before.len() + 2);
        let infos = file.streamer_infos().expect("descriptions");
        for class in ["TH1D", "TTree"] {
            assert!(infos.iter().any(|i| i.class_name() == class), "{class}");
        }
        assert_eq!(file.tree("zz_t").expect("tree").len(), 1);
    }
}

/// A tree of no entries: its branches, of none, are its columns still.
#[test]
fn branches_of_trees_of_no_entries_are_columns() {
    const TREES: &[u8] = include_bytes!("data/uproot_trees.root");
    let file = File::from_source(TREES.to_vec(), ReadOptions::new()).expect("file");
    let tree = file.tree("empty").expect("tree");
    assert!(tree.is_empty());
    assert_ne!(tree.readable_branches().len(), 0);
}
