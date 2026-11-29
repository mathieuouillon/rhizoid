---
sidebar_position: 3
---

# Read and merge many files

## Read a list of files

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, Row};

#[derive(Row)]
struct Event { run: i32, x: f64 }

# for (i, name) in ["a.root", "b.root", "c.root"].iter().enumerate() {
#     rhizoid_io::create(name, |f| {
#         let mut t = f.tree::<Event>("events")?;
#         for k in 0..10 { t.fill(&Event { run: i as i32, x: f64::from(k) })?; }
#         t.finish()
#     })?;
# }
let mut sum = 0.0;
for path in ["a.root", "b.root", "c.root"] {
    let tree = File::open(path)?.tree("events")?;
    sum += tree.branch::<f64>("x")?.read(..)?.iter().sum::<f64>();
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
use rhizoid_io::{File, Row};

#[derive(Row)]
struct Event { run: i32, x: f64 }

# for (i, name) in ["a.root", "b.root", "c.root"].iter().enumerate() {
#     rhizoid_io::create(name, |f| {
#         let mut t = f.tree::<Event>("events")?;
#         for k in 0..10 { t.fill(&Event { run: i as i32, x: f64::from(k) })?; }
#         t.finish()
#     })?;
# }
let sum = ["a.root", "b.root", "c.root"]
    .par_iter()
    .map(|path| {
        let tree = File::open(path)?.tree("events")?;
        Ok(tree.branch::<f64>("x")?.read(..)?.iter().sum::<f64>())
    })
    .sum::<rhizoid_io::Result<f64>>()?;
assert_eq!(sum, 135.0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Merge trees

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, Row};

#[derive(Row)]
struct Event { run: i32, x: f64 }

# for (i, name) in ["a.root", "b.root"].iter().enumerate() {
#     rhizoid_io::create(name, |f| {
#         let mut t = f.tree::<Event>("events")?;
#         for k in 0..10 { t.fill(&Event { run: i as i32, x: f64::from(k) })?; }
#         t.finish()
#     })?;
# }
rhizoid_io::create("all.root", |f| {
    let mut out = f.tree::<Event>("events")?;
    for path in ["a.root", "b.root"] {
        for event in File::open(path)?.tree("events")?.rows::<Event>()? {
            out.fill(&event?)?;
        }
    }
    out.finish()
})?;
assert_eq!(File::open("all.root")?.tree("events")?.num_entries(), 20);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Merge histograms

As `hadd` does: cells, sums of squares and statistics add, axes must be equal.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::File;
use rhizoid_io::objects::{Axis, Hist1, HistStats, Histogram};

# for name in ["a.root", "b.root"] {
#     let mut h = Hist1::<f64>::new("h", "", Axis::uniform(2, 0.0, 2.0)?).with_values_flow(vec![0.0, 1.0, 2.0, 3.0])?;
#     h.stats_mut().entries = 6.0;
#     rhizoid_io::create(name, |f| f.put("h", &h))?;
# }
fn add(into: &mut Hist1<f64>, other: &Hist1<f64>) -> rhizoid_io::Result<()> {
    if into.edges() != other.edges() {
        return Err(rhizoid_io::Error::custom("the axes differ"));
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

let mut sum: Hist1<f64> = File::open("a.root")?.get("h")?;
add(&mut sum, &File::open("b.root")?.get("h")?)?;
rhizoid_io::create("sum.root", |f| f.put("h", &sum))?;

assert_eq!(sum.values(), [2.0, 4.0]);
assert_eq!(sum.stats().entries, 12.0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
