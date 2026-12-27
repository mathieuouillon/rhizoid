---
sidebar_position: 6
---

# Fuzzing

21 targets, run by [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer).
Every night, each runs for five minutes, starting from the corpus the nights before grew
on `main` (minimized, and kept as an artifact of the run for 90 days). The findings of
every target are replayed on every pull request.

## Decoders

Any bytes must give a value or an error, within 10 seconds and 2 GiB.

| Target | Input is |
|---|---|
| `open_file` | a whole file, opened and read in full |
| `records` | headers, keys, directories, key lists, free lists, UUIDs |
| `streamer_infos` | class descriptions, and objects decoded with them |
| `decompress` | compressed blocks, every codec |
| `zstd_frames` | a Zstandard frame and the size it is said to have: what it decodes to is what ruzstd, another decoder, reads |
| `basket` | tree baskets, on their own and embedded |
| `rntuple_envelopes` | anchors, headers, footers, page lists |
| `rntuple_pages` | a page of any column type, width and count |
| `xrootd_responses` | what a server sends, through the parser and the demultiplexer |
| `gsi_answer` | what a server answers a GSI login: its certificate and chain, checked against the authorities of a recorded exchange, its signatures and its Diffie-Hellman value |
| `dcap_replies` | what a dCache door and pool send: the door's lines and GSI token lines, the pool's replies and data blocks to single and vector reads |
| `compact` | a whole file, copied without its free space: every offset followed is the file's claim |

## Structures

| Target | Input is |
|---|---|
| `nested` | choices, from which it *builds* classes that are their own bases or members, collections of collections, lists that refer to each other, long names, RNTuple fields in chains and loops, pages that overlap |

Random bytes rarely make a chain of consistent structures, which is what recursion and
expansion need, so fuzzing on random bytes misses their bugs. This target builds such
chains, and checks that what it builds decodes within its budget. It was checked in turn by
disabling eight limits, one at a time: it noticed each within 90 seconds.

| Target | Input is |
|---|---|
| `edited_files` | up to twelve numbers to change in a file that ROOT wrote without compression: one object, or the file's own records. The object is read, or the file copied, merged or updated |

Most of a ROOT file is compressed, trees too, so changing its bytes seldom changes what a
tree says of its entries, baskets and clusters. This target changes just that. A column must
be as long as asked for, and an update must keep the keys. It was checked by removing three
checks, one at a time: it noticed each within 70 seconds.

## Laws

Any *operations* must obey a law.

| Target | Law |
|---|---|
| `write_rows` | rows written as a tree or RNTuple, any codec and cluster size, read back exactly, floats by their bits |
| `write_split` | the same for user classes, maps, pairs and collections of them, split or whole, and for every RNTuple field type |
| `write_nested` | rows of optional values, maps, sets, tuples, variants and collections of them, any cluster and page size, read back exactly, whole and from any entry |
| `histograms` | any numbers are refused with an error, or written and read back |
| `update_ops` | sequences of updates, some failing on purpose, with and without copy on write, against a model in memory |
| `sources_agree` | any bytes read the same through a buffer, the cache, the coalescing source and the async API |
| `zstd_levels` | any bytes compressed with Zstandard, at any level, read back as they were |

## Getting past checksums

A fuzzer that changes one bit of a checksummed page learns nothing. Fuzz builds
(`--cfg fuzzing`) skip verification, and nothing else.

## Findings

An input that breaks a target goes to `tests/data/fuzz`, with the fix, named after what it
hit. `fuzz_regressions.rs` replays all of them on every pull request, in two builds: the ordinary
one and one with `--cfg fuzzing`, as the fuzzer ran it.
An input of a target that decodes something other than a whole file is named
`<target>-<what it hit>.bin`; with `_fuzz`, it is also given to that target (a line in
`replay_target` for each target). The inputs of `update_ops` are structured, not bytes:
they are kept there too, but only the nightly runs them.

## Running it

```bash
cargo install cargo-fuzz
cargo +nightly fuzz run open_file -- -max_total_time=300
```

On Linux, set `ASAN_OPTIONS=detect_stack_use_after_return=0`, as the nightly does: with
that check, rhizoid cannot measure how much of the stack it has taken
([safety](../internals/safety.md)).

Seeded from the fixtures:

```bash
mkdir -p seeds && cp crates/rhizoid-io/tests/data/*.root seeds/
cargo +nightly fuzz run open_file fuzz/corpus/open_file seeds -- -timeout=10 -rss_limit_mb=2048
```
