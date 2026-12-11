//! Geometries (`TGeoManager`): objects pointing to one another, a node to
//! its volume and to the volume it is in. From ROOT
//! (`tests/cross/root_geometry.C`), and the geometries of nEXO and `EDepSim` of
//! scikit-hep-testdata (in `RHIZOID_CORPUS`'s `geometries`, else skipped, unless `RHIZOID_CORPUS_REQUIRED` is set), checked against
//! what ROOT reads (`tests/cross/root_geometry_facts.C` prints the numbers
//! asserted; ROOT counts two matrices more, its own). With `RHIZOID_ROOT`,
//! ROOT reads what is written.

use std::path::Path;

use rhizoid_io::{
    DynObject, ErrorKind, File, FileWriter, ObjectIndex, ReadLimits, ReadOptions, Value,
    WriteOptions,
};

#[path = "support/corpus.rs"]
mod corpus;

fn items<'v>(o: &'v DynObject, member: &str) -> &'v [Value] {
    o.get(member)
        .and_then(Value::as_object)
        .and_then(|l| l.get("fObjects"))
        .and_then(Value::as_list)
        .unwrap_or_default()
}

/// What ROOT says of a geometry.
#[derive(Debug, PartialEq)]
struct Facts {
    /// Volumes, shapes, matrices, materials, media.
    lists: [usize; 5],
    top: String,
    /// Nodes under the top volume, each placement counted.
    placed: usize,
    /// The first volumes: name, shape class, shape name, daughters.
    first: Vec<(String, String, String, usize)>,
}

fn object<'v>(index: &ObjectIndex<'v>, v: Option<&'v Value>) -> &'v DynObject {
    v.and_then(|v| index.resolve(v)).expect("an object")
}

fn placed(index: &ObjectIndex<'_>, volume: &DynObject) -> usize {
    items(volume, "fNodes")
        .iter()
        .map(|n| {
            let node = index.resolve(n).expect("a node");
            1 + placed(index, object(index, node.get("fVolume")))
        })
        .sum()
}

fn facts(geometry: &DynObject) -> Facts {
    let index = geometry.index();
    let name = |o: &DynObject| o.str("fName").expect("a name").to_owned();
    let lists = ["fVolumes", "fShapes", "fMatrices", "fMaterials", "fMedia"]
        .map(|member| items(geometry, member).len());
    let top = object(&index, geometry.get("fMasterVolume"));
    let first = items(geometry, "fVolumes")
        .iter()
        .take(5)
        .map(|v| {
            let v = index.resolve(v).expect("a volume");
            let shape = object(&index, v.get("fShape"));
            let nodes = items(v, "fNodes").len();
            (name(v), shape.class().to_owned(), name(shape), nodes)
        })
        .collect();
    Facts {
        lists,
        top: name(top),
        placed: placed(&index, top),
        first,
    }
}

fn open() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_geometry.root");
    File::open(path, ReadOptions::new().deep_threads(true)).expect("open")
}

fn volume(name: &str, shape: &str, nodes: usize) -> (String, String, String, usize) {
    (name.to_owned(), shape.to_owned(), name.to_owned(), nodes)
}

