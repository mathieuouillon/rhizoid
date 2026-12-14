//! A `std::tuple` as ROOT on Linux writes it: libstdc++ lays it out
//! backwards, so ROOT lists its members last first (`_2`, `_1`, `_0`), in
//! an object and in the branches it is split into. They are read by name.
//! The fixture is `root_tuples.root` (`tests/cross/root_tuples.C`).

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::{File, ReadOptions, Root};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "TupHolder", version = 1)]
struct TupHolder {
    t: (i32, f64, i16),
    v: Vec<(i32, f64, i16)>,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Entry {
    s: TupHolder,
    w: TupHolder,
}

/// What `root_tuples.C` fills entry `k` of the tree with.
fn entry(k: i16) -> TupHolder {
    TupHolder {
        t: (i32::from(k), 1.5 * f64::from(k), -k),
        v: (0..k)
            .map(|i| (i32::from(k + i), 0.25 * f64::from(i), i))
            .collect(),
    }
}

#[test]
fn tuples_in_an_object_are_read_by_name() {
    let file = File::open(data("root_tuples.root"), ReadOptions::new()).expect("file");
    let h: TupHolder = file.get("h").expect("h");
    let want = TupHolder {
        t: (7, 2.5, -3),
        v: (0..3)
            .map(|i: i16| (10 + i32::from(i), 0.5 * f64::from(i), 100 + i))
            .collect(),
    };
    assert_eq!(h, want);
}

#[test]
fn tuples_in_a_tree_are_read_by_name() {
    let file = File::open(data("root_tuples.root"), ReadOptions::new()).expect("file");
    let tree = file.tree("t").expect("tree");
    let rows: Vec<Entry> = tree
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    let want: Vec<Entry> = (0..3)
        .map(|k| Entry {
            s: entry(k),
            w: entry(k),
        })
        .collect();
    assert_eq!(rows, want);
}
