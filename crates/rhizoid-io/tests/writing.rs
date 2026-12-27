//! Writing what one has: columns in one line, rows by value, paths, trees
//! that are there already, branches added to them, compression of their
//! own, and labelled axes. With `RHIZOID_ROOT`, ROOT reads them.

#![cfg(feature = "derive")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rhizoid_io::IfExists;
use rhizoid_io::columnar::Scalars;
use rhizoid_io::columnar::{Column, FieldType, JaggedVec, Scalar};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::tree::{TreeOptions, TreeWriter};
use rhizoid_io::{Compression, DynObject, ErrorKind, File, FileWriter, Root, Value, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    #[root(count = "n")]
    pt: Vec<f32>,
    name: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit")]
struct Hit {
    id: i32,
    e: [f32; 2],
}

#[derive(Root, Debug, PartialEq)]
struct Row {
    names: String,
    hits: Vec<Hit>,
}

fn event(i: i32) -> Event {
    Event {
        run: i,
        pt: (0..i % 3)
            .map(|k| 0.5 * f32::from(i16::try_from(k).expect("small")))
            .collect(),
        name: format!("e{i}"),
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rhizoid-writing-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// What ROOT prints of the file at `path`, if there is a ROOT; it must not
/// warn.
fn root(path: &Path, body: &str) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!("{{ TFile f(\"{}\"); {body} }}", path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    for line in stderr.lines().filter(|l| !l.contains("no dictionary")) {
        assert!(
            !line.contains("Error") && !line.contains("Warning"),
            "{stderr}"
        );
    }
    Some(String::from_utf8_lossy(&run.stdout).into_owned())
}

fn kind<T>(r: rhizoid_io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

#[test]
fn columns_are_made_of_what_one_has() {
    let numbers = Column::from(vec![1_i32, 2]);
    assert_eq!(numbers, Column::Values(Scalars::I32(vec![1, 2])));
    let jagged = Column::from(vec![vec![0.5_f32], vec![]]);
    let wanted = Column::Jagged {
        offsets: vec![0, 1, 1],
        values: Scalars::F32(vec![0.5]),
    };
    assert_eq!(jagged, wanted);
    let same = JaggedVec::<f32>::default();
    assert_eq!(Column::from(same).len(), 0);
    assert_eq!(
        Column::from(vec!["a".to_owned()]),
        Column::Strings(["a"].into())
    );
    assert_eq!(Column::from(vec![[1_u8, 2]; 3]).len(), 3);
    let hits = Column::from(vec![Hit { id: 1, e: [0.5; 2] }]);

    let of = |c: &Column| FieldType::try_from(c).expect("a type");
    assert_eq!(of(&numbers), FieldType::of::<i32>());
    assert_eq!(of(&jagged), FieldType::of::<Vec<f32>>());
    assert_eq!(of(&hits), FieldType::of::<Hit>());
    let pairs = Column::from(vec![(1_i32, "a".to_owned())]);
    assert_eq!(of(&pairs), FieldType::of::<(i32, String)>());
    let lists = Column::from(vec![vec!["a".to_owned()], vec![]]);
    assert_eq!(of(&lists), FieldType::of::<Vec<String>>());
    assert_eq!(FieldType::of::<bool>(), FieldType::Scalar(Scalar::Bool));
    let values = Column::Objects(vec![Value::Null]);
    assert_eq!(
        FieldType::try_from(&values).expect_err("values").kind(),
        ErrorKind::Unsupported
    );
}

#[test]
fn trees_and_rntuples_are_written_of_columns() {
    let dir = Dir::new("columns");
    let path = dir.path("f.root");
    let x = vec![0.5_f32, 1.5, 2.5];
    let pt = vec![vec![1.0_f64], vec![], vec![2.0, 3.0]];
    let names: Vec<String> = ["a", "", "ccc"].map(str::to_owned).to_vec();
    let hits = vec![vec![Hit { id: 1, e: [0.5; 2] }], vec![], vec![]];
    let columns = || {
        [
            ("x", Column::from(x.clone())),
            ("pt", pt.clone().into()),
            ("names", names.clone().into()),
            ("hits", hits.clone().into()),
        ]
    };
    let f = FileWriter::create(&path).expect("write");
    f.put_tree("t", columns(), TreeOptions::new())
        .expect("write");
    f.mkdir("d")
        .expect("write")
        .put_rntuple("nt", columns(), RNTupleOptions::new())
        .expect("write");
    f.finish().expect("write");
    let file = File::open(&path).expect("open");
    let tree = file.tree("t").expect("tree");
    assert_eq!(
        tree.column::<f32>("x").expect("x").read(..).expect("read"),
        x
    );
    let read = tree.column::<Vec<f64>>("pt").expect("pt").read(..);
    assert_eq!(read.expect("read").values(), [1.0, 2.0, 3.0]);
    let rows: Vec<Row> = tree
        .rows()
        .expect("rows")
        .map(|r| r.expect("a row"))
        .collect();
    let nt = file.rntuple("d/nt").expect("rntuple");
    let same: Vec<Row> = nt
        .rows()
        .expect("rows")
        .map(|r| r.expect("a row"))
        .collect();
    assert_eq!(rows, same);
    assert_eq!(rows[0].hits, hits[0]);
    assert_eq!(rows[2].names, "ccc");
    // Columns of different lengths, and of values.
    let f = FileWriter::create(dir.path("bad.root")).expect("write");
    let uneven = [
        ("a", Column::from(vec![1])),
        ("b", Column::from(vec![1, 2])),
    ];
    assert_eq!(
        kind(f.put_tree("t", uneven, TreeOptions::new())),
        ErrorKind::InvalidInput
    );
    let values = [("v", Column::Objects(vec![Value::Null]))];
    assert_eq!(
        kind(f.put_rntuple("t", values, RNTupleOptions::new())),
        ErrorKind::Unsupported
    );
    f.finish().expect("write");
    if let Some(out) = root(
        &path,
        "auto t = (TTree*)f.Get(\"t\"); printf(\"sum %g\\n\", (t->Draw(\"x\", \"\", \"goff\"), t->GetV1()[0] + t->GetV1()[2]));",
    ) {
        assert!(out.contains("sum 3"), "{out}");
    }
}

#[test]
fn rows_are_filled_by_value_or_by_reference() {
    let dir = Dir::new("fill");
    let path = dir.path("f.root");
    let events: Vec<Event> = (0..6).map(event).collect();
    let f = FileWriter::create(&path).expect("write");
    let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("write");
    t.fill(&events[0]).expect("write");
    t.fill(event(1)).expect("write");
    t.extend(&events[2..4]).expect("write");
    t.extend(events[4..].to_vec()).expect("write");
    t.finish().expect("write");
    let mut nt = f
        .rntuple::<Event>("nt", RNTupleOptions::new())
        .expect("write");
    nt.fill(event(0)).expect("write");
    nt.fill(&events[1]).expect("write");
    nt.extend(events[2..].to_vec()).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let file = File::open(&path).expect("open");
    let read: Vec<Event> = file
        .tree("t")
        .expect("t")
        .rows()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, events);
    let read: Vec<Event> = file
        .rntuple("nt")
        .expect("nt")
        .rows()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, events);
}

#[test]
fn paths_make_their_directories() {
    let dir = Dir::new("paths");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path).expect("write");
    f.put("a/b/n", &Named::new("n", "deep")).expect("write");
    f.put("/top", &Named::new("top", "top")).expect("write");
    let mut t = f.tree::<Event>("a/t", TreeOptions::new()).expect("write");
    t.fill(event(1)).expect("write");
    t.finish().expect("write");
    f.put_rntuple(
        "a/b/nt",
        [("x", Column::from(vec![1]))],
        RNTupleOptions::new(),
    )
    .expect("write");
    for bad in ["a/", "/", "", "a//", "x;1", "top/n"] {
        assert!(f.put(bad, &Named::new("n", "")).is_err(), "{bad}");
    }
    f.finish().expect("write");
    let file = File::open(&path).expect("open");
    for (name, title) in [("a/b/n", "deep"), ("top", "top")] {
        assert_eq!(file.get::<Named>(name).expect(name).title(), title);
    }
    assert_eq!(file.tree("a/t").expect("tree").len(), 1);
    assert_eq!(file.rntuple("a/b/nt").expect("rntuple").len(), 1);
}

#[test]
fn what_is_there_is_not_extended_unless_asked() {
    let dir = Dir::new("exists");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path).expect("write");
    let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("write");
    t.fill(event(0)).expect("write");
    t.finish().expect("write");
    assert_eq!(
        kind(f.tree::<Event>("t", TreeOptions::new())),
        ErrorKind::AlreadyExists
    );
    let mut nt = f
        .rntuple::<Event>("nt", RNTupleOptions::new())
        .expect("write");
    nt.fill(event(0)).expect("write");
    nt.finish().expect("write");
    assert_eq!(
        kind(f.rntuple::<Event>("nt", RNTupleOptions::new())),
        ErrorKind::AlreadyExists
    );
    f.put("n", &Named::new("n", "")).expect("write");
    f.finish().expect("write");
    let extend = || TreeOptions::new().if_exists(IfExists::Extend);
    let f = FileWriter::update(&path).expect("update");
    let e = f.tree::<Event>("t", TreeOptions::new()).expect_err("there");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert!(e.to_string().contains("if_exists"), "{e}");
    assert_eq!(
        kind(f.rntuple::<Event>("nt", RNTupleOptions::new())),
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        kind(f.put_tree("t", [("x", vec![1].into())], TreeOptions::new())),
        ErrorKind::AlreadyExists
    );
    // Something else of that name.
    assert_eq!(
        kind(f.tree::<Event>("n", extend())),
        ErrorKind::AlreadyExists
    );
    let mut t = f.tree::<Event>("t", extend()).expect("update");
    t.fill(event(1)).expect("update");
    t.finish().expect("update");
    let add = RNTupleOptions::new().if_exists(IfExists::AddBranches);
    assert_eq!(kind(f.rntuple::<Event>("nt", add)), ErrorKind::Unsupported);
    let more = RNTupleOptions::new().if_exists(IfExists::Extend);
    let mut nt = f.rntuple::<Event>("nt", more).expect("update");
    nt.fill(event(1)).expect("update");
    nt.finish().expect("update");
    // One that is not there is made.
    let mut t = f.tree::<Event>("new", extend()).expect("update");
    t.fill(event(2)).expect("update");
    t.finish().expect("update");
    f.finish().expect("update");
    let file = File::open(&path).expect("open");
    let len = |name: &str| file.tree(name).expect(name).len();
    assert_eq!((len("t"), len("new")), (2, 1));
    assert_eq!(file.rntuple("nt").expect("nt").len(), 2);
}

