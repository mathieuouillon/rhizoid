//! Arrays of objects counted by a member (type code 501): `TH2Poly` and
//! splines, from ROOT (`tests/cross/root_loops.C`), read and written back.
//! With `RHIZOID_ROOT`, ROOT reads what is written.

use std::path::Path;

use rhizoid_io::{DynObject, File, FileWriter, ObjectRef, ReadOptions, Value, WriteOptions};

#[path = "support/corpus.rs"]
mod corpus;

fn open() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_loops.root");
    File::open(path, ReadOptions::new()).expect("open")
}

fn objects<'o>(object: &'o DynObject, member: &str) -> Vec<&'o DynObject> {
    let list = object.get(member).and_then(Value::as_list).expect(member);
    list.iter()
        .map(|v| v.as_object().expect("an object"))
        .collect()
}

#[test]
fn objects_one_after_another_are_read() {
    let file = open();
    for (name, class) in [("s3", "TSplinePoly3"), ("s5", "TSplinePoly5")] {
        let spline = file.get_dyn(name).expect(name);
        let knots = objects(&spline, "fPoly");
        assert!(knots.iter().all(|k| k.class() == class));
        let at: Vec<(f64, f64)> = knots
            .iter()
            .map(|k| (k.f64("fX").expect("fX"), k.f64("fY").expect("fY")))
            .collect();
        assert_eq!(at, [(0.0, 0.0), (1.0, 1.0), (2.0, 4.0), (3.0, 9.0)]);
    }
    let poly = file.get_dyn("poly").expect("poly");
    let cells = objects(&poly, "fCells");
    assert_eq!(cells.len(), 16);
    assert!(cells.iter().all(|c| c.class() == "TList"));
    let bins = cells[0].get("fObjects").and_then(Value::as_list);
    let bins = bins.expect("a list");
    assert_eq!(bins[0].as_object().expect("a bin").class(), "TH2PolyBin");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

#[test]
fn they_are_written_back() {
    let file = open();
    let path = std::env::temp_dir().join(format!("rhizoid-loops-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for name in ["s3", "s5", "poly"] {
        f.put(name, &file.get_dyn(name).expect("write"))
            .expect("write");
    }
    // As many objects as the member says.
    let mut wrong = file.get_dyn("s3").expect("write");
    wrong.set("fPoly", Value::List(Vec::new()));
    let e = f.put("wrong", &wrong).expect_err("no knots");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    // The bins of a `TH2Poly`, in its cells too, are references there.
    for name in ["s3", "s5", "poly"] {
        let raw = |f: &File| f.root().read_raw(name).expect(name);
        assert_eq!(raw(&back), raw(&file), "{name}");
    }
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto p = f.Get<TH2Poly>(\"poly\"); auto s = f.Get<TSpline3>(\"s3\"); \
                 printf(\"%d %g %g %g;\", p->GetNumberOfBins(), p->GetBinContent(2), \
                 s->Eval(2), f.Get<TSpline5>(\"s5\")->Eval(3));",
                path.display()
            ))
            .output()
            .expect("run root");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            !stderr.contains("Error") && !stderr.contains("Warning"),
            "{stderr}"
        );
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(out.contains("3 3 4 9;"), "{out}");
    }
    std::fs::remove_file(&path).ok();
}

fn open_pointer_loops() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_pointer_loops.root");
    File::open(path, ReadOptions::new()).expect("open")
}

