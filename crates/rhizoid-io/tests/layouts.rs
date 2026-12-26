//! A class described twice at one version, with two layouts: each object
//! is read with the layout it was written with, as ROOT reads it, and
//! written again with it.
//!
//! `root_layouts.root` (`tests/cross/root_layouts.C`) was written by two
//! ROOT sessions, each with its own layout of the class `Track` (no
//! `ClassDef`, so both are version 1), into keys and trees. What ROOT reads
//! of each, with the dictionary of its layout, is `root_layouts.txt`.
//! `root_layout_once.root` is the first session's file alone, which
//! describes each class once, and `root_layout_third.root` describes them
//! with the first session's layout and a third one.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::tree::Tree;
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, UpdateOptions, Value, WriteOptions};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "rhizoid-layouts-{}-{name}.root",
        std::process::id()
    ))
}

/// The members of `o`, its bases' first, in their order, as `layouts_dump`
/// prints them: ` name:type=value`.
fn fields(out: &mut String, o: &DynObject) {
    for base in o.bases() {
        fields(out, base);
    }
    for (name, v) in o.members() {
        let (ty, value) = match v {
            Value::I16(x) => ("short", x.to_string()),
            Value::I32(x) => ("int", x.to_string()),
            Value::F32(x) => ("float", x.to_string()),
            Value::F64(x) => ("double", x.to_string()),
            v => unreachable!("a member {name} of a type ROOT does not print: {v:?}"),
        };
        write!(out, " {name}:{ty}={value}").expect("write");
    }
}

/// A line of `layouts_dump`: `what`, then the members of `o`.
fn line(out: &mut String, what: &str, o: &DynObject) {
    out.push_str(what);
    fields(out, o);
    out.push('\n');
}

/// The lines of the objects of a list.
fn lines(out: &mut String, what: &str, v: &Value) {
    let list = v.as_list().unwrap_or_else(|| unreachable!("a list: {v:?}"));
    for (k, t) in list.iter().enumerate() {
        line(out, &format!("{what}[{k}]"), object(t));
    }
}

fn object(v: &Value) -> &DynObject {
    v.as_object()
        .unwrap_or_else(|| unreachable!("an object: {v:?}"))
}

fn values(tree: &Tree, name: &str) -> Vec<Value> {
    tree.column::<Value>(name)
        .expect(name)
        .read(..)
        .expect(name)
}

/// The keys of objects of layout `l`: of a `Track`, an `Event`, a `Bag`
/// and a `Hit`.
fn keys(l: u8) -> [String; 4] {
    ["track", "event", "bag", "hit"].map(|k| format!("{k}{l}"))
}

/// What rhizoid reads of the keys of objects of layout `l`, as ROOT prints
/// them; with `list`, of the `std::vector<Track>` too.
fn dump_keys(file: &File, l: u8, list: bool, out: &mut String) {
    let [track, event, bag, hit] = keys(l);
    line(out, &track, &file.get_dyn(&track).expect("track"));
    let ev = file.get_dyn(&event).expect("event");
    writeln!(out, "{event} fRun:int={}", ev.f64("fRun").expect("fRun")).expect("write");
    line(
        out,
        &format!("{event}.fTrack"),
        object(ev.member("fTrack").expect("fTrack")),
    );
    if list {
        let tracks = format!("tracks{l}");
        lines(out, &tracks, &file.get::<Value>(&tracks).expect("tracks"));
    }
    let b = file.get_dyn(&bag).expect("bag");
    lines(
        out,
        &format!("{bag}.fTracks"),
        b.member("fTracks").expect("fTracks"),
    );
    line(out, &hit, &file.get_dyn(&hit).expect("hit"));
}

