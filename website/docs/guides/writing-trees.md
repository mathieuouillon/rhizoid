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
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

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

let f = FileWriter::create("out.root", WriteOptions::new())?;
let mut t = f.tree::<Event>("events", TreeOptions::new().title("simulated"))?;
for i in 0..100_u16 {
    t.fill(Event {
        run: 7,
        good: i % 2 == 0,
        p: [0.0, 0.0, f64::from(i), f64::from(i)],
        hit_e: vec![1.5; usize::from(i % 3)],
        hit_id: vec![i.into(); usize::from(i % 3)],
        label: format!("event {i}"),
    })?;
}
println!("{} entries", t.len());
t.finish()?;
f.finish()?;

let tree = File::open("out.root", ReadOptions::new())?.tree("events")?;
assert_eq!(tree.title(), "simulated");
let names: Vec<&str> = tree.branches().iter().map(|b| b.name()).collect();
assert_eq!(names, ["run", "good", "p", "nhit", "hit_e", "hit_id", "label"]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A counter is written just before the first field that uses it. Without
`#[root(count = …)]`, the counter of a field `hits` is `n_hits`. Columns name theirs
[in the options](#lists-that-share-a-counter).

## Several trees at once

Writers are independent, so a program may fill any number of trees (and
`RNTuple`s) in the same file, in any order:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Run { run: i32, events: u64 }
#[derive(Root)]
struct Event { run: i32, x: f32 }

let f = FileWriter::create("two.root", WriteOptions::new())?;
let mut runs = f.tree::<Run>("Runs", TreeOptions::new())?;
let mut events = f.mkdir("data")?.tree::<Event>("Events", TreeOptions::new())?;
for run in 1..=3 {
    let mut n = 0;
    for i in 0..10_u8 {
        events.fill(Event { run, x: f32::from(i) })?;
        n += 1;
    }
    runs.fill(Run { run, events: n })?;
}
events.finish()?;
runs.finish()?;
f.finish()?;

let file = File::open("two.root", ReadOptions::new())?;
assert_eq!(file.tree("Runs")?.len(), 3);
assert_eq!(file.tree("data/Events")?.len(), 30);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Call `finish` on every writer; the writers are `#[must_use]`, so the compiler warns
about one left unused. One dropped without it writes nothing more: the tree is
not in the file, its name stays taken, and the file's `finish` fails with an error that
names it ("the writer of `Events` was dropped before `finish` …"). A new file is then
left not closed (`File::open` recovers what was finished, with a diagnostic) or, with
[`replace_on_finish`](files-and-keys.md#running-a-job-again), removed; an update is not
committed.

## Columns you already have

`put_tree` (and `put_rntuple`) writes a whole tree of columns at once, a branch for each.
Vectors of numbers, of strings, of arrays, of vectors and of records are columns:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::columnar::Jagged;
use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};

let run = vec![1_i32, 1];
let pt = vec![vec![41.5_f32, 20.25], vec![7.0]];
let label = vec!["a".to_string(), "b".to_string()];

let f = FileWriter::create("columns.root", WriteOptions::new())?;
f.put_tree("Events", [("run", run.into()), ("pt", pt.into()), ("label", label.into())], TreeOptions::new())?;
f.finish()?;

let tree = File::open("columns.root", ReadOptions::new())?.tree("Events")?;
assert_eq!(tree.len(), 2);
assert_eq!(tree.column::<Jagged<f32>>("pt")?.read(..)?.get(1), Some(&[7.0][..]));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

So are the `Column`s a reader gives: what is read can be written again.

## Columns typed when the program runs

A converter does not know its columns when it is compiled, nor has it all of them at
once. `tree_columns` (and `rntuple_columns`) takes their names and types, and its writer
takes batches of columns, so a tree read in batches can be written again as it comes.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::columnar::{Column, FieldType};
use rhizoid_io::columnar::Batch;
use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};

let fields = [
    ("run", FieldType::of::<i32>()),
    ("pt", FieldType::of::<Vec<f32>>()),
    ("label", FieldType::of::<String>()),
];
let f = FileWriter::create("columns.root", WriteOptions::new())?;
let mut tree = f.tree_columns("Events", &fields, TreeOptions::new())?;
for run in 1..=3 {
    tree.write(&Batch::from_columns([
        ("run", Column::from(vec![run, run])),
        ("pt", Column::from(vec![vec![41.5_f32, 20.25], vec![7.0]])),
        ("label", Column::from(vec!["a".to_string(), "b".to_string()])),
    ])?)?;
}
tree.finish()?;
f.finish()?;
assert_eq!(File::open("columns.root", ReadOptions::new())?.tree("Events")?.len(), 6);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A `FieldType` is what a field of a [row](typed-rows.md) can be, and is written the
same way: numbers, strings, arrays, lists, maps, sets, pairs, records
(`columnar::Record`) and, to an `RNTuple`, optional values, tuples, variants, atomics,
bitsets and owned values (`columnar::Owned`). The type
of a column is `FieldType::try_from(&column)`. A batch whose
column has another type than it was declared with is refused whole.

## Lists that share a counter

A column of lists has a counter of its own, `n_pt` for `pt`, unless
`TreeOptions::counters` names another, by the column's name or a pattern (`*` is any
letters, `?` one). This holds for `put_tree` and `tree_columns`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, TreeOptions, WriteOptions};

