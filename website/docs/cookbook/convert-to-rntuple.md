---
sidebar_position: 4
---

# Convert a tree to an RNTuple

The same row type writes both, so a conversion is a loop:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{Compression, File, FileWriter, ReadOptions, Root, WriteOptions};
use rhizoid_io::ntuple::RNTupleOptions;

#[derive(Root, PartialEq, Debug)]
struct Event {
    b: bool,
    i32: i32,
    f64: f64,
    xyz: [f32; 3],
    #[root(count = "njet_pt")]
    jet_pt: Vec<f32>,
}

let input = File::open("events.root", ReadOptions::new())?.tree("events")?;
let options = WriteOptions::new().compression(Compression::zstd::<5>());
let f = FileWriter::create("events_nt.root", options)?;
let mut out = f.rntuple::<Event>("events", RNTupleOptions::new())?;
for event in input.rows::<Event>()? {
    out.fill(&event?)?;
}
out.finish()?;
f.finish()?;

// Entry by entry, the same.
let nt = File::open("events_nt.root", ReadOptions::new())?.rntuple("events")?;
for (a, b) in input.rows::<Event>()?.zip(nt.rows::<Event>()?) {
    assert_eq!(a?, b?);
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
