---
sidebar_position: 9
---

# RNTuples

`RNTuple` is ROOT's newer columnar format, whose version 1.0 is written by ROOT
6.34 and later. rhizoid reads every column type and encoding of format 1.0, and writes
version 1.1, as ROOT 6.42 does.

## Writing

The same [rows](typed-rows.md) as for trees:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, Root, WriteOptions};

#[derive(Root)]
struct Event {
    run: i32,
    met: f32,
    p: [f64; 4],
    muon_pt: Vec<f32>,
    label: String,
}

let f = FileWriter::create("nt.root", WriteOptions::new())?;
let mut nt = f.rntuple::<Event>("Events", RNTupleOptions::new())?;
for i in 0..1000_u16 {
    nt.fill(&Event {
        run: 1,
        met: f32::from(i) * 0.5,
        p: [0.0; 4],
        muon_pt: vec![10.0; usize::from(i % 3)],
        label: format!("event {i}"),
    })?;
}
nt.finish()?;
f.finish()?;

let nt = File::open("nt.root", ReadOptions::new())?.rntuple("Events")?;
assert_eq!(nt.len(), 1000);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Option (`RNTupleOptions`) | Default | Meaning |
|---|---|---|
| `description` | empty | stored with the RNTuple |
| `cluster_bytes` | 64 MiB | uncompressed size of a cluster; also the memory used while writing |
| `page_bytes` | 1 MiB | largest uncompressed page |
| `compression` | the file's | how the pages are compressed |
| `float_precision` | none | a `float` field in fewer bits: half precision, truncated or quantized (`FloatPrecision`), as ROOT's `SetHalfPrecision`, `SetTruncated` and `SetQuantized`; a quantized range's bounds are finite floats, the first below the second |
| `max_key_size` | 1 GiB | most bytes a key holds; larger blobs are in several keys |

With the `rayon` feature, pages are compressed in parallel when written, and decompressed and decoded in parallel when read, several fields at once in a batch, on the rayon pool the call runs in.