#[derive(Root, Clone, Debug, PartialEq)]
struct More {
    weight: f64,
    #[root(count = "m")]
    jets: Vec<f32>,
    hits: Vec<Hit>,
    tag: String,
}

fn more(i: i32) -> More {
    More {
        weight: 0.25 * f64::from(i),
        jets: vec![1.5; usize::try_from(i % 2).expect("small")],
        hits: (0..i % 3).map(|id| Hit { id, e: [0.5, 1.5] }).collect(),
        tag: format!("t{i}"),
    }
}

#[test]
fn branches_are_added_to_trees() {
    let dir = Dir::new("add");
    let path = dir.path("f.root");
    let events: Vec<Event> = (0..50).map(event).collect();
    let f = FileWriter::create(&path).expect("write");
    let mut t = f
        .tree::<Event>("t", TreeOptions::new().cluster_entries(7).title("kept"))
        .expect("write");
    t.extend(&events).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let add = || {
        TreeOptions::new()
            .if_exists(IfExists::AddBranches)
            .cluster_entries(20)
    };
    let mores: Vec<More> = (0..50).map(more).collect();
    let f = FileWriter::update(&path).expect("add");
    let mut t = f.tree::<More>("t", add()).expect("add");
    t.extend(&mores).expect("add");
    t.finish().expect("add");
    f.finish().expect("add");
    let check = |path: &Path| {
        let file = File::open(path).expect("open");
        assert!(file.check().expect("check").is_ok());
        let tree = file.tree("t").expect("tree");
        assert_eq!((tree.len(), tree.title()), (50, "kept"));
        let read: Vec<Event> = tree
            .rows()
            .expect("rows")
            .map(|r| r.expect("a row"))
            .collect();
        assert_eq!(read, events);
        let read: Vec<More> = tree
            .rows()
            .expect("rows")
            .map(|r| r.expect("a row"))
            .collect();
        assert_eq!(read, mores);
        assert_eq!(file.keys().filter(|k| k.name() == "t").count(), 1);
    };
    check(&path);
    // Refused: too few entries, a name that is there, no tree to add to.
    let before = std::fs::read(&path).expect("bytes");
    let f = FileWriter::update(&path).expect("open");
    let few = f
        .tree::<(i32,)>("t", add().column_names(["few"]))
        .and_then(|mut t| {
            t.fill((1,))?;
            t.finish()
        });
    assert_eq!(kind(few), ErrorKind::InvalidInput);
    f.abort().expect("abort");
    let f = FileWriter::update(&path).expect("open");
    let twice = f.tree::<More>("t", add());
    assert_eq!(kind(twice), ErrorKind::AlreadyExists);
    f.abort().expect("abort");
    assert_eq!(std::fs::read(&path).expect("bytes"), before);
    if let Some(out) = root(
        &path,
        "auto t = (TTree*)f.Get(\"t\"); t->Draw(\"run:weight:hits.id\", \"\", \"goff\"); double s = 0; for (int i = 0; i < t->GetSelectedRows(); ++i) s += t->GetV1()[i] + 4 * t->GetV2()[i]; printf(\"rows %lld sum %g\\n\", t->GetSelectedRows(), s); TTreeReader r(t); TTreeReaderArray<float> jets(r, \"jets\"); TTreeReaderArray<float> pt(r, \"pt\"); int n = 0; while (r.Next()) n += jets.GetSize() + 100 * pt.GetSize(); printf(\"n %d\\n\", n);",
    ) {
        let wanted: i32 = (0..50).map(|i| (i % 3) * 2 * i).sum();
        let sizes: i32 = (0..50).map(|i| i % 2 + 100 * (i % 3)).sum();
        assert!(out.contains(&format!("sum {wanted}")), "{out}");
        assert!(out.contains(&format!("n {sizes}")), "{out}");
    }
    // The tree is extended with neither's rows alone.
    let extend = TreeOptions::new().if_exists(IfExists::Extend);
    let f = FileWriter::update(&path).expect("open");
    let part = f.tree::<Event>("t", extend).and_then(TreeWriter::finish);
    assert_eq!(kind(part), ErrorKind::InvalidInput);
    f.abort().expect("abort");
    check(&path);
}

