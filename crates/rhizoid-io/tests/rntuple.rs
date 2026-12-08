//! `RNTuple` reading: uproot's fixture with known values, and (optionally)
//! every field of every `RNTuple` in the corpus against uproot: the files
//! of `RHIZOID_CORPUS`, or, with the features `http` and `xrootd`, the
//! URLs of the list `RHIZOID_CORPUS_LIST` names (as tests/corpus.rs reads
//! it), over their first `RHIZOID_CORPUS_ENTRIES` entries (300).

mod support;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rhizoid_io::columnar::{Column, Jagged};
use rhizoid_io::{DynObject, ErrorKind, File, Value};
use support::leaves::column_leaves;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_rntuple.root")
}

#[test]
fn reads_uproot_rntuple() {
    let file = File::open(fixture()).expect("open");
    let nt = file.rntuple("events").expect("rntuple");
    assert_eq!(nt.len(), 500);
    assert_eq!(nt.clusters(), [0..300, 300..500]);
    assert_eq!(nt.format_version()[0], 1);

    let i32s = nt
        .column::<i32>("i32")
        .expect("i32")
        .read(..)
        .expect("read");
    assert!(i32s.iter().zip(0_i32..).all(|(&v, i)| v == i * 7 - 100));
    let x = nt
        .column::<f64>("x")
        .expect("x")
        .read(295..305)
        .expect("read");
    assert!((x[0] - 147.5).abs() < f64::EPSILON);
    assert_eq!(x.len(), 10);
    let flags = nt
        .column::<bool>("flag")
        .expect("flag")
        .read(..)
        .expect("read");
    assert!(flags.iter().enumerate().all(|(i, &f)| f == (i % 2 == 0)));
    let labels = nt
        .column::<String>("label")
        .expect("label")
        .read(298..302)
        .expect("read");
    assert_eq!(labels, ["entry298", "entry299", "entry300", "entry301"]);

    // Jagged across the cluster boundary: entry i has i % 3 values,
    // counting from the start of its chunk (0 and 300).
    let jets = nt
        .column::<Jagged<f32>>("jet_pt")
        .expect("jets")
        .read(298..303)
        .expect("read");
    let lens: Vec<usize> = jets.iter().map(<[f32]>::len).collect();
    assert_eq!(lens, [1, 2, 0, 1, 2]);
    assert_eq!(jets.get(3), Some(&[0.0][..]));
    let ids = nt
        .column::<Jagged<i64>>("ids")
        .expect("ids")
        .read(..)
        .expect("read");
    assert_eq!(ids.len(), 500);

    assert_eq!(
        nt.column::<f32>("x").expect_err("type").kind(),
        ErrorKind::TypeMismatch
    );
    assert_eq!(
        nt.column::<f64>("nope").expect_err("absent").kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        file.rntuple("nope").expect_err("absent").kind(),
        ErrorKind::NotFound
    );
    assert!(matches!(nt.read("label", ..).expect("read"), Column::Strings(s) if s.len() == 500));
}

/// uproot lists a class's own members first, then its base classes in
/// reverse order (`:_1` before `:_0`), each the same way; rhizoid keeps
/// ROOT's order (bases first, in order). Reorder for the comparison.
fn uproot_order(v: Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut out = DynObject::new(o.class());
            for (name, m) in o.members() {
                out.set(name, uproot_order(m.clone()));
            }
            for (i, b) in o.bases().iter().enumerate().rev() {
                out.set(
                    format!(":_{i}"),
                    uproot_order(Value::Object(Box::new(b.clone()))),
                );
            }
            Value::Object(Box::new(out))
        }
        Value::List(items) => Value::List(items.into_iter().map(uproot_order).collect()),
        v => v,
    }
}

type Oracle = HashMap<(String, String), (String, Vec<String>)>;

