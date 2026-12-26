//! `TTree` reading end to end, against a tree uproot wrote
//! (`tests/cross/uproot_trees.py`), and (optionally) against uproot itself.
#![expect(
    clippy::float_cmp,
    reason = "the values written are exact binary fractions"
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rhizoid_io::columnar::{Column, FieldType, JaggedVec};
use rhizoid_io::{ErrorKind, File, ReadOptions, Value};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root")
}

/// The chunks the generator wrote; jagged values restart in each.
const CHUNKS: [(u64, u64); 3] = [(0, 600), (600, 1000), (1000, 1001)];

fn entries() -> impl Iterator<Item = u64> {
    0..1001
}

/// `jet_pt` as the generator builds it: `i % 4` values per entry, counting
/// by 0.5 from the start of the entry's chunk.
fn jet_pt() -> Vec<Vec<f32>> {
    let mut out = Vec::new();
    for (lo, hi) in CHUNKS {
        let mut k = 0_u16;
        for i in lo..hi {
            let n = i % 4;
            out.push(
                (0..n)
                    .map(|_| {
                        k += 1;
                        f32::from(k - 1) * 0.5
                    })
                    .collect(),
            );
        }
    }
    out
}

#[test]
fn reads_every_leaf_type() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    assert_eq!(
        (tree.name(), tree.title(), tree.len()),
        ("events", "test events", 1001)
    );
    assert_eq!(tree.clusters(), [0..600, 600..1000, 1000..1001]);
    assert_eq!(tree.branches().len(), 16);

    let ints = |f: fn(u64) -> i64| entries().map(f).collect::<Vec<_>>();
    let as_i64 = |v: Vec<i32>| v.into_iter().map(i64::from).collect::<Vec<_>>();
    assert_eq!(
        tree.column::<bool>("b").expect("b").read(..).expect("read"),
        entries().map(|i| i % 2 == 0).collect::<Vec<_>>()
    );
    assert_eq!(
        tree.column::<i8>("i8")
            .expect("i8")
            .read(..)
            .expect("read")
            .into_iter()
            .map(i64::from)
            .collect::<Vec<_>>(),
        ints(|i| i64::try_from(i % 100).expect("small") - 50)
    );
    assert_eq!(
        tree.column::<u8>("u8")
            .expect("u8")
            .read(..)
            .expect("read")
            .into_iter()
            .map(u64::from)
            .collect::<Vec<_>>(),
        entries().map(|i| i % 200).collect::<Vec<_>>()
    );
    assert_eq!(
        as_i64(
            tree.column::<i32>("i32")
                .expect("i32")
                .read(..)
                .expect("read")
        ),
        ints(|i| i64::try_from(i).expect("small") * 1000 - 77)
    );
    assert_eq!(
        tree.column::<i64>("i64")
            .expect("i64")
            .read(..)
            .expect("read"),
        ints(|i| i64::try_from(i).expect("small") * 1_000_000_000_000 - 5)
    );
    assert_eq!(
        tree.column::<u64>("u64")
            .expect("u64")
            .read(..)
            .expect("read"),
        entries()
            .map(|i| i * 10_000_000_000_000)
            .collect::<Vec<_>>()
    );
    let f32s = tree
        .column::<f32>("f32")
        .expect("f32")
        .read(..)
        .expect("read");
    assert!(
        f32s.iter()
            .zip(entries())
            .all(|(&v, i)| f64::from(v) == f64::from(u32::try_from(i).expect("small")) * 0.25)
    );
    let xyz = tree
        .column::<[f32; 3]>("xyz")
        .expect("xyz")
        .read(..)
        .expect("read");
    assert_eq!(xyz[7], [7.0, 14.0, 21.0]);
    assert_eq!(xyz.len(), 1001);
}

#[test]
fn reads_jagged_branches() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    let jets = tree
        .column::<Vec<f32>>("jet_pt")
        .expect("jets")
        .read(..)
        .expect("read");
    assert_eq!(
        jets.iter().map(<[f32]>::to_vec).collect::<Vec<_>>(),
        jet_pt()
    );
    let counts = tree
        .column::<i32>("njet_pt")
        .expect("counts")
        .read(..)
        .expect("read");
    assert!(
        jets.iter()
            .zip(&counts)
            .all(|(j, &n)| usize::try_from(n).ok() == Some(j.len()))
    );
    let q = tree
        .column::<Vec<i32>>("jet_q")
        .expect("q")
        .read(598..602)
        .expect("read");
    assert_eq!(
        q.iter().map(<[i32]>::to_vec).collect::<Vec<_>>(),
        [vec![-895, -896], vec![-897, -898, -899], vec![], vec![0]]
    );
}

