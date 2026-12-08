---
sidebar_position: 8
---

# Safety

For any input bytes: no panic, no abort, no unbounded loop, no allocation that the
file's size does not justify.

## Layers of defence

1. **The language.** `#![forbid(unsafe_code)]` in every crate. A bug can give a wrong
   answer or an error, not memory corruption. Of the codecs, zlib-rs (zlib, both ways)
   and structured-zstd (Zstandard, writing only) use `unsafe` inside; Zstandard is
   read by ruzstd, and the `zstd_levels` fuzz target runs the encoder every night.
2. **The cursor.** Every read is bounds-checked and returns a `Result`.
3. **Lints.** `unwrap`, `panic!`, `todo!`, and casts that may truncate, wrap or lose a
   sign are denied in the whole workspace.
4. **The codecs' own panics.** The codecs are other crates'. A panic inside one,
   compressing or decompressing a block, is caught and returned as an error
   (`Compress` or `Decompress`) that names the codec. This needs unwinding: a program
   built with `panic = "abort"` still ends there. Rust's panic hook still prints its
   report to stderr first; rhizoid does not replace a program's hook.
5. **Limits**, below.
6. **Fuzzing**, [every night](../testing/fuzzing.md).

## Limits

| What | Limit | Where |
|---|---|---|
| A decompressed object | 1 GiB, or 64 MiB with `ReadLimits::untrusted()`; settable | `ReadLimits` |
| Nested objects and collections | 256 deep (64 on `wasm32`); past 64 KiB of a thread's stack, recursion goes on on a thread of 16 MiB of its own (`rhizoid-deep`), and again past 12 MiB of that one | object decoder, encoder, `expanded`, merging trees |
| What an object decodes to | 64 MiB, plus 64 bytes for each byte of it | object decoder |
| Copies of objects referred to, for typed models (`expanded`) | 64 MiB, plus 64 bytes for each byte of the value | `expanded` |
| What one read decodes to | 8 times the object limit, plus 64 bytes for each byte of the file | objects, branches, fields, split objects |
| The dictionary of an xz stream | 64 MiB, the largest preset's | `compress` |
| A compressed block | its declared size, for every codec | `compress` |
| Irregularities recorded | 256 | diagnostics |
| A class name after a tag | 4096 bytes | object decoder |
| RNTuple fields | 256 deep | schema |
| RNTuple types (nested templates) | 64 deep | schema |
| Bases of a class, when assembling split objects | 64 deep, 4096 parts | split reader |
| Branches of a tree | 64 deep (deeper is `LimitExceeded`), each built once (a list that refers to a branch already built, or to one that contains it, is `Malformed`); built, past 64 KiB of a thread's stack, on a thread of its own | tree reader |
| Objects of a split collection | as many as its members have values | split reader |
| Records of an RNTuple without members | counted as values | RNTuple reader |
| Room reserved for a column | 16 × the stored bytes (it grows if needed) | tree reader |
| Fetch-and-decode rounds of an async read | 4096 | async |
| Key headers probed by the walker | 64 KiB | `check`, recovery |
| A free gap | at least its 4-byte marker; gaps that touch are one step | `check`, recovery |
| A read whose size the file gives | the file's length, checked before the source is asked | every record |
| XRootD control answers | 256 KiB; waits: 10, of 60 s at most | XRootD client |
| dcap answers | door lines: 4096 bytes, 64 while one answer is awaited; pool replies: 128 KiB; data blocks: what is left of the request; `gsidcap://` token lines: 1 MiB | dcap client |
| Directories listed by `rhizoid ls -r` | 256 deep, none twice in a path | command |

Every number is far above what ROOT writes. Meeting one gives `LimitExceeded` (or
`Malformed` where the structure is impossible).

## Counts

