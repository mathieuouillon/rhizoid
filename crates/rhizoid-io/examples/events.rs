//! Writes a tree and an `RNTuple` of events, and reads them back as columns,
//! batches and rows.
//!
//! ```text
//! cargo run -p rhizoid-io --example events
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::columnar::Jagged;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::read::BatchSize;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root, Clone)]
struct Event {
    run: i32,
    met: f32,
    #[root(rename = "Muon_pt", count = "nMuon")]
    muon_pt: Vec<f32>,
}

fn event(i: u16) -> Event {
    Event {
        run: 1 + i32::from(i / 500),
        met: f32::from(i % 97) * 1.5,
        muon_pt: (0..i % 4).map(|k| 20.0 + f32::from(k) * 5.5).collect(),
    }
}

fn main() -> rhizoid_io::Result<()> {
    let path = std::env::temp_dir().join("rhizoid-example-events.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    let mut tree = f.tree::<Event>("Events", TreeOptions::new())?;
    let mut ntuple = f.rntuple::<Event>("EventsNT", RNTupleOptions::new())?;
    for i in 0..1000 {
        tree.fill(event(i))?;
        ntuple.fill(event(i))?;
    }
    tree.finish()?;
    ntuple.finish()?;
    f.finish()?;
    println!("wrote {}", path.display());

    let file = File::open(&path, ReadOptions::new())?;
    let tree = file.tree("Events")?;
    for b in tree.branches() {
        println!("  {}: {}", b.name(), b.field_type()?);
    }

    // A column.
    let met: Vec<f32> = tree.column::<f32>("met")?.read(..)?;
    let largest = met.iter().copied().fold(0.0, f32::max);
    println!("{} events, largest MET {largest}", met.len());

    // Batches of several columns, from the RNTuple.
    let nt = file.rntuple("EventsNT")?;
    let mut muons = 0;
    for batch in nt.reader().projection(["run", "Muon_pt"]).build()? {
        muons += batch?.get::<Jagged<f32>>("Muon_pt")?.values().len();
    }
    println!("{muons} muons");

    // Batches may be of any size: the reader of an RNTuple keeps the page
    // that one ends in for the next.
    let batches = nt.reader().batch_size(BatchSize::entries(64)).build()?;
    let sizes: Vec<usize> = batches
        .map(|batch| Ok(batch?.len()))
        .collect::<rhizoid_io::Result<_>>()?;
    println!("{} batches, the last of {:?}", sizes.len(), sizes.last());

    // Rows.
    let mut in_second_run = 0;
    for e in tree.rows::<Event>()? {
        in_second_run += usize::from(e?.run == 2);
    }
    println!("{in_second_run} events in run 2");
    Ok(())
}
