//! A class written with the members of a base as its own, where the file
//! or ROOT describes it with that base, is refused at any version: without
//! the class's dictionary, ROOT reads the objects of one of the layouts
//! empty. The base is modelled with `#[root(base)]`. The reverse is
//! refused too: a class written with a base where the file has the base's
//! members as its own.
//!
//! `root_user.root` (`tests/cross/user_classes.C`) has `UserEvent`
//! (version 3, deriving from `TNamed`) and `Hit` (version 1, from
//! `TObject`); `root_flat_hit.root` (`tests/cross/root_flat_hit.C`) has
//! `Hit` version 1 with `TObject`'s members as its own;
//! `TParameter<double>` and `TAttLine` are described by ROOT.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::objects::{Named, Object};
use rhizoid_io::{File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

mod support;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use support::aclic::{BuildDir, slashes};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// A file of its own for each test, removed when the test ends.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
        let name = format!("rhizoid-bases-as-members-{}-{tag}.root", std::process::id());
        Self(std::env::temp_dir().join(name))
    }

    /// A copy of `root_user.root`, to update.
    fn user(tag: &str) -> Self {
        let t = Self::new(tag);
        std::fs::copy(data("root_user.root"), &t.0).expect("copy");
        t
    }

    /// A copy of `root_flat_hit.root`, to update.
    fn flat(tag: &str) -> Self {
        let t = Self::new(tag);
        std::fs::copy(data("root_flat_hit.root"), &t.0).expect("copy");
        t
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// `Hit` with `TObject`'s members as its own.
#[derive(Root, Clone)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct FlatHit {
    #[root(rename = "fUniqueID")]
    unique_id: u32,
    bits: u32,
    id: i32,
    e: [f32; 3],
}

fn flat_hit() -> FlatHit {
    FlatHit {
        unique_id: 9,
        bits: 0x0300_0000,
        id: 42,
        e: [1.0, 2.0, 3.0],
    }
}

/// The same at a version the file does not have.
#[derive(Root)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct FlatHit2 {
    #[root(rename = "fUniqueID")]
    unique_id: u32,
    bits: u32,
    id: i32,
    e: [f32; 3],
}

/// `Hit` at version 2 as a later program would declare it: its base
/// modelled, a member added.
#[derive(Root)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct Hit2 {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
    charge: i16,
}

/// `Hit` at version 3: its members in another order, of other types.
#[derive(Root)]
#[root(class = "Hit", version = 3, rename_all = "root")]
struct Hit3 {
    #[root(base)]
    object: Object,
    e: [f64; 3],
    id: i64,
}

/// `UserEvent` with `TNamed`'s members as its own, at a later version.
#[derive(Root)]
#[root(class = "UserEvent", version = 4, rename_all = "root")]
struct FlatEvent {
    name: String,
    title: String,
    run: i32,
}

fn flat_event() -> FlatEvent {
    FlatEvent {
        name: "flat".into(),
        title: "a flat event".into(),
        run: 1,
    }
}

/// The message of a class refused for `what`, a base as members of the
/// file's description, `base` being the base: why, and what to do.
fn refused(what: &str, base: &str) -> String {
    let model = match base {
        "TNamed" => " (`rhizoid_io::objects::Named`)",
        "TObject" => " (`rhizoid_io::objects::Object`)",
        _ => "",
    };
    format!(
        "{what}: without the class's dictionary, ROOT reads the objects of one of the two \
         layouts empty (with the dictionary of the layout with the base, it reads both right); \
         model the base as a field of class {base} marked `#[root(base)]`{model}, \
         not as its members"
    )
}

fn hit() -> String {
    refused(
        "class Hit version 1 has `fUniqueID: unsigned int` as a member of its own, where this \
         file's description of version 1 has it in its base TObject",
        "TObject",
    )
}

fn event() -> String {
    refused(
        "class UserEvent version 4 has `fName: TString` as a member of its own, where this \
         file's description of version 3 has it in its base TNamed",
        "TNamed",
    )
}

/// At the version the file has, the base is named, not the layouts: a
/// new `version` would not make it right.
#[test]
fn a_base_as_members_is_refused_at_the_files_version() {
    let t = Temp::user("same");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f.put("flat", &flat_hit()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported);
    assert_eq!(e.to_string(), format!("{} (in key `flat`)", hit()));
}