/// How many entries of each field are compared.
fn entry_stop() -> u64 {
    std::env::var("RHIZOID_CORPUS_ENTRIES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(300)
}

/// `(ntuple, field) → (counts, leaves)` from uproot; `Err` if it cannot
/// read the file at all.
fn uproot(python: &str, file: &str, names: &[String]) -> Result<Oracle, String> {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/uproot_leaves_rntuple.py");
    let out = std::process::Command::new(python)
        .arg(script)
        .arg(file)
        .arg(entry_stop().to_string())
        .args(names)
        .output()
        .expect("run");
    if !out.status.success() {
        return Err(format!("{file}: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let mut map = Oracle::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut it = line.split('\t');
        let (Some(n), Some(f), Some(kind)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let rest: Vec<String> = it.map(str::to_owned).collect();
        let key = (n.to_owned(), f.to_owned());
        match kind {
            "counts" => {
                map.insert(key, (rest.join(" "), Vec::new()));
            }
            "leaves" => {
                let counts = map.remove(&key).map(|(c, _)| c).unwrap_or_default();
                map.insert(
                    key,
                    (counts, rest.into_iter().filter(|x| !x.is_empty()).collect()),
                );
            }
            _ => {
                map.insert(key, ("error".to_owned(), rest));
            }
        }
    }
    Ok(map)
}

#[derive(Default)]
struct Tally {
    ntuples: usize,
    matched: usize,
    unverified: usize,
    unsupported: Vec<String>,
    differs: Vec<String>,
    /// Remote files not compared: the network failed, for us or uproot.
    skipped: Vec<String>,
}

/// Whether what uproot printed on failing is the network's doing.
fn uproot_network(why: &str) -> bool {
    [
        "OSError",
        "XRootD",
        "timed out",
        "Timeout",
        "Connection",
        "ServerError",
        "HTTP",
    ]
    .iter()
    .any(|w| why.contains(w))
}

/// A file of the corpus: on disk, or where a URL says; `Err` for a
/// network failure.
fn open(path: &str) -> Result<File, rhizoid_io::Error> {
    #[cfg(all(feature = "http", feature = "xrootd"))]
    if path.contains("://") {
        return rhizoid_io::ReadOptions::new().open_url(path);
    }
    File::open(path)
}

fn compare_file(python: &str, path: &str, t: &mut Tally) {
    let file = match open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::Io && path.contains("://") => {
            t.skipped.push(format!("{path}: {e}"));
            return;
        }
        Err(e) => unreachable!("{path}: {e}"),
    };
    let mut names: Vec<String> = file
        .keys()
        .filter(|k| k.class_name() == "ROOT::RNTuple")
        .map(|k| k.name().to_owned())
        .collect();
    names.dedup();
    if names.is_empty() {
        return;
    }
    let theirs = match uproot(python, path, &names) {
        Ok(theirs) => theirs,
        Err(why) if path.contains("://") && uproot_network(&why) => {
            t.skipped.push(why);
            return;
        }
        Err(why) => {
            t.differs.push(format!("uproot cannot read it: {why}"));
            return;
        }
    };
    let fname = path.rsplit('/').next().unwrap_or(path).to_owned();
    for name in &names {
        t.ntuples += 1;
        let nt = match file.rntuple(name) {
            Ok(nt) => nt,
            Err(e) => {
                t.differs.push(format!("{fname}:{name}: cannot open: {e}"));
                continue;
            }
        };
        for field in nt.fields() {
            let label = format!("{fname}:{name}:{}", field.name());
            let Some((counts, values)) = theirs.get(&(name.clone(), field.name().to_owned()))
            else {
                continue;
            };
            if let Err(e) = field.field_type() {
                t.unsupported.push(format!("{label}: {e}"));
                continue;
            }
            let col = match nt.read(field.name(), 0..nt.len().min(entry_stop())) {
                Ok(c) => c,
                Err(e) => {
                    t.differs.push(format!("{label}: read failed: {e}"));
                    continue;
                }
            };
            if counts == "error" {
                t.unverified += 1;
                continue;
            }
            let col = match col {
                c @ (Column::Values(_)
                | Column::Fixed { .. }
                | Column::Jagged { .. }
                | Column::Strings(_)) => c,
                nested => Column::Objects(
                    (0..nested.len())
                        .filter_map(|i| nested.get(i))
                        .map(uproot_order)
                        .collect(),
                ),
            };
            let Some(ours) = column_leaves(&col) else {
                t.unsupported.push(format!("{label}: undecoded values"));
                continue;
            };
            let their_counts: Vec<usize> =
                counts.split(' ').filter_map(|c| c.parse().ok()).collect();
            let our_counts: Vec<usize> = ours.iter().map(Vec::len).collect();
            let flat: Vec<_> = ours.iter().flatten().collect();
            if our_counts != their_counts {
                t.differs.push(format!(
                    "{label}: leaves per entry differ: ours {:?}…, uproot {:?}…",
                    &our_counts[..our_counts.len().min(6)],
                    &their_counts[..their_counts.len().min(6)]
                ));
            } else if let Some(i) = flat
                .iter()
                .zip(values)
                .position(|(o, th)| !o.matches(th, 0.0))
            {
                t.differs.push(format!(
                    "{label}: leaf {i}: ours {:?}, uproot {}",
                    flat[i], values[i]
                ));
            } else {
                t.matched += 1;
            }
        }
    }
}

#[test]
fn rntuples_match_uproot() {
    let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") else {
        return;
    };
    let mut files = vec![fixture().to_string_lossy().into_owned()];
    if let Ok(list) = std::env::var("RHIZOID_CORPUS_LIST") {
        // The URL last on each line; `#` starts a comment.
        let text = std::fs::read_to_string(&list).expect("corpus list");
        files.extend(
            text.lines()
                .map(|l| l.split('#').next().unwrap_or_default().trim())
                .filter_map(|l| l.split_whitespace().last())
                .map(str::to_owned),
        );
    } else if let Ok(dir) = std::env::var("RHIZOID_CORPUS") {
        let mut more: Vec<String> = std::fs::read_dir(dir)
            .expect("dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "root"))
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        more.sort();
        files.extend(more);
    }
    let mut t = Tally::default();
    for path in &files {
        compare_file(&python, path, &mut t);
    }
    let mut report = format!(
        "{} RNTuples: {} fields match uproot, {} unsupported, {} read where uproot cannot, {} differ\n",
        t.ntuples,
        t.matched,
        t.unsupported.len(),
        t.unverified,
        t.differs.len()
    );
    for u in &t.unsupported {
        let _ = writeln!(report, "unsupported: {u}");
    }
    for d in &t.differs {
        let _ = writeln!(report, "DIFFERS: {d}");
    }
    for f in &t.skipped {
        let _ = writeln!(report, "not compared (network): {f}");
    }
    if let Ok(out) = std::env::var("RHIZOID_RNTUPLE_REPORT") {
        std::fs::write(out, &report).expect("report");
    }
    assert!(t.differs.is_empty(), "{report}");
}

#[path = "support/small_stack.rs"]
mod small_stack;

mod corrupted {
    use super::small_stack::on_small_stack;
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        /// Flipped bytes in pages and metadata give errors, never panics,
        /// overflows or runaway allocations.
        #[test]
        fn reading_corrupted_rntuples_never_panics(
            flips in proptest::collection::vec((0x100_usize..12_400, any::<u8>()), 1..8),
        ) {
            let mut bytes = std::fs::read(fixture()).expect("fixture");
            for &(at, v) in &flips {
                if let Some(b) = bytes.get_mut(at) {
                    *b ^= v | 1;
                }
            }
            on_small_stack(format!("corrupted rntuple, flips {flips:x?}"), move || {
                let Ok(file) = File::from_source(bytes) else {
                    return;
                };
                let Ok(nt) = file.rntuple("events") else { return };
                let names: Vec<String> = nt.fields().iter().map(|f| f.name().to_owned()).collect();
                for name in names {
                    let _ = nt.read(&name, ..);
                }
            });
        }
    }
}

/// Packed reals as ROOT writes them (`tests/cross/root_ntuple_packed.C`):
/// quantized to a range, truncated, and in half precision; and a field
/// added late.
#[test]
fn packed_reals_read_as_root_wrote_them() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_packed.root");
    let file = File::open(path).expect("open");
    let nt = file.rntuple("nt").expect("rntuple");
    let floats = |name: &str| nt.column::<f32>(name).expect(name).read(..).expect(name);
    let close = |got: &[f64], want: &[f64], within: f64| {
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() <= within, "{got:?} against {want:?}");
        }
    };
    let quant: Vec<f64> = floats("quant").into_iter().map(f64::from).collect();
    let want: Vec<f64> = (0..8).map(|i| -2.0 + f64::from(i)).collect();
    // 20 bits over a width of 8.
    close(&quant, &want, 8.0 / f64::from((1 << 20) - 1));
    let dquant = nt
        .column::<f64>("dquant")
        .expect("dquant")
        .read(..)
        .expect("dquant");
    let want: Vec<f64> = (0..8).map(|i| -1.0 + 0.25 * f64::from(i)).collect();
    close(&dquant, &want, 2.0 / f64::from(u32::MAX));
    // Doubles stored as floats, from inside their page.
    for (start, end) in [(2, 6), (0, 1), (7, 8)] {
        let part = nt
            .column::<f64>("dquant")
            .expect("dquant")
            .read(start..end)
            .expect("dquant");
        assert_eq!(
            part,
            dquant[usize::try_from(start).expect("few")..usize::try_from(end).expect("few")],
            "{start}..{end}"
        );
    }
    // Values with short mantissas survive truncation and half precision.
    let want: Vec<f32> = (0..8u8).map(|i| 1.5 * f32::from(i)).collect();
    assert_eq!(floats("trunc"), want);
    let want: Vec<f32> = (0..8u8).map(|i| 0.5 * f32::from(i) - 1.0).collect();
    assert_eq!(floats("half"), want);
    // Added after four entries, in the footer's schema extension: the
    // entries before read it as zero.
    let late = nt
        .column::<i32>("late")
        .expect("late")
        .read(..)
        .expect("late");
    assert_eq!(late, [0, 0, 0, 0, 40, 50, 60, 70]);
}

