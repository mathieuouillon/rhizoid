//! The columns of a batch read several at once, with the `rayon` feature.
//!
//! Work is shared between threads in one of two ways, never both: some columns
//! are read one after the other, their baskets (or pages) unpacked in
//! parallel; the others are read in parallel, each on one thread. Which ones
//! is what takes the least time: nine columns of eight baskets, on eight
//! threads, would take two rounds in parallel, the second of one column; in
//! turn, little more than one. A thread that waited inside a column for
//! its baskets could be given another column to read meanwhile, on the same
//! stack, and so on.

use core::cmp::Reverse;
use core::ops::Range;
use std::collections::BinaryHeap;

use rhizoid_source::FileOffset;

use super::prefetch::within;
use super::{Request, SyncReadable};
use crate::columnar::Column;
use crate::core::error::Result;
use crate::file::Beside;

/// The fewest stored bytes worth waking threads for: less is read in tens
/// of microseconds.
const WORTH: u64 = 64 << 10;

/// Whether a file of `file_len` bytes stores so little for `read` of its
/// `entries`, all columns together, that finding what each takes is longer
/// than reading it: batches of a few narrow entries.
fn is_small(file_len: u64, read: u64, entries: u64) -> bool {
    let stored = u128::from(file_len) * u128::from(read);
    stored < u128::from(WORTH / 8) * u128::from(entries)
}

/// What reading a column takes: the bytes stored, in so many baskets or
/// pages.
#[derive(Clone, Copy, Default)]
struct Cost {
    bytes: u64,
    pieces: usize,
    /// The bytes of the largest.
    largest: u64,
}

/// What reading a column of these `plan`ned ranges takes. Those that a
/// damaged file says are past its `len` bytes count for nothing: they are
/// not read.
fn cost_of(plan: Vec<Range<FileOffset>>, len: u64) -> Cost {
    let plan = within(plan, len);
    let size = |r: &Range<FileOffset>| r.end.get().saturating_sub(r.start.get());
    Cost {
        bytes: plan.iter().map(size).fold(0, u64::saturating_add),
        pieces: plan.len(),
        largest: plan.iter().map(size).max().unwrap_or(0),
    }
}

/// How long columns of these `costs` take, in bytes unpacked one after the
/// other: together, those of `ones`, each on the first thread that is free;
/// and the others in turn, a piece on each thread at a time.
fn time(costs: &[Cost], ones: &[bool], threads: usize) -> u64 {
    let mut loads = BinaryHeap::from(vec![Reverse(0_u64); threads]);
    let mut in_turn = 0_u64;
    for (c, &one) in costs.iter().zip(ones) {
        if !one {
            let size = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
            let rounds = size(c.pieces.div_ceil(threads));
            let bytes = c.bytes.saturating_mul(rounds) / size(c.pieces.max(1));
            in_turn = in_turn.saturating_add(bytes.max(c.largest));
        } else if let Some(mut first) = loads.peek_mut() {
            first.0 = first.0.saturating_add(c.bytes);
        }
    }
    let together = loads.into_iter().map(|Reverse(bytes)| bytes).max();
    in_turn.saturating_add(together.unwrap_or(0))
}

/// Which columns are read each on one thread, by what they cost: all, or all
/// but the largest that have several pieces, whichever is quickest. `None`
/// if it is no quicker than all in turn.
fn on_one_thread(costs: &[Cost], threads: usize) -> Option<Vec<bool>> {
    let total = costs.iter().fold(0_u64, |n, c| n.saturating_add(c.bytes));
    if threads < 2 || total < WORTH {
        return None;
    }
    let largest = costs.iter().map(|c| c.bytes).max()?;
    let in_turn = time(costs, &vec![false; costs.len()], threads);
    // A few tries, not the best of all: this is done for each batch.
    [largest, largest / 2, largest / 4]
        .into_iter()
        .map(|most| {
            let one = |c: &Cost| c.bytes <= most || c.pieces < 2;
            let ones: Vec<bool> = costs.iter().map(one).collect();
            (time(costs, &ones, threads), ones)
        })
        .filter(|(time, _)| *time < in_turn)
        .min_by_key(|(time, _)| *time)
        .map(|(_, ones)| ones)
}

