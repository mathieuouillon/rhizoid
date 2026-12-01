---
sidebar_position: 8
---

# Writing trees

A tree is written from [typed rows](typed-rows.md). The layout is the one ROOT
writes for the same branches, so that `TTree::Draw`, `TTreeReader`, RDataFrame
and uproot need nothing special.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, Root};

#[derive(Root)]
struct Event {
    run: u32,
    good: bool,
    p: [f64; 4],
    #[root(count = "nhit")]
    hit_e: Vec<f32>,
    #[root(count = "nhit")]
    hit_id: Vec<i32>,
    label: String,
}

rhizoid_io::create("out.root", |f| {
    let mut t = f.tree_with::<Event>("events", TreeOptions::new().title("simulated"))?;
    for i in 0..100_u16 {
        t.fill(&Event {
            run: 7,
            good: i % 2 == 0,
            p: [0.0, 0.0, f64::from(i), f64::from(i)],
            hit_e: vec![1.5; usize::from(i % 3)],
            hit_id: vec![i.into(); usize::from(i % 3)],
            label: format!("event {i}"),
        })?;
    }
    println!("{} entries", t.len());
    t.finish()
})?;

let tree = File::open("out.root")?.tree("events")?;
assert_eq!(tree.title(), "simulated");
let names: Vec<&str> = tree.branches().iter().map(|b| b.name()).collect();
assert_eq!(names, ["run", "good", "p", "nhit", "hit_e", "hit_id", "label"]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A counter is written just before the first field that uses it. Without
`#[root(count = …)]`, the counter of a field `hits` is `n_hits`.

## Several trees at once

Writers are independent, so a program may fill any number of trees (and
`RNTuple`s) in the same file, in any order:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, Root};

#[derive(Root)]
struct Run { run: i32, events: u64 }
#[derive(Root)]
struct Event { run: i32, x: f32 }

rhizoid_io::create("two.root", |f| {
    let mut runs = f.tree::<Run>("Runs")?;
    let mut events = f.mkdir("data")?.tree::<Event>("Events")?;
    for run in 1..=3 {
        let mut n = 0;
        for i in 0..10_u8 {
            events.fill(&Event { run, x: f32::from(i) })?;
            n += 1;
        }
        runs.fill(&Run { run, events: n })?;
    }
    events.finish()?;
    runs.finish()
})?;

let file = File::open("two.root")?;
assert_eq!(file.tree("Runs")?.len(), 3);
assert_eq!(file.tree("data/Events")?.len(), 30);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A tree whose writer is dropped without `finish` is finished when the file closes.
Calling `finish` is better: that is where you learn about an error.

## Columns typed when the program runs

A converter does not know its columns when it is compiled. `tree_columns` (and
`rntuple_columns`) takes their names and types, and its writer takes batches of
columns: the `Column`s a reader gives, so a tree read in batches can be written again
as it comes.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::Array;
use rhizoid_io::columnar::{Column, FieldType};
use rhizoid_io::streamer::Scalar;
use rhizoid_io::tree::Batch;

let fields = [
    ("run", FieldType::Scalar(Scalar::I32)),
    ("pt", FieldType::Vec(Box::new(FieldType::Scalar(Scalar::F32)))),
    ("label", FieldType::String),
];
rhizoid_io::create("columns.root", |f| {
    let mut tree = f.tree_columns("Events", &fields)?;
    tree.write(&Batch::from_columns([
        ("run", Column::Values(Array::I32(vec![1, 1]))),
        // Entry 0 has two values, entry 1 has one.
        ("pt", Column::Jagged { offsets: vec![0, 2, 3], values: Array::F32(vec![41.5, 20.25, 7.0]) }),
        ("label", Column::Strings(["a", "b"].into())),
    ])?)?;
    tree.finish()
})?;
assert_eq!(rhizoid_io::File::open("columns.root")?.tree("Events")?.len(), 2);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A `FieldType` is what a field of a [row](typed-rows.md) can be, and is written the
same way: numbers, strings, arrays, lists, and, nested, records (`columnar::Record`)
and, to an `RNTuple`, optional values, maps, sets, tuples and variants. A batch whose
column has another type than it was declared with is refused whole.
[Arrow record batches](arrow.md#writing) are written this way.

## Clusters and baskets

| Option | Default | Meaning |
|---|---|---|
| `title` | empty | the tree's title |
| `cluster_bytes` | 30 MB | uncompressed size at which the first cluster ends; later clusters hold as many entries. ROOT's rule (`fAutoFlush`) |
| `cluster_entries` | – | a cluster every `n` entries instead |
| `basket_bytes` | 128,000 | largest uncompressed basket, what reading one entry costs |

- Memory while writing is about one cluster per open tree.
- Smaller baskets make reading single entries cheaper and compress a little
  worse. See [compression](compression.md#baskets-and-compression).
- An entry larger than a basket gets one to itself.

## Errors in the middle

`fill` refuses a row whose lengths disagree and writes nothing of it. An I/O error
makes the writer fail, and everything up to the last cluster written is in the
file.

## Split trees of your classes

A field of a `#[derive(Root)]` type becomes a split branch. See
[user classes](user-classes.md#in-trees).
