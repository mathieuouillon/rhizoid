//! Collections of classes as ROOT streams them, member by member; split
//! collections with strings and collections in them; collections of
//! numbers of every container; and STL collections under a key
//! (`tests/cross/root_member_wise.C`, the fixture `root_member_wise.root`).

#![cfg(feature = "derive")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Scalars;
use rhizoid_io::columnar::{Column, Jagged};
use rhizoid_io::objects::{Hist1, Named, Object};
use rhizoid_io::{
    DynObject, ErrorKind, File, FileWriter, ReadOptions, Root, Tree, Value, WriteOptions,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_member_wise.root")
}

fn file() -> File {
    File::open(fixture(), ReadOptions::new()).expect("open")
}

fn tree() -> Tree {
    file().tree("t").expect("tree")
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "MBase")]
struct Base {
    b: i16,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "MPart")]
struct Part {
    p: i32,
    q: [f32; 2],
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "MItem")]
struct Item {
    #[root(base)]
    base: Base,
    i: i32,
    d: [f64; 2],
    flag: bool,
    #[root(std_string)]
    s: String,
    t: String,
    v: Vec<f32>,
    vs: Vec<String>,
    part: Part,
    parts: Vec<Part>,
    m: BTreeMap<i32, f32>,
    pr: (i32, f32),
    vv: Vec<Vec<i32>>,
}

/// What `item(k)` of the macro makes.
fn item(k: u8) -> Item {
    let x = f32::from(k);
    let below = || (0..k).map(f32::from);
    Item {
        base: Base {
            b: 10 + i16::from(k),
        },
        i: i32::from(k),
        d: [0.5 * f64::from(k), -f64::from(k)],
        flag: k % 2 == 1,
        s: "s".repeat(usize::from(k)),
        t: format!("t{k}"),
        v: below().map(|j| 0.25 * j).collect(),
        vs: (0..k).map(|j| "v".repeat(usize::from(j))).collect(),
        part: Part {
            p: 100 + i32::from(k),
            q: [0.5, 1.5 * x],
        },
        parts: (0..k)
            .map(|j| Part {
                p: i32::from(10 * k + j),
                q: [1.5 * f32::from(j), 2.5],
            })
            .collect(),
        m: (0..k).map(|j| (i32::from(j), 0.5 * x)).collect(),
        pr: (i32::from(k), 0.125 * x),
        vv: (0..k).map(|j| vec![i32::from(k); usize::from(j)]).collect(),
    }
}

/// Entry by entry, as many items as the entry's number.
fn rows<R: rhizoid_io::Row>() -> Vec<R> {
    tree()
        .rows::<R>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read")
}

#[test]
fn collections_of_classes_are_read_member_by_member() {
    #[derive(Root, Debug, PartialEq)]
    struct Event {
        items: Vec<Item>,
        parts: Vec<Part>,
    }
    let wanted: Vec<Event> = (0..4)
        .map(|e| Event {
            items: (0..e).map(item).collect(),
            parts: (0..e)
                .map(|k| Part {
                    p: i32::from(k),
                    q: [0.5 * f32::from(k), 1.0],
                })
                .collect(),
        })
        .collect();
    assert_eq!(rows::<Event>(), wanted);
    assert_eq!(file().diagnostics(), []);
}

