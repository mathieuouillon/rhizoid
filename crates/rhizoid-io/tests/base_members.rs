//! Typed models find a member in the bases of its class: in the class,
//! then in each base in turn, its own members before its bases, as
//! `DynObject::get` does. From an object (a geometry of ROOT,
//! `tests/cross/root_geometry.C`), and from the columns of a split branch
//! and of an `RNTuple`.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{
    DynObject, Element, ErrorKind, File, FileWriter, FromDyn, ReadOptions, Root, Value,
    WriteOptions,
};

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
    let file = File::open(
        data("root_geometry.root"),
        ReadOptions::new().deep_threads(true),
    )
    .expect("open");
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
    let file = File::open(
        data("root_geometry.root"),
        ReadOptions::new().deep_threads(true),
    )
    .expect("open");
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
    let out = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut tree = out.tree::<Row>("t", TreeOptions::new()).expect("write");
    tree.extend(rows()).expect("write");
    tree.finish().expect("write");
    let mut nt = out
        .rntuple::<Row>("nt", RNTupleOptions::new())
        .expect("write");
    nt.extend(rows()).expect("write");
    nt.finish().expect("write");
    for (i, r) in rows().iter().enumerate() {
        out.put(&format!("event{i}"), &r.event).expect("write");
        out.put(&format!("twin{i}"), &r.twin).expect("write");
        out.put(&format!("shadow{i}"), &r.shadow).expect("write");
    }
    out.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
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
    let file = File::open(data("root_user_tree.root"), ReadOptions::new()).expect("open");
    let read: Vec<RootRow> = all(file.tree("t").expect("tree").rows().expect("rows"));
    let names: Vec<&str> = read.iter().map(|r| r.event.name.as_str()).collect();
    assert_eq!(names, ["ev0", "ev1", "ev2", "ev3", "ev4"]);
    for r in &read {
        assert_eq!(r.event.named.name(), r.event.name);
    }
}

/// A model of `Event` that reads only its base `Inner`.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Event")]
struct InnerOnly {
    #[root(base)]
    inner: Inner,
}

/// Records of `Event` whose first base is `base`.
fn events(base: Column) -> Column {
    Column::Struct {
        name: "Event".to_owned(),
        len: 2,
        fields: vec![(":_0".to_owned(), base)],
    }
}

/// Two records of class `name` with these fields.
fn records(name: &str, fields: Vec<(&str, Column)>) -> Column {
    Column::Struct {
        name: name.to_owned(),
        len: 2,
        fields: fields.into_iter().map(|(f, c)| (f.to_owned(), c)).collect(),
    }
}

/// A column of two `i32`s.
fn ints(values: [i32; 2]) -> Column {
    Column::Values(rhizoid_io::columnar::Scalars::I32(values.to_vec()))
}

/// A base found by its class, below another base, in objects read whole;
/// or, of records of no class, by its place.
#[test]
fn a_base_is_found_by_its_class_or_its_place() {
    let inner = |d: i32| Value::Object(Box::new(DynObject::new("Inner").with("fDepth", d)));
    let below = events(records(
        "Part",
        vec![
            (":_0", Column::Objects(vec![inner(100), inner(101)])),
            ("fId", ints([0, 1])),
        ],
    ));
    let want = |a: i32, b: i32| {
        vec![
            InnerOnly {
                inner: Inner { depth: a },
            },
            InnerOnly {
                inner: Inner { depth: b },
            },
        ]
    };
    assert_eq!(InnerOnly::from_column(below).expect("read"), want(100, 101));
    let unnamed = events(records("", vec![("fDepth", ints([5, 6]))]));
    assert_eq!(InnerOnly::from_column(unnamed).expect("read"), want(5, 6));
}

/// Fields of the same member read the first found, then the next: in
/// the record, then in each base in turn.
#[test]
fn fields_of_one_member_read_each_in_turn() {
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "Shadow")]
    struct BothIds {
        #[root(rename = "fId")]
        own: i32,
        #[root(rename = "fPartId", alias = "fId")]
        part_id: i32,
        #[root(base)]
        part: Part,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "Twin")]
    struct BothY {
        #[root(rename = "fY")]
        x: i32,
        #[root(rename = "fOtherY", alias = "fY")]
        y: i32,
    }
    let twins = records(
        "Twin",
        vec![
            ("fA", ints([0, 1])),
            (":_0", records("X", vec![("fY", ints([20, 21]))])),
            (":_1", records("Y", vec![("fY", ints([30, 31]))])),
        ],
    );
    let read = BothY::from_column(twins).expect("read");
    assert_eq!(read, [BothY { x: 20, y: 30 }, BothY { x: 21, y: 31 }]);

    let shadows = records(
        "Shadow",
        vec![
            (
                ":_0",
                records(
                    "Part",
                    vec![
                        (":_0", records("Inner", vec![("fDepth", ints([7, 8]))])),
                        ("fId", ints([40, 41])),
                    ],
                ),
            ),
            ("fId", ints([50, 51])),
        ],
    );
    let read = BothIds::from_column(shadows).expect("read");
    let part = |depth: i32, id: i32| Part {
        inner: Inner { depth },
        id,
    };
    assert_eq!(
        read,
        [
            BothIds {
                own: 50,
                part_id: 40,
                part: part(7, 40)
            },
            BothIds {
                own: 51,
                part_id: 41,
                part: part(8, 41)
            },
        ]
    );
}

/// A base below another that does not read says which, without a hint to
/// rename it: it is not a member.
#[test]
fn a_base_below_another_that_does_not_read_is_named() {
    let floats = Column::Values(rhizoid_io::columnar::Scalars::F64(vec![0.5, 1.5]));
    let below = events(records(
        "Part",
        vec![
            (":_0", records("Inner", vec![("fDepth", floats)])),
            ("fId", ints([0, 1])),
        ],
    ));
    let e = InnerOnly::from_column(below).expect_err("not an integer");
    assert_eq!(
        e.to_string(),
        "expected an integer, found f64 (in member fDepth of Inner, in member Inner of Part)"
    );
}
