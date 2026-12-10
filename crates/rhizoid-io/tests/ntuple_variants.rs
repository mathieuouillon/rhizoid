//! Enums as `std::variant` fields of an `RNTuple`: written with a switch
//! column and a sub-field per alternative, read back as the enum, and
//! (with `RHIZOID_ROOT`) shown by ROOT with the same values.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, Value, WriteOptions,
};

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    id: i32,
    e: [f32; 3],
    ids: Vec<i32>,
}

/// `std::variant<float, std::string, Hit, bool, std::int64_t>`
#[derive(Root, Clone, Debug, PartialEq)]
enum Shape {
    Radius(f32),
    Label(String),
    Hit(Hit),
    Flag(bool),
    Count(i64),
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    shape: Shape,
    code: Code,
}

/// `std::variant<std::int32_t, double>`
#[derive(Root, Clone, Debug, PartialEq)]
enum Code {
    Int(i32),
    Real(f64),
}

fn event(i: i32) -> Event {
    let small = i16::try_from(i % 1000).expect("small");
    Event {
        run: i,
        shape: match i % 7 {
            0 | 5 => Shape::Radius(0.5 * f32::from(small)),
            1 => Shape::Label(format!("shape {i}")),
            2 | 6 => Shape::Hit(Hit {
                id: 10 * i,
                e: [f32::from(small), 1.5, -2.0],
                ids: (0..i % 4).collect(),
            }),
            3 => Shape::Flag(i % 2 == 0),
            _ => Shape::Count(-i64::from(i) * 1_000_000_007),
        },
        // Some clusters hold only one alternative.
        code: if i < 300 || i % 3 == 0 {
            Code::Int(-i)
        } else {
            Code::Real(0.25 * f64::from(i))
        },
    }
}

