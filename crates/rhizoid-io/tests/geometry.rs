//! Geometries (`TGeoManager`): objects pointing to one another, a node to
//! its volume and to the volume it is in. From ROOT
//! (`tests/cross/root_geometry.C`), and the geometries of nEXO and `EDepSim` of
//! scikit-hep-testdata (in `RHIZOID_CORPUS`, else skipped), checked against
//! what ROOT reads. With `RHIZOID_ROOT`, ROOT reads what is written.

use std::path::Path;

use rhizoid_io::{DynObject, ErrorKind, File, ObjectIndex, Value};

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
    File::open(path).expect("open")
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
            lists: [4, 4, 7, 2, 2],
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
    for n in nodes {
        let node = index.resolve(n).expect("a node");
        assert_eq!(object(&index, node.get("fMother")).id(), world.id());
    }
    // Typed models hold copies, and so no node in the volume holding it.
    let e = geometry.expanded().expect_err("a cycle");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// Written back as ROOT wrote it, byte for byte: each object once, the
/// pointers to it references.
#[test]
fn a_geometry_is_written_back() {
    let file = open();
    let path = std::env::temp_dir().join(format!("rhizoid-geometry-{}.root", std::process::id()));
    rhizoid_io::create(&path, |f| f.put("geometry", &file.get_dyn("geometry")?)).expect("write");
    let back = File::open(&path).expect("open");
    let raw = |f: &File| f.root().read_raw("geometry").expect("raw");
    assert_eq!(raw(&back), raw(&file));
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto g = f.Get<TGeoManager>(\"geometry\"); \
                 printf(\"%d %s %d;\", g->GetListOfVolumes()->GetEntries(), \
                 g->GetMasterVolume()->GetName(), g->GetMasterVolume()->GetNdaughters());",
                path.display()
            ))
            .output()
            .expect("run root");
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(out.contains("4 World 3;"), "{out}");
    }
    std::fs::remove_file(&path).ok();
}

fn corpus(name: &str) -> Option<File> {
    let path = Path::new(&std::env::var_os("RHIZOID_CORPUS")?).join(name);
    path.exists().then(|| File::open(path).expect("open"))
}

/// nEXO's geometry (`uproot-issue475.root`, `uproot-issue475b.root`):
/// 72 objects deep, read as ROOT reads it, and written back as ROOT wrote
/// it.
#[test]
fn nexo_geometries_are_read() {
    for name in ["uproot-issue475.root", "uproot-issue475b.root"] {
        let Some(file) = corpus(name) else {
            continue;
        };
        let geometry = file.get_dyn("nEXOGeometry").expect("geometry");
        let facts = facts(&geometry);
        assert_eq!(facts.lists, [47, 154, 842, 28, 28], "{name}");
        assert_eq!((facts.top.as_str(), facts.placed), ("/nEXO", 142_869));
        assert_eq!(
            facts.first[2],
            (
                "/nEXO/TPCExternals/Cryopit".to_owned(),
                "TGeoCompositeShape".to_owned(),
                "/nEXO/TPCExternals/CryopitRoomSolid".to_owned(),
                1
            )
        );
        assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
        let path = std::env::temp_dir().join(format!("rhizoid-nexo-{}.root", std::process::id()));
        rhizoid_io::create(&path, |f| f.put("nEXOGeometry", &geometry)).expect("write");
        let back = File::open(&path).expect("open");
        let raw = |f: &File| f.root().read_raw("nEXOGeometry").expect("raw");
        assert_eq!(raw(&back), raw(&file), "{name}");
        std::fs::remove_file(&path).ok();
    }
}

/// The geometry of `EDepSim` (`uproot-issue510b.root`): 8.5 MB, 88 objects deep,
/// read as ROOT reads it, and written back as ROOT wrote it.
#[test]
fn an_edepsim_geometry_is_read() {
    let Some(file) = corpus("uproot-issue510b.root") else {
        return;
    };
    let geometry = file.get_dyn("EDepSimGeometry").expect("geometry");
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
    rhizoid_io::create(&path, |f| f.put("EDepSimGeometry", &geometry)).expect("write");
    let back = File::open(&path).expect("open");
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
