//! Enums as `std::variant` fields of an `RNTuple`: written with a switch
//! column and a sub-field per alternative, read back as the enum, and
//! (with `RHIZOID_ROOT`) shown by ROOT with the same values.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::{ErrorKind, File, Root, Value};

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
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple_with::<Event>("events", options)?;
        nt.extend(&written)?;
        nt.finish()
    })
    .expect("write");

    let file = File::open(&path).expect("open");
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
        .field::<Value>("shape")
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
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple::<Event>("events")?;
        nt.extend(events(0..150))?;
        nt.finish()
    })
    .expect("write");
    rhizoid_io::update(&path, |f| {
        let mut nt = f.rntuple_with::<Event>(
            "events",
            RNTupleOptions::new().if_exists(rhizoid_io::ntuple::IfExists::Extend),
        )?;
        nt.extend(events(150..400))?;
        nt.finish()
    })
    .expect("extend");
    assert_eq!(rows(&File::open(&path).expect("open")), events(0..400));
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
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple::<Event>("events")?;
        nt.extend(events(295..305))?;
        nt.finish()?;
        // A tree has no branch for a variant.
        let err = f.tree::<Event>("tree").map(|_| ()).expect_err("a tree");
        assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
        assert!(err.to_string().contains("shape"), "{err}");
        Ok::<_, rhizoid_io::Error>(())
    })
    .expect("write");
    let file = File::open(&path).expect("open");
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
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple::<Event>("events")?;
        nt.extend(events(0..60))?;
        nt.finish()
    })
    .expect("write");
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
