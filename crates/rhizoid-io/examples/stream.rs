//! Reads the clusters of a tree from an async source, and decodes each on a
//! blocking thread while the next is read.
//!
//! ```text
//! cargo run -p rhizoid-io --features async --example stream
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::{File, ReadOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root");
    let bytes = std::fs::read(path)?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        let file = File::open_async(bytes, ReadOptions::new()).await?;
        let tree = file.tree("events").await?;
        let mut stream = tree.reader().projection(["f32", "jet_pt"]).build()?;
        let mut decoding = Vec::new();
        while let Some(cluster) = stream.next_cluster().await? {
            decoding.push(tokio::task::spawn_blocking(move || cluster.decode()));
        }
        for task in decoding {
            let batch = task.await??;
            println!("{:?}: {} entries", batch.entry_ranges(), batch.len());
        }
        Ok(())
    })
}
