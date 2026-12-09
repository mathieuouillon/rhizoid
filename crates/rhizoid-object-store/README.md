# rhizoid-object-store

Read ROOT files with [`rhizoid-io`](https://crates.io/crates/rhizoid-io)
from any [`object_store`](https://crates.io/crates/object_store): Amazon
S3, Google Cloud Storage, Azure Blob Storage, HTTP, or the local file
system. Reads are range requests; several ranges go out together.

```rust,no_run
use std::sync::Arc;

use object_store::local::LocalFileSystem;
use rhizoid_object_store::ObjectStoreSource;

// Any store. For S3, GCS, Azure and HTTP, `ObjectStoreSource::from_url`
// with this crate's `aws`, `gcp`, `azure` or `http` feature (see below).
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

Stores you build yourself and give to `ObjectStoreSource::new` are made
with the `object_store` features you choose:

- With only this crate's features, an S3, GCS, Azure or HTTP builder has
  no HTTP client, and its `build` is an error that says so ("no built-in
  HTTP transport"); but for HTTP, it has no signing provider either. Build
  such stores with `from_url` instead.
- Turning on `object_store`'s `aws`, `gcp`, `azure` or `http` in your own
  Cargo.toml gives them `object_store`'s own provider and client, and
  brings aws-lc-rs (C) back.
- On x86_64 and aarch64, turning on `object_store`'s `reqwest` alone, as
  that error advises, gives them a reqwest client without a TLS provider:
  as rhizoid-io's reqwest is built there with `rustls-no-provider`,
  reqwest stops the program when the store makes its client. Use
  `from_url`, or one of `object_store`'s features above.

There is no way to build these stores by hand without C: rhizoid's
provider and client are given by `from_url` only.

Without features (local files, `InMemory`) the crate makes no requests.

License: MIT.
