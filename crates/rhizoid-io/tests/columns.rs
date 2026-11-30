//! Columns typed when the program runs: written a batch at a time to a
//! tree or an `RNTuple`, and read back as they were given.

use std::path::PathBuf;

use rhizoid_io::columnar::{Column, Interpretation};
use rhizoid_io::streamer::Scalar;
use rhizoid_io::tree::{Batch, TreeOptions};
use rhizoid_io::{Array, ErrorKind, File};

fn fields() -> Vec<(&'static str, Interpretation)> {
    vec![
        ("flag", Interpretation::Primitive(Scalar::Bool)),
        ("run", Interpretation::Primitive(Scalar::I32)),
        ("id", Interpretation::Primitive(Scalar::U64)),
        (
            "xyz",
            Interpretation::FixedArray {
                scalar: Scalar::F32,
                len: 3,
            },
        ),
        (
            "pt",
            Interpretation::Jagged {
                scalar: Scalar::F64,
                inner: 1,
            },
        ),
        ("label", Interpretation::Strings),
    ]
}

/// Entries `first..first + n`, a column for each field.
fn batch(first: u32, n: u32) -> Batch {
    let entries = first..first + n;
    let mut offsets = vec![0];
    let mut pt = Vec::new();
    for i in entries.clone() {
        pt.extend((0..i % 4).map(|k| f64::from(i) + f64::from(k) / 8.0));
        offsets.push(pt.len());
    }
    Batch::from_columns([
        (
            "flag",
            Column::Values(Array::Bool(entries.clone().map(|i| i % 3 == 0).collect())),
        ),
        (
            "run",
            Column::Values(Array::I32(
                entries
                    .clone()
                    .map(|i| i32::try_from(i).expect("small") - 5)
                    .collect(),
            )),
        ),
        (
            "id",
            Column::Values(Array::U64(
                entries.clone().map(|i| u64::from(i) << 40).collect(),
            )),
        ),
        (
            "xyz",
            Column::Fixed {
                len: 3,
                values: Array::F32(
                    entries
                        .clone()
                        .flat_map(|i| [0.5, 1.5, f32::from(u16::try_from(i).expect("small"))])
                        .collect(),
                ),
            },
        ),
        (
            "pt",
            Column::Jagged {
                offsets,
                values: Array::F64(pt),
            },
        ),
        (
            "label",
            Column::Strings(entries.map(|i| format!("entry {i}")).collect()),
        ),
    ])
    .expect("batch")
}

fn dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("rhizoid-columns-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&p).expect("temp dir");
    p
}

