//! What a file may cost its reader: a crafted file opens in time and memory
//! in proportion to its records, and a directory is read from the source
//! once.

use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::Named;
use rhizoid_io::{
    DiagnosticKind, ErrorKind, File, FileOffset, FileWriter, ReadAt, ReadOptions, WriteOptions,
};

/// A file of one object, in memory.
fn small() -> Vec<u8> {
    // Tests run side by side: a directory for each call.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rhizoid-bounds-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("small.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("n", &Named::new("n", "t")).expect("put");
    let d = f.mkdir("a/b").expect("mkdir");
    d.put("m", &Named::new("m", "deep")).expect("put");
    f.finish().expect("close");
    let bytes = std::fs::read(&path).expect("read");
    std::fs::remove_dir_all(&dir).ok();
    bytes
}

/// A source that counts its reads and the bytes asked of it.
struct Counting {
    bytes: Vec<u8>,
    reads: Arc<AtomicU64>,
    asked: Arc<AtomicU64>,
}

impl ReadAt for Counting {
    fn len(&self) -> io::Result<u64> {
        ReadAt::len(&self.bytes)
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<bytes::Bytes> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.asked.fetch_add(
            range.end.get().saturating_sub(range.start.get()),
            Ordering::Relaxed,
        );
        self.bytes.read_at(range)
    }
}

fn counting(bytes: Vec<u8>) -> (Counting, Arc<AtomicU64>, Arc<AtomicU64>) {
    let (reads, asked) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    (
        Counting {
            bytes,
            reads: Arc::clone(&reads),
            asked: Arc::clone(&asked),
        },
        reads,
        asked,
    )
}

/// A megabyte of gap markers after an unclosed file is recovered with a
/// handful of reads: a marker shorter than itself ends the walk, and gaps
/// that touch are one.
#[test]
fn a_tail_of_gap_markers_costs_a_few_reads() {
    for marker in [
        [0xFF_u8; 4],
        (-4_i32).to_be_bytes(),
        (-64_i32).to_be_bytes(),
    ] {
        let mut bytes = small();
        for _ in 0..(1 << 18) {
            bytes.extend_from_slice(&marker);
        }
        // fEND past the file: it reads as one that was not closed.
        bytes[12..16].copy_from_slice(&0x7FFF_FFF0_u32.to_be_bytes());
        let len = u64::try_from(bytes.len()).expect("len");
        let (source, reads, asked) = counting(bytes);
        let file = File::from_source(source, ReadOptions::new()).expect("recovered");
        assert_eq!(file.diagnostics()[0].kind(), DiagnosticKind::Recovered);
        assert!(file.keys().any(|k| k.name() == "n"), "{marker:?}");
        // The walker reads ahead 64 KiB at a time: no read for each marker.
        assert!(
            reads.load(Ordering::Relaxed) < 64,
            "{marker:?}: {reads:?} reads"
        );
        assert!(
            asked.load(Ordering::Relaxed) < 3 * len,
            "{marker:?}: {asked:?} bytes"
        );
    }
}

/// A size no file bears out is refused before the source is asked for it.
#[test]
fn sizes_past_the_end_are_not_asked_of_the_source() {
    let mut bytes = small();
    // fNbytesKeys of the root directory: after the TFile key and the name.
    let nbytes_name =
        usize::try_from(u32::from_be_bytes(bytes[28..32].try_into().expect("4"))).expect("fits");
    let at = 100 + nbytes_name + 10;
    bytes[at..at + 4].copy_from_slice(&0x7FFF_FFFF_u32.to_be_bytes());
    let len = u64::try_from(bytes.len()).expect("len");
    let (source, _, asked) = counting(bytes.clone());
    let file = File::from_source(source, ReadOptions::new()).expect("recovered");
    assert_eq!(file.diagnostics()[0].kind(), DiagnosticKind::Recovered);
    assert!(
        asked.load(Ordering::Relaxed) < 64 * len,
        "{asked:?} bytes asked"
    );

    let strict = ReadOptions::default().strictness(rhizoid_io::Strictness::Strict);
    let e = File::from_source(bytes, strict).expect_err("strict");
    assert_eq!(e.kind(), ErrorKind::Strict);
    assert!(e.to_string().contains("past the end of the file"), "{e}");
}

