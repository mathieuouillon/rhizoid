---
sidebar_position: 2
---

# Quick start

From an empty directory to a file that ROOT, uproot and rhizoid all read.

## 1. Write a file

A row of a tree is a struct. Each field is a branch:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{FileWriter, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event {
    run: i32,
    met: f32,
    #[root(rename = "Muon_pt", count = "nMuon")]
    muon_pt: Vec<f32>,
}

let f = FileWriter::create("events.root", WriteOptions::new())?;
let mut tree = f.tree::<Event>("Events", TreeOptions::new())?;
tree.fill(&Event { run: 1, met: 12.5, muon_pt: vec![41.5, 20.25] })?;
tree.fill(&Event { run: 1, met: 8.0, muon_pt: vec![] })?;
tree.fill(&Event { run: 2, met: 31.0, muon_pt: vec![55.0] })?;
tree.finish()?;
f.finish()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`FileWriter::create` opens the file, and its `finish` closes it. The tree is
completed by its own `finish`: call it on every writer. A file ended with
`abort` instead is left not closed, and `File::open` recovers what was
finished. Variable-length fields get a *counter* branch, as ROOT lays them
out: `Muon_pt[nMuon]/F` behind `nMuon/I`.

If there is already a file at that path, `create` empties it at once: a second run
that fails half way has lost the output of the first. For a job you may run again, set
`replace_on_finish`. The old file is then untouched until `finish` puts the new one in
its place:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# use rhizoid_io::{File, ReadOptions};
use rhizoid_io::objects::Named;
use rhizoid_io::{FileWriter, WriteOptions};

# let f = FileWriter::create("events.root", WriteOptions::new())?;
# f.put("old", &Named::new("old", ""))?;
# f.finish()?;
let options = WriteOptions::new().replace_on_finish(true);
let f = FileWriter::create("events.root", options)?;   // the old file is untouched
f.put("note", &Named::new("note", "second run"))?;     // if this fails, it still is
# // On Windows, the lock keeps readers out until `finish`.
# assert!(cfg!(windows) || File::open("events.root", ReadOptions::new())?.contains("old"));
f.finish()?;                                           // replaced here
# assert!(!File::open("events.root", ReadOptions::new())?.contains("old"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

[Running a job again](../guides/files-and-keys.md#running-a-job-again) has the details.

## 2. Look at it

```bash
rhizoid ls -l events.root
rhizoid tree events.root:Events
rhizoid scan events.root:Events -b run,Muon_pt
```

ROOT reads it too: `root -l events.root`, then `Events->Scan()`.

## 3. Read columns

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# #[derive(rhizoid_io::Root)]
# struct Event { run: i32, met: f32, #[root(rename = "Muon_pt", count = "nMuon")] muon_pt: Vec<f32> }
# let f = FileWriter::create("events.root", WriteOptions::new())?;
# let mut tree = f.tree::<Event>("Events", TreeOptions::new())?;
# tree.fill(&Event { run: 1, met: 12.5, muon_pt: vec![41.5, 20.25] })?;
# tree.fill(&Event { run: 1, met: 8.0, muon_pt: vec![] })?;
# tree.fill(&Event { run: 2, met: 31.0, muon_pt: vec![55.0] })?;
# tree.finish()?;
# f.finish()?;
use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
use rhizoid_io::columnar::Jagged;

let file = File::open("events.root", ReadOptions::new())?;
let tree = file.tree("Events")?;
assert_eq!(tree.len(), 3);

// A whole branch, as a Vec.
let met: Vec<f32> = tree.column::<f32>("met")?.read(..)?;
assert_eq!(met, [12.5, 8.0, 31.0]);

// A variable-length branch: one slice per entry.
let muons = tree.column::<Jagged<f32>>("Muon_pt")?.read(..)?;
let counts: Vec<usize> = muons.iter().map(<[f32]>::len).collect();
assert_eq!(counts, [2, 0, 1]);

// The type is checked when the branch is opened, not while it is read.
assert!(tree.column::<i32>("met").is_err());

// A wider type reads it, without loss.
let met: Vec<f64> = tree.column::<f64>("met")?.read(..)?;
assert_eq!(met, [12.5, 8.0, 31.0]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## 4. Read rows

A row type reads the tree back entry by entry. Branches it does not name are
not read, so it can list just what you need:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# #[derive(rhizoid_io::Root)]
# struct Event { run: i32, met: f32, #[root(rename = "Muon_pt", count = "nMuon")] muon_pt: Vec<f32> }
# let f = FileWriter::create("events.root", WriteOptions::new())?;
# let mut tree = f.tree::<Event>("Events", TreeOptions::new())?;
# tree.fill(&Event { run: 1, met: 12.5, muon_pt: vec![41.5, 20.25] })?;
# tree.fill(&Event { run: 1, met: 8.0, muon_pt: vec![] })?;
# tree.fill(&Event { run: 2, met: 31.0, muon_pt: vec![55.0] })?;
# tree.finish()?;
# f.finish()?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Muons {
    run: i32,
    #[root(rename = "Muon_pt")]
    pt: Vec<f32>,
}

let mut hardest = 0.0_f32;
for event in File::open("events.root", ReadOptions::new())?.tree("Events")?.rows::<Muons>()? {
    let event = event?;
    for &pt in &event.pt {
        hardest = hardest.max(pt);
    }
    println!("run {}: {} muons", event.run, event.pt.len());
}
assert_eq!(hardest, 55.0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## 5. Write a histogram

Histograms are data: fill one with a histogram library, here
[`ndhistogram`](https://docs.rs/ndhistogram), and write its cells, underflow first and
overflow last:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use ndhistogram::axis::Uniform;
use ndhistogram::{Histogram, ndhistogram};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Axis, Hist1};

let mut met = ndhistogram!(Uniform::new(4, 0.0, 100.0)?);
for v in [12.5, 8.0, 31.0, 250.0] {
    met.fill(&v);
}

let cells: Vec<f64> = met.values().copied().collect();
let axis = Axis::uniform(4, 0.0, 100.0)?.with_title("MET [GeV]");
let h = Hist1::<f64>::new("h_met", "missing energy", axis)
    .with_values_flow(cells)?
    .with_entries(4.0);

let f = FileWriter::create("hists.root", WriteOptions::new())?;
f.put("h_met", &h)?;
f.finish()?;

let back: Hist1<f64> = File::open("hists.root", ReadOptions::new())?.get("h_met")?;
assert_eq!(back.values(), [2.0, 1.0, 0.0, 0.0]);   // in range
assert_eq!(back.values_flow()[5], 1.0);            // the overflow
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## 6. Add to an existing file

`FileWriter::update` is all or nothing: until it has finished, every reader sees the file
as it was, even if the machine loses power half way.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};
use rhizoid_io::objects::Named;

let f = FileWriter::create("notes.root", WriteOptions::new())?;
f.put("first", &Named::new("first", "one"))?;
f.finish()?;

let f = FileWriter::update("notes.root", UpdateOptions::new())?;
f.put("second", &Named::new("second", "two"))?;
f.mkdir("calib/run2")?.put("third", &Named::new("third", "three"))?;
f.finish()?;

let file = File::open("notes.root", ReadOptions::new())?;
let third: Named = file.get("calib/run2/third")?;
assert_eq!(third.title(), "three");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Next

- [Files, directories and keys](../guides/files-and-keys.md), the structure
  everything else lives in.
- [Reading trees](../guides/reading-trees.md): types, selections, batches.
- [The cookbook](../cookbook/skim.md): complete programs.
