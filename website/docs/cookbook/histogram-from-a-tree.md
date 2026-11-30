---
sidebar_position: 2
---

# Fill a histogram from a tree

rhizoid has no `Fill`, so this recipe has one: twenty lines that keep the sums
ROOT keeps, so that the mean and RMS ROOT prints are those of the values and not
of the bins.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::File;
use rhizoid_io::objects::{Axis, Hist1};

struct Filler { bins: usize, low: f64, high: f64, cells: Vec<f64>, sumw2: Vec<f64>, sums: [f64; 5] }

impl Filler {
    fn new(bins: usize, low: f64, high: f64) -> Self {
        Filler { bins, low, high, cells: vec![0.0; bins + 2], sumw2: vec![0.0; bins + 2], sums: [0.0; 5] }
    }

    fn fill(&mut self, x: f64, w: f64) {
        let cell = if x < self.low {
            0
        } else if x >= self.high || x.is_nan() {
            self.bins + 1
        } else {
            1 + ((x - self.low) / (self.high - self.low) * self.bins as f64) as usize
        };
        self.cells[cell] += w;
        self.sumw2[cell] += w * w;
        self.sums[0] += 1.0;
        if (1..=self.bins).contains(&cell) {
            for (sum, v) in self.sums[1..].iter_mut().zip([w, w * w, w * x, w * x * x]) {
                *sum += v;
            }
        }
    }

    fn finish(self, name: &str, title: &str) -> rhizoid_io::Result<Hist1<f64>> {
        let axis = Axis::uniform(self.bins as u32, self.low, self.high)?;
        let mut h = Hist1::new(name, title, axis)
            .with_values_flow(self.cells)?
            .with_sumw2(self.sumw2)?;
        let s = h.stats_mut();
        [s.entries, s.tsumw, s.tsumw2, s.tsumwx, s.tsumwx2] = self.sums;
        Ok(h)
    }
}

let mut filler = Filler::new(50, 0.0, 250.0);
let tree = File::open("events.root")?.tree("events")?;
for batch in tree.reader().projection(["f32"]).build()? {
    for x in batch?.get::<f32>("f32")? {
        filler.fill(f64::from(x), 1.0);
    }
}
let h = filler.finish("h_f32", "f32")?;
rhizoid_io::create("hists.root", |f| f.put("h_f32", &h))?;

assert_eq!(h.entries(), 1001.0);
assert_eq!(h.values_flow().iter().sum::<f64>(), 1001.0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## In parallel

Fill one histogram per batch and add them up. With rayon, `fold` and `reduce` do
it; the sums add like the cells do.

## Weighted, jagged

For one entry per muon rather than per event, loop over the values of the jagged
column: `batch.get::<Jagged<f32>>("Muon_pt")?.values()`.
