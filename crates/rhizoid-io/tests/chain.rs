//! Chains: the trees of several files read as one, like the tree their
//! entries would make in one file.

use std::path::PathBuf;

use rhizoid_io::columnar::Jagged;
use rhizoid_io::tree::{BatchSize, Chain, TreeOptions};
use rhizoid_io::{ErrorKind, File, Root};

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
        rhizoid_io::create(&path, |f| {
            let mut t = f.tree_with::<Event>("Events", TreeOptions::new().cluster_entries(7))?;
            t.extend(events)?;
            t.finish()
        })
        .expect("write");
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
    let chain = Chain::open(&f.paths, "Events").expect("chain");
    let whole = File::open(f.dir.join("whole.root"))
        .expect("open")
        .tree("Events")
        .expect("tree");
    assert_eq!((chain.len(), chain.is_empty()), (34, false));
    assert_eq!(chain.trees().len(), 4);
    assert_eq!(chain.entries_of(2), Some(10..33));
    assert_eq!(chain.entries_of(4), None);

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
        .branch::<i32>("run")
        .expect("run")
        .read(..)
        .expect("read");
    assert_eq!(runs, (0..34).collect::<Vec<_>>());
    let pt = chain
        .branch::<Jagged<f64>>("pt")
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
        .rows_of::<(i32, String), 2>(["run", "label"])
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(pairs.len(), 34);
    assert_eq!(pairs[33], (33, "e33".to_owned()));
}

#[test]
fn a_chain_reads_in_batches() {
    let f = files("batches", &[10, 23]);
    let chain = Chain::open(&f.paths, "Events").expect("chain");
    // One batch for each cluster of each file: 7 + 3, then 7 + 7 + 7 + 2.
    let sizes: Vec<usize> = chain
        .reader()
        .projection(["run"])
        .build()
        .expect("reader")
        .map(|b| b.expect("batch").len())
        .collect();
    assert_eq!(sizes, [7, 3, 7, 7, 7, 2]);

    // Batches of a size of ours cross the files.
    let mut seen = Vec::new();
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
    }
    assert_eq!(seen, (4..30).collect::<Vec<_>>());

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
    }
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
    let missing = [f.paths[0].clone(), f.dir.join("absent.root")];
    let e = Chain::open(&missing, "Events").expect_err("absent");
    assert!(e.to_string().contains("absent.root"), "{e}");
    assert_eq!(
        Chain::open(&f.paths, "Nope").expect_err("no tree").kind(),
        ErrorKind::NotFound
    );

    // A tree whose branch has another type.
    let odd = f.dir.join("odd.root");
    rhizoid_io::create(&odd, |f| {
        let mut t = f.tree::<Other>("Events")?;
        t.fill(&Other { run: 1.0 })?;
        t.finish()
    })
    .expect("write");
    let chain = Chain::open([&f.paths[0], &odd], "Events").expect("chain");
    assert_eq!(
        chain.branch::<i32>("run").expect_err("typed").kind(),
        ErrorKind::TypeMismatch
    );
    assert_eq!(chain.read("run", 0..5).expect("the first tree").len(), 5);
    let e = chain.read("run", ..).expect_err("the second");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert!(e.to_string().contains("tree 1 of the chain"), "{e}");
    assert_eq!(
        chain.read("label", ..).expect_err("missing").kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        chain.read("run", 0..7).expect_err("past the end").kind(),
        ErrorKind::InvalidInput
    );
}
