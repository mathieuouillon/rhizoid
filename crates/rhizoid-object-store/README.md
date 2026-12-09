# rhizoid-object-store

Read ROOT files with [`rhizoid-io`](https://crates.io/crates/rhizoid-io)
from any [`object_store`](https://crates.io/crates/object_store): Amazon
S3, Google Cloud Storage, Azure Blob Storage, HTTP, or the local file
system. Reads are range requests; several ranges go out together.

```rust,no_run
use std::sync::Arc;

use object_store::local::LocalFileSystem;
use rhizoid_object_store::ObjectStoreSource;

// Any store: S3, GCS and Azure need `object_store`'s `aws`, `gcp` or
// `azure` feature in your own Cargo.toml.
let store = LocalFileSystem::new_with_prefix("/data")?;
let source = ObjectStoreSource::new(Arc::new(store), "events.root")?;
let file = rhizoid_io::File::from_source(source)?;
for key in file.keys() {
    println!("{} ({})", key.name(), key.class_name());
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Its types are `object_store`'s, so it makes a breaking release with each
`object_store` major.

It is the one rhizoid crate that is not Rust alone: `object_store` 0.14's
`aws`, `gcp`, `azure` and `http` features, which this crate's features of
the same names turn on, each bring `aws-lc-rs` (C and assembly, built by
Cargo with a C compiler), to sign requests and as the TLS provider of their
reqwest client. `object_store`'s `*-base` features leave it out, but then
each store needs a signing `CryptoProvider` and an HTTP connector given by
hand, which `object_store::parse_url_opts` (behind `from_url`) does not take,
and a connector cannot see all of `ClientOptions` (its root certificates,
default headers and DNS resolver). The roadmap says what doing without it
would take. Without features (local files, `InMemory`), there is no C.

License: MIT.