#[test]
fn a_base_as_members_is_refused_at_another_version() {
    let t = Temp::user("other");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f.put("flat", &flat_event()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{} (in key `flat`)", event()));
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .put(
            "flat",
            &FlatHit2 {
                unique_id: 9,
                bits: 0,
                id: 1,
                e: [0.0; 3],
            },
        )
        .expect_err("refused");
    f.abort().expect("abort");
    let what = "class Hit version 2 has `fUniqueID: unsigned int` as a member of its own, \
                where this file's description of version 1 has it in its base TObject";
    let expected = refused(what, "TObject");
    assert_eq!(e.to_string(), format!("{expected} (in key `flat`)"));
}

/// A row of a tree, its hits a branch of `Hit` objects.
#[derive(Root)]
struct Row {
    hit: FlatHit,
}

#[test]
fn a_tree_of_a_base_as_members_is_refused() {
    let t = Temp::user("tree");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .tree::<Row>("t", TreeOptions::new())
        .and_then(|mut tree| {
            tree.extend([Row { hit: flat_hit() }])?;
            tree.finish()
        })
        .expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{} (in key `t`)", hit()));
}

/// The description comes from a file copied in, before or after.
#[test]
fn a_base_as_members_is_refused_beside_a_copied_class() {
    let user = File::open(data("root_user.root"), ReadOptions::new()).expect("open");
    let t = Temp::new("copied");
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    f.copy_from(&user, "ev0").expect("write");
    let e = f.put("flat", &flat_event()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{} (in key `flat`)", event()));
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    f.put("flat", &flat_event()).expect("write");
    let e = f.copy_from(&user, "ev0").expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{} (in key `ev0`)", event()));
}

/// A tag, its base modelled.
#[derive(Root)]
#[root(class = "Tag", version = 1, rename_all = "root")]
struct Tag {
    #[root(base)]
    named: Named,
    n: i32,
}

/// The same class, `TNamed`'s members as its own, at the next version.
#[derive(Root)]
#[root(class = "Tag", version = 2, rename_all = "root")]
struct FlatTag {
    n: i32,
    name: String,
}

/// Two classes of one name written here are refused alike, in either
/// order.
#[test]
fn a_base_as_members_is_refused_beside_one_written_here() {
    let t = Temp::new("here");
    let tag = || Tag {
        named: Named::new("tag", ""),
        n: 1,
    };
    let flat = || FlatTag {
        n: 2,
        name: "flat".into(),
    };
    let expected = refused(
        "class Tag version 2 has `fName: TString` as a member of its own, where this file's \
         description of version 1 has it in its base TNamed",
        "TNamed",
    );
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    f.put("tag", &tag()).expect("write");
    let e = f.put("flat", &flat()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{expected} (in key `flat`)"));
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    f.put("flat", &flat()).expect("write");
    let e = f.put("tag", &tag()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{expected} (in key `tag`)"));
}

/// ROOT's `TParameter<double>`, `TObject`'s members as its own.
#[derive(Root)]
#[root(class = "TParameter<double>", version = 2, rename_all = "root")]
struct FlatParameter {
    #[root(rename = "fUniqueID")]
    unique_id: u32,
    bits: u32,
    name: String,
    val: f64,
}

/// The same, its base modelled.
#[derive(Root)]
#[root(class = "TParameter<double>", version = 2, rename_all = "root")]
struct Parameter {
    #[root(base)]
    object: Object,
    name: String,
    val: f64,
}

/// ROOT's `TAttLine`, its colour wider than ROOT's.
#[derive(Root)]
#[root(class = "TAttLine", version = 2, rename_all = "root")]
struct WideLine {
    #[root(rename = "fLineColor")]
    color: i32,
    #[root(rename = "fLineStyle")]
    style: i16,
    #[root(rename = "fLineWidth")]
    width: i16,
}

/// A class of ROOT's is described by ROOT, without the file describing it:
/// a base as members is refused, and so is another layout at ROOT's
/// version.
#[test]
fn a_class_of_roots_is_written_in_its_layout() {
    let t = Temp::new("roots");
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    let e = f
        .put(
            "p",
            &FlatParameter {
                unique_id: 0,
                bits: 0x0300_0000,
                name: "p".into(),
                val: 1.5,
            },
        )
        .expect_err("refused");
    f.abort().expect("abort");
    let expected = "class TParameter<double> version 2 has `fUniqueID: unsigned int` as a member \
                    of its own, where ROOT's description of version 2 has it in its base TObject: \
                    to ROOT, that is another layout of its own class; model the base as a field \
                    of class TObject marked `#[root(base)]` (`rhizoid_io::objects::Object`), not \
                    as its members";
    assert_eq!(e.to_string(), format!("{expected} (in key `p`)"));
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    let e = f
        .put(
            "line",
            &WideLine {
                color: 1,
                style: 1,
                width: 1,
            },
        )
        .expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        "class TAttLine version 2 is ROOT's, laid out otherwise here: `fLineColor: short` in \
         ROOT's, `fLineColor: int` here; ROOT reads its own classes in its layout: lay it out as \
         ROOT does, or give it another `class` name (in key `line`)"
    );
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("written");
    f.put(
        "p",
        &Parameter {
            object: Object::default(),
            name: "p".into(),
            val: 1.5,
        },
    )
    .expect("written");
    f.finish().expect("written");
    let file = File::open(&t.0, ReadOptions::new()).expect("open");
    let p = file.get_dyn("p").expect("p");
    assert_eq!(p.f64("fVal").expect("fVal"), 1.5);
}

/// Other versions that keep the base are written beside the file's, their
/// members moved or of other types: ROOT reads one in the other by member
/// names.
#[test]
fn other_versions_with_their_base_are_written() {
    let t = Temp::user("versions");
    let object = Object {
        unique_id: 7,
        bits: 0x0300_0000,
    };
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("written");
    f.put(
        "hit3",
        &Hit3 {
            object,
            e: [1.0, 2.0, 3.0],
            id: 70,
        },
    )
    .expect("written");
    f.finish().expect("written");
    let file = File::open(&t.0, ReadOptions::new()).expect("open");
    let hit = file.get_dyn("hit3").expect("hit3");
    assert_eq!(hit.f64("fId").expect("fId"), 70.0);
}

/// What ROOT reads, without the class's dictionary, of the `Hit` of
/// `hit2` and of the one in `ev0`: their unique ID and their `fId`, by
/// the layout of the class ROOT builds from the file's descriptions.
fn root_reads(root: &str, path: &Path) -> String {
    let uid = |p: &str| {
        format!(
            "(hc->GetBaseClass(\"TObject\") ? ((TObject *){p})->GetUniqueID() : \
             *(UInt_t *)({p} + hc->GetDataMemberOffset(\"fUniqueID\")))"
        )
    };
    let id = |p: &str| format!("*(Int_t *)({p} + hc->GetDataMemberOffset(\"fId\"))");
    let macro_ = format!(
        "TFile f(\"{}\"); \
         TClass *hc = TClass::GetClass(\"Hit\"); \
         TClass *ec = TClass::GetClass(\"UserEvent\"); \
         char *h = (char *)f.GetKey(\"hit2\")->ReadObjectAny(hc); \
         char *ev = (char *)f.GetKey(\"ev0\")->ReadObjectAny(ec); \
         char *eh = ev + ec->GetDataMemberOffset(\"fHit\"); \
         printf(\"hit2 %u %d\\n\", {}, {}); \
         printf(\"ev0 %u %d\\n\", {}, {});",
        slashes(path),
        uid("h"),
        id("h"),
        uid("eh"),
        id("eh"),
    );
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(macro_)
        .output()
        .expect("run root");
    // ROOT's exit status is that of the last line run, a `printf`'s here:
    // what it read is in its output, with its errors.
    let (out, err) = (&run.stdout, &run.stderr);
    format!(
        "{}{}",
        String::from_utf8_lossy(out),
        String::from_utf8_lossy(err)
    )
}

/// Without the class's dictionary, ROOT reads the `Hit`s of both
/// versions right, the members of their `TObject` included
/// (`RHIZOID_ROOT`). When ROOT itself writes `Hit` version 2 with
/// `TObject`'s members as its own (`tests/cross/root_base_as_members.C`),
/// the layout refused here, it reads the `Hit` of version 1 empty.
#[test]
fn a_later_version_with_its_base_is_read_by_root() {
    let t = Temp::user("later");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("written");
    f.put(
        "hit2",
        &Hit2 {
            object: Object {
                unique_id: 7,
                bits: 0x0300_0000,
            },
            id: 70,
            e: [1.0, 2.0, 3.0],
            charge: -1,
        },
    )
    .expect("written");
    f.finish().expect("written");
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let ours = root_reads(&root, &t.0);
    assert!(ours.contains("hit2 7 70\nev0 9 42\n"), "{ours}");
    let flat = Temp::user("roots-flat");
    let build = BuildDir::new("base-as-members");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let run = std::process::Command::new(&root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(build.set_build_dir())
        .args(["-e", ".L tests/cross/root_base_as_members.C+", "-e"])
        .arg(format!("base_as_members_write(\"{}\");", slashes(&flat.0)))
        .current_dir(&repo)
        .output()
        .expect("run root");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let roots = root_reads(&root, &flat.0);
    assert!(roots.contains("hit2 7 70\nev0 0 0\n"), "{roots}");
}

/// An `RNTuple` of the class is refused alike: its fields are read by
/// themselves, but its classes' descriptions are written for keys and
/// trees.
#[test]
fn an_rntuple_of_a_base_as_members_is_refused() {
    let t = Temp::user("rntuple-members");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .rntuple::<Row>("nt", RNTupleOptions::new())
        .and_then(|mut nt| {
            nt.extend([Row { hit: flat_hit() }])?;
            nt.finish()
        })
        .expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.to_string(), format!("{} (in key `nt`)", hit()));
}

/// `UserEvent` with `TObject`'s members as its own: they are in the base
/// of its base `TNamed`.
#[derive(Root)]
#[root(class = "UserEvent", version = 4, rename_all = "root")]
struct FlatterEvent {
    #[root(rename = "fUniqueID")]
    unique_id: u32,
    run: i32,
}

#[test]
fn a_member_of_a_base_of_a_base_is_found() {
    let t = Temp::user("deeper");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .put(
            "flat",
            &FlatterEvent {
                unique_id: 1,
                run: 1,
            },
        )
        .expect_err("refused");
    f.abort().expect("abort");
    let expected = refused(
        "class UserEvent version 4 has `fUniqueID: unsigned int` as a member of its own, where \
         this file's description of version 3 has it in its base TNamed",
        "TNamed",
    );
    assert_eq!(e.to_string(), format!("{expected} (in key `flat`)"));
}

/// A base of the user's own.
#[derive(Root, Default)]
#[root(class = "Base", version = 1, rename_all = "root")]
struct Base {
    a: i32,
}

#[derive(Root)]
#[root(class = "Derived", version = 1, rename_all = "root")]
struct Derived {
    #[root(base)]
    base: Base,
    n: i32,
}

#[derive(Root)]
#[root(class = "Derived", version = 2, rename_all = "root")]
struct FlatDerived {
    a: i32,
    n: i32,
}

#[test]
fn a_base_of_the_users_own_as_members_is_refused() {
    let t = Temp::new("users");
    let f = FileWriter::create(&t.0, WriteOptions::new()).expect("open");
    f.put(
        "d",
        &Derived {
            base: Base::default(),
            n: 1,
        },
    )
    .expect("write");
    let e = f
        .put("flat", &FlatDerived { a: 1, n: 2 })
        .expect_err("refused");
    f.abort().expect("abort");
    let expected = refused(
        "class Derived version 2 has `fA: int` as a member of its own, where this file's \
         description of version 1 has it in its base Base",
        "Base",
    );
    assert_eq!(e.to_string(), format!("{expected} (in key `flat`)"));
}

/// `Hit` at version 2 without its base, and without its members.
#[derive(Root)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct BareHit {
    id: i32,
    e: [f32; 3],
}

/// `Tag` with a `fName` of its own beside its base's.
#[derive(Root)]
#[root(class = "Tag", version = 1, rename_all = "root")]
struct Shadow {
    #[root(base)]
    named: Named,
    name: String,
}

/// `Tag` at version 2, its own `fName` alone.
#[derive(Root)]
#[root(class = "Tag", version = 2, rename_all = "root")]
struct Own {
    name: String,
}

/// A base dropped with its members is a change between versions, as is
/// a member the other version has as its own too; objects read from a
/// file, and rhizoid's own classes, are written as they are.
#[test]
fn what_is_no_base_as_members_is_written() {
    let t = Temp::user("written");
    let user = File::open(data("root_user.root"), ReadOptions::new()).expect("open");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("written");
    f.put("bare", &BareHit { id: 1, e: [0.0; 3] })
        .expect("written");
    f.put("again", &user.get_dyn("ev0").expect("written"))
        .expect("written");
    f.put("named", &Named::new("named", "a title"))
        .expect("written");
    f.put("object", &Object::default()).expect("written");
    f.put(
        "shadow",
        &Shadow {
            named: Named::new("s", ""),
            name: "own".into(),
        },
    )
    .expect("written");
    f.put("own", &Own { name: "own".into() }).expect("written");
    f.finish().expect("written");
    let copy = Temp::new("copy-written");
    let f = FileWriter::create(&copy.0, WriteOptions::new()).expect("written");
    f.put(
        "hit",
        &Hit2 {
            object: Object::default(),
            id: 1,
            e: [0.0; 3],
            charge: 0,
        },
    )
    .expect("written");
    f.copy_from(&user, "ev0").expect("written");
    f.finish().expect("written");
    let file = File::open(&t.0, ReadOptions::new()).expect("open");
    assert_eq!(
        file.get_dyn("again")
            .expect("again")
            .f64("fRun")
            .expect("fRun"),
        100.0
    );
}

/// `Hit` at the version of `root_flat_hit.root`, its base modelled.
#[derive(Root)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit1 {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
}

fn hit2() -> Hit2 {
    Hit2 {
        object: Object {
            unique_id: 7,
            bits: 0x0300_0000,
        },
        id: 70,
        e: [1.0, 2.0, 3.0],
        charge: -1,
    }
}

/// The message of `Hit` at `version` refused beside the flat `Hit` of
/// `root_flat_hit.root`.
fn members_as_base(version: i16) -> String {
    format!(
        "class Hit version {version} has the base TObject, where this file's description of \
         version 1 has the base's member `fUniqueID: unsigned int` as its own: without the \
         class's dictionary, ROOT reads the objects of one of the two layouts empty (with the \
         dictionary of the layout with the base, it reads both right); write the \
         base's members as fields of its own, as the file does, not a `#[root(base)]` field of \
         class TObject, or write it to another file or under another `class` name"
    )
}

/// Where the file has a base's members as the class's own, the class with
/// the base is refused, at the file's version or another, written or
/// beside a copied object, in either order.
#[test]
fn a_base_whose_members_the_file_has_as_its_own_is_refused() {
    let t = Temp::flat("refused");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f.put("hit", &hit2()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        format!("{} (in key `hit`)", members_as_base(2))
    );
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .put(
            "hit",
            &Hit1 {
                object: Object::default(),
                id: 1,
                e: [0.0; 3],
            },
        )
        .expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        format!("{} (in key `hit`)", members_as_base(1))
    );
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .tree::<BasedRow>("t", TreeOptions::new())
        .and_then(|mut tree| {
            tree.extend([BasedRow { hit: hit2() }])?;
            tree.finish()
        })
        .expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        format!("{} (in key `t`)", members_as_base(2))
    );
    let flat = File::open(data("root_flat_hit.root"), ReadOptions::new()).expect("open");
    let c = Temp::new("copied-flat");
    let f = FileWriter::create(&c.0, WriteOptions::new()).expect("open");
    f.copy_from(&flat, "hit1").expect("write");
    let e = f.put("hit", &hit2()).expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        format!("{} (in key `hit`)", members_as_base(2))
    );
    let f = FileWriter::create(&c.0, WriteOptions::new()).expect("open");
    f.put("hit", &hit2()).expect("write");
    let e = f.copy_from(&flat, "hit1").expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        format!("{} (in key `hit1`)", members_as_base(2))
    );
}

