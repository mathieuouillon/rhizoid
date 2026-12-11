---
sidebar_position: 11
---

# Compute with Polars

rhizoid reads; it has no cuts, expressions or joins. A dataframe library has: here
[Polars](https://docs.rs/polars). Columns are handed over as vectors, and a jagged one as a
list of series. The program on this page is not compiled by the tests of this site, as the
others are: it was run with Polars 0.55.

```toml title="Cargo.toml"
[dependencies]
polars = { version = "0.55", default-features = false, features = ["lazy"] }
```

```rust,ignore
use polars::prelude::*;
use rhizoid_io::columnar::Jagged;
use rhizoid_io::{File, ReadOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
    let (run, x, pt) = tree.read_columns::<(i32, f32, Jagged<f32>)>(["i32", "f32", "jet_pt"], ..)?;
    let pt: ListChunked = pt.iter().map(|jets| Series::new("".into(), jets)).collect();
    let frame = df!("run" => run, "x" => x, "pt" => pt.into_series())?;

    let hard = frame
        .lazy()
        .filter(col("x").gt(lit(10.0)))
        .select([col("x").mean(), len()])
        .collect()?;
    println!("{hard}");
    Ok(())
}
```
