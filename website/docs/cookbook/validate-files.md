---
sidebar_position: 7
---

# Validate a directory of files

Before archiving a production, check that every file is whole and every branch
readable.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "good.root")?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
# let mut bytes = std::fs::read("good.root")?;
# bytes.truncate(bytes.len() / 2);
# std::fs::write("truncated.root", bytes)?;
use std::path::Path;

use rhizoid_io::{File, ReadOptions, Result, Strictness};

/// Why a file is not sound, if it is not.
fn problem(path: &Path) -> Result<Option<String>> {
    // Strict: an unclosed file is an error here, not recovered (which
    // `check` would say in `report.recovered`).
    let file = File::open(path, ReadOptions::new().strictness(Strictness::Strict))?;
    let report = file.check()?;
    if let Some((offset, error)) = report.errors.first() {
        return Ok(Some(format!("record at {offset}: {error}")));
    }
    if let Some(why) = report.stopped {
        return Ok(Some(why));
    }
    for key in file.keys().filter(|k| k.class_name() == "TTree") {
        let tree = file.tree(key.name())?;
        for branch in tree.readable_branches() {
            let column = tree.read(branch.name(), ..)?;
            if column.len() as u64 != branch.len() {
                return Ok(Some(format!("branch {} is short", branch.name())));
            }
        }
    }
    Ok(None)
}

let mut bad = Vec::new();
for entry in std::fs::read_dir(".")? {
    let path = entry?.path();
    match problem(&path) {
        Ok(None) => println!("ok       {}", path.display()),
        Ok(Some(why)) => bad.push((path, why)),
        Err(e) => bad.push((path, e.to_string())),
    }
}
for (path, why) in &bad {
    println!("DAMAGED  {}: {why}", path.display());
}
assert_eq!(bad.len(), 1);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