let pt = vec![vec![41.5_f32, 20.25], vec![7.0]];
let charge = vec![vec![1, -1], vec![1]];
let options = TreeOptions::new().counters([("Muon_*", "nMuon")]);

let f = FileWriter::create("muons.root", WriteOptions::new())?;
f.put_tree("Events", [("Muon_pt", pt.clone().into()), ("Muon_charge", charge.into())], options.clone())?;
let uneven = vec![vec![1], vec![1]];
let wrong = f.put_tree("Uneven", [("Muon_pt", pt.into()), ("Muon_charge", uneven.into())], options).unwrap_err();
assert_eq!(wrong.kind(), ErrorKind::InvalidInput);   // entry 0 has 2 values, and 1
f.finish()?;

let tree = File::open("muons.root", ReadOptions::new())?.tree("Events")?;
let names: Vec<&str> = tree.branches().iter().map(|b| b.name()).collect();
assert_eq!(names, ["nMuon", "Muon_pt", "Muon_charge"]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The counter may be a column too, of integers: it keeps its type, and a batch where it is
not the number of values is refused. `Tree::counters` gives the counters of a tree you
read, so that [a skim](../cookbook/skim.md#every-branch-without-a-struct) keeps them. An
`RNTuple` has no counters: each of its lists says its own length.

## Clusters and baskets

| Option | Default | Meaning |
|---|---|---|
| `title` | empty | the tree's title |
| `cluster_bytes` | 30 MB | uncompressed size at which the first cluster ends; later clusters hold as many entries. ROOT's rule (`fAutoFlush`) |
| `cluster_entries` | – | a cluster every `n` entries instead |
| `basket_bytes` | 128,000 | largest uncompressed basket, what reading one entry costs |
| `compression` | the file's | how the baskets are compressed |
| `branch_compression` | the tree's | the same, of one branch |
| `counters` | `n_` and the column's name | which branch counts [each column of lists](#lists-that-share-a-counter) |
| `if_exists` | `Refuse` | what to do about [a tree that is there](updating-files.md#extending-a-tree) |

- Memory while writing is about one cluster per open tree.
- Smaller baskets make reading single entries cheaper and compress a little
  worse. See [compression](compression.md#baskets-and-compression).
- An entry larger than a basket gets one to itself.

## Errors in the middle

`fill` refuses a row whose lengths disagree and writes nothing of it. After an I/O
error the writer is done for: a cluster is missing, so `fill` and `finish` fail from then
on, and the tree is not in the file. In an update, `abort` the file on that error, and
nothing of the update is in it
([the error path](updating-files.md#when-something-fails)).

A name belongs to its writer until it is finished:
[one writer a name](updating-files.md#one-writer-a-name).

## Split trees of your classes

A field of a `#[derive(Root)]` type becomes a split branch, and so do a `Vec` of one, a
map and a pair. See [user classes](user-classes.md#in-trees).
