//! Records with `std::atomic`, `std::bitset`, `std::unique_ptr` and
//! `std::optional` members, and collections, arrays, pairs, tuples and
//! pointers of these and of `std::variant`, in an `RNTuple`, against twins
//! compiled by ROOT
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

/// `std::variant<Int_t, Float_t>`.
#[derive(Root, Clone, Copy, Debug, PartialEq)]
enum IntOrFloat {
    Int(i32),
    Float(f32),
}

/// Collections of `std::unique_ptr` and of `std::bitset`:
/// `std::vector<std::unique_ptr<Inner> > fInners;` and so on.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Lists", version = 1, rename_all = "root")]
struct Lists {
    inners: Vec<Owned<Inner>>,
    times: Vec<Owned<f32>>,
    hits: Vec<Owned<Hit>>,
    masks: Vec<Bitset<4>>,
    nested: Vec<Vec<Owned<f32>>>,
}

/// `std::atomic<Int_t> fCounts[3]; std::bitset<5> fFlags[2];
/// std::variant<Int_t, Float_t> fValues[2];`
#[derive(Root, Debug)]
#[root(class = "Arrays", version = 2, rename_all = "root")]
struct Arrays {
    counts: [AtomicI32; 3],
    flags: [Bitset<5>; 2],
    values: [IntOrFloat; 2],
}

/// Pointers of these, a variant, and a pair and a tuple of pointers.
#[derive(Root, Debug)]
#[root(class = "Nested", version = 3, rename_all = "root")]
struct Nested {
    twice: Owned<Owned<Inner>>,
    count: Owned<AtomicI32>,
    flags: Owned<Bitset<8>>,
    value: Owned<IntOrFloat>,
    plain: IntOrFloat,
    pair: (i32, Owned<Inner>),
    tuple: (i32, f32, Owned<f32>),
    list: Owned<Vec<Owned<Inner>>>,
}

/// Optional values of these and of a variant, an array and a pointer of
/// optional values, which ROOT 6.42 holds in no `RNTuple`.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Maybes", version = 1, rename_all = "root")]
struct Maybes {
    list: Vec<Option<i32>>,
    owned: Option<Owned<Inner>>,
    flags: Option<Bitset<8>>,
    array: [Option<i32>; 2],
    pointer: Owned<Option<i32>>,
    value: Option<IntOrFloat>,
}