/// A `double` stored as 32-bit floats, in pages of a few values
/// (`tests/cross/root_ntuple_pages.C`): read from inside a page, as from
/// its start, widened back.
#[test]
fn doubles_stored_as_floats_read_from_inside_pages() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_pages.root");
    let file = File::open(path).expect("open");
    let nt = file.rntuple("nt").expect("nt");
    let x = nt.column::<f64>("x").expect("x");
    let all = x.read(..).expect("all");
    assert_eq!(
        all,
        (0..200).map(|i| 0.5 * f64::from(i)).collect::<Vec<_>>()
    );
    for range in [37..53, 5..6, 100..200] {
        let part = x.read(range.clone()).expect("part");
        let to = |n: u64| usize::try_from(n).expect("small");
        assert_eq!(part[..], all[to(range.start)..to(range.end)], "{range:?}");
    }
}

/// Two `RNTuple`s whose items took other column representations, merged by
/// ROOT 6.42 (`tests/cross/root_ntuple_flagged.C`): the second's floats are
/// a deferred column of a collection, which sets feature flag 0 (format
/// 1.1). Every entry reads, as ROOT reads it.
#[test]
fn merged_representations_of_items_read() {
    let file = File::open("tests/data/root_ntuple_flagged.root").expect("open");
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.len(), 6);
    let Column::Values(n) = nt.read("n", ..).expect("n") else {
        unreachable!("not values")
    };
    let n: Vec<i64> = (0..n.len()).filter_map(|i| n.get(i)?.as_i64()).collect();
    assert_eq!(n, [0, 1, 2, 100, 101, 102]);
    let Column::Jagged { offsets, values } = nt.read("v", ..).expect("v") else {
        unreachable!("not jagged")
    };
    assert_eq!(offsets, [0, 0, 1, 3, 3, 4, 6]);
    let values: Vec<f64> = (0..values.len())
        .filter_map(|i| values.get(i)?.as_f64())
        .collect();
    assert_eq!(values, [10.0, 20.0, 21.0, 1010.0, 1020.0, 1021.0]);
}

