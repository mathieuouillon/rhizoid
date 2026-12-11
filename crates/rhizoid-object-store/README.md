# rhizoid-object-store

Read ROOT files with [`rhizoid-io`](https://crates.io/crates/rhizoid-io)
from any [`object_store`](https://crates.io/crates/object_store): Amazon
S3, Google Cloud Storage, Azure Blob Storage, HTTP, or the local file
system. Reads are range requests, coalesced within bounds; several go out
together.

```rust,no_run
use std::sync::Arc;

use object_store::local::LocalFileSystem;
use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadCache};
use rhizoid_io::{File, ReadOptions};
use rhizoid_object_store::{ObjectStoreSource, Runtime};

// The threads of the sync API. Start one per process, and share it
// across every source and sink.
let rt = Runtime::start()?;
// Any store. For S3, GCS, Azure and HTTP, `ObjectStoreSource::from_url`,
// or a builder given `with_rhizoid` (see below), with this crate's `aws`,
// `gcp`, `azure` or `http` feature.
let store = LocalFileSystem::new_with_prefix("/data")?;
let source = ObjectStoreSource::new(&rt, Arc::new(store), "events.root")?;
// Coalesced ranges, and a cache of the head and metadata.
let source = ReadCache::new(Coalesce::new(source, CoalesceOptions::new()));
let file = File::from_source(source, ReadOptions::new())?;
for key in file.keys() {
    println!("{} ({})", key.name(), key.class_name());
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Its types are `object_store`'s, so a new `object_store` version that
breaks its API (0.14 to 0.15 is one) makes a new breaking release of this
crate.

Like every rhizoid crate it is Rust alone, with every feature: no C
compiler is needed. Its `aws`, `gcp`, `azure` and `http` features turn on
`object_store`'s `*-base` ones, which leave out the aws-lc-rs (C) that
`object_store`'s `aws`, `gcp`, `azure` and `http` bring. The stores
`ObjectStoreSource::from_url` makes sign their requests with RustCrypto
(SHA-256, HMAC-SHA256, RS256), and send them with rhizoid-io's HTTP client
(TLS by rustls with graviola, the operating system's trusted roots), set up
from the options the URL and the environment give, as `object_store` sets
up its own, with rhizoid's user agent unless `user_agent` is set. Options
this client cannot honour are an error that names them:
`allow_invalid_certificates`, `disable_system_certificates`, `http2_only`
(rhizoid's TLS does not offer HTTP/2, so requests go over HTTP/1.1), and
`proxy_ca_certificate` with a proxy (add the proxy's authority to the
system's roots instead). Where rhizoid's TLS cannot run (processors other
than x86_64 and aarch64, where graviola does not build, and those without
the instructions graviola needs), these stores refuse `https://` with an
error that says so, and read `http://` endpoints given `allow_http`.

Stores you build yourself, for options a URL cannot give (credentials,
retries, client options set in code), get the same signing and client from
`WithRhizoid::with_rhizoid`, on the builder:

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

A complete program is in `examples/s3.rs`:
`cargo run -p rhizoid-object-store --features aws --example s3 -- s3://BUCKET/KEY`.

Its client options apply as for `from_url`, default headers and DNS
resolvers set in code too; root certificates added with
`ClientOptions::with_root_certificate` cannot, and are an error, as are the
options above: nothing set is dropped. rhizoid's TLS trusts the operating
system's roots: add the certificate there (on Unix systems but macOS, iOS and Android, `SSL_CERT_FILE` or
`SSL_CERT_DIR`, if set, replace the system's roots for all of rhizoid's TLS:
name a bundle that holds the system's roots and yours). Without `with_rhizoid`, the builder
has no HTTP client with this crate's features alone: its `build` is an
error ("no built-in HTTP transport"). Do not follow that error's advice to
turn on `object_store`'s `reqwest`: on x86_64 and aarch64, where
rhizoid-io's reqwest is built with `rustls-no-provider`, reqwest would stop
the program when the store makes its client.

Without features (local files, `InMemory`) the crate makes no requests.

The sync API, `ObjectStoreSource` and `ObjectStoreSink`, runs on a
`Runtime` the caller starts with `Runtime::start`: two threads, and up to 4
more for DNS lookups and local file I/O, until its last clone is dropped.
Nothing starts it otherwise. **Start one per process and share it**: a
store pools its connections on the runtime that opened them. A sync call
blocks its thread, as std's I/O does; from async code, make it in
`spawn_blocking`. The async source, `AsyncObjectStoreSource`, runs on the
caller's tokio runtime, and takes none.

License: MIT.
