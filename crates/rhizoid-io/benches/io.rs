//! Benchmarks of the operations users wait on: opening a file, reading a
//! column (flat and jagged, from a tree and an `RNTuple`, zlib and LZ4, and
//! as values, as objects read), reading every branch of a wide tree (LZMA
//! and Zstandard), reading trees in batches much smaller than their baskets,
//! and writing trees and `RNTuple`s.
//!
//! ```text
//! cargo bench -p rhizoid-io --bench io
//! ```
//!
//! The data is generated once into `RHIZOID_BENCH_DATA` (default: a
//! `rhizoid-bench` folder in the temporary directory), where
//! `benches/compare.py` times uproot and ROOT on the same files.

#![expect(missing_docs, reason = "criterion's macros")]

mod wide;

use std::hint::black_box;
use std::path::PathBuf;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use rhizoid_io::columnar::Jagged;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{Compression, File, FileWriter, ReadOptions, Root, Value, WriteOptions};

/// Entries in the generated files.
const ENTRIES: u64 = 1_000_000;
/// Entries in the generated files of a wide tree, and in each cluster.
const WIDE_ENTRIES: u64 = 16_000;
const WIDE_CLUSTER: u64 = 4_000;
/// Entries read in small batches.
const BATCHED: u64 = 100_000;
/// Rows written per write benchmark.
const WRITTEN: u64 = 100_000;

#[derive(Root, Clone)]
struct Event {
    id: i32,
    x: f32,
    #[root(count = "n")]
    pt: Vec<f32>,
}

fn event(i: u64) -> Event {
    let k = u32::try_from(i % 9).unwrap_or(0);
    #[expect(clippy::cast_precision_loss, reason = "benchmark data")]
    Event {
        id: i32::try_from(i % 1_000_000).unwrap_or(0),
        x: (i as f32) * 0.5,
        pt: (0..k)
            .map(|j| f32::from(u16::try_from(j).unwrap_or(0)) + 0.25)
            .collect(),
    }
}

fn data_dir() -> PathBuf {
    std::env::var_os("RHIZOID_BENCH_DATA")
        .map_or_else(|| std::env::temp_dir().join("rhizoid-bench"), PathBuf::from)
}

