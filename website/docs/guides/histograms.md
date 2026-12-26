---
sidebar_position: 2
---

# Histograms

A histogram in rhizoid is a **data model**: the axes, the cells and the
statistics a file stores, as plain data. It does not fill, fit or draw. That is
a division of labour, the same as uproot's: the file library moves the numbers
faithfully, and a histogram library works with them.

## The types

| Type | ROOT classes |
|---|---|
| `Hist1<T>` | `TH1C`, `TH1S`, `TH1I`, `TH1L`, `TH1F`, `TH1D` |
| `Hist2<T>` | `TH2C` … `TH2D` |
| `Hist3<T>` | `TH3C` … `TH3D` |

`T` is the cell type: `i8`, `i16`, `i32`, `i64`, `f32` or `f64`. `TH1L` and its
2D and 3D siblings exist in ROOT from 6.32.

## Reading one

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::objects::{Hist1, Hist2};

let file = File::open("hists.root", ReadOptions::new())?;
let h: Hist1<f64> = file.get("h1d")?;

println!("{} ({})", h.name(), h.title());
println!("{} bins from {} to {}", h.x_axis().nbins(), h.x_axis().min(), h.x_axis().max());
assert_eq!(h.x_axis().title(), "x [GeV]");

// Cells in range, then with the underflow first and the overflow last.
assert_eq!(h.values().len() + 2, h.values_flow().len());
assert_eq!(h.edges().len(), h.values().len() + 1);

let h2: Hist2<f64> = file.get("h2d")?;
assert_eq!(h2.values().len(), (h2.x_axis().nbins() * h2.y_axis().nbins()) as usize);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The type must match the class. Asking for a `Hist1<f32>` where the file has a
`TH1D` is an error that says so:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::objects::Hist1;
use rhizoid_io::{ErrorKind, File, ReadOptions};

let file = File::open("hists.root", ReadOptions::new())?;
let wrong = file.get::<Hist1<f32>>("h1d").unwrap_err();
assert_eq!(wrong.kind(), ErrorKind::ClassMismatch);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