/// What rhizoid reads of the objects of layout `l`, as ROOT prints them.
fn dump(file: &File, l: u8, out: &mut String) {
    dump_keys(file, l, true, out);
    let tree = file.tree(&format!("t{l}")).expect("tree");
    let [split, whole, event, tracks, tracks0, bag, hits] = [
        "split", "whole", "event", "tracks", "tracks0", "bag", "hits",
    ]
    .map(|b| values(&tree, b));
    for e in 0..tree.len() {
        let at = format!("t{l}[{e}]");
        let e = usize::try_from(e).expect("an entry");
        line(out, &format!("{at}.split"), object(&split[e]));
        line(out, &format!("{at}.whole"), object(&whole[e]));
        let ev = object(&event[e]);
        writeln!(out, "{at}.event fRun:int={}", ev.f64("fRun").expect("fRun")).expect("write");
        line(
            out,
            &format!("{at}.event.fTrack"),
            object(ev.member("fTrack").expect("fTrack")),
        );
        lines(out, &format!("{at}.tracks"), &tracks[e]);
        lines(out, &format!("{at}.tracks0"), &tracks0[e]);
        let b = object(&bag[e]);
        lines(
            out,
            &format!("{at}.bag.fTracks"),
            b.member("fTracks").expect("fTracks"),
        );
        lines(out, &format!("{at}.hits"), &hits[e]);
    }
}

/// ROOT's lines of the objects `what`, in that order.
fn root_lines(what: &[String]) -> String {
    let root = std::fs::read_to_string(data("root_layouts.txt")).expect("ROOT's reading");
    let mut out = String::new();
    for w in what {
        for l in root.lines().filter(|l| {
            l.strip_prefix(w.as_str())
                .is_some_and(|rest| rest.starts_with([' ', '.', '[']))
        }) {
            writeln!(out, "{l}").expect("write");
        }
    }
    out
}

/// Keys and branches of both layouts read as ROOT reads them: each member
/// of its type, in its order.
#[test]
fn each_object_is_read_with_its_layout() {
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let mut ours = String::new();
    dump(&file, 1, &mut ours);
    dump(&file, 2, &mut ours);
    let root = std::fs::read_to_string(data("root_layouts.txt")).expect("ROOT's reading");
    assert_eq!(ours, root);
}

/// The objects of each layout are written back as they were: with that
/// layout's description, and the checksum of it, which ROOT reads them
/// by.
#[test]
fn each_object_is_written_with_its_layout() {
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    for l in 1..=2 {
        let names = keys(l);
        let path = temp(&format!("{l}"));
        let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
        for name in &names {
            f.put(name, &file.get_dyn(name).expect("write"))
                .expect("write");
        }
        f.finish().expect("write");
        let back = File::open(&path, ReadOptions::new()).expect("open");
        let mut ours = String::new();
        dump_keys(&back, l, false, &mut ours);
        assert_eq!(ours, root_lines(&names));
        // A track's bytes are ROOT's: version 0, then its checksum.
        let raw = |f: &File| f.root().read_raw(&names[0]).expect("raw");
        assert_eq!(raw(&back), raw(&file));
        if let Ok(root) = std::env::var("RHIZOID_ROOT") {
            let run = std::process::Command::new(root)
                .args(["-b", "-q", "-l", "-e"])
                .arg(format!(
                    "TFile f(\"{}\"); for (auto n : {{\"{}\", \"{}\"}}) {{ auto k = f.GetKey(n); \
                     auto c = TClass::GetClass(k->GetClassName()); \
                     printf(\"%s;\\n\", TBufferJSON::ConvertToJSON(k->ReadObjectAny(c), c, \
                     TBufferJSON::kNoSpaces).Data()); }}",
                    path.display(),
                    names[0],
                    names[1],
                ))
                .output()
                .expect("run root");
            let stdout = String::from_utf8_lossy(&run.stdout);
            let expected = if l == 1 {
                "{\"_typename\":\"Track\",\"fId\":170,\"fPt\":8.5};\n\
                 {\"_typename\":\"Event\",\"fRun\":1,\"fTrack\":{\"_typename\":\"Track\",\"fId\":180,\"fPt\":9.5}};"
            } else {
                "{\"_typename\":\"Track\",\"fPt\":9.5,\"fId\":270,\"fCharge\":-1};\n\
                 {\"_typename\":\"Event\",\"fRun\":2,\"fTrack\":{\"_typename\":\"Track\",\"fPt\":10.5,\"fId\":280,\"fCharge\":1}};"
            };
            assert!(stdout.contains(expected), "{stdout}");
        }
        std::fs::remove_file(&path).ok();
    }
}

