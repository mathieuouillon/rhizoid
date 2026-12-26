# rhizoid-io

Read and write [CERN ROOT](https://root.cern) files in pure Rust, without
ROOT installed: objects and histograms, `TTree`s and `RNTuple`s, local or
remote, synchronous or async. Decoding is driven by the class descriptions
stored in each file, so classes the crate has never seen still read.

rhizoid is not on crates.io yet. Depend on the tag of a release:

```toml
[dependencies]
rhizoid-io = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0" }
```

## Histograms and other objects

Histograms, profiles, graphs, functions and strings are data models: they
hold what the file stores.

```rust
use rhizoid_io::objects::{Axis, Hist1};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
# let dir = std::env::temp_dir().join(format!("rhizoid-readme-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# let path = dir.join("hists.root");

// Under- and overflow, then 3 bins.
let h = Hist1::<f64>::new("pt", "p_{T}", Axis::uniform(3, 0.0, 30.0)?)
    .with_values_flow(vec![0.0, 4.0, 9.0, 2.0, 0.0])?
    .with_entries(15.0);
let f = FileWriter::create(&path, WriteOptions::new())?;
f.put("pt", &h)?;
f.finish()?;

let file = File::open(&path, ReadOptions::new())?;
let back: Hist1<f64> = file.get("pt")?;
assert_eq!(back.values(), [4.0, 9.0, 2.0]);
// Any object, through its class description.
assert_eq!(file.get_dyn("pt")?.str("fTitle")?, "p_{T}");
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`FileWriter::create` empties a file already at that path at once. With
`WriteOptions::new().replace_on_finish(true)`, that file is untouched until
`finish` puts the new one in its place, so that a job that is run again and
fails does not lose it.

## Trees and RNTuples

Typed rows write and read trees and `RNTuple`s; columns read typed or
untyped, over any entry selection.

```rust
use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, Root, TreeOptions, WriteOptions};
# let dir = std::env::temp_dir().join(format!("rhizoid-readme-rows-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# let path = dir.join("events.root");

#[derive(Root, Debug, PartialEq)]
struct Event {
    run: i32,
    #[root(count = "nMuon")]
    muon_pt: Vec<f32>,
}

let f = FileWriter::create(&path, WriteOptions::new())?;
let mut tree = f.tree::<Event>("Events", TreeOptions::new())?;
tree.fill(&Event { run: 1, muon_pt: vec![41.5, 20.25] })?;
tree.fill(&Event { run: 2, muon_pt: vec![] })?;
tree.finish()?;
let mut ntuple = f.rntuple::<Event>("EventsNT", RNTupleOptions::new())?;
ntuple.fill(&Event { run: 3, muon_pt: vec![7.0] })?;
ntuple.finish()?;
f.finish()?;

let file = File::open(&path, ReadOptions::new())?;
let tree = file.tree("Events")?;
let runs: Vec<i32> = tree.column::<i32>("run")?.read(..)?;
assert_eq!(runs, [1, 2]);
let first = tree.rows::<Event>()?.next().expect("a row")?;
assert_eq!(first.muon_pt, [41.5, 20.25]);
assert_eq!(file.rntuple("EventsNT")?.len(), 1);
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Features

- `derive` (default): `#[derive(Root)]` for your types: classes and rows.
- `http`: files over HTTP(S) (`File::open_url`); HTTPS by rustls with
  graviola, as for `xrootd-tls`.
- `xrootd`: files over XRootD (`File::open_url` with `root://`), in pure
  Rust over TCP: anonymous or `unix` login, redirects, vector reads.
- `xrootd-tls`: XRootD over TLS (`roots://`) and logins by bearer token
  (`ztn`), with rustls. The cryptography of all TLS (`https://`,
  `roots://`, `gsidcap://`) is [graviola](https://crates.io/crates/graviola)'s:
  Rust and formally verified assembly that rustc builds, no C. It runs on
  x86_64 processors with adx, aes, avx, avx2, bmi1 and pclmulqdq (Intel's
  Core since 2014, not every Pentium, Celeron or Atom; AMD's since 2017)
  and on aarch64 ones with neon, aes, pmull and sha2 (Apple's, most
  servers'; not the Raspberry Pi 4's). On other processors TLS is an
  `Unsupported` error that says so, and the rest works; on other
  architectures, rhizoid's HTTP client has no TLS (`https://` then needs a
  reqwest client of yours, given to `HttpPool::with_client`).
- `xrootd-gsi`: XRootD logins by GSI with an X.509 proxy or a certificate
  and key, the server's certificate checked against the grid's authorities,
  the proxy delegated when allowed, with RustCrypto.
- `dcap`: files over dCache's own protocol (`File::open_url` with
  `dcap://`), in pure Rust over TCP, without authentication.
- `dcap-gsi`: dcap with GSI authentication (`gsidcap://`), with an X.509
  proxy, the door's certificate checked against the grid's authorities:
  TLS by rustls with graviola, as for `xrootd-tls`.
- `async`: `File::open_async` and streams of batches; builds for WASM, where it
  also gives written files their date and UUID.
- `rayon`: batches, and the columns of each, read in parallel; baskets and pages decompressed when read, and compressed when written, in parallel.

## Untrusted input

Decoding uses no `unsafe` of rhizoid's own (the codecs zlib-rs and
structured-zstd have some), returns an error rather than panicking, and
checks lengths read from a file against [`ReadLimits`] before allocating.
A codec's panic is caught and returned as an error, unless the program is
built with `panic = "abort"`. The decoders are fuzzed nightly.

[`ReadLimits`]: https://docs.rs/rhizoid-io/latest/rhizoid_io/struct.ReadLimits.html

Minimum supported Rust version: 1.92. License: MIT.