/// `Vec<T>` is what an entry holds, of a column as of a row.
#[test]
fn a_column_of_lists_is_what_the_rows_hold() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    let rows: Vec<Vec<f32>> = tree
        .rows_of::<(Vec<f32>,)>(["jet_pt"])
        .expect("rows")
        .map(|row| row.expect("row").0)
        .collect();
    let column = tree.column::<Vec<f32>>("jet_pt").expect("column").read(..);
    let column: JaggedVec<f32> = column.expect("read");
    assert_eq!(rows, jet_pt());
    assert!(column.iter().eq(rows.iter().map(Vec::as_slice)));
    // A wider number holds them too, a narrower or another one does not.
    let wide = tree.column::<Vec<f64>>("jet_pt").expect("column").read(..);
    let rows = rows.iter().flatten().map(|&pt| f64::from(pt));
    assert!(wide.expect("read").values().iter().copied().eq(rows));
    let e = tree.column::<Vec<i32>>("jet_pt").expect_err("floats");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    let wanted = "the column holds Vec<f32>, not Vec<i32> (in column `jet_pt`";
    assert!(e.to_string().starts_with(wanted), "{e}");
}

/// Lists of arrays and of strings, which ROOT wrote (`root_odd.C`).
#[test]
fn lists_of_more_than_numbers_say_what_reads_them() {
    let bytes = include_bytes!("data/root_odd_leaves.root").to_vec();
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let tree = file.tree("counted").expect("tree");
    let branch = tree.find_branch("fi").expect("fi[ni][3]/S");
    assert_eq!(branch.reads_as(), "Vec<i16> (×3)");
    let flat = tree.column::<Vec<i16>>("fi").expect("fi").read(1..4);
    let flat = flat.expect("read");
    assert_eq!(flat.get(0), Some(&[100, 101, 102][..]));
    assert_eq!(flat.get(1), Some(&[200, 201, 202, 210, 211, 212][..]));
    assert_eq!(flat.offsets(), [0, 3, 9, 18]);
    let rows = tree.rows_of::<(Vec<[i16; 3]>,)>(["fi"]).expect("rows");
    let rows: Result<Vec<_>, _> = rows.collect();
    let rows = rows.expect("rows");
    assert_eq!(rows[2].0, [[200, 201, 202], [210, 211, 212]]);

    let bytes = include_bytes!("data/root_odd_objects.root").to_vec();
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let tree = file.tree("stl").expect("tree");
    let e = tree.column::<Vec<f32>>("vs").expect_err("vector<string>");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    let wanted = "the column holds Value (vector<string>), not Vec<f32> (in column `vs`";
    assert!(e.to_string().starts_with(wanted), "{e}");
}

#[test]
fn ranges_across_baskets_match_full_reads() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    let all = tree.read("jet_pt", ..).expect("all");
    let full = tree
        .column::<Vec<f32>>("jet_pt")
        .expect("b")
        .read(..)
        .expect("read");
    for (lo, hi) in [
        (0, 0),
        (0, 1),
        (590, 610),
        (599, 1001),
        (1000, 1001),
        (1001, 1001),
    ] {
        let part = tree
            .column::<Vec<f32>>("jet_pt")
            .expect("b")
            .read(lo..hi)
            .expect("part");
        let lo_u = usize::try_from(lo).expect("small");
        assert_eq!(part.len(), usize::try_from(hi - lo).expect("small"));
        for (k, e) in part.iter().enumerate() {
            assert_eq!(Some(e), full.get(lo_u + k), "entry {}", lo_u + k);
        }
        let xyz = tree
            .column::<[f32; 3]>("xyz")
            .expect("xyz")
            .read(lo..hi)
            .expect("xyz");
        assert!(
            xyz.iter()
                .enumerate()
                .all(|(k, v)| v[0] == f32::from(u16::try_from(lo_u + k).expect("small")))
        );
    }
    let inclusive = tree
        .column::<[f32; 3]>("xyz")
        .expect("xyz")
        .read(599..=600)
        .expect("xyz");
    assert_eq!(
        inclusive,
        [[599.0, 1198.0, 1797.0], [600.0, 1200.0, 1800.0]]
    );
    assert_eq!(all.len(), 1001);
    assert!(matches!(all, Column::Jagged { .. }));
}

