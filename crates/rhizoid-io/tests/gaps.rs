//! What a file has less of than it says: entries in no basket, strings
//! stored as nothing, clusters without baskets, records past the end. It is
//! read as ROOT reads it or refused, and never written over.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, IfExists, Root};

const GAPS: &[u8] = include_bytes!("data/root_gaps.root");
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
        rhizoid_io::create(&path, |f| f.put(name, &Named::new(name, "t"))).expect("file");
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn keys(path: &Path) -> Vec<String> {
    let file = File::open(path).expect("a file");
    file.keys().map(|k| k.name().to_owned()).collect()
}

fn kind<T>(r: rhizoid_io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

/// ROOT stores no byte for an empty string of characters.
#[test]
fn empty_strings_are_read() {
    let file = File::from_source(GAPS.to_vec()).expect("file");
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
    let tree = File::open(&path).expect("file").tree("gap").expect("tree");
    assert_eq!(tree.read("x", ..).expect("x").len(), 100);
    assert!(tree.read("late", ..).map_or(true, |c| c.is_empty()));
    let rows = tree
        .rows::<Late>()
        .and_then(Iterator::collect::<Result<Vec<_>, _>>);
    assert!(rows.is_err());
    // Neither merged nor extended: what comes after would be misplaced.
    let to = dir.0.join("out.root");
    assert_eq!(
        kind(rhizoid_io::merge([&path, &path], &to)),
        ErrorKind::Unsupported
    );
    assert!(!to.exists());
    let extended = rhizoid_io::update(&path, |f| {
        let options = TreeOptions::new().if_exists(IfExists::Extend);
        let mut t = f.tree_with::<Late>("gap", options)?;
        t.fill(Late { x: 2, late: 0.5 })?;
        t.finish()
    });
    assert_eq!(kind(extended), ErrorKind::Unsupported);
}

/// Steps of one entry, of 2^40 the header claims.
#[test]
fn clusters_are_no_more_than_baskets_make() {
    let file = File::from_source(CLUSTERS.to_vec()).expect("file");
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
        let put = rhizoid_io::update(&path, |f| f.put("n", &Named::new("n", "t")));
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
    let put = rhizoid_io::update(&path, |f| f.put("h", &hist));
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
    let put = rhizoid_io::update(&path, |f| f.put("m", &Named::new("m", "t")));
    assert!(put.is_err());
    assert_eq!(std::fs::read(&path).expect("file"), bytes);
}

/// Merging and compacting replace a file once the new one is whole.
#[test]
fn files_are_replaced_whole() {
    let dir = Dir::new("replace");
    let (one, two) = (dir.note("one"), dir.note("two"));
    let before = std::fs::read(&two).expect("file");
    assert!(rhizoid_io::merge([&one, &dir.0.join("none.root")], &two).is_err());
    assert_eq!(std::fs::read(&two).expect("file"), before);
    rhizoid_io::merge([&one], &two).expect("merged");
    assert_eq!(keys(&two), ["one"]);
    assert_eq!(File::open(&two).expect("file").name(), "two");
    rhizoid_io::compact(&one, &two).expect("compacted");
    assert_eq!(keys(&two), ["one"]);
    // Another name of the file read.
    #[cfg(unix)]
    {
        let link = dir.0.join("link");
        std::fs::hard_link(&one, &link).expect("link");
        rhizoid_io::merge([&one], &link).expect("merged");
        assert_eq!(
            (keys(&one), keys(&link)),
            (vec!["one".to_owned()], vec!["one".to_owned()])
        );
        // Through a symbolic link, what it names.
        let symbolic = dir.0.join("symbolic");
        std::os::unix::fs::symlink(&two, &symbolic).expect("link");
        rhizoid_io::compact(&one, &symbolic).expect("compacted");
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
    let update = FileWriter::update(&path).expect("update");
    assert!(FileWriter::create(&path).is_err());
    assert!(rhizoid_io::compact(dir.note("other"), &path).is_err());
    update.put("m", &Named::new("m", "t")).expect("put");
    update.finish().expect("closed");
    assert_eq!(keys(&path), ["n", "m"]);
    let new = FileWriter::create(&path).expect("create");
    assert!(FileWriter::create(&path).is_err());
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
                rhizoid_io::create(&path, |f| f.put("n", &Named::new("n", "t")))?;
                rhizoid_io::update(&path, |f| f.put("m", &Named::new("m", "t")))?;
                rhizoid_io::compact(&path, dir.0.join("g.root"))?;
                // Nor one that was refused.
                let refused = rhizoid_io::update(&damaged, |_| Ok::<_, rhizoid_io::Error>(()));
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
