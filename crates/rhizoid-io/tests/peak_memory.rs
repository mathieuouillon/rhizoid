//! What reading batches of a tree holds in memory at most. One test, which
//! has the process to itself: it measures all of it.

#![cfg(target_os = "linux")]

use std::path::Path;

use rhizoid_io::read::{BatchSize, EntrySelection};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{Compression, File, FileWriter, ReadLimits, ReadOptions, WriteOptions};

const MIB: u64 = 1 << 20;
/// The entries of a basket, and of a cluster.
const ENTRIES: u64 = 16;
/// The values of an entry: a basket is 8 MiB.
const VALUES: usize = 1 << 16;

/// A field of `/proc/self/status`, in bytes.
fn status(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("status");
    let line = status.lines().find(|l| l.starts_with(field));
    let kib = line.and_then(|l| l.split_whitespace().nth(1));
    kib.expect("the field").parse::<u64>().expect("a number") << 10
}

/// The most memory `f` takes, beside what is taken when it begins: what was
/// freed before, but is still the process's, hides as much of it.
fn peak(f: impl FnOnce()) -> u64 {
    std::fs::write("/proc/self/clear_refs", "5").expect("the peak forgotten");
    let before = status("VmRSS:");
    f();
    status("VmHWM:").saturating_sub(before)
}

type X = Vec<f64>;
type Row = (X, X, X, X, X, X, X, X);

fn write(path: &Path) {
    let options = WriteOptions::new().compression(Compression::zlib::<1>());
    let f = FileWriter::create(path, options).expect("create");
    let options = TreeOptions::new()
        .column_names(["a", "b", "c", "d", "e", "g", "h", "i"])
        .cluster_entries(ENTRIES)
        .basket_bytes(9 << 20);
    // Mostly zeros: small in the file, but not too small to share.
    let one: Vec<f64> = (0..VALUES)
        .map(|k| f64::from(u32::from(k % 64 == 0)) * f64::from(u32::try_from(k).expect("small")))
        .collect();
    let mut t = f.tree::<Row>("t", options).expect("tree");
    // Three clusters, the last of one entry.
    t.extend((0..=2 * ENTRIES).map(|_| {
        let x = || one.clone();
        (x(), x(), x(), x(), x(), x(), x(), x())
    }))
    .expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
}

#[test]
fn batches_hold_what_the_limits_say() {
    let name = format!("rhizoid-peak-{}.root", std::process::id());
    let path = std::env::temp_dir().join(name);
    write(&path);
    // Reads the first entry of each of `clusters`, a batch each.
    let read = |threads: usize, limit: u64, clusters: u64| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build();
        let limits = ReadLimits::new().max_object_bytes(limit);
        let file = File::open(&path, ReadOptions::new().limits(limits)).expect("open");
        let tree = file.tree("t").expect("tree");
        let entries: Vec<u64> = (0..clusters).map(|c| c * ENTRIES).collect();
        let reader = tree
            .reader()
            .selection(EntrySelection::from_entry_list(&entries))
            .batch_size(BatchSize::entries(1))
            .build()
            .expect("reader");
        pool.expect("a pool").install(|| {
            for batch in reader {
                assert_eq!(batch.expect("read").len(), 1);
            }
        });
    };
    // A batch is 4 MiB of values, an unpacked basket 8 MiB.
    let one = peak(|| read(1, 1 << 30, 1));
    assert!(one < 32 * MIB, "{one}: baskets were kept for no batch");
    // Columns read together keep to the limit of one.
    let together = peak(|| read(8, 9 * MIB, 1));
    assert!(together < 32 * MIB, "{together}: the limit is 9 MiB");
    // Baskets kept from the batch before are 64 MiB, and those for the next
    // as many: together within the limit.
    let kept = peak(|| read(1, 68 * MIB, 3));
    assert!(kept < 92 * MIB, "{kept}: the limit is 68 MiB");
    std::fs::remove_file(&path).ok();
}
