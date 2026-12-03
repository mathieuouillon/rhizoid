//! Split objects that a `TRef` refers to (`tests/cross/root_referenced.C`):
//! the split `fBits` of a referenced object holds `kIsReferenced` and then
//! the object's process ID. Every value the macro wrote is read back.

use std::path::Path;

use rhizoid_io::columnar::{Column, FieldType, Scalars};
use rhizoid_io::objects::Named;
use rhizoid_io::{File, Value};

fn file() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_referenced.root");
    File::open(path).expect("open")
}

/// `kIsReferenced | kMustCleanup`: what ROOT has of a referenced object's
/// bits beside the heap bits, as the macro prints them before each Fill
/// (`REFS 0 target 0x3000018`), and what the file stores.
const REFERENCED: i64 = 0x18;

/// `kIsOnHeap | kNotDeleted`, which ROOT sets again when it reads.
const HEAP: i64 = 0x0300_0000;

fn bits(v: &Value) -> i64 {
    v.as_i64()
        .unwrap_or_else(|| unreachable!("a number: {v:?}"))
}

#[test]
fn split_objects_that_are_referenced_read() {
    let tree = file().tree("t").expect("tree");
    // `target` is referenced in even entries.
    let targets = tree
        .column::<Value>("target")
        .expect("target")
        .read(..)
        .expect("target");
    assert_eq!(targets.len(), 6);
    for (e, t) in targets.iter().enumerate() {
        let t = t.as_object().expect("object");
        let want = if e % 2 == 0 { REFERENCED | HEAP } else { HEAP };
        assert_eq!(bits(t.get("fBits").expect("fBits")), want, "entry {e}");
        assert_eq!(t.str("fTitle").expect("fTitle"), format!("title{e}"));
    }
    // The column itself: as stored, without the heap bits.
    let raw = tree.read("fBits", ..).expect("fBits");
    assert_eq!(
        raw,
        Column::Values(Scalars::U32(vec![0x18, 0, 0x18, 0, 0x18, 0])),
        "{raw:?}"
    );
    let some = tree.read("fBits", 3..6).expect("fBits 3..6");
    assert_eq!(some, Column::Values(Scalars::U32(vec![0, 0x18, 0])));
}

/// Written again, split, a referenced object's `fBits` has no process ID
/// after it, nor `kIsReferenced` to say there is one.
#[test]
fn referenced_objects_are_written_back() {
    let tree = file().tree("t").expect("tree");
    let column = tree.read("target", ..).expect("target");
    let ty = FieldType::of::<Named>();
    let dir = std::env::temp_dir().join(format!("rhizoid-referenced-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("again.root");
    rhizoid_io::create(&path, |f| {
        let mut t = f.tree_columns("t", &[("target", ty)])?;
        t.write_columns(&[&column])?;
        t.finish()
    })
    .expect("write");
    let again = File::open(&path).expect("open").tree("t").expect("tree");
    // Written as rhizoid names an object's branch: `target.`.
    let targets = again
        .column::<Value>("target.")
        .expect("target")
        .read(..)
        .expect("target");
    for (e, t) in targets.iter().enumerate() {
        let t = t.as_object().expect("object");
        let want = if e % 2 == 0 { 0x08 | HEAP } else { HEAP };
        assert_eq!(bits(t.get("fBits").expect("fBits")), want, "entry {e}");
        assert_eq!(t.str("fTitle").expect("fTitle"), format!("title{e}"));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn referenced_elements_of_split_collections_read() {
    let tree = file().tree("t").expect("tree");
    // Entry e holds e % 3 elements; the first is referenced in odd entries.
    let column = tree
        .column::<Value>("targets.fBits")
        .expect("fBits")
        .read(..)
        .expect("fBits");
    let got: Vec<Vec<i64>> = column
        .iter()
        .map(|v| match v {
            Value::Array(a) => (0..a.len())
                .map(|i| a.get(i).and_then(|v| v.as_i64()).expect("value"))
                .collect(),
            Value::List(l) => l.iter().map(bits).collect(),
            v => unreachable!("{v:?}"),
        })
        .collect();
    let r = REFERENCED;
    assert_eq!(
        got,
        [vec![], vec![r], vec![0, 0], vec![], vec![0], vec![r, 0]]
    );
    let names = tree
        .column::<Value>("targets.fName")
        .expect("fName")
        .read(..)
        .expect("fName");
    assert_eq!(
        names[5].as_list().map(<[Value]>::len),
        Some(2),
        "{:?}",
        names[5]
    );
}
