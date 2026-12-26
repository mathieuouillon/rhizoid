---
slug: /
sidebar_position: 1
title: Introduction
---

# rhizoid

**rhizoid reads and writes [CERN ROOT](https://root.cern) files in pure Rust,
without ROOT installed.** ROOT files hold most of the data of high-energy
physics: histograms, event trees (`TTree`), the newer `RNTuple`s, and objects
of any C++ class. rhizoid opens them from Rust programs, from a command line,
from async servers and from a web browser.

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

## What it does

| Area | What rhizoid reads and writes |
|---|---|
| **Objects** | Reads any object through the class descriptions stored in the file. Histograms of every dimension and cell type, profiles, graphs, `TF1`, `TNamed` and `TObjString` are data models, read and written. |
| **Trees** | Reads branches typed or untyped, flat or split (`std::vector`, `TClonesArray`, maps, whole objects), with projection, entry selection and parallel batches. Writes flat and split trees from typed rows or columns, and adds branches. |
| **RNTuple** | Reads every column type and encoding of format 1.0, typed or untyped. Writes them from typed rows or columns. |
| **Your types** | `#[derive(Root)]` makes a struct a typed row, and a class with its own ROOT description; an enum, a `std::variant`. |
| **Remote and async** | HTTP(S) and WebDAV, XRootD (`root://`, `roots://`, with tokens or GSI), dCache (`dcap://`, `gsidcap://`), S3, GCS and Azure, synchronously or with `async`/`.await`, and the browser through WASM. |
| **Compression** | zlib, LZMA, LZ4, Zstandard and ROOT's old algorithm, in both directions. |
| **Updates** | Adds objects, directories, trees and entries to an existing file, all or nothing. |

## What it does not do

rhizoid is an I/O library: it puts what a file holds in memory, and back. It is as
important to know what it leaves out:

- **It does not fill, fit, project or draw histograms.** A `Hist1` is the
  data a file stores. Use a histogram library and convert with the
  [`Histogram` trait](guides/histograms.md#converting-to-and-from-a-histogram-library).
- **It does not analyse.** There are no cuts, no derived columns and no event loop, as
  `RDataFrame` and `TTree::Draw` have. Read columns, batches or
  rows, and compute with Rust, `ndarray` or [Polars](cookbook/compute-with-polars.md).
- **It does not run C++.** There is no interpreter and no dictionary. Classes
  whose bytes only their C++ streamer understands read with a
  [decoder](guides/dynamic-objects.md#classes-with-hand-written-streamers):
  built in for ROOT's common ones and some experiments' (KM3NeT, STAR,
  nEXO, JUNO, GERDA's MGDO), one you register for yours,
  else as [opaque members](guides/dynamic-objects.md#opaque-members).
- **It does not evaluate `TF1` formulas.** They read and write as data; ROOT
  compiles a formula written by rhizoid when it reads it.
- **It does not log in to XRootD servers** with Kerberos. Anonymous and `unix`
  logins, TLS, bearer tokens, GSI with an X.509 proxy or a certificate and key,
  and signed requests work
  ([remote files](guides/remote-files.md#gsi-x509-proxies)).

## Why trust it

A file library that is almost right is dangerous, so the project's rule is
that a change is done when the other implementations agree:

- ROOT 6.26, 6.30, 6.34, 6.36, 6.38 and 6.42 read what rhizoid writes, value by value,
  without printing a warning. uproot reads it too.
- rhizoid reads what those ROOT versions write, as they write it, and agrees
  with ROOT 6.42 on 2130 branches and with uproot on 4178 branches and 1938
  `RNTuple` fields of real files, from ROOT 5.23 on (December 2026).
- No `unsafe` code of its own. 21 fuzz targets run every night, and every input that
  ever broke a decoder is replayed on every push.

[Testing](testing/overview.md) describes every test, and
[Benchmarks](benchmarks/results.mdx) gives the measurements, including the
ones rhizoid loses.

## Where to go next

- New here: [install it](getting-started/installation.md), then follow the
  [quick start](getting-started/quick-start.md).
- Coming from C++ or Python: the
  [ROOT and uproot phrasebook](getting-started/coming-from-root.md).
- With a job to do: the [cookbook](cookbook/skim.md) has complete programs.
- Curious: [how it works](internals/architecture.md), from the bytes up.

:::info[Every example is a test]

Each Rust example on this site is compiled by the project's test suite on
every push, and run too, except the few that need a network or a file you
have and we do not.

:::
