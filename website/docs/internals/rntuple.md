---
sidebar_position: 5
---

# RNTuple

An RNTuple lives in ordinary ROOT records, but past its **anchor** the format is its
own, little-endian, with its own framing and checksums.

```mermaid
flowchart LR
    A["Anchor<br/>(a key in the directory)"] --> H["Header envelope<br/>fields, columns"]
    A --> FO["Footer envelope<br/>cluster groups"]
    FO --> PL["Page list envelopes<br/>where every page is"]
    PL --> P1[Page] & P2[Page] & P3[Page]
```

- An **envelope** has a type, a length and an XXH3 checksum of its bytes.
- Inside are **frames**: records or lists that carry their size, so that a reader
  skips what it does not know and reads files of later minor versions.
- Pages are in records of class `RBlob`, several to a record, each followed by its
  own XXH3.

## Schema

The header lists **fields**, as a flat list in which each names its parent, and
**columns**, each belonging to a field. rhizoid turns this into a model once per open:

| Field role | Example | Columns |
|---|---|---|
| leaf | `float` | one |
| collection | `std::vector<float>` | an index column; a child field for the items |
| record | a class, a pair, a tuple | none; a child per member |
| variant | `std::variant<…>` | a switch column; a child per alternative |
| streamer | a class streamed whole | an index and a byte column |
| repeated | `std::array<T, N>` | those of its child, N times as long |
| atomic | `std::atomic<T>` | those of its one child |
| bitset | `std::bitset<N>` | a bit column, N bits an entry |
| pointer | `std::unique_ptr<T>` | a collection of none or one item |

Nesting is limited to 256 levels; a deeper schema is refused when it is opened.

Columns may have several *representations* (the writer changed its encoding between
clusters), may be *deferred* (a field added after some clusters were written reads as
zero before), and fields may be *projected* (views of other fields). The footer may
extend the schema. All of these are read, and so are the files ROOT 6.42 merges from
parts whose collections took other representations (feature flag 0, format 1.1).

