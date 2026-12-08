//! Records with `std::atomic`, `std::bitset`, `std::unique_ptr` and
//! `std::optional` members in an `RNTuple`, against twins compiled by ROOT
//! (`tests/cross/root_record_members.C`): their fields name the class's
//! version and checksum, the file holds the descriptions ROOT stores for
//! them, and (with `RHIZOID_ROOT`) ROOT reads ours with the classes'
//! dictionary as it reads its own, without a warning.
//!
//! `root_record_members.root` is ROOT 6.42's: `members_write` of that
//! macro, compiled with `ACLiC`.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use rhizoid_io::columnar::{Bitset, Owned};
use rhizoid_io::objects::Object;
use rhizoid_io::{ErrorKind, File, Root};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// `class Inner { Float_t fX; ClassDef(Inner, 3) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Inner", version = 3, rename_all = "root")]
struct Inner {
    x: f32,
}

/// `class Hit : public TObject { Int_t fId; ClassDefOverride(Hit, 1) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,
}

/// `std::unique_ptr<Hit> fHit; std::unique_ptr<std::vector<Int_t> > fIds;`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Pointers", version = 1, rename_all = "root")]
struct Pointers {
    hit: Owned<Hit>,
    ids: Owned<Vec<i32>>,
}

/// `std::atomic<Int_t> fN; std::atomic<Bool_t> fOn;`
#[derive(Root, Debug)]
#[root(class = "Counts", version = 2, rename_all = "root")]
struct Counts {
    n: AtomicI32,
    on: AtomicBool,
}

/// `std::bitset<70> fWires; std::bitset<5> fFew;`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Wires", version = 3, rename_all = "root")]
struct Wires {
    wires: Bitset<70>,
    few: Bitset<5>,
}

/// `std::unique_ptr<Float_t> fTime; std::unique_ptr<Inner> fInner; Int_t fId;`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Owner", version = 4, rename_all = "root")]
struct Owner {
    time: Owned<f32>,
    inner: Owned<Inner>,
    id: i32,
}

/// `std::optional<Int_t> fMaybe; std::optional<std::pair<Int_t, Float_t> >
/// fPair;`, which ROOT 6.42 holds in no `RNTuple`.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Maybe", version = 2, rename_all = "root")]
struct Maybe {
    maybe: Option<i32>,
    pair: Option<(i32, f32)>,
}

