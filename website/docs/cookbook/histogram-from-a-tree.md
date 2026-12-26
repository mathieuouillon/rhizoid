---
sidebar_position: 2
---

# Fill a histogram from a tree

rhizoid has no `Fill`: that is a histogram library's job. This recipe fills a histogram
of [`ndhistogram`](https://docs.rs/ndhistogram), weighted, and writes it as a `TH1D`.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use ndhistogram::axis::Uniform;
use ndhistogram::value::WeightedSum;
use ndhistogram::{Histogram, ndhistogram};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Axis, Hist1};

let mut hist = ndhistogram!(Uniform::new(50, 0.0, 250.0)?; WeightedSum);
let mut entries = 0;
let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
for batch in tree.reader().projection(["f32"]).build()? {
    for x in batch?.get::<f32>("f32")? {
        hist.fill_with(&f64::from(x), 0.5);
        entries += 1;
    }
}

// The cells of both are the underflow, the bins and the overflow.
let h = Hist1::<f64>::new("h_f32", "f32", Axis::uniform(50, 0.0, 250.0)?)
    .with_values_flow(hist.values().map(|v| v.get()).collect())?
    .with_sumw2(hist.values().map(|v| v.variance()).collect())?
    .with_entries(f64::from(entries));
let f = FileWriter::create("hists.root", WriteOptions::new())?;
f.put("h_f32", &h)?;
f.finish()?;

assert_eq!(h.entries(), 1001.0);
assert_eq!(h.values_flow().iter().sum::<f64>(), 500.5);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

With the number of entries and no other [statistics](../guides/histograms.md#errors-and-statistics),
ROOT computes the mean and the RMS it prints from the bins. To give it those of the values,
sum `w`, `w²`, `w·x` and `w·x²` of the values in range as you fill, and set `tsumw`,
`tsumw2`, `tsumwx` and `tsumwx2` with `stats_mut()`.

## In parallel

Fill one histogram per batch and add them up: with the `rayon` feature, `par_batches` gives
the batches, and rayon's `fold` and `reduce` do the rest.

## Jagged

For one entry per muon rather than per event, loop over the values of the jagged
column: `batch.get::<Jagged<f32>>("Muon_pt")?.values()`.
