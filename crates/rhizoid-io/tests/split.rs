//! User classes in trees, split as ROOT splits them, round-tripping
//! between ROOT and us. `tests/cross/user_classes.C` (`user_tree_write`)
//! makes ROOT write a tree of a leaf-list branch (`run`), a `UserEvent`
//! branch (`event.`), a `Hit` branch (`hit.`) and a `std::vector<Hit>`
//! branch (`hits`), the fixture `root_user_tree.root`.
//! We read it into the Rust twins of the classes; we write the same rows,
//! the tree object equal to ROOT's; ROOT (with `RHIZOID_ROOT`) reads ours,
//! with its dictionary, as it reads its own; uproot (with
//! `RHIZOID_ORACLE_PYTHON`) reads both the same. The bases of a split
//! object read as records are numbered in order.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::objects::{Named, Object};
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

mod support;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use support::aclic::{BuildDir, user_classes};

#[path = "support/temp_dir.rs"]
mod temp_dir;

use temp_dir::TempDir;

/// `class Hit : public TObject { Int_t fId; Float_t fE[3]; ClassDef(Hit, 1) }`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
}

/// The twin of `UserEvent` (version 3).
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "UserEvent", version = 3, rename_all = "root")]
struct UserEvent {
    #[root(base)]
    named: Named,
    run: i32,
    event: i64,
    p: [f64; 4],
    good: bool,
    flags: u16,
    code: i8,
    mask: u64,
    n: i32,
    #[root(count = n)]
    pt: Vec<f32>,
    tag: String,
    #[root(std_string)]
    label: String,
    ids: Vec<i32>,
    weights: Vec<f64>,
    names: Vec<String>,
    hit: Hit,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Rec {
    run: i32,
    #[root(rename = "event.")]
    event: UserEvent,
    // Named `hit.` when written.
    hit: Hit,
    hits: Vec<Hit>,
}

/// Entry `i` of `user_tree_write`.
fn rec(i: u8) -> Rec {
    let k = f64::from(i);
    let n = i % 3;
    Rec {
        run: 7 * i32::from(i),
        event: UserEvent {
            named: Named::new(format!("ev{i}"), "a user event"),
            run: 100 + i32::from(i),
            event: 1_234_567_890_123 * (i64::from(i) + 1),
            p: [k, 0.5 + k, 1.0 + k, 1.5 + k],
            good: i.is_multiple_of(2),
            flags: 0xBEEF + u16::from(i),
            code: i8::try_from(b'a' + i).expect("ascii"),
            mask: 0xFF_FFFF_FFFF << i,
            n: i32::from(n),
            pt: (0..n).map(|j| 10.25 * (f32::from(j) + 1.0)).collect(),
            tag: format!("tag {i}"),
            label: format!("label {i}"),
            ids: (0..i % 4).map(|j| 7 * i32::from(j)).collect(),
            weights: (0..i % 4).map(|j| 0.125 * f64::from(j)).collect(),
            names: (0..i % 4).map(|j| format!("n{j}")).collect(),
            hit: Hit {
                object: Object {
                    unique_id: 9,
                    ..Object::default()
                },
                id: 42 + i32::from(i),
                e: [1.5, 2.5 + f32::from(i), -3.0],
            },
        },
        hit: Hit {
            object: Object {
                unique_id: u32::from(i),
                ..Object::default()
            },
            id: 1000 + i32::from(i),
            e: [f32::from(i), 2.0 * f32::from(i), 3.0 * f32::from(i)],
        },
        hits: (0..i)
            .map(|j| Hit {
                object: Object::default(),
                id: 10 * i32::from(i) + i32::from(j),
                // `-j` of an int in C++: 0.0, not -0.0.
                e: [f32::from(j), 0.5 * f32::from(j), f32::from(-i16::from(j))],
            })
            .collect(),
    }
}

fn rows() -> Vec<Rec> {
    (0..5).map(rec).collect()
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhizoid-split-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join(name)
}

fn write(path: &Path, rows: &[Rec]) {
    write_with(path, rows, TreeOptions::default());
}

fn write_with(path: &Path, rows: &[Rec], options: TreeOptions) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Rec>("t", options.title("user classes"))
        .expect("write");
    t.extend(rows).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
}

