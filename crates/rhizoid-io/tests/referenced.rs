//! Split objects that a `TRef` refers to (`tests/cross/root_referenced.C`):
//! the split `fBits` of a referenced object holds `kIsReferenced` and then
//! the object's process ID. Every value the macro wrote is read back.
//! References are found in the members of a base of a base, and name only
//! the objects the tree's table of references can name.

use std::path::Path;

use rhizoid_io::columnar::{Column, FieldType, Scalars};
use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, References, Value, WriteOptions};

fn file() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_referenced.root");
    File::open(path, ReadOptions::new()).expect("open")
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
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree_columns("t", &[("target", ty)], TreeOptions::new())
        .expect("write");
    t.write_columns(&[&column]).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let again = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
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

/// The tree's table of references names the sub-branch of a split object
/// that holds its `fBits` (`target.fBits`, `targets`): the objects are read
/// whole, with their top-level branch. As the macro wrote them, `fRef` of
/// `holder` refers to `target` (titled "title<e>") in even entries, to the
/// first of `targets` in odd ones that have items, to none in entry 3.
#[test]
fn references_follow_the_table_into_split_objects() {
    let tree = file().tree("t").expect("tree");
    let holders = tree
        .column::<Value>("holder")
        .expect("holder")
        .read(..)
        .expect("holder");
    assert_eq!(holders.len(), 6);
    for (e, holder) in (0_u64..).zip(&holders) {
        let r = holder
            .as_object()
            .and_then(|h| h.get("fRef"))
            .and_then(Value::as_object)
            .expect("fRef");
        let refs = tree.references(e).expect("references");
        let found = refs.get(r).map(|o| {
            (
                o.str("fName").expect("a name").to_owned(),
                o.str("fTitle").expect("a title").to_owned(),
            )
        });
        let want = match e {
            0 | 2 | 4 => Some(("target".to_owned(), format!("title{e}"))),
            1 | 5 => Some((format!("n{e}.0"), "t".to_owned())),
            _ => None,
        };
        assert_eq!(found, want, "entry {e}");
    }
}

/// A `TNamed`-like object marked referenced (`kIsReferenced`), of unique
/// ID `uid`.
fn referenced(name: &str, uid: u32) -> DynObject {
    let tobject = DynObject::new("TObject")
        .with("fUniqueID", uid)
        .with("fBits", 0x0200_0010_u32);
    DynObject::new("Hit").with_base(tobject).with("fName", name)
}

/// An object held by a member of the base of a base is found, as one held
/// by the object itself is.
#[test]
fn objects_in_a_base_of_a_base_are_found() {
    let inner = DynObject::new("Inner").with("fHit", referenced("deep", 5));
    let middle = DynObject::new("Middle").with_base(inner);
    let outer = DynObject::new("Outer").with_base(middle);
    let values = [Value::from(outer)];
    let refs = References::from_values(&values);
    assert_eq!(refs.len(), 1);
    let found = refs.find(0, 5).and_then(|o| o.str("fName").ok());
    assert_eq!(found, Some("deep"));
}

/// A `TRef` holds the unique ID of the object it names, without
/// `kIsReferenced`: it is not that object, even where the tree's table of
/// references (`tests/cross/root_tree_references.C`) places that unique ID
/// in the reference's own branch. Entry 0 of the table, patched to place
/// unique ID 3 (of `split`) in `to_split` (branch 11, counted from 1),
/// names no object for it.
#[test]
fn references_are_not_the_objects_they_name() -> rhizoid_io::Result<()> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_tree_references.root");
    let mut bytes = std::fs::read(path).expect("read");
    // One process ID, four unique IDs, the first of no object, then those
    // of `hits`, `named` and `split`.
    let entry: Vec<u8> = [-1_i32, 4, 0, 1, 2, 6]
        .iter()
        .flat_map(|i| i.to_be_bytes())
        .collect();
    let at = bytes
        .windows(entry.len())
        .position(|w| w == entry.as_slice())
        .expect("entry 0 of the table, uncompressed");
    bytes[at + 20..at + 24].copy_from_slice(&11_i32.to_be_bytes());
    let file = File::from_source(bytes, ReadOptions::new())?;
    let refs = file.tree("t")?.references(0)?;
    assert_eq!(refs.len(), 2);
    assert!(refs.find(0, 3).is_none());
    Ok(())
}
