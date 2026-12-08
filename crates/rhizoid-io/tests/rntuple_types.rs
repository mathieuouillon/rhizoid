//! Composed `RNTuple` types as ROOT writes them
//! (`tests/cross/root_ntuple_types.C`, the fixture `root_ntuple_types.root`):
//! six entries in two clusters.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Scalars;
use rhizoid_io::columnar::{Column, Jagged};
use rhizoid_io::read::BatchSize;
use rhizoid_io::{DynObject, ErrorKind, File, RNTuple, Value};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_types.root")
}

fn open() -> RNTuple {
    File::open(fixture())
        .expect("open")
        .rntuple("nt")
        .expect("rntuple")
}

/// The entries' numbers.
const ENTRIES: [u16; 6] = [0, 1, 2, 3, 4, 5];

fn point(x: f32, n: i32) -> Value {
    Value::Object(Box::new(
        DynObject::new("TypesPoint").with("x", x).with("n", n),
    ))
}

fn list(items: impl IntoIterator<Item = Value>) -> Value {
    Value::List(items.into_iter().collect())
}

fn text(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

/// A field's values, entry by entry.
fn objects(nt: &RNTuple, name: &str) -> Vec<Value> {
    nt.column::<Value>(name).expect(name).read(..).expect(name)
}

/// What a column holds, entry by entry, as text.
fn entries(column: &Column) -> Vec<String> {
    (0..column.len()).map(|i| entry(column, i)).collect()
}

/// Entry `i` of a column, as text.
fn entry(column: &Column, i: usize) -> String {
    let numbers = |values: &Scalars, range: core::ops::Range<usize>| {
        format!("{:?}", range.map(|k| values.get(k)).collect::<Vec<_>>())
    };
    let items = |items: &Column, range: core::ops::Range<usize>| {
        format!("{:?}", range.map(|k| entry(items, k)).collect::<Vec<_>>())
    };
    match column {
        Column::Values(a) => format!("{:?}", a.get(i)),
        Column::Fixed { len, values } => numbers(values, i * len..(i + 1) * len),
        Column::Jagged { offsets, values } => numbers(values, offsets[i]..offsets[i + 1]),
        Column::Strings(s) => s.get(i).expect("an entry").to_owned(),
        Column::Objects(v) => format!("{:?}", v[i]),
        Column::List { offsets, items: of } => items(of, offsets[i]..offsets[i + 1]),
        Column::Array { len, items: of } => items(of, i * len..(i + 1) * len),
        Column::Struct { name, fields, .. } => {
            let fields: Vec<_> = fields
                .iter()
                .map(|(field, c)| format!("{field}: {}", entry(c, i)))
                .collect();
            format!("{name} {fields:?}")
        }
        Column::Union { tags, alternatives } => {
            let tag = tags[i];
            let before = tags[..i].iter().filter(|&&t| t == tag).count();
            let held = usize::try_from(tag).expect("small").checked_sub(1);
            held.map_or("nothing".to_owned(), |a| entry(&alternatives[a], before))
        }
        c => unreachable!("{c:?}"),
    }
}

/// Nested fields read as nested columns, of the numbers themselves.
#[test]
fn nested_fields_are_nested_columns() {
    let nt = open();
    let read = |name: &str| nt.read(name, ..).expect(name);
    assert_eq!(
        read("point"),
        Column::Struct {
            name: "TypesPoint".to_owned(),
            len: 6,
            fields: vec![
                (
                    "x".to_owned(),
                    Column::Values(Scalars::F32(vec![0.0, 0.5, 1.0, 1.5, 2.0, 2.5]))
                ),
                (
                    "n".to_owned(),
                    Column::Values(Scalars::I32(vec![0, 1, 2, 3, 4, 5]))
                ),
            ],
        }
    );
    let Column::List { offsets, items } = read("vs") else {
        unreachable!("a list of strings");
    };
    assert_eq!(offsets, [0, 0, 1, 1, 2, 2, 3]);
    assert_eq!(*items, Column::Strings(["s1", "s3", "s5"].into()));
    let Column::Array { len: 2, items } = read("arr2") else {
        unreachable!("arrays of arrays");
    };
    assert!(matches!(*items, Column::Fixed { len: 2, .. }), "{items:?}");
    let Column::Union { tags, alternatives } = read("var") else {
        unreachable!("a variant");
    };
    assert_eq!(tags, [1, 2, 3, 1, 2, 3]);
    let lens: Vec<usize> = alternatives.iter().map(Column::len).collect();
    assert_eq!(lens, [2, 2, 2]);
}

#[test]
fn records_hold_their_members_and_bases() {
    let nt = open();
    assert_eq!(nt.clusters(), [0..3, 3..6]);
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "point")) {
        assert_eq!(v, point(0.5 * f32::from(i), i32::from(i)));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "child")) {
        let o = v.as_object().expect("child");
        assert_eq!(o.class(), "TypesChild");
        let base = o.base("TypesBase").expect("its base");
        assert_eq!(base.get("id"), Some(&Value::I32(100 + i32::from(i))));
        assert_eq!(o.get("id"), Some(&Value::I32(100 + i32::from(i))));
        let points = vec![point(f32::from(i), -i32::from(i)); usize::from(i % 3)];
        assert_eq!(o.get("points"), Some(&list(points)));
        let ab = Scalars::F64(vec![0.25 * f64::from(i), -f64::from(i)]);
        assert_eq!(o.get("ab"), Some(&Value::Array(ab)));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "pair")) {
        let o = v.as_object().expect("pair");
        assert_eq!(o.get("_0"), Some(&Value::I32(i32::from(i))));
        assert_eq!(o.get("_1"), Some(&text(format!("p{i}"))));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "tup")) {
        let o = v.as_object().expect("tuple");
        assert_eq!(o.get("_0"), Some(&Value::I32(10 * i32::from(i))));
        assert_eq!(o.get("_1"), Some(&Value::F32(0.5 * f32::from(i))));
        assert_eq!(o.get("_2"), Some(&Value::Bool(i % 2 == 1)));
    }
    // Members read by path, as columns of their own.
    let n: Vec<i32> = nt.column::<i32>("point.n").expect("n").read(..).expect("n");
    assert_eq!(n, [0, 1, 2, 3, 4, 5]);
    let names = nt.column::<String>("pair._1").expect("_1").read(2..4);
    assert_eq!(names.expect("names"), ["p2", "p3"]);
}