/// Bases with a version, and those ROOT streams one by one.
#[test]
fn bases_are_read_as_root_writes_each() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "MTObj", version = 2)]
    struct Obj {
        #[root(base)]
        object: Object,
        n: i32,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "MVBase", version = 3)]
    struct VBase {
        vb: i32,
        #[root(std_string)]
        vs: String,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "MVItem", version = 4)]
    struct VItem {
        #[root(base)]
        base: VBase,
        w: i16,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "MNamed")]
    struct N {
        #[root(base)]
        named: Named,
        k: i32,
    }
    #[derive(Root, Debug)]
    struct Event {
        objs: Vec<Obj>,
        vitems: Vec<VItem>,
        named: Vec<N>,
    }
    for (e, event) in (0..4u8).zip(rows::<Event>()) {
        let n: Vec<(u32, i32)> = event
            .objs
            .iter()
            .map(|o| (o.object.unique_id, o.n))
            .collect();
        let wanted: Vec<_> = (0..e).map(|k| (7 + u32::from(k), i32::from(k))).collect();
        assert_eq!(n, wanted);
        for (k, v) in (0..e).zip(&event.vitems) {
            assert_eq!((v.base.vb, v.w), (20 + i32::from(k), i16::from(k)));
            assert_eq!(v.base.vs, "b".repeat(usize::from(k)));
        }
        for (k, v) in (0..e).zip(&event.named) {
            assert_eq!(v.k, i32::from(k));
            let names = (v.named.name(), v.named.title());
            assert_eq!(names, (&*format!("n{k}"), &*format!("title {k}")));
        }
        let lens = [event.objs.len(), event.vitems.len(), event.named.len()];
        assert_eq!(lens, [usize::from(e); 3]);
    }
}

/// Collections inside an object: member by member, or one by one, as each
/// is written.
#[test]
fn collections_in_objects_are_read() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "MOwner")]
    struct Owner {
        items: Vec<Item>,
        parts: Vec<Part>,
        pairs: Vec<(i32, String)>,
        named: BTreeMap<String, Part>,
        lists: BTreeMap<i32, Vec<Part>>,
        set: BTreeSet<i32>,
    }
    #[derive(Root, Debug)]
    struct Event {
        owner: Owner,
    }
    for (e, event) in (0..4u8).zip(rows::<Event>()) {
        let owner = event.owner;
        let part = |k: u8, q| Part { p: i32::from(k), q };
        assert_eq!(owner.items, (0..e).map(item).collect::<Vec<_>>());
        assert_eq!(owner.parts.len(), usize::from(e));
        let pairs: Vec<_> = (0..e)
            .map(|k| (i32::from(k), "p".repeat(usize::from(k))))
            .collect();
        assert_eq!(owner.pairs, pairs);
        let named: Vec<_> = owner.named.into_iter().collect();
        let wanted: Vec<_> = (0..e)
            .map(|k| (char::from(b'a' + k).to_string(), part(k, [1.0, 2.0])))
            .collect();
        assert_eq!(named, wanted);
        for (k, (key, list)) in (0..e).zip(&owner.lists) {
            assert_eq!(*key, i32::from(k));
            assert_eq!(*list, vec![part(k, [3.0, 4.0]); usize::from(k)]);
        }
        assert_eq!(owner.set, (0..e).map(i32::from).collect());
    }
}

/// Strings and collections of the items of a split collection, as columns
/// and in rows.
#[test]
fn split_collections_have_members_of_any_kind() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "MFlat")]
    struct Flat {
        i: i32,
        #[root(std_string)]
        s: String,
        t: String,
        vs: Vec<String>,
    }
    #[derive(Root, Debug)]
    struct Event {
        flat: Vec<Flat>,
        ms: BTreeMap<String, Vec<f32>>,
    }
    for (e, event) in (0..4u8).zip(rows::<Event>()) {
        let wanted: Vec<Flat> = (0..e)
            .map(|k| Flat {
                i: i32::from(k),
                s: "f".repeat(usize::from(k) + 1),
                t: format!("T{k}"),
                vs: vec!["x".to_owned(); usize::from(k)],
            })
            .collect();
        assert_eq!(event.flat, wanted);
        let maps: BTreeMap<String, Vec<f32>> = (0..e)
            .map(|k| ("k".repeat(usize::from(k) + 1), vec![0.5; usize::from(k)]))
            .collect();
        assert_eq!(event.ms, maps);
    }
    let strings = |strings: &[&str]| Box::new(Column::Strings(strings.to_vec().into()));
    let read = |name: &str| tree().read(name, 1..3).expect(name);
    for (name, items) in [
        ("flat.s", ["f", "f", "ff"]),
        ("flat.t", ["T0", "T0", "T1"]),
        ("ms.first", ["k", "k", "kk"]),
    ] {
        let wanted = Column::List {
            offsets: vec![0, 1, 3],
            items: strings(&items),
        };
        assert_eq!(read(name), wanted, "{name}");
    }
    let tree = tree();
    let ones = tree.column::<Value>("flat.s").expect("values");
    let one = Value::List(vec![Value::String("f".into())]);
    assert_eq!(ones.read(1..2).expect("read"), [one]);
}