fn read(path: &Path) -> Vec<Rec> {
    File::open(path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree")
        .rows::<Rec>()
        .expect("rows")
        .map(Result::unwrap)
        .collect()
}

#[test]
fn roots_split_tree_reads_into_the_classes() {
    assert_eq!(read(&data("root_user_tree.root")), rows());
}

#[test]
fn our_split_tree_reads_back() {
    let path = out("ours.root");
    write(&path, &rows());
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(read(&path), rows());
    // In clusters of 2: a basket per branch per cluster.
    let clustered = out("clustered.root");
    write_with(
        &clustered,
        &rows(),
        TreeOptions::default().cluster_entries(2),
    );
    assert_eq!(read(&clustered), rows());
    // In baskets of a few bytes, within one cluster and within several.
    for (limit, cluster) in [(1, 5), (12, 5), (40, 5), (12, 2)] {
        let cut = out("cut.root");
        write_with(
            &cut,
            &rows(),
            TreeOptions::default()
                .cluster_entries(cluster)
                .basket_bytes(limit),
        );
        assert_eq!(read(&cut), rows(), "{limit} {cluster}");
        support::accounting::check_byte_totals(&cut, "t");
    }
    // Each member is a branch of its own, read as ROOT's are.
    let tree = file.tree("t").expect("tree");
    let run: Vec<i32> = tree
        .column::<i32>("event.fRun")
        .expect("fRun")
        .read(..)
        .expect("read");
    assert_eq!(run, [100, 101, 102, 103, 104]);
    let classes: Vec<String> = file
        .streamer_infos()
        .expect("infos")
        .iter()
        .map(|i| i.class_name().to_owned())
        .collect();
    for c in [
        "UserEvent",
        "Hit",
        "TNamed",
        "TBranchElement",
        "TLeafElement",
    ] {
        assert!(
            classes.iter().any(|x| x == c),
            "{c} missing from {classes:?}"
        );
    }
}

/// The members of an object as `path = value` lines, but for `skip`.
fn flatten(prefix: &str, o: &rhizoid_io::DynObject, skip: &[&str], out: &mut Vec<String>) {
    for base in o.bases() {
        flatten(&format!("{prefix}[{}]", base.class()), base, skip, out);
    }
    for (name, v) in o.members() {
        if skip.contains(&name) {
            continue;
        }
        let path = format!("{prefix}.{name}");
        match v {
            rhizoid_io::Value::Object(o) => {
                out.push(format!("{path}: {}", o.class()));
                flatten(&path, o, skip, out);
            }
            rhizoid_io::Value::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    match item {
                        rhizoid_io::Value::Object(o) => {
                            out.push(format!("{path}[{i}]: {}", o.class()));
                            flatten(&format!("{path}[{i}]"), o, skip, out);
                        }
                        v => out.push(format!("{path}[{i}] = {v}")),
                    }
                }
            }
            v => out.push(format!("{path} = {v}")),
        }
    }
}

/// The tree object, branch by branch and leaf by leaf, is ROOT's, but for
/// where the baskets are, how large they came out, and ROOT's empty slots
/// in `fBaskets`.
#[test]
fn split_tree_object_matches_roots() {
    let path = out("object.root");
    // ROOT's level, which `fCompress` holds.
    let options = WriteOptions::default().compression(rhizoid_io::Compression::zlib::<1>());
    let f = FileWriter::create(&path, options).expect("open");
    let options = TreeOptions::default().title("user classes");
    let mut t = f.tree::<Rec>("t", options).expect("write");
    t.extend(rows()).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let dump = |p: &Path| -> Vec<String> {
        let f = File::open(p, ReadOptions::new()).expect("open");
        let t: rhizoid_io::DynObject = f.get("t").expect("tree object");
        let mut out = Vec::new();
        let skip = [
            "fTotBytes",
            "fZipBytes",
            "fBasketBytes",
            "fBasketSeek",
            "fBaskets",
        ];
        flatten("t", &t, &skip, &mut out);
        out
    };
    let (ours, theirs) = (dump(&path), dump(&data("root_user_tree.root")));
    for (a, b) in ours.iter().zip(&theirs) {
        assert_eq!(a, b);
    }
    assert_eq!(ours.len(), theirs.len());
}

#[derive(Root)]
struct Events {
    events: Vec<UserEvent>,
}

#[derive(Root)]
struct One {
    event: UserEvent,
}

