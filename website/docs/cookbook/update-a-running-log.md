---
sidebar_position: 8
---

# Append to a file as data arrives

A monitoring job adds its measurements to one file, every few minutes, while others
read it. Each update is all or nothing, so a reader sees complete updates only,
whenever it opens the file.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::IfExists;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root)]
struct Sample { time: u64, temperature: f32 }

fn append(path: &str, samples: &[Sample]) -> rhizoid_io::Result<()> {
    let f = FileWriter::update(path, UpdateOptions::new())?;
    let options = TreeOptions::new().if_exists(IfExists::Extend);
    let mut t = f.tree::<Sample>("samples", options)?;
    t.extend(samples)?;
    t.finish()?;
    f.finish()
}

let f = FileWriter::create("log.root", WriteOptions::new())?;
f.tree::<Sample>("samples", TreeOptions::new())?.finish()?;
f.finish()?;

for minute in 0..5_u64 {
    let batch: Vec<Sample> =
        (0..60).map(|s| Sample { time: minute * 60 + s, temperature: 20.5 }).collect();
    append("log.root", &batch)?;
}

let tree = File::open("log.root", ReadOptions::new())?.tree("samples")?;
assert_eq!(tree.len(), 300);
let times = tree.column::<u64>("time")?.read(..)?;
assert!(times.windows(2).all(|w| w[0] < w[1]));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Each update writes at least one basket per branch, so many tiny updates make many
tiny baskets. Gather a few hundred rows before each, and rewrite the file now and
then, with the [skim recipe](skim.md), if it has grown ragged. When `Sample` gets a
field, start a new tree: one is extended by the rows it has.
