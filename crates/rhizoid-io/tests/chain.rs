//! Chains: the trees of several files read as one, like the tree their
//! entries would make in one file.

use std::path::PathBuf;

use rhizoid_io::Chain;
use rhizoid_io::RNTupleChain;
use rhizoid_io::columnar::FieldType;
use rhizoid_io::columnar::Jagged;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    xyz: [f32; 3],
    #[root(count = "n")]
    pt: Vec<f64>,
    label: String,
}

fn event(i: i32) -> Event {
    let n = u8::try_from(i % 4).expect("small");
    Event {
        run: i,
        xyz: [0.5, 1.5, 2.5],
        pt: (0..n).map(|k| f64::from(i) + f64::from(k) / 10.0).collect(),
        label: format!("e{i}"),
    }
}

struct Files {
    dir: PathBuf,
    paths: Vec<PathBuf>,
    events: Vec<Event>,
}

impl Drop for Files {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// Files of the given numbers of entries, each cut into small clusters,
/// and one file of them all.
fn files(tag: &str, sizes: &[i32]) -> Files {
    let dir = std::env::temp_dir().join(format!("rhizoid-chain-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let write = |name: &str, events: &[Event]| {
        let path = dir.join(name);
        let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
        let mut t = f
            .tree::<Event>("Events", TreeOptions::new().cluster_entries(7))
            .expect("write");
        t.extend(events).expect("write");
        t.finish().expect("write");
        f.finish().expect("write");
        path
    };
    let mut all = Vec::new();
    let mut paths = Vec::new();
    for (k, n) in sizes.iter().enumerate() {
        let first = i32::try_from(all.len()).expect("small");
        let events: Vec<Event> = (first..first + n).map(event).collect();
        paths.push(write(&format!("part{k}.root"), &events));
        all.extend(events);
    }
    write("whole.root", &all);
    Files {
        paths,
        events: all,
        dir,
    }
}

#[test]
fn a_chain_reads_like_one_tree() {
    let f = files("like", &[10, 0, 23, 1]);
    let chain = Chain::open(&f.paths, "Events", ReadOptions::new()).expect("chain");
    let whole = File::open(f.dir.join("whole.root"), ReadOptions::new())
        .expect("open")
        .tree("Events")
        .expect("tree");
    assert_eq!(chain.num_entries().expect("opened"), 34);
    assert_eq!(chain.num_parts(), 4);
    assert_eq!(chain.entries_of(2).expect("opened"), 10..33);
    assert_eq!(chain.part(2).expect("opened").len(), 23);
    for past in [chain.entries_of(4).map(drop), chain.part(4).map(drop)] {
        assert_eq!(past.expect_err("past").kind(), ErrorKind::InvalidInput);
    }

    // Every branch, over selections inside a file, across files, and empty.
    for name in ["run", "xyz", "n", "pt", "label"] {
        for selection in [0..34, 3..8, 8..12, 9..34, 33..34, 5..5, 10..10] {
            assert_eq!(
                chain.read(name, selection.clone()).expect("chain"),
                whole.read(name, selection.clone()).expect("whole"),
                "{name} over {selection:?}"
            );
        }
    }
    let runs: Vec<i32> = chain
        .column::<i32>("run")
        .expect("run")
        .read(..)
        .expect("read");
    assert_eq!(runs, (0..34).collect::<Vec<_>>());
    let pt = chain
        .column::<Jagged<f64>>("pt")
        .expect("pt")
        .read(8..12)
        .expect("read");
    let expected: Vec<&[f64]> = f.events[8..12].iter().map(|e| &e.pt[..]).collect();
    assert_eq!(pt.iter().collect::<Vec<_>>(), expected);

    let rows: Vec<Event> = chain
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(rows, f.events);
    let pairs: Vec<(i32, String)> = chain
        .rows_of::<(i32, String)>(["run", "label"])
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(pairs.len(), 34);
    assert_eq!(pairs[33], (33, "e33".to_owned()));
}

#[test]
fn a_chain_reads_in_batches() {
    let f = files("batches", &[10, 23]);
    let chain = Chain::open(&f.paths, "Events", ReadOptions::new()).expect("chain");
    // One batch for each cluster of each file: 7 + 3, then 7 + 7 + 7 + 2.
    let sizes: Vec<usize> = chain
        .reader()
        .projection(["run"])
        .build()
        .expect("reader")
        .map(|b| b.expect("batch").len())
        .collect();
    assert_eq!(sizes, [7, 3, 7, 7, 7, 2]);

    // Batches of a size of ours, each of one file.
    let mut seen = Vec::new();
    let mut spans = Vec::new();
    for batch in chain
        .reader()
        .projection(["run", "label"])
        .selection(4..30)
        .batch_size(BatchSize::entries(8))
        .build()
        .expect("reader")
    {
        let batch = batch.expect("batch");
        let runs = batch.get::<i32>("run").expect("run");
        assert_eq!(
            batch.get::<String>("label").expect("label").len(),
            runs.len()
        );
        seen.extend(runs);
        spans.extend(batch.entry_ranges().iter().cloned());
    }
    assert_eq!(seen, (4..30).collect::<Vec<_>>());
    assert_eq!(spans, [4..10, 10..18, 18..26, 26..30]);

    // An offset and a limit count entries of every file.
    let runs: Vec<i32> = chain
        .reader()
        .selection(2..)
        .offset(5)
        .limit(6)
        .rows_of::<(i32,)>(["run"])
        .expect("rows")
        .map(|r| r.expect("a row").0)
        .collect();
    assert_eq!(runs, (7..13).collect::<Vec<_>>());

    #[cfg(feature = "rayon")]
    {
        use rayon::iter::ParallelIterator;
        let total: usize = chain
            .reader()
            .projection(["pt"])
            .par_batches()
            .expect("reader")
            .map(|b| b.expect("batch").len())
            .sum();
        assert_eq!(total, 33);
        let selected = || chain.reader().selection(2..).offset(5).limit(20);
        let seq = selected().rows_of::<(i32,)>(["run"]).expect("rows");
        let seq: Vec<_> = seq.map(|r| r.expect("a row")).collect();
        let par = selected().par_rows_of::<(i32,)>(["run"]).expect("rows");
        let par: Vec<_> = par.map(|r| r.expect("a row")).collect();
        assert_eq!(par, seq);
        assert_eq!(par.len(), 20);
    }
    // The columns of a type.
    let ints = chain.reader().retain(|_, ty| *ty == FieldType::of::<i32>());
    let ints = ints.build().expect("reader").next().expect("a batch");
    let ints = ints.expect("a batch");
    let names: Vec<&str> = ints.columns().map(|(name, _)| name).collect();
    assert!(
        names.contains(&"run") && !names.contains(&"pt"),
        "{names:?}"
    );
}

#[test]
fn chains_refuse_what_does_not_fit() {
    #[derive(Root)]
    struct Other {
        run: f32,
    }
    let f = files("refuse", &[5, 5]);
    assert_eq!(
        Chain::new([]).expect_err("no tree").kind(),
        ErrorKind::InvalidInput
    );
    let absent = [f.dir.join("absent.root")];
    let e = Chain::open(&absent, "Events", ReadOptions::new()).expect_err("absent");
    assert!(e.to_string().contains("absent.root"), "{e}");
    // One that is not the first is missed when it is reached.
    let missing = [f.paths[0].clone(), f.dir.join("absent.root")];
    let chain = Chain::open(&missing, "Events", ReadOptions::new()).expect("the first");
    assert_eq!(chain.read("run", 0..5).expect("the first").len(), 5);
    let mut rows = chain.rows::<Event>().expect("rows");
    assert!((&mut rows).take(5).all(|r| r.is_ok()));
    let e = rows.next().expect("an error").expect_err("absent");
    assert!(e.to_string().contains("absent.root"), "{e}");
    assert!(rows.next().is_none(), "nothing after an error");
    let e = chain.num_entries().expect_err("absent");
    assert!(e.to_string().contains("absent.root"), "{e}");
    assert_eq!(
        Chain::open(&f.paths, "Nope", ReadOptions::new())
            .expect_err("no tree")
            .kind(),
        ErrorKind::NotFound
    );

    // A tree whose branch has another type.
    let odd = f.dir.join("odd.root");
    let w = FileWriter::create(&odd, WriteOptions::new()).expect("write");
    let mut t = w
        .tree::<Other>("Events", TreeOptions::new())
        .expect("write");
    t.fill(&Other { run: 1.0 }).expect("write");
    t.finish().expect("write");
    w.finish().expect("write");
    let chain = Chain::open([&f.paths[0], &odd], "Events", ReadOptions::new()).expect("chain");
    let typed = chain.column::<i32>("run").expect("the first tree");
    let e = typed.read(..).expect_err("the second");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    let e = chain.column::<f32>("run").expect_err("the first");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    let batches = chain.reader().projection(["run"]).build().expect("reader");
    assert!(batches.last().expect("a batch").is_err());
    assert_eq!(chain.read("run", 0..5).expect("the first tree").len(), 5);
    let e = chain.read("run", ..).expect_err("the second");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert!(e.to_string().contains("odd.root"), "{e}");
    assert_eq!(
        chain.read("label", ..).expect_err("missing").kind(),
        ErrorKind::NotFound
    );
    let whole = Chain::open(&f.paths, "Events", ReadOptions::new()).expect("chain");
    for past in [0..11, 11..12] {
        let e = whole.read("run", past.clone()).expect_err("past the end");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        let mut batches = whole.reader().selection(past).build().expect("reader");
        assert!(batches.any(|b| b.is_err()));
    }
}

/// Files found by a pattern, in the order of their names.
#[test]
fn files_are_found_by_a_pattern() {
    let f = files("glob", &[2, 3]);
    let chain = Chain::glob(f.dir.join("part?.root"), "Events", ReadOptions::new()).expect("chain");
    assert_eq!(
        (chain.num_parts(), chain.num_entries().expect("len")),
        (2, 5)
    );
    // In directories too, and a name without a pattern as it is.
    let above = f.dir.parent().expect("a parent");
    let pid = std::process::id();
    let pattern = above.join(format!("rhizoid-chain-gl*-{pid}/part1.root"));
    let chain = Chain::glob(pattern, "Events", ReadOptions::new()).expect("chain");
    assert_eq!(chain.num_entries().expect("len"), 3);
    let chain = Chain::glob(&f.paths[0], "Events", ReadOptions::new()).expect("chain");
    assert_eq!(chain.num_entries().expect("len"), 2);
    // A directory a pattern matches need not have the one after it.
    std::fs::create_dir_all(f.dir.join("run1/data")).expect("dir");
    std::fs::create_dir_all(f.dir.join("run2")).expect("dir");
    std::fs::copy(&f.paths[0], f.dir.join("run1/data/a.root")).expect("copied");
    let chain =
        Chain::glob(f.dir.join("*/data/*.root"), "Events", ReadOptions::new()).expect("chain");
    assert_eq!(chain.num_parts(), 1);
    let e = Chain::glob(f.dir.join("*.txt"), "Events", ReadOptions::new()).expect_err("none");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    let e =
        Chain::glob(f.dir.join("nowhere/*.root"), "Events", ReadOptions::new()).expect_err("none");
    assert!(e.to_string().contains("nowhere"), "{e}");
}

/// Files are opened as they are reached, and those not needed are not.
#[test]
fn files_are_opened_when_they_are_reached() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = files("lazy", &[4, 4, 4]);
    let opened = Arc::new(AtomicUsize::new(0));
    let (count, paths) = (Arc::clone(&opened), f.paths.clone());
    let chain = Chain::from_fn(3, move |i| {
        count.fetch_add(1, Ordering::Relaxed);
        File::open(&paths[i], ReadOptions::new())?.tree("Events")
    })
    .expect("chain");
    let opened = || opened.load(Ordering::Relaxed);
    assert_eq!(opened(), 1);
    assert_eq!(chain.read("run", 0..4).expect("read").len(), 4);
    assert_eq!(chain.rows::<Event>().expect("rows").take(3).count(), 3);
    let limited = chain.reader().limit(4).rows::<Event>().expect("rows");
    assert_eq!((limited.count(), opened()), (4, 1));
    assert_eq!(chain.read("run", 3..6).expect("read").len(), 3);
    assert_eq!(opened(), 2);
    // The last one opened is kept.
    assert_eq!(chain.read("run", 5..6).expect("read").len(), 1);
    assert_eq!(opened(), 2);
    assert_eq!(chain.num_entries().expect("len"), 12);
    assert_eq!(opened(), 3);
    assert_eq!(chain.num_entries().expect("len"), 12);
    assert_eq!(opened(), 3);
    let last = chain.rows::<Event>().expect("rows").last();
    assert_eq!(last.expect("a row").expect("a row"), f.events[11]);
}

/// Chains of `RNTuple`s, and files that differ: a field absent from some.
#[test]
fn rntuples_chain_too() {
    #[derive(Root)]
    struct Old {
        run: i32,
    }
    #[derive(Root)]
    struct New {
        run: i64,
        pt: Vec<f32>,
    }
    #[derive(Root, Debug, PartialEq)]
    struct Read {
        run: i64,
        #[root(default)]
        pt: Vec<f64>,
    }
    let f = files("rntuples", &[1]);
    let paths = [f.dir.join("old.root"), f.dir.join("new.root")];
    let f = FileWriter::create(&paths[0], WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Old>("nt", RNTupleOptions::new())
        .expect("write");
    nt.fill(&Old { run: 1 }).expect("write");
    nt.finish().expect("write");
    let mut t = f.tree::<Old>("t", TreeOptions::new()).expect("write");
    t.fill(&Old { run: 1 }).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let new = New {
        run: 2,
        pt: vec![0.5],
    };
    let f = FileWriter::create(&paths[1], WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<New>("nt", RNTupleOptions::new())
        .expect("write");
    nt.fill(&new).expect("write");
    nt.finish().expect("write");
    let mut t = f.tree::<New>("t", TreeOptions::new()).expect("write");
    t.fill(&new).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let wanted = [
        Read { run: 1, pt: vec![] },
        Read {
            run: 2,
            pt: vec![0.5],
        },
    ];
    let ntuples = RNTupleChain::open(&paths, "nt", ReadOptions::new()).expect("chain");
    let rows: Vec<Read> = ntuples
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(rows, wanted);
    let trees = Chain::open(&paths, "t", ReadOptions::new()).expect("chain");
    let rows: Vec<Read> = trees
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(rows, wanted);
    let same = RNTupleChain::open([&paths[1], &paths[1]], "nt", ReadOptions::new()).expect("chain");
    assert_eq!(same.num_entries().expect("len"), 2);
    let runs = same.column::<i64>("run").expect("run").read(..);
    assert_eq!(runs.expect("read"), [2, 2]);
    let (run, pt) = same
        .read_columns::<(i64, Jagged<f32>)>(["run", "pt"], 1..)
        .expect("read");
    assert_eq!((run, pt.values()), (vec![2], &[0.5][..]));
}