#[test]
fn reads_fetch_only_the_baskets_they_need() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    tree.read("f64", 10..20).expect("read");
    let s = tree.read_stats();
    assert_eq!((s.requests, s.baskets), (1, 1));
    tree.read("f64", 590..610).expect("read");
    assert_eq!(tree.read_stats().baskets, 3);
    assert!(tree.read_stats().bytes_decompressed >= tree.read_stats().bytes_read);
}

#[test]
fn wrong_types_names_and_ranges_are_errors() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    let e = tree.column::<i32>("f32").expect_err("type");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert!(e.to_string().contains("holds f32, not i32"), "{e}");
    assert_eq!(
        tree.column::<f32>("jet_pt").expect_err("jagged").kind(),
        ErrorKind::TypeMismatch
    );
    assert_eq!(
        tree.column::<[f32; 2]>("xyz").expect_err("len").kind(),
        ErrorKind::TypeMismatch
    );
    assert_eq!(
        tree.column::<f32>("nope").expect_err("absent").kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        tree.read("f32", 1000..1002).expect_err("range").kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        file.tree("nope").expect_err("no tree").kind(),
        ErrorKind::NotFound
    );

    let branch = tree.find_branch("jet_pt").expect("branch");
    assert_eq!(branch.field_type().expect("i"), FieldType::of::<Vec<f32>>());
    assert_eq!(branch.leaves()[0].count_leaf(), Some("njet_pt"));
    assert!(tree.find_branch("njet_pt").expect("counter").leaves()[0].is_counter());
}

#[test]
fn empty_trees_read_as_empty() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("empty").expect("tree");
    assert_eq!(tree.len(), 0);
    assert_eq!(tree.clusters(), []);
    assert_eq!(
        tree.column::<f64>("x").expect("x").read(..).expect("read"),
        Vec::<f64>::new()
    );
}

/// `KEY FIELD VALUES...` lines, keyed by `(branch, field)`.
fn uproot_tree(python: &str, file: &Path, tree: &str) -> HashMap<(String, String), Vec<String>> {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/uproot_dump_tree.py");
    let out = std::process::Command::new(python)
        .arg(script)
        .arg(file)
        .arg(tree)
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "uproot failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split(' ');
            let key = (it.next()?.to_owned(), it.next()?.to_owned());
            Some((key, it.map(str::to_owned).collect()))
        })
        .collect()
}

/// Whether our value equals uproot's Python literal: integers exactly,
/// floats numerically, booleans by name.
fn same(ours: &Value, theirs: &str) -> bool {
    match ours {
        Value::Bool(b) => theirs == if *b { "True" } else { "False" },
        Value::F32(_) | Value::F64(_) => theirs.parse::<f64>().ok() == ours.as_f64(),
        Value::U64(u) => theirs.parse::<u64>().ok() == Some(*u),
        v => theirs.parse::<i64>().ok() == v.as_i64(),
    }
}

#[test]
fn uproot_cross_check_trees() {
    let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") else {
        return;
    };
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    let theirs = uproot_tree(&python, &fixture(), "events");
    for b in tree.branches() {
        let name = b.name();
        let col = tree.read(name, ..).expect("read");
        let (values, counts) = match &col {
            Column::Values(a) | Column::Fixed { values: a, .. } => (a, None),
            Column::Jagged { offsets, values } => (
                values,
                Some(
                    offsets
                        .windows(2)
                        .map(|w| (w[1] - w[0]).to_string())
                        .collect::<Vec<_>>(),
                ),
            ),
            other => unreachable!("unexpected column {other:?}"),
        };
        if let Some(c) = counts {
            assert_eq!(
                &c,
                &theirs[&(name.to_owned(), "counts".to_owned())],
                "{name} counts"
            );
        }
        let expected = &theirs[&(name.to_owned(), "values".to_owned())];
        assert_eq!(values.len(), expected.len(), "{name}");
        for (i, t) in expected.iter().enumerate() {
            let v = values.get(i).expect("value");
            assert!(same(&v, t), "{name}[{i}]: ours {v}, uproot {t}");
        }
    }
}

#[path = "support/small_stack.rs"]
mod small_stack;

