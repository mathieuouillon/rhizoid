---
sidebar_position: 17
---

# Object stores

`rhizoid-object-store` reads files from anything the
[`object_store`](https://docs.rs/object_store) crate supports: Amazon S3 and
compatible stores, Google Cloud Storage, Azure, HTTP, memory, local files.

```rust
use std::sync::Arc;

use object_store::local::LocalFileSystem;
use rhizoid_io::{File, ReadOptions};
use rhizoid_object_store::ObjectStoreSource;

# let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data");
let store = Arc::new(LocalFileSystem::new_with_prefix(dir)?);

// Coalesced and cached, as remote files are best read.
let source = ObjectStoreSource::open(store, "uproot_trees.root")?;
let file = File::from_source(source, ReadOptions::default())?;
assert_eq!(file.tree("events")?.num_entries(), 1001);
# Ok::<(), Box<dyn std::error::Error>>(())
```

With the `aws`, `gcp` or `azure` feature, from a URL, configured from the
environment:

```rust,no_run
use rhizoid_io::{File, ReadOptions};
use rhizoid_object_store::ObjectStoreSource;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let source = ObjectStoreSource::from_url("s3://my-bucket/run/events.root")?;
let file = File::from_source(source, ReadOptions::default())?;
# drop(file);
# Ok(())
# }
```

## Async

`ObjectStoreSource::open_async` and `from_url_async` give a source for
`File::open_async`.

## Details

- Each range is one `get`, at most ten at a time. `object_store`'s own
  `get_ranges` is not used: it merges across 1 MiB gaps, which on interleaved
  baskets may fetch most of a file. Coalescing happens within
  [rhizoid's bounds](remote-files.md#coalescing).
- Every request carries the `ETag` seen at open, so a file replaced meanwhile is
  an error.
- The sync API runs on one small runtime of its own. Inside an async runtime it
  returns an error instead of blocking it: use the `_async` constructors there.
- Use one store object for sync sources and another for async ones. A connection
  pooled by a runtime that is not running stalls whoever picks it up.