/// Branches added to trees ROOT wrote, flat and split.
#[test]
fn branches_are_added_to_roots_trees() {
    let dir = Dir::new("add-root");
    for (name, tree) in [("root_tree.root", "t"), ("root_user_tree.root", "t")] {
        let data = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name);
        let path = dir.path(name);
        std::fs::copy(&data, &path).expect("copy");
        let old = File::open(&data).expect("open").tree(tree).expect("tree");
        let n = i32::try_from(old.len()).expect("small");
        let options = TreeOptions::new().if_exists(IfExists::AddBranches);
        let f = FileWriter::update(&path).expect("add");
        let mut t = f
            .tree::<(i32,)>(tree, options.column_names(["added"]))
            .expect("add");
        t.extend((0..n).map(|i| (i,))).expect("add");
        t.finish().expect("add");
        f.finish().expect("add");
        let file = File::open(&path).expect("open");
        assert!(file.check().expect("check").is_ok(), "{name}");
        let new = file.tree(tree).expect("tree");
        let added = new.column::<i32>("added").expect("added").read(..);
        assert_eq!(added.expect("read"), (0..n).collect::<Vec<_>>());
        for b in old.readable_branches() {
            let wanted = old.read(b.name(), ..).expect("old");
            assert_eq!(new.read(b.name(), ..).expect("new"), wanted, "{}", b.name());
        }
        let body = format!(
            "auto t = (TTree*)f.Get(\"{tree}\"); t->SetBranchStatus(\"*\", 0); t->SetBranchStatus(\"added\", 1); int x, s = 0; t->SetBranchAddress(\"added\", &x); for (int i = 0; i < t->GetEntries(); ++i) {{ t->GetEntry(i); s += x; }} printf(\"sum %d\\n\", s);"
        );
        // ROOT has no dictionary for the classes of the split one.
        if name == "root_tree.root"
            && let Some(out) = root(&path, &body)
        {
            assert!(out.contains(&format!("sum {}", n * (n - 1) / 2)), "{out}");
        }
    }
}