/// An `RNTuple` of keys of at most 1 KiB, written by ROOT 6.42
/// (`tests/cross/root_ntuple_chunked.C`): its pages and its header are in
/// several keys, the first naming the others. Every value reads.
#[test]
fn blobs_in_several_keys_read() {
    let file = File::open("tests/data/root_ntuple_chunked.root").expect("open");
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.len(), 4);
    let Column::Jagged { offsets, values } = nt.read("x", ..).expect("x") else {
        unreachable!("not jagged")
    };
    assert_eq!(offsets, [0, 1000, 2000, 3000, 4000]);
    // The header, of 40 fields more, is over 1 KiB.
    let anchor = file.get_dyn("nt").expect("anchor");
    assert!(anchor.f64("fNBytesHeader").expect("header") > 1024.0);
    let Column::Values(f39) = nt.read("f39", ..).expect("f39") else {
        unreachable!("not values")
    };
    let f39: Vec<i64> = (0..f39.len())
        .filter_map(|i| f39.get(i)?.as_i64())
        .collect();
    assert_eq!(f39, [0, 1, 2, 3]);
    for e in 0..4_u32 {
        for k in [0_u32, 1, 999] {
            let i = usize::try_from(1000 * e + k).expect("small");
            let read = values.get(i).and_then(|v| v.as_f64()).expect("a value");
            let small = |x: u32| f32::from(u16::try_from(x).expect("small"));
            let want = f64::from(small(e) + small(k) / 1000.0);
            assert!((read - want).abs() < 1e-6, "{e} {k}: {read} {want}");
        }
    }
    assert!(file.check().expect("check").is_ok());
}

