//! Row fields that are collections of strings, of collections, of optional
//! values or of maps, optional values and maps themselves: written to an
//! `RNTuple` as the C++ types they stand for, read back as the rows
//! written, and (with `RHIZOID_ROOT`) read by ROOT with the same values.

#![cfg(feature = "derive")]

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::{ErrorKind, File, RootObject, Row, Variant};

#[derive(RootObject, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    id: i32,
    e: [f32; 3],
}

/// `std::variant<std::vector<float>, std::optional<std::string>, Hit>`
#[derive(Variant, Clone, Debug, PartialEq)]
enum Seed {
    Points(Vec<f32>),
    Label(Option<String>),
    Hit(Hit),
}

/// What ROOT reads without a dictionary, variants apart.
#[derive(Row, Clone, Debug, PartialEq)]
struct Plain {
    run: i32,
    names: Vec<String>,
    maybe: Option<f32>,
    tag: Option<String>,
    weights: BTreeMap<String, f64>,
    lists: Vec<Vec<String>>,
    options: Vec<Option<i32>>,
    maps: Vec<BTreeMap<i32, String>>,
    grid: Option<[i16; 2]>,
    points: Vec<[f32; 2]>,
}

/// With classes, variants and maps in no order.
#[derive(Row, Clone, Debug, PartialEq)]
struct Rich {
    run: i32,
    counts: HashMap<i32, Vec<f32>>,
    hit: Option<Hit>,
    seeds: Vec<Seed>,
    by_name: BTreeMap<String, Seed>,
    nested: Option<Vec<Option<Hit>>>,
}

fn small(i: i32) -> i16 {
    i16::try_from(i % 1000).expect("small")
}

fn plain(i: i32) -> Plain {
    Plain {
        run: i,
        names: (0..i % 4).map(|k| format!("name {i}.{k}")).collect(),
        maybe: (i % 3 != 0).then(|| 0.5 * f32::from(small(i))),
        tag: (i % 5 == 0).then(|| format!("tag {i}")),
        weights: (0..i % 3)
            .map(|k| (format!("w{k}"), f64::from(i) + 0.25 * f64::from(k)))
            .collect(),
        lists: (0..i % 3)
            .map(|k| (0..k + i % 2).map(|j| format!("{i}/{k}/{j}")).collect())
            .collect(),
        options: (0..i % 5).map(|k| (k % 2 == 0).then_some(i - k)).collect(),
        maps: (0..=i % 2)
            .map(|k| (0..=k).map(|j| (j, format!("m{i}{k}{j}"))).collect())
            .collect(),
        grid: (i % 4 == 1).then(|| [small(i), -small(i)]),
        points: (0..i % 3)
            .map(|k| [f32::from(small(i)), f32::from(small(k))])
            .collect(),
    }
}

fn hit(i: i32) -> Hit {
    Hit {
        id: i,
        e: [f32::from(small(i)), 0.5, -1.0],
    }
}

fn seed(i: i32) -> Seed {
    match i % 4 {
        0 => Seed::Points((0..i % 3).map(|k| f32::from(small(i + k))).collect()),
        1 => Seed::Label(Some(format!("seed {i}"))),
        2 => Seed::Hit(hit(i)),
        _ => Seed::Label(None),
    }
}

