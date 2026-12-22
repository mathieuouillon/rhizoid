//! What the tree writer stores that reading the values back does not show:
//! the checksums and type codes of collections kept whole, maps of objects
//! kept whole, the cluster size of one cluster cut into baskets, and two
//! counters each shared by two fields.

#![cfg(feature = "derive")]

use std::collections::BTreeMap;

use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, Root, Value, WriteOptions};

#[path = "support/temp_dir.rs"]
mod temp_dir;

use temp_dir::TempDir;

/// The objects of a list member (`fBranches`, `fLeaves`).
fn list<'o>(o: &'o DynObject, member: &str) -> Vec<&'o DynObject> {
    o.get(member)
        .and_then(Value::as_object)
        .and_then(|l| l.get("fObjects"))
        .and_then(Value::as_list)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_object)
        .collect()
}

/// The tree's branch of that name.
fn branch<'o>(tree: &'o DynObject, name: &str) -> &'o DynObject {
    list(tree, "fBranches")
        .into_iter()
        .find(|b| b.get("fName").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| unreachable!("no branch {name}"))
}

/// An integer member.
fn int(o: &DynObject, member: &str) -> i64 {
    o.get(member)
        .and_then(Value::as_i64)
        .unwrap_or_else(|| unreachable!("no integer {member}"))
}

