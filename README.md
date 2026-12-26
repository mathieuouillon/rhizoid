<div align="center">

<img src="assets/logo.svg" alt="rhizoid" width="350">

### Read and write CERN ROOT files in pure Rust, without ROOT installed.

[![CI](https://github.com/mathieuouillon/rhizoid/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/mathieuouillon/rhizoid/actions/workflows/ci.yml)
[![Nightly](https://github.com/mathieuouillon/rhizoid/actions/workflows/nightly.yml/badge.svg?branch=main)](https://github.com/mathieuouillon/rhizoid/actions/workflows/nightly.yml)
[![Coverage](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fmathieuouillon%2Frhizoid%2Fbadges%2Fcoverage.json)](https://github.com/mathieuouillon/rhizoid/actions/workflows/ci.yml?query=branch%3Amain)
[![Version](https://img.shields.io/github/v/tag/mathieuouillon/rhizoid?filter=v*&label=version)](CHANGELOG.md)
[![Docs](https://img.shields.io/badge/docs-website-informational)](https://mathieuouillon.github.io/rhizoid/)
[![Rust 1.92+](https://img.shields.io/badge/rust-1.92%2B-orange)](Cargo.toml)
[![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success)](SECURITY.md)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[Documentation](https://mathieuouillon.github.io/rhizoid/) ·
[Install](#install) ·
[Quick start](#quick-start) ·
[Performance](#performance) ·
[Command line](#the-rhizoid-command) ·
[Compatibility](#checked-against-root-and-uproot) ·
[Changelog](CHANGELOG.md)

</div>

---

rhizoid reads and writes the files of [ROOT](https://root.cern), the data format of
high-energy physics, from Rust: histograms and any other object, `TTree`s and
`RNTuple`s, on disk, over HTTP, XRootD, dCache or object stores, and in the browser. It
needs no C++ compiler, no ROOT installation and no Python, and it is checked,
on every push and every night, against what ROOT and uproot read and write.

- **What ROOT writes.** Every column type and codec ROOT writes, split and
  unsplit trees, classes with hand-written streamers, objects pointed to more
  than once. Of 280 real and ROOT-built test files, 278 read entirely (December
  2026); the other two hold classes their files do not describe.
- **Measured.** Opens a file in 7 µs and reads a million floats in 1.3 ms,
  where uproot took 6.0 ms and ROOT's `TTreeReader` 46.5 ms (one thread, an
  AMD Ryzen 5 2600, 29 November 2026; [numbers](#performance)).
- **Any input.** No `unsafe` code of its own; lengths are checked before
  allocating; the decoders of files and of XRootD's answers are fuzzed every
  night, and an input that makes one panic is a bug, kept as a test once fixed.
- **Portable.** Linux, macOS, Windows and WebAssembly, tested on every push.

## What it does

| | |
|---|---|
| **Objects** | Any object reads through the class descriptions stored in the file. Histograms (TH1/TH2/TH3 of every cell type), profiles, graphs, `TF1`, `TNamed` and `TObjString` read and write as data models, like uproot's. |
| **Hand-written streamers** | Classes whose streamers the file's descriptions do not cover read through decoders: built in for ROOT's common ones (`TCanvas`, `TTime`, …), RooFit's, KM3NeT's, STAR's events and tables (ROOT 5's `TTable`), nEXO's and JUNO's `SmartRef`, MGDO's `MGTEvent` (GERDA, MAJORANA); your own through `Decoders`. |
| **Shared objects** | An object pointed to more than once reads once, the other pointers as references to it, which an index follows. Geometries read, and write back as ROOT wrote them. |
| **Trees** | Branches read typed or untyped, flat or split (`std::vector`, `TClonesArray`s, maps, whole objects), with branch projection, entry selection and parallel batches; written flat and split, from typed rows or columns; branches added. |
| **`RNTuple`** | Every column type and encoding of format 1.0, read typed or untyped, and written from typed rows or columns. |
| **Your types** | `#[derive(Root)]` makes a struct a row of trees and `RNTuple`s, and a class with its own description, which ROOT reads with its dictionary. An enum is a `std::variant`. |
| **Remote and async** | HTTP(S) and WebDAV, XRootD (`root://`, `roots://`, with tokens or GSI) and dCache (`dcap://`, `gsidcap://`) in pure Rust, and object stores (S3, GCS, Azure), synchronously or with `async`/`.await`; WASM and the browser through `fetch`. |
| **Compression** | Every codec ROOT writes, read and written in pure Rust: zlib, LZMA, LZ4, Zstandard and ROOT's old algorithm. |
| **Updates** | Adds objects, subdirectories, trees and their new entries to a file all or nothing: a crash leaves the old file or the new one. |
| **Untrusted files** | No `unsafe` code of its own (two codecs, zlib-rs and structured-zstd, [have some](website/docs/internals/safety.md)); lengths are checked before allocating; the decoders of files are fuzzed every night; a codec's panic is an error. |

## Install

rhizoid is not on crates.io yet. Depend on the tag of a release:

```toml
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0" }
```

The command line:

```text
cargo install --git https://github.com/mathieuouillon/rhizoid --tag v2.0.0 rhizoid-cli
```

Features of `rhizoid-io`, all Rust, no C. TLS (`https://`, `roots://`,
`gsidcap://`) is rustls with [graviola](https://crates.io/crates/graviola),
Rust and formally verified assembly. It needs an x86_64 or aarch64 processor
with the instructions graviola uses; on another, TLS is refused with an error
that says so, and the rest works
([which processors](https://mathieuouillon.github.io/rhizoid/getting-started/installation/)).
`rhizoid-object-store` is all Rust too.

| Feature | Adds |
|---|---|
| `derive` *(default)* | `#[derive(Root)]` for your rows and classes |
| `http` | files over HTTP(S) |
| `xrootd` | files over XRootD (`root://`): redirects, vector reads, signed requests |
| `xrootd-tls` | XRootD over TLS (`roots://`) and token logins |
| `xrootd-gsi` | XRootD logins by GSI, with an X.509 proxy or a certificate and key |
| `dcap` | files over dCache's own protocol (`dcap://`), without authentication |
| `dcap-gsi` | dcap with GSI authentication (`gsidcap://`), with an X.509 proxy |
| `async` | `File::open_async` and streams of batches; builds for WASM, where it also gives written files their date and UUID |
| `rayon` | batches and their columns read, and baskets and pages (de)compressed, in parallel |

Minimum supported Rust version: 1.92.

## Quick start

Read a tree, one branch at a time:

```rust,no_run
use rhizoid_io::{File, ReadOptions};
use rhizoid_io::columnar::Jagged;

fn main() -> rhizoid_io::Result<()> {
    let file = File::open("events.root", ReadOptions::new())?;
    let tree = file.tree("Events")?;

    let met: Vec<f32> = tree.column::<f32>("MET_pt")?.read(..)?;
    println!("{} events, the first with MET {:?}", met.len(), met.first());

    // One slice of muons per event; the first ten are printed.
    let muons = tree.column::<Jagged<f32>>("Muon_pt")?.read(..)?;
    for pts in muons.iter().take(10) {
        println!("{pts:?}");
    }
    Ok(())
}
```

Or whole rows, to read and to write:

```rust,no_run
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event {
    run: i32,
    #[root(rename = "Muon_pt", count = "nMuon")]
    pt: Vec<f32>,
}

fn main() -> rhizoid_io::Result<()> {
    let f = FileWriter::create("skim.root", WriteOptions::new())?;
    let mut tree = f.tree::<Event>("Events", TreeOptions::new())?;
    tree.fill(&Event { run: 1, pt: vec![41.5, 20.25] })?;
    tree.finish()?;
    f.finish()?;

    for event in File::open("skim.root", ReadOptions::new())?.tree("Events")?.rows::<Event>()? {
        let event = event?;
        println!("run {}: {:?}", event.run, event.pt);
    }
    Ok(())
}
```

`FileWriter::create` empties a file already at that path at once, as ROOT's
`RECREATE` does. For a job that may be run again, keep the old file until the
new one is complete:

```rust,no_run
use rhizoid_io::{FileWriter, WriteOptions};

fn main() -> rhizoid_io::Result<()> {
    let options = WriteOptions::new().replace_on_finish(true);
    let f = FileWriter::create("skim.root", options)?; // the old file is untouched
    // … if the job fails here, it still is …
    f.finish() // replaced here
}
```

Histograms are plain data:

```rust,no_run
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Axis, Hist1};

fn main() -> rhizoid_io::Result<()> {
    let h = Hist1::<f64>::new("h_pt", "p_{T}", Axis::uniform(4, 0.0, 200.0)?)
        .with_values_flow(vec![0.0, 3.0, 9.0, 4.0, 1.0, 2.0])? // under, 4 bins, over
        .with_entries(19.0);
    let f = FileWriter::create("out.root", WriteOptions::new())?;
    f.put("h_pt", &h)?;
    f.finish()?;

    let h: Hist1<f64> = File::open("out.root", ReadOptions::new())?.get("h_pt")?;
    println!("{} entries, cells {:?}", h.entries(), h.values());
    Ok(())
}
```

<details>
<summary><b>Any other object, member by member</b></summary>

```rust,no_run
use rhizoid_io::{File, ReadOptions};

fn main() -> rhizoid_io::Result<()> {
    let file = File::open("hists.root", ReadOptions::new())?;
    let obj = file.get_dyn("h1d")?;
    println!("{} version {}", obj.class(), obj.version());

    // Members are found through base classes: fTitle is TNamed's.
    println!("title {:?}, {} entries", obj.str("fTitle")?, obj.f64("fEntries")?);
    Ok(())
}
```

</details>

<details>
<summary><b>A geometry, whose objects point to each other</b></summary>

```rust,no_run
use rhizoid_io::{File, ReadOptions};

fn main() -> rhizoid_io::Result<()> {
    // A geometry nests hundreds deep: read it on threads of rhizoid's own.
    let file = File::open("geometry.root", ReadOptions::new().deep_threads(true))?;
    let geometry = file.get_dyn("geometry")?;
    let index = geometry.index();

    let top = index.follow(&geometry, "fMasterVolume")?;
    for node in index.items(top, "fNodes")? {
        let volume = index.follow(node, "fVolume")?;
        println!("{} places {}", node.str("fName")?, volume.str("fName")?);
    }
    Ok(())
}
```

</details>

<details>
<summary><b>A file on a server</b></summary>

```rust,no_run
use rhizoid_io::{File, ReadOptions};

fn main() -> rhizoid_io::Result<()> {
    // Feature `http`; `root://` URLs with feature `xrootd`.
    let file = File::open_url("https://example.org/data/events.root", ReadOptions::new())?;
    let met = file.tree("Events")?.column::<f32>("MET_pt")?.read(..)?;
    println!("{} events", met.len());
    Ok(())
}
```

</details>

More in the [example programs](crates/rhizoid-io/examples), which run with
`cargo run -p rhizoid-io --example events`.

## What people do with it

Each links to a complete program in the cookbook, compiled and run by the
tests:

| | |
|---|---|
| **Analysis in Rust** | [fill a histogram from a tree](https://mathieuouillon.github.io/rhizoid/cookbook/histogram-from-a-tree/), [compute with Polars](https://mathieuouillon.github.io/rhizoid/cookbook/compute-with-polars/), [read many files in parallel](https://mathieuouillon.github.io/rhizoid/cookbook/many-files/) |
| **Reduce and reshape** | [skim a tree](https://mathieuouillon.github.io/rhizoid/cookbook/skim/), [merge files](https://mathieuouillon.github.io/rhizoid/cookbook/merge-files/), [convert a tree to an RNTuple](https://mathieuouillon.github.io/rhizoid/cookbook/convert-to-rntuple/), [export CSV](https://mathieuouillon.github.io/rhizoid/cookbook/export-csv/) |
| **Inspect and check** | [explore an unknown file](https://mathieuouillon.github.io/rhizoid/cookbook/resolve-unknown-files/), [validate files](https://mathieuouillon.github.io/rhizoid/cookbook/validate-files/), [read a geometry](https://mathieuouillon.github.io/rhizoid/cookbook/read-a-geometry/), [read a class the file does not describe](https://mathieuouillon.github.io/rhizoid/cookbook/read-a-class-the-file-does-not-describe/) |
| **Keep files up to date** | [append to a running log](https://mathieuouillon.github.io/rhizoid/cookbook/update-a-running-log/), [copy a file](https://mathieuouillon.github.io/rhizoid/cookbook/copy-a-file/) |
| **Services and the browser** | ROOT files behind a web service, or opened in a page through WebAssembly ([guide](https://mathieuouillon.github.io/rhizoid/guides/wasm/)) |

## Performance

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/benchmarks-dark.svg">
  <img src="assets/benchmarks-light.svg" alt="Time uproot and ROOT take, as a multiple of rhizoid's: 1.3 to 30 times for uproot, except writing LZ4 trees (0.9 times), and 2.6 to 36 times for ROOT">
</picture>

The same files, read and written one after the other on one machine, one
thread each (an AMD Ryzen 5 2600, 29 November 2026). rhizoid opens a file in
7 µs and reads a million floats in 1.3 ms; uproot writes LZ4 trees in 0.9 times rhizoid's time, as it receives whole
columns where rhizoid is filled row by row. To read many branches compressed
with LZMA, as in CMS's NanoAOD,
[ROOT is faster](https://mathieuouillon.github.io/rhizoid/benchmarks/results/#wide-files).
The [full results](https://mathieuouillon.github.io/rhizoid/benchmarks/results/)
give the times, the machine, and what to read before quoting them.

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

## The `rhizoid` command

```text
rhizoid ls -l -r data.root        # list keys, recursively, with sizes
rhizoid ls root://eospublic.cern.ch//eos/opendata/f.root  # https://, roots://, dcap://, gsidcap:// too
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

```mermaid
flowchart LR
    cli["rhizoid-cli<br/><i>the rhizoid command</i>"] --> io
    store["rhizoid-object-store<br/><i>S3, GCS, Azure</i>"] --> io
    io["rhizoid-io<br/><i>files, objects, trees, RNTuples</i>"] --> source["rhizoid-source<br/><i>byte sources</i>"]
    store --> source
    io -. re-exports .-> derive["rhizoid-derive<br/><i>#[derive(Root)]</i>"]
```

## Checked against ROOT and uproot

A change is done when the other implementations agree with it, in both
directions.

**They read what rhizoid writes:**

- **ROOT 6.26, 6.30, 6.34, 6.36, 6.38 and 6.42** read its objects, trees, user classes
  and updated files (`RNTuple`s from 6.34; `TH1L`/`TH2L`/`TH3L` from 6.32,
  the first version with them). ROOT must read every value as its own file's
  and print no warning.
- **uproot** reads its objects, trees and `RNTuple`s.

**rhizoid reads what they write:**

Counts of December 2026:

- **As ROOT 6.42 reads it:** all 2130 branches of numbers ROOT reads in 58
  files match ([report](tests/cross/coverage-report.md)).
- **As uproot reads it:** 4178 branches
  ([report](tests/cross/corpus-report.md)) and 1938 `RNTuple` fields
  ([report](tests/cross/rntuple-report.md)) match, in files of ROOT versions
  from 5.23 to 6.38.
- **Everything in every file:** each key, branch and field of the 225 files
  of scikit-hep-testdata is read every night; 223 read entirely, and the rest
  are listed in [an allow list](tools/measure-allow.tsv): anything else not
  read fails the run.
- **Fresh from each of the six ROOT versions:** histograms, profiles,
  graphs, functions, trees and split trees of user classes, and `RNTuple`s
  from 6.34, composed types included, read as written.
- **Files written by uproot** are kept with their expected values.

Every push runs on Linux, macOS, Windows and WASM, with ROOT 6.42 and uproot;
every night adds the other ROOT versions, the whole test corpus, 21 fuzz
targets, a crash harness for updates and benchmarks.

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