/// A row of a tree of `Hit`s with their base.
#[derive(Root)]
struct BasedRow {
    hit: Hit2,
}

/// The file's layout is written beside it, at its version or another:
/// members flat beside members flat, a base beside the base. Two layouts
/// read from files are copied as they are.
#[test]
fn a_layout_like_the_files_is_written() {
    let t = Temp::flat("flat");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("written");
    f.put("same", &flat_hit()).expect("written");
    f.put(
        "flat",
        &FlatHit2 {
            unique_id: 5,
            bits: 0x0300_0000,
            id: 50,
            e: [4.0, 5.0, 6.0],
        },
    )
    .expect("written");
    f.finish().expect("written");
    let file = File::open(&t.0, ReadOptions::new()).expect("open");
    let read = |key: &str, member: &str| {
        let object = file.get_dyn(key).expect("object");
        object.f64(member).expect("member")
    };
    assert_eq!(read("same", "fUniqueID"), 9.0);
    assert_eq!(read("same", "fId"), 42.0);
    assert_eq!(read("flat", "fUniqueID"), 5.0);
    assert_eq!(read("flat", "fId"), 50.0);
    assert_eq!(read("hit1", "fId"), 42.0);
    let b = Temp::user("based");
    let f = FileWriter::update(&b.0, UpdateOptions::new()).expect("written");
    f.put(
        "hit1",
        &Hit1 {
            object: Object::default(),
            id: 10,
            e: [0.0; 3],
        },
    )
    .expect("written");
    f.put("hit2", &hit2()).expect("written");
    f.finish().expect("written");
    let file = File::open(&b.0, ReadOptions::new()).expect("open");
    assert_eq!(
        file.get_dyn("hit1").expect("hit1").f64("fId").expect("fId"),
        10.0
    );
    assert_eq!(
        file.get_dyn("hit2").expect("hit2").f64("fId").expect("fId"),
        70.0
    );
    let only = Temp::new("only-based");
    let f = FileWriter::create(&only.0, WriteOptions::new()).expect("written");
    f.put("hit2", &hit2()).expect("written");
    f.finish().expect("written");
    let based = File::open(&only.0, ReadOptions::new()).expect("open");
    let flat = File::open(data("root_flat_hit.root"), ReadOptions::new()).expect("open");
    let c = Temp::new("both-read");
    let f = FileWriter::create(&c.0, WriteOptions::new()).expect("written");
    f.copy_from(&flat, "hit1").expect("written");
    f.copy_from(&based, "hit2").expect("written");
    f.finish().expect("written");
}

