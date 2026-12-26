//! End-to-end tests: write files, read them back, recover damaged ones, and
//! (optionally) cross-check with uproot.

use std::path::{Path, PathBuf};

use rhizoid_io::objects::Named;
use rhizoid_io::{
    DiagnosticKind, ErrorKind, File, FileOffset, FileWriter, ReadOptions, Strictness,
    UpdateOptions, WriteOptions,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-it-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn empty_file_round_trips() {
    let dir = TempDir::new("empty");
    let path = dir.path("empty.root");
    let f = WriteOptions::default()
        .title("a title")
        .create(&path)
        .expect("open");
    assert_eq!(f.name(), "empty.root");
    f.finish().expect("write");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.name(), "empty.root");
    assert_eq!(file.title(), "a title");
    assert_eq!(file.keys().count(), 0);
    assert_eq!(file.diagnostics(), []);
    assert_eq!(file.header().begin().get(), 100);
    assert_eq!(file.header().end().get(), file.len());
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(
        report.records, 4,
        "TFile key, StreamerInfo, key list, free list"
    );
    assert_eq!(report.free_segments, 1);
}

/// An aborted file is not completed: it is recovered as one that was not
/// closed.
#[test]
fn an_aborted_file_is_left_not_closed() {
    let dir = TempDir::new("aborted");
    let path = dir.path("f.root");
    FileWriter::create(&path, WriteOptions::new())
        .expect("create")
        .abort()
        .expect("abort");
    let file = File::open(&path, ReadOptions::new()).expect("recovered");
    let said: Vec<String> = file
        .diagnostics()
        .iter()
        .map(|d| d.message().to_owned())
        .collect();
    assert_eq!(
        said,
        [
            "file was not closed or is truncated (the directory has no key list); recovered 0 \
          keys by walking the records"
        ]
    );
}

fn unclosed(path: &Path) {
    let w = FileWriter::create(path, WriteOptions::new()).expect("create");
    drop(w); // no I/O in Drop: the header still says "not closed"
}

#[test]
fn unclosed_file_is_recovered_by_default() {
    let dir = TempDir::new("unclosed");
    let path = dir.path("u.root");
    unclosed(&path);
    let file = File::open(&path, ReadOptions::new()).expect("recovered");
    let diags = file.diagnostics();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].kind(), DiagnosticKind::Recovered);
    assert_eq!(file.keys().count(), 0);
}

