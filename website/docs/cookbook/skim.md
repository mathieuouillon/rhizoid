---
sidebar_position: 1
---

# Skim a tree

Keep the events that pass a cut, with some of their branches.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, Row};

/// What the skim keeps. The same type reads and writes.
#[derive(Row)]
struct Event {
    i32: i32,
    f64: f64,
    #[row(count = "njet_pt")]
    jet_pt: Vec<f32>,
}

let input = File::open("events.root")?.tree("events")?;

let kept = rhizoid_io::create("skim.root", |f| {
    let mut out = f.tree::<Event>("events")?;
    for event in input.rows::<Event>()? {
        let event = event?;
        if event.jet_pt.len() >= 2 {
            out.fill(&event)?;
        }
    }
    let kept = out.entries();
    out.finish()?;
    Ok::<u64, rhizoid_io::Error>(kept)
})?;

assert_eq!(kept, 500);
assert_eq!(File::open("skim.root")?.tree("events")?.num_entries(), 500);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## With the cut first

When the cut needs one branch and the output many, read the cut's branch, then
only the events that pass. Baskets without any of them are not read:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::tree::EntrySelection;
use rhizoid_io::{File, Row};

#[derive(Row)]
struct Event { i32: i32, f64: f64, xyz: [f32; 3] }

let input = File::open("events.root")?.tree("events")?;
let x = input.branch::<f32>("f32")?.read(..)?;
let passing: Vec<u64> = (0_u64..).zip(&x).filter(|(_, x)| **x >= 245.0).map(|(i, _)| i).collect();

rhizoid_io::create("skim.root", |f| {
    let mut out = f.tree::<Event>("events")?;
    let rows = input.reader().selection(EntrySelection::from_entry_list(&passing))?.rows::<Event>()?;
    for event in rows {
        out.fill(&event?)?;
    }
    out.finish()
})?;

println!("{} events, {} baskets read", passing.len(), input.read_stats().baskets);
assert_eq!(File::open("skim.root")?.tree("events")?.num_entries(), passing.len() as u64);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
