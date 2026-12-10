//! Rows of nested types in an `RNTuple`: optional values, maps, sets,
//! tuples, variants and collections of them, inside each other. Whatever
//! the rows and the sizes of clusters and pages, they read back as written.
#![no_main]

use std::collections::{BTreeMap, BTreeSet, HashMap};

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rhizoid_fuzz::Shared;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root, Arbitrary, Clone, Debug, Default, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    id: i32,
    cells: [u16; 3],
    ids: Vec<i64>,
    #[root(std_string)]
    label: String,
}

#[derive(Root, Arbitrary, Clone, Debug, PartialEq)]
enum Seed {
    Count(i32),
    Label(String),
    Bytes(Vec<u8>),
    Flag(Option<bool>),
    Hit(Hit),
    Pair((i16, String)),
}

#[derive(Root, Arbitrary, Clone, Debug, PartialEq)]
struct Nested {
    run: i32,
    names: Vec<String>,
    maybe: Option<i64>,
    deep: Option<Vec<Option<Hit>>>,
    by_id: BTreeMap<i16, String>,
    seeds: HashMap<u8, Seed>,
    set: BTreeSet<u32>,
    pairs: Vec<(u8, String)>,
    triple: (bool, Vec<i8>, Option<String>),
    lists: Vec<Vec<String>>,
    grid: Vec<[i16; 2]>,
    seed: Seed,
    all: Vec<Seed>,
    hit: Hit,
}

#[derive(Arbitrary, Debug)]
struct Input {
    rows: Vec<Nested>,
    cluster_bytes: u16,
    page_bytes: u8,
    /// Where the rows are cut in two, the second half written by an update.
    cut: u8,
}

fn write(file: &rhizoid_io::FileWriter, rows: &[Nested], options: RNTupleOptions) {
    let mut nt = file.rntuple::<Nested>("nested", options).expect("rntuple");
    nt.extend(rows).expect("fill");
    nt.finish().expect("finish");
}

fuzz_target!(|input: Input| {
    let rows: Vec<Nested> = input.rows.into_iter().take(48).collect();
    let options = || {
        RNTupleOptions::new()
            .cluster_bytes(usize::from(input.cluster_bytes) + 64)
            .page_bytes(usize::from(input.page_bytes) + 16)
    };
    let sink = Shared::default();
    let file = FileWriter::to_sink(
        Box::new(sink.clone()),
        "fuzz.root",
        WriteOptions::default().reproducible(true),
    )
    .expect("create");
    write(&file, &rows, options());
    file.finish().expect("close");

    let file = File::from_source(sink.bytes(), ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("nested").expect("rntuple");
    let back: Vec<Nested> = nt
        .rows::<Nested>()
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(back, rows);
    // A part of them, from anywhere: offsets and variant indices are
    // counted from the start of each cluster.
    let cut = usize::from(input.cut) % (rows.len() + 1);
    let tail: Vec<Nested> = nt
        .reader()
        .selection(cut as u64..rows.len() as u64)
        .rows::<Nested>()
        .expect("rows")
        .map(|r| r.expect("row"))
        .collect();
    assert_eq!(tail, rows[cut..]);
});
