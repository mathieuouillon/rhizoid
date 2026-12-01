//! Arrow conversion on uproot's tree fixture and (optionally) the corpus.

use std::path::{Path, PathBuf};

use arrow_array::Array as _;
use arrow_array::cast::AsArray;
use arrow_array::types::{Float32Type, Int32Type};
use arrow_schema::DataType;
use rhizoid_arrow::{ChainExt, RNTupleExt, RecordBatches, TreeExt, to_arrow};
use rhizoid_io::columnar::Jagged;
use rhizoid_io::tree::BatchSize;
use rhizoid_io::{ErrorKind, File};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data/uproot_trees.root")
}

#[test]
fn record_batches_have_arrow_types_and_values() {
    let file = File::open(fixture()).expect("open");
    let tree = file.tree("events").expect("tree");
    let batches: Vec<_> = tree
        .record_batches(["b", "u64", "xyz", "jet_pt", "jet_q"], BatchSize::Cluster)
        .expect("batches")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(batches.len(), 3);
    let schema = batches[0].schema();
    let types: Vec<DataType> = schema
        .fields()
        .iter()
        .map(|f| f.data_type().clone())
        .collect();
    assert_eq!(types[0], DataType::Boolean);
    assert_eq!(types[1], DataType::UInt64);
    assert!(
        matches!(&types[2], DataType::FixedSizeList(f, 3) if f.data_type() == &DataType::Float32)
    );
    assert!(matches!(&types[3], DataType::List(f) if f.data_type() == &DataType::Float32));
    assert_eq!(
        batches
            .iter()
            .map(arrow_array::RecordBatch::num_rows)
            .sum::<usize>(),
        1001
    );

    let jets = tree
        .branch::<Jagged<f32>>("jet_pt")
        .expect("b")
        .read(0..600)
        .expect("read");
    let list = batches[0].column(3).as_list::<i32>();
    for (i, entry) in jets.iter().enumerate() {
        let values = list.value(i);
        assert_eq!(
            values.as_primitive::<Float32Type>().values().as_ref(),
            entry
        );
    }
    let q = batches[0].column(4).as_list::<i32>().value(3);
    assert_eq!(
        q.as_primitive::<Int32Type>().values().as_ref(),
        [-3, -4, -5]
    );
}

#[test]
fn readers_with_selections_convert_too() {
    let file = File::open(fixture()).expect("open");
    let tree = file.tree("events").expect("tree");
    let reader = tree
        .reader()
        .projection("f64")
        .selection(10..20)
        .build()
        .expect("reader");
    let batches: Vec<_> = RecordBatches::from(reader)
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].num_rows(), 10);
}

/// The composed types of an `RNTuple` ROOT wrote: structs, lists of
/// structs, unions, maps.
#[test]
fn composed_types_convert() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rhizoid-io/tests/data/root_ntuple_types.root");
    let file = File::open(path).expect("open");
    let nt = file.rntuple("nt").expect("rntuple");
    let arrow = |name: &str| to_arrow(&nt.read(name, ..).expect("read")).expect("convert");
    let mut converted = 0;
    for f in nt.fields() {
        if f.interpretation().is_ok() {
            assert_eq!(arrow(f.name()).len(), 6, "{}", f.name());
            converted += 1;
        }
    }
    assert_eq!(converted, 20);
    let point = arrow("point");
    assert_eq!(point.as_struct().column_names(), ["x", "n"]);
    let n = point.as_struct().column(1).as_primitive::<Int32Type>();
    assert_eq!(n.values().to_vec(), [0, 1, 2, 3, 4, 5]);
    let child = arrow("child");
    assert_eq!(child.as_struct().column_names(), ["id", "points", "ab"]);
    let points = arrow("vp");
    let points = points.as_list::<i32>();
    assert_eq!(points.value_offsets().to_vec(), [0, 0, 1, 3, 6, 6, 7]);
    let x = points.values().as_struct().column(0);
    let x = x.as_primitive::<Float32Type>().values().to_vec();
    assert_eq!(x, [0.0, 0.0, 0.5, 0.0, 0.5, 1.0, 0.0]);
    let var = arrow("var");
    let ids: Vec<i8> = (0..6).map(|i| var.as_union().type_id(i)).collect();
    assert_eq!(ids, [0, 1, 2, 0, 1, 2]);
    assert!(matches!(arrow("map").data_type(), DataType::List(_)));
    assert!(matches!(
        arrow("bits").data_type(),
        DataType::FixedSizeList(_, 12)
    ));
}

