//! A class described twice at one version, with two layouts: each object
//! is read with the layout it was written with, as ROOT reads it.
//!
//! `root_layouts.root` (`tests/cross/root_layouts.C`) was written by two
//! ROOT sessions, each with its own layout of the class `Track` (no
//! `ClassDef`, so both are version 1), into keys and trees. What ROOT reads
//! of each, with the dictionary of its layout, is `root_layouts.txt`.

use std::fmt::Write as _;
use std::path::Path;

use rhizoid_io::tree::Tree;
use rhizoid_io::{DynObject, File, Value};

fn data(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// A track as `layouts_dump` prints it: its members in that order, those
/// of the layout it was written with.
fn track(out: &mut String, what: &str, t: &DynObject) {
    let num = |name: &str| t.f64(name).expect(name);
    write!(out, "{what} fId={} fPt={}", num("fId"), num("fPt")).expect("write");
    if t.get("fCharge").is_some() {
        write!(out, " fCharge={}", num("fCharge")).expect("write");
    }
    out.push('\n');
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

/// What rhizoid reads of the objects of layout `l`, as ROOT prints them.
fn dump(file: &File, l: u8, out: &mut String) {
    let t = file.get_dyn(&format!("track{l}")).expect("track");
    track(out, &format!("track{l}"), &t);
    let event = file.get_dyn(&format!("event{l}")).expect("event");
    writeln!(out, "event{l} fRun={}", event.f64("fRun").expect("fRun")).expect("write");
    track(
        out,
        &format!("event{l}.fTrack"),
        object(event.member("fTrack").expect("fTrack")),
    );
    let tree = file.tree(&format!("t{l}")).expect("tree");
    let split = values(&tree, "split");
    let whole = values(&tree, "whole");
    let event = values(&tree, "event");
    let tracks = values(&tree, "tracks");
    for e in 0..tree.len() {
        let e = usize::try_from(e).expect("an entry");
        track(out, &format!("t{l}[{e}].split"), object(&split[e]));
        track(out, &format!("t{l}[{e}].whole"), object(&whole[e]));
        let ev = object(&event[e]);
        writeln!(
            out,
            "t{l}[{e}].event fRun={}",
            ev.f64("fRun").expect("fRun")
        )
        .expect("write");
        track(
            out,
            &format!("t{l}[{e}].event.fTrack"),
            object(ev.member("fTrack").expect("fTrack")),
        );
        let list = tracks[e].as_list().expect("a list");
        for (k, t) in list.iter().enumerate() {
            track(out, &format!("t{l}[{e}].tracks[{k}]"), object(t));
        }
    }
}

/// Keys and branches of both layouts read as ROOT reads them.
#[test]
fn each_object_is_read_with_its_layout() {
    let file = File::open(data("root_layouts.root")).expect("open");
    let mut ours = String::new();
    dump(&file, 1, &mut ours);
    dump(&file, 2, &mut ours);
    let root = std::fs::read_to_string(data("root_layouts.txt")).expect("ROOT's reading");
    assert_eq!(ours, root);
}

/// An object of each layout is written back as it was: with that layout's
/// description, and the checksum of it, which ROOT reads it by. Both in
/// one file are refused, as any two layouts of a class at one version.
#[test]
fn each_object_is_written_with_its_layout() {
    let file = File::open(data("root_layouts.root")).expect("open");
    for l in 1..=2 {
        let names = [format!("track{l}"), format!("event{l}")];
        let path =
            std::env::temp_dir().join(format!("rhizoid-layouts-{}-{l}.root", std::process::id()));
        rhizoid_io::create(&path, |f| {
            for name in &names {
                f.put(name, &file.get_dyn(name)?)?;
            }
            Ok::<_, rhizoid_io::Error>(())
        })
        .expect("write");
        let back = File::open(&path).expect("open");
        for name in &names {
            // Members alike; `Event`, of one layout, is written as version 1.
            let ours = back.get_dyn(name).expect(name);
            let theirs = file.get_dyn(name).expect(name);
            assert_eq!(
                ours.members().collect::<Vec<_>>(),
                theirs.members().collect::<Vec<_>>(),
                "{name}"
            );
        }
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
    let path =
        std::env::temp_dir().join(format!("rhizoid-layouts-{}-both.root", std::process::id()));
    let e = rhizoid_io::create(&path, |f| {
        f.put("track1", &file.get_dyn("track1")?)?;
        f.put("track2", &file.get_dyn("track2")?)
    })
    .expect_err("two layouts");
    assert_eq!(
        e.to_string(),
        "class Track version 1 has two layouts, with `fId: int` in one and `fPt: double` in the \
         other: a class that changed needs another `version`, and another class another `class` \
         name (in key `track2`)"
    );
    std::fs::remove_file(&path).ok();
}