/// A collection's size is the file's claim: one its members do not hold is
/// refused before its objects are made.
#[test]
fn collections_larger_than_their_members_are_refused() {
    let path = out("count.root");
    let f = FileWriter::create(
        &path,
        WriteOptions::default().compression(rhizoid_io::Compression::NONE),
    )
    .expect("open");
    let mut t = f.tree::<Rec>("t", TreeOptions::new()).expect("write");
    t.extend(rows()).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let mut bytes = std::fs::read(&path).expect("read");
    // The sizes of `hits`, entry by entry.
    let sizes: Vec<u8> = (0..5_u32).flat_map(u32::to_be_bytes).collect();
    let found: Vec<usize> = bytes
        .windows(sizes.len())
        .enumerate()
        .filter(|(_, w)| *w == sizes)
        .map(|(i, _)| i)
        .collect();
    assert!(!found.is_empty(), "no sizes");
    for at in found {
        bytes[at + 16..at + 20].copy_from_slice(&0x4000_0000_u32.to_be_bytes());
    }
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let read: Result<Vec<Rec>, _> = tree.rows::<Rec>().expect("rows").collect();
    let e = read.expect_err("too many");
    assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
}

#[test]
fn what_cannot_be_split_yet_is_refused() {
    let path = out("refused.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    // Strings and vectors inside a collection's elements can be.
    f.tree::<Events>("t", TreeOptions::new())
        .expect("write")
        .finish()
        .expect("write");
    let e = f
        .rntuple::<One>("n", RNTupleOptions::new())
        .expect_err("not yet");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    f.finish().expect("write");
}

#[test]
fn root_reads_our_split_tree_as_its_own() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let build = BuildDir::new("split-own");
    let path = out("root.root");
    write(&path, &rows());
    let theirs = user_classes(&root, &build, "tree_dump", &data("root_user_tree.root"));
    assert!(theirs.contains("hits/4/3 id 43"), "{theirs}");
    assert_eq!(user_classes(&root, &build, "tree_dump", &path), theirs);
    // Several clusters: several baskets per branch.
    let clustered = out("root_clustered.root");
    write_with(
        &clustered,
        &rows(),
        TreeOptions::default().cluster_entries(2),
    );
    assert_eq!(user_classes(&root, &build, "tree_dump", &clustered), theirs);
    // Several baskets per branch in one cluster.
    for limit in [1, 12, 40] {
        let cut = out("root_cut.root");
        write_with(&cut, &rows(), TreeOptions::default().basket_bytes(limit));
        assert_eq!(
            File::open(&cut, ReadOptions::new())
                .expect("open")
                .tree("t")
                .expect("tree")
                .clusters(),
            std::slice::from_ref(&(0..5))
        );
        assert_eq!(
            user_classes(&root, &build, "tree_dump", &cut),
            theirs,
            "{limit}"
        );
    }
}

/// A fresh split tree written by the ROOT at hand reads into the classes.
#[test]
fn we_read_the_split_tree_this_root_writes() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let build = BuildDir::new("split-made");
    let path = out("made.root");
    user_classes(&root, &build, "tree_write", &path);
    assert_eq!(read(&path), rows());
}

fn uproot(python: &str, file: &Path) -> String {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/uproot_dump_tree.py");
    let out = std::process::Command::new(python)
        .arg(script)
        .arg(file)
        .arg("t")
        .arg("leaves")
        .output()
        .expect("run python");
    assert!(
        out.status.success(),
        "uproot failed on {}: {}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn uproot_reads_our_split_tree_as_roots() {
    let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") else {
        return;
    };
    let path = out("uproot.root");
    write(&path, &rows());
    // uproot reads split objects branch by branch (it cannot group nested
    // bases, even in ROOT's own file): every branch holding data.
    let theirs = uproot(&python, &data("root_user_tree.root"));
    assert!(
        theirs.contains("event.fHit.fId values 42 43 44 45 46"),
        "{theirs}"
    );
    assert_eq!(uproot(&python, &path), theirs);
    let cut = out("uproot_cut.root");
    write_with(&cut, &rows(), TreeOptions::default().basket_bytes(12));
    assert_eq!(uproot(&python, &cut), theirs);
}

