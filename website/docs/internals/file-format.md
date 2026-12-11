---
sidebar_position: 2
---

# The file format

A ROOT file is a header and then a sequence of **records**, one after the other, to
the end. Everything is big-endian except inside RNTuples.

```text
offset 0    ┌──────────────────────────────┐
            │ header: "root", version,     │
            │ fBEGIN, fEND, fSeekFree,     │
            │ fSeekInfo, compression, UUID │
fBEGIN=100  ├──────────────────────────────┤
            │ record: the root directory   │
            ├──────────────────────────────┤
            │ record: an object            │
            ├──────────────────────────────┤
            │ record: a basket             │
            ├──────────────────────────────┤
            │ …                            │
            ├──────────────────────────────┤
            │ record: StreamerInfo         │
            ├──────────────────────────────┤
            │ record: key list             │
            ├──────────────────────────────┤
            │ record: free list            │
fEND        └──────────────────────────────┘
```

## Header

The first bytes are `root`, then a version. Versions from 1,000,000 up mean that
offsets in the header are 64-bit. rhizoid writes 62600 (ROOT 6.26), the oldest
release its files are tested with, and the large form where ROOT does.

## Records and keys

Every record starts with a **key**:

| Field | Meaning |
|---|---|
| `Nbytes` | length of the record, key included; **negative** for free space |
| `Version` | above 1000: 64-bit offsets follow |
| `ObjLen` | length of the data once decompressed |
| `Datime` | when, packed in 32 bits from 1995 |
| `KeyLen` | length of this key |
| `Cycle` | version of the name |
| `SeekKey` | this record's own offset |
| `SeekPdir` | the directory it belongs to |
| class, name, title | strings, each with a length byte (255: a 4-byte length) |

Data is compressed if `Nbytes - KeyLen < ObjLen`, which is why a compressed form is
kept only if it is strictly smaller.

The records of a file tile it exactly. That makes three things possible:

- **`check`** walks from `fBEGIN` by `Nbytes` and must land on `fEND`.
- **Recovery** rebuilds the key list of an unclosed file by walking it, keeping the
  records whose parent is the root directory, but for bookkeeping: the last
  `StreamerInfo` record is where the class descriptions are, as in
  `TFile::Recover`, not a key.
- **Free space** is either a record with a negative length or an entry of the free
  list without a marker (which uproot leaves). The walker understands both.

## Directories

A directory record holds dates, the offset of its **key list** and a UUID. The key
list is a record whose data is the number of keys and a copy of each key's header.
An empty directory written by ROOT has no key list at all.
The cycles of a name are listed together, the newest first: ROOT's `Get("h")`
reads the first key of the name in the list, and `TDirectoryFile::AppendKey` puts
each new cycle before the older ones. rhizoid writes key lists in that order, and
reads the highest cycle whatever the order; of two keys of one name and cycle, the
first listed, as ROOT does.

Opening a file reads the header, the root directory's record and its key list: two
or three small reads. Subdirectories are read when something asks for them.

## Compressed blocks

Compressed data is a sequence of blocks of at most 16,777,215 bytes:

```text
┌────┬────┬──────────┬──────────┬──────────────┐
│ ZL │ 08 │ c: 3 bytes│ u: 3 bytes│ c bytes      │
└────┴────┴──────────┴──────────┴──────────────┘
 tag  method  compressed  original
```

| Tag | Codec | Notes |
|---|---|---|
| `ZL` | zlib | |
| `XZ` | LZMA, as an `.xz` stream | CRC32 check |
| `L4` | LZ4 block | preceded by an xxHash64 of the block |
| `ZS` | Zstandard frame | level L written as the library's level 2 × L, as ROOT asks for it |
| `CS` | raw deflate | ROOT's old algorithm |

Sizes are little-endian, the only such numbers outside RNTuples. A block that gives
more bytes than its header says is refused, not truncated.

## Class descriptions

One record, at `fSeekInfo`, holds the list of `TStreamerInfo` objects: for each
class and version in the file, its members. Files of Geant4's g4tools list them in a
`TList` of version 4, with an option after each entry. See [objects](objects.md).

## Large files

Past 2,000,000,000 bytes a key uses 64-bit offsets, so does the header once the end
is past it, and a directory record switches to its large form in place (small ones
are padded so that they can). Baskets and RNTuple blobs always use the large form.
