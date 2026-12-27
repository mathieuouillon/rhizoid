# The ROOT file format: a language-agnostic specification for readers and writers

**Status:** descriptive specification of CERN ROOT's on-disk format as implemented by ROOT 6.42.00, with the
version history needed to read files from older releases. It is not an official CERN document. Its job is to
let someone implement a reader or writer in any language without reading ROOT's C++.

**How it is grounded.** Every rule cites one of three kinds of evidence:
- **[src]**: ROOT source at git tag `v6-42-00` (`github.com/root-project/root/blob/v6-42-00/<path>`), unless
  another tag is named.
- **[spec]**: the official RNTuple specification, `tree/ntuple/doc/BinaryFormatSpecification.md` at the same
  tag (version 1.1.0.2).
- **[obs]**: observed in files written by ROOT 6.42.00, and confirmed in both directions: bytes decoded
  according to this document equal ROOT's own reading of them, and bytes encoded according to this document
  are read by ROOT 6.42.00 with no warning and with the intended values.

Anything not backed this way is marked **⚠ UNVERIFIED**. Rules marked [src] alone are taken from the source
code and were not observed in a written file.

Companion documents:
- [Part 1, I/O reference](root-io-reference.md): what can be stored, the APIs, and the version timeline.
- [Part 2, internals](root-io-internals.md): tuning, concurrency, merging, and measurements.

**Requirement keywords.** "MUST", "SHOULD" and "MAY" are used as in RFC 2119. They state what an implementation
needs in order to interoperate with ROOT. ROOT itself is lenient in places, and ROOT's actual behaviour is
always described alongside.

---

## Contents

