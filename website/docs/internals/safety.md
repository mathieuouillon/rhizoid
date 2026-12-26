---
sidebar_position: 8
---

# Safety

For any input bytes: no panic, no abort, no unbounded loop, no allocation that the
file's size does not justify.

## Layers of defence

1. **The language.** `unsafe_code = "forbid"` in the workspace's lints, which every
   crate takes. A bug can give a wrong
   answer or an error, not memory corruption. Of the codecs, zlib-rs (zlib) and
   structured-zstd (Zstandard) use `unsafe` inside, both ways: [the
   price of speed](#the-zstandard-decoder), below.
   graviola, the cryptography of TLS, is assembly called through `unsafe` Rust; it
   is built for x86_64 and aarch64 only, and not called before the processor is
   checked.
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

## The Zstandard decoder

A file's bytes go to structured-zstd, whose decoder has hundreds of `unsafe` blocks:
copies whose bounds it checks by hand. A mistake there could corrupt memory, which no
lint of rhizoid's can prevent. It was chosen for its speed: on baskets of a CMS file it
decodes about four times as fast as ruzstd, the decoder used before, which has a few
dozen such blocks, and at about 0.85 times the C library's speed ([numbers](../benchmarks/results.mdx)).
What stands against a mistake:

- its version is pinned, and its SIMD kernels are not built;
- the `zstd_frames` fuzz target gives it damaged frames every night, under
  AddressSanitizer, and compares what it reads with what ruzstd reads; `decompress`
  and `open_file` reach it too;
- the tests do the same with damaged frames of every level, and read what rhizoid
  compresses with both decoders.

A program that must not take that risk with files it does not trust should read them in
a process of its own.

## Limits

| What | Limit | Where |
|---|---|---|
| A decompressed object | 1 GiB, or 64 MiB with `ReadLimits::untrusted()`; settable | `ReadLimits` |
| Nested objects and collections | 256 deep (64 on `wasm32`); past 256 KiB of the caller's stack, `LimitExceeded`; with `deep_threads`, past 64 KiB of it, recursion continues on a thread of 16 MiB of its own (`rhizoid-deep`), and again past 12 MiB of that one | object decoder, encoder, merging trees |
| A type's name | 4096 `<`, `>` and `,`, not counting those nested deeper than collections may be | object decoder, encoder |
| Threads started to read one object, with `deep_threads` | 131 072, or 4096 with `ReadLimits::untrusted()`; settable (writes have none) | `ReadLimits` |
| What an object decodes to | 64 MiB, plus 64 bytes for each byte of it | object decoder |
| Bytes read again, where objects read past their byte counts and go back to where the counts say they end (ROOT goes back with no bound) | 64 KiB, plus 4 for each byte of the key's, entry's or element's buffer (`LimitExceeded`) | object decoder |
| Copies of objects referred to, for typed models (`expanded`) | 64 MiB, plus 64 bytes for each byte of the value | `expanded` |
| Baskets unpacked at once to read a batch | an object's limit together, whatever the threads; and beside each, the one that counts its entries | tree reader |
| Baskets a reader keeps from one batch to the next | one for each branch, two while a batch goes from one to the next; an object's limit together | tree reader |
| What one read decodes to | 8 times the object limit, plus 64 bytes for each byte of the file | objects, branches, fields, split objects |
| The dictionary of an xz stream | 64 MiB, the largest preset's | `compress` |
| A compressed block | its declared size, for every codec | `compress` |
| The window of a zstd frame | not allocated, whatever the frame claims: a frame is decoded into its block's room, with less than 2 MiB beside it. A claim past 2 GiB (1 GiB on 32-bit systems) is an error | `compress` |
| Irregularities recorded | 256 | diagnostics |
| A class name after a tag | 4096 bytes | object decoder |
| RNTuple fields | 256 deep | schema |
| RNTuple types (nested templates) | 64 deep | schema |
| Bases of a class, when assembling split objects | 64 deep, 4096 parts | split reader |
| Branches of a tree | 64 deep (deeper is `LimitExceeded`), each built once (a list that refers to a branch already built, or to one that contains it, is `Malformed`); built as objects are (above) | tree reader |
| Objects of a split collection | as many as its members have values | split reader |
| Records of an RNTuple without members | counted as values | RNTuple reader |
| Room reserved for a column | 16 × the stored bytes (it grows if needed) | tree reader |
| Fetch-and-decode rounds of an async read | 4096 | async |
| Key headers probed by the walker | 64 KiB | `check`, recovery |
| A free gap | at least its 4-byte marker; gaps that touch are one step | `check`, recovery |
| A read whose size the file gives | the file's length, checked before the source is asked | every record |
| XRootD control answers | 256 KiB; waits: 10, of 60 s at most | XRootD client |
| dcap answers | door lines: 4096 bytes, 64 while one answer is awaited; pool replies: 128 KiB; data blocks: what is left of the request; `gsidcap://` token lines: 1 MiB | dcap client |
| X.509, for GSI logins | chains: 8 authorities; a proxy file: 16 certificates, 4 MiB; files tried for one authority's hash: 16; a revocation list: 256 MiB; RSA keys of the server's chain: 2048 bits or more | `io/x509.rs` |
| A GSI server's Diffie-Hellman group | 2048 to 8192 bits; from 512 over TLS | XRootD client |
| A bearer token file | 64 KiB | `XrootdOptions::from_env` |
| Directories listed by `rhizoid ls -r` | 256 deep, none twice in a path | command |

Each limit is above what the files of the test corpus need, but the 64 levels of
nesting on `wasm32` (ROOT writes 65 in `root_deep_lists.root`). Meeting one gives `LimitExceeded` (or
`Malformed` where the structure is impossible).

## Counts

A file that says "two billion elements follow" costs nothing to write. Before a count
is used, it is compared with what could be there: the remaining bytes divided by the
smallest size of an element; the offsets of a basket with its length; the pages listed
with the elements claimed. What cannot be checked in advance (a collection whose
members are in other branches) is checked as soon as the first member is read, before
any object is made.

## Deep recursion

Objects nest deeper than a small thread's stack holds. The decoder, the
encoder, the walks that build a tree's branches and those that merge and
compact trees recurse, and no thread is started unless the caller asks for
it, with the `deep_threads` option of the operation:
`ReadOptions::deep_threads` for reads (and for `merge` and `compact`,
through the `ReadOptions` they are given), `WriteOptions::deep_threads`
for writes, and `UpdateOptions::deep_threads` for the reads and writes of
an update. The error names the option of the operation the caller called:
`MergeOptions::read(ReadOptions::new().deep_threads(true))` for a merge,
`UpdateOptions::deep_threads(true)` for an update.

- **Off** (the default), a recursion goes 256 KiB below where it starts on
  the stack of the caller's thread, and one level more. Past that, it stops
  with `LimitExceeded`: "objects nest deeper than rhizoid reads on the
  caller's thread (256 KiB of its stack): set
  `ReadOptions::deep_threads(true)` to read them on threads of 16 MiB of
  rhizoid's own", with the class and the key it was in. A thread
  of 512 KiB holds that, with its caller: Rust's threads have 2 MiB, a main
  thread 1 MiB on Windows and 8 MiB elsewhere. A thread of less should ask
  for threads. A tree's branches and leaves take 70 KiB of it in a debug
  build, and a small geometry 136 KiB (8 KiB and 27 KiB in a release
  build); 64 KiB, where threads start when asked for, would refuse plain
  trees in a debug build. Set the option to read deeply nested objects
  (geometries): whether a file fits without it can depend on the build.
  For untrusted files, leave it off unless such objects must be read: a
  file nested too deep then fails with an error and starts no thread.
- **On**, past 64 KiB of the caller's stack, a recursion continues on a
  scoped thread of 16 MiB, named `rhizoid-deep`, and on another past
  12 MiB of that one. A thread is started for each step that crosses that
  depth (each value of a collection there starts one), and each ends
  before the operation returns. If no thread can be started (the process
  is out of threads or memory), it continues where it is, tries again at
  each step deeper, and a stack too small for it overflows; only threads
  started count against the limit below. A reader's own `Decoders` may
  run on such a thread, so they should keep no state in thread-locals.

With the `rayon` feature, a batch's columns may be read on the threads of the pool the
call runs in: the stack measured is then that of the pool's thread, and a pool made
with a `stack_size` under 512 KiB should ask for threads too. A thread that reads one
column of several unpacks its baskets itself, and is never given another column to
read inside it.

A thread is started for a step, not for a depth: each value of a
collection at the depth where threads start starts one, and ends it. A
file has as many values as its bytes allow: 14 bytes of the fuzz target
`nested` made 60 000 such values, 120 000 threads, 6.3 s under
AddressSanitizer (Apple M4 Pro, 2026-12-11), and natively each takes about
20 µs. So reading one object starts at most
`ReadLimits::max_deep_threads` threads, including those its threads start:
131 072 by default, 4096 with `ReadLimits::untrusted()`; at 0, a read that
would continue on a thread fails. Past that, the read stops with
`LimitExceeded`: "reading this object would start more than 4096
`rhizoid-deep` threads, one for each value of a collection nested past
where they start: set `ReadLimits::max_deep_threads` higher to read it".
A merge and a compaction read under the limits of the `ReadOptions` they
are given, an update under the default ones. What is written, and the
walks of merges and compactions over what was read, have no limit: what
they handle is in memory already, the caller's or read under the limit.

The limit is for one object (one tree's branches are one). A basket or a
page of many small objects, each nested to where threads start, may start
up to the limit for each of them: such a read is slower per byte than
others, about 20 µs a thread. An application that reads untrusted files
should leave `deep_threads` off unless it must read deeply nested objects:
a file nested too deep then fails with an error and starts no thread.

A debug build, whose frames are larger, starts many more threads: one for
each branch of some trees. The most in scikit-hep-testdata, in a debug
build, is 20 540, for an ATLAS `MetaData` tree (12 757 for another
experiment's `Event` tree, 6465 for a Delphes tree); in a release build,
no tree starts one. Geometries nest deeper than trees, and start threads in
both builds: nEXO's 56 in a debug build and 12 in a release build,
`EDepSim`'s 119 and 223 (Apple M4 Pro, 2026-12-11). `EDepSim`'s starts
more in a release build: its smaller frames cross 64 KiB further down,
where the lists of nodes are longer. The default limit is 6 times the
most that was measured; the corpus tests read those geometries under a
limit of 1024.

On `wasm32`, which has no threads, objects nest at most 64 deep, which its
stack holds, and the option does nothing. `expanded` and
`ObjectIndex::expand` walk values iteratively, and need neither, and so does
the renumbering of `with_canonical_ids`; the copy it starts from is a
`clone`, which recurses.

What a recursion has taken is measured by the address of a local. Under
AddressSanitizer with `detect_stack_use_after_return` (its default on
Linux), locals live on a "fake stack" on the heap, whose addresses do not
measure the depth. A real stack never shows a step more than 64 KiB above
the one around it, nor two steps of one step more than 64 KiB apart: once
a thread shows either, it counts steps instead. With threads, each is taken
as 2 KiB: it continues on a thread of its own after 32 steps, and after 6144
on that one. Without threads, each is taken as 8 KiB, about what a step of
the decoder takes in a debug build (9 KiB), so that the count stops where
the stack would: after 32 steps. A step far below the one around it is
measured, as a frame may be large; but without threads, a step more than
256 KiB below it is taken as proof too, as the fake stack keeps frames of
each size in a region of its own, a region away from the others, and no
frame of rhizoid's is that large.

That proof shows at one read or another, by where the sanitizer puts the locals: before
it, objects nested deep read, and after it, the same ones are refused. So the nightly
fuzzes with `ASAN_OPTIONS=detect_stack_use_after_return=0`, on a stack as programs have
it, and so should a fuzzer run by hand on Linux. rhizoid has no unsafe code of its own;
what the option would find, a local of a dependency used after its function returned,
is not looked for. The other checks of AddressSanitizer are.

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
| proptest | a tree whose list of branches refers to a branch that contains it, built round and round until the stack overflowed | 1.7.0 |
| review | a tree's branches 64 deep, which took more than 512 KiB of stack to build in a debug build | 1.7.0 |
| fuzzing (`streamer_infos`, `edited_files`) | a pointed-to object whose byte count ended inside its own class tag, kept as its bytes, ending before it started | 1.7.0 |
| review | `rhizoid-object-store`'s `from_url` on an environment variable whose name or value is not Unicode: `std::env::vars` panics on it | 1.7.0 |
| review | a panic inside a codec, another crate's, ended the program; it is caught and returned as an error | 1.7.0 |
| fuzzing (`nested`) | under AddressSanitizer, 60 000 values of a collection each decoded on a thread of its own, the sanitizer's fake stack taken for a deep recursion: 13 s for 11 bytes on the nightly's runner | 2.0.0 |
| fuzzing (`sources_agree`) | a tree whose branches each read past their byte count into the next: each level read twice, 60 ms for each read of a file of 97 KB whose objects' buffer is 15 KB, seconds under the fuzzer | 2.0.0 |
| fuzzing (`nested`) | a member's type that nests thousands deep, its name read again at each level, for every object: 25 s for 22 KB of objects and a name of 48 KB | Unreleased |
| review | a class described twice at one version, with a type that nests thousands deep: comparing the two overflowed the stack | Unreleased |
| review | a class described many times at one version, each description compared with every other: 4.5 s to read one object with 100 of them | Unreleased |
| review | objects of many layouts of a class, read from a file that describes it many times, then written: each layout compared with every other, for every other, 11 s for 2000 of them | Unreleased |
| review | a type nested 250 deep, parsed or compared by recursion, up to 180 KB of the stack beyond what a read may take | Unreleased |
| review | a type's name of millions of brackets or commas, parsed into about a hundred times its size | Unreleased |
| review | a collection nested thousands deep, by its type and its value, overflowed the stack when written | Unreleased |
| fuzzing (`update_ops`) | on Linux, a signal that interrupts the copy of a `copy_on_write` update failed the update (the file was left as it was) | Unreleased |
| review | objects read by decoders, each behind a pointer of the one around it, whose stack was not counted: 250 deep overflowed a thread of 512 KiB | Unreleased |
| review | many objects whose decoders read pointers, each going through all the objects read before it | Unreleased |

Not of hostile files, but as bad, data lost without an error:

| Found by | What | Fixed in |
|---|---|---|
| review | two layouts of a class at one version; a second version of one in a tree | 1.6.0 |
| review | removing a cycle of a tree, extended in the same update, freed the baskets they share | 1.6.0 |
| review | a writer, after a cluster it could not write, still finished | 1.6.0 |
| review | what was written into a directory that was removed, and what two writers wrote to one tree | 1.6.0 |
| fuzzing (`edited_files`) | an update that adds to a damaged list of class descriptions | 1.6.0 |
| review | what an object decoded to kept a copy of every object behind a pointer, counted in the budget again at each level, so that geometries were refused | 1.7.0 |
| review | the decoder of an `RNTuple` streamer field kept one element's objects for the next: a tag of one could name an object of another | 1.7.0 |
| review | the entries of whole objects in a tree written with one map of classes for all, and tags counted from the entry: a class or object named twice was named wrong | 1.7.0 |
| review | a typed object whose own member has the name of a member of its base, written with the base's member set to its value and its own missing | 1.7.0 |
| review | objects of the second layout of a class described twice at one version, read with the first description | 1.7.0 |
| review | a typed model's field whose member is in a base class, read as zero or empty | 1.7.0 |
| review | a null array counted by a member that is not 0, read as empty | 1.7.0 |
| review | the tags of a tree entry that ROOT moved, counted from where it is, not from where it was written | 1.7.0 |
| review | files rhizoid wrote listed a name's oldest cycle first, which ROOT then read | 1.7.0 |
| review | removing a tree freed the baskets it shared with a tree of another name or directory, or in a list, and, for a branch with baskets in another file, bytes of this file at their places | Unreleased |
| review | removing one cycle of a directory freed what is in another; removing or writing into a directory, what a second key on its record uses | Unreleased |
| the ROOT I/O reference (`docs/`) | an update kept only the first key of an `RNTuple` blob in several, and could write over the others; extending an `RNTuple` dropped its attribute sets | 1.7.0 |

Fuzzers find faults in single structures, and seldom build a *chain* of consistent
ones, which is what recursion needs. So every recursive function is reviewed for its
bound, and a fuzz target (`nested`) builds such chains on purpose.

## Checksums

LZ4 blocks, RNTuple envelopes and RNTuple pages have checksums, and they are verified.
Fuzz builds skip them (`--cfg fuzzing`), or the fuzzer would never get past them to the
decoders. Otherwise the format has none: zlib streams carry an Adler-32, which is
verified (but in an RNTuple page whose XXH3 was checked, where it is not computed
again), and damage in a Zstandard or uncompressed basket can go unseen.
