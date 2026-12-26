//! Batches that end inside pages: each is what a read of its entries is, in
//! whatever order, from one reader or several at once.

#![cfg(feature = "derive")]

use std::num::NonZeroU64;

use rhizoid_io::io::Counted;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::read::BatchSize;
use rhizoid_io::{File, FileWriter, RNTupleChain, ReadOptions, Root, WriteOptions};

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
        let alone = stats().bytes - before;
        // Of a chain too, those of each part.
        let chain = RNTupleChain::new([ntuple.clone(), ntuple]).expect("chain");
        let before = stats().bytes;
        for batch in chain.reader().batch_size(size).build().expect("reader") {
            n += batch.expect("batch").len();
        }
        assert_eq!(n, 3000);
        assert_eq!(stats().bytes - before, 2 * alone);
        alone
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

#[derive(Root, Clone, Debug, PartialEq)]
struct Hit {
    x: f32,
    y: f32,
    z: f32,
    charge: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Track {
    id: u32,
    pt: Vec<f32>,
    name: String,
    hit: Hit,
}

fn track(id: u32) -> Track {
    let few = |n: u32| f32::from(u8::try_from(id % n).expect("small"));
    Track {
        id,
        pt: (0..id % 3).map(|_| few(100)).collect(),
        name: format!("t{}", id % 10),
        hit: Hit {
            x: few(7),
            y: 0.5,
            z: few(3),
            charge: 1,
        },
    }
}

/// Entries here and there read within the limits that reading every entry
/// is within, however few there are together: a basket or a page counts
/// once, not for each run of entries taken from it. Of a tree, a chain and
/// an `RNTuple`; by column, in batches, in parallel and asynchronously.
#[test]
fn scattered_entries_read_within_the_limits() {
    use rhizoid_io::ReadLimits;
    use rhizoid_io::read::EntrySelection;

    let path = std::env::temp_dir().join(format!("rhizoid-scattered-{}.root", std::process::id()));
    let out = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut tree = out
        .tree::<Track>("t", rhizoid_io::TreeOptions::new())
        .expect("tree");
    tree.extend((0..60_000).map(track)).expect("write");
    tree.finish().expect("write");
    let mut ntuple = out
        .rntuple::<Track>("n", RNTupleOptions::new().page_bytes(64 << 10))
        .expect("ntuple");
    ntuple.extend((0..60_000).map(track)).expect("write");
    ntuple.finish().expect("write");
    out.finish().expect("write");

    let options = || ReadOptions::new().limits(ReadLimits::new().max_object_bytes(500_000));
    let file = File::open(&path, options()).expect("open");
    for step in [3, 10] {
        let ids = || (0..60_000).step_by(step);
        let list: Vec<u64> = ids().map(u64::from).collect();
        let picked = EntrySelection::from_entry_list(&list);
        let tracks: Vec<Track> = ids().map(track).collect();
        macro_rules! check {
            ($handle:expr, $path:literal, $open:ident, $object:literal) => {{
                let handle = $handle;
                let rows = handle.reader().selection(&picked).rows::<Track>();
                let rows: Vec<Track> = rows.expect("rows").map(|r| r.expect("row")).collect();
                assert!(rows == tracks, "{} by {step}", $path);
                for name in ["id", "pt", "name", $object] {
                    handle.read(name, ..).expect("every entry");
                    let some = handle.read(name, &picked).expect("some");
                    let reader = || {
                        let all = BatchSize::entries(60_000);
                        let reader = handle.reader().projection([name]).batch_size(all);
                        reader.selection(&picked)
                    };
                    let mut batches = reader().build().expect("reader");
                    let batch = batches.next().expect("one").expect("batch");
                    // A tree's split object is its members in a batch.
                    let object = name.ends_with('.');
                    let whole = |batch: &rhizoid_io::columnar::Batch| {
                        batch.len() == list.len() && (object || batch.column(name) == Some(&some))
                    };
                    assert!(whole(&batch), "{name} by {step}");
                    #[cfg(feature = "rayon")]
                    {
                        use rayon::iter::ParallelIterator;
                        let batches = reader().par_batches().expect("reader");
                        let batches: Vec<_> = batches.map(|b| b.expect("batch")).collect();
                        assert!(whole(&batches[0]), "{name} by {step}");
                    }
                    #[cfg(feature = "async")]
                    {
                        let source = std::fs::read(&path).expect("read");
                        let read = async {
                            let file = File::open_async(Counted::new(source), options()).await?;
                            file.$open($path).await?.read(name, &picked).await
                        };
                        assert!(now(read).expect("async") == some, "{name} by {step}");
                    }
                }
            }};
        }
        check!(file.tree("t").expect("tree"), "t", tree, "hit.");
        check!(file.rntuple("n").expect("ntuple"), "n", rntuple, "hit");
        let ids: Vec<u32> = ids().collect();
        let chain = rhizoid_io::Chain::open([&path], "t", options()).expect("chain");
        let read = chain.column::<u32>("id").expect("id").read(&picked);
        assert!(read.expect("chain") == ids, "chain by {step}");
    }
    std::fs::remove_file(&path).ok();
}

/// What a future whose sources never wait gives.
#[cfg(feature = "async")]
fn now<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

/// A read of entries here and there fetches each page once.
#[test]
fn scattered_entries_fetch_each_page_once() {
    let path = points("each-once", 1000);
    let source = Counted::new(std::fs::read(&path).expect("read"));
    let stats = source.stats_handle();
    let file = File::from_source(source, ReadOptions::new()).expect("open");
    let ntuple = file.rntuple("points").expect("ntuple");
    for name in ["x", "hits"] {
        let bytes = |picked: &rhizoid_io::read::EntrySelection| {
            let before = stats().bytes;
            ntuple.read(name, picked).expect("read");
            stats().bytes - before
        };
        // Every other entry is in every page.
        let odd: Vec<u64> = (1..1000).step_by(2).collect();
        let odd = rhizoid_io::read::EntrySelection::from_entry_list(&odd);
        assert_eq!(bytes(&odd), bytes(&(..).into()), "{name}");
    }
    std::fs::remove_file(&path).ok();
}
