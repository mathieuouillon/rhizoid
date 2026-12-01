//! Batches that end inside pages: each is what a read of its entries is, in
//! whatever order, from one reader or several at once.

#![cfg(feature = "derive")]

use std::num::NonZeroU64;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::read::BatchSize;
use rhizoid_io::{File, Root, WriteOptions};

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
    WriteOptions::new()
        .create(&path)
        .expect("create")
        .scope(|f| {
            // Small clusters and pages, so that batches end in them.
            let options = RNTupleOptions::new().cluster_bytes(9000).page_bytes(700);
            let mut w = f.rntuple_with::<Event>("n", options)?;
            w.extend((0..1000).map(event))?;
            w.finish()
        })
        .expect("write");
    let file = File::open(&path).expect("open");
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
    let file = File::open("tests/data/root_ntuple_merged.root").expect("open");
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