/// As ROOT reads it (`gGeoManager->GetListOfVolumes()`, … ; ROOT adds two
/// matrices of its own as it closes the geometry, which the file has not).
#[test]
fn a_geometry_is_read() {
    let file = open();
    let geometry = file.get_dyn("geometry").expect("geometry");
    assert_eq!(
        facts(&geometry),
        Facts {
            lists: [4, 4, 7, 3, 3],
            top: "World".to_owned(),
            placed: 5,
            first: vec![
                volume("World", "TGeoBBox", 3),
                volume("Tube", "TGeoTube", 1),
                volume("Ball", "TGeoSphere", 0),
                volume("Box", "TGeoBBox", 0),
            ],
        }
    );
    // The tube placed twice is one volume: the second node refers to it,
    // and every node to the volume it is in, which holds it.
    let index = geometry.index();
    let world = object(&index, geometry.get("fMasterVolume"));
    let nodes = items(world, "fNodes");
    let tube = |i: usize| {
        object(&index, Some(&nodes[i]))
            .get("fVolume")
            .expect("a volume")
    };
    let (first, second) = (tube(0), tube(1));
    assert!(matches!(second, Value::Ref(r) if r.class() == "TGeoVolume"));
    assert_eq!(index.resolve(first), index.resolve(second));
    assert!(world.id().is_some());
    assert_eq!(geometry.get("fNNodes").and_then(Value::as_i64), Some(6));
    for n in nodes {
        let node = index.resolve(n).expect("a node");
        assert_eq!(object(&index, node.get("fMother")).id(), world.id());
    }
    // Air, a mixture by weight, has no numbers of atoms: a null pointer.
    let air = index
        .items(&geometry, "fMaterials")
        .expect("materials")
        .into_iter()
        .find(|m| m.str("fName").ok() == Some("Air"))
        .expect("air");
    assert_eq!(air.class(), "TGeoMixture");
    assert_eq!(air.get("fNatoms"), Some(&Value::Null));
    assert!(matches!(air.get("fWeights"), Some(Value::Array(w)) if w.len() == 2));
    // Typed models hold copies, and so no node in the volume holding it.
    let e = geometry.expanded().expect_err("a cycle");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// Written back as ROOT wrote it, byte for byte: each object once, the
/// pointers to it references. A volume renamed is written so, and ROOT
/// reads both as it read the fixture, the name changed.
#[test]
fn a_geometry_is_written_back() {
    let file = open();
    let path = std::env::temp_dir().join(format!("rhizoid-geometry-{}.root", std::process::id()));
    let mut renamed = file.get_dyn("geometry").expect("geometry");
    assert!(rename(&mut renamed, "Ball", "Marble"));
    let f = FileWriter::create(&path, WriteOptions::new().deep_threads(true)).expect("write");
    f.put("geometry", &file.get_dyn("geometry").expect("write"))
        .expect("write");
    f.put("renamed", &renamed).expect("write");
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new().deep_threads(true)).expect("open");
    let raw = |f: &File| f.root().read_raw("geometry").expect("raw");
    assert_eq!(raw(&back), raw(&file));
    let read = back.get_dyn("renamed").expect("renamed");
    assert_eq!(facts(&read).first[2].0, "Marble");
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); for (auto k : {{\"geometry\", \"renamed\"}}) {{ \
                 auto g = (TGeoManager*)f.Get(k); auto v = g->GetListOfVolumes(); \
                 printf(\"%d %d %d %d %s %s %s %d %d %d;\", v->GetEntries(), \
                 g->GetListOfShapes()->GetEntries(), g->GetListOfMaterials()->GetEntries(), \
                 g->GetListOfMedia()->GetEntries(), g->GetMasterVolume()->GetName(), \
                 v->At(2)->GetName(), ((TGeoVolume*)v->At(1))->GetShape()->ClassName(), \
                 g->GetMasterVolume()->GetNdaughters(), g->GetListOfMatrices()->GetEntries(), \
                 g->GetNNodes()); }}",
                path.display()
            ))
            .output()
            .expect("run root");
        let out = String::from_utf8_lossy(&run.stdout);
        // ROOT adds two matrices of its own to the 7 written.
        assert!(out.contains("4 4 3 3 World Ball TGeoTube 3 9 6;"), "{out}");
        assert!(
            out.contains("4 4 3 3 World Marble TGeoTube 3 9 6;"),
            "{out}"
        );
    }
    std::fs::remove_file(&path).ok();
}

/// The names of an object's members, those of its bases too, which `set`
/// replaces where they are.
fn names(o: &DynObject, out: &mut Vec<String>) {
    o.bases().iter().for_each(|b| names(b, out));
    out.extend(o.members().map(|(n, _)| n.to_owned()));
}

/// Renames the volume `from` of a geometry, where it is read first:
/// wherever it is.
fn rename(o: &mut DynObject, from: &str, to: &str) -> bool {
    if o.class() == "TGeoVolume" && o.str("fName").ok() == Some(from) {
        o.set("fName", to);
        return true;
    }
    let mut all = Vec::new();
    names(o, &mut all);
    for name in all {
        let Some(mut v) = o.get(&name).cloned() else {
            continue;
        };
        if rename_in(&mut v, from, to) {
            o.set(name, v);
            return true;
        }
    }
    false
}

fn rename_in(v: &mut Value, from: &str, to: &str) -> bool {
    match v {
        Value::Object(o) => rename(o, from, to),
        Value::List(items) => items.iter_mut().any(|i| rename_in(i, from, to)),
        _ => false,
    }
}

