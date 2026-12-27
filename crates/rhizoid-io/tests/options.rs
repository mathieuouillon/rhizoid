//! A call that opens or makes a file takes no options; the options make it
//! when something is set. Each of the options' methods does what they say,
//! which one that lost them on the way would not, and the short form beside
//! it does what the default ones say.

#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;

use rhizoid_io::io::{FileOffset, MemorySink, WriteAt};
use rhizoid_io::objects::Named;
use rhizoid_io::{
    Chain, CompactOptions, Datime, ErrorKind, File, FileWriter, MergeOptions, RNTupleChain,
    RNTupleOptions, ReadLimits, ReadOptions, Repeated, Result, Strictness, Tree, TreeOptions,
    UpdateOptions, WriteOptions,
};

#[cfg(any(feature = "http", feature = "xrootd", feature = "dcap"))]
mod support;
#[path = "support/temp_dir.rs"]
mod temp_dir;

use temp_dir::TempDir;

/// A file of a tree `t` and an `RNTuple` `n`, not closed if `cut`.
fn bytes(cut: bool) -> Vec<u8> {
    let sink = MemorySink::new();
    let f = FileWriter::create_in(sink.clone(), "f.root").expect("create");
    f.put_tree("t", [("x", vec![1, 2].into())], TreeOptions::new())
        .expect("tree");
    f.put_rntuple("n", [("x", vec![1, 2].into())], RNTupleOptions::new())
        .expect("ntuple");
    if cut {
        f.abort().expect("abort");
    } else {
        f.finish().expect("finish");
    }
    sink.to_vec()
}

fn strict() -> ReadOptions {
    ReadOptions::new().strictness(Strictness::Strict)
}

fn is_recovered(file: Result<File>) {
    let file = file.expect("recovered");
    assert_eq!(file.diagnostics().len(), 1, "{:?}", file.diagnostics());
    assert!(file.contains("t"));
}

fn is_refused<T: std::fmt::Debug>(opened: Result<T>) {
    assert_eq!(opened.expect_err("strict").kind(), ErrorKind::Strict);
}

#[test]
fn reading_options_reach_a_file() {
    let dir = TempDir::new("options-read");
    let path = dir.path("cut.root");
    std::fs::write(&path, bytes(true)).expect("write");

    is_recovered(File::open(&path));
    is_refused(strict().open(&path));
    is_recovered(File::from_source(bytes(true)));
    is_refused(strict().open_source(bytes(true)));
}

/// As a `file:` URL, the one that needs no server.
#[cfg(all(unix, any(feature = "http", feature = "xrootd", feature = "dcap")))]
#[test]
fn reading_options_reach_a_url() {
    let dir = TempDir::new("options-url");
    let path = dir.path("cut.root");
    std::fs::write(&path, bytes(true)).expect("write");
    let url = format!("file://{}", path.display());

    is_recovered(File::open_url(&url));
    is_refused(strict().open_url(&url));
}

/// Each scheme has an arm of its own in `open_url`, and each must keep the
/// options: how the file is read, and what only a remote one uses.
#[cfg(any(feature = "http", feature = "xrootd", feature = "dcap"))]
mod served {
    use std::sync::atomic::Ordering;

    use rhizoid_io::Compression;
    use rhizoid_io::io::CoalesceOptions;

    use super::*;

    /// A file not closed, and one whose tree `t` has the baskets of `x` and
    /// of the small `gap` in turn.
    fn files() -> Vec<(String, Vec<u8>)> {
        let sink = MemorySink::new();
        let f = WriteOptions::new()
            .compression(Compression::NONE)
            .create_in(sink.clone(), "gaps.root")
            .expect("create");
        let columns = [
            ("x", vec![0.5_f64; 3000].into()),
            ("gap", vec![1_i8; 3000].into()),
        ];
        f.put_tree("t", columns, TreeOptions::new().cluster_entries(300))
            .expect("tree");
        f.finish().expect("finish");
        vec![
            ("cut.root".to_owned(), bytes(true)),
            ("gaps.root".to_owned(), sink.to_vec()),
        ]
    }

    fn strictness_reaches(url: &str) {
        is_recovered(File::open_url(url));
        is_refused(strict().open_url(url));
    }