/// The generated files, written once: a tree compressed with zlib and with
/// LZ4, and an `RNTuple`, of `ENTRIES` events each.
fn files() -> [(&'static str, PathBuf); 3] {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).expect("bench data dir");
    let files = [
        ("tree_zlib", dir.join("tree_zlib.root")),
        ("tree_lz4", dir.join("tree_lz4.root")),
        ("rntuple", dir.join("rntuple.root")),
    ];
    for (name, path) in &files {
        if path.exists() {
            continue;
        }
        let compression = if *name == "tree_lz4" {
            Compression::lz4::<4>()
        } else {
            Compression::zlib::<1>()
        };
        let f = FileWriter::create(path, WriteOptions::default().compression(compression))
            .expect("open");
        if *name == "rntuple" {
            let mut w = f
                .rntuple::<Event>("events", RNTupleOptions::new())
                .expect("write bench data");
            (0..ENTRIES)
                .try_for_each(|i| w.fill(event(i)))
                .expect("write bench data");
            w.finish()
        } else {
            let mut w = f
                .tree::<Event>("events", TreeOptions::new())
                .expect("write bench data");
            (0..ENTRIES)
                .try_for_each(|i| w.fill(event(i)))
                .expect("write bench data");
            w.finish()
        }
        .expect("write bench data");
        f.finish().expect("write bench data");
    }
    files
}

fn open(c: &mut Criterion) {
    let files = files();
    let mut g = c.benchmark_group("open");
    for (name, path) in &files {
        g.bench_function(*name, |b| {
            b.iter(|| {
                let f = File::open(path, ReadOptions::new()).expect("open");
                black_box(f.keys().count())
            });
        });
    }
    g.finish();
}

fn read(c: &mut Criterion) {
    let files = files();
    let mut g = c.benchmark_group("read");
    g.throughput(Throughput::Elements(ENTRIES));
    g.sample_size(20);
    for (name, path) in &files {
        let file = File::open(path, ReadOptions::new()).expect("open");
        if *name == "rntuple" {
            let nt = file.rntuple("events").expect("rntuple");
            g.bench_function(BenchmarkId::new("f32", name), |b| {
                b.iter(|| black_box(nt.column::<f32>("x").expect("x").read(..).expect("read")));
            });
            g.bench_function(BenchmarkId::new("jagged_f32", name), |b| {
                b.iter(|| {
                    black_box(
                        nt.column::<Jagged<f32>>("pt")
                            .expect("pt")
                            .read(..)
                            .expect("read"),
                    )
                });
            });
        } else {
            let t = file.tree("events").expect("tree");
            g.bench_function(BenchmarkId::new("f32", name), |b| {
                b.iter(|| black_box(t.column::<f32>("x").expect("x").read(..).expect("read")));
            });
            g.bench_function(BenchmarkId::new("i32", name), |b| {
                b.iter(|| black_box(t.column::<i32>("id").expect("id").read(..).expect("read")));
            });
            g.bench_function(BenchmarkId::new("jagged_f32", name), |b| {
                b.iter(|| {
                    black_box(
                        t.column::<Jagged<f32>>("pt")
                            .expect("pt")
                            .read(..)
                            .expect("read"),
                    )
                });
            });
            // As values, as what holds objects reads: a value an entry.
            if *name == "tree_lz4" {
                g.bench_function(BenchmarkId::new("value_f32", name), |b| {
                    b.iter(|| {
                        black_box(t.column::<Value>("x").expect("x").read(..).expect("read"))
                    });
                });
                g.bench_function(BenchmarkId::new("value_jagged_f32", name), |b| {
                    b.iter(|| {
                        black_box(t.column::<Value>("pt").expect("pt").read(..).expect("read"))
                    });
                });
            }
        }
    }
    g.finish();
}

/// The generated files of a wide tree, written once: with LZMA at the level
/// of CMS's `NanoAOD`, and with Zstandard at that of ATLAS's files.
fn wide_files() -> [(&'static str, PathBuf); 2] {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).expect("bench data dir");
    [
        ("lzma", Compression::lzma::<9>()),
        ("zstd", Compression::zstd::<5>()),
    ]
    .map(|(name, compression)| {
        let path = dir.join(format!("wide_{name}.root"));
        if !path.exists() {
            let options = WriteOptions::default().compression(compression);
            let f = FileWriter::create(&path, options).expect("open");
            // Baskets that hold a branch's whole part of a cluster, as there.
            let options = TreeOptions::new()
                .cluster_entries(WIDE_CLUSTER)
                .basket_bytes(1 << 18);
            let mut w = f
                .tree::<wide::NanoEvent>("Events", options)
                .expect("write bench data");
            let mut random = wide::Random::new();
            (0..WIDE_ENTRIES)
                .try_for_each(|i| w.fill(wide::NanoEvent::new(i, &mut random)))
                .expect("write bench data");
            w.finish().expect("write bench data");
            f.finish().expect("write bench data");
        }
        (name, path)
    })
}

/// Every branch of a wide tree, a cluster at a time. The file is opened in
/// the time measured, as uproot and ROOT do in `compare.py`: they take
/// milliseconds to read what describes this many branches.
fn read_wide(c: &mut Criterion) {
    let files = wide_files();
    let mut g = c.benchmark_group("read");
    g.throughput(Throughput::Elements(WIDE_ENTRIES));
    g.sample_size(10);
    for (name, path) in &files {
        g.bench_function(BenchmarkId::new("wide", name), |b| {
            b.iter(|| {
                let file = File::open(path, ReadOptions::new()).expect("open");
                let tree = file.tree("Events").expect("tree");
                for batch in tree.reader().build().expect("reader") {
                    black_box(batch.expect("read"));
                }
            });
        });
    }
    g.finish();
}

/// Batches of a few of the entries of a basket: of thousands of narrow
/// events, and of a cluster of wide ones.
fn read_batches(c: &mut Criterion) {
    let [(_, zlib), ..] = files();
    let [_, (_, wide)] = wide_files();
    let mut g = c.benchmark_group("read");
    g.sample_size(10);
    for (name, path, tree, entries, sizes) in [
        ("tree_zlib", zlib, "events", BATCHED, [100, 1_000]),
        ("wide_zstd", wide, "Events", WIDE_CLUSTER, [100, 1_000]),
    ] {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let tree = file.tree(tree).expect("tree");
        g.throughput(Throughput::Elements(entries));
        for size in sizes {
            let id = BenchmarkId::new(format!("batches_of_{size}"), name);
            g.bench_function(id, |b| {
                b.iter(|| {
                    let reader = tree.reader().limit(entries);
                    let reader = reader.batch_size(BatchSize::entries(size));
                    for batch in reader.build().expect("reader") {
                        black_box(batch.expect("read"));
                    }
                });
            });
        }
    }
    g.finish();
}

fn write(c: &mut Criterion) {
    let rows: Vec<Event> = (0..WRITTEN).map(event).collect();
    let mut g = c.benchmark_group("write");
    g.throughput(Throughput::Elements(WRITTEN));
    g.sample_size(20);
    for (name, compression) in [
        ("zlib", Compression::zlib::<1>()),
        ("lz4", Compression::lz4::<4>()),
    ] {
        g.bench_function(BenchmarkId::new("tree", name), |b| {
            b.iter(|| {
                let options = WriteOptions::default().compression(compression);
                let f = FileWriter::create_in(Vec::new(), "bench.root", options).expect("create");
                let mut w = f.tree::<Event>("events", TreeOptions::new()).expect("tree");
                w.extend(&rows).expect("fill");
                w.finish().expect("finish");
                f.finish().expect("close");
            });
        });
        g.bench_function(BenchmarkId::new("rntuple", name), |b| {
            b.iter(|| {
                let options = WriteOptions::default().compression(compression);
                let f = FileWriter::create_in(Vec::new(), "bench.root", options).expect("create");
                let mut w = f
                    .rntuple::<Event>("events", RNTupleOptions::new())
                    .expect("rntuple");
                w.extend(&rows).expect("fill");
                w.finish().expect("finish");
                f.finish().expect("close");
            });
        });
    }
    g.finish();
}

criterion_group!(benches, open, read, read_wide, read_batches, write);
criterion_main!(benches);
