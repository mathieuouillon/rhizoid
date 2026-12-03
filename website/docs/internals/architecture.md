---
sidebar_position: 1
---

# Architecture

rhizoid is a workspace of five crates. All the work is in `rhizoid-io`.

```mermaid
flowchart TB
    CLI[rhizoid-cli<br/>the command] --> IO
    OS[rhizoid-object-store<br/>S3, GCS, Azure] --> IO
    IO[rhizoid-io<br/>the library] --> SRC
    IO --> DER[rhizoid-derive<br/>macros]
    OS --> SRC[rhizoid-source<br/>byte-source traits]
```

`rhizoid-source` is small and changes rarely, so that a crate providing a source
need not follow the releases of the whole library.

## Layers

```mermaid
flowchart TB
    subgraph api [What you call]
        direction LR
        FILE[File, Directory] --- TREE[Tree] --- NT[RNTuple] --- SCOPE[create, update]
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
        READAT[ReadAt, WriteAt] --- ADAPT[Coalesce, ReadCache] --- REMOTE[HTTP, XRootD]
    end
    api --> decode --> core --> io
    decode --> COMP
```

| Module | Holds |
|---|---|
| `core` | header, keys, directories, free list, dates, the record walker, cursors over bytes |
| `compress` | ROOT's compressed blocks and every codec |
| `streamer` | class descriptions, the object decoder and encoder, dynamic objects, decoders of hand-written streamers (`custom`, `known`) |
| `objects` | data models: histograms, profiles, graphs, strings |
| `tree` | trees: branches, baskets, readers, writers, split objects, and (`stored`) the tree objects of files |
| `ntuple` | RNTuples: envelopes, pages, fields, reader, writer |
| `columnar` | what both give: columns and column types |
| `element` | what a Rust type is in a file: its field type, the builder of its column, how it reads back |
| `class` | class descriptions made of field types |
| `write` | creating and updating files |
| `io` | sources and adapters, HTTP, XRootD |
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
member, the column, the key, the file, each once.

**Handles are cheap.** `File`, `Tree` and `RNTuple` are reference-counted, and
reads take `&self`. There is no global state: no current directory, no registry,
no thread pool of ours.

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
