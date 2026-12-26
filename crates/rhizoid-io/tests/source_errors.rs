//! A source that fails (a lost connection, a refused request) is an error
//! of the call that read it, never damage of the file: opening does not
//! recover from it, recovery does not end at it, and `check` and updates do
//! not go on without what was not read. Damaged bytes still recover.

#![cfg(not(target_arch = "wasm32"))]

use std::error::Error as _;
use std::io;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use rhizoid_io::io::{FileOffset, MemorySink, ReadAt};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::{
    Compression, DiagnosticKind, ErrorKind, File, FileWriter, ReadOptions, Result, Strictness,
    UpdateOptions, WriteOptions,
};
use rhizoid_source::Bytes;

/// What a source may say, and the kind of the error it becomes.
const KINDS: [(io::ErrorKind, ErrorKind); 8] = [
    // A body cut short: the kind a truncated file has too.
    (io::ErrorKind::UnexpectedEof, ErrorKind::UnexpectedEof),
    (io::ErrorKind::ConnectionReset, ErrorKind::Io),
    (io::ErrorKind::TimedOut, ErrorKind::Io),
    (io::ErrorKind::Other, ErrorKind::Io),
    (io::ErrorKind::PermissionDenied, ErrorKind::PermissionDenied),
    (io::ErrorKind::NotFound, ErrorKind::NotFound),
    (io::ErrorKind::InvalidInput, ErrorKind::InvalidInput),
    (io::ErrorKind::Unsupported, ErrorKind::Unsupported),
];

/// Reads of any of these bytes fail, with an error of this kind.
type Fault = Option<(Range<u64>, io::ErrorKind)>;

#[derive(Default)]
struct State {
    fault: Fault,
    /// How many reads failed, and where the last of them began.
    failed: usize,
    began: u64,
}

/// Bytes in memory, some of which may not be read.
#[derive(Clone)]
struct Flaky {
    bytes: Bytes,
    state: Arc<Mutex<State>>,
}

impl Flaky {
    fn new(bytes: &[u8], fault: Fault) -> Self {
        let state = State {
            fault,
            ..State::default()
        };
        Self {
            bytes: Bytes::copy_from_slice(bytes),
            state: Arc::new(Mutex::new(state)),
        }
    }

    fn set(&self, fault: Fault) {
        *self.state.lock().expect("lock") = State {
            fault,
            ..State::default()
        };
    }

    fn failed(&self) -> usize {
        self.state.lock().expect("lock").failed
    }

    /// `e` says where the read that failed began.
    #[track_caller]
    fn assert_placed(&self, e: &rhizoid_io::Error) {
        let began = self.state.lock().expect("lock").began;
        assert_eq!(e.offset().map(FileOffset::get), Some(began), "{e}");
    }
}

impl ReadAt for Flaky {
    fn len(&self) -> io::Result<u64> {
        ReadAt::len(&self.bytes)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let mut state = self.state.lock().expect("lock");
        if let Some((bad, kind)) = state.fault.clone()
            && range.start.get() < bad.end
            && bad.start < range.end.get()
        {
            state.failed += 1;
            state.began = range.start.get();
            return Err(io::Error::new(kind, "the line is down"));
        }
        self.bytes.read_at(range)
    }
}

/// 3000 small keys, a directory, and an object and an `RNTuple` page longer
/// than the 64 KiB that a walk of the records reads ahead.
fn sound() -> Vec<u8> {
    let sink = MemorySink::new();
    let options = WriteOptions::new().compression(Compression::NONE);
    let f = options
        .create_in(sink.clone(), "keys.root")
        .expect("create");
    for i in 0..3000 {
        let name = format!("n{i}");
        f.put(&name, &Named::new(&name, "a title")).expect("put");
    }
    f.put("d/in", &Named::new("in", "a directory"))
        .expect("put");
    let axis = Axis::uniform(20_000, 0.0, 1.0).expect("axis");
    f.put("big", &Hist1::<f64>::new("big", "zeros", axis))
        .expect("put");
    let options = RNTupleOptions::new()
        .column_names(["x"])
        .compression(Compression::NONE);
    let mut w = f.rntuple::<(f64,)>("nt", options).expect("rntuple");
    for i in 0..20_000 {
        w.fill((f64::from(i),)).expect("fill");
    }
    w.finish().expect("finish");
    f.finish().expect("close");
    sink.take()
}