/// A branch's leaf.
fn leaf(b: &DynObject) -> &DynObject {
    list(b, "fLeaves").into_iter().next().expect("a leaf")
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Nested {
    vb: Vec<Vec<bool>>,
    vi8: Vec<Vec<i8>>,
    vu8: Vec<Vec<u8>>,
    vi16: Vec<Vec<i16>>,
    vu16: Vec<Vec<u16>>,
    vi32: Vec<Vec<i32>>,
    vu32: Vec<Vec<u32>>,
    vi64: Vec<Vec<i64>>,
    vu64: Vec<Vec<u64>>,
    vf32: Vec<Vec<f32>>,
    vf64: Vec<Vec<f64>>,
    vs: Vec<String>,
    vvs: Vec<Vec<String>>,
}

/// Collections kept whole are written with the checksums `tree::write`
/// keeps for vectors of vectors and of strings (taken from ROOT, as no
/// formula of the name gives them): each branch has its own.
#[test]
fn collections_kept_whole_have_their_classes_checksums() {
    let dir = TempDir::new("tree-write-checksums");
    let path = dir.path("checksums.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Nested>("t", TreeOptions::new()).expect("write");
    t.fill(Nested {
        vb: vec![vec![true, false]],
        vi8: vec![vec![-1]],
        vu8: vec![vec![1, 2]],
        vi16: vec![vec![-3]],
        vu16: vec![vec![3]],
        vi32: vec![vec![-4], vec![]],
        vu32: vec![vec![4]],
        vi64: vec![vec![-5]],
        vu64: vec![vec![5]],
        vf32: vec![vec![0.5]],
        vf64: vec![vec![0.25]],
        vs: vec!["a".to_owned(), String::new()],
        vvs: vec![vec!["b".to_owned()]],
    })
    .expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree: DynObject = file.get("t").expect("tree object");
    let wanted: [(&str, i64); 13] = [
        ("vb", 723_642_738),
        ("vi8", 723_640_794),
        ("vu8", 1_634_559_415),
        ("vi16", 2_170_962_476),
        ("vu16", 608_751_043),
        ("vi32", 302_296_425),
        ("vu32", 4_220_325_614),
        ("vi64", 2_589_173_317),
        ("vu64", 4_042_251_808),
        ("vf32", 2_219_069_760),
        ("vf64", 3_084_746_367),
        ("vs", 2_038_122_176),
        ("vvs", 2_984_708_039),
    ];
    for (name, checksum) in wanted {
        assert_eq!(int(branch(&tree, name), "fCheckSum"), checksum, "{name}");
    }
}

/// With an array behind a pointer: not split in a collection, kept whole.
#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "SvCounted", version = 1)]
struct Counted {
    n: i32,
    #[root(count = "n")]
    x: Vec<f32>,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Whole {
    names: Vec<String>,
    counted: Vec<Counted>,
}

/// The branches of collections kept whole, and their leaves, have no type
/// of their own: -1, as ROOT writes them.
#[test]
fn collections_kept_whole_have_no_type_of_their_own() {
    let dir = TempDir::new("tree-write-whole");
    let path = dir.path("whole.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Whole>("t", TreeOptions::new()).expect("write");
    t.fill(Whole {
        names: vec!["a".to_owned()],
        counted: vec![Counted {
            n: 2,
            x: vec![1.0, 2.0],
        }],
    })
    .expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree: DynObject = file.get("t").expect("tree object");
    for name in ["names", "counted"] {
        let b = branch(&tree, name);
        assert_eq!(int(b, "fStreamerType"), -1, "{name}");
        let l = leaf(b);
        assert_eq!((int(l, "fID"), int(l, "fType")), (-1, -1), "{name}");
    }
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct MapRow {
    m: BTreeMap<i32, Counted>,
}

/// A map of objects that are not split is kept whole.
#[test]
fn maps_of_objects_not_split_are_kept_whole() {
    let dir = TempDir::new("tree-write-map");
    let path = dir.path("map.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let t = f
        .tree::<MapRow>("t", TreeOptions::new())
        .expect("a map kept whole");
    assert!(t.is_empty());
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    assert!(tree.find_branch("m").is_some());
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "SvPoint", version = 1)]
struct Point {
    x: f64,
    y: f64,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Placed {
    p: Point,
}

/// One cluster whose split branches take several baskets records its
/// size, or readers would take the baskets' boundaries for clusters.
#[test]
fn one_cluster_of_split_baskets_records_its_size() {
    let dir = TempDir::new("tree-write-split-cut");
    let path = dir.path("split_cut.root");
    let rows: Vec<Placed> = (0..100)
        .map(|i| Placed {
            p: Point {
                x: f64::from(i),
                y: -f64::from(i),
            },
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Placed>("t", TreeOptions::new().basket_bytes(100))
        .expect("write");
    assert!(t.is_empty());
    t.extend(&rows).expect("write");
    assert!(!t.is_empty());
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let object: DynObject = file.get("t").expect("tree object");
    assert_eq!(int(&object, "fAutoFlush"), 100);
    let tree = file.tree("t").expect("tree");
    let back: Vec<Placed> = tree
        .rows::<Placed>()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(back, rows);
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct TwoCounters {
    #[root(count = "n")]
    a: Vec<f32>,
    c: Vec<i32>,
    #[root(count = "n")]
    b: Vec<f32>,
    #[root(count = "m")]
    x: Vec<f64>,
    #[root(count = "m")]
    y: Vec<f64>,
}

/// Two counters, each shared by two fields, with a list of another length
/// between the first two: each pair is checked on its own.
#[test]
fn two_shared_counters_are_checked_apart() {
    let dir = TempDir::new("tree-write-two-counters");
    let path = dir.path("two_counters.root");
    let rows = vec![
        TwoCounters {
            a: vec![1.0, 2.0],
            c: vec![5],
            b: vec![3.0, 4.0],
            x: vec![0.5, 1.5, 2.5],
            y: vec![3.5, 4.5, 5.5],
        },
        TwoCounters {
            a: vec![],
            c: vec![1, 2],
            b: vec![],
            x: vec![6.5],
            y: vec![7.5],
        },
    ];
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<TwoCounters>("t", TreeOptions::new())
        .expect("write");
    t.extend(&rows).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let back: Vec<TwoCounters> = tree
        .rows::<TwoCounters>()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(back, rows);
    let counts = |name: &str| -> Vec<i32> {
        tree.column::<i32>(name)
            .expect(name)
            .read(..)
            .expect("read")
    };
    assert_eq!(counts("n"), [2, 0]);
    assert_eq!(counts("m"), [3, 1]);
}
