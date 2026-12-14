//! Writing `RNTuple`s: every field type the writer supports, read
//! back by us, and checked against ROOT and uproot.
//!
//! `tests/cross/root_ntuple.C` makes ROOT write an `RNTuple` with the same
//! fields and values as [`rows`] (the fixture `tests/data/root_ntuple.root`).
//! We write those entries too; then:
//!
//! - we read our file as we read ROOT's, value for value (the metadata is
//!   compared with ROOT's record for record in `ntuple::write`'s tests);
//! - with `RHIZOID_ORACLE_PYTHON` (a Python with uproot), uproot reads both
//!   files the same;
//! - with `RHIZOID_ROOT` (a `root` executable), ROOT reads ours as it reads
//!   its own, with its checks on (page checksums), through
//!   `RNTupleReader` and `RNTupleInspector`, without a warning.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};

use rhizoid_io::columnar::{Batch, Bitset, Column, FieldType, Owned, Scalar};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

mod support;

use support::aclic::{BuildDir, slashes};

/// The entries of `root_ntuple.C`.
#[derive(Root, Clone, Debug, PartialEq)]
struct Every {
    b: bool,
    i8: i8,
    u8: u8,
    i16: i16,
    u16: u16,
    i32: i32,
    u32: u32,
    i64: i64,
    u64: u64,
    f32: f32,
    f64: f64,
    xyz: [f32; 3],
    jag: Vec<f64>,
    str: String,
}

/// Entry `i` of `root_ntuple.C` (which writes entries 0 to 19).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "the C++ casts, wrapping as they do"
)]
fn row(i: i32) -> Every {
    Every {
        b: i % 3 == 0,
        i8: (-i) as i8,
        u8: (200 + i) as u8,
        i16: (-1000 * i) as i16,
        u16: (60000 + i) as u16,
        i32: i.wrapping_mul(-100_000),
        u32: 4_000_000_000 + i as u32,
        i64: -10_000_000_000 * i64::from(i),
        u64: 18_000_000_000_000_000_000 + i as u64,
        f32: 0.5 * i as f32,
        f64: 0.25 * f64::from(i),
        xyz: [0, 1, 2].map(|j| i as f32 + 0.125 * j as f32),
        jag: (0..i % 5).map(|j| f64::from(i * 10 + j)).collect(),
        str: format!(
            "entry {i}{}",
            if i % 4 == 0 {
                " is a longer string"
            } else {
                ""
            }
        ),
    }
}

fn rows() -> Vec<Every> {
    (0..20).map(row).collect()
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// A small integer, as a float.
fn small(x: i32) -> f32 {
    f32::from(i16::try_from(x).expect("small"))
}

fn out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhizoid-ntuple-write-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join(name)
}

fn write_every(path: &Path, rows: &[Every], options: RNTupleOptions) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    let mut w = f.rntuple::<Every>("t", options).expect("write");
    w.extend(rows).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
}

