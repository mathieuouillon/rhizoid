//! Reading trees: what the mutants of `src/tree` showed no other test
//! checks, through the public API.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::columnar::Column;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "SurvivorFirst", version = 1)]
struct First {
    a: i32,
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "SurvivorSecond", version = 1)]
struct Second {
    b: f64,
}

/// A class of two bases, each split into a branch of its members.
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "SurvivorTwo", version = 1)]
struct Two {
    #[root(base)]
    first: First,
    #[root(base)]
    second: Second,
    c: i8,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Row {
    two: Two,
}

fn out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhizoid-survivors-tree-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join(name)
}

/// A split object read as records numbers its bases in order: the second
/// is `:_1`.
#[test]
fn split_bases_are_numbered_in_order() {
    let path = out("two_bases.root");
    let rows: Vec<Row> = (0..3)
        .map(|i| Row {
            two: Two {
                first: First { a: i },
                second: Second {
                    b: 0.5 * f64::from(i),
                },
                c: -1,
            },
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut t = f.tree::<Row>("t", TreeOptions::new()).expect("tree");
    t.extend(&rows).expect("write");
    t.finish().expect("finish");
    f.finish().expect("close");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let top = tree.branches()[0].name().to_owned();
    let names: Vec<String> = match tree.read(&top, ..).expect("read") {
        Column::Struct { fields, .. } => fields.into_iter().map(|(n, _)| n).collect(),
        other => unreachable!("not records: {other:?}"),
    };
    let bases: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| n.starts_with(":_"))
        .collect();
    assert_eq!(bases, [":_0", ":_1"], "{names:?}");
    let read: Vec<Row> = tree
        .rows::<Row>()
        .expect("rows")
        .map(Result::unwrap)
        .collect();
    assert_eq!(read, rows);
}
