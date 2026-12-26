//! Inputs the fuzz targets (`fuzz/`) found, replayed on every test run: each
//! file in `tests/data/fuzz` is opened as a ROOT file and read in full, as
//! the `open_file` target reads it. Errors are fine; a panic, an abort or an
//! unbounded allocation is the bug the input once triggered. With `async`,
//! trees also read the same both ways, as the `sources_agree` target checks.
//!
//! Fuzz builds skip checksum verification, so most findings carry checksums
//! that no longer match. Replay them as the fuzzer ran them, in a build
//! with `--cfg fuzzing` (as CI does); a normal build stops at the checksum:
//!
//! ```text
//! RUSTFLAGS="--cfg fuzzing" cargo test -p rhizoid-io --features async,_fuzz --test fuzz_regressions
//! ```
//!
//! To add one: copy the artifact `cargo fuzz` wrote
//! (`fuzz/artifacts/<target>/crash-…`) here under a name saying what it hit.
//! An input of a target that decodes bytes other than a whole file is named
//! after its target, `<target>-<what it hit>.bin` (one of [`TARGETS`]), and,
//! with the `_fuzz` feature, is also given to that target's entry point
//! (`rhizoid_io::__fuzz`). An input that is not a ROOT file must be named so.
//! Those of `update_ops` are structured (`Arbitrary`), not bytes: they are
//! kept here, but nothing here runs them, only the nightly does.

#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;

use rhizoid_io::{Directory, File, ReadLimits, ReadOptions};

const MAX_ENTRIES: u64 = 4096;

fn read_everything(data: Vec<u8>) {
    let options = ReadOptions::default().limits(ReadLimits::untrusted().max_object_bytes(8 << 20));
    let Ok(file) = File::from_source(data, options) else {
        return;
    };
    let _ = file.diagnostics();
    let _ = file.streamer_infos();
    let _ = file.check();
    walk(&file, &file.root(), 0);
}

fn walk(file: &File, dir: &Directory, depth: usize) {
    let keys: Vec<(String, String, u16, bool)> = dir
        .keys()
        .map(|k| {
            (
                k.name().to_owned(),
                k.class_name().to_owned(),
                k.cycle(),
                k.is_directory(),
            )
        })
        .collect();
    for (name, class, cycle, is_dir) in keys.into_iter().take(64) {
        let path = if dir.path().is_empty() {
            format!("{name};{cycle}")
        } else {
            format!("{}/{name};{cycle}", dir.path())
        };
        let _ = dir.read_raw(&name);
        if is_dir {
            if depth < 4
                && let Ok(sub) = dir.subdir(&name)
            {
                walk(file, &sub, depth + 1);
            }
            continue;
        }
        let _ = file.get_dyn(&path);
        if matches!(class.as_str(), "TTree" | "TNtuple" | "TNtupleD")
            && let Ok(tree) = file.tree(&path)
        {
            let n = tree.len().min(MAX_ENTRIES);
            for b in tree.readable_branches() {
                let _ = tree.read(b.unique_name(), 0..n);
            }
        }
        if class == "ROOT::RNTuple"
            && let Ok(nt) = file.rntuple(&path)
        {
            let n = nt.len().min(MAX_ENTRIES);
            for f in nt.fields() {
                let _ = nt.read(f.name(), 0..n);
                // A whole read too: the entry count is the file's claim.
                let _ = nt.read(f.name(), ..);
            }
        }
    }
}

/// The targets whose inputs here are not whole ROOT files, by the prefix
/// of their names (`<target>-…`). `update_ops` takes structured input
/// (`Arbitrary`), which is not replayed here: only the nightly runs it.
/// `rntuple_pages` does too, and has no input here.
const TARGETS: [&str; 13] = [
    "basket",
    "compact",
    "dcap_replies",
    "decompress",
    "gsi_answer",
    "nested",
    "records",
    "rntuple_envelopes",
    "streamer_infos",
    "update_ops",
    "xrootd_responses",
    "zstd_frames",
    "zstd_levels",
];

/// The target an input is of, by its name: `None` for `open_file`'s.
fn target_of(path: &Path) -> Option<&'static str> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    TARGETS.into_iter().find(|t| {
        name.strip_prefix(t)
            .is_some_and(|rest| rest.starts_with('-'))
    })
}