#[test]
fn arrays_bitsets_atomics_and_enums_read() {
    let nt = open();
    let arr = nt.read("arr", ..).expect("arr");
    let Column::Fixed { len: 3, values } = arr else {
        unreachable!("{arr:?}")
    };
    let want: Vec<f32> = ENTRIES
        .iter()
        .flat_map(|&i| [1.0, 2.0, 3.0].map(|k| k * f32::from(i)))
        .collect();
    assert_eq!(values, Scalars::F32(want));
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "arr2")) {
        let i = i32::from(i);
        let row = |a: i32| Value::Array(Scalars::I32(vec![a, a + 1]));
        assert_eq!(v, list([row(i), row(i + 2)]));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "arrs")) {
        assert_eq!(v, list([text("a".repeat(usize::from(i % 3))), text("b")]));
    }
    let bits = nt.read("bits", ..).expect("bits");
    let Column::Fixed { len: 12, values } = bits else {
        unreachable!("{bits:?}")
    };
    let want: Vec<bool> = ENTRIES
        .iter()
        .flat_map(|&i| (0..12).map(move |k| (0x801 + i) >> k & 1 == 1))
        .collect();
    assert_eq!(values, Scalars::Bool(want));
    let atomic = nt.column::<i32>("atomic").expect("atomic").read(..);
    assert_eq!(atomic.expect("atomic"), [0, 7, 14, 21, 28, 35]);
    let color = nt.column::<i16>("color").expect("color").read(..);
    assert_eq!(color.expect("color"), [1, 300, 1, 300, 1, 300]);
}