A file that says "two billion elements follow" costs nothing to write. Before a count
is used, it is compared with what could be there: the remaining bytes divided by the
smallest size of an element; the offsets of a basket with its length; the pages listed
with the elements claimed. What cannot be checked in advance (a collection whose
members are in other branches) is checked as soon as the first member is read, before
any object is made.

## Deep recursion

Objects nest deeper than a small thread's stack holds. Past 64 KiB of the
stack of the thread a recursion starts on, it goes on on a scoped thread of
16 MiB, named `rhizoid-deep`, and on another past 12 MiB of that one. If no
thread can be started (the process is out of threads or memory), it goes
on where it is, and a stack too small for it overflows. A reader's own
`Decoders` may run on such a thread, so they should keep no state in
thread-locals.

## Cycles

Structures can point to themselves: a class that is its own base, a directory whose
child is itself, a field that is its own parent, a branch listed inside itself. Each
is followed only to the depth in the table, or only once. An object referring to one
that contains it is a reference, which is not followed; copying it for a typed model
is refused.

## What was found

All of these were real, in this code, and each has a test:

| Found by | What | Fixed in |
|---|---|---|
| fuzzing | RNTuple offsets, indices and ranges that overflow 64 bits | 1.2.0 |
| review | unlimited recursion on deep RNTuple schemas and types | 1.2.1 |
| fuzzing | key lists of any claimed size; xz and Zstandard blocks longer than declared | 1.2.2 |
| fuzzing | an overflow in the xz decoder, on a crafted footer (another decoder since) | 1.2.2 |
| fuzzing | opening a file of thousands of tiny gaps asynchronously took seconds per kilobyte | 1.2.2 |
| review | references expanding without bound | 1.2.2 |
| review | a tail of gap markers, recovered a kept step for each: 3.6 GB for a 32 MB file | 1.3.0 |
| fuzzing (`nested`) | a nested collection's long type name, parsed for every element | 1.2.3 |
| review | split objects, with names and bases many times over | 1.2.3 |
| review | objects and fields that expand when decoded: long class names, packed or repeated pages | 1.2.2 |
| review | a class that is its own base, in a split collection | 1.2.2 |
| review | a split collection of a claimed, huge size | 1.2.2 |
| review | `rhizoid ls -r` on a directory inside itself | 1.2.2 |
| review | a tree of 15 KB that claims 2^40 clusters, one range made for each | 1.5.0 |
| review | an update over records past the end a damaged header gives, or of a file damaged where nothing is read | 1.5.0 |
| proptest | a tree whose list of branches refers to a branch that contains it, built round and round until the stack overflowed | Unreleased |
| review | a tree's branches 64 deep, which took more than 512 KiB of stack to build in a debug build | Unreleased |
| fuzzing (`streamer_infos`, `edited_files`) | a pointed-to object whose byte count ended inside its own class tag, kept as its bytes, ending before it started | Unreleased |

Not of hostile files, but as bad, data lost without an error:

| Found by | What | Fixed in |
|---|---|---|
| review | two layouts of a class at one version; a second version of one in a tree | 1.6.0 |
| review | removing a cycle of a tree, extended in the same update, freed the baskets they share | 1.6.0 |
| review | a writer, after a cluster it could not write, still finished | 1.6.0 |
| review | what was written into a directory that was removed, and what two writers wrote to one tree | 1.6.0 |
| fuzzing (`edited_files`) | an update that adds to a damaged list of class descriptions | 1.6.0 |

The pattern is instructive: fuzzers are excellent at single structures and weak at
building a *chain* of consistent ones, which is what recursion needs. Since then, every
recursive function has been reviewed for its bound, and a fuzz target builds such chains
on purpose.

## Checksums

LZ4 blocks, RNTuple envelopes and RNTuple pages have checksums, and they are verified.
Fuzz builds skip them (`--cfg fuzzing`), or the fuzzer would never get past them to the
decoders. Otherwise the format has none: zlib streams carry an Adler-32, which is
verified, and damage in a Zstandard or uncompressed basket can go unseen.
