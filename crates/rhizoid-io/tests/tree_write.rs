//! Writing flat trees: every leaf type the writer supports, read back
//! by us, and checked against ROOT and uproot.
//!
//! `tests/cross/root_tree.C` makes ROOT write a tree with the same branches
//! and values as [`rows`] (the fixture `tests/data/root_tree.root`). We
//! write those rows too; then:
//!
//! - we read our file as we read ROOT's, value for value;
//! - with `RHIZOID_ORACLE_PYTHON` (a Python with uproot), uproot reads both
//!   files the same;
//! - with `RHIZOID_ROOT` (a `root` executable), ROOT reads both files the
//!   same, entry by entry, without a warning.

use std::path::{Path, PathBuf};

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::{Branch, TreeOptions};
use rhizoid_io::{
    Compression, ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions,
};

mod support;

/// The rows of `root_tree.C`.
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
    #[root(count = "n")]
    jag: Vec<f64>,
    str: String,
}

/// Row `i` of `root_tree.C` (which writes rows 0 to 19).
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

/// The rows of `root_tree.C`.
fn rows() -> Vec<Every> {
    (0..20).map(row).collect()
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhizoid-tree-write-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join(name)
}

fn write_every(path: &Path, options: TreeOptions) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Every>("t", options.title("every leaf type"))
        .expect("write");
    t.extend(rows()).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
}

fn write_every_with(path: &Path, options: TreeOptions, compression: Compression) {
    let f =
        FileWriter::create(path, WriteOptions::default().compression(compression)).expect("open");
    let mut t = f
        .tree::<Every>("t", options.title("every leaf type"))
        .expect("write");
    t.extend(rows()).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
}

/// ROOT's old algorithm (306).
fn old() -> Compression {
    Compression::new(rhizoid_io::Algorithm::OldRoot, 6).expect("old")
}

#[test]
fn every_leaf_type_reads_back_as_written() {
    let path = out("every.root");
    write_every(&path, TreeOptions::default());
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let report = file.check().expect("check");
    assert!(report.is_ok(), "{report:?}");
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.len(), 20);
    let read: Vec<Every> = tree
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
    // The counter is a branch of its own, before the array it counts.
    let names: Vec<&str> = tree.branches().iter().map(Branch::name).collect();
    assert_eq!(
        names,
        [
            "b", "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "f32", "f64", "xyz", "n",
            "jag", "str"
        ]
    );
}

#[test]
fn we_read_our_tree_as_we_read_roots() {
    let path = out("ours.root");
    write_every(&path, TreeOptions::default());
    let theirs: Vec<Every> = File::open(data("root_tree.root"), ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree")
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(theirs, rows());
}

/// The members of an object as `path = value` lines, but for `skip`.
fn flatten(prefix: &str, o: &rhizoid_io::DynObject, skip: &[&str], out: &mut Vec<String>) {
    for base in o.bases() {
        flatten(&format!("{prefix}[{}]", base.class()), base, skip, out);
    }
    for (name, v) in o.members() {
        if skip.contains(&name) {
            continue;
        }
        let path = format!("{prefix}.{name}");
        match v {
            rhizoid_io::Value::Object(o) => {
                out.push(format!("{path}: {}", o.class()));
                flatten(&path, o, skip, out);
            }
            rhizoid_io::Value::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    match item {
                        rhizoid_io::Value::Object(o) => {
                            out.push(format!("{path}[{i}]: {}", o.class()));
                            flatten(&format!("{path}[{i}]"), o, skip, out);
                        }
                        v => out.push(format!("{path}[{i}] = {v}")),
                    }
                }
            }
            v => out.push(format!("{path} = {v}")),
        }
    }
}

/// The tree object, member by member, is ROOT's but for where the baskets
/// are, how large they came out, and ROOT's empty slots in `fBaskets`.
#[test]
fn tree_object_matches_roots() {
    let path = out("object.root");
    // ROOT's level, which `fCompress` holds.
    write_every_with(&path, TreeOptions::default(), Compression::zlib::<1>());
    let dump = |p: &Path| -> Vec<String> {
        let f = File::open(p, ReadOptions::new()).expect("open");
        let t: rhizoid_io::DynObject = f.get("t").expect("tree object");
        let mut out = Vec::new();
        let skip = [
            "fTotBytes",
            "fZipBytes",
            "fBasketBytes",
            "fBasketSeek",
            "fBaskets",
        ];
        flatten("t", &t, &skip, &mut out);
        out
    };
    let (ours, theirs) = (dump(&path), dump(&data("root_tree.root")));
    for (a, b) in ours.iter().zip(&theirs) {
        assert_eq!(a, b);
    }
    assert_eq!(ours.len(), theirs.len());
}

