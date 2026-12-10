---
sidebar_position: 9
---

# Explore a file you know nothing about

Print everything: keys, trees with the type of each branch, RNTuples with their
fields, and the members of other objects.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "mystery.root")?;
use rhizoid_io::{Directory, File, ReadOptions, Result};

fn explore(dir: &Directory, depth: usize) -> Result<()> {
    for key in dir.keys() {
        println!("{:depth$}{};{}  {}", "", key.name(), key.cycle(), key.class_name());
        let name = format!("{};{}", key.name(), key.cycle());
        let deep = depth + 4;
        match key.class_name() {
            "TDirectory" | "TDirectoryFile" if depth < 40 => {
                explore(&dir.subdir(&name)?, deep)?;
            }
            "TTree" | "TNtuple" | "TNtupleD" => {
                let tree = dir.tree(&name)?;
                println!("{:deep$}{} entries", "", tree.len());
                for b in tree.readable_branches() {
                    let first = tree.read(b.name(), 0..tree.len().min(1))?;
                    println!("{:deep$}{}: {} = {first:?}", "", b.name(), b.field_type()?);
                }
            }
            "ROOT::RNTuple" => {
                let nt = dir.rntuple(&name)?;
                for f in nt.fields() {
                    println!("{:deep$}{}: {}", "", f.name(), f.type_name());
                }
            }
            _ => {
                for (member, value) in dir.get_dyn(&name)?.members() {
                    println!("{:deep$}{member}: {}", "", value.type_name());
                }
            }
        }
    }
    Ok(())
}

explore(&File::open("mystery.root", ReadOptions::new())?.root(), 0)?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
