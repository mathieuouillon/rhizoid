//! Collections in trees: of classes with strings, collections and objects
//! in them, maps, pairs and sets, written as ROOT splits them. With
//! `RHIZOID_ROOT`, ROOT reads them back.

#![cfg(feature = "derive")]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use rhizoid_io::IfExists;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "WsPart", version = 1)]
struct Part {
    p: i32,
    q: [f32; 2],
    #[root(std_string)]
    ps: String,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "WsItem", version = 2)]
struct Item {
    i: i32,
    #[root(std_string)]
    s: String,
    t: String,
    v: Vec<f32>,
    vs: Vec<String>,
    vv: Vec<Vec<i32>>,
    part: Part,
    parts: Vec<Part>,
}

/// With an array behind a pointer: not split in a collection.
#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "WsCounted", version = 1)]
struct Counted {
    n: i32,
    #[root(count = "n")]
    x: Vec<f32>,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "WsMaps", version = 1)]
struct Maps {
    of_names: BTreeMap<String, i32>,
    of_lists: BTreeMap<i32, Vec<f32>>,
    set: BTreeSet<i32>,
    pair: (i32, f32),
    pairs: Vec<(i32, f64)>,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Row {
    items: Vec<Item>,
    mif: BTreeMap<i32, f32>,
    msf: HashMap<String, f32>,
    msv: BTreeMap<String, Vec<f32>>,
    mis: BTreeMap<i32, String>,
    pr: (i32, f32),
    vp: Vec<(i32, String)>,
    si: BTreeSet<i32>,
    ss: HashSet<String>,
    v3: Vec<Vec<Vec<f32>>>,
    counted: Vec<Counted>,
    nested: Vec<Vec<Part>>,
    maps: Maps,
    xy: Vec<[f32; 2]>,
    tp: (i32, f32, String),
    vt: Vec<(i32, f32, String)>,
    mt: BTreeMap<i32, (i32, u8, f64)>,
    vvp: Vec<Vec<(i32, String)>>,
}

fn part(k: usize) -> Part {
    Part {
        p: i32::try_from(k).expect("small"),
        q: [0.5, 1.5],
        ps: "p".repeat(k),
    }
}

fn row(e: usize) -> Row {
    let int = |k: usize| i32::try_from(k).expect("small");
    let num = |k: usize| f32::from(u8::try_from(k).expect("small"));
    Row {
        items: (0..e)
            .map(|k| Item {
                i: int(k),
                s: "s".repeat(k * 200),
                t: "t".repeat(k),
                v: (0..k).map(num).collect(),
                vs: (0..k).map(|n| "x".repeat(n)).collect(),
                vv: (0..k).map(|n| vec![7; n]).collect(),
                part: part(k + 1),
                parts: (0..k).map(part).collect(),
            })
            .collect(),
        mif: (0..e).map(|k| (int(k), num(k) / 2.0)).collect(),
        msf: (0..e).map(|k| ("a".repeat(k), num(k))).collect(),
        msv: (0..e).map(|k| ("b".repeat(k), vec![2.0; k])).collect(),
        mis: (0..e).map(|k| (int(k), "c".repeat(k))).collect(),
        pr: (int(e), num(e) / 4.0),
        vp: (0..e).map(|k| (int(k), "d".repeat(k))).collect(),
        si: (0..e).map(int).collect(),
        ss: (0..e).map(|k| "z".repeat(k + 1)).collect(),
        v3: (0..e).map(|k| vec![vec![1.0; k]; 2]).collect(),
        counted: (0..e)
            .map(|k| Counted {
                n: int(k),
                x: vec![3.0; k],
            })
            .collect(),
        nested: (0..e).map(|k| (0..k).map(part).collect()).collect(),
        maps: Maps {
            of_names: (0..e).map(|k| ("n".repeat(k), int(k))).collect(),
            of_lists: (0..e).map(|k| (int(k), vec![0.5; k])).collect(),
            set: (0..e).map(int).collect(),
            pair: (int(e), 0.25),
            pairs: (0..e).map(|k| (int(k), 0.125)).collect(),
        },
        xy: (0..e).map(|k| [num(k), num(k) + 0.5]).collect(),
        tp: (int(e), num(e), "t".repeat(e)),
        vt: (0..e).map(|k| (int(k), num(k), "t".repeat(k))).collect(),
        mt: (0..e).map(|k| (int(k), (int(k), 1, 0.5))).collect(),
        vvp: (0..e).map(|k| vec![(int(k), "t".repeat(k)); k]).collect(),
    }
}

fn rows() -> Vec<Row> {
    (0..5).map(row).collect()
}

fn write(path: &Path) -> rhizoid_io::Result<()> {
    let file = FileWriter::create(path, WriteOptions::new())?;
    let mut tree = file.tree::<Row>("t", TreeOptions::new())?;
    tree.extend(rows())?;
    tree.finish()?;
    file.finish()
}

#[test]
fn what_is_written_is_read() {
    let path = std::env::temp_dir().join(format!("rhizoid-wsplit-{}.root", std::process::id()));
    write(&path).expect("written");
    let file = File::open(&path, ReadOptions::new()).expect("file");
    let tree = file.tree("t").expect("tree");
    let back: Vec<Row> = tree
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(back, rows());
    // Split as ROOT splits them.
    let names = |of: &str| -> Vec<String> {
        let branch = tree.find_branch(of).expect("a branch");
        let inner = branch.branches().iter();
        inner.map(|b| b.name().to_owned()).collect()
    };
    let wanted = [
        "items.i",
        "items.s",
        "items.t",
        "items.v",
        "items.vs",
        "items.vv",
        "items.part.p",
        "items.part.q[2]",
        "items.part.ps",
        "items.parts",
    ];
    assert_eq!(names("items"), wanted);
    assert_eq!(names("msv"), ["msv.first", "msv.second"]);
    assert_eq!(names("pr."), ["pr.first", "pr.second"]);
    assert_eq!(names("vt"), ["vt._0", "vt._1", "vt._2"]);
    assert_eq!(
        names("mt"),
        ["mt.first", "mt.second._0", "mt.second._1", "mt.second._2"]
    );
    let xy = tree.find_branch("xy").expect("xy");
    assert_eq!(xy.title(), "xy[n_xy][2]/F");
    assert_eq!(xy.field_type().expect("type").to_string(), "Vec<[f32; 2]>");
    assert_eq!(names("vp"), ["vp.first", "vp.second"]);
    // Not split: sets, collections of collections, and of arrays behind
    // pointers.
    for whole in ["si", "ss", "v3", "nested", "counted"] {
        assert!(names(whole).is_empty(), "{whole}");
    }
    // It is extended like any other.
    let file = FileWriter::update(&path, UpdateOptions::new()).expect("extended");
    let options = TreeOptions::new().if_exists(IfExists::Extend);
    let mut tree = file.tree::<Row>("t", options).expect("extended");
    tree.extend(rows()).expect("extended");
    tree.finish().expect("extended");
    file.finish().expect("extended");
    let file = File::open(&path, ReadOptions::new()).expect("file");
    let tree = file.tree("t").expect("tree");
    let back: Vec<Row> = tree
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(back, [rows(), rows()].concat());
    std::fs::remove_file(&path).ok();
}

/// What ROOT prints of the file at `path`, if there is a ROOT; it must not
/// complain of more than the dictionaries it has not. The file is closed
/// before ROOT ends.
fn root(path: &Path, body: &str) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!("{{ TFile f(\"{}\"); {body} }}", path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    for line in stderr.lines().filter(|l| !l.contains("no dictionary")) {
        assert!(
            !line.contains("Error") && !line.contains("Warning"),
            "{stderr}"
        );
    }
    Some(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// ROOT reads every branch, and the members of the objects in them.
#[test]
fn root_reads_what_is_split() {
    let path = std::env::temp_dir().join(format!("rhizoid-wsplit-r-{}.root", std::process::id()));
    write(&path).expect("written");
    let body = "auto t = f.Get<TTree>(\"t\"); \
         for (int i = 0; i < t->GetEntries(); ++i) t->GetEntry(i); \
         auto sum = [&](const char *x) { \
           t->Draw(x, \"\", \"goff\"); double s = 0; \
           for (int i = 0; i < t->GetSelectedRows(); ++i) s += t->GetV1()[i]; \
           printf(\"%s=%g;\", x, s); }; \
         for (auto x : {\"items.i\", \"items.s.size()\", \"items.part.p\", \"items.part.q\", \
                        \"items.parts.p\", \"mif.second\", \"mis.first\", \"pr.second\", \
                        \"vp.first\", \"si\", \"n_xy\", \"xy\", \"tp._1\", \"vt._0\", \"mt.second._2\"}) sum(x);";
    if let Some(out) = root(&path, body) {
        let wanted = "items.i=10;items.s.size()=2000;items.part.p=20;items.part.q=20;\
             items.parts.p=5;mif.second=5;mis.first=10;pr.second=2.5;vp.first=10;si=10;\
             n_xy=10;xy=25;tp._1=10;vt._0=10;mt.second._2=5;";
        assert!(out.contains(wanted), "{out}");
    }
    std::fs::remove_file(&path).ok();
}

/// With a tuple in an object, which no layout makes every ROOT read right.
#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "WsTuple", version = 1)]
struct Tupled {
    t: (i32, f32, u8),
    v: Vec<(i32, f32, u8)>,
}

/// A tuple in a pair: split in both.
type Split = (i32, (i32, f32, u8));

#[test]
fn tuples_are_split_or_refused() {
    let path = std::env::temp_dir().join(format!("rhizoid-wsplit-t-{}.root", std::process::id()));
    let file = FileWriter::create(&path, WriteOptions::new()).expect("written");
    let options = || TreeOptions::new().column_names(["x"]);
    let object = "split into the branches of a tree, or to an RNTuple, or copy the key";
    let tree = "write it to an RNTuple, or as a field or a `Vec` of its own";
    for (e, advice) in [
        (file.put("t", &Tupled::default()), object),
        (file.tree::<(Tupled,)>("t", options()).map(drop), tree),
        (file.tree::<(Vec<Tupled>,)>("t", options()).map(drop), tree),
    ] {
        let e = e.expect_err("a tuple in an object");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let message = e.to_string();
        assert!(message.contains("is not written"), "{message}");
        assert!(message.contains("backwards on Linux"), "{message}");
        assert!(message.contains(advice), "{message}");
    }
    // Split, in a pair, a map, or an object that is.
    file.tree::<(Split,)>("t", options())
        .expect("written")
        .finish()
        .expect("written");
    file.tree::<(BTreeMap<i32, Split>,)>("u", options())
        .expect("written")
        .finish()
        .expect("written");
    file.finish().expect("written");
    std::fs::remove_file(&path).ok();
}

/// An object with maps, sets and pairs is put with a key of its own.
#[test]
fn objects_hold_maps() {
    let path = std::env::temp_dir().join(format!("rhizoid-wsplit-p-{}.root", std::process::id()));
    let file = FileWriter::create(&path, WriteOptions::new()).expect("written");
    file.put("m", &row(4).maps).expect("written");
    file.finish().expect("written");
    let file = File::open(&path, ReadOptions::new()).expect("file");
    assert_eq!(file.get::<Maps>("m").expect("maps"), row(4).maps);
    let body = "auto o = f.Get(\"m\"); printf(\"read\");";
    assert!(root(&path, body).is_none_or(|out| out.contains("read")));
    drop(file);
    std::fs::remove_file(&path).ok();
}

#[test]
fn what_trees_have_no_branch_for_is_refused() {
    fn refused<T: rhizoid_io::Element>() -> String {
        let path = std::env::temp_dir().join(format!(
            "rhizoid-wsplit-no-{}-{:?}.root",
            std::process::id(),
            std::thread::current().id()
        ));
        let file = FileWriter::create(&path, WriteOptions::new()).expect("create");
        let options = TreeOptions::new().column_names(["x"]);
        let e = file.tree::<(T,)>("t", options).expect_err("no such branch");
        file.abort().expect("abort");
        std::fs::remove_file(&path).ok();
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        e.to_string()
    }
    for e in [
        refused::<Option<i32>>(),
        refused::<Vec<Option<i32>>>(),
        refused::<(i32, Option<i32>)>(),
        refused::<BTreeMap<i32, Option<i32>>>(),
        refused::<Vec<[String; 2]>>(),
        refused::<Vec<Vec<(i32, f32, i32)>>>(),
        refused::<BTreeSet<(i32, u8, i32)>>(),
        refused::<Vec<Vec<[f32; 2]>>>(),
    ] {
        assert!(e.contains("in column `x`"), "{e}");
    }
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "WsFlags", version = 1)]
struct Flags {
    bits: u32,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Flagged {
    flags: Flags,
    many: Vec<Flags>,
}

/// Unsigned members of split objects keep every bit: only a `TObject`'s
/// `fBits` loses the bits ROOT does not store.
#[test]
fn unsigned_members_keep_every_bit() {
    let path = std::env::temp_dir().join(format!("rhizoid-wsplit-u-{}.root", std::process::id()));
    let rows: Vec<Flagged> = [u32::MAX, 0x0300_0010, 0x10]
        .into_iter()
        .map(|bits| Flagged {
            flags: Flags { bits },
            many: vec![Flags { bits }; 2],
        })
        .collect();
    let file = FileWriter::create(&path, WriteOptions::new()).expect("written");
    let mut tree = file
        .tree::<Flagged>("t", TreeOptions::new())
        .expect("written");
    tree.extend(rows.clone()).expect("written");
    tree.finish().expect("written");
    file.finish().expect("written");
    let file = File::open(&path, ReadOptions::new()).expect("file");
    let tree = file.tree("t").expect("tree");
    let back: Vec<Flagged> = tree
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(back, rows);
    drop(file);
    std::fs::remove_file(&path).ok();
}