#[test]
fn columns_are_written_as_given() {
    let dir = dir("given");
    let path = dir.join("f.root");
    let fields = fields();
    rhizoid_io::create(&path, |f| {
        let mut tree = f.tree_columns_with("t", &fields, TreeOptions::new().cluster_entries(40))?;
        let mut ntuple = f.mkdir("sub")?.rntuple_columns("nt", &fields)?;
        assert!(tree.is_empty());
        assert_eq!(tree.columns().len(), 6);
        // Batches of several sizes, an empty one among them.
        for (first, n) in [(0, 1), (1, 0), (1, 70), (71, 29)] {
            tree.write(&batch(first, n))?;
            ntuple.write(&batch(first, n))?;
        }
        assert_eq!((tree.len(), ntuple.len()), (100, 100));
        tree.finish()?;
        ntuple.finish()
    })
    .expect("write");

    let file = File::open(&path).expect("open");
    assert!(file.check().expect("check").is_ok());
    let whole = batch(0, 100);
    let tree = file.tree("t").expect("tree");
    let ntuple = file.rntuple("sub/nt").expect("rntuple");
    assert_eq!((tree.len(), ntuple.len()), (100, 100));
    assert_eq!(tree.clusters().len(), 3);
    for (name, wanted) in whole.columns() {
        assert_eq!(&tree.read(name, ..).expect(name), wanted, "tree {name}");
        assert_eq!(
            &ntuple.read(name, ..).expect(name),
            wanted,
            "rntuple {name}"
        );
        assert_eq!(
            &tree
                .find_branch(name)
                .expect(name)
                .interpretation()
                .expect(name)
                .clone(),
            &fields.iter().find(|(n, _)| *n == name).expect(name).1,
            "{name}"
        );
    }

    // A tree read in batches and written again is the same tree.
    let copy = dir.join("copy.root");
    rhizoid_io::create(&copy, |f| {
        let mut out = f.tree_columns("t", &fields)?;
        for batch in tree.reader().build()? {
            // The reader gives the counter of `pt` too: left out.
            out.write(&batch?)?;
        }
        out.finish()
    })
    .expect("copy");
    let copied = File::open(&copy).expect("open").tree("t").expect("tree");
    for (name, wanted) in whole.columns() {
        assert_eq!(&copied.read(name, ..).expect(name), wanted, "copy {name}");
    }

    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let out = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "auto f = TFile::Open(\"{}\"); auto t = f->Get<TTree>(\"t\"); \
                 printf(\"GOT %lld %g %g %g\\n\", t->GetEntries(), t->GetMaximum(\"run\"), \
                 t->GetMaximum(\"n_pt\"), t->GetMaximum(\"pt\"));",
                path.display()
            ))
            .output()
            .expect("run root");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains("GOT 100 94 3 99.25"), "{stdout}{stderr}");
        assert!(
            !stderr.contains("Error") && !stderr.contains("Warning"),
            "{stderr}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn columns_that_do_not_fit_are_refused() {
    let dir = dir("refused");
    let path = dir.join("f.root");
    let fields = fields();
    rhizoid_io::create(&path, |f| {
        let kind = |r: rhizoid_io::Result<()>| r.expect_err("refused").kind();
        let mut t = f.tree_columns("t", &fields)?;
        let good = batch(0, 4);
        let swap = |name: &str, column: Column| {
            Batch::from_columns(good.columns().map(|(n, c)| {
                (
                    n.to_owned(),
                    if n == name { column.clone() } else { c.clone() },
                )
            }))
        };
        // Another type, another length of array, offsets past the values.
        let wrong = swap("run", Column::Values(Array::I64(vec![0; 4]))).expect("batch");
        assert_eq!(kind(t.write(&wrong)), ErrorKind::TypeMismatch);
        let wrong = swap(
            "xyz",
            Column::Fixed {
                len: 2,
                values: Array::F32(vec![0.0; 8]),
            },
        )
        .expect("batch");
        assert_eq!(kind(t.write(&wrong)), ErrorKind::TypeMismatch);
        let wrong = swap(
            "pt",
            Column::Jagged {
                offsets: vec![0, 1, 2, 3, 9],
                values: Array::F64(vec![0.0; 4]),
            },
        )
        .expect("batch");
        assert_eq!(kind(t.write(&wrong)), ErrorKind::TypeMismatch);
        // A column missing, or too few columns.
        let fewer = Batch::from_columns(
            good.columns()
                .skip(1)
                .map(|(n, c)| (n.to_owned(), c.clone())),
        )
        .expect("batch");
        assert_eq!(kind(t.write(&fewer)), ErrorKind::NotFound);
        assert_eq!(kind(t.write_columns(&[])), ErrorKind::InvalidInput);
        // Nothing of a refused batch was written.
        assert_eq!(t.len(), 0);
        t.write(&good)?;
        t.finish()?;

        let objects = [(
            "o",
            Interpretation::Objects {
                class: "TNamed".to_owned(),
            },
        )];
        assert_eq!(
            f.tree_columns("u", &objects).expect_err("objects").kind(),
            ErrorKind::Unsupported
        );
        Ok::<(), rhizoid_io::Error>(())
    })
    .expect("write");
    assert_eq!(
        File::open(&path).expect("open").tree("t").expect("t").len(),
        4
    );

    let uneven = Batch::from_columns([
        ("a", Column::Values(Array::I32(vec![1, 2]))),
        ("b", Column::Values(Array::I32(vec![1]))),
    ]);
    assert_eq!(uneven.expect_err("uneven").kind(), ErrorKind::InvalidInput);
    let twice = Batch::from_columns([
        ("a", Column::Values(Array::I32(vec![1]))),
        ("a", Column::Values(Array::I32(vec![1]))),
    ]);
    assert_eq!(twice.expect_err("twice").kind(), ErrorKind::InvalidInput);
    std::fs::remove_dir_all(&dir).ok();
}
