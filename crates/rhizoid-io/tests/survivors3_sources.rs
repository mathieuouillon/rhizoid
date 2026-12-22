//! The descriptions of the file an object was read from: what a file
//! the object is written to needs of them, at close, comes from there.

use std::path::{Path, PathBuf};

use rhizoid_io::streamer::{ElementKind, StreamerElement, StreamerInfo};
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, WriteOptions};

/// A folder of this test's own, made empty.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhizoid-survivors3-src-{name}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// The class a description's element needs described: a base's, or that
/// of an object or of objects pointed to.
fn needs(e: &StreamerElement) -> Option<String> {
    let kind = match e.kind() {
        ElementKind::Array { item, .. } => item.as_ref(),
        kind => kind,
    };
    match kind {
        ElementKind::Base { .. } => Some(e.name().to_owned()),
        ElementKind::Object
        | ElementKind::ObjectAny
        | ElementKind::ObjectPointer
        | ElementKind::Loop { .. } => Some(e.type_name().trim_end_matches('*').to_owned()),
        _ => None,
    }
}

fn describes(infos: &[StreamerInfo], class: &str) -> bool {
    infos.iter().any(|i| i.class_name() == class)
}

/// A `TSpline3` read from a file (`tests/cross/root_loops.C`) and written
/// to another takes along the descriptions it needs that only its file
/// has: `TArrayF`, a base of its `TH1F`, written by a hand-written
/// streamer (so not among those the object was written with) and not one
/// of the crate's own.
#[test]
fn an_object_read_takes_the_descriptions_only_its_file_has() {
    let src = File::open(data("root_loops.root"), ReadOptions::new()).expect("open");
    let spline: DynObject = src.get("s3").expect("s3");
    let theirs = src.streamer_infos().expect("theirs");
    assert!(describes(&theirs, "TArrayF"));

    let dir = folder("closure");
    let path = dir.join("spline.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("s3", &spline).expect("put");
    f.finish().expect("finish");

    let ours = File::open(&path, ReadOptions::new())
        .expect("open")
        .streamer_infos()
        .expect("ours");
    assert!(describes(&ours, "TSpline3"));
    assert!(describes(&ours, "TArrayF"), "TArrayF described");
    for info in &ours {
        for class in info.elements().iter().filter_map(needs) {
            assert!(
                describes(&ours, &class) || !describes(&theirs, &class),
                "{} needs {class}",
                info.class_name()
            );
        }
    }
    let back: DynObject = File::open(&path, ReadOptions::new())
        .expect("open")
        .get("s3")
        .expect("s3 back");
    assert_eq!(back, spline);
    std::fs::remove_dir_all(&dir).ok();
}
