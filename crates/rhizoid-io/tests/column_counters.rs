//! Trees written from columns whose lists share a counter
//! (`TreeOptions::counters`), and the counters of a tree that is read
//! (`Tree::counters`): a skim keeps the layout of its input.

use rhizoid_io::columnar::{Batch, Column, FieldType, Scalars};
use rhizoid_io::read::EntrySelection;
use rhizoid_io::tree::Branch;
use rhizoid_io::{
    DynObject, Error, ErrorKind, File, FileWriter, IfExists, ReadOptions, Tree, TreeOptions,
    UpdateOptions, Value, WriteOptions,
};

#[path = "support/temp_dir.rs"]
mod temp_dir;

use temp_dir::TempDir;

fn floats() -> FieldType {
    FieldType::of::<Vec<f32>>()
}

fn lists(lengths: &[usize]) -> Column {
    Column::from(
        lengths
            .iter()
            .map(|&n| vec![0.5_f32; n])
            .collect::<Vec<_>>(),
    )
}

fn open(path: &std::path::Path) -> Tree {
    File::open(path, ReadOptions::new())
        .expect("open")
        .tree("Events")
        .expect("tree")
}

fn names(tree: &Tree) -> Vec<&str> {
    tree.branches().iter().map(Branch::name).collect()
}

fn titles(tree: &Tree) -> Vec<&str> {
    tree.branches().iter().map(Branch::title).collect()
}

/// The leaf of a branch, as the file has it.
fn leaf(path: &std::path::Path, branch: &str) -> DynObject {
    let list = |o: &DynObject, member: &str| -> Vec<DynObject> {
        let list = o.get(member).and_then(Value::as_object).expect(member);
        let objects = list.get("fObjects").and_then(Value::as_list);
        let objects = objects.expect(member).iter().filter_map(Value::as_object);
        objects.cloned().collect()
    };
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree: DynObject = file.get("Events").expect("tree object");
    let branches = list(&tree, "fBranches");
    let named = |b: &&DynObject| b.get("fName").and_then(Value::as_str) == Some(branch);
    let branch = branches.iter().find(named).expect("branch");
    list(branch, "fLeaves").remove(0)
}

/// The size of an entry that the first basket of a branch states
/// (`fNevBufSize`), by which ROOT finds the others.
fn entry_size(path: &std::path::Path, branch: &str) -> i32 {
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree: DynObject = file.get("Events").expect("tree object");
    let list = tree.get("fBranches").and_then(Value::as_object);
    let branches = list
        .and_then(|l| l.get("fObjects"))
        .and_then(Value::as_list);
    let mut branches = branches
        .expect("branches")
        .iter()
        .filter_map(Value::as_object);
    let named = |b: &&DynObject| b.get("fName").and_then(Value::as_str) == Some(branch);
    let branch = branches.find(named).expect("branch");
    let Some(Value::Array(Scalars::I64(seeks))) = branch.get("fBasketSeek") else {
        unreachable!("no fBasketSeek in {branch:?}");
    };
    let at = usize::try_from(seeks[0]).expect("a place");
    let bytes = std::fs::read(path).expect("read");
    let key_len = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
    // The key ends with it, `fNevBuf`, `fLast` and a flag of one byte.
    let field = &bytes[at + key_len - 13..][..4];
    i32::from_be_bytes(field.try_into().expect("4 bytes"))
}

/// A pattern names the lists of a counter, which is made from them; the
/// others have their own.
#[test]
fn columns_share_the_counter_named() {
    let dir = TempDir::new("column-counters-shared");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = TreeOptions::new().counters([("Muon_*", "nMuon"), ("Tau_pt", "nTau")]);
    f.put_tree(
        "Events",
        [
            ("run", Column::from(vec![1, 1, 2])),
            ("Muon_pt", lists(&[2, 0, 1])),
            ("Jet_pt", lists(&[1, 1, 3])),
            ("Muon_eta", lists(&[2, 0, 1])),
            ("Tau_pt", lists(&[0, 1, 0])),
        ],
        // Named twice, by the same counter: the same.
        options.counters([("Muon_pt", "nMuon")]),
    )
    .expect("write");
    f.finish().expect("write");
    let tree = open(&path);
    assert_eq!(
        titles(&tree),
        [
            "run/I",
            "nMuon/I",
            "Muon_pt[nMuon]/F",
            "n_Jet_pt/I",
            "Jet_pt[n_Jet_pt]/F",
            "Muon_eta[nMuon]/F",
            "nTau/I",
            "Tau_pt[nTau]/F",
        ]
    );
    let counts = |name| {
        let column = tree.column::<i32>(name).expect(name);
        column.read(..).expect(name)
    };
    assert_eq!(counts("nMuon"), [2, 0, 1]);
    assert_eq!(counts("n_Jet_pt"), [1, 1, 3]);
    assert_eq!(
        tree.read("Muon_eta", ..).expect("Muon_eta"),
        lists(&[2, 0, 1])
    );
}

