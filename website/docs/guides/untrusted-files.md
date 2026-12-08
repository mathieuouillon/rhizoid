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

let options = ReadOptions::new()
    .limits(ReadLimits::untrusted())          // 64 MiB per object
    .strictness(Strictness::Strict);

match options.open("upload.root") {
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
`tree.len()` first, and give the work a time limit if it serves strangers.

## Files a tree names

A branch can keep its baskets in another file (ROOT's `TBranch::SetFile`), which
the tree names. rhizoid reads that file when it is named next to the tree's file,
in its directory or below. An absolute path, a URL, or a name with `..` would let
a file make the reader open any file or reach any host, so those are refused unless
`ReadOptions::basket_files` allows where they lead:

```rust
use rhizoid_io::{BasketFiles, ReadOptions};

let options = ReadOptions::new().basket_files(
    BasketFiles::new()
        .directory("/data/run3")                    // and below it
        .url_prefix("root://eos.example//data/run3"), // and below it
);
# let _ = options;
```

A path is checked once its `.` and `..` are resolved, and again once the file
system has resolved its symbolic links: a link in an allowed directory to a file
outside is refused. A URL is checked once its `.` and `..` segments are resolved,
and must continue the prefix at a `/`; it is opened as `ReadOptions::open_url`
opens one (features `http`, `xrootd`). The error of a file refused names it, the
branch and the option.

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
