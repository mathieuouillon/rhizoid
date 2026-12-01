---
sidebar_position: 11
---

# Query with DataFusion or Polars

rhizoid reads; it has no cuts, expressions or joins. Arrow is the way to a library that
does. The programs on this page are not compiled by the tests of this site, as the others
are: they were run with DataFusion 56 and Polars 0.55.

## DataFusion

[`rhizoid-arrow`](../guides/arrow.md) gives the record batches DataFusion computes with:

```toml title="Cargo.toml"
[dependencies]
datafusion = { version = "56", default-features = false, features = ["sql", "nested_expressions"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

```rust,ignore
use datafusion::prelude::*;
use rhizoid_arrow::TreeExt;
use rhizoid_io::File;
use rhizoid_io::read::BatchSize;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tree = File::open("events.root")?.tree("events")?;
    let batches = tree
        .record_batches(["i32", "f32", "jet_pt"], BatchSize::Cluster)?
        .collect::<Result<Vec<_>, _>>()?;

    let ctx = SessionContext::new();
    let events = ctx.read_batches(batches)?;
    ctx.register_table("events", events.into_view())?;

    let hard = ctx
        .sql("SELECT count(*) AS n, avg(f32) AS mean FROM events WHERE f32 > 10")
        .await?;
    hard.show().await?;

    // A row for each jet.
    let jets = ctx
        .sql("SELECT i32, unnest(jet_pt) AS pt FROM events")
        .await?
        .filter(col("pt").gt(lit(1.0)))?;
    println!("{} jets", jets.count().await?);
    Ok(())
}
```

The `arrow` of DataFusion must be the one `rhizoid-arrow` uses: cargo says so if it is not.
`ChainExt` gives the batches of many files. What DataFusion computes goes back to a file as
[record batches do](../guides/arrow.md#writing).

## Polars

Polars has Arrow of its own, so columns are handed over as vectors, and a jagged one as a
list of series:

```toml title="Cargo.toml"
[dependencies]
polars = { version = "0.55", default-features = false, features = ["lazy"] }
```

```rust,ignore
use polars::prelude::*;
use rhizoid_io::File;
use rhizoid_io::columnar::Jagged;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tree = File::open("events.root")?.tree("events")?;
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