/// Objects of both layouts are written to one file, as ROOT writes them:
/// each says the checksum of its own.
#[test]
fn both_layouts_are_written_to_one_file() {
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let path = temp("both");
    let names: Vec<String> = keys(1).into_iter().chain(keys(2)).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for name in &names {
        f.put(name, &file.get_dyn(name).expect("write"))
            .expect("write");
    }
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let mut ours = String::new();
    dump_keys(&back, 1, false, &mut ours);
    dump_keys(&back, 2, false, &mut ours);
    assert_eq!(ours, root_lines(&names));
    std::fs::remove_file(&path).ok();
}

/// Objects read from trees, whole or put together from the branches of
/// their members, keep the layout their branch says, and are written with
/// it. (Objects of a class of one layout are written with its description:
/// `objects_of_trees_of_classes_described_once_are_written`.)
#[test]
fn objects_of_trees_are_written_with_their_layout() {
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let mut objects = Vec::new();
    for l in 1..=2 {
        let tree = file.tree(&format!("t{l}")).expect("tree");
        let first = |v: &Value| object(&v.as_list().expect("a list")[0]).clone();
        let at = format!("t{l}[2]");
        objects.push((
            format!("{at}.split"),
            object(&values(&tree, "split")[2]).clone(),
        ));
        objects.push((
            format!("{at}.whole"),
            object(&values(&tree, "whole")[2]).clone(),
        ));
        objects.push((
            format!("{at}.tracks[0]"),
            first(&values(&tree, "tracks")[2]),
        ));
        objects.push((
            format!("{at}.tracks0[0]"),
            first(&values(&tree, "tracks0")[2]),
        ));
    }
    let path = temp("trees");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for (k, (_, o)) in objects.iter().enumerate() {
        f.put(&format!("o{k}"), o).expect("write");
    }
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let mut ours = String::new();
    for (k, (what, _)) in objects.iter().enumerate() {
        line(
            &mut ours,
            what,
            &back.get_dyn(&format!("o{k}")).expect("back"),
        );
    }
    let names: Vec<String> = objects.iter().map(|(what, _)| what.clone()).collect();
    assert_eq!(ours, root_lines(&names));
    std::fs::remove_file(&path).ok();
}

/// A file of both layouts takes more objects of either.
#[test]
fn a_file_of_both_layouts_is_updated() {
    let path = temp("update");
    std::fs::copy(data("root_layouts.root"), &path).expect("copy");
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("again1", &file.get_dyn("track1").expect("update"))
        .expect("update");
    f.put("again2", &file.get_dyn("track2").expect("update"))
        .expect("update");
    f.finish().expect("update");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let mut ours = String::new();
    dump(&back, 1, &mut ours);
    dump(&back, 2, &mut ours);
    let root = std::fs::read_to_string(data("root_layouts.txt")).expect("ROOT's reading");
    assert_eq!(ours, root);
    let mut again = String::new();
    line(
        &mut again,
        "track1",
        &back.get_dyn("again1").expect("again1"),
    );
    line(
        &mut again,
        "track2",
        &back.get_dyn("again2").expect("again2"),
    );
    assert_eq!(
        again,
        root_lines(&["track1".to_owned(), "track2".to_owned()])
    );
    std::fs::remove_file(&path).ok();
}

