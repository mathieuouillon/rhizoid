---
sidebar_position: 6
---

# Selections, projections and batches

## Selecting entries

Every read takes a selection. Ranges convert to one:

| Selection | Entries |
|---|---|
| `..` | all |
| `0..1000` | 0 to 999 |
| `5..=9` | 5 to 9 |
| `100..` | 100 to the end |
| `EntrySelection::from_ranges([0..10, 500..510])` | two runs |
| `EntrySelection::from_entry_list(&[3, 17, 42])` | exactly these |

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::read::EntrySelection;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let x = tree.column::<f32>("f32")?;

assert_eq!(x.read(0..10)?.len(), 10);
assert_eq!(x.read(1000..)?.len(), 1);

let picked = EntrySelection::from_entry_list(&[3, 17, 900]);
assert_eq!(x.read(&picked)?.len(), 3);

// Outside the tree is an error, not an empty result.
assert!(x.read(0..5000).is_err());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Entry lists may come in any order and may repeat; a selection is kept sorted
and without duplicates, so what is read comes back in entry order.

### Combining

```rust
use rhizoid_io::read::EntrySelection;

let good_runs = EntrySelection::from_ranges([0..100, 200..300]);
let triggered = EntrySelection::from_entry_list(&[5, 150, 250, 299]);

assert_eq!(good_runs.intersect(&triggered).selected(1000), 3);   // 5, 250, 299
assert_eq!(good_runs.union(&triggered).selected(1000), 201);     // and 150

// `and_then` selects among the entries already selected: here, the first
// ten of the good runs' entries.
let first = good_runs.and_then(&EntrySelection::from(0..10));
assert_eq!(first, EntrySelection::from(0..10));
```

### A cut in two passes

Read the columns the cut needs, build the selection, then read the rest for the
entries that pass. Baskets without any such entry are never fetched:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::read::EntrySelection;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;

let f = tree.column::<f32>("f32")?.read(..)?;
let passing: Vec<u64> = (0_u64..).zip(&f).filter(|(_, v)| **v > 240.0).map(|(i, _)| i).collect();
let cut = EntrySelection::from_entry_list(&passing);

let jets = tree.column::<Vec<f32>>("jet_pt")?.read(&cut)?;
assert_eq!(jets.len(), passing.len());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

To write what passes to a file, every branch of it and with the same counters, see
[the skim](../cookbook/skim.md#every-branch-without-a-struct).

## Several columns: the reader

`tree.reader()` reads several branches together, one batch at a time. A batch is
one cluster by default, so each basket is fetched and decompressed once:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let mut entries = 0;
for batch in tree.reader().projection(["f32", "jet_pt"]).build()? {
    let batch = batch?;
    let x: Vec<f32> = batch.get::<f32>("f32")?;
    let jets = batch.get::<Vec<f32>>("jet_pt")?;
    assert_eq!(x.len(), jets.len());
    entries += batch.len();
}
assert_eq!(entries, 1001);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Builder method | Effect |
|---|---|
| `projection([...])` | which branches; a group stands for its sub-branches. Default: every readable one |
| `selection(s)` | which entries. Default: all |
| `batch_size(BatchSize::Cluster)` | one batch per cluster (default) |
| `batch_size(BatchSize::entries(n))` | batches of `n` selected entries ([what they cost](#the-size-of-a-batch)) |
| `offset(n)`, `limit(n)` | skip and stop, counted in selected entries |
| `columns()` | what will be read |
| `build()` | an iterator of batches |
| `rows::<R>()` | an iterator of [typed rows](typed-rows.md) |
| `par_batches()` | a rayon parallel iterator (feature `rayon`) |
| `par_rows::<R>()`, `par_rows_of` | the same, of typed rows |

Mistakes (an unknown branch, entries outside the tree) are reported when the
reader is built (`build`, `rows`, `par_batches`), before anything is read.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::read::{BatchSize, EntrySelection};
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let sizes: Vec<usize> = tree
    .reader()
    .projection(["f32"])
    .selection(EntrySelection::from_ranges([0..250, 500..750]))
    .offset(100)
    .limit(300)
    .batch_size(BatchSize::entries(128))
    .build()?
    .map(|b| b.map(|b| b.len()))
    .collect::<Result<_, _>>()?;
assert_eq!(sizes, [128, 128, 44]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`batch.entry_ranges()` says which entries a batch holds, and `into_columns()`
gives the columns by value.

### The size of a batch

A batch of one cluster reads whole baskets and pages. One of another size ends inside
them, and the next begins where it ended:

| | What is cut | Cost |
|---|---|---|
| `RNTuple` | a page | none: the reader keeps the page, decoded, for the next batch. At most one for each column |
| tree | a basket | none: the reader keeps the basket, decompressed, for the next batch. One for each branch, and two while a batch goes from one basket to the next; no more together than an object may take (`ReadLimits::max_object_bytes`): past that, a basket is read again for each batch that holds part of it |

So small batches are nearly free, and a reader takes the memory of a basket or a page
for each column until its last batch. `par_batches` and `par_rows` of a tree keep none, as
its batches may be read in any order: there, a batch should hold a few baskets
(`rhizoid tree FILE:tree` shows how many entries one has), or a cluster, the default.

## In parallel

With the `rayon` feature, batches are independent pieces of work:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rayon::iter::ParallelIterator;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let sum: f64 = tree
    .reader()
    .projection(["f32"])
    .par_batches()?
    .map(|batch| {
        let x = batch?.get::<f32>("f32")?;
        Ok(x.iter().map(|v| f64::from(*v)).sum::<f64>())
    })
    .sum::<rhizoid_io::Result<f64>>()?;
println!("{sum}");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

It runs on the rayon pool you are in, so `ThreadPool::install` chooses how many
threads are used. Batches keep their order: `collect` gives them as `build`
would.

With the feature, every read also uses that pool. `reader().build()`, `rows` and
`read_columns` read the columns of a batch in parallel, one on each thread. Where that
is quicker, as for one column much larger than the others or for a few more columns than
threads, those of several baskets are read one after the other, the baskets of each
decompressed in parallel, as `column` and `read` do, a few per thread at a time. The
values are the same, and so is the error when several columns have one: that of the
first of them.

Reading 200 branches of 32,000 events of a CMS file takes 0.19 s with `build` on 8
threads, and 1.0 s on one (Ryzen 7 9700X, December 2026). More is in memory meanwhile:
each thread holds the compressed bytes of its column and one unpacked basket, or its
unpacked pages. The unpacked baskets take no more than an object may, all threads
together: a column whose basket does not fit beside the others is read again, alone.
`par_batches` holds whole batches, about one for each thread, or more where a column has
several compressed baskets or pages in a batch: a thread that waits for them may begin
another batch.

If you read several files in parallel yourself, with a `par_iter` over their names, a
thread that waits for the columns of one may begin another, and hold both, and in that
one another. The `par_batches` of a [chain](reading-trees.md#chains) of the files, with
as many batches as threads or more, reads the columns of each in turn: a thread waits
only for the baskets of a column that has several in a batch, as above.

Nothing needs rayon to be parallel, though: `Tree` is `Send + Sync`, so
`std::thread::scope` with one branch per thread works as well.