/// A subdirectory is read from the source once: objects under it are then
/// one read each.
#[test]
fn directories_are_read_once() {
    let (source, reads, _) = counting(small());
    let file = File::from_source(source, ReadOptions::new()).expect("open");
    let first: Named = file.get("a/b/m").expect("first");
    let after_first = reads.load(Ordering::Relaxed);
    for _ in 0..10 {
        let again: Named = file.get("a/b/m").expect("again");
        assert_eq!(again.title(), first.title());
    }
    // Ten more reads of the object: its record each time, nothing else.
    assert_eq!(reads.load(Ordering::Relaxed) - after_first, 10);
    assert_eq!(file.root().subdir("a/b").expect("subdir").keys().count(), 1);
    assert_eq!(reads.load(Ordering::Relaxed) - after_first, 10);
}

/// Keys are found by name and cycle as they always were: the highest cycle
/// without one, `NotFound` for a name that only starts another.
#[test]
fn keys_are_found_by_name_and_cycle() {
    let dir = std::env::temp_dir().join(format!("rhizoid-bounds-keys-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("cycles.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    for (name, title) in [
        ("b", "b1"),
        ("a", "a1"),
        ("b", "b2"),
        ("ab", "ab1"),
        ("b", "b3"),
    ] {
        f.put(name, &Named::new(name, title)).expect("put");
    }
    f.finish().expect("close");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let title = |p: &str| file.get::<Named>(p).map(|n| n.title().to_owned());
    assert_eq!(title("b").expect("b"), "b3");
    assert_eq!(title("b;1").expect("b;1"), "b1");
    assert_eq!(title("b;2").expect("b;2"), "b2");
    assert_eq!(title("a").expect("a"), "a1");
    assert_eq!(title("ab").expect("ab"), "ab1");
    assert_eq!(
        title("b;4").expect_err("no cycle").kind(),
        ErrorKind::NotFound
    );
    assert_eq!(title("").expect_err("empty").kind(), ErrorKind::NotFound);
    assert_eq!(title("c").expect_err("missing").kind(), ErrorKind::NotFound);
    let root = file.root();
    assert_eq!(root.key("b", None).expect("key").cycle(), 3);
    assert_eq!(root.key("b", Some(2)).expect("key").cycle(), 2);
    assert!(root.key("aa", None).is_none());
    std::fs::remove_dir_all(&dir).ok();
}

/// `check` counts every record, reads the compressed ones through, and
/// takes an `RNTuple`'s blobs as they are: damage in an object is found.
#[test]
fn check_counts_records_and_finds_damage() {
    #[derive(rhizoid_io::Root)]
    struct Entry {
        x: i32,
    }
    let dir = std::env::temp_dir().join(format!("rhizoid-bounds-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let write = |name: &str, ntuple: bool| {
        let path = dir.join(name);
        let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
        let axis = rhizoid_io::objects::Axis::uniform(2000, 0.0, 1.0).expect("axis");
        let big = rhizoid_io::objects::Hist1::<f64>::new("big", "zeros", axis);
        f.put("big", &big).expect("put");
        if ntuple {
            let mut w = f
                .rntuple::<Entry>("nt", RNTupleOptions::new())
                .expect("rntuple");
            for x in 0..100 {
                w.fill(&Entry { x }).expect("fill");
            }
            w.finish().expect("finish");
        }
        f.finish().expect("close");
        std::fs::read(&path).expect("read")
    };
    let check = |bytes: Vec<u8>| {
        File::from_source(bytes, ReadOptions::new())
            .expect("open")
            .check()
            .expect("check")
    };
    let plain = check(write("plain.root", false));
    assert!(plain.is_ok(), "{plain:?}");
    // The histogram of zeros, at least, is compressed.
    assert!(plain.compressed >= 1, "{plain:?}");

    // An RNTuple adds its anchor and its blobs: header, pages, page list,
    // footer.
    let bytes = write("ntuple.root", true);
    let with_ntuple = check(bytes.clone());
    assert!(with_ntuple.is_ok(), "{with_ntuple:?}");
    assert!(with_ntuple.records >= plain.records + 5, "{with_ntuple:?}");
    assert!(with_ntuple.compressed >= 1, "{with_ntuple:?}");

    // A byte of the compressed histogram, changed.
    let file = File::from_source(bytes.clone(), ReadOptions::new()).expect("open");
    let key = file.keys().find(|k| k.name() == "big").expect("big");
    let last = usize::try_from(key.offset().get() + u64::from(key.stored_len())).expect("fits") - 4;
    let mut damaged = bytes;
    damaged[last] ^= 0xFF;
    let report = check(damaged);
    assert_eq!(report.errors.len(), 1, "{report:?}");
    assert_eq!(report.errors[0].0, key.offset());
    std::fs::remove_dir_all(&dir).ok();
}