#[test]
fn collections_nest() {
    let nt = open();
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "vv")) {
        let want = (0..i % 3).map(|j| {
            let items = vec![10 * i32::from(i) + i32::from(j); usize::from(j) + 1];
            Value::Array(Scalars::I32(items))
        });
        assert_eq!(v, list(want));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "vs")) {
        let want = vec![text(format!("s{i}")); usize::from(i % 2)];
        assert_eq!(v, list(want));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "vp")) {
        let want = (0..i % 4).map(|j| point(0.5 * f32::from(j), 10 * i32::from(i) + i32::from(j)));
        assert_eq!(v, list(want));
    }
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "map")) {
        let pairs = v.as_list().expect("map");
        assert_eq!(pairs.len(), usize::from(i % 3));
        for (j, p) in (0..i % 3).zip(pairs) {
            let o = p.as_object().expect("pair");
            assert_eq!(o.get("_0"), Some(&text(format!("k{j}"))));
            assert_eq!(o.get("_1"), Some(&Value::I32(i32::from(i + j))));
        }
    }
    let opt = nt.column::<Jagged<f32>>("opt").expect("opt").read(..);
    let opt: Vec<Vec<f32>> = opt.expect("opt").iter().map(<[f32]>::to_vec).collect();
    assert_eq!(
        opt,
        [vec![0.0], vec![], vec![3.0], vec![], vec![6.0], vec![]]
    );
}

#[test]
fn variants_read_the_alternative_stored() {
    let nt = open();
    for (i, v) in ENTRIES.into_iter().zip(objects(&nt, "var")) {
        let want = match i % 3 {
            0 => Value::I32(i32::from(i)),
            1 => text(format!("v{i}")),
            _ => point(0.5, i32::from(i)),
        };
        assert_eq!(v, want, "entry {i}");
    }
}

/// Projected fields read the columns of another: the sizes of a
/// collection, and one member of its elements. Offsets restart in each
/// cluster.
#[test]
fn projected_fields_read_across_clusters() {
    let nt = open();
    let size32: Vec<u32> = nt
        .column::<u32>("size32")
        .expect("size32")
        .read(..)
        .expect("size32");
    assert_eq!(size32, [0, 1, 2, 3, 0, 1]);
    let size64: Vec<u64> = nt
        .column::<u64>("size64")
        .expect("size64")
        .read(..)
        .expect("size64");
    assert_eq!(size64, [0, 1, 2, 3, 0, 1]);
    let xs = nt.column::<Jagged<f32>>("xs").expect("xs").read(..);
    let xs: Vec<Vec<f32>> = xs.expect("xs").iter().map(<[f32]>::to_vec).collect();
    assert_eq!(
        xs,
        [
            vec![],
            vec![0.0],
            vec![0.0, 0.5],
            vec![0.0, 0.5, 1.0],
            vec![],
            vec![0.0]
        ]
    );
}