    /// What reading `x` of `gaps.root` at `url` adds to `count`: with the
    /// default options, which read over the gaps, and with none merged.
    fn merged_and_not(url: &str, count: impl Fn() -> u64) -> (u64, u64) {
        let added = |options: ReadOptions| {
            let file = options.open_url(url).expect("open");
            let tree = file.tree("t").expect("tree");
            let x = tree.column::<f64>("x").expect("x");
            let before = count();
            assert_eq!(x.read(..).expect("read"), vec![0.5; 3000]);
            count() - before
        };
        let apart = CoalesceOptions::new().max_gap(0);
        (
            added(ReadOptions::new()),
            added(ReadOptions::new().coalesce(apart)),
        )
    }

    #[cfg(feature = "http")]
    #[test]
    fn reading_options_reach_http_and_dav_urls() {
        use std::time::Duration;

        use rhizoid_io::io::{HttpOptions, HttpPoolOptions};

        let server = support::server::Server::start(files());
        let b = &server.behaviour;
        for scheme in ["http", "dav"] {
            let url = |name| server.url(name).replacen("http", scheme, 1);
            strictness_reaches(&url("cut.root"));

            let gaps = url("gaps.root");
            let (merged, apart) = merged_and_not(&gaps, || b.range_bytes.load(Ordering::Relaxed));
            assert!(apart < merged, "{scheme}: {apart} bytes, {merged} merged");

            // One failure: tried again by default, and not with no retries.
            let once = || ReadOptions::new().http(HttpOptions::new().retries(0));
            b.fail_next.store(1, Ordering::Relaxed);
            File::open_url(&gaps).expect("tried again");
            b.fail_next.store(1, Ordering::Relaxed);
            let e = once().open_url(&gaps).expect_err("one failure");
            assert!(e.to_string().contains("after 0 retries"), "{scheme}: {e}");
            assert_eq!(b.fail_next.load(Ordering::Relaxed), 0);

            // No server answers in a nanosecond.
            let pool = HttpPoolOptions::new().timeout(Duration::from_nanos(1));
            once().open_url(&gaps).expect("in time");
            let e = once().http_pool(pool).open_url(&gaps);
            assert_eq!(e.expect_err("too late").kind(), ErrorKind::Io, "{scheme}");
        }
    }

    /// The ranges of one read that are not merged go in a vector read.
    #[cfg(feature = "xrootd")]
    #[test]
    fn reading_options_reach_a_root_url() {
        let server = support::xrootd_server::Server::start(files());
        strictness_reaches(&server.url("cut.root"));
        let readvs = || server.behaviour.readvs.load(Ordering::Relaxed);
        assert_eq!(merged_and_not(&server.url("gaps.root"), readvs), (0, 1));
    }

    /// As over XRootD.
    #[cfg(feature = "dcap")]
    #[test]
    fn reading_options_reach_a_dcap_url() {
        let server = support::dcap_server::Server::start(files());
        strictness_reaches(&server.url("cut.root"));
        let readvs = || {
            let n = server.behaviour.readvs.load(Ordering::Relaxed);
            u64::try_from(n).expect("few")
        };
        assert_eq!(merged_and_not(&server.url("gaps.root"), readvs), (0, 1));
        server.check();
    }
}

/// The second file is the one not closed: each is opened with the options,
/// not only the first.
#[test]
fn reading_options_reach_every_file_of_a_chain() {
    let dir = TempDir::new("options-chain");
    let paths = [dir.path("run1.root"), dir.path("run2.root")];
    std::fs::write(&paths[0], bytes(false)).expect("write");
    std::fs::write(&paths[1], bytes(true)).expect("write");
    let pattern = dir.path("run*.root");

    for chain in [Chain::open(&paths, "t"), Chain::glob(&pattern, "t")] {
        assert_eq!(chain.expect("chain").num_entries().expect("entries"), 4);
    }
    let globbed: Result<Chain> = strict().glob_chain(&pattern, "t");
    for chain in [strict().open_chain::<Tree>(&paths, "t"), globbed] {
        is_refused(chain.expect("the first is whole").num_entries());
    }
    // The type asked for says what it is made of.
    let ntuples: RNTupleChain = strict().open_chain(&paths[..1], "n").expect("ntuples");
    assert_eq!(ntuples.num_entries().expect("entries"), 2);
}

