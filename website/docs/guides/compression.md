---
sidebar_position: 12
---

# Compression

Every codec ROOT writes, in pure Rust, in both directions.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{Algorithm, Compression, FileWriter, WriteOptions};

# let h = rhizoid_io::objects::Named::new("h", "x".repeat(4000));
for c in [
    Compression::NONE,
    Compression::zlib::<2>(),      // the default
    Compression::lz4::<4>(),
    Compression::zstd::<5>(),
    Compression::lzma::<7>(),
    Compression::new(Algorithm::OldRoot, 1)?,   // chosen at run time
] {
    let f = FileWriter::create("c.root", WriteOptions::new().compression(c))?;
    f.put("h", &h)?;
    f.finish()?;
    println!("{:>4}: {} bytes", c.setting(), std::fs::metadata("c.root")?.len());
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Levels given as `::<5>` are checked when your program is compiled: `zlib::<12>()`
does not build. `Compression::new` checks at run time.

## Choosing

| Setting | When |
|---|---|
| zlib 2 (default) | Most files: the ratio and speeds below; read by every ROOT version |
| LZ4 4 | Files read many times: a jagged tree column of the [benchmarks](../benchmarks/results.mdx) read in half the time (AMD Ryzen 5 2600, 29 November 2026); larger files |
| Zstandard 5 | Between the two; ROOT's general recommendation (505) |
| LZMA 7 | Archives: the smallest, slowest to write and to read |
| none | Data that does not compress, or a fast local disk |

Measured on 80 MB of ROOT's `Event` data, one thread, on 29 November 2026 (see [benchmarks](../benchmarks/results.mdx)):

| Encoder | Ratio | Write | Read |
|---|---|---|---|
| zlib 1 (zlib-rs, as here) | 1.70 | 158 MB/s | 821 MB/s |
| **zlib 2 (zlib-rs, the default)** | **2.22** | **87 MB/s** | **476 MB/s** |
| zlib 1 (the C zlib, as in ROOT) | 2.16 | 59 MB/s | 223 MB/s |

This is why the default is level 2 and not ROOT's level 1. zlib-rs, the Rust
implementation used here, spends its level 1 on speed and leaves much data
uncompressed; its level 2 matches the C library's level 1 and is faster.

## Details

- ROOT stores the setting as `algorithm * 100 + level`: 101 is zlib 1, 505 is
  Zstandard 5. `Compression::setting()` gives it.
- Data is cut into blocks of at most 16 MiB, compressed one by one. Objects of
  256 bytes or less are not compressed (baskets may be). Both are ROOT's rules.
- Data that does not get smaller is stored as it is.
- LZ4 blocks have an xxHash64 checksum, verified on reading.
- The LZ4 encoder has one speed; the level you give is recorded in the file.
  zlib, LZMA, Zstandard and the old algorithm follow it.
- Zstandard's level is the library's level twice as high, as ROOT asks for
  it: 505 is the library's level 10. The encoder is pure Rust
  ([structured-zstd](https://crates.io/crates/structured-zstd)), and its
  files are as small as ROOT's: on the baskets and pages of the test
  corpus (210 MB uncompressed), within 0.2 % of the C library at every
  level from 1 to 9, at 0.7 to 1.2 times its speed (74 MB/s at level 5,
  against 95 MB/s, on an Apple M-series laptop, on 8 December 2026). Levels 8 and 9 on large
  baskets take tens of MiB of tables a block, in each thread compressing.
  The same crate reads, at about 0.85 times the C library's speed
  ([numbers](../benchmarks/results.mdx)); its `unsafe` code is the price of
  that ([safety](../internals/safety.md#the-zstandard-decoder)).
- The codecs are other crates' (zlib-rs, lzma-rust2, lz4_flex,
  structured-zstd). A panic inside one is caught and returned as an error that names the
  codec: `Decompress` when reading, `Compress` when writing, which is also the kind
  of a codec's own error. Rust's panic hook still prints its report first, and a
  program built with `panic = "abort"` ends there.
- A file may mix settings: each block names its own. `TreeOptions::compression` and
  `RNTupleOptions::compression` set a tree's or an `RNTuple`'s, and
  `TreeOptions::branch_compression` a branch's.

## Baskets and compression

In a tree, each basket is compressed separately, so its size is a compromise
between ratio and the cost of reading a few entries. The default is 128 kB of
uncompressed data. Reading 100 entries of a jagged branch of a million took
0.15 ms with it (29 November 2026), against 20 ms when a basket held a branch's whole part of a
cluster, for files 1 to 2 % larger (13 to 29 % with LZMA, which needs large
blocks).

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{Compression, FileWriter, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event { x: f64 }

let options = WriteOptions::new().compression(Compression::lzma::<7>());
let f = FileWriter::create("archive.root", options)?;
// Read whole, from tape: large baskets, for the best ratio.
let options = TreeOptions::new().basket_bytes(4 << 20);
let mut t = f.tree::<Event>("t", options)?;
for i in 0..1000 {
    t.fill(&Event { x: f64::from(i) })?;
}
t.finish()?;
f.finish()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