#[derive(Root, Debug)]
struct Entry {
    counts: Counts,
    wires: Wires,
    owner: Owner,
    pointers: Pointers,
    lists: Lists,
    arrays: Arrays,
    nested: Nested,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct MaybeEntry {
    maybe: Maybe,
    maybes: Maybes,
}

/// An owned value.
fn owned<T>(value: T) -> Owned<T> {
    Owned(Some(Box::new(value)))
}

/// The bits of `value`, bit 0 first (`std::bitset<N>(value)`).
fn bits<const N: usize>(value: u32) -> Bitset<N> {
    Bitset(core::array::from_fn(|b| b < 32 && value >> b & 1 == 1))
}

/// `Inner { fX = x }`.
fn inner(x: f32) -> Inner {
    Inner { x }
}

/// `fill` of `members_write`: entry `i` of `lists`, `arrays`, `nested`.
fn filled(i: u8) -> (Lists, Arrays, Nested) {
    let n = i32::from(i);
    let x = f32::from(i);
    let lists = Lists {
        inners: (0..=i)
            .map(|k| {
                let some = (k + i).is_multiple_of(2);
                Owned(some.then(|| Box::new(inner(0.5 * f32::from(k) + x))))
            })
            .collect(),
        times: (0..=i)
            .map(|k| Owned((k != 1).then(|| Box::new(2.0 * f32::from(k) - x))))
            .collect(),
        hits: (0..=n)
            .map(|k| {
                owned(Hit {
                    object: Object::default(),
                    id: 20 * n + k,
                })
            })
            .collect(),
        masks: (0..=i)
            .map(|k| bits(3 * u32::from(k) + u32::from(i)))
            .collect(),
        nested: (1..=i).map(|k| vec![owned(0.25 * f32::from(k))]).collect(),
    };
    let arrays = Arrays {
        counts: core::array::from_fn(|k| AtomicI32::new(10 * n + i32::try_from(k).expect("small"))),
        flags: [bits(u32::from(i) + 5), bits(31 - u32::from(i))],
        values: [
            if i.is_multiple_of(2) {
                IntOrFloat::Int(n - 1)
            } else {
                IntOrFloat::Float(0.5 * x)
            },
            IntOrFloat::Float(1.5 * x),
        ],
    };
    let nested = Nested {
        twice: match i {
            1 => Owned(None),
            2 => owned(owned(inner(4.5))),
            _ => owned(Owned(None)),
        },
        count: Owned((i != 0).then(|| Box::new(AtomicI32::new(-n)))),
        flags: owned(bits(40 + u32::from(i))),
        value: Owned((i != 2).then(|| Box::new(IntOrFloat::Float(0.75 + x)))),
        plain: IntOrFloat::Int(7 * n),
        pair: (n, Owned((i != 0).then(|| Box::new(inner(-x))))),
        tuple: (3 - n, 0.125 * x, Owned((i != 1).then(|| Box::new(9.0 + x)))),
        list: owned((0..i).map(|k| owned(inner(f32::from(k)))).collect()),
    };
    (lists, arrays, nested)
}

/// The entries `members_write` writes.
fn entry(i: u8) -> Entry {
    let n = i32::from(i);
    let k = usize::from(i);
    let x = f32::from(i);
    let (lists, arrays, nested) = filled(i);
    Entry {
        lists,
        arrays,
        nested,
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

/// Entry `i` of our `RNTuple` of `Maybe` and `Maybes`.
fn maybe_entry(i: i32) -> MaybeEntry {
    MaybeEntry {
        maybe: Maybe {
            maybe: (i != 1).then_some(i),
            pair: (i == 2).then_some((i, 0.5)),
        },
        maybes: Maybes {
            list: (0..i).map(|k| (k != 1).then_some(k)).collect(),
            owned: (i != 0).then(|| Owned((i == 2).then(|| Box::new(inner(1.5))))),
            flags: (i != 1).then(|| Bitset(core::array::from_fn(|b| b == 3))),
            array: [Some(i), None],
            pointer: Owned((i != 2).then(|| Box::new((i == 1).then_some(4)))),
            value: (i != 0).then_some(IntOrFloat::Int(i)),
        },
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
        maybe.extend((0..3).map(maybe_entry))?;
        maybe.finish()
    })
    .expect("write");
}

/// The classes of `root_record_members.C`.
const CLASSES: [&str; 11] = [
    "Inner", "Hit", "Counts", "Wires", "Owner", "Pointers", "Maybe", "Lists", "Arrays", "Nested",
    "Maybes",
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

/// The entries of `t` in `file` are those `members_write` writes.
fn assert_entries(file: &File) {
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
        // ROOT's `Hit`s have its bits of an object on the heap set.
        let lists = |l: &Lists| {
            let ids: Vec<_> = l.hits.iter().map(|h| h.0.as_ref().map(|h| h.id)).collect();
            (
                l.inners.clone(),
                l.times.clone(),
                ids,
                l.masks.clone(),
                l.nested.clone(),
            )
        };
        assert_eq!(lists(&read.lists), lists(&written.lists), "{i}");
        let loads = |a: &Arrays| a.counts.each_ref().map(|c| c.load(Ordering::Relaxed));
        assert_eq!(
            (loads(&read.arrays), read.arrays.flags, read.arrays.values),
            (
                loads(&written.arrays),
                written.arrays.flags,
                written.arrays.values
            ),
            "{i}"
        );
        let (r, w) = (&read.nested, &written.nested);
        let count = |n: &Nested| n.count.0.as_ref().map(|c| c.load(Ordering::Relaxed));
        assert_eq!(
            (&r.twice, count(r), &r.flags, &r.value, r.plain),
            (&w.twice, count(w), &w.flags, &w.value, w.plain),
            "{i}"
        );
        assert_eq!(
            (&r.pair, &r.tuple, &r.list),
            (&w.pair, &w.tuple, &w.list),
            "{i}"
        );
    }
}

/// ROOT's own entries read as their Rust twins: the twins and `filled` are
/// those of the C++ classes and `fill`.
#[test]
fn root_s_records_read() {
    assert_entries(&File::open(data("root_record_members.root")).expect("open"));
}

/// Ours read back as written.
#[test]
fn records_read_back() {
    let dir = Dir::new("back");
    let path = dir.0.join("ours.root");
    write_ours(&path);
    let file = File::open(&path).expect("open");
    assert_entries(&file);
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
    assert_eq!(maybe, (0..3).map(maybe_entry).collect::<Vec<_>>());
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