/// Each branch's byte totals, the split ones' and their parents', are
/// their baskets'; the tree's are their sum.
#[test]
fn split_byte_totals_are_the_baskets() {
    let path = out("totals.root");
    // A basket an entry: more than the 10 slots ROOT starts with.
    let rows: Vec<Rec> = (0..12).map(|i| rec(i % 5)).collect();
    write_with(&path, &rows, TreeOptions::default().cluster_entries(1));
    let baskets = support::accounting::check_byte_totals(&path, "t");
    assert!(baskets > 12 * 20, "{baskets} baskets");
    assert_eq!(read(&path), rows);
}

/// Split branches count toward the byte budget: clusters end before the
/// last entry, all of one size.
#[test]
fn split_branches_count_toward_the_byte_budget() {
    let path = out("budget.root");
    let rows: Vec<Rec> = (0..60).map(|i| rec(i % 7)).collect();
    write_with(&path, &rows, TreeOptions::default().cluster_bytes(4000));
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let clusters = file.tree("t").expect("tree").clusters().to_vec();
    assert!(clusters.len() > 2, "{clusters:?}");
    let first = clusters[0].end;
    assert!(
        clusters[..clusters.len() - 1]
            .iter()
            .all(|c| c.end - c.start == first),
        "{clusters:?}"
    );
    assert_eq!(read(&path), rows);
}

/// `rows()` written in three sessions: two rows, then two more and one
/// more in update mode. The tree reads back as written at once, its byte
/// totals still its baskets'; ROOT and uproot read it as ROOT's own tree.
#[test]
fn split_trees_are_extended() {
    let path = out("extended.root");
    let all = rows();
    write(&path, &all[..2]);
    for more in [&all[2..4], &all[4..]] {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
        let mut t = f
            .tree::<Rec>(
                "t",
                TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
            )
            .expect("extend");
        t.extend(more).expect("extend");
        t.finish().expect("extend");
        f.finish().expect("extend");
    }
    assert_eq!(read(&path), all);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let cycles: Vec<u16> = file
        .keys()
        .filter(|k| k.name() == "t")
        .map(|k| k.cycle())
        .collect();
    assert_eq!(cycles, [3], "the old cycles are replaced");
    let ends: Vec<u64> = file
        .tree("t")
        .expect("tree")
        .clusters()
        .iter()
        .map(|c| c.end)
        .collect();
    assert_eq!(ends, [2, 4, 5], "a cluster per session");
    // ROOT makes room for so many objects: the most of an entry, the last
    // here, where the first session had one at most.
    let tree = file.get_dyn("t").expect("tree");
    let hits = (tree.get("fBranches").and_then(rhizoid_io::Value::as_object))
        .and_then(|list| list.get("fObjects")?.as_list())
        .into_iter()
        .flatten()
        .filter_map(rhizoid_io::Value::as_object)
        .find(|b| b.str("fName").is_ok_and(|name| name == "hits"))
        .expect("the branch of `hits`");
    let most = all.iter().map(|r| r.hits.len()).max();
    assert_eq!(
        hits.get("fMaximum").and_then(rhizoid_io::Value::as_i64),
        most.and_then(|n| n.try_into().ok())
    );
    support::accounting::check_byte_totals(&path, "t");

    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let build = BuildDir::new("split-extended");
        let theirs = user_classes(&root, &build, "tree_dump", &data("root_user_tree.root"));
        assert_eq!(user_classes(&root, &build, "tree_dump", &path), theirs);
    }
    if let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") {
        assert_eq!(
            uproot(&python, &path),
            uproot(&python, &data("root_user_tree.root"))
        );
    }
}

