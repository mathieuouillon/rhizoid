---
sidebar_position: 3
---

# Compatibility

## ROOT versions

| | Reads files of | Writes files for |
|---|---|---|
| Objects, histograms | ROOT 5 and 6 (tested from 5.23) | ROOT 6.26 and later |
| Trees | ROOT 5 and 6 | ROOT 6.26 and later |
| RNTuples | format 1.x: ROOT 6.34 and later | ROOT 6.34 and later |
| `TH1L`, `TH2L`, `TH3L` | 6.32 and later | 6.32 and later |

Earlier RNTuple versions (0.x, from experimental releases of ROOT) are refused.

## Reading

| | Status |
|---|---|
| Any class with a description | yes |
| Classes with hand-written streamers | ROOT's common ones; others kept as opaque bytes |
| `TTree`: flat, split, unsplit, leaf lists | yes |
| A leaf list counted by another branch | no (`Unsupported`) |
| `TChain`, friends | no: open the files |
| `TTree` indices, aliases, user info | read as objects, not used |
| RNTuple: every column type and encoding, schema extensions, projections | yes |
| RNTuple: classes stored by a ROOT streamer | no (`Unsupported`) |
| RNTuple: one member inside a collection | no: read the collection |
| `TProcessID` references (`TRef`) | read as data, not followed |

## Writing

| | Status |
|---|---|
| Histograms, profiles, graphs, strings | yes |
| `TF1` | only one that was read |
| Dynamic objects | any class with a known description |
| Classes derived with `RootObject` | yes, alone and split in trees |
| Trees: numbers, fixed and variable arrays, strings | yes |
| Trees: nested collections, maps | no |
| RNTuples: numbers, arrays, vectors, strings | yes |
| RNTuples: records, nested collections, variants | no |
| Updates: objects, directories, trees, RNTuples | yes |
| Deleting, defragmenting | no |

## Compression

| Codec | Read | Written |
|---|---|---|
| zlib (`ZL`) | yes | yes |
| LZMA (`XZ`) | yes | yes |
| LZ4 (`L4`) | yes | yes |
| Zstandard (`ZS`) | yes | yes |
| ROOT's old algorithm (`CS`) | yes | yes |

## Remote

| | Status |
|---|---|
| HTTP, HTTPS | yes |
| XRootD, anonymous or `unix` | yes |
| XRootD with GSI, Kerberos, tokens, TLS | no |
| S3, GCS, Azure | with `rhizoid-object-store` |
| WebDAV writing, XRootD writing | no |
