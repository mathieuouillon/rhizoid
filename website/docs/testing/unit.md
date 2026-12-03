---
sidebar_position: 3
---

# Unit and property tests

Unit tests sit at the end of the module they test, and reach what is private: decoders
of single structures, the arithmetic of selections, and the errors no public call can
provoke.

| Module | Tests | Mostly about |
|---|---:|---|
| `streamer::custom` | 17 | decoders: order, versions, declining, short reads, kStreamer members, each built-in decoder's layouts |
| `compress` | 14 | each codec, block limits, damaged blocks, stored sizes |
| `ntuple::format` | 13 | envelopes, frames, schema extensions, what is refused |
| `io::xrootd_proto` | 11 | parsing every answer, URLs, limits |
| `streamer::info` | 10 | classification of elements, checksums, odd type names |
| `streamer` | 9 | the embedded descriptions, what a file must store |
| `rhizoid-source` | 9 | sources and sinks, inverted ranges, shared sources |
| `streamer::decode` | 7 | references, depth, opaque members, copies without bound |
| `core::directory`, `core::time` | 6 each | both key forms, dates outside their range |
| `io::xrootd`, `tree::select`, `write::update` | 6 each | demultiplexing; selections; commit order |
| `columnar`, `core::buffer`, `io::coalesce` | 5 each | column conversions; the cursor; merging |
| `core::{error, header, key}`, `streamer::frame`, `io::cache`, `ntuple::pages`, `tree::basket` | 4 each | structures at their edges |
| others | 1 to 3 each | |

A taste of what they check:

- `references_do_not_expand_without_bound`: an object built to expand to 2⁴⁰ copies is
  refused at once, and a file that uses references normally is not.
- `classes_that_are_their_own_bases_end`: a class whose base is itself, at once or
  through another.
- `blocks_longer_than_their_header_are_refused`: a compressed block with more data than
  it claims.
- `inverted_range_is_an_error_not_a_panic`: every source, asked for `10..5`.

## Property tests

[proptest](https://docs.rs/proptest) generates input, checks a law, and shrinks what
breaks it.

| Where | Law |
|---|---|
| `compress` | what is compressed, by each codec and at any size, decompresses to itself |
| `core::buffer` | strings of any length and alphabet read back as written |
| `core::key` | key headers, small and large, read back as written |
| `io::coalesce` | whatever the ranges, the merged requests hold them all and fetch no more than the bound allows |
| `streamer` | a packed `Double32_t` comes back within one step of its range |
| `tree::select` | selections of random ranges and lists are sorted, disjoint and hold exactly the entries a set of integers holds, under `union`, `intersect` and `and_then` |
| `tests/trees.rs` | a tree with random bytes changed reads, or fails, but never panics |
| `tests/rntuple.rs` | the same for RNTuples |
| `tests/objects.rs` | the same for objects (300 cases a run) |
| `tests/asynchronous.rs` | a file cut and damaged at random gives the same result, or the same error, through both APIs |

The selection law is a *model*: a set of integers, obviously right, against interval
arithmetic, which is fast. The fuzz targets with laws
([fuzzing](fuzzing.md#laws)) are the same idea at the scale of whole files.