/// Each of `columns` over `runs`, several at once: the same values, the same
/// error and the same diagnostics as in turn. `None` if that is of no use.
pub(super) fn read_each<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: &[Range<u64>],
) -> Option<Result<Vec<Column>>> {
    let threads = rayon::current_num_threads();
    if threads < 2 || columns.len() < 2 {
        return None;
    }
    let read = runs.iter().map(|r| r.end - r.start).sum();
    if is_small(handle.file_().len(), read, handle.num_entries_()) {
        return None;
    }
    let len = handle.file_().len();
    let cost = |c: &Request| cost_of(handle.plan(&c.name, c.wanted, runs), len);
    let costs: Vec<_> = columns.iter().map(cost).collect();
    let ones = on_one_thread(&costs, threads)?;
    Some(read_shared(handle, columns, runs, &ones))
}

/// Each of `columns` over `runs`: together, those `on_one_thread`, after the
/// others in turn.
fn read_shared<H: SyncReadable>(
    handle: &H,
    columns: &[Request],
    runs: &[Range<u64>],
    on_one_thread: &[bool],
) -> Result<Vec<Column>> {
    let beside = Beside::default();
    let read = |(column, one_thread): (&Request, bool)| {
        let handle = handle.apart(one_thread.then_some(&beside));
        let read = handle.read_column(&column.name, column.wanted, runs);
        let file = handle.file_();
        (read, file.told(), file.crowded())
    };
    let columns: Vec<_> = columns.iter().zip(on_one_thread.iter().copied()).collect();
    let (ones, others): (Vec<_>, Vec<_>) = columns.iter().copied().partition(|(_, one)| *one);
    let mut others = others.into_iter().map(read).collect::<Vec<_>>().into_iter();
    let mut ones = crate::par_map(&ones, |&c| read(c)).into_iter();
    let in_order = columns.iter().filter_map(|&(column, one)| {
        let done = if one { ones.next() } else { others.next() };
        done.map(|done| (column, done))
    });
    // Up to the first that failed, as in turn.
    let mut out = Vec::with_capacity(columns.len());
    for (column, (mut done, mut told, crowded)) in in_order {
        if crowded {
            // Its baskets did not fit beside those of the others.
            (done, told, _) = read((column, false));
        }
        handle.file_().add_diagnostics(told);
        out.push(done?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use bytes::Bytes;
    use rayon::iter::ParallelIterator;
    use rhizoid_source::ReadAt;

    use super::*;
    use crate::core::error::{Diagnostic, DiagnosticKind};
    use crate::read::{ReaderBuilder, read_in_turn, threads_left};
    use crate::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};

    fn pool(threads: usize) -> rayon::ThreadPool {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads);
        pool.build().expect("a pool")
    }

    /// What each batch of a reader's columns is, its errors and what was
    /// tolerated in it, as text.
    fn read_all<H: SyncReadable>(
        reader: ReaderBuilder<H>,
        read: impl Fn(&H, &[Request], &[Range<u64>]) -> Result<Vec<Column>>,
    ) -> Vec<String> {
        let (handle, columns, plan) = reader.into_plan();
        let batches = plan.iter().map(|runs| {
            let read = match read(&handle, &columns, runs) {
                Ok(columns) => format!("{columns:?}"),
                Err(e) => format!("{e}, {e:?}"),
            };
            format!("{read} {:?}", handle.file_().diagnostics())
        });
        batches.collect()
    }

    /// Of every tree and `RNTuple` of the test data, the damaged ones too:
    /// the columns read at once are what they are in turn, with the same
    /// error, that of the first column that has one, and the same
    /// diagnostics in the same order.
    #[test]
    fn columns_read_at_once_are_those_read_in_turn() {
        fn compare<H: SyncReadable>(open: impl Fn() -> Option<ReaderBuilder<H>>, at: &str) -> bool {
            // Too many entries to compare as text, unoptimized.
            let Some(first) = open().filter(|r| r.handle().num_entries_() < 3000) else {
                return false;
            };
            let wanted = read_all(first, read_in_turn);
            // All of them at once; or two of three.
            for left_out in [usize::MAX, 0] {
                let got = read_all(open().expect("again"), |handle, columns, runs| {
                    let ones = (0..columns.len()).map(|i| i % 3 != left_out);
                    read_shared(handle, columns, runs, &ones.collect::<Vec<_>>())
                });
                assert_eq!(got, wanted, "{at}");
            }
            true
        }
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let mut compared = 0;
        pool(8).install(|| {
            for entry in std::fs::read_dir(data).expect("fixtures") {
                let path = entry.expect("an entry").path();
                // Each its own diagnostics.
                let open = || File::open(&path).ok();
                let Some(file) = open() else { continue };
                for key in file.keys() {
                    let key = format!("{};{}", key.name(), key.cycle());
                    let at = format!("{} {key}", path.display());
                    let tree = || Some(open()?.tree(&key).ok()?.reader());
                    let ntuple = || Some(open()?.rntuple(&key).ok()?.reader());
                    compared += usize::from(compare(tree, &at) || compare(ntuple, &at));
                }
            }
        });
        assert!(compared > 100, "{compared}");
    }

    #[test]
    fn damaged_sizes_do_not_overflow() {
        let range = |a, b| FileOffset::new(a)..FileOffset::new(b);
        let cost = |plan, len| {
            let cost = cost_of(plan, len);
            (cost.bytes, cost.pieces, cost.largest)
        };
        assert_eq!(cost(vec![range(10, 30), range(40, 45)], 45), (25, 2, 20));
        assert_eq!(cost(vec![range(10, 30), range(40, 46)], 45), (20, 1, 20));
        assert_eq!(cost(vec![range(30, 10)], 45), (0, 1, 0));
        let all = range(0, u64::MAX);
        assert_eq!(
            cost(vec![all.clone(), all], u64::MAX),
            (u64::MAX, 2, u64::MAX)
        );
    }

    #[test]
    fn a_few_narrow_entries_are_small() {
        // 8 KiB of a file of 8 MiB is a thousandth of its entries.
        assert!(is_small(8 << 20, 1023, 1 << 20));
        assert!(!is_small(8 << 20, 1024, 1 << 20));
        assert!(!is_small(u64::MAX, u64::MAX, u64::MAX));
        assert!(!is_small(1 << 20, 1, 1));
    }

    /// A source on which a read of a column waits for that of another.
    struct Meeting {
        bytes: Vec<u8>,
        /// How many calls are waited for, and have come.
        calls: Mutex<(usize, usize)>,
        came: Condvar,
    }

    impl ReadAt for &'static Meeting {
        fn len(&self) -> std::io::Result<u64> {
            ReadAt::len(&self.bytes)
        }
        fn read_at(&self, range: Range<FileOffset>) -> std::io::Result<Bytes> {
            self.bytes.read_at(range)
        }
        fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> std::io::Result<Vec<Bytes>> {
            let mut calls = self.calls.lock().expect("lock");
            calls.1 += 1;
            self.came.notify_all();
            let (_calls, waited) = self
                .came
                .wait_timeout_while(calls, Duration::from_secs(20), |c| c.1 < c.0)
                .expect("lock");
            if waited.timed_out() {
                return Err(std::io::Error::other("no other column was read"));
            }
            self.bytes.read_ranges(ranges)
        }
    }

    /// The bytes of a file that `write` writes a tree to, uncompressed.
    fn written(name: &str, write: impl FnOnce(&FileWriter) -> Result<()>) -> Vec<u8> {
        compressed(crate::Compression::NONE, name, write)
    }

    fn compressed(
        compression: crate::Compression,
        name: &str,
        write: impl FnOnce(&FileWriter) -> Result<()>,
    ) -> Vec<u8> {
        let name = format!("rhizoid-{name}-{}.root", std::process::id());
        let path = std::env::temp_dir().join(name);
        let options = WriteOptions::new().compression(compression);
        let f = options.create(&path).expect("create");
        write(&f).expect("write");
        f.finish().expect("write");
        let bytes = std::fs::read(&path).expect("read");
        std::fs::remove_file(&path).ok();
        bytes
    }

    /// Of several damaged columns, the error is that of the first, whichever
    /// is read first.
    #[test]
    fn the_first_column_that_fails_is_the_error() {
        type Three = (String, String, String);
        let options = TreeOptions::new().column_names(["a", "b", "c"]);
        let mut bytes = written("fails", |f| {
            let mut t = f.tree::<Three>("t", options)?;
            let text = |c: char, i: u32| format!("{c}{i:05}");
            t.extend((0..12_000).map(|i| (text('a', i), text('b', i), text('c', i))))?;
            t.finish()
        });
        // The lengths of two strings: past the end of their entries. That
        // of `c` is found sooner.
        for string in [b"\x06b09000", b"\x06c00001"] {
            let at = bytes.windows(7).position(|w| w == string);
            bytes[at.expect("the string")] = 200;
        }
        let file = File::from_source(bytes).expect("open");
        let tree = file.tree("t").expect("tree");
        let wanted = tree.read("b", ..).expect_err("damaged").to_string();
        assert_ne!(tree.read("c", ..).expect_err("damaged").to_string(), wanted);
        pool(8).install(|| {
            for _ in 0..50 {
                let e = tree
                    .read_columns::<Three>(["a", "b", "c"], ..)
                    .expect_err("damaged");
                assert_eq!(e.to_string(), wanted);
            }
        });
    }

    /// The columns of a batch are read on several threads: those that wait
    /// for one another are all read, two on two threads, or three on three.
    #[test]
    fn columns_are_read_at_the_same_time() {
        let options = TreeOptions::new().column_names(["a", "b", "c"]);
        let bytes = written("meet", |f| {
            let mut t = f.tree::<(u64, u64, u64)>("t", options)?;
            t.extend((0..20_000).map(|i| (i, i + 1, i + 2)))?;
            t.finish()
        });
        let meeting: &'static Meeting = Box::leak(Box::new(Meeting {
            bytes,
            calls: Mutex::new((0, 0)),
            came: Condvar::new(),
        }));
        // As from a disk: each column asks for its bytes.
        let file = File::from_source(meeting).expect("open");
        let tree = file.on_disk().tree("t").expect("tree");
        for columns in [&["a", "b"][..], &["a", "b", "c"]] {
            *meeting.calls.lock().expect("lock") = (columns.len(), 0);
            let batch = pool(columns.len()).install(|| {
                let reader = tree.reader().projection(columns).limit(6000);
                reader.build().expect("reader").next().expect("a batch")
            });
            let b: Vec<u64> = batch.expect("all at once").get::<u64>("b").expect("b");
            assert_eq!(b.first(), Some(&1));
        }
    }

    /// Read beside others, a column keeps to its thread, and holds one
    /// basket at a time.
    #[test]
    fn a_column_beside_others_stays_on_its_thread() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
        let file = File::open(data).expect("open");
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_rntuple.root");
        let ntuples = File::open(data).expect("open");
        let mut keys = ntuples.keys().map(|k| k.name().to_owned());
        let ntuple = keys.find_map(|k| ntuples.rntuple(&k).ok());
        let ntuple = ntuple.expect("an RNTuple");
        let beside = Beside::default();
        pool(4).install(|| {
            let thread = || rayon::current_thread_index();
            let on = |file: &File| file.par_map(&[(); 200], |()| thread());
            let one = file.apart(Some(&beside));
            assert_eq!(on(&one), [thread(); 200]);
            assert_eq!(one.par_window(), 1);
            assert_eq!(file.apart(None).par_window(), 8);
            assert_eq!(file.par_window(), 8);
            // So do those of a tree and of an `RNTuple`.
            let tree = file.tree("events").expect("tree");
            assert_eq!(
                SyncReadable::apart(&tree, Some(&beside))
                    .file_()
                    .par_window(),
                1
            );
            assert_eq!(ntuple.apart(Some(&beside)).file_().par_window(), 1);
            // Batches in parallel read their columns so only if fewer.
            assert!(threads_left(3));
            assert!(!threads_left(4));
        });
    }

    /// What is tolerated in a column is not in the file's diagnostics until
    /// it is its turn.
    #[test]
    fn a_column_keeps_its_diagnostics() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
        let file = File::open(data).expect("open");
        let one = file.apart(Some(&Beside::default()));
        let d = Diagnostic::new(DiagnosticKind::Irregular, "odd", None);
        one.add_diagnostics(vec![d.clone()]);
        assert_eq!(file.diagnostics(), []);
        assert_eq!(one.told(), [d]);
        assert_eq!(one.told(), []);
    }

    /// Columns read at the same time hold no more unpacked, together, than
    /// the largest object; one that finds no room is given up.
    #[test]
    fn columns_beside_others_share_their_room() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
        let limits = crate::ReadLimits::new().max_object_bytes(100);
        let file = ReadOptions::new().limits(limits).open(data).expect("open");
        let beside = Beside::default();
        let [a, b, c] = [(); 3].map(|()| file.apart(Some(&beside)));
        let held = a.room(60).expect("room");
        assert!(b.room(40).expect("room").is_some());
        assert!(!b.crowded());
        let e = b.room(41).err().expect("no room");
        assert_eq!(e.kind(), crate::ErrorKind::LimitExceeded);
        assert!(b.crowded() && !a.crowded() && !c.crowded());
        assert!(c.room(u64::MAX).is_err());
        drop(held);
        assert!(a.room(100).is_ok());
        // Read alone, a column takes what it did.
        assert!(file.room(101).expect("alone").is_none());
        assert!(file.apart(None).room(101).expect("alone").is_none());
    }

    /// What a column given up for want of room is, it is read alone for: its
    /// values, or its own error.
    #[test]
    fn columns_without_room_are_read_again() {
        let options = TreeOptions::new().column_names(["a", "b", "c"]);
        let bytes = written("room", |f| {
            let mut t = f.tree::<(u64, u8, u64)>("t", options)?;
            t.extend((0..20_000).map(|i| (i, 1, i + 1)))?;
            t.finish()
        });
        let open = |limit| {
            let limits = crate::ReadLimits::new().max_object_bytes(limit);
            let options = ReadOptions::new().limits(limits);
            let file = options.open_source(bytes.clone()).expect("open");
            file.tree("t").expect("tree")
        };
        let largest = |tree: &crate::tree::Tree| {
            let before = tree.read_stats();
            tree.read("a", 0..1).expect("a basket");
            let after = tree.read_stats();
            assert_eq!(after.baskets - before.baskets, 1);
            after.bytes_decompressed - before.bytes_decompressed
        };
        let largest = largest(&open(1 << 30));
        let mut failed = 0;
        for limit in [largest, largest + 1000, largest / 2] {
            let read = |shared: bool| {
                read_all(open(limit).reader(), |handle, columns, runs| {
                    if shared {
                        return read_shared(handle, columns, runs, &[true; 3]);
                    }
                    read_in_turn(handle, columns, runs)
                })
            };
            let wanted = read(false);
            failed += usize::from(wanted[0].contains("limit"));
            pool(8).install(|| {
                for _ in 0..20 {
                    assert_eq!(read(true), wanted, "{limit}");
                }
            });
        }
        assert_eq!(failed, 1);
    }

    /// Bytes fetched once for each batch, when a thread begins it.
    struct Begun(Vec<u8>, Arc<Batches>);

    /// How many batches each thread of a pool is reading.
    #[derive(Default)]
    struct Batches([AtomicUsize; 4]);

    impl Batches {
        fn mine(&self) -> Option<&AtomicUsize> {
            self.0.get(rayon::current_thread_index()?)
        }
    }

    impl ReadAt for Begun {
        fn len(&self) -> std::io::Result<u64> {
            ReadAt::len(&self.0)
        }
        fn read_at(&self, range: Range<FileOffset>) -> std::io::Result<Bytes> {
            self.0.read_at(range)
        }
        fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> std::io::Result<Vec<Bytes>> {
            if let Some(mine) = self.1.mine() {
                let others = mine.fetch_add(1, Ordering::Relaxed);
                assert_eq!(others, 0, "a batch was begun inside another");
            }
            self.0.read_ranges(ranges)
        }
    }

    /// Of as many batches as threads or more, read in parallel, no thread
    /// begins one inside another to wait for its columns. These have a
    /// basket each: for several, a thread waits, and may begin one.
    #[test]
    fn no_batch_is_begun_waiting_for_columns() {
        const ENTRIES: u64 = 4096;
        type Eight = (u64, u64, u64, u64, u64, u64, u64, u64);
        let options = TreeOptions::new().column_names(["a", "b", "c", "d", "e", "f", "g", "h"]);
        let options = options.cluster_entries(ENTRIES);
        // Slow to unpack, that threads wait for one another.
        let lzma = crate::Compression::lzma::<1>();
        let bytes = compressed(lzma, "batches", |f| {
            let mut t = f.tree::<Eight>("t", options)?;
            let i = (0..16 * ENTRIES).map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40);
            t.extend(i.map(|i| (i, i, i, i, i, i, i, i)))?;
            t.finish()
        });
        let reading = Arc::new(Batches::default());
        let source = Begun(bytes, Arc::clone(&reading));
        let file = File::from_source(source).expect("open");
        let tree = file.tree("t").expect("tree");
        pool(4).install(|| {
            for batches in 4..=16 {
                let reader = tree.reader().limit(batches * ENTRIES);
                reader.par_batches().expect("batches").for_each(|batch| {
                    batch.expect("read");
                    let mine = reading.mine().expect("of the pool");
                    assert_eq!(mine.fetch_sub(1, Ordering::Relaxed), 1);
                });
            }
        });
    }

    fn ones(costs: &[(u64, usize)], threads: usize) -> Option<Vec<bool>> {
        let cost = |&(kib, pieces): &(u64, usize)| Cost {
            bytes: kib << 10,
            pieces,
            largest: 0,
        };
        on_one_thread(&costs.iter().map(cost).collect::<Vec<_>>(), threads)
    }

    #[test]
    fn columns_are_shared_out_by_what_they_cost() {
        // A basket each: together, however large one is.
        assert_eq!(ones(&[(100, 1); 3], 8), Some(vec![true; 3]));
        assert_eq!(ones(&[(900, 1), (1, 1)], 8), Some(vec![true; 2]));
        // One of several baskets, and most of the bytes, alone.
        assert_eq!(
            ones(&[(10, 1), (900, 8), (10, 1)], 8),
            Some(vec![true, false, true])
        );
        assert_eq!(
            ones(&[(10, 1), (900, 2), (10, 1)], 8),
            Some(vec![true, false, true])
        );
        // Alone too with fewer baskets than threads, with one other column
        // or a few like it: they are read as soon as by a thread each.
        assert_eq!(ones(&[(10, 1), (900, 7)], 8), None);
        assert_eq!(ones(&[(100, 15); 4], 16), None);
        // More columns than each has baskets: together.
        assert_eq!(ones(&[(100, 2); 2], 8), None);
        assert_eq!(ones(&[(100, 2); 3], 8), Some(vec![true; 3]));
        // As many as threads, or two for each: together.
        assert_eq!(ones(&[(100, 2); 8], 8), Some(vec![true; 8]));
        assert_eq!(ones(&[(100, 50); 16], 8), Some(vec![true; 16]));
        // A few more columns than threads: together, most threads would wait
        // for the last ones.
        for (columns, baskets, threads) in [
            (9, 8, 8),
            (9, 6, 8),
            (12, 8, 8),
            (5, 4, 4),
            (17, 16, 16),
            (20, 12, 16),
            (17, 16, 8),
        ] {
            let costs = vec![(100, baskets); columns];
            assert_eq!(ones(&costs, threads), None, "{columns} of {baskets}");
        }
        // Not if they have a basket or two each, or are many.
        assert_eq!(ones(&[(100, 1); 9], 8), Some(vec![true; 9]));
        assert_eq!(ones(&[(100, 2); 9], 8), Some(vec![true; 9]));
        for columns in [26, 863, 1504] {
            let costs = vec![(100, 3); columns];
            assert_eq!(ones(&costs, 16), Some(vec![true; columns]));
        }
        // Large ones in turn, beside many small ones together.
        let mut costs = vec![(100, 8); 9];
        costs.extend([(1, 1); 100]);
        let small = costs.iter().map(|&(kib, _)| kib == 1).collect();
        assert_eq!(ones(&costs, 8), Some(small));
        // The same if the smaller ones have several baskets: of two sizes, or
        // of three.
        let mut costs = vec![(40, 2); 9];
        costs[0] = (100, 8);
        let small = costs.iter().map(|&(kib, _)| kib == 40).collect();
        assert_eq!(ones(&costs, 8), Some(small));
        let mut costs = vec![(20, 2); 10];
        costs[..2].copy_from_slice(&[(100, 8), (40, 8)]);
        let small = costs.iter().map(|&(kib, _)| kib == 20).collect();
        assert_eq!(ones(&costs, 8), Some(small));
        // One large and one tiny: in turn.
        assert_eq!(ones(&[(900, 15), (1, 1)], 16), None);
        // Nine columns again, but nearly all of each is in one basket: in
        // turn they take nine rounds.
        let cost = Cost {
            bytes: 100 << 10,
            pieces: 5,
            largest: 90 << 10,
        };
        assert_eq!(on_one_thread(&[cost; 9], 8), Some(vec![true; 9]));
        // Nothing to share: one thread, few bytes, or one column that has any.
        assert_eq!(ones(&[(100, 1); 3], 1), None);
        assert_eq!(ones(&[(100, 1); 3], 2), Some(vec![true; 3]));
        assert_eq!(ones(&[(31, 1); 2], 8), None);
        assert_eq!(ones(&[(32, 1); 2], 8), Some(vec![true; 2]));
        assert_eq!(ones(&[(100, 1), (0, 0)], 8), None);
    }
}