mod corrupted {
    use super::small_stack::{self, on_small_stack};
    use super::*;
    use proptest::prelude::*;

    /// The fixture, `flips` xored in (each `| 1`, so none is a no-op).
    fn corrupted(flips: &[(usize, u8)]) -> Vec<u8> {
        let mut bytes = std::fs::read(fixture()).expect("fixture");
        for &(at, v) in flips {
            if let Some(b) = bytes.get_mut(at) {
                *b ^= v | 1;
            }
        }
        bytes
    }

    /// What reading each branch gave.
    type Reads = Vec<(String, Result<(), rhizoid_io::Error>)>;

    /// Opens the tree, then reads every branch, as a user would, on a small
    /// stack: why the tree did not open, or what each read gave.
    fn read_all(flips: &[(usize, u8)]) -> Result<Reads, rhizoid_io::Error> {
        let bytes = corrupted(flips);
        on_small_stack(format!("corrupted tree, flips {flips:x?}"), move || {
            let tree = File::from_source(bytes, small_stack::options())?.tree("events")?;
            let names: Vec<String> = tree
                .branches()
                .iter()
                .map(|b| b.name().to_owned())
                .collect();
            Ok(names
                .into_iter()
                .map(|name| {
                    let read = tree.read(&name, ..).map(drop);
                    (name, read)
                })
                .collect())
        })
    }

    /// The first branch's byte count, shortened (0x1f1 to 0x188): the
    /// decoder goes on inside the branch and reads, in its list of
    /// sub-branches, a reference to an object that contains the list. Building
    /// the branches followed it, round and round, until the stack overflowed.
    /// (`tests/data/fuzz/tree-branch-inside-itself.bin` is this file.)
    #[test]
    fn a_branch_listed_inside_itself_is_an_error() {
        let e = read_all(&[(0x16af, 0x78)]).expect_err("an error");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
        assert_eq!(
            e.to_string(),
            "branch `b` is listed twice, or inside itself, among the tree's branches: \
             the file is damaged (in column `events/b`, in key `events`)"
        );
    }