fn names(file: &File) -> Vec<String> {
    file.keys().map(|k| k.name().to_owned()).collect()
}

/// `e` is what the source said, of the kind it said.
#[track_caller]
fn assert_of_source(e: &rhizoid_io::Error, io: io::ErrorKind, kind: ErrorKind) {
    assert_eq!(e.kind(), kind, "{io:?}: {e}");
    assert!(e.to_string().contains("the line is down"), "{io:?}: {e}");
    let source = e.source().and_then(|s| s.downcast_ref::<io::Error>());
    assert_eq!(source.map(io::Error::kind), Some(io), "{e}");
}

/// Places all over a file of `len` bytes, past what every opening reads.
fn places(len: usize) -> impl Iterator<Item = u64> {
    (1024..len as u64).step_by(9973)
}

/// Each `(file, from)` to open: the sound file with its key list out of
/// reach, and one cut short, whose recovery fails half way.
fn openings() -> Vec<(&'static str, Vec<u8>, u64)> {
    let sound = sound();
    let end = sound.len() as u64;
    let mut cut = sound.clone();
    cut.truncate(sound.len() - 20);
    // Its key list is before the free list and the header's end.
    vec![("opening", sound, end - 1000), ("recovery", cut, 100_000)]
}

#[test]
fn a_source_that_fails_is_not_recovered_from() {
    for (what, bytes, from) in openings() {
        for (io, kind) in KINDS {
            let source = Flaky::new(&bytes, Some((from..u64::MAX, io)));
            let e = File::from_source(source.clone(), ReadOptions::new()).expect_err(what);
            assert_of_source(&e, io, kind);
            source.assert_placed(&e);
            let read = if what == "opening" {
                "the key list"
            } else {
                "a record"
            };
            let message = format!("cannot read {read}: the line is down (at offset ");
            assert!(e.to_string().starts_with(&message), "{e}");
            assert_eq!(source.failed(), 1, "{what}, {io:?}: nothing is read after");
        }
    }
    let (_, bytes, from) = openings().swap_remove(0);
    let source = Flaky::new(&bytes, Some((0..1, io::ErrorKind::TimedOut)));
    let e = File::from_source(source, ReadOptions::new()).expect_err("the header");
    assert_eq!(
        e.to_string(),
        "cannot read the file header: the line is down (at offset 0x0)"
    );
    for (io, kind) in KINDS {
        let source = Flaky::new(&bytes, Some((from..u64::MAX, io)));
        let strict = ReadOptions::new().strictness(Strictness::Strict);
        let e = strict.open_source(source).expect_err("strict");
        assert_of_source(&e, io, kind);
    }
}

/// The same bytes, cut short or never closed, recover from a source that
/// does not fail.
#[test]
fn damaged_bytes_still_recover() {
    let sound = sound();
    let mut unlisted = sound.clone();
    // No list of keys in the root directory, as in a file never closed:
    // `fSeekKeys` is 26 bytes into its record, which is `fNbytesName` past
    // fBEGIN.
    let nbytes_name = u32::from_be_bytes(sound[28..32].try_into().expect("4 bytes"));
    let at = 100 + usize::try_from(nbytes_name).expect("small") + 26;
    unlisted[at..at + 4].fill(0);
    let cut = &sound[..sound.len() - 20];
    for (what, bytes) in [("cut", cut), ("not closed", &unlisted[..])] {
        let file = File::from_source(Flaky::new(bytes, None), ReadOptions::new()).expect(what);
        let diagnostics = file.diagnostics();
        assert_eq!(diagnostics.len(), 1, "{what}: {diagnostics:?}");
        assert_eq!(diagnostics[0].kind(), DiagnosticKind::Recovered, "{what}");
        for name in ["n0", "n2999", "big", "nt"] {
            assert!(file.contains(name), "{what}: {name}");
        }
        let path = std::env::temp_dir().join(format!(
            "rhizoid-source-errors-{}-{}.root",
            std::process::id(),
            bytes.len()
        ));
        std::fs::write(&path, bytes).expect("write");
        let local = File::open(&path, ReadOptions::new());
        std::fs::remove_file(&path).ok();
        assert_eq!(names(&local.expect(what)), names(&file), "{what}");
    }
}

