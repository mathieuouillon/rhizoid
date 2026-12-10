//! Fields of user classes in an `RNTuple`: an object is a record with a
//! sub-field per member, a `Vec` of objects a collection of records. They
//! read back as the rows written, member by member as columns, and (with
//! `RHIZOID_ROOT`) ROOT shows the entries with the same values.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Named, Object};
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

/// `class Hit : public TObject { Int_t fId; Float_t fE[3]; ClassDef(Hit, 1) }`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
}

/// A class with no base: numbers, arrays, vectors, a string, an object.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Track", version = 2, rename_all = "root")]
struct Track {
    pt: f32,
    charge: i8,
    good: bool,
    mask: u64,
    p: [f64; 3],
    ids: Vec<i32>,
    weights: Vec<f64>,
    #[root(std_string)]
    label: String,
    hit: Hit,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    track: Track,
    hits: Vec<Hit>,
    pt: Vec<f32>,
}

fn hit(i: i32, j: i32) -> Hit {
    let x = f32::from(i16::try_from(i % 1000).expect("small"));
    let y = f32::from(i16::try_from(j).expect("small"));
    Hit {
        object: Object {
            unique_id: u32::try_from(i + j).expect("positive"),
            ..Object::default()
        },
        id: 10 * i + j,
        e: [x, 0.5 * y, x - y],
    }
}

fn event(i: i32) -> Event {
    let k = f64::from(i);
    Event {
        run: 7 * i,
        track: Track {
            pt: 0.25 * f32::from(i16::try_from(i % 1000).expect("small")),
            charge: if i % 2 == 0 { 1 } else { -1 },
            good: i % 3 == 0,
            mask: 0xFF_FFFF_FFFF << (i % 8),
            p: [k, 0.5 + k, -k],
            ids: (0..i % 4).map(|j| 7 * j + i).collect(),
            weights: (0..i % 3).map(|j| 0.125 * f64::from(j)).collect(),
            label: format!("track {i}"),
            hit: hit(i, 99),
        },
        hits: (0..i % 5).map(|j| hit(i, j)).collect(),
        pt: (0..i % 2).map(|_| 1.5).collect(),
    }
}