/// Collections of numbers are the same bytes in every container.
#[test]
fn every_container_of_numbers_is_an_array() {
    #[derive(Root, Debug, PartialEq)]
    struct Event {
        li: Vec<f32>,
        dq: Vec<i32>,
        st: BTreeSet<i16>,
    }
    for (e, event) in (0..4u8).zip(rows::<Event>()) {
        let wanted = Event {
            li: (0..e).map(|k| 0.5 * f32::from(k)).collect(),
            dq: (0..e).map(|k| -i32::from(k)).collect(),
            st: (0..e).map(|k| 3 * i16::from(k)).collect(),
        };
        assert_eq!(event, wanted);
    }
    let tree = tree();
    let li = tree.column::<Jagged<f32>>("li").expect("a list");
    assert_eq!(
        li.read(..).expect("read").get(3),
        Some(&[0.0, 0.5, 1.0][..])
    );
}

/// What `TFile::WriteObject` writes of STL types.
#[test]
fn collections_under_keys_are_read() {
    let f = file();
    assert_eq!(f.get::<Vec<f32>>("stdvec").expect("vector"), [0.5, 1.5]);
    assert_eq!(f.get::<String>("stdstr").expect("string"), "hello");
    let map = BTreeMap::from([(1, 0.5), (2, 1.5)]);
    assert_eq!(f.get::<BTreeMap<i32, f32>>("stdmap").expect("map"), map);
    let map: HashMap<i32, f32> = f.get("stdmap").expect("map");
    assert_eq!(map[&2], 1.5);
    assert_eq!(f.get::<Vec<String>>("stdvs").expect("strings"), ["a", "bc"]);
    let items: Vec<Item> = f.get("stditems").expect("items");
    assert_eq!(items, [item(2), item(3)]);
    let any: Value = f.get("stdvec").expect("value");
    assert_eq!(any, Value::Array(Scalars::F32(vec![0.5, 1.5])));
    let any: Value = f.get("eff").expect("value");
    assert_eq!(any.as_object().expect("object").class(), "TEfficiency");

    let kind = |e: rhizoid_io::Error| e.kind();
    let e = f.get::<Vec<i32>>("eff").expect_err("an object");
    assert_eq!(kind(e), ErrorKind::TypeMismatch);
    let e = f.get::<Hist1<f64>>("stdvec").expect_err("a collection");
    assert_eq!(kind(e), ErrorKind::TypeMismatch);
    let e = f.get_dyn("stdvec").expect_err("a collection");
    assert_eq!(kind(e), ErrorKind::TypeMismatch);
    let e = f.get::<Vec<bool>>("stdvs").expect_err("strings");
    assert_eq!(kind(e), ErrorKind::TypeMismatch);
}

/// The pairs of a `TEfficiency` are read, and written again as they were.
#[test]
fn collections_of_pairs_are_rewritten() {
    let f = file();
    let eff: DynObject = f.get("eff").expect("object");
    let pairs = eff.get("fBeta_bin_params").and_then(Value::as_list);
    let one = pairs.expect("a list")[1]
        .as_object()
        .expect("a pair")
        .clone();
    assert_eq!(one.f64("first").expect("alpha"), 2.0);
    assert_eq!(one.f64("second").expect("beta"), 3.0);
    let path = std::env::temp_dir().join(format!("rhizoid-pairs-{}.root", std::process::id()));
    let w = FileWriter::create(&path, WriteOptions::new()).expect("write");
    w.put("eff", &eff).expect("write");
    w.finish().expect("write");
    let copy = File::open(&path, ReadOptions::new()).expect("open");
    let raw = |f: &File| f.root().read_raw("eff").expect("bytes");
    assert_eq!(raw(&copy), raw(&f));
    std::fs::remove_file(&path).ok();
}
