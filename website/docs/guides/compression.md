---
sidebar_position: 12
---

# Compression

Every codec ROOT writes, in pure Rust, in both directions.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{Algorithm, Compression, WriteOptions};

# let h = rhizoid_io::objects::Named::new("h", "x".repeat(4000));
for c in [
    Compression::NONE,
    Compression::zlib::<2>(),      // the default
    Compression::lz4::<4>(),
    Compression::zstd::<5>(),
    Compression::lzma::<7>(),
    Compression::new(Algorithm::OldRoot, 1)?,   // chosen at run time
] {
    WriteOptions::new().compression(c).create("c.root")?.scope(|f| f.put("h", &h))?;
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
| zlib 2 (default) | Good ratio, fast to write; read by every ROOT ever made |
| LZ4 4 | Files read many times: several times faster to read, larger |
| Zstandard 5 | Between the two; ROOT's general recommendation (505) |
| LZMA 7 | Archives: the smallest, slowest to write and to read |
| none | Data that does not compress, or a fast local disk |

Measured on 80 MB of event data (see [benchmarks](../benchmarks/results.mdx)):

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
- Zstandard's levels search harder for repeats as they rise, in pure Rust.
  Level 1 compresses about as well as the C library's level 1, level 5 a
  little better than its level 3, level 9 about as well as its level 5, and
  much more slowly than level 5. ROOT asks the C library for twice the
  level, so ROOT's own 505 makes a smaller file: by 10 to 25 % on the trees
  measured here.
- The `zstd-c` feature writes Zstandard with the C library instead, at ROOT's
  levels: files as small as ROOT's, for a C dependency (and a C compiler to build
  it). On a tree of 600 000 entries: 5.5, 4.9 and 4.6 MB at levels 1, 5 and 9 in
  pure Rust; 4.5, 3.7 and 2.8 MB with `zstd-c`. Reading is pure Rust either way.
- A file may mix settings: each block names its own. `TreeOptions::compression` and
  `RNTupleOptions::compression` set a tree's or an `RNTuple`'s, and
  `TreeOptions::branch_compression` a branch's.

## Baskets and compression

In a tree, each basket is compressed separately, so its size is a compromise
between ratio and the cost of reading a few entries. The default is 128 kB of
uncompressed data. Reading 100 entries of a jagged branch of a million takes
0.15 ms with it, against 20 ms when a basket held a branch's whole part of a
cluster, for files 1 to 2 % larger (13 to 29 % with LZMA, which needs large
blocks).

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{Compression, Root, WriteOptions};

#[derive(Root)]
struct Event { x: f64 }

WriteOptions::new().compression(Compression::lzma::<7>()).create("archive.root")?.scope(|f| {
        // Read whole, from tape: large baskets, for the best ratio.
        let options = TreeOptions::new().basket_bytes(4 << 20);
        let mut t = f.tree_with::<Event>("t", options)?;
        for i in 0..1000 {
            t.fill(&Event { x: f64::from(i) })?;
        }
        t.finish()
    })?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