#[derive(Root, Debug)]
struct Entry {
    counts: Counts,
    wires: Wires,
    owner: Owner,
    pointers: Pointers,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct MaybeEntry {
    maybe: Maybe,
}

/// The entries `members_write` writes.
fn entry(i: u8) -> Entry {
    let n = i32::from(i);
    let k = usize::from(i);
    let x = f32::from(i);
    Entry {
        counts: Counts {
            n: AtomicI32::new(7 * n - 5),
            on: AtomicBool::new(i % 2 == 1),
        },
        wires: Wires {
            wires: Bitset(core::array::from_fn(|b| (b + k) % 3 == 0)),
            few: Bitset(core::array::from_fn(|b| (b * 2 + k) % 5 < 2)),
        },
        owner: Owner {
            time: Owned((i != 1).then(|| Box::new(1.5 * x))),
            inner: Owned((i != 0).then(|| Box::new(Inner { x: 0.25 * x }))),
            id: 100 + n,
        },
        pointers: Pointers {
            hit: Owned((i != 2).then(|| {
                Box::new(Hit {
                    object: Object::default(),
                    id: 10 + n,
                })
            })),
            ids: Owned(Some(Box::new(vec![7; k]))),
        },
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "rhizoid-record-members-{tag}-{}",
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

/// Ours: the entries of `members_write` in `t`, and an `RNTuple` of
/// `Maybe` beside it.
fn write_ours(path: &Path) {
    rhizoid_io::create(path, |f| {
        let mut t = f.rntuple::<Entry>("t")?;
        t.extend((0..3).map(entry))?;
        t.finish()?;
        let mut maybe = f.rntuple::<MaybeEntry>("maybe")?;
        maybe.extend((0..3).map(|i| MaybeEntry {
            maybe: Maybe {
                maybe: (i != 1).then_some(i),
                pair: (i == 2).then_some((i, 0.5)),
            },
        }))?;
        maybe.finish()
    })
    .expect("write");
}

/// The classes of `root_record_members.C`.
const CLASSES: [&str; 7] = [
    "Inner", "Hit", "Counts", "Wires", "Owner", "Pointers", "Maybe",
];

/// The descriptions of the classes stored beside our `RNTuple`s are
/// ROOT's, element by element, checksum included: the checksum the fields
/// name the classes with.
#[test]
fn descriptions_are_root_s() {
    let dir = Dir::new("infos");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    let ours = File::open(&path)
        .expect("open")
        .streamer_infos()
        .expect("ours");
    let theirs = File::open(data("root_record_members.root"))
        .expect("open")
        .streamer_infos()
        .expect("ROOT's");
    for class in CLASSES {
        let find = |set: &[rhizoid_io::streamer::StreamerInfo]| {
            let mut all = set.iter().filter(|i| i.class_name() == class);
            let one = all.next().expect("described");
            assert!(all.next().is_none(), "{class} described once");
            one.clone()
        };
        let (ours, theirs) = (find(&ours), find(&theirs));
        if class == "Hit" {
            // ROOT says the checksum of a `TObject` base in its element
            // (`fBaseCheckSum`); rhizoid does not, for any class.
            assert_eq!(ours.checksum(), theirs.checksum(), "{class}");
            let names = |i: &rhizoid_io::streamer::StreamerInfo| {
                let e = i.elements().iter();
                e.map(|e| (e.name().to_owned(), e.type_code()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(names(&ours), names(&theirs), "{class}");
        } else {
            assert_eq!(ours, theirs, "{class}");
        }
    }
}

/// Ours read back as written.
#[test]
fn records_read_back() {
    let dir = Dir::new("back");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    let file = File::open(&path).expect("open");
    let back: Vec<Entry> = file
        .rntuple("t")
        .expect("rntuple")
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(back.len(), 3);
    for (i, read) in (0..3).zip(&back) {
        let written = entry(i);
        assert_eq!(
            (
                read.counts.n.load(Ordering::Relaxed),
                read.counts.on.load(Ordering::Relaxed)
            ),
            (
                written.counts.n.load(Ordering::Relaxed),
                written.counts.on.load(Ordering::Relaxed)
            ),
            "{i}"
        );
        assert_eq!(
            (&read.wires, &read.owner),
            (&written.wires, &written.owner),
            "{i}"
        );
        assert_eq!(
            (
                read.pointers.hit.0.as_ref().map(|h| h.id),
                &read.pointers.ids
            ),
            (
                written.pointers.hit.0.as_ref().map(|h| h.id),
                &written.pointers.ids
            ),
            "{i}"
        );
    }
    let maybe: Vec<MaybeEntry> = file
        .rntuple("maybe")
        .expect("rntuple")
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    let values: Vec<_> = maybe
        .iter()
        .map(|m| (m.maybe.maybe, m.maybe.pair))
        .collect();
    assert_eq!(
        values,
        [(Some(0), None), (None, None), (Some(2), Some((2, 0.5)))]
    );
}

/// Objects and trees stream what they hold, and none of these members:
/// such a class is refused there, naming the member.
#[test]
fn objects_and_trees_refuse_them() {
    let dir = Dir::new("refused");
    let path = dir.0.join("refused.root");
    rhizoid_io::create(&path, |f| {
        let e = f.put("w", &entry(0).wires).expect_err("a bitset");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            "class Wires: a member `fWires` of type Bitset<70> has no ROOT class description \
             (in class Wires, in key `w`)"
        );
        let e = Counts::streamer_info().expect_err("an atomic");
        assert_eq!(
            e.to_string(),
            "class Counts: a member `fN` of type AtomicI32 has no ROOT class description"
        );
        Ok::<_, rhizoid_io::Error>(())
    })
    .expect("create");
}

/// A path in a C++ string: `/` for Windows' `\\`.
fn slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// What ROOT, with the classes' dictionary, prints of a file
/// (`members_dump`), checking it said nothing while reading.
fn root_dump(root: &str, build: &Path, file: &Path) -> String {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!(
            "gSystem->SetBuildDir(\"{}\", true);",
            slashes(build)
        ))
        .args(["-e", ".L tests/cross/root_record_members.C+", "-e"])
        .arg(format!("members_dump(\"{}\");", slashes(file)))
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

/// ROOT, with the classes' dictionary, reads ours as it reads its own: the
/// same descriptions (the dictionary's checksums), the same field versions
/// and checksums, the same entries; and says nothing.
#[test]
fn root_reads_our_records_as_its_own() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("root");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    // ACLiC builds the macro in a folder of this test's own.
    let build = dir.0.join("aclic");
    let theirs = root_dump(&root, &build, &data("root_record_members.root"));
    let ours = root_dump(&root, &build, &path);
    // ROOT's own: each class described as its dictionary has it, and
    // each field naming its class.
    for class in CLASSES {
        assert!(
            theirs
                .lines()
                .any(|l| l.starts_with(&format!("INFO {class} ")) && l.ends_with("dictionary's")),
            "{class}: {theirs}"
        );
    }
    assert!(!theirs.contains(" other"), "{theirs}");
    for field in [
        "FIELD owner Owner version 4 checksum 0x04fa1438",
        "FIELD owner.fInner._0 Inner version 3 checksum 0x01590a4c",
        "FIELD pointers.fHit._0 Hit version 1 checksum 0x9eb35983",
    ] {
        assert!(theirs.contains(field), "{field}: {theirs}");
    }
    assert_eq!(ours, theirs);
}