/// An `RNTuple` with an attribute set, written by ROOT 6.42
/// (`tests/cross/root_ntuple_attributes.C`): "runs" gives a tag and a run
/// number to entries 0 to 2 and to entries 3 to 5. It reads as an `RNTuple`
/// of its own; one of another name is not found.
#[test]
fn attribute_sets_read() {
    let file = File::open("tests/data/root_ntuple_attributes.root").expect("open");
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.len(), 6);
    assert_eq!(nt.attribute_sets().collect::<Vec<_>>(), ["runs"]);
    let runs = nt.attributes("runs").expect("runs");
    assert_eq!(runs.len(), 2);
    let ints = |name: &str| -> Vec<i64> {
        let Column::Values(v) = runs.read(name, ..).expect(name) else {
            unreachable!("not values")
        };
        (0..v.len()).filter_map(|i| v.get(i)?.as_i64()).collect()
    };
    assert_eq!(ints("_rangeStart"), [0, 3]);
    assert_eq!(ints("_rangeLen"), [3, 3]);
    assert_eq!(ints("_userData.run"), [1, 2]);
    let tags = runs
        .column::<String>("_userData.tag")
        .expect("tag")
        .read(..)
        .expect("tags");
    assert_eq!(tags, ["first", "second"]);
    let e = nt.attributes("none").expect_err("no such set");
    assert_eq!(e.kind(), ErrorKind::NotFound);
}

