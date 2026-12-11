---
sidebar_position: 12
---

# Read a geometry

A `TGeoManager` is a web of objects: a volume holds nodes, each node points to
the volume it places and to the volume it is in, and a volume placed twice is
pointed to twice. rhizoid reads each object once, the other pointers as
[references](../guides/dynamic-objects.md#objects-referred-to-more-than-once) to
it, which an `ObjectIndex` follows. A detector's volumes and nodes nest deeper
than the caller's thread holds: `ReadOptions::deep_threads(true)` reads them on
threads of rhizoid's own ([deep recursion](../internals/safety.md#deep-recursion)).

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_geometry.root"), "geometry.root")?;
use rhizoid_io::{DynObject, File, ObjectIndex, ReadOptions, Result};

/// Prints the nodes in `volume`, and theirs.
fn walk(index: &ObjectIndex<'_>, volume: &DynObject, depth: usize) -> Result<()> {
    for node in index.items(volume, "fNodes")? {
        let placed = index.follow(node, "fVolume")?;
        let shape = index.follow(placed, "fShape")?;
        println!("{:depth$}{}: {} ({})", "", node.str("fName")?, placed.str("fName")?, shape.class());
        walk(index, placed, depth + 4)?;
    }
    Ok(())
}

let file = File::open("geometry.root", ReadOptions::new().deep_threads(true))?;
let geometry = file.get_dyn("geometry")?;
let index = geometry.index();
let top = index.follow(&geometry, "fMasterVolume")?;
println!("{}", top.str("fName")?);
walk(&index, top, 4)?;

// The tube is placed twice: both nodes name one object.
let nodes = index.items(top, "fNodes")?;
let (first, second) = (index.follow(nodes[0], "fVolume")?, index.follow(nodes[1], "fVolume")?);
assert!(std::ptr::eq(first, second));
assert_eq!(first.str("fName")?, "Tube");

// A node points to the volume it is in: copies of it would hold themselves.
assert!(geometry.expanded().is_err());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`expanded()` refuses the cycle; a typed model read with `File::get` holds such
a pointer as null. The `DynObject`, written back with `put`, is the bytes ROOT
wrote.
[`examples/geometry.rs`](https://github.com/mathieuouillon/rhizoid/blob/main/crates/rhizoid-io/examples/geometry.rs)
does the same, and reads a typed model of it too.