/// Runs `call` on an open file whose source then fails at one place, for
/// places all over it: a read that failed is the error of the call. Returns
/// how many places were read.
fn fail_everywhere(bytes: &[u8], call: impl Fn(&File) -> Result<()>) -> usize {
    let source = Flaky::new(bytes, None);
    let mut read = 0;
    for at in places(bytes.len()) {
        for (io, kind) in &KINDS[..2] {
            source.set(None);
            let file = File::from_source(source.clone(), ReadOptions::new()).expect("open");
            source.set(Some((at..at + 1, *io)));
            let result = call(&file);
            if source.failed() > 0 {
                read += 1;
                let e = result.expect_err("a read failed");
                assert_of_source(&e, *io, *kind);
                source.assert_placed(&e);
                assert_eq!(source.failed(), 1, "at {at}: nothing is read after");
            } else {
                result.expect("no read failed");
            }
        }
    }
    read
}

/// `check` reads every byte: wherever the source fails, it says so, and
/// does not report the file as damaged.
#[test]
fn check_returns_the_errors_of_the_source() {
    let bytes = sound();
    let read = fail_everywhere(&bytes, |f| f.check().map(|r| assert!(r.is_ok(), "{r:?}")));
    assert_eq!(read, 2 * places(bytes.len()).count());
    // The free list alone.
    let source = Flaky::new(&bytes, None);
    let file = File::from_source(source.clone(), ReadOptions::new()).expect("open");
    let free = file.header().seek_free().get();
    source.set(Some((free..free + 1, io::ErrorKind::UnexpectedEof)));
    let e = file.check().expect_err("the free list");
    assert_of_source(&e, io::ErrorKind::UnexpectedEof, ErrorKind::UnexpectedEof);
    source.assert_placed(&e);
    let message = "cannot read the free list: the line is down (at offset ";
    assert!(e.to_string().starts_with(message), "{e}");
    assert_eq!(source.failed(), 1, "nothing is read after");
    // The data of an object, then of the `RNTuple`'s page after it (160 kB
    // each), past what the walk reads ahead.
    let big = file.root().key("big", None).expect("big").offset().get();
    for (at, message, end) in [
        (
            big + 100_000,
            "the line is down (at offset ",
            ", in key `big;1 (TH1D)`)",
        ),
        (
            big + 260_000,
            "cannot read an RNTuple blob: the line is down (at offset ",
            ")",
        ),
    ] {
        source.set(Some((at..at + 1, io::ErrorKind::TimedOut)));
        let e = file.check().expect_err("a record");
        assert_of_source(&e, io::ErrorKind::TimedOut, ErrorKind::Io);
        source.assert_placed(&e);
        let e = e.to_string();
        assert!(e.starts_with(message) && e.ends_with(end), "{e}");
    }
}

/// An object whose read the source refuses as `Unsupported` is not one of a
/// class that is not known, which `references` passes over.
#[test]
fn references_return_the_errors_of_the_source() {
    let bytes = sound();
    let source = Flaky::new(&bytes, None);
    let file = File::from_source(source.clone(), ReadOptions::new()).expect("open");
    let at = file.root().key("n7", None).expect("n7").offset().get();
    for (io, kind) in KINDS {
        source.set(Some((at..at + 1, io)));
        let e = file.references().expect_err("a read failed");
        assert_of_source(&e, io, kind);
        source.assert_placed(&e);
        assert_eq!(e.object_path(), Some("n7;1"));
    }
    source.set(None);
    file.references().expect("no read fails");
}