fn events(range: std::ops::Range<i32>) -> Vec<Event> {
    range.map(event).collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-variants-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn rows(file: &File) -> Vec<Event> {
    file.rntuple("events")
        .expect("rntuple")
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read")
}

#[test]
fn enums_round_trip_as_variants() {
    let dir = Dir::new("round");
    let path = dir.0.join("variants.root");
    let written = events(0..900);
    // Small clusters: an alternative's elements are counted from the start
    // of each.
    let options = RNTupleOptions::new().cluster_bytes(8000).page_bytes(256);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f.rntuple::<Event>("events", options).expect("write");
    nt.extend(&written).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("events").expect("rntuple");
    assert!(nt.clusters().len() > 3, "{} clusters", nt.clusters().len());
    assert_eq!(rows(&file), written);
    // Any part of it: the alternatives are found from where the read starts.
    let some: Vec<Event> = nt
        .reader()
        .selection(411..640)
        .rows::<Event>()
        .expect("typed")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(some, written[411..640]);

    let shape = nt.find_field("shape").expect("shape");
    assert_eq!(
        shape.type_name(),
        "std::variant<float,std::string,Hit,bool,std::int64_t>"
    );
    let alternatives: Vec<(String, String)> = shape
        .fields()
        .iter()
        .map(|f| (f.name().to_owned(), f.type_name().to_owned()))
        .collect();
    assert_eq!(
        alternatives,
        [
            ("_0", "float"),
            ("_1", "std::string"),
            ("_2", "Hit"),
            ("_3", "bool"),
            ("_4", "std::int64_t"),
        ]
        .map(|(name, ty)| (name.to_owned(), ty.to_owned()))
    );

    // Read without the enum, an entry is what it holds.
    let values = nt
        .column::<Value>("shape")
        .expect("shape")
        .read(..5)
        .expect("read");
    assert_eq!(values[0], Value::F32(0.0));
    assert_eq!(values[1], Value::String("shape 1".to_owned()));
    assert_eq!(
        values[2]
            .as_object()
            .and_then(|hit| hit.get("fId"))
            .and_then(Value::as_i64),
        Some(20)
    );
    assert_eq!(values[3], Value::Bool(false));
    assert_eq!(values[4], Value::I64(-4_000_000_028));
}

#[test]
fn an_rntuple_of_variants_is_extended() {
    let dir = Dir::new("extend");
    let path = dir.0.join("variants.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Event>("events", RNTupleOptions::new())
        .expect("write");
    nt.extend(events(0..150)).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
    let mut nt = f
        .rntuple::<Event>(
            "events",
            RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("extend");
    nt.extend(events(150..400)).expect("extend");
    nt.finish().expect("extend");
    f.finish().expect("extend");
    assert_eq!(
        rows(&File::open(&path, ReadOptions::new()).expect("open")),
        events(0..400)
    );
}

/// The same alternatives in another order are another variant.
mod reordered {
    use rhizoid_io::Root;

    #[derive(Root, Clone, Debug, PartialEq)]
    pub(super) enum Code {
        Real(f64),
        Int(i32),
    }

    #[derive(Root, Clone, Debug, PartialEq)]
    pub(super) enum Short {
        Int(i32),
    }

    #[derive(Root, Clone, Debug, PartialEq)]
    pub(super) struct Codes {
        pub(super) code: Code,
    }

    #[derive(Root, Clone, Debug, PartialEq)]
    pub(super) struct Shorts {
        pub(super) code: Short,
    }
}

#[test]
fn what_does_not_fit_is_an_error() {
    let dir = Dir::new("errors");
    let path = dir.0.join("variants.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Event>("events", RNTupleOptions::new())
        .expect("write");
    nt.extend(events(295..305)).expect("write");
    nt.finish().expect("write");
    // A tree has no branch for a variant.
    let err = f
        .tree::<Event>("tree", TreeOptions::new())
        .map(|_| ())
        .expect_err("a tree");
    assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
    assert!(err.to_string().contains("shape"), "{err}");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert_eq!(file.keys().count(), 1);
    let nt = file.rntuple("events").expect("rntuple");

    // An enum with other alternatives: a value of another type, or an
    // alternative it has no variant for.
    let err = nt
        .rows::<reordered::Codes>()
        .and_then(Iterator::collect::<rhizoid_io::Result<Vec<_>>>)
        .expect_err("other types");
    assert_eq!(err.kind(), ErrorKind::TypeMismatch, "{err}");
    let err = nt
        .rows::<reordered::Shorts>()
        .and_then(Iterator::collect::<rhizoid_io::Result<Vec<_>>>)
        .expect_err("too few variants");
    assert_eq!(err.kind(), ErrorKind::TypeMismatch, "{err}");
    assert!(err.to_string().contains("Short"), "{err}");
}

/// ROOT reads the variants, with the class of one alternative declared in
/// the macro, and finds in every entry the alternative written.
#[test]
fn root_reads_the_variants() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("root");
    let path = dir.0.join("variants.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Event>("events", RNTupleOptions::new())
        .expect("write");
    nt.extend(events(0..60)).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let script = dir.0.join("show.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleDescriptor.hxx>
#include <variant>
#include <vector>
struct Hit { int fId; float fE[3]; std::vector<int> fIds; };
void show(const char *path) {
  auto reader = ROOT::RNTupleReader::Open("events", path);
  printf("ENTRIES %llu\n", (unsigned long long)reader->GetNEntries());
  // `Show` prints no variant: each alternative is taken out by hand.
  auto shape = reader->GetView<std::variant<float, std::string, Hit, bool, std::int64_t>>("shape");
  for (auto i : reader->GetEntryRange()) {
    const auto &v = shape(i);
    printf("SHAPE %llu %zu ", (unsigned long long)i, v.index());
    switch (v.index()) {
    case 0: printf("%g\n", std::get<0>(v)); break;
    case 1: printf("%s\n", std::get<1>(v).c_str()); break;
    case 2: { const auto &h = std::get<2>(v); printf("%d %g %g %g %zu\n", h.fId, h.fE[0], h.fE[1], h.fE[2], h.fIds.size()); break; }
    case 3: printf("%d\n", std::get<3>(v) ? 1 : 0); break;
    default: printf("%lld\n", (long long)std::get<4>(v));
    }
  }
  auto code = reader->GetView<std::variant<std::int32_t, double>>("code");
  double sum = 0; int ints = 0;
  for (auto i : reader->GetEntryRange()) {
    const auto &v = code(i);
    if (v.index() == 0) { sum += std::get<0>(v); ++ints; } else sum += std::get<1>(v);
  }
  printf("SUM %.4f INTS %d\n", sum, ints);
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(!stderr.contains("Error in <"), "{stderr}");
    assert!(stdout.contains("ENTRIES 60"), "{stdout}\n{stderr}");

    let all = events(0..60);
    let sum: f64 = all
        .iter()
        .map(|e| match e.code {
            Code::Int(i) => f64::from(i),
            Code::Real(x) => x,
        })
        .sum();
    assert!(
        stdout.contains(&format!("SUM {sum:.4} INTS 60")),
        "{stdout}"
    );
    // What every entry holds, alternative by alternative.
    for (i, event) in all.iter().enumerate() {
        let shown = match &event.shape {
            Shape::Radius(r) => format!("0 {r}"),
            Shape::Label(label) => format!("1 {label}"),
            Shape::Hit(hit) => format!(
                "2 {} {} {} {} {}",
                hit.id,
                hit.e[0],
                hit.e[1],
                hit.e[2],
                hit.ids.len()
            ),
            Shape::Flag(flag) => format!("3 {}", u8::from(*flag)),
            Shape::Count(count) => format!("4 {count}"),
        };
        let line = format!("SHAPE {i} {shown}\n");
        assert!(stdout.contains(&line), "{line} in {stdout}");
    }
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Codes {
    codes: Vec<Code>,
}

/// A field inside a variant reads as one value or none per entry: the
/// alternative's, where the entry holds it. Over small clusters, in part,
/// with a collection inside, and inside a collection.
#[test]
fn fields_inside_variants() {
    let dir = Dir::new("inside");
    let path = dir.0.join("variants.root");
    let written = events(0..900);
    let options = RNTupleOptions::new().cluster_bytes(8000).page_bytes(256);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f.rntuple::<Event>("events", options).expect("write");
    nt.extend(&written).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let nt = file.rntuple("events").expect("rntuple");

    let radius = |e: &Event| match &e.shape {
        Shape::Radius(r) => Some(*r),
        _ => None,
    };
    let hit = |e: &Event| match &e.shape {
        Shape::Hit(h) => Some(h.clone()),
        _ => None,
    };
    let options = |path: &str, range: std::ops::Range<u64>| -> Vec<Option<f64>> {
        let column = nt.read(path, range).expect(path);
        let rhizoid_io::columnar::Column::Jagged { offsets, values } = column else {
            unreachable!("{column:?}")
        };
        offsets
            .windows(2)
            .map(|w| {
                assert!(w[1] - w[0] <= 1, "{w:?}");
                (w[1] > w[0]).then(|| values.get_f64(w[0]).expect("a value"))
            })
            .collect()
    };
    let want = |events: &[Event]| -> Vec<Option<f64>> {
        events.iter().map(|e| radius(e).map(f64::from)).collect()
    };
    assert_eq!(options("shape._0", 0..900), want(&written));
    assert_eq!(options("shape._0", 411..640), want(&written[411..640]));
    let ids: Vec<Option<f64>> = written
        .iter()
        .map(|e| hit(e).map(|h| f64::from(h.id)))
        .collect();
    assert_eq!(options("shape._2.fId", 0..900), ids);
    // A collection inside the alternative.
    let lists = nt.read("shape._2.fIds", 100..200).expect("lists");
    let rhizoid_io::columnar::Column::List { offsets, items } = lists else {
        unreachable!("{lists:?}")
    };
    let rhizoid_io::columnar::Column::Jagged { values, .. } = *items else {
        unreachable!("{items:?}")
    };
    let held: Vec<&Event> = written[100..200]
        .iter()
        .filter(|e| hit(e).is_some())
        .collect();
    assert_eq!(offsets.len(), 101);
    assert_eq!(*offsets.last().expect("last"), held.len());
    let all: Vec<f64> = held
        .iter()
        .flat_map(|e| hit(e).expect("hit").ids)
        .map(f64::from)
        .collect();
    assert_eq!(values.to_f64_vec(), all);
    assert_eq!(
        nt.find_field("shape._2.fIds").map(|f| f.name().to_owned()),
        Some("fIds".to_owned())
    );
}

/// A field inside a variant inside a collection: each item's alternative,
/// or none.
#[test]
fn fields_of_variants_in_collections() {
    let dir = Dir::new("inside-lists");
    let path = dir.0.join("codes.root");
    let codes: Vec<Codes> = (0..300)
        .map(|i| Codes {
            codes: (0..i % 4)
                .map(|k| {
                    if k % 2 == 0 {
                        Code::Int(i * 10 + k)
                    } else {
                        Code::Real(f64::from(k))
                    }
                })
                .collect(),
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Codes>("codes", RNTupleOptions::new().cluster_bytes(2000))
        .expect("write");
    nt.extend(&codes).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let nt = file.rntuple("codes").expect("codes");
    let ints = nt.read("codes._0._0", ..).expect("ints");
    let want: Vec<Vec<Option<i32>>> = codes
        .iter()
        .map(|c| {
            c.codes
                .iter()
                .map(|code| match code {
                    Code::Int(i) => Some(*i),
                    Code::Real(_) => None,
                })
                .collect()
        })
        .collect();
    let rhizoid_io::columnar::Column::List { offsets, items } = ints else {
        unreachable!("{ints:?}")
    };
    let rhizoid_io::columnar::Column::Jagged {
        offsets: inner,
        values,
    } = *items
    else {
        unreachable!("{items:?}")
    };
    let mut got = Vec::new();
    for w in offsets.windows(2) {
        got.push(
            (w[0]..w[1])
                .map(|item| {
                    let (a, b) = (inner[item], inner[item + 1]);
                    (b > a)
                        .then(|| {
                            values
                                .get(a)
                                .and_then(|v| v.as_i64())
                                .map(|v| i32::try_from(v).expect("i32"))
                        })
                        .flatten()
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(got, want);
}