#[test]
fn writing_options_reach_a_file() {
    let dir = TempDir::new("options-write");
    let path = dir.path("f.root");
    let titled = || WriteOptions::new().title("a title");

    let title = |f: FileWriter, path: &Path| {
        f.finish().expect("finish");
        File::open(path).expect("open").title().to_owned()
    };
    assert_eq!(title(FileWriter::create(&path).expect("create"), &path), "");
    assert_eq!(
        title(titled().create(&path).expect("create"), &path),
        "a title"
    );

    let sink = MemorySink::new();
    let f = titled().create_in(sink.clone(), "f.root").expect("create");
    f.finish().expect("finish");
    let file = File::from_source(sink.to_vec()).expect("open");
    assert_eq!((file.name(), file.title()), ("f.root", "a title"));
}

/// Whether what an update of `file` wrote has the date of reproducible files.
fn is_dated_one(update: FileWriter, file: impl FnOnce() -> File) -> bool {
    update.put("added", &Named::new("added", "")).expect("put");
    update.finish().expect("finish");
    let file = file();
    let key = file.keys().find(|k| k.name() == "added").expect("added");
    key.datime() == Datime::REPRODUCIBLE
}

#[test]
fn updating_options_reach_a_file() {
    let dir = TempDir::new("options-update");
    let reproducible = UpdateOptions::new().reproducible(true);
    for (name, options) in [("a.root", None), ("b.root", Some(reproducible))] {
        let path = dir.path(name);
        std::fs::write(&path, bytes(false)).expect("write");
        let f = match options {
            None => FileWriter::update(&path),
            Some(options) => options.update(&path),
        };
        let one = is_dated_one(f.expect("update"), || File::open(&path).expect("open"));
        assert_eq!(one, options.is_some());

        let sink = MemorySink::new();
        sink.clone()
            .write_all_at(FileOffset::new(0), &bytes(false))
            .expect("write");
        let f = match options {
            None => FileWriter::update_in(bytes(false), sink.clone()),
            Some(options) => options.update_in(bytes(false), sink.clone()),
        };
        let one = is_dated_one(f.expect("update"), || {
            File::from_source(sink.to_vec()).expect("open")
        });
        assert_eq!(one, options.is_some());
    }
}

#[test]
fn merging_and_compacting_options_reach_the_copy() {
    let dir = TempDir::new("options-copy");
    let (a, b, to) = (dir.path("a.root"), dir.path("b.root"), dir.path("to.root"));
    for (path, title) in [(&a, "of a"), (&b, "of b")] {
        let f = FileWriter::create(path).expect("create");
        f.put("note", &Named::new("note", title)).expect("put");
        f.put_tree("t", [("x", vec![1, 2].into())], TreeOptions::new())
            .expect("tree");
        f.finish().expect("finish");
    }

    let e = rhizoid_io::merge([&a, &b], &to).expect_err("two notes");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    let len = MergeOptions::new()
        .repeated(Repeated::First)
        .merge([&a, &b], &to)
        .expect("merge");
    assert_eq!(len, std::fs::metadata(&to).expect("merged").len());
    let note: Named = File::open(&to).expect("open").get("note").expect("note");
    assert_eq!(note.title(), "of a");

    let tight = ReadOptions::new().limits(ReadLimits::new().max_object_bytes(100));
    let e = CompactOptions::new()
        .read(tight)
        .compact(&a, &to)
        .expect_err("a tree is larger");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    let len = rhizoid_io::compact(&a, &to).expect("compact");
    assert_eq!(len, std::fs::metadata(&to).expect("compacted").len());
}

/// The options are given by value, so a task can be spawned with them.
#[cfg(feature = "async")]
#[test]
fn reading_options_reach_an_async_file() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    /// Bytes in memory are ready at once.
    fn now<T>(future: impl Future<Output = T>) -> T {
        let mut cx = Context::from_waker(Waker::noop());
        let polled = std::pin::pin!(future).poll(&mut cx);
        let done = match polled {
            Poll::Ready(done) => Some(done),
            Poll::Pending => None,
        };
        done.expect("bytes in memory are ready")
    }
    fn spawned<F: Future + Send + 'static>(future: F) -> F {
        future
    }

    let file = now(spawned(File::open_async(bytes(true)))).expect("recovered");
    assert_eq!(file.diagnostics().len(), 1);
    is_refused(now(spawned(strict().open_async(bytes(true)))));
    let file = now(File::open_local_async(bytes(true))).expect("recovered");
    assert_eq!(file.diagnostics().len(), 1);
    is_refused(now(strict().open_local_async(bytes(true))));
}
