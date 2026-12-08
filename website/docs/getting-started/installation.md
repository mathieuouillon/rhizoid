---
sidebar_position: 1
---

# Installation

## The library

rhizoid is not on crates.io yet. Depend on a tag of the repository:

```toml title="Cargo.toml"
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v1.6.0" }
```

It needs **Rust 1.92** or later, and nothing else: no ROOT, no C or C++
compiler, no system library. Every codec is Rust too. Only the TLS of the
`xrootd-tls` and `dcap-gsi` features, aws-lc-rs, is C and assembly, built
by Cargo.

### Features

| Feature | Default | What it adds | What it costs |
|---|---|---|---|
| `derive` | yes | `#[derive(Root)]` | `syn`, at build time |
| `rayon` | no | Batches read in parallel; baskets and pages decompressed and compressed in parallel | `rayon` |
| `async` | no | `File::open_async`, async trees and `RNTuple`s, streams of batches | `futures-*` |
| `http` | no | `https://` files, `File::open_url` | `reqwest` with rustls |
| `xrootd` | no | `root://` files | nothing: it is written in this crate |
| `dcap` | no | dCache's `dcap://` files | nothing: it is written in this crate |
| `dcap-gsi` | no | dCache's `gsidcap://` files, with an X.509 proxy | `rustls` (aws-lc-rs: C and assembly), RustCrypto's `rsa` and `x509-cert` |

```toml title="Cargo.toml"
[dependencies.rhizoid-io]
git = "https://github.com/mathieuouillon/rhizoid"
tag = "v1.6.0"
features = ["http", "xrootd", "rayon"]
```

The compression codecs are always enabled. There is no feature to forget that
would make a file unreadable.

## The companion crate

```toml title="Cargo.toml"
[dependencies]
# Files in S3, GCS and Azure.
rhizoid-object-store = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v1.6.0", features = ["aws"] }
```

Keep every rhizoid crate on the same tag. `rhizoid-object-store` exposes the
types of `object_store` 0.14, so its own version number follows that crate.

## The command

```bash
cargo install --git https://github.com/mathieuouillon/rhizoid --tag v1.6.0 rhizoid-cli
rhizoid --help
```

See [the command line](../guides/command-line.md).

## Platforms

Every push is tested on Linux, macOS and Windows and on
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