A page or an envelope larger than a key (ROOT's `MaxKeySize`, 1 GiB by default) is
stored in several keys, the first naming the others at its end.

## Format versions

The anchor gives the format's version, epoch.major.minor.patch. Only the epoch says
whether a reader can read the file: rhizoid reads epoch 1 and refuses others. A feature
an older reader cannot read sets a **feature flag** in the header and footer, and a
flag rhizoid does not know is refused, as the specification asks. Minor versions add
what an older reader may skip: frames carry their size, and what follows the fields
rhizoid knows is skipped. What each version since 1.0.0.1 (ROOT 6.36.00) adds, the first
ROOT release of that version, and what rhizoid does with it:

| Version | ROOT | What it adds | rhizoid |
|---|---|---|---|
| 1.0.0.2 | later 6.36 patches (6.36.14) | nothing on disk: how ROOT's typedefs are named in types (`Double32_t` a `double` with the alias) | type names are not needed to read |
| 1.0.1.0 | 6.38.00 | attribute sets, linked from the footer; "plain" for role 0, a leaf or a wrapper (an enum, an atomic) | read and written ([below](#attribute-sets)) |
| 1.0.1.1 | later 6.38 patches (6.38.06) | the typedefs of 1.0.0.2 | as 1.0.0.2 |
| 1.0.1.2 | in 6.40.00, as 1.0.2.0 | subfields of the header's fields in the schema extension; no deferred column under a collection or a variant | extension fields join their parents wherever these are |
| 1.0.2.0 | 6.40.00 | field flag 0x08: a collection stored from a struct of arrays (SoA), on disk a `std::vector` of its record type, named for the SoA class | read as that vector; the flag changes nothing on disk |
| 1.1.0.0 | in 6.42.00, as 1.1.0.2 | feature flag 0: deferred columns inside collections, which `hadd` writes when a collection's items change representation | read |
| 1.1.0.1 | in 6.42.00, as 1.1.0.2 | no cluster, and no cluster group, of nothing | none is written; those of older files are read, and `merge` and an update that adds entries leave out the empty groups they find |
| 1.1.0.2 | 6.42.00 | no array or bitset of no item | none is written; one in an older file is refused, naming it, rather than read as its item |

ROOT before 6.42 stores an array of no item without the repetitive flag: only the name of its
type (`std::array<T,0>`, `std::bitset<0>`) tells it from a wrapper of its item. ROOT 6.42
refuses to read one too.

rhizoid writes 1.1.0.2, and needs no feature flag for what it writes; `compact` copies an
`RNTuple` as it is, with the version, the flags and the cluster groups it has.

## Attribute sets

From format 1.0.1, an `RNTuple` may have **attribute sets**: each an `RNTuple` of its
own, whose entries give values to ranges of the main one's entries. Its fields are
`_rangeStart` and `_rangeLen`, then `_userData`, a record of the set's fields. Its
anchor is a key of the directory that no key list names; the main `RNTuple`'s footer
links to it. ROOT 6.42 marks them experimental, and its writing API a prototype.

rhizoid reads them (`RNTuple::attribute_sets`), and writes them as ROOT 6.42 writes
them: the set's header when it is made, its clusters, page list, footer and anchor by
the main `RNTuple`'s `finish`, before that one's footer. `compact` and `copy_from`
copy sets as they are. `merge` makes one set of each name, as `hadd` does: its entries
in the order of the files, each `_rangeStart` moved by the entries of the files before
its own. A set whose fields and columns are the same in every file is copied page by
page, its `_rangeStart` pages written again; otherwise it is read and written again,
with the fields of all, and an entry whose file's set lacks a field takes the field's
default (a missing field of a class or a `std::variant`, whose default only C++ knows,
is refused). Which sets are written again is known before anything is written, from the
anchors, headers and footers of every file.

## Collections

An index column holds, for each element, the **end** of its items, counted from the
start of the cluster. To read entries `a..b` of `vector<float>`:

1. read the index of `a - 1 .. b`, page by page, and check that it never goes
   backwards;
2. the items wanted are a range of the item column: read those pages;
3. offsets become those of the column returned.

With several levels this repeats. Offsets are decoded and checked a page at a time, and
converted in one pass.

## Pages between reads

A read takes the pages that hold its entries. One that is wanted whole becomes the column;
of several, the column is sized once. A batch that ends inside a page would decode it
again for the next, so a reader keeps the last page of each column that the next batch
needs, decoded: the one it ends in, or the one with the offset before the next entry.
Only readers do: a `read` keeps nothing, nor does an async one, which fetches what it
needs before it decodes. With `rayon`, compressed pages are decompressed and decoded
on its pool, a few per thread at a time.

What was kept is found again by the whole description of the page, its length included.
ROOT stores equal pages of a cluster **once**, and pages of 64 and of 61 bits that are all
zero are equal: their place in the file says nothing of which is meant, and a page found
again by its place alone would give the values of the wrong page.

## Page encodings

| Encoding | What it does | Used for |
|---|---|---|
| plain | little-endian values | |
| split | all first bytes, then all second bytes, … | most numbers |
| zigzag + split | small negative numbers become small positive ones | signed integers |
| delta + split | differences, restarted on every page | index columns |
| bit | eight booleans to a byte | `bool` |
| half | IEEE 16-bit floats | `Real16` |
| truncated | a float's top bits | `Real32Trunc` |
| quantized | integers over a range | `Real32Quant` |

The last three are written too, for `float` fields that ask for them
(`RNTupleOptions::float_precision`), as ROOT's `SetHalfPrecision`, `SetTruncated` and
`SetQuantized` write them.

## Writing

The header envelope is written first, then clusters as rows arrive: each column's
elements are cut into pages, encoded, compressed (in parallel with `rayon`) and
written as one `RBlob` per cluster, or as several when the cluster is larger than a
key holds (`RNTupleOptions::max_key_size`, 1 GiB by default); a page or an envelope
larger than a key is in several keys, the first naming the others at its end, as ROOT
writes it. The page list, footer and anchor come at the end.
The anchor is what makes it visible, so an interrupted writer leaves no RNTuple rather
than a broken one.

A writer dropped before `finish` writes nothing more: no anchor, so no `RNTuple`, and
the file's `finish` fails, naming it.

Continuing an RNTuple in an update writes new cluster groups and a new footer, and a
new anchor over the same header. The update keeps every key of a blob written in
several, and the anchors of the `RNTuple`'s attribute sets; it refuses to extend an
`RNTuple` that has attribute sets.

`merge` keeps the first file's schema extension, and the entries of a file before its
fields were added read as zeros and empty. A blob in several keys is read whole and
written again: by `compact` in as many keys, by `merge` in keys of 1 GiB, as `hadd`
writes them.
