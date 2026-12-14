//! A `std::tuple` as ROOT on Linux writes it: libstdc++ lays it out
//! backwards, so ROOT lists its members last first (`_2`, `_1`, `_0`), in
//! an object and in the branches it is split into. They are read by name.
//! The fixture is `root_tuples.root` (`tests/cross/root_tuples.C`).

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::{Column, FieldType, Record, Scalar, Scalars};
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::{
    DynObject, Element, ErrorKind, File, FileWriter, ReadOptions, Root, Value, WriteOptions,
};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
#[root(class = "TupHolder", version = 1)]
struct TupHolder {
    t: (i32, f64, i16),
    v: Vec<(i32, f64, i16)>,
}

#[derive(Root, Clone, Debug, PartialEq, Default)]
struct Entry {
    s: TupHolder,
    w: TupHolder,
}

/// What `root_tuples.C` fills entry `k` of the tree with.
fn entry(k: i16) -> TupHolder {
    TupHolder {
        t: (i32::from(k), 1.5 * f64::from(k), -k),
        v: (0..k)
            .map(|i| (i32::from(k + i), 0.25 * f64::from(i), i))
            .collect(),
    }
}

#[test]
fn tuples_in_an_object_are_read_by_name() {
    let file = File::open(data("root_tuples.root"), ReadOptions::new()).expect("file");
    let h: TupHolder = file.get("h").expect("h");
    let want = TupHolder {
        t: (7, 2.5, -3),
        v: (0..3)
            .map(|i: i16| (10 + i32::from(i), 0.5 * f64::from(i), 100 + i))
            .collect(),
    };
    assert_eq!(h, want);
}

#[test]
fn tuples_in_a_tree_are_read_by_name() {
    let file = File::open(data("root_tuples.root"), ReadOptions::new()).expect("file");
    let tree = file.tree("t").expect("tree");
    let rows: Vec<Entry> = tree
        .rows()
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    let want: Vec<Entry> = (0..3)
        .map(|k| Entry {
            s: entry(k),
            w: entry(k),
        })
        .collect();
    assert_eq!(rows, want);
}

/// A tuple read from a file is in the layout of the library that wrote it:
/// it is refused as one built in code is, whatever the object also holds,
/// and its key is copied.
#[test]
fn an_object_read_with_a_tuple_is_copied_and_not_put() {
    let path = std::env::temp_dir().join(format!("rhizoid-tuples-put-{}.root", std::process::id()));
    let from = File::open(data("root_tuples.root"), ReadOptions::new()).expect("file");
    let whole: DynObject = from.get("h").expect("h");
    let mut no_items = whole.clone();
    no_items.set("v", Value::List(Vec::new()));
    let mut no_tuple = no_items.clone();
    no_tuple.set("t", Value::Null);
    let file = FileWriter::create(&path, WriteOptions::new()).expect("create");
    for object in [&whole, &no_items, &no_tuple] {
        let e = file.put("h", object).expect_err("a tuple in an object");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let message = e.to_string();
        assert!(message.contains("tuple<int,double,short>"), "{message}");
        assert!(message.contains("is not written"), "{message}");
        assert!(message.contains("`copy_from`"), "{message}");
    }
    file.copy_from(&from, "h").expect("copied");
    file.finish().expect("finish");
    let file = File::open(&path, ReadOptions::new()).expect("file");
    let back: TupHolder = file.get("h").expect("h");
    assert_eq!(back, from.get::<TupHolder>("h").expect("h"));
    drop(file);
    std::fs::remove_file(&path).ok();
}