An `RNTuple` describes its fields itself, so its records may be of classes that the rest
of the file has [in another layout](user-classes.md#one-layout-a-version). To continue
one in an update, with `RNTupleOptions::if_exists`, its fields must be the same, nested
ones too: the message says which is not.

## Fields

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_rntuple.root"), "nt.root")?;
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::ntuple::Field;

// Each field: its path, which reads take, its C++ type, and the type to ask
// `column` for.
fn show(field: &Field<'_>) {
    println!("{}: {} -> {}", field.path(), field.type_name(), field.reads_as());
    for child in field.fields() {
        show(&child);
    }
}

let nt = File::open("nt.root", ReadOptions::new())?.rntuple("events")?;
println!("format {:?}, written by {}", nt.format_version(), nt.written_by());
for field in nt.fields() {
    show(&field);
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Reading

The calls are the trees' calls:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_rntuple.root"), "nt.root")?;
use rhizoid_io::columnar::Jagged;
use rhizoid_io::{File, ReadOptions, Root};

let nt = File::open("nt.root", ReadOptions::new())?.rntuple("events")?;

// A field, typed and checked once.
let x: Vec<f64> = nt.column::<f64>("x")?.read(..)?;
let jets = nt.column::<Jagged<f32>>("jet_pt")?.read(0..10)?;

// A field, untyped.
let ids = nt.read("ids", 0..10)?;
assert_eq!(ids.len(), 10);

// Batches, one per cluster; smaller ones cost little more.
for batch in nt.reader().projection(["x", "label"]).build()? {
    let batch = batch?;
    let labels = batch.get::<String>("label")?;
    assert_eq!(labels.len(), batch.len());
}

// Rows.
#[derive(Root)]
struct Event { x: f64, jet_pt: Vec<f32>, label: String }
for event in nt.rows::<Event>()? {
    let _ = event?.label;
}
# let _ = (x, jets);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Nested fields

A path reaches inside records: `"point.x"`, `"pair._1"`. A number inside a collection
of records reads as the numbers of each entry's items: `"muons._0.pt"` is a
`Jagged<f32>`, one slice of `pt` per entry, without decoding the other members.
(`_0` is the name RNTuple gives a collection's item.) Strings, records and what is
inside several collections read as lists, as a `Value` each entry: `"muons._0.name"`,
a list of strings, `"muons._0.hits._0.x"` one of lists of numbers; in a row, `Vec<String>`
and `Vec<Vec<f32>>`. An alternative of a variant (`"var._0"`,
and what is inside it, `"var._2.x"`) has a value only in the entries that hold it: it reads
as a collection of none or one: `Jagged<T>` for numbers, as `std::optional<T>` is.

### Types

| C++ type | Reads as |
|---|---|
| `bool`, integers, `float`, `double`, `std::byte`, enums | the Rust number |
| `std::array<T, N>` | `[T; N]` |
| `std::vector<T>`, `RVec<T>`, `std::set`, … of numbers | `Jagged<T>` |
| `std::string` | `String` |
| `std::bitset<N>` | `[bool; N]`; in a row, `Bitset<N>` too |
| `std::atomic<T>` | `T`; in a row, `AtomicI32`, … too |
| `Double32_t`, half precision, truncated and quantized reals | `f64`, `f32` |
| `std::optional<T>`, `std::unique_ptr<T>` of numbers | `Jagged<T>`, with 0 or 1 value; in a row, `Option<T>`, `Owned<T>` |
| `ROOT::RNTupleCardinality` | `u32` or `u64` |
| records, `std::pair`, `std::tuple` | `Value` (an object; members `_0`, `_1`, … for the last two); untyped, a `Struct` column |
| `std::variant` | `Value` (whichever it holds); untyped, a `Union` column |
| collections of anything else, nested ones, maps | `Value` (a list; a map's entries are `_0`, `_1`); untyped, a `List` column |
| a class ROOT stores from a struct of arrays (its SoA layout, ROOT 6.40 and later) | as the `std::vector` of its record type it is on disk |
| classes stored by a ROOT streamer | `Value` (an object, decoded from the class's description in the file) |

## Attribute sets

ROOT 6.42 can give an `RNTuple` attribute sets: `RNTuple`s of their own whose
entries each give values to a range of its entries. ROOT warns that they are
experimental. `RNTuple::attribute_sets` names them, and `RNTuple::attributes`
reads one: its fields are `_rangeStart` and `_rangeLen`, the entries an entry
is of, and the set's own under `_userData`.

`compact` and `copy_from` copy them with their `RNTuple`. `merge` makes one set of
each name, of all the fields of its sets, as ROOT's `hadd` does: the ranges of each
file's entries moved past the entries of the files before it, a field a file's set
lacks taking its default value there (a set that a file lacks still counts that
file's entries, which ROOT 6.42 does not).

`RNTupleWriter::attribute_set` makes a new one, of the fields of a struct that
derives `Root`, and `RNTupleWriter::attribute` gives it an entry: values for a range
of the entries filled so far, as ROOT's `CommitRange` does. Ranges may nest, overlap
or be empty. The set is written with its `RNTuple`, by `finish`, as ROOT 6.42's
`RNTupleWriter::CreateAttributeSet` writes one (schema version 1.0). ROOT marks that
API a prototype that may change; only ROOT 6.42 and later read the sets.

```rust
use rhizoid_io::{FileWriter, RNTupleOptions, WriteOptions};

#[derive(rhizoid_io::Root)]
struct Run {
    run: i32,
    tag: String,
}

# let dir = std::env::temp_dir().join(format!("rhizoid-guide-attrs-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# let path = dir.join("run.root");
let f = FileWriter::create(&path, WriteOptions::new())?;
let options = RNTupleOptions::new().column_names(["e"]);
let mut w = f.rntuple::<(f32,)>("Events", options)?;
w.attribute_set::<Run>("runs")?;
let first = w.len();
w.extend([(1.5,), (2.5,)])?;
w.attribute("runs", first..w.len(), &Run { run: 1, tag: "physics".into() })?;
w.finish()?;
f.finish()?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), rhizoid_io::Error>(())
```

```rust,no_run
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::columnar::Column;

let nt = File::open("run.root", ReadOptions::new())?.rntuple("Events")?;
for name in nt.attribute_sets() {
    let set = nt.attributes(name)?;
    if let Column::Values(starts) = set.read("_rangeStart", ..)? {
        println!("{name}: {} ranges, from entry {:?}", set.len(), starts.get(0));
    }
}
# Ok::<(), rhizoid_io::Error>(())
```

## Which format?

| | Tree | RNTuple |
|---|---|---|
| Readers | every ROOT, uproot, everything | ROOT 6.34 or later, recent uproot |
| Your classes | split or not | as records |
| Nested types | through classes | natively |
| Checksums | LZ4 only | every page and envelope |

Reading speeds are in the [benchmarks](../benchmarks/results.mdx).
