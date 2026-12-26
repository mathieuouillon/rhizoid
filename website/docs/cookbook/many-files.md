---
sidebar_position: 3
---

# Read and merge many files

## Read a list of files

This reads each file on its own; to read their trees as one, use a
[chain](../guides/reading-trees.md#chains).

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event { run: i32, x: f64 }

# for (i, name) in ["a.root", "b.root", "c.root"].iter().enumerate() {
#     let f = FileWriter::create(name, WriteOptions::new())?;
#     let mut t = f.tree::<Event>("events", TreeOptions::new())?;
#     for k in 0..10 { t.fill(&Event { run: i as i32, x: f64::from(k) })?; }
#     t.finish()?;
#     f.finish()?;
# }
let mut sum = 0.0;
for path in ["a.root", "b.root", "c.root"] {
    let tree = File::open(path, ReadOptions::new())?.tree("events")?;
    sum += tree.column::<f64>("x")?.read(..)?.iter().sum::<f64>();
}
assert_eq!(sum, 135.0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

In parallel, one file per thread, with rayon:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rayon::prelude::*;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event { run: i32, x: f64 }

# for (i, name) in ["a.root", "b.root", "c.root"].iter().enumerate() {
#     let f = FileWriter::create(name, WriteOptions::new())?;
#     let mut t = f.tree::<Event>("events", TreeOptions::new())?;
#     for k in 0..10 { t.fill(&Event { run: i as i32, x: f64::from(k) })?; }
#     t.finish()?;
#     f.finish()?;
# }
let sum = ["a.root", "b.root", "c.root"]
    .par_iter()
    .map(|path| {
        let tree = File::open(path, ReadOptions::new())?.tree("events")?;
        Ok(tree.column::<f64>("x")?.read(..)?.iter().sum::<f64>())
    })
    .sum::<rhizoid_io::Result<f64>>()?;
assert_eq!(sum, 135.0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Merge trees

[`merge`](merge-files.md) copies trees as they are stored. Reading the rows and
writing them again, as here, is for changing them on the way:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event { run: i32, x: f64 }

# for (i, name) in ["a.root", "b.root"].iter().enumerate() {
#     let f = FileWriter::create(name, WriteOptions::new())?;
#     let mut t = f.tree::<Event>("events", TreeOptions::new())?;
#     for k in 0..10 { t.fill(&Event { run: i as i32, x: f64::from(k) })?; }
#     t.finish()?;
#     f.finish()?;
# }
let f = FileWriter::create("all.root", WriteOptions::new())?;
let mut out = f.tree::<Event>("events", TreeOptions::new())?;
for path in ["a.root", "b.root"] {
    for event in File::open(path, ReadOptions::new())?.tree("events")?.rows::<Event>()? {
        out.fill(&event?)?;
    }
}
out.finish()?;
f.finish()?;
assert_eq!(File::open("all.root", ReadOptions::new())?.tree("events")?.len(), 20);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Merge histograms

As `hadd` does: cells, sums of squares and statistics add, axes must be equal.

One case is refused here. When only one of the histograms has its sums (`tsumw`,
`tsumwx`...) and the other only its entries, `hadd` first computes the missing sums
from the bins; adding what is stored would give the mean of the one that has them.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Axis, Hist1, HistStats, Histogram};

# for name in ["a.root", "b.root"] {
#     let h = Hist1::<f64>::new("h", "", Axis::uniform(2, 0.0, 2.0)?)
#         .with_values_flow(vec![0.0, 1.0, 2.0, 3.0])?
#         .with_entries(6.0);
#     let f = FileWriter::create(name, WriteOptions::new())?;
#     f.put("h", &h)?;
#     f.finish()?;
# }
fn add(into: &mut Hist1<f64>, other: &Hist1<f64>) -> rhizoid_io::Result<()> {
    if into.edges() != other.edges() {
        return Err(rhizoid_io::Error::custom("the axes differ"));
    }
    let has_sums = |h: &Hist1<f64>| h.stats().tsumw != 0.0;
    let filled = |h: &Hist1<f64>| h.values().iter().any(|v| *v != 0.0);
    if has_sums(into) != has_sums(other) && filled(into) && filled(other) {
        return Err(rhizoid_io::Error::custom(
            "only one of the histograms has its sums (tsumw): set them in both, or in neither",
        ));
    }
    let plus = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a + b).collect::<Vec<f64>>();
    into.set_values_flow(plus(into.values_flow(), other.values_flow()))?;
    if !into.sumw2().is_empty() && !other.sumw2().is_empty() {
        into.set_sumw2(plus(into.sumw2(), other.sumw2()))?;
    }
    let b: HistStats = *other.stats();
    let a = into.stats_mut();
    a.entries += b.entries;
    a.tsumw += b.tsumw;
    a.tsumw2 += b.tsumw2;
    a.tsumwx += b.tsumwx;
    a.tsumwx2 += b.tsumwx2;
    Ok(())
}

let mut sum: Hist1<f64> = File::open("a.root", ReadOptions::new())?.get("h")?;
add(&mut sum, &File::open("b.root", ReadOptions::new())?.get("h")?)?;
let f = FileWriter::create("sum.root", WriteOptions::new())?;
f.put("h", &sum)?;
f.finish()?;

assert_eq!(sum.values(), [2.0, 4.0]);
assert_eq!(sum.stats().entries, 12.0);
# let mut with_sums = sum.clone();
# with_sums.stats_mut().tsumw = 6.0;
# assert!(add(&mut with_sums, &sum).is_err());
# assert!(add(&mut sum.clone(), &with_sums).is_err());
# add(&mut with_sums.clone(), &with_sums)?;
# let empty = Hist1::<f64>::new("h", "", Axis::uniform(2, 0.0, 2.0)?);
# add(&mut with_sums, &empty)?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