/// What is read once the file is open: the class descriptions, and the
/// directories.
#[test]
fn later_reads_return_the_errors_of_the_source() {
    let bytes = sound();
    let read = fail_everywhere(&bytes, |f| f.streamer_infos().map(|_| ()));
    assert!(read > 0);
    let source = Flaky::new(&bytes, None);
    let file = File::from_source(source.clone(), ReadOptions::new()).expect("open");
    let d = file.root().key("d", None).expect("d").offset().get();
    source.set(Some((d..d + 1, io::ErrorKind::UnexpectedEof)));
    let walked: Vec<_> = file.root().walk().collect();
    assert_eq!(walked.len(), 2);
    let e = walked[1].as_ref().expect_err("the directory");
    assert_of_source(e, io::ErrorKind::UnexpectedEof, ErrorKind::UnexpectedEof);
}

/// An update opens only on what it read, and takes a file whose source
/// fails neither for one not closed nor for one without gaps.
#[test]
fn updates_return_the_errors_of_the_source() {
    let bytes = sound();
    let mut read = 0;
    for at in places(bytes.len()).chain([bytes.len() as u64 - 1000]) {
        for (io, kind) in &KINDS[..2] {
            let source = Flaky::new(&bytes, Some((at..at + 1, *io)));
            let opened = FileWriter::update_in(source.clone(), bytes.clone(), UpdateOptions::new());
            if source.failed() > 0 {
                read += 1;
                let e = opened.expect_err("a read failed");
                assert_of_source(&e, *io, *kind);
                source.assert_placed(&e);
            } else {
                opened.expect("no read failed").abort().expect("abort");
            }
        }
    }
    assert!(read > 0);
}

/// Removing an `RNTuple` finds its records by a walk of the file: one that
/// fails does not leave them out of the space freed.
#[test]
fn removals_return_the_errors_of_the_source() {
    let bytes = sound();
    let mut read = 0;
    for at in places(bytes.len()) {
        let io = io::ErrorKind::TimedOut;
        let source = Flaky::new(&bytes, None);
        let f = FileWriter::update_in(source.clone(), bytes.clone(), UpdateOptions::new())
            .expect("update");
        source.set(Some((at..at + 1, io)));
        let removed = f.remove("nt").and_then(|()| f.finish());
        if source.failed() > 0 {
            read += 1;
            assert_of_source(&removed.expect_err("a read failed"), io, ErrorKind::Io);
        } else {
            removed.expect("no read failed");
        }
    }
    assert!(read > 0);
}

/// A batch of clusters read in part reads offsets to say which bytes to
/// fetch: a source that fails there is not asked again. Pages are in several
/// keys here, of which only the first is fetched before.
#[test]
fn batches_return_the_errors_of_the_source() {
    let sink = MemorySink::new();
    let options = WriteOptions::new().compression(Compression::NONE);
    let f = options
        .create_in(sink.clone(), "keys.root")
        .expect("create");
    let options = RNTupleOptions::new()
        .column_names(["id", "hits"])
        .compression(Compression::NONE)
        .max_key_size(1024);
    let mut w = f
        .rntuple::<(u32, Vec<f32>)>("nt", options)
        .expect("rntuple");
    for i in 0..1000_u16 {
        w.fill((u32::from(i), vec![f32::from(i); usize::from(i % 3)]))
            .expect("fill");
    }
    w.finish().expect("finish");
    f.finish().expect("close");
    let bytes = sink.take();

    let source = Flaky::new(&bytes, None);
    let mut read = 0;
    for at in (0..bytes.len() as u64).step_by(97) {
        source.set(None);
        let file = File::from_source(source.clone(), ReadOptions::new()).expect("open");
        let ntuple = file.rntuple("nt").expect("open");
        source.set(Some((at..at + 1, io::ErrorKind::TimedOut)));
        let reader = ntuple.reader().selection(1..999).build();
        let batches = reader.expect("reader").collect::<Result<Vec<_>>>();
        if source.failed() > 0 {
            read += 1;
            let e = batches.expect_err("a read failed");
            assert_of_source(&e, io::ErrorKind::TimedOut, ErrorKind::Io);
            assert!(e.to_string().ends_with("in key `nt`)"), "{e}");
            assert_eq!(source.failed(), 1, "at {at}: nothing is read after");
        } else {
            batches.expect("no read failed");
        }
    }
    assert!(read > 0);
}

