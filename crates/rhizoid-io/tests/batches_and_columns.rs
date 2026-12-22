//! Reading columns in batches, chains of trees, writing columns typed when
//! the program runs, and removing a directory: what the batches hold, what
//! a writer refuses, and what space is freed.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::{Column, FieldType, Record, Scalar, Scalars};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::Named;
use rhizoid_io::read::{BatchSize, EntrySelection};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    Chain, ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions,
};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    label: String,
}

fn events(n: i32) -> Vec<Event> {
    (0..n)
        .map(|i| Event {
            run: i,
            label: format!("e{i}"),
        })
        .collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "rhizoid-batches-and-columns-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// A tree of `events(n)`, in clusters of `cluster` entries.
fn write_tree(path: &Path, n: i32, cluster: u64) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Event>("Events", TreeOptions::new().cluster_entries(cluster))
        .expect("write");
    t.extend(events(n)).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
}

/// Batches are planned from the clusters, the selection and the offset:
/// as many as the reader says, and none of no entry.
#[test]
fn readers_plan_the_batches_they_say() {
    let file = File::open(data("uproot_trees.root"), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    assert_eq!(tree.clusters(), [0..600, 600..1000, 1000..1001]);

    // One batch a cluster.
    let reader = tree.reader().projection(["f32"]).build().expect("reader");
    assert_eq!(reader.size_hint(), (3, Some(3)));
    assert_eq!(reader.len(), 3);
    let sizes: Vec<usize> = reader.map(|b| b.expect("batch").len()).collect();
    assert_eq!(sizes, [600, 400, 1]);

    // Entries that end where a cluster does are one batch, and no empty
    // one of the next cluster.
    let reader = tree
        .reader()
        .projection(["f32"])
        .selection(0..600)
        .build()
        .expect("reader");
    assert_eq!(reader.size_hint(), (1, Some(1)));
    let sizes: Vec<usize> = reader.map(|b| b.expect("batch").len()).collect();
    assert_eq!(sizes, [600]);

    // An offset longer than the first run goes on into the next.
    let reader = tree
        .reader()
        .projection(["f32"])
        .selection(EntrySelection::from_ranges([5..10, 20..30]))
        .offset(7)
        .batch_size(BatchSize::entries(100))
        .build()
        .expect("reader");
    let runs: Vec<Vec<std::ops::Range<u64>>> = reader
        .map(|b| b.expect("batch").entry_ranges().to_vec())
        .collect();
    assert_eq!(runs, [core::slice::from_ref(&(22..30))]);
}

/// A name that is not there, and no pattern, is told with the one there is
/// that it is closest to.
#[test]
fn unknown_columns_are_told_with_the_closest() {
    let file = File::open(data("uproot_trees.root"), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    let e = tree
        .reader()
        .projection(["f3"])
        .build()
        .expect_err("unknown");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert!(e.to_string().contains("did you mean `f32`?"), "{e}");
}

/// A chain's reader says its columns, in the order asked for; a pattern
/// under a file, which cannot be listed, is an I/O error, not a pattern
/// that matches nothing.
#[test]
fn chains_say_their_columns_and_what_cannot_be_listed() {
    let dir = Dir::new("chain");
    let paths = [dir.0.join("a.root"), dir.0.join("b.root")];
    for path in &paths {
        write_tree(path, 5, 2);
    }
    let chain = Chain::open(&paths, "Events", ReadOptions::new()).expect("chain");
    let reader = chain
        .reader()
        .projection(["label", "run"])
        .build()
        .expect("reader");
    assert_eq!(reader.columns(), ["label", "run"]);
    let entries: usize = reader.map(|b| b.expect("batch").len()).sum();
    assert_eq!(entries, 10);

    let e = Chain::glob(paths[0].join("*.root"), "Events", ReadOptions::new())
        .expect_err("a file is no directory");
    assert_eq!(e.kind(), ErrorKind::Io, "{e}");
}

/// A file created where there is a longer one is as long as one created
/// where there is none.
#[test]
fn a_file_created_over_another_is_cut_to_its_own_length() {
    // One name in two directories: the name is written in the file.
    let (one, two) = (Dir::new("create-fresh"), Dir::new("create-reused"));
    let (fresh, reused) = (one.0.join("n.root"), two.0.join("n.root"));
    std::fs::write(&reused, vec![7_u8; 100_000]).expect("junk");
    for path in [&fresh, &reused] {
        let f = FileWriter::create(path, WriteOptions::new()).expect("write");
        f.put("n", &Named::new("n", "title")).expect("write");
        f.finish().expect("write");
    }
    let len = |p: &Path| std::fs::metadata(p).expect("stat").len();
    assert!(len(&fresh) < 100_000);
    assert_eq!(len(&reused), len(&fresh));
    let file = File::open(&reused, ReadOptions::new()).expect("open");
    assert_eq!(file.get::<Named>("n").expect("n").title(), "title");
}

/// Columns of nested types are taken when they hold what the fields do,
/// and refused when they hold other lengths, members or alternatives.
#[test]
fn column_writers_take_only_what_the_fields_hold() {
    let dir = Dir::new("holds");
    let fields = nested_fields();
    let good = nested_columns();
    let bad = other_columns();

    let f = FileWriter::create(dir.0.join("f.root"), WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple_columns("nt", &fields, RNTupleOptions::new())
        .expect("write");
    for (at, column) in &bad {
        let mut columns: Vec<&Column> = good.iter().collect();
        columns[*at] = column;
        let e = nt.write_columns(&columns).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::TypeMismatch, "{at}: {e}");
    }
    assert!(nt.is_empty());
    let columns: Vec<&Column> = good.iter().collect();
    nt.write_columns(&columns).expect("taken");
    assert_eq!((nt.len(), nt.is_empty()), (1, false));
    nt.finish().expect("write");
    f.finish().expect("write");
}

/// Fields of nested types: an array of strings, a vector of bitsets, a
/// vector of arrays, a record and a variant.
fn nested_fields() -> [(&'static str, FieldType); 5] {
    let scalar = FieldType::Scalar;
    [
        (
            "names",
            FieldType::Array {
                len: 2,
                item: Box::new(FieldType::String),
            },
        ),
        ("bits", FieldType::Vec(Box::new(FieldType::Bitset(4)))),
        (
            "pts",
            FieldType::Vec(Box::new(FieldType::Array {
                len: 3,
                item: Box::new(scalar(Scalar::F32)),
            })),
        ),
        (
            "rec",
            FieldType::Record(
                Record::new("R")
                    .member("x", scalar(Scalar::I32))
                    .member("y", scalar(Scalar::F32)),
            ),
        ),
        (
            "var",
            FieldType::Variant(vec![scalar(Scalar::I32), scalar(Scalar::F32)]),
        ),
    ]
}

/// One entry of each of [`nested_fields`], as they hold it.
fn nested_columns() -> [Column; 5] {
    [
        Column::Array {
            len: 2,
            items: Box::new(Column::Strings(["a", "b"].into())),
        },
        Column::Jagged {
            offsets: vec![0, 4],
            values: Scalars::Bool(vec![true, false, true, false]),
        },
        Column::Jagged {
            offsets: vec![0, 3],
            values: Scalars::F32(vec![1.0, 2.0, 3.0]),
        },
        Column::Struct {
            name: "R".into(),
            len: 1,
            fields: vec![
                ("x".into(), Column::Values(Scalars::I32(vec![1]))),
                ("y".into(), Column::Values(Scalars::F32(vec![2.0]))),
            ],
        },
        Column::Union {
            tags: vec![1],
            alternatives: vec![
                Column::Values(Scalars::I32(vec![5])),
                Column::Values(Scalars::F32(Vec::new())),
            ],
        },
    ]
}

/// Columns that hold other lengths, members or alternatives than the
/// field at their index in [`nested_fields`].
fn other_columns() -> [(usize, Column); 6] {
    [
        // Arrays of one string, not two.
        (
            0,
            Column::Array {
                len: 1,
                items: Box::new(Column::Strings(["a"].into())),
            },
        ),
        // Three bits, not four.
        (
            1,
            Column::Jagged {
                offsets: vec![0, 3],
                values: Scalars::Bool(vec![true, false, true]),
            },
        ),
        // Two numbers, not three.
        (
            2,
            Column::Jagged {
                offsets: vec![0, 2],
                values: Scalars::F32(vec![1.0, 2.0]),
            },
        ),
        // A member fewer.
        (
            3,
            Column::Struct {
                name: "R".into(),
                len: 1,
                fields: vec![("x".into(), Column::Values(Scalars::I32(vec![1])))],
            },
        ),
        // A member of the right name and another type.
        (
            3,
            Column::Struct {
                name: "R".into(),
                len: 1,
                fields: vec![
                    ("x".into(), Column::Values(Scalars::F32(vec![1.0]))),
                    ("y".into(), Column::Values(Scalars::F32(vec![2.0]))),
                ],
            },
        ),
        // An alternative fewer.
        (
            4,
            Column::Union {
                tags: vec![1],
                alternatives: vec![Column::Values(Scalars::I32(vec![5]))],
            },
        ),
    ]
}

/// Removing a directory frees the baskets of the trees in it, not only
/// their keys.
#[test]
fn a_removed_directory_frees_the_baskets_of_its_trees() {
    let dir = Dir::new("remove");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    {
        let d = f.mkdir("d").expect("write");
        let small = TreeOptions::new().cluster_entries(50).basket_bytes(256);
        let mut t = d.tree::<Event>("t", small).expect("write");
        t.extend(events(1000)).expect("write");
        t.finish().expect("write");
    }
    f.put("kept", &Named::new("kept", "stays")).expect("write");
    f.finish().expect("write");
    let before = File::open(&path, ReadOptions::new())
        .expect("open")
        .check()
        .expect("check");
    assert!(before.is_ok(), "{before:?}");

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.remove("d").expect("update");
    f.finish().expect("update");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.contains("d") && !file.contains("d/t"));
    assert_eq!(file.get::<Named>("kept").expect("kept").title(), "stays");
    let after = file.check().expect("check");
    assert!(after.is_ok(), "{after:?}");
    // Twenty clusters of two branches: forty baskets at least, gone with
    // the directory's few keys; the update writes a few records of its own.
    assert!(after.records + 30 < before.records, "{before:?} {after:?}");
}

/// Rows read in parallel from a chain leave out the fields its trees do
/// not have, wherever they are in the row.
#[cfg(feature = "rayon")]
#[test]
fn parallel_rows_leave_out_the_fields_not_there() {
    use rayon::iter::ParallelIterator;
    #[derive(Root, Debug, PartialEq)]
    struct Read {
        #[root(default)]
        missing: Vec<f64>,
        run: i32,
    }
    let dir = Dir::new("par");
    let paths = [dir.0.join("a.root"), dir.0.join("b.root")];
    for path in &paths {
        write_tree(path, 3, 2);
    }
    let chain = Chain::open(&paths, "Events", ReadOptions::new()).expect("chain");
    let mut rows: Vec<Read> = chain
        .reader()
        .par_rows::<Read>()
        .expect("rows")
        .map(|r| r.expect("a row"))
        .collect();
    rows.sort_by_key(|r| r.run);
    let runs: Vec<i32> = rows.iter().map(|r| r.run).collect();
    assert_eq!(runs, [0, 0, 1, 1, 2, 2]);
    assert!(rows.iter().all(|r| r.missing.is_empty()));
}