/// A file that was not closed is not sound, though no record in it is
/// damaged: its check says why, in the words of the diagnostic.
#[test]
fn a_recovered_file_fails_its_check() {
    let dir = TempDir::new("check-unclosed");
    let path = dir.path("u.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("n", &Named::new("n", "kept")).expect("put");
    drop(f);
    let (file, keys) = recovered(&path);
    assert_eq!(keys, ["n"]);
    let report = file.check().expect("check");
    assert_eq!(report.errors, []);
    assert_eq!(report.stopped, None);
    assert_eq!(report.recovered.as_ref(), file.diagnostics().first());
    assert!(!report.is_ok(), "{report:?}");
}

/// The bytes of a closed file with one key, and where its free list is.
fn closed(tag: &str) -> (Vec<u8>, usize) {
    let dir = TempDir::new(tag);
    let path = dir.path("c.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("n", &Named::new("n", "kept")).expect("put");
    f.finish().expect("finish");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let free = usize::try_from(file.header().seek_free().get()).expect("small");
    (std::fs::read(&path).expect("read"), free)
}

/// Writes `value` at `at`, as a file's header and keys hold a small place.
fn put_u32(bytes: &mut [u8], at: usize, value: usize) {
    let value = u32::try_from(value).expect("small");
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

const NOT_CLOSED: &str = "the file was not closed, and what was written after its last save is \
                          lost: it has no list of free space for its end, ";

/// A file whose header names no free list was saved (ROOT's
/// `AutoSave("SaveSelf")`) and not closed: it opens without recovery, and
/// is not sound.
#[test]
fn a_file_saved_but_not_closed_fails_its_check() {
    let (mut bytes, free) = closed("check-saved");
    let end = bytes.len();
    assert!(free > 0);
    put_u32(&mut bytes, 16, 0); // fSeekFree
    put_u32(&mut bytes, 20, 0); // fNbytesFree
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics(), []);
    let report = file.check().expect("check");
    let said = format!("{NOT_CLOSED}{end:#x}");
    assert_eq!(report.errors, [(FileOffset::new(0), said)]);
    assert_eq!(report.recovered, None);
    assert!(!report.is_ok(), "{report:?}");
}

/// The same of a file that was closed, then updated and saved: its free
/// list is the old one, which calls the new records free space. They are
/// checked all the same.
#[test]
fn a_file_updated_and_saved_but_not_closed_fails_its_check() {
    let (mut bytes, free) = closed("check-updated");
    let sound = File::from_source(bytes.clone(), ReadOptions::new()).expect("open");
    let before = sound.check().expect("check");
    assert!(before.is_ok(), "{before:?}");
    // One more record, a copy of the last, and the end after it.
    let old_end = bytes.len();
    bytes.extend_from_within(free..);
    put_u32(&mut bytes, old_end + 18, old_end); // its fSeekKey
    let end = bytes.len();
    put_u32(&mut bytes, 12, end); // fEND
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics(), []);
    let report = file.check().expect("check");
    let at = FileOffset::new(u64::try_from(free).expect("small"));
    assert_eq!(report.errors, [(at, format!("{NOT_CLOSED}{end:#x}"))]);
    assert_eq!((report.records, report.gaps), (before.records + 1, 0));
}

/// ROOT 6.18 closed files whose free list says the free space starts 10
/// bytes before their end (`uproot-issue261.root`): they are sound.
#[test]
fn a_free_list_that_ends_the_file_is_current() {
    let (mut bytes, _) = closed("check-ten-bytes");
    let end = bytes.len();
    // The last 8 bytes are the first and last places of its one segment.
    let first = u32::from_be_bytes(bytes[end - 8..end - 4].try_into().expect("four"));
    assert_eq!(usize::try_from(first).expect("small"), end);
    put_u32(&mut bytes, end - 8, end - 10);
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
}

/// Bytes after the end the header gives, which a stopped update leaves, are
/// not the file's: it is as it was last saved, whole.
#[test]
fn bytes_after_the_end_do_not_fail_a_check() {
    let (mut bytes, _) = closed("check-after-end");
    bytes.extend_from_slice(&[7; 50]);
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
}

/// Makes the file at `path` as an unclosed file that ROOT wrote: its header
/// names no `StreamerInfo` record (`fSeekInfo`, `fNbytesInfo` zero), and its
/// end, the key list's, is cut.
fn unname_info(path: &Path) {
    let mut bytes = std::fs::read(path).expect("read");
    // `fSeekInfo` and `fNbytesInfo`, after `fCompress`: 4 bytes, or 8 for
    // `fSeekInfo` in a large file (version past 1000000).
    let version = u32::from_be_bytes(bytes[4..8].try_into().expect("4 bytes"));
    let (at, len) = if version > 1_000_000 {
        (45, 12)
    } else {
        (37, 8)
    };
    bytes[at..at + len].fill(0);
    bytes.truncate(bytes.len() - 20);
    std::fs::write(path, &bytes).expect("write");
}

fn recovered(path: &Path) -> (File, Vec<String>) {
    let file = File::open(path, ReadOptions::new()).expect("recovered");
    let diagnostics = file.diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind(), DiagnosticKind::Recovered);
    let mut keys: Vec<String> = file.keys().map(|k| k.name().to_owned()).collect();
    keys.sort();
    (file, keys)
}

fn describes(file: &File, class: &str) -> bool {
    file.streamer_infos()
        .expect("infos")
        .iter()
        .any(|i| i.class_name() == class)
}