fn events(range: std::ops::Range<i32>) -> Vec<Event> {
    range.map(event).collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-records-{tag}-{}", std::process::id()));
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
fn objects_and_collections_of_objects_round_trip() {
    let dir = Dir::new("round");
    let path = dir.0.join("records.root");
    let written = events(0..700);
    // Small clusters and pages: offsets start again in each cluster.
    let options = RNTupleOptions::new().cluster_bytes(20_000).page_bytes(512);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f.rntuple::<Event>("events", options).expect("write");
    nt.extend(&written).expect("write");
    assert_eq!(nt.len(), 700);
    nt.finish().expect("write");
    f.finish().expect("write");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let nt = file.rntuple("events").expect("rntuple");
    assert_eq!(nt.len(), 700);
    assert!(nt.clusters().len() > 3, "{} clusters", nt.clusters().len());
    assert_eq!(rows(&file), written);

    // The fields ROOT would make of these classes.
    let types: Vec<(String, String)> = nt
        .fields()
        .iter()
        .map(|f| (f.name().to_owned(), f.type_name().to_owned()))
        .collect();
    assert_eq!(
        types,
        [
            ("run", "std::int32_t"),
            ("track", "Track"),
            ("hits", "std::vector<Hit>"),
            ("pt", "std::vector<float>"),
        ]
        .map(|(name, ty)| (name.to_owned(), ty.to_owned()))
    );
    let track = nt.find_field("track").expect("track");
    let members: Vec<(String, String)> = track
        .fields()
        .iter()
        .map(|f| (f.name().to_owned(), f.type_name().to_owned()))
        .collect();
    assert_eq!(
        members,
        [
            ("fPt", "float"),
            ("fCharge", "std::int8_t"),
            ("fGood", "bool"),
            ("fMask", "std::uint64_t"),
            ("fP", "std::array<double,3>"),
            ("fIds", "std::vector<std::int32_t>"),
            ("fWeights", "std::vector<double>"),
            ("fLabel", "std::string"),
            ("fHit", "Hit"),
        ]
        .map(|(name, ty)| (name.to_owned(), ty.to_owned()))
    );

    // A member is a column like another.
    let pt: Vec<f32> = nt
        .column::<f32>("track.fPt")
        .expect("fPt")
        .read(..)
        .expect("read");
    assert_eq!(pt, written.iter().map(|e| e.track.pt).collect::<Vec<_>>());
    let ids = nt
        .column::<rhizoid_io::columnar::Jagged<i32>>("track.fIds")
        .expect("fIds")
        .read(100..110)
        .expect("read");
    for (got, event) in ids.iter().zip(&written[100..110]) {
        assert_eq!(got, event.track.ids.as_slice());
    }
    // A base class is the sub-field `:_0`.
    let unique: Vec<u32> = nt
        .column::<u32>("track.fHit.:_0.fUniqueID")
        .expect("fUniqueID")
        .read(..)
        .expect("read");
    assert_eq!(unique[5], 5 + 99);
    let hit_ids = nt
        .column::<rhizoid_io::columnar::Jagged<i32>>("hits._0.fId")
        .expect("hits' ids")
        .read(..)
        .expect("read");
    for (got, event) in hit_ids.iter().zip(&written) {
        let ids: Vec<i32> = event.hits.iter().map(|h| h.id).collect();
        assert_eq!(got, ids.as_slice());
    }
    // The descriptions of the classes are in the file, as for a tree.
    let infos = file.streamer_infos().expect("infos");
    for class in ["Hit", "Track"] {
        assert!(infos.iter().any(|i| i.class_name() == class), "{class}");
    }
}

/// The same rows after `Hit` changed.
mod changed {
    use rhizoid_io::Root;

    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Hit", version = 2, rename_all = "root")]
    pub(super) struct Hit {
        id: i32,
    }

    #[derive(Root, Clone, Debug, PartialEq)]
    pub(super) struct Event {
        run: i32,
        track: Hit,
        hits: Vec<Hit>,
        pt: Vec<f32>,
    }
}

#[test]
fn an_rntuple_of_records_is_extended() {
    let dir = Dir::new("extend");
    let path = dir.0.join("records.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Event>("events", RNTupleOptions::new())
        .expect("write");
    nt.extend(events(0..120)).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
    let mut nt = f
        .rntuple::<Event>(
            "events",
            RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("extend");
    nt.extend(events(120..300)).expect("extend");
    nt.finish().expect("extend");
    f.finish().expect("extend");
    assert_eq!(
        rows(&File::open(&path, ReadOptions::new()).expect("open")),
        events(0..300)
    );

    // Other members are other fields: the rows do not continue it.
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let err = f
        .rntuple::<changed::Event>(
            "events",
            RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .map(|_| ())
        .expect_err("other fields");
    f.abort().expect("abort");
    assert_eq!(err.kind(), ErrorKind::InvalidInput, "{err}");
}

/// A string is a `std::string` in an `RNTuple`, and an array behind a
/// pointer a `std::vector`, whatever a class stores them as elsewhere.
#[test]
fn strings_and_counted_arrays_have_fields_of_their_own() {
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Counted", version = 1, rename_all = "root")]
    struct Counted {
        n: i32,
        #[root(count = n)]
        pt: Vec<f32>,
        tag: String,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    struct Row {
        items: Vec<Counted>,
    }
    let dir = Dir::new("counted");
    let path = dir.0.join("counted.root");
    let item = |n: i32| Counted {
        n,
        pt: (0..n).map(|_| 0.5).collect(),
        tag: format!("tag {n}"),
    };
    let rows: Vec<Row> = (0..20)
        .map(|i| Row {
            items: (0..i % 4).map(item).collect(),
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut nt = f
        .rntuple::<Row>("a", RNTupleOptions::new())
        .expect("create");
    nt.extend(&rows).expect("create");
    nt.finish().expect("create");
    f.finish().expect("create");
    let nt = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("a")
        .expect("a");
    let name = |path: &str| nt.find_field(path).expect(path).type_name().to_owned();
    assert_eq!(name("items"), "std::vector<Counted>");
    assert_eq!(name("items._0.fPt"), "std::vector<float>");
    assert_eq!(name("items._0.fTag"), "std::string");
    let back: Vec<Row> = nt
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(back, rows);
}

/// What an `RNTuple` has no field for is refused when the writer is made,
/// naming it.
#[test]
fn members_an_rntuple_cannot_hold_are_refused() {
    #[derive(Root, Clone, Debug, PartialEq)]
    #[root(class = "Labelled", version = 1, rename_all = "root")]
    struct Labelled {
        #[root(base)]
        named: Named,
        id: i32,
    }
    #[derive(Root, Clone, Debug, PartialEq)]
    struct WithNamed {
        item: Labelled,
    }

    let dir = Dir::new("refused");
    let path = dir.0.join("refused.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let err = f
        .rntuple::<WithNamed>("c", RNTupleOptions::new())
        .map(|_| ())
        .expect_err("TNamed");
    assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
    assert!(err.to_string().contains("TNamed"), "{err}");
    f.finish().expect("create");
    // Nothing of it is in the file.
    assert_eq!(
        File::open(&path, ReadOptions::new())
            .expect("open")
            .keys()
            .count(),
        0
    );
}

/// ROOT shows the entries, with fields made from what the file says of the
/// classes (it has no dictionary for them).
#[test]
fn root_shows_the_records() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("root");
    let path = dir.0.join("records.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple::<Event>("events", RNTupleOptions::new())
        .expect("write");
    nt.extend(events(0..50)).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let script = dir.0.join("show.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleDescriptor.hxx>
void show(const char *path) {
  ROOT::RNTupleDescriptor::RCreateModelOptions options;
  options.SetEmulateUnknownTypes(true);
  auto reader = ROOT::RNTupleReader::Open(options, "events", path);
  printf("ENTRIES %llu\n", (unsigned long long)reader->GetNEntries());
  reader->Show(7);
  auto run = reader->GetView<std::int32_t>("run");
  auto pt = reader->GetView<float>("track.fPt");
  auto ids = reader->GetView<std::vector<std::int32_t>>("track.fIds");
  auto label = reader->GetView<std::string>("track.fLabel");
  auto hit = reader->GetView<std::int32_t>("track.fHit.fId");
  double sum = 0; long n = 0;
  for (auto i : reader->GetEntryRange()) { sum += run(i) + pt(i) + hit(i); n += ids(i).size() + label(i).size(); }
  printf("SUM %.6f N %ld\n", sum, n);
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
    assert!(stdout.contains("ENTRIES 50"), "{stdout}\n{stderr}");

    let all = events(0..50);
    let sum: f64 = all
        .iter()
        .map(|e| f64::from(e.run) + f64::from(e.track.pt) + f64::from(e.track.hit.id))
        .sum();
    let n: usize = all
        .iter()
        .map(|e| e.track.ids.len() + e.track.label.len())
        .sum();
    assert!(stdout.contains(&format!("SUM {sum:.6} N {n}")), "{stdout}");
    // Entry 7, as ROOT prints it.
    for shown in [
        "\"run\": 49",
        "\"fPt\": 1.75",
        "\"fCharge\": -1",
        "\"fLabel\": \"track 7\"",
        "\"fIds\": [7, 14, 21]",
        "\"fId\": 169",
    ] {
        assert!(stdout.contains(shown), "{shown} in {stdout}");
    }
}