/// Every readable branch and every `RNTuple` field of the corpus converts.
#[test]
fn corpus_converts() {
    let Ok(dir) = std::env::var("RHIZOID_CORPUS") else {
        return;
    };
    let (mut ok, mut unsupported) = (0, Vec::new());
    for entry in std::fs::read_dir(dir).expect("dir") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|x| x != "root") {
            continue;
        }
        let file = File::open(&path).expect("open");
        let names: Vec<String> = file
            .keys()
            .filter(|k| matches!(k.class_name(), "TTree" | "TNtuple" | "TNtupleD"))
            .map(|k| k.name().to_owned())
            .collect();
        let mut ntuples: Vec<String> = file
            .keys()
            .filter(|k| k.class_name() == "ROOT::RNTuple")
            .map(|k| k.name().to_owned())
            .collect();
        ntuples.dedup();
        for name in ntuples {
            let nt = file.rntuple(&name).expect("rntuple");
            for f in nt.fields() {
                let col = nt.read(f.name(), 0..nt.len().min(50)).expect("read");
                match to_arrow(&col) {
                    Ok(a) => {
                        assert_eq!(a.len(), col.len(), "{}", f.name());
                        ok += 1;
                    }
                    Err(e) => unsupported.push(format!("{name}:{}: {e}", f.name())),
                }
            }
        }
        for name in names {
            let tree = file.tree(&name).expect("tree");
            for b in tree.readable_branches() {
                let col = match tree.read(b.name(), 0..b.len().min(50)) {
                    Ok(c) => c,
                    Err(e) if e.kind() == ErrorKind::Unsupported => {
                        unsupported.push(format!("{}: {e}", b.name()));
                        continue;
                    }
                    Err(e) => unreachable!("{}: {e}", b.name()),
                };
                match to_arrow(&col) {
                    Ok(a) => {
                        assert_eq!(a.len(), col.len(), "{}", b.name());
                        ok += 1;
                    }
                    Err(e) if e.kind() == ErrorKind::Unsupported => {
                        unsupported.push(format!("{}: {e}", b.name()));
                    }
                    Err(e) => unreachable!("{}: {e}", b.name()),
                }
            }
        }
    }
    assert!(ok > 4000, "only {ok} branches converted");
    assert!(unsupported.is_empty(), "{unsupported:#?}");
}

/// An `RNTuple` and a chain give record batches as a tree does.
#[test]
fn rntuples_and_chains_give_record_batches() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data");
    let file = File::open(fixture.join("uproot_rntuple.root")).expect("open");
    let key = file
        .keys()
        .find(|k| k.class_name() == "ROOT::RNTuple")
        .expect("an RNTuple")
        .name()
        .to_owned();
    let nt = file.rntuple(&key).expect("rntuple");
    let rows: usize =
        RNTupleExt::record_batches(&nt, rhizoid_io::tree::Projection::all(), BatchSize::Cluster)
            .expect("batches")
            .map(|b| b.expect("batch").num_rows())
            .sum();
    assert_eq!(u64::try_from(rows).expect("rows"), nt.len());
    let names: Vec<String> = nt.fields().iter().map(|f| f.name().to_owned()).collect();
    let one = RecordBatches::from(
        nt.reader()
            .projection([names[0].as_str()])
            .limit(3)
            .build()
            .expect("reader"),
    )
    .next()
    .expect("a batch")
    .expect("read");
    assert_eq!((one.num_columns(), one.num_rows()), (1, 3));
    assert_eq!(one.schema().field(0).name(), &names[0]);

    // The same tree twice: twice its rows, in the same types.
    let trees = fixture.join("uproot_trees.root");
    let chain = rhizoid_io::tree::Chain::open([&trees, &trees], "events").expect("chain");
    let batches: Vec<_> = chain
        .record_batches(["i32", "jet_pt"], BatchSize::entries(500))
        .expect("batches")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(
        batches
            .iter()
            .map(arrow_array::RecordBatch::num_rows)
            .sum::<usize>(),
        2002
    );
    assert_eq!(batches[0].schema().field(0).data_type(), &DataType::Int32);
    let first = batches[0].column(0).as_primitive::<Int32Type>().value(0);
    // A batch holds entries of one file: 500, 500 and 1 of each.
    let sizes: Vec<usize> = batches
        .iter()
        .map(arrow_array::RecordBatch::num_rows)
        .collect();
    assert_eq!(sizes, [500, 500, 1, 500, 500, 1]);
    let again = batches[3].column(0).as_primitive::<Int32Type>().value(0);
    assert_eq!(first, again, "entry 1001 is entry 0 of the second tree");
}

