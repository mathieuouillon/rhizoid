//! Columns typed when the program runs: written a batch at a time to a
//! tree or an `RNTuple`, and read back as they were given.

use std::path::PathBuf;

use rhizoid_io::columnar::Batch;
use rhizoid_io::columnar::Scalar;
use rhizoid_io::columnar::Scalars;
use rhizoid_io::columnar::{Column, FieldType, Record};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};

fn scalar(scalar: Scalar) -> FieldType {
    FieldType::Scalar(scalar)
}

fn fields() -> Vec<(&'static str, FieldType)> {
    vec![
        ("flag", scalar(Scalar::Bool)),
        ("run", scalar(Scalar::I32)),
        ("id", scalar(Scalar::U64)),
        (
            "xyz",
            FieldType::Array {
                len: 3,
                item: Box::new(scalar(Scalar::F32)),
            },
        ),
        ("pt", FieldType::Vec(Box::new(scalar(Scalar::F64)))),
        ("label", FieldType::String),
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
            Column::Values(Scalars::Bool(entries.clone().map(|i| i % 3 == 0).collect())),
        ),
        (
            "run",
            Column::Values(Scalars::I32(
                entries
                    .clone()
                    .map(|i| i32::try_from(i).expect("small") - 5)
                    .collect(),
            )),
        ),
        (
            "id",
            Column::Values(Scalars::U64(
                entries.clone().map(|i| u64::from(i) << 40).collect(),
            )),
        ),
        (
            "xyz",
            Column::Fixed {
                len: 3,
                values: Scalars::F32(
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
                values: Scalars::F64(pt),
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
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut tree = f
        .tree_columns("t", &fields, TreeOptions::new().cluster_entries(40))
        .expect("write");
    let mut ntuple = f
        .mkdir("sub")
        .expect("write")
        .rntuple_columns("nt", &fields, RNTupleOptions::new())
        .expect("write");
    assert!(tree.is_empty());
    assert_eq!(tree.columns().len(), 6);
    // Batches of several sizes, an empty one among them.
    for (first, n) in [(0, 1), (1, 0), (1, 70), (71, 29)] {
        tree.write(&batch(first, n)).expect("write");
        ntuple.write(&batch(first, n)).expect("write");
    }
    assert_eq!((tree.len(), ntuple.len()), (100, 100));
    tree.finish().expect("write");
    ntuple.finish().expect("write");
    f.finish().expect("write");

    let file = File::open(&path, ReadOptions::new()).expect("open");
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
        // What a branch reads as says how it is written.
        let reads = tree.find_branch(name).expect(name);
        let ty = reads.field_type().expect(name);
        assert_eq!(
            ty,
            fields.iter().find(|(n, _)| *n == name).expect(name).1,
            "{name}"
        );
    }

    // A tree read in batches and written again is the same tree.
    let copy = dir.join("copy.root");
    let f = FileWriter::create(&copy, WriteOptions::new()).expect("copy");
    let mut out = f
        .tree_columns("t", &fields, TreeOptions::new())
        .expect("copy");
    for batch in tree.reader().build().expect("copy") {
        // The reader gives the counter of `pt` too: left out.
        out.write(&batch.expect("copy")).expect("copy");
    }
    out.finish().expect("copy");
    f.finish().expect("copy");
    let copied = File::open(&copy, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("tree");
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
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let kind = |r: rhizoid_io::Result<()>| r.expect_err("refused").kind();
    let mut t = f
        .tree_columns("t", &fields, TreeOptions::new())
        .expect("write");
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
    let wrong = swap("run", Column::Values(Scalars::I64(vec![0; 4]))).expect("batch");
    assert_eq!(kind(t.write(&wrong)), ErrorKind::TypeMismatch);
    let wrong = swap(
        "xyz",
        Column::Fixed {
            len: 2,
            values: Scalars::F32(vec![0.0; 8]),
        },
    )
    .expect("batch");
    assert_eq!(kind(t.write(&wrong)), ErrorKind::TypeMismatch);
    let wrong = swap(
        "pt",
        Column::Jagged {
            offsets: vec![0, 1, 2, 3, 9],
            values: Scalars::F64(vec![0.0; 4]),
        },
    )
    .expect("batch");
    let e = t.write(&wrong).expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    assert_eq!(
        e.to_string(),
        "the offsets in the column do not fit its values: offsets start at 0, \
         never go back, and end with the values (in column `pt`, in key `t`)"
    );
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
    t.write(&good).expect("write");
    t.finish().expect("write");

    // Objects of any class have no field; a tree has no branch for an
    // optional value.
    let objects = [("o", FieldType::Any)];
    let maybe = [("m", FieldType::Optional(Box::new(scalar(Scalar::I32))))];
    assert_eq!(
        f.tree_columns("v", &maybe, TreeOptions::new())
            .expect_err("optional")
            .kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(
        f.rntuple_columns("w", &objects, RNTupleOptions::new())
            .expect_err("objects")
            .kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(
        f.tree_columns("u", &objects, TreeOptions::new())
            .expect_err("objects")
            .kind(),
        ErrorKind::Unsupported
    );
    f.finish().expect("write");
    assert_eq!(
        File::open(&path, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("t")
            .len(),
        4
    );

    let uneven = Batch::from_columns([
        ("a", Column::Values(Scalars::I32(vec![1, 2]))),
        ("b", Column::Values(Scalars::I32(vec![1]))),
    ]);
    assert_eq!(uneven.expect_err("uneven").kind(), ErrorKind::InvalidInput);
    let twice = Batch::from_columns([
        ("a", Column::Values(Scalars::I32(vec![1]))),
        ("a", Column::Values(Scalars::I32(vec![1]))),
    ]);
    assert_eq!(twice.expect_err("twice").kind(), ErrorKind::InvalidInput);
    std::fs::remove_dir_all(&dir).ok();
}

fn strings(s: &[&str]) -> Column {
    Column::Strings(s.iter().collect())
}

/// Fields of nested types, and three entries of them.
fn nested() -> (Vec<(&'static str, FieldType)>, Vec<Column>) {
    let pair = Record::new("Point")
        .member("x", scalar(Scalar::F32))
        .member("tags", FieldType::Vec(Box::new(FieldType::String)));
    let fields = vec![
        ("names", FieldType::Vec(Box::new(FieldType::String))),
        ("points", FieldType::Vec(Box::new(FieldType::Record(pair)))),
        ("maybe", FieldType::Optional(Box::new(scalar(Scalar::I16)))),
        (
            "counts",
            FieldType::Map {
                key: Box::new(FieldType::String),
                value: Box::new(scalar(Scalar::U8)),
                ordered: true,
            },
        ),
        (
            "seed",
            FieldType::Variant(vec![scalar(Scalar::F64), FieldType::String]),
        ),
    ];
    let list = |offsets: Vec<usize>, items: Column| Column::List {
        offsets,
        items: Box::new(items),
    };
    let columns = vec![
        list(vec![0, 2, 2, 3], strings(&["a", "", "long name"])),
        list(
            vec![0, 1, 1, 3],
            Column::Struct {
                name: "Point".to_owned(),
                len: 3,
                fields: vec![
                    (
                        "x".to_owned(),
                        Column::Values(Scalars::F32(vec![0.5, 1.5, 2.5])),
                    ),
                    (
                        "tags".to_owned(),
                        list(vec![0, 0, 2, 3], strings(&["p", "q", "r"])),
                    ),
                ],
            },
        ),
        Column::Jagged {
            offsets: vec![0, 0, 1, 2],
            values: Scalars::I16(vec![7, -8]),
        },
        list(
            vec![0, 1, 1, 2],
            Column::Struct {
                name: "std::pair<std::string,std::uint8_t>".to_owned(),
                len: 2,
                fields: vec![
                    ("_0".to_owned(), strings(&["k", "l"])),
                    ("_1".to_owned(), Column::Values(Scalars::U8(vec![3, 4]))),
                ],
            },
        ),
        Column::Union {
            tags: vec![2, 1, 2],
            alternatives: vec![
                Column::Values(Scalars::F64(vec![0.25])),
                strings(&["s", "t"]),
            ],
        },
    ];
    (fields, columns)
}

/// Columns of nested types, written as they are read: lists of strings, of
/// records and of lists, optional values, maps and variants.
#[test]
fn nested_columns_are_written_and_read_back() {
    let dir = dir("nested");
    let path = dir.join("f.root");
    let (fields, columns) = nested();
    let batch = Batch::from_columns(
        fields
            .iter()
            .map(|(name, _)| *name)
            .zip(columns.iter().cloned()),
    )
    .expect("batch");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    // A cluster an entry: every list and every variant starts again.
    let options = RNTupleOptions::new().cluster_bytes(1);
    let mut nt = f.rntuple_columns("nt", &fields, options).expect("write");
    nt.write(&batch).expect("write");
    nt.finish().expect("write");
    f.finish().expect("write");
    let nt = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("nt")
        .expect("nt");
    assert_eq!(nt.clusters().len(), 3);
    for ((name, _), wanted) in fields.iter().zip(&columns) {
        assert_eq!(&nt.read(name, ..).expect(name), wanted, "{name}");
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// Columns that are not what they say, and lists of two optional values.
#[test]
fn nested_columns_of_another_type_are_refused() {
    let dir = dir("nested-refused");
    let (fields, columns) = nested();
    let f = FileWriter::create(dir.join("bad.root"), WriteOptions::new()).expect("write");
    let mut nt = f
        .rntuple_columns("nt", &fields, RNTupleOptions::new())
        .expect("write");
    let good: Vec<&Column> = columns.iter().collect();
    let refused = |nt: &mut rhizoid_io::ColumnWriter<'_>, at: usize, c: Column| {
        let mut own = good.clone();
        own[at] = &c;
        let e = nt.write_columns(&own).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::TypeMismatch);
        e.to_string()
    };
    let two = Column::Jagged {
        offsets: vec![0, 2, 2, 2],
        values: Scalars::I16(vec![7, -8]),
    };
    let e = refused(&mut nt, 2, two);
    assert!(e.starts_with("the column holds Vec<i16>, not "), "{e}");
    // Offsets that go back: found before the lengths of lists are taken
    // from them, to compare with the type.
    let back = Column::Jagged {
        offsets: vec![0, 1, 0, 1],
        values: Scalars::I16(vec![7]),
    };
    assert_eq!(
        refused(&mut nt, 2, back),
        "the offsets in the column do not fit its values: offsets start at 0, \
         never go back, and end with the values (in column `maybe`, in key `nt`)"
    );
    // Three pairs, and one value more.
    let uneven = Column::Fixed {
        len: 2,
        values: Scalars::I16(vec![0; 7]),
    };
    assert_eq!(
        refused(&mut nt, 2, uneven),
        "the arrays in the column are not whole: their length is not 0, and divides \
         the number of values (in column `maybe`, in key `nt`)"
    );
    // The fault of a column in another: its points have no third `tags`.
    let mut points = columns[1].clone();
    if let Column::List { items, .. } = &mut points
        && let Column::Struct { fields, .. } = &mut **items
    {
        fields[1].1 = Column::List {
            offsets: vec![0, 0, 2],
            items: Box::new(strings(&["p", "q"])),
        };
    }
    assert_eq!(
        refused(&mut nt, 1, points),
        "the fields of a record in the column do not fit it: each has as many entries \
         as the record (in column `points`, in key `nt`)"
    );
    let unpicked = Column::Union {
        tags: vec![2, 2, 2],
        alternatives: vec![
            Column::Values(Scalars::F64(vec![0.25])),
            strings(&["s", "t", "u"]),
        ],
    };
    assert_eq!(
        refused(&mut nt, 4, unpicked),
        "the tags in the column do not fit its alternatives: 0 is no value, 1 the first \
         alternative, and each holds a value for each of its tags (in column `seed`, in key `nt`)"
    );
    assert!(nt.is_empty());
    nt.finish().expect("write");
    f.finish().expect("write");
    std::fs::remove_dir_all(&dir).ok();
}

/// Types nest as deep as readers follow them, and no deeper.
#[test]
fn types_nested_too_deep_are_refused() {
    let dir = dir("deep");
    let nested =
        |depth: usize| (0..depth).fold(scalar(Scalar::I32), |ty, _| FieldType::Vec(Box::new(ty)));
    let path = dir.join("deep.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let deep = [("x", nested(32))];
    let mut nt = f
        .rntuple_columns("deep", &deep, RNTupleOptions::new())
        .expect("write");
    let mut column = Column::Jagged {
        offsets: vec![0, 2],
        values: Scalars::I32(vec![7, 8]),
    };
    for _ in 1..32 {
        column = Column::List {
            offsets: vec![0, 1],
            items: Box::new(column),
        };
    }
    nt.write_columns(&[&column]).expect("write");
    nt.finish().expect("write");
    for depth in [33, 40] {
        let e = f
            .rntuple_columns("deeper", &[("x", nested(depth))], RNTupleOptions::new())
            .expect_err("too deep");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{depth}: {e}");
    }
    f.finish().expect("write");
    let nt = File::open(&path, ReadOptions::new())
        .expect("open")
        .rntuple("deep")
        .expect("nt");
    let mut read = nt.read("x", ..).expect("read");
    for _ in 1..32 {
        let Column::List { items, .. } = read else {
            unreachable!("a list");
        };
        read = *items;
    }
    assert!(matches!(read, Column::Jagged { values: Scalars::I32(v), .. } if v == [7, 8]));
    std::fs::remove_dir_all(&dir).ok();
}

/// A column writer dropped before `finish` writes nothing: neither its tree
/// nor its `RNTuple` is in the file, and the file's `finish` names both.
#[test]
fn dropped_column_writers_write_nothing() {
    let dir = dir("dropped");
    let path = dir.join("f.root");
    let fields = [("x", FieldType::of::<i32>())];
    let f = FileWriter::create(&path, WriteOptions::new()).expect("open");
    for mut w in [
        f.tree_columns("t", &fields, TreeOptions::new())
            .expect("write"),
        f.rntuple_columns("n", &fields, RNTupleOptions::new())
            .expect("write"),
    ] {
        w.write_columns(&[&Column::from(vec![1, 2, 3])])
            .expect("write");
    }
    f.tree_columns("kept", &fields, TreeOptions::new())
        .and_then(rhizoid_io::ColumnWriter::finish)
        .expect("write");
    let e = f.finish().expect_err("writers dropped");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        "the writers of `t`, `n` were dropped before `finish`, so they are not in the file, \
         and the file was left not closed (`File::open` recovers what was finished); call \
         `finish` on every writer before finishing the file"
    );
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(!file.diagnostics().is_empty(), "not closed, recovered");
    assert!(!file.contains("t") && !file.contains("n") && file.contains("kept"));
    std::fs::remove_dir_all(&dir).ok();
}

/// In an update, a column writer dropped in a subdirectory, of a tree or
/// an `RNTuple`: nothing is committed, and the error names its path.
#[test]
fn dropped_column_writers_fail_their_update() {
    let dir = dir("dropped-update");
    let path = dir.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put_tree("kept", [("x", vec![1_i32].into())], TreeOptions::new())
        .expect("create");
    f.finish().expect("create");
    let original = std::fs::read(&path).expect("read");
    let fields = [("x", FieldType::of::<i32>())];
    for ntuple in [false, true] {
        let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
        let d = f.mkdir("d").expect("write");
        let mut w = if ntuple {
            d.rntuple_columns("t", &fields, RNTupleOptions::new())
                .expect("write")
        } else {
            d.tree_columns("t", &fields, TreeOptions::new())
                .expect("write")
        };
        w.write_columns(&[&Column::from(vec![1, 2, 3])])
            .expect("write");
        drop(w);
        let e = f.finish().expect_err("writer dropped");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(e.object_path(), Some("d/t"));
        assert_eq!(
            e.to_string(),
            "the writer of `d/t` was dropped before `finish`, so it is not in the file, and the \
             update was not committed; call `finish` on every writer before finishing the file"
        );
        assert_eq!(std::fs::read(&path).expect("read"), original, "{ntuple}");
    }
    std::fs::remove_dir_all(&dir).ok();
}