    /// The fixture reads whole on the small stack the cases run on.
    #[test]
    fn the_fixture_reads_on_a_small_stack() {
        let reads = read_all(&[]).expect("the tree opens");
        assert!(!reads.is_empty());
        for (name, read) in reads {
            assert!(read.is_ok(), "{name}: {read:?}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        /// Flipped bytes in baskets and tree metadata give errors, never
        /// panics, overflows or runaway allocations.
        #[test]
        fn reading_corrupted_trees_never_panics(
            flips in proptest::collection::vec((0x100_usize..0xb000, any::<u8>()), 1..8),
        ) {
            let _ = read_all(&flips);
        }
    }
}

#[expect(clippy::single_range_in_vec_init, reason = "batches of one run")]
mod reader {
    use super::*;
    use rhizoid_io::read::{BatchSize, EntrySelection};

    #[test]
    fn batches_follow_clusters_projection_and_selection() {
        let file = File::open(fixture(), ReadOptions::new()).expect("open");
        let tree = file.tree("events").expect("tree");
        let reader = tree.reader().projection(["f32", "jet_pt"]);
        assert_eq!(reader.columns(), ["f32", "jet_pt"]);
        let batches: Vec<_> = reader
            .build()
            .expect("reader")
            .collect::<rhizoid_io::Result<_>>()
            .expect("read");
        assert_eq!(batches.len(), 3, "one batch per cluster");
        assert_eq!(batches[1].entry_ranges(), [600..1000]);
        let all = tree
            .column::<Vec<f32>>("jet_pt")
            .expect("b")
            .read(..)
            .expect("read");
        let mut k = 0;
        for b in &batches {
            for e in b.get::<Vec<f32>>("jet_pt").expect("col").iter() {
                assert_eq!(Some(e), all.get(k));
                k += 1;
            }
        }
        assert_eq!(k, 1001);

        // A sparse selection, with offset, limit and a batch size.
        let sel = EntrySelection::from_ranges([5..10, 700..705, 1000..1001]);
        let batches: Vec<_> = tree
            .reader()
            .projection("i32")
            .selection(&sel)
            .offset(2)
            .limit(7)
            .batch_size(BatchSize::entries(4))
            .build()
            .expect("reader")
            .collect::<rhizoid_io::Result<_>>()
            .expect("read");
        let ranges: Vec<_> = batches.iter().map(|b| b.entry_ranges().to_vec()).collect();
        assert_eq!(ranges, [vec![7..10, 700..701], vec![701..704]]);
        let i32s = batches[0].get::<i32>("i32").expect("i32");
        assert_eq!(i32s, [6923, 7923, 8923, 699_923]);
        assert_eq!(
            tree.reader()
                .selection(990..1002)
                .build()
                .expect_err("beyond")
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            tree.reader()
                .projection(["nope"])
                // The first step that failed is the one reported.
                .selection(990..1002)
                .build()
                .expect_err("absent")
                .kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn sparse_selections_skip_baskets() {
        let file = File::open(fixture(), ReadOptions::new()).expect("open");
        let tree = file.tree("events").expect("tree");
        let picked = tree
            .column::<f64>("f64")
            .expect("b")
            .read(EntrySelection::from_entry_list(&[3, 1000]))
            .expect("read");
        assert_eq!(picked, [0.003, 1.0]);
        let s = tree.read_stats();
        assert_eq!(
            (s.requests, s.baskets),
            (1, 2),
            "the middle basket is not fetched"
        );
    }

    #[cfg(feature = "rayon")]
    #[test]
    fn parallel_batches_equal_sequential_ones() {
        use rayon::prelude::*;
        let file = File::open(fixture(), ReadOptions::new()).expect("open");
        let tree = file.tree("events").expect("tree");
        let seq: Vec<_> = tree
            .reader()
            .build()
            .expect("reader")
            .collect::<rhizoid_io::Result<_>>()
            .expect("seq");
        let par: Vec<_> = tree
            .reader()
            .par_batches()
            .expect("reader")
            .collect::<rhizoid_io::Result<_>>()
            .expect("par");
        assert_eq!(seq, par);
        // Clusters are a slice: rayon's parallel iterator comes for free.
        let n: usize = tree
            .clusters()
            .par_iter()
            .map(|c| {
                tree.column::<Vec<f32>>("jet_pt")
                    .and_then(|b| b.read(c.clone()))
                    .map(|j| j.len())
                    .expect("cluster")
            })
            .sum();
        assert_eq!(n, 1001);
        // Rows, in order.
        let names = ["f32", "jet_pt"];
        let seq: Vec<_> = tree
            .rows_of::<(f32, Vec<f32>)>(names)
            .expect("rows")
            .collect::<rhizoid_io::Result<_>>()
            .expect("seq");
        let par: Vec<_> = tree
            .reader()
            .par_rows_of::<(f32, Vec<f32>)>(names)
            .expect("rows")
            .collect::<rhizoid_io::Result<_>>()
            .expect("par");
        assert_eq!(seq, par);
        let wrong = tree.reader().par_rows_of::<(bool,)>(["f32"]);
        assert_eq!(
            wrong.map(drop).expect_err("a float").kind(),
            ErrorKind::TypeMismatch
        );
    }

    #[test]
    fn columns_are_chosen_by_name_and_type() {
        let file = File::open(fixture(), ReadOptions::new()).expect("open");
        let tree = file.tree("events").expect("tree");
        let vectors = || {
            let reader = tree.reader().projection("jet_*");
            reader.retain(|name, ty| name != "jet_id" && matches!(ty, FieldType::Vec(_)))
        };
        assert!(vectors().columns().iter().all(|c| c.starts_with("jet_")));
        assert!(vectors().columns().contains(&"jet_pt".to_owned()));
        let batch = vectors().build().expect("reader").next();
        assert!(
            batch
                .expect("a batch")
                .expect("a batch")
                .column("f32")
                .is_none()
        );
        let none = tree.reader().retain(|_, _| false);
        assert_eq!(none.columns(), &[] as &[String]);
        // A row needs its columns.
        let row = tree.reader().with_row_names::<(f32,)>(&["f32"]);
        let e = row
            .retain(|_, _| false)
            .build()
            .map(drop)
            .expect_err("a row");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
    }
}

/// A branch of whole objects (split level 0, `root_unsplit.C`): a TH1F an
/// entry, whose axes after the first refer to the first's class tag by
/// position in the basket; every entry decodes.
#[test]
#[expect(clippy::cast_precision_loss, reason = "small counts")]
fn whole_objects_per_entry() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unsplit.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let hs = match file.tree("t").expect("tree").read("h", ..).expect("read") {
        Column::Objects(v) => v,
        other => unreachable!("{other:?}"),
    };
    assert_eq!(hs.len(), 6);
    for (i, h) in hs.iter().enumerate() {
        let h = h.as_object().expect("an object");
        assert_eq!(h.class(), "TH1F");
        assert_eq!(
            h.get("fName").and_then(Value::as_str),
            Some(format!("h{i}").as_str())
        );
        for axis in ["fXaxis", "fYaxis", "fZaxis"] {
            let a = h.get(axis).and_then(Value::as_object).expect("axis");
            assert_eq!(a.class(), "TAxis");
        }
        let x = h.get("fXaxis").and_then(Value::as_object).expect("x");
        assert_eq!(x.get("fNbins").and_then(Value::as_i64), Some(4));
        assert_eq!(h.get("fEntries").and_then(Value::as_f64), Some(i as f64));
    }
}

/// Leaf lists ROOT wrote (`root_leaflist.C`): fixed numbers and an array,
/// an array counted by an earlier leaf of the list, a C string; each entry
/// reads as ROOT reads it (`root_leaflist.C(…, 1)`).
#[test]
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    reason = "small numbers"
)]
fn leaf_lists_read_as_root_reads_them() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_leaflist.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let t = file.tree("t").expect("tree");
    let objects = |name: &str| match t.read(name, ..).expect(name) {
        Column::Objects(v) => v,
        other => unreachable!("{other:?}"),
    };
    let get = |v: &Value, m: &str| v.as_object().and_then(|o| o.get(m)).cloned();
    let floats = |v: Option<Value>| -> Vec<f64> {
        let a = v.expect("an array");
        let a = a.as_array().expect("an array");
        (0..a.len())
            .map(|i| a.get(i).and_then(|x| x.as_f64()).expect("a number"))
            .collect()
    };
    let (fixed, counted, text) = (objects("fixed"), objects("counted"), objects("text"));
    assert_eq!((fixed.len(), counted.len(), text.len()), (6, 6, 6));
    for i in 0..6 {
        let f = i as f64;
        let n = i % 4;
        assert_eq!(get(&fixed[i], "e").and_then(|v| v.as_f64()), Some(0.5 * f));
        assert_eq!(
            get(&fixed[i], "run").and_then(|v| v.as_i64()),
            Some(100 + i as i64)
        );
        assert_eq!(floats(get(&fixed[i], "p")), [f, f + 0.25, f + 0.5]);
        assert_eq!(
            get(&counted[i], "n").and_then(|v| v.as_i64()),
            Some(n as i64)
        );
        let x: Vec<f64> = (0..n).map(|k| (10 * i + k) as f64).collect();
        assert_eq!(floats(get(&counted[i], "x")), x);
        assert_eq!(
            get(&text[i], "id").and_then(|v| v.as_i64()),
            Some(-(i as i64))
        );
        assert_eq!(
            get(&text[i], "name").and_then(|v| v.as_str().map(str::to_owned)),
            Some(format!("entry {i}"))
        );
    }
}