/// Fifty rows of every type that is written: numbers, a fixed-size list,
/// a list and strings.
fn sample() -> arrow_array::RecordBatch {
    use std::sync::Arc;

    use arrow_array::builder::{FixedSizeListBuilder, Float32Builder, Float64Builder, ListBuilder};
    use arrow_array::{BooleanArray, Int32Array, RecordBatch, StringArray, UInt64Array};
    use arrow_schema::{Field, Schema};

    let n = 50_i32;
    let mut xyz = FixedSizeListBuilder::new(Float32Builder::new(), 3);
    let mut pt = ListBuilder::new(Float64Builder::new());
    for i in 0..n {
        for k in 0..3 {
            xyz.values()
                .append_value(f32::from(i16::try_from(i * 3 + k).expect("small")));
        }
        xyz.append(true);
        for k in 0..i % 4 {
            pt.values().append_value(f64::from(i) + f64::from(k) / 4.0);
        }
        pt.append(true);
    }
    let columns: Vec<(&str, arrow_array::ArrayRef)> = vec![
        (
            "flag",
            Arc::new(BooleanArray::from(
                (0..n).map(|i| i % 3 == 0).collect::<Vec<_>>(),
            )),
        ),
        (
            "run",
            Arc::new(Int32Array::from((0..n).collect::<Vec<_>>())),
        ),
        (
            "id",
            Arc::new(UInt64Array::from(
                (0..n)
                    .map(|i| u64::try_from(i).expect("id") << 33)
                    .collect::<Vec<_>>(),
            )),
        ),
        ("xyz", Arc::new(xyz.finish())),
        ("pt", Arc::new(pt.finish())),
        (
            "label",
            Arc::new(StringArray::from(
                (0..n).map(|i| format!("e{i}")).collect::<Vec<_>>(),
            )),
        ),
    ];
    let schema = Arc::new(Schema::new(
        columns
            .iter()
            .map(|(name, a)| Field::new(*name, a.data_type().clone(), false))
            .collect::<Vec<_>>(),
    ));
    RecordBatch::try_new(schema, columns.into_iter().map(|(_, a)| a).collect()).expect("batch")
}

/// Record batches are written to a tree and to an `RNTuple`, and read back
/// as the batches they were: every type, sliced arrays included.
#[test]
fn record_batches_are_written_and_read_back() {
    let whole = sample();
    let schema = whole.schema();
    let dir = std::env::temp_dir().join(format!("rhizoid-arrow-write-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("f.root");
    let fields = rhizoid_arrow::fields_of(&schema).expect("fields");
    let fields: Vec<(&str, _)> = fields
        .iter()
        .map(|(n, i)| (n.as_str(), i.clone()))
        .collect();
    rhizoid_io::create(&path, |f| {
        let mut tree = f.tree_columns("t", &fields)?;
        let mut ntuple = f.rntuple_columns("nt", &fields)?;
        // In slices: a sliced list keeps its values' offsets.
        for (at, len) in [(0, 7), (7, 30), (37, 13)] {
            let part = rhizoid_arrow::from_record_batch(&whole.slice(at, len))?;
            tree.write(&part)?;
            ntuple.write(&part)?;
        }
        tree.finish()?;
        ntuple.finish()
    })
    .expect("write");

    let file = File::open(&path).expect("open");
    let names = ["flag", "run", "id", "xyz", "pt", "label"];
    let tree = file.tree("t").expect("tree");
    let back = tree
        .record_batches(names, BatchSize::entries(1000))
        .expect("batches")
        .next()
        .expect("one batch")
        .expect("read");
    let nt = file.rntuple("nt").expect("rntuple");
    let from_nt = RNTupleExt::record_batches(&nt, names, BatchSize::entries(1000))
        .expect("batches")
        .next()
        .expect("one batch")
        .expect("read");
    for (i, name) in names.iter().enumerate() {
        // The same values; the list fields are named as Arrow names them.
        assert_eq!(
            back.column(i).to_data().child_data().len(),
            whole.column(i).to_data().child_data().len()
        );
        let text = |b: &arrow_array::RecordBatch| format!("{:?}", b.column(i));
        assert_eq!(text(&back), text(&whole), "tree {name}");
        assert_eq!(text(&from_nt), text(&whole), "rntuple {name}");
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// What a ROOT column cannot hold is refused, by name.
#[test]
fn arrow_columns_root_cannot_hold_are_refused() {
    use std::sync::Arc;

    use arrow_array::{Int32Array, RecordBatch};
    use arrow_schema::{Field, Schema};

    let nulls = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new("x", DataType::Int32, true)])),
        vec![Arc::new(Int32Array::from(vec![Some(1), None]))],
    )
    .expect("batch");
    let e = rhizoid_arrow::from_record_batch(&nulls).expect_err("nulls");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert!(e.to_string().contains('x'), "{e}");
    let dates = Schema::new(vec![Field::new("d", DataType::Date32, false)]);
    assert_eq!(
        rhizoid_arrow::fields_of(&dates).expect_err("dates").kind(),
        ErrorKind::Unsupported
    );
}
