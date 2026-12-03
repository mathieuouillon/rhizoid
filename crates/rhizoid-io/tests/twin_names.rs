//! Branches whose names repeat: split objects in branches named without a
//! trailing dot, whose sub-branches are named without their parent's
//! (`root_twin_names.root`, `tests/cross/root_twin_names.C`). Each reads by
//! its path, as uproot names it; its name reads the first of the name.

use std::collections::HashSet;
use std::path::Path;

use rhizoid_io::columnar::{Column, Scalars};
use rhizoid_io::tree::{Branch, Tree};
use rhizoid_io::{File, Value};

fn tree() -> Tree {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_twin_names.root");
    File::open(path).expect("open").tree("t").expect("t")
}

fn all<'a>(branches: &'a [Branch], out: &mut Vec<&'a Branch>) {
    for b in branches {
        out.push(b);
        all(b.branches(), out);
    }
}

fn ints(tree: &Tree, name: &str) -> Vec<i32> {
    tree.column::<i32>(name).expect(name).read(..).expect(name)
}

/// Each entry's values of a jagged column of floats.
fn floats(tree: &Tree, name: &str) -> Vec<Vec<f32>> {
    let Column::Jagged {
        offsets,
        values: Scalars::F32(values),
    } = tree.read(name, ..).expect(name)
    else {
        unreachable!("{name}: not jagged floats")
    };
    offsets
        .windows(2)
        .map(|w| values[w[0]..w[1]].to_vec())
        .collect()
}

#[test]
fn every_branch_has_a_name_of_its_own() {
    let tree = tree();
    let mut branches = Vec::new();
    all(tree.branches(), &mut branches);
    let mut seen = HashSet::new();
    for b in &branches {
        assert!(seen.insert(b.unique_name()), "{} twice", b.unique_name());
        let by_name = tree.find_branch(b.unique_name()).expect("by its name");
        assert!(core::ptr::eq(by_name, *b), "{}", b.unique_name());
        let by_path = tree.find_branch(b.path()).expect("by its path");
        assert!(core::ptr::eq(by_path, *b), "{}", b.path());
    }
    // The first of a name keeps it; the others read by their paths, as
    // uproot's keys are.
    let named = |path: &str| tree.find_branch(path).expect(path).unique_name().to_owned();
    assert_eq!(named("a/fX"), "fX");
    assert_eq!(named("b/fX"), "b/fX");
    assert_eq!(named("c/fX"), "c/fX");
    assert_eq!(named("a/TObject/fUniqueID"), "fUniqueID");
    assert_eq!(named("b/TObject/fUniqueID"), "b/TObject/fUniqueID");
    assert_eq!(named("c/fIn/fIn.fV"), "fIn.fV");
    assert_eq!(tree.find_branch("/b/fN").expect("/b/fN").path(), "b/fN");
    // A name is the first found among a branch's sub-branches before
    // theirs, top level first, as uproot finds it.
    assert_eq!(tree.find_branch("fX").expect("fX").path(), "a/fX");
    assert!(tree.to_string().contains("b/fV"), "{tree}");
    assert!(tree.find_branch("b/nothing").is_none());
}

#[test]
fn twins_read_their_own_values() {
    let tree = tree();
    assert_eq!(ints(&tree, "fX"), [0, 1, 2, 3]);
    assert_eq!(ints(&tree, "b/fX"), [100, 101, 102, 103]);
    assert_eq!(ints(&tree, "c/fX"), [0, -1, -2, -3]);
    assert_eq!(ints(&tree, "b/fN"), [3, 2, 1, 0]);
    let ids =
        |name: &str| -> Vec<u32> { tree.column::<u32>(name).expect(name).read(..).expect(name) };
    assert_eq!(ids("fUniqueID"), [10, 11, 12, 13]);
    assert_eq!(ids("b/TObject/fUniqueID"), [20, 21, 22, 23]);
    assert_eq!(ids("c/TObject/fUniqueID"), [0; 4]);
    // Each array is counted by its own sibling `fN`, not the first `fN`.
    assert_eq!(
        floats(&tree, "fV"),
        [vec![], vec![1.0], vec![2.0, 2.5], vec![3.0, 3.5, 4.0]]
    );
    assert_eq!(
        floats(&tree, "b/fV"),
        [
            vec![100.0, 100.5, 101.0],
            vec![101.0, 101.5],
            vec![102.0],
            vec![]
        ]
    );
    assert_eq!(
        floats(&tree, "c/fIn/fIn.fV"),
        [vec![200.0], vec![201.0], vec![202.0], vec![203.0]]
    );
}

#[test]
fn twins_read_through_rows_readers_and_objects() {
    let tree = tree();
    let rows: Vec<(i32, Vec<f32>)> = tree
        .rows_of::<(i32, Vec<f32>)>(["b/fX", "b/fV"])
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    assert_eq!(rows[0], (100, vec![100.0, 100.5, 101.0]));
    assert_eq!(rows[3], (103, vec![]));
    let reader = tree
        .reader()
        .projection(["b/fX", "c/fX"])
        .build()
        .expect("reader");
    assert_eq!(reader.columns(), ["b/fX", "c/fX"]);
    // Every branch is a column of a reader of them all.
    let every = tree.reader().build().expect("reader");
    assert!(every.columns().iter().any(|c| c == "b/TObject/fBits"));
    // The parent of twins reads whole, each with its own members.
    let b: Vec<Value> = tree.column::<Value>("b").expect("b").read(..).expect("b");
    let first = b[0].as_object().expect("an object");
    assert_eq!(first.get("fX").and_then(Value::as_i64), Some(100));
    let c: Vec<Value> = tree.column::<Value>("c").expect("c").read(..).expect("c");
    let inner = c[2]
        .as_object()
        .and_then(|o| o.get("fIn"))
        .and_then(Value::as_object);
    assert_eq!(
        inner.and_then(|o| o.get("fX")).and_then(Value::as_i64),
        Some(202)
    );
}