/// An `RNTuple` of the class with its base is refused alike.
#[test]
fn an_rntuple_of_a_base_whose_members_the_file_has_is_refused() {
    let t = Temp::flat("rntuple-base");
    let f = FileWriter::update(&t.0, UpdateOptions::new()).expect("open");
    let e = f
        .rntuple::<BasedRow>("nt", RNTupleOptions::new())
        .and_then(|mut nt| {
            nt.extend([BasedRow { hit: hit2() }])?;
            nt.finish()
        })
        .expect_err("refused");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        format!("{} (in key `nt`)", members_as_base(2))
    );
}

/// What ROOT reads, without the class's dictionary, of the `Hit`s of
/// `keys`: their `fId`, their first `fE` and their unique ID, by the
/// layout of the class ROOT builds from the file's descriptions.
fn root_reads_hits(root: &str, path: &Path, keys: &[&str]) -> String {
    let at =
        |member: &str, ty: &str| format!("*({ty} *)(h + hc->GetDataMemberOffset(\"{member}\"))");
    let reads: Vec<String> = keys
        .iter()
        .map(|key| {
            format!(
                "h = (char *)f.GetKey(\"{key}\")->ReadObjectAny(hc); \
                 printf(\"{key} %d %g %u\\n\", {}, {}, {});",
                at("fId", "Int_t"),
                at("fE", "Float_t"),
                at("fUniqueID", "UInt_t"),
            )
        })
        .collect();
    let macro_ = format!(
        "TFile f(\"{}\"); TClass *hc = TClass::GetClass(\"Hit\"); char *h = 0; {}",
        slashes(path),
        reads.join(" ")
    );
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(macro_)
        .output()
        .expect("run root");
    // ROOT's exit status is that of the last line run, a `printf`'s here:
    // what it read is in its output, with its errors.
    format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    )
    .replace("\r\n", "\n")
}

