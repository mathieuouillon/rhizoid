---
sidebar_position: 1
---

# Architecture

rhizoid is a workspace of five crates. All the work is in `rhizoid-io`.

```mermaid
flowchart TB
    CLI[rhizoid-cli<br/>the command] --> IO
    OS[rhizoid-object-store<br/>S3, GCS, Azure, HTTP] --> IO
    IO[rhizoid-io<br/>the library] --> SRC
    IO --> DER[rhizoid-derive<br/>macros]
    OS --> SRC[rhizoid-source<br/>byte-source traits]
```

`rhizoid-source` is small and changes rarely, so that a crate providing a source
need not follow the releases of the whole library.

No crate builds C code, with any feature. TLS (`https://`, `roots://`,
`gsidcap://`) is rustls with graviola's cryptography, Rust and formally verified
assembly that rustc builds; GSI logins and the object stores' signatures are
RustCrypto's. `rhizoid-object-store` sends its requests with `rhizoid-io`'s HTTP
client. CI's `supply-chain` job fails if aws-lc-rs, ring or OpenSSL is among the
dependencies.

## Layers

```mermaid
flowchart TB
    subgraph api [What you call]
        direction LR
        FILE[File, Directory] --- TREE[Tree] --- NT[RNTuple] --- SCOPE[FileWriter]
    end
    subgraph decode [Decoding and encoding]
        direction LR
        STREAMER[streamer<br/>objects] --- BASKET[baskets] --- PAGES[pages, envelopes]
    end
    subgraph core [File structures]
        direction LR
        HDR[header] --- KEY[keys] --- DIR[directories] --- WALK[record walker]
    end
    COMP[compress]
    subgraph io [Bytes]
        direction LR
        READAT[ReadAt, WriteAt] --- ADAPT[Coalesce, ReadCache] --- REMOTE[HTTP, XRootD, dcap]
    end
    api --> decode --> core --> io
    decode --> COMP
```

| Module | Holds |
|---|---|
| `core` | header, keys, directories, free list, dates, the record walker, cursors over bytes |
| `compress` | ROOT's compressed blocks and every codec |
| `streamer` | class descriptions, the object decoder and encoder, dynamic objects, references between objects (`refs`), the larger stack of deep recursion (`stack`), decoders of hand-written streamers (`custom`, `known`) |
| `objects` | data models: histograms, profiles, graphs, strings, functions (`TF1`s from a formula or sampled points) |
| `tree` | trees: branches, baskets, writers, split objects, the table of references (`ref_table`), and (`stored`) the tree objects of files |
| `read` | what trees, `RNTuple`s and chains share: selections, readers, batches, rows |
| `ntuple` | RNTuples: envelopes, pages, fields, reader, writer |
| `columnar` | what both give: columns and column types |
| `element` | what a Rust type is in a file: its field type, the builder of its column, how it reads back |
| `class` | class descriptions made of field types |
| `write` | creating and updating files, `compact`, `merge` |
| `references` | the objects a `TRef` or a tree's table of references names |
| `other_files` | where the files a tree names (of baskets, of friends) may be read from |
| `io` | sources and adapters, HTTP, XRootD (TLS, GSI, signed requests), dcap, the grid's X.509, TLS |
| `asynchronous` | async handles over the same decoders |

## Rules

**Decoders do no I/O.** A decoder takes bytes and gives values. What must be read
is decided before, by a layer that knows offsets. This is what lets one decoder
serve a local disk, a web server and an async runtime, and what makes every
decoder a fuzz target.

**No indexing.** All reading goes through a cursor, `RBuffer`, whose every method
checks bounds and returns a `Result`. Slices from files are accessed with `get`.
Clippy denies `unwrap`, `panic!` and unchecked casts across the workspace, and
`unsafe` is forbidden.

**A count from a file is a claim.** Nothing is allocated on the strength of one:
it is checked against the bytes that would have to hold that many items, or
against a limit.

**An error says what, then where.** Its kind follows from its cause, through one constructor
a kind. Each layer adds what it knows as context, on the way up: the byte, the class, the
member, the column, the key, the file, each once. An `io::Error` from a source keeps
its kind through `File` (`NotFound`, `PermissionDenied`, `Unsupported`,
`InvalidInput`); a codec's failure while writing is `Compress`.

**Handles are reference-counted.** `File`, `Tree` and `RNTuple` are cloned without
copying, and reads take `&self`. `rhizoid-io` has no global state: no current directory, no
registry, no thread pool of its own (with `rayon`, work goes to the pool the call
runs in), and it reads no environment variable unless called for it
(`XrootdOptions::from_env`, `DcapOptions::from_env`). The
[`rhizoid-deep` threads](safety.md#deep-recursion) of deep recursion start only when
an option asks for them (`ReadOptions::deep_threads`). Some threads are started
without being asked for, and their documentation says so: a reader thread
for each XRootD connection (`rhizoid-xrootd`) and one for each async XRootD open,
and scoped threads for `HttpPool`'s parallel reads. The runtime of two threads that
`rhizoid-object-store`'s sync API runs on is started by the caller
(`Runtime::start`).

**Options are seen only when they are set.** A call that opens or makes a file
(`File::open`, `Chain::glob`, `FileWriter::create`, `merge`) takes no options. When
something is set, the options make the call: `ReadOptions::new().limits(l).open(path)`.
The work is in the options' method, and the short form calls it with `new()`, so the
two cannot differ. `update_xrootd` still takes its `XrootdOptions`: they say how to
reach the server, not how to update the file. What is made inside an open file, and a source or a sink made by
hand, takes its options as the last argument.

**No work in `Drop`.** Work that can fail is a call that returns a `Result`:
`finish`, `abort`, `WriteAt::close`. `Drop` releases what a value holds (memory, a
lock, a connection) and writes none of the user's data. Over XRootD, dropping a file
sends no `kXR_close`: the connection ends, and the server closes the file with it;
the one thing sent is TLS's `close_notify`, which ends a TLS connection. A
writer dropped before `finish` writes nothing more; the file's `finish` then fails,
naming it. An update dropped uncommitted is not undone: only `abort` undoes one (see
[updates](updates.md#an-update-that-fails)).

**ROOT's names stay in strings.** On-disk names (`"TH1D"`, `"fNbins"`) are data.
Rust identifiers follow Rust.

## The life of a read

`tree.column::<f32>("x")?.read(0..1000)?`:

1. `column` finds the branch, and checks once that its interpretation is a plain
   `f32`.
2. `read` resolves the selection against the number of entries, giving sorted,
   disjoint runs.
3. The baskets that overlap a run are found in the table the tree object holds.
4. Their byte ranges are fetched with **one** `read_ranges` call.
5. Each basket is decompressed, its entries located, and the selected ones decoded
   straight into the output column. The compressed bytes and the decompressed
   basket are released before the next one.
6. The column becomes a `Vec<f32>`, without a copy.