/// Any range of entries reads as that part of the whole, in and across
/// clusters; and so do batches.
#[test]
fn ranges_read_as_parts_of_the_whole() {
    let nt = open();
    let mut compared = 0;
    for f in nt.fields() {
        if f.field_type().is_err() {
            continue;
        }
        let name = f.name();
        let all = entries(&nt.read(name, ..).expect(name));
        assert_eq!(all.len(), 6, "{}", f.name());
        for lo in 0..6 {
            for hi in lo + 1..=6 {
                let (from, to) = (
                    u64::try_from(lo).expect("small"),
                    u64::try_from(hi).expect("small"),
                );
                let part = nt.read(name, from..to).expect(name);
                assert_eq!(entries(&part), all[lo..hi], "{} {lo}..{hi}", f.name());
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 20 * 21);
    for size in [BatchSize::Cluster, BatchSize::entries(4)] {
        let mut vars = Vec::new();
        let mut sizes = Vec::new();
        for batch in nt
            .reader()
            .projection(["var", "size32"])
            .batch_size(size)
            .build()
            .expect("reader")
        {
            let batch = batch.expect("batch");
            for (name, column) in batch.columns() {
                let out = if name == "var" { &mut vars } else { &mut sizes };
                out.extend(entries(column));
            }
        }
        assert_eq!(vars, entries(&nt.read("var", ..).expect("var")));
        assert_eq!(sizes, entries(&nt.read("size32", ..).expect("size32")));
    }
}

/// A fresh `RNTuple` of the same types written by the ROOT at hand (6.34 or
/// later) reads as the fixture does.
#[test]
fn we_read_the_types_this_root_writes() {
    let Some(root) = std::env::var("RHIZOID_ROOT").ok() else {
        return;
    };
    let build = std::env::temp_dir().join(format!("rhizoid-types-{}", std::process::id()));
    std::fs::create_dir_all(&build).expect("build dir");
    let path = build.join("made.root");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/root_ntuple_types.C");
    let made = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!(
            "gSystem->SetBuildDir(\"{}\", true);",
            build.display()
        ))
        .arg("-e")
        .arg(format!(".L {}+", script.display()))
        .arg("-e")
        .arg(format!("ntuple_types(\"{}\");", path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success() && path.exists(), "{stderr}");
    let made = File::open(&path).expect("open").rntuple("nt").expect("nt");
    let fixture = open();
    assert_eq!(made.clusters(), fixture.clusters());
    let mut compared = 0;
    for f in fixture.fields() {
        let name = f.name();
        let Ok(how) = f.field_type() else {
            continue;
        };
        let theirs = made.find_field(name).expect(name).field_type();
        assert_eq!(format!("{:?}", theirs.expect(name)), format!("{how:?}"));
        let read = |nt: &RNTuple| entries(&nt.read(name, ..).expect(name));
        assert_eq!(read(&made), read(&fixture), "{name}");
        compared += 1;
    }
    assert_eq!(compared, 20);
    drop(made);
    std::fs::remove_dir_all(&build).expect("remove");
}

#[test]
fn what_cannot_be_read_says_why() {
    let nt = open();
    // A field ROOT's streamer stores is decoded from the class's
    // description, like an object under a key: here points never set.
    let blobs = objects(&nt, "blob");
    assert_eq!(blobs.len(), 6);
    for blob in &blobs {
        let point = blob.as_object().expect("an object");
        assert_eq!(point.class(), "TypesPoint");
        assert_eq!(point.f64("x").expect("x"), 0.0);
        assert_eq!(point.get("n").and_then(Value::as_i64), Some(0));
    }
    assert_eq!(nt.read("blob", 4..6).expect("part").len(), 2);
    let every: Vec<String> = nt.reader().columns().to_vec();
    assert!(every.contains(&"blob".to_owned()), "{every:?}");
    assert_eq!(every.len(), 20, "{every:?}");
    // Inside a variant: a value or none an entry.
    assert_eq!(nt.read("var._0", ..).expect("inside a variant").len(), 6);
    let missing = nt.read("point.z", ..).expect_err("no such member");
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    let wrong = nt.column::<i32>("point.x").expect_err("a float");
    assert_eq!(wrong.kind(), ErrorKind::TypeMismatch);
    let shown = format!("{nt:?}");
    assert!(
        shown.contains("nt") && shown.contains("entries: 6"),
        "{shown}"
    );
}

#[test]
fn fields_say_how_they_read() {
    let nt = open();
    let how = |name: &str| nt.find_field(name).expect(name).field_type().expect(name);
    for (name, ty) in [
        ("point.x", "f32"),
        ("arr", "[f32; 3]"),
        ("bits", "Bitset<12>"),
        ("xs", "Vec<f32>"),
        ("pair._1", "String"),
        ("atomic", "AtomicI32"),
        ("point", "TypesPoint"),
        ("var", "a variant of i32, String, TypesPoint"),
        ("vv", "Vec<Vec<i32>>"),
        ("vp", "Vec<TypesPoint>"),
        ("arr2", "[[i32; 2]; 2]"),
        ("arrs", "[String; 2]"),
        ("map", "BTreeMap<String, i32>"),
    ] {
        assert_eq!(how(name).to_string(), ty, "{name}");
    }
}

/// A number inside a collection of records reads as the numbers of each
/// entry's items: the same values as the collection read whole.
#[test]
fn members_of_a_collection_read_as_jagged_columns() {
    let file = File::open(fixture()).expect("open");
    let nt = file.rntuple("nt").expect("rntuple");
    let whole = objects(&nt, "vp");
    let member = |name: &str| -> Vec<Vec<f64>> {
        whole
            .iter()
            .map(|entry| {
                entry
                    .as_list()
                    .expect("a list")
                    .iter()
                    .map(|p| {
                        p.as_object()
                            .and_then(|o| o.get(name))
                            .and_then(Value::as_f64)
                            .expect("a number")
                    })
                    .collect()
            })
            .collect()
    };
    assert!(
        member("x").iter().any(|e| e.len() > 1),
        "some entry has several points"
    );

    let x = nt
        .column::<Jagged<f32>>("vp._0.x")
        .expect("x")
        .read(..)
        .expect("read");
    let got: Vec<Vec<f64>> = x
        .iter()
        .map(|e| e.iter().map(|&v| f64::from(v)).collect())
        .collect();
    assert_eq!(got, member("x"));
    let n = nt
        .column::<Jagged<i32>>("vp._0.n")
        .expect("n")
        .read(..)
        .expect("read");
    let got: Vec<Vec<f64>> = n
        .iter()
        .map(|e| e.iter().map(|&v| f64::from(v)).collect())
        .collect();
    assert_eq!(got, member("n"));

    // Over part of the entries, across the two clusters, and in a reader.
    let part = nt
        .column::<Jagged<f32>>("vp._0.x")
        .expect("x")
        .read(2..5)
        .expect("read");
    assert_eq!(
        part.iter().collect::<Vec<_>>(),
        x.iter().skip(2).take(3).collect::<Vec<_>>()
    );
    let mut seen = 0;
    for batch in nt
        .reader()
        .projection(["vp._0.n", "arr"])
        .build()
        .expect("reader")
    {
        seen += batch
            .expect("batch")
            .get::<Jagged<i32>>("vp._0.n")
            .expect("n")
            .len();
    }
    assert_eq!(seen, 6);

    // In a record of a record inside the collection too.
    let deep = nt
        .column::<Jagged<f32>>("child.points._0.x")
        .expect("deep")
        .read(..)
        .expect("read");
    assert_eq!(deep.len(), 6);
    // Records, and the numbers inside two collections, are lists.
    assert_eq!(
        nt.read("vp._0", ..).expect("records"),
        nt.read("vp", ..).expect("the collection")
    );
    assert_eq!(
        nt.read("vv._0._0", ..).expect("numbers"),
        nt.read("vv", ..).expect("the collection")
    );
    assert_eq!(
        nt.column::<f32>("vp._0.x").expect_err("typed").kind(),
        ErrorKind::TypeMismatch
    );
}

/// The alternatives of a variant ROOT wrote, each read on its own: entry
/// `i` holds `i` when `i % 3` is 0, `"v{i}"` when 1, `TypesPoint{0.5, i}`
/// when 2.
#[test]
fn fields_inside_a_variant_root_wrote() {
    let nt = open();
    let read = |path: &str| nt.read(path, ..).expect(path);
    let held = |k: i32| -> Vec<usize> {
        let mut offsets = vec![0];
        for i in 0..6 {
            offsets.push(offsets.last().copied().unwrap_or(0) + usize::from(i % 3 == k));
        }
        offsets
    };
    assert_eq!(
        read("var._0"),
        Column::Jagged {
            offsets: held(0),
            values: Scalars::I32(vec![0, 3])
        }
    );
    let Column::List { offsets, items } = read("var._1") else {
        unreachable!("a list")
    };
    assert_eq!(offsets, held(1));
    let Column::Strings(strings) = *items else {
        unreachable!("strings")
    };
    assert_eq!(strings.iter().collect::<Vec<_>>(), ["v1", "v4"]);
    assert_eq!(
        read("var._2.x"),
        Column::Jagged {
            offsets: held(2),
            values: Scalars::F32(vec![0.5, 0.5])
        }
    );
    assert_eq!(
        read("var._2.n"),
        Column::Jagged {
            offsets: held(2),
            values: Scalars::I32(vec![2, 5])
        }
    );
    // From the middle.
    assert_eq!(
        nt.read("var._0", 2..5).expect("part"),
        Column::Jagged {
            offsets: vec![0, 0, 1, 1],
            values: Scalars::I32(vec![3])
        }
    );
}