/// A file whose header never named its `StreamerInfo` record, as an
/// unclosed file that ROOT wrote: recovery takes the record named so for
/// the file's class descriptions, as `TFile::Recover` does, and does not
/// list it as a key; a key of that name of another class is a key.
#[test]
fn recovered_files_find_their_class_descriptions() {
    let dir = TempDir::new("unnamed-info");
    let path = dir.path("u.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("s", &rhizoid_io::objects::StringObject::new("kept"))
        .expect("write");
    f.put("StreamerInfo", &Named::new("StreamerInfo", "a key"))
        .expect("write");
    f.finish().expect("write");
    unname_info(&path);
    let (file, keys) = recovered(&path);
    assert_eq!(keys, ["StreamerInfo", "s"]);
    assert!(describes(&file, "TObjString"));
    assert_eq!(
        file.get_dyn("s")
            .expect("s")
            .str("fString")
            .expect("fString"),
        "kept"
    );
    assert_eq!(
        file.get::<Named>("StreamerInfo").expect("named").title(),
        "a key"
    );
}

/// Of several `StreamerInfo` records (a file updated with a class it did
/// not describe), the last one is read, which describes every class.
#[test]
fn recovered_files_take_their_last_class_descriptions() {
    let dir = TempDir::new("two-infos");
    let path = dir.path("u.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("s", &rhizoid_io::objects::StringObject::new("kept"))
        .expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("n", &Named::new("n", "added")).expect("update");
    f.finish().expect("update");
    unname_info(&path);
    let (file, keys) = recovered(&path);
    assert_eq!(keys, ["n", "s"]);
    assert!(describes(&file, "TObjString"));
    assert!(describes(&file, "TNamed"));
}

#[test]
fn strict_mode_refuses_unclosed_files() {
    let dir = TempDir::new("strict");
    let path = dir.path("u.root");
    unclosed(&path);
    let e = ReadOptions::default()
        .strictness(Strictness::Strict)
        .open(&path)
        .expect_err("strict");
    assert_eq!(e.kind(), ErrorKind::Strict);
}

#[test]
fn truncated_file_is_recovered() {
    let dir = TempDir::new("trunc");
    let path = dir.path("t.root");
    FileWriter::create(&path, WriteOptions::new())
        .expect("write")
        .finish()
        .expect("write");
    let bytes = std::fs::read(&path).expect("read");
    std::fs::write(&path, &bytes[..bytes.len() - 20]).expect("truncate");
    let file = File::open(&path, ReadOptions::new()).expect("recovered");
    assert_eq!(file.diagnostics()[0].kind(), DiagnosticKind::Recovered);
}

#[test]
fn garbage_is_not_a_root_file() {
    let dir = TempDir::new("garbage");
    let path = dir.path("g.root");
    std::fs::write(&path, b"PK\x03\x04 definitely a zip file, not ROOT").expect("write");
    assert_eq!(
        File::open(&path, ReadOptions::new())
            .expect_err("not root")
            .kind(),
        ErrorKind::NotRootFile
    );
}

/// Cross-check with uproot when `RHIZOID_ORACLE_PYTHON` points at a Python
/// with uproot, lz4, zstandard and xxhash installed. Skipped otherwise.
#[test]
fn uproot_cross_check() {
    let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") else {
        return;
    };
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross");
    let dir = TempDir::new("oracle");

    // uproot writes, we read and check every record of every codec.
    let out = std::process::Command::new(&python)
        .arg(scripts.join("uproot_make.py"))
        .arg(&dir.0)
        .output()
        .expect("run uproot_make.py");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for codec in ["zlib", "lz4", "zstd", "lzma", "none"] {
        let file = File::open(
            dir.path(&format!("uproot_{codec}.root")),
            ReadOptions::new(),
        )
        .expect("open uproot file");
        let names: Vec<String> = file.keys().map(|k| k.name().to_owned()).collect();
        assert_eq!(names, ["hist", "dir", "events"], "{codec}");
        let sub = file.root().subdir("dir/sub").expect("subdir");
        assert_eq!(
            sub.keys()
                .map(|k| k.class_name().to_owned())
                .collect::<Vec<_>>(),
            ["TH2D"]
        );
        let report = file.check().expect("check");
        assert!(report.is_ok(), "{codec}: {report:?}");
        if codec != "none" {
            assert!(report.compressed > 0, "{codec}: nothing was compressed");
        }
    }

    // We write, uproot reads.
    let ours = dir.path("ours.root");
    FileWriter::create(&ours, WriteOptions::new())
        .expect("write")
        .finish()
        .expect("write");
    let out = std::process::Command::new(&python)
        .arg(scripts.join("uproot_read.py"))
        .arg(&ours)
        .output()
        .expect("run uproot_read.py");
    assert!(
        out.status.success(),
        "uproot could not read our file: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(json.contains("\"keys\": []"), "{json}");
    assert!(json.contains("\"fVersion\": 62600"), "{json}");
}
