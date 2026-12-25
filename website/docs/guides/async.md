---
sidebar_position: 14
---

# Async

With the `async` feature, files, trees and `RNTuple`s are read with `.await`, over
any `AsyncReadAt` source and on any executor.

```rust,no_run
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::io::{AsyncHttpSource, Coalesce, CoalesceOptions, HttpOptions};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = AsyncHttpSource::client_builder()?.build()?;
let url = "https://example.org/events.root";
let source = AsyncHttpSource::new(url, client, HttpOptions::new()).await?;
// Nearby ranges in one request, as remote files are best read.
let source = Coalesce::new(source, CoalesceOptions::new());
let file = File::open_async(source, ReadOptions::new()).await?;

let tree = file.tree("Events").await?;
let met: Vec<f32> = tree.column::<f32>("MET_pt")?.read(..).await?;   // one request
println!("{}", met.len());
# Ok(())
# }
```

Names and types are those of the sync API, with the same errors.

## Writing

Writing is synchronous. From async code, write the file into memory, which
never waits, and send the bytes with your client's own `.await`:

```rust
# fn main() -> Result<(), Box<dyn std::error::Error>> {
use rhizoid_io::io::MemorySink;
use rhizoid_io::objects::Named;
use rhizoid_io::{FileWriter, WriteOptions};

let sink = MemorySink::new();
let file = FileWriter::create_in(sink.clone(), "run.root", WriteOptions::new())?;
file.put("note", &Named::new("note", "from a task"))?;
file.finish()?;
let bytes = sink.take();    // the whole file: upload it with `.await`
# assert!(!bytes.is_empty());
# Ok(())
# }
```

A large tree takes time to compress: write it inside your runtime's
`spawn_blocking`, and upload what it returns. A file on a local disk is
written the same way, in `spawn_blocking`, with `FileWriter::create`.

## Rows

`rows` and `rows_of` give a `Stream` of rows, of the types the sync API reads; the
entries of a cluster are fetched in one request.

## Streams of batches

`build()` on an async reader gives a `Stream` of batches. To keep decompression
off the executor's threads, take the bytes of each batch instead and decode them
where you like:

```rust
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let bytes: Vec<u8> = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"))?;
# let runtime = tokio::runtime::Builder::new_current_thread().build()?;
# runtime.block_on(async {
use rhizoid_io::{File, ReadOptions};

// Bytes in memory are an async source too.
let file = File::open_async(bytes, ReadOptions::new()).await?;
let tree = file.tree("events").await?;
let mut stream = tree.reader().projection(["f32", "jet_pt"]).build()?;

let mut entries = 0;
while let Some(cluster) = stream.next_cluster().await? {     // the bytes are here
    let batch = tokio::task::spawn_blocking(move || cluster.decode()).await??;
    entries += batch.len();
}
assert_eq!(entries, 1001);
# Ok(())
# })
# }
```

The stream fetches a batch with **one** request for all its columns, as the sync
reader does of a [remote file](remote-files.md#one-request-a-batch). While one batch is
decoded, the next can be on its way.

## Sources

| Source | Feature |
|---|---|
| `AsyncHttpSource` | `async` + `http` |
| `AsyncXrootdSource` | `async` + `xrootd` |
| `AsyncObjectStoreSource` | crate `rhizoid-object-store` |
| `Vec<u8>`, `Bytes`, shared bytes | `async` |
| your own | implement `AsyncReadAt` |

`Coalesce` and `Counted` wrap async sources as they wrap sync ones.

## Send, or not

`File::open_async` needs a source whose futures are `Send`, and gives an
`AsyncFile` that can be spawned anywhere. `File::open_local_async` takes a source
whose futures are not, and gives a `LocalAsyncFile` for single-threaded runtimes
and [browsers](wasm.md). The methods are the same.

## How it works, briefly

There is one decoder, not an async copy of it. A read runs the sync decoder
against the bytes fetched so far; if it asks for bytes that are not there, the
missing ranges are fetched and it runs again. Reads whose ranges are known from
metadata, which are all column reads, plan them first and need exactly one round.
[The I/O layer](../internals/io-layer.md#async) has the details.