#[test]
fn clusters_hold_the_same_entries_in_every_branch() {
    let path = out("clusters.root");
    write_every(&path, TreeOptions::default().cluster_entries(7));
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.clusters(), [0..7, 7..14, 14..20]);
    for b in tree.branches() {
        assert_eq!(b.num_baskets(), 3, "{}", b.name());
    }
    let read: Vec<Every> = tree
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
    let t: rhizoid_io::DynObject = file.get("t").expect("tree object");
    assert_eq!(
        t.get("fAutoFlush").and_then(rhizoid_io::Value::as_i64),
        Some(7)
    );
}

#[test]
fn the_first_cluster_ends_at_the_byte_budget_and_sets_the_size() {
    let path = out("budget.root");
    // About 130 bytes a row: the first cluster ends at row 8.
    write_every(&path, TreeOptions::default().cluster_bytes(1000));
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let clusters = tree.clusters();
    let first = clusters[0].end;
    assert!(first > 1 && first < 20, "{clusters:?}");
    assert!(
        clusters[..clusters.len() - 1]
            .iter()
            .all(|c| c.end - c.start == first)
    );
    let read: Vec<Every> = tree
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
}

#[derive(Root, Debug, PartialEq, Clone)]
struct Muons {
    #[root(count = "nMuon")]
    pt: Vec<f32>,
    #[root(count = "nMuon")]
    eta: Vec<f32>,
    // Default counter: n_jets.
    jets: Vec<i32>,
}

#[test]
fn fields_can_share_a_counter() {
    let path = out("shared.root");
    let rows = vec![
        Muons {
            pt: vec![1.0, 2.0],
            eta: vec![0.1, 0.2],
            jets: vec![],
        },
        Muons {
            pt: vec![],
            eta: vec![],
            jets: vec![7, 8, 9],
        },
        Muons {
            pt: vec![3.0],
            eta: vec![0.3],
            jets: vec![1],
        },
    ];
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Muons>("Events", TreeOptions::new())
        .expect("write");
    t.extend(&rows).expect("write");
    // Different lengths under one counter: refused, and not written.
    let bad = Muons {
        pt: vec![1.0],
        eta: vec![],
        jets: vec![],
    };
    let e = t.fill(&bad).expect_err("lengths differ");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(e.to_string().contains("share a counter"), "{e}");
    assert_eq!(t.len(), 3);
    t.finish().expect("write");
    f.finish().expect("write");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("Events")
        .expect("tree");
    let names: Vec<&str> = tree.branches().iter().map(Branch::name).collect();
    assert_eq!(names, ["nMuon", "pt", "eta", "n_jets", "jets"]);
    let read: Vec<Muons> = tree
        .rows::<Muons>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows);
    let n: Vec<i32> = tree
        .column::<i32>("nMuon")
        .expect("nMuon")
        .read(..)
        .expect("read");
    assert_eq!(n, [2, 0, 1]);
}

#[test]
fn tuples_name_their_branches() {
    let path = out("tuples.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    {
        let mut t = f
            .tree::<(i32, Vec<f64>, String)>(
                "t",
                TreeOptions::new().column_names(["run", "e", "label"]),
            )
            .expect("tree");
        t.fill(&(1, vec![0.5], "a".to_owned())).expect("fill");
        t.fill(&(2, vec![], "bb".to_owned())).expect("fill");
        t.finish().expect("finish");
    }
    f.finish().expect("close");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
    let read: Vec<(i32, Vec<f64>, String)> = tree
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
fn empty_trees_and_long_strings() {
    let path = out("edge.root");
    let long = "x".repeat(300);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.tree::<(f32,)>("empty", TreeOptions::new().column_names(["x"]))
        .expect("write")
        .finish()
        .expect("write");
    let mut t = f
        .tree::<(String,)>("strings", TreeOptions::new().column_names(["s"]))
        .expect("write");
    t.fill(&(long.clone(),)).expect("write");
    t.fill(&(String::new(),)).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.tree("empty").expect("tree").len(), 0);
    let s: Vec<(String,)> = file
        .tree("strings")
        .expect("tree")
        .rows_of::<(String,)>(["s"])
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(s, [(long,), (String::new(),)]);
}

