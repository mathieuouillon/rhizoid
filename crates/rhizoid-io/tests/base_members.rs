//! Typed models find a member in the bases of its class, at any depth, as
//! ROOT does: from an object (a geometry of ROOT, `tests/cross/root_geometry.C`),
//! and from the columns of a split branch and of an `RNTuple`.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::objects::Named;
use rhizoid_io::{DynObject, File, FromDyn, Root};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// A node, its name read through `TGeoNode` from its `TNamed`.
#[derive(Root, Debug, PartialEq)]
#[root(class = "TGeoNodeMatrix", version = 1)]
struct Node {
    #[root(base)]
    named: Named,
}

#[derive(Root, Debug, PartialEq)]
#[root(class = "TObjArray", version = 3)]
struct Nodes {
    #[root(rename = "fObjects")]
    objects: Vec<Node>,
}

/// A volume, its name a field of its own: in ROOT's class it is in
/// `TNamed`.
#[derive(Root, Debug, PartialEq)]
#[root(class = "TGeoVolume", version = 1)]
struct Volume {
    #[root(rename = "fName")]
    name: String,
    #[root(rename = "fNodes")]
    nodes: Nodes,
    /// In no part of the class.
    #[root(rename = "fNoSuchMember")]
    none: i32,
}

#[derive(Root, Debug, PartialEq)]
#[root(class = "TGeoManager", version = 1)]
struct Manager {
    #[root(rename = "fMasterVolume")]
    top: Volume,
}

#[test]
fn a_member_of_a_base_is_read_into_a_field() {
    let file = File::open(data("root_geometry.root")).expect("open");
    let geometry: Manager = file.get("geometry").expect("a geometry");
    assert_eq!(geometry.top.name, "World");
    assert_eq!(geometry.top.none, 0);
    let names: Vec<&str> = geometry
        .top
        .nodes
        .objects
        .iter()
        .map(|n| n.named.name())
        .collect();
    assert_eq!(names, ["Tube_1", "Tube_2", "Box_1"]);
}

/// The class's own member first, then the bases in streaming order.
#[test]
fn the_first_member_found_is_read() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "C")]
    struct C {
        x: i32,
        y: i32,
    }
    let a = DynObject::new("A").with("x", 1).with("y", 2);
    let b = DynObject::new("B").with("y", 3);
    let c = DynObject::new("C")
        .with_base(DynObject::new("D").with_base(a))
        .with_base(b)
        .with("x", 4);
    assert_eq!(C::from_dyn(&c).expect("read"), C { x: 4, y: 2 });
}

/// `Event : Part : Inner`, and a model of it whose fields are members of
/// `Part` and of `Inner`.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Inner", rename_all = "root")]
struct Inner {
    depth: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Part", rename_all = "root")]
struct Part {
    #[root(base)]
    inner: Inner,
    id: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Event", rename_all = "root")]
struct Event {
    #[root(base)]
    part: Part,
    run: i32,
}

#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct Flat {
    /// Its columns stay for the fields below.
    #[root(base)]
    part: Part,
    #[root(rename = "fId")]
    id: i32,
    #[root(rename = "fDepth")]
    depth: i32,
    #[root(rename = "fRun")]
    run: i32,
    #[root(rename = "fNoSuchMember")]
    none: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Row {
    event: Event,
}

#[derive(Root, Debug, PartialEq)]
struct FlatRow {
    event: Flat,
}

/// A model of `Event` with its base below `Part`.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct Deep {
    #[root(base)]
    inner: Inner,
    #[root(rename = "fRun")]
    run: i32,
}

#[derive(Root, Debug, PartialEq)]
struct DeepRow {
    event: Deep,
}

fn rows() -> Vec<Row> {
    (0..4)
        .map(|i| Row {
            event: Event {
                part: Part {
                    inner: Inner { depth: 100 + i },
                    id: i,
                },
                run: 10 + i,
            },
        })
        .collect()
}

fn check(read: &[FlatRow]) {
    assert_eq!(read.len(), 4);
    for (i, r) in (0..).zip(read) {
        let e = &r.event;
        assert_eq!((e.id, e.depth, e.run, e.none), (i, 100 + i, 10 + i, 0));
        assert_eq!(
            e.part,
            rows()[usize::try_from(i).expect("small")].event.part
        );
    }
}

#[test]
fn a_member_of_a_base_is_read_from_its_columns() {
    let dir = std::env::temp_dir().join(format!("rhizoid-bases-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let path = dir.join("events.root");
    rhizoid_io::create(&path, |f| {
        let mut t = f.tree::<Row>("t")?;
        t.extend(rows())?;
        t.finish()?;
        let mut nt = f.rntuple::<Row>("nt")?;
        nt.extend(rows())?;
        nt.finish()
    })
    .expect("write");
    let file = File::open(&path).expect("open");
    let from_tree: Vec<FlatRow> = file
        .tree("t")
        .expect("tree")
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    check(&from_tree);
    let from_rntuple: Vec<FlatRow> = file
        .rntuple("nt")
        .expect("rntuple")
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    check(&from_rntuple);
    let deep = |rows: Vec<DeepRow>| -> Vec<(i32, i32)> {
        rows.iter()
            .map(|r| (r.event.inner.depth, r.event.run))
            .collect()
    };
    let want: Vec<(i32, i32)> = (0..4).map(|i| (100 + i, 10 + i)).collect();
    let tree = file.tree("t").expect("tree");
    let rows = tree.rows().expect("rows").collect::<Result<_, _>>();
    assert_eq!(deep(rows.expect("read")), want);
    let nt = file.rntuple("nt").expect("rntuple");
    let rows = nt.rows().expect("rows").collect::<Result<_, _>>();
    assert_eq!(deep(rows.expect("read")), want);
    std::fs::remove_dir_all(&dir).ok();
}

/// ROOT's split `UserEvent` (`tests/cross/user_classes.C`).
#[test]
fn a_member_of_a_base_is_read_from_root_s_split_branch() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "UserEvent", version = 3)]
    struct UserEvent {
        #[root(rename = "fName")]
        name: String,
        #[root(base)]
        named: Named,
    }
    #[derive(Root, Debug, PartialEq)]
    struct RootRow {
        #[root(rename = "event.")]
        event: UserEvent,
    }
    let file = File::open(data("root_user_tree.root")).expect("open");
    let read: Vec<RootRow> = file
        .tree("t")
        .expect("tree")
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    let names: Vec<&str> = read.iter().map(|r| r.event.name.as_str()).collect();
    assert_eq!(names, ["ev0", "ev1", "ev2", "ev3", "ev4"]);
    for r in &read {
        assert_eq!(r.event.named.name(), r.event.name);
    }
}