fn read_every(path: &Path) -> Vec<Every> {
    File::open(path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("rntuple")
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect()
}

#[test]
fn every_field_type_reads_back_as_written() {
    let path = out("every.root");
    write_every(&path, &rows(), RNTupleOptions::default());
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    let keys: Vec<String> = file.keys().map(|k| k.class_name().to_owned()).collect();
    assert_eq!(keys, ["ROOT::RNTuple"]);
    let ntuple = file.rntuple("t").expect("rntuple");
    assert_eq!(ntuple.len(), 20);
    assert_eq!(ntuple.clusters().len(), 1);
    assert_eq!(ntuple.clusters()[0], 0..20);
    assert!(
        ntuple.written_by().starts_with("rhizoid-io "),
        "{}",
        ntuple.written_by()
    );
    assert_eq!(read_every(&path), rows());
}

#[test]
fn we_read_our_ntuple_as_we_read_roots() {
    assert_eq!(read_every(&data("root_ntuple.root")), rows());
}

#[test]
fn clusters_and_pages_split_by_size() {
    let path = out("split.root");
    let rows: Vec<Every> = (0..2000).map(row).collect();
    write_every(
        &path,
        &rows,
        RNTupleOptions::default()
            .cluster_bytes(50_000)
            .page_bytes(1000),
    );
    let ntuple = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("rntuple");
    assert!(ntuple.clusters().len() > 3, "{:?}", ntuple.clusters());
    assert_eq!(read_every(&path), rows);
    // A selection inside the third cluster reads as the whole does.
    let third = ntuple.clusters()[2].clone();
    let some: Vec<f64> = ntuple
        .column::<f64>("f64")
        .expect("field")
        .read(third.clone())
        .expect("read");
    let (a, b) = (
        usize::try_from(third.start).expect("start"),
        usize::try_from(third.end).expect("end"),
    );
    let expected: Vec<f64> = rows[a..b].iter().map(|r| r.f64).collect();
    assert_eq!(some, expected);
}

#[test]
fn tuples_name_their_fields() {
    let path = out("tuples.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    {
        let mut w = f
            .rntuple::<(i32, Vec<f64>, String)>(
                "t",
                RNTupleOptions::new().column_names(["run", "e", "label"]),
            )
            .expect("rntuple");
        w.fill(&(1, vec![0.5], "a".to_owned())).expect("fill");
        w.fill(&(2, vec![], "bb".to_owned())).expect("fill");
        w.finish().expect("finish");
    }
    f.finish().expect("close");
    let ntuple = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("rntuple");
    let read: Vec<(i32, Vec<f64>, String)> = ntuple
        .rows_of::<(i32, Vec<f64>, String)>(["run", "e", "label"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        read,
        [(1, vec![0.5], "a".to_owned()), (2, vec![], "bb".to_owned())]
    );
}

#[test]
fn empty_ntuples_long_strings_and_trees_alongside() {
    let path = out("edge.root");
    let long = "x".repeat(300);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.rntuple::<(f32,)>("empty", RNTupleOptions::new().column_names(["x"]))
        .expect("write")
        .finish()
        .expect("write");
    let mut w = f
        .rntuple::<(String,)>("strings", RNTupleOptions::new().column_names(["s"]))
        .expect("write");
    w.fill(&(long.clone(),)).expect("write");
    w.fill(&(String::new(),)).expect("write");
    // A tree and an RNTuple written at once.
    let mut t = f
        .tree::<(i32,)>(
            "tree",
            rhizoid_io::tree::TreeOptions::new().column_names(["x"]),
        )
        .expect("write");
    t.fill((7,)).expect("write");
    w.finish().expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let empty = file.rntuple("empty").expect("rntuple");
    assert_eq!(empty.len(), 0);
    let s: Vec<(String,)> = file
        .rntuple("strings")
        .expect("rntuple")
        .rows_of::<(String,)>(["s"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(s, [(long,), (String::new(),)]);
    assert_eq!(file.tree("tree").expect("tree").len(), 1);
}

#[test]
fn what_cannot_be_written_is_refused() {
    let path = out("refused.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let e = f
        .rntuple::<(i32,)>("t", RNTupleOptions::new())
        .expect_err("tuple without names");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let e = f
        .rntuple::<(rhizoid_io::Value,)>("t", RNTupleOptions::new().column_names(["v"]))
        .expect_err("objects");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    let e = f
        .rntuple::<(i32, i32)>("t", RNTupleOptions::new().column_names(["a", "a"]))
        .expect_err("duplicate");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let e = f
        .rntuple::<(i32,)>("t", RNTupleOptions::new().column_names(["a.b"]))
        .expect_err("bad name");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    f.finish().expect("write");
}

fn uproot(python: &str, file: &Path) -> String {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/uproot_leaves_rntuple.py");
    let out = std::process::Command::new(python)
        .arg(script)
        .arg(file)
        .arg("100000")
        .arg("t")
        .output()
        .expect("run python");
    assert!(
        out.status.success(),
        "uproot failed on {}: {}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn uproot_reads_our_ntuple_as_roots() {
    let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") else {
        return;
    };
    let theirs = uproot(&python, &data("root_ntuple.root"));
    assert!(!theirs.contains("\terror\t"), "{theirs}");
    for (name, options) in [
        ("uproot1.root", RNTupleOptions::default()),
        (
            "uproot_small.root",
            RNTupleOptions::default().cluster_bytes(700).page_bytes(64),
        ),
    ] {
        let path = out(name);
        write_every(&path, &rows(), options);
        assert_eq!(uproot(&python, &path), theirs, "{name}");
    }
}

/// A fresh `RNTuple` written by the ROOT at hand reads into the rows.
#[test]
fn we_read_the_ntuple_this_root_writes() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("made.root");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_ntuple.C");
    let build = BuildDir::new("ntuple-made");
    let made = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(build.set_build_dir())
        .arg(format!("{}+(\"{}\")", slashes(&script), slashes(&path)))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success(), "{stderr}");
    let name = File::open(&path, ReadOptions::new()).expect("open");
    let name = name.keys().next().expect("a key").name().to_owned();
    let read: Vec<Every> = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple(&name)
        .expect("rntuple")
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
}

/// What ROOT reads from an `RNTuple` (`root_ntuple.C`'s dump), checking it
/// said nothing while reading.
fn root_dump(root: &str, build: &BuildDir, file: &Path) -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_ntuple.C");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(build.set_build_dir())
        .arg(format!(
            "{}+(\"{}\", \"t\")",
            slashes(&script),
            slashes(file)
        ))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "ROOT failed on {}: {stderr}",
        file.display()
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(
            !(line.contains("Error in <")
                || line.contains("Warning in <")
                || line.contains("Fatal")),
            "ROOT complained reading {}: {line}",
            file.display()
        );
    }
    let mut kept = String::new();
    for line in stdout.lines().filter(|l| {
        !l.starts_with("Processing ")
            && !l.starts_with("Info in <TUnixSystem::ACLiC>")
            && !l.trim().is_empty()
    }) {
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// The clusters in a dump, and the rest.
fn split_clusters(dump: &str) -> (Vec<core::ops::Range<u64>>, String) {
    let mut clusters = Vec::new();
    let mut rest = String::new();
    for line in dump.lines() {
        if let Some(c) = line.strip_prefix("CLUSTER ") {
            let (a, b) = c.split_once(' ').expect("two numbers");
            clusters.push(a.parse().expect("start")..b.parse().expect("end"));
        } else {
            rest.push_str(line);
            rest.push('\n');
        }
    }
    (clusters, rest)
}

/// What `root_ntuple.C` prints for `rows`: `%.17g` prints these values
/// (small binary fractions) as Rust does.
fn expected_dump(rows: &[Every]) -> String {
    use std::fmt::Write;
    let mut s = format!("NTUPLE entries {}\n", rows.len());
    for (name, ty) in [
        ("b", "bool"),
        ("i8", "std::int8_t"),
        ("u8", "std::uint8_t"),
        ("i16", "std::int16_t"),
        ("u16", "std::uint16_t"),
        ("i32", "std::int32_t"),
        ("u32", "std::uint32_t"),
        ("i64", "std::int64_t"),
        ("u64", "std::uint64_t"),
        ("f32", "float"),
        ("f64", "double"),
        ("xyz", "std::array<float,3>"),
        ("jag", "std::vector<double>"),
        ("str", "std::string"),
    ] {
        writeln!(s, "FIELD {name} {ty}").expect("write");
    }
    for (i, r) in rows.iter().enumerate() {
        let xyz: Vec<String> = r.xyz.iter().map(ToString::to_string).collect();
        let mut jag = String::new();
        for v in &r.jag {
            write!(jag, " {v}").expect("write");
        }
        for (name, v) in [
            ("b", u8::from(r.b).to_string()),
            ("i8", r.i8.to_string()),
            ("u8", r.u8.to_string()),
            ("i16", r.i16.to_string()),
            ("u16", r.u16.to_string()),
            ("i32", r.i32.to_string()),
            ("u32", r.u32.to_string()),
            ("i64", r.i64.to_string()),
            ("u64", r.u64.to_string()),
            ("f32", r.f32.to_string()),
            ("f64", r.f64.to_string()),
            ("xyz", xyz.join(" ")),
        ] {
            writeln!(s, "{i} {name} {v}").expect("write");
        }
        writeln!(s, "{i} jag{jag}").expect("write");
        writeln!(s, "{i} str {}", r.str).expect("write");
    }
    writeln!(s, "INSPECT columns 16 entries {}", rows.len()).expect("write");
    s
}

#[test]
fn root_reads_our_ntuple_as_its_own() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let build = BuildDir::new("ntuple-own");
    let theirs = root_dump(&root, &build, &data("root_ntuple.root"));
    assert_eq!(split_clusters(&theirs).1, expected_dump(&rows()));
    for (name, options) in [
        ("root1.root", RNTupleOptions::default()),
        (
            "root_small.root",
            RNTupleOptions::default().cluster_bytes(700).page_bytes(64),
        ),
    ] {
        let path = out(name);
        write_every(&path, &rows(), options);
        let (clusters, rest) = split_clusters(&root_dump(&root, &build, &path));
        assert_eq!(rest, split_clusters(&theirs).1, "{name}");
        let ours = File::open(&path, ReadOptions::new())
            .expect("open")
            .rntuple("t")
            .expect("rntuple");
        assert_eq!(clusters, ours.clusters(), "{name}: ROOT's clusters");
    }
}

/// An empty `RNTuple`, which has no cluster group, long strings, and a tree
/// in the same file: ROOT reads them all, the empty one with its fields.
#[test]
fn root_reads_edge_cases() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("root_edge.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.rntuple::<(f32,)>("empty", RNTupleOptions::new().column_names(["x"]))
        .expect("write")
        .finish()
        .expect("write");
    let mut w = f
        .rntuple::<(String,)>("strings", RNTupleOptions::new().column_names(["s"]))
        .expect("write");
    w.fill(&("x".repeat(300),)).expect("write");
    w.fill(&(String::new(),)).expect("write");
    let mut t = f
        .tree::<(i32,)>(
            "tree",
            rhizoid_io::tree::TreeOptions::new().column_names(["x"]),
        )
        .expect("write");
    t.fill((7,)).expect("write");
    w.finish().expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let script = out("root_edge.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <TROOT.h>
// ROOT 6.34 has the RNTuple classes in ROOT::Experimental; later versions
// in ROOT.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void root_edge(const char *p) {
  auto e = RNT::RNTupleReader::Open("empty", p);
  auto s = RNT::RNTupleReader::Open("strings", p);
  auto v = s->GetView<std::string>("s");
  auto f = TFile::Open(p);
  auto t = f->Get<TTree>("tree");
  const auto &d = e->GetDescriptor();
  printf("FIELDS");
  for (const auto &field : d.GetTopLevelFields())
    printf(" %s:%s", field.GetFieldName().c_str(), field.GetTypeName().c_str());
  printf(" CLUSTERS %llu GROUPS %llu\n", (unsigned long long)d.GetNClusters(),
         (unsigned long long)d.GetNClusterGroups());
  printf("EMPTY %llu STRINGS %llu %zu %zu TREE %lld\n", (unsigned long long)e->GetNEntries(),
         (unsigned long long)s->GetNEntries(), v(0).size(), v(1).size(), t->GetEntries());
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(&root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("Error") && !stderr.contains("Warning"),
        "{stderr}"
    );
    for want in [
        "FIELDS x:float CLUSTERS 0 GROUPS 0\n",
        "EMPTY 0 STRINGS 2 300 0 TREE 1",
    ] {
        assert!(stdout.contains(want), "{stdout}{stderr}");
    }
}

/// Many clusters and pages, and parallel compression with `rayon`: ROOT
/// reads every value and walks the clusters as we wrote them.
#[test]
fn root_reads_a_large_ntuple() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let build = BuildDir::new("ntuple-large");
    let path = out("large.root");
    let rows: Vec<Every> = (0..30_000).map(row).collect();
    write_every(
        &path,
        &rows,
        RNTupleOptions::default()
            .cluster_bytes(500_000)
            .page_bytes(16_384),
    );
    let ntuple = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("rntuple");
    assert!(ntuple.clusters().len() > 4, "{:?}", ntuple.clusters());
    let (clusters, rest) = split_clusters(&root_dump(&root, &build, &path));
    assert_eq!(clusters, ntuple.clusters());
    assert!(rest == expected_dump(&rows), "ROOT read other values");
}

/// Pages in Zstandard at each of ROOT's levels, 501 to 509 (the library's
/// 2 to 18): ROOT reads every value, and uproot reads what it reads from
/// the same `RNTuple` uncompressed.
#[test]
fn root_and_uproot_read_zstd_pages_at_every_level() {
    let root = std::env::var("RHIZOID_ROOT").ok();
    let python = std::env::var("RHIZOID_ORACLE_PYTHON").ok();
    if root.is_none() && python.is_none() {
        return;
    }
    let rows: Vec<Every> = (0..30_000).map(row).collect();
    let plain = out("zstd_none.root");
    write_every(
        &plain,
        &rows,
        RNTupleOptions::default().compression(rhizoid_io::Compression::NONE),
    );
    let theirs = python.as_deref().map(|p| uproot(p, &plain));
    let build = root.as_ref().map(|_| BuildDir::new("ntuple-zstd"));
    for level in 1..=9 {
        let path = out(&format!("zstd_{level}.root"));
        let zstd = rhizoid_io::Compression::new(rhizoid_io::Algorithm::Zstd, level).expect("level");
        write_every(&path, &rows, RNTupleOptions::default().compression(zstd));
        let size = |p: &Path| std::fs::metadata(p).expect("size").len();
        assert!(
            size(&path) < size(&plain) / 2,
            "level {level}: not compressed"
        );
        if let (Some(root), Some(build)) = (&root, &build) {
            let (_, rest) = split_clusters(&root_dump(root, build, &path));
            assert!(
                rest == expected_dump(&rows),
                "level {level}: ROOT read other values"
            );
        }
        if let (Some(python), Some(theirs)) = (&python, &theirs) {
            assert!(
                uproot(python, &path) == *theirs,
                "level {level}: uproot read other values"
            );
        }
    }
}

/// `finish` writes the `RNTuple` then, not when the file closes; `entries`
/// counts the entries filled.
#[test]
fn finish_writes_the_ntuple_at_once() {
    let sink = support::accounting::Shared::default();
    let f =
        FileWriter::create_in(sink.clone(), "finish.root", WriteOptions::new()).expect("create");
    let mut w = f
        .rntuple::<Every>("t", RNTupleOptions::new())
        .expect("rntuple");
    assert_eq!(w.len(), 0);
    w.extend(rows()).expect("fill");
    assert_eq!(w.len(), 20);
    let before = sink.len();
    w.finish().expect("finish");
    assert!(sink.len() > before, "finish wrote nothing");
    f.finish().expect("close");
    let file = File::from_source(sink.bytes(), ReadOptions::new()).expect("open");
    let read: Vec<Every> = file
        .rntuple("t")
        .expect("rntuple")
        .rows()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
}

/// The entries of `root_ntuple.C` written in three sessions (7, then 7
/// and 6 more in update mode): they read back as written at once, and
/// ROOT and uproot read them as ROOT's own `RNTuple`.
#[test]
fn ntuples_are_extended() {
    let path = out("extended.root");
    let all = rows();
    write_every(&path, &all[..7], RNTupleOptions::default());
    for more in [&all[7..14], &all[14..]] {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
        let mut w = f
            .rntuple::<Every>(
                "t",
                RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
            )
            .expect("extend");
        w.extend(more).expect("extend");
        w.finish().expect("extend");
        f.finish().expect("extend");
    }
    assert_eq!(read_every(&path), all);
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let build = BuildDir::new("ntuple-extended");
        let theirs = root_dump(&root, &build, &data("root_ntuple.root"));
        let (clusters, rest) = split_clusters(&root_dump(&root, &build, &path));
        assert_eq!(rest, split_clusters(&theirs).1);
        assert_eq!(clusters, [0..7, 7..14, 14..20], "ROOT's clusters");
    }
    if let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") {
        assert_eq!(
            uproot(&python, &path),
            uproot(&python, &data("root_ntuple.root"))
        );
    }
}