#[test]
fn branches_are_compressed_in_their_own_way() {
    let dir = Dir::new("compression");
    let write = |name: &str, options: TreeOptions, nt: RNTupleOptions| {
        let path = dir.path(name);
        let f = WriteOptions::new()
            .compression(Compression::NONE)
            .create(&path)
            .expect("create");
        let mut t = f
            .tree::<(f64, Vec<i32>)>("t", options.column_names(["x", "v"]))
            .expect("write");
        t.extend((0..2000).map(|_| (0.5, vec![7; 3])))
            .expect("write");
        t.finish().expect("write");
        let mut nt = f
            .rntuple::<(f64,)>("nt", nt.column_names(["x"]))
            .expect("write");
        nt.extend((0..2000).map(|_| (0.5,))).expect("write");
        nt.finish().expect("write");
        f.finish().expect("write");
        File::open(&path).expect("open")
    };
    let ratio = |file: &File, branch: &str| {
        let tree = file.tree("t").expect("t");
        let b = tree.find_branch(branch).expect(branch);
        b.uncompressed_bytes() / b.compressed_bytes()
    };
    let (tree, nt) = (TreeOptions::new, RNTupleOptions::new);
    let plain = write("plain.root", tree(), nt());
    assert_eq!((ratio(&plain, "x"), ratio(&plain, "v")), (1, 1));
    let one = tree().branch_compression("v", Compression::zstd::<5>());
    let one = write("one.root", one, nt().compression(Compression::lzma::<5>()));
    assert_eq!(ratio(&one, "x"), 1);
    assert!(ratio(&one, "v") > 4, "{}", ratio(&one, "v"));
    assert!(one.len() < plain.len());
    let x = one
        .rntuple("nt")
        .expect("nt")
        .column::<f64>("x")
        .expect("x")
        .read(..);
    assert_eq!(x.expect("read"), vec![0.5; 2000]);
    let all = tree()
        .compression(Compression::lz4::<4>())
        .branch_compression("n_v", Compression::NONE);
    let all = write("all.root", all, nt());
    assert!(ratio(&all, "x") > 4 && ratio(&all, "n_v") == 1);
    let f = FileWriter::create(dir.path("bad.root")).expect("create");
    let unknown = f
        .tree::<Event>("t", tree().branch_compression("no", Compression::NONE))
        .and_then(TreeWriter::finish);
    assert_eq!(kind(unknown), ErrorKind::InvalidInput);
    f.abort().expect("abort");
    if let Some(out) = root(
        &dir.path("one.root"),
        "auto t = (TTree*)f.Get(\"t\"); printf(\"x %d v %d\\n\", t->GetBranch(\"x\")->GetCompressionSettings(), t->GetBranch(\"v\")->GetCompressionSettings()); t->Draw(\"v\", \"\", \"goff\"); printf(\"v0 %g\\n\", t->GetV1()[0]);",
    ) {
        assert!(out.contains("x 0 v 505") && out.contains("v0 7"), "{out}");
    }
}