#[test]
fn what_cannot_be_written_is_refused() {
    let path = out("refused.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let e = f
        .tree::<(i32,)>("t", TreeOptions::new())
        .expect_err("tuple without names");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let e = f
        .tree::<(rhizoid_io::Value,)>("t", TreeOptions::new().column_names(["v"]))
        .expect_err("objects");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    let e = f
        .tree::<(i32, i32)>("t", TreeOptions::new().column_names(["a", "a"]))
        .expect_err("duplicate");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let e = f
        .tree::<(i32, Vec<i32>)>("t", TreeOptions::new().column_names(["n_x", "x"]))
        .expect_err("counter is a field");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let e = f
        .tree::<(i32,)>("t", TreeOptions::new().column_names(["a/b"]))
        .expect_err("bad name");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    f.finish().expect("write");
}

fn uproot(python: &str, file: &Path) -> String {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/uproot_dump_tree.py");
    let out = std::process::Command::new(python)
        .arg(script)
        .arg(file)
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
fn uproot_reads_our_tree_as_roots() {
    let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") else {
        return;
    };
    // uproot reads every codec but ROOT's old one (`CS`).
    for (name, options, compression) in [
        ("uproot1.root", TreeOptions::default(), None),
        (
            "uproot_baskets.root",
            TreeOptions::default().basket_bytes(40),
            None,
        ),
        (
            "uproot_baskets_clusters.root",
            TreeOptions::default().cluster_entries(7).basket_bytes(24),
            Some(Compression::lz4::<1>()),
        ),
        (
            "uproot3.root",
            TreeOptions::default().cluster_entries(7),
            None,
        ),
        (
            "uproot_lz4.root",
            TreeOptions::default(),
            Some(Compression::lz4::<1>()),
        ),
        (
            "uproot_zstd.root",
            TreeOptions::default().cluster_entries(3),
            Some(Compression::zstd::<5>()),
        ),
        (
            "uproot_lzma.root",
            TreeOptions::default().cluster_entries(3),
            Some(Compression::lzma::<7>()),
        ),
    ] {
        let path = out(name);
        match compression {
            Some(c) => write_every_with(&path, options, c),
            None => write_every(&path, options),
        }
        assert_eq!(
            uproot(&python, &path),
            uproot(&python, &data("root_tree.root")),
            "{name}"
        );
    }
}

/// What ROOT reads from a tree (`root_tree.C`'s dump), checking it said
/// nothing while reading.
fn root_dump(root: &str, file: &Path) -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_tree.C");
    let out = std::process::Command::new(root)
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
    assert!(
        out.status.success(),
        "ROOT failed on {}: {stderr}",
        file.display()
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(
            !(line.contains("Error in <") || line.contains("Warning in <")),
            "ROOT complained reading {}: {line}",
            file.display()
        );
    }
    assert!(stdout.contains("FILE recovered 0"), "{stdout}");
    // Without ROOT's `Processing <macro>(<path>)...` line, and the blank
    // line ROOT before 6.42 prints ahead of the output.
    let mut kept = String::new();
    for line in stdout
        .lines()
        .filter(|l| !l.starts_with("Processing ") && !l.trim().is_empty())
    {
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

/// What `root_tree.C` prints for `rows`: `%.17g` prints these values
/// (small binary fractions) as Rust does.
fn expected_dump(rows: &[Every]) -> String {
    use std::fmt::Write;
    let mut s = format!("FILE recovered 0\nTREE entries {}\n", rows.len());
    for (name, leaf, title) in [
        ("b", "TLeafO", "b/O"),
        ("i8", "TLeafB", "i8/B"),
        ("u8", "TLeafB", "u8/b"),
        ("i16", "TLeafS", "i16/S"),
        ("u16", "TLeafS", "u16/s"),
        ("i32", "TLeafI", "i32/I"),
        ("u32", "TLeafI", "u32/i"),
        ("i64", "TLeafL", "i64/L"),
        ("u64", "TLeafL", "u64/l"),
        ("f32", "TLeafF", "f32/F"),
        ("f64", "TLeafD", "f64/D"),
        ("xyz", "TLeafF", "xyz[3]/F"),
        ("n", "TLeafI", "n/I"),
        ("jag", "TLeafD", "jag[n]/D"),
        ("str", "TLeafC", "str/C"),
    ] {
        writeln!(s, "BRANCH {name} {leaf} {title}").expect("write");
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
            ("n", r.jag.len().to_string()),
        ] {
            writeln!(s, "{i} {name} {v}").expect("write");
        }
        writeln!(s, "{i} jag{jag}").expect("write");
        writeln!(s, "{i} str {}", r.str).expect("write");
    }
    s
}

#[test]
fn root_reads_our_tree_as_its_own() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let theirs = root_dump(&root, &data("root_tree.root"));
    assert_eq!(split_clusters(&theirs).1, expected_dump(&rows()));
    for (name, options, compression) in [
        ("root1.root", TreeOptions::default(), None),
        (
            "root_baskets.root",
            TreeOptions::default().basket_bytes(40),
            None,
        ),
        (
            "root_baskets_clusters.root",
            TreeOptions::default().cluster_entries(7).basket_bytes(24),
            Some(Compression::lz4::<1>()),
        ),
        (
            "root_baskets_entry.root",
            TreeOptions::default().basket_bytes(1),
            None,
        ),
        (
            "root3.root",
            TreeOptions::default().cluster_entries(7),
            None,
        ),
        (
            "root_lz4.root",
            TreeOptions::default().cluster_entries(3),
            Some(Compression::lz4::<4>()),
        ),
        (
            "root_zstd.root",
            TreeOptions::default().cluster_entries(3),
            Some(Compression::zstd::<5>()),
        ),
        (
            "root_zstd1.root",
            TreeOptions::default(),
            Some(Compression::zstd::<1>()),
        ),
        (
            "root_zstd9.root",
            TreeOptions::default(),
            Some(Compression::zstd::<9>()),
        ),
        (
            "root_old.root",
            TreeOptions::default().cluster_entries(3),
            Some(old()),
        ),
        (
            "root_lzma.root",
            TreeOptions::default().cluster_entries(3),
            Some(Compression::lzma::<7>()),
        ),
    ] {
        let path = out(name);
        match compression {
            Some(c) => write_every_with(&path, options, c),
            None => write_every(&path, options),
        }
        let (clusters, rest) = split_clusters(&root_dump(&root, &path));
        assert_eq!(rest, split_clusters(&theirs).1, "{name}");
        let ours = File::open(&path, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("tree");
        assert_eq!(clusters, ours.clusters(), "{name}: ROOT's clusters");
    }
}

/// A fresh tree written by the ROOT at hand reads as that ROOT reads it.
#[test]
fn we_read_the_tree_this_root_writes() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("made.root");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_tree.C");
    let made = std::process::Command::new(&root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success(), "{stderr}");
    let theirs = split_clusters(&root_dump(&root, &path));
    assert_eq!(theirs.1, expected_dump(&rows()));
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.clusters(), theirs.0);
    let read: Vec<Every> = tree
        .rows::<Every>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
    assert!(file.check().expect("check").is_ok());
}

