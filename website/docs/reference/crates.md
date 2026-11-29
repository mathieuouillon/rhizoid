---
sidebar_position: 1
---

# Crates and API documentation

| Crate | What it is | API |
|---|---|---|
| `rhizoid-io` | read and write ROOT files | [rhizoid_io](pathname:///rhizoid/api/rhizoid_io/index.html) |
| `rhizoid-arrow` | Arrow arrays and record batches | [rhizoid_arrow](pathname:///rhizoid/api/rhizoid_arrow/index.html) |
| `rhizoid-object-store` | S3, GCS, Azure | [rhizoid_object_store](pathname:///rhizoid/api/rhizoid_object_store/index.html) |
| `rhizoid-source` | byte-source traits | [rhizoid_source](pathname:///rhizoid/api/rhizoid_source/index.html) |
| `rhizoid-derive` | the derive macros | [rhizoid_derive](pathname:///rhizoid/api/rhizoid_derive/index.html) |
| `rhizoid-cli` | the `rhizoid` command | [the command line](../guides/command-line.md) |

The API documentation is generated from the `main` branch with every feature enabled.

## Versions

The 1.x crates follow semantic versioning, which `cargo-semver-checks` verifies on every
push: no breaking change in a minor release. (Version 1.1.0 renamed the data models, and
was the exception.) `rhizoid-arrow` and `rhizoid-object-store` follow the major versions of
`arrow` and `object_store`.

Every rhizoid crate needs Rust 1.89. Raising that is a minor release.

The [changelog](https://github.com/mathieuouillon/rhizoid/blob/main/CHANGELOG.md) lists
what each version changed.
