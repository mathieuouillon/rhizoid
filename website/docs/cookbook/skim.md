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
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

/// What the skim keeps. The same type reads and writes.
#[derive(Root)]
struct Event {
    i32: i32,
    f64: f64,
    #[root(count = "njet_pt")]
    jet_pt: Vec<f32>,
}

let input = File::open("events.root", ReadOptions::new())?.tree("events")?;

let f = FileWriter::create("skim.root", WriteOptions::new())?;
let mut out = f.tree::<Event>("events", TreeOptions::new())?;
for event in input.rows::<Event>()? {
    let event = event?;
    if event.jet_pt.len() >= 2 {
        out.fill(&event)?;
    }
}
let kept = out.len();
out.finish()?;
f.finish()?;

assert_eq!(kept, 500);
assert_eq!(File::open("skim.root", ReadOptions::new())?.tree("events")?.len(), 500);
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
use rhizoid_io::read::EntrySelection;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event { i32: i32, f64: f64, xyz: [f32; 3] }

let input = File::open("events.root", ReadOptions::new())?.tree("events")?;
let x = input.column::<f32>("f32")?.read(..)?;
let passing: Vec<u64> = (0_u64..).zip(&x).filter(|(_, x)| **x >= 245.0).map(|(i, _)| i).collect();

let f = FileWriter::create("skim.root", WriteOptions::new())?;
let mut out = f.tree::<Event>("events", TreeOptions::new())?;
let rows = input.reader().selection(EntrySelection::from_entry_list(&passing)).rows::<Event>()?;
for event in rows {
    out.fill(&event?)?;
}
out.finish()?;
f.finish()?;

println!("{} events, {} baskets read", passing.len(), input.read_stats().baskets);
assert_eq!(File::open("skim.root", ReadOptions::new())?.tree("events")?.len(), passing.len() as u64);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Every branch, without a struct

A NanoAOD file has 1,500 branches. Their names and types come from the tree, and so
do their counters: `Tree::counters` says which branch counts each list, and
`TreeOptions::counters` writes them so. `Muon_pt[nMuon]` stays `Muon_pt[nMuon]`, and
all that `nMuon` counts still says that it is of one collection:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::read::EntrySelection;
use rhizoid_io::{File, FileWriter, ReadOptions, Result, TreeOptions, WriteOptions};

let input = File::open("events.root", ReadOptions::new())?.tree("events")?;
let x = input.column::<f32>("f32")?.read(..)?;
let passing: Vec<u64> = (0_u64..).zip(&x).filter(|(_, x)| **x >= 245.0).map(|(i, _)| i).collect();

let branches = input.readable_branches();
let fields = branches.iter().map(|b| Ok((b.unique_name(), b.field_type()?))).collect::<Result<Vec<_>>>()?;
let counters = input.counters(fields.iter().map(|(name, _)| name))?;

let f = FileWriter::create("skim.root", WriteOptions::new())?;
let mut out = f.tree_columns("events", &fields, TreeOptions::new().counters(counters))?;
for batch in input.reader().selection(EntrySelection::from_entry_list(&passing)).build()? {
    out.write(&batch?)?;
}
out.finish()?;
f.finish()?;

let skim = File::open("skim.root", ReadOptions::new())?.tree("events")?;
assert_eq!(skim.branches().len(), input.branches().len());
assert_eq!(skim.find_branch("jet_pt").map(|b| b.title()), Some("jet_pt[njet_pt]/F"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

To keep some branches only, filter `branches`, and give the reader the same names
(`projection`), or it reads the others for nothing. A counter that is not kept is made
from the lists it counts.

The branches' titles, which in NanoAOD describe them, are not copied: each becomes what
ROOT gives a branch by default, its leaf and type, such as `Muon_pt[nMuon]/F`.