/// ROOT maps an entry's object first: a pie's slices, in an entry of a
/// branch of pies, point to it as a key's do.
#[test]
fn entries_refer_to_their_own_object() {
    let file = open();
    let tree = file.tree("pies").expect("tree");
    let rhizoid_io::columnar::Column::Objects(entries) = tree.read("pie", ..).expect("read") else {
        unreachable!("objects")
    };
    for (i, entry) in entries.iter().enumerate() {
        let pie = entry.as_object().expect("a pie");
        assert_eq!(pie.id(), Some(0));
        let index = pie.index();
        let slices = index.items(pie, "fPieSlices").expect("slices");
        assert_eq!(slices.len(), 3);
        assert_eq!(
            slices[0].f64("fValue").expect("a value"),
            f64::from(u8::try_from(i).expect("small") + 1)
        );
        for slice in slices {
            assert!(std::ptr::eq(
                index.follow(slice, "fPie").expect("its pie"),
                pie
            ));
        }
    }
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// A geometry of the corpus: in its `geometries` folder (as
/// `tests/cross/fetch_corpus.py` puts them), or in it. With
/// `RHIZOID_CORPUS_REQUIRED`, one missing is an error. Its volumes and
/// nodes nest deep: read on threads of rhizoid's own.
fn geometry(name: &str) -> Option<File> {
    let options = ReadOptions::new().deep_threads(true);
    corpus::file(name, &["geometries"]).map(|p| File::open(p, options).expect("open"))
}

/// The threads reading `key` of the corpus's `name` starts: the fewest
/// [`ReadLimits::max_deep_threads`] it reads under. Printed, and far below
/// the default limit (131 072), which the read is under.
#[expect(
    clippy::print_stderr,
    reason = "says how many threads a geometry takes"
)]
fn threads_to_read(name: &str, key: &str) {
    let path = corpus::file(name, &["geometries"]).expect("in the corpus");
    let reads = |most: u32| {
        let options = ReadOptions::new()
            .deep_threads(true)
            .limits(ReadLimits::new().max_deep_threads(most));
        let read = File::open(&path, options).expect("open").get_dyn(key);
        if let Err(e) = &read {
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
        }
        read.is_ok()
    };
    // Doubled until it reads, then halved between what does not and what
    // does.
    let (mut no, mut yes) = (0, 0);
    if !reads(0) {
        yes = 1;
        while !reads(yes) {
            no = yes;
            yes *= 2;
        }
        while yes - no > 1 {
            let mid = no + (yes - no) / 2;
            if reads(mid) {
                yes = mid;
            } else {
                no = mid;
            }
        }
    }
    eprintln!("{name}: `{key}` read on {yes} threads of rhizoid's own");
    assert!(yes <= (1 << 17) / 16, "{name}: {yes} threads");
}

/// nEXO's geometry (`uproot-issue475.root`, `uproot-issue475b.root`):
/// 72 objects deep, read as ROOT reads it, and written back as ROOT wrote
/// it.
#[test]
fn nexo_geometries_are_read() {
    for name in ["uproot-issue475.root", "uproot-issue475b.root"] {
        let Some(file) = geometry(name) else {
            continue;
        };
        let geometry = file.get_dyn("nEXOGeometry").expect("geometry");
        threads_to_read(name, "nEXOGeometry");
        let facts = facts(&geometry);
        assert_eq!(facts.lists, [47, 154, 842, 28, 28], "{name}");
        assert_eq!(
            (facts.top.as_str(), facts.placed),
            ("/nEXO", 142_869),
            "{name}"
        );
        assert_eq!(
            facts.first[2],
            (
                "/nEXO/TPCExternals/Cryopit".to_owned(),
                "TGeoCompositeShape".to_owned(),
                "/nEXO/TPCExternals/CryopitRoomSolid".to_owned(),
                1
            )
        );
        assert!(
            file.diagnostics().is_empty(),
            "{name}: {:?}",
            file.diagnostics()
        );
        let path = std::env::temp_dir().join(format!("rhizoid-nexo-{}.root", std::process::id()));
        let f = FileWriter::create(&path, WriteOptions::new().deep_threads(true)).expect("write");
        f.put("nEXOGeometry", &geometry).expect("write");
        f.finish().expect("write");
        let back = File::open(&path, ReadOptions::new().deep_threads(true)).expect("open");
        let raw = |f: &File| f.root().read_raw("nEXOGeometry").expect("raw");
        assert_eq!(raw(&back), raw(&file), "{name}");
        std::fs::remove_file(&path).ok();
    }
}

