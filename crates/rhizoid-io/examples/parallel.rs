//! Sums a branch on every processor, a cluster at a time.
//!
//! ```text
//! cargo run --release -p rhizoid-io --features rayon --example parallel
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use std::time::Instant;

use rayon::iter::ParallelIterator;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Result, Root, WriteOptions};

#[derive(Root)]
struct Event {
    x: f64,
}

fn main() -> Result<()> {
    let path = std::env::temp_dir().join("rhizoid-example-parallel.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    let options = TreeOptions::new().cluster_entries(50_000);
    let mut t = f.tree::<Event>("t", options)?;
    for i in 0..1_000_000_u32 {
        t.fill(&Event {
            x: f64::from(i).sqrt(),
        })?;
    }
    t.finish()?;
    f.finish()?;

    let tree = File::open(&path, ReadOptions::new())?.tree("t")?;
    let start = Instant::now();
    let one: f64 = tree.column::<f64>("x")?.read(..)?.iter().sum();
    println!("one thread: {one:.1} in {:?}", start.elapsed());

    let start = Instant::now();
    let all = tree
        .reader()
        .projection(["x"])
        .par_batches()?
        .map(|batch| Ok(batch?.get::<f64>("x")?.iter().sum::<f64>()))
        .sum::<Result<f64>>()?;
    println!("in parallel: {all:.1} in {:?}", start.elapsed());
    Ok(())
}