0. [Model and conformance levels](#0-model-and-conformance-levels)
1. [Primitive encodings](#1-primitive-encodings)
2. [The container: header, keys, directories, free space](#2-the-container)
3. [Compression framing](#3-compression-framing)
4. [Object serialization (`TBufferFile` rules)](#4-object-serialization)
5. [Self-description: the StreamerInfo record](#5-self-description-the-streamerinfo-record)
6. [StreamerInfo-driven decoding and encoding](#6-streamerinfo-driven-decoding-and-encoding)
7. [TTree](#7-ttree)
8. [RNTuple](#8-rntuple)
9. [Reader algorithm, end to end](#9-reader-algorithm-end-to-end)
10. [Writer algorithm, end to end](#10-writer-algorithm-end-to-end)
11. [Compatibility, versioning and robustness](#11-compatibility-versioning-and-robustness)
12. [Conformance criteria](#12-conformance-criteria)
13. [Unspecified and partially specified areas](#13-unspecified-and-partially-specified-areas)
14. [General object reader and writer](#14-general-object-reader-and-writer)

[Appendix A. The object catalogue: what a reader and a writer must handle](#appendix-a-the-object-catalogue-what-a-reader-and-a-writer-must-handle)

---

## 0. Model and conformance levels

A `.root` file is a **random-access container of records ("keys")**. Each key stores one serialized object or
an opaque blob. Directories are objects whose payload is a list of key headers. Three special records hold the
file's bookkeeping:
- the **StreamerInfo** record, which describes the layout of every class written;
- the top-level **keys list**;
- the **free-segments** list.

Two columnar formats sit on top of the container:
- **TTree**: its metadata is an ordinary serialized object; its data sits in `TBasket` keys.
- **RNTuple**: its metadata is an anchor object; its data sits in unindexed `RBlob` keys with their own
  little-endian sub-format.

Implementations SHOULD declare which levels they support. Each level includes the ones it builds on.

| Level | Reader capability | Writer capability |
|---|---|---|
| **C0 container** | Parse the header, walk records, list keys and directories, locate and decompress a key payload (§2, §3). | Produce a valid header, `TFile` key, directory records, keys lists, free list and an (empty) StreamerInfo record (§10). |
| **C1 core objects** | Decode the bootstrap classes by hand: `TObject`, `TNamed`, `TString`, `TList`, `TObjArray`, `TObjString`, and the `TStreamerInfo`/`TStreamerElement` family (§4, §5). | Encode the same, including byte counts and class tags. |
| **C2 generic objects** | Decode any class by interpreting the file's `TStreamerInfo`, including bases, basic types, arrays, `//[n]` arrays, `Double32_t`/`Float16_t`, strings, object pointers and STL collections (§6). | Emit a `TStreamerInfo` for every class written and serialize object-wise (§6, §10). |
| **C3 TTree** | Decode `TTree`/`TBranch`/`TLeaf` (via C2), locate baskets, and decode fixed-size and variable-size entries (§7). | Write baskets, branch bookkeeping arrays and the `TTree` object. |
| **C4 RNTuple** | Anchor, envelopes, pages and encodings (§8, [spec]). | Same, with an anchor in a ROOT file. |

---

## 1. Primitive encodings

| Name | Encoding | Source |
|---|---|---|
| Integers in the container and in classic serialization | **Big-endian** two's complement: 1, 2, 4 or 8 bytes. | `Bytes.h` `tobuf`/`frombuf` [src] |
| Floating point | IEEE-754 binary32 or binary64, **big-endian**. | `Bytes.h` [src] |
| `bool` | 1 byte, 0 or 1. | TTree leaf type `O`, `TStreamerInfo` `kBool = 18` [src] |
| **TString** | A 1-byte length *n*. If *n* = 255, a 4-byte big-endian length follows. Then *n* bytes with no terminator. ROOT treats the bytes as opaque; text is effectively UTF-8 or Latin-1, at the writer's choice. | `TBufferFile::WriteTString` [src; obs] |
| **C string** (class names in class tags) | Bytes followed by a single `0x00`. | `TBufferFile::WriteString`, `TClass::Store` [src] |
| **TDatime** | 32-bit unsigned: `(year−1995)<<26 \| month<<22 \| day<<17 \| hour<<12 \| minute<<6 \| second`, in local time. | `TDatime.h` [src] |
| **TUUID** (as stored in headers and directories) | A 2-byte version (1), then 16 bytes. | `TFile::WriteHeader`, `TDirectoryFile::FillBuffer` [src]; parsed and checked against `TFile::GetUUID()` [obs] |
| **RNTuple payload** | **Little-endian** (spec §Basic Types). Only the RNTuple *anchor* (a classic object) is big-endian. | [spec] |

---

## 2. The container

### 2.1 File header (offset 0)

All offsets below are 0-based. Part 1 §1.1 gives the same table 1-based, as `TFile.cxx` does.

| Offset (small) | Offset (large) | Size (small/large) | Field | Rule |
|---|---|---|---|---|
| 0 | 0 | 4 | magic | MUST be `72 6F 6F 74` ("root"). |
| 4 | 4 | 4 | `fVersion` | The writer's ROOT version as an integer (6.42.00 → 64200). **+1 000 000 means the large layout.** |
| 8 | 8 | 4 | `fBEGIN` | Offset of the first record. ROOT always writes **100**. |
| 12 | 12 | 4 / 8 | `fEND` | First byte after the last record, which is the file size for a properly closed file. |
| 16 | 20 | 4 / 8 | `fSeekFree` | Offset of the free-segments record. |
| 20 | 28 | 4 | `fNbytesFree` | Size of that record. |
| 24 | 32 | 4 | `nfree` | Number of free segments. |
| 28 | 36 | 4 | `fNbytesName` | Size of the top `TFile` key header **plus** its `TNamed` part (§2.4). |
| 32 | 40 | 1 | `fUnits` | Bytes per file pointer: 4 (small) or 8 (large). |
| 33 | 41 | 4 | `fCompress` | Default compression setting, `algorithm*100 + level` (§3). |
| 37 | 45 | 4 / 8 | `fSeekInfo` | Offset of the StreamerInfo record. |
| 41 | 53 | 4 | `fNbytesInfo` | Size of the StreamerInfo record. |
| 45 | 57 | 18 | `fUUID` | A 2-byte version, then 16 bytes. |
| … up to 99 | | | padding | Zero. Bytes 96–99 are reserved and MUST be 0 (MIME rule in `TFile.cxx`). |

**Choosing the layout.** ROOT writes the large layout when `fEND > 2 000 000 000` (`kStartBigFile`). It then
adds 1 000 000 to the version and sets `fUnits = 8` (`TFile::WriteHeader`). A reader MUST select the layout
from `fVersion >= 1 000 000`, never from `fUnits` alone. A writer MAY always use the large layout; ROOT reads
either (`TFile::Init`). [src; [obs] with a synthetic large header]

**Two kinds of writer.**
- `TFile` fills the UUID from a real UUID, or with zeros under `?reproducible` `[6.20+]`.
- RNTuple's standalone container writer (`RNTupleWriter::Recreate`, in `RMiniFile.cxx`) writes an all-zero
  UUID with version 0, sets `fCompress` to the RNTuple compression (505), and uses large-form keys throughout.
  Observed (6.42) [obs].
- Readers MUST NOT depend on the UUID.

### 2.2 Records and keys

Everything from `fBEGIN` to `fEND` is a sequence of **records**. A record starts with a signed 32-bit
`Nbytes`:
- **`Nbytes > 0`**: a key of `Nbytes` bytes.
- **`Nbytes < 0`**: a **gap** of `−Nbytes` free bytes, left by a deleted key (ROOT overwrites the first 4
  bytes of the freed record). Readers walking linearly MUST skip it. [src `TFile.cxx` "GAPSIZE"; [obs] after
  `Purge()`]
- **`Nbytes == 0`** is invalid; treat it as corruption.

**Key header (`TKey`).** All fields are big-endian.

| Offset | Size | Field | Rule |
|---|---|---|---|
| 0 | 4 | `Nbytes` | Total record size: header plus stored payload. |
| 4 | 2 | `Version` | `TKey::Class_Version()` = **4**; **+1000 means the seek fields below are 8 bytes**. |
| 6 | 4 | `ObjLen` | Uncompressed payload length. |
| 10 | 4 | `Datime` | TDatime. |
| 14 | 2 | `KeyLen` | Header length; the payload starts at record offset `KeyLen`. |
| 16 | 2 | `Cycle` | Cycle number, ≥ 1 for user objects. Baskets use 0 (observed). |
| 18 | 4 or 8 | `SeekKey` | Offset of this record. Readers SHOULD verify it equals the record's own offset. |
| 22 / 26 | 4 or 8 | `SeekPdir` | Offset of the owning directory's record. |
| then | TString ×3 | `ClassName`, `Name`, `Title` | |
| `KeyLen` | `Nbytes − KeyLen` | payload | Compressed if `Nbytes − KeyLen < ObjLen` (§3), else raw. |

Writer rules ROOT applies, which readers MUST therefore accept:
- `TKey` adds 1000 to the version when **the file's end** (`fEND`) is past `kStartBigFile` at the moment the key
  is created, or when the key carries a process-ID offset (merging), **wherever the key is placed** (`TKey.cxx`).
  Because ROOT reuses free segments, a key in the 1000+ form can sit below 2 GB: observed at offset 30 049 029
  in a 2.2 GB file [src; obs].
- **`TBasket` adds 1000 unconditionally** (`TBasket::TBasket`, `fVersion += 1000`), so basket keys always use
  8-byte seeks, even in small files. [src; obs]
- Every key written by RNTuple's standalone writer is in the 1000+ form. [obs]
- A subdirectory key is written with class name **`TDirectory`**, although the in-memory class is
  `TDirectoryFile`. `TKey::Streamer` maps it back. [src; obs]
- **Rule:** decide the seek width per key from that key's version.

**The `TBasket` extension.** For `ClassName == "TBasket"` the key header is followed, **inside `KeyLen`**, by
the basket header (§7.3).

### 2.3 Cycles

Several keys MAY share a name with different cycles. "Get by name" MUST return the highest cycle, and
`name;N` selects cycle N. `Write(kOverwrite)` deletes the old key, and `Purge()` keeps only the highest cycle;
both leave gaps. [obs]

### 2.4 The top directory (the `TFile` record at `fBEGIN`)

The first record is a key with `ClassName = "TFile"`, `Name` = the file name and `Title` = the file title. Its
payload is:
- a `TNamed`-like pair: `TString name`, `TString title` (no version or byte count);
- then the **directory record**, which starts at `fBEGIN + fNbytesName` (`TFile::Init`).

**Directory record.** Written by `TDirectoryFile::FillBuffer`. Readers MUST locate it via `fNbytesName`, not
by assuming it follows the key header directly.

| Size | Field | Rule |
|---|---|---|
| 2 | `Version` | `TDirectoryFile::Class_Version()` = 5; **+1000 means 8-byte seeks**. |
| 4 | `fDatimeC` | Creation time. |
| 4 | `fDatimeM` | Modification time. |
| 4 | `fNbytesKeys` | Size of the keys-list record. |
| 4 | `fNbytesName` | As in the header. |
| 4 or 8 | `fSeekDir` | Offset of this directory's own key: 100 for the top. |
| 4 or 8 | `fSeekParent` | 0 for the top. |
| 4 or 8 | `fSeekKeys` | Offset of the keys-list record. |
| 18 | UUID | |
| 12 | padding | Small form only: three `Int32` zeros (files written by ROOT ≥ 4.00). |

**Subdirectories.** Each is its own key (class `TDirectory`) whose payload is the same directory record. Its
keys list is found through its own `fSeekKeys`, and each key in it has `SeekPdir` = the subdirectory's record
offset. [obs]

### 2.5 Keys-list record

At `fSeekKeys` there is a key whose `ClassName` is `"TFile"` for the top directory or `"TDirectory"` otherwise.
Its payload is `Int32 nkeys`, then `nkeys` complete **key headers** (as in §2.2, without payloads)
(`TDirectoryFile::WriteKeys`). [obs]

Reading rules [src `TDirectoryFile::ReadKeys`, `TKey::ReadKeyBuffer`]:
- **The keys list is never compressed.** ROOT reads `fNbytesKeys` bytes (from the directory record) at
  `fSeekKeys`, parses the key header, and reads `nkeys` and the entries directly. A reader MUST NOT apply §3 to
  it. Its `Nbytes` MAY be inconsistent: a non-ROOT writer was observed writing `Nbytes` 58 for a 106-byte keys
  list, which ROOT reads without complaint [obs]. Use `fNbytesKeys`, or `KeyLen + ObjLen`.
- **Parse each entry field by field; do not skip by its `KeyLen`.** ROOT 5 wrote, in keys lists, the class name
  `TDirectoryFile` with a `KeyLen` computed for `TDirectory`, 4 bytes too small [obs: ROOT 5.28]. The entry ends
  after its title string.
- To reach a subdirectory's record, read the key header **at its `SeekKey`** and use that header's `KeyLen`,
  not the keys-list copy.

Notes:
- `TBasket` and `RBlob` keys are never listed. Readers find them through `TBranch` and the RNTuple metadata.
- `TFile::Map()` relabels three records by offset: `KeysList`, `StreamerInfo` and `FreeSegments`. Those are
  not the on-disk class names (§2.6, §5.1).

### 2.6 Free-segments record

At `fSeekFree` there is a key (class `"TFile"`) whose payload is a sequence of `TFree` entries
(`TFree::FillBuffer`):
- `Int16 version`: 1, or 1001 when `last > kStartBigFile`;
- `first` and `last`: 4 bytes each, or 8 bytes in the 1001 form.

A properly closed `TFile` has as its last entry `[fEND, 2000000000]`: the file starts with one free segment up
to `kStartBigFile` and allocates from it. Observed `[(1, 7941, 2000000000)]` with `fEND = 7941` [obs].
Readers MAY ignore this record; writers that append (UPDATE mode) MUST maintain it.

**Free space is reused.** ROOT places a new key in the first free segment large enough for it (gaps left by
deleted keys and by replaced cycles, such as a tree's auto-saved headers), not necessarily at the end. In a
2.2 GB file, two objects written after the whole tree were placed at offset 30 049 029 [obs]. Readers MUST NOT
assume that keys are in creation order or that later cycles have higher offsets.

### 2.7 Opening, recovery and validation

`TFile::Init` behaviour that readers SHOULD mirror:
1. Check the magic; read the header with the layout chosen by `fVersion`.
2. Reject `fBEGIN < 0` or `fBEGIN > fEND`.
3. If `fSeekKeys > fBEGIN` and `fEND ≤ file size`, read the keys list normally.
4. Otherwise the file was not closed: **recovery**. Walk the records from `fBEGIN`, rebuild the keys list from
   every key that is not a basket, blob or special record, and set `kRecovered`. ROOT does this unless
   `TFile.Recover: no` is set.

Observed: a file whose writer crashed after `TTree::AutoSave("SaveSelf")` opens with no recovery. One that
crashed after a plain `AutoSave()` needs recovery, and the tree comes back at its last auto-save. [obs]

**Limits of the linear walk.** A walk is only as good as every record's `Nbytes`. Two kinds of real files break
it, and ROOT's own `TFile::Map` stops at the same place [obs]:
- RNTuple data written by ROOT 6.34 into a `TFile` (ATLAS PHYSLITE): page data follows an `RBlob` key that does
  not cover it, so the next "record" is page bytes;
- files from a non-ROOT writer with zero-filled gaps (`Nbytes == 0`).

A reader MUST therefore read objects through the keys lists, `TBranch` arrays and RNTuple locators, use the walk
only for recovery, and stop it at the first record whose header is implausible: `SeekKey` not equal to its
position, `KeyLen ≤ 0`, `KeyLen > Nbytes`, or a position past `fEND`.

---

## 3. Compression framing

A compressed payload (`Nbytes − KeyLen < ObjLen`) is a sequence of **blocks**, each with a 9-byte header
(`RZip.cxx`, `HDRSIZE 9`):

| Bytes | Field |
|---|---|
| 0–1 | Algorithm magic (table below). |
| 2 | Method or version byte. |
| 3–5 | Compressed size *c*, **little-endian** 24-bit. |
| 6–8 | Uncompressed size *u*, **little-endian** 24-bit. |
| 9 … 9+*c* | Compressed data. |

| Magic | Algorithm | Setting id (`algorithm*100+level`) | Payload |
|---|---|---|---|
| `Z L 08` | ZLIB | 1xx | Raw zlib stream (RFC 1950): 2-byte zlib header, Deflate data (RFC 1951), 4-byte Adler-32. Any conforming zlib inflater decodes it [obs]. |
| `C S 08` | ROOT's legacy Deflate ("old") | 3xx | A **raw deflate stream** (RFC 1951, no zlib header) produced by ROOT's own deflate implementation (`R__zipOld`). ROOT 6.42 still writes it for setting 301. [obs] |
| `X Z 00` | LZMA | 2xx | A complete **`.xz` container** with a CRC32 check (`lzma_easy_encoder(level, LZMA_CHECK_CRC32)`, `ZipLZMA.c`). [obs] |
| `L 4` *major* | LZ4 | 4xx | The third byte is the LZ4 library's **major version (1)**. Then an **8-byte XXH64 checksum** (canonical, big-endian, seed 0) of the LZ4 data, then one raw **LZ4 block** (not an LZ4 frame). The block header's compressed size *includes* the 8 checksum bytes (`ZipLZ4.cxx`: `kChecksumOffset = 9`, `kHeaderSize = 17`). Readers SHOULD verify the checksum. [obs] |
| `Z S 01` | ZSTD | 5xx | One **Zstandard frame** (`ZSTD_compressCCtx`, `ZipZSTD.cxx`). [obs] |

Rules:
- One block holds at most 2²⁴−1 uncompressed bytes. Larger objects are split into consecutive blocks.
  Readers MUST loop until `ObjLen` bytes are produced, and MUST check each block's *u*.
- Writers MUST store the payload **raw** (with `Nbytes − KeyLen == ObjLen`) when compression does not shrink
  it. ROOT does this (`TKey`/`TBasket::WriteBuffer` "nout >= fObjlen").
- Level 0 means no compression. The setting id's level digit is 1–9 (Part 1 §4.2).
- The same object decompresses to identical bytes under all five algorithms. In an LZ4 file, fewer records are
  compressed, because a small LZ4 block often does not shrink and is then stored raw. [obs]
- XXH64 and XXH3-64, used by LZ4 and RNTuple, are the xxHash algorithms of the same names (§3.2), with seed 0
  and the default XXH3 secret.
- `fCompress` in the header is only the file's default. Every key and basket is self-describing through its
  block magic, and different objects and branches in one file MAY use different algorithms.

### 3.1 The LZ4 block format

The data after the 8-byte XXH64 checksum in an `L4` block is one **LZ4 block** as defined by the LZ4 project's
"LZ4 Block Format Description" (`lz4/doc/lz4_Block_format.md`). It is restated here because ROOT uses the
block format, not the LZ4 frame format, and generic LZ4 tools default to frames.

A block is a sequence of **sequences**. Each sequence is:

| Part | Size | Content |
|---|---|---|
| Token | 1 byte | High 4 bits: literal length *L*. Low 4 bits: match length code *M*. |
| Literal length extension | 0 or more bytes | Present only if *L* = 15. Read bytes and add each to *L*; stop after the first byte that is not 255. |
| Literals | *L* bytes | Copied to the output as they are. |
| Offset | 2 bytes, **little-endian** | Distance back from the current output end to the match start, 1–65535. 0 is invalid. |
| Match length extension | 0 or more bytes | Present only if *M* = 15, with the same rule as the literal extension. |

The match length is *M* + 4 (after any extension). A match copies that many bytes from `output_end − offset`
onwards. **The source may overlap the bytes being produced** (offset < length): the copy MUST proceed byte by
byte, so that a short offset repeats a pattern.

**The last sequence holds only literals:** the block ends right after them, with no offset and no match. A
decoder detects this by reaching the end of the input after copying literals.

Decoder rules:
- The decoded size MUST equal the block header's *u* (§3); any other size is corruption.
- An offset that points before the start of the output, or a read past the end of the input, is corruption.
- The output of each block starts empty: ROOT's LZ4 blocks are independent and use no dictionary.

Encoder rules, which every block MUST satisfy so that any LZ4 decoder accepts it:
- The **last 5 bytes** of the input are always literals.
- The last match **starts at least 12 bytes** before the end of the input.
- An input of fewer than 13 bytes is therefore emitted as a single literal-only sequence.
- Any match search strategy is valid. ROOT uses `LZ4_compress_HC` from level 2 (from level 3 with an LZ4 library
  older than 1.10) and `LZ4_compress_default` below (`ZipLZ4.cxx`) [src], but a reader cannot tell the difference and a writer need not copy it.

The XXH64 checksum is computed over the LZ4 block bytes only (from byte 17 of the ROOT block to its end), with
seed 0, and stored **big-endian** (the xxHash canonical form) in bytes 9–16 [src `ZipLZ4.cxx`; obs].

### 3.2 xxHash: XXH64 and XXH3-64

ROOT uses two 64-bit hashes of the xxHash family (`xxhash.h`, version 0.8): XXH64 for LZ4 blocks and XXH3-64
for RNTuple. Both are used with **seed 0**, and XXH3-64 with its **default secret**. The algorithms are restated
here in full. All arithmetic is on unsigned 64-bit integers modulo 2⁶⁴ unless noted. `read32(p)` and
`read64(p)` read **little-endian** integers from the input at byte offset *p*. `rotl(x, r)` is a 64-bit left
rotation. `mul128_fold64(a, b)` takes the full 128-bit product of `a` and `b` and returns its low 64 bits XOR
its high 64 bits. [obs: both hashes agree with the reference `xxhsum` tool for every input-length branch below,
and with the checksums in ROOT-written files.]

**Constants.**

```
P32_1 = 0x9E3779B1           P32_2 = 0x85EBCA77           P32_3 = 0xC2B2AE3D
P64_1 = 0x9E3779B185EBCA87   P64_2 = 0xC2B2AE3D27D4EB4F   P64_3 = 0x165667B19E3779F9
P64_4 = 0x85EBCA77C2B2AE63   P64_5 = 0x27D4EB2F165667C5
PRIME_MX1 = 0x165667919E3779F9                            PRIME_MX2 = 0x9FB21C651E98DF25
```

**XXH64** of input `d` of length `n`:

```
round(acc, lane)   = rotl(acc + lane·P64_2, 31) · P64_1
merge(acc, v)      = (acc XOR round(0, v)) · P64_1 + P64_4
avalanche64(h)     : h ^= h >> 33; h ·= P64_2; h ^= h >> 29; h ·= P64_3; h ^= h >> 32; return h

i ← 0
if n ≥ 32:
    v1 ← P64_1 + P64_2;  v2 ← P64_2;  v3 ← 0;  v4 ← −P64_1            # seed 0
    while i + 32 ≤ n:
        v1 ← round(v1, read64(i)); v2 ← round(v2, read64(i+8))
        v3 ← round(v3, read64(i+16)); v4 ← round(v4, read64(i+24)); i ← i + 32
    h ← rotl(v1,1) + rotl(v2,7) + rotl(v3,12) + rotl(v4,18)
    h ← merge(h, v1); h ← merge(h, v2); h ← merge(h, v3); h ← merge(h, v4)
else:
    h ← P64_5
h ← h + n
while i + 8 ≤ n:  h ← rotl(h XOR round(0, read64(i)), 27) · P64_1 + P64_4;  i ← i + 8
if i + 4 ≤ n:     h ← rotl(h XOR (read32(i) · P64_1), 23) · P64_2 + P64_3;  i ← i + 4
while i < n:      h ← rotl(h XOR (d[i] · P64_5), 11) · P64_1;               i ← i + 1
return avalanche64(h)
```

**XXH3-64.** The default secret `S` is these 192 bytes:

```
b8 fe 6c 39 23 a4 4b be 7c 01 81 2c f7 21 ad 1c de d4 6d e9 83 90 97 db 72 40 a4 a4 b7 b3 67 1f
cb 79 e6 4e cc c0 e5 78 82 5a d0 7d cc ff 72 21 b8 08 46 74 f7 43 24 8e e0 35 90 e6 81 3a 26 4c
3c 28 52 bb 91 c3 00 cb 88 d0 65 8b 1b 53 2e a3 71 64 48 97 a2 0d f9 4e 38 19 ef 46 a9 de ac d8
a8 fa 76 3f e3 9c 34 3f f9 dc bb c7 c7 0b 4f 1d 8a 51 e0 4b cd b4 59 31 c8 9f 7e c9 d9 78 73 64
ea c5 ac 83 34 d3 eb c3 c5 81 a0 ff fa 13 63 eb 17 0d dd 51 b7 f0 da 49 d3 16 55 26 29 d4 68 9e
2b 16 be 58 7d 47 a1 fc 8f f8 b8 d1 7a d0 31 ce 45 cb 3a 8f 95 16 04 28 af d7 fb ca bb 4b 40 7e
```

`S32(k)` and `S64(k)` read a little-endian 32- or 64-bit integer from the secret at byte *k*.

```
avalanche3(h)  : h ^= h >> 37; h ·= PRIME_MX1; h ^= h >> 32; return h
rrmxmx(h, n)   : h ^= rotl(h,49) XOR rotl(h,24); h ·= PRIME_MX2; h ^= (h >> 35) + n;
                 h ·= PRIME_MX2; h ^= h >> 28; return h
mix16(p, k)    = mul128_fold64(read64(p) XOR S64(k), read64(p+8) XOR S64(k+8))
bswap64(x)     = x with its 8 bytes reversed

XXH3_64(d, n):
  if n = 0:       return avalanche64(S64(56) XOR S64(64))
  if n ≤ 3:       c ← (d[0] << 16) | (d[n>>1] << 24) | d[n−1] | (n << 8)       # 32-bit value
                  return avalanche64(c XOR (S32(0) XOR S32(4)))
  if n ≤ 8:       x ← read32(n−4) + (read32(0) << 32)
                  return rrmxmx(x XOR (S64(8) XOR S64(16)), n)
  if n ≤ 16:      lo ← read64(0)   XOR (S64(24) XOR S64(32))
                  hi ← read64(n−8) XOR (S64(40) XOR S64(48))
                  return avalanche3(n + bswap64(lo) + hi + mul128_fold64(lo, hi))
  if n ≤ 128:     acc ← n · P64_1
                  if n > 32:
                      if n > 64:
                          if n > 96: acc += mix16(48, 96)  + mix16(n−64, 112)
                          acc += mix16(32, 64) + mix16(n−48, 80)
                      acc += mix16(16, 32) + mix16(n−32, 48)
                  acc += mix16(0, 0) + mix16(n−16, 16)
                  return avalanche3(acc)
  if n ≤ 240:     acc ← n · P64_1
                  for i in 0..7:  acc += mix16(16·i, 16·i)
                  acc ← avalanche3(acc)
                  e ← mix16(n−16, 119)
                  for i in 8..⌊n/16⌋−1:  e += mix16(16·i, 16·(i−8) + 3)
                  return avalanche3(acc + e)
  # n > 240: eight accumulators over 64-byte stripes
  A ← [P32_3, P64_1, P64_2, P64_3, P64_4, P32_2, P64_5, P32_1]
  accumulate(p, k): for j in 0..7:
                        v ← read64(p + 8j);  key ← v XOR S64(k + 8j)
                        A[j XOR 1] += v
                        A[j] += (key AND 0xFFFFFFFF) · (key >> 32)
  scramble():       for j in 0..7:  A[j] ← ((A[j] XOR (A[j] >> 47)) XOR S64(128 + 8j)) · P32_1
  stripes_per_block ← 16;  block_len ← 1024                     # (192 − 64) / 8 stripes of 64 bytes
  nb ← ⌊(n − 1) / 1024⌋
  for b in 0..nb−1:  for s in 0..15: accumulate(1024·b + 64·s, 8·s);  scramble()
  ns ← ⌊((n − 1) − 1024·nb) / 64⌋
  for s in 0..ns−1:  accumulate(1024·nb + 64·s, 8·s)
  accumulate(n − 64, 121)                                     # last stripe, secret offset 192 − 64 − 7
  r ← n · P64_1
  for i in 0..3:  r += mul128_fold64(A[2i] XOR S64(11 + 16i), A[2i+1] XOR S64(19 + 16i))
  return avalanche3(r)
```

Byte order of the stored hashes: the XXH64 of an LZ4 block and the XXH3-64 of the RNTuple anchor (§8.1) are
stored **big-endian**; the XXH3-64 values of RNTuple envelopes and pages are stored **little-endian** (§8.2).

---

## 4. Object serialization

These are the `TBufferFile` rules that define the byte stream inside a key payload. Source:
`io/io/src/TBufferFile.cxx`, `TBufferIO.h` and the class `Streamer` methods [src]. Every rule below was
checked against ROOT's own decoding [obs].

### 4.1 The buffer and its coordinate system

The object is decoded from a buffer **B** = (the key's raw header bytes, `KeyLen` long) followed by (the
uncompressed payload). Decoding starts at position `KeyLen` (`TKey::ReadObj`). All positions used by
references (§4.3) are offsets **in B, measured from the start of the key**. [src; obs]

### 4.2 Version header with byte count

Most classes start with:

```
[ UInt32 count | 0x40000000 ]   optional "byte count": number of bytes that follow this 4-byte word
[ Int16  version ]
```

Reading rule (`ReadVersion`):
1. Read a 4-byte word *w*. If `w & 0x40000000` is set, the byte count is `w & ~0x40000000` and the object ends
   at `start + 4 + count`. Otherwise rewind 4 bytes: there is no byte count.
2. Read `Int16 version`.
3. If `version ≤ 0` and a byte count is present with `count ≥ 6`, a `UInt32` **class checksum** follows.
   Such classes have no `ClassDef` ("foreign"); writers emit version 0 plus the checksum
   (`WriteVersion`: `version<=1 && IsForeign()`). The version is then found by looking up the
   `TStreamerInfo` with that checksum.
4. After decoding the members, a reader SHOULD check that it is exactly at `start + 4 + count`. ROOT's
   `CheckByteCount` warns and **repositions** to the expected end. Readers SHOULD do the same: use the byte
   count to skip unknown or undecodable content.

Writers MUST emit the byte count for every class written through its `Streamer` or `TStreamerInfo`, except
`TObject`'s own header. They reserve 4 bytes, write the content, then back-patch
`(size_after − pos − 4) | 0x40000000` (`SetByteCount`). The maximum count is `0x3FFFFFFE`, and versions MUST
be ≤ `0x3FFF`.

`kStreamedMemberWise = 0x4000` (BIT 14) in a *collection's* version marks member-wise storage (§6.5).

### 4.3 Object pointers: null, new class, known class, back-reference

A pointer member, or a top-level object written with `WriteObjectAny`, is encoded as:

| First `UInt32` | Meaning | Followed by |
|---|---|---|
| `0` | Null pointer. | Nothing. |
| Has `0x40000000` and is not `0xFFFFFFFF` | Byte count of a new object. | A **class tag** `UInt32`, then the object. |
| Lacks `0x40000000`, and `& 0x80000000` is clear | **Back-reference to an object** already in this buffer: the value is that object's map offset. | Nothing. |

The **class tag** is either:
- **`0xFFFFFFFF` (`kNewClassTag`)** followed by the class name as a **C string**. The class is registered at
  map offset `tag_position + 2`, where `tag_position` is the position of the tag word.
- **`index | 0x80000000` (`kClassMask`)**: a class already introduced in this buffer, found at map offset
  `index`.

A class name MAY be introduced again with `kNewClassTag` although it was already registered in the same buffer.
ROOT never does this, but other writers do: a file whose StreamerInfo record repeats `0xFFFFFFFF` +
`"TStreamerInfo"` for every entry was observed [obs]. Readers MUST accept it and register the new position too.
A writer that wants byte-identical round trips MUST remember, per object, which form was used.

**References inside a byte count.** A back-reference MAY be written inside a byte count: `[0x40000004][tag]`
instead of `[tag]`. ROOT reads both; a non-ROOT writer was observed using the first form for `TLeaf::fLeafCount`
[obs]. Readers MUST accept it; lossless writers MUST keep the form they read.

**References into skipped content.** A reader that skips an object by its byte count does not see the classes
introduced inside it, yet a later class reference may point there. Such a reference can still be resolved: map
offset *index* is `tag_position + 2`, and the class name is the C string that follows the `0xFFFFFFFF` tag, so it
starts at buffer position `index − 2 + 4`. Readers SHOULD resolve unregistered class references this way. A
lossless writer that keeps the skipped bytes unchanged MUST write the original reference word, since the class
is introduced at the same position again [obs: a ROOT 4.00 file].

Object registration: the object is registered at map offset `count_position + 2` (`kMapOffset = 2`), where
`count_position` is the position of its byte-count word. A later pointer to the same object is written as that
number. ROOT's `WriteObjectClass` writes `cntpos + kMapOffset`. [src; obs: a `TList` holding the same
`TObjString` twice decodes to one shared object]

Map offset values must not collide with the null tag; that is the purpose of the `+2`.

**Writer rules:**
- Keep one map per buffer (per key, or per basket), mapping object identity and class identity to offsets.
- Emit `kNewClassTag` + name the first time a class appears, and `index | kClassMask` afterwards.
- Emit back-references for repeated objects, which is how cycles and shared pointers survive.
- Objects whose map offset would exceed `0x3FFFFFFE` cannot be referenced.

### 4.4 Bootstrap classes

These must be implemented by hand, because the StreamerInfo record is itself made of them. (Their
`TStreamerInfo` may also appear in files, but `TObject`, `TList` and `TObjArray` use custom streamers that
differ from it.) [src, as cited; obs]

| Class | Encoding |
|---|---|
| **`TObject`** | `Int16 version` (1), with **no byte count**. `UInt32 fUniqueID`, `UInt32 fBits`. If `fBits & 0x10` (`kIsReferenced`), a `UInt16 pidf` follows. Since 6.30 writers clear `kIsOnHeap` (`0x01000000`) and `kNotDeleted` (`0x02000000`) unless `TFile.v630forwardCompatibility` is set (`TObject::Streamer`). |
| **`TNamed`** | `[count][version 1]`, `TObject`, `TString fName`, `TString fTitle`. |
| **`TObjString`** | `[count][version 1]`, `TObject`, `TString fString`. |
| **`TList`** (version 5) | `[count][version]`, `TObject`, `TString fName`, `Int32 n`. Then *n* times: an object pointer (§4.3), then an **option string**: a 1-byte length (255 → `Int32` length) and that many bytes (`TList::Streamer`). Versions ≤ 3 lack the options; readers of old files MUST handle `v>2` → `TObject`, `v>1` → name. |
| **`TObjArray`** (version 3) | `[count][version]`, `TObject`, `TString fName`, `Int32 n`, `Int32 fLowerBound`, then *n* object pointers (`TObjArray::Streamer`). |
| **`TClonesArray`** | Its own streamer: `TString "Class;version"`, `Int32 n`, `Int32 fLowerBound`, then member-wise (the default, `kBypassStreamer`) or object-wise storage (A.2). [obs] |

---

## 5. Self-description: the StreamerInfo record

### 5.1 Location and container

At `fSeekInfo` there is a key with `ClassName = "TList"` and `Name = "StreamerInfo"` (usually compressed).
Its payload is one `TList` (§4.4) whose items are:
- one **`TStreamerInfo`** per (class, version) written to the file, ordered so that dependencies come first;
- in practice, a `TList` named **`listOfRules`** holding I/O customization rules, as `TObjString` entries with
  the rule text.

[obs]

Writers MUST include a `TStreamerInfo` for every non-bootstrap class whose objects are written, including base
classes and member classes. Without one, readers in other processes cannot decode emulated classes. ROOT
itself loads its built-in classes from compiled dictionaries, so a file holding only `TObjString` and `TNamed`
opens with an empty StreamerInfo list [obs].

Consequently, **readers SHOULD carry a snapshot of the `TStreamerInfo` of ROOT's own classes** (A.5 lists those
of ROOT 6.42) and use it for any class the file does not describe. Files written by other tools omit them in
practice: a file without the layouts of `TLeafI`, `TLeafD` and `TLeafC` was observed [obs]. A file's own
`TStreamerInfo` always takes precedence over the snapshot.

### 5.2 `TStreamerInfo` (class version 10 `[6.36+]`, 9 before)

```
[count][version]  TNamed (fName = class name, fTitle = "")  UInt32 fCheckSum  Int32 fClassVersion
object pointer → TObjArray of TStreamerElement subclasses
```

The source is `TStreamerInfo::Streamer` [src]. Writers skip artificial and cache-only elements.
`fClassVersion` is written as an absolute value.

### 5.3 `TStreamerElement` family

Each element is a polymorphic object pointer inside the `TObjArray`, so it carries a class tag. The persistent
layout of the base, `TStreamerElement` version 4, is:

```
[count][version]  TNamed (fName = member name, fTitle = the member's comment, e.g. "[fN]" or "[0,100,10]")
Int32 fType  Int32 fSize  Int32 fArrayLength  Int32 fArrayDim  Int32 fMaxIndex[5]  TString fTypeName
```

Readers of versions below 4 MUST handle the older forms in `TStreamerElement::Streamer`:
- version 1 has a counted `fMaxIndex`;
- version 3 stores `fXmin`, `fXmax` and `fFactor`.

`fXmin`, `fXmax` and `fFactor` are **not** stored in version 4. They are recomputed from the title's
`[min,max,nbits]` [src `TStreamerElement.h` `//!` markers].

Every subclass is written as `[count][subclass version]`, then the base `TStreamerElement` record, then its
extra fields:

| Subclass (version) | Extra persistent fields | Typical `fType` |
|---|---|---|
| `TStreamerBase` (3) | `Int32 fBaseVersion` (`fBaseCheckSum`, the base's checksum, is kept in the element's `fMaxIndex[1]`) | 0 (`kBase`); 66 for `TObject`, 67 for `TNamed` |
| `TStreamerBasicType` (2) | — | 1–19, plus 20 for fixed arrays |
| `TStreamerBasicPointer` (2) | `Int32 fCountVersion`, `TString fCountName`, `TString fCountClass` | 40 + basic type (`//[fN]` arrays) |
| `TStreamerLoop` (2) | Same as above | 501 (`kStreamLoop`) |
| `TStreamerObject` (2) | — | 61 (`kObject`); 66/67 for `TObject`/`TNamed` members |
| `TStreamerObjectAny` (2) | — | 62 (`kAny`) |
| `TStreamerObjectPointer` (2) | — | 63 (`kObjectp`, `//->`) or 64 (`kObjectP`) |
| `TStreamerObjectAnyPointer` (1) | — | 68 (`kAnyp`) or 69 (`kAnyP`) |
| `TStreamerString` (2) | — | 65 (`kTString`) |
| `TStreamerSTL` (3) | `Int32 fSTLtype`, `Int32 fCtype` | **On disk always 500.** See the note below. |
| `TStreamerSTLstring` (2) | Wraps a full `TStreamerSTL` record | `std::string` (365) |
| `TStreamerArtificial` | Never written | — |

[src `TStreamerElement.cxx`; obs: every element decodes with consistent byte counts]

**The `TStreamerSTL` type quirk.** Writers store `fType = 500` (`kStreamer`) "to enable forward
compatibility". Readers MUST map it to `kSTL = 300`, or `kSTLp = 71` when the type name ends in `*`, and add
20 if `fArrayLength > 0`, as `TStreamerSTL::Streamer` does on read. [src; obs: without this mapping,
`TRefTable::fProcessGUIDs` decodes differently from ROOT]

### 5.4 Type codes (`TVirtualStreamerInfo::EReadWrite`)

| Code | Meaning | Code | Meaning |
|---|---|---|---|
| 0 | base class (`kBase`) | 20 + *t* | fixed array of basic type *t* (`kOffsetL`) |
| 1 | `char` (Int8) | 40 + *t* | pointer to a basic-type array, `//[n]` (`kOffsetP`) |
| 2 | `short` | 61 | object, inline (`kObject`) |
| 3 | `int` | 62 | non-TObject object, inline (`kAny`) |
| 4 | `long` (stored 64-bit) | 63 / 64 | `TObject*` with `//->` / plain `TObject*` |
| 5 | `float` | 65 | `TString` |
| 6 | counter (`int` used as a `//[n]` count) | 66 / 67 | `TObject` / `TNamed` base or member |
| 7 | `char*` | 68 / 69 / 70 | non-TObject pointer with `//->` / plain / no vtable |
| 8 | `double` | 71 | pointer to an STL container (`kSTLp`); **same bytes as 300**, no pointer tag (§6.5) |
| 9 | `Double32_t` | 300 | STL container (`kSTL`) |
| 11 | `unsigned char` | 365 | `std::string` (`kSTLstring`) |
| 12 | `unsigned short` | 500 | custom streamer (`kStreamer`) |
| 13 | `unsigned int` | 501 | pointer to a variable-length array of objects or object pointers, `T* a; //[n]` (`kStreamLoop`, §6.6) |
| 14 | `unsigned long` (stored 64-bit) | 1000+ | in-memory only (artificial, cache) |
| 15 | `UInt_t` bits (`kBits`) | | |
| 16 | `Long64_t` | | |
| 17 | `ULong64_t` | | |
| 18 | `bool` | | |
| 19 | `Float16_t` | | |

`fSTLtype` uses `ROOT::ESTLType`:

| Value | Container | Value | Container |
|---|---|---|---|
| 1 | `vector` | 9 | `forward_list` |
| 2 | `list` | 10 | `unordered_set` |
| 3 | `deque` | 11 | `unordered_multiset` |
| 4 | `map` | 12 | `unordered_map` |
| 5 | `multimap` | 13 | `unordered_multimap` |
| 6 | `set` | 14 | `ROOT::RVec` |
| 7 | `multiset` | 365 | `string` |
| 8 | `bitset` | | |

Some old writers swapped `set` and `multimap`; readers fix this by the type name, as
`TStreamerSTL::Streamer` does. Sources: `TVirtualStreamerInfo.h`, `ESTLType.h` [src].

### 5.5 Checksums

`fCheckSum` is `TClass::GetCheckSum()` (code `kLatestCheckSum`), a 32-bit hash of the class layout. It can be
computed from the `TStreamerInfo` alone [obs]:

```
mix(h, text):  for each byte c of text (as a signed char): h = (h*3 + c) mod 2^32
h = mix(0, class name)
unless the class is a pair<> or an STL collection:
   for each base element B: h = mix(h, B.name); h = h*3 + B.baseChecksum
      # baseChecksum is stored on disk in fMaxIndex[1] of the TStreamerBase element
for each non-base element E, in order:
   if E.fType == 3 and E.fTypeName is not a basic/ROOT int typedef: h = h*3 + 1      # enum member
   h = mix(h, E.name)
   h = mix(h, declared type)       # see below
   for i in 0 … fArrayDim-1: h = h*3 + fMaxIndex[i]
   if E.title starts (after spaces or '/') with '[':  h = mix(h, text between '[' and the next ']')
```

The *declared type* is the type name of the C++ data member, normalised by ROOT (typedefs resolved,
`long long` → `Long64_t`, STL default arguments dropped). It equals `fTypeName`, with one exception:
**`std::unique_ptr<T>` members are stored as `T*` but hashed as `unique_ptr<T,default_delete<T> >`.** The file
does not say which pointers were `unique_ptr`. A verifier can try the subsets of pointer members [obs].

Not reproducible from the file [obs]:
- **`pair<>` classes:** ROOT 6.42 wrote checksum `0x0b5fb752` for every `pair` whose `second` is a class or a
  collection (`pair<int,Hit>`, `pair<int,vector<Leaf>>`, `pair<string,vector<int>>`), so it does not identify
  the layout. `pair<int,string>` gets a distinct checksum (`0x24ed66ba`). Readers MUST identify pairs by name,
  never by checksum.
- **Classes with version 0** (non-persistent, e.g. `THashList`, `TSeqCollection`).

Rules:
- A reader does not need checksums, except to resolve foreign-class versions (§4.2 step 3) and member-wise
  value classes written with version 0 (§6.5).
- A writer SHOULD compute the checksum with this algorithm. When the class also exists compiled in ROOT, its
  value then matches. [obs]

---

## 6. StreamerInfo-driven decoding and encoding

To decode an object of class *C* (version *v*) without class-specific code, a reader MUST:
1. Read the `[count][version]` header (§4.2).
2. Take the `TStreamerInfo` for (*C*, *v*), or for the checksum.
3. Process its elements **in order**, applying the rules below.

The
rules come from `TStreamerInfoWriteBuffer.cxx` and `TStreamerInfoReadBuffer.cxx` [src].

### 6.1 Bases and inline objects

| Element | Rule |
|---|---|
| `kBase` (0) | Decode the base class *recursively*. It has its own `[count][version]` header. `TObject` (66) uses the bare `TObject` form. |
| `kObject` (61), `kAny` (62), `kTNamed` (67) | Decode the member object inline through its class: a `[count][version]` header plus content. **No pointer tag.** |
| `kTString` (65) | One TString. |
| `kTObject` (66) | One bare `TObject`. |
| Fixed arrays of `TString`, `TObject` or `TNamed` (85, 86, 87) | Repeated `fArrayLength` times **inside one extra `[count][version]` wrapper**, whose version is the writing `TStreamerInfo`'s class version (`WriteVersion(this->IsA(), kTRUE)`). |
| Fixed arrays of objects (`kObject`/`kAny` + 20, i.e. 81 and 82) | `fArrayLength` objects back to back, each with its own header, and **no** extra wrapper (`TStreamerInfoWriteBuffer.cxx`, `kObject`/`kAny` cases). |

### 6.2 Basic types and arrays

| `fType` | Rule |
|---|---|
| 1–8, 11–18 | One big-endian value of the stated width. `long` and `unsigned long` (4 and 14) are 8 bytes on disk. |
| 20 + *t* | `fArrayLength` consecutive values (multi-dimensional arrays are flattened; `fMaxIndex` holds the dimensions). No length prefix. |
| 40 + *t* (`//[fN]`) | **A 1-byte flag**: 0 means null or empty, and nothing follows. Otherwise `n` values follow, where `n` is the value of the counter member named in the element's `fCountName`, decoded earlier in the same object (`WriteBasicPointer`: `b << Char_t(1)` then `WriteFastArray(f, *l)`). |
| 6 | An `Int32` used as a counter. Decode it as `int`. |
| 18 (`bool`) | One byte. Writers copy the in-memory byte, so **values other than 0 and 1 occur** (uninitialised members: a `TF1` written by ROOT 6.42 was observed with `0x99`). Readers MUST treat any non-zero byte as true. Lossless writers MUST keep the raw byte (§14.3). [obs] |
| 7 (`kCharStar`, `char*`) | `Int32` length *n*, then *n* bytes, no terminator; a null pointer is written as length 0 (`TBufferFile::WriteCharStar`) [src; obs]. |
| 15 (`kBits`) | `UInt32` bits; **if bit `kIsReferenced` (`0x10`) is set, a `UInt16` process-ID index follows**, as for `TObject` (§4.4). This member type is how `TObject::fBits` appears in split branches and member-wise `TClonesArray`s [obs]. |

### 6.3 `Double32_t` (9) and `Float16_t` (19)

The element's **title** carries the declaration comment. Parse `[xmin, xmax(, nbits)]` from it; `pi`, `2*pi`,
`pi/2` and `pi/4` are allowed. (`TBufferFile::WriteDouble32`, `WriteFloat16` [src]; precision verified [obs])

| Declaration | `Double32_t` on disk | `Float16_t` on disk |
|---|---|---|
| No range | `float32` | Truncated float with *nbits* = 12: `UInt8` exponent, then `UInt16` mantissa (3 bytes) |
| `[0,0,nbits]` | Truncated float: `UInt8` exponent + `UInt16` mantissa of *nbits* (3 bytes) | Same, with *nbits* |
| `[min,max]` or `[min,max,nbits]` (*nbits* default 32) | `UInt32` *a* = `⌊0.5 + factor·(x − min)⌋`, clamped to the range; `x = min + a/factor` | Same scheme, `UInt32` |

Here `factor = 2^nbits / (max − min)`; a 10-bit range of [0,100] gives a factor of 10.24, observed [obs].
Truncated-mantissa decoding rebuilds an IEEE float from the 8-bit exponent and the *nbits* mantissa, with the
sign in bit *nbits*+1 of the mantissa word (`WriteFloat16`). ⚠ The exact bit packing is taken from the source
and was not observed.

### 6.4 Object pointers

| `fType` | Rule |
|---|---|
| 63 (`kObjectp`, `//->`), 68 (`kAnyp`) | **Inline**: the pointee is streamed directly through its class, with no pointer tag (`WriteFastArray(void**, …, isPreAlloc=true)` → `cl->Streamer`). |
| 64 (`kObjectP`), 69 (`kAnyP`) | **Tagged pointer** (§4.3): null, back-reference, or `[count][class tag][object]`. The actual class can be a subclass. |
| 70 (`kAnyPnoVT`) | 1-byte flag (0 means null), then the object inline. |

### 6.5 STL collections (`kSTL` 300, `kSTLp` 71) and `std::string` members

Every STL member, and every `std::string` member, of an object is wrapped in **one** `[count][version]`
header. This holds even for a fixed array of collections (`vector<T> m[2]`) and a fixed array of strings
(`std::string m[2]`, as in `std::array<std::string,2>`): one header, then the bodies one after another. The
version is the **writing `TStreamerInfo`'s class version** (10 in 6.36+), not a property of the collection.
Source: `TStreamerInfoWriteBuffer.cxx`, `kSTL` case; [obs].

A **pointer to a container** (`kSTLp` 71, `std::vector<T>* m;`) is encoded exactly like an inline container: the
same wrapper and body, **no pointer tag**; a null pointer is an empty body [src `kSTLp` case; obs: split and
unsplit `AnalysisTree::Detector<…>::channels_`].

**Choosing the storage mode.** ROOT writes a collection **member-wise** when all of the following hold;
otherwise it writes it **object-wise**:
- the value type is a class;
- member-wise streaming is enabled (`TVirtualStreamerInfo::GetStreamMemberWise()`, the default);
- the collection class can be split;
- the member's comment is not `||`;
- the value class has no custom `Streamer`.

The two modes are told apart by bit `0x4000` in the header version (§4.2). Collections of basic types are
always object-wise.

**Object-wise layout.** For each collection in the member: `Int32 n`, then the elements.

| Element type | Each element is | Evidence |
|---|---|---|
| Basic type | The raw value | [obs] `vector<float>` entries |
| `std::string`, `TString` | A string with no header (1-byte length or 255 + `Int32`, then bytes) | [obs] |
| A class | A full object: `[count][version]` + members (§6.1) | [obs] `vector<Hit>` |
| `pair<K,V>` in a **sequence** (`vector<pair<…>>`, …) | A **full object**: `[count]`, version **0 + `UInt32` checksum** (`pair` has no `ClassDef`), `first`, `second`. A string member here is itself wrapped as a `std::string` member (`[count][version]` + string). | [obs] byte-identical to ROOT |
| Entry of a `map`/`multimap` (and unordered variants) | `key` then `value`, each encoded as above, **with no pair header** | [obs] `map<int,Hit>` |
| A pointer | A tagged pointer (§4.3) | — |
| A nested collection (`vector<vector<float>>`) | `Int32 n` + elements, with no extra header | [obs] decoded; re-encoding not compared with ROOT |
| `vector<bool>` | `Int32 n`, then *n* bytes (0/1) | [obs] |
| `bitset<N>` | `Int32 N`, then *N* bytes, one per bit, **bit 0 first** | [obs] |
| `set`, `multiset`, `unordered_set` | Like a sequence (`Int32 n` + elements, in the container's iteration order) | [obs] |
| `unordered_map` | Like `map`: key then value, no pair header | [obs] |

**`std::string` member.** A member of type `std::string` (written as `TStreamerSTLstring`, type 500 on disk)
is `[count][version]` + one string. This differs from a `TString` member, which has no header. [obs]

**Member-wise layout.**

```
[count][version | 0x4000]
Int16 value-class version   (0 ⇒ a UInt32 checksum follows: classes without ClassDef, e.g. every pair<>)
for each collection in the member (1, or the fixed-array length):
    Int32 n
    if n > 0: for each member M of the value class (bases expanded in place, see below):
        values of M for element 1 … n, encoded per member kind:
          basic / fixed array / Double32 / Float16 / TString / pointer / inline object → n consecutive encodings
          (an inline object keeps its own [count][version] header)
          std::string or STL member → ONE shared [count][version] header, then the n bodies
                                       (string bytes / Int32 count + items), with no per-element header
```

Details:
- **Bases are flattened.** A base class's members are streamed in place, in member-wise order, with no base
  header: `Hit : HitBase` gives `layer` for all *n* first.
- **Locating the value class's layout.** Use its `TStreamerInfo` by name, normalising `std::`, `const` and
  spaces, then by version or checksum. **ROOT writes no `TStreamerInfo` for some value classes** (observed:
  `pair<int,Hit>` for a `map<int,Hit>`). A reader MUST then synthesise the layout `{first: K, second: V}` from
  the template arguments.
- **Enum value types.** An enum has no `TStreamerInfo`. A collection of an enum (`vector<trigger::TriggerObjectType>`)
  is recognised by the `TStreamerSTL` element's `fCtype`, the basic type code its values are stored as (3,
  `Int32`, for every enum observed); readers MUST decode values of a type name that has no `TStreamerInfo` with
  that type when an `fCtype` in 1–18 names it [obs].
- **Missing layouts for empty collections.** ROOT writes a `TStreamerInfo` only for classes it actually
  serialized. A member-wise collection whose value class has no `TStreamerInfo` in the file can still be
  decoded when every body is empty (`Int32 n` = 0); readers MUST NOT fail before seeing a non-empty body [obs].
- **Member-wise `TClonesArray`.** A `TClonesArray` in member-wise mode (A.2) uses the same per-member rules,
  without the value-class version and *n* prefix.

[src: `TStreamerInfoWriteBuffer.cxx`, `TBufferFile::WriteVersionMemberWise`/`ReadVersionForMemberWise`;
obs: `vector<Hit>`, an empty `vector<Hit>`, `map<int,Hit>`, `vector<pair<int,string>>`, `list<Hit>` and
`vector<Hit>[2]` decode exactly as ROOT sees them, re-encode byte-identically, and converted to object-wise
they equal ROOT's own object-wise bytes.]

**Nested member-wise collections.** When a member of the element class is itself a collection of a class, it is
also written member-wise. Its shared group header carries `version | 0x4000`, then the inner value-class
version (+ checksum), then, for each outer element, a complete member-wise body (`Int32 n` + members).
[obs]

**Top-level STL objects.** A collection written as a key of its own (`WriteObjectAny(&vec, "vector<double>")`)
is the body only, `Int32 n` + elements, **without** any header. [obs]

### 6.6 Variable-length arrays of objects (`kStreamLoop` 501) and custom streamers (`kStreamer` 500)

**`kStreamLoop` (501), a `TStreamerLoop` element.** The member is a pointer to a variable-length array of
objects or of object pointers, sized by another member named in the element's `fCountName`:
`T* a; //[n]` or `T** a; //[n]`. Its encoding is fully determined [src `TStreamerInfoWriteBuffer.cxx`
`kStreamLoop`; obs]:

```
[count][version]                       version = the writing TStreamerInfo's class version (10 in 6.36+)
if n > 0, for each of the fArrayLength copies (1 unless the member is itself a fixed array):
    T*  (type name without "**"): n objects, each a full object of class T: its [count][version] and members
                                   (exactly what T's own streamer writes, so TList elements use §4.4)
    T** (type name ends in "**"): n tagged pointers (§4.3), which may point to subclasses of T
```

*n* is the value of the counter member, already read earlier in the same object (or in a base). The element's
`fCountClass` and `fCountVersion` name the class that holds the counter. Nothing is written for the array when
*n* is 0, but the wrapper is always present. Examples: `TH2Poly::fCells` (`TList*`, one `TList` per cell),
`TSpline3::fPoly` (`TSplinePoly3*`), `TPie::fPieSlices` (`TPieSlice**`).

ROOT before file version 51508 (5.15/08) wrote `T**` elements without tags, each pointee streamed directly
through its class's streamer [src]. ⚠ Not observed.

**`kStreamer` (500), a member with a private streamer function.** The member's bytes are wrapped in one
`[count][version]` (the writing `TStreamerInfo`'s class version) and produced by a function the dictionary
registers for that member. The file does not describe them. A generic reader MUST implement the member
explicitly or **skip it by the byte count**. (`TStreamerSTL` elements are also stored with type 500; §5.3 maps
them back to 300/71 before this rule applies.)

**Classes with a hand-written `Streamer`.** A class may replace the generated streamer altogether. Its bytes
then follow its own code, which may or may not match its `TStreamerInfo`, and the file does not say which
(Appendix A). A.2 specifies every such class that ROOT's I/O, histogram, graphics and RooFit libraries
write. For any other class, a generic reader MUST try the `TStreamerInfo`, check the result against the byte
count, and otherwise skip the object by the byte count.

### 6.7 Encoding

A writer applies the same rules in reverse, using the `TStreamerInfo` it emits (§5.1) as the layout. It MUST
also:
- **back-patch byte counts**;
- **register objects and classes** in the per-buffer map (§4.3);
- **write the referenced counter member before any `//[n]` array** that depends on it.

---

## 7. TTree

### 7.1 Object model

A `TTree` is an ordinary key (class `TTree`) decoded generically (C2) with the file's `TStreamerInfo`. The
member lists below are those of ROOT 6.42, as decoded from a file it wrote [obs].

| Class | Version | Members in order |
|---|---|---|
| `TTree` | 20 | `TNamed`, `TAttLine`, `TAttFill`, `TAttMarker`, `fEntries` (L), `fTotBytes`, `fZipBytes`, `fSavedBytes`, `fFlushedBytes`, `fWeight` (D), `fTimerInterval`, `fScanField`, `fUpdate`, `fDefaultEntryOffsetLen`, `fNClusterRange` (counter), `fMaxEntries`, `fMaxEntryLoop`, `fMaxVirtualSize`, `fAutoSave`, `fAutoFlush`, `fEstimate`, `fClusterRangeEnd[fNClusterRange]` (L\*), `fClusterSize[fNClusterRange]` (L\*), `fIOFeatures` (`ROOT::TIOFeatures`), `fBranches` (`TObjArray`, inline), `fLeaves` (`TObjArray`, inline), `fAliases`\*, `fIndexValues` (`TArrayD`), `fIndex` (`TArrayI`), `fTreeIndex`\*, `fFriends`\*, `fUserInfo`\*, `fBranchRef`\* (\* tagged pointers) |
| `TBranch` | 13 | `TNamed`, `TAttFill`, `fCompress`, `fBasketSize`, `fEntryOffsetLen`, `fWriteBasket`, `fEntryNumber` (L), `fIOFeatures`, `fOffset`, `fMaxBaskets` (counter), `fSplitLevel`, `fEntries` (L), `fFirstEntry` (L), `fTotBytes` (L), `fZipBytes` (L), `fBranches` (`TObjArray`), `fLeaves` (`TObjArray`), **`fBaskets` (`TObjArray`)**, **`fBasketBytes[fMaxBaskets]` (I\*)**, **`fBasketEntry[fMaxBaskets]` (L\*)**, **`fBasketSeek[fMaxBaskets]` (L\*)**, `fFileName` (TString) |
| `TBranchElement` | 10 | `TBranch`, `fClassName`, `fParentName`, `fClonesName`, `fCheckSum`, `fClassVersion` (short), `fID`, `fType`, `fStreamerType`, `fMaximum`, `fBranchCount`\*, `fBranchCount2`\* |
| `TLeaf` | 2 | `TNamed`, `fLen`, `fLenType`, `fOffset`, `fIsRange`, `fIsUnsigned`, `fLeafCount`\* |
| `TLeafX` | 1 | `TLeaf`, then `fMinimum` and `fMaximum` of type X |
| `TLeafElement` | 1 | `TLeaf`, `fID`, `fType` |

Notes:
- `fBranches` and `fLeaves` hold subclasses (`TBranch`, `TBranchElement`, `TBranchRef`, `TLeafF`, `TLeafI`,
  …). Element pointers inside a `TObjArray` are tagged, so their classes are self-identified.
- **Leaves are shared:** `TTree::fLeaves` and each `TBranch::fLeaves` point to the same objects, and back-
  references (§4.3) express that. A C2 reader MUST implement back-references to decode a `TTree`.

### 7.2 Locating entry data

For branch *b* and entry *e*:
1. Find basket index *i* with `fBasketEntry[i] ≤ e < fBasketEntry[i+1]`. The arrays have `fMaxBaskets`
   allocated slots; only the first `fWriteBasket` (+1 for an in-memory basket) are meaningful.
2. If `fBasketSeek[i] ≠ 0`, read the `TBasket` key at that offset, `fBasketBytes[i]` bytes (§7.3).
3. Otherwise the basket was not flushed and is **embedded in the `TTree` object** inside `fBaskets` (a
   `TObjArray` of `TBasket`) as a full `TBasket` object.

The basket arrays have `fMaxBaskets` slots (10 by default). `fWriteBasket` is the number of baskets written,
and `fBasketEntry[fWriteBasket]` holds the running entry total. Embedded baskets are full `TBasket` objects
(A.2) whose buffer starts with `fKeylen` bytes of key-header space. [obs]

**Clusters.** `fClusterRangeEnd` and `fClusterSize` (or `fAutoFlush`) give entry ranges in which every branch's
baskets start together. Readers MAY use them to batch I/O.

### 7.3 Basket layout

A basket record is: the key header (always the 1000+ form), then the **basket header**, both inside `KeyLen`.

```
Int16  version (3)
Int32  fBufferSize
Int32  fNevBufSize        negative: |fNevBufSize|, and a UInt8 fIOBits follows
[UInt8 fIOBits]           only when fNevBufSize < 0
Int32  fNevBuf            number of entries in the basket (0 is possible: an empty basket)
Int32  fLast              end of the entry data, as a position in (key header ‖ uncompressed payload)
UInt8  flag               0 in a basket key; 80 when no offset array was written (below)
```

`fIOBits` bit 0 is `kGenerateOffsetMap`, set when the tree has the (experimental, off by default) I/O feature of
that name; other bits are reserved and a reader MUST reject a basket that sets them [src `TBasket.h`; obs].

The uncompressed payload, placed after the `KeyLen` header bytes, holds:
1. **Entry data** from position `KeyLen` to `fLast`.
2. **Entry offsets**, only for variable-size entries, which is when the branch has `fEntryOffsetLen > 0`
   (`TBasket::ReadBasketBuffers`). At `fLast`: an `Int32` count *m* = `fNevBuf + 1`, then *m* `Int32` values.
   - Normally value *j* is the **absolute position of entry *j*** in the same coordinate system, so
     `offsets[0] == KeyLen`. Entry *j* ends at offset *j*+1, or at `fLast` for the last entry. **The trailing
     element is written as 0**, so the last entry always ends at `fLast`. [obs]
   - With `kGenerateOffsetMap` set but no way to regenerate the offsets (below), the values are **entry sizes**:
     value 0 is 0 and value *j* (≥ 1) is the size of entry *j*−1. A reader rebuilds the offsets as
     `offsets[0] = KeyLen`, `offsets[j] = offsets[j−1] + value[j]` [src `TBasket::WriteBuffer`; obs for
     `std::vector<float>`].
   - In the normal case `fNevBufSize` equals `fEntryOffsetLen` (1000 by default).
3. **No offsets at all** when the header `flag` is 80 (`kGenerateOffsetMap` set and the branch's single leaf
   can generate them). The reader regenerates them: entry *j* starts at
   `KeyLen + Σ_{k<j} (fLenType × count_k + h)`, where *count_k* is the value of the leaf's count leaf (its
   `fLeafCount`) for entry *k* and *h* is 0 for a `TLeaf` (1 for a `TLeafElement`, which ROOT 6.42 never
   regenerates) [src `TLeaf::GenerateOffsetArrayBase`; obs for `x[n]/F`].
4. A **displacement array**, when more bytes follow the offsets: `Int32` count + that many `Int32` values. It is
   produced only when entries are copied from another buffer through `TBranch::FillEntryBuffer` (no default
   code path in ROOT 6 does this). Value *j* is the position entry *j*'s first object had in the buffer it was
   copied from. When reading entry *j*, every object or class **back-reference tag** inside the entry (§4.3) is
   increased by `offsets[j] − displacement[j]` before it is looked up [src `TBasket::Update`,
   `TBufferIO::SetBufferDisplacement`, `TBufferFile::ReadObjectAny`]. ⚠ Not observed. In an embedded basket
   (A.2) a displacement array is signalled by `flag > 40`, and the high byte of each offset
   (`kDisplacementMask = 0xFF000000`) is then not part of the offset when `20 < flag < 40`.

Fixed-size entries (for example `x/F`) have no offsets: entry *j* is at `KeyLen + j·entrysize`. Here
`fNevBufSize` holds the entry size (4 for one float). [obs]

Note that a basket's key buffer starts with its key header, so object back-references inside basket entries
also use this coordinate system. They are reset per basket.

### 7.4 Entry encodings by branch kind

| Branch / leaf | Entry bytes |
|---|---|
| Leaf list, `name/T` (`TLeafX`) | `fLen` values of type T (big-endian) per leaf, concatenated in leaf order. Type letters: C (string), B/b, S/s, I/i, L/l, G/g, F, D, f (`Float16_t`), d (`Double32_t`), O (bool) (Part 1 §2.1). |
| `Double32_t` / `Float16_t` leaf (`TLeafD32` letter `d`, `TLeafF16` letter `f`) | Each value is encoded as a `Double32_t` / `Float16_t` member (§6.3) whose range is taken from the **leaf title**: `d[min,max,nbits]` in leaf version 1, or `name/d[min,max,nbits]` from version 2 (`TLeafD32::Streamer` converts the first form). Without a bracket, `d` is a `Float32` and `f` the 12-bit truncated form [src `TLeafD32.cxx`, `TBufferFile::WriteFloat16`; obs]. |
| Variable array `x[n]/F` (leaf with `fLeafCount`) | `n × fLen` values, where `n` is the count leaf's value for the same entry and `fLen` the product of any further fixed dimensions (`x[n][12]/I` has `fLen` 12). The count leaf may belong to another branch or to the **same** leaf list (`n/I:x[n]/F`), in which case it was read earlier in the same entry. Variable-size, so offsets are present [src `TLeafI::ReadBasket`; obs]. |
| String leaf `/C` | 1-byte length (255 → `Int32` length), then the bytes. The leaf's `fLen` and `fMaximum` hold the longest length + 1. [obs] |
| `TBranchElement`, top-level STL collection (`fType 0`, `fID −1`) | Exactly as an STL **member** (§6.5): `[count][version]`, then the body. For `std::vector<float>`: `[count][version][Int32 n][n values]`. The version is the writing `TStreamerInfo` class version: 10 in 6.42. A collection of class values is stored **member-wise** when the §6.5 conditions hold (version bit `0x4000`; observed for `map<string,vector<double>>`) [obs]. |
| `TBranchElement`, top-level class with a hand-written `Streamer` (`fType −1`) | The class's own streamer output, **with** its `[count][version]` (unlike `fType 0`, below). ROOT gives a top-level branch `fType −1` when its class has a custom `Streamer` or a custom-streamed member and is not a collection (`TBranchElement::Init`). For `std::string` this output is the bare string, with no header [src `TBranchElement::FillLeavesCustomStreamer`; obs]. |
| `TBranchElement`, unsplit object (`fType 0`, `fID -1`, class) | The object's **members only, without its own `[count][version]` header**. The class version is in the branch's `fClassVersion`. Bases and members keep their usual encodings. [obs] |
| `TBranchElement`, split top branch (`fType 0`, `fID -2`) with no sub-branches | Usually no baskets. When the class has nothing ROOT can split (only base classes, for example ATLAS `xAOD::AuxContainerBase`, whose bases are interface classes with version 0 + checksum), the branch has data, encoded like an unsplit object: members only, no own header [obs]. |
| `TBranchElement`, base-class branch (`fType 1`) | Usually no data (the base's members have sub-branches). When it has data, each entry is the **base object with its own `[count][version]`** [obs: ATLAS xAOD files]. |
| `TBranchElement` of class `TString` (`fType −1`) | The bare `TString` form, like `std::string` [obs]. |
| Any entry of zero bytes | The member's default value. ROOT writes nothing for members it cannot stream; observed for `std::bitset<256>` members of a split class (ROOT 6.08) [obs]. |
| `TBranchElement`, split object | A top branch with `fID -2` holds no data. Each sub-branch (`fType 0` or `2`) stores one member of class `fClassName` per entry, in that member's usual encoding (§6): a raw value, a `Double32_t` per its range, or an STL/`std::string` member with its `[count][version]`. A base-class branch (`fType 1`) holds no data; its members have their own sub-branches. A member that is itself an object may be split further: its sub-branches name its class in `fClassName`. [obs] |
| `TBranchElement`, split collection (`fType 4`) or `TClonesArray` (`fType 3`) | The top branch holds `Int32 n` per entry. Each member sub-branch (`fType 41` or `31`) holds, per entry, the member for all *n* elements: *n* consecutive values; for a collection or string member, **one** `[count][version]` header and then *n* bodies (also when *n* = 0), with the bodies member-wise when the header has `0x4000` (value-class version once, then *n* member-wise bodies, as for a fixed array of collections in §6.5). The element count *n* comes from the branch named by the sub-branch's `fBranchCount`, which need not be its direct parent (a split member of a member of the collection's value class has intermediate branches). [obs] |
| `TBranchElement`, split `std::map` (top-level or member) | Like a split collection (`fType 4` + `fType 41`), with value class `pair<K,V>`: sub-branches `….first` and `….second`, and, when *V* is a class, `….second.m` for each of its members with `fClassName` = *V*. Each holds the key, or the value member, of every entry of the map in iteration order [obs]. |
| `TBranchObject` (old style, `TTree::BranchOld`), unsplit, one `TLeafObject` | Per entry: if the leaf's `fVirtual` is true, `UInt8 n` and the class name in *n* + 1 bytes (NUL included); then the object's own `Streamer` output with its `[count][version]`. The leaf's title is the declared class [src `TLeafObject::FillBasket`; obs]. A split `TBranchObject` has `TBranch` sub-branches with plain leaves for the members. ⚠ ROOT 6.42 cannot read back a split `TBranchObject` it wrote itself. |
| `TBranchClones` (ROOT ≤ 3 style) | ⚠ Not producible with ROOT 6.42 (`BranchOld` of a `TClonesArray` creates a `TBranchObject` split over the array's own bookkeeping members, without the content). Specified by the source only: a count branch `name_` with one `Int32` per entry and one `TBranch` per member with *n* values per entry, as for `fType 31`. |

**Locating a split member.** A reader MUST identify the member a split sub-branch holds by the **last component
of the branch name** (array suffix `[…]` removed), looked up in the `TStreamerInfo` of `fClassName` with version
`fClassVersion` (or checksum `fCheckSum`). The stored `fID` indexes the writer's in-memory element list, which can
contain more elements than the stored `TStreamerInfo` (observed: `fID` 4, 6, 8 for the elements 2, 3, 4 of a
CMS class); ROOT itself re-derives `fID` from the name on reading [src `TBranchElement::InitInfo`; obs].

**Variable-length object arrays in split collections.** A `kStreamLoop` member (501) of the value class of a
split collection is stored as **one** `[count][version]` for the entry, then, for each of the *n* elements, that
element's objects (its own counter's worth) [src `WriteBufferAux`; obs]. Classes from experiments' own libraries
may also have hand-written streamers (observed: KM3NeT `JDAQPreamble`, whose entries omit the version header and
the `TObject` base its `TStreamerInfo` lists); a reader cannot decode those from the file and MUST keep the entry
opaque, delimited by the entry offsets.

**Counters of split arrays.** A `//[n]` array member in a split branch (`fStreamerType` 40 + *t*, or a 501 loop)
takes *n* from the sibling sub-branch that holds the counter member (same parent, name ending with the counter's
name), for the same entry and, under a split collection, the same element [obs].


**Count leaves.** A leaf used as a count (`x[n]`) has `fIsRange = 1`, and its `fMaximum` is the largest count,
which readers use to size buffers. Other leaves record their observed minimum and maximum. [obs]

### 7.5 Writing a TTree

A writer produces the baskets first, then the `TTree` key that describes them. With the values below, ROOT 6.42 reads
the tree with no warning, with the correct entry count and every value intact [obs], for leaf-list branches
`/I`, `/D`, `/C` and `/O`, an `[n]/F` array and a top-level `std::vector<float>` branch. The other leaf types
follow the same rules with their own sizes [src]. Values not listed take the class's default (the
`TStreamerInfo` element's zero value).

**Basket keys.** One per basket:

| Field | Value |
|---|---|
| Key `Version` | 1004 (8-byte seeks, §2.2) |
| `ClassName`, `Name`, `Title` | `"TBasket"`, the branch name, the tree name |
| `Cycle` | 0 |
| `SeekPdir` | the offset of the directory record that holds the tree |
| `KeyLen` | 18 + 16 + the three strings + 19 (the basket header is inside `KeyLen`) |
| `ObjLen` | the uncompressed payload: entry data, plus the offset array if present |
| Basket header | version 3; `fBufferSize` = max(32000, `fLast`); `fNevBufSize` = the entry size for fixed-size entries, or `fEntryOffsetLen` (1000) for variable-size ones; `fNevBuf` = the number of entries; `fLast` = `KeyLen` + the entry data length; `flag` = 0 |
| Payload | entry data (§7.4); then, for variable-size entries, `Int32` count = `fNevBuf` + 1 and the absolute offsets `KeyLen + o₀ … KeyLen + o_{n−1}, 0` (§7.3) |
| Compression | per §3; stored raw when not smaller |

**Branches.** Leaf-list branches are `TBranch`; STL, `std::string` and object branches are `TBranchElement`.

| Member | Value |
|---|---|
| `TNamed` | name = branch name; title = the leaf list (`x/F`, `arr[n]/F`) for a `TBranch`, the branch name for a `TBranchElement` |
| `TAttFill` | colour 0, style 1001 |
| `fCompress` | the compression setting used for the baskets |
| `fBasketSize` | 32000 |
| `fEntryOffsetLen` | 0 for fixed-size entries; 1000 for variable-size entries (`[n]`, `/C`, STL, strings, objects) |
| `fWriteBasket` | the number of baskets written |
| `fEntryNumber`, `fEntries` | the number of entries |
| `fFirstEntry` | 0 |
| `fMaxBaskets` | the length of the three basket arrays; at least `fWriteBasket` + 1 (ROOT starts at 10) |
| `fSplitLevel` | 0 for `TBranch`; the split level used (99 by default) for `TBranchElement` |
| `fTotBytes` | the sum over its baskets of `KeyLen + ObjLen` |
| `fZipBytes` | the sum over its baskets of `Nbytes` |
| `fBasketBytes[i]` | `Nbytes` of basket *i*; unused slots 0 |
| `fBasketEntry[i]` | the first entry of basket *i*; `fBasketEntry[fWriteBasket]` = the entry total; unused slots 0 |
| `fBasketSeek[i]` | the offset of basket *i*'s key; unused slots 0 |
| `fBranches`, `fBaskets` | empty `TObjArray`s (sub-branches in `fBranches` for split objects) |
| `fLeaves` | a `TObjArray` holding the branch's leaves |
| `fFileName` | empty (the baskets are in the same file) |

**`TBranchElement` additions** for a top-level `std::vector<T>` of a basic type: `fClassName` = the collection
name (`vector<float>`); `fParentName` and `fClonesName` empty; `fCheckSum` 0; `fClassVersion` = the collection's
class version as ROOT reports it (6 for `vector<float>` in 6.42); `fID` −1; `fType` 0; `fStreamerType` −1;
`fMaximum` 0. Its single leaf is a `TLeafElement` with the branch name as name and title, `fLen` 1,
`fLenType` 0, `fID` −1, `fType` −1.

**Leaves.**

| Leaf | `TNamed` | `fLen` | `fLenType` | Other members |
|---|---|---|---|---|
| `x/T` | name `x`, title `x` | 1 (the product of the fixed dimensions for `x[3]/T` [src]) | the type size: 1 B/O/C, 2 S, 4 I/F, 8 L/D | `fMinimum`/`fMaximum` = the smallest/largest value written (0/0 for `O`) |
| `a[n]/T` | name `a`, title `a[n]` | 1 | the type size | `fLeafCount` = a pointer to the leaf `n` (a back-reference when it is already written, §4.3) |
| `s/C` | name `s`, title `s` | the longest string length + 1 | 1 | `fMinimum` 0, `fMaximum` = `fLen` |
| A count leaf (`n` above) | | | | `fIsRange` = 1; `fMaximum` = the largest count, which readers use to size buffers |

All leaves have `fOffset` 0 and `fIsUnsigned` 0, or 1 for the lower-case unsigned letters `b s i l` [src].

**The `TTree` object.**

| Member | Value |
|---|---|
| `TNamed` | the tree's name and title |
| `TAttLine` | colour 602, style 1, width 1 |
| `TAttFill` | colour 0, style 1001 |
| `TAttMarker` | colour 1, style 1, size 1.0 |
| `fEntries` | the number of entries |
| `fTotBytes`, `fZipBytes` | the sums of the branches' `fTotBytes` and `fZipBytes` |
| `fWeight` | 1.0 |
| `fScanField` | 25 |
| `fDefaultEntryOffsetLen` | 1000 |
| `fMaxEntries`, `fMaxEntryLoop` | 10¹² |
| `fAutoSave` | −300 000 000 |
| `fAutoFlush` | −30 000 000, or the number of entries per cluster when clusters are uniform (§7.2) |
| `fEstimate` | 1 000 000 |
| `fNClusterRange` | 0 when every cluster has `fAutoFlush` entries; otherwise the cluster ranges (`fClusterRangeEnd`, `fClusterSize`) |
| `fBranches` | a `TObjArray` of the top-level branches |
| `fLeaves` | a `TObjArray` of **the same leaf objects** as the branches hold, in branch order, written as back-references (§4.3) |
| `fIOFeatures` | a `ROOT::TIOFeatures` with `fIOBits` 0 |
| Pointers (`fAliases`, `fTreeIndex`, `fFriends`, `fUserInfo`, `fBranchRef`) | null |

The `TTree` key is an ordinary key (class `TTree`, cycle 1 or the next free cycle). The StreamerInfo record MUST
contain the closure of the classes written through schemas (§14.7): `TTree`, `TBranch`, `TBranchElement`,
the leaf classes used, `TLeaf`, `TNamed`, `TObject`, `TAttLine`, `TAttFill`, `TAttMarker`, `ROOT::TIOFeatures`
and `TObjArray`'s dependencies.

**Several baskets and clusters** [src `TBranch::WriteBasket`, `TTree::Fill`; the reading side is obs]. A writer
MAY split a branch into several baskets. Each basket holds a contiguous entry range, and the branch's three
arrays record each one in order. Different branches MAY have different basket boundaries. To allow readers to
batch I/O, a writer SHOULD start a new basket in every branch at the same entries (the cluster boundaries) and
record them through `fAutoFlush` (uniform clusters) or the cluster-range arrays. ⚠ Writing split object
branches, `TBranchRef` and friend trees is not specified here; their reading rules are in §7.4.

### 7.6 References, friends, indices, entry lists and chains

These objects give trees their cross-entry and cross-tree features. All are stored with the encodings of §6
and A.2; this section specifies what they mean. Every rule here was checked against ROOT 6.42 reading the same
file [obs] unless marked.

**`TRef` and `TProcessID`.** A `TRef` (A.2) holds the referenced object's unique ID in `fUniqueID` (only the
low 24 bits identify the object; the high 8 bits are a process-table index) and a `pidf`, the index of a
`TProcessID`. A file stores each process it references as a key named `ProcessID<pidf>` of class `TProcessID`
(a `TNamed` whose title is the process GUID). Two references are to the same object when their uid and their
process GUID are equal. The referenced object itself is any `TObject` streamed with bit `kIsReferenced`
(`0x10`) in its `fBits`, which then carries the same `pidf` (§4.4, §6.2 type 15).

**Resolving a `TRef` inside a tree: `TBranchRef`.** A tree whose `fBranchRef` is set (`TTree::BranchRef()`) has
one extra branch of class `TBranchRef`, outside `fBranches`, whose `fRefTable` is a `TRefTable` (generic; its
`fProcessGUIDs` vector lists the process GUIDs in internal order). Each entry of that branch is:

```
Int32 −nproc                        (a positive value is the old format: one process, the file's last one,
                                     and the value is directly n below)
for each process p in 0 … nproc−1 (in fProcessGUIDs order):
    Int32 n
    n × Int32 parent[uid]           parent number + 1 of the object with that uid; 0 = none
```

The **parent number** of a branch is its position in the order in which branches are first filled: a
depth-first walk of `fBranches` counting every `TBranchElement` with `−1 ≤ fType < 10` (top-level object
branches, split members, base-class branches) [src `TBranchElement::FillImpl`, `TRefTable::SetParent`]. The
parent recorded for an object is the branch that streamed its `fBits`: for a split object, the sub-branch that
holds `fBits`. To resolve a `TRef` read in entry *e*: take the `TBranchRef` entry *e*, look up
`parent[uid & 0xFFFFFF]` in the table of the reference's process, read entry *e* of that branch, and take the
object of that branch (for a split object, the object of its top-level branch) whose `fUniqueID` equals the
uid. When the table has no parent, ROOT also tries the `TBranchRef` of each friend tree. ROOT assigns uids per
process, so within one entry a uid identifies one object.

**Friend trees.** `TTree::fFriends` is a `TList` of `TFriendElement` (generic, version 2): `TNamed` whose name is
the **alias**, `fTreeName` (the friend tree's name, possibly a path `dir/tree`), and `fOwnFile`. The friend's file
is the title of the `TFriendElement` when the title is not empty (a file name or URL), else the file of the main
tree [src `TFriendElement::GetFile`; obs for the same-file case]. A friend is read entry by entry in parallel with the main tree; when the friend
has a `TTreeIndex`, entry *e* of the main tree maps to the friend entry whose index values equal the main tree's
values of the index expressions (below) [src `TTree::LoadTree`; ⚠ not observed]. Branches of a friend are
addressed as `alias.branch`.

**`TTreeIndex`** (A.2, `TTree::fTreeIndex`). `fMajorName` and `fMinorName` are the index expressions (usually
branch names), `fIndexValues` and `fIndexValuesMinor` the per-entry values **sorted lexicographically by
(major, minor)**, and `fIndex` the entry number of each sorted pair. The entry for (*a*, *b*) is `fIndex[k]` for
the *k* where the pair equals (*a*, *b*), found by binary search; −1 when absent.

**`TEntryList`** (generic). `fN` is the number of entries in the list, `fTreeName` and `fFileName` the tree it
applies to, `fBlocks` a `TObjArray` of `TEntryListBlock`, and `fLists` (for a chain) a list of per-tree
`TEntryList`s. Block *k* of `fBlocks` covers tree entries `[64000·k, 64000·(k+1))`; a missing block (null) holds
none. Each `TEntryListBlock` (generic, version 1) has `fNPassed`, `fN`, `fIndices` (`UInt16[fN]`), `fType` and
`fPassing`:
- `fType` 0 (bits): entry `16·i + j` of the block is in the list when bit *j* of `fIndices[i]` is set;
- `fType` 1 and `fPassing` true: `fIndices[0 … fNPassed−1]` are the block-relative entries in the list,
  ascending;
- `fType` 1 and `fPassing` false: `fIndices` lists the block-relative entries **not** in the list.

ROOT switches a block between the forms to save space; readers MUST accept all three. `TEventList`, the older
form, is generic: `fN` entries in `fList` (`Long64_t[fN]`), sorted [src; ⚠ not observed].

**`TChain`** (generic, `TTree` base). A chain written to a file holds the list of its files in `fFiles`, a
`TObjArray` of `TChainElement` (A.2): the element's name is the tree name and its title the file name (or URL).
`fEntries` of an element is `0x7FFFFFFFFFFFFFFF` (`kMaxEntries`) until the chain has opened that file. Readers
open each file and read the named tree in turn; global entry numbers run through the files in list order.

---

## 8. RNTuple

This section restates the official RNTuple specification ([spec], version 1.1.0.2 at v6-42-00) at the level
of detail a reader or writer needs, with the bit-level encodings taken from ROOT's source where the official
text leaves them open. Quoted section names refer to the official specification. Where the two disagree, the
official specification is normative.

**What is observed.** A reader written from §8.2–§8.7 alone decodes, entry for entry, the same values as ROOT
6.42's `RNTupleReader` [obs] for:
- RNTuples written by ROOT 6.42 with zstd, without compression, and with pages of 64 bytes: every fundamental
  type, `Real16`, `Real32Trunc` (14 bits), `Real32Quant` (20 bits in [−10, 10]), strings, nested vectors,
  `std::array`, `std::bitset`, `std::optional`, `std::unique_ptr`, `std::set`, `std::map`, `std::variant`,
  `std::pair`, `std::atomic`, a cardinality projection, three clusters, and a field added after writing started
  (deferred columns);
- the RNTuples of the scikit-hep-testdata corpus (§12.3): 29 RNTuples from 25 files (27 compared, all equal), with ROOT 6.34–6.36 and
  third-party writers (CMS NanoAOD import, ATLAS PHYSLITE), 12-cluster and multi-cluster-group files, extension
  columns, and multiple column representations with suppressed columns (Real16 in one cluster, Real32 in the
  next). Two RNTuples (ATLAS `EventData`, and one with an empty struct in a
  variant) decode completely but cannot be compared, because ROOT 6.42 aborts displaying them without the
  writers' dictionaries.

This covers the column types Bit, Char, Int8, UInt8, (Split)Int16/32/64, (Split)UInt16/32/64, (Split)Real32/64,
Real16, Real32Trunc, Real32Quant, (Split)Index64 and Switch, and the split, zigzag and delta encodings.
⚠ Byte, Real16 in split form and (Split)Index32 are specified from [spec] and the source only.

### 8.1 Embedding in a ROOT file

**The anchor** is a key of class `ROOT::RNTuple` (class version 2 since 6.34), listed in its directory. Its
payload is a classic object, **big-endian**:
- `[count][version]`;
- `UInt16` epoch, major, minor and patch;
- `UInt64` `SeekHeader`, `NbytesHeader`, `LenHeader`, `SeekFooter`, `NbytesFooter`, `LenFooter` and
  `MaxKeySize`;
- then an XXH3-64 checksum, **stored big-endian, computed over the 64 field bytes only** (not the
  `[count][version]`). [obs]

Envelope checksums are XXH3-64 over the uncompressed envelope bytes before them, stored little-endian. The
footer and the page-list envelope also carry the header envelope's checksum. [obs]

**The anchor's own payload is stored uncompressed** [obs]. A reader MUST check the epoch (1) and ignore the
other version fields; capability is decided by feature flags.

**Pages and envelopes** live in **`RBlob`** keys that are *not* in any keys list. Their positions come from
locators. An `RBlob` key's payload is **not** a §3-compressed object: the pages and envelopes inside it are
compressed individually. Its `ObjLen` is informational (the sum of the uncompressed lengths, without page
checksums, or `Nbytes − KeyLen` when that would overflow 32 bits) and MAY be smaller than the stored payload
[src `RNTupleFileWriter::WriteBlob`; obs]. A reader MUST NOT decompress an `RBlob` key as a whole. Payloads larger than `MaxKeySize` (1 GiB by default) are split over several `RBlob`s, and the offsets
of all but the first are written at the end of the first.

Observed (6.42): buffered writing puts all pages of a cluster into one `RBlob`. 200k events produced 4 `RBlob`
records: 1 for data and 3 for header, footer and page list [obs].

### 8.2 Basic types, frames, locators and envelopes

Everything inside envelopes and pages is **little-endian**, unlike the rest of the file [spec].

| Type | Encoding |
|---|---|
| Integers | Two's complement or unsigned, little-endian, 1–8 bytes as stated per field. |
| String | `UInt32` byte length, then that many UTF-8 bytes, no terminator. |
| Compression setting | `UInt32` = algorithm·100 + level (as in §3). |
| Feature flags | A chain of `Int64` words. Bits 0–62 of the first word are flags 0–62. While a word is **negative** (bit 63 set), another word follows carrying the next 63 flags. Defined: bit 0, "nested deferred columns" (1.1.0.0). |

**Frames.** A frame starts with an `Int64` *size*:
- **record frame** (*size* > 0): *size* bytes in total, preamble included; the record's fields follow;
- **list frame** (*size* < 0): −*size* bytes in total; a `UInt32` item count follows, then the items, each
  itself a frame unless stated otherwise.

A reader MUST continue after a frame at `frame_start + |size|`, not after the last field it understood. This is
how records grow in later versions without breaking older readers.

**Locators** give the position of a byte range:

| Form | Bytes | Meaning |
|---|---|---|
| Standard (first `Int32` ≥ 0) | `Int32 size`, `UInt64 offset` | *size* bytes at file offset *offset*. |
| Non-standard (first `Int32` < 0) | `Int32 head`, payload | Bits 0–15 of `head` are the locator's own total size, bits 16–23 are reserved, and the top byte read as a signed 8-bit integer gives the locator type as its absolute value. Type 0x01 "large": payload `UInt64 size`, `UInt64 offset`. Types 0x02–0x7F are reserved; a reader MUST skip an unknown locator by its size and treat the data as unavailable. |

An **envelope link** is `UInt64` uncompressed envelope length, then a locator to the (possibly compressed)
envelope.

**Envelopes.** An envelope is:

```
UInt64 preamble      type ID in bits 0–15, envelope length in bits 16–63
payload
UInt64 checksum      XXH3-64 of the envelope's first (length − 8) bytes: preamble and payload
```

The **envelope length** counts the whole envelope, preamble and checksum included [src
`RNTupleSerializer::SerializeEnvelopePostscript`]. It equals the uncompressed length given by the anchor
(`LenHeader`, `LenFooter`) or by the envelope link. Types: 0x01 header, 0x02 footer, 0x03 page list; 0x00 is
reserved. A reader MUST check the type and the checksum. The stored envelope is compressed with the §3
block framing, unless its stored size equals its length, in which case it is stored raw.

### 8.3 Header and footer envelopes

**Header envelope** payload, in order:
1. feature flags;
2. String: RNTuple name;
3. String: description;
4. String: identifier of the writing library or program (free text);
5. list frame of **field records**;
6. list frame of **column records**;
7. list frame of **alias column records**;
8. list frame of **extra type information records**.

Items 5–8 are the *schema description*.

**Field record** (a record frame):

| Field | Type | Meaning |
|---|---|---|
| Field version | `UInt32` | Version of the field's on-disk representation. |
| Type version | `UInt32` | Version of the C++ type (the class version for classes). |
| Parent field ID | `UInt32` | A top-level field has its **own ID** here. |
| Structural role | `UInt16` | 0 plain (leaf or wrapper), 1 collection, 2 record, 3 variant, 4 ROOT-streamed object. |
| Flags | `UInt16` | 0x01 repetitive (fixed-size array), 0x02 projected, 0x04 has a ROOT type checksum, 0x08 SoA collection. |
| Field name | String | |
| Type name | String | Normalised (§8.5). |
| Type alias | String | The original spelling when it differs (for example with `Double32_t`), else empty. |
| Description | String | |
| Array size | `UInt64` | Only with flag 0x01: the repetition count *N* (> 0). |
| Source field ID | `UInt32` | Only with flag 0x02: the field this one projects. |
| ROOT type checksum | `UInt32` | Only with flag 0x04: the `TStreamerInfo` checksum (§5.5). |

A field's **ID** is its zero-based index in the list. Sub-fields come after their parent (smaller IDs first).

**Column record** (a record frame):

| Field | Type | Meaning |
|---|---|---|
| Column type | `UInt16` | §8.6. |
| Bits on storage | `UInt16` | The element width; must match the type (variable only for Real32Trunc 10–31 and Real32Quant 1–32). |
| Field ID | `UInt32` | The field the column belongs to. |
| Flags | `UInt16` | 0x01 deferred, 0x02 has a value range. |
| Representation index | `UInt16` | 0, 1, … for alternative representations of the same field. |
| First element index | `Int64` | Only with flag 0x01. Negative: deferred **and** suppressed (§8.4). |
| Min value, Max value | 2 × `Float64` | Only with flag 0x02: the inclusive value range (always present for Real32Quant). |

A column's **physical ID** is its zero-based index in the list. Columns of one field are listed in ascending ID
and ascending representation index; a field with several columns per representation (an index column then a
value column, for example) lists them in that order within each representation.

**Alias column record:** `UInt32` physical column ID, `UInt32` field ID (a projected field). Alias columns have
no pages and no ID of their own; they read the physical column's data.

**Extra type information record:** `UInt32` content identifier, `UInt32` type version, String type name, String
content [src `SerializeExtraTypeInfo`]. Identifier 0x00 is a **serialized `TList` of `TStreamerInfo`** in the
classic big-endian format (§5), the schemas of all ROOT-streamed fields; it has type version 0 and an empty type
name. Readers SHOULD ignore unknown identifiers.

**Deferred columns.** A column with flag 0x01 and first element index *k* > 0 behaves as if elements 0 … *k*−1
existed and were all-zero bytes; those leading pages have no locators. Such columns normally appear only in the
schema extension (below), because the field was added after writing had started. An unsuppressed deferred column
MUST NOT belong to a field that has a collection or variant ancestor.

**Footer envelope** payload, in order:
1. feature flags (OR them with the header's to get the full set);
2. `UInt64` XXH3-64 of the header envelope (it MUST equal the header's own checksum);
3. **schema extension** record frame, holding four list frames with the same layout as header items 5–8. Field
   and column IDs continue from the header's. Its columns MAY attach to header fields (extra representations);
4. list frame of **cluster group records**;
5. list frame of **linked attribute set records** [6.40+].

**Cluster group record** (a record frame): `UInt64` minimum entry number, `UInt64` entry span, `UInt32`
number of clusters, then an envelope link to the group's **page list envelope**. Cluster IDs are assigned
consecutively across groups in list order.

**Linked attribute set record** (a record frame): `UInt16` schema version major, `UInt16` minor, `UInt32`
uncompressed size of the linked anchor (checksum included), a locator to that anchor, String name. It points to
another RNTuple holding attributes; a reader MAY ignore it.

### 8.4 Page list envelope

Payload, in order:
1. `UInt64` XXH3-64 of the header envelope;
2. list frame of **cluster summary records**: `UInt64` first entry number, then a `UInt64` whose bits 0–55 are
   the number of entries and bits 56–63 the flags. Flag 0x01 (sharded cluster) is reserved: a reader MUST abort
   when it is set and ignore other flags. The summaries' order assigns cluster IDs, starting at the group's
   first cluster ID;
3. the **page locations**, a three-level nesting of list frames:

```
list frame: one item per cluster
  list frame: one item per physical column, in column ID order (header, then extension)
    list frame: one item per page, in element order                  ← the "inner" list
      per page (not framed):  Int32 nelem   (negative: |nelem| elements, and a checksum follows the page)
                              locator       (the page's stored bytes, checksum excluded)
    Int64  element offset   (the column's first element index in this cluster; negative = suppressed)
    UInt32 compression setting   (absent when the column is suppressed)
```

The inner list frame's size **includes** the element offset and compression setting after its items.

**Suppressed columns.** A field may have several column *representations*. In each cluster exactly one is the
primary; the others are suppressed. A suppressed column has an empty page list, a negative element offset (a
writer stores the minimum `Int64`) and no compression setting. Every representation of a field has the same
number of columns and the same element counts, so a reader takes the element offset and count of a suppressed
column from the corresponding primary column. The primary representation MAY differ between clusters.

**Page checksums.** When `nelem` is negative, an `UInt64` XXH3-64 of the stored (compressed) page bytes follows
those bytes on disk; the locator's size does not include it. Readers SHOULD verify it.

### 8.5 Mapping of types to fields and columns

Type names are stored normalised [spec "Type Name Normalization"]:
- typedefs resolved, except that `std::string` and the other supported standard types stay as they are;
- `[signed|unsigned] char|short|int|long|long long` become `std::[u]int{8,16,32,64}_t`;
- C arrays `T[N][M]` become `std::array<std::array<T,M>,N>`;
- top-level `const`/`volatile` and the `class`/`struct`/`enum` keywords removed; no leading `::`;
- template arguments normalised recursively; default template arguments of user classes spelled out, and
  allocators and other optional arguments of standard types omitted;
- integer template arguments in decimal, with a `u` suffix only above 2⁶³;
- only the whitespace C++ requires.

ROOT's own typedefs (`Int_t`, `Float_t`, …) map directly to the normalised fundamental types, except `[U]Long64_t`
inside a user template argument, which is kept in the alias. `Double32_t` is `double` with alias `Double32_t`.

Child fields of standard types are named `_0`, `_1`, …; base-class sub-fields of a user class are named `:_0`,
`:_1`, ….

| C++ type | Field structure (role) | Columns (default for writing first) |
|---|---|---|
| `bool` | plain | Bit |
| `std::byte` | plain | Byte |
| `char` | plain | Char |
| `std::int8_t`, `std::uint8_t` | plain | Int8, UInt8 |
| `std::[u]int16/32/64_t` | plain | Split[U]Int*N* (compressed) or [U]Int*N* (uncompressed) |
| `float` | plain | SplitReal32 (compressed) or Real32; also Real16, Real32Trunc, Real32Quant |
| `double` | plain | SplitReal64 (compressed) or Real64; also SplitReal32/Real32, Real16, Real32Trunc, Real32Quant |
| `Double32_t` | plain, alias `Double32_t` | SplitReal32 |
| `std::string` | plain | (Split)Index64/32 (principal), then Char |
| `std::vector<T>`, `ROOT::RVec<T>` | collection; child `_0` : T | (Split)Index64/32 |
| `std::array<T,N>`, `T[N]` | plain, flag repetitive, array size *N*; child `_0` : T | none |
| `std::bitset<N>` | plain, flag repetitive, array size *N* | Bit |
| `std::pair<T1,T2>` | record; children `_0`, `_1` | none |
| `std::tuple<T…>` | record; children `_0` … | none |
| `std::variant<T1…Tn>` (n ≤ 125) | variant; children `_0` … `_{n−1}` | Switch |
| `std::optional<T>`, `std::unique_ptr<T>` | collection of 0 or 1; child `_0` : T | (Split)Index64/32 |
| `std::[unordered_][multi]set<T>` | collection; child `_0` : T | (Split)Index64/32 |
| `std::[unordered_][multi]map<K,V>` | collection; child `_0` : `std::pair<K,V>` | (Split)Index64/32 |
| `std::atomic<T>` | plain; child `_0` : T | none |
| enum | plain; child `_0` : the underlying integer type | none |
| User class | record; children `:_0` … (direct bases), then the persistent members by name | none |
| User class with a collection proxy | as `std::vector<T>` (or `std::map<K,V>` when associative) | (Split)Index64/32 |
| SoA class of record `T` | collection, flag SoA; child `_0` : T | (Split)Index64/32 |
| `ROOT::RNTupleCardinality<SizeT>` | plain, projected from a collection | (Split)Index64/32 (alias) |
| Any `TClass` type, ROOT-streamed | streamer (role 4) | (Split)Index64/32, then Byte holding the classic big-endian serialization (§4, §6) |
| Untyped collection / record | as vector / user class, empty type name | as vector / none |

For reading, an integer field MAY also be read from any other integer column type and from Bit or Char, with a
range check; `bool` MAY be read from Char and the 8-bit integer columns; `float` from SplitReal64/Real64 [spec
"Fundamental Types"]. User classes with a custom streamer, polymorphism, virtual inheritance or bit-fields are
not supported natively; they need the ROOT-streamed form.

**Collections.** The principal (index) column of a collection field holds, per entry, the **cumulative** number
of child elements at the end of that entry, counted **from the start of the cluster**. Entry *e* of a cluster
spans child elements `[index[e−1], index[e])`, with `index[−1]` = 0 at each cluster start. Example: entries
`{1.0}`, `{}`, `{1.0, 2.0}` give the index column `1, 1, 3` and the child column `1.0, 1.0, 2.0`. The child
elements' absolute position in their own column is the child column's element offset for the cluster (§8.4)
plus that relative index.

**Variants.** The Switch column holds, per entry, `UInt64` index and `UInt32` tag (12 bytes). Tag *t* in 1…*n*
selects child `_{t−1}`, and *index* is the element position within that child's columns, relative to the
cluster. Tag 0 means the variant holds no value.

**Cardinality.** An `RNTupleCardinality` field reads the size of the collection: `index[e] − index[e−1]`.

### 8.6 Pages and column encodings

**Page bytes.** A page holds the elements of one column for one cluster range, encoded as below, then
compressed with the §3 block framing (several blocks when larger than 2²⁴−1 bytes). It is stored raw when the
locator's size equals the encoded size, which is `ceil(nelem × bits_on_storage / 8)`. Pages carry no header;
the element count comes from the page list.

**Column types** [spec "Column Description"]:

| ID | Name | Bits | Element encoding |
|---|---|---|---|
| 0x00 | Bit | 1 | Bit-packed, see below. |
| 0x01 | Byte | 8 | Raw byte. |
| 0x02 | Char | 8 | One character byte. |
| 0x03 / 0x04 | Int8 / UInt8 | 8 | |
| 0x05 / 0x06 | Int16 / UInt16 | 16 | Little-endian. |
| 0x07 / 0x08 | Int32 / UInt32 | 32 | Little-endian. |
| 0x09 / 0x0A | Int64 / UInt64 | 64 | Little-endian. |
| 0x0B | Real16 | 16 | IEEE-754 binary16, little-endian. |
| 0x0C / 0x0D | Real32 / Real64 | 32 / 64 | IEEE-754, little-endian. |
| 0x0E / 0x0F | Index32 / Index64 | 32 / 64 | Unsigned cluster-relative cumulative counts (§8.5). |
| 0x10 | Switch | 96 | `UInt64` index then `UInt32` tag, little-endian, 12 bytes per element. |
| 0x11 / 0x13 / 0x15 | SplitInt16 / 32 / 64 | 16 / 32 / 64 | Zigzag, then split. |
| 0x12 / 0x14 / 0x16 | SplitUInt16 / 32 / 64 | 16 / 32 / 64 | Split. |
| 0x17 / 0x18 / 0x19 | SplitReal16 / 32 / 64 | 16 / 32 / 64 | Split. |
| 0x1A / 0x1B | SplitIndex32 / 64 | 32 / 64 | Delta, then split. |
| 0x1C | Real32Trunc | 10–31 | Truncated binary32, bit-packed. |
| 0x1D | Real32Quant | 1–32 | Quantized integer in [min, max], bit-packed. |

Readers MUST skip columns of an unknown type, and the fields built on them, without failing: new column types
may appear without a feature flag. The element count still comes from the page list.

**Encodings** [src `RColumnElement.hxx` at v6-42-00]. Each applies **within one page**: delta restarts and
split groups are per page.

- **Split (byte transposition).** For *n* elements of *N* bytes, take each element's little-endian bytes and
  write all byte 0s, then all byte 1s, …: encoded byte `b·n + i` = byte *b* of element *i*. Decoding inverts
  it.
- **Zigzag** (signed types, applied before split): `z = (x << 1) XOR (x >> (W−1))` with an arithmetic shift,
  *W* the bit width; decoding `x = (z >> 1) XOR −(z AND 1)`. So 0, −1, 1, −2, 2 map to 0, 1, 2, 3, 4.
- **Delta** (SplitIndex, applied before split): element 0 is stored as is, element *i* as `v[i] − v[i−1]`
  modulo 2^*W*. Decoding is a running sum. The first value of each page is absolute.
- **Bit packing** (Bit, Real32Trunc, Real32Quant). Element *i* occupies bits `[i·k, (i+1)·k)` of a
  **least-significant-bit-first** bit stream, where *k* is the bits on storage: bit *j* of the stream is bit
  `j mod 8` of byte `⌊j/8⌋`, and an element's least significant bit comes first. The page is
  `ceil(n·k/8)` bytes. Bits past the last element are unspecified; readers MUST ignore them.
  - **Bit:** *k* = 1; the bit is the `bool`.
  - **Real32Trunc:** the element is the **top *k* bits** of the binary32 pattern (sign, exponent, then the
    highest mantissa bits). Encoding: `pattern >> (32 − k)`. Decoding: `value_bits << (32 − k)`, the dropped
    mantissa bits being zero. A `double` field is first converted to binary32.
  - **Real32Quant** with range [min, max] from the column record: encoding
    `q = ⌊0.5 + (x − min) · s⌋` with `s = (2^k − 1) / (max − min)`, *k* bits; decoding
    `x = q · t + min` with `t = (max − min) / (2^k − 1)`, in double precision, then clamped to `max`, then
    converted to the field's type [src `Quantize::UnquantizeReals`; obs]. The last bits depend on how
    `q · t + min` is evaluated: ROOT 6.42 on arm64 computes it as one **fused multiply-add**, so a value stored as
    0 in [−2, 3] with 8 bits decodes to −2.8·10⁻¹⁷ there, and to exactly 0 with separate rounding. A reader that
    must match ROOT bit for bit uses a fused multiply-add; the difference is below one unit in the last place of
    `q · t`. Values outside the range are a writer
    error. min and max MUST be exactly representable in the field's type.
- **Real16** converts binary32 to binary16 and back. ⚠ The rounding mode of the conversion is not specified
  here; any binary16 value decodes exactly.

**Default page sizes.** ROOT writes pages of at most 1 MiB uncompressed and aims at clusters of about 128 MiB
compressed (at most 1280 MiB uncompressed) [spec "Defaults"]. These are writer choices; readers MUST accept any
page and cluster size.

### 8.7 Reading an entry

```
open(anchor):
  check epoch = 1; verify the anchor checksum (§8.1)
  H ← read LenHeader bytes at SeekHeader (NbytesHeader stored) → decompress → envelope type 1, verify XXH3
  F ← same for the footer (type 2); require F.header_checksum = H.checksum
  flags ← H.flags OR F.flags; abort on any unknown bit
  schema ← H fields/columns/aliases/extra + F schema extension
  for each cluster group in F: read its page list envelope (type 3), check its header checksum,
      append its cluster summaries and page locations, numbering clusters consecutively
read(field f, entry e):
  c ← the cluster with first ≤ e < first + nentries;  r ← e − c.first
  for the primary representation of f's columns in c:
      locate the page holding element (relative index) by summing page element counts
      read the page bytes (+ checksum if nelem < 0) → decompress → decode (§8.6)
  plain field:       value ← element r of its column (r scaled by array size for repetitive parents)
  collection:        [b, end) ← index[r−1] (0 if r = 0), index[r]; children ← elements b … end−1
  variant:           (index, tag) ← switch[r]; value ← child tag−1 at its element index
  record:            value ← each child at the same position
  streamer field:    bytes ← Byte elements [index[r−1], index[r]); decode them as a classic object (§6)
```

A field whose ancestor is a collection is addressed by the element position its parent computes, not by the
entry number: the same rules apply recursively, with that position in place of *r*.

### 8.8 A standalone RNTuple file

`RNTupleWriter::Recreate(…, path)` produces a full ROOT container without `TFile` (`RMiniFile.cxx`): a header,
a `TFile` key, a directory, the anchor, `RBlob`s, a StreamerInfo record, a keys list and a free list. All keys
are in the 1000+ form. Readers MUST treat it like any other ROOT file [obs].

---

## 9. Reader algorithm, end to end

```
open(file):
  H ← parse header (§2.1); require magic; choose small/large by fVersion ≥ 1 000 000
  D ← directory record at fBEGIN + fNbytesName (§2.4)
  if D.fSeekKeys > fBEGIN and fEND ≤ size:  KEYS ← keys list at D.fSeekKeys (§2.5)
  else:                                     KEYS ← recover by walking records (§2.7)
  SI ← decode StreamerInfo record at fSeekInfo (§5), lazily
get(path "dir/name;cycle"):
  resolve directories via TDirectory keys → their records → their keys lists
  pick the key (highest cycle by default)
  B ← key header bytes ‖ decompress(payload) (§3); position ← KeyLen
  decode by class: bootstrap (§4.4) | hand-written class | generic via SI (§6) | skip via byte count
read TTree branch:
  tree ← get(name) as generic object (§7.1)
  for each basket i of the branch: locate (§7.2), read header (§7.3), decompress, slice entries
  decode entries by leaf/branch kind (§7.4)
read RNTuple:
  anchor ← get(name) (§8.1); header/footer envelopes ← read via anchor; page lists ← footer cluster groups
  for each column page: locator → bytes → decompress → un-split/zigzag/delta → values (§8.6, §8.7)
```

Reader robustness requirements:
- **Bounds.** Validate every offset and size against the file size before reading, including `KeyLen ≤
  Nbytes`, `ObjLen ≥ 0`, block sizes and byte counts. ROOT zombifies keys with negative lengths
  (`TKey::Streamer`).
- **Byte counts.** Always honour byte counts to resynchronize after unknown or undecodable content (§4.2).
- **Class tags.** Treat an unknown class tag or a back-reference to an unknown offset as corruption, not as a
  crash.
- **RNTuple checksums.** Verify the XXH3 checksums of envelopes and pages when present.

### 9.1 Random access, remote files and caching

The format is designed for random access by byte range: nothing requires reading a file sequentially, so the
same algorithm serves local files, HTTP servers (`Range` requests) and XRootD. Those transports are external
protocols (HTTP/1.1 RFC 9110 range requests; the XRootD protocol specification) and are not specified here.
What the format determines is which ranges a reader needs:

| Purpose | Byte range | Known from |
|---|---|---|
| Header | `[0, 100)` (the large layout needs 75 bytes) | fixed |
| Top directory | `[fBEGIN, fBEGIN + fNbytesName + directory record)` | header |
| Keys list | `[fSeekKeys, fSeekKeys + fNbytesKeys)` | directory record |
| StreamerInfo | `[fSeekInfo, fSeekInfo + fNbytesInfo)` | header |
| An object | `[SeekKey, SeekKey + Nbytes)` | keys list |
| A basket | `[fBasketSeek[i], fBasketSeek[i] + fBasketBytes[i])` | `TBranch` |
| An RNTuple envelope or page | `[offset, offset + size)` (+ 8 for a page checksum) | anchor, locators |

A reader therefore opens a file with three small reads (header and top directory together, keys list,
StreamerInfo), then reads exactly the ranges it needs. Recommended practice, which ROOT follows [src
`TTreeCache`, `RClusterPool`]:
- read the header with a speculative first range that also covers the top directory record (ROOT reads
  the first `kBEGIN + 200` = 300 bytes, `TFile::Init`);
- for a tree, read the baskets of all wanted branches **one cluster at a time** (§7.2), merging the ranges into
  as few requests as possible (a vectored read; HTTP multi-range or XRootD `readv`), because baskets of one
  cluster are written close together;
- for an RNTuple, read the pages of all wanted columns of a cluster together, located through the page list;
- cache decompressed baskets or pages per cluster and drop a cluster once the entry loop has passed it.

None of these change the bytes on disk; a reader that reads one key at a time is equally correct.

---

## 10. Writer algorithm, end to end

This is a minimal sequence that produces a valid file. ROOT 6.42 opens a file written this way with no
warnings and no recovery, for both raw and compressed payloads [obs].

```
1. Reserve bytes [0,100) for the header. Set fBEGIN = 100.
2. At 100 write the TFile key: header(ClassName "TFile", Name = file name, Title, Cycle 1,
   SeekKey 100, SeekPdir 0) + TString name + TString title + directory record (§2.4).
   fNbytesName = KeyLen + len(name/title strings). Directory record fields are patched at step 6.
3. For each object: serialize (§4/§6) → payload; compress per §3 (keep raw if not smaller);
   write key (Cycle n, SeekKey = its offset, SeekPdir = owning directory record offset, version 4 or 1004).
4. Write the StreamerInfo key: ClassName "TList", Name "StreamerInfo", Title "Doubly linked list",
   payload = TList of TStreamerInfo for every non-bootstrap class written (+ optional listOfRules).
5. Write each directory's keys-list key: ClassName "TFile" (top) / "TDirectory" (sub), payload
   Int32 nkeys + key headers (§2.5).
6. Write the free-segments key (ClassName "TFile"): one TFree {version 1, first = fEND_final,
   last = 2 000 000 000} (§2.6). Note that fEND_final = this record's end, so compute its size first.
7. Patch the directory record(s): fNbytesKeys, fNbytesName, fSeekDir, fSeekParent, fSeekKeys, dates, UUID.
8. Write the header (§2.1): fVersion (choose a ROOT version number, e.g. 62800..64200; +1 000 000 if any offset
   > 2 000 000 000), fBEGIN, fEND, fSeekFree, fNbytesFree, nfree, fNbytesName, fUnits, fCompress,
   fSeekInfo, fNbytesInfo, UUID; bytes 96..99 = 0.
```

Writer requirements and recommendations:
- **Ordering.** ROOT writes the StreamerInfo, the keys lists and the free list **at close**, after all objects.
  That is how a crash leaves a recoverable file (§2.7). Writers that must survive crashes SHOULD periodically
  rewrite the keys list and header, as `TTree::AutoSave("SaveSelf")` does.
- **Large files.** Once any position exceeds 2 000 000 000, use 1000+ key and directory versions, 8-byte seek
  fields, and the large header.
- **Version numbers.** Write a plausible ROOT version (`fVersion`). **Always write a StreamerInfo record, even
  an empty `TList`.** When `fSeekInfo ≤ fBEGIN` and `fVersion` differs from the reading ROOT, `TFile::Init`
  warns "no StreamerInfo found … therefore preventing schema evolution" (`TFile.cxx`) [src]. ⚠ Other effects of
  unusual `fVersion` values are unverified.
- **Classes.** Write a `TStreamerInfo` for every user class and every class it depends on, with correct element
  type codes (§5.4). Write STL elements with `fType = 500` (§5.3). Use ROOT's checksum when the class also
  exists compiled in ROOT (§5.5).
- **TTree** (C3): write the baskets, then the `TTree` key, with the member values of §7.5.
- **RNTuple** (C4): write pages and envelopes per §8.2–§8.6, then the anchor, uncompressed (§8.1). All
  checksums are XXH3-64 (§3.2).

---

## 11. Compatibility, versioning and robustness

| Topic | Rule | Source |
|---|---|---|
| Container stability | The header, key and directory layouts above are stable across ROOT 4–6; large files add only the 1000/1 000 000 offsets. ⚠ The release that introduced large files is unverified (Part 1 §7). | [src] |
| Class versions | Always decode with the **on-file** `TStreamerInfo` for (class, version), not with a built-in layout, except for the bootstrap classes (§4.4), whose old versions MUST be handled explicitly. | [src] |
| `TStreamerInfo` class version | 10 since 6.36 (it marks `enum class` with a non-32-bit underlying type); 9 before. Enums are always 32-bit on file. | RN 6.36 |
| `TObject` bits | Since 6.30 written without `kIsOnHeap`/`kNotDeleted`. Readers MUST NOT rely on those bits. | §4.4 |
| Compression | LZ4 needs ROOT ≥ 6.12 (or the 5.34/38, 6.08/06, 6.10/08 patches); ZSTD needs ≥ 6.20. Writers targeting old readers MUST pick ZLIB. | Part 1 §4.2 |
| Schema evolution | Specified in §11.1. | §11.1 |
| RNTuple | Epoch 1 is stable. Readers decide by feature flags; pre-1.0 (epoch 0) data from ROOT ≤ 6.32 is not readable by ROOT ≥ 6.34. | [spec]; RN 6.34 |
| Known lossy cases | `std::optional`/`std::shared_ptr` written through classic I/O are silently wrong; readers will see garbage-free but meaningless values. | [obs] |


### 11.1 Schema evolution

A file stores, for every class it uses, the `TStreamerInfo` of the version that wrote it (the **on-file
layout**). A reader that wants the data in another layout (the **target**: its own class definition, or the
latest version found in a set of files) converts member by member. ROOT does this in
`TStreamerInfo::BuildOld` [src `io/io/src/TStreamerInfo.cxx` v6-42-00]; the rules below are what it
converts automatically, without user code. Rows marked [obs] were checked by reading a version-1 object with
a version-2 class in ROOT 6.42.00.

**Identifying the on-file layout.** An object's header gives its class version (§4.2). Look up the
`TStreamerInfo` with that class name and version. When the version field is ≤ 0 (classes without a
`ClassDef`, for example `pair<>` and other STL-internal classes), the header carries a checksum and the
layout is the `TStreamerInfo` with that `fCheckSum` (§5.5). Two files may hold different layouts under the
same version number only for such classes; a reader MUST key layouts by (class, version) and, when the version
is ≤ 0, by (class, checksum).

**Member matching.** Members are matched **by name**, in the target's order:

| On-file member | Target | Result |
|---|---|---|
| present | present, same type | copied [obs] |
| present | absent | read (to stay in sync) and discarded [obs] |
| absent | present | left at the target's default value [obs] |
| base class `B` present | `B` still a base | converted recursively with `B`'s on-file layout [obs] |
| base class `B` present | `B` no longer a base | read and discarded, with a warning [src] |

A member whose name changed is **not** matched: the new name keeps its default and the old one is discarded,
unless a rule (below) maps them [obs].

**Basic-type conversions.** Any basic numeric type converts to any other (`bool`, `char`, the 8-, 16-, 32- and
64-bit integers signed or unsigned, `float`, `double`, `Float16_t`, `Double32_t`) by value, as a C++
assignment would: integer to floating point exactly where representable, floating point to integer by
truncation toward zero, wider to narrower integers modulo 2^*n* [obs: int→float, double→int, short→Long64_t,
Long64_t→short, bool→int]. Fixed arrays convert element by element [obs: `float[3]`→`double[3]`]. A basic type
never converts to or from an object, string or collection ("unsupported conversion"; ROOT then skips the
member) [src].

**Class-type conversions.**

| On-file | Target | Rule |
|---|---|---|
| object `T` inline, or `T*` marked `//->` (§6.4 inline forms) | object `T` inline, or `T*` marked `//->` | converted [obs] |
| object `T` inline | `T*` without `//->` (a tagged pointer) | **not converted**: the pointer stays null [obs] |
| `T*` without `//->` | `T*` without `//->` | converted; no other target [src] |
| `T` | `ns::T` | the class moved into a namespace: same layout, renamed [src] |
| collection `C1<V>` | collection `C2<V>` (any of vector, list, deque, set, multiset, unordered variants) | converted element by element [obs: `vector<int>`→`list<int>`] |
| `map<K,V>` or `multimap<K,V>` | a sequence of `pair<K,V>` | converted, each entry becoming a pair [obs] |
| a sequence of `pair<K,V>` | `map<K,V>` | converted [src] |
| collection of `float` / `Float16_t`, `double` / `Double32_t` | each other | same values; the on-file encoding of the element decides how to read (§6.3) [obs: `vector<double>`→`vector<Double32_t>`] |
| collection of `long` / `Long64_t` (signed or unsigned) | each other | converted [src] |
| `TClonesArray` of `T` | a collection of `T` or `T*` | converted [src] |
| anything else | — | unsupported unless a rule (below) covers it; the member is skipped by its byte count [src] |

**`TStreamerInfo` of the target.** A writer that writes a class in a new layout MUST write a new
`TStreamerInfo` with a **new class version**, or, for unversioned classes, with the new checksum. Readers of
older files rely on the version to pick the right layout.

**I/O customization rules.** Classes can declare rules in their dictionary (`#pragma read`,
`#pragma readraw`). When ROOT writes a class that has rules, it adds them to the StreamerInfo record as a
`TList` named **`listOfRules`** holding one `TObjString` per rule [src `TFile::WriteStreamerInfo`]. Each string
has the form produced by `TSchemaRule::AsString`:

```
type=read sourceClass="Old" targetClass="New" version="[1-3]" checksum="[0x1234]" source="int fOld; float fX; " target="fNew" include="…" attributes="…" code="{ fNew = onfile.fOld; }" 
```

Attributes are separated by single spaces and the string ends with a space; `source` declarations each end
with `; ` [obs]. Optional attributes (`checksum`, `include`, `attributes`, `code`) are omitted when empty.

- `type` is `read` or `readraw` (a raw rule receives the buffer itself);
- `version` is a list of ranges (`[1-3,5,7-]`) and `checksum` a list of on-file checksums;
- `source` lists the on-file members the code reads (with their on-file types), `target` the members it sets;
- `code` is a **C++** function body;
- `attributes` may contain `CanIgnore`, meaning the rule may be skipped when its source member is missing.

**ROOT does not apply the rules stored in a file.** Its reading code ignores `listOfRules` (the loop is
disabled in `TFile::ReadStreamerInfo`), and applies only the rules compiled into the dictionaries it has
loaded [src; obs: a stored rule doubling a member is not applied by a reader whose dictionary lacks it]. The stored rules are documentation of the writer's dictionary. Consequently:
- a reader MUST NOT fail on a `listOfRules` entry, and MAY ignore it;
- a reader MAY apply rules whose code is a single assignment `{ target = onfile.source; }`, which are renames
  (optionally with one of the numeric conversions above); for other code it MUST either execute C++ or leave
  the target members at their defaults and report that a rule was not applied;
- a writer MAY omit `listOfRules`.

---

## 12. Conformance criteria

An implementation conforms to a level (§0) when it meets every criterion of that level and of the levels it
builds on. The criteria are stated as observable properties, so they can be checked against any file written
by ROOT and against ROOT reading the implementation's output. "ROOT" below means a release of the targeted
range; the observations in this document are for 6.42.00.

### 12.1 Reader criteria

| Id | Level | Criterion |
|---|---|---|
| R0.1 | C0 | Accepts both header layouts (§2.1) and selects the layout from `fVersion`, never from `fUnits`. |
| R0.2 | C0 | Lists every key of every directory, with class name, name, title and cycle, identically to ROOT's listing of the same file. |
| R0.3 | C0 | Walks the records from `fBEGIN` to `fEND`, skips gaps (`Nbytes < 0`) and rejects `Nbytes == 0` (§2.2). |
| R0.4 | C0 | Determines the seek width per key from that key's version, including `TBasket` keys in small files (§2.2). |
| R0.5 | C0 | Decompresses payloads of every algorithm in §3, including payloads split over several blocks and payloads stored raw, and produces exactly `ObjLen` bytes. |
| R0.6 | C0 | Verifies the LZ4 XXH64 checksum and reports a mismatch as corruption. |
| R0.7 | C0 | Recovers the keys of a file whose keys list is missing or whose `fEND` exceeds the file size (§2.7). |
| R0.8 | C0 | Never reads outside the file or a buffer; every length and offset is bounds-checked (§9). |
| R1.1 | C1 | Decodes the StreamerInfo record into one schema per (class, version), with the `TStreamerSTL` type mapping of §5.3. |
| R1.2 | C1 | Decodes `TObject`, `TNamed`, `TString`, `TList`, `THashList`, `TObjArray` and `TObjString` for every version listed in §4.4. |
| R1.3 | C1 | Resolves class tags and object back-references in the key-relative coordinate system (§4.1, §4.3), so a container holding the same object twice yields one shared object. |
| R1.4 | C1 | Uses byte counts to skip any object it cannot decode, and continues with the next one (§4.2). |
| R2.1 | C2 | Decodes, through the file's schemas alone, every class marked "generic" in A.5.1, with values equal to ROOT's reading of the same object. |
| R2.2 | C2 | Decodes every member kind of §6: bases, basic types, fixed arrays, `//[n]` arrays, `Double32_t`/`Float16_t` with each range form, `TString`, inline and pointed-to objects, null pointers, `std::string`, and every collection kind of §6.5 in object-wise and member-wise form. |
| R2.3 | C2 | Decodes the hand-written classes of A.2. |
| R2.4 | C2 | After decoding an object generically, checks that the position equals the end given by its byte count, and otherwise treats the object as opaque (A.3). |
| R3.1 | C3 | Returns, for every branch kind of §7.4 and every entry, the values ROOT returns. |
| R3.2 | C3 | Reads baskets from disk and baskets embedded in the `TTree` object (§7.2). |
| R3.3 | C3 | Reads branches whose baskets have different sizes and counts per branch, and trees of several clusters. |
| R4.1 | C4 | Locates the anchor, verifies its checksum and the envelope checksums, and rejects an unknown epoch or unknown feature flag (§8). |
| R4.2 | C4 | Returns, for every field type of §8.5 and every entry, the values ROOT returns, for every column encoding of §8.6. |

### 12.2 Writer criteria

| Id | Level | Criterion |
|---|---|---|
| W0.1 | C0 | ROOT opens the file without any warning and without recovery. |
| W0.2 | C0 | ROOT lists the same keys, cycles and directories as the writer intended. |
| W0.3 | C0 | `fEND`, `fSeekFree`, `fNbytesFree`, `fSeekInfo`, `fNbytesInfo`, `fSeekKeys` and `fNbytesKeys` equal the actual positions and sizes of the records they describe. |
| W0.4 | C0 | Every compressed payload uses a §3 framing that ROOT decodes, and payloads that do not shrink are stored raw. |
| W0.5 | C0 | Files whose positions exceed 2 000 000 000 use the large layouts throughout (§10). |
| W1.1 | C1 | ROOT reads every bootstrap object with the intended content. |
| W1.2 | C1 | Repeated objects are written as back-references, and ROOT reads them as shared. |
| W2.1 | C2 | The StreamerInfo record holds the closure of the classes written (§14.7), with ROOT's versions and checksums for classes ROOT knows, and ROOT reads each object without a schema warning. |
| W2.2 | C2 | ROOT reads each object with the intended member values. |
| W2.3 | C2 | Reading an object and writing it back reproduces its payload byte-for-byte (§14.1 G2). |
| W3.1 | C3 | ROOT reports the intended number of entries and reads every value of every branch. |
| W3.2 | C3 | ROOT can append to, merge and clone the written tree. |
| W4.1 | C4 | ROOT reads every field of every entry, and the checksums verify. |

### 12.3 Test vectors

The following files, produced by ROOT, together exercise every reader criterion. Each is described by what it
contains, so it can be regenerated with any ROOT release of interest; the expected values are what that ROOT
release reads back.

| Vector | Contents | Criteria |
|---|---|---|
| V1 | One `TObjString` and one `TH1F`, uncompressed; the same with each of compression settings 101, 207, 301, 404 and 505. | R0.1–R0.6, R1.2 |
| V2 | The same as V1 with a header rewritten into the large layout (offsets unchanged, `fVersion + 1 000 000`, `fUnits = 8`). | R0.1, R0.4 |
| V3 | An object written in several cycles, one deleted key (a gap), a subdirectory, and a second copy truncated before its keys list. | R0.2, R0.3, R0.7 |
| V4 | A `TList` holding one `TObjString` twice. | R1.3 |
| V5 | One object per family of A.5.1. | R1.1, R2.1, R2.3, R2.4 |
| V6 | A class with one member of every kind of §6.2–§6.5, written once with member-wise streaming and once object-wise. | R2.2 |
| V7 | A tree with every branch kind of §7.4, one copy with baskets on disk, one memory-resident copy with embedded baskets, and one with several baskets and clusters per branch. | R3.1–R3.3 |
| V8 | An RNTuple with one field of every type of §8.5, written once compressed and once uncompressed, and once with each non-default column type a field allows. | R4.1, R4.2 |

The writer criteria are checked by having ROOT read the implementation's output: open the file, list its keys,
read every object and compare its members, read every tree and RNTuple entry, and record any warning.

**Real-world corpus.** The 225 ROOT files of scikit-hep-testdata (github.com/scikit-hep/scikit-hep-testdata,
`src/skhep_testdata/data`) were read with this specification alone: files written by 75 different releases from ROOT 4.00 to 6.40, by ROOT and
from other writers, with experiment data formats (CMS NanoAOD and MiniAOD, ATLAS xAOD and PHYSLITE, KM3NeT,
Delphes, Geant4). For each file the check walks the container, decompresses every record, decodes the
StreamerInfo record, decodes every listed object and re-encodes it byte-identically, decodes every entry of every
branch of every tree (the first baskets only for trees above 2 MB or 20 000 entries), and verifies RNTuple
anchors and envelopes. The rules this exercise added are marked "observed" with the file kind they come from
(§2.5, §2.7, §4.3, §5.1, §6.5, §6.6, §7.3, §7.4, A.2). Result: every file passes the container, StreamerInfo and object checks (225/225, every object re-encoded
byte-identically) and every RNTuple envelope check (25/25); the trees of 174 of 181 files decode completely. The 7
remaining files are KM3NeT files whose classes have hand-written streamers in the experiment's library (§13).

---

## 13. Unspecified and partially specified areas

These are flagged ⚠ in the text. None is needed for C0 or C1 conformance.

| Area | What remains |
|---|---|
| Custom streamers | A.2 specifies the hand-written streamers of ROOT's I/O, histogram, graphics, matrix, tree and RooFit classes. Open: members of type 500 (private member streamer functions), the old-version read paths of the A.2 classes (source only), and hand-written streamers in experiments' own libraries (observed: KM3NeT `JDAQPreamble`, `JDAQFrame`), which a file cannot describe; readers keep those opaque. |
| Schema evolution | §11.1 specifies automatic evolution and the stored rule format. Rules whose code is C++ beyond a single assignment need a C++ interpreter; ROOT itself does not apply stored rules. |
| Collections | `forward_list`; `ROOT::RVec` as a class *member* (its use as a branch and in RNTuple is specified); member-wise collections of polymorphic pointers. |
| TTree | Displacement arrays are specified from source only (no ROOT 6 code path produces them). `TBranchClones` (ROOT ≤ 3) is specified from source only: ROOT 6.42 cannot produce one. |
| TTree writing | §7.5 specifies leaf lists, `[n]` arrays, `/C`, `/O` and top-level STL [obs], and several baskets and clusters per branch [src]. Writing split object branches, `TBranchRef` and friend trees is described only through the reading rules of §7.4 and §7.6. |
| StreamerInfo | How ROOT derives the checksum of a `pair<>` whose `second` is a class (§5.5); the effects of an unusual `fVersion` written by a non-ROOT writer (§10). |
| RNTuple | Byte columns, split Real16 and (Split)Index32 are specified from [spec] and the source, not observed (§8). |
| Old files | ROOT 4.00, 5.28 and 5.34 files of the corpus read correctly (§12.3). Bootstrap-class versions from ROOT ≤ 3 (`TList` v ≤ 3, `TStreamerElement` v ≤ 3) are specified from source only. |

Non-normative reference material for these areas:
- ROOT's `TBufferFile.cxx`, `TStreamerInfoReadBuffer.cxx`, `TGenCollectionStreamer.cxx`, `TBranchElement.cxx`
  and `TClonesArray.cxx`;
- the independent implementations uproot (Python) and JSROOT (JavaScript) (Part 2 §5).

---

## 14. General object reader and writer

This section specifies a **single mechanism that reads and writes objects of any class**. It replaces
per-class code with an interpreter of the file's own schemas, plus a small registry for the classes that need
hand-written code (Appendix A).

A codec built this way has the following properties, observed on files written by ROOT 6.42.00 [obs]:
- every key of one object per family of Appendix A (113 keys) and the StreamerInfo record (115 classes) is read
  into the value model and written back **byte-identically**, and all 113 decode completely, with no opaque
  part, once the A.2 layouts are registered;
- the rewritten objects, placed in a new file, are re-serialized by ROOT into the same bytes as the originals
  (`TCanvas`, whose re-serialization is not deterministic, excepted; §14.9);
- an object created from nothing but its `TStreamerInfo` (a `TH1D`), and an object that was read, renamed
  and edited (a `TH1F`), are read by ROOT with the intended contents.

### 14.1 Requirements

| Id | Requirement |
|---|---|
| G1 | **Any class.** Every class with a `TStreamerInfo`, in the file or in a bundled snapshot, can be read and written without class-specific code. |
| G2 | **Lossless.** read → write MUST reproduce the original payload bytes exactly, including content the codec does not understand. |
| G3 | **Degrade, never fail.** Undecodable parts become opaque values delimited by byte counts; the rest of the object stays usable. |
| G4 | **Create.** New objects can be built from a schema alone and written so that ROOT reads them. |
| G5 | **Extensible.** A hand-written codec for a class can be added without changing the interpreter. |

### 14.2 Architecture

```
 schema sources ─────────────►  normalised schema  ──compile once──►  op program (per class, version)
 (file StreamerInfo,                                                         │
  bundled snapshots,                                                         ▼
  user type definitions)      bytes ──► READ interpreter ──► value tree ──► WRITE interpreter ──► bytes
                                              ▲                                   ▲
                                              └──── codec registry (hand-written) ┘
                                                     + opaque fallback
```

The reader and the writer execute the **same op program**, one in each direction. Every rule of §4–§6 is
therefore implemented exactly twice, once per direction, and never once per class.

### 14.3 Value model

A decoded object is a tree of the following node types. An implementation MAY use any representation, but it
MUST keep the information marked "kept for losslessness".

| Node | Content | Kept for losslessness |
|---|---|---|
| **Object** | Class name; fields in schema order (bases appear as nested Objects named after the base class) | **Header metadata**: version, whether a byte count was present, the foreign-class checksum (§4.2) |
| **Primitive** | One basic value | **`bool` as its raw byte.** ROOT writes uninitialised `bool` members verbatim: a `TF1` was observed with the `bool` byte `0x99`. Normalising it to 1 breaks byte identity. |
| **Reduced** | `Double32_t` or `Float16_t` | The **raw on-disk form**: a `float32`, an integer (*a*), or (exponent, mantissa). The decoded value is a derived view; re-encoding a double is not guaranteed to give back the same *a*. |
| **String** | `TString` or `std::string` | — |
| **FixedArray / CountedArray** | Values | For a counted array, **null versus empty**: both encode as flag 0. The writer MUST check the length against the counter member (§6.2). |
| **Collection** | STL items. Pairs, both in maps and in sequences of `pair`, are plain `(first, second)` tuples in either storage mode. | **The wrapper version**, which is the writing ROOT's `TStreamerInfo` version (10 in 6.36+), stored without the `0x4000` bit. **The storage mode**: object-wise, or member-wise with the value class, its version and checksum; changing it changes the encoding on write. **Pair metadata**: the per-element pair header (version 0 + checksum) and the wrapper versions of pair members. |
| **String member** | A `std::string` member | Its wrapper version (§6.5) |
| **Pointer** | **Null**, **Ref**(the identical Object node, shared), or **Unresolved**(the raw tag) | Sharing is identity. Two pointers to one object MUST be the same node, so the writer re-creates back-references. |
| **Opaque** | Class name and raw bytes, delimited by a byte count | The bytes, verbatim; the position they were at, the class tags in them, and the integers that may be back-references (§14.9). |
| Hand-written classes | Their own fields (A.2), e.g. `TList` items with their **option strings**, and the `TClonesArray` storage-mode bit in its `TObject` bits | As listed in A.2 |

### 14.4 Schema normalisation (compile step)

Each `TStreamerElement` (§5.3) compiles to one operation. Bases and members use the same operations.

| Operation | Produced from | Read | Write |
|---|---|---|---|
| `base(C)` | `TStreamerBase` | object(C) | object(C) |
| `prim(T)` | types 1–8, 11–18 | value | value |
| `fixed(T, n)` | 20 + *t* | *n* values | *n* values |
| `reduced(kind, title, n)` | 9, 19, 29, 39 | raw form by the title's range (§6.3) | raw form |
| `counted(T, counter)` | 40 + *t* | flag; values if the flag is 1 (*n* = counter value, searched in this object **and its bases**) | flag 0 if null or empty, else 1 + values |
| `tstring` | 65 | string | string |
| `stdstring` | 365, `TStreamerSTLstring` | `[count][version]` + string (§6.5) | same |
| `tobject` | 66 | bare `TObject` | bare `TObject` |
| `inline(C [, n])` | 61, 62, 67, 63, 68 (+20 for arrays) | object(C), no pointer tag | object(C) |
| `tagged([n])` | 64, 69 (+20) | pointer (§4.3) | pointer |
| `wrapped_array(kind, n)` | 85–87 | `[count][version]` + *n* × string/`TObject`/`TNamed` | same |
| `novt(C)` | 70 | flag + object | flag + object |
| `stl(type, reps)` | `TStreamerSTL` (type 500 on disk) | One `[count][version]`; if the version has `0x4000`, member-wise bodies (§14.11), else *reps* object-wise bodies (§6.5) | Same, with the `0x4000` bit chosen by the node's storage mode |
| `loop(C, ptr, counter, reps)` | 501 (`TStreamerLoop`) | `[count][version]`; then, *reps* times, *n* objects(C) or *n* tagged pointers when the type name ends in `**` (§6.6) | same |
| `custom` | 500 non-STL | Opaque (byte-counted) | Opaque |

`object(C)` means: use the registered codec for C if there is one (§14.6). Otherwise read the header and run
C's op program.

### 14.5 Interpreter

**Coordinate system.** All map offsets are positions within (key header + payload) (§4.1). The writer
therefore starts its position counter at `KeyLen`, the length of the key header the payload will sit behind.

```
read_key(buffer, KeyLen, class):
  map ← {1: TOP}            # TKey registers the top-level object at offset 1 (TBufferIO::MapObject default)
  return read_object(class, end_hint = len(buffer), holder = TOP); require position == len(buffer)

read_object(C, end_hint, holder):
  start ← pos
  try:
    if registry has C: return registry[C].read()
    (version, counted, checksum, end) ← read_header()
    for op in program(C): holder.field[op.name] ← read_op(op, holder)
    require pos == end (if counted)
    return holder
  on any decoding error:
    pos ← start
    end ← (byte count at start) or end_hint            # end_hint = the enclosing pointer's byte count
    if none: fail                                      # truly undelimited → cannot recover
    return Opaque(C, bytes[start:end])

read_tagged():
  word ← u32; if 0 → Null
  if word lacks 0x40000000 or is 0xFFFFFFFF → tag = word (no count) else (end, tag ← u32)
  if tag lacks 0x80000000 → return map[tag] if present else Unresolved(tag)
  class ← new class name (register at tag_pos+2) or map_class[tag & ~0x80000000]
  node ← new Object(class); map[count_pos+2] ← node        # BEFORE content: self/parent references
  read_object(class, end_hint = end, holder = node)
```

```
write_key(object, KeyLen):
  positions start at KeyLen; obj_map ← {object: 1}; class_map ← {}
  write_object(object)

write_object(o):
  Opaque → copy bytes, class tags re-pointed, or refuse (§14.9);  registry has o.class → registry write
  else: reserve 4 bytes if o.counted; write version (+checksum if foreign); run program; back-patch the count

write_tagged(p):
  Null → u32 0;  Unresolved → u32 raw tag;  o in obj_map → u32 obj_map[o]
  else: reserve count; class tag (new: 0xFFFFFFFF + name + NUL, register at tag_pos+2 | known: idx|0x80000000)
        obj_map[o] ← count_pos + 2;  write_object(o);  back-patch the count
```

Byte identity follows from this structure: the same traversal emits the same first-occurrence class tags and
the same back-references, and the stored header metadata, raw bytes and wrapper versions restore everything
else.

### 14.6 Codec registry

The registry maps a class name (optionally with a version range) to a read/write pair operating on the value
model.

- **Required entries:** the bootstrap classes of §4.4 (`TObject`, `TNamed`, `TObjString`, `TList`/`THashList`,
  `TObjArray`, `TStreamerInfo` and the element classes) and the A.2 classes (`TArray*`, `TDatime`,
  `TClonesArray` in both modes, `TMap`, `TRefArray`, and the `ROOT::RNTuple` anchor with its trailing XXH3).
- **Recommended entries** (otherwise Opaque, per A.3): the remaining A.2 classes, `TQObject`, `TCanvas`,
  `TMatrixTSym<T>`, `RooRealVar`, `RooLinkedList`, `RooRefArray`, `RooWorkspace::CodeRepo`, and the embedded
  `TBasket`. Member-wise collections and `kStreamLoop` members are part of the interpreter (§6.5, §6.6,
  §14.11), not the registry.

**Lookup order:**
1. A registered codec.
2. The schema program, verified against the byte count.
3. Opaque.

Step 2 is what makes unknown custom streamers safe: a file never says whether a custom `Streamer` follows its
`TStreamerInfo` (A.3). Over one object per family of Appendix A, steps 1–2 decode all 113 keys completely,
including the member-wise collection in `TEfficiency` and the `kStreamLoop` members of `TH2Poly` and `TPie`
[obs].

### 14.7 Schemas for writing

1. **From an input file:** exact. Use for read-modify-write and copying.
2. **From bundled snapshots:** `TStreamerInfo` values exported once from a ROOT release and shipped with the
   implementation (A.5 lists those of ROOT 6.42.00). Writing with ROOT's own class names, versions and checksums lets ROOT readers match
   the objects to their compiled classes. The `TH1D` of §14.8 is created this way.
3. **From user type definitions:** the implementation generates the schema (element list, type codes per
   §5.4, title comments for ranges and counters) and a class version. For a new class it MUST also produce a
   checksum, computed with the §5.5 algorithm. That makes it match ROOT's value for the same layout.

On output the writer MUST emit, in the StreamerInfo record, the **closure** of the classes it serialized
through schemas: every class, its bases, and its member classes. Hand-written-only classes need no entry
(A.4). A re-encoded StreamerInfo record written with rewritten objects lets ROOT read all
of them [obs].

### 14.8 Creating objects

`default(C)` builds an Object whose members follow C's program:

| Member kind | Default |
|---|---|
| Numbers | 0 |
| Strings | `""` |
| `bool` | the byte 0 |
| Reduced | the raw zero of its mode |
| Counted arrays | null |
| Inline objects | `default` of their class, recursively |
| Pointers | Null |
| Collections | empty, with the writer's wrapper version |
| Registry classes | their documented empty value, e.g. an empty `TList` or a `TArrayD` with *n* = 0 |

The codec knows layouts, **not semantics**. The caller sets the class invariants. For the `TH1D` built in
[obs], that meant:
- name and title (in the `TNamed` base);
- `fNcells = nbins + 2`;
- the three `TAxis` objects (`fNbins`, `fXmin`, `fXmax`, name);
- the `TArrayD` base values, including the under- and overflow bins;
- `fEntries` and `fTsumw`;
- `fMaximum = fMinimum = −1111` (ROOT's "unset" marker).

ROOT then read 4 bins with contents 1, 2.5, 4 and `GetEntries() == 8`.

### 14.9 Limits

| Limit | Consequence | Rule |
|---|---|---|
| **Opaque bytes are position-dependent** when they contain back-references (map offsets are key-relative) | Moving them to a different offset (a different `KeyLen`, or different bytes before them) silently corrupts their references. | **Class tags** can be recognised, and rewritten for the new position: a byte count that fits the bytes, then `position \| 0x80000000` of a class named earlier in the key behind a byte count of its own, then a byte count exactly 8 less than the first. Fewer signs are not enough: a `double` between 2 and 32 starts like a byte count. **Object references** are plain integers: one that is the position of an object in the key MUST be written only where that object is at the same position, and refused otherwise. Any four bytes may be one: those of a `TObject` header look like a small position (`00 00 02 00`, 512), but two integers and a pointer look like such a header. Not detected: position 1 (the key's object), and a class tag without a byte count. |
| **Objects holding file offsets** (`TTree`/`TBranch` `fBasketSeek`, `TDirectory` records, RNTuple anchor seeks) | They round-trip byte-identically but point into the *original* file. | Copy them together with the data they point to, relocating the offsets, or rebuild them (§7, §8). They are therefore not relocatable by the codec alone. |
| **Classes with custom streamers not in A.2** (A.3) | Kept opaque, so their content cannot be edited. | Add registry codecs per class. |
| **Non-deterministic re-serialization** | ROOT's own re-serialization of a `TCanvas` differs between two reads of the *same* file. | Judge a rewritten canvas by its payload bytes, not by re-serializing it in ROOT. |
| **New anchors and new classes** | An anchor needs an XXH3-64 checksum computed by the writer; a new class needs a checksum (§14.7). | Implement XXH3-64 (§3.2) and the class checksum (§5.5). |

### 14.10 Observed properties (ROOT 6.42.00)

| Experiment | Result |
|---|---|
| Round trip of the StreamerInfo record (115 `TStreamerInfo`, rules list) | Byte-identical |
| Round trip of one key per family of Appendix A, 113 keys ( histograms incl. `TH2Poly`/`THn`, graphs, functions, splines, fit results, canvas and graphics primitives, styles, containers, `TRef`/`TRefArray`, physics vectors, top-level STL, geometry, RooFit datasets and fit results, trees, RNTuple anchor) | **113/113 byte-identical and fully decoded** |
| Member-wise collections (§14.11) | Values equal ROOT's view; byte-identical re-encode; converting to object-wise is **byte-identical to ROOT's own object-wise output**; an edited member-wise object (a `Hit` built from its schema, appended, plus a new map entry and tag) is read correctly by ROOT |
| Relocatable objects (73) rewritten into a new file written per §10 | Every payload equal to the original's; ROOT opens the file with no warnings or recovery; **71/71** ROOT re-serializations identical (`TCanvas` and `TGeoManager` excluded, §14.9) |
| `TH1D` created from its schema | ROOT reads the expected bins, entries and axis |
| `TH1F` read, renamed and edited | ROOT reads the new name and the edited bin |

### 14.11 Member-wise collections

The member-wise layout is in §6.5. The interpreter implements it with two extra operations on a *list* of
objects instead of a single object.

```
flatten(C):                                  # the member order of a member-wise element
  for op in program(C):
     if op is base(B) and B ≠ TObject and B has a schema: yield flatten(B) with path + [B]
     else: yield (op, path)

value_class(collection type):
  vector<T>, list<T>, deque<T>, set<T>, …      → T
  map<K,V>, multimap<K,V>, unordered_*       → pair<K,V>
  schema ← lookup by normalised name; if none and pair<K,V>: synthesise [first: op(K), second: op(V)]

read_stl_memberwise(op):                      # after the [count][version|0x4000] header
  vver ← Int16; checksum ← UInt32 if vver ≤ 0
  for each collection (1 or the fixed-array length):
     n ← Int32; elements ← n new Objects of the value class (version vver, or its schema's version)
     if n > 0: read_members(elements, flatten(value class))
     if the value class is pair<…>: elements ← [(e.first, e.second)], unwrapping string/collection nodes

read_members(elements, flat):
  for (op, path) in flat:
     targets ← [e at path for e in elements]      # nested base Objects are created on demand
     if op is stl or stdstring:  (v, end) ← one [count][version]; for t in targets: t.field ← Collection(v, body)
     else:                       for t in targets: t.field ← read_op(op, t)
```

Writing mirrors this exactly:
- emit `version | 0x4000`, then the value-class version (+ checksum);
- for each collection, `Int32 n` and the members in `flatten` order;
- emit one shared header for each collection or string member, with the version stored on the first element.

**Switching storage modes.**
- To convert member-wise to object-wise, clear the mode on the node. The writer then emits each element as a
  full object and each `pair` element as a full object with version 0 + checksum. The checksum is taken from
  the collection's metadata, or else from the pair's `TStreamerInfo`; a writer MUST NOT emit a pair element
  without it, because ROOT rejects checksum 1 [obs].
- To convert object-wise to member-wise, set the value class, its version and checksum.

**Observed properties** (ROOT 6.42) [obs]:
- `vector<Hit>`, empty `vector<Hit>`, `map<int,Hit>` (value class without `TStreamerInfo`),
  `vector<pair<int,string>>`, `list<Hit>` and `vector<Hit>[2]` all decode to ROOT's values.
- The member-wise re-encode is byte-identical.
- The object-wise conversion is byte-identical to what ROOT writes with `SetStreamMemberWise(kFALSE)`.
- The edited object reads correctly in ROOT.

---

## Appendix A. The object catalogue: what a reader and a writer must handle

This appendix lists every kind of object an implementation meets in practice and how each is encoded. It also
says which classes can be decoded **generically** from the file's own `TStreamerInfo` (§6) and which need
**hand-written** code.

**Where the classification comes from.** It is observed, not assumed: ROOT 6.42.00 wrote one object of each
common family, and each key was decoded by the §6 rules alone, which had to consume every key byte-for-byte
[obs]. The tables in A.5 record the result.

**Why measuring is necessary.** A file does **not** record whether a class's custom `Streamer` follows its
`TStreamerInfo`. `TH1` has a hand-written `Streamer` whose current versions are layout-compatible;
`RooLinkedList` has one whose bytes do not match its `TStreamerInfo` (it omits the byte count and the
`_hashThresh` member). Only a known list, or trying the layout
and checking it against the byte count, can tell them apart (A.3).

### A.1 Required object set by conformance level

| Level | Must read (and, for writers, write) | Encoding |
|---|---|---|
| **C0 container** (not classes) | File header; `TKey` header; `TFile`/`TDirectory` record; keys-list record; `TFree` list; StreamerInfo key; `TBasket` key header; `RBlob` key | §2, §3 |
| **C1 bootstrap**, always hand-written | `TObject`, `TString` (as a member), `TNamed`, `TList`, `THashList` (same bytes as `TList`), `TObjArray`, `TObjString`, `TStreamerInfo`, and the 11 persistent `TStreamerElement` subclasses: `TStreamerBase`, `TStreamerBasicType`, `TStreamerBasicPointer`, `TStreamerLoop`, `TStreamerObject`, `TStreamerObjectAny`, `TStreamerObjectPointer`, `TStreamerObjectAnyPointer`, `TStreamerString`, `TStreamerSTL`, `TStreamerSTLstring` | §4.4, §5 |
| **C2 hand-written support classes** | `TArrayC`, `TArrayS`, `TArrayI`, `TArrayL`, `TArrayL64`, `TArrayF`, `TArrayD`, `TDatime`, `TClonesArray`, `TMap`, `TRefArray`, `TRef`, and an embedded `TBasket` | A.2 |
| **C2 generic** | Every other class with a `TStreamerInfo` in the file. A.5.1 lists the verified ones: histograms `TH1*`/`TH2*`/`TH3*`, `TProfile*`, `THnSparse`, `THStack`, `TEfficiency`; graphs `TGraph*` and `TMultiGraph`; `TF1`, `TF2`, `TFormula`; `TPaveText`, `TLegend`, `TLatex`; `TMacro`, `TParameter<T>`, `TBits`, `TVectorT`, `TMatrixT`; `TProcessID`; RooFit classes; and so on. | §6 |
| **C3 TTree** | `TTree`, `TNtuple`, `TNtupleD`, `TBranch`, `TBranchElement`, `TBranchRef`, `TLeaf`, `TLeafB`/`S`/`I`/`L`/`F`/`D`/`C`/`O`/… (`TLeafX`), `TLeafElement`, `ROOT::TIOFeatures`, `TRefTable`, and baskets | §7, A.5 |
| **C4 RNTuple** | `ROOT::RNTuple` (anchor, A.2) and its `RBlob` payloads | §8 |

All C3 classes decode exactly through their `TStreamerInfo` [obs], observed as part of a `TTree` with
`/I`, `[n]/F`, `/D`, `/C` and `/O` leaves, `vector<float>`, `vector<vector<float>>`, `std::string` and a
`TClonesArray` branch, and as part of a `TNtuple` and a `TNtupleD` [obs].

### A.2 Hand-written encodings

All are big-endian. "Header" means `[count|0x40000000][Int16 version]` (§4.2). Sources: the named
`::Streamer` at v6-42-00 [src]; each was observed to decode exactly [obs] unless marked.

| Class | Bytes |
|---|---|
| `TArrayC`/`S`/`I`/`L`/`L64`/`F`/`D` | **No header.** `Int32 n`, then *n* values of 1/2/4/8/8/4/8 bytes (`TArrayD::Streamer`: `b << fN; WriteFastArray`). They appear as bases (`TH1D : TH1, TArrayD`) and as members. |
| `TDatime` | **No header.** `UInt32` packed date (§1, `TDatime::Streamer`). |
| `TList`, `THashList` | §4.4 (version 5). `THashList` uses `TList`'s streamer. |
| `TObjArray` | §4.4 (version 3). |
| `TMap` | Header, `TObject`, `TString` name, `Int32 n`, then *n* × (key tagged pointer, value tagged pointer) (`TMap::Streamer`). |
| `TClonesArray` | Header, `TObject`, `TString` name, `TString "Class;version"`, `Int32 n` (a negative value means \|n\| in old files), `Int32 fLowerBound`. Then **one of two layouts**, chosen by the `TObject` bit `kBypassStreamer = 0x1000` in the `fBits` just read: **member-wise** (bit set, the default): for each element of the class's `TStreamerInfo`, that member for all *n* objects in turn. **Object-wise**: for each object, `Int8` (0 = empty slot), then the object with its own header. Old files and `TF1`/`TFormula` updaters have extra read paths in `TClonesArray::Streamer`. |
| `TRefArray` | Header, `TObject`, `TString` name, `Int32 n`, `Int32 fLowerBound`, `UInt16 pidf` (process-ID index), then *n* `UInt32` unique IDs. (From `TRefArray::Streamer`; not observed.) |
| `TRef` | **No header.** A bare `TObject`, whose `fUniqueID` is the referenced object's ID. Then, if `fBits` has `kHasUUID` (`0x20`), a `TString` UUID; otherwise a `UInt16` process-ID index (`pidf`). [obs] |
| Top-level STL object | **No header.** `Int32 n` + elements (§6.5). [obs] |
| Top-level `std::string` (key class `string`) | **No header.** The `TString` form: 1-byte length (255 → `Int32` length), then the bytes. [obs] |
| `TProcessID` | Generic (`TNamed`). Written as a key named `ProcessID<n>` when `TRef`/`TRefArray`/`TBranchRef` are used. `pidf` values index these keys. |
| Embedded `TBasket` | When a basket was not flushed, a full `TBasket` object sits inside `TBranch::fBaskets`. It consists of: the `TKey` fields (`Nbytes`, version, `ObjLen`, datime, `KeyLen`, cycle, seek key and seek directory, each 4 or 8 bytes, then class name, name and title); the basket header (`Int16` version, `fBufferSize`, `fNevBufSize`, `fNevBuf`, `fLast`, `Int8` flag); when `flag % 10 ≠ 2` **and `fNevBuf` > 0**, the entry offsets (`Int32 n` + *n* `Int32`; an empty basket has none, whatever its flag: observed in a ROOT 4.00 file with `flag` 11); when `flag > 40`, the displacements; then, when `flag == 1` or `> 10`, `fLast` bytes of buffer (`TBasket::Streamer`). [obs] |
| `ROOT::RNTuple` (anchor) | Header (class version 2), `UInt16` epoch, major, minor and patch, 7 × `UInt64` (seek, nbytes and length for header and footer, then `MaxKeySize`), then an 8-byte XXH3 checksum **after** the byte-counted object. The key payload is stored uncompressed (§8.1) [obs]. |
| `TUUID` (as a member) | Generic: its `TStreamerInfo` (version 1: `fTimeLow`, `fTimeMid`, `fTimeHiAndVersion`, `fClockSeqHiAndReserved`, `fClockSeqLow`, `fNode[6]`) describes it, and it has a `[count][version]` header. This differs from the header and directory records, which use the 2-byte-version + 16-byte form. [obs] |
| `TChainElement` | Header (version 2); `TNamed`; `Int64 fEntries`; `Int32 fNPackets`, `fPacketSize`, `fStatus`. Its dictionary uses an old-style generated streamer, so **no `TStreamerInfo` is written for it** [obs]. |
| `TTreeIndex` | Header (version 2); the `TVirtualIndex` base (a full object: header, `TNamed`); `TString fMajorName`, `fMinorName`; `Int64 fN`; then **three bare arrays** of *n* `Int64`: `fIndexValues`, `fIndexValuesMinor`, `fIndex` (no flag byte, unlike a `//[n]` member). Version 1 has no minor array (`TTreeIndex::Streamer`) [obs]. |
| `TQObject` | **Nothing.** `TQObject::Streamer` reads and writes zero bytes, so as a base (of `TVirtualPad`, for example) it occupies no bytes and has no header. [obs] |
| `TCanvas` | **No `TStreamerInfo` is written for it.** Header; the `TPad` base as a full object (its generic encoding, `TPad::Streamer` being `WriteClassBuffer`); `TString fDISPLAY`; `Int32 fDoubleBuffer`; `Bool fRetained`; `Float32` `fXsizeUser`, `fYsizeUser`, `fXsizeReal`, `fYsizeReal`; `Int32` window top x, top y; `UInt32` window width, height; `UInt32 fCw`, `fCh`; `TAttCanvas fCatt` as a full object; `Bool` kMoveOpaque, kResizeOpaque; `Int16 fHighLightColor`; `Bool` fBatch, kShowEventStatus, kAutoExec, kMenuBar (`TCanvas::Streamer`, version 8). On writing, ROOT temporarily adds the colour table (`ListOfColors`) and a `CurrentColorPalette` `TObjArray` to `fPrimitives`; readers find them there. Sub-pads are `TPad` objects in `fPrimitives`. [obs] |
| `TMatrixTSym<T>` | **No header of its own.** The `TMatrixTBase<T>` base as a full object (header + its generic members: `fNrows`, `fNcols`, `fRowLwb`, `fColLwb`, `fNelems`, `fNrowIndex`, `fTol`), then the **upper triangle** row by row: row *i* holds `fNcols − i` values of T, starting at the diagonal. The lower triangle is the mirror image (`TMatrixTSym::Streamer`). [obs] |
| `RooRealVar` | Header; the `RooAbsRealLValue` base as a full object; `Float64` `_error`, `_asymErrLo`, `_asymErrHi`; `_binning` as a tagged pointer; then a full `RooRealVarSharedProperties` object (version ≥ 4; `RooRealVar::Streamer`). No `TStreamerInfo` of `RooRealVar` is written. [obs] |
| `RooLinkedList` | **Version without byte count** (`Int16` only); `TObject`; `Int32 n`; *n* tagged pointers; `TString _name` (`RooLinkedList::Streamer`; versions 2–3 also have the name, version 1 none). A `TStreamerInfo` is written but the bytes do not follow it. [obs] |
| `RooRefArray` | Header, then a full `TRefArray` (above) holding the same objects (`RooRefArray::Streamer`). [obs] |
| `RooWorkspace::CodeRepo` | Header; `UInt32 n` then *n* × (`TString` class name, `TString` `_hext`, `_hfile`, `_cxxfile`); `UInt32 n` then *n* × (`TString` class, `TString` `_baseName`, `_fileBase`); `UInt32 n` then *n* × (`TString` name, `TString` `_hname`, `_hfile`) (the third group only in version 2) (`RooWorkspace::CodeRepo::Streamer`). [obs] |
| Classes whose hand-written `Streamer` calls `WriteClassBuffer` | Generic (§6): their bytes follow their `TStreamerInfo` for current versions. Observed: `TH1` and subclasses, `TPad`, `TVirtualPad`, `TAttPad`, `TSpline`/`TSpline3`/`TSpline5`, `TMatrixTBase`, `RooWorkspace`, `RooFitResult`, `RooAbsArg`, `RooCategory` (version ≥ 3) [obs]. Their older versions have hand-written read paths in the same function; ⚠ those old layouts are specified by the source only. |

### A.3 Exceptions to generic decoding

With §6.6 (`kStreamLoop`) and the A.2 layouts, every object of every family in A.5 decodes completely and
re-encodes byte-identically [obs]. The remaining exceptions are:

| Case | What happens | Reader rule |
|---|---|---|
| A member of type 500 (`kStreamer`) | Bytes produced by a private member streamer function (§6.6). | Implement it per class, or skip by the byte count. |
| A class with a hand-written `Streamer` not listed in A.2 | The file does not say whether the bytes follow the `TStreamerInfo`. | Try the `TStreamerInfo`; if the decoder does not land exactly on the byte count, skip the object by its byte count. |
| Back-references into skipped objects | After skipping an opaque object, later pointers may reference objects inside it. | Treat them as unresolved, not as corruption. |
| Older versions of the A.2 classes | Hand-written read paths for old versions (for example `TPad` ≤ 5, `RooRealVar` 1–3, `RooCategory` 1–2). | Follow the class's `Streamer` source, or skip by the byte count. |

`TEfficiency::fBeta_bin_params` (`vector<pair<double,double>>`) is stored **member-wise** (§6.5) and
`TGeoManager` contains a member-wise `map<string,double>`; both decode fully with §6.5 [obs].

### A.4 Writer obligations by family

| Family | A writer MUST |
|---|---|
| Any object | Emit the A.2/§4.4 encoding for hand-written classes, the §6 encoding for everything else, byte counts on every header, and the class-tag and object map (§4.3). |
| StreamerInfo | Write a `TStreamerInfo` for every non-bootstrap class it serialized, including **base classes and member classes**, in dependency order. ROOT 6.42 writing a single `TH1F` records `TNamed`, `TObject`, `THashList`, `TList`, `TSeqCollection`, `TCollection`, `TH1F`, `TH1`, `TAttLine`, `TAttFill`, `TAttMarker`, `TAxis`, `TAttAxis` and `TString`; it writes none for the `TArrayF` base. Use ROOT's class versions and checksums (A.5.1) when writing classes ROOT knows, so ROOT readers match them to their compiled layouts. |
| Builtin-only files | May write an empty StreamerInfo `TList` if every object is a class ROOT has compiled (`TObjString`, `TNamed`, `TH1F`, …). ROOT reads such a file without warnings [obs]. Third-party readers still need the infos, so writing them is recommended. |
| Histograms | `TH1` version 8 and `TH1F` version 3. `TAxis` contains `TArrayD fXbins` (hand-written) and `fLabels`/`fModLabs` (tagged pointers, may be null). `fFunctions` is a `TList*`, normally an empty `TList`. See A.5.2. |
| TTree | All of §7; leaves shared by back-reference between `TTree::fLeaves` and `TBranch::fLeaves`. |
| RNTuple | The anchor (A.2), uncompressed, plus the spec. |

### A.5 Class tables (ROOT 6.42.00)

#### A.5.1 Classes, versions and reader strategy

| Class | On-file version | Checksum | Custom `Streamer` | `TObject` | Reader strategy |
|---|---|---|---|---|---|
| `pair<string,int>` | 1 | `0x3a5a6572` | no | no | generic (§6); ⚠ not observed as a standalone object |
| `pair<string,string>` | 1 | `0x4fd9d742` | no | no | generic (§6); ⚠ not observed as a standalone object |
| `pair<string,vector<int> >` | 1 | `0x0b5fb752` | no | no | generic (§6); ⚠ not observed as a standalone object |
| `RooAbsArg` | 9 | `0xac4e121b` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooAbsBinning` | 2 | `0x74eaf448` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooAbsCategory` | 4 | `0xf68b6c74` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooAbsCategoryLValue` | 1 | `0x4c479e89` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooAbsCollection` | 3 | `0x587e637a` | no | yes | generic (§6) [obs] |
| `RooAbsData` | 7 | `0x5002c3c6` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooAbsDataStore` | 1 | `0x915de689` | no | yes | generic (§6) [obs] |
| `RooAbsLValue` | 1 | `0x016e81d1` | no | no | generic (§6) [obs] |
| `RooAbsPdf` | 5 | `0x69dcfc6a` | no | yes | generic (§6) [obs] |
| `RooAbsProxy` | 1 | `0x007a3002` | no | no | generic (§6) [obs] |
| `RooAbsReal` | 3 | `0xfc4567e6` | no | yes | generic (§6) [obs] |
| `RooAbsRealLValue` | 1 | `0x29aeb617` | no | yes | generic (§6) [obs] |
| `RooArgList` | 1 | `0x7ca9519a` | no | yes | generic (§6) [obs] |
| `RooArgProxy` | 1 | `0x32254b17` | no | yes | generic (§6) [obs] |
| `RooArgSet` | 1 | `0xb31cd45e` | no | yes | generic (§6) [obs] |
| `RooCategory` | 3 | `0x722bd6c2` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `RooChangeTracker` | 1 | `0x92a7e648` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooCollectionProxy<RooArgList>` | 1 | `0x3d9b49c2` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooDataHist` | 8 | `0x3e438f19` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooDataSet` | 2 | `0xb7085cf5` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooDirItem` | 1 | `0x0028c88e` | no | no | generic (§6) [obs] |
| `RooExpensiveObjectCache` | 2 | `0x9fcae9f1` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooFitResult` | 5 | `0x529fc1cf` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooGaussian` | 1 | `0x90df9423` | no | yes | generic (§6) [obs] |
| `RooLinkedList` | 3 | `0x2e6f421b` | yes | yes | **hand-written** (A.2): bytes do not follow the TStreamerInfo |
| `RooNumIntConfig` | 1 | `0x442d941f` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooPrintable` | 1 | `0x017097c5` | no | no | generic (§6) [obs] |
| `RooRealVar` | 10 | `0xac75578c` | yes | yes | **hand-written** (A.2): bytes do not follow the TStreamerInfo |
| `RooRealVarSharedProperties` | 2 | `0x73f71eaa` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooSharedProperties` | 1 | `0xbf5febf9` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `RooSTLRefCountList<RooAbsArg>` | 3 | `0xa86ea8ca` | no | no | generic (§6) [obs] |
| `ROOT::Fit::FitResult` | 1 | `0x9f988dce` | no | no | generic (§6) [obs] |
| `ROOT::Math::LorentzVector<ROOT::Math::PxPyPzE4D<double> >` | 1 | `0x5251e516` | no | no | generic (§6) [obs] |
| `ROOT::Math::PxPyPzE4D<double>` | 1 | `0x568bb968` | no | no | generic (§6) [obs] |
| `ROOT::RNTuple` | 2 | `0x4ba21bf5` | yes | no | custom Streamer; ⚠ generic compatibility not observed |
| `ROOT::TIOFeatures` | 1 | `0x1aa12f10` | no | no | generic (§6) [obs] |
| `RooTemplateProxy<RooAbsReal>` | 1 | `0x27862d5f` | no | yes | generic (§6) [obs] |
| `RooUniformBinning` | 1 | `0xe345f542` | no | yes | generic (§6) [obs] |
| `RooVectorDataStore` | 7 | `0xc04cd08c` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `RooVectorDataStore::RealVector` | 1 | `0x146077e4` | no | no | generic (§6) [obs] |
| `RooWorkspace` | 8 | `0xfaf23192` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TArray` | 1 | `0x007021b2` | yes | no | custom Streamer; ⚠ generic compatibility not observed |
| `TArrayD` | 1 | `0x7139ef34` | yes | no | **hand-written** (A.2) |
| `TArrayF` | 1 | `0x5a0bf6f1` | yes | no | **hand-written** (A.2) |
| `TArrow` | 1 | `0x19bc0bfc` | no | yes | generic (§6) [obs] |
| `TAtt3D` | 1 | `0x0000757a` | no | no | generic (§6) [obs] |
| `TAttAxis` | 4 | `0x5c6fff3e` | yes | no | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TAttBBox2D` | 0 | `0x002549fc` | no | no | generic (§6) [obs] |
| `TAttCanvas` | 1 | `0xf676633f` | no | no | generic (§6); ⚠ not observed as a standalone object |
| `TAttFill` | 2 | `0xffd92a92` | no | no | generic (§6) [obs] |
| `TAttLine` | 2 | `0x94074549` | no | no | generic (§6) [obs] |
| `TAttMarker` | 3 | `0x291d8bec` | no | no | generic (§6) [obs] |
| `TAttPad` | 4 | `0xa715f011` | yes | no | custom Streamer; ⚠ generic compatibility not observed |
| `TAttText` | 2 | `0x2c0902d2` | no | no | generic (§6) [obs] |
| `TAxis` | 10 | `0x5a496e70` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TBits` | 1 | `0x0e763c48` | no | yes | generic (§6) [obs] |
| `TBox` | 3 | `0x65c15337` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TBranch` | 13 | `0x10978aac` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TBranchElement` | 10 | `0xe74f5e63` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TBranchRef` | 1 | `0x2360b3fd` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TClonesArray` | 4 | `0xb6c0ca63` | yes | yes | **hand-written** (A.2) |
| `TCollection` | 3 | `0x57e3cb9c` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `TColor` | 2 | `0xd3187274` | no | yes | generic (§6) [obs] |
| `TCutG` | 2 | `0x406f471b` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TEfficiency` | 2 | `0x52931aeb` | no | yes | generic (§6) [obs] |
| `TEllipse` | 3 | `0x6c944fe5` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TEntryList` | 2 | `0x56a6120e` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TEntryListBlock` | 1 | `0xc72399a9` | no | yes | generic (§6) [obs] |
| `TEventList` | 4 | `0x96b39a7b` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TExec` | 1 | `0xe10b60fa` | no | yes | generic (§6) [obs] |
| `TF1` | 12 | `0x7223ffd8` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TF12` | 1 | `0x3866c7b7` | no | yes | generic (§6) [obs] |
| `TF1Parameters` | 1 | `0xd703028e` | no | no | generic (§6); ⚠ not observed as a standalone object |
| `TF2` | 4 | `0xb9b46e98` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TF3` | 3 | `0xd1effa8a` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TFitResult` | 0 | `0xb91ed75a` | no | yes | generic (§6) [obs] |
| `TFormula` | 14 | `0xc741b47d` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGeoAtt` | 1 | `0x85249946` | no | no | generic (§6) [obs] |
| `TGeoBBox` | 1 | `0x62f3c905` | no | yes | generic (§6) [obs] |
| `TGeoElement` | 3 | `0x73252dbd` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TGeoHMatrix` | 1 | `0x355f6fcb` | no | yes | generic (§6) [obs] |
| `TGeoIdentity` | 1 | `0xfab14644` | no | yes | generic (§6) [obs] |
| `TGeoManager` | 17 | `0xfa1c3892` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGeoMaterial` | 7 | `0x6951eff7` | no | yes | generic (§6) [obs] |
| `TGeoMatrix` | 1 | `0x1f5ffe11` | no | yes | generic (§6) [obs] |
| `TGeoMedium` | 1 | `0x79701a97` | no | yes | generic (§6) [obs] |
| `TGeoNode` | 2 | `0x38bbab83` | no | yes | generic (§6) [obs] |
| `TGeoNodeMatrix` | 1 | `0x313f3e45` | no | yes | generic (§6) [obs] |
| `TGeoParallelWorld` | 3 | `0x81fb24be` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TGeoShape` | 2 | `0x22d8f60f` | no | yes | generic (§6) [obs] |
| `TGeoVolume` | 7 | `0x8620e0b6` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGeoVoxelFinder` | 4 | `0xc0320f42` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `TGraph` | 5 | `0xb932984f` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGraph2D` | 1 | `0x84746450` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGraph2DErrors` | 1 | `0xca21f9c3` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGraphAsymmErrors` | 3 | `0x206d5315` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGraphBentErrors` | 1 | `0xfea98f09` | no | yes | generic (§6) [obs] |
| `TGraphErrors` | 3 | `0xbdadb119` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TGraphMultiErrors` | 1 | `0xb3a16708` | no | yes | generic (§6) [obs] |
| `TGraphPolar` | 1 | `0xbbf136e7` | no | yes | generic (§6) [obs] |
| `TGraphPolargram` | 1 | `0x470d5981` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TH1` | 8 | `0x1c3740c4` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TH1C` | 3 | `0x36f6e4ad` | no | yes | generic (§6) [obs] |
| `TH1D` | 3 | `0xf9b1569f` | no | yes | generic (§6) [obs] |
| `TH1F` | 3 | `0xe2939644` | no | yes | generic (§6) [obs] |
| `TH1I` | 3 | `0x627564f6` | no | yes | generic (§6) [obs] |
| `TH1S` | 3 | `0x8c4d9dcb` | no | yes | generic (§6) [obs] |
| `TH2` | 5 | `0x0182347f` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TH2D` | 4 | `0x7fba82f0` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TH2F` | 4 | `0x689cc295` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TH2Poly` | 3 | `0xbc566968` | no | yes | generic (§6) [obs] |
| `TH2PolyBin` | 1 | `0x8fb3de7c` | no | yes | generic (§6) [obs] |
| `TH3` | 6 | `0x42d2445f` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TH3D` | 4 | `0x64b9ff86` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TH3F` | 4 | `0x4d9c3f2b` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `THashList` | 0 | `0xcc7e49c1` | yes | yes | **hand-written** (A.2) |
| `THn` | 1 | `0xbdc95b4f` | no | yes | generic (§6) [obs] |
| `THnBase` | 1 | `0x0b6a074c` | no | yes | generic (§6) [obs] |
| `THnSparse` | 3 | `0x8f213c85` | no | yes | generic (§6) [obs] |
| `THnSparseArrayChunk` | 1 | `0xebfcfc89` | no | yes | generic (§6) [obs] |
| `THnSparseT<TArrayD>` | 1 | `0x36fce850` | no | yes | generic (§6) [obs] |
| `THnT<double>` | 1 | `0xc86b5b2b` | no | yes | generic (§6) [obs] |
| `THStack` | 2 | `0x725e8515` | no | yes | generic (§6) [obs] |
| `TKDE` | 3 | `0xca2d5094` | no | yes | generic (§6) [obs] |
| `TLatex` | 2 | `0xef2c5136` | no | yes | generic (§6) [obs] |
| `TLeaf` | 2 | `0x6d1e8152` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TLeafC` | 1 | `0xfbe3b2f3` | no | yes | generic (§6) [obs] |
| `TLeafD` | 1 | `0x118e8776` | no | yes | generic (§6) [obs] |
| `TLeafElement` | 1 | `0xa04f8893` | no | yes | generic (§6) [obs] |
| `TLeafF` | 1 | `0x3add9d72` | no | yes | generic (§6) [obs] |
| `TLeafI` | 1 | `0x7e6aae19` | no | yes | generic (§6) [obs] |
| `TLeafO` | 1 | `0x02ae48d3` | no | yes | generic (§6) [obs] |
| `TLegend` | 3 | `0x2a66ff20` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TLegendEntry` | 1 | `0x3ffbb1bf` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TLine` | 3 | `0x2a08f634` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TList` | 5 | `0x69c5c3bb` | yes | yes | **hand-written** (A.2) |
| `TLorentzVector` | 4 | `0xe3dec1a1` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TMacro` | 1 | `0x38ddb9bd` | no | yes | generic (§6) [obs] |
| `TMarker` | 3 | `0xc553c0fe` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TMatrixT<double>` | 4 | `0x080d139c` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TMatrixTBase<double>` | 5 | `0x8b1ac221` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TMultiGraph` | 2 | `0xe0893cd5` | no | yes | generic (§6) [obs] |
| `TNamed` | 1 | `0xdfb74a3c` | no | yes | generic (§6) [obs] |
| `TNDArray` | 2 | `0x8c8e74d3` | no | yes | generic (§6) [obs] |
| `TNDArrayT<double>` | 2 | `0x24903f36` | no | yes | generic (§6) [obs] |
| `TNtuple` | 2 | `0xb8a51cab` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TNtupleD` | 1 | `0x8de8d873` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TObjArray` | 3 | `0xa99e6552` | yes | yes | **hand-written** (A.2) |
| `TObject` | 1 | `0x901bc02d` | yes | yes | **hand-written** (A.2) |
| `TObjString` | 1 | `0x9c8e4800` | no | yes | generic (§6) [obs] |
| `TPad` | 13 | `0x136aa1a2` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `TParameter<double>` | 2 | `0x755b05d8` | no | yes | generic (§6) [obs] |
| `TParameter<int>` | 2 | `0xfe8557f8` | no | yes | generic (§6) [obs] |
| `TParameter<Long64_t>` | 2 | `0xd96d1750` | no | yes | generic (§6) [obs] |
| `TPave` | 3 | `0xb32728bf` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TPaveText` | 2 | `0x9cd2638d` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TPie` | 1 | `0x7eee78f5` | no | yes | generic (§6) [obs] |
| `TPieSlice` | 1 | `0xef2f30f3` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TPolyLine` | 3 | `0x8168f969` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TPolyMarker` | 4 | `0xd3eaa522` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TProcessID` | 1 | `0x2b7ef579` | no | yes | generic (§6) [obs] |
| `TProfile` | 7 | `0x4bedee54` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TProfile2D` | 8 | `0x36a142ac` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TProfile2Poly` | 2 | `0x60810c3f` | no | yes | generic (§6) [obs] |
| `TProfile2PolyBin` | 1 | `0x73cf9417` | no | yes | generic (§6) [obs] |
| `TProfile3D` | 8 | `0xf60c6814` | no | yes | generic (§6) [obs] |
| `TRefTable` | 3 | `0x8c895b85` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `TRotation` | 1 | `0x6e37c443` | no | yes | generic (§6) [obs] |
| `TScatter` | 2 | `0xc091e335` | no | yes | generic (§6) [obs] |
| `TSeqCollection` | 0 | `0xfc6c3bc6` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `TSpline` | 2 | `0xc2d78692` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TSpline3` | 2 | `0xd562861b` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TSpline5` | 2 | `0xd1889723` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TSplinePoly` | 2 | `0x83ea136a` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TSplinePoly3` | 1 | `0x2cd0ea19` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TSplinePoly5` | 1 | `0xda818a8c` | no | yes | generic (§6); ⚠ not observed as a standalone object |
| `TString` | 2 | `0x00017419` | yes | no | **hand-written** (A.2) |
| `TStyle` | 24 | `0xed851903` | no | yes | generic (§6) [obs] |
| `TText` | 3 | `0x3e81d43d` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TTree` | 20 | `0x7264e07f` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TUUID` | 1 | `0xd24ea15b` | no | no | generic (§6) [obs] |
| `TVector2` | 3 | `0x0089b7f4` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TVector3` | 3 | `0xabb6be1e` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TVectorT<double>` | 4 | `0x6a0d4caf` | yes | yes | generic (§6); the custom Streamer is layout-compatible [obs] |
| `TVirtualPad` | 3 | `0x28ece7b9` | yes | yes | custom Streamer; ⚠ generic compatibility not observed |
| `RooRefArray` | — | — | yes | — | **hand-written** (A.2); no TStreamerInfo written |
| `RooWorkspace::CodeRepo` | — | — | yes | — | **hand-written** (A.2); no TStreamerInfo written |
| `TCanvas` | — | — | yes | — | **hand-written** (A.2); no TStreamerInfo written |
| `TMatrixTSym<double>` | — | — | yes | — | **hand-written** (A.2); no TStreamerInfo written |

#### A.5.2 Member layouts (on-file order)

| Class | Members in on-file order (`name:kind`) |
|---|---|
| `pair<string,int>` | first:STL, second:int |
| `pair<string,string>` | first:STL, second:STL |
| `pair<string,vector<int> >` | first:STL, second:STL |
| `RooAbsArg` | TNamed:TNamed, RooPrintable:base, _serverList:any, _clientList:any, _clientListShape:any, _clientListValue:any, _proxyList:object, _boolAttrib:STL, _stringAttrib:STL, _valueDirty:bool, _shapeDirty:bool, _operMode:int, _fast:bool |
| `RooAbsBinning` | TNamed:TNamed, RooPrintable:base |
| `RooAbsCategory` | RooAbsArg:base, _currentIndex:int, _stateNames:STL, _insertionOrder:STL |
| `RooAbsCategoryLValue` | RooAbsCategory:base, RooAbsLValue:base |
| `RooAbsCollection` | TObject:TObject, RooPrintable:base, _list:STL, _ownCont:bool, _name:TString, _allRRV:bool |
| `RooAbsData` | TNamed:TNamed, RooPrintable:base, storageType:int, _vars:object, _dstore:object*, _ownedComponents:STL, _globalObservables:object* |
| `RooAbsDataStore` | TNamed:TNamed, RooPrintable:base, _vars:object, _cachedVars:object, _doDirtyProp:bool |
| `RooAbsLValue` |  |
| `RooAbsPdf` | RooAbsReal:base, _rawValue:double, _errorCount:int, _traceCount:int, _negCount:int, _selectComp:bool, _normRange:TString |
| `RooAbsProxy` |  |
| `RooAbsReal` | RooAbsArg:base, _plotMin:double, _plotMax:double, _plotBins:int, _value:double, _unit:TString, _label:TString, _forceNumInt:bool, _specIntegratorConfig:object* |
| `RooAbsRealLValue` | RooAbsReal:base, RooAbsLValue:base |
| `RooArgList` | RooAbsCollection:base |
| `RooArgProxy` | TNamed:TNamed, RooAbsProxy:base, _owner:object*, _arg:object*, _valueServer:bool, _shapeServer:bool, _isFund:bool, _ownArg:bool |
| `RooArgSet` | RooAbsCollection:base |
| `RooCategory` | RooAbsCategoryLValue:base, _rangesPointerForIO:STL* |
| `RooChangeTracker` | RooAbsReal:base, _realSet:object, _catSet:object, _realRef:STL, _catRef:STL, _checkVal:bool |
| `RooCollectionProxy<RooArgList>` | RooArgList:base, RooAbsProxy:base, _owner:object*, _defValueServer:bool, _defShapeServer:bool |
| `RooDataHist` | RooAbsData:base, RooDirItem:base, _arrSize:counter, _idxMult:STL, _wgt:double*[n], _errLo:double*[n], _errHi:double*[n], _sumw2:double*[n], _binv:double*[n], _curIndex:ULong64 |
| `RooDataSet` | RooAbsData:base, RooDirItem:base, _varsNoWgt:object, _wgtVar:object* |
| `RooDirItem` |  |
| `RooExpensiveObjectCache` | TObject:TObject, _nextUID:int, _map:STL |
| `RooFitResult` | TNamed:TNamed, RooPrintable:base, RooDirItem:base, _status:int, _covQual:int, _numBadNLL:int, _minNLL:double, _edm:double, _constPars:object*, _initPars:object*, _finalPars:object*, _CM:object*, _VM:object*, _GC:object*, _statusHistory:STL |
| `RooGaussian` | RooAbsPdf:base, x:object, mean:object, sigma:object |
| `RooLinkedList` | TObject:TObject, _hashThresh:int, _size:int, _name:TString |
| `RooNumIntConfig` | TObject:TObject, RooPrintable:base, _epsAbs:double, _epsRel:double, _printEvalCounter:bool, _method1D:object, _method2D:object, _methodND:object, _method1DOpen:object, _method2DOpen:object, _methodNDOpen:object, _configSets:object |
| `RooPrintable` |  |
| `RooRealVar` | RooAbsRealLValue:base, _error:double, _asymErrLo:double, _asymErrHi:double, _binning:object* |
| `RooRealVarSharedProperties` | RooSharedProperties:base, _altBinning:STL |
| `RooSharedProperties` | TObject:TObject, _uuid:any |
| `RooSTLRefCountList<RooAbsArg>` | _storage:STL, _refCount:STL |
| `ROOT::Fit::FitResult` | fValid:bool, fNormalized:bool, fNFree:uint, fNdf:uint, fNCalls:uint, fStatus:int, fCovStatus:int, fVal:double, fEdm:double, fChi2:double, fFixedParams:STL, fBoundParams:STL, fParamBounds:STL, fParams:STL, fErrors:STL, fCovMatrix:STL, fGlobalCC:STL, fMinosErrors:STL, fMinimType:STL, fParNames:STL |
| `ROOT::Math::LorentzVector<ROOT::Math::PxPyPzE4D<double> >` | fCoordinates:any |
| `ROOT::Math::PxPyPzE4D<double>` | fX:double, fY:double, fZ:double, fT:double |
| `ROOT::RNTuple` | fVersionEpoch:ushort, fVersionMajor:ushort, fVersionMinor:ushort, fVersionPatch:ushort, fSeekHeader:ULong64, fNBytesHeader:ULong64, fLenHeader:ULong64, fSeekFooter:ULong64, fNBytesFooter:ULong64, fLenFooter:ULong64, fMaxKeySize:ULong64 |
| `ROOT::TIOFeatures` | fIOBits:uchar |
| `RooTemplateProxy<RooAbsReal>` | RooArgProxy:base |
| `RooUniformBinning` | RooAbsBinning:base, _xlo:double, _xhi:double, _nbins:int, _binw:double |
| `RooVectorDataStore` | RooAbsDataStore:base, _varsww:object, _wgtVar:object*, _realStoreList:STL, _realfStoreList:STL, _catStoreList:STL, _sumWeight:double, _sumWeightCarry:double, _currentWeightIndex:ULong64 |
| `RooVectorDataStore::RealVector` | _vec:STL, _nativeReal:object*, _real:object*, _tracker:object* |
| `RooWorkspace` | TNamed:TNamed, _uuid:any, _classes:object, _allOwnedNodes:object, _dataList:object, _embeddedDataList:object, _views:object, _snapshots:object, _genObjects:object, _studyMods:object, _namedSets:STL, _eocache:object |
| `TArray` | fN:counter |
| `TArrayD` | TArray:base, fArray:double*[n] |
| `TArrayF` | TArray:base, fArray:float*[n] |
| `TArrow` | TLine:base, TAttFill:base, fAngle:float, fArrowSize:float, fOption:TString |
| `TAtt3D` |  |
| `TAttAxis` | fNdivisions:int, fAxisColor:short, fLabelColor:short, fLabelFont:short, fLabelOffset:float, fLabelSize:float, fTickLength:float, fTitleOffset:float, fTitleSize:float, fTitleColor:short, fTitleFont:short |
| `TAttBBox2D` |  |
| `TAttCanvas` | fXBetween:float, fYBetween:float, fTitleFromTop:float, fXdate:float, fYdate:float, fAdate:float |
| `TAttFill` | fFillColor:short, fFillStyle:short |
| `TAttLine` | fLineColor:short, fLineStyle:short, fLineWidth:short |
| `TAttMarker` | fMarkerColor:short, fMarkerStyle:short, fMarkerSize:float |
| `TAttPad` | fLeftMargin:float, fRightMargin:float, fBottomMargin:float, fTopMargin:float, fXfile:float, fYfile:float, fAfile:float, fXstat:float, fYstat:float, fAstat:float, fFrameFillColor:short, fFrameLineColor:short, fFrameFillStyle:short, fFrameLineStyle:short, fFrameLineWidth:short, fFrameBorderSize:short, fFrameBorderMode:int |
| `TAttText` | fTextAngle:float, fTextSize:float, fTextAlign:short, fTextColor:short, fTextFont:short |
| `TAxis` | TNamed:TNamed, TAttAxis:base, fNbins:int, fXmin:double, fXmax:double, fXbins:any, fFirst:int, fLast:int, fBits2:ushort, fTimeDisplay:bool, fTimeFormat:TString, fLabels:object*, fModLabs:object* |
| `TBits` | TObject:TObject, fNbits:uint, fNbytes:uint, fAllBits:uchar*[n] |
| `TBox` | TObject:TObject, TAttLine:base, TAttFill:base, TAttBBox2D:base, fX1:double, fY1:double, fX2:double, fY2:double |
| `TBranch` | TNamed:TNamed, TAttFill:base, fCompress:int, fBasketSize:int, fEntryOffsetLen:int, fWriteBasket:int, fEntryNumber:Long64, fIOFeatures:any, fOffset:int, fMaxBaskets:counter, fSplitLevel:int, fEntries:Long64, fFirstEntry:Long64, fTotBytes:Long64, fZipBytes:Long64, fBranches:object, fLeaves:object, fBaskets:object, fBasketBytes:int*[n], fBasketEntry:Long64*[n], fBasketSeek:Long64*[n], fFileName:TString |
| `TBranchElement` | TBranch:base, fClassName:TString, fParentName:TString, fClonesName:TString, fCheckSum:uint, fClassVersion:short, fID:int, fType:int, fStreamerType:int, fMaximum:int, fBranchCount:object*, fBranchCount2:object* |
| `TBranchRef` | TBranch:base, fRefTable:object* |
| `TClonesArray` | TObjArray:base |
| `TCollection` | TObject:TObject, fName:TString, fSize:int |
| `TColor` | TNamed:TNamed, fNumber:int, fRed:float, fGreen:float, fBlue:float, fHue:float, fLight:float, fSaturation:float, fAlpha:float |
| `TCutG` | TGraph:base, fVarX:TString, fVarY:TString |
| `TEfficiency` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fBeta_alpha:double, fBeta_beta:double, fBeta_bin_params:STL, fConfLevel:double, fFunctions:object*->, fPassedHistogram:object*, fStatisticOption:int, fTotalHistogram:object*, fWeight:double |
| `TEllipse` | TObject:TObject, TAttLine:base, TAttFill:base, TAttBBox2D:base, fX1:double, fY1:double, fR1:double, fR2:double, fPhimin:double, fPhimax:double, fTheta:double |
| `TEntryList` | TNamed:TNamed, fLists:object*, fNBlocks:int, fBlocks:object*, fN:Long64, fEntriesToProcess:Long64, fTreeName:TString, fFileName:TString, fReapply:bool |
| `TEntryListBlock` | TObject:TObject, fNPassed:int, fN:counter, fIndices:ushort*[n], fType:int, fPassing:bool |
| `TEventList` | TNamed:TNamed, fN:counter, fSize:int, fDelta:int, fReapply:bool, fList:Long64*[n] |
| `TExec` | TNamed:TNamed |
| `TF1` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fXmin:double, fXmax:double, fNpar:int, fNdim:int, fNpx:int, fType:int, fNpfits:int, fNDF:int, fChisquare:double, fMinimum:double, fMaximum:double, fParErrors:STL, fParMin:STL, fParMax:STL, fSave:STL, fNormalized:bool, fNormIntegral:double, fFormula:object*, fParams:any*, fComposition:object* |
| `TF12` | TF1:base, fXY:double, fCase:int, fF2:object* |
| `TF1Parameters` | fParameters:STL, fParNames:STL |
| `TF2` | TF1:base, fYmin:double, fYmax:double, fNpy:int, fContour:any |
| `TF3` | TF2:base, fZmin:double, fZmax:double, fNpz:int |
| `TFitResult` | TNamed:TNamed, ROOT::Fit::FitResult:base |
| `TFormula` | TNamed:TNamed, fClingParameters:STL, fAllParametersSetted:bool, fParams:STL, fFormula:TString, fNdim:int, fNumber:int, fLinearParts:STL, fVectorized:bool |
| `TGeoAtt` | fGeoAtt:uint |
| `TGeoBBox` | TGeoShape:base, fDX:double, fDY:double, fDZ:double, fOrigin:double[N] |
| `TGeoElement` | TNamed:TNamed, fZ:int, fN:int, fNisotopes:counter, fA:double, fIsotopes:object*, fAbundances:double*[n], fCoulomb:double, fRadTsai:double |
| `TGeoHMatrix` | TGeoMatrix:base, fTranslation:double[N], fRotationMatrix:double[N], fScale:double[N] |
| `TGeoIdentity` | TGeoMatrix:base |
| `TGeoManager` | TNamed:TNamed, fNNodes:int, fVisDensity:double, fExplodedView:int, fVisOption:int, fVisLevel:int, fNsegments:int, fNtracks:int, fMaxVisNodes:int, fNpdg:int, fPdgId:int[N], fStreamVoxels:bool, fPhiCut:bool, fTimeCut:bool, fMatrices:object*->, fShapes:object*->, fVolumes:object*->, fPhysicalNodes:object*->, fTracks:object*->, fPdgNames:object*->, fGDMLMatrices:object*->, fOpticalSurfaces:object*->, fSkinSurfaces:object*->, fBorderSurfaces:object*->, fMaterials:object*->, fMedia:object*->, fNodes:object*->, fOverlaps:object*->, fRegions:object*->, fMasterVolume:object*, fGLMatrix:object*, fUniqueVolumes:object*->, fNLevel:int, fHashPNE:object*->, fSizePNEId:counter, fNPNEId:int, fKeyPNEId:int*[n], fValuePNEId:int*[n], fUsePWNav:bool, fParallelWorld:object*, fProperties:STL |
| `TGeoMaterial` | TNamed:TNamed, TAttFill:base, fIndex:int, fA:double, fZ:double, fDensity:double, fRadLen:double, fIntLen:double, fTemperature:double, fPressure:double, fState:int, fShader:object*, fCerenkov:object*, fElement:object*, fProperties:object, fConstProperties:object |
| `TGeoMatrix` | TNamed:TNamed |
| `TGeoMedium` | TNamed:TNamed, fId:int, fParams:double[N], fMaterial:object* |
| `TGeoNode` | TNamed:TNamed, TGeoAtt:base, fVolume:object*, fMother:object*, fNumber:int, fNovlp:counter, fOverlaps:int*[n] |
| `TGeoNodeMatrix` | TGeoNode:base, fMatrix:object* |
| `TGeoParallelWorld` | TNamed:TNamed, fGeoManager:object*, fPaths:object*, fUseOverlaps:bool |
| `TGeoShape` | TNamed:TNamed, fShapeId:int, fShapeBits:uint |
| `TGeoVolume` | TNamed:TNamed, TGeoAtt:base, TAttLine:base, TAttFill:base, TAtt3D:base, fNodes:object*, fShape:object*, fMedium:object*, fFinder:object*, fVoxels:object*, fNumber:int, fNtotal:int, fRefCount:int, fTransparency:char |
| `TGeoVoxelFinder` | TObject:TObject, fVolume:object*, fIbx:counter, fIby:counter, fIbz:counter, fNboxes:counter, fNox:counter, fNoy:counter, fNoz:counter, fNex:counter, fNey:counter, fNez:counter, fNx:counter, fNy:counter, fNz:counter, fPriority:int[N], fBoxes:double*[n], fXb:double*[n], fYb:double*[n], fZb:double*[n], fOBx:int*[n], fOBy:int*[n], fOBz:int*[n], fOEx:int*[n], fOEy:int*[n], fOEz:int*[n], fExtraX:int*[n], fExtraY:int*[n], fExtraZ:int*[n], fNsliceX:int*[n], fNsliceY:int*[n], fNsliceZ:int*[n], fIndcX:uchar*[n], fIndcY:uchar*[n], fIndcZ:uchar*[n] |
| `TGraph` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fNpoints:counter, fX:double*[n], fY:double*[n], fFunctions:object*, fHistogram:object*, fMinimum:double, fMaximum:double, fOption:TString |
| `TGraph2D` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fNpoints:counter, fNpx:int, fNpy:int, fMaxIter:int, fX:double*[n], fY:double*[n], fZ:double*[n], fMinimum:double, fMaximum:double, fMargin:double, fZout:double, fFunctions:object*, fUserHisto:bool |
| `TGraph2DErrors` | TGraph2D:base, fEX:double*[n], fEY:double*[n], fEZ:double*[n] |
| `TGraphAsymmErrors` | TGraph:base, fEXlow:double*[n], fEXhigh:double*[n], fEYlow:double*[n], fEYhigh:double*[n] |
| `TGraphBentErrors` | TGraph:base, fEXlow:double*[n], fEXhigh:double*[n], fEYlow:double*[n], fEYhigh:double*[n], fEXlowd:double*[n], fEXhighd:double*[n], fEYlowd:double*[n], fEYhighd:double*[n] |
| `TGraphErrors` | TGraph:base, fEX:double*[n], fEY:double*[n] |
| `TGraphMultiErrors` | TGraph:base, fNYErrors:int, fSumErrorsMode:int, fExL:double*[n], fExH:double*[n], fEyL:STL, fEyH:STL, fAttFill:STL, fAttLine:STL |
| `TGraphPolar` | TGraphErrors:base, fOptionAxis:bool, fPolargram:object*, fXpol:double*[n], fYpol:double*[n] |
| `TGraphPolargram` | TNamed:TNamed, TAttText:base, TAttLine:base, fRadian:bool, fDegree:bool, fGrad:bool, fPolarLabelColor:short, fRadialLabelColor:short, fAxisAngle:double, fPolarOffset:double, fPolarTextSize:double, fRadialOffset:double, fRadialTextSize:double, fRwrmin:double, fRwrmax:double, fRwtmin:double, fRwtmax:double, fTickpolarSize:double, fPolarLabelFont:short, fRadialLabelFont:short, fCutRadial:int, fNdivRad:int, fNdivPol:int |
| `TH1` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fNcells:int, fXaxis:object, fYaxis:object, fZaxis:object, fBarOffset:short, fBarWidth:short, fEntries:double, fTsumw:double, fTsumw2:double, fTsumwx:double, fTsumwx2:double, fMaximum:double, fMinimum:double, fNormFactor:double, fContour:any, fSumw2:any, fOption:TString, fFunctions:object*->, fBufferSize:counter, fBuffer:double*[n], fBinStatErrOpt:int, fStatOverflows:int |
| `TH1C` | TH1:base, TArrayC:base |
| `TH1D` | TH1:base, TArrayD:base |
| `TH1F` | TH1:base, TArrayF:base |
| `TH1I` | TH1:base, TArrayI:base |
| `TH1S` | TH1:base, TArrayS:base |
| `TH2` | TH1:base, fScalefactor:double, fTsumwy:double, fTsumwy2:double, fTsumwxy:double |
| `TH2D` | TH2:base, TArrayD:base |
| `TH2F` | TH2:base, TArrayF:base |
| `TH2Poly` | TH2:base, fOverflow:double[N], fCellX:int, fCellY:int, fNCells:counter, fCells:streamer-loop, fStepX:double, fStepY:double, fIsEmpty:bool*[n], fCompletelyInside:bool*[n], fFloat:bool, fBins:object* |
| `TH2PolyBin` | TObject:TObject, fChanged:bool, fNumber:int, fPoly:object*, fArea:double, fContent:double, fXmin:double, fYmin:double, fXmax:double, fYmax:double |
| `TH3` | TH1:base, TAtt3D:base, fTsumwy:double, fTsumwy2:double, fTsumwxy:double, fTsumwz:double, fTsumwz2:double, fTsumwxz:double, fTsumwyz:double |
| `TH3D` | TH3:base, TArrayD:base |
| `TH3F` | TH3:base, TArrayF:base |
| `THashList` | TList:base |
| `THn` | THnBase:base, fSumw2:object |
| `THnBase` | TNamed:TNamed, fNdimensions:int, fAxes:object, fEntries:double, fTsumw:double, fTsumw2:double, fTsumwx:any, fTsumwx2:any |
| `THnSparse` | THnBase:base, fChunkSize:int, fFilledBins:Long64, fBinContent:object |
| `THnSparseArrayChunk` | TObject:TObject, fSingleCoordinateSize:int, fCoordinatesSize:counter, fCoordinates:char*[n], fContent:any*, fSumw2:any* |
| `THnSparseT<TArrayD>` | THnSparse:base |
| `THnT<double>` | THn:base, fArray:object |
| `THStack` | TNamed:TNamed, fHists:object*, fHistogram:object*, fMaximum:double, fMinimum:double |
| `TKDE` | TNamed:TNamed, fData:STL, fEvents:STL, fEventWeights:STL, fKernelType:int, fIteration:int, fMirror:int, fBinning:int, fUseMirroring:bool, fMirrorLeft:bool, fMirrorRight:bool, fAsymLeft:bool, fAsymRight:bool, fUseBins:bool, fNewData:bool, fUseMinMaxFromData:bool, fNBins:uint, fNEvents:uint, fSumOfCounts:double, fUseBinsNEvents:uint, fMean:double, fSigma:double, fSigmaRob:double, fXMin:double, fXMax:double, fRho:double, fAdaptiveBandwidthFactor:double, fWeightSize:double, fCanonicalBandwidths:STL, fKernelSigmas2:STL, fBinCount:STL, fSettedOptions:STL |
| `TLatex` | TText:base, TAttLine:base, fLimitFactorSize:int, fOriginSize:double |
| `TLeaf` | TNamed:TNamed, fLen:int, fLenType:int, fOffset:int, fIsRange:bool, fIsUnsigned:bool, fLeafCount:object* |
| `TLeafC` | TLeaf:base, fMinimum:int, fMaximum:int |
| `TLeafD` | TLeaf:base, fMinimum:double, fMaximum:double |
| `TLeafElement` | TLeaf:base, fID:int, fType:int |
| `TLeafF` | TLeaf:base, fMinimum:float, fMaximum:float |
| `TLeafI` | TLeaf:base, fMinimum:int, fMaximum:int |
| `TLeafO` | TLeaf:base, fMinimum:bool, fMaximum:bool |
| `TLegend` | TPave:base, TAttText:base, fPrimitives:object*, fEntrySeparation:float, fMargin:float, fNColumns:int, fColumnSeparation:float |
| `TLegendEntry` | TObject:TObject, TAttText:base, TAttLine:base, TAttFill:base, TAttMarker:base, fObject:object*, fLabel:TString, fOption:TString |
| `TLine` | TObject:TObject, TAttLine:base, TAttBBox2D:base, fX1:double, fY1:double, fX2:double, fY2:double |
| `TList` | TSeqCollection:base |
| `TLorentzVector` | TObject:TObject, fP:object, fE:double |
| `TMacro` | TNamed:TNamed, fLines:object*, fParams:TString |
| `TMarker` | TObject:TObject, TAttMarker:base, TAttBBox2D:base, fX:double, fY:double |
| `TMatrixT<double>` | TMatrixTBase<double>:base, fElements:double*[n] |
| `TMatrixTBase<double>` | TObject:TObject, fNrows:int, fNcols:int, fRowLwb:int, fColLwb:int, fNelems:counter, fNrowIndex:int, fTol:double |
| `TMultiGraph` | TNamed:TNamed, fGraphs:object*, fFunctions:object*, fHistogram:object*, fMaximum:double, fMinimum:double |
| `TNamed` | TObject:TObject, fName:TString, fTitle:TString |
| `TNDArray` | TObject:TObject, fSizes:STL |
| `TNDArrayT<double>` | TNDArray:base, fData:STL |
| `TNtuple` | TTree:base, fNvar:int |
| `TNtupleD` | TTree:base, fNvar:int |
| `TObjArray` | TSeqCollection:base, fLowerBound:int, fLast:int |
| `TObject` | fUniqueID:uint, fBits:bits |
| `TObjString` | TObject:TObject, fString:TString |
| `TPad` | TVirtualPad:base, TAttBBox2D:base, fX1:double, fY1:double, fX2:double, fY2:double, fXtoAbsPixelk:double, fXtoPixelk:double, fXtoPixel:double, fYtoAbsPixelk:double, fYtoPixelk:double, fYtoPixel:double, fUtoAbsPixelk:double, fUtoPixelk:double, fUtoPixel:double, fVtoAbsPixelk:double, fVtoPixelk:double, fVtoPixel:double, fAbsPixeltoXk:double, fPixeltoXk:double, fPixeltoX:double, fAbsPixeltoYk:double, fPixeltoYk:double, fPixeltoY:double, fXlowNDC:double, fYlowNDC:double, fXUpNDC:double, fYUpNDC:double, fWNDC:double, fHNDC:double, fAbsXlowNDC:double, fAbsYlowNDC:double, fAbsWNDC:double, fAbsHNDC:double, fUxmin:double, fUymin:double, fUxmax:double, fUymax:double, fTheta:double, fPhi:double, fAspectRatio:double, fNumber:int, fTickx:int, fTicky:int, fLogx:int, fLogy:int, fLogz:int, fPadPaint:int, fCrosshair:int, fCrosshairPos:int, fBorderSize:short, fBorderMode:short, fModified:bool, fGridx:bool, fGridy:bool, fAbsCoord:bool, fEditable:bool, fFixedAspectRatio:bool, fPrimitives:object*->, fExecs:object*, fName:TString, fTitle:TString, fNumPaletteColor:int, fNextPaletteColor:int |
| `TParameter<double>` | TObject:TObject, fName:TString, fVal:double |
| `TParameter<int>` | TObject:TObject, fName:TString, fVal:int |
| `TParameter<Long64_t>` | TObject:TObject, fName:TString, fVal:Long64 |
| `TPave` | TBox:base, fX1NDC:double, fY1NDC:double, fX2NDC:double, fY2NDC:double, fBorderSize:int, fInit:int, fShadowColor:int, fCornerRadius:double, fOption:TString, fName:TString |
| `TPaveText` | TPave:base, TAttText:base, fLabel:TString, fLongest:int, fMargin:float, fLines:object* |
| `TPie` | TNamed:TNamed, TAttText:base, fX:double, fY:double, fRadius:double, fAngularOffset:double, fLabelsOffset:float, fLabelFormat:TString, fValueFormat:TString, fFractionFormat:TString, fPercentFormat:TString, fNvals:counter, fPieSlices:streamer-loop, fHeight:double, fAngle3D:float |
| `TPieSlice` | TNamed:TNamed, TAttFill:base, TAttLine:base, fPie:object*, fValue:double, fRadiusOffset:double |
| `TPolyLine` | TObject:TObject, TAttLine:base, TAttFill:base, fN:counter, fLastPoint:int, fX:double*[n], fY:double*[n], fOption:TString |
| `TPolyMarker` | TObject:TObject, TAttMarker:base, fN:counter, fLastPoint:int, fX:double*[n], fY:double*[n], fOption:TString |
| `TProcessID` | TNamed:TNamed |
| `TProfile` | TH1D:base, fBinEntries:any, fErrorMode:int, fYmin:double, fYmax:double, fTsumwy:double, fTsumwy2:double, fBinSumw2:any |
| `TProfile2D` | TH2D:base, fBinEntries:any, fErrorMode:int, fZmin:double, fZmax:double, fTsumwz:double, fTsumwz2:double, fBinSumw2:any |
| `TProfile2Poly` | TH2Poly:base, fOverflowBins:object[N], fErrorMode:int, fTsumwz:double, fTsumwz2:double |
| `TProfile2PolyBin` | TH2PolyBin:base, fSumw:double, fSumvw:double, fSumw2:double, fSumwv2:double, fAverage:double, fError:double, fErrorMode:int |
| `TProfile3D` | TH3D:base, fBinEntries:any, fErrorMode:int, fTmin:double, fTmax:double, fTsumwt:double, fTsumwt2:double, fBinSumw2:any |
| `TRefTable` | TObject:TObject, fSize:int, fParents:object*, fOwner:object*, fProcessGUIDs:STL |
| `TRotation` | TObject:TObject, fxx:double, fxy:double, fxz:double, fyx:double, fyy:double, fyz:double, fzx:double, fzy:double, fzz:double |
| `TScatter` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fNpoints:counter, fHistogram:object*, fGraph:object*, fColor:double*[n], fSize:double*[n], fMaxMarkerSize:double, fMinMarkerSize:double, fMargin:double |
| `TSeqCollection` | TCollection:base |
| `TSpline` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fDelta:double, fXmin:double, fXmax:double, fNp:counter, fKstep:bool, fHistogram:object*, fGraph:object*, fNpx:int |
| `TSpline3` | TSpline:base, fPoly:streamer-loop, fValBeg:double, fValEnd:double, fBegCond:int, fEndCond:int |
| `TSpline5` | TSpline:base, fPoly:streamer-loop |
| `TSplinePoly` | TObject:TObject, fX:double, fY:double |
| `TSplinePoly3` | TSplinePoly:base, fB:double, fC:double, fD:double |
| `TSplinePoly5` | TSplinePoly:base, fB:double, fC:double, fD:double, fE:double, fF:double |
| `TString` |  |
| `TStyle` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, TAttText:base, fXaxis:any, fYaxis:any, fZaxis:any, fBarWidth:float, fBarOffset:float, fColorModelPS:int, fDrawBorder:int, fOptLogx:int, fOptLogy:int, fOptLogz:int, fOptDate:int, fOptStat:int, fOptTitle:int, fOptFile:int, fOptFit:int, fShowEventStatus:int, fShowEditor:int, fShowToolBar:int, fNumberContours:int, fAttDate:any, fDateX:float, fDateY:float, fEndErrorSize:float, fErrorX:float, fFuncColor:short, fFuncStyle:short, fFuncWidth:short, fGridColor:short, fGridStyle:short, fGridWidth:short, fLegendBorderSize:short, fLegendFillColor:short, fLegendFillStyle:short, fLegendFont:short, fLegendTextSize:double, fHatchesLineWidth:int, fHatchesSpacing:double, fFrameFillColor:short, fFrameLineColor:short, fFrameFillStyle:short, fFrameLineStyle:short, fFrameLineWidth:short, fFrameBorderSize:short, fFrameBorderMode:int, fHistFillColor:short, fHistLineColor:short, fHistFillStyle:short, fHistLineStyle:short, fHistLineWidth:short, fHistMinimumZero:bool, fHistTopMargin:double, fCanvasPreferGL:bool, fCanvasColor:short, fCanvasBorderSize:short, fCanvasBorderMode:int, fCanvasDefH:int, fCanvasDefW:int, fCanvasDefX:int, fCanvasDefY:int, fPadColor:short, fPadBorderSize:short, fPadBorderMode:int, fPadBottomMargin:float, fPadTopMargin:float, fPadLeftMargin:float, fPadRightMargin:float, fPadGridX:bool, fPadGridY:bool, fPadTickX:int, fPadTickY:int, fPaperSizeX:float, fPaperSizeY:float, fScreenFactor:float, fStatColor:short, fStatTextColor:short, fStatBorderSize:short, fStatFont:short, fStatFontSize:float, fStatStyle:short, fStatFormat:TString, fStatX:float, fStatY:float, fStatW:float, fStatH:float, fStripDecimals:bool, fTitleAlign:int, fTitleColor:short, fTitleTextColor:short, fTitleBorderSize:short, fTitleFont:short, fTitleFontSize:float, fTitleStyle:short, fTitleX:float, fTitleY:float, fTitleW:float, fTitleH:float, fLegoInnerR:float, fLineStyle:TString[N], fHeaderPS:TString, fTitlePS:TString, fFitFormat:TString, fPaintTextFormat:TString, fLineScalePS:float, fJoinLinePS:int, fCapLinePS:int, fTimeOffset:double, fImageScaling:float, fCandleWhiskerRange:double, fCandleBoxRange:double, fCandleScaled:bool, fViolinScaled:bool, fCandleCircleLineWidth:int, fCandleCrossLineWidth:int, fXAxisExpXOffset:float, fXAxisExpYOffset:float, fYAxisExpXOffset:float, fYAxisExpYOffset:float, fAxisMaxDigits:int, fOrthoCamera:bool |
| `TText` | TNamed:TNamed, TAttText:base, TAttBBox2D:base, fX:double, fY:double |
| `TTree` | TNamed:TNamed, TAttLine:base, TAttFill:base, TAttMarker:base, fEntries:Long64, fTotBytes:Long64, fZipBytes:Long64, fSavedBytes:Long64, fFlushedBytes:Long64, fWeight:double, fTimerInterval:int, fScanField:int, fUpdate:int, fDefaultEntryOffsetLen:int, fNClusterRange:counter, fMaxEntries:Long64, fMaxEntryLoop:Long64, fMaxVirtualSize:Long64, fAutoSave:Long64, fAutoFlush:Long64, fEstimate:Long64, fClusterRangeEnd:Long64*[n], fClusterSize:Long64*[n], fIOFeatures:any, fBranches:object, fLeaves:object, fAliases:object*, fIndexValues:any, fIndex:any, fTreeIndex:object*, fFriends:object*, fUserInfo:object*, fBranchRef:object* |
| `TUUID` | fTimeLow:uint, fTimeMid:ushort, fTimeHiAndVersion:ushort, fClockSeqHiAndReserved:uchar, fClockSeqLow:uchar, fNode:uchar[N] |
| `TVector2` | TObject:TObject, fX:double, fY:double |
| `TVector3` | TObject:TObject, fX:double, fY:double, fZ:double |
| `TVectorT<double>` | TObject:TObject, fNrows:counter, fRowLwb:int, fElements:double*[n] |
| `TVirtualPad` | TObject:TObject, TAttLine:base, TAttFill:base, TAttPad:base, TQObject:base |