#[test]
fn axes_have_labels() {
    let dir = Dir::new("labels");
    let path = dir.path("f.root");
    let mut axis = Axis::categories(["mu", "e", "tau"]).expect("axis");
    assert_eq!(axis.nbins(), 3);
    axis.set_label(2, "electron").expect("label");
    axis.set_label(3, "").expect("no label");
    assert_eq!(kind(axis.set_label(0, "x")), ErrorKind::InvalidInput);
    assert_eq!(kind(axis.set_label(4, "x")), ErrorKind::InvalidInput);
    assert!(Axis::categories(Vec::<String>::new()).is_err());
    let h = Hist1::<f64>::new("h", "", axis).with_values_flow(vec![0.0, 1.0, 2.0, 3.0, 0.0]);
    let h = h.expect("cells");
    let f = FileWriter::create(&path).expect("write");
    f.put("h", &h).expect("write");
    f.finish().expect("write");
    let file = File::open(&path).expect("open");
    let mut read: Hist1<f64> = file.get("h").expect("h");
    let labels = [(1, "mu".to_owned()), (2, "electron".to_owned())];
    assert_eq!(read.x_axis().labels(), labels);
    if let Some(out) = root(
        &path,
        "auto h = (TH1D*)f.Get(\"h\"); printf(\"%s %s %g\\n\", h->GetXaxis()->GetBinLabel(1), h->GetXaxis()->GetBinLabel(2), h->GetBinContent(2));",
    ) {
        assert!(out.contains("mu electron"), "{out}");
    }
    // Changed and taken away from one that was read.
    for bin in [1, 2] {
        read.x_axis_mut().set_label(bin, "").expect("no label");
    }
    read.x_axis_mut().set_label(3, "tau").expect("label");
    let path = dir.path("g.root");
    let f = FileWriter::create(&path).expect("write");
    f.put("h", &read).expect("write");
    f.finish().expect("write");
    let again: Hist1<f64> = File::open(&path).expect("open").get("h").expect("h");
    assert_eq!(again.x_axis().labels(), [(3, "tau".to_owned())]);
    read.x_axis_mut().set_label(3, "").expect("no label");
    let f = FileWriter::create(&path).expect("write");
    f.put("h", &read).expect("write");
    f.finish().expect("write");
    let again: Hist1<f64> = File::open(&path).expect("open").get("h").expect("h");
    assert_eq!(again.x_axis().labels(), []);
}