/// Rows of another shape do not continue a split tree.
#[test]
fn split_trees_are_extended_only_by_their_rows() {
    #[derive(Root)]
    struct Other {
        run: i32,
        #[root(rename = "event.")]
        event: Hit,
        hit: Hit,
        hits: Vec<Hit>,
    }
    let path = out("extended_other.root");
    write(&path, &rows());
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f
        .tree::<Other>(
            "t",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .and_then(rhizoid_io::tree::TreeWriter::finish)
        .expect_err("another class");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    assert!(!e.to_string().contains("dropped"), "{e}");
    assert_eq!(read(&path), rows(), "the tree is unchanged");
}

/// A `std::vector` member of the objects of a split collection: ROOT's
/// `root_split_vectors.C`.
#[test]
fn vectors_in_split_objects_are_read() {
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Cluster", version = 1)]
    struct Cluster {
        id: i32,
        cells: Vec<f32>,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Event {
        clusters: Vec<Cluster>,
    }
    let file = File::open(data("root_split_vectors.root"), ReadOptions::new()).expect("open");
    let rows: Vec<Event> = file
        .tree("t")
        .expect("tree")
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    let wanted: Vec<Event> = (0..5u8)
        .map(|i| Event {
            clusters: (0..i)
                .map(|k| Cluster {
                    id: i32::from(10 * i + k),
                    cells: vec![0.5 * f32::from(i); usize::from(k)],
                })
                .collect(),
        })
        .collect();
    assert_eq!(rows, wanted);
}

/// A class of two bases, in a tree and in an `RNTuple`, alone and in lists;
/// the members of both are found by their branches and fields.
#[test]
fn classes_of_two_bases_round_trip() {
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Weighted", version = 1)]
    struct Weighted {
        weight: f64,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Muon", version = 1)]
    struct Muon {
        #[root(base)]
        hit: Hit,
        #[root(base)]
        weighted: Weighted,
        charge: i8,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Event {
        best: Muon,
        muons: Vec<Muon>,
    }
    let muon = |i: i32| Muon {
        hit: Hit {
            object: Object::default(),
            id: i,
            e: [0.5, 1.0, 1.5],
        },
        weighted: Weighted {
            weight: 0.25 * f64::from(i),
        },
        charge: -1,
    };
    let events: Vec<Event> = (0..6)
        .map(|i| Event {
            best: muon(i),
            muons: (0..i).map(muon).collect(),
        })
        .collect();
    let path = out("two_bases.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("write");
    t.extend(&events).expect("write");
    t.finish().expect("write");
    let mut nt = f
        .rntuple::<Event>("nt", RNTupleOptions::new())
        .expect("write");
    nt.extend(&events).expect("write");
    nt.finish().expect("write");
    f.put("muon", &muon(7)).expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let collect = |rows: Vec<rhizoid_io::Result<Event>>| -> Vec<Event> {
        rows.into_iter().map(|r| r.expect("a row")).collect()
    };
    let tree = file.tree("t").expect("tree");
    assert_eq!(collect(tree.rows().expect("rows").collect()), events);
    let nt = file.rntuple("nt").expect("rntuple");
    assert_eq!(collect(nt.rows().expect("rows").collect()), events);
    assert_eq!(file.get::<Muon>("muon").expect("object"), muon(7));
    let weights = [0.0, 0.25, 0.5, 0.75, 1.0, 1.25];
    let field = nt
        .column::<f64>("best.:_1.weight")
        .expect("a base's member");
    assert_eq!(field.read(..).expect("read"), weights);
    let branch = tree.column::<f64>("best.Weighted.weight");
    assert_eq!(branch.expect("branch").read(..).expect("read"), weights);
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "SplitBaseFirst", version = 1)]
struct BaseFirst {
    a: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "SplitBaseSecond", version = 1)]
struct BaseSecond {
    b: f64,
}

/// A class of two bases, each split into a branch of its members.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "SplitTwoBases", version = 1)]
struct TwoBases {
    #[root(base)]
    first: BaseFirst,
    #[root(base)]
    second: BaseSecond,
    c: i8,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct TwoBasesRow {
    two: TwoBases,
}

/// A split object read as records numbers its bases in order: the second
/// is `:_1`.
#[test]
fn split_bases_are_numbered_in_order() {
    let dir = TempDir::new("split-two-bases");
    let path = dir.path("two_bases.root");
    let rows: Vec<TwoBasesRow> = (0..3)
        .map(|i| TwoBasesRow {
            two: TwoBases {
                first: BaseFirst { a: i },
                second: BaseSecond {
                    b: 0.5 * f64::from(i),
                },
                c: -1,
            },
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut t = f
        .tree::<TwoBasesRow>("t", TreeOptions::new())
        .expect("tree");
    t.extend(&rows).expect("write");
    t.finish().expect("finish");
    f.finish().expect("close");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let top = tree.branches()[0].name().to_owned();
    let names: Vec<String> = match tree.read(&top, ..).expect("read") {
        Column::Struct { fields, .. } => fields.into_iter().map(|(n, _)| n).collect(),
        other => unreachable!("not records: {other:?}"),
    };
    let bases: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| n.starts_with(":_"))
        .collect();
    assert_eq!(bases, [":_0", ":_1"], "{names:?}");
    let read: Vec<TwoBasesRow> = tree
        .rows::<TwoBasesRow>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows);
}