/// A counter that is a column keeps its integer type, comes before what it
/// counts, and counts arrays of several dimensions by the first.
#[test]
fn counters_keep_their_integer_type() {
    let dir = TempDir::new("column-counters-types");
    let counters = [
        (Scalars::I8(vec![1, 0, 3]), "n/B", "TLeafB", 1),
        (Scalars::U8(vec![1, 0, 3]), "n/b", "TLeafB", 1),
        (Scalars::I16(vec![1, 0, 3]), "n/S", "TLeafS", 2),
        (Scalars::U16(vec![1, 0, 3]), "n/s", "TLeafS", 2),
        (Scalars::I32(vec![1, 0, 3]), "n/I", "TLeafI", 4),
        (Scalars::U32(vec![1, 0, 3]), "n/i", "TLeafI", 4),
        (Scalars::I64(vec![1, 0, 3]), "n/L", "TLeafL", 8),
        (Scalars::U64(vec![1, 0, 3]), "n/l", "TLeafL", 8),
    ];
    for (i, (values, title, class, size)) in counters.into_iter().enumerate() {
        let path = dir.path(&format!("{i}.root"));
        let xyz = vec![
            vec![[1.0_f32, 2.0, 3.0]],
            vec![],
            vec![[4.0, 5.0, 6.0], [7.0, 8.0, 9.0], [0.5, 1.5, 2.5]],
        ];
        let columns = [
            ("x", lists(&[1, 0, 3])),
            ("n", Column::Values(values.clone())),
            ("xyz", Column::from(xyz)),
        ];
        let options = TreeOptions::new().counters([("x*", "n")]);
        let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
        f.put_tree("Events", columns.clone(), options.clone())
            .expect("write");
        f.finish().expect("write");
        let wanted = [title, "x[n]/F", "xyz[n][3]/F"];
        assert_eq!(titles(&open(&path)), wanted);
        let n = leaf(&path, "n");
        assert_eq!(n.class(), class, "{title}");
        assert_eq!(n.get("fIsRange"), Some(&Value::Bool(true)), "{title}");
        let largest = n.get("fMaximum").and_then(Value::as_i64);
        assert_eq!(largest, Some(3), "{title}");
        assert_eq!(entry_size(&path, "n"), size, "{title}");

        // Continued in an update, it is the same tree.
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        f.put_tree("Events", columns, options.if_exists(IfExists::Extend))
            .expect("extend");
        f.finish().expect("update");
        let tree = open(&path);
        assert_eq!(titles(&tree), wanted);
        assert_eq!(tree.read("n", 3..).expect("n"), Column::Values(values));
        assert_eq!(tree.read("x", ..).expect("x"), lists(&[1, 0, 3, 1, 0, 3]));
        let xyz = tree.read("xyz", 5..).expect("xyz");
        let flat = vec![vec![4.0_f32, 5.0, 6.0, 7.0, 8.0, 9.0, 0.5, 1.5, 2.5]];
        assert_eq!(xyz, Column::from(flat));

        if let Ok(root) = std::env::var("RHIZOID_ROOT") {
            let program = format!(
                "TFile f(\"{}\"); auto t = f.Get<TTree>(\"Events\"); \
                 auto x = t->Draw(\"x\", \"\", \"goff\"); auto y = t->Draw(\"xyz\", \"\", \"goff\"); \
                 printf(\"GOT %lld %lld %d\\n\", x, y, t->GetLeaf(\"n\")->GetMaximum());",
                path.display()
            );
            let out = std::process::Command::new(root)
                .args(["-b", "-q", "-l", "-e", &program])
                .output()
                .expect("run root");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stdout.contains("GOT 8 24 3"), "{title}: {stdout}{stderr}");
            assert!(!stderr.contains("Error"), "{title}: {stderr}");
        }
    }
}

