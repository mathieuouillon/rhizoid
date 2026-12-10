//! Branches that hold none of their tree's entries: switched off when the
//! tree was copied (`kDoNotProcess`), as in uproot-issue327 or an `LHCb`
//! masterclass `DecayTree`. The fixture, written by ROOT
//! (`tests/cross/root_switched_off.C`): tree `copy`, 5 entries; `v`, a
//! split `TClonesArray` of `TVector3` (entry i holds i of them,
//! (i, j + 0.5, i j)) whose `v.fZ` is off; `both`, a split `Both` (bases
//! `Left` and `Right`, member `fB`) whose base `Left` is off.

use rhizoid_io::columnar::{Column, Jagged};

use rhizoid_io::{Chain, DynObject, ErrorKind, File, ReadOptions, Value};

const FIXTURE: &[u8] = include_bytes!("data/root_switched_off.root");

fn file() -> File {
    File::from_source(FIXTURE.to_vec(), ReadOptions::new()).expect("file")
}

/// A member of an object, its bases' parts searched too.
fn member(v: &Value, name: &str) -> Option<Value> {
    fn find(o: &DynObject, name: &str) -> Option<Value> {
        o.get(name)
            .cloned()
            .or_else(|| o.bases().iter().find_map(|b| find(b, name)))
    }
    find(v.as_object()?, name)
}

fn numbers(items: &[&Value], name: &str) -> Vec<f64> {
    items
        .iter()
        .map(|i| {
            member(i, name)
                .as_ref()
                .and_then(Value::as_f64)
                .expect("a number")
        })
        .collect()
}

/// A collection read whole leaves out the member whose branch holds
/// nothing, and says so once; the others are as ROOT reads them.
#[test]
fn members_of_no_entries_are_left_out_of_collections() {
    let file = file();
    let tree = file.tree("copy").expect("tree");
    assert_eq!(tree.len(), 5);
    let v = tree
        .column::<Value>("v")
        .expect("v")
        .read(..)
        .expect("read");
    assert_eq!(v.len(), 5);
    let items: Vec<&Value> = v
        .iter()
        .flat_map(|e| e.as_list().unwrap_or_default())
        .collect();
    assert_eq!(items.len(), 10);
    assert!(items.iter().all(|i| member(i, "fZ").is_none()));
    let x = [1., 2., 2., 3., 3., 3., 4., 4., 4., 4.];
    assert_eq!(numbers(&items, "fX"), x);
    let y = [0.5, 0.5, 1.5, 0.5, 1.5, 2.5, 0.5, 1.5, 2.5, 3.5];
    assert_eq!(numbers(&items, "fY"), y);
    let said = file.diagnostics();
    let left_out = said
        .iter()
        .filter(|d| {
            d.message()
                .starts_with("`v`: `v.fZ` holds none of the tree's 5 entries")
        })
        .count();
    assert_eq!(left_out, 1, "{said:?}");
}

/// An object read whole leaves out the base whose branches hold nothing;
/// the next base keeps its place (`:_1`).
#[test]
fn bases_of_no_entries_are_left_out_of_objects() {
    let file = file();
    let tree = file.tree("copy").expect("tree");
    let both = tree
        .column::<Value>("both")
        .expect("both")
        .read(..)
        .expect("read");
    let mut i = 0.0;
    for o in &both {
        let object = o.as_object().expect("an object");
        let bases: Vec<&str> = object.bases().iter().map(DynObject::class).collect();
        assert_eq!(bases, ["Right"], "{o:?}");
        assert!(member(o, "fL").is_none(), "{o:?}");
        let r = member(o, "fR").and_then(|v| v.as_f64());
        let b = object.get("fB").and_then(Value::as_f64);
        assert_eq!((r, b), (Some(i * 0.5), Some(i * 10.)));
        i += 1.0;
    }
    assert!((i - 5.0).abs() < f64::EPSILON);
    // As a record, the base read keeps its place among the class's bases.
    let names: Vec<String> = match tree.read("both", ..).expect("both") {
        Column::Struct { fields, .. } => fields.into_iter().map(|(n, _)| n).collect(),
        _ => Vec::new(),
    };
    assert_eq!(names, [":_1", "fB"]);
    let said = file.diagnostics();
    assert!(
        said.iter()
            .any(|d| d.message().starts_with("`both`: `Left` holds none")),
        "{said:?}"
    );
}

/// Alone, such a branch reads an empty selection, and says why any other
/// is refused, whichever way it is read; the tree's columns leave it out.
#[test]
fn branches_of_no_entries_read_only_empty() {
    let file = file();
    let tree = file.tree("copy").expect("tree");
    assert!(tree.read("v.fZ", ..).expect("empty").is_empty());
    let refused = |e: rhizoid_io::Error| {
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
        assert!(
            e.to_string().contains("none of the tree's 5 entries"),
            "{e}"
        );
    };
    refused(tree.read("v.fZ", 0..1).expect_err("entries it has not"));
    // The empty tail of the tree's entries reads, as an empty range does.
    assert!(tree.read("v.fZ", 5..).expect("empty").is_empty());
    assert!(tree.read("v.fZ", 6..).is_err());
    // Read with others, the check at the read itself.
    let read = tree.read_columns::<(Jagged<f64>,)>(["v.fZ"], 0..2);
    refused(read.map(|_| ()).expect_err("refused"));
    // Rows, at the first one read.
    let mut rows = tree.rows_of::<(Vec<f64>,)>(["v.fZ"]).expect("rows");
    let first = rows.next().expect("a row");
    refused(first.map(|_| ()).expect_err("refused"));
    // In a chain, at the file where it is off.
    let dir = Dir::new("chain");
    let path = dir.0.join("copy.root");
    std::fs::write(&path, FIXTURE).expect("file");
    let chain = Chain::open([&path], "copy", ReadOptions::new()).expect("chain");
    let built = chain.reader().projection(["v.fZ"]).build();
    refused(built.map(|_| ()).expect_err("refused"));
    refused(
        tree.reader()
            .projection(["v.fZ"])
            .build()
            .map(|_| ())
            .expect_err("refused"),
    );
    refused(
        tree.reader()
            .projection(["Left"])
            .build()
            .map(|_| ())
            .expect_err("refused"),
    );
    for name in ["v.fZ", "Left", "fL"] {
        let b = tree.find_branch(name).expect("a branch");
        assert!(b.holds_no_entries(), "{name}");
    }
    assert!(!tree.find_branch("v").expect("v").holds_no_entries());
    let names: Vec<&str> = tree.readable_branches().iter().map(|b| b.name()).collect();
    for off in ["v.fZ", "Left", "fL"] {
        assert!(!names.contains(&off), "{names:?}");
    }
    assert!(names.contains(&"v.fX"), "{names:?}");
    let mut read = 0;
    for batch in tree.reader().build().expect("reader") {
        read += batch.expect("batch").len();
    }
    assert_eq!(read, 5);
}

/// Merging such a tree is refused: the copy would hold the branch's
/// entries nowhere.
#[test]
fn trees_with_branches_of_no_entries_are_not_merged() {
    let dir = Dir::new("merge");
    let path = dir.0.join("in.root");
    std::fs::write(&path, FIXTURE).expect("file");
    let to = dir.0.join("out.root");
    let merged = rhizoid_io::merge([&path, &path], &to, rhizoid_io::MergeOptions::new());
    assert_eq!(merged.err().map(|e| e.kind()), Some(ErrorKind::Unsupported));
    assert!(!to.exists());
}

/// A folder of its own, removed after.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rhizoid-switched-off-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}
