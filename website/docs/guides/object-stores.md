---
sidebar_position: 17
---

# Object stores

`rhizoid-object-store` reads files from anything the
[`object_store`](https://docs.rs/object_store) crate supports: Amazon S3 and
compatible stores, Google Cloud Storage, Azure, HTTP, memory, local files.

The sync API, `ObjectStoreSource` and `ObjectStoreSink`, runs its requests on a
`Runtime` that you start with `Runtime::start` and pass to each source and sink:
two threads, and up to 4 more for DNS lookups and local file I/O, which run until
the last clone of it is dropped. **Start one per process and share it**: a store
pools its connections on the runtime that opened them. The async source takes
none (see [Async](#async)).

```rust
use std::sync::Arc;

use object_store::local::LocalFileSystem;
use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadCache};
use rhizoid_io::{File, ReadOptions};
use rhizoid_object_store::{ObjectStoreSource, Runtime};

# let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data");
// The threads of the sync API: one per process, shared.
let rt = Runtime::start()?;
let store = Arc::new(LocalFileSystem::new_with_prefix(dir)?);

let source = ObjectStoreSource::new(&rt, store, "uproot_trees.root")?;
// Coalesced and cached, as remote files are best read.
let source = ReadCache::new(Coalesce::new(source, CoalesceOptions::new()));
let file = File::from_source(source, ReadOptions::new())?;
assert_eq!(file.tree("events")?.len(), 1001);
# Ok::<(), Box<dyn std::error::Error>>(())
```

With the `aws`, `gcp`, `azure` or `http` feature, from a URL, configured from
the environment as `object_store::parse_url_opts` configures it
(`AWS_REGION`, `GOOGLE_SERVICE_ACCOUNT_KEY`, `AZURE_STORAGE_ACCOUNT_NAME`,
`ALLOW_HTTP`, …):

```rust,no_run
use rhizoid_io::{File, ReadOptions};
use rhizoid_object_store::{ObjectStoreSource, Runtime};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let rt = Runtime::start()?;
let source = ObjectStoreSource::from_url(&rt, "s3://my-bucket/run/events.root")?;
let file = File::from_source(source, ReadOptions::new())?;
# drop(file);
# Ok(())
# }
```

The store signs its requests with RustCrypto (SHA-256, HMAC-SHA256, and RS256
for a Google service account's key) and sends them with rhizoid's HTTP client:
TLS by rustls with graviola, checked against the operating system's trusted
roots, and rhizoid's user agent unless `USER_AGENT` is set. Its options apply
as they do to `object_store`'s own client, but for four it cannot honour,
which are an error that names them: `allow_invalid_certificates`,
`disable_system_certificates`, `http2_only` (rhizoid's TLS does not offer
HTTP/2, so requests go over HTTP/1.1), and `proxy_ca_certificate` with a proxy
(add the proxy's authority to the system's roots instead). Where rhizoid's TLS
cannot run (processors other than x86_64 and aarch64, and those without the
instructions graviola needs), `https://` is refused with an error that says
so; `http://` endpoints are read, given `ALLOW_HTTP=true`.

## Stores you build

For what a URL cannot give (credentials, retries, client options set in
code), build the store yourself and call `with_rhizoid` on its builder: it
gets the same signing and HTTP client as `from_url`'s, with no C.

```rust,no_run
# #[cfg(feature = "aws")]
# fn main() -> Result<(), Box<dyn std::error::Error>> {
use std::sync::Arc;

use object_store::aws::AmazonS3Builder;
use rhizoid_object_store::{ObjectStoreSource, Runtime, WithRhizoid as _};

let store = AmazonS3Builder::new()
    .with_bucket_name("runs")
    .with_region("eu-west-3")
    .with_access_key_id("AKIA…")
    .with_secret_access_key("…")
    .with_rhizoid()
    .build()?;
let rt = Runtime::start()?;
let source = ObjectStoreSource::new(&rt, Arc::new(store), "2026/events.root")?;
# Ok(())
# }
# #[cfg(not(feature = "aws"))]
# fn main() {}
```

It works on `object_store`'s S3, GCS, Azure and HTTP builders, each with this
crate's feature of the same name. Client options apply as for `from_url`,
default headers and DNS resolvers set in code too, and timeouts:
`with_timeout_disabled` leaves requests without one, where rhizoid-io's own
client has 30 s. What the client cannot
apply is an error that names it, never dropped: the options above, and root
certificates added with `ClientOptions::with_root_certificate`. rhizoid's TLS
trusts the operating system's roots: add the certificate there (on Unix systems
but macOS, iOS and Android, `SSL_CERT_FILE` or `SSL_CERT_DIR`, if set, replace
the system's roots for all of rhizoid's TLS: name a bundle that holds the
system's roots and yours).

Without `with_rhizoid`, a builder has no HTTP client: its `build` is an error
("no built-in HTTP transport"). Do not follow its advice to turn on
`object_store`'s `reqwest` feature: on x86_64 and aarch64, reqwest, built by
rhizoid-io with `rustls-no-provider`, would stop the program when the store
makes its client.

## Writing

An `ObjectStoreSink`, given to `FileWriter::create_in`, starts a new file in a store.
What is written is kept in memory and uploaded as one object by `finish`: a store has
no write at a position, and a ROOT file's header is written last. The object appears
whole, or not at all: a file dropped, aborted, or with a writer dropped before its
`finish`, is not uploaded.

```rust
use std::sync::Arc;
use object_store::memory::InMemory;
use rhizoid_io::objects::Named;
use rhizoid_object_store::{ObjectStoreSink, ObjectStoreSource, Runtime};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};

let rt = Runtime::start()?;
let store = Arc::new(InMemory::new());
let sink = ObjectStoreSink::new(&rt, store.clone(), "runs/out.root");
let file = FileWriter::create_in(sink, "out.root", WriteOptions::new())?;
file.put("note", &Named::new("note", "written to a store"))?;
file.finish()?;

let source = ObjectStoreSource::new(&rt, store, "runs/out.root")?;
assert!(File::from_source(source, ReadOptions::new())?.contains("note"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

The file takes its size in memory until then. A file in a store is not updated in
place: read it, and write another.

## Async

`AsyncObjectStoreSource` reads from async code, on your tokio runtime: `new` and
`from_url` are async, and give a source for `File::open_async`; wrap it in
`Coalesce`, as remote files are best read. It takes no `Runtime`.

```rust
# use std::sync::Arc;
# use object_store::local::LocalFileSystem;
# async fn run() -> Result<(), Box<dyn std::error::Error>> {
use rhizoid_object_store::AsyncObjectStoreSource;
use rhizoid_io::io::{Coalesce, CoalesceOptions};
use rhizoid_io::{File, ReadOptions};

# let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../rhizoid-io/tests/data");
let store = Arc::new(LocalFileSystem::new_with_prefix(dir)?);
let source = AsyncObjectStoreSource::new(store, "uproot_trees.root").await?;
let source = Coalesce::new(source, CoalesceOptions::new());
let file = File::open_async(source, ReadOptions::new()).await?;
# Ok(())
# }
```

Writing has no async type. A sync call blocks the thread that makes it, as std's
I/O does: from async code, write and finish the file in `spawn_blocking`.

```rust
# use std::sync::Arc;
# use object_store::memory::InMemory;
# use rhizoid_io::objects::Named;
# use rhizoid_object_store::{ObjectStoreSink, Runtime};
# use rhizoid_io::{FileWriter, WriteOptions};
# async fn run(rt: Runtime) -> Result<(), Box<dyn std::error::Error>> {
let store = Arc::new(InMemory::new());
tokio::task::spawn_blocking(move || {
    let sink = ObjectStoreSink::new(&rt, store, "runs/out.root");
    let file = FileWriter::create_in(sink, "out.root", WriteOptions::new())?;
    file.put("note", &Named::new("note", "from a task"))?;
    file.finish()
})
.await??;
# Ok(())
# }
```

## Details

- Each range is one `get`, or one for each 8 MiB of it, at most ten at a time.
  `object_store`'s own `get_ranges` is not used: it merges across 1 MiB gaps, which on
  interleaved baskets may fetch most of a file. Coalescing happens within
  [rhizoid's bounds](remote-files.md#coalescing).
- Every request carries the `ETag` seen at open, or the date when the `ETag` is
  weak, and those of every answer are compared with them, so a file replaced
  meanwhile is an error. An answer that differs is asked for again three times
  first: mirrors of an HTTP server may answer in turn.
- Dropping the last clone of a `Runtime` tells its threads to stop and does not
  wait for them, inside an async runtime too. A DNS lookup still running ends on
  its own.
- Use one store object for sync sources and sinks, and another for async
  sources. A connection pooled by a tokio runtime that is not running at the
  moment stalls the request that picks it up. (One pooled by a runtime since
  dropped was closed with it: the request opens another.)
