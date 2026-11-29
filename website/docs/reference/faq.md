---
sidebar_position: 4
---

# Questions

### Does it need ROOT?

No, neither to build nor to run. ROOT is used only by tests.

### Why not bind to ROOT's C++?

Because ROOT is a large dependency to install, its reading is not safe on hostile files,
and its global state does not fit threads or async. Implementing the format again is more
work, and gives a library that builds anywhere Rust does, browsers included.

### Is it faster than ROOT?

On one thread, for reading whole columns, yes: see the [benchmarks](../benchmarks/results.mdx).
ROOT's `RDataFrame` with many threads is another matter, and uproot's kernels win some cases,
which are shown too.

### My branch says `Unsupported`.

The message says why. `rhizoid tree file.root:tree` shows each branch, with its class. If
ROOT reads it, it is a bug worth reporting, ideally with a small file.

### Why does `branch::<f64>` fail on a float?

Conversions hide mistakes (a counter read as a float, a precision that was not there). Read
`f32` and convert.

### Can I fill histograms?

Not with this crate: [histograms are data here](../guides/histograms.md). The
[cookbook](../cookbook/histogram-from-a-tree.md) has a filler in thirty lines.

### How do I read a `TChain`?

[Loop over the files](../cookbook/many-files.md).

### How do I read many entries that are far apart?

Build an [`EntrySelection`](../guides/selections-and-batches.md) from their numbers. Baskets
without any of them are skipped.

### Is the file locked while I read it?

Reading takes no lock. A writer that uses `update` can commit while you read: you keep
seeing the file as it was when you opened it, because nothing it refers to is written over
by that update. A *later* update may reuse space that the first one freed, so reopen a file
you watch.

### Can two threads write to one file?

Writers can be used from several places in one closure, since they take turns on a lock
inside. Two processes cannot: the second `update` fails.

### How much memory does reading use?

The output, plus the compressed bytes of the branch, plus one decompressed basket. Read in
[batches](../guides/selections-and-batches.md#several-columns-the-reader) to bound it.

### And writing?

About one cluster per open tree (30 MB by default), or RNTuple (64 MiB). Both are
[options](../guides/writing-trees.md#clusters-and-baskets).

### What is the name?

ROOT, and a rhizoid is the thread-like root of a moss: small, and without the rest of the
plant.
