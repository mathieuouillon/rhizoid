//! Typed models find a member in the bases of its class: in the class,
//! then in each base in turn, its own members before its bases, as
//! `DynObject::get` does. From an object (a geometry of ROOT,
//! `tests/cross/root_geometry.C`), and from the columns of a split branch
//! and of an `RNTuple`.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::objects::Named;
use rhizoid_io::{DynObject, Element, ErrorKind, File, FromDyn, Root, Value};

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

/// A base of no class of the file.
#[derive(Root, Clone, Debug, Default, PartialEq)]
#[root(class = "NoSuchBase", rename_all = "root")]
struct Other {
    z: i32,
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
    #[root(base)]
    other: Other,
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
    assert_eq!(geometry.top.other, Other::default());
    let names: Vec<&str> = geometry
        .top
        .nodes
        .objects
        .iter()
        .map(|n| n.named.name())
        .collect();
    assert_eq!(names, ["Tube_1", "Tube_2", "Box_1"]);
}

/// A field of a type the base's member does not convert to fails, the
/// message naming the base.
#[test]
fn a_member_of_a_base_of_another_type_is_refused() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "TGeoVolume", version = 1)]
    struct Volume {
        #[root(rename = "fName")]
        name: i32,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "TGeoManager", version = 1)]
    struct Manager {
        #[root(rename = "fMasterVolume")]
        top: Volume,
    }
    let file = File::open(data("root_geometry.root")).expect("open");
    let e = file.get::<Manager>("geometry").expect_err("a string");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch, "{e}");
    let said = e.to_string();
    assert!(
        said.contains("fName is a member of TNamed, a base of TGeoVolume"),
        "{said}"
    );
    assert!(said.contains("rename"), "{said}");
}

/// The class's own member first, then each base in turn, its own members
/// before its bases.
#[test]
fn the_first_member_found_is_read() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "C")]
    struct C {
        x: i32,
        y: i32,
        w: i32,
    }
    let a = DynObject::new("A").with("x", 1).with("y", 2).with("w", 6);
    let b = DynObject::new("B").with("y", 3).with("w", 7);
    let d = DynObject::new("D").with_base(a).with("y", 5);
    let c = DynObject::new("C").with_base(d).with_base(b).with("x", 4);
    assert_eq!(C::from_dyn(&c).expect("read"), C { x: 4, y: 5, w: 6 });
}

// `Event : Part : Inner`, `Twin : X, Y` (both with `fY`) and
// `Shadow : Part` (with an `fId` of its own), written by rhizoid.

#[derive(Root, Clone, Debug, Default, PartialEq)]
#[root(class = "Inner", rename_all = "root")]
struct Inner {
    depth: i32,
}

#[derive(Root, Clone, Debug, Default, PartialEq)]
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

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "X", rename_all = "root")]
struct X {
    y: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Y", rename_all = "root")]
struct Y {
    y: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Twin", rename_all = "root")]
struct Twin {
    a: i32,
    #[root(base)]
    x: X,
    #[root(base)]
    y: Y,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Shadow", rename_all = "root")]
struct Shadow {
    #[root(base)]
    part: Part,
    id: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Row {
    event: Event,
    twin: Twin,
    shadow: Shadow,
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
            twin: Twin {
                a: i,
                x: X { y: 20 + i },
                y: Y { y: 30 + i },
            },
            shadow: Shadow {
                part: Part {
                    inner: Inner { depth: 0 },
                    id: 40 + i,
                },
                id: 50 + i,
            },
        })
        .collect()
}

/// Members of `Part` and of `Inner`, the base first.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct BaseFirst {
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

/// The same, the base last, with an alias and a default through a base.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct BaseLast {
    #[root(rename = "fIdent", alias = "fId")]
    id: i32,
    #[root(rename = "fDepth")]
    depth: i32,
    #[root(rename = "fGone", default)]
    gone: i32,
    #[root(base)]
    part: Part,
}

/// Bases below others, in both orders; one of no class of the file.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct OuterFirst {
    #[root(base)]
    part: Part,
    #[root(base)]
    inner: Inner,
    #[root(base)]
    other: Other,
}

#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct InnerFirst {
    #[root(base)]
    other: Other,
    #[root(base)]
    inner: Inner,
    #[root(base)]
    part: Part,
}

#[derive(Root, Debug, PartialEq)]
#[root(class = "Twin")]
struct TwinY {
    #[root(rename = "fA")]
    a: i32,
    #[root(rename = "fY")]
    y: i32,
}

#[derive(Root, Debug, PartialEq)]
#[root(class = "Shadow")]
struct ShadowId {
    #[root(rename = "fId")]
    id: i32,
    #[root(base)]
    part: Part,
}

#[derive(Root, Debug, PartialEq)]
struct Models {
    #[root(rename = "event")]
    first: BaseFirst,
    #[root(rename = "twin")]
    twin: TwinY,
    #[root(rename = "shadow")]
    shadow: ShadowId,
}

#[derive(Root, Debug, PartialEq)]
struct MoreModels {
    #[root(rename = "event")]
    last: BaseLast,
}

#[derive(Root, Debug, PartialEq)]
struct BaseModels {
    #[root(rename = "event")]
    outer_first: OuterFirst,
}

#[derive(Root, Debug, PartialEq)]
struct OtherBaseModels {
    #[root(rename = "event")]
    inner_first: InnerFirst,
}

