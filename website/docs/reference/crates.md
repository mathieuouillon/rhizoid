---
sidebar_position: 1
---

# Crates and API documentation

| Crate | What it is | API |
|---|---|---|
| `rhizoid-io` | read and write ROOT files | [rhizoid_io](pathname:///rhizoid/api/rhizoid_io/index.html) |
| `rhizoid-object-store` | S3, GCS, Azure | [rhizoid_object_store](pathname:///rhizoid/api/rhizoid_object_store/index.html) |
| `rhizoid-source` | byte-source traits | [rhizoid_source](pathname:///rhizoid/api/rhizoid_source/index.html) |
| `rhizoid-derive` | the derive macro, `#[derive(Root)]` | [rhizoid_derive](pathname:///rhizoid/api/rhizoid_derive/index.html) |
| `rhizoid-cli` | the `rhizoid` command | [the command line](../guides/command-line.md) |

The API documentation is generated from the `main` branch with every feature enabled.

## Versions

Until the crates are on crates.io, a minor release may break the API: a better API
replaces the old one, which is removed, not deprecated. The changelog lists each such
change under **Breaking**, and `cargo-semver-checks` lists them on every pull
request. `rhizoid-object-store` follows the major versions of `object_store`.

Every rhizoid crate needs Rust 1.92. Raising that is a minor release.

The [changelog](https://github.com/mathieuouillon/rhizoid/blob/main/CHANGELOG.md) lists
what each version changed.