fn rich(i: i32) -> Rich {
    Rich {
        run: i,
        counts: (0..i % 4)
            .map(|k| (k * i, (0..k).map(|j| f32::from(small(j))).collect()))
            .collect(),
        hit: (i % 2 == 0).then(|| hit(i)),
        seeds: (0..i % 5).map(|k| seed(i + k)).collect(),
        by_name: (0..i % 3)
            .map(|k| (format!("s{k}"), seed(i * 3 + k)))
            .collect(),
        nested: (i % 3 != 1).then(|| (0..i % 4).map(|k| (k != 1).then(|| hit(k))).collect()),
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-nested-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn types(file: &File, name: &str) -> Vec<(String, String)> {
    file.rntuple(name)
        .expect("rntuple")
        .fields()
        .iter()
        .map(|f| (f.name().to_owned(), f.type_name().to_owned()))
        .collect()
}

#[test]
fn nested_types_round_trip() {
    let dir = Dir::new("round");
    let path = dir.0.join("nested.root");
    let plains: Vec<Plain> = (0..600).map(plain).collect();
    let riches: Vec<Rich> = (0..600).map(rich).collect();
    // Small clusters: every offset and every variant index starts again.
    let options = || RNTupleOptions::new().cluster_bytes(10_000).page_bytes(256);
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple_with::<Plain>("plain", options())?;
        nt.extend(&plains)?;
        nt.finish()?;
        let mut nt = f.rntuple_with::<Rich>("rich", options())?;
        nt.extend(&riches)?;
        nt.finish()
    })
    .expect("write");

    let file = File::open(&path).expect("open");
    assert!(file.check().expect("check").is_ok());
    let read = |name: &str| file.rntuple(name).expect("rntuple");
    assert!(read("plain").clusters().len() > 3 && read("rich").clusters().len() > 3);
    let back: Vec<Plain> = read("plain")
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(back, plains);
    let back: Vec<Rich> = read("rich")
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(back, riches);
    // Arrays in a collection, read as a column across clusters: their
    // offsets count arrays, where their column counts numbers.
    let points = read("plain")
        .field::<rhizoid_io::Value>("points")
        .expect("points")
        .read(..)
        .expect("read");
    for (got, row) in points.iter().zip(&plains) {
        let want: Vec<Vec<f32>> = row.points.iter().map(|p| p.to_vec()).collect();
        let got: Vec<Vec<f32>> = match got {
            rhizoid_io::Value::List(items) => items
                .iter()
                .map(|item| match item {
                    rhizoid_io::Value::Array(rhizoid_io::Array::F32(v)) => v.clone(),
                    other => vec![f32::NAN; usize::from(other.as_object().is_none())],
                })
                .collect(),
            _ => vec![vec![f32::NAN]],
        };
        assert_eq!(got, want, "entry {}", row.run);
    }
    // A part of it, from the middle of a cluster.
    let some: Vec<Rich> = read("rich")
        .reader()
        .selection(217..401)
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(some, riches[217..401]);

    let named = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, ty)| ((*name).to_owned(), (*ty).to_owned()))
            .collect()
    };
    assert_eq!(
        types(&file, "plain"),
        named(&[
            ("run", "std::int32_t"),
            ("names", "std::vector<std::string>"),
            ("maybe", "std::optional<float>"),
            ("tag", "std::optional<std::string>"),
            ("weights", "std::map<std::string,double>"),
            ("lists", "std::vector<std::vector<std::string>>"),
            ("options", "std::vector<std::optional<std::int32_t>>"),
            ("maps", "std::vector<std::map<std::int32_t,std::string>>"),
            ("grid", "std::optional<std::array<std::int16_t,2>>"),
            ("points", "std::vector<std::array<float,2>>"),
        ])
    );
    assert_eq!(
        types(&file, "rich"),
        named(&[
            ("run", "std::int32_t"),
            (
                "counts",
                "std::unordered_map<std::int32_t,std::vector<float>>"
            ),
            ("hit", "std::optional<Hit>"),
            (
                "seeds",
                "std::vector<std::variant<std::vector<float>,std::optional<std::string>,Hit>>"
            ),
            (
                "by_name",
                "std::map<std::string,std::variant<std::vector<float>,std::optional<std::string>,Hit>>"
            ),
            ("nested", "std::optional<std::vector<std::optional<Hit>>>"),
        ])
    );
}

#[test]
fn nested_types_are_extended_and_refused_by_trees() {
    let dir = Dir::new("extend");
    let path = dir.0.join("nested.root");
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple::<Rich>("rich")?;
        nt.extend(&(0..90).map(rich).collect::<Vec<_>>())?;
        nt.finish()?;
        let err = f.tree::<Plain>("tree").map(|_| ()).expect_err("a tree");
        assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
        assert!(err.to_string().contains("names"), "{err}");
        Ok::<_, rhizoid_io::Error>(())
    })
    .expect("write");
    rhizoid_io::update(&path, |f| {
        let mut nt = f.rntuple::<Rich>("rich")?;
        nt.extend(&(90..260).map(rich).collect::<Vec<_>>())?;
        nt.finish()
    })
    .expect("extend");
    let back: Vec<Rich> = File::open(&path)
        .expect("open")
        .rntuple("rich")
        .expect("rntuple")
        .rows()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(back, (0..260).map(rich).collect::<Vec<_>>());
}