/// A tree of many clusters, cut by the byte budget: ROOT reads every value
/// and walks the clusters as we wrote them.
#[test]
fn root_reads_a_large_tree() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let path = out("large.root");
    let rows: Vec<Every> = (0..30_000).map(row).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Every>("t", TreeOptions::default().cluster_bytes(500_000))
        .expect("write");
    t.extend(&rows).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
    assert!(tree.clusters().len() > 4, "{:?}", tree.clusters());
    let (clusters, rest) = split_clusters(&root_dump(&root, &path));
    assert_eq!(clusters, tree.clusters());
    assert!(rest == expected_dump(&rows), "ROOT read other values");

    // With the default options: one cluster, of several baskets a branch.
    let path = out("large_default.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Every>("t", TreeOptions::new()).expect("write");
    t.extend(&rows).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
    assert_eq!(tree.clusters(), std::slice::from_ref(&(0..30_000)));
    assert!(
        tree.branches().iter().any(|b| b.num_baskets() > 1),
        "one basket a branch"
    );
    let (clusters, rest) = split_clusters(&root_dump(&root, &path));
    assert_eq!(clusters, tree.clusters());
    assert!(rest == expected_dump(&rows), "ROOT read other values");
}

/// Zstandard at each of ROOT's levels, 501 to 509 (the library's 2 to 18),
/// on 30 000 rows: ROOT reads every
/// value, and uproot reads what it reads from the same tree uncompressed.
#[test]
fn root_and_uproot_read_zstd_at_every_level() {
    let root = std::env::var("RHIZOID_ROOT").ok();
    let python = std::env::var("RHIZOID_ORACLE_PYTHON").ok();
    if root.is_none() && python.is_none() {
        return;
    }
    let rows: Vec<Every> = (0..30_000).map(row).collect();
    let write = |path: &Path, compression: Compression| {
        let f = FileWriter::create(path, WriteOptions::default().compression(compression))
            .expect("open");
        let mut t = f.tree::<Every>("t", TreeOptions::new()).expect("write");
        t.extend(&rows).expect("write");
        t.finish().expect("write");
        f.finish().expect("write");
    };
    let plain = out("zstd_none.root");
    write(&plain, Compression::NONE);
    let theirs = python.as_deref().map(|p| uproot(p, &plain));
    for level in 1..=9 {
        let path = out(&format!("zstd_{level}.root"));
        let zstd = Compression::new(rhizoid_io::Algorithm::Zstd, level).expect("level");
        write(&path, zstd);
        let size = |p: &Path| std::fs::metadata(p).expect("size").len();
        assert!(
            size(&path) < size(&plain) / 2,
            "level {level}: not compressed"
        );
        if let Some(root) = &root {
            let (_, rest) = split_clusters(&root_dump(root, &path));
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

/// A branch's part of a cluster is cut into baskets of a bounded size; the
/// cluster stays one, and every row reads back, whole or by range.
#[test]
fn baskets_are_bounded_within_clusters() {
    for limit in [1, 4, 24, 40, 1000] {
        for (cluster, clusters) in [
            (None, std::iter::once(0..20).collect::<Vec<_>>()),
            (Some(7), vec![0..7, 7..14, 14..20]),
        ] {
            let mut options = TreeOptions::default().basket_bytes(limit);
            if let Some(n) = cluster {
                options = options.cluster_entries(n);
            }
            let path = out("bounded.root");
            write_every(&path, options);
            support::accounting::check_byte_totals(&path, "t");
            let file = File::open(&path, ReadOptions::new()).expect("open");
            let tree = file.tree("t").expect("tree");
            assert_eq!(tree.clusters(), clusters, "{limit} {cluster:?}");
            // `i32`: four bytes an entry, so `limit / 4` entries a basket.
            let per = u64::try_from(limit / 4).expect("small").max(1);
            let want: u64 = clusters
                .iter()
                .map(|c| (c.end - c.start).div_ceil(per))
                .sum();
            let i32s = tree.find_branch("i32").expect("i32");
            assert_eq!(
                u64::try_from(i32s.num_baskets()).expect("n"),
                want,
                "{limit}"
            );
            let read: Vec<Every> = tree
                .rows::<Every>()
                .expect("rows")
                .map(Result::unwrap)
                .collect();
            assert_eq!(read, rows(), "{limit} {cluster:?}");
            let jag = tree
                .column::<rhizoid_io::columnar::Jagged<f64>>("jag")
                .expect("jag");
            let str_ = tree.column::<String>("str").expect("str");
            for (lo, hi) in [(0_u64, 1_u64), (6, 9), (13, 20)] {
                let of = usize::try_from(lo).expect("lo")..usize::try_from(hi).expect("hi");
                let part = jag.read(lo..hi).expect("range");
                let part: Vec<Vec<f64>> = part.iter().map(<[f64]>::to_vec).collect();
                let all = rows();
                let want: Vec<Vec<f64>> = all[of.clone()].iter().map(|r| r.jag.clone()).collect();
                assert_eq!(part, want, "{limit} {lo}..{hi}");
                let want: Vec<String> = all[of].iter().map(|r| r.str.clone()).collect();
                assert_eq!(str_.read(lo..hi).expect("range"), want, "{limit}");
            }
        }
    }
}

/// With the default options, one entry of a large tree costs one basket of
/// 128000 bytes at most, not the branch's whole cluster; a tree whose
/// branches each fit in one basket keeps ROOT's `fAutoFlush`.
#[test]
fn one_entry_costs_one_bounded_basket() {
    let path = out("one_entry.root");
    let rows: Vec<Every> = (0..30_000).map(row).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Every>("t", TreeOptions::new()).expect("write");
    t.extend(&rows).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    assert_eq!(tree.clusters(), std::slice::from_ref(&(0..30_000)));
    for branch in ["f64", "xyz", "jag", "str"] {
        let before = tree.read_stats();
        tree.read(branch, 12_345..12_346).expect("one entry");
        let after = tree.read_stats();
        assert_eq!(after.baskets - before.baskets, 1, "{branch}");
        let bytes = after.bytes_decompressed - before.bytes_decompressed;
        // The offsets' count and last slot come on top of the limit.
        assert!((8..=128_008).contains(&bytes), "{branch}: {bytes} bytes");
    }
    let auto_flush = |p: &Path| -> Option<i64> {
        let t: rhizoid_io::DynObject = File::open(p, ReadOptions::new())
            .expect("open")
            .get("t")
            .expect("tree");
        t.get("fAutoFlush").and_then(rhizoid_io::Value::as_i64)
    };
    assert_eq!(auto_flush(&path), Some(30_000));
    let small = out("one_entry_small.root");
    write_every(&small, TreeOptions::default());
    assert_eq!(auto_flush(&small), Some(-30_000_000));
}

/// Each branch's byte totals are its baskets', over clusters of several
/// baskets.
#[test]
fn byte_totals_are_the_baskets() {
    let path = out("totals.root");
    write_every(&path, TreeOptions::default().cluster_entries(6));
    let baskets = support::accounting::check_byte_totals(&path, "t");
    // Four clusters of each of the 15 branches (the counter `n` included).
    assert_eq!(baskets, 4 * 15);
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Budget {
    a: i32,
    #[root(count = "n")]
    v: Vec<f64>,
    s: String,
}

/// A cluster ends at the first entry at which the buffered bytes reach
/// the budget: each entry here buffers 4 (`n`) + 4 (`a`) + 24 (`v`) +
/// 4 (`s`: its length byte and 3 characters) bytes, and the 4-byte start
/// of `s` in its basket.
#[test]
fn the_byte_budget_counts_values_and_starts() {
    let path = out("budget_exact.root");
    let rows: Vec<Budget> = (0..100)
        .map(|i| Budget {
            a: i,
            v: vec![f64::from(i); 3],
            s: format!("{i:03}"),
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f
        .tree::<Budget>("t", TreeOptions::default().cluster_bytes(1000))
        .expect("write");
    t.extend(&rows).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    // 40 bytes an entry: 25 entries reach 1000.
    assert_eq!(tree.clusters()[0], 0..25, "{:?}", tree.clusters());
    let read: Vec<Budget> = tree.rows().expect("rows").map(Result::unwrap).collect();
    assert_eq!(read, rows);
}

/// `finish` writes the tree then, not when the file closes; `entries`
/// counts the rows filled.
#[test]
fn finish_writes_the_tree_at_once() {
    let sink = support::accounting::Shared::default();
    let f = FileWriter::to_sink(Box::new(sink.clone()), "finish.root", WriteOptions::new())
        .expect("create");
    let mut t = f.tree::<Every>("t", TreeOptions::new()).expect("tree");
    assert_eq!(t.len(), 0);
    t.extend(rows()).expect("fill");
    assert_eq!(t.len(), 20);
    let before = sink.len();
    t.finish().expect("finish");
    assert!(sink.len() > before, "finish wrote nothing");
    f.finish().expect("close");
    let file = File::from_source(sink.bytes(), ReadOptions::new()).expect("open");
    let read: Vec<Every> = file
        .tree("t")
        .expect("tree")
        .rows()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows());
}

#[derive(Root, Clone)]
struct Clash {
    #[root(rename = "n")]
    size: i32,
    #[root(count = "n")]
    values: Vec<f32>,
}

#[derive(Root, Clone)]
struct One {
    x: i32,
}

/// A counter cannot have the name of a field that is not it.
#[test]
fn counters_are_not_other_fields() {
    let path = out("clash.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    let e = f
        .tree::<Clash>("t", TreeOptions::new())
        .map(drop)
        .expect_err("clash");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(e.to_string().contains("is also a field"), "{e}");
}

/// A name being written is refused, and said to be dropped only when its
/// own writer was. A writer dropped before `finish` writes nothing: the
/// file's `finish` fails, naming it, and leaves the file not closed.
#[test]
fn names_being_written_say_whose_writer_was_dropped() {
    let path = out("dropped.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    let mut t = f.tree::<One>("t", TreeOptions::new()).expect("write");
    t.fill(&One { x: 1 }).expect("write");
    drop(f.tree::<One>("u", TreeOptions::new()).expect("write"));
    let e = f
        .tree::<One>("t", TreeOptions::new())
        .map(drop)
        .expect_err("being written");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(e.to_string(), "`t` is being written in this session");
    drop(t);
    let e = f
        .tree::<One>("t", TreeOptions::new())
        .map(drop)
        .expect_err("being written");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(
        e.to_string(),
        "the writer of `t` was dropped before `finish`: `t` stays taken, nothing it wrote is \
         in the file, and finishing the file fails; call `finish` on every writer"
    );
    let d = f.mkdir("d").expect("write");
    let mut tree = d.tree::<One>("u", TreeOptions::new()).expect("write");
    tree.fill(&One { x: 2 }).expect("write");
    tree.finish().expect("write");
    // And of RNTuples.
    let mut ntuple = f.rntuple::<One>("n", RNTupleOptions::new()).expect("write");
    ntuple.fill(&One { x: 3 }).expect("write");
    drop(f.rntuple::<One>("m", RNTupleOptions::new()).expect("write"));
    let e = f
        .rntuple::<One>("n", RNTupleOptions::new())
        .map(drop)
        .expect_err("being written");
    assert_eq!(e.to_string(), "`n` is being written in this session");
    drop(ntuple);
    let e = f
        .rntuple::<One>("n", RNTupleOptions::new())
        .map(drop)
        .expect_err("being written");
    assert_eq!(
        e.to_string(),
        "the writer of `n` was dropped before `finish`: `n` stays taken, nothing it wrote is \
         in the file, and finishing the file fails; call `finish` on every writer"
    );
    let mut ntuple = d.rntuple::<One>("m", RNTupleOptions::new()).expect("write");
    ntuple.fill(&One { x: 4 }).expect("write");
    ntuple.finish().expect("write");
    let mut kept = f.tree::<One>("kept", TreeOptions::new()).expect("write");
    kept.fill(&One { x: 5 }).expect("write");
    kept.finish().expect("write");
    let e = f.finish().expect_err("writers dropped");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        "the writers of `u`, `t`, `m`, `n` were dropped before `finish`, so they are not in \
         the file, and the file was left not closed (`File::open` recovers what was finished); \
         call `finish` on every writer before finishing the file"
    );
    // Recovered: what was finished at the top is there, what was dropped
    // is not.
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics().len(), 1);
    for name in ["t", "u", "n", "m"] {
        assert!(!file.contains(name), "{name}");
    }
    assert_eq!(file.tree("kept").expect("kept").len(), 1);
}

/// The error for one dropped writer names it alone, and an update with one
/// is not committed.
#[test]
fn a_dropped_writer_fails_its_update() {
    let path = out("dropped_update.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut t = f.tree::<One>("kept", TreeOptions::new()).expect("create");
    t.fill(&One { x: 1 }).expect("create");
    t.finish().expect("create");
    f.finish().expect("create");
    let original = std::fs::read(&path).expect("read");
    let file = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let mut t = file
        .mkdir("d")
        .expect("mkdir")
        .tree::<One>("t", TreeOptions::new())
        .expect("tree");
    t.fill(&One { x: 2 }).expect("fill");
    drop(t);
    let e = file.finish().expect_err("writer dropped");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(e.object_path(), Some("d/t"));
    assert_eq!(
        e.to_string(),
        "the writer of `d/t` was dropped before `finish`, so it is not in the file, and the \
         update was not committed; call `finish` on every writer before finishing the file"
    );
    assert_eq!(std::fs::read(&path).expect("read"), original);

    // `abort` with a writer dropped is what was asked: it succeeds, and
    // the file is as it was.
    let file = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let mut t = file.tree::<One>("t", TreeOptions::new()).expect("tree");
    t.fill(&One { x: 3 }).expect("fill");
    drop(t);
    file.abort().expect("abort");
    assert_eq!(std::fs::read(&path).expect("read"), original);
}

/// A dropped writer that had written whole clusters leaves them behind,
/// referred to by nothing: the file, recovered, reads without it.
#[test]
fn a_dropped_writer_with_clusters_is_not_recovered() {
    let path = out("dropped_clusters.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    let mut kept = f.tree::<One>("kept", TreeOptions::new()).expect("write");
    kept.extend((0..10).map(|x| One { x })).expect("write");
    kept.finish().expect("write");
    let mut t = f
        .tree::<One>("t", TreeOptions::new().cluster_entries(2))
        .expect("write");
    t.extend((0..7).map(|x| One { x })).expect("write");
    drop(t);
    let e = f.finish().expect_err("writer dropped");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics().len(), 1, "not closed, recovered");
    assert!(!file.contains("t"));
    let keys: Vec<String> = file.keys().map(|k| k.name().to_owned()).collect();
    assert_eq!(keys, ["kept"]);
    let x: Vec<i32> = file
        .tree("kept")
        .expect("kept")
        .column::<i32>("x")
        .expect("x")
        .read(..)
        .expect("read");
    assert_eq!(x, (0..10).collect::<Vec<_>>());
}

/// A file aborted with a writer dropped is no error: it is left not
/// closed, and recovered without the tree.
#[test]
fn an_abort_passes_over_a_dropped_writer() {
    let path = out("dropped_and_aborted.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    let mut t = f.tree::<One>("t", TreeOptions::new()).expect("write");
    t.fill(&One { x: 1 }).expect("write");
    drop(t);
    f.abort().expect("abort");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics().len(), 1, "not closed, recovered");
    assert!(!file.contains("t"));
}

/// A panic while a file is written, with a writer open, leaves the file
/// not closed, recovered without the tree.
#[test]
fn a_panic_while_writing_leaves_the_file_not_closed() {
    let path = out("panicked.root");
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
        f.put("note", &rhizoid_io::objects::Named::new("note", "before"))
            .expect("put");
        let mut t = f.tree::<One>("t", TreeOptions::new()).expect("tree");
        t.fill(&One { x: 1 }).expect("fill");
        assert!(t.is_empty(), "the panic, before the writers are finished");
    }));
    assert!(panicked.is_err());
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.diagnostics().len(), 1, "not closed, recovered");
    assert!(file.contains("note") && !file.contains("t"));
}

/// A name taken in this session is said to be taken, with no advice to
/// extend it, which only what the file had before can be.
#[test]
fn names_taken_in_this_session_are_not_to_be_extended() {
    let path = out("taken.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<One>("t", TreeOptions::new()).expect("write");
    t.fill(One { x: 1 }).expect("write");
    t.finish().expect("write");
    let e = f
        .tree::<One>("t", TreeOptions::new())
        .map(drop)
        .expect_err("taken");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{e}");
    assert!(!e.to_string().contains("if_exists"), "{e}");
    f.finish().expect("write");
}

/// An object is removed while a tree of another name is being written.
#[test]
fn objects_are_removed_beside_trees_being_written() {
    let path = out("remove-beside.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("n", &rhizoid_io::objects::Named::new("n", "t"))
        .expect("write");
    let t = f.tree::<One>("t", TreeOptions::new()).expect("write");
    f.remove("n").expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let names: Vec<String> = File::open(&path, ReadOptions::new())
        .expect("open")
        .keys()
        .map(|k| k.name().to_owned())
        .collect();
    assert_eq!(names, ["t"]);
}

#[derive(Root, Clone)]
#[root(class = "Versioned", version = 1)]
struct VersionOne {
    x: i32,
}

#[derive(Root, Clone)]
#[root(class = "Versioned", version = 2)]
struct VersionTwo {
    x: i32,
}

/// Two versions of a class of one layout are both described.
#[test]
fn versions_of_one_layout_are_each_described() {
    let path = out("versions.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("one", &VersionOne { x: 1 }).expect("write");
    f.put("two", &VersionTwo { x: 2 }).expect("write");
    f.finish().expect("write");
    let infos = File::open(&path, ReadOptions::new())
        .expect("open")
        .streamer_infos()
        .expect("infos");
    let mut versions: Vec<i32> = infos
        .iter()
        .filter(|i| i.class_name() == "Versioned")
        .map(rhizoid_io::streamer::StreamerInfo::class_version)
        .collect();
    versions.sort_unstable();
    assert_eq!(versions, [1, 2]);
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Many {
    x: f64,
    v: Vec<f32>,
}

/// Hundreds of zlib baskets a branch, read a window at a time (in parallel
/// with the `rayon` feature): the values in order, and of two damaged
/// baskets the first one's error.
#[test]
fn many_compressed_baskets_read_in_order() {
    let rows: Vec<Many> = (0..20_000u16)
        .map(|i| Many {
            x: f64::from(i),
            v: (0..i % 5).map(|k| f32::from(i) + f32::from(k)).collect(),
        })
        .collect();
    let path = out("many_baskets.root");
    let options = WriteOptions::default().compression(Compression::zlib::<1>());
    let out = FileWriter::create(&path, options).expect("open");
    let mut writer = out
        .tree::<Many>("t", TreeOptions::default().basket_bytes(512))
        .expect("write");
    writer.extend(&rows).expect("write");
    writer.finish().expect("write");
    out.finish().expect("write");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
    assert!(tree.branches().iter().all(|b| b.num_baskets() > 64));
    let x = tree.column::<f64>("x").expect("x").read(..).expect("x");
    assert_eq!(x, rows.iter().map(|r| r.x).collect::<Vec<_>>());
    let v = tree
        .column::<rhizoid_io::columnar::Jagged<f32>>("v")
        .expect("v")
        .read(..)
        .expect("v");
    let v: Vec<Vec<f32>> = v.iter().map(<[f32]>::to_vec).collect();
    assert_eq!(v, rows.iter().map(|r| r.v.clone()).collect::<Vec<_>>());

    // The baskets of `x`, by their keys: "TBasket" 35 bytes into a large
    // key, then the name "x".
    let bytes = std::fs::read(&path).expect("read");
    let keys: Vec<usize> = bytes
        .windows(10)
        .enumerate()
        .filter(|(_, w)| w == b"\x07TBasket\x01x")
        .map(|(p, _)| p - 34)
        .collect();
    let damaged = |which: &[usize]| {
        let mut b = bytes.clone();
        for &k in which {
            let n = u32::from_be_bytes(b[keys[k]..keys[k] + 4].try_into().expect("4"));
            // The last byte of its zlib stream's Adler-32.
            b[keys[k] + usize::try_from(n).expect("fits") - 1] ^= 0xFF;
        }
        File::from_source(b, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("tree")
            .column::<f64>("x")
            .expect("x")
            .read(..)
            .expect_err("damaged")
            .offset()
    };
    let (first, last) = (1, keys.len() - 1);
    assert!(damaged(&[first]).is_some());
    assert_ne!(damaged(&[first]), damaged(&[last]));
    assert_eq!(damaged(&[first, last]), damaged(&[first]));
    assert_eq!(damaged(&[first, first + 1]), damaged(&[first]));
}
