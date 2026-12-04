<div align="center">

<img src="assets/logo.svg" alt="rhizoid" width="350">

**Read and write CERN ROOT files in pure Rust, without ROOT installed.**

[![CI](https://github.com/mathieuouillon/rhizoid/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/mathieuouillon/rhizoid/actions/workflows/ci.yml)
[![Nightly](https://github.com/mathieuouillon/rhizoid/actions/workflows/nightly.yml/badge.svg?branch=main)](https://github.com/mathieuouillon/rhizoid/actions/workflows/nightly.yml)
[![Coverage](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fmathieuouillon%2Frhizoid%2Fbadges%2Fcoverage.json)](https://github.com/mathieuouillon/rhizoid/actions/workflows/ci.yml?query=branch%3Amain)
[![Version](https://img.shields.io/github/v/tag/mathieuouillon/rhizoid?filter=v*&label=version)](CHANGELOG.md)
[![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange)](Cargo.toml)
[![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success)](SECURITY.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[Documentation](https://mathieuouillon.github.io/rhizoid/) · [Install](#install) · [Quick start](#quick-start) · [Command line](#the-rhizoid-command) · [Compatibility](#checked-against-root-and-uproot) · [Changelog](CHANGELOG.md)

</div>

## What it does

| | |
|---|---|
| **Objects** | Any object reads through the class descriptions stored in the file. Histograms (TH1/TH2/TH3 of every cell type), profiles, graphs, `TF1`, `TNamed` and `TObjString` read and write as data models, like uproot's. |
| **Hand-written streamers** | Classes whose streamers the file's descriptions do not cover read through decoders: built in for ROOT's common ones (`TCanvas`, `TTime`, …), RooFit's and KM3NeT's; your own through `Decoders`. |
| **Shared objects** | An object pointed to more than once reads once, the other pointers as references to it, which an index follows. Geometries read, and write back as ROOT wrote them. |
| **Trees** | Branches read typed or untyped, flat or split (`std::vector`, `TClonesArray`s, maps, whole objects), with branch projection, entry selection and parallel batches; written flat and split. |
| **`RNTuple`** | Every column type and encoding of format 1.0, read typed or untyped, and written from typed rows. |
| **Your types** | `#[derive(Root)]` makes a struct a row of trees and `RNTuple`s, and a class with its own description, which ROOT reads with its dictionary. An enum is a `std::variant`. |
| **Remote and async** | HTTP(S), XRootD (`root://`, in pure Rust) and object stores (S3, GCS, Azure), synchronously or with `async`/`.await`; WASM and the browser through `fetch`. |
| **Compression** | Every codec ROOT writes, read and written in pure Rust: zlib, LZMA, LZ4, Zstandard and ROOT's old algorithm. |
| **Updates** | Adds objects, subdirectories, trees and their new entries to a file all or nothing: a crash leaves the old file or the new one. |
| **Untrusted files** | No `unsafe` code; lengths are checked before allocating; every decoder is fuzzed every night so that no input makes it panic. |

## Install

rhizoid is not on crates.io yet. Use the latest release from this
repository:

```toml
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v1.6.0" }
```

Optional features: `async`, `http`, `xrootd`, `xrootd-tls`, `zstd-c` and `rayon`
([what each adds](crates/rhizoid-io/README.md#features)). The command:

```text
cargo install --git https://github.com/mathieuouillon/rhizoid --tag v1.6.0 rhizoid-cli
```

## Quick start

Read a tree, one branch at a time:

```rust,no_run
use rhizoid_io::File;
use rhizoid_io::columnar::Jagged;

fn main() -> rhizoid_io::Result<()> {
    let file = File::open("events.root")?;
    let tree = file.tree("Events")?;

    let met: Vec<f32> = tree.column::<f32>("MET_pt")?.read(..)?;
    println!("{} events, the first with MET {:?}", met.len(), met.first());

    // One slice of muons per event, for the first thousand.
    let muons = tree.column::<Jagged<f32>>("Muon_pt")?.read(0..1000)?;
    for pts in &muons {
        println!("{pts:?}");
    }
    Ok(())
}
```

Or whole rows, to read and to write:

```rust,no_run
use rhizoid_io::{File, Root};

#[derive(Root)]
struct Event {
    run: i32,
    #[root(rename = "Muon_pt", count = "nMuon")]
    pt: Vec<f32>,
}

fn main() -> rhizoid_io::Result<()> {
    rhizoid_io::create("skim.root", |f| {
        let mut tree = f.tree::<Event>("Events")?;
        tree.fill(&Event { run: 1, pt: vec![41.5, 20.25] })?;
        tree.finish()
    })?;

    for event in File::open("skim.root")?.tree("Events")?.rows::<Event>()? {
        let event = event?;
        println!("run {}: {:?}", event.run, event.pt);
    }
    Ok(())
}
```

Histograms are plain data:

```rust,no_run
use rhizoid_io::File;
use rhizoid_io::objects::{Axis, Hist1};

fn main() -> rhizoid_io::Result<()> {
    let h = Hist1::<f64>::new("h_pt", "p_{T}", Axis::uniform(4, 0.0, 200.0)?)
        .with_values_flow(vec![0.0, 3.0, 9.0, 4.0, 1.0, 2.0])?;
    rhizoid_io::create("out.root", |f| f.put("h_pt", &h))?;

    let h: Hist1<f64> = File::open("out.root")?.get("h_pt")?;
    println!("{} entries, cells {:?}", h.entries(), h.values());
    Ok(())
}
```

## Documentation

**<https://mathieuouillon.github.io/rhizoid/>** has:

- [guides](https://mathieuouillon.github.io/rhizoid/guides/files-and-keys/) to
  everything the library does, and a
  [cookbook](https://mathieuouillon.github.io/rhizoid/cookbook/skim/) of complete
  programs, all of them compiled and run by the tests;
- [how it works](https://mathieuouillon.github.io/rhizoid/internals/architecture/),
  from the bytes up;
- [every test](https://mathieuouillon.github.io/rhizoid/testing/overview/) and
  [the benchmarks](https://mathieuouillon.github.io/rhizoid/benchmarks/results/);
- the [API](https://mathieuouillon.github.io/rhizoid/api/rhizoid_io/), also from
  `cargo doc --open -p rhizoid-io --all-features`.

[Example programs](crates/rhizoid-io/examples) run with
`cargo run -p rhizoid-io --example events`.

## The `rhizoid` command

```text
rhizoid ls -l -r data.root        # list keys, recursively, with sizes
rhizoid ls root://eospublic.cern.ch//eos/opendata/f.root  # or any http(s) URL
rhizoid check data.root           # walk and decompress every record
rhizoid dump data.root:dir/h      # print an object, member by member
rhizoid streamers data.root       # list the class descriptions in a file
rhizoid tree data.root:Events     # branches, types, baskets, clusters
rhizoid rntuple data.root:Events  # RNTuple fields, types, clusters
rhizoid scan data.root:Events -b MET_pt,Muon_pt -n 5  # a tree or an RNTuple
```

## Crates

| Crate | What it is |
|---|---|
| [`rhizoid-io`](crates/rhizoid-io) | read and write ROOT files |
| [`rhizoid-object-store`](crates/rhizoid-object-store) | files in S3, GCS, Azure and other object stores |
| [`rhizoid-cli`](crates/rhizoid-cli) | the `rhizoid` command |
| [`rhizoid-source`](crates/rhizoid-source) | stable byte-source traits (`ReadAt`, `WriteAt`, …) |
| [`rhizoid-derive`](crates/rhizoid-derive) | the derive macro, re-exported by `rhizoid-io` |

## Checked against ROOT and uproot

A change is done when the other implementations agree with it, in both
directions.

**They read what rhizoid writes:**

- **ROOT 6.26, 6.30, 6.34 and 6.42** read its objects, trees, user classes
  and updated files (`RNTuple`s from 6.34; `TH1L`/`TH2L`/`TH3L` from 6.32,
  the first version with them). ROOT must read every value as its own file's
  and print no warning.
- **uproot** reads its objects, trees and `RNTuple`s.

**rhizoid reads what they write:**

- **As ROOT 6.42 reads it:** all 2130 branches of numbers ROOT reads in 58
  files match ([report](tests/cross/coverage-report.md)).
- **As uproot reads it:** 4178 branches
  ([report](tests/cross/corpus-report.md)) and 1938 `RNTuple` fields
  ([report](tests/cross/rntuple-report.md)) match, in files of ROOT versions
  from 5.23 to 6.38.
- **Fresh from each of the four ROOT versions:** histograms, profiles,
  graphs, functions, trees and split trees of user classes, and `RNTuple`s
  from 6.34, composed types included, read as written.
- **Files written by uproot** are kept with their expected values.

Every push runs on Linux, macOS, Windows and WASM, with ROOT 6.42 and uproot;
every night adds the other ROOT versions, 18 fuzz targets, a crash harness
for updates and benchmarks.

## Contributing

Bug reports are welcome, above all a file rhizoid reads wrongly or cannot
read. [CONTRIBUTING.md](CONTRIBUTING.md) has the checks, the cross-checks
with ROOT and uproot, and the style; the
[code of conduct](CODE_OF_CONDUCT.md) is short; [SECURITY.md](SECURITY.md) says what
rhizoid promises on hostile files.

rhizoid is an independent project, not affiliated with CERN or the ROOT
team. To cite it, see [CITATION.cff](CITATION.cff).

## License

[MIT](LICENSE).