/// A copy of the file at `path` whose `RNTuple` anchor says its keys may be
/// as large as `max` bytes.
fn with_max_key_size(path: &Path, max: u64) -> PathBuf {
    let mut bytes = std::fs::read(path).expect("read");
    // The anchor: its byte count, class version 2 and epoch 1.
    let start = bytes
        .windows(8)
        .position(|w| w == [0x40, 0, 0, 0x42, 0, 2, 0, 1])
        .expect("an anchor");
    let anchor = &mut bytes[start..start + 78];
    anchor[62..70].copy_from_slice(&max.to_be_bytes());
    let sum = xxhash_rust::xxh3::xxh3_64(&anchor[6..70]);
    anchor[70..].copy_from_slice(&sum.to_be_bytes());
    let copy = out(&format!("keys-of-{max}.root"));
    std::fs::write(&copy, bytes).expect("write");
    copy
}

/// An `RNTuple` of keys up to 2^31 - 1 - 2^16 bytes is extended, its keys
/// as large; one of larger keys is refused, as a key's size is a signed
/// 32-bit number.
#[test]
fn ntuples_of_keys_up_to_2_gib_are_extended() {
    let path = out("large-keys.root");
    let all = rows();
    write_every(&path, &all[..2], RNTupleOptions::default());
    let extend = |path: &Path| {
        let f = FileWriter::update(path, UpdateOptions::new())?;
        let mut w = f.rntuple::<Every>(
            "t",
            RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )?;
        w.extend(&all[2..4])?;
        w.finish()?;
        f.finish()
    };
    let largest = (1 << 31) - 1 - (1 << 16);
    let fits = with_max_key_size(&path, largest);
    extend(&fits).expect("extend");
    assert_eq!(read_every(&fits), all[..4]);
    let anchor = File::open(&fits, ReadOptions::new())
        .expect("open")
        .get_dyn("t")
        .expect("anchor");
    assert_eq!(
        anchor.get("fMaxKeySize"),
        Some(&rhizoid_io::Value::U64(largest))
    );
    let e = extend(&with_max_key_size(&path, largest + 1)).expect_err("too large");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "RNTuple `t` of keys of up to 2147418112 bytes (in key `t`)"
    );
}

