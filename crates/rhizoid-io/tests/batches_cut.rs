//! Batches that end inside pages: each is what a read of its entries is, in
//! whatever order, from one reader or several at once.

#![cfg(feature = "derive")]

use std::num::NonZeroU64;

use rhizoid_io::io::Counted;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::read::BatchSize;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root, Clone)]
struct Event {
    run: i32,
    ok: bool,
    pt: Vec<f32>,
    tags: Vec<String>,
    at: [f64; 3],
}

fn event(i: u16) -> Event {
    Event {
        run: i32::from(i) - 500,
        ok: i.is_multiple_of(3),
        pt: (0..i % 5).map(|k| f32::from(k) + f32::from(i)).collect(),
        tags: (0..i % 3).map(|k| format!("t{i}-{k}")).collect(),
        at: [f64::from(i), 0.5, -1.0],
    }
}

#[test]
fn batches_are_what_their_entries_are() {
    let path = std::env::temp_dir().join(format!("rhizoid-cut-{}.root", std::process::id()));
    let out = FileWriter::create(&path, WriteOptions::new()).expect("create");
    // Small clusters and pages, so that batches end in them.
    let options = RNTupleOptions::new().cluster_bytes(9000).page_bytes(700);
    let mut writer = out.rntuple::<Event>("n", options).expect("write");
    writer.extend((0..1000).map(event)).expect("write");
    writer.finish().expect("write");
    out.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let ntuple = file.rntuple("n").expect("ntuple");
    assert!(ntuple.clusters().len() > 2);
    let names = ["run", "ok", "pt", "tags", "at"];
    for size in [1, 7, 64, 333] {
        let size_of = BatchSize::Entries(NonZeroU64::new(size).expect("some"));
        let build = || ntuple.reader().batch_size(size_of).build().expect("reader");
        // Two readers in turn, and a third of every other batch.
        let mut skipping = build().step_by(2);
        let (mut start, mut n) = (0_u64, 0);
        for (a, b) in build().zip(build()) {
            let (a, b) = (a.expect("batch"), b.expect("batch"));
            let end = start + u64::try_from(a.len()).expect("few");
            for name in names {
                let whole = ntuple.read(name, start..end).expect("read");
                assert_eq!(a.column(name), Some(&whole), "{name} {start}..{end}");
                assert_eq!(b.column(name), Some(&whole), "{name} {start}..{end}");
            }
            if n % 2 == 0 {
                let c = skipping.next().expect("another").expect("batch");
                assert_eq!(c.column("tags"), a.column("tags"));
            }
            (start, n) = (end, n + 1);
        }
        assert_eq!(start, 1000);
    }
    std::fs::remove_file(&path).ok();
}

/// Pages that are the same bytes of the file may be of other lengths: what
/// is kept of one is not the other.
#[test]
fn pages_stored_once_are_not_one_another() {
    let file = File::open("tests/data/root_ntuple_merged.root", ReadOptions::new()).expect("open");
    let ntuple = file.rntuple("n").expect("ntuple");
    for size in 1..140 {
        let size_of = BatchSize::Entries(NonZeroU64::new(size).expect("some"));
        let reader = ntuple.reader().batch_size(size_of).build().expect("reader");
        let mut start = 0;
        for batch in reader {
            let batch = batch.expect("batch");
            let end = start + u64::try_from(batch.len()).expect("few");
            for name in ["b", "i"] {
                let whole = ntuple.read(name, start..end).expect("read");
                assert_eq!(batch.column(name), Some(&whole), "{name} {start}..{end}");
            }
            start = end;
        }
        assert_eq!(start, 375);
    }
}

#[derive(Root, Clone)]
struct Point {
    x: f32,
    hits: Vec<f32>,
}

/// Writes `n` points in small pages to a file of its own.
fn points(name: &str, n: u16) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("rhizoid-{name}-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let options = RNTupleOptions::new().cluster_bytes(9000).page_bytes(700);
    let mut w = f.rntuple::<Point>("points", options).expect("write");
    w.extend((0..n).map(|i| Point {
        x: f32::from(i),
        hits: (0..i % 4).map(|k| f32::from(i) + f32::from(k)).collect(),
    }))
    .expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    path
}

/// `f32`s read as `f64`s from inside pages are those of the entries asked.
#[test]
fn floats_read_wider_from_inside_pages() {
    let path = points("wider", 1000);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let ntuple = file.rntuple("points").expect("ntuple");
    for range in [0..1000_u16, 333..777, 1..2, 998..1000] {
        let entries = u64::from(range.start)..u64::from(range.end);
        let x = ntuple
            .column::<f64>("x")
            .expect("x")
            .read(entries)
            .expect("read");
        let wanted: Vec<f64> = range.clone().map(f64::from).collect();
        assert_eq!(x, wanted, "{range:?}");
    }
    std::fs::remove_file(&path).ok();
}

/// A column read as what it does not hold names the `RNTuple`.
#[test]
fn errors_name_the_ntuple() {
    let path = points("names", 10);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let ntuple = file.rntuple("points").expect("ntuple");
    let e = ntuple
        .column::<String>("x")
        .map(drop)
        .expect_err("a mismatch");
    assert!(e.to_string().contains("points"), "{e}");
    std::fs::remove_file(&path).ok();
}

/// Batches that end inside pages read each page once.
#[test]
fn pages_cut_by_batches_are_read_once() {
    let path = points("once", 1000);
    let bytes = std::fs::read(&path).expect("read");
    let read_with = |size: BatchSize| {
        let source = Counted::new(bytes.clone());
        let stats = source.stats_handle();
        let file = File::from_source(source, ReadOptions::new()).expect("open");
        let ntuple = file.rntuple("points").expect("ntuple");
        let before = stats().bytes;
        let mut n = 0;
        for batch in ntuple.reader().batch_size(size).build().expect("reader") {
            n += batch.expect("batch").len();
        }
        assert_eq!(n, 1000);
        stats().bytes - before
    };
    let whole = read_with(BatchSize::Cluster);
    for size in [7, 64, 333] {
        let cut = read_with(BatchSize::Entries(NonZeroU64::new(size).expect("some")));
        assert_eq!(cut, whole, "batches of {size}");
    }
    std::fs::remove_file(&path).ok();
}

#[derive(Root, Clone)]
struct Flat {
    x: f32,
}

/// Part of a page, from inside it, read widened (`f32` as `f64`); and
/// entries picked from a list, none at the start: each what it is.
#[test]
fn parts_of_pages_are_their_entries() {
    let path = std::env::temp_dir().join(format!("rhizoid-parts-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    // 100 values a page.
    let options = RNTupleOptions::new().cluster_bytes(9000).page_bytes(400);
    let mut w = f.rntuple::<Flat>("n", options).expect("write");
    w.extend((0..1000_u16).map(|i| Flat { x: f32::from(i) }))
        .expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let ntuple = file.rntuple("n").expect("ntuple");
    let wide = ntuple
        .column::<f64>("x")
        .expect("x")
        .read(250..260)
        .expect("read");
    assert_eq!(wide, (250..260).map(f64::from).collect::<Vec<_>>());
    let picked = ntuple
        .column::<f32>("x")
        .expect("x")
        .read(rhizoid_io::read::EntrySelection::from_entry_list(&[
            153, 157, 160,
        ]))
        .expect("read");
    assert_eq!(picked, [153.0, 157.0, 160.0]);
    std::fs::remove_file(&path).ok();
}