/// Objects of a third layout, put into a file that describes their classes
/// with two others at the same version: their descriptions are stored, and
/// they are read by them.
#[test]
fn a_third_layout_is_described_in_an_update() {
    // What `layouts_dump` prints with the dictionary of the third layout.
    const ROOT: &str = "\
track3 fCharge:short=-1 fId:int=370 fPt:double=10.5
event3 fRun:int=3
event3.fTrack fCharge:short=1 fId:int=380 fPt:double=11.5
bag3.fTracks[0] fCharge:short=-1 fId:int=390 fPt:double=12.5
bag3.fTracks[1] fCharge:short=-1 fId:int=392 fPt:double=13
hit3 fCharge:short=-1 fId:int=393 fPt:double=13.25 fLayer:int=3
";
    let third = File::open(data("root_layout_third.root"), ReadOptions::new()).expect("open");
    let path = temp("third");
    std::fs::copy(data("root_layouts.root"), &path).expect("copy");
    let update = |from: &File, suffix: &str| {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
        for name in keys(3) {
            f.put(
                &format!("{name}{suffix}"),
                &from.get_dyn(&name).expect("get"),
            )
            .expect("put");
        }
        f.finish().expect("update");
        // In memory: Windows does not let a file be read while it is updated.
        let bytes = std::fs::read(&path).expect("read");
        File::from_source(bytes, ReadOptions::new()).expect("open")
    };
    let back = update(&third, "");
    let mut ours = String::new();
    dump_keys(&back, 3, false, &mut ours);
    assert_eq!(ours, ROOT);
    // The others are read as before.
    let mut ours = String::new();
    dump(&back, 1, &mut ours);
    dump(&back, 2, &mut ours);
    let before = std::fs::read_to_string(data("root_layouts.txt")).expect("ROOT's reading");
    assert_eq!(ours, before);
    // Only the new layout is added (the fixture has some descriptions
    // twice, from its two sessions), and another update adds none.
    let described = |f: &File| {
        let infos = f.streamer_infos().expect("infos");
        let all = infos
            .iter()
            .map(|i| (i.class_name().to_owned(), i.class_version(), i.checksum()));
        all.collect::<Vec<_>>()
    };
    let there =
        described(&File::open(data("root_layouts.root"), ReadOptions::new()).expect("open"));
    let infos = described(&back);
    let (kept, added) = infos.split_at(there.len());
    assert_eq!(kept, there);
    let track = |i: &&(String, i32, u32)| i.0 == "Track";
    let theirs = described(&third);
    assert_eq!(added, [theirs.iter().rfind(track).expect("Track").clone()]);
    assert_eq!(described(&update(&back, "again")), infos);
    std::fs::remove_file(&path).ok();
}

/// The objects of a file that describes their class once do not say their
/// layout: one of another layout is not written beside them, and one of
/// theirs is.
#[test]
fn a_file_of_one_layout_takes_no_other() {
    let path = temp("one");
    std::fs::copy(data("root_layout_once.root"), &path).expect("copy");
    let both = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("again1", &both.get_dyn("track1").expect("track1"))
        .expect("the same layout");
    let e = f
        .put("again2", &both.get_dyn("track2").expect("track2"))
        .expect_err("another layout");
    assert!(e.to_string().contains("has two layouts here"), "{e}");
    f.finish().expect("update");
    std::fs::remove_file(&path).ok();
}

/// A file of two layouts takes no object that does not say its own, not
/// even one of the first.
#[test]
fn a_file_of_both_layouts_takes_none_that_does_not_say_its_own() {
    let path = temp("silent");
    std::fs::copy(data("root_layouts.root"), &path).expect("copy");
    let once = File::open(data("root_layout_once.root"), ReadOptions::new()).expect("open");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let e = f
        .put("silent", &once.get_dyn("track1").expect("track1"))
        .expect_err("two layouts");
    assert!(e.to_string().contains("has two layouts"), "{e}");
    f.abort().expect("abort");
    std::fs::remove_file(&path).ok();
}

/// Keys are copied beside objects of another layout of their class when
/// the objects of both files say theirs, and beside objects of the same
/// layout always.
#[test]
fn objects_that_say_their_layout_are_copied_beside_others() {
    let open = |name: &str| File::open(data(name), ReadOptions::new()).expect("open");
    let both = open("root_layouts.root");
    let once = open("root_layout_once.root");
    let path = temp("copied");
    for (written, from, key, copied) in [
        ("track1", &both, "track2", true),
        ("track2", &both, "track1", true),
        ("track1", &once, "track1", true),
        ("track2", &once, "track1", false),
    ] {
        let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
        f.put("written", &both.get_dyn(written).expect(written))
            .expect("put");
        match f.copy_from(from, key) {
            Ok(()) => {
                assert!(copied, "{written} {key}");
                f.finish().expect("finish");
                let back = File::open(&path, ReadOptions::new()).expect("open");
                let mut ours = String::new();
                for (name, was) in [("written", written), (key, key)] {
                    line(&mut ours, was, &back.get_dyn(name).expect(name));
                }
                assert_eq!(ours, root_lines(&[written.to_owned(), key.to_owned()]));
            }
            Err(e) => {
                assert!(!copied, "{e}");
                assert!(
                    e.to_string().contains("described otherwise here already"),
                    "{e}"
                );
                f.abort().expect("abort");
            }
        }
    }
    std::fs::remove_file(&path).ok();
}

