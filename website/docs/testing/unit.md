---
sidebar_position: 3
---

# Unit and property tests

Unit tests sit at the end of the module they test, and reach what is private: decoders
of single structures, the arithmetic of selections, and the errors no public call can
provoke.

| Module | Tests | Mostly about |
|---|---:|---|
| `streamer::decode` | 57 | references, depth, opaque members, copies without bound, tags, process IDs |
| `streamer::custom` | 39 | decoders: order, versions, declining, short reads, kStreamer members, each built-in decoder's layouts |
| `tree` | 33 | branches: names and paths, string headers, twins, counts by reference, baskets in the tree object, depth |
| `streamer::info` | 24 | classification of elements, checksums, odd type names, two layouts of a class |
| `compress` | 27 | each codec, block limits, damaged blocks, Zstandard against another decoder, a codec's panic |
| `objects::function` | 23 | `TF1`s built from formulas and points, written as ROOT writes them; what ROOT would expand wrongly, crash on or rewrite into something else (brackets that do not match, operators without values, a power beside a comma or cut short, braces inside), refused |
| `io::xrootd_gsi` | 18 | GSI: the wire layout, a recorded server's answer, chains, revocation lists, hosts, Diffie-Hellman, against OpenSSL |
| `ntuple::format` | 16 | envelopes, frames, schema extensions, what is refused |
| `streamer::stack` | 15 | deep recursion: the caller's stack, threads of rhizoid's own and their limit, a sanitizer's fake stack |
| `write::update` | 15 | commit order, free space, sinks refused, interrupted copies |
| `io::xrootd_proto` | 14 | parsing every answer, URLs, limits |
| `ntuple` | 14 | budgets, blobs in several keys, feature flags |
| `io::x509` | 12 | proxy certificates: names, dates, requests, what is refused |
| `rhizoid-source` | 12 | sources and sinks, inverted ranges, shared sources |
| `streamer::encode` | 13 | collections as ROOT writes them, pointers in them, how deep they nest; packed numbers; two layouts |
| `ntuple::write` | 11 | pages and metadata as ROOT writes them |
| `streamer`, `tree::objects`, `core::error` | 10 each | the embedded descriptions; split objects; messages, and what is an error of the source |
| `tree::basket`, `streamer::frame`, `write::merge`, `read`, `io::xrootd`, `class`, `objects::function::formula` | 8 or 9 each | baskets; frames; attribute sets merged; selections; demultiplexing; record descriptions as ROOT's; formulas parsed |
| `io::dcap`, `file`, `columnar`, `fuzz` | 7 each | URLs, door lines, plans, ids as libdcap gives them; cycles, limits, `file://` URLs; column types; inputs the fuzzers found, on a thread whose stack is not measured |
| others | 1 to 6 each | |

The other crates have theirs: `rhizoid-object-store` 36 (signatures against published
vectors, client options), `rhizoid-cli` 5, and `examples/measure.rs` 3.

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
| `read` | selections of random ranges and lists are sorted, disjoint and hold exactly the entries a set of integers holds, under `union`, `intersect` and `and_then` |
| `objects::function` | no expression crashes or hangs the rewriting of a `TF1`'s formula |
| `tests/trees.rs` | a tree with random bytes changed reads, or fails, but never panics |
| `tests/rntuple.rs` | the same for RNTuples |
| `tests/objects.rs` | the same for objects (300 cases a run) |
| `tests/asynchronous.rs` | a file cut and damaged at random gives the same result, or the same error, through both APIs |

The selection law is a *model*: a set of integers, simple enough to check by reading,
against the interval arithmetic the library uses. The fuzz targets with laws
([fuzzing](fuzzing.md#laws)) are the same idea at the scale of whole files.
