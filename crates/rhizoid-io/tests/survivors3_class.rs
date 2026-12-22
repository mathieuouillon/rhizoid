//! What the objects references name are found in: the members of a base
//! of a base, and only the objects a tree's table can name.

use std::path::Path;

use rhizoid_io::{DynObject, File, ReadOptions, References, Value};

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