/// Arrays of pointers counted by a member (`TNamed** fNamed //[fN]`), from
/// ROOT (`tests/cross/root_pointer_loops.C`): each pointer behind its class
/// tag, null or a second pointer to an object already read; and arrays of
/// strings (`TString* fNames //[fN]`), each a string alone.
#[test]
fn pointers_and_strings_one_after_another_are_read() {
    let file = open_pointer_loops();
    let loops = file.get_dyn("loops").expect("loops");
    let named = loops
        .get("fNamed")
        .and_then(Value::as_list)
        .expect("fNamed");
    // The fourth pointer is the first again: a reference to it.
    let index = loops.index();
    assert!(matches!(&named[3], Value::Ref(r) if r.class() == "TNamed"));
    let pointed: Vec<Option<(&str, &str)>> = named
        .iter()
        .map(|v| {
            index.resolve(v).map(|n| {
                (
                    n.str("fName").expect("name"),
                    n.str("fTitle").expect("title"),
                )
            })
        })
        .collect();
    assert_eq!(
        pointed,
        [
            Some(("a", "first")),
            None,
            Some(("c", "third")),
            Some(("a", "first")),
        ]
    );
    let strings: Vec<&str> = loops
        .get("fNames")
        .and_then(Value::as_list)
        .expect("fNames")
        .iter()
        .map(|v| v.as_str().expect("a string"))
        .collect();
    assert_eq!(strings, ["p0", "", "slope", "a much longer name"]);
    // `TString** fLabels //[fN]`: strings behind tags, or null.
    let labels: Vec<Option<&str>> = loops
        .get("fLabels")
        .and_then(Value::as_list)
        .expect("fLabels")
        .iter()
        .map(Value::as_str)
        .collect();
    assert_eq!(labels, [Some("x"), None, Some(""), Some("z")]);
    assert_eq!(loops.get("fAfter").and_then(Value::as_i64), Some(42));

    // `TPie::fPieSlices` is a `TPieSlice**`.
    let pie = file.get_dyn("pie").expect("pie");
    let slices = objects(&pie, "fPieSlices");
    let values: Vec<f64> = slices
        .iter()
        .map(|s| s.f64("fValue").expect("fValue"))
        .collect();
    assert_eq!(values, [1.0, 2.5, 4.0]);
    // Each slice points back to the pie, the key's own object, of id 0.
    assert_eq!(pie.id(), Some(0));
    for slice in &slices {
        let to = slice.get("fPie").expect("fPie");
        assert_eq!(to.to_string(), "→ TPie #0");
        assert_eq!(to, &Value::Ref(ObjectRef::new(0, "TPie")));
        assert_eq!(pie.index().resolve(to), Some(&pie));
    }
    // A typed model cannot hold a slice holding its pie.
    let e = file
        .get::<Value>("pie")
        .and_then(|v| v.expanded().map(|_| ()));
    let e = e.expect_err("a cycle");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// A reference is written to an object of what is written, before the
/// reference or around it: one to no such object is refused.
#[test]
fn references_stay_in_their_key() {
    let file = open_pointer_loops();
    let mut pie = file.get_dyn("pie").expect("pie");
    let mut slices = pie
        .get("fPieSlices")
        .and_then(Value::as_list)
        .expect("slices")
        .to_vec();
    let Some(Value::Object(slice)) = slices.first_mut() else {
        unreachable!("a slice");
    };
    slice.set("fPie", ObjectRef::new(99, "TPie"));
    pie.set("fPieSlices", Value::List(slices));
    let path = std::env::temp_dir().join(format!("rhizoid-slice-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    let e = f.put("pie", &pie).expect_err("no #99");
    f.abort().expect("abort");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
    assert!(e.to_string().contains("a reference to TPie #99"), "{e}");
    std::fs::remove_file(&path).ok();
}

/// They are written as ROOT writes them, byte for byte: a pointer repeated
/// in an array, and the slices' pointers to their pie, as references. With
/// `RHIZOID_ROOT`, ROOT reads what is written.
#[test]
fn pointers_and_strings_are_written_back() {
    let file = open_pointer_loops();
    let path =
        std::env::temp_dir().join(format!("rhizoid-pointer-loops-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for name in ["loops", "pie"] {
        f.put(name, &file.get_dyn(name).expect("write"))
            .expect("write");
    }
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    for name in ["loops", "pie"] {
        let raw = |f: &File| f.root().read_raw(name).expect(name);
        assert_eq!(raw(&back), raw(&file), "{name}");
    }
    assert_eq!(
        back.get_dyn("loops").expect("back"),
        file.get_dyn("loops").expect("loops")
    );
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        // Without the class's dictionary: ROOT reads it as described.
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto p = f.Get<TPie>(\"pie\"); \
                 printf(\"%d %g %s;\", p->GetEntries(), p->GetEntryVal(1), p->GetEntryLabel(1)); \
                 printf(\"%d;\", f.Get(\"loops\") != nullptr);",
                path.display()
            ))
            .output()
            .expect("run root");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            !stderr.contains("Error") && !stderr.contains("dictionary for class TPie"),
            "{stderr}"
        );
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(out.contains("3 2.5 second;1;"), "{out}");
    }
    std::fs::remove_file(&path).ok();
}

/// ROOT 5's `TFormula` (`uproot-issue-181.root` of scikit-hep-testdata, in
/// `RHIZOID_CORPUS`, else skipped, unless `RHIZOID_CORPUS_REQUIRED` is set): its expression and its parameters'
/// names are `TString* //[n]`, as uproot reads them. The `TProfile` holding
/// the function reads with it.
#[test]
fn strings_of_root_5_formulas_are_read() {
    let Some(path) = corpus::file("uproot-issue-181.root", &[]) else {
        return;
    };
    let file = File::open(path, ReadOptions::new()).expect("open");
    let strings = |o: &DynObject, member: &str| -> Vec<String> {
        o.get(member)
            .and_then(Value::as_list)
            .expect(member)
            .iter()
            .map(|v| v.as_str().expect("a string").to_owned())
            .collect()
    };
    let f = file.get_dyn("correctedE").expect("TF1");
    assert_eq!(strings(&f, "fExpr"), ["pol5"]);
    assert_eq!(strings(&f, "fNames"), [""; 6]);
    let profile = file.get_dyn("meanetruevseest").expect("TProfile");
    let functions = profile
        .get("fFunctions")
        .and_then(Value::as_object)
        .and_then(|l| l.get("fObjects"))
        .and_then(Value::as_list)
        .expect("fFunctions");
    let f = functions[0].as_object().expect("a TF1");
    assert_eq!(strings(f, "fNames").len(), 6);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// Ids are those of one read: the pie and the loops, read from two keys,
/// both have id 0, and the pie's slices refer to 0. In one list, the
/// reference names either: following it, copying it and writing it are
/// refused, until the objects have ids of their own.
#[test]
fn ids_of_different_reads_are_not_mixed() {
    let file = open_pointer_loops();
    let pie = file.get_dyn("pie").expect("pie");
    let loops = file.get_dyn("loops").expect("loops");
    assert_eq!((pie.id(), loops.id()), (Some(0), Some(0)));
    let both = DynObject::new("TList").with(
        "fObjects",
        Value::List(vec![loops.clone().into(), pie.clone().into()]),
    );
    let index = both.index();
    assert!(index.get(0).is_none());
    let slice = objects(&pie, "fPieSlices")[0];
    let e = index.follow(slice, "fPie").expect_err("either");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
    assert!(e.to_string().contains("different reads"), "{e}");
    let e = both.expanded().expect_err("either");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
    // Written: an object of id 0 of another read, in the pie (id 0) whose
    // slices refer to 0.
    let mut mixed = pie.clone();
    let mut slices = mixed
        .get("fPieSlices")
        .and_then(Value::as_list)
        .expect("slices")
        .to_vec();
    slices[0] = DynObject::new("TNamed")
        .with_id(0)
        .with("fName", "other")
        .into();
    mixed.set("fPieSlices", Value::List(slices));
    let path = std::env::temp_dir().join(format!("rhizoid-mixed-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    let e = f.put("mixed", &mixed).expect_err("either");
    f.abort().expect("abort");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
    assert!(e.to_string().contains("different reads"), "{e}");
    // The loops with no id: the reference names the pie.
    let mut loops = loops;
    loops.set_id(None);
    let both = DynObject::new("TList").with(
        "fObjects",
        Value::List(vec![loops.into(), pie.clone().into()]),
    );
    let index = both.index();
    assert_eq!(
        index.follow(slice, "fPie").expect("the pie").class(),
        "TPie"
    );
    std::fs::remove_file(&path).ok();
}

/// The pie read as a key's object has id 0; read as an item of a list, it
/// would have another, and its slices would refer to that: not equal, but
/// equal with canonical ids, references renumbered with it.
#[test]
fn canonical_ids_make_reads_from_other_places_equal() {
    let file = open_pointer_loops();
    let pie = file.get_dyn("pie").expect("pie");
    let mut elsewhere = pie.clone().with_id(7);
    let slices: Vec<Value> = pie
        .get("fPieSlices")
        .and_then(Value::as_list)
        .expect("slices")
        .iter()
        .map(|s| {
            let mut s = s.as_object().expect("a slice").clone();
            s.set_id(s.id().map(|id| id + 100));
            s.set("fPie", ObjectRef::new(7, "TPie"));
            Value::from(s)
        })
        .collect();
    elsewhere.set("fPieSlices", Value::List(slices));
    assert_ne!(elsewhere, pie);
    let canonical = pie.with_canonical_ids();
    assert_eq!(elsewhere.with_canonical_ids(), canonical);
    assert_eq!(canonical.id(), Some(0));
    // A reference to the wrong object stays apart.
    let mut wrong = elsewhere.clone();
    let mut slices = wrong
        .get("fPieSlices")
        .and_then(Value::as_list)
        .expect("slices")
        .to_vec();
    if let Some(Value::Object(s)) = slices.first_mut() {
        s.set("fPie", ObjectRef::new(8, "TPie"));
    }
    wrong.set("fPieSlices", Value::List(slices));
    assert_ne!(wrong.with_canonical_ids(), canonical);
}

fn open_collection_pointers() -> File {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_collection_pointers.root");
    File::open(path, ReadOptions::new()).expect("open")
}

/// What is in a value, short: `null`, a number, a list, an object's
/// members (a pair's, a hit's), after `#` and its id if it has one, or `&`
/// and the id of the object a reference is to. Ids are numbered from 0 in
/// the order they are first shown: a read gives them in another order.
fn shown(v: &Value) -> String {
    fn show(v: &Value, ids: &mut Vec<u32>) -> String {
        let mut id = |id: u32| {
            ids.iter().position(|&i| i == id).unwrap_or_else(|| {
                ids.push(id);
                ids.len() - 1
            })
        };
        match v {
            Value::Null => "null".to_owned(),
            Value::Array(a) => format!("{:?}", a.to_f64_vec()),
            Value::List(v) => {
                let all: Vec<String> = v.iter().map(|v| show(v, ids)).collect();
                format!("({})", all.join(" "))
            }
            Value::Object(o) => {
                let at = o.id().map_or_else(String::new, |i| format!("#{}", id(i)));
                let all: Vec<String> = o.members().map(|(_, v)| show(v, ids)).collect();
                format!("{at}<{}>", all.join(" "))
            }
            Value::Ref(to) => format!("&{}", id(to.id())),
            Value::String(s) => s.clone(),
            v => v
                .as_i64()
                .map_or_else(|| format!("{v:?}"), |n| n.to_string()),
        }
    }
    show(v, &mut Vec::new())
}

const COLLECTION_POINTERS: [(&str, &str); 9] = [
    ("fLists", "([1.0, 2.0] [3.0] null)"),
    ("fMaps", "((<5 [4.0, 5.0]> <6 null>) ())"),
    ("fCounts", "((<7 8>))"),
    ("fNames", "((ab c))"),
    ("fNested", "(([1.0] [2.0, 3.0]))"),
    ("fHits", "((<9>))"),
    ("fPointed", "((#0<10> null))"),
    ("fMap", "(<5 [1.0]> <6 [2.0, 3.0]>)"),
    ("fPairs", "(<7 [4.0]>)"),
];

/// Pointers to collections, from ROOT
/// (`tests/cross/root_collection_pointers.C`): in a collection each is
/// behind its class tag, or null; in a map or pairs written member by
/// member, the collections are alone.
#[test]
fn pointers_to_collections_are_read() {
    let file = open_collection_pointers();
    let once = file.get_dyn("once").expect("once");
    let tree = file.tree("tree").expect("tree");
    let whole = tree.column::<Value>("whole").expect("whole").read(..);
    let whole = whole.expect("whole");
    for (member, expected) in COLLECTION_POINTERS {
        assert_eq!(shown(once.get(member).expect(member)), expected);
        let entry = whole[0].as_object().expect("an object");
        assert_eq!(shown(entry.get(member).expect(member)), expected);
        let split = tree.column::<Value>(&format!("split.{member}"));
        let split = split.expect(member).read(..).expect(member);
        assert_eq!(shown(&split[0]), expected, "{member}");
    }
    assert_eq!(once.get("fAfter").and_then(Value::as_i64), Some(42));
    // A second pointer to a collection is a copy of it.
    let twice = file.get_dyn("twice").expect("twice");
    let lists = "([1.0, 2.0] [3.0] [1.0, 2.0])";
    assert_eq!(shown(twice.get("fLists").expect("fLists")), lists);
    let split = tree.column::<Value>("split.fLists").expect("split");
    assert_eq!(shown(&split.read(..).expect("split")[1]), lists);
    // A copy of one holding pointers to objects points to them too.
    let pointed = "((#0<0> #1<10>) (&0 &1) null)";
    assert_eq!(shown(twice.get("fPointed").expect("fPointed")), pointed);
    let entry = whole[1].as_object().expect("an object");
    assert_eq!(shown(entry.get("fPointed").expect("fPointed")), pointed);
    let split = tree.column::<Value>("split.fPointed").expect("split");
    assert_eq!(shown(&split.read(..).expect("split")[1]), pointed);
    assert_eq!(twice.get("fAfter").and_then(Value::as_i64), Some(42));
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// They are written as ROOT writes them: the same bytes, and a collection
/// pointed to twice, twice.
#[test]
fn pointers_to_collections_are_written_back() {
    let file = open_collection_pointers();
    let path = std::env::temp_dir().join(format!("rhizoid-pointers-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    for name in ["once", "twice"] {
        let object = file.get_dyn(name).expect(name);
        f.put(name, &object).expect(name);
    }
    f.finish().expect("finish");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let raw = |f: &File| f.root().read_raw("once").expect("once");
    assert_eq!(raw(&back), raw(&file));
    for member in ["fLists", "fPointed"] {
        let shown = |f: &File| {
            let twice = f.get_dyn("twice").expect("twice");
            shown(twice.get(member).expect(member))
        };
        assert_eq!(shown(&back), shown(&file), "{member}");
    }
    assert!(back.diagnostics().is_empty(), "{:?}", back.diagnostics());
    std::fs::remove_file(&path).ok();
}

fn open_string_pointers() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_string_pointers.root");
    File::open(path, ReadOptions::new()).expect("open")
}

/// The members of `StringPointers` of the fixture's first object, as
/// [`shown`]: a null `string*` is an empty string, as ROOT reads it back; a
/// null `TString*` is null.
const STRING_POINTERS: [(&str, &str); 11] = [
    ("fStrings", "(xy  )"),
    ("fTStrings", "(ab null)"),
    ("fList", "(l )"),
    ("fSet", "(s)"),
    ("fMap", "(<1 m> <2 >)"),
    ("fKeys", "(<k 5>)"),
    ("fTMap", "(<3 t> <4 null>)"),
    ("fNested", "((n ) ())"),
    ("fString", "p"),
    ("fTString", "q"),
    ("fAfter", "42"),
];

/// Pointers to strings, from ROOT 6.42 (`tests/cross/root_string_pointers.C`):
/// a `string*` is the string alone, a `TString*` a pointer to an object; in
/// keys, and in a tree unsplit and split.
#[test]
fn pointers_to_strings_are_read() {
    let file = open_string_pointers();
    let full = file.get_dyn("full").expect("full");
    let empty = file.get_dyn("empty").expect("empty");
    let tree = file.tree("tree").expect("tree");
    let whole = tree.column::<Value>("whole").expect("whole").read(..);
    let whole = whole.expect("whole");
    let column = |name: &str| {
        let c = tree.column::<Value>(name).expect(name);
        c.read(..)
            .expect(name)
            .iter()
            .map(shown)
            .collect::<Vec<_>>()
    };
    for (member, expected) in STRING_POINTERS {
        // A null `string*` is an empty string, a null `TString*` null.
        let none = match member {
            "fString" => "",
            "fTString" => "null",
            "fAfter" => "42",
            _ => "()",
        };
        assert_eq!(shown(full.get(member).expect(member)), expected, "{member}");
        assert_eq!(shown(empty.get(member).expect(member)), none, "{member}");
        for (i, value) in [expected, none].into_iter().enumerate() {
            let entry = whole[i].as_object().expect("an object");
            assert_eq!(shown(entry.get(member).expect(member)), value, "{member}");
        }
        assert_eq!(column(&format!("split.{member}")), [expected, none]);
    }
    // Maps split into their keys and their values.
    for (name, expected) in [
        ("split.fMap.second", "(m )"),
        ("split.fKeys.first", "(k)"),
        ("split.fTMap.second", "(t null)"),
    ] {
        assert_eq!(column(name), [expected, "()"], "{name}");
    }
    // Members of the objects of a vector, which ROOT writes member by
    // member; split, a column each.
    let holders = file.get_dyn("holders").expect("holders");
    assert_eq!(
        shown(holders.get("fHolders").expect("fHolders")),
        "(<h i> < null>)"
    );
    assert_eq!(column("holders.fHolders.fName"), ["(h )", "()"]);
    assert_eq!(column("holders.fHolders.fTitle"), ["(i null)", "()"]);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// They are written as ROOT 6.42 writes them: the same bytes. A vector of
/// objects is written object by object, which ROOT reads too.
#[test]
fn pointers_to_strings_are_written_back() {
    let file = open_string_pointers();
    let path = std::env::temp_dir().join(format!("rhizoid-strings-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    for name in ["full", "empty"] {
        let object = file.get_dyn(name).expect(name);
        f.put(name, &object).expect(name);
    }
    let holders = file.get_dyn("holders").expect("holders");
    f.put("holders", &holders).expect("holders");
    f.finish().expect("finish");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    for name in ["full", "empty"] {
        let raw = |f: &File| f.root().read_raw(name).expect(name);
        assert_eq!(raw(&back), raw(&file), "{name}");
    }
    let again = back.get_dyn("holders").expect("holders");
    assert_eq!(again, holders);
    assert!(back.diagnostics().is_empty(), "{:?}", back.diagnostics());
    std::fs::remove_file(&path).ok();
}

/// The message of the error writing `object` gives, which is
/// `InvalidInput`.
fn refused(object: &DynObject) -> String {
    let path = std::env::temp_dir().join(format!(
        "rhizoid-refused-{}-{}.root",
        std::process::id(),
        object.class()
    ));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let e = f.put("refused", object).expect_err("refused");
    f.abort().expect("abort");
    std::fs::remove_file(&path).ok();
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
    e.to_string()
}

/// `object` with its member `member` set to `value`.
fn with(object: &DynObject, member: &str, value: Value) -> DynObject {
    let mut object = object.clone();
    object.set(member, value);
    object
}

/// A string is a pointer to a `TString` only: where the pointer is to
/// another class (a member, an item of an array, of a collection or of a
/// list), it is refused, as ROOT would not read it. Where it is to a
/// `TString`, anything but a string or null is refused, saying so.
#[test]
fn strings_are_pointers_to_tstrings_only() {
    let string = || Value::String("x".into());
    let not_object = "expected an object or null, found string";
    // An item of a list.
    let list = DynObject::new("TList").with("fObjects", Value::List(vec![string()]));
    assert!(refused(&list).contains(not_object));
    let loops = open_pointer_loops();
    // A `TPie*` member, of an item of a `TPieSlice**` array.
    let pie = loops.get_dyn("pie").expect("pie");
    let mut slices = pie
        .get("fPieSlices")
        .and_then(Value::as_list)
        .expect("slices")
        .to_vec();
    let slice = slices[0].as_object().expect("a slice");
    slices[0] = with(slice, "fPie", string()).into();
    let e = refused(&with(&pie, "fPieSlices", Value::List(slices)));
    assert!(e.contains(not_object), "{e}");
    // An item of a `TNamed**` array; of a `TString**` one, a string.
    let object = loops.get_dyn("loops").expect("loops");
    let mut named = object
        .get("fNamed")
        .and_then(Value::as_list)
        .expect("fNamed")
        .to_vec();
    named[1] = string();
    let e = refused(&with(&object, "fNamed", Value::List(named)));
    assert!(e.contains(not_object), "{e}");
    let mut labels = object
        .get("fLabels")
        .and_then(Value::as_list)
        .expect("fLabels")
        .to_vec();
    labels[0] = Value::I32(1);
    let e = refused(&with(&object, "fLabels", Value::List(labels)));
    assert!(e.contains("expected a string or null, found i32"), "{e}");
    // An item of a `vector<PointedHit*>`.
    let pointers = open_collection_pointers().get_dyn("twice").expect("twice");
    let pointed = Value::List(vec![Value::List(vec![string()])]);
    let e = refused(&with(&pointers, "fPointed", pointed));
    assert!(e.contains(not_object), "{e}");
    // A `TString*` member, and an item of a `vector<TString*>` or the value
    // of a `map<int,TString*>`.
    let strings = open_string_pointers().get_dyn("full").expect("full");
    let e = refused(&with(&strings, "fTString", Value::I32(1)));
    assert!(e.contains("expected a string or null, found i32"), "{e}");
    let e = refused(&with(
        &strings,
        "fTStrings",
        Value::List(vec![Value::I32(1)]),
    ));
    assert!(e.contains("expected a string or null, found i32"), "{e}");
}