/// An input of a target of bytes other than a whole file, given to it as
/// the target does.
#[cfg(feature = "_fuzz")]
fn replay_target(path: &Path, data: &[u8]) {
    use rhizoid_io::__fuzz;
    match target_of(path) {
        Some("basket") => __fuzz::basket(data),
        Some("compact") => __fuzz::compact(data),
        #[cfg(feature = "dcap")]
        Some("dcap_replies") => __fuzz::dcap_replies(data),
        Some("decompress") => __fuzz::decompress(data),
        #[cfg(feature = "xrootd-gsi")]
        Some("gsi_answer") => __fuzz::gsi_answer(data),
        Some("nested") => match data.split_first() {
            Some((0..128, rest)) => __fuzz::nested_objects(rest),
            Some((_, rest)) => __fuzz::nested_ntuple(rest),
            None => {}
        },
        Some("records") => __fuzz::records(data),
        Some("rntuple_envelopes") => __fuzz::rntuple_envelopes(data),
        Some("streamer_infos") => __fuzz::streamer_infos(data),
        #[cfg(feature = "xrootd")]
        Some("xrootd_responses") => __fuzz::xrootd_responses(data),
        Some("zstd_frames") => drop(__fuzz::zstd_frames(data)),
        Some("zstd_levels") => __fuzz::zstd_levels(data),
        _ => {}
    }
}

#[cfg(not(feature = "_fuzz"))]
fn replay_target(_: &Path, _: &[u8]) {}

#[test]
fn every_fuzz_finding_reads_without_crashing() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/fuzz");
    let mut n = 0;
    for entry in std::fs::read_dir(&dir).expect("tests/data/fuzz") {
        let path = entry.expect("entry").path();
        let data = std::fs::read(&path).expect("read");
        assert!(
            data.starts_with(b"root") || target_of(&path).is_some(),
            "{} is not a ROOT file, nor named after a target ({TARGETS:?}-…)",
            path.display()
        );
        replay_target(&path, &data);
        read_everything(data);
        n += 1;
    }
    assert!(n > 0, "no fuzz findings in {}", dir.display());
}

/// What `sources_agree` found (2026-12-13): of two lists in lists, 63 and 65
/// deep, read without threads, the deeper one was read through one source
/// and refused through the next. `AddressSanitizer` kept the locals on the heap, where their
/// addresses do not tell how deep a read is (the nightly now turns that
/// off, `detect_stack_use_after_return=0`). On a stack, the answer is the
/// same through every source, however often it is asked, and however deep
/// the caller is.
#[test]
fn deep_lists_read_the_same_every_time() {
    use rhizoid_io::ReadAt;
    use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadCache};

    /// Runs `f` about `kib` KiB further down the stack.
    fn below(kib: usize, f: &dyn Fn() -> Vec<String>) -> Vec<String> {
        let frame = std::hint::black_box([0_u8; 1024]);
        let out = match kib {
            0 => f(),
            n => below(n - 1, f),
        };
        std::hint::black_box(&frame);
        out
    }
    fn read(source: impl ReadAt + 'static) -> Vec<String> {
        let options = ReadOptions::default().limits(ReadLimits::untrusted());
        let file = File::from_source(source, options).expect("opens");
        let lists = ["deep63", "deep65"].map(|name| {
            file.get_dyn(name)
                .map(|o| o.class().to_owned())
                .map_err(|e| e.kind())
        });
        lists.iter().map(|list| format!("{list:?}")).collect()
    }

    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    for name in ["root_deep_lists.root", "fuzz/sources_agree-deep-lists.bin"] {
        let data = std::fs::read(data.join(name)).expect("read");
        let reads = move || {
            let all = || {
                let mut answers = read(data.clone());
                answers.extend(read(ReadCache::new(data.clone())));
                answers.extend(read(Coalesce::new(data.clone(), CoalesceOptions::new())));
                answers
            };
            let first = all();
            // Two lists through each source.
            assert_eq!(first[..2], first[2..4], "{name}: through the read cache");
            assert_eq!(
                first[..2],
                first[4..],
                "{name}: through the coalescing source"
            );
            for kib in [0, 300, 0, 1000] {
                for _ in 0..10 {
                    assert_eq!(below(kib, &all), first, "{name}: {kib} KiB further down");
                }
            }
            first
        };
        let spawned = std::thread::Builder::new()
            .name("rhizoid-test-deep-lists".to_owned())
            .stack_size(16 << 20)
            .spawn(reads)
            .expect("spawn");
        let answers = spawned.join().expect("the same answers");
        // A debug build's frames are larger, and may not fit.
        for answer in answers {
            assert!(
                matches!(answer.as_str(), r#"Ok("TList")"# | "Err(LimitExceeded)"),
                "{name}: {answer}"
            );
        }
    }
}