/// An update keeps an `RNTuple`'s attribute set, which its footer names, and
/// refuses to extend it, which would drop it; removed, the set's blobs are
/// free too.
#[test]
fn updates_keep_attribute_sets() {
    let path = std::env::temp_dir().join(format!("rhizoid-attributes-{}.root", std::process::id()));
    std::fs::copy("tests/data/root_ntuple_attributes.root", &path).expect("copy");
    rhizoid_io::update(&path, |f| {
        f.put("more", &rhizoid_io::objects::Named::new("more", "t"))
    })
    .expect("update");
    let runs = File::open(&path)
        .expect("open")
        .rntuple("nt")
        .expect("nt")
        .attributes("runs")
        .expect("runs");
    assert_eq!(runs.len(), 2);
    let e = rhizoid_io::update(&path, |f| {
        let mut w = f.rntuple_with::<(i32,)>(
            "nt",
            rhizoid_io::ntuple::RNTupleOptions::new()
                .column_names(["x"])
                .if_exists(rhizoid_io::IfExists::Extend),
        )?;
        w.fill((6,))?;
        w.finish()
    })
    .expect_err("extend");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    let check = |p: &Path| File::open(p).expect("open").check().expect("check");
    let before = check(&path);
    rhizoid_io::update(&path, |f| f.remove("nt")).expect("remove");
    let after = check(&path);
    assert!(after.is_ok(), "{after:?}");
    // Its anchor, header, footer, page list and pages are free, and the
    // set's, with its anchor key: as many records as before, less 14.
    assert_eq!(
        after.records + 14,
        before.records,
        "{before:?} then {after:?}"
    );
    std::fs::remove_file(&path).expect("remove");
}

/// What attribute set `name` of `nt` gives: each entry's range,
/// then the values of its fields, all as text.
fn attribute_entries(nt: &rhizoid_io::ntuple::RNTuple, name: &str) -> Vec<String> {
    let set = nt.attributes(name).expect("set");
    let fields: Vec<String> = set
        .fields()
        .iter()
        .flat_map(|f| {
            let name = f.name().to_owned();
            let leaves: Vec<String> = f
                .fields()
                .iter()
                .map(|c| format!("{name}.{}", c.name()))
                .collect();
            if leaves.is_empty() {
                vec![name]
            } else {
                leaves
            }
        })
        .collect();
    let columns: Vec<Column> = fields.iter().map(|f| set.read(f, ..).expect(f)).collect();
    (0..usize::try_from(set.len()).expect("small"))
        .map(|i| {
            let values: Vec<String> = columns.iter().map(|c| format!("{:?}", c.get(i))).collect();
            values.join(" ")
        })
        .collect()
}