/// Row `i`, as the macro of [`root_reads_the_nested_types`] prints it.
fn shown(i: usize, row: &Plain) -> String {
    use std::fmt::Write as _;
    let mut line = format!("ROW {i} names");
    for name in &row.names {
        let _ = write!(line, " [{name}]");
    }
    let _ = write!(
        line,
        " maybe {}",
        row.maybe.map_or("-".to_owned(), |x| x.to_string())
    );
    let _ = write!(
        line,
        " tag {}",
        row.tag
            .as_ref()
            .map_or("-".to_owned(), |t| format!("[{t}]"))
    );
    line.push_str(" weights");
    for (key, value) in &row.weights {
        let _ = write!(line, " {key}={value}");
    }
    line.push_str(" lists");
    for list in &row.lists {
        line.push_str(" (");
        for s in list {
            let _ = write!(line, "[{s}]");
        }
        line.push(')');
    }
    line.push_str(" options");
    for option in &row.options {
        let _ = write!(
            line,
            " {}",
            option.map_or("-".to_owned(), |x| x.to_string())
        );
    }
    line.push_str(" maps");
    for map in &row.maps {
        line.push_str(" {");
        for (key, value) in map {
            let _ = write!(line, "{key}:{value},");
        }
        line.push('}');
    }
    let _ = write!(
        line,
        " grid {}",
        row.grid
            .map_or("-".to_owned(), |g| format!("{} {}", g[0], g[1]))
    );
    line.push_str(" points");
    for point in &row.points {
        let _ = write!(line, " {}/{}", point[0], point[1]);
    }
    line.push('\n');
    line
}

/// ROOT reads every field through a view of its C++ type.
#[test]
fn root_reads_the_nested_types() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("root");
    let path = dir.0.join("nested.root");
    let rows: Vec<Plain> = (0..80).map(plain).collect();
    rhizoid_io::create(&path, |f| {
        let mut nt = f.rntuple::<Plain>("plain")?;
        nt.extend(&rows)?;
        nt.finish()
    })
    .expect("write");
    let script = dir.0.join("read.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <array>
#include <map>
#include <optional>
#include <string>
#include <vector>
void read(const char *path) {
  // ROOT reads a map through its collection proxy, which needs the map's
  // dictionary; the other types need none.
  gInterpreter->GenerateDictionary("std::map<std::string,double>;std::map<int,std::string>", "map;string");
  auto reader = ROOT::RNTupleReader::Open("plain", path);
  printf("ENTRIES %llu\n", (unsigned long long)reader->GetNEntries());
  auto names = reader->GetView<std::vector<std::string>>("names");
  auto maybe = reader->GetView<std::optional<float>>("maybe");
  auto tag = reader->GetView<std::optional<std::string>>("tag");
  auto weights = reader->GetView<std::map<std::string, double>>("weights");
  auto lists = reader->GetView<std::vector<std::vector<std::string>>>("lists");
  auto options = reader->GetView<std::vector<std::optional<std::int32_t>>>("options");
  auto maps = reader->GetView<std::vector<std::map<std::int32_t, std::string>>>("maps");
  auto grid = reader->GetView<std::optional<std::array<std::int16_t, 2>>>("grid");
  auto points = reader->GetView<std::vector<std::array<float, 2>>>("points");
  for (auto i : reader->GetEntryRange()) {
    printf("ROW %llu names", (unsigned long long)i);
    for (auto &n : names(i)) printf(" [%s]", n.c_str());
    printf(" maybe"); if (maybe(i)) printf(" %g", *maybe(i)); else printf(" -");
    printf(" tag"); if (tag(i)) printf(" [%s]", tag(i)->c_str()); else printf(" -");
    printf(" weights"); for (auto &[k, v] : weights(i)) printf(" %s=%g", k.c_str(), v);
    printf(" lists"); for (auto &l : lists(i)) { printf(" ("); for (auto &s : l) printf("[%s]", s.c_str()); printf(")"); }
    printf(" options"); for (auto &o : options(i)) { if (o) printf(" %d", *o); else printf(" -"); }
    printf(" maps"); for (auto &m : maps(i)) { printf(" {"); for (auto &[k, v] : m) printf("%d:%s,", k, v.c_str()); printf("}"); }
    printf(" grid"); if (grid(i)) printf(" %d %d", (*grid(i))[0], (*grid(i))[1]); else printf(" -");
    printf(" points"); for (auto &p : points(i)) printf(" %g/%g", p[0], p[1]);
    printf("\n");
  }
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        // The dictionaries are built where the macro is.
        .current_dir(&dir.0)
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(!stderr.contains("Error in <"), "{stderr}");
    assert!(stdout.contains("ENTRIES 80"), "{stdout}\n{stderr}");
    for (i, row) in rows.iter().enumerate() {
        let line = shown(i, row);
        assert!(stdout.contains(&line), "{line} in\n{stdout}");
    }
}