/// What each model reads, from objects or from columns.
fn check(models: &[Models], more: &[MoreModels], bases: &[BaseModels], others: &[OtherBaseModels]) {
    let written = rows();
    assert_eq!(models.len(), written.len());
    for (i, w) in written.iter().enumerate() {
        let (m, l) = (&models[i], &more[i].last);
        let part = &w.event.part;
        assert_eq!(
            m.first,
            BaseFirst {
                part: part.clone(),
                id: part.id,
                depth: part.inner.depth,
                run: w.event.run,
                none: 0,
            }
        );
        assert_eq!(
            *l,
            BaseLast {
                id: part.id,
                depth: part.inner.depth,
                gone: 0,
                part: part.clone(),
            }
        );
        // `X`'s, the first base.
        assert_eq!(
            m.twin,
            TwinY {
                a: w.twin.a,
                y: w.twin.x.y
            }
        );
        // `Shadow`'s own, not its `Part`'s.
        assert_eq!(m.shadow.id, w.shadow.id);
        assert_eq!(m.shadow.part, w.shadow.part);
        let o = &bases[i].outer_first;
        assert_eq!(
            (&o.part, &o.inner, &o.other),
            (part, &part.inner, &Other::default())
        );
        let o = &others[i].inner_first;
        assert_eq!(
            (&o.part, &o.inner, &o.other),
            (part, &part.inner, &Other::default())
        );
    }
}

/// A field of another type than its base's member.
#[derive(Root, Debug)]
#[root(class = "Event")]
struct Wrong {
    #[root(rename = "fDepth")]
    depth: String,
}
#[derive(Root, Debug)]
struct WrongRow {
    event: Wrong,
}

/// A model of `Event` read from a base of objects.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct Read {
    #[root(rename = "fId")]
    id: i32,
    #[root(rename = "fDepth")]
    depth: i32,
    #[root(base)]
    inner: Inner,
    #[root(base)]
    other: Other,
}

fn all<R: Root>(rows: impl Iterator<Item = rhizoid_io::Result<R>>) -> Vec<R> {
    rows.collect::<Result<_, _>>().expect("read")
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
        nt.finish()?;
        for (i, r) in rows().iter().enumerate() {
            f.put(&format!("event{i}"), &r.event)?;
            f.put(&format!("twin{i}"), &r.twin)?;
            f.put(&format!("shadow{i}"), &r.shadow)?;
        }
        Ok::<(), rhizoid_io::Error>(())
    })
    .expect("write");
    let file = File::open(&path).expect("open");
    let tree = file.tree("t").expect("tree");
    check(
        &all(tree.rows().expect("rows")),
        &all(tree.rows().expect("rows")),
        &all(tree.rows().expect("rows")),
        &all(tree.rows().expect("rows")),
    );
    let nt = file.rntuple("nt").expect("rntuple");
    check(
        &all(nt.rows().expect("rows")),
        &all(nt.rows().expect("rows")),
        &all(nt.rows().expect("rows")),
        &all(nt.rows().expect("rows")),
    );
    // The objects read alike.
    let get = |i: usize| {
        let key = |name: &str| format!("{name}{i}");
        let models = Models {
            first: file.get(&key("event")).expect("event"),
            twin: file.get(&key("twin")).expect("twin"),
            shadow: file.get(&key("shadow")).expect("shadow"),
        };
        let more = MoreModels {
            last: file.get(&key("event")).expect("event"),
        };
        let bases = BaseModels {
            outer_first: file.get(&key("event")).expect("event"),
        };
        let others = OtherBaseModels {
            inner_first: file.get(&key("event")).expect("event"),
        };
        (models, more, bases, others)
    };
    let (mut models, mut more, mut bases, mut others) = (vec![], vec![], vec![], vec![]);
    for i in 0..4 {
        let (m, l, b, o) = get(i);
        models.push(m);
        more.push(l);
        bases.push(b);
        others.push(o);
    }
    check(&models, &more, &bases, &others);
    // A field of another type than its base's member.
    let e = tree
        .rows::<WrongRow>()
        .and_then(|mut rows| rows.next().expect("a row"))
        .expect_err("a number");
    assert!(
        e.to_string()
            .contains("fDepth is a member of Inner, a base of Event"),
        "{e}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A base read whole (of a streamer of its own, not split): its members
/// are looked up object by object.
#[test]
fn a_member_of_a_base_of_objects_is_read() {
    let part = |i: i32| {
        DynObject::new("Part")
            .with_base(DynObject::new("Inner").with("fDepth", 100 + i))
            .with("fId", i)
    };
    let column = Column::Struct {
        name: "Event".to_owned(),
        len: 2,
        fields: vec![(
            ":_0".to_owned(),
            Column::Objects(vec![
                Value::Object(Box::new(part(0))),
                Value::Object(Box::new(part(1))),
            ]),
        )],
    };
    let read = Read::from_column(column).expect("read");
    let want: Vec<Read> = (0..2)
        .map(|i| Read {
            id: i,
            depth: 100 + i,
            inner: Inner { depth: 100 + i },
            other: Other::default(),
        })
        .collect();
    assert_eq!(read, want);
}

/// ROOT's split `UserEvent` (`tests/cross/user_classes.C`): its `TNamed`'s
/// members are a base's columns. Reads empty names before the fix.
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
    let read: Vec<RootRow> = all(file.tree("t").expect("tree").rows().expect("rows"));
    let names: Vec<&str> = read.iter().map(|r| r.event.name.as_str()).collect();
    assert_eq!(names, ["ev0", "ev1", "ev2", "ev3", "ev4"]);
    for r in &read {
        assert_eq!(r.event.named.name(), r.event.name);
    }
}