/// A `Track` of a third layout, which says only its version.
#[cfg(feature = "derive")]
#[derive(rhizoid_io::Root)]
#[root(class = "Track", version = 1, rename_all = "root")]
struct Ours {
    pt: f64,
    id: i32,
}

/// An object read with one of two layouts is not written beside one of
/// another layout that says only its version.
#[cfg(feature = "derive")]
#[test]
fn objects_that_do_not_say_their_layout_are_not_written_beside_others() {
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let path = temp("unsaid");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    f.put("ours", &Ours { pt: 1.5, id: 1 }).expect("write");
    let e = f
        .put("track1", &file.get_dyn("track1").expect("write"))
        .expect_err("two layouts");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        "class Track version 1 has two layouts here, with `fPt: double` in one and `fId: int` \
         in the other: objects of both are written to one file only when each says the \
         checksum of its layout (at version 1 or less, as objects read with one of two \
         layouts do), and some of these do not; write them to separate files (in key `track1`)"
    );
    // The other way round, ours is refused as any class changed.
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    f.put("track1", &file.get_dyn("track1").expect("write"))
        .expect("write");
    let e = f
        .put("ours", &Ours { pt: 1.5, id: 1 })
        .expect_err("two layouts");
    f.abort().expect("abort");
    assert_eq!(
        e.to_string(),
        "class Track version 1 has two layouts, with `fId: int` in one and `fPt: double` in the \
         other: a class that changed needs another `version`, and another class another `class` \
         name (in key `ours`)"
    );
    std::fs::remove_file(&path).ok();
}

/// A `Track` of layout one, its members named otherwise.
#[cfg(feature = "derive")]
#[derive(rhizoid_io::Root)]
#[root(class = "Track", version = 1)]
struct Renamed {
    #[root(rename = "fNumber")]
    number: i32,
    #[root(rename = "fMomentum")]
    momentum: f32,
}

/// Descriptions of the same bytes are one layout when writing, as when
/// reading: a `Track` whose members are named otherwise is written beside
/// one of layout one, and both read with the first description.
#[cfg(feature = "derive")]
#[test]
fn members_named_otherwise_are_one_layout_when_writing() {
    let file = File::open(data("root_layouts.root"), ReadOptions::new()).expect("open");
    let path = temp("renamed");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("one layout");
    f.put("track1", &file.get_dyn("track1").expect("one layout"))
        .expect("one layout");
    f.put(
        "renamed",
        &Renamed {
            number: 3,
            momentum: 4.5,
        },
    )
    .expect("one layout");
    f.finish().expect("one layout");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let mut ours = String::new();
    line(
        &mut ours,
        "track1",
        &back.get_dyn("track1").expect("track1"),
    );
    line(
        &mut ours,
        "renamed",
        &back.get_dyn("renamed").expect("renamed"),
    );
    let first = root_lines(&["track1".to_owned()]);
    assert_eq!(ours, format!("{first}renamed fId:int=3 fPt:float=4.5\n"));
    std::fs::remove_file(&path).ok();
}