When you do not know the class, look at the key first
([below](#any-histogram)).

## How cells are laid out

Cells are stored as ROOT stores them: the under- and overflow of every axis
included, **x fastest**. For axes of `nx`, `ny`, `nz` bins,

```text
cell(i, j, k) = i + (nx + 2) * (j + (ny + 2) * k)
```

where index 0 is the underflow, `1..=n` are the bins and `n + 1` is the
overflow. `values_flow()` is that array; `values()` is the in-range part of it,
in the same order.

```rust
use rhizoid_io::objects::{Axis, Hist2};

let x = Axis::uniform(3, 0.0, 3.0)?;
let y = Axis::variable(&[0.0, 1.0, 10.0])?;
let cells: Vec<f64> = (0..20).map(f64::from).collect();      // (3 + 2) × (2 + 2)
let h = Hist2::<f64>::new("h2", "", x, y).with_values_flow(cells)?;

let at = |i: usize, j: usize| h.values_flow()[i + (3 + 2) * j];
assert_eq!(at(1, 1), 6.0);                                    // the first bin
assert_eq!(h.values(), [6.0, 7.0, 8.0, 11.0, 12.0, 13.0]);    // in range
assert_eq!(h.get(0, 0), Some(6.0));                           // one cell, from 0
assert_eq!(h.get(2, 1), Some(13.0));
assert_eq!(h.get(3, 0), None);                                // outside the axes
# Ok::<(), rhizoid_io::Error>(())
```

## Axes

```rust
use rhizoid_io::objects::Axis;

let uniform = Axis::uniform(100, 0.0, 200.0)?.with_title("p_{T} [GeV]");
assert_eq!(uniform.edges().len(), 101);
assert!(!uniform.is_variable());

let variable = Axis::variable(&[0.0, 10.0, 25.0, 50.0, 200.0])?;
assert_eq!(variable.nbins(), 4);

// Edges must increase, and bounds must be finite.
assert!(Axis::variable(&[0.0, 0.0]).is_err());
assert!(Axis::uniform(0, 0.0, 1.0).is_err());
# Ok::<(), rhizoid_io::Error>(())
```

Axes with labelled bins (`SetBinLabel`) keep them:
`axis.labels()` gives `(bin, label)` pairs, bins counted from 1. `set_label(bin, label)`
sets one, and `Axis::categories(["mu", "el"])` is an axis of a bin for each.

## Errors and statistics

`sumw2()` is the sum of squared weights per cell, or empty when the histogram
does not store it. In the second case ROOT takes the error to be the square root
of the content.

```rust
use rhizoid_io::objects::{Axis, Hist1};

let h = Hist1::<f64>::new("h", "", Axis::uniform(2, 0.0, 2.0)?)
    .with_values_flow(vec![0.0, 9.0, 4.0, 0.0])?
    .with_sumw2(vec![0.0, 12.0, 4.0, 0.0])?;

let errors: Vec<f64> = if h.sumw2().is_empty() {
    h.values_flow().iter().map(|v| v.abs().sqrt()).collect()
} else {
    h.sumw2().iter().map(|s| s.sqrt()).collect()
};
assert_eq!(errors[2], 2.0);
# Ok::<(), rhizoid_io::Error>(())
```

`stats()` holds the sums ROOT keeps for the mean and the RMS of what was filled,
which are not the same as those of the bins. They are stored and returned as
they are:

| Field | ROOT member | Meaning |
|---|---|---|
| `entries` | `fEntries` | number of fills |
| `tsumw`, `tsumw2` | `fTsumw`, `fTsumw2` | Σw, Σw² in range |
| `tsumwx`, `tsumwx2` | `fTsumwx`, `fTsumwx2` | Σwx, Σwx² |
| `tsumwy`, `tsumwy2`, `tsumwxy` | … | the same for y, and Σwxy |
| `tsumwz`, `tsumwz2`, `tsumwxz`, `tsumwyz` | … | and for z |

The mean and standard deviation ROOT prints:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::objects::Hist1;
use rhizoid_io::{File, ReadOptions};

let h: Hist1<f64> = File::open("hists.root", ReadOptions::new())?.get("h1d")?;
let s = h.stats();
let mean = s.tsumwx / s.tsumw;
let stddev = (s.tsumwx2 / s.tsumw - mean * mean).abs().sqrt();
println!("mean {mean}, std dev {stddev}, {} entries", s.entries);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Writing one

Build it from cells, set what you know, put it in a file:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Axis, Hist1};

let mut h = Hist1::<f64>::new("h_pt", "muon p_{T}", Axis::uniform(4, 0.0, 200.0)?)
    .with_values_flow(vec![0.0, 3.0, 9.0, 4.0, 1.0, 2.0])?
    .with_entries(19.0);
h.x_axis_mut().set_title("p_{T} [GeV]");

let f = FileWriter::create("out.root", WriteOptions::new())?;
f.put("h_pt", &h)?;
f.finish()?;
assert_eq!(File::open("out.root", ReadOptions::new())?.get::<Hist1<f64>>("h_pt")?, {
    // What is read back is equal, apart from what the file adds (its own
    // copy of members this model does not show).
    let back: Hist1<f64> = File::open("out.root", ReadOptions::new())?.get("h_pt")?;
    assert_eq!(back.values_flow(), h.values_flow());
    back
});
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

rhizoid does not compute the statistics from the cells: they stay zero until you
give them. What ROOT 6.42 then says of the histogram above:

| You set | `GetEntries()` | `GetMean()` | `GetStdDev()` |
|---|---|---|---|
| the cells only | 0 | 0 | 0 |
| `with_entries(19.0)` | 19 | 83.8 | 39.2 |
| `with_entries(19.0)`, and `tsumw` without `tsumwx` | 19 | 0 | 0 |

With the entries and no sums, ROOT computes the mean and the standard deviation from
the bins in range, in 1D, 2D and 3D. `hadd` adds the entries of such histograms, and
those of a histogram without entries count as 0. To give the mean of the values
themselves, set all the sums of its dimension, not some, with `stats_mut()`.

A histogram that was read and written again keeps the members the model does not
show: line colours, fill style, fitted functions.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::Hist1;

let mut h: Hist1<f64> = File::open("hists.root", ReadOptions::new())?.get("h1d")?;
h.set_title("renamed");
let f = FileWriter::create("copy.root", WriteOptions::new())?;
f.put("h1d", &h)?;
f.finish()?;

let (old, new) = (File::open("hists.root", ReadOptions::new())?, File::open("copy.root", ReadOptions::new())?);
let color = |f: &File| f.get_dyn("h1d").and_then(|o| o.f64("fLineColor"));
assert_eq!(color(&old)?, color(&new)?);
assert_eq!(new.get::<Hist1<f64>>("h1d")?.title(), "renamed");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Any histogram {#any-histogram}

A `Box<dyn Histogram>` reads a histogram of any dimension and type of cells, with the
cells as `f64`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::objects::Histogram;

let file = File::open("hists.root", ReadOptions::new())?;
let mut seen = 0;
for key in file.keys().filter(|k| k.class_name().starts_with("TH")) {
    let h: Box<dyn Histogram> = file.get(key.name())?;
    let total: f64 = h.values_flow_f64().iter().sum();
    println!("{} ({}): {}D, sum {total}", h.name(), h.class_name(), h.dimension());
    seen += 1;
}
assert!(seen >= 4);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A histogram also reads as one whose cells hold all the values of its own: a `TH1F` as
`Hist1<f64>` (and so a `TH1I`, but not a `TH1L`, whose cells may not fit). It is written
back as what it was read as: a `TH1D`.

## Converting to and from a histogram library

The same trait is the bridge: `axes()`, `values_flow_f64()`, `sumw2()` and
`stats()` are everything another library needs, and `Hist1::new` with
`with_values_flow`, `with_sumw2`, `with_entries` and `stats_mut` is the way back. With
[`ndhistogram`](https://docs.rs/ndhistogram):

```rust
use ndhistogram::axis::Variable;
use ndhistogram::{Hist1D, Histogram as _, ndhistogram};
use rhizoid_io::objects::{Axis, Hist1, Histogram};

type Mine = Hist1D<Variable<f64>, f64>;

fn from_root(h: &dyn Histogram) -> Result<Mine, Box<dyn std::error::Error>> {
    let mut mine = ndhistogram!(Variable::new(h.axes()[0].edges())?);
    for (to, from) in mine.values_mut().zip(h.values_flow_f64()) {
        *to = from;
    }
    Ok(mine)
}

// `ndhistogram` does not count its fills: the caller does.
fn to_root(mine: &Mine, edges: &[f64], entries: f64) -> rhizoid_io::Result<Hist1<f64>> {
    let cells = mine.values().copied().collect();
    let h = Hist1::new("h", "", Axis::variable(edges)?).with_values_flow(cells)?;
    Ok(h.with_entries(entries))
}

let h = Hist1::<i32>::new("h", "", Axis::uniform(2, 0.0, 2.0)?)
    .with_values_flow(vec![0, 5, 7, 1])?
    .with_entries(13.0);
let mut mine = from_root(&h)?;
mine.fill(&0.5);
let back = to_root(&mine, &h.axes()[0].edges(), h.entries() + 1.0)?;
assert_eq!((back.values(), back.entries()), ([6.0, 7.0].as_slice(), 14.0));
# Ok::<(), Box<dyn std::error::Error>>(())
```