/// Lists that disagree with their counter are refused, naming the entry,
/// and the writer goes on without them.
#[test]
fn lists_that_disagree_with_their_counter_are_refused() {
    let dir = TempDir::new("column-counters-lengths");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let fields = [
        ("n", FieldType::of::<i64>()),
        ("a", floats()),
        ("b", floats()),
        ("c", floats()),
        ("d", floats()),
    ];
    // Clusters of 2 entries: of 3 written, one is buffered.
    let options = TreeOptions::new().cluster_entries(2).counters([
        ("a", "n"),
        ("b", "n"),
        ("c", "m"),
        ("d", "m"),
    ]);
    let mut t = f.tree_columns("Events", &fields, options).expect("columns");
    let batch = |n: Vec<i64>, others: [&[usize]; 4]| {
        let lists = ["a", "b", "c", "d"].into_iter().zip(others.map(lists));
        let columns = core::iter::once(("n", Column::from(n))).chain(lists);
        Batch::from_columns(columns).expect("batch")
    };
    let good = batch(
        vec![1, 0, 2],
        [&[1, 0, 2], &[1, 0, 2], &[3, 1, 0], &[3, 1, 0]],
    );
    t.write(&good).expect("write");
    let refused = |t: &mut rhizoid_io::ColumnWriter<'_>, batch: &Batch| -> Error {
        let e = t.write(batch).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
        assert_eq!(t.len(), 3);
        e
    };
    let e = refused(
        &mut t,
        &batch(vec![1, 2], [&[1, 2], &[1, 3], &[0, 0], &[0, 0]]),
    );
    let why = "column `b` has 3 values in entry 4, but its counter `n` is 2";
    assert!(e.to_string().contains(why), "{e}");
    let e = refused(&mut t, &batch(vec![-1], [&[0], &[0], &[0], &[0]]));
    let why = "column `a` has 0 values in entry 3, but its counter `n` is -1";
    assert!(e.to_string().contains(why), "{e}");
    let e = refused(
        &mut t,
        &batch(vec![0, 0], [&[0, 0], &[0, 0], &[2, 1], &[2, 4]]),
    );
    let why = "column `d` has 4 values in entry 4, but `c` has 1, and `m` counts both";
    assert!(e.to_string().contains(why), "{e}");
    t.write(&good).expect("write");
    t.finish().expect("write");
    f.finish().expect("write");
    let tree = open(&path);
    assert_eq!(tree.len(), 6);
    assert_eq!(names(&tree), ["n", "a", "b", "m", "c", "d"]);
    let m = tree.column::<i32>("m").expect("m").read(..).expect("m");
    assert_eq!(m, [3, 1, 0, 3, 1, 0]);
}

/// Lists of arrays are compared by their arrays, not by their numbers, as
/// the first list of a counter and as a later one.
#[test]
fn lists_of_arrays_that_disagree_are_refused() {
    let dir = TempDir::new("column-counters-arrays");
    let f = FileWriter::create(dir.path("f.root"), WriteOptions::new()).expect("write");
    let xyz = || Column::from(vec![vec![[0.5_f32; 3]; 2]]);
    let put = |columns: [(&str, Column); 2]| {
        f.put_tree("Events", columns, TreeOptions::new().counters([("*", "n")]))
            .expect_err("refused")
    };
    for (e, why) in [
        (
            put([("xyz", xyz()), ("x", lists(&[1]))]),
            "column `x` has 1 values in entry 0, but `xyz` has 2, and `n` counts both",
        ),
        (
            put([("x", lists(&[1])), ("xyz", xyz())]),
            "column `xyz` has 2 values in entry 0, but `x` has 1, and `n` counts both",
        ),
    ] {
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
        assert!(e.to_string().contains(why), "{e}");
    }
    f.abort().expect("abort");
}

/// A column whose name has a `*` is named by it, not taken for a pattern.
#[test]
fn a_name_that_is_there_is_no_pattern() {
    let dir = TempDir::new("column-counters-star");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let columns = [("p*", lists(&[1])), ("pt", lists(&[2]))];
    f.put_tree(
        "Events",
        columns,
        TreeOptions::new().counters([("p*", "n")]),
    )
    .expect("write");
    f.finish().expect("write");
    let wanted = ["n/I", "p*[n]/F", "n_pt/I", "pt[n_pt]/F"];
    assert_eq!(titles(&open(&path)), wanted);
}

/// The counters named, and the error's kind and words.
type Refused<'a> = (&'a [(&'a str, &'a str)], ErrorKind, &'a str);

