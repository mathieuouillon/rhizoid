---
sidebar_position: 6
---

# Copy objects between files

Objects copy as dynamic objects, with the class descriptions of the file they come
from, so classes nobody has described in Rust copy too. To copy something as it is, trees and
directories included, use [`copy_from`](merge-files.md), which keeps its bytes; the way
here is for changing objects, or leaving some out, on the way.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "in.root")?;
use rhizoid_io::{DirWriter, Directory, File, FileWriter, ReadOptions, Result, WriteOptions};

/// Copies every object below `from`, except trees and RNTuples.
fn copy(from: &Directory, to: DirWriter<'_>, copied: &mut usize) -> Result<()> {
    // The key list has a name's newest cycle first: copied from the end,
    // each name's cycles are written oldest first, and keep their order.
    let keys: Vec<_> = from.keys().collect();
    for key in keys.into_iter().rev() {
        match key.class_name() {
            "TDirectory" | "TDirectoryFile" => {
                copy(&from.subdir(key.name())?, to.mkdir(key.name())?, copied)?;
            }
            "TTree" | "ROOT::RNTuple" => {}
            _ => {
                let name = format!("{};{}", key.name(), key.cycle());
                to.put(key.name(), &from.get_dyn(&name)?)?;
                *copied += 1;
            }
        }
    }
    Ok(())
}

let input = File::open("in.root", ReadOptions::new())?;
let mut copied = 0;
let f = FileWriter::create("out.root", WriteOptions::new())?;
copy(&input.root(), f.mkdir("copy")?, &mut copied)?;
f.finish()?;

let out = File::open("out.root", ReadOptions::new())?;
assert_eq!(out.root().subdir("copy")?.keys().count(), copied);
let (a, b) = (input.get_dyn("h1d")?, out.get_dyn("copy/h1d")?);
assert_eq!(a.member("fArray")?, b.member("fArray")?);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
