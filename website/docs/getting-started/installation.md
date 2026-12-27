---
sidebar_position: 1
---

# Installation

## The library

rhizoid is not on crates.io yet. Depend on the tag of a release; its `main` branch
holds what is not released yet:

```toml title="Cargo.toml"
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0" }
```

It needs **Rust 1.92** or later, and nothing else: no ROOT, no C or C++
compiler, no system library. Every codec is Rust too, and so is TLS: rustls
with [graviola](https://crates.io/crates/graviola), Rust and formally verified
assembly that rustc builds.

graviola runs on x86_64 processors with the adx, aes, avx, avx2, bmi1 and
pclmulqdq instructions (Intel's Core since 2014, not every Pentium, Celeron or
Atom; AMD's since 2017) and on aarch64 ones with neon, aes, pmull and sha2 (Apple's,
most servers'; not the Raspberry Pi 4's). On another processor, `https://`,
`roots://` and `gsidcap://` are refused with an `Unsupported` error that says so,
and everything else works: local files, `http://`, `root://`, `dcap://`. On an
architecture other than x86_64 and aarch64, reqwest is built without TLS: rhizoid's
HTTP clients read `http://`, and an `https://` request fails with an `Unsupported`
error that says so, not retried; read it with a client of yours, made with
reqwest's `rustls` feature and given to `HttpPool::with_client`.

### Features

| Feature | Default | What it adds | What it costs |
|---|---|---|---|
| `derive` | yes | `#[derive(Root)]` | `syn`, at build time |
| `rayon` | no | Batches, and the columns of each, read in parallel; baskets and pages decompressed and compressed in parallel | `rayon` |
| `async` | no | `File::open_async`, async trees and `RNTuple`s, streams of batches; on [WASM](../guides/wasm.md#writing), also the date and UUID of written files | `futures-*` |
| `http` | no | `https://` and WebDAV files, `File::open_url` | `reqwest` with rustls and graviola |
| `xrootd` | no | `root://` files, signed requests | `sha2`; `rustix` on Unix; the protocol is written in this crate |
| `xrootd-tls` | no | `roots://` files, bearer tokens | `rustls` with graviola |
| `xrootd-gsi` | no | XRootD logins by GSI, with an X.509 proxy or a certificate and key | RustCrypto's `rsa`, `x509-cert`, `aes` and others |
| `dcap` | no | dCache's `dcap://` files | `rustix` on Unix; the protocol is written in this crate |
| `dcap-gsi` | no | dCache's `gsidcap://` files, with an X.509 proxy | `rustls` with graviola, RustCrypto's `rsa` and `x509-cert` |

```toml title="Cargo.toml"
[dependencies.rhizoid-io]
git = "https://github.com/mathieuouillon/rhizoid"
tag = "v2.0.0"
features = ["http", "xrootd", "rayon"]
```

The compression codecs are always enabled. There is no feature to forget that
would make a file unreadable.

## The companion crate

```toml title="Cargo.toml"
[dependencies]
# Files in S3, GCS and Azure.
rhizoid-object-store = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0", features = ["aws"] }
```

Keep every rhizoid crate on the same tag. `rhizoid-object-store` exposes the
types of `object_store` 0.14, so a new `object_store` version that breaks its API
(0.14 to 0.15 is one) makes a new breaking release of `rhizoid-object-store`.
Its `aws`, `gcp`, `azure` and `http` features are all Rust, as every rhizoid
crate is: they turn on `object_store`'s `*-base` features, without the aws-lc-rs
(C) of its `aws`, `gcp`, `azure` and `http`, and the stores
`ObjectStoreSource::from_url` opens sign with RustCrypto and use rhizoid's TLS.
Stores you build yourself get the same with `with_rhizoid`; see
[object stores](../guides/object-stores.md#stores-you-build).

## The command

```bash
cargo install --git https://github.com/mathieuouillon/rhizoid --tag v2.0.0 rhizoid-cli
rhizoid --help
```

See [the command line](../guides/command-line.md).

## Platforms

Every pull request is tested on Linux, macOS and Windows and on
`wasm32-unknown-unknown`.

## From source

```bash
git clone https://github.com/mathieuouillon/rhizoid
cd rhizoid
cargo test --workspace --all-features
cargo doc --open -p rhizoid-io --all-features
```

Tests that need ROOT, uproot or a corpus of files skip themselves when those
are not there; [running the tests](../testing/running.md) says how to turn
them on.
