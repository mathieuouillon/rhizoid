//! Rows read from files that differ from them: branches and fields that
//! are not there, under another name, or of a narrower type.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::columnar::Jagged;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root)]
struct Old {
    run: i32,
    met: f32,
    n: u8,
    pt: Vec<f32>,
    xyz: [f32; 3],
    name: String,
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rhizoid-tolerant-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn file(dir: &Dir) -> File {
    let path = dir.0.join("old.root");
    let rows: Vec<Old> = (0..3)
        .map(|i| Old {
            run: i,
            met: 0.5,
            n: 200,
            pt: vec![1.5; usize::try_from(i).expect("small")],
            xyz: [0.25; 3],
            name: format!("n{i}"),
        })
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut t = f.tree::<Old>("t", TreeOptions::new()).expect("write");
    t.extend(&rows).expect("write");
    t.finish().expect("write");
    let mut nt = f
        .rntuple::<Old>("nt", RNTupleOptions::new())
        .expect("write");
    nt.extend(&rows).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    File::open(path, ReadOptions::new()).expect("open")
}

/// The rows of the tree, which are those of the `RNTuple`.
fn rows<R: rhizoid_io::Row + PartialEq + std::fmt::Debug>(
    file: &File,
) -> rhizoid_io::Result<Vec<R>> {
    let tree: Vec<R> = file.tree("t")?.rows()?.collect::<rhizoid_io::Result<_>>()?;
    let nt: Vec<R> = file
        .rntuple("nt")?
        .rows()?
        .collect::<rhizoid_io::Result<_>>()?;
    assert_eq!(tree, nt);
    Ok(tree)
}

#[test]
fn what_is_not_there_is_the_default() {
    #[derive(Root, Debug, PartialEq, Clone)]
    struct New {
        run: i32,
        #[root(default)]
        weight: f64,
        #[root(default)]
        trigger: Option<String>,
        #[root(default)]
        cells: Vec<Vec<i32>>,
        #[root(alias = "met", default)]
        pf_met: Option<f64>,
    }
    #[derive(Root, Debug, PartialEq)]
    struct Nothing {
        #[root(default)]
        absent: i32,
    }
    #[derive(Root, Debug, PartialEq)]
    struct Wrong {
        weight: f64,
    }
    #[derive(Root, Debug, PartialEq)]
    struct Other {
        #[root(default)]
        name: f32,
    }
    let dir = Dir::new("default");
    let file = file(&dir);
    let read: Vec<New> = rows(&file).expect("rows");
    let wanted = New {
        run: 2,
        weight: 0.0,
        trigger: None,
        cells: vec![],
        pf_met: Some(0.5),
    };
    assert_eq!(read[2], wanted);

    // Every field absent: as many rows all the same.
    assert_eq!(rows::<Nothing>(&file).expect("rows").len(), 3);

    // Without it, a name that is not there is a mistake.
    let e = rows::<Wrong>(&file).expect_err("not there");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert!(e.to_string().contains("weight"), "{e}");
    // And one of another type still is one.
    let e = rows::<Other>(&file).expect_err("a string");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
}

/// Values that every entry has read as optional ones.
#[test]
fn what_is_there_is_some() {
    #[derive(Root, Debug, PartialEq)]
    struct Optional {
        met: Option<f32>,
        pt: Option<Vec<f64>>,
        xyz: Option<[f32; 3]>,
        name: Option<String>,
    }
    let dir = Dir::new("some");
    let read: Vec<Optional> = rows(&file(&dir)).expect("rows");
    let wanted = Optional {
        met: Some(0.5),
        pt: Some(vec![1.5]),
        xyz: Some([0.25; 3]),
        name: Some("n1".into()),
    };
    assert_eq!(read[1], wanted);
}

#[test]
fn numbers_read_as_wider_ones() {
    #[derive(Root, Debug, PartialEq)]
    struct Wide {
        run: i64,
        met: f64,
        n: u32,
        pt: Vec<f64>,
        xyz: [f64; 3],
    }
    #[derive(Root, Debug, PartialEq)]
    struct Narrow {
        n: i8,
    }
    let dir = Dir::new("wide");
    let file = file(&dir);
    let read: Vec<Wide> = rows(&file).expect("rows");
    let wanted = Wide {
        run: 2,
        met: 0.5,
        n: 200,
        pt: vec![1.5; 2],
        xyz: [0.25; 3],
    };
    assert_eq!(read[2], wanted);
    let tree = file.tree("t").expect("tree");
    let runs: Vec<f64> = tree
        .column::<f64>("run")
        .expect("i32")
        .read(..)
        .expect("read");
    assert_eq!(runs, [0.0, 1.0, 2.0]);
    let pt = tree.column::<Jagged<f64>>("pt").expect("f32").read(..);
    assert_eq!(pt.expect("read").values(), [1.5; 3]);
    let nt = file.rntuple("nt").expect("rntuple");
    let xyz = nt.column::<[f64; 3]>("xyz").expect("f32").read(1..2);
    assert_eq!(xyz.expect("read"), [[0.25; 3]]);

    // Not as narrower ones, or of another sign.
    let e = rows::<Narrow>(&file).expect_err("narrow");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert!(tree.column::<u32>("run").is_err());
    assert!(tree.column::<f32>("run").is_err());
}

/// A class's members read the same way.
#[test]
fn members_of_classes_have_defaults() {
    #[derive(Root)]
    #[root(class = "Config")]
    struct V1 {
        cut: f32,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "Config", version = 2)]
    struct V2 {
        cut: f64,
        #[root(default)]
        scale: Scale,
    }
    #[derive(Root, Debug, PartialEq)]
    #[root(class = "Scale")]
    struct Scale {
        by: f64,
    }
    impl Default for Scale {
        fn default() -> Self {
            Self { by: 1.0 }
        }
    }
    let dir = Dir::new("members");
    let path = dir.0.join("config.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("c", &V1 { cut: 0.5 }).expect("write");
    f.finish().expect("write");
    let read: V2 = File::open(path, ReadOptions::new())
        .expect("open")
        .get("c")
        .expect("get");
    let scale = Scale { by: 1.0 };
    assert_eq!(read, V2 { cut: 0.5, scale });
}