/// What ROOT keeps beside a tree's branches: aliases, friends and an
/// index, as `tests/cross/root_extras.C` made them.
#[test]
fn aliases_friends_and_the_index_are_read() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_extras.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");

    let aliases: Vec<(&str, &str)> = tree.aliases().collect();
    assert_eq!(aliases, [("pt2", "pt*pt"), ("heavy", "pt>15")]);
    assert_eq!(tree.alias("heavy"), Some("pt>15"));
    assert_eq!(tree.alias("light"), None);

    let friends: Vec<(&str, &str, Option<&str>)> = tree
        .friends()
        .iter()
        .map(|f| (f.name(), f.tree(), f.file()))
        .collect();
    assert_eq!(
        friends,
        [("calib", "calib", None), ("other", "calib", None)]
    );
    // A friend is a tree of as many entries, read beside this one.
    let calib = file.tree(tree.friends()[0].tree()).expect("the friend");
    assert_eq!(calib.len(), tree.len());

    // The index gives the entry of a run and an event, as the branches do.
    let index = tree.index().expect("an index");
    assert_eq!((index.major_name(), index.minor_name()), ("run", "event"));
    assert_eq!((index.len(), index.is_empty()), (12, false));
    let runs = tree
        .column::<i32>("run")
        .expect("run")
        .read(..)
        .expect("read");
    let events = tree
        .column::<i32>("event")
        .expect("event")
        .read(..)
        .expect("read");
    for (entry, (run, event)) in runs.iter().zip(&events).enumerate() {
        assert_eq!(
            index.entry(i64::from(*run), i64::from(*event)),
            Some(u64::try_from(entry).expect("entry")),
            "run {run}, event {event}"
        );
    }
    assert_eq!(index.entry(2, 99), None);
    assert_eq!(index.entry(9, 0), None);
    let sorted: Vec<(i64, i64)> = index.iter().map(|(k, _)| k).collect();
    assert!(sorted.is_sorted());
    assert_eq!(sorted.first(), Some(&(1, 3)));

    // A tree without them has none.
    assert_eq!(calib.aliases().len(), 0);
    assert!(calib.friends().is_empty() && calib.index().is_none());
}

