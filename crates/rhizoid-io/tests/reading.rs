//! Finding and choosing what to read: patterns, several typed columns at
//! once, messages that help, what trees and `RNTuple`s print, and paths
//! inside the collections of an `RNTuple`.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Batch;
use rhizoid_io::columnar::Scalars;
use rhizoid_io::columnar::{Column, Jagged};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    Error, ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, Value, WriteOptions,
    split_target,
};

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Cell")]
struct Cell {
    e: f32,
    #[root(std_string)]
    layer: String,
    times: Vec<f64>,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit")]
struct Hit {
    id: i32,
    cells: Vec<Cell>,
    xy: [f32; 2],
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Nested {
    run: i32,
    hits: Vec<Hit>,
    pair: [Pair; 2],
    maybe: Option<Pair>,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Pair")]
struct Pair {
    n: i32,
    s: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Flat {
    run: i32,
    met: f32,
    #[root(rename = "Muon_pt", count = "nMuon")]
    pt: Vec<f32>,
    #[root(rename = "Muon_eta", count = "nMuon")]
    eta: Vec<f32>,
    name: String,
}

struct Files {
    dir: PathBuf,
    file: File,
    rows: Vec<Nested>,
}

impl Drop for Files {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn nested(i: u8) -> Nested {
    let pair = |n: u8| Pair {
        n: i32::from(n),
        s: format!("p{n}"),
    };
    let cell = |k: u8| Cell {
        e: 0.5 * f32::from(k),
        layer: format!("l{k}"),
        times: vec![f64::from(i); usize::from(k)],
    };
    Nested {
        run: i32::from(i),
        hits: (0..i % 3)
            .map(|h| Hit {
                id: i32::from(10 * i + h),
                cells: (0..=h).map(cell).collect(),
                xy: [f32::from(h), 0.25],
            })
            .collect(),
        pair: [pair(i), pair(i + 100)],
        maybe: i.is_multiple_of(2).then(|| pair(i)),
    }
}

fn files(tag: &str) -> Files {
    let dir = std::env::temp_dir().join(format!("rhizoid-reading-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("f.root");
    let rows: Vec<Nested> = (0..20).map(nested).collect();
    let flat: Vec<Flat> = (0..4u8)
        .map(|i| Flat {
            run: i32::from(i),
            met: 0.5,
            pt: vec![1.5; usize::from(i)],
            eta: vec![2.5; usize::from(i)],
            name: format!("n{i}"),
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    // Several clusters: offsets start again in each.
    let options = RNTupleOptions::new().cluster_bytes(600);
    let mut nt = f.rntuple::<Nested>("nested", options).expect("write");
    nt.extend(&rows).expect("write");
    nt.finish().expect("write");
    let mut t = f.tree::<Flat>("t", TreeOptions::new()).expect("write");
    t.extend(&flat).expect("write");
    t.finish().expect("write");
    let mut nt = f
        .rntuple::<Flat>("flat", RNTupleOptions::new())
        .expect("write");
    nt.extend(&flat).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    Files { dir, file, rows }
}

fn message<T>(result: rhizoid_io::Result<T>) -> (ErrorKind, String) {
    let e: Error = result.err().expect("an error");
    (e.kind(), e.to_string())
}

#[test]
fn names_are_chosen_by_patterns() {
    let f = files("patterns");
    let tree = f.file.tree("t").expect("tree");
    let columns = |names: &[&str]| {
        let reader = tree.reader().projection(names).build().expect("reader");
        reader.columns().to_vec()
    };
    assert_eq!(columns(&["Muon_*"]), ["Muon_pt", "Muon_eta"]);
    assert_eq!(columns(&["run", "*_e?a", "run"]), ["run", "Muon_eta"]);
    assert_eq!(columns(&["m*"]), ["met"]);
    let none = tree.reader().projection(["Jet_*"]).build();
    let (kind, text) = message(none);
    assert_eq!(kind, ErrorKind::NotFound);
    assert!(text.contains("`Jet_*`"), "{text}");
    let nt = f.file.rntuple("flat").expect("rntuple");
    let reader = nt.reader().projection("Muon_*").build().expect("reader");
    assert_eq!(reader.columns(), ["Muon_pt", "Muon_eta"]);
}

#[test]
fn several_columns_are_read_at_once() {
    let f = files("columns");
    let tree = f.file.tree("t").expect("tree");
    let (run, pt, name) = tree
        .read_columns::<(i64, Jagged<f32>, String)>(["run", "Muon_pt", "name"], 1..3)
        .expect("read");
    assert_eq!((run, name), (vec![1, 2], vec!["n1".into(), "n2".into()]));
    assert_eq!(pt.values(), [1.5; 3]);
    let nt = f.file.rntuple("flat").expect("rntuple");
    let (met,) = nt.read_columns::<(f32,)>(["met"], ..).expect("read");
    assert_eq!(met, [0.5; 4]);
    let nested = f.file.rntuple("nested").expect("rntuple");
    let (values, run) = nested
        .read_columns::<(Value, i32)>(["hits", "run"], 1..2)
        .expect("read");
    assert_eq!(values[0].as_list().map(<[_]>::len), Some(1));
    assert_eq!(run, [1]);
    // Nothing is read if one is of another type.
    let before = tree.read_stats();
    let (kind, text) = message(tree.read_columns::<(i32, i32)>(["run", "met"], ..));
    assert_eq!(kind, ErrorKind::TypeMismatch);
    assert!(
        text.contains("holds f32, not i32 (in column `met`, in key `t`)"),
        "{text}"
    );
    assert_eq!(tree.read_stats(), before);
}

#[test]
fn batches_give_their_columns_away() {
    let f = files("take");
    let tree = f.file.tree("t").expect("tree");
    let batch = || tree.reader().build().expect("reader").next();
    let mut batch: Batch = batch().expect("a batch").expect("read");
    assert_eq!(batch.get::<f32>("met").expect("met"), [0.5; 4]);
    assert_eq!(batch.take::<f64>("met").expect("met"), [0.5; 4]);
    let (kind, _) = message(batch.take::<f32>("met"));
    assert_eq!(kind, ErrorKind::NotFound);
    // What it holds, and what was asked for.
    for (text, wanted) in [
        (
            message(batch.get::<u8>("run")).1,
            "holds i32, not u8 (in column `run`)",
        ),
        (
            message(batch.get::<i32>("Muon_pt")).1,
            "holds Jagged<f32>, not i32 (in column `Muon_pt`)",
        ),
        (
            message(batch.get::<Jagged<i32>>("Muon_pt")).1,
            "holds Jagged<f32>, not Jagged<i32>",
        ),
        (
            message(batch.get::<[f32; 2]>("name")).1,
            "holds String, not [f32; 2] (in column `name`)",
        ),
        (
            message(batch.get::<String>("run")).1,
            "holds i32, not String (in column `run`)",
        ),
    ] {
        assert!(text.contains(wanted), "{text}");
    }
    let (kind, text) = message(batch.get::<f32>("Muon_eat"));
    assert_eq!(kind, ErrorKind::NotFound);
    assert!(text.contains("did you mean `Muon_eta`?"), "{text}");
}

#[test]
fn missing_names_are_told_with_those_there_are() {
    #[derive(Root)]
    struct Wrong {
        mett: f32,
    }
    let f = files("missing");
    let tree = f.file.tree("t").expect("tree");
    let nt = f.file.rntuple("nested").expect("rntuple");
    for (text, wanted) in [
        (message(tree.column::<f32>("Met")).1, "did you mean `met`?"),
        (message(tree.rows::<Wrong>()).1, "did you mean `met`?"),
        (message(tree.read("jets", ..)).1, "there is `run`, `met`, "),
        (message(f.file.tree("T")).1, "did you mean `t`?"),
        (
            message(f.file.get_dyn("nothing")).1,
            "there is `nested`, `t`, `flat`",
        ),
        (
            message(nt.column::<i32>("hits._0.idd")).1,
            "did you mean `id`? (inside `hits._0`)",
        ),
        (message(nt.read("rum", ..)).1, "did you mean `run`?"),
    ] {
        assert!(text.contains(wanted), "{text}");
    }
    let absent = f.dir.join("absent.root");
    let (kind, text) = message(File::open(&absent, ReadOptions::new()));
    assert_eq!(kind, ErrorKind::NotFound);
    assert!(text.contains("absent.root"), "{text}");
    let within = format!("{}:t", f.dir.join("f.root").display());
    let (kind, text) = message(File::open(&within, ReadOptions::new()));
    assert_eq!(kind, ErrorKind::NotFound);
    assert!(text.contains("`t`"), "{text}");
    let (_, text) = message(FileWriter::create(
        f.dir.join("no/dir.root"),
        WriteOptions::new(),
    ));
    assert!(text.contains("dir.root"), "{text}");
    let (_, text) = message(FileWriter::update(&absent, UpdateOptions::new()));
    assert!(text.contains("absent.root"), "{text}");
}

#[test]
fn targets_name_a_file_and_what_is_in_it() {
    for (target, file, path) in [
        ("f.root", "f.root", ""),
        ("f.root:a/b", "f.root", "a/b"),
        (r"C:\d\f.root", r"C:\d\f.root", ""),
        (r"C:\d\f.root:t", r"C:\d\f.root", "t"),
        ("https://h.org:8080/f.root", "https://h.org:8080/f.root", ""),
        (
            "https://h.org:8080/f.root:t",
            "https://h.org:8080/f.root",
            "t",
        ),
        ("https://h.org", "https://h.org", ""),
        ("", "", ""),
        (":", "", ""),
        ("é:t", "é", "t"),
    ] {
        assert_eq!(split_target(target), (file, path), "{target}");
    }
}

#[test]
fn trees_and_rntuples_print_what_they_hold() {
    let f = files("print");
    let tree = f.file.tree("t").expect("tree");
    assert_eq!(
        tree.to_string(),
        "t: 4 entries\n  run       i32\n  met       f32\n  nMuon     i32\n  \
         Muon_pt   Jagged<f32>\n  Muon_eta  Jagged<f32>\n  name      String"
    );
    let met = tree.find_branch("met").expect("met");
    assert_eq!(met.to_string(), "met: f32");
    assert!(!format!("{met:?}").contains("baskets"));
    let nt = f.file.rntuple("flat").expect("rntuple").to_string();
    assert!(nt.starts_with("flat: 4 entries\n  run       i32\n"), "{nt}");
    let nested = f.file.rntuple("nested").expect("rntuple");
    assert!(nested.to_string().contains("\n      id"), "{nested}");
    let run = nested.find_field("run").expect("run");
    assert_eq!(run.to_string(), "run: i32");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_user_tree.root");
    let split = File::open(data, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
    let event = split.find_branch("event.").expect("event.").to_string();
    assert_eq!(event, "event.: Value (UserEvent), or its 16 sub-branches");
    let base = split
        .find_branch("event.TNamed")
        .expect("event.TNamed")
        .to_string();
    assert_eq!(base, "event.TNamed: Value, or its 3 sub-branches");
}

/// Any field inside collections reads as lists of its values.
#[test]
fn paths_reach_inside_collections() {
    #[derive(Root, Debug)]
    struct Members {
        #[root(rename = "hits._0.cells._0.layer")]
        layers: Vec<Vec<String>>,
        #[root(rename = "hits._0.cells._0.times")]
        times: Vec<Vec<Vec<f64>>>,
        #[root(rename = "hits._0.cells._0.e")]
        e: Vec<Vec<f64>>,
        #[root(rename = "hits._0.cells._0")]
        cells: Vec<Vec<Cell>>,
        #[root(rename = "hits._0.xy")]
        xy: Vec<[f32; 2]>,
        #[root(rename = "pair._0.n")]
        n: [i32; 2],
        #[root(rename = "pair._0.s")]
        s: [String; 2],
        #[root(rename = "maybe._0.s")]
        maybe: Option<String>,
    }
    let f = files("paths");
    let nt = f.file.rntuple("nested").expect("rntuple");
    assert!(nt.clusters().len() > 2, "{}", nt.clusters().len());
    let hits = |i: usize| &f.rows[i].hits;
    let ids = nt.column::<Jagged<i32>>("hits._0.id").expect("ids");
    let ids = ids.read(..).expect("read");
    for i in 0..20 {
        let wanted: Vec<i32> = hits(i).iter().map(|h| h.id).collect();
        assert_eq!(ids.get(i), Some(&wanted[..]));
    }
    // In rows, as any list is: strings, two collections deep.
    for selection in [0..20, 7..15, 19..20] {
        let rows = nt.reader().selection(selection.clone()).rows::<Members>();
        for (i, row) in selection.zip(rows.expect("rows")) {
            let row = row.expect("a row");
            let wanted = &f.rows[usize::try_from(i).expect("small")];
            let each = |of: &dyn Fn(&Cell) -> String| -> Vec<Vec<String>> {
                let cells = |h: &Hit| h.cells.iter().map(of).collect();
                wanted.hits.iter().map(cells).collect()
            };
            assert_eq!(row.layers, each(&|c| c.layer.clone()), "entry {i}");
            let cells: Vec<Vec<Cell>> = wanted.hits.iter().map(|h| h.cells.clone()).collect();
            assert_eq!(row.cells, cells);
            for (h, hit) in cells.iter().enumerate() {
                for (c, cell) in hit.iter().enumerate() {
                    assert_eq!(row.times[h][c], cell.times);
                    assert_eq!(row.e[h][c], f64::from(cell.e));
                }
            }
            let xy: Vec<[f32; 2]> = wanted.hits.iter().map(|h| h.xy).collect();
            assert_eq!(row.xy, xy);
            assert_eq!(row.n, [wanted.pair[0].n, wanted.pair[1].n]);
            assert_eq!(row.s, [wanted.pair[0].s.clone(), wanted.pair[1].s.clone()]);
            assert_eq!(row.maybe, wanted.maybe.as_ref().map(|p| p.s.clone()));
        }
    }
    // As columns, and as values.
    let column = nt.read("hits._0.cells._0.e", 1..3).expect("read");
    let Column::List { offsets, items } = column else {
        unreachable!("lists");
    };
    assert_eq!(offsets, [0, 1, 3]);
    let wanted = Column::Jagged {
        offsets: vec![0, 1, 2, 4],
        values: Scalars::F32(vec![0.0, 0.0, 0.0, 0.5]),
    };
    assert_eq!(*items, wanted);
    let values = nt.column::<Value>("hits._0.cells").expect("values");
    let one = values.read(1..2).expect("read");
    assert_eq!(one[0].as_list().map(<[_]>::len), Some(1));
    let n = nt
        .column::<[i32; 2]>("pair._0.n")
        .expect("array")
        .read(3..4);
    assert_eq!(n.expect("read"), [[3, 103]]);
}
