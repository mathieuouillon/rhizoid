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

Often, not always. To open files, read one branch and write small events, on one thread
(an AMD Ryzen 5 2600, 29 November 2026), ROOT took 2.6 to 36 times as long as rhizoid, and
uproot 1.3 to 30 times, except to write LZ4 trees, where uproot took 0.9 times as long: see
the [benchmarks](../benchmarks/results.mdx). To read many branches compressed with LZMA, as
in CMS's NanoAOD, [ROOT is faster](../benchmarks/results.mdx#wide-files). ROOT's
`RDataFrame` on many threads was not measured.

### My branch says `Unsupported`.

The message says why. `rhizoid tree file.root:tree` shows each branch, with its class. If
ROOT reads it, it is a bug worth reporting, ideally with a small file. A class of your own
with a hand-written `Streamer` needs a
[decoder](../guides/dynamic-objects.md#classes-with-hand-written-streamers).

### Why does `column::<f32>` fail on a double?

Conversions that lose something hide mistakes. Read the branch's own type, or a wider one
(`f32` as `f64`, `i32` as `i64`), and convert.

### My class "has two layouts".

A struct was written under a class name and a version that the file has with other members.
If its members changed, give it another `version`; if it is another class, another `class`
name: [one layout a version](../guides/user-classes.md#one-layout-a-version).

### My class "has … as a member of its own".

The struct has, as its own field, a member that the file or ROOT has in a base of the
class (`fName` in `TNamed`, `fUniqueID` in `TObject`, …). Make the base a field marked
`#[root(base)]` (`Named` for `TNamed`, `Object` for `TObject`) in place of its members:
[reading other versions](../guides/user-classes.md#reading-other-versions).

### My class "has the base …" whose member the file has "as its own".

The file has the class with the members of that base as its own, and the struct has the
base as a `#[root(base)]` field. Write the base's members as fields of the struct's own,
as the file does, or write it to another file or under another `class` name:
[reading other versions](../guides/user-classes.md#reading-other-versions).

### ROOT reads an older version of my class wrong, without its dictionary.

ROOT 6.42 does so for its own files too: without the dictionary, it reads an older
version's members at the places of the older layout, in an object laid out as the newest
version, so any member after one added, removed or changed (or after a base added,
removed or changed) is read from the wrong place. Load
the class's dictionary (of either version) when reading in ROOT:
[reading other versions](../guides/user-classes.md#reading-other-versions).

### My class "is ROOT's, laid out otherwise here".

The struct names a class of ROOT's at a version ROOT describes, with other members. Lay
it out as ROOT does (its bases as `#[root(base)]` fields), or give it another `class`
name.

### A name "is being written".

A writer has it until `finish`: [one writer a name](../guides/updating-files.md#one-writer-a-name).

### "the writer of … was dropped before `finish`"

A tree's or an `RNTuple`'s writer went out of scope without its `finish`, often through
an early `?`. It wrote nothing more, so the file's `finish` fails rather than complete
a file without it: a new file is left not closed (or, with `replace_on_finish`,
removed), an update is not committed. Call
`finish` on every writer: [several trees at once](../guides/writing-trees.md#several-trees-at-once).

### "TLS cannot be used on this computer".

rhizoid's TLS (graviola) runs on x86_64 and aarch64 processors that have the
instructions it needs, which some lack: Intel's older than the Core of 2014, some
Pentium, Celeron and Atom, AMD's older than 2017, the Raspberry Pi 4's. There, `https://`, `roots://` and
`gsidcap://` are refused, and the rest is read:
[compatibility](compatibility.md#remote). Read the file over `http://`, `root://` or `dcap://`, or
copy it to a machine that has them.

### Where is `RDataFrame`?

Out of scope, as histogramming is: rhizoid reads and writes. Read
[batches](../guides/selections-and-batches.md), and compute
with the library you like.

### Can I fill histograms?

Not with this crate: [histograms are data here](../guides/histograms.md). The
[cookbook](../cookbook/histogram-from-a-tree.md) has a filler in thirty lines.

### How do I read a `TChain`?

With a [chain](../guides/reading-trees.md#chains): `Chain::glob("run*.root", "Events", ReadOptions::new())`.

### How do I read many entries that are far apart?

Build an [`EntrySelection`](../guides/selections-and-batches.md) from their numbers. Baskets
without any of them are skipped.

### Is the file locked while I read it?

Reading takes no lock. A program that updates the file with `FileWriter::update` can commit while you read: you keep
seeing the file as it was when you opened it, because nothing it refers to is written over
by that update. A *later* update may reuse space that the first one freed, so reopen a file
you watch.

### Can two threads write to one file?

Writers of one `FileWriter` can be used from several threads, since they take turns on a
lock inside. Two processes cannot: the second `FileWriter::update` fails.

### How much memory does reading use?

The output, plus the compressed bytes of the branch, plus one decompressed basket. Read in
[batches](../guides/selections-and-batches.md#several-columns-the-reader) to bound it.

### And writing?

About one cluster per open tree (30 MB by default), or RNTuple (64 MiB). Both are
[options](../guides/writing-trees.md#clusters-and-baskets).

### What is the name?

ROOT, and a rhizoid is the thread-like root of a moss: small, and without the rest of the
plant.
