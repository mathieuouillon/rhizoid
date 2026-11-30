---
sidebar_position: 19
---

# Untrusted files

A file may be damaged, or made to break whoever opens it. For any bytes, rhizoid
promises not to panic, not to abort, not to run forever and not to allocate what a
length field claims.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "upload.root")?;
use rhizoid_io::{ErrorKind, File, ReadLimits, ReadOptions, Strictness};

let options = ReadOptions::default()
    .limits(ReadLimits::untrusted())          // 64 MiB per object
    .strictness(Strictness::Strict);

match File::open_with("upload.root", options) {
    Ok(file) => println!("{} keys", file.keys().count()),
    Err(e) if e.kind() == ErrorKind::LimitExceeded => println!("too large: {e}"),
    Err(e) => println!("refused: {e}"),
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Setting | Default | `untrusted()` |
|---|---|---|
| largest decompressed object | 1 GiB | 64 MiB |
| what one read may decode to | 8 GiB, plus 64 times the file | 512 MiB, plus 64 times the file |

`max_object_bytes` sets the first to anything else; the second is 8 times it. A read
that goes past it fails with `LimitExceeded`: read fewer entries at a time.

## What you still have to bound

Limits are per object and per read. A program that keeps the results of many reads
decides how much that is: read in
[batches](selections-and-batches.md) rather than with `..`, check
`tree.num_entries()` first, and give the work a time limit if it serves strangers.

## What is checked

- Every length, count and offset against the bytes that are really there, before
  anything is allocated.
- The depth of nested objects, fields and directories.
- What an object, or one read, decodes to: references, long names and packed pages
  could otherwise expand a small file without end.
- The checksums ROOT stores: LZ4 blocks, and every `RNTuple` envelope and page.
- Decompressed sizes against what the header said.

[Safety](../internals/safety.md) lists each limit, and
[fuzzing](../testing/fuzzing.md) how they are tested.

## Reporting

An input that makes rhizoid panic, abort, hang or allocate without bound is a
security bug: report it privately, through **Security → Report a vulnerability**
on the repository.