/// The geometry of `EDepSim` (`uproot-issue510b.root`, 13 MB): an object of
/// 8.5 MB, 88 objects deep,
/// read as ROOT reads it, and written back as ROOT wrote it.
#[test]
fn an_edepsim_geometry_is_read() {
    let Some(file) = geometry("uproot-issue510b.root") else {
        return;
    };
    let geometry = file.get_dyn("EDepSimGeometry").expect("geometry");
    threads_to_read("uproot-issue510b.root", "EDepSimGeometry");
    let facts = facts(&geometry);
    assert_eq!(facts.lists, [10_504, 10_538, 10_605, 14, 14]);
    assert_eq!((facts.top.as_str(), facts.placed), ("volWorld_PV", 10_503));
    let shapes: Vec<&str> = facts.first.iter().map(|v| v.1.as_str()).collect();
    assert_eq!(
        shapes,
        [
            "TGeoBBox",
            "TGeoCompositeShape",
            "TGeoCompositeShape",
            "TGeoBBox",
            "TGeoBBox"
        ]
    );
    assert_eq!(facts.first[2].0, "volDetEnclosure_PV");
    assert_eq!(facts.first[2].3, 6);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    let path = std::env::temp_dir().join(format!("rhizoid-edepsim-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new().deep_threads(true)).expect("write");
    f.put("EDepSimGeometry", &geometry).expect("write");
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new().deep_threads(true)).expect("open");
    let raw = |f: &File| f.root().read_raw("EDepSimGeometry").expect("raw");
    assert!(raw(&back) == raw(&file), "not as ROOT wrote it");
    std::fs::remove_file(&path).ok();
}

/// ROOT maps the objects of a tree entry by entry: in each entry of a
/// list holding an object twice, the second is a reference to the first of
/// that entry.
#[test]
fn references_are_entry_by_entry() {
    let file = open();
    let tree = file.tree("lists").expect("tree");
    let column = tree.read("list", ..).expect("read");
    let rhizoid_io::columnar::Column::Objects(entries) = column else {
        unreachable!("objects")
    };
    assert_eq!(entries.len(), 3);
    for (i, entry) in entries.iter().enumerate() {
        let list = entry.as_object().expect("a list");
        let items = list
            .get("fObjects")
            .and_then(Value::as_list)
            .expect("items");
        let index = entry.index();
        let names: Vec<&str> = items
            .iter()
            .map(|v| {
                index
                    .resolve(v)
                    .expect("an object")
                    .str("fName")
                    .expect("name")
            })
            .collect();
        assert_eq!(names, [format!("a{i}"), format!("b{i}"), format!("a{i}")]);
        assert!(matches!(&items[2], Value::Ref(_)));
        // Copies, as a typed model takes them.
        let copies = entry.expanded().expect("copies");
        let items = copies.as_object().and_then(|l| l.get("fObjects"));
        let items = items.and_then(Value::as_list).expect("items");
        assert_eq!(items[2], items[0]);
    }
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// A circular tree keeps its last entries, which ROOT moves to the start
/// of their basket: their tags count from where they were written
/// (`fDisplacement`), and their references resolve so.
#[test]
fn moved_entries_count_from_where_they_were_written() {
    let file = open();
    let tree = file.tree("circular").expect("tree");
    let rhizoid_io::columnar::Column::Objects(entries) = tree.read("list", ..).expect("read")
    else {
        unreachable!("objects")
    };
    let names: Vec<Vec<&str>> = entries
        .iter()
        .map(|entry| {
            let list = entry.as_object().expect("a list");
            let index = entry.index();
            let items = index.items(list, "fObjects").expect("items");
            items
                .iter()
                .map(|o| o.str("fName").expect("a name"))
                .collect()
        })
        .collect();
    assert_eq!(names, [["a1", "a1"], ["a2", "a2"]]);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// In the entries of a member of a split object (a pointer to a list),
/// ROOT maps the object holding the member first: the entry does not hold
/// it, and a pointer to it is null, said so. The list's own objects are
/// references as anywhere (`tests/cross/root_holders.C`).
#[test]
fn pointers_to_the_holder_of_a_member_are_null() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_holders.root");
    let file = File::open(path, ReadOptions::new().deep_threads(true)).expect("open");
    let tree = file.tree("holders").expect("tree");
    let branch = tree
        .branches()
        .iter()
        .flat_map(rhizoid_io::tree::Branch::branches)
        .find(|b| b.name().ends_with("fList"))
        .expect("fList")
        .name()
        .to_owned();
    let rhizoid_io::columnar::Column::Objects(entries) = tree.read(&branch, ..).expect("read")
    else {
        unreachable!("objects")
    };
    for (i, entry) in entries.iter().enumerate() {
        let list = entry.as_object().expect("a list");
        let items = list
            .get("fObjects")
            .and_then(Value::as_list)
            .expect("items");
        assert_eq!(items.len(), 3);
        let first = items[0].as_object().expect("an object");
        assert_eq!(first.str("fName").expect("a name"), format!("a{i}"));
        assert_eq!(
            items[1].as_object_ref().map(rhizoid_io::ObjectRef::id),
            first.id()
        );
        assert!(first.id().is_some());
        assert_eq!(items[2], Value::Null);
    }
    let said = file.diagnostics();
    assert!(
        said.iter()
            .any(|d| d.to_string().contains("holding the member")),
        "{said:?}"
    );
}

/// A typed model of a pie: its slices, without their pointer back.
#[cfg(feature = "derive")]
#[derive(rhizoid_io::Root, Debug, PartialEq)]
#[root(class = "TPieSlice", version = 1)]
struct Slice {
    #[root(rename = "fValue")]
    value: f64,
}

#[cfg(feature = "derive")]
#[derive(rhizoid_io::Root, Debug, PartialEq)]
#[root(class = "TPie", version = 1)]
struct Pie {
    #[root(rename = "fPieSlices")]
    slices: Vec<Slice>,
}

/// A row of the tree of pies.
#[cfg(feature = "derive")]
#[derive(rhizoid_io::Root, Debug, PartialEq)]
struct PieRow {
    pie: Pie,
}

/// Typed models take copies of what is referred to, and a pointer to an
/// object around it (a slice's pie) as null: a pie reads, from an entry
/// as from a key. `expanded()` itself refuses such a pointer.
#[cfg(feature = "derive")]
#[test]
fn typed_models_read_pointers_around_them_as_null() {
    let file = open();
    let tree = file.tree("pies").expect("tree");
    let pies: Vec<Pie> = tree
        .rows::<PieRow>()
        .expect("rows")
        .map(|r| r.expect("a row").pie)
        .collect();
    let values: Vec<Vec<f64>> = pies
        .iter()
        .map(|p| p.slices.iter().map(|s| s.value).collect())
        .collect();
    assert_eq!(values, [[1.0, 2.5, 4.0], [2.0, 2.5, 4.0]]);
    let rhizoid_io::columnar::Column::Objects(entries) = tree.read("pie", ..).expect("read") else {
        unreachable!("objects")
    };
    let e = entries[0].expanded().expect_err("a cycle");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let loops = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_pointer_loops.root");
    let pie = File::open(loops, ReadOptions::new())
        .expect("open")
        .get::<Pie>("pie")
        .expect("a pie");
    assert_eq!(pie.slices.len(), 3);
}

/// A member and a base of a split object, a branch each, unsplit, that
/// point to the object they are in: ROOT maps that object first, at 1, and
/// reads the pointers as it; the entries do not hold it, and read them as
/// null, said so (`tests/cross/root_holders.C`).
#[test]
fn members_pointing_to_their_owner_read_null() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_holders.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree = file.tree("outers").expect("tree");
    let column = |name: &str| {
        let branch = tree
            .branches()
            .iter()
            .flat_map(rhizoid_io::tree::Branch::branches)
            .find(|b| b.name().ends_with(name))
            .expect(name)
            .name()
            .to_owned();
        let rhizoid_io::columnar::Column::Objects(entries) = tree.read(&branch, ..).expect("read")
        else {
            unreachable!("objects")
        };
        entries
    };
    for (i, inner) in column("fInner").iter().enumerate() {
        let inner = inner.as_object().expect("an inner");
        assert_eq!(
            inner.get("fX").and_then(Value::as_i64),
            Some(10 + i64::try_from(i).expect("small"))
        );
        assert_eq!(inner.get("fOwner"), Some(&Value::Null));
    }
    for owned in column("Owned") {
        let owned = owned.as_object().expect("a base");
        assert_eq!(owned.get("fSelf"), Some(&Value::Null));
    }
    let said = file.diagnostics();
    assert!(
        said.iter()
            .any(|d| d.to_string().contains("holding the member")),
        "{said:?}"
    );
}