/// Counters that cannot be are refused when the tree is started.
#[test]
fn counters_that_cannot_be_are_refused() {
    let dir = TempDir::new("column-counters-refused");
    let f = FileWriter::create(dir.path("f.root"), WriteOptions::new()).expect("write");
    let fields = [
        ("x", FieldType::of::<f32>()),
        ("on", FieldType::of::<bool>()),
        ("n", FieldType::of::<i32>()),
        ("Muon_pt", floats()),
        ("Muon_eta", floats()),
        ("Muon_name", FieldType::of::<Vec<String>>()),
    ];
    let cases: [Refused<'_>; 9] = [
        (
            &[("Muon_pT", "n")],
            ErrorKind::NotFound,
            "no column `Muon_pT` for `n` to count; did you mean `Muon_pt`?",
        ),
        (
            &[("Jet_*", "nJet")],
            ErrorKind::NotFound,
            "no column matches `Jet_*`, for `nJet` to count",
        ),
        (
            &[("Muon_*", "n")],
            ErrorKind::InvalidInput,
            "column `Muon_name` is Vec<String>, not a list of numbers: `n` cannot count it",
        ),
        (
            &[("x", "n")],
            ErrorKind::InvalidInput,
            "column `x` is f32, not a list of numbers: `n` cannot count it",
        ),
        (
            &[("Muon_pt", "n"), ("Muon_?t", "m")],
            ErrorKind::InvalidInput,
            "column `Muon_pt` is given two counters, `n` and `m`",
        ),
        (
            &[("Muon_pt", "x")],
            ErrorKind::InvalidInput,
            "column `x` is f32, not integers: it cannot count `Muon_pt`",
        ),
        (
            &[("Muon_pt", "on")],
            ErrorKind::InvalidInput,
            "column `on` is bool, not integers: it cannot count `Muon_pt`",
        ),
        (
            &[("Muon_pt", "Muon_eta")],
            ErrorKind::InvalidInput,
            "column `Muon_eta` is Vec<f32>, not integers: it cannot count `Muon_pt`",
        ),
        (
            &[("Muon_pt", "n/m")],
            ErrorKind::InvalidInput,
            "invalid branch name `n/m`",
        ),
    ];
    for (counters, kind, why) in cases {
        let options = TreeOptions::new().counters(counters.iter().copied());
        let e = f
            .tree_columns("Events", &fields, options)
            .expect_err("refused");
        assert_eq!(e.kind(), kind, "{e}");
        assert!(e.to_string().contains(why), "{e}");
    }
    // A row's lists say theirs.
    let options = TreeOptions::new().column_names(["x"]);
    let e = f
        .tree::<(Vec<f32>,)>("Events", options.counters([("x", "n")]))
        .expect_err("a row");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let why = "a struct says what counts its lists, `#[root(count = \"…\")]`; \
               for a tuple, write one, or columns";
    assert!(e.to_string().contains(why), "{e}");
    // The counter a list has by default is a column, not said to count it.
    let fields = [("n_pt", FieldType::of::<i32>()), ("pt", floats())];
    let e = f
        .tree_columns("Events", &fields, TreeOptions::new())
        .expect_err("not said to count it");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let why = "the counter of `pt`, `n_pt`, is also a field: name it as the counter, with \
               `TreeOptions::counters` for columns, or `#[root(count = \"…\")]` for a struct";
    assert!(e.to_string().contains(why), "{e}");
    f.finish().expect("nothing was started");
}

