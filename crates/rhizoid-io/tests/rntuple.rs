//! `RNTuple` reading: uproot's fixture with known values, and (optionally)
//! every field of every `RNTuple` in the corpus against uproot: the files
//! of `RHIZOID_CORPUS`, or, with the features `http` and `xrootd`, the
//! URLs of the list `RHIZOID_CORPUS_LIST` names (as tests/support/corpus.rs reads
//! it), over their first `RHIZOID_CORPUS_ENTRIES` entries (300).

#[path = "support/corpus.rs"]
mod corpus;
mod support;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use corpus::Part;
use rhizoid_io::columnar::{Column, FieldType, Jagged, Record, Scalar};
use rhizoid_io::{
    DynObject, ErrorKind, File, FileWriter, RNTupleOptions, ReadOptions, UpdateOptions, Value,
    WriteOptions,
};
use support::leaves::column_leaves;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_rntuple.root")
}

#[test]
fn reads_uproot_rntuple() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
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

/// `(ntuple, field) → (counts, leaves)` from uproot, of the fields in
/// `part`; `Err` if it cannot read the file at all.
fn uproot(python: &str, (file, part): (&str, Part), names: &[String]) -> Result<Oracle, String> {
    let mut args = vec![file.to_owned(), entry_stop().to_string()];
    if part.of > 1 {
        args.push(format!("--part={}", part.arg()));
    }
    args.extend(names.iter().cloned());
    let out = corpus::oracle(python, "uproot_leaves_rntuple.py", &args)
        .map_err(|why| format!("{file}: {why}"))?;
    let mut map = Oracle::new();
    for line in out.lines() {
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
    /// The files whose `RNTuple`s were compared, with how long it took.
    took: Vec<String>,
    /// Files reached that hold `RNTuple`s, compared or not.
    with_rntuples: usize,
}

/// A file of the corpus: on disk, or where a URL says; `Err` for a
/// network failure.
fn open(path: &str) -> Result<File, rhizoid_io::Error> {
    #[cfg(all(feature = "http", feature = "xrootd"))]
    if path.contains("://") {
        return File::open_url(path, ReadOptions::new());
    }
    File::open(path, ReadOptions::new())
}

/// A file and the names of its `RNTuple`s; `None` if it has none, or,
/// noted, if the network failed.
fn ntuples(path: &str, t: &mut Tally) -> Option<(File, Vec<String>)> {
    let file = match open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::Io && path.contains("://") => {
            t.skipped.push(format!("{path}: {e}"));
            return None;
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
        return None;
    }
    t.with_rntuples += 1;
    Some((file, names))
}

/// Compares the top-level fields in `part` of every `RNTuple` of a file.
fn compare_file(python: &str, (path, part): (&str, Part), t: &mut Tally) {
    let Some((file, names)) = ntuples(path, t) else {
        return;
    };
    let theirs = match uproot(python, (path, part), &names) {
        Ok(theirs) => theirs,
        Err(why) if path.contains("://") && corpus::uproot_network(&why) => {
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
        for field in nt
            .fields()
            .into_iter()
            .filter(|f| part.holds(name, f.name()))
        {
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
    let Some(python) = corpus::oracle_python() else {
        return;
    };
    let mut t = Tally::default();
    compare_file(&python, (&fixture().to_string_lossy(), Part::WHOLE), &mut t);
    // The fixture is not of the corpus.
    let of_fixture = t.with_rntuples;
    let files: Vec<(String, Part)> = remote_list()
        .or_else(|| {
            corpus::root_files().map(|files| {
                files
                    .iter()
                    .map(|p| (p.to_string_lossy().into_owned(), Part::WHOLE))
                    .collect()
            })
        })
        .unwrap_or_default();
    // The corpus's files whose RNTuples were compared.
    let mut compared = 0;
    for (path, part) in &files {
        let (before, start) = (t.ntuples, std::time::Instant::now());
        compare_file(&python, (path, *part), &mut t);
        if t.ntuples > before {
            compared += 1;
            let took = start.elapsed().as_secs();
            let label = if part.of > 1 {
                format!("{path} (part {})", part.arg())
            } else {
                path.clone()
            };
            t.took.push(format!(
                "{label}: {} RNTuples in {took} s",
                t.ntuples - before
            ));
        }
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
    for f in &t.took {
        let _ = writeln!(report, "compared: {f}");
    }
    if let Ok(out) = std::env::var("RHIZOID_RNTUPLE_REPORT") {
        std::fs::write(out, &report).expect("report");
    }
    assert!(t.differs.is_empty(), "{report}");
    corpus::check_compared(
        files.len(),
        t.with_rntuples - of_fixture,
        compared,
        &t.skipped,
    );
}

#[path = "support/small_stack.rs"]
mod small_stack;

mod corrupted {
    use super::small_stack::{self, on_small_stack};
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
                let Ok(file) = File::from_source(bytes, small_stack::options()) else {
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
    let file = File::open(path, ReadOptions::new()).expect("open");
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
    let file = File::open(path, ReadOptions::new()).expect("open");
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
    let file = File::open("tests/data/root_ntuple_flagged.root", ReadOptions::new()).expect("open");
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
    let file = File::open("tests/data/root_ntuple_chunked.root", ReadOptions::new()).expect("open");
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
    let file =
        File::open("tests/data/root_ntuple_attributes.root", ReadOptions::new()).expect("open");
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

/// A collection ROOT 6.42 stored from a struct of arrays (format 1.0.2's
/// `SoA` field, `tests/cross/root_ntuple_soa.C`): on disk a vector of its record
/// type, named for the `SoA` class. It reads as that vector, by entry and by
/// member, and is copied by a merge as it is.
#[test]
fn soa_collections_read() {
    let check = |path: &Path| {
        let file = File::open(path, ReadOptions::new()).expect("open");
        let nt = file.rntuple("nt").expect("nt");
        assert_eq!(nt.len(), 4);
        let points = nt.find_field("points").expect("points");
        assert_eq!(points.type_name(), "SoaPoints");
        let item = nt.find_field("points._0").expect("item");
        assert_eq!(item.type_name(), "SoaPoint");
        assert_eq!(
            points.field_type().expect("type"),
            FieldType::Vec(Box::new(FieldType::Record(
                Record::new("SoaPoint")
                    .member("fX", FieldType::Scalar(Scalar::F32))
                    .member("fY", FieldType::Scalar(Scalar::F32))
            )))
        );
        let x = nt.column::<Jagged<f32>>("points._0.fX").expect("fX");
        let y = nt.column::<Jagged<f32>>("points._0.fY").expect("fY");
        let (x, y) = (x.read(..).expect("fX"), y.read(..).expect("fY"));
        for e in 0..4_u16 {
            let i = usize::from(e);
            let want_x: Vec<f32> = (0..e).map(|k| f32::from(10 * e + k)).collect();
            let want_y: Vec<f32> = (0..e).map(|k| -f32::from(k)).collect();
            assert_eq!(x.get(i).expect("entry"), want_x.as_slice(), "entry {e}");
            assert_eq!(y.get(i).expect("entry"), want_y.as_slice(), "entry {e}");
        }
        let ids = nt.column::<i32>("id").expect("id").read(..).expect("id");
        assert_eq!(ids, [0, 1, 2, 3]);
    };
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_soa.root");
    check(&fixture);
    let dir = std::env::temp_dir().join(format!("rhizoid-soa-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let merged = dir.join("merged.root");
    rhizoid_io::merge([&fixture], &merged, rhizoid_io::MergeOptions::new()).expect("merge");
    check(&merged);
    std::fs::remove_dir_all(&dir).ok();
}

/// Sub-fields that a schema extension adds to a record of the header
/// (format 1.0.1.2; `tests/cross/root_ntuple_extended_record.C`, by ROOT
/// 6.42): `r` gains `n` and `vec` after two entries, which read them as zero
/// and empty. Merged twice, each file's two read so again, and ROOT reads the
/// merged file as two of its own.
#[test]
fn record_fields_added_later_read() {
    let check = |path: &Path, times: usize| {
        let file = File::open(path, ReadOptions::new()).expect("open");
        let nt = file.rntuple("nt").expect("nt");
        assert_eq!(nt.len(), 5 * times as u64);
        let r = nt.find_field("r").expect("r");
        let names: Vec<&str> = r
            .fields()
            .iter()
            .map(rhizoid_io::ntuple::Field::name)
            .collect();
        assert_eq!(names, ["pt", "n", "vec"]);
        let pt = nt.column::<f32>("r.pt").expect("pt").read(..).expect("pt");
        let n = nt.column::<i32>("r.n").expect("n").read(..).expect("n");
        let vec = nt.column::<Jagged<f32>>("r.vec").expect("vec");
        let vec = vec.read(..).expect("vec");
        for at in 0..5 * times {
            let i = u8::try_from(at % 5).expect("small");
            assert_eq!(pt[at], f32::from(i + 1), "entry {at}");
            let (want_n, want_vec): (i32, Vec<f32>) = if i < 2 {
                (0, Vec::new())
            } else {
                let items = (0..i - 1).map(|k| f32::from(10 * i + k)).collect();
                (10 * i32::from(i), items)
            };
            assert_eq!(n[at], want_n, "entry {at}");
            assert_eq!(
                vec.get(at).expect("entry"),
                want_vec.as_slice(),
                "entry {at}"
            );
        }
    };
    let fixture = data("root_ntuple_extended_record.root");
    check(&fixture, 1);
    let dir = Scratch::new("extended-record");
    let merged = dir.0.join("merged.root");
    rhizoid_io::merge(
        [&fixture, &fixture],
        &merged,
        rhizoid_io::MergeOptions::new(),
    )
    .expect("merge");
    check(&merged, 2);
    if let (Some(theirs), Some(ours)) = (
        root_shows(&dir.0, &fixture, "nt"),
        root_shows(&dir.0, &merged, "nt"),
    ) {
        assert_eq!(ours, format!("{theirs}\n{theirs}"));
    }
}

/// Arrays and bitsets of no item, as ROOT 6.40 wrote them
/// (`tests/cross/root_ntuple_no_items.C`): ROOT reads them as empty, and
/// rhizoid refuses them, naming the field, where they would read as their
/// item. The fields beside them read, in both clusters, in a vector and in a
/// variant too.
#[test]
fn fields_of_no_item_are_refused_by_name() {
    let path = data("root_ntuple_no_items.root");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let nt = file.rntuple("t").expect("t");
    assert_eq!((nt.len(), nt.clusters()), (4, &[0..2, 2..4][..]));
    let why = |field: &str, class: &str| {
        format!(
            "field `{field}` of type `{class}` has no items, so there is nothing to read: ROOT \
             before 6.42 wrote such fields, and RNTuple format 1.1.0.2 forbids them; read the \
             other fields"
        )
    };
    let array = why("a", "std::array<float,0>");
    for (column, want) in [
        ("a", &array),
        ("b", &why("b", "std::bitset<0>")),
        ("s.a", &array),
        ("v._0.a", &array),
        ("s", &array),
        ("v", &array),
        ("w", &array),
    ] {
        let e = nt.read(column, ..).expect_err(column);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{column}: {e}");
        assert!(e.to_string().starts_with(want.as_str()), "{column}: {e}");
    }
    for column in ["a", "b", "s.a"] {
        let field = nt.find_field(column).expect(column);
        assert!(field.field_type().is_err(), "{column}");
    }
    let ints = |column: &str| nt.column::<i32>(column).expect(column).read(..);
    assert_eq!(ints("x").expect("x"), [0, 1, 2, 3]);
    assert_eq!(ints("s.x").expect("s.x"), [100, 101, 102, 103]);
    let items = nt.column::<Jagged<i32>>("v._0.x").expect("v._0.x");
    let items = items.read(..).expect("v._0.x");
    for (i, at) in (0..4).zip(0..) {
        assert_eq!(items.get(at).expect("entry"), [10 * i, 10 * i + 1]);
    }
    // Of the variant's first alternative, whose record starts with the array.
    let held = nt.column::<Jagged<i32>>("w._0.x").expect("w._0.x");
    let held = held.read(..).expect("w._0.x");
    for (i, at) in (0..4).zip(0..) {
        assert_eq!(held.get(at).expect("entry"), [1000 + i]);
    }
}

/// What ROOT shows of every entry of `RNTuple` `name` in the file at `path`
/// (`RNTupleReader::Show`), checking page checksums; the macro is written
/// in `dir`. `None` without `RHIZOID_ROOT`.
fn root_shows(dir: &Path, path: &Path, name: &str) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let macro_name = "root_shows";
    let script = dir.join(format!("{macro_name}.C"));
    std::fs::write(
        &script,
        format!(
            r"#include <ROOT/RNTupleReader.hxx>
#include <iostream>
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif
void {macro_name}(const char *p, const char *n) {{
  auto r = RNT::RNTupleReader::Open(n, p);
  for (auto i : r->GetEntryRange()) r->Show(i, std::cout);
}}
"
        ),
    )
    .expect("macro");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\", \"{name}\")",
            script.display(),
            path.display()
        ))
        .output()
        .expect("run root");
    std::fs::remove_file(&script).ok();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !stderr.contains("Error") && !stderr.contains("Warning"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    Some(
        stdout
            .lines()
            .filter(|l| !l.contains("Processing"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// An update keeps an `RNTuple`'s attribute set, which its footer names, and
/// refuses to extend it, which would drop it; removed, the set's blobs are
/// free too.
#[test]
fn updates_keep_attribute_sets() {
    let path = std::env::temp_dir().join(format!("rhizoid-attributes-{}.root", std::process::id()));
    std::fs::copy("tests/data/root_ntuple_attributes.root", &path).expect("copy");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("more", &rhizoid_io::objects::Named::new("more", "t"))
        .expect("update");
    f.finish().expect("update");
    let runs = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt")
        .attributes("runs")
        .expect("runs");
    assert_eq!(runs.len(), 2);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f
        .rntuple::<(i32,)>(
            "nt",
            RNTupleOptions::new()
                .column_names(["x"])
                .if_exists(rhizoid_io::IfExists::Extend),
        )
        .and_then(|mut w| {
            w.fill((6,))?;
            w.finish()
        })
        .expect_err("extend");
    f.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    let check = |p: &Path| {
        File::open(p, ReadOptions::new())
            .expect("open")
            .check()
            .expect("check")
    };
    let before = check(&path);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("remove");
    f.remove("nt").expect("remove");
    f.finish().expect("remove");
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

/// The C++ that prints the value `v` of an attribute set's field of type
/// `type`, of the types the tests write: `?` for others.
const PRINT_VALUE: &str = r#"if (type == "std::string") printf(" %s", v.GetPtr<std::string>()->c_str());
        else if (type == "std::int32_t") printf(" %d", *v.GetPtr<std::int32_t>());
        else if (type == "float") printf(" %g", *v.GetPtr<float>());
        else if (type == "std::vector<float>") {
          printf(" [");
          const std::vector<float> &x = *v.GetPtr<std::vector<float>>();
          for (std::size_t k = 0; k < x.size(); ++k) printf(" %g", x[k]);
          printf(" ]");
        }
        else if (type == "std::vector<std::string>") {
          printf(" [");
          const std::vector<std::string> &x = *v.GetPtr<std::vector<std::string>>();
          for (std::size_t k = 0; k < x.size(); ++k) printf(" '%s'", x[k].c_str());
          printf(" ]");
        }
        else if (type == "std::vector<std::vector<std::int32_t>>") {
          printf(" [");
          const std::vector<std::vector<std::int32_t>> &x = *v.GetPtr<std::vector<std::vector<std::int32_t>>>();
          for (std::size_t k = 0; k < x.size(); ++k) {
            printf(" [");
            for (std::size_t l = 0; l < x[k].size(); ++l) printf(" %d", x[k][l]);
            printf(" ]");
          }
          printf(" ]");
        }
        else if (type == "std::array<std::int16_t,2>") {
          const std::array<std::int16_t, 2> &x = *v.GetPtr<std::array<std::int16_t, 2>>();
          printf(" [ %d %d ]", x[0], x[1]);
        }
        else if (type == "std::array<std::string,2>") {
          const std::array<std::string, 2> &x = *v.GetPtr<std::array<std::string, 2>>();
          printf(" [ '%s' '%s' ]", x[0].c_str(), x[1].c_str());
        }
        else if (type == "std::optional<double>") {
          const std::optional<double> &x = *v.GetPtr<std::optional<double>>();
          if (x.has_value()) printf(" %g", *x); else printf(" none");
        }
        else if (type == "std::pair<std::int32_t,float>") {
          const std::pair<std::int32_t, float> &x = *v.GetPtr<std::pair<std::int32_t, float>>();
          printf(" (%d %g)", x.first, x.second);
        }
        else printf(" ?");"#;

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
#include <array>
#include <cstdio>
#include <optional>
#include <string>
#include <utility>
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
{PRINT_VALUE}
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
    rhizoid_io::merge([two, one, two], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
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
    rhizoid_io::merge([one, two], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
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
    let from =
        File::open(data("root_ntuple_attributes_two.root"), ReadOptions::new()).expect("open");
    let f = FileWriter::create(&to, WriteOptions::new()).expect("copy");
    f.mkdir("sub")
        .expect("copy")
        .copy_from(&from, "nt")
        .expect("copy");
    f.finish().expect("copy");
    let file = File::open(&to, ReadOptions::new()).expect("open");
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

/// What ROOT reads of the file `hadd` (beside `RHIZOID_ROOT`) makes of
/// the files `from`, written in `dir`. `None` without `RHIZOID_ROOT`, or
/// without `hadd` (`hadd.exe` on Windows) beside it, which it says.
#[expect(clippy::print_stderr, reason = "says the comparison is skipped")]
fn hadd_attributes(dir: &Path, from: &[&Path]) -> Option<String> {
    let root = PathBuf::from(std::env::var("RHIZOID_ROOT").ok()?);
    let hadd = root.with_file_name(if cfg!(windows) { "hadd.exe" } else { "hadd" });
    if !hadd.is_file() {
        eprintln!(
            "not compared with `hadd`: none beside RHIZOID_ROOT, at `{}`",
            hadd.display()
        );
        return None;
    }
    let to = dir.join("hadd.root");
    let out = std::process::Command::new(hadd)
        .arg("-f")
        .arg(&to)
        .args(from)
        .output()
        .expect("run hadd");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    root_attributes(dir, &to)
}

/// Attribute sets of one name but other fields are merged into one of all
/// their fields, as ROOT's `hadd` merges them: those of the first file,
/// then those a later file adds; the entries of a file that has not a
/// field take its default value (here an empty string, or 0). ROOT reads
/// the same of the merged file as of `hadd`'s.
#[test]
fn attribute_sets_of_other_fields_are_merged() {
    let dir = Scratch::new("other");
    let (one, other) = (
        data("root_ntuple_attributes.root"),
        data("root_ntuple_attributes_other.root"),
    );
    let (one, other) = (one.as_path(), other.as_path());
    let to = dir.0.join("merged.root");
    rhizoid_io::merge([one, other], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(
        attribute_entries(&nt, "runs"),
        [
            "Some(U64(0)) Some(U64(3)) Some(String(\"first\")) Some(I32(1))",
            "Some(U64(3)) Some(U64(3)) Some(String(\"second\")) Some(I32(2))",
            "Some(U64(6)) Some(U64(2)) Some(String(\"\")) Some(I32(4))",
        ]
    );
    let want = "entries 8\nruns 0 3 first 1\nruns 3 3 second 2\nruns 6 2  4";
    root_reads_attributes(&dir.0, &to, want);
    if let Some(hadd) = hadd_attributes(&dir.0, &[one, other]) {
        assert_eq!(Some(hadd), root_attributes(&dir.0, &to));
    }

    // A field the files before had not: their entries take its default.
    rhizoid_io::merge([other, one], &to, rhizoid_io::MergeOptions::new()).expect("merge");
    let nt = File::open(&to, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt");
    assert_eq!(
        attribute_entries(&nt, "runs"),
        [
            "Some(U64(0)) Some(U64(2)) Some(I32(4)) Some(String(\"\"))",
            "Some(U64(2)) Some(U64(3)) Some(I32(1)) Some(String(\"first\"))",
            "Some(U64(5)) Some(U64(3)) Some(I32(2)) Some(String(\"second\"))",
        ]
    );
    let want = "entries 8\nruns 0 2 4 \nruns 2 3 1 first\nruns 5 3 2 second";
    root_reads_attributes(&dir.0, &to, want);
    if let Some(hadd) = hadd_attributes(&dir.0, &[other, one]) {
        assert_eq!(Some(hadd), root_attributes(&dir.0, &to));
    }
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
        rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()).expect("compact");
        let (before, after) = (
            File::open(&from, ReadOptions::new()).expect("open"),
            File::open(&to, ReadOptions::new()).expect("open"),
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

/// What ROOT's descriptors say of `nt` in the file at `path` and of each
/// of its attribute sets: names, entries, cluster groups, then each field
/// (its path, type, structure, versions, repetitions, whether it has a
/// type checksum) and its columns (type, bits, index, representation,
/// first element). `None` without `RHIZOID_ROOT`, or with a ROOT before
/// 6.42, which has no attribute sets.
fn root_attribute_schema(dir: &Path, path: &Path) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let name = "root_attribute_schema";
    let script = dir.join(format!("{name}.C"));
    std::fs::write(
        &script,
        format!(
            r#"#include <ROOT/RNTupleReader.hxx>
#include <TROOT.h>
#include <cstdio>
#include <string>
#include <vector>
#if ROOT_VERSION_CODE >= ROOT_VERSION(6, 42, 0)
#include <ROOT/RNTupleAttrReading.hxx>
void fields(const ROOT::RNTupleDescriptor &d, ROOT::DescriptorId_t id, const std::string &path) {{
  for (const auto &f : d.GetFieldIterable(id)) {{
    std::string p = path.empty() ? f.GetFieldName() : path + "." + f.GetFieldName();
    printf("field %s '%s' %d %u %u %llu %d\n", p.c_str(), f.GetTypeName().c_str(), (int)f.GetStructure(),
           f.GetFieldVersion(), f.GetTypeVersion(), (unsigned long long)f.GetNRepetitions(),
           f.GetTypeChecksum().has_value() ? 1 : 0);
    for (const auto &c : d.GetColumnIterable(f.GetId()))
      printf("  column %d %u %u %u %llu\n", (int)c.GetType(), c.GetBitsOnStorage(), c.GetIndex(),
             c.GetRepresentationIndex(), (unsigned long long)c.GetFirstElementIndex());
    fields(d, f.GetId(), p);
  }}
}}
void dump(const ROOT::RNTupleDescriptor &d) {{
  printf("%s '%s' %llu entries, %zu groups\n", d.GetName().c_str(), d.GetDescription().c_str(),
         (unsigned long long)d.GetNEntries(), d.GetNClusterGroups());
  fields(d, d.GetFieldZeroId(), "");
}}
#endif
void {name}(const char *p) {{
#if ROOT_VERSION_CODE >= ROOT_VERSION(6, 42, 0)
  auto r = ROOT::RNTupleReader::Open("nt", p);
  dump(r->GetDescriptor());
  std::vector<std::string> names;
  for (const auto &s : r->GetDescriptor().GetAttrSetIterable()) {{
    printf("set %s %u.%u\n", s.GetName().c_str(), s.GetSchemaVersionMajor(), s.GetSchemaVersionMinor());
    names.push_back(s.GetName());
  }}
  for (const auto &n : names) dump(r->OpenAttributeSet(n)->GetDescriptor());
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
    let lines: Vec<&str> = stdout
        .lines()
        .filter(|l| !l.contains("Processing"))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The entries of an attribute set of `root_ntuple_attributes.root`.
#[derive(rhizoid_io::Root, Clone)]
struct Run {
    tag: String,
    run: i32,
}

/// An attribute set written new is the one ROOT 6.42 writes for the same
/// calls (`root_ntuple_attributes.C`): rhizoid reads the same entries,
/// and ROOT the same fields, columns and entries.
#[test]
fn attribute_sets_are_written_as_root_writes_them() {
    let dir = Scratch::new("write");
    let to = dir.0.join("written.root");
    let f = FileWriter::create(&to, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new().column_names(["x"]);
    let mut w = f.rntuple::<(i32,)>("nt", options).expect("write");
    w.attribute_set::<Run>("runs").expect("write");
    for (run, tag) in [(1, "first"), (2, "second")] {
        let first = w.len();
        for e in 0..3 {
            w.fill((3 * (run - 1) + e,)).expect("write");
        }
        let tag = tag.to_owned();
        w.attribute("runs", first..w.len(), &Run { tag, run })
            .expect("write");
    }
    w.finish().expect("write");
    f.finish().expect("write");
    let fixture = data("root_ntuple_attributes.root");
    let (ours, theirs) = (
        File::open(&to, ReadOptions::new()).expect("open"),
        File::open(&fixture, ReadOptions::new()).expect("open"),
    );
    assert!(ours.check().expect("check").is_ok());
    let (a, b) = (
        ours.rntuple("nt").expect("nt"),
        theirs.rntuple("nt").expect("nt"),
    );
    assert_eq!(a.attribute_sets().collect::<Vec<_>>(), ["runs"]);
    assert_eq!(attribute_entries(&a, "runs"), attribute_entries(&b, "runs"));
    root_reads_attributes(
        &dir.0,
        &to,
        "entries 6\nruns 0 3 first 1\nruns 3 3 second 2",
    );
    if let Some(schema) = root_attribute_schema(&dir.0, &to) {
        assert!(schema.contains("\nset runs 1.0\n"), "{schema}");
        assert_eq!(Some(schema), root_attribute_schema(&dir.0, &fixture));
    }
}

/// The entries of an attribute set of other fields.
#[derive(rhizoid_io::Root, Clone)]
struct Calib {
    scale: f32,
}

/// Ranges may nest, overlap, be empty and come in any order; a set may
/// have no entry, and its entries may be many clusters. ROOT reads them as
/// written, each set in the order it was made, its entries in the order
/// they were added.
#[test]
fn attribute_sets_take_any_ranges() {
    let dir = Scratch::new("ranges");
    let to = dir.0.join("ranges.root");
    let f = FileWriter::create(&to, WriteOptions::new()).expect("write");
    // Clusters of the sets of a few entries each.
    let options = RNTupleOptions::new().column_names(["x"]).cluster_bytes(64);
    let mut w = f.rntuple::<(i32,)>("nt", options).expect("write");
    w.attribute_set::<Calib>("calib").expect("write");
    w.attribute_set::<Run>("runs").expect("write");
    w.attribute_set::<Calib>("none").expect("write");
    w.extend((0..10).map(|x| (x,))).expect("write");
    for (range, scale) in [(2..5, 0.5), (0..10, 1.0), (4..8, 2.0), (6..6, 3.0)] {
        w.attribute("calib", range, &Calib { scale })
            .expect("write");
    }
    for run in 0..10 {
        let tag = format!("r{run}");
        w.attribute(
            "runs",
            run..run + 1,
            &Run {
                tag,
                run: i32::try_from(run).expect("small"),
            },
        )
        .expect("write");
    }
    w.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(
        nt.attribute_sets().collect::<Vec<_>>(),
        ["calib", "runs", "none"]
    );
    let runs = nt.attributes("runs").expect("runs");
    assert!(runs.clusters().len() > 1, "{:?}", runs.clusters());
    assert_eq!(nt.attributes("none").expect("none").len(), 0);
    let mut want =
        String::from("entries 10\ncalib 2 3 0.5\ncalib 0 10 1\ncalib 4 4 2\ncalib 6 0 3");
    for run in 0..10 {
        write!(want, "\nruns {run} 1 r{run} {run}").expect("write");
    }
    root_reads_attributes(&dir.0, &to, &want);

    // Merged with itself: "none" still has no entry.
    let merged = dir.0.join("merged.root");
    rhizoid_io::merge([&to, &to], &merged, rhizoid_io::MergeOptions::new()).expect("merge");
    let file = File::open(&merged, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("nt").expect("nt");
    assert_eq!(nt.attributes("none").expect("none").len(), 0);
    assert_eq!(nt.attributes("calib").expect("calib").len(), 8);
}

/// A tuple row, for the refusal of its fields with no names.
type Unnamed = (i32,);

/// What cannot be an attribute set or an entry of one is refused, saying
/// why, and the `RNTuple` is written without it.
#[test]
#[expect(clippy::too_many_lines, reason = "one refusal after another")]
fn attribute_sets_refuse_what_root_refuses() {
    let dir = Scratch::new("refused");
    let to = dir.0.join("refused.root");
    let message = |e: rhizoid_io::Error| (e.kind(), e.to_string());
    let f = FileWriter::create(&to, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new().column_names(["x"]);
    let mut w = f.rntuple::<(i32,)>("nt", options).expect("write");
    let made = |w: &mut rhizoid_io::ntuple::RNTupleWriter<'_, (i32,)>, name: &str| {
        message(w.attribute_set::<Run>(name).expect_err(name))
    };
    assert_eq!(
        made(&mut w, ""),
        (
            ErrorKind::InvalidInput,
            "an attribute set needs a name (in key `nt`)".to_owned()
        )
    );
    assert_eq!(
        made(&mut w, "__runs"),
        (
            ErrorKind::InvalidInput,
            "attribute set `__runs`: names starting with `__` are kept for ROOT's own use \
             (in key `nt/__runs`)"
                .to_owned()
        )
    );
    assert_eq!(
        made(&mut w, "a/b"),
        (
            ErrorKind::InvalidInput,
            "attribute set `a/b`: `/` and `;` cannot be in the name of its anchor's key; \
             rename it (in key `nt/a/b`)"
                .to_owned()
        )
    );
    assert_eq!(
        message(w.attribute_set::<Unnamed>("t").expect_err("tuple")),
        (
            ErrorKind::InvalidInput,
            "attribute set `t`: a tuple has no field names; make the set's entries of a \
             struct that derives `Root`"
                .to_owned()
        )
    );
    w.attribute_set::<Run>("runs").expect("write");
    assert_eq!(
        made(&mut w, "runs"),
        (
            ErrorKind::AlreadyExists,
            "RNTuple `nt` has an attribute set `runs` already (in key `nt/runs`)".to_owned()
        )
    );
    w.extend([(1,), (2,)]).expect("write");
    let run = Run {
        tag: "a".to_owned(),
        run: 1,
    };
    assert_eq!(
        message(w.attribute("calib", 0..1, &run).expect_err("not made")),
        (
            ErrorKind::NotFound,
            "RNTuple `nt` has no attribute set `calib`: make it first, with `attribute_set`"
                .to_owned()
        )
    );
    assert_eq!(
        message(
            w.attribute("runs", 0..1, &Calib { scale: 1.0 })
                .expect_err("other type")
        ),
        (
            ErrorKind::TypeMismatch,
            "the attribute set holds (tag: String, run: i32), not (scale: f32) \
             (in key `nt/runs`)"
                .to_owned()
        )
    );
    assert_eq!(
        message(w.attribute("runs", 0..3, &run).expect_err("past")),
        (
            ErrorKind::InvalidInput,
            "entries 0..3 of an RNTuple of 2 entries so far: a range is of entries filled \
             before it, as ROOT's `CommitRange` takes them (in key `nt/runs`)"
                .to_owned()
        )
    );
    #[expect(clippy::reversed_empty_ranges, reason = "the range refused")]
    let backwards = 2..1;
    assert_eq!(
        message(w.attribute("runs", backwards, &run).expect_err("backwards")),
        (
            ErrorKind::InvalidInput,
            "entries 2..1: a range cannot end before its start (in key `nt/runs`)".to_owned()
        )
    );
    w.attribute("runs", 0..2, &run).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
    let nt = File::open(&to, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt");
    assert_eq!(nt.attribute_sets().collect::<Vec<_>>(), ["runs"]);
    assert_eq!(nt.attributes("runs").expect("runs").len(), 1);
}

/// An `RNTuple` being extended (in an update) has no new attribute set.
#[test]
fn attribute_sets_are_not_made_when_extending() {
    let dir = Scratch::new("extended");
    let to = dir.0.join("extended.root");
    let message = |e: rhizoid_io::Error| (e.kind(), e.to_string());
    let f = FileWriter::create(&to, WriteOptions::new()).expect("write");
    f.put_rntuple(
        "other",
        [("y", Column::from(vec![0_i32]))],
        RNTupleOptions::new(),
    )
    .expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&to, UpdateOptions::new()).expect("open");
    let options = RNTupleOptions::new()
        .column_names(["y"])
        .if_exists(rhizoid_io::IfExists::Extend);
    let mut w = f.rntuple::<(i32,)>("other", options).expect("write");
    let e = w.attribute_set::<Run>("runs").expect_err("extended");
    drop(w);
    f.abort().expect("abort");
    assert_eq!(
        message(e),
        (
            ErrorKind::Unsupported,
            "RNTuple `other` is being extended: attribute sets are written with a new \
             RNTuple only (in key `other/runs`)"
                .to_owned()
        )
    );
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let other = file.rntuple("other").expect("other");
    assert_eq!((other.len(), other.attribute_sets().len()), (1, 0));
}

/// An attribute set of one field.
#[derive(rhizoid_io::Root, Clone)]
struct Few {
    a: i32,
}

/// An attribute set of that field and many more, of every kind of
/// collection.
#[derive(rhizoid_io::Root, Clone)]
struct Many {
    a: i32,
    v: Vec<f32>,
    n: Vec<String>,
    vv: Vec<Vec<i32>>,
    arr: [i16; 2],
    sarr: [String; 2],
    o: Option<f64>,
    p: (i32, f32),
}

/// A file of `nt` (an `int x`, of `n` entries) whose attribute set "s"
/// gives `value` to all its entries.
fn with_set<A: rhizoid_io::Row>(path: &Path, n: i32, value: &A) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    let options = RNTupleOptions::new().column_names(["x"]);
    let mut w = f.rntuple::<(i32,)>("nt", options).expect("write");
    w.attribute_set::<A>("s").expect("write");
    w.extend((0..n).map(|x| (x,))).expect("write");
    w.attribute("s", 0..w.len(), value).expect("write");
    w.finish().expect("write");
    f.finish().expect("write");
}

/// Merged, the entries of a file whose set lacks fields take their
/// default values, whatever their kind, before or after those of the file
/// that has them; ROOT reads the merged file as `hadd`'s.
#[test]
fn attribute_sets_of_other_fields_take_defaults() {
    let dir = Scratch::new("defaults");
    let (few, many) = (dir.0.join("few.root"), dir.0.join("many.root"));
    with_set(&few, 2, &Few { a: 7 });
    with_set(
        &many,
        3,
        &Many {
            a: 8,
            v: vec![1.5],
            n: vec!["n".to_owned()],
            vv: vec![vec![1, 2], vec![]],
            arr: [3, 4],
            sarr: ["s".to_owned(), String::new()],
            o: Some(2.5),
            p: (5, 6.5),
        },
    );
    let to = dir.0.join("merged.root");
    for (from, first) in [([&few, &many], 0), ([&many, &few], 1)] {
        rhizoid_io::merge(from, &to, rhizoid_io::MergeOptions::new()).expect("merge");
        let file = File::open(&to, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        let nt = file.rntuple("nt").expect("nt");
        let pair = |a: &str, b: &str| {
            format!(
                "Some(Object(DynObject {{ class: \"std::pair<std::int32_t,float>\", version: 0, \
                 bases: [], members: [(\"_0\", I32({a})), (\"_1\", F32({b}))] }}))"
            )
        };
        let few = format!(
            "Some(I32(7)) Some(Array(F32([]))) Some(List([])) Some(List([])) \
             Some(Array(I16([0, 0]))) Some(List([String(\"\"), String(\"\")])) \
             Some(Array(F64([]))) {}",
            pair("0", "0.0")
        );
        let many = format!(
            "Some(I32(8)) Some(Array(F32([1.5]))) Some(List([String(\"n\")])) \
             Some(List([Array(I32([1, 2])), Array(I32([]))])) Some(Array(I16([3, 4]))) \
             Some(List([String(\"s\"), String(\"\")])) Some(Array(F64([2.5]))) {}",
            pair("5", "6.5")
        );
        let want = if first == 0 {
            [
                format!("Some(U64(0)) Some(U64(2)) {few}"),
                format!("Some(U64(2)) Some(U64(3)) {many}"),
            ]
        } else {
            [
                format!("Some(U64(0)) Some(U64(3)) {many}"),
                format!("Some(U64(3)) Some(U64(2)) {few}"),
            ]
        };
        assert_eq!(attribute_entries(&nt, "s"), want);
        let few = "7 [ ] [ ] [ ] [ 0 0 ] [ '' '' ] none (0 0)";
        let many = "8 [ 1.5 ] [ 'n' ] [ [ 1 2 ] [ ] ] [ 3 4 ] [ 's' '' ] 2.5 (5 6.5)";
        let want = if first == 0 {
            format!("entries 5\ns 0 2 {few}\ns 2 3 {many}")
        } else {
            format!("entries 5\ns 0 3 {many}\ns 3 2 {few}")
        };
        root_reads_attributes(&dir.0, &to, &want);
        if let Some(hadd) = hadd_attributes(&dir.0, &from.map(PathBuf::as_path)) {
            assert_eq!(Some(hadd), root_attributes(&dir.0, &to));
        }
    }
}

/// That field, of another type.
#[derive(rhizoid_io::Root, Clone)]
struct FewFloat {
    a: f32,
}

/// That field, with a map and a set, which ROOT reads only with their
/// dictionaries.
#[derive(rhizoid_io::Root, Clone)]
struct Keyed {
    a: i32,
    m: std::collections::BTreeMap<i32, String>,
    s: std::collections::BTreeSet<u8>,
}

/// Maps and sets missing from a file are empty; a field of one name and
/// two types is refused, as `hadd` refuses it.
#[test]
fn attribute_sets_of_other_types_are_refused() {
    let dir = Scratch::new("types");
    let (few, keyed, float) = (
        dir.0.join("few.root"),
        dir.0.join("keyed.root"),
        dir.0.join("float.root"),
    );
    with_set(&few, 1, &Few { a: 7 });
    let m = [(1, "one".to_owned())].into();
    with_set(
        &keyed,
        1,
        &Keyed {
            a: 8,
            m,
            s: [9].into(),
        },
    );
    with_set(&float, 1, &FewFloat { a: 0.5 });
    let to = dir.0.join("merged.root");
    let keyed_entry = "Some(I32(8)) Some(List([Object(DynObject { class: \
                       \"std::pair<std::int32_t,std::string>\", version: 0, bases: [], \
                       members: [(\"_0\", I32(1)), (\"_1\", String(\"one\"))] })])) \
                       Some(Array(U8([9])))";
    let few_entry = "Some(I32(7)) Some(List([])) Some(Array(U8([])))";
    for (from, want) in [
        (
            [&keyed, &few],
            [
                format!("Some(U64(0)) Some(U64(1)) {keyed_entry}"),
                format!("Some(U64(1)) Some(U64(1)) {few_entry}"),
            ],
        ),
        (
            [&few, &keyed],
            [
                format!("Some(U64(0)) Some(U64(1)) {few_entry}"),
                format!("Some(U64(1)) Some(U64(1)) {keyed_entry}"),
            ],
        ),
    ] {
        rhizoid_io::merge(from, &to, rhizoid_io::MergeOptions::new()).expect("merge");
        let file = File::open(&to, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        let nt = file.rntuple("nt").expect("nt");
        assert_eq!(attribute_entries(&nt, "s"), want);
    }
    let refused = dir.0.join("refused.root");
    let e = rhizoid_io::merge([&few, &float], &refused, rhizoid_io::MergeOptions::new())
        .expect_err("two types");
    assert!(!refused.exists());
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        format!(
            "field `a` of the attribute set is f32 here and i32 in the files before: rhizoid \
             merges sets whose fields of one name are of one type (`hadd` converts some types \
             into others) (in key `nt/s`, in file `{}`)",
            float.display()
        )
    );
}

/// Which attribute sets are written again is known before anything is
/// written: of three files whose third alone has other fields, the set is
/// written again from the first, and nothing of it copied stays in the
/// file, unused: the merged file has the records of its compacted copy,
/// which holds only what something points to, and no gaps. It holds the
/// entries of the merge of the first two (whose set is copied) with the
/// third; ROOT reads it as `hadd`'s.
#[test]
fn attribute_sets_differing_in_a_later_file_leave_no_bytes_unused() {
    let dir = Scratch::new("third");
    let (one, other) = (
        data("root_ntuple_attributes.root"),
        data("root_ntuple_attributes_other.root"),
    );
    let to = dir.0.join("three.root");
    rhizoid_io::merge([&one, &one, &other], &to, rhizoid_io::MergeOptions::new()).expect("three");
    let compacted = dir.0.join("small.root");
    rhizoid_io::compact(&to, &compacted, rhizoid_io::CompactOptions::new()).expect("compact");
    let check = |path: &Path| {
        let report = File::open(path, ReadOptions::new())
            .expect("open")
            .check()
            .expect("check");
        assert!(report.is_ok(), "{report:?}");
        (report.records, report.gaps, report.gap_bytes)
    };
    // `compact` copies only the records something points to.
    assert_eq!(
        check(&to),
        check(&compacted),
        "no record of the merge is unused"
    );
    assert_eq!(check(&to).1, 0, "no gap in the merge");
    let two = dir.0.join("two.root");
    rhizoid_io::merge([&one, &one], &two, rhizoid_io::MergeOptions::new()).expect("two");
    let again = dir.0.join("again.root");
    rhizoid_io::merge([&two, &other], &again, rhizoid_io::MergeOptions::new()).expect("again");
    let read = |path: &Path| {
        let nt = File::open(path, ReadOptions::new())
            .expect("open")
            .rntuple("nt")
            .expect("nt");
        attribute_entries(&nt, "runs")
    };
    assert_eq!(read(&to), read(&again));
    // `hadd` takes a file once.
    let copy = dir.0.join("copy.root");
    std::fs::copy(&one, &copy).expect("copy");
    if let Some(hadd) = hadd_attributes(&dir.0, &[&one, &copy, &other]) {
        assert_eq!(Some(hadd), root_attributes(&dir.0, &to));
    }
}

/// Attribute sets of one name whose fields and columns are the same in
/// every file are copied, as they are stored: here a float truncated to 20
/// bits (`Real32Trunc`), which rhizoid does not write so. They read back
/// as they were, each range moved by the entries of the files before, and
/// ROOT reads them, of the column type and bits they were stored with.
#[test]
fn attribute_sets_of_the_same_fields_are_copied() {
    let dir = Scratch::new("copied");
    let from = data("root_ntuple_attributes_truncated.root");
    let to = dir.0.join("merged.root");
    rhizoid_io::merge([&from, &from], &to, rhizoid_io::MergeOptions::new()).expect("copied");
    let nt = File::open(&to, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt");
    assert_eq!(nt.len(), 4);
    assert_eq!(
        attribute_entries(&nt, "calib"),
        [
            "Some(U64(0)) Some(U64(2)) Some(F32(0.5))",
            "Some(U64(2)) Some(U64(2)) Some(F32(0.5))"
        ]
    );
    root_reads_attributes(&dir.0, &to, "entries 4\ncalib 0 2 0.5\ncalib 2 2 0.5");
    if let Some(hadd) = hadd_attributes(&dir.0, &[&from, &from]) {
        assert_eq!(Some(hadd), root_attributes(&dir.0, &to));
    }
    if let (Some(merged), Some(stored)) = (
        root_attribute_schema(&dir.0, &to),
        root_attribute_schema(&dir.0, &from),
    ) {
        let set = |dump: &str| dump[dump.find("calib '").expect("calib")..].to_owned();
        assert_eq!(
            set(&merged),
            set(&stored).replacen("1 entries, 1 groups", "2 entries, 2 groups", 1)
        );
        assert!(
            set(&merged).contains("field _userData.scale 'float' 1 0 0 0 0\n  column 28 20 "),
            "{merged}"
        );
    }
}

/// Attribute sets of one name but other fields are written again, of all
/// their fields; one whose field rhizoid would write otherwise than it is
/// stored, here a float truncated to 20 bits, is refused, saying which
/// field, of which file, and what to do; whichever file comes first (the
/// other has an `int run` too, both written by ROOT 6.42), of which the
/// first file's set is named.
#[test]
fn attribute_sets_written_otherwise_are_refused() {
    let dir = Scratch::new("otherwise");
    let from = data("root_ntuple_attributes_truncated.root");
    let other = data("root_ntuple_attributes_truncated_other.root");
    let to = dir.0.join("merged.root");
    for order in [
        vec![&from, &other],
        vec![&other, &from],
        vec![&from, &from, &other],
    ] {
        let e =
            rhizoid_io::merge(&order, &to, rhizoid_io::MergeOptions::new()).expect_err("truncated");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            format!(
                "the attribute set's field `scale` of type `float`, version 0, 0 repetitions, \
                 columns [0x1c of 20 bits] would be written again as `scale` of type `float`, \
                 version 0, 0 repetitions, columns [0x18 of 32 bits]: the set's fields or \
                 columns differ between the files, so it is written again, and rhizoid writes \
                 again only fields it writes as they are stored; merge files whose sets have \
                 the same fields, stored alike (in key `nt/calib`, in file `{}`)",
                order[0].display()
            )
        );
        assert!(!to.exists());
    }
}

/// The URLs of `RHIZOID_CORPUS_LIST`, which only a build with the features
/// `http` and `xrootd` reads: without them every file would count as left
/// out by the network.
fn remote_list() -> Option<Vec<(String, Part)>> {
    let urls = corpus::list();
    #[cfg(not(all(feature = "http", feature = "xrootd")))]
    assert!(
        urls.is_none(),
        "RHIZOID_CORPUS_LIST names remote files, which this test reads with the features http \
         and xrootd: build it with --features http,xrootd"
    );
    urls
}
