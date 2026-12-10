//! The description of a class with a base says the base's checksum and
//! version in the base's element (`TStreamerBase::fBaseCheckSum`, kept in
//! `fMaxIndex[1]`, and `fBaseVersion`), as ROOT's does: for a user base
//! and for `TObject`. Descriptions copied from a file keep what the file
//! says; reading takes a base that says no checksum (an older ROOT's).
//!
//! `root_base_checksums.root` is ROOT 6.42's: `bases_write` of
//! `tests/cross/root_base_checksums.C`, compiled with `ACLiC`.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::objects::Object;
use rhizoid_io::streamer::StreamerInfo;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// `class Core { Short_t fR; ClassDef(Core, 5) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Core", version = 5, rename_all = "root")]
struct Core {
    r: i16,
}

/// `class Base : public Core { Int_t fA; ClassDef(Base, 2) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Base", version = 2, rename_all = "root")]
struct Base {
    #[root(base)]
    core: Core,
    a: i32,
}

/// `class Derived : public Base { Float_t fB; ClassDef(Derived, 1) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Derived", version = 1, rename_all = "root")]
struct Derived {
    #[root(base)]
    base: Base,
    b: f32,
}

/// `class Tagged : public TObject { Int_t fId; ClassDefOverride(Tagged, 1) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Tagged", version = 1, rename_all = "root")]
struct Tagged {
    #[root(base)]
    object: Object,
    id: i32,
}

/// The objects `bases_write` writes.
fn derived() -> Derived {
    Derived {
        base: Base {
            core: Core { r: 3 },
            a: 7,
        },
        b: 1.5,
    }
}

fn tagged() -> Tagged {
    Tagged {
        object: Object::default(),
        id: 42,
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "rhizoid-base-checksums-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Ours: the objects of `bases_write`.
fn write_ours(path: &Path) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    f.put("derived", &derived()).expect("write");
    f.put("tagged", &tagged()).expect("write");
    f.finish().expect("write");
}

/// The classes of `root_base_checksums.C`.
const CLASSES: [&str; 4] = ["Core", "Base", "Derived", "Tagged"];

/// The one description of `class` in `set`.
fn find(set: &[StreamerInfo], class: &str) -> StreamerInfo {
    let mut all = set.iter().filter(|i| i.class_name() == class);
    let one = all.next().expect("described");
    assert!(all.next().is_none(), "{class} described once");
    one.clone()
}

/// The descriptions we write are ROOT's, element by element: each base's
/// checksum and version included.
#[test]
fn descriptions_are_root_s() {
    let dir = Dir::new("infos");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    let ours = File::open(&path, ReadOptions::new())
        .expect("open")
        .streamer_infos()
        .expect("ours");
    let theirs = File::open(data("root_base_checksums.root"), ReadOptions::new())
        .expect("open")
        .streamer_infos()
        .expect("ROOT's");
    for class in CLASSES {
        assert_eq!(find(&ours, class), find(&theirs, class), "{class}");
    }
}

/// We read ROOT's objects, and ours, as written.
#[test]
fn objects_read_back() {
    let dir = Dir::new("back");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    for file in [data("root_base_checksums.root"), path] {
        let f = File::open(&file, ReadOptions::new()).expect("open");
        assert_eq!(f.get::<Derived>("derived").expect("derived"), derived());
        // ROOT's `TObject` reads with other bits than one made here.
        assert_eq!(f.get::<Tagged>("tagged").expect("tagged").id, tagged().id);
    }
}

/// An object copied from a file comes with the descriptions the file has,
/// unchanged: the bases' checksums as ROOT said them. Ours of the same
/// classes, written beside them, are the same: each class is described
/// once.
#[test]
fn copied_descriptions_keep_the_base_checksums() {
    let dir = Dir::new("copy");
    let path = dir.0.join("copy.root");
    let theirs = File::open(data("root_base_checksums.root"), ReadOptions::new()).expect("open");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("copy");
    f.copy_from(&theirs, "derived").expect("copy");
    f.copy_from(&theirs, "tagged").expect("copy");
    f.put("derived2", &derived()).expect("copy");
    f.put("tagged2", &tagged()).expect("copy");
    f.finish().expect("copy");
    let copied = File::open(&path, ReadOptions::new())
        .expect("open")
        .streamer_infos()
        .expect("copied");
    let theirs = theirs.streamer_infos().expect("ROOT's");
    for class in CLASSES {
        assert_eq!(find(&copied, class), find(&theirs, class), "{class}");
    }
}

/// What ROOT, with the classes' dictionary, prints of a file
/// (`bases_dump`), checking it said nothing while reading.
fn root_dump(root: &str, build: &Path, file: &Path) -> String {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!(
            "gSystem->SetBuildDir(\"{}\", true);",
            slashes(build)
        ))
        .args(["-e", ".L tests/cross/root_base_checksums.C+", "-e"])
        .arg(format!("bases_dump(\"{}\");", slashes(file)))
        .current_dir(&repo)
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
            !(line.contains("Error in <")
                || line.contains("Warning in <")
                || line.contains("Fatal")),
            "ROOT complained reading {}: {line}",
            file.display()
        );
    }
    let mut kept = String::new();
    for line in stdout
        .lines()
        .filter(|l| !l.starts_with("Processing ") && !l.trim().is_empty())
    {
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// A path as ROOT's interpreter takes it in a string: forward slashes.
fn slashes(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// ROOT, with the classes' dictionary, reads ours as it reads its own:
/// each base's checksum and version, the dictionary's, and the objects;
/// and says nothing.
#[test]
fn root_reads_our_bases_as_its_own() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("root");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    // ACLiC builds the macro in a folder of this test's own.
    let build = dir.0.join("aclic");
    let theirs = root_dump(&root, &build, &data("root_base_checksums.root"));
    let ours = root_dump(&root, &build, &path);
    for line in [
        "  BASE Core type 0 version 5 checksum 0x006e2289 dictionary's",
        "  BASE Base type 0 version 2 checksum 0x73992b7b dictionary's",
        "  BASE TObject type 66 version 1 checksum 0x901bc02d dictionary's",
        "derived 3 7 1.5",
        "tagged 42",
    ] {
        assert!(theirs.lines().any(|l| l == line), "{line}: {theirs}");
    }
    assert!(!theirs.contains(" other"), "{theirs}");
    assert_eq!(ours, theirs);
}