/// ROOT keeps the largest value of a counter in a signed integer of its
/// size: a batch with more than it holds is refused, for an unsigned one
/// too, before any of it is kept, and the writer goes on.
#[test]
fn counters_hold_no_more_than_root_reads() {
    let dir = TempDir::new("column-counters-largest");
    let path = dir.path("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let small: fn(usize) -> Scalars = |n| Scalars::U8(vec![u8::try_from(n).expect("small")]);
    let large: fn(usize) -> Scalars = |n| Scalars::U16(vec![u16::try_from(n).expect("small")]);
    let cases = [("b", small, 127, 8), ("s", large, 32_767, 16)];
    for (name, count, most, bits) in cases {
        let ty = FieldType::try_from(&Column::Values(count(0))).expect("type");
        let options = TreeOptions::new().counters([("x", "n")]);
        let fields = [("n", ty), ("x", floats())];
        let mut t = f.tree_columns(name, &fields, options).expect("columns");
        let mut write = |n: usize| t.write_columns(&[&Column::Values(count(n)), &lists(&[n])]);
        write(3).expect("3");
        let e = write(most + 1).expect_err("too many");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        let why = format!(
            "column `x` has {} values in entry 1, but its counter `n`, of {bits} bits, \
             counts up to {most}: give it a larger integer type",
            most + 1
        );
        assert!(e.to_string().contains(&why), "{e}");
        write(most).expect("the most");
        t.finish().expect("write");
    }
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    for (name, _, most, _) in cases {
        let tree = file.tree(name).expect("tree");
        assert_eq!(tree.read("x", ..).expect("x"), lists(&[3, most]));
    }
}

/// Writes a tree as `NanoAOD` lays it out: two collections, each with its
/// counter, one of another integer type.
fn input(path: &std::path::Path) {
    let lengths: Vec<usize> = (0..100).map(|i| i % 4).collect();
    let jets: Vec<usize> = (0..100).map(|i| i % 3).collect();
    let values = |lengths: &[usize]| {
        let mut next = 0_i16;
        let list = |&n: &usize| {
            let list: Vec<f32> = (next..).take(n).map(f32::from).collect();
            next += 3;
            list
        };
        Column::from(lengths.iter().map(list).collect::<Vec<_>>())
    };
    let small = |n: &usize| i32::try_from(*n).expect("small");
    let unsigned = |n: &usize| u16::try_from(*n).expect("small");
    let f = FileWriter::create(path, WriteOptions::new()).expect("write");
    f.put_tree(
        "Events",
        [
            ("run", Column::from((0..100).collect::<Vec<i32>>())),
            (
                "nMuon",
                lengths.iter().map(small).collect::<Vec<_>>().into(),
            ),
            ("Muon_pt", values(&lengths)),
            ("Muon_eta", values(&lengths)),
            ("nJet", jets.iter().map(unsigned).collect::<Vec<_>>().into()),
            ("Jet_pt", values(&jets)),
            ("Jet_eta", values(&jets)),
        ],
        TreeOptions::new()
            .cluster_entries(30)
            .counters([("Muon_*", "nMuon"), ("Jet_*", "nJet")]),
    )
    .expect("write");
    f.finish().expect("write");
}

/// Copies the entries `kept` of some of the columns of a tree, with the
/// counters it has.
fn skim(from: &Tree, to: &std::path::Path, columns: &[&str], kept: &EntrySelection) {
    let fields: Vec<(&str, FieldType)> = columns
        .iter()
        .map(|&name| {
            let branch = from.find_branch(name).expect(name);
            (name, branch.field_type().expect(name))
        })
        .collect();
    let options = TreeOptions::new().counters(from.counters(columns).expect("counters"));
    let f = FileWriter::create(to, WriteOptions::new()).expect("write");
    let mut out = f.tree_columns("Events", &fields, options).expect("write");
    let batches = from.reader().projection(columns).selection(kept);
    for batch in batches.build().expect("read") {
        out.write(&batch.expect("read")).expect("write");
    }
    out.finish().expect("write");
    f.finish().expect("write");
}

/// A skim that takes the counters of its input has its branches, titles
/// and counters, and ROOT and uproot read them so.
#[test]
fn skims_keep_the_counters_of_their_input() {
    let dir = TempDir::new("column-counters-skim");
    let (all, some) = (dir.path("all.root"), dir.path("some.root"));
    input(&all);
    let from = open(&all);
    let columns = names(&from);
    let picked: Vec<u64> = (0..100).filter(|i| i % 7 == 3).collect();
    let kept = EntrySelection::from_entry_list(&picked);
    skim(&from, &some, &columns, &kept);
    let to = open(&some);
    assert_eq!(names(&to), columns);
    assert_eq!(titles(&to), titles(&from));
    let pairs = [
        ("Muon_pt", "nMuon"),
        ("Muon_eta", "nMuon"),
        ("Jet_pt", "nJet"),
        ("Jet_eta", "nJet"),
    ]
    .map(|(column, counter)| (column.to_owned(), counter.to_owned()));
    assert_eq!(from.counters(&columns).expect("counters"), pairs);
    assert_eq!(to.counters(&columns).expect("counters"), pairs);
    for name in &columns {
        let wanted = from.read(name, &kept).expect(name);
        assert_eq!(to.read(name, ..).expect(name), wanted, "{name}");
    }

    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let program = format!(
            "ROOT::RDataFrame d(\"Events\", \"{}\"); \
             auto e = d.Define(\"m\", \"Sum(Muon_pt)\").Define(\"j\", \"Sum(Jet_pt)\"); \
             auto m = e.Sum(\"m\"); auto j = e.Sum(\"j\"); \
             TFile f(\"{0}\"); auto t = f.Get<TTree>(\"Events\"); \
             printf(\"GOT %g %g %s %s\\n\", *m, *j, \
             t->GetLeaf(\"Muon_eta\")->GetLeafCount()->GetName(), \
             t->GetLeaf(\"Jet_eta\")->GetLeafCount()->GetName());",
            some.display()
        );
        let out = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e", &program])
            .output()
            .expect("run root");
        let sum = |name: &str| -> f64 {
            match from.read(name, &kept).expect(name) {
                Column::Jagged { values, .. } => values.to_f64_vec().iter().sum(),
                other => unreachable!("{name} reads as {other:?}"),
            }
        };
        let wanted = format!("GOT {} {} nMuon nJet", sum("Muon_pt"), sum("Jet_pt"));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains(&wanted), "{wanted}: {stdout}{stderr}");
        assert!(!stderr.contains("Error"), "{stderr}");
    }
    if let Ok(python) = std::env::var("RHIZOID_ORACLE_PYTHON") {
        let program = "import sys, uproot\n\
            a, b = (uproot.open(p)['Events'] for p in sys.argv[1:])\n\
            of = lambda t: [(k, t[k].typename, t[k].count_branch and t[k].count_branch.name) for k in t.keys()]\n\
            assert of(a) == of(b), of(b)\n\
            kept = [i for i in range(100) if i % 7 == 3]\n\
            assert all(a[k].array()[kept].tolist() == b[k].array().tolist() for k in a.keys())\n";
        let out = std::process::Command::new(python)
            .args(["-c", program])
            .args([&all, &some])
            .output()
            .expect("run python");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
    }
}

