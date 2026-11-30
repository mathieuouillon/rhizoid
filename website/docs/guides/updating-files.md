---
sidebar_position: 11
---

# Updating files

`update` adds to an existing file. It is **all or nothing**: until it has
finished, the file reads exactly as before. An error, a panic, a kill or a power
cut leaves the old file, not a broken one.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::File;
use rhizoid_io::objects::Named;

# rhizoid_io::create("f.root", |f| f.put("a", &Named::new("a", "first")))?;
rhizoid_io::update("f.root", |f| {
    f.put("a", &Named::new("a", "second"))?;      // a new cycle of `a`
    f.mkdir("new/dir")?.put("b", &Named::new("b", "deep"))
})?;

let file = File::open("f.root")?;
assert_eq!(file.get::<Named>("a")?.title(), "second");
assert_eq!(file.get::<Named>("a;1")?.title(), "first");
assert_eq!(file.get::<Named>("new/dir/b")?.title(), "deep");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

If the closure returns an error, nothing happened:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{Error, File};
use rhizoid_io::objects::Named;

# rhizoid_io::create("f.root", |f| f.put("a", &Named::new("a", "first")))?;
let failed = rhizoid_io::update("f.root", |f| {
    f.put("b", &Named::new("b", "never seen"))?;
    Err::<(), _>(Error::custom("changed my mind"))
});
assert!(failed.is_err());
assert!(File::open("f.root")?.get_dyn("b").is_err());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Extending a tree

Opening a tree of the same name and the same row type continues it. The old
baskets are not touched; a new cycle of the tree describes old and new entries
together.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{ErrorKind, File, Row};

#[derive(Row)]
struct Event { run: i32, x: f32 }

rhizoid_io::create("f.root", |f| {
    let mut t = f.tree::<Event>("t")?;
    t.extend(&[Event { run: 1, x: 0.5 }, Event { run: 1, x: 1.5 }])?;
    t.finish()
})?;

rhizoid_io::update("f.root", |f| {
    let mut t = f.tree::<Event>("t")?;
    t.fill(&Event { run: 2, x: 2.5 })?;
    t.finish()
})?;

let tree = File::open("f.root")?.tree("t")?;
assert_eq!(tree.branch::<i32>("run")?.read(..)?, [1, 1, 2]);

// The rows must be the same: another type is refused, and the file kept.
#[derive(Row)]
struct Other { run: i32, y: f64 }
let refused = rhizoid_io::update("f.root", |f| f.tree::<Other>("t").map(drop));
assert_eq!(refused.unwrap_err().kind(), ErrorKind::InvalidInput);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`RNTuple`s are continued the same way, with `f.rntuple::<Event>("nt")`.

## Two programs at once

The file is locked while it is updated. A second `update` fails at once with an
`Io` error rather than waiting or corrupting. Programs that only read are not
blocked on Unix, where the lock is advisory: they see the file as it was. On
Windows the lock keeps every other program out until the update is done.

## Storage without atomic sectors

The commit relies on 512-byte sectors being written whole, which disks
guarantee and network filesystems may not. For those, and for files you cannot
afford to lose, work on a copy:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::UpdateOptions;
use rhizoid_io::objects::Named;

# rhizoid_io::create("f.root", |f| f.put("a", &Named::new("a", "first")))?;
let options = UpdateOptions::default().copy_on_write(true);
rhizoid_io::update_with("f.root", options, |f| f.put("b", &Named::new("b", "safe")))?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The copy is renamed over the original when it is complete, which is atomic on
every filesystem. It needs room for a second copy while it runs.

## What an update cannot do

- It does not delete or overwrite objects. New cycles hide old ones.
- It does not shrink a file. What it replaced is listed as free inside the
  file, and later updates (ROOT's included) write into that space.
- It does not keep a `File` opened before it valid: open the file again
  after an update.
- It does not repair a file that was not closed (`Unsupported`). Read it,
  and write a new one.

[The update protocol](../internals/updates.md) explains how this works, and
[the crash harness](../testing/crash.md) how it is tested.
