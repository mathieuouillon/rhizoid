---
sidebar_position: 16
---

# Arrow

`rhizoid-arrow` turns tree columns into [Apache Arrow](https://arrow.apache.org)
arrays and record batches, to hand to DataFusion, Polars, Parquet or Python.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data/uproot_trees.root"), "events.root")?;
use arrow_array::RecordBatch;
use rhizoid_arrow::TreeExt;
use rhizoid_io::File;
use rhizoid_io::tree::BatchSize;

let tree = File::open("events.root")?.tree("events")?;
let mut rows = 0;
for batch in tree.record_batches(["f32", "jet_pt"], BatchSize::Cluster)? {
    let batch: RecordBatch = batch?;
    rows += batch.num_rows();
    println!("{:?}", batch.schema());
}
assert_eq!(rows, 1001);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Column | Arrow |
|---|---|
| numbers, `bool` | `Boolean`, `Int8` … `UInt64`, `Float32`, `Float64` |
| `x[3]` | `FixedSizeList` |
| `x[n]`, `vector<T>` | `List`, or `LargeList` beyond 2³¹ values |
| strings | `Utf8` |
| records, objects | `Struct`, without the `TObject` part; base classes' members are its own |
| collections of anything | `List`, or `LargeList` |
| pairs, tuples, map entries | `Struct` of `_0`, `_1`, … |
| variants | dense `Union` |
| undecoded members | `Binary` |

Nested columns keep their types whatever the values. The types of objects decoded one
by one are inferred from the values in the batch.

## One column

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data/uproot_trees.root"), "events.root")?;
use arrow_array::Array;

let tree = rhizoid_io::File::open("events.root")?.tree("events")?;
let column = tree.read("jet_pt", ..)?;
let array = rhizoid_arrow::to_arrow(&column)?;
assert_eq!(array.len(), 1001);
assert!(array.data_type().is_nested());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`to_record_batch` converts a [batch](selections-and-batches.md) you already have,
of a tree or of an `RNTuple`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data/uproot_rntuple.root"), "nt.root")?;
let nt = rhizoid_io::File::open("nt.root")?.rntuple("events")?;
for batch in nt.reader().projection(["x", "label"]).build()? {
    let rb = rhizoid_arrow::to_record_batch(&batch?)?;
    assert_eq!(rb.num_columns(), 2);
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`RNTupleExt` and `ChainExt` give an `RNTuple` and a [chain](reading-trees.md#chains)
the `record_batches` a tree has, and `RecordBatches::from` takes the reader of any of
the three:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data/uproot_rntuple.root"), "nt.root")?;
use rhizoid_arrow::RNTupleExt;
use rhizoid_io::tree::BatchSize;

let nt = rhizoid_io::File::open("nt.root")?.rntuple("events")?;
let mut rows = 0;
for batch in nt.record_batches(["x", "label"], BatchSize::Cluster)? {
    rows += batch?.num_rows();
}
assert_eq!(rows as u64, nt.len());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Writing

`fields_of` reads an Arrow schema as the names and types a
[column writer](writing-trees.md#columns-typed-when-the-program-runs) is made with, and
`from_record_batch` turns a record batch into the batch it takes, for a tree or an
`RNTuple`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use std::sync::Arc;
use arrow_array::{Float32Array, Int32Array, RecordBatch};
use arrow_schema::{DataType, Field, Schema};

let schema = Arc::new(Schema::new(vec![
    Field::new("run", DataType::Int32, false),
    Field::new("met", DataType::Float32, false),
]));
let batch = RecordBatch::try_new(
    Arc::clone(&schema),
    vec![
        Arc::new(Int32Array::from(vec![1, 1, 2])),
        Arc::new(Float32Array::from(vec![41.5, 20.25, 7.0])),
    ],
)?;

let fields = rhizoid_arrow::fields_of(&schema)?;
let fields: Vec<(&str, _)> = fields.iter().map(|(n, i)| (n.as_str(), i.clone())).collect();
rhizoid_io::create("from_arrow.root", |f| {
    let mut tree = f.tree_columns("Events", &fields)?;
    tree.write(&rhizoid_arrow::from_record_batch(&batch)?)?;
    tree.finish()
})?;
assert_eq!(rhizoid_io::File::open("from_arrow.root")?.tree("Events")?.len(), 3);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Numbers, booleans and strings are written, and lists, fixed-size lists, structs and
maps of these, to any depth: as far as the [tree or the `RNTuple`](../reference/types.md#fieldtype)
has them. Nulls are refused (`Unsupported`): a ROOT column has a value for each entry.
So are dictionaries and dates.

## Versions

The crate exposes Arrow's types, so it is versioned with Arrow: this release uses
`arrow-array` 60. Use the same major in your program.
