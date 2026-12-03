//! Split objects that a `TRef` refers to (`tests/cross/root_referenced.C`):
//! the split `fBits` of a referenced object holds `kIsReferenced` and then
//! the object's process ID. Every value the macro wrote is read back.

use std::path::Path;

use rhizoid_io::{File, Value};

fn file() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_referenced.root");
    File::open(path).expect("open")
}

/// `kIsReferenced | kHasUUID`, as ROOT stores them in the file.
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