/// Answers one byte less than asked, of a range of more than `most`.
#[derive(Clone)]
struct Short {
    bytes: Bytes,
    most: Arc<Mutex<u64>>,
}

impl ReadAt for Short {
    fn len(&self) -> io::Result<u64> {
        ReadAt::len(&self.bytes)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let most = *self.most.lock().expect("lock");
        let short = range.end.get() - range.start.get() > most;
        let bytes = self.bytes.read_at(range)?;
        Ok(bytes.slice(..bytes.len() - usize::from(short)))
    }
}

/// `e` is of a source that answered too few bytes, not of a file cut short.
#[track_caller]
fn assert_short(e: &rhizoid_io::Error) {
    assert_eq!(e.kind(), ErrorKind::UnexpectedEof, "{e}");
    assert!(e.to_string().starts_with("the source answered "), "{e}");
    let source = e.source().and_then(|s| s.downcast_ref::<io::Error>());
    let kind = source.map(io::Error::kind);
    assert_eq!(kind, Some(io::ErrorKind::UnexpectedEof), "{e}");
}

fn short() -> Short {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root");
    Short {
        bytes: std::fs::read(path).expect("read").into(),
        most: Arc::new(Mutex::new(u64::MAX)),
    }
}

#[test]
fn a_short_answer_is_an_error_of_the_source() {
    let source = short();
    let file = File::from_source(source.clone(), ReadOptions::new()).expect("open");
    let tree = file.tree("events").expect("tree");
    *source.most.lock().expect("lock") = 0;
    let read = tree.read_columns::<(f32, f64)>(["f32", "f64"], ..);
    assert_short(&read.expect_err("short"));
}

/// The async API returns the same errors in the same places.
#[cfg(feature = "async")]
mod asynchronous {
    use rhizoid_io::io::AsyncReadAt;
    use rhizoid_source::BoxFuture;

    use super::*;

    impl AsyncReadAt for Flaky {
        fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
            Box::pin(std::future::ready(ReadAt::len(self)))
        }

        fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
            Box::pin(std::future::ready(ReadAt::read_at(self, range)))
        }
    }

    impl AsyncReadAt for Short {
        fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
            Box::pin(std::future::ready(ReadAt::len(self)))
        }

        fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
            Box::pin(std::future::ready(ReadAt::read_at(self, range)))
        }
    }

    #[test]
    fn a_short_answer_is_an_error_of_the_source() {
        let source = short();
        let file = block_on(File::open_async(source.clone(), ReadOptions::new())).expect("open");
        let tree = block_on(file.tree("events")).expect("tree");
        *source.most.lock().expect("lock") = 0;
        assert_short(&block_on(tree.read("f32", ..)).expect_err("short"));
        // Opening too, which recovers from a file that is cut short.
        let opened = block_on(File::open_async(source, ReadOptions::new()));
        assert_short(&opened.expect_err("short"));
    }

    /// Nothing here waits.
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    #[test]
    fn a_source_that_fails_is_not_recovered_from() {
        for (what, bytes, from) in openings() {
            for (io, kind) in KINDS {
                let source = Flaky::new(&bytes, Some((from..u64::MAX, io)));
                let opened = block_on(File::open_async(source, ReadOptions::new()));
                assert_of_source(&opened.expect_err(what), io, kind);
            }
            let source = Flaky::new(&bytes, None);
            let file = block_on(File::open_async(source.clone(), ReadOptions::new())).expect(what);
            let sync = File::from_source(source.clone(), ReadOptions::new()).expect(what);
            assert!(
                file.keys().map(|k| k.name().to_owned()).eq(names(&sync)),
                "{what}"
            );
            assert_eq!(file.diagnostics(), sync.diagnostics(), "{what}");
            for (io, kind) in KINDS {
                source.set(Some((from..from + 1, io)));
                assert_of_source(&block_on(file.check()).expect_err(what), io, kind);
            }
        }
    }
}