/// Columns of a split tuple written to an `RNTuple`: each member by its
/// name, in a tuple, in lists, and joined with a batch in the other order.
#[test]
fn columns_of_tuples_are_written_by_name() {
    type Mixed = (i32, f64, i16);
    type Same = (i32, i32, i32);
    /// One record, its members named and valued by these, in this order.
    fn record(members: [i32; 3]) -> Column {
        let of = |i: i32| (format!("_{i}"), Column::Values(Scalars::I32(vec![i])));
        Column::Struct {
            name: "tuple<int,int,int>".to_owned(),
            len: 1,
            fields: members.map(of).into(),
        }
    }
    /// A list of one item.
    fn list(items: Column) -> Column {
        Column::List {
            offsets: vec![0, 1],
            items: Box::new(items),
        }
    }
    /// A map's pair, the second member first.
    fn pairs(value: Column) -> Column {
        Column::Struct {
            name: String::new(),
            len: 1,
            fields: vec![
                ("_1".to_owned(), value),
                ("_0".to_owned(), Column::Values(Scalars::I32(vec![7]))),
            ],
        }
    }
    type Map = std::collections::BTreeMap<i32, Same>;

    let path = std::env::temp_dir().join(format!("rhizoid-tuples-nt-{}.root", std::process::id()));
    let from = File::open(data("root_tuples.root"), ReadOptions::new()).expect("file");
    let t = from.tree("t").expect("tree").read("s", ..).expect("s");
    let Column::Struct { fields, .. } = t else {
        unreachable!("records");
    };
    let columns: Vec<&Column> = fields.iter().map(|(_, c)| c).collect();

    let file = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let types = [
        ("t", Mixed::field_type()),
        ("v", Vec::<Mixed>::field_type()),
    ];
    let mut nt = file
        .rntuple_columns("read", &types, RNTupleOptions::new())
        .expect("rntuple");
    nt.write_columns(&columns).expect("written");
    nt.finish().expect("finish");

    let types: [(&str, FieldType); 3] = [
        ("t", Same::field_type()),
        ("v", Vec::<Same>::field_type()),
        ("m", Map::field_type()),
    ];
    let mut nt = file
        .rntuple_columns("same", &types, RNTupleOptions::new())
        .expect("rntuple");
    for order in [[2, 1, 0], [0, 1, 2], [1, 2, 0]] {
        nt.write_columns(&[
            &record(order),
            &list(record(order)),
            &list(pairs(record(order))),
        ])
        .expect("written");
    }
    // A member twice, and one that is not there.
    let odd = record([0, 1, 1]);
    let e = nt
        .write_columns(&[&odd, &list(odd.clone()), &list(pairs(odd.clone()))])
        .expect_err("no `_2`");
    assert_eq!(e.kind(), ErrorKind::TypeMismatch, "{e}");
    nt.finish().expect("finish");
    file.finish().expect("finish");

    let file = File::open(&path, ReadOptions::new()).expect("file");
    let rows: Vec<(Mixed, Vec<Mixed>)> = file
        .rntuple("read")
        .expect("rntuple")
        .rows_of(["t", "v"])
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    let want: Vec<_> = (0..3).map(|k| (entry(k).t, entry(k).v)).collect();
    assert_eq!(rows, want);
    let rows: Vec<(Same, Vec<Same>, Map)> = file
        .rntuple("same")
        .expect("rntuple")
        .rows_of(["t", "v", "m"])
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("read");
    let one = ((0, 1, 2), vec![(0, 1, 2)], Map::from([(7, (0, 1, 2))]));
    assert_eq!(rows, vec![one; 3]);
    drop(file);
    std::fs::remove_file(&path).ok();
}

/// A tuple in a record and one in a variant, their members last first, are
/// written by name too.
#[test]
fn tuples_in_records_and_variants_are_written_by_name() {
    let int = |i: i32| Column::Values(Scalars::I32(vec![i]));
    let tuple = |members: [i32; 2]| Column::Struct {
        name: "tuple<int,int>".to_owned(),
        len: 1,
        fields: members.map(|i| (format!("_{i}"), int(i))).into(),
    };
    let record = |members| Column::Struct {
        name: "Holder".to_owned(),
        len: 1,
        fields: vec![("t".to_owned(), tuple(members))],
    };
    let variant = |members| Column::Union {
        tags: vec![2],
        alternatives: vec![Column::Values(Scalars::F32(Vec::new())), tuple(members)],
    };
    let same = <(i32, i32)>::field_type();
    let holder = Record::new("Holder").member("t", same.clone());
    let types = [
        ("r", FieldType::Record(holder)),
        (
            "u",
            FieldType::Variant(vec![FieldType::Scalar(Scalar::F32), same]),
        ),
    ];
    let path = std::env::temp_dir().join(format!("rhizoid-tuples-in-{}.root", std::process::id()));
    let file = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let mut nt = file
        .rntuple_columns("nt", &types, RNTupleOptions::new())
        .expect("rntuple");
    nt.write_columns(&[&record([1, 0]), &variant([1, 0])])
        .expect("written");
    nt.finish().expect("finish");
    file.finish().expect("finish");

    let file = File::open(&path, ReadOptions::new()).expect("file");
    let nt = file.rntuple("nt").expect("rntuple");
    // Each member `_i` holds `i`, and they are in order.
    let in_order = |column: &Column| {
        let Column::Struct { fields, .. } = column else {
            unreachable!("a tuple: {column:?}");
        };
        assert_eq!(
            fields[..],
            [("_0".to_owned(), int(0)), ("_1".to_owned(), int(1))]
        );
    };
    let Column::Struct { fields, .. } = nt.read("r", ..).expect("r") else {
        unreachable!("records");
    };
    in_order(&fields[0].1);
    let Column::Union { alternatives, .. } = nt.read("u", ..).expect("u") else {
        unreachable!("variants");
    };
    in_order(&alternatives[1]);
    drop(file);
    std::fs::remove_file(&path).ok();
}
