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
| Collections of classes streamed member-wise (ROOT's default), pairs, maps | yes |
| Strings and collections in split collections | yes |
| STL collections under a key (`WriteObject`) | yes: `file.get::<Vec<f32>>("v")` |
| A leaf list counted by another branch | yes, when the counted array is the last leaf |
| `TChain` | yes: `tree::Chain`, and `ntuple::RNTupleChain` |
| Friends | named (`Tree::friends`); read both trees |
| `TTree` aliases, index | read (`Tree::aliases`, `Tree::index`); formulas are not evaluated |
| `TTree` user info | read as objects, not used |
| RNTuple: every column type and encoding, schema extensions, projections | yes |
| RNTuple: classes stored by a ROOT streamer | yes, as objects |
| RNTuple: a field inside collections | yes, as lists |
| RNTuple: a field inside a variant | no: read the variant |
| `TProcessID` references (`TRef`) | read as data, not followed |

## Writing

| | Status |
|---|---|
| Histograms, profiles, graphs, strings | yes |
| `TF1` | only one that was read |
| Dynamic objects | any class with a known description |
| Structs that derive `Root` | yes, alone, split in trees and as records of RNTuples |
| Trees: numbers, fixed and variable arrays, strings | yes |
| Trees and RNTuples from columns typed at run time, and from Arrow | yes |
| Trees: `std::vector<std::vector<T>>` of numbers | yes, as a collection kept whole |
| Trees: `std::vector<std::string>`, and vectors of them | yes, as a collection kept whole |
| Trees: vectors of classes, with strings, collections and objects in them | yes, split; whole if a member is an array behind a pointer |
| Trees: `std::map`, `std::pair`, vectors of pairs | yes, split |
| Trees: `std::set`, vectors of maps, sets and vectors of classes | yes, as a collection kept whole |
| Trees: `std::optional`, `std::tuple`, `std::variant`, vectors of arrays | no |
| Trees: branches added to one that is there | yes |
| RNTuples: numbers, arrays, vectors, strings | yes |
| RNTuples: `std::vector<std::vector<T>>` of numbers | yes |
| RNTuples: records of user classes, and vectors of them | yes |
| RNTuples: `std::variant` | yes: an enum that derives `Root` |
| RNTuples: `std::optional`, `std::map`, `std::set` (and unordered), `std::pair`, `std::tuple`, vectors of strings, of arrays and of these, to any depth | yes |
| RNTuples: `std::atomic`, `std::bitset`, `std::unique_ptr` | no |
| Updates: objects, directories, trees, RNTuples | yes |
| Removing objects, trees, RNTuples, directories | yes: their space is reused |
| Compacting a file (no free space left) | yes: `compact`, into a new file |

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
| XRootD over TLS (`roots://`), bearer tokens (`ztn`) | with the `xrootd-tls` feature |
| XRootD with GSI, Kerberos | no |
| S3, GCS, Azure | with `rhizoid-object-store` |
| Writing to S3, GCS, Azure | new files, with `rhizoid-object-store` |
| Writing over XRootD | new files: `io::XrootdSink` |
| Writing over HTTP(S), WebDAV | new files, with one `PUT`: `io::HttpSink` |
| Updating a remote file in place | no |