/// Every branch of every tree, read synchronously and through the async
/// API: the same columns, or errors of the same kind.
#[cfg(feature = "async")]
#[test]
fn every_fuzz_finding_reads_the_same_async() {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    // The bytes are in memory: every future is ready when polled.
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = pin!(f);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    let options =
        || ReadOptions::default().limits(ReadLimits::untrusted().max_object_bytes(8 << 20));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/fuzz");
    let mut compared = 0;
    for entry in std::fs::read_dir(&dir).expect("tests/data/fuzz") {
        let path = entry.expect("entry").path();
        let data = std::fs::read(&path).expect("read");
        let (Ok(sync), Ok(file)) = (
            File::from_source(data.clone(), options()),
            block_on(File::open_async(data, options())),
        ) else {
            continue;
        };
        for key in sync.keys().filter(|k| k.class_name() == "TTree").take(32) {
            let key = format!("{};{}", key.name(), key.cycle());
            let (Ok(tree), Ok(atree)) = (sync.tree(&key), block_on(file.tree(&key))) else {
                continue;
            };
            let n = tree.len().min(1024);
            for b in tree.readable_branches() {
                let want = tree.read(b.unique_name(), 0..n).map_err(|e| e.kind());
                let got = block_on(atree.read(b.unique_name(), 0..n)).map_err(|e| e.kind());
                // The async API stops reads of too many dependent requests.
                if !matches!(got, Err(rhizoid_io::ErrorKind::LimitExceeded)) {
                    let name = path.display();
                    assert_eq!(
                        format!("{got:?}"),
                        format!("{want:?}"),
                        "{name} {}",
                        b.unique_name()
                    );
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 0, "no branch compared");
}

/// What `sources_agree` found slow (12 s on the nightly, 2026-12-10): a
/// tree whose branches each read past their byte count, into the next.
/// Each went back to where its count says it ends and the next read again
/// what was read, twice at each level of branches: 60 ms for each read of
/// a file of 97 KB whose objects' buffer is 15 KB, past 8 MB of objects. Going back over more than the buffer's
/// bytes a few times is refused, at once.
#[test]
fn objects_reading_past_their_byte_counts_are_not_read_over_and_over() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/fuzz/tree-objects-reading-past-their-byte-counts.bin");
    let data = std::fs::read(path).expect("read");
    // Its objects nest deep: read as deep as they go, to the bytes read
    // again.
    let options = ReadOptions::default()
        .limits(ReadLimits::untrusted().max_object_bytes(8 << 20))
        .deep_threads(true);
    let file = File::from_source(data, options).expect("opens");
    let start = std::time::Instant::now();
    for _ in 0..20 {
        let e = file.get_dyn("boxes_split;1").expect_err("damaged");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::LimitExceeded, "{e}");
        let message = e.to_string();
        // How far it went, and where it stopped, depend on the order
        // things are read in; the bound is the file's.
        assert!(
            message.starts_with("objects read past their byte counts and went back over "),
            "{message}"
        );
        assert!(
            message.contains(
                " bytes to read them again, more than 125004 for a buffer of 14867 bytes: the \
                 byte counts are damaged (last in "
            ),
            "{message}"
        );
        assert!(
            message.contains(
                " of the buffer); `ReadOptions::strictness(Strictness::Strict)` names the first one"
            ),
            "{message}"
        );
    }
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(5), "{took:?}");
}