/// A leaf list whose arrays are counted by a leaf of another branch
/// (`tests/cross/root_outside_count.C`): each entry's length says how long
/// they are, and they read as ROOT reads them.
#[test]
fn leaf_lists_counted_by_another_branch_are_read() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_outside_count.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let counts = tree.column::<i32>("n").expect("n").read(..).expect("read");
    assert_eq!(counts, [0, 1, 2, 3, 4, 0, 1, 2, 3]);
    let hits = tree
        .column::<Value>("hit")
        .expect("hit")
        .read(..)
        .expect("read");
    assert_eq!(hits.len(), 9);
    let floats = |hit: &Value, name: &str| -> Vec<f64> {
        let array = hit
            .as_object()
            .and_then(|o| o.get(name))
            .and_then(Value::as_array)
            .expect("an array");
        array.to_f64_vec()
    };
    for (i, (hit, &n)) in (0_u8..).zip(hits.iter().zip(&counts)) {
        let id = hit
            .as_object()
            .and_then(|o| o.get("id"))
            .and_then(Value::as_i64);
        assert_eq!(id, Some(100 + i64::from(i)));
        let n = u8::try_from(n).expect("small");
        let at = f64::from(i);
        // `x`, then what ROOT filled `y` from: `x` one value on, and the
        // first of `y` after its four.
        let x: Vec<f64> = (0..n).map(|k| at + 0.25 * f64::from(k)).collect();
        let y: Vec<f64> = (1..=n)
            .map(|k| if k < 4 { at + 0.25 * f64::from(k) } else { -at })
            .collect();
        assert_eq!(floats(hit, "x"), x, "entry {i}");
        assert_eq!(floats(hit, "y"), y, "entry {i}");
    }
    // Part of the entries, and in a reader with the counter.
    assert_eq!(tree.read("hit", 3..5).expect("part").len(), 2);
    let batches = tree
        .reader()
        .projection(["n", "hit"])
        .build()
        .expect("reader");
    assert_eq!(batches.map(|b| b.expect("batch").len()).sum::<usize>(), 9);
}

/// Arrays counted by leaves no branch holds alone (`m`, a leaf of a list
/// whose own array is counted from outside), `tests/cross/root_outside_lists.C`:
/// of one such counter, worked out from each entry's length; of two,
/// refused. A counter that is a leaf of a list of its own reads with that
/// list.
#[test]
fn leaf_lists_counted_by_leaves_of_lists_are_read() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_outside_lists.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let column = |name: &str| tree.column::<Value>(name).and_then(|c| c.read(..));
    let len_of = |v: &Value, name: &str| {
        v.as_object()
            .and_then(|o| o.get(name))
            .and_then(Value::as_array)
            .map(|a| a.to_f64_vec().len())
    };
    // `m` is i, so x and y hold i values each.
    let hits = column("hit").expect("hit");
    let lens: Vec<_> = hits.iter().map(|h| len_of(h, "x")).collect();
    assert_eq!(lens, [0, 1, 2, 3, 4].map(Some));
    let e = column("hit2").expect_err("two counters, no lengths");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    // `c` is (i + 2) % 5, from `pair`; a list of one leaf is its array.
    let hits = column("hit3").expect("hit3");
    let lens: Vec<_> = hits
        .iter()
        .map(|h| h.as_array().map(|a| a.to_f64_vec().len()))
        .collect();
    assert_eq!(lens, [2, 3, 4, 0, 1].map(Some));
    let hits = column("hit4").expect("hit4");
    let lens: Vec<_> = hits.iter().map(|h| len_of(h, "z")).collect();
    assert_eq!(lens, [2, 3, 4, 0, 1].map(Some));
}