/// Pages are written with their checksums, and a damaged page is refused
/// on reading.
#[test]
fn damaged_pages_are_refused() {
    const MARK: &str = "a page to damage";
    let path = out("damaged.root");
    let f = FileWriter::create(
        &path,
        WriteOptions::default().compression(rhizoid_io::Compression::NONE),
    )
    .expect("create");
    {
        let mut w = f
            .rntuple::<(String,)>("t", RNTupleOptions::new().column_names(["label"]))
            .expect("rntuple");
        for _ in 0..4 {
            w.fill(&(MARK.to_owned(),)).expect("fill");
        }
        w.finish().expect("finish");
    }
    f.finish().expect("close");
    let read = |p: &Path| {
        File::open(p, ReadOptions::new())
            .expect("open")
            .rntuple("t")
            .expect("rntuple")
            .column::<String>("label")
            .expect("field")
            .read(..)
    };
    assert_eq!(read(&path).expect("intact"), vec![MARK.to_owned(); 4]);

    let mut bytes = std::fs::read(&path).expect("read");
    let at = bytes
        .windows(MARK.len())
        .position(|w| w == MARK.as_bytes())
        .expect("the page");
    bytes[at] ^= 0x20;
    let damaged = out("damaged-page.root");
    std::fs::write(&damaged, bytes).expect("write");
    let e = read(&damaged).expect_err("a damaged page");
    assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
    assert!(e.to_string().contains("checksum"), "{e}");
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Jets {
    pt: Vec<f32>,
}

/// An offset past the last element is refused, not added past `u64`:
/// one cluster per entry, the second's offset page made `u64::MAX` (its
/// checksum recomputed).
#[test]
fn offsets_past_the_last_element_are_refused() {
    let path = out("offsets.root");
    let rows = [Jets { pt: vec![1.0; 7] }, Jets { pt: vec![2.0; 13] }];
    let f = FileWriter::create(
        &path,
        WriteOptions::default().compression(rhizoid_io::Compression::NONE),
    )
    .expect("open");
    let mut w = f
        .rntuple::<Jets>("t", RNTupleOptions::default().cluster_bytes(1))
        .expect("write");
    w.extend(&rows).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let read = |p: &Path| {
        File::open(p, ReadOptions::new())
            .expect("open")
            .rntuple("t")
            .expect("rntuple")
            .rows::<Jets>()
            .expect("rows")
            .collect::<Result<Vec<_>, _>>()
    };
    assert_eq!(read(&path).expect("intact"), rows);

    // The second cluster's offsets: one delta, 13, byte-split, then its
    // checksum.
    let page = 13_u64.to_le_bytes();
    let mut bytes = std::fs::read(&path).expect("read");
    let at = (0..bytes.len().saturating_sub(16))
        .find(|&i| {
            bytes[i..i + 8] == page
                && bytes[i + 8..i + 16] == xxhash_rust::xxh3::xxh3_64(&page).to_le_bytes()
        })
        .expect("the offset page");
    let huge = [0xFF; 8];
    bytes[at..at + 8].copy_from_slice(&huge);
    bytes[at + 8..at + 16].copy_from_slice(&xxhash_rust::xxh3::xxh3_64(&huge).to_le_bytes());
    let damaged = out("offsets-damaged.root");
    std::fs::write(&damaged, bytes).expect("write");
    let e = read(&damaged).expect_err("an offset past the end");
    assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
}

/// Offsets that go backwards are refused, in the whole and in a part that
/// starts past where it ends.
#[test]
fn backward_offsets_are_refused() {
    let path = out("backward.root");
    let rows = [Jets { pt: vec![1.0; 7] }, Jets { pt: vec![2.0; 13] }];
    let options = WriteOptions::default().compression(rhizoid_io::Compression::NONE);
    let f = FileWriter::create(&path, options).expect("open");
    let mut w = f
        .rntuple::<Jets>("t", RNTupleOptions::new())
        .expect("write");
    w.extend(&rows).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    // The offset page: deltas 7 and 13, byte-split, then its checksum.
    let split = |a: u64, b: u64| -> Vec<u8> {
        a.to_le_bytes()
            .into_iter()
            .zip(b.to_le_bytes())
            .flat_map(|(a, b)| [a, b])
            .collect()
    };
    let sealed = |page: Vec<u8>| -> Vec<u8> {
        let sum = xxhash_rust::xxh3::xxh3_64(&page).to_le_bytes();
        [page, sum.to_vec()].concat()
    };
    let (page, damaged) = (
        sealed(split(7, 13)),
        sealed(split(20, 5_u64.wrapping_neg())),
    );
    let mut bytes = std::fs::read(&path).expect("read");
    let at = bytes
        .windows(page.len())
        .position(|w| w == page)
        .expect("the offset page");
    bytes[at..at + page.len()].copy_from_slice(&damaged);
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let nt = file.rntuple("t").expect("rntuple");
    for part in [0..2, 1..2] {
        let e = nt.read("pt", part.clone()).expect_err("backwards");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{part:?}: {e}");
    }
}

/// Keys of at most 1 KiB: pages of 4 KiB are each in several keys, and a
/// cluster in several blobs. They read back; an update keeps them, and
/// frees them all when the `RNTuple` is removed; a copy and a merge write
/// them again in as many keys.
#[test]
fn blobs_larger_than_a_key_are_written_in_several() {
    let path = out("chunked.root");
    let rows: Vec<(i32, Vec<f32>)> = (0..4)
        .map(|e| (e, (0..1000).map(|k| small(e) + small(k) / 1000.0).collect()))
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new()
        .column_names(["n", "x"])
        .compression(rhizoid_io::Compression::NONE)
        .page_bytes(4096)
        .max_key_size(1024);
    let mut w = f.rntuple::<(i32, Vec<f32>)>("nt", options).expect("write");
    for row in &rows {
        w.fill(row).expect("write");
    }
    w.finish().expect("write");
    f.finish().expect("write");
    let read = |path: &Path| -> Vec<(i32, Vec<f32>)> {
        File::open(path, ReadOptions::new())
            .expect("open")
            .rntuple("nt")
            .expect("nt")
            .rows_of::<(i32, Vec<f32>)>(["n", "x"])
            .expect("rows")
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(read(&path), rows);
    assert!(
        File::open(&path, ReadOptions::new())
            .expect("open")
            .check()
            .expect("check")
            .is_ok()
    );
    // An update keeps every key of its blobs.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("more", &rhizoid_io::objects::Named::new("more", "t"))
        .expect("update");
    f.finish().expect("update");
    assert_eq!(read(&path), rows);
    let copy = out("chunked-copy.root");
    rhizoid_io::compact(&path, &copy, rhizoid_io::CompactOptions::new()).expect("copy");
    assert_eq!(read(&copy), rows);
    let merged = out("chunked-merged.root");
    rhizoid_io::merge([&path, &copy], &merged, rhizoid_io::MergeOptions::new()).expect("merge");
    assert_eq!(read(&merged), [rows.clone(), rows.clone()].concat());
    for path in [&copy, &merged] {
        let report = File::open(path, ReadOptions::new())
            .expect("open")
            .check()
            .expect("check");
        assert!(report.is_ok() && report.gaps == 0, "{report:?}");
    }
    // Removed, every key of it is free: its 16 000 bytes of floats, three
    // quarters of them in keys after the first of their page.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("remove");
    f.remove("nt").expect("remove");
    f.finish().expect("remove");
    let report = File::open(&path, ReadOptions::new())
        .expect("open")
        .check()
        .expect("check");
    assert!(report.is_ok(), "{report:?}");
    assert!(report.gap_bytes >= 16_000, "{report:?}");
}

/// Blobs in several keys, as we write them, read in ROOT: every value.
#[test]
fn root_reads_our_blobs_in_several_keys() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("root_chunked.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new()
        .column_names(["n", "x"])
        .compression(rhizoid_io::Compression::NONE)
        .page_bytes(4096)
        .max_key_size(1024);
    let mut w = f.rntuple::<(i32, Vec<f32>)>("nt", options).expect("write");
    for e in 0..4 {
        let x: Vec<f32> = (0..1000).map(|k| small(e) + small(k) / 1000.0).collect();
        w.fill(&(e, x)).expect("write");
    }
    w.finish().expect("write");
    f.finish().expect("write");
    let script = out("root_chunked.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <TROOT.h>
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void root_chunked(const char *p) {
  auto r = RNT::RNTupleReader::Open("nt", p);
  auto x = r->GetView<std::vector<float>>("x");
  double sum = 0;
  size_t n = 0;
  for (auto i : r->GetEntryRange())
    for (auto v : x(i)) { sum += v; ++n; }
  printf("ENTRIES %llu VALUES %zu SUM %.3f\n", (unsigned long long)r->GetNEntries(), n, sum);
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(&root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.contains("ENTRIES 4 VALUES 4000 SUM 7998.000"),
        "{stdout}{stderr}"
    );
}

/// Pages of 64 bytes, 250 of them: the page list is over a key of 1 KiB,
/// so in several keys; its keys of 1 byte are 1 KiB. An extension keeps
/// its keys. Every value reads.
#[test]
fn envelopes_larger_than_a_key_are_in_several() {
    let path = out("chunked-envelope.root");
    let x = |e: i32| -> Vec<f32> { (0..1000).map(|k| small(e) + small(k) / 1000.0).collect() };
    let options = || {
        RNTupleOptions::new()
            .column_names(["x"])
            .page_bytes(64)
            .max_key_size(1)
    };
    let f = FileWriter::create(
        &path,
        WriteOptions::default().compression(rhizoid_io::Compression::NONE),
    )
    .expect("create");
    {
        let mut w = f.rntuple::<(Vec<f32>,)>("nt", options()).expect("rntuple");
        for e in 0..4 {
            w.fill(&(x(e),)).expect("fill");
        }
        w.finish().expect("finish");
    }
    f.finish().expect("close");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
    let mut w = f
        .rntuple::<(Vec<f32>,)>(
            "nt",
            options()
                .max_key_size(1 << 20)
                .if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("extend");
    w.fill(&(x(4),)).expect("extend");
    w.finish().expect("extend");
    f.finish().expect("extend");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let read: Vec<(Vec<f32>,)> = file
        .rntuple("nt")
        .expect("nt")
        .rows_of::<(Vec<f32>,)>(["x"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    let want: Vec<(Vec<f32>,)> = (0..5).map(|e| (x(e),)).collect();
    assert_eq!(read, want);
    assert!(file.check().expect("check").is_ok());
    let anchor = file.get_dyn("nt").expect("anchor");
    assert!((anchor.f64("fMaxKeySize").expect("key size") - 1024.0).abs() < 0.5);
}

/// Floats in fewer bits: half precision, truncated to 12 bits, quantized
/// to 8 bits over -1 to 1, and a vector's items in half precision. Each
/// reads back within what its bits keep; a value out of the quantized range,
/// a non-float, a path of no field and bits out of range are refused.
#[test]
fn floats_are_written_in_fewer_bits() {
    use rhizoid_io::ntuple::FloatPrecision;
    type Row = (f32, f32, f32, Vec<f32>, i32);
    let names = ["h", "t", "q", "v", "n"];
    let options = || {
        RNTupleOptions::new()
            .column_names(names)
            .float_precision("h", FloatPrecision::Half)
            .float_precision("t", FloatPrecision::Truncated { bits: 12 })
            .float_precision(
                "q",
                FloatPrecision::Quantized {
                    min: -1.0,
                    max: 1.0,
                    bits: 8,
                },
            )
            .float_precision("v._0", FloatPrecision::Half)
    };
    let rows: Vec<Row> = (0..100)
        .map(|i| {
            let x = small(i) / 7.0 - 5.0;
            (x, x * 1000.0, (small(i) / 50.0) - 1.0, vec![x, -x / 3.0], i)
        })
        .collect();
    let path = out("precision.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut w = f.rntuple::<Row>("nt", options()).expect("write");
    for row in &rows {
        w.fill(row).expect("write");
    }
    w.finish().expect("write");
    f.finish().expect("write");
    let read: Vec<Row> = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt")
        .rows_of::<Row>(names)
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    let near = |a: f32, b: f32, rel: f32, abs: f32| (a - b).abs() <= rel * b.abs() + abs;
    for (r, w) in read.iter().zip(&rows) {
        assert!(near(r.0, w.0, 1.0 / 2048.0, 1e-7), "half {} {}", r.0, w.0);
        assert!(near(r.1, w.1, 1.0 / 8.0, 0.0), "truncated {} {}", r.1, w.1);
        assert!(
            r.1.abs() <= w.1.abs(),
            "truncated toward 0: {} {}",
            r.1,
            w.1
        );
        assert!(
            near(r.2, w.2, 0.0, 1.0 / 255.0),
            "quantized {} {}",
            r.2,
            w.2
        );
        for (a, b) in r.3.iter().zip(&w.3) {
            assert!(near(*a, *b, 1.0 / 2048.0, 1e-7), "items {a} {b}");
        }
        assert_eq!(r.4, w.4);
    }
    // Refused: a value out of range, a non-float, no such field, 9 bits.
    let refused = |options: RNTupleOptions, q: f32| {
        let f = FileWriter::create(out("precision-bad.root"), WriteOptions::new()).expect("create");
        let e = f
            .rntuple::<Row>("nt", options)
            .and_then(|mut w| {
                w.fill(&(0.0, 0.0, q, vec![], 0))?;
                w.finish()
            })
            .expect_err("refused");
        f.abort().expect("abort");
        e.kind()
    };
    assert_eq!(refused(options(), 1.5), ErrorKind::InvalidInput);
    let on_int = options().float_precision("n", FloatPrecision::Half);
    assert_eq!(refused(on_int, 0.0), ErrorKind::InvalidInput);
    let nowhere = options().float_precision("w", FloatPrecision::Half);
    assert_eq!(refused(nowhere, 0.0), ErrorKind::InvalidInput);
    let short = options().float_precision("t", FloatPrecision::Truncated { bits: 9 });
    assert_eq!(refused(short, 0.0), ErrorKind::InvalidInput);
    // Continued with another quantized range: its values would read wrong.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let other = options()
        .float_precision(
            "q",
            FloatPrecision::Quantized {
                min: -2.0,
                max: 2.0,
                bits: 8,
            },
        )
        .if_exists(rhizoid_io::IfExists::Extend);
    let e = f
        .rntuple::<Row>("nt", other)
        .and_then(|mut w| {
            w.fill(&(0.0, 0.0, 0.0, vec![], 0))?;
            w.finish()
        })
        .expect_err("another range");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
}

/// A quantized range takes bounds finite as floats, the first below the
/// second, as ROOT does: a range from 0 or from a subnormal float is
/// written; one of a bound past the floats' range or not a number, empty
/// or reversed is refused, saying why.
#[test]
fn quantized_ranges_take_finite_bounds_in_order() {
    use rhizoid_io::ntuple::FloatPrecision;
    let write = |min: f64, max: f64| {
        let options = RNTupleOptions::new()
            .column_names(["q"])
            .float_precision("q", FloatPrecision::Quantized { min, max, bits: 8 });
        let f = FileWriter::create(out("quantized-range.root"), WriteOptions::new())?;
        let mut w = f.rntuple::<(f32,)>("nt", options)?;
        w.fill((0.5,))?;
        w.finish()?;
        f.finish()
    };
    let subnormal = f64::from(f32::from_bits(1));
    for min in [0.0, subnormal] {
        write(min, 1.0).expect("a range from 0 or a subnormal float");
    }
    for (min, max, said) in [
        (-1e39, 1.0, "-inf to 1"),
        (f64::NAN, 1.0, "NaN to 1"),
        (0.0, 1e39, "0 to inf"),
        (1.0, 1.0, "1 to 1"),
        (1.0, 0.5, "1 to 0.5"),
    ] {
        let e = write(min, max).expect_err(said);
        assert_eq!(
            e.to_string(),
            format!(
                "quantized floats of {said}: the bounds must be finite floats, the first \
                 below the second (in column `q`, in key `nt`)"
            )
        );
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
    }
}

/// ROOT reads our floats in fewer bits as we read them, and stores the same
/// floats, by its own `SetHalfPrecision`, `SetTruncated` and
/// `SetQuantized`, as we do: we read its file as ours.
#[test]
#[expect(clippy::too_many_lines, reason = "a macro of ROOT's, and both files")]
fn root_reads_our_floats_in_fewer_bits() {
    use rhizoid_io::ntuple::FloatPrecision;
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("root_precision.root");
    let values: Vec<f32> = (0..50).map(|i| small(i) / 25.0 - 1.0).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new()
        .column_names(["h", "t", "q"])
        .float_precision("h", FloatPrecision::Half)
        .float_precision("t", FloatPrecision::Truncated { bits: 14 })
        .float_precision(
            "q",
            FloatPrecision::Quantized {
                min: -1.0,
                max: 1.0,
                bits: 10,
            },
        );
    let mut w = f.rntuple::<(f32, f32, f32)>("nt", options).expect("write");
    for &x in &values {
        w.fill((x, x * 100.0, x)).expect("write");
    }
    w.finish().expect("write");
    f.finish().expect("write");
    let ours: Vec<(f32, f32, f32)> = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt")
        .rows_of::<(f32, f32, f32)>(["h", "t", "q"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    let root_file = out("root_precision_theirs.root");
    let script = out("root_precision.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TROOT.h>
// ROOT 6.34 has the RNTuple classes in ROOT::Experimental, later versions
// in ROOT. Before 6.40, a quantized float takes its range before its bits.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void root_precision(const char *p, const char *theirs) {
  auto r = RNT::RNTupleReader::Open("nt", p);
  auto h = r->GetView<float>("h");
  auto t = r->GetView<float>("t");
  auto q = r->GetView<float>("q");
  for (auto i : r->GetEntryRange())
    printf("ROW %.9g %.9g %.9g\n", h(i), t(i), q(i));
  auto model = RNT::RNTupleModel::Create();
  auto fh = std::make_unique<RNT::RField<float>>("h");
  fh->SetHalfPrecision();
  model->AddField(std::move(fh));
  auto ft = std::make_unique<RNT::RField<float>>("t");
  ft->SetTruncated(14);
  model->AddField(std::move(ft));
  auto fq = std::make_unique<RNT::RField<float>>("q");
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 40, 0)
  fq->SetQuantized(-1.0, 1.0, 10);
#else
  fq->SetQuantized(10, {-1.0f, 1.0f});
#endif
  model->AddField(std::move(fq));
  auto &e = model->GetDefaultEntry();
  auto ph = e.GetPtr<float>("h");
  auto pt = e.GetPtr<float>("t");
  auto pq = e.GetPtr<float>("q");
  auto w = RNT::RNTupleWriter::Recreate(std::move(model), "nt", theirs);
  for (int i = 0; i < 50; ++i) {
    float x = i / 25.0f - 1.0f;
    *ph = x;
    *pt = x * 100.0f;
    *pq = x;
    w->Fill();
  }
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(&root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\", \"{}\")",
            script.display(),
            path.display(),
            root_file.display()
        ))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let theirs: Vec<(f32, f32, f32)> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("ROW "))
        .map(|l| {
            let v: Vec<f32> = l.split(' ').map(|x| x.parse().expect("a float")).collect();
            (v[0], v[1], v[2])
        })
        .collect();
    assert_eq!(theirs, ours);
    let root_wrote: Vec<(f32, f32, f32)> = File::open(&root_file, ReadOptions::new())
        .expect("open ROOT's")
        .rntuple("nt")
        .expect("nt")
        .rows_of::<(f32, f32, f32)>(["h", "t", "q"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(root_wrote, ours, "ROOT's encoding differs from ours");
}

/// An `RNTuple` writer dropped before `finish` writes nothing, and the
/// file's `finish` says so.
#[test]
fn dropped_writers_write_nothing() {
    let path = out("dropped.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut w = f
        .rntuple::<Every>("n", RNTupleOptions::new())
        .expect("rntuple");
    w.fill(row(1)).expect("fill");
    drop(w);
    let e = f
        .rntuple::<Every>("n", RNTupleOptions::new())
        .map(drop)
        .expect_err("taken");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(
        e.to_string(),
        "the writer of `n` was dropped before `finish`: `n` stays taken, nothing it wrote is \
         in the file, and finishing the file fails; call `finish` on every writer"
    );
    let e = f.finish().expect_err("writer dropped");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        "the writer of `n` was dropped before `finish`, so it is not in the file, and the file \
         was left not closed (`File::open` recovers what was finished); call `finish` on every \
         writer before finishing the file"
    );
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.diagnostics().is_empty(), "not closed, recovered");
    assert!(!file.contains("n"));
}

/// Several writers dropped, in nested directories: the error names each
/// by its path, in the order they were dropped, and the first one is the
/// error's object.
#[test]
fn dropped_writers_are_named_in_the_order_they_were_dropped() {
    let path = out("dropped_nested.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let a = f
        .rntuple::<Every>("a/b/n", RNTupleOptions::new())
        .expect("a/b/n");
    let top = f.rntuple::<Every>("n", RNTupleOptions::new()).expect("n");
    let mut c = f
        .rntuple::<Every>("a/c", RNTupleOptions::new())
        .expect("a/c");
    c.fill(row(1)).expect("fill");
    drop(top);
    drop(c);
    drop(a);
    let e = f.finish().expect_err("writers dropped");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(e.object_path(), Some("n"));
    assert_eq!(
        e.to_string(),
        "the writers of `n`, `a/c`, `a/b/n` were dropped before `finish`, so they are not in \
         the file, and the file was left not closed (`File::open` recovers what was finished); \
         call `finish` on every writer before finishing the file"
    );
}

/// The entries of `tests/cross/root_ntuple_std.C`: `std::atomic`,
/// `std::bitset` and `std::unique_ptr` fields.
#[derive(Root, Debug)]
struct Std {
    count: AtomicI32,
    on: AtomicBool,
    flags: Bitset<12>,
    wide: Bitset<70>,
    words: Bitset<128>,
    hit: Owned<f32>,
    label: Owned<String>,
    sets: Vec<Bitset<5>>,
    hits: Owned<Vec<f32>>,
}

/// What a `Std` holds, to compare.
type Plain = (
    i32,
    bool,
    Bitset<12>,
    Bitset<70>,
    Bitset<128>,
    Option<f32>,
    Option<String>,
    Vec<Bitset<5>>,
    Option<Vec<f32>>,
);

impl Std {
    fn plain(&self) -> Plain {
        (
            self.count.load(Ordering::Relaxed),
            self.on.load(Ordering::Relaxed),
            self.flags,
            self.wide,
            self.words,
            self.hit.0.as_deref().copied(),
            self.label.0.as_deref().cloned(),
            self.sets.clone(),
            self.hits.0.as_deref().cloned(),
        )
    }
}

/// The bits of `value`, the lowest first.
fn bits<const N: usize>(value: usize) -> Bitset<N> {
    Bitset(core::array::from_fn(|k| value >> k & 1 == 1))
}

/// Entry `i` of `root_ntuple_std.C`.
fn std_row(i: usize) -> Std {
    let int = i32::try_from(i).expect("small");
    let float = small(int);
    Std {
        count: AtomicI32::new(7 * int - 50),
        on: AtomicBool::new(i % 2 == 1),
        flags: bits(0x801 + i),
        wide: Bitset(core::array::from_fn(|k| (k + i).is_multiple_of(3))),
        words: Bitset(core::array::from_fn(|k| (k * 5 + i) % 11 < 3)),
        hit: Owned((i % 3 != 1).then(|| Box::new(0.5 * float))),
        label: Owned((!i.is_multiple_of(4)).then(|| Box::new(format!("n{i}")))),
        sets: (0..i % 3).map(|j| bits(i + j)).collect(),
        hits: Owned((i % 2 == 1).then(|| {
            let n = (i / 2) % 3;
            Box::new(
                (0..n)
                    .map(|j| 0.25 * (float + small(j.try_into().expect("small"))))
                    .collect(),
            )
        })),
    }
}

fn std_rows() -> Vec<Std> {
    (0..20).map(std_row).collect()
}

/// Clusters of a few entries, pages of a few elements: bitsets cut
/// across both.
fn small_pages() -> RNTupleOptions {
    RNTupleOptions::new().cluster_bytes(300).page_bytes(16)
}

fn write_std(path: &Path, options: RNTupleOptions) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    let mut w = f.rntuple::<Std>("t", options).expect("write");
    w.extend(std_rows()).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
}

fn read_std(path: &Path) -> Vec<Plain> {
    File::open(path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("rntuple")
        .rows::<Std>()
        .expect("rows")
        .map(|row| row.expect("row").plain())
        .collect()
}

/// `std::atomic`, `std::bitset` and `std::unique_ptr` fields read back as
/// written, null pointers and bitsets of other than 64 bits too, and as
/// ROOT's own (`tests/data/root_ntuple_std.root`) read; their types are
/// the C++ ones, in both.
#[test]
fn std_fields_read_back_as_written() {
    let path = out("std.root");
    write_std(&path, RNTupleOptions::default());
    let small = out("std_small.root");
    write_std(&small, small_pages());
    let clusters = File::open(&small, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("t")
        .clusters()
        .len();
    assert!(clusters > 3, "{clusters} clusters");
    let want: Vec<Plain> = std_rows().iter().map(Std::plain).collect();
    assert_eq!(read_std(&path), want);
    assert_eq!(read_std(&small), want);
    assert_eq!(read_std(&data("root_ntuple_std.root")), want);
    for file in [path, small, data("root_ntuple_std.root")] {
        let ntuple = File::open(&file, ReadOptions::new())
            .expect("open")
            .rntuple("t")
            .expect("t");
        let types: Vec<String> = ntuple
            .fields()
            .iter()
            .map(|f| f.field_type().expect("type").to_string())
            .collect();
        assert_eq!(
            types,
            [
                "AtomicI32",
                "AtomicBool",
                "Bitset<12>",
                "Bitset<70>",
                "Bitset<128>",
                "Owned<f32>",
                "Owned<String>",
                "Vec<Bitset<5>>",
                "Owned<Vec<f32>>",
            ],
            "{}",
            file.display()
        );
        // A bitset reads as an array of `bool`, an atomic as its number.
        let flags = ntuple.column::<[bool; 12]>("flags").expect("flags");
        assert_eq!(flags.read(1..2).expect("flags"), [bits::<12>(0x802).0]);
        let count = ntuple.column::<i32>("count").expect("count");
        assert_eq!(count.read(..3).expect("count"), [-50, -43, -36]);
    }
}

/// Columns typed at run time are written as rows of these types are: an
/// atomic of a float, which no Rust atomic is, too.
#[test]
fn std_fields_are_written_from_columns() {
    let path = out("std_columns.root");
    let fields = [
        ("level", FieldType::Atomic(Scalar::F64)),
        ("flags", FieldType::Bitset(3)),
        (
            "hit",
            FieldType::Owned(Box::new(FieldType::Scalar(Scalar::F32))),
        ),
    ];
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut w = f
        .rntuple_columns("t", &fields, RNTupleOptions::new())
        .expect("write");
    w.write(
        &Batch::from_columns([
            ("level", Column::from(vec![0.5_f64, -1.25])),
            (
                "flags",
                Column::from(vec![[true, false, true], [false, false, true]]),
            ),
            ("hit", Column::from(vec![vec![2.5_f32], vec![]])),
        ])
        .expect("write"),
    )
    .expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let ntuple = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("t");
    let types: Vec<FieldType> = ntuple
        .fields()
        .iter()
        .map(|f| f.field_type().expect("type"))
        .collect();
    assert_eq!(types, fields.map(|(_, ty)| ty));
    let level = ntuple.column::<f64>("level").expect("level");
    assert_eq!(level.read(..).expect("level"), [0.5, -1.25]);
    let rows: Vec<(Bitset<3>, Owned<f32>)> = ntuple
        .rows_of::<(Bitset<3>, Owned<f32>)>(["flags", "hit"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows,
        [
            (Bitset([true, false, true]), Owned(Some(Box::new(2.5)))),
            (Bitset([false, false, true]), Owned(None))
        ]
    );
}

/// What a `std::bitset`, a `std::array`, a `std::atomic` and a
/// `std::unique_ptr` cannot hold is refused, saying what.
#[test]
fn std_fields_refuse_what_they_cannot_hold() {
    let path = out("std_refused.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let e = f
        .rntuple_columns("t", &[("b", FieldType::Bitset(0))], RNTupleOptions::new())
        .expect_err("no bits");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "a `std::bitset<0>`, which an RNTuple has no field for: leave the field out (in column `b`, in key `t`)"
    );
    // Nor an array: format 1.1.0.2 forbids both.
    let none = FieldType::Array {
        len: 0,
        item: Box::new(FieldType::Scalar(Scalar::F32)),
    };
    let e = f
        .rntuple_columns("t", &[("a", none)], RNTupleOptions::new())
        .expect_err("no items");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "a `std::array<float,0>`, of no item, which an RNTuple has no field for: leave the field out (in column `a`, in key `t`)"
    );
    let pointer = FieldType::Owned(Box::new(FieldType::Scalar(Scalar::I32)));
    let mut w = f
        .rntuple_columns("t", &[("p", pointer)], RNTupleOptions::new())
        .expect("write");
    let e = w
        .write(&Batch::from_columns([("p", Column::from(vec![vec![1_i32, 2]]))]).expect("write"))
        .expect_err("two");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert_eq!(
        e.to_string(),
        "the column holds Jagged<i32>, not Owned<i32> as it was declared (in column `p`, in key `t`)"
    );
    w.finish().expect("write");
    let mut w = f
        .rntuple_columns(
            "u",
            &[("a", FieldType::Atomic(Scalar::I32))],
            RNTupleOptions::new(),
        )
        .expect("write");
    let e = w
        .write(&Batch::from_columns([("a", Column::from(vec![1_i64]))]).expect("write"))
        .expect_err("wider");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert_eq!(
        e.to_string(),
        "the column holds i64, not AtomicI32 as it was declared (in column `a`, in key `u`)"
    );
    w.finish().expect("write");
    let fields = [
        ("b", FieldType::Bitset(3)),
        ("x", FieldType::Atomic(Scalar::F64)),
    ];
    let mut w = f
        .rntuple_columns("v", &fields, RNTupleOptions::new())
        .expect("write");
    for (name, column, found, declared) in [
        ("b", Column::from(vec![[true; 4]]), "[bool; 4]", "Bitset<3>"),
        ("b", Column::from(vec![[1_u8; 3]]), "[u8; 3]", "Bitset<3>"),
        ("x", Column::from(vec![0.5_f32]), "f32", "Atomic<f64>"),
    ] {
        let other = if name == "x" {
            ("b", Column::from(vec![[true; 3]]))
        } else {
            ("x", Column::from(vec![0.5_f64]))
        };
        let e = w
            .write(&Batch::from_columns([(name, column), other]).expect("write"))
            .expect_err(found);
        assert_eq!(e.kind(), ErrorKind::TypeMismatch);
        assert_eq!(
            e.to_string(),
            format!(
                "the column holds {found}, not {declared} as it was declared \
                 (in column `{name}`, in key `v`)"
            )
        );
    }
    w.finish().expect("write");
    f.finish().expect("write");
}

/// ROOT reads the `std::atomic`, `std::bitset` and `std::unique_ptr`
/// fields we write through their C++ types as it reads its own, field
/// records and values; and an atomic of a double.
#[test]
fn root_reads_our_std_fields_as_its_own() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("root_std.root");
    write_std(&path, RNTupleOptions::default());
    let small = out("root_std_small.root");
    write_std(&small, small_pages());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_ntuple_std.C");
    let dump = |file: &Path| {
        let out = std::process::Command::new(&root)
            .args(["-b", "-q", "-l"])
            .arg(format!(
                "{}(\"{}\", \"t\")",
                script.display(),
                file.display()
            ))
            .output()
            .expect("run root");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        assert!(
            !stderr.contains("Error") && !stderr.contains("Warning"),
            "{stderr}"
        );
        stdout
            .lines()
            .filter(|l| !l.starts_with("Processing "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let theirs = dump(&data("root_ntuple_std.root"));
    assert!(theirs.contains("\n17 hits [ 4.25 4.5 ]"), "{theirs}");
    assert_eq!(dump(&path), theirs);
    assert_eq!(dump(&small), theirs);

    let doubles = out("root_std_double.root");
    let f = FileWriter::create(&doubles, WriteOptions::new()).expect("write");
    let mut w = f
        .rntuple_columns(
            "d",
            &[("x", FieldType::Atomic(Scalar::F64))],
            RNTupleOptions::new(),
        )
        .expect("write");
    w.write(&Batch::from_columns([("x", Column::from(vec![0.5_f64, -1e300]))]).expect("write"))
        .expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let macro_path = out("root_std_double.C");
    std::fs::write(
        &macro_path,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <TROOT.h>
#include <atomic>
// ROOT 6.34 has the RNTuple classes in ROOT::Experimental; later versions
// in ROOT.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void root_std_double(const char *p) {
  auto r = RNT::RNTupleReader::Open("d", p);
  auto x = r->GetView<std::atomic<double>>("x");
  for (auto i : r->GetEntryRange())
    printf("X %.17g\n", x(i).load());
}
"#,
    )
    .expect("macro");
    let run = std::process::Command::new(&root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\")",
            macro_path.display(),
            doubles.display()
        ))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let xs: Vec<&str> = stdout.lines().filter(|l| l.starts_with("X ")).collect();
    assert_eq!(xs, ["X 0.5", "X -1.0000000000000001e+300"], "{stdout}");
}

/// One of two: an atomic or a bitset (`std::variant`).
#[derive(Root, Debug)]
enum Pick {
    Count(AtomicI32),
    Bits(Bitset<5>),
}

/// Atomics and bitsets inside collections, pointers, arrays and variants.
#[derive(Root, Debug)]
struct Nested {
    counts: Vec<AtomicI32>,
    maybe: Owned<AtomicI32>,
    flags: Owned<Bitset<3>>,
    pair: [AtomicI32; 2],
    lists: Vec<[AtomicU8; 2]>,
    pick: Pick,
}

/// What a `Nested` holds, to compare.
type NestedPlain = (
    Vec<i32>,
    Option<i32>,
    Option<Bitset<3>>,
    [i32; 2],
    Vec<[u8; 2]>,
    Result<i32, Bitset<5>>,
);

impl Nested {
    fn of(i: u8) -> Self {
        let n = i32::from(i);
        Self {
            counts: (0..n % 3).map(|k| AtomicI32::new(n * 10 + k)).collect(),
            maybe: Owned(i.is_multiple_of(2).then(|| Box::new(AtomicI32::new(-n)))),
            flags: Owned((!i.is_multiple_of(3)).then(|| Box::new(bits(usize::from(i))))),
            pair: [AtomicI32::new(n), AtomicI32::new(n + 1)],
            lists: (0..i % 2)
                .map(|k| [AtomicU8::new(i), AtomicU8::new(k)])
                .collect(),
            pick: if i.is_multiple_of(2) {
                Pick::Count(AtomicI32::new(7 * n))
            } else {
                Pick::Bits(bits(usize::from(i)))
            },
        }
    }

    fn plain(&self) -> NestedPlain {
        let load = |a: &AtomicI32| a.load(Ordering::Relaxed);
        (
            self.counts.iter().map(load).collect(),
            self.maybe.0.as_deref().map(load),
            self.flags.0.as_deref().copied(),
            self.pair.each_ref().map(load),
            self.lists
                .iter()
                .map(|l| l.each_ref().map(|a| a.load(Ordering::Relaxed)))
                .collect(),
            match &self.pick {
                Pick::Count(c) => Ok(load(c)),
                Pick::Bits(b) => Err(*b),
            },
        )
    }
}

/// Atomics and bitsets in lists, pointers, arrays and variants, read back
/// as written across small clusters and pages.
#[test]
fn std_fields_nest() {
    let path = out("std_nested.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut w = f.rntuple::<Nested>("t", small_pages()).expect("write");
    w.extend((0..30).map(Nested::of)).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let ntuple = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("t");
    let read: Vec<NestedPlain> = ntuple
        .rows::<Nested>()
        .expect("rows")
        .map(|row| row.expect("row").plain())
        .collect();
    let want: Vec<NestedPlain> = (0..30).map(|i| Nested::of(i).plain()).collect();
    assert_eq!(read, want);
    let types: Vec<String> = ntuple
        .fields()
        .iter()
        .map(|f| f.field_type().expect("type").to_string())
        .collect();
    assert_eq!(
        types,
        [
            "Vec<AtomicI32>",
            "Owned<AtomicI32>",
            "Owned<Bitset<3>>",
            "[AtomicI32; 2]",
            "Vec<[AtomicU8; 2]>",
            "a variant of AtomicI32, Bitset<5>",
        ]
    );
}

/// A type named as the one derived, but elsewhere, is not the type itself.
#[test]
fn std_types_of_the_same_name_elsewhere_are_fields() {
    mod other {
        #[derive(rhizoid_io::Root, Debug)]
        pub(super) struct Nested {
            pub(super) x: f32,
        }
    }
    #[derive(Root, Debug)]
    struct Nested {
        inner: other::Nested,
    }
    let FieldType::Record(record) = FieldType::of::<Nested>() else {
        unreachable!("a record")
    };
    assert_eq!(record.members().count(), 1);
}

/// Three types, each held by the one before, through a `Vec` and an
/// `Owned`, down to lists six deep: a nesting that ends.
#[derive(Root, Debug, PartialEq)]
struct Shower {
    hits: Vec<Deposit>,
}

#[derive(Root, Debug, PartialEq)]
struct Deposit {
    cell: Owned<Cell>,
}

/// Lists six deep.
type Steps = Vec<Vec<Vec<Vec<Vec<Vec<f32>>>>>>;

#[derive(Root, Debug, PartialEq)]
struct Cell {
    id: u16,
    steps: Steps,
}

fn shower(i: u16) -> Shower {
    let deposit = |j: u16| Deposit {
        cell: Owned(j.is_multiple_of(2).then(|| {
            let step = f32::from(i + j);
            Box::new(Cell {
                id: 10 * i + j,
                steps: vec![vec![vec![vec![vec![vec![step; usize::from(j)]]]]]],
            })
        })),
    };
    Shower {
        hits: (0..i % 4).map(deposit).collect(),
    }
}

/// Types that hold one another without a cycle, however deep, have a field
/// type, are written and read back.
#[test]
fn deep_finite_nesting_reads_back_as_written() {
    assert_eq!(
        FieldType::of::<Steps>().to_string(),
        "Vec<Vec<Vec<Vec<Vec<Vec<f32>>>>>>"
    );
    let path = out("deep.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut w = f
        .rntuple::<Shower>("t", RNTupleOptions::new())
        .expect("write");
    w.extend((0..9).map(shower)).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let back: Vec<Shower> = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("t")
        .expect("rntuple")
        .rows::<Shower>()
        .expect("rows")
        .map(|row| row.expect("row"))
        .collect();
    assert_eq!(back, (0..9).map(shower).collect::<Vec<_>>());
}
