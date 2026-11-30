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
| objects | `Struct`, without the `TObject` part |
| collections of objects | `List` of `Struct` |
| pairs, tuples, map entries | `Struct` of `_0`, `_1`, … |
| variants | dense `Union` |
| undecoded members | `Binary` |

The types of objects are inferred from the values in the batch.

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

## Versions

The crate exposes Arrow's types, so it is versioned with Arrow: this release uses
`arrow-array` 60. Use the same major in your program.