/// A counter goes by the name of its branch, or by its leaf's where the
/// branch holds others; what is no list of numbers has none.
#[test]
fn counters_go_by_the_names_of_their_branches() {
    let counters = |file: &str, tree: &str, columns: &[&str]| -> Vec<(String, String)> {
        let path = format!("{}/tests/data/{file}", env!("CARGO_MANIFEST_DIR"));
        let file = File::open(path, ReadOptions::new()).expect("open");
        let tree = file.tree(tree).expect("tree");
        tree.counters(columns).expect("counters")
    };
    let pair = |column: &str, counter: &str| (column.to_owned(), counter.to_owned());
    // The leaf `c` is one of two of the branch `pair`.
    let found = counters("root_outside_lists.root", "t", &["k", "hit3", "hit4"]);
    assert_eq!(found, [pair("hit3", "c")]);
    // The leaf of a split collection is named `hits_`, its branch `hits`.
    let found = counters("root_user_tree.root", "t", &["hits", "hits.fE[3]"]);
    assert_eq!(found, [pair("hits.fE[3]", "hits")]);
    // The column goes by the name asked for, here a path.
    let found = counters("root_user_tree.root", "t", &["hits/hits.fE[3]"]);
    assert_eq!(found, [pair("hits/hits.fE[3]", "hits")]);
    // Several branches are named `fN`: the counter goes by the name that
    // finds it.
    let found = counters("root_twin_names.root", "t", &["b/fV", "d/fV"]);
    assert_eq!(found, [pair("b/fV", "b/fN"), pair("d/fV", "d/TwinBase/fN")]);
    // The keys of a split map of strings are strings.
    let found = counters("root_odd_objects.root", "stl", &["msd.first", "msd.second"]);
    assert_eq!(found, [pair("msd.second", "msd")]);
}

/// A skim without the counter's column has it all the same, made from the
/// lists.
#[test]
fn a_counter_left_out_is_made_again() {
    let dir = TempDir::new("column-counters-left-out");
    let (all, some) = (dir.path("all.root"), dir.path("some.root"));
    input(&all);
    let from = open(&all);
    let kept = EntrySelection::from(10..20);
    skim(&from, &some, &["Jet_eta", "run", "Jet_pt"], &kept);
    let to = open(&some);
    let wanted = ["nJet/I", "Jet_eta[nJet]/F", "run/I", "Jet_pt[nJet]/F"];
    assert_eq!(titles(&to), wanted);
    let e = from.counters(["Jet_pt", "Jet_pT"]).expect_err("unknown");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert!(e.to_string().contains("did you mean `Jet_pt`?"), "{e}");
}
