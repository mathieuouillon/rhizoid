//! Trees and files: what the mutants of `src/tree`, `src/file.rs` and
//! `src/write` showed no other test checks, through the public API.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{Compression, File, FileWriter, ReadOptions, WriteOptions};

/// A folder of this test's own, made empty.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhizoid-survivors2-tf-{name}-{}",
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

/// The name, title and class of each leaf, and which one counts the
/// others, as the writer stored them.
#[test]
fn leaves_say_their_name_title_class_and_whether_they_count() {
    let dir = folder("leaves");
    let path = dir.join("leaves.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut t = f
        .tree::<(f64, Vec<i32>)>("t", TreeOptions::new().column_names(["x", "v"]))
        .expect("tree");
    t.extend([(0.5, vec![1, 2]), (1.5, vec![3])])
        .expect("write");
    t.finish().expect("finish");
    f.finish().expect("finish");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.is_empty());
    assert_eq!(
        file.len(),
        std::fs::metadata(&path).expect("metadata").len()
    );
    let tree = file.tree("t").expect("tree");
    let leaf = |branch: &str| {
        let b = tree.find_branch(branch).expect(branch);
        let l = &b.leaves()[0];
        (
            l.name().to_owned(),
            l.title().to_owned(),
            l.class_name().to_owned(),
            l.is_counter(),
            l.count_leaf().map(str::to_owned),
        )
    };
    assert_eq!(
        leaf("x"),
        (
            "x".to_owned(),
            "x".to_owned(),
            "TLeafD".to_owned(),
            false,
            None
        )
    );
    assert_eq!(
        leaf("v"),
        (
            "v".to_owned(),
            "v[n_v]".to_owned(),
            "TLeafI".to_owned(),
            false,
            Some("n_v".to_owned())
        )
    );
    assert_eq!(
        leaf("n_v"),
        (
            "n_v".to_owned(),
            "n_v".to_owned(),
            "TLeafI".to_owned(),
            true,
            None
        )
    );
    drop(file);
    std::fs::remove_dir_all(&dir).ok();
}

/// A split object (a field that is a tuple, the branch `pr.`) takes a
/// compression of its own by the field's name.
#[test]
fn a_split_object_takes_a_compression_of_its_own_by_its_name() {
    let dir = folder("split-compression");
    let path = dir.join("split.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let options = TreeOptions::new()
        .column_names(["pr"])
        .branch_compression("pr", Compression::NONE);
    let mut t = f
        .tree::<((i32, f32),)>("t", options)
        .expect("the split branch `pr.` is found by `pr`");
    t.extend([((1, 0.5_f32),), ((2, 1.5),)]).expect("write");
    t.finish().expect("finish");
    f.finish().expect("finish");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
    assert!(tree.find_branch("pr.").is_some());
    std::fs::remove_dir_all(&dir).ok();
}

/// A split object read whole from the middle of its tree has as many
/// records as entries asked for.
#[test]
fn a_split_object_read_from_the_middle_has_the_entries_asked_for() {
    let file = File::open(data("root_user_tree.root"), ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    match tree.read("event.", 2..4).expect("read") {
        Column::Struct { len, fields, .. } => {
            assert_eq!(len, 2);
            assert_ne!(fields, []);
        }
        other => unreachable!("records, not {other:?}"),
    }
}