/// At a version above 1, objects say the version, of which a file keeps one
/// description: an update adds none for members that are only named
/// otherwise.
#[cfg(feature = "derive")]
#[test]
fn an_update_adds_no_second_description_of_a_version() {
    #[derive(rhizoid_io::Root)]
    #[root(class = "Versioned", version = 2)]
    struct Before {
        number: i32,
    }
    #[derive(rhizoid_io::Root)]
    #[root(class = "Versioned", version = 2)]
    struct After {
        count: i32,
    }
    let path = temp("versioned");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("before", &Before { number: 3 }).expect("put");
    f.finish().expect("create");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("after", &After { count: 4 }).expect("put");
    f.finish().expect("update");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let infos = back.streamer_infos().expect("infos");
    let described = infos.iter().filter(|i| i.class_name() == "Versioned");
    assert_eq!(described.count(), 1);
    let after = back.get_dyn("after").expect("after");
    assert_eq!(after.f64("number").expect("number"), 4.0);
    std::fs::remove_file(&path).ok();
}

/// Objects of a tree of a file that describes their classes once
/// (`root_layout_once.root`, the first session of `root_layouts.C` alone),
/// whole, split, in collections and in other objects, are written to keys
/// with the file's descriptions, and read back, by rhizoid and by ROOT with
/// the classes' dictionary (`RHIZOID_ROOT`), as ROOT read them in the
/// tree.
#[test]
fn objects_of_trees_of_classes_described_once_are_written() {
    let file = File::open(data("root_layout_once.root"), ReadOptions::new()).expect("open");
    let tree = file.tree("t1").expect("tree");
    let entry = |name: &str| values(&tree, name).swap_remove(2);
    let first = |name: &str| entry(name).as_list().expect("a list")[0].clone();
    // The key each is written to, the name ROOT's lines have of it, and
    // the object.
    // `Tree::read` of a branch of whole objects decodes its entries alone.
    let Column::Objects(mut whole) = tree.read("whole", 2..3).expect("whole") else {
        unreachable!("objects")
    };
    let objects = [
        ("split", "t1[2].split", entry("split")),
        ("whole", "t1[2].whole", whole.swap_remove(0)),
        ("tracks", "t1[2].tracks[0]", first("tracks")),
        ("tracks0", "t1[2].tracks0[0]", first("tracks0")),
        ("event", "t1[2].event", entry("event")),
        ("bag", "t1[2].bag", entry("bag")),
        ("hits", "t1[2].hits[0]", first("hits")),
    ];
    let path = temp("once");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for (key, _, o) in &objects {
        f.put(key, object(o)).expect("write");
    }
    f.finish().expect("write");
    // ROOT's lines of the objects in the tree, by the keys' names.
    let mut expected = String::new();
    for (key, what, _) in &objects {
        let lines = root_lines(&[(*what).to_owned()]);
        expected.push_str(&lines.replace(what, key));
    }
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let mut ours = String::new();
    for (key, _, _) in &objects {
        let o = back.get_dyn(key).expect("back");
        match o.class() {
            "Event" => {
                writeln!(ours, "{key} fRun:int={}", o.f64("fRun").expect("fRun")).expect("write");
                let track = object(o.member("fTrack").expect("fTrack"));
                line(&mut ours, &format!("{key}.fTrack"), track);
            }
            "Bag" => lines(
                &mut ours,
                &format!("{key}.fTracks"),
                o.member("fTracks").expect("fTracks"),
            ),
            _ => line(&mut ours, key, &o),
        }
    }
    assert_eq!(ours, expected);
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let build =
            std::env::temp_dir().join(format!("rhizoid-aclic-layouts-{}", std::process::id()));
        let slashes = |p: &Path| p.display().to_string().replace('\\', "/");
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "gSystem->SetBuildDir(\"{}\", true);",
                slashes(&build)
            ))
            .args(["-e", ".L tests/cross/root_layouts.C+", "-e"])
            .arg(format!("layouts_dump_keys(\"{}\");", slashes(&path)))
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .output()
            .expect("run root");
        std::fs::remove_dir_all(&build).ok();
        let (stdout, stderr) = (
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr),
        );
        // No warning either, of a checksum or a version ROOT does not know.
        assert!(
            run.status.success() && !stderr.contains("Warning") && !stderr.contains("Error"),
            "{stdout}{stderr}"
        );
        let mut read = String::new();
        for l in stdout.lines().filter(|l| !l.starts_with("Info in")) {
            writeln!(read, "{l}").expect("write");
        }
        assert_eq!(read, expected);
    }
    std::fs::remove_file(&path).ok();
}