/// What ROOT reads of `nt` in the file at `path`: whether it reads
/// attribute sets (`attrs 1`, from 6.42 on), its entries and, then, each
/// entry of each attribute set: its range and its values. The macro is
/// written in `dir`. `None` without `RHIZOID_ROOT`.
fn root_attributes(dir: &Path, path: &Path) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let name = "root_attributes";
    let script = dir.join(format!("{name}.C"));
    std::fs::write(
        &script,
        format!(
            r#"#include <ROOT/RNTupleReader.hxx>
#include <TROOT.h>
#include <cstdio>
#include <string>
#include <vector>
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
#if ROOT_VERSION_CODE >= ROOT_VERSION(6, 42, 0)
#include <ROOT/RNTupleAttrReading.hxx>
#endif
void {name}(const char *p) {{
  printf("attrs %d\n", ROOT_VERSION_CODE >= ROOT_VERSION(6, 42, 0) ? 1 : 0);
  auto r = RNT::RNTupleReader::Open("nt", p);
  printf("entries %llu\n", (unsigned long long)r->GetNEntries());
#if ROOT_VERSION_CODE >= ROOT_VERSION(6, 42, 0)
  std::vector<std::string> names;
  for (const auto &s : r->GetDescriptor().GetAttrSetIterable()) names.push_back(s.GetName());
  for (const auto &n : names) {{
    auto set = r->OpenAttributeSet(n);
    auto entry = set->CreateEntry();
    for (std::size_t i = 0; i < set->GetNEntries(); ++i) {{
      auto range = set->LoadEntry(i, *entry);
      printf("%s %llu %llu", n.c_str(), (unsigned long long)range.GetStart(), (unsigned long long)range.GetLength());
      for (auto &v : *entry) {{
        const std::string type = v.GetField().GetTypeName();
        if (type == "std::string") printf(" %s", v.GetPtr<std::string>()->c_str());
        else if (type == "std::int32_t") printf(" %d", *v.GetPtr<std::int32_t>());
        else if (type == "float") printf(" %g", *v.GetPtr<float>());
        else printf(" ?");
      }}
      printf("\n");
    }}
  }}
#endif
}}
"#
        ),
    )
    .expect("macro");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    std::fs::remove_file(&script).ok();
    let stderr = String::from_utf8_lossy(&out.stderr);
    // ROOT 6.42 warns of every attribute set it reads, as of its own.
    for line in stderr
        .lines()
        .filter(|l| !l.contains("Attributes are experimental"))
    {
        assert!(
            !line.contains("Error") && !line.contains("Warning"),
            "{stderr}"
        );
    }
    assert!(out.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    Some(
        stdout
            .lines()
            .filter(|l| !l.contains("Processing"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// A folder for a test's files, removed with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rhizoid-attributes-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A fixture of `tests/data`.
fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// What ROOT reads of the file at `to`, if there is a ROOT, is `want`; or,
/// of a ROOT before 6.42, which reads no attribute set, its first line.
fn root_reads_attributes(dir: &Path, to: &Path, want: &str) {
    if let Some(read) = root_attributes(dir, to) {
        let entries = want.lines().next().unwrap_or_default();
        match read.strip_prefix("attrs 1\n") {
            Some(read) => assert_eq!(read, want),
            None => assert_eq!(read, format!("attrs 0\n{entries}")),
        }
    }
}

/// Merged, `RNTuple`s with attribute sets have each set once, of the
/// entries of all the files, as ROOT's `RNTupleMerger` merges them: in the
/// order the sets came, each range moved by the entries of the files before
/// its own. Here "calib" is in the first and third files and not the
/// second, whose entries its third range is after too (ROOT 6.42 moves it
/// by those of the first file only). ROOT reads the merged file so.
#[test]
fn attribute_sets_are_merged() {
    let dir = Scratch::new("merge");
    let (one, two) = (
        data("root_ntuple_attributes.root"),
        data("root_ntuple_attributes_two.root"),
    );
    let (one, two) = (one.as_path(), two.as_path());
    let to = dir.0.join("merged.root");
    rhizoid_io::merge([two, one, two], &to).expect("merge");
    let file = File::open(&to).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.len(), 14);
    assert_eq!(nt.attribute_sets().collect::<Vec<_>>(), ["runs", "calib"]);
    let x = nt.column::<i32>("x").expect("x").read(..).expect("x");
    assert_eq!(x, [10, 11, 12, 13, 0, 1, 2, 3, 4, 5, 10, 11, 12, 13]);
    assert_eq!(
        attribute_entries(&nt, "runs"),
        [
            "Some(U64(0)) Some(U64(4)) Some(String(\"third\")) Some(I32(3))",
            "Some(U64(4)) Some(U64(3)) Some(String(\"first\")) Some(I32(1))",
            "Some(U64(7)) Some(U64(3)) Some(String(\"second\")) Some(I32(2))",
            "Some(U64(10)) Some(U64(4)) Some(String(\"third\")) Some(I32(3))",
        ]
    );
    assert_eq!(
        attribute_entries(&nt, "calib"),
        [
            "Some(U64(1)) Some(U64(2)) Some(F32(0.5))",
            "Some(U64(11)) Some(U64(2)) Some(F32(0.5))",
        ]
    );
    root_reads_attributes(
        &dir.0,
        &to,
        "entries 14\n\
         runs 0 4 third 3\nruns 4 3 first 1\nruns 7 3 second 2\nruns 10 4 third 3\n\
         calib 1 2 0.5\ncalib 11 2 0.5",
    );
}

/// A set that the first file has not starts with the entries of the
/// second: "calib" of the second file, after the six entries of the first.
#[test]
fn attribute_sets_of_later_files_are_merged() {
    let dir = Scratch::new("later");
    let to = dir.0.join("merged.root");
    let (one, two) = (
        data("root_ntuple_attributes.root"),
        data("root_ntuple_attributes_two.root"),
    );
    rhizoid_io::merge([one, two], &to).expect("merge");
    let file = File::open(&to).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.len(), 10);
    assert_eq!(nt.attribute_sets().collect::<Vec<_>>(), ["runs", "calib"]);
    assert_eq!(
        attribute_entries(&nt, "calib"),
        ["Some(U64(7)) Some(U64(2)) Some(F32(0.5))"]
    );
    assert_eq!(
        attribute_entries(&nt, "runs")[2],
        "Some(U64(6)) Some(U64(4)) Some(String(\"third\")) Some(I32(3))"
    );
    root_reads_attributes(
        &dir.0,
        &to,
        "entries 10\n\
         runs 0 3 first 1\nruns 3 3 second 2\nruns 6 4 third 3\n\
         calib 7 2 0.5",
    );
}

/// Copied into a directory, an `RNTuple` keeps its attribute sets, their
/// anchors under that directory, which ROOT reads.
#[test]
fn attribute_sets_are_copied() {
    let dir = Scratch::new("copy");
    let to = dir.0.join("copy.root");
    let from = File::open(data("root_ntuple_attributes_two.root")).expect("open");
    rhizoid_io::create(&to, |f| f.mkdir("sub")?.copy_from(&from, "nt")).expect("copy");
    let file = File::open(&to).expect("open");
    assert!(file.check().expect("check").is_ok());
    let (a, b) = (
        from.rntuple("nt").expect("nt"),
        file.rntuple("sub/nt").expect("nt"),
    );
    for set in ["runs", "calib"] {
        assert_eq!(
            attribute_entries(&b, set),
            attribute_entries(&a, set),
            "{set}"
        );
    }
}

/// Attribute sets of one name but other fields are not merged: ROOT's
/// `hadd` makes one of all their fields, this merge refuses them, as it
/// refuses `RNTuple`s of other fields.
#[test]
fn attribute_sets_of_other_fields_are_refused() {
    let dir = Scratch::new("other");
    let (one, other) = (
        data("root_ntuple_attributes.root"),
        data("root_ntuple_attributes_other.root"),
    );
    let to = dir.0.join("merged.root");
    let e = rhizoid_io::merge([&one, &other], &to).expect_err("other fields");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        format!(
            "the attribute set has other fields or columns than in the files before \
             (ROOT's `hadd` merges such sets into one of all their fields; this merge does not) \
             (in key `nt/runs`, in file `{}`)",
            other.display()
        )
    );
    assert!(!to.exists());
}

/// Compacted, an `RNTuple` keeps its attribute sets, which ROOT reads as
/// before.
#[test]
fn attribute_sets_are_compacted() {
    let dir = Scratch::new("compact");
    for name in [
        "root_ntuple_attributes.root",
        "root_ntuple_attributes_two.root",
    ] {
        let from = data(name);
        let to = dir.0.join(name);
        rhizoid_io::compact(&from, &to).expect("compact");
        let (before, after) = (
            File::open(&from).expect("open"),
            File::open(&to).expect("open"),
        );
        assert!(after.check().expect("check").is_ok(), "{name}");
        let (a, b) = (
            before.rntuple("nt").expect("nt"),
            after.rntuple("nt").expect("nt"),
        );
        let sets: Vec<&str> = a.attribute_sets().collect();
        assert_eq!(b.attribute_sets().collect::<Vec<_>>(), sets);
        for set in sets {
            assert_eq!(
                attribute_entries(&b, set),
                attribute_entries(&a, set),
                "{name} {set}"
            );
        }
        if let Some(read) = root_attributes(&dir.0, &to) {
            assert_eq!(Some(read), root_attributes(&dir.0, &from), "{name}");
        }
    }
}