/// The layout refused, written by ROOT itself
/// (`tests/cross/root_members_as_base.C`): without the class's
/// dictionary, ROOT reads the flat `hit1` empty. The flat layout written
/// here beside it is read right (`RHIZOID_ROOT`).
#[test]
fn a_base_beside_its_members_is_read_empty_by_root() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let ours = Temp::flat("root-flat");
    let f = FileWriter::update(&ours.0, UpdateOptions::new()).expect("written");
    f.put(
        "flat",
        &FlatHit2 {
            unique_id: 5,
            bits: 0x0300_0000,
            id: 50,
            e: [4.0, 5.0, 6.0],
        },
    )
    .expect("written");
    f.finish().expect("written");
    let read = root_reads_hits(&root, &ours.0, &["hit1", "flat"]);
    assert!(read.contains("hit1 42 1 9\nflat 50 4 5\n"), "{read}");
    let mixed = Temp::flat("root-mixed");
    let build = BuildDir::new("members-as-base");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let run = std::process::Command::new(&root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(build.set_build_dir())
        .args(["-e", ".L tests/cross/root_members_as_base.C+", "-e"])
        .arg(format!("members_as_base_write(\"{}\");", slashes(&mixed.0)))
        .current_dir(&repo)
        .output()
        .expect("run root");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let read = root_reads_hits(&root, &mixed.0, &["hit1", "hit2"]);
    // `hit1` is read empty, its unique ID from other bytes.
    assert!(read.contains("hit1 0 0 "), "{read}");
    assert!(read.contains("hit2 70 1 7\n"), "{read}");
}