/// What a branch or a field says it holds is what it was written as, and
/// what it can be written again as.
#[test]
fn types_read_are_the_types_written() {
    type Wide = (
        i32,
        [f64; 3],
        Vec<f32>,
        String,
        Vec<Vec<String>>,
        Vec<Vec<i64>>,
    );
    const NAMES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
    type Deep = (
        Option<i32>,
        BTreeMap<String, Vec<f32>>,
        BTreeSet<u8>,
        (i32, String, f64),
        Vec<Hit>,
        Vec<[f32; 2]>,
    );
    let dir = Dir::new("types");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path).expect("write");
    let options = TreeOptions::new().column_names(NAMES);
    f.tree::<Wide>("t", options)
        .expect("write")
        .finish()
        .expect("write");
    let options = || RNTupleOptions::new().column_names(NAMES);
    f.rntuple::<Wide>("nt", options())
        .expect("write")
        .finish()
        .expect("write");
    f.rntuple::<Deep>("deep", options())
        .expect("write")
        .finish()
        .expect("write");
    f.finish().expect("write");
    let file = File::open(&path).expect("open");
    let written = |ty: FieldType| match ty {
        FieldType::Tuple(items) => items,
        other => vec![other],
    };
    let tree = file.tree("t").expect("tree");
    for (name, ty) in NAMES.iter().zip(written(FieldType::of::<Wide>())) {
        let branch = tree.find_branch(name).expect(name);
        assert_eq!(branch.field_type().expect(name), ty);
        let nt = file.rntuple("nt").expect("rntuple");
        let field = nt.find_field(name).expect(name);
        assert_eq!(field.field_type().expect(name), ty);
    }
    let nt = file.rntuple("deep").expect("rntuple");
    let read: Vec<(&str, FieldType)> = NAMES
        .iter()
        .map(|name| {
            let field = nt.find_field(name).expect(name);
            (*name, field.field_type().expect(name))
        })
        .collect();
    for ((_, read), ty) in read.iter().zip(written(FieldType::of::<Deep>())) {
        assert_eq!(read.to_string(), ty.to_string());
    }
    // Written again.
    let again = dir.path("again.root");
    let f = FileWriter::create(&again).expect("write");
    f.rntuple_columns("deep", &read, RNTupleOptions::new())
        .expect("write")
        .finish()
        .expect("write");
    f.finish().expect("write");
    let again = File::open(&again).expect("open");
    let again = again.rntuple("deep").expect("rntuple");
    for (name, ty) in &read {
        let field = again.find_field(name).expect(name);
        assert_eq!(&field.field_type().expect(name), ty);
        let first = nt.find_field(name).expect(name);
        assert_eq!(field.type_name(), first.type_name());
    }
}

/// The key of a list has the title ROOT gives it, its class's (from its
/// `ClassDef`): the key is then as long as ROOT's, and what is in the list
/// where it was.
#[test]
fn keys_of_lists_are_titled_as_root_does() {
    let dir = Dir::new("list-titles");
    let path = dir.path("lists.root");
    let titles = [
        ("TList", "Doubly linked list"),
        ("THashList", "Doubly linked list with hashtable for lookup"),
        ("TObjArray", "An array of objects"),
        // Has a title of its own, or none.
        ("TNamed", "mine"),
        ("TArrayI", ""),
    ];
    let f = FileWriter::create(&path).expect("create");
    for (class, title) in titles {
        let mut object = DynObject::new(class);
        if class == "TNamed" {
            object.set("fTitle", title);
        }
        f.put(class, &object).expect(class);
    }
    f.finish().expect("finish");
    let file = File::open(&path).expect("open");
    let keys: Vec<_> = file.keys().collect();
    let found: Vec<_> = keys.iter().map(|k| (k.name(), k.title())).collect();
    assert_eq!(found, titles);
    let body = "for (auto k : *f.GetListOfKeys()) { auto o = f.Get(k->GetName()); \
         if (o) printf(\"\\nSAYS %s|%s\\n\", k->GetTitle(), o->GetTitle()); }";
    if let Some(said) = root(&path, body) {
        let said: Vec<_> = said
            .lines()
            .filter_map(|l| l.strip_prefix("SAYS "))
            .collect();
        let same = titles[..4]
            .iter()
            .map(|(_, title)| format!("{title}|{title}"));
        assert_eq!(said, same.collect::<Vec<_>>());
    }
}
