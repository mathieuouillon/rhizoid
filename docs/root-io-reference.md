# CERN ROOT file I/O: a source-verified reference

Scope: what a `.root` file can hold, how ROOT serializes it, and how formats, APIs and defaults changed from
ROOT 5 through 6.42. This is a reference on ROOT itself, not on rhizoid.

Compiled 2026-12-03. Every claim cites a primary source: ROOT's source tree at a tag, the release notes, the
manual, or the class reference. Section 6 adds a script run against a local ROOT 6.42.00.

## How to read this document

- **Version tags.** `[6.36+]` means "from 6.36.00 onward". `[≤6.34]` means "up to and including 6.34". A
  bare `[6.42]` means "checked against 6.42.00 only".
- **Sources.** "src@vX" means the file in `github.com/root-project/root` at git tag `vX`. For example,
  src@v6-42-00 `io/io/src/TFile.cxx` is <https://github.com/root-project/root/blob/v6-42-00/io/io/src/TFile.cxx>.
  "RN 6.38" means the release notes, read from `README/ReleaseNotes/v638/index.md` at tag `v6-38-00` and
  published at <https://root.cern/doc/v638/release-notes.html>. The web page can gain patch-release sections
  after the `.00` tag.
- **⚠ UNVERIFIED.** This marks a claim that could not be confirmed against a header, source file or official
  document. Such claims are kept only where they help orientation.
- **Experimental is not production.** Anything still in `ROOT::Experimental` at a given version is labelled
  as experimental there, even when it works.

---

## 1. The `.root` container

Sources:
- `TFile` class reference: <https://root.cern/doc/v642/classTFile.html>
- The "ROOT file data format specification" block at the top of src@v6-42-00 `io/io/src/TFile.cxx`
- `TFile::Init` and `TFile::WriteHeader` in the same file
- src@v6-42-00 `io/io/inc/TFile.h`
- Manual: <https://root.cern/manual/root_files/>

### 1.1 File header

A ROOT file is a header followed by consecutive data records (`TKey`s). Every integer in the header is
**big-endian**: `tobuf`/`frombuf` in `Bytes.h` write network byte order. The byte ranges below are 1-based,
as the source documents them. Brackets give the ranges in the large-file layout.

| Bytes (small) | Bytes (large) | Field | Meaning |
|---|---|---|---|
| 1–4 | 1–4 | `"root"` | Magic. `TFile::Init` rejects a file unless `strncmp(header,"root",4)==0`. |
| 5–8 | 5–8 | `fVersion` | File format version: `gROOT->GetVersionInt()` at creation (64200 for 6.42.00), **plus 1000000** if the large layout is used. |
| 9–12 | 9–12 | `fBEGIN` | Offset of the first data record. Always `kBEGIN = 100`. |
| 13–16 | 13–20 | `fEND` | First free byte at the end of the file. |
| 17–20 | 21–28 | `fSeekFree` | Offset of the free-segments record. |
| 21–24 | 29–32 | `fNbytesFree` | Size of the free-segments record. |
| 25–28 | 33–36 | `nfree` | Number of free segments. |
| 29–32 | 37–40 | `fNbytesName` | Bytes of the `TNamed` part of the top directory at creation. |
| 33 | 41 | `fUnits` | Bytes per file pointer: 4 or 8. |
| 34–37 | 42–45 | `fCompress` | Compression setting, `algorithm*100+level` (§4.2). |
| 38–41 | 46–53 | `fSeekInfo` | Offset of the `TStreamerInfo` record. |
| 42–45 | 54–57 | `fNbytesInfo` | Size of the `TStreamerInfo` record. |
| 46–63 | 58–75 | `fUUID` | A 2-byte UUID version, then the 16-byte UUID. |

When the large layout is used:
- `TFile::WriteHeader` switches to it when `fVersion < 1000000 && fEND > kStartBigFile`. It then adds 1000000
  to the version and sets `fUnits = 8`. `kStartBigFile = 2000000000`, defined in `TFile.h`.
- `TFile::Init` reads the large layout when `fVersion >= 1000000`.
- So the switch happens at 2 000 000 000 bytes, not at 2³¹. ⚠ UNVERIFIED: the ROOT release that first
  introduced the large layout. It predates ROOT 6, but no primary source with the version number was found.

MIME constraint, added to the `TFile.cxx` documentation block (present at v6-42-00; the version it first
appeared in is not traced): "The value of `fBEGIN` is fixed at 100" and "The four bytes starting at position
96 are reserved and must be 0".

Other header behaviour:
- **Reproducible files** `[6.20+]`. `TFile::Open("name.root?reproducible","RECREATE")` sets
  `TFile::kReproducible`. `WriteHeader` then writes a null UUID, and directories write fixed `TDatime(1)`
  timestamps. Sources: RN 6.20; `TFile::WriteHeader` and `TDirectoryFile::FillBuffer` at v6-42-00.
- **Observed bytes.** §6 shows the real header of a file written by 6.42.00: `72 6f 6f 74` ("root"),
  version `0x0000fac8` (64200), `fBEGIN` 100, `fUnits` 4, `fCompress` 101.

### 1.2 `TDirectory` / `TDirectoryFile` and `TKey`

**`TKey` record.** Source: the `TFile.cxx` specification block at v6-42-00, `TKey.h` and `TKey.cxx`.

| Bytes | Field | Meaning |
|---|---|---|
| 1–4 | `Nbytes` | Size of the whole record: key header plus compressed object. |
| 5–6 | `Version` | `TKey::Class_Version()` (4 in 6.42), **+1000** when the key sits past `kStartBigFile`. `TKey.cxx` sets `fVersion += 1000` when `filepos > TFile::kStartBigFile`. **Exceptions** (observed 6.42, Part 2 §1.1): `TBasket` keys are always 1004, because `TBasket::TBasket` adds 1000 unconditionally. Every key in a file written by `RNTupleWriter::Recreate` is 1004 (`RMiniFile.cxx`). A reader must decide the field width from each key's own version, never from the file. |
| 7–10 | `ObjLen` | Uncompressed object length. |
| 11–14 | `Datime` | A packed `TDatime`: `(year-1995)<<26 \| month<<22 \| day<<17 \| hour<<12 \| min<<6 \| sec`, from `TDatime.h`. |
| 15–16 | `KeyLen` | Size of the key header. |
| 17–18 | `Cycle` | Cycle number. |
| 19–22 [19–26] | `SeekKey` | Offset of this record, used as a consistency check. |
| 23–26 [27–34] | `SeekPdir` | Offset of the parent directory record. |
| then | `ClassName`, `Name`, `Title` | Length-prefixed strings (`TString` streaming). |
| then | DATA | The object payload, compressed in blocks if `Nbytes-KeyLen < ObjLen` (§4.2). |

**Cycles.** Writing an object under a name that already exists adds a key with `cycle+1`. Reading by name
returns the highest cycle. The `name;N` syntax selects cycle N. The `TObject::kOverwrite` and
`kWriteDelete` options of `Write` change this. Sources: `TObject.h` at v6-42-00; manual "root_files".
Verified in `format/tests/verify_merge_and_recovery.py`:
- three `Write()` calls give cycles 1–3;
- `kOverwrite` leaves one key;
- `Purge()` keeps the highest cycle, and the freed records become **gaps**: the first 4 bytes are overwritten
  with `-Nbytes`, so a linear reader must skip them.

**Subdirectory keys.** A subdirectory's key has class name **`TDirectory`** on disk, while
`TKey::GetClassName()` reports `TDirectoryFile` (observed 6.42, `verify_binary_layout.py`).

**`TFile::Map()`** relabels three records by offset: the key list (on-disk class `TFile`) as `KeysList`, the
free segments (`TFile`) as `FreeSegments`, and the streamer record (`TList`) as `StreamerInfo`. It walks the
file through `TFile::WalkTKeys()`, which is public `[6.36+]` (absent from `TFile.h` at v6-34-00).

**Directory record.** Written by `TDirectoryFile::FillBuffer` (v6-42-00), in this order:
- The version: `TDirectoryFile::Class_Version()`, 5 in 6.42, **+1000** if any of `fSeekDir`, `fSeekParent`
  or `fSeekKeys` is past `kStartBigFile`.
- `fDatimeC` and `fDatimeM`.
- `fNbytesKeys` and `fNbytesName`.
- `fSeekDir`, `fSeekParent` and `fSeekKeys`: 4 bytes each, or 8 bytes when the version is above 1000.
- The UUID.
- In the small form only, three `Int_t` zeros of padding (for files written by ROOT 4.00 or later).

The top directory record starts at `fBEGIN + fNbytesName`. `fNbytesName` covers the `TFile` key header plus
its `TNamed`, so the record does not follow the key header directly (`TFile::Init`; asserted in
`verify_binary_layout.py`). Each directory's key list is stored at
`fSeekKeys`. `TDirectoryFile::mkdir("a/b/c", title)` gives the title to the innermost directory `[6.40+]`; it
used to go to the outermost. Source: RN 6.40.

### 1.3 `TStreamerInfo`

**Where it is stored.** The file's class-layout records live in one key at `fSeekInfo`. Reading it with
`TFile::GetStreamerInfoList()` returns a `TList` of `TStreamerInfo`, one per class and version written. The
6.42 run in §6 also shows a `listOfRules` `TList` in that record; it carries the I/O customization rules
(§4.1).

**Versions.**
- `TStreamerInfo` is class version **10** `[6.36+]`. It was raised to mark support for `enum class` with a
  non-default underlying size; enums are always stored as 32 bits. Sources: RN 6.36; `TStreamerInfo.h`
  `ClassDefOverride(TStreamerInfo, 10)` at 6.42.
- Each `TStreamerInfo` holds the class version, a checksum and `TStreamerElement`s for its bases and members.

**Element classes.** These are the subclasses of `TStreamerElement` and their versions at 6.42:

| Class | Version |
|---|---|
| `TStreamerBase` | 3 |
| `TStreamerBasicType` | 2 |
| `TStreamerBasicPointer` | 2 |
| `TStreamerLoop` | 2 |
| `TStreamerObject` | 2 |
| `TStreamerObjectAny` | 2 |
| `TStreamerObjectPointer` | 2 |
| `TStreamerObjectAnyPointer` | 1 |
| `TStreamerString` | 2 |
| `TStreamerSTL` | 3 |
| `TStreamerSTLstring` | 2 |
| `TStreamerArtificial` | 0 (transient) |

**What it enables.** Because the layout is on file, ROOT can read classes with no dictionary ("emulated"
classes). `TFile::MakeProject()` can regenerate headers from it. Source: manual <https://root.cern/manual/io/>,
section "Storing the class data layout".

**`MakeProject` output (observed 6.42, Part 2 §4.2).** It rebuilds the on-file layout, not the original source:
- Every persistent member is kept with its comment, including `Double32_t` ranges and `//[fN]`.
- Transient members are dropped.
- `std::map<std::string,int>` comes out as `std::vector<std::pair<std::string,int>>`.

**Element offsets.** A `TStreamerInfo` read straight from the file reports element offset 0 until it is built
against an in-memory class (observed 6.42, `schema_stage_a.C`).

### 1.4 `TBufferFile` object streaming

Source: src@v6-42-00 `io/io/src/TBufferFile.cxx` constants, plus `TBufferIO.h` and `TBufferFile.h`.

- **Byte counts.** An object is prefixed with a 4-byte count ORed with `kByteCountMask = 0x40000000`, then a
  2-byte version. A `Version_t` with `kByteCountVMask = 0x4000` set means a byte count is present. The
  largest class version is `kMaxVersion = 0x3FFF`. The largest count is `kMaxMapCount = 0x3FFFFFFE`.
- **Object references.** A pointer to an object is written as one of:
  - `kNullTag = 0` for null;
  - `kNewClassTag = 0xFFFFFFFF` followed by the class name, for a class seen for the first time;
  - `kClassMask = 0x80000000` ORed with a map index, for a class already seen;
  - a back-reference to an object already written, which is how pointer networks and cycles are preserved.
  The first map index is `kMapOffset = 2`.
- **Member-wise collections.** `kStreamedMemberWise = BIT(14)` is added to a collection's version number
  when it was stored member-wise (§2.4).
- **`TObject` bits.** `TObject` streams `fUniqueID` and `fBits`. Since 6.30, `kIsOnHeap` and `kNotDeleted`
  are masked out. Setting `TFile.v630forwardCompatibility: yes` in rootrc keeps them, so the file reads in
  unpatched releases older than 6.30. Sources: `TObject::Streamer` and the `TFile.h` comment for
  `k630forwardCompatibility`; `system.rootrc` in 6.42.

### 1.5 URI schemes, backends and open modes

**Plugin mechanism.** `TFile::Open` dispatches on the URL through plugin handlers in `etc/plugins/TFile/*.C`.
The table compares the handlers registered at each tag. Source: `etc/plugins/TFile` at each tag, and the
installed `/opt/homebrew/Cellar/root/6.42.00/etc/root/plugins/TFile/` for 6.42.

| Scheme regex | 6.28.00 | 6.36.00 | 6.40.00 | 6.42.00 |
|---|---|---|---|---|
| local path, `file:` | `TFile` | `TFile` | `TFile` | `TFile` |
| `^[x]?root:` (XRootD) | `TNetXNGFile` (+ legacy `TXNetFile`) | `TNetXNGFile` | `TNetXNGFile` | `TNetXNGFile`, regex now `^[x]?root[s]?:` |
| `^http[s]?:` | `TDavixFile` if built with davix, else `TWebFile` | same | `TDavixFile`, `TCurlFile` (new) or `ROOT::Deprecated::TWebFile` | `TDavixFile` or `TCurlFile` (no `TWebFile`) |
| `^dav[s]?:` | `TDavixFile` | `TDavixFile` | `TDavixFile` | `TDavixFile` |
| `^s3[s]?:` | `TDavixFile` | `TDavixFile` | `TDavixFile` | `TDavixFile` |
| `^[a]?s3:`, `^s3http[s]?:`, `^gs:`, `^gshttp[s]?:` | `TS3WebFile` | `TS3WebFile` | `ROOT::Deprecated::TS3WebFile` | **removed** |
| `rootd:`, `roots:`, `rootk:`, … | `TNetFile` | `TNetFile` | `ROOT::Deprecated::TNetFile` | **removed** |
| `dcache:`, `dcap:`, `gsidcap:` | `TDCacheFile` | same | same | same |
| `.+[.]xml$` | `TXMLFile` | same | same | same |
| `mysql:`, `oracle:` | `TSQLFile` | `TSQLFile` | gone | gone (`TSQLFile` removed) |
| `alien:`, `gfal:` | present | gone | gone | gone |

Notes on the table:
- **6.40.** A libcurl-based HTTP backend (`TCurlFile`) was added. It can reach S3 with `S3_ACCESS_KEY`,
  `S3_SECRET_KEY` and `S3_REGION`. Davix takes precedence unless `Curl.ReplaceDavix: yes` is set (RN 6.40).
- **6.42.** The curl plugin is the default on all platforms; Davix is used only if curl is unavailable or
  `Curl.ReplaceDavix: no` is set (RN 6.42). `P140_TCurlFile.C` registers `TCurlFile` when ROOT has the curl
  feature and either has no davix or `Curl.ReplaceDavix` is set. The installed `system.rootrc` has
  `Curl.ReplaceDavix: yes`.
- **Removals in 6.42.** `TWebFile`, `TNetFile*`, `TFTP`, `TGrid*`, `TS3WebFile`/`TS3HTTPRequest` and
  `TSQLFile` were removed (RN 6.42, "Other"). In 6.42 `gs:` has no handler. `s3:`/`s3s:` work only through
  Davix, and only in builds that have davix.
- **The local build.** `root-config --features` lists `curl davix xrootd ssl http …`.
- **RNTuple remote reads.** RNTuple uses `ROOT::Internal::RRawFile` plugins instead (`RRawFileDavix`,
  `RRawFileCurl`, `RRawFileNetXNG` in 6.42). RN 6.40 adds XRootD redirection for EOS FUSE paths.

**Open modes.** `TFile::TFile` documentation and `TFile.cxx` at v6-42-00. Options are case-insensitive.

| Option | Behaviour |
|---|---|
| `READ` (default, also `""`) | Open an existing file read-only. |
| `NEW` / `CREATE` | Create a new file. Fails if the file exists. `NEW` is mapped to `CREATE`. |
| `RECREATE` | Create, overwriting any existing file. |
| `UPDATE` | Open for writing. Creates the file if it does not exist. |
| `READ_WITHOUT_GLOBALREGISTRATION` | Internal (used by `TTreeProcessorMT`): read without adding to `gROOT->GetListOfFiles()`. |
| `NET` / `WEB` | Used by network subclasses; not for users. |

`TFile::ReOpen` switches only between `READ` and `UPDATE`. Since 6.40, new files get mode `0666 & ~umask`
instead of a hard-coded `0644` (RN 6.40).

**`RFile`.** The modern `TFile` wrapper left `ROOT::Experimental` in 6.42 and is now `ROOT::RFile`. It
explicitly refuses to write `TTree` (RN 6.42; the §6 run confirms `ROOT::RFile` exists and
`ROOT::Experimental::RFile` does not).

---

## 2. A taxonomy of readable and writable data

### 2.1 Fundamental types, arrays and reduced-precision floats

Sources: manual <https://root.cern/manual/io/>; `TTree` class documentation (src@v6-42-00
`tree/tree/src/TTree.cxx`); `TBufferFile::WriteDouble32` and `WriteFloat16` at v6-42-00.

**Fundamental types.** All C++ fundamental types are supported; on disk they are big-endian. `TTree` leaf-list
type codes:

| Code | Type | Code | Type |
|---|---|---|---|
| `C` | null-terminated string | `B` / `b` | 8-bit signed / unsigned |
| `S` / `s` | 16-bit signed / unsigned | `I` / `i` | 32-bit signed / unsigned |
| `L` / `l` | 64-bit signed / unsigned | `G` / `g` | `Long_t` / `ULong_t`, stored as 64-bit |
| `F` | 32-bit float | `D` | 64-bit float |
| `f` | `Float16_t` | `d` | `Double32_t` |
| `O` (letter o) | `bool` | | |

**Arrays.**
- Fixed arrays (`T x[N]`) work out of the box.
- Variable arrays need a counter member declared earlier: `T *fArr; //[fN]`. The counter may be in a base
  class. A bare pointer to a simple type is assumed to be a variable-size array (manual "io").

**`Double32_t`** is 8 bytes in memory. On disk it is stored according to the member's comment
(`WriteDouble32` documentation):

| Declaration | On disk |
|---|---|
| no range | 32-bit `float` |
| `//[min,max]` | scaled to a 32-bit unsigned integer |
| `//[min,max,nbits]` | an `nbits` unsigned integer, written in a `UInt_t` (4 bytes in the buffer) |
| `//[0,0,nbits]` | float with mantissa truncated to `nbits`, written as `UChar_t` exponent + `UShort_t` mantissa (3 bytes) |

The range syntax accepts `pi`, `2*pi`, `pi/2` and `pi/4`.

**`Float16_t`** is 4 bytes in memory. Without a range it is a truncated-mantissa float with 12 mantissa bits
by default (3 bytes: exponent + mantissa). With a range it is a scaled integer. Source: `WriteFloat16` and
`ReadFloat16` (`if (!nbits) nbits = 12;`).

> The `TTree` class documentation describes `f` and `d` with slightly different byte counts. The behaviour
> above is taken from the `TBufferFile` code, which is authoritative.

### 2.2 `TObject`-derived classes

Any class with a dictionary can be written. `TObject` classes get `Write()`, cycles, and auto-registration in
`gDirectory`. What follows is a non-exhaustive map. Writability comes from the dictionaries ROOT ships; the
per-class schema details are not reproduced here.

| Family | Examples | Notes |
|---|---|---|
| Histograms | `TH1*`, `TH2*`, `TH3*`, `TProfile*`, `THnSparse`, `THn` | `TH1` is class version 8 and `TH1F` version 3 (§6). `TH1K` was removed in 6.40 (RN 6.40). New `ROOT::Experimental::RHist` in 6.40 is experimental. |
| Graphs | `TGraph`, `TGraphErrors`, `TGraphAsymmErrors`, `TGraph2D`, `TMultiGraph`, `TEfficiency` | — |
| Functions | `TF1`, `TF2`, `TF3`, `TFormula` | Stored `TFormula` code is JIT-compiled on read (`TFile` class doc). |
| RooFit | `RooWorkspace`, `RooDataSet`, `RooRealVar`, … | ROOT also offers JSON (HS3) I/O for RooFit; its internals changed in 6.42 (RN 6.42). |
| Geometry | `TGeoManager` and the `TGeo*` volumes and shapes | — |
| Graphics | `TCanvas`, `TPad` | May carry `TExec` objects whose code runs on drawing (`TFile` class doc). |
| Containers | `TList`, `THashList`, `TObjArray`, `TClonesArray`, `TMap`, `TRefArray` | `TClonesArray` holds one class and is split-able in trees. |
| References | `TRef`, `TRefArray` | Use `TProcessID` plus `fUniqueID` (`TObject::kIsReferenced`). In trees they work with `TBranchRef`, which appeared in the 6.42 `TStreamerInfo` listing (§6). |
| Metadata | `TObjString`, `TParameter<T>`, `TNamed`, `TMacro`, `TExec` | `TParameter<double>` is class version 2 (§6). |

**`TObject` data.** A `TObject` contributes `fUniqueID` and `fBits` to every object.
`Class()->IgnoreTObjectStreamer()` drops them (manual "io").

**Collections in one key.** `TCollection::Write` writes one key per element by default. The
`TObject::kSingleKey` option writes the whole collection as a single key (`TObject.h`).

### 2.3 Non-`TObject` classes with dictionaries

Sources: manual <https://root.cern/manual/io_custom_classes/> and <https://root.cern/manual/io/>; RN 6.00
(<https://root.cern/root/html600/notes/release-notes.html>).

- **Dictionaries.**
  - A dictionary is generated by `rootcling` (successor of `rootcint` `[6.00+]`) from headers plus a
    `LinkDef.h`. The file name must end in `Linkdef.h`, `LinkDef.h` or `linkdef.h`.
  - Alternatives are `genreflex` with selection XML, or CMake's `ROOT_GENERATE_DICTIONARY`.
  - `[6.00+]` `rootcling` also emits a `.pcm` file and a rootmap. They must sit next to the library (RN 6.00).
  - Observed (6.42, Part 2 §4.2): with the `_rdict.pcm` moved away, loading the library prints
    `Error in <TCling::LoadPCM>: … file does not exist`. The compiled dictionary still bootstraps the class
    (`kHasTClassInit`), and objects still read correctly.
  - `#pragma read` rules placed in an `#ifdef __ROOTCLING__` block inside an ACLiC macro reach the dictionary
    (`format/tests/schema_stage_b.C`).
- **`ClassDef(Name, version)`.**
  - Required for `TObject` classes; optional otherwise, where it is a performance aid.
  - Version 0 means "not persistent".
  - Variants: `ClassDefOverride`, `ClassDefNV`, and `ClassDefInline` `[6.10+]`.
- **Comment annotations** (manual "io"):

  | Annotation | Meaning |
  |---|---|
  | `//!` or `///<!` | transient |
  | `//->` or `///<->` | pointer never null and never points back to its owner |
  | `//[fN]` | variable array |
  | `//\|\|` | do not split this member |

- **Custom streamers.** `#pragma link C++ class Event-;` suppresses the generated streamer so you can write
  `Event::Streamer(TBuffer&)`. A class with a custom streamer cannot be split or stored member-wise.
- **Requirements** (manual "io_custom_classes", "Restrictions"):
  - A public default constructor, or an I/O constructor taking `TRootIOCtor*`.
  - Pointer members initialized by that constructor.

### 2.4 STL, `RVec`, collection proxies, member-wise vs. object-wise

Source: manual "io", section "collection proxy".

- **Collection proxies.** STL containers are streamed through `TVirtualCollectionProxy`, not through
  per-type streamers; `TGenMapProxy` is an example. `TClass::GetCollectionProxy()` and
  `SetCollectionProxy()` let custom collections plug in.
- **Member-wise streaming.** A collection of objects can be stored member-wise (all `a`s, then all `b`s)
  instead of object-wise. The on-file version carries `kStreamedMemberWise` (§1.4). Classes with custom
  streamers can't be stored member-wise.
- **`ROOT::RVec<T>`.** Used by `RDataFrame`. `RSnapshotOptions::fVector2RVec` defaults to `true` (§3.2).
- **Automatic schema evolution** converts between STL sequence kinds and between associative kinds, among
  other conversions (§4.1).
- **No dictionary.** `[6.42]` reading a `std::vector<std::pair<std::string,double>>` without a dictionary no
  longer crashes (RN 6.42, I/O).

### 2.5 `TTree`, `TChain`, `TNtuple`, `TNtupleD`

Sources: manual <https://root.cern/manual/trees/>; `TTree.h` and `TTree.cxx` at v6-42-00.

**Branches and leaves.**
- `TTree::Branch(name, &obj, bufsize = 32000, splitlevel = 99)` or `Branch(name, address, "leaf/F:…")`
  (`TTree.h` defaults).
- Leaf-list branches are `TBranch` + `TLeafX`. Object branches are `TBranchElement` + `TLeafElement`.

**Baskets and clusters.**
- A branch buffer, once compressed, is a basket (`TBasket`).
- Clusters group baskets that cover the same entry range.
- `fAutoFlush` defaults to `-30000000`: flush a cluster every ~30 MB of compressed data.
- `fAutoSave` defaults to `-300000000`: rewrite the tree header every ~300 MB (`TTree::TTree` at v6-42-00).

**Split levels.** 0 means unsplit; 99, the default, splits all the way.
`TTree::kSplitCollectionOfPointers = 100` splits pointees of collections of pointers (`TTree.h`).

**File rollover.** `TTree::fgMaxTreeSize = 100000000000` (100 GB). Past it, `TTree::ChangeFile` switches to
a new file (`TTree.cxx`).

**`TChain` and friends.**
- `TChain` concatenates trees across files.
- `TTree::AddFriend` adds columns; friends must keep the main tree's entry order (manual "trees").
- `[6.38+]` `TChain::SetBranchStatus` behaves like `TTree::SetBranchStatus`, so `SetBranchAddress` no longer
  re-enables a disabled branch (RN 6.38).

**`TNtuple` and `TNtupleD`.** Trees of `float` (`TNtuple`) or `double` (`TNtupleD`) columns.
`ReadStream` replaces the deprecated `TreeUtils.h` (RN 6.42).

**Class versions at 6.42** (§6): `TTree` 20, `TBranch` 13, `TBranchElement` 10, `TBasket` 3.

### 2.6 `RNTuple`

Sources:
- src@v6-42-00 `tree/ntuple/doc/BinaryFormatSpecification.md`
  (<https://root.cern/doc/v642/md_tree_2ntuple_2doc_2BinaryFormatSpecification.html>)
- `ROOT/RNTuple.hxx` and `ROOT/RNTupleWriteOptions.hxx` (6.42 headers)
- RN 6.26–6.42

**Concepts.**
- **Fields** form the C++ schema tree.
- **Columns** are typed, little-endian streams under a field.
- **Pages** are compressed blocks of a column; a cluster's pages cover an entry range.
- **Clusters** are grouped into cluster groups.
- **Envelopes**: Header (0x01), Footer (0x02) and Page list (0x03). Each starts with a 64-bit word holding
  the type in the low 16 bits and the uncompressed length in the high 48. Each ends with an XXH3 checksum.

**ROOT file embedding.**
- Pages and envelopes are stored in invisible, unindexed `RBlob` keys.
- The anchor is a normal `TKey` of class **`ROOT::RNTuple`** (class version 2 at 6.34–6.42).
- Its fields: version epoch, major, minor and patch (each `uint16`), then `SeekHeader`, `NbytesHeader`,
  `LenHeader`, `SeekFooter`, `NbytesFooter`, `LenFooter` and `MaxKeySize` (each `uint64`), then an XXH3
  checksum.
- The anchor is **big-endian**, like all classic TKey payloads. The RNTuple payload is **little-endian**.
- `MaxKeySize` defaults to 1 GiB (`kDefaultMaxKeySize = 0x40000000`). Larger payloads are split over
  several `RBlob`s.

**Format version.**
- Scheme: Epoch.Major.Minor.Patch. Readers must use the header's **feature flags**, not the version, to decide
  whether they can read a file.
- Binary-format version at each tag (`kVersion*` in `RNTuple.hxx`):

  | Tag | Format version |
  |---|---|
  | v6-34-00 | 1.0.0.0 |
  | v6-36-00 | 1.0.0.1 |
  | v6-38-00 | 1.0.1.0 |
  | v6-40-00 | 1.0.2.0 |
  | v6-42-00 | **1.1.0.2** |

- 1.1.0.0 introduced feature flag 0, "Nested Deferred Columns". It is set only for RNTuples that have a
  deferred column inside a collection, which merging can produce.
- The §6 anchor written by 6.42 reads `1.1.0.2`.

**Offset columns.**
- A collection (`std::vector<T>` or `RVec<T>`) is a parent field whose principal column has type `Index64`,
  `Index32`, `SplitIndex64` or `SplitIndex32`. Its child field is named `_0`. Offsets count from the start
  of the cluster (spec, "Column Description" and "std::vector").
- 64-bit offsets have been the default since 6.30 (RN 6.30).

**Column encodings.**
- "Split", plus "zigzag" for signed types: byte-split for better compression. Used by default when
  compression is on `[6.30+]` (RN 6.30).
- `Real16` `[6.32+]`.
- `Real32Trunc` and `Real32Quant` `[6.34+]`: `RField<float|double>::SetTruncated()` and `SetQuantized()`.
- `Switch` columns for `std::variant`.

**Compression blocks** use the same 9-byte block header as classic I/O (§4.2).

**Write defaults** (`RNTupleWriteOptions`):

| Option | Default |
|---|---|
| compression | **505** (`kUseGeneralPurpose`), all versions checked (6.34–6.42) |
| approximate zipped cluster size | 128 MiB `[6.36+]` (100 MB at 6.34) |
| max unzipped cluster | 10 × the zipped size |
| max unzipped page | 1 MiB |
| initial page | 16 B |
| page checksums | on |
| same-page merging | on |

The 6.42 values were printed by the §6 run.

**Supported C++ types.** The spec's "Mapping of C++ Types" section lists:
- fundamental types, `Double32_t`, `std::string`;
- `std::vector`, `RVec`, `std::array`, `T[N]`, `std::variant`, `std::pair`, `std::tuple`, `std::bitset`;
- `std::unique_ptr`, `std::optional`;
- `std::set`/`map` and their unordered and multi variants, `std::atomic`;
- enums, user classes, classes with collection proxies, SoA classes, and `RNTupleCardinality`;
- "ROOT streamed types", the streamer field `[6.34+]`.

**`RNTupleProcessor`.**
- `[6.34]` first version (chains), in `ROOT::Experimental`.
- `[6.36]` adds joins, which replace `RNTupleReader::OpenFriends()` (removed). Still experimental.
- `[6.38]` refactored. Still experimental.
- `[6.42]` single and chained processors moved to **`ROOT::RNTupleProcessor`** (`Create()`, `CreateChain()`).
  Joins remain experimental via `ROOT::Experimental::CreateRNTupleJoinProcessor`.
  Sources: RN 6.34, 6.36, 6.38, 6.42; confirmed in §6.

**Other RNTuple features at 6.42:**
- **Still experimental** (§6): `ROOT::Experimental::RNTupleImporter` (TTree→RNTuple) and
  `ROOT::Experimental::RNTupleInspector`.
- **Moved out of experimental in 6.42:** attributes and SoA I/O (RN 6.42). Yet ROOT 6.42 warns, on
  reading and writing them, that attribute sets are experimental and may not be readable later,
  and marks `RNTupleAttrWriting.hxx` as a prototype that may change without notice.
- **Merging** through `hadd`, `TFileMerger` or `RNTupleMerger` is "now considered stable" `[6.42]`. It was
  added in 6.32 (RN 6.32, 6.42).

### 2.7 Raw and metadata objects

- **`TObjString`** and **`TParameter<T>`**: small `TObject`s written with `WriteObject` or `Write` (§6
  writes both).
- **`TMacro`**: stores a macro's source lines; `TExec` stores executable commands. The `TFile` class doc
  notes that code in `TExec`, `TFormula` and `TF1` can run when objects are drawn or evaluated.
- **`TBufferFile`**: a user can serialize any dictionary-backed object into a `TBufferFile` (`WriteObject` /
  `ReadObject`) and store the bytes, for example as a `TArrayC` or in a branch. ⚠ UNVERIFIED: no official
  "recipe" page for this pattern was checked; the API exists (`TBufferFile.h`).
- **`TBufferJSON`** `[6.18+ extended]` and **`TBufferXML`/`TXMLFile`**: alternative serializations. XML
  files do not support subdirectories or trees (manual "io"; RN 6.18 for `TBufferJSON::ToJSON`).

### 2.8 What cannot be written, and workarounds

From the manual "io_custom_classes", "Restrictions", unless noted:

| Not supported (classic I/O) | Workaround |
|---|---|
| `std::shared_ptr`, `std::optional`, `std::variant` members | Mark them `//!` and store a supported equivalent. Write `#pragma read` rules (§4.1) to rebuild them. **RNTuple supports `std::optional` and `std::variant`** (spec). |
| C++ bit-fields | Store the packed integer. |
| Reference members | Use a pointer or a value. |
| Classes without a default or I/O constructor | Add `MyClass(TRootIOCtor*)`. |
| Classes without a dictionary | Generate one. `[6.40+]` `RDataFrame::Snapshot` may delegate interpreted-only types to TTree or RNTuple (RN 6.40). |
| `enum class` wider than 32 bits | Not supported: truncated on file (RN 6.36). |
| Experimental classes as persistent payloads | ROOT now removes I/O for some of them, e.g. `TMVA::Experimental::RBDT` and `SOFIE::RModel` in 6.42, because their layout isn't stable (RN 6.42). |
| A `TTree` through `ROOT::RFile` | Explicitly prevented `[6.42]`. Use `TFile`. |
| `shared_ptr` in RNTuple | Not in the RNTuple type mapping. Use `unique_ptr`/`optional`, or the streamer field. |

**How these failures actually look** (observed 6.42; `format/tests/verify_types_roundtrip.C` and a probe):

| Case | Behaviour |
|---|---|
| A compiled class with **no dictionary** | `TFile::WriteObject` prints `Unknown type for nodict, it can not be written`, returns 0, and creates no key. This one fails loudly. |
| **`std::optional<double>` through classic I/O** | `WriteObjectAny` emits only `TStreamerInfo::Build` warnings about libc++ internal base classes, then returns a byte count (154) with no error. Reading back gives `has_value()==true` with value **0** instead of 2.5. **The data is silently lost**, so do not rely on the absence of an error. |
| **`std::shared_ptr<int>` through classic I/O** | Writes with `TStreamerInfo::Build` errors (pointer member "discarding", control block "will not be saved") and a warning that the result cannot be read back. |
| **`std::optional<double>` and `RVec<float>` in RNTuple** | Round-trip correctly, both empty and engaged values. |

The same test confirms the reduced-precision encodings of §2.1 on real data. For example, `Double32_t
//[0,100,10]` stores 42.123456789 as 42.08984375, which is within 100/2¹⁰.

---

## 3. APIs

### 3.1 Object I/O

Sources: `TDirectory.h`, `TDirectoryFile.h` and `TKey.h` at 6.42; manual "root_files".

**Writing:**
- `TObject::Write(name=nullptr, option=0, bufsize=0)` writes to `gDirectory` or its own directory.
- `TDirectory::WriteObject(const T* obj, const char* name, Option_t* opt="", Int_t bufsize=0)` works for any
  class with a dictionary, `TObject` or not.
- `WriteTObject` is the `TObject` variant.

**Reading:**
- `TDirectory::Get<T>(name)` (typed, `[6.20+]` per the class reference ⚠ version UNVERIFIED) or the
  untyped `Get(name)`.
- `TDirectory::GetObject(name, T*& ptr)` returns null if the type doesn't match.
- `TKey::ReadObj()` (for `TObject`) and `TKey::ReadObjectAny(const TClass*)` read from a key.

**Python.** `file["name"]` is the supported syntax `[6.32+]`. Attribute access `file.name` was removed in
6.38 (RN 6.38).

**Auto-registration.** `TH1`s register in `gDirectory`. `[6.40+]` `ROOT::Experimental::DisableObjectAutoRegistration()`
is an experimental opt-out; ROOT 7 will make it the default (RN 6.40, "Experimental features").

### 3.2 Columnar I/O

**`TTree`.** Write with `Branch(...)`, `Fill()` and `Write()`. Read with `SetBranchAddress(...)` +
`GetEntry(i)`, or with `TTreeReader`. The manual advises using `RDataFrame` unless low-level I/O is needed
("trees").

**`RNTupleWriter` / `RNTupleReader`** `[ROOT:: namespace 6.36+]`:

```cpp
auto model = ROOT::RNTupleModel::Create();
auto pt = model->MakeField<float>("pt");
auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "ntpl", "out.root");   // or ::Append(..., *tfile)
*pt = 1.f; writer->Fill();
writer.reset();                                   // commit
auto reader = ROOT::RNTupleReader::Open("ntpl", "out.root");
```

Notes on this API:
- **Commit and cycles.** Committing an `Append`ed writer calls `TFile::Write()`, so other in-memory objects
  in that directory get a new key cycle. This is in src@v6-42-00 `tree/ntuple/src/RMiniFile.cxx` and
  visible in §6 as `h;2` and `t;2`.
- **Lazy metadata** `[6.42]`: `RNTupleReader` loads page-location metadata lazily by default. Set
  `RNTupleReadOptions` metadata mode `kEager` for the old behaviour (RN 6.42).
- **Parallel writing.** `RNTupleParallelWriter` and `RNTupleFillContext` moved to `ROOT::` in 6.38. They
  were added in 6.32 (RN 6.32, 6.38).
- **Raw pointers.** `ROOT::Detail::RRawPtrWriteEntry` became stable in 6.40 (RN 6.40).

**`RDataFrame`.**
- History: created as `ROOT::Experimental::TDataFrame` `[6.10]` (RN 6.10). Renamed to `ROOT::RDataFrame`,
  moved out of Experimental and into its own `libROOTDataFrame` `[6.14]` (RN 6.14).
- Reading: `RDataFrame(tree, files)` infers whether the input is a TTree or an RNTuple `[6.32+]` (RN 6.32).
- **The RNTuple data source** moved from experimental to `ROOT::RDF` in 6.36 (RN 6.36).

**`Snapshot`** writes a dataset, controlled by `ROOT::RDF::RSnapshotOptions`. Defaults read from
`RSnapshotOptions.hxx` at each tag:

| ROOT | `fCompressionAlgorithm` | `fCompressionLevel` | Effective TTree output | Effective RNTuple output |
|---|---|---|---|---|
| 6.14 | `kLZ4` | 4 | **404** | n/a |
| 6.16–6.36 | `kZLIB` | 1 | **101** | 101 at 6.36 ⚠ see below |
| 6.38 | `kZSTD` | 5 | **505** | 505 |
| 6.40, 6.42 | `kUndefined` | 0 | resolved to **101** | resolved to **505** |

- The ⚠ on the 6.36 row: in 6.36 RNTuple Snapshot, which was new then, takes the same default fields.
  ⚠ UNVERIFIED: whether 6.36 applied 101 to RNTuple output; no release note states it.
- The 6.40 behaviour is from RN 6.40 and the `RSnapshotOptions` documentation table at v6-40-00: "If the
  default value of `fCompressionAlgorithm` is not modified, the compression level is changed to 1 by default
  for TTree and 5 by default for RNTuple". The §6 run prints `fCompressionAlgorithm=6` (`kUndefined`) and
  `fCompressionLevel=0`.
- Other `RSnapshotOptions` fields, unchanged across the tags checked unless noted:

  | Field | Default |
  |---|---|
  | `fMode` | `"RECREATE"` |
  | `fAutoFlush` | 0 |
  | `fSplitLevel` | 99 |
  | `fLazy` | false |
  | `fOverwriteIfExists` | false |
  | `fVector2RVec` | true |
  | `fBasketSize` | −1 `[6.36+]` |
  | `fOutputFormat` | `ESnapshotOutputFormat::kDefault` `[6.36+]`; choices `kTTree`, `kRNTuple` |
  | `fIncludeVariations` | false `[6.38+]` |

Snapshot to RNTuple:
- `[6.36]` Single-threaded Snapshot to RNTuple, opted into via `RSnapshotOptions`. Snapshotting a
  **TTree-based** RDataFrame to RNTuple is **not** supported in 6.36; `RNTupleImporter` is the recommended
  converter (RN 6.36).
- `[6.38]` Multithreaded Snapshot to RNTuple when `ROOT::EnableImplicitMT()` is on and `fOutputFormat ==
  kRNTuple`. Snapshot of systematic variations is experimental and TTree-only (RN 6.38).

### 3.3 PyROOT, uproot 5.x and JSROOT

**PyROOT** gives the same C++ API through dynamic bindings:
- `[6.36]` UHI-compliant histograms (RN 6.36).
- `[6.38]` Python ≥ 3.9 required (RN 6.38).
- `[6.40]` memory-ownership heuristics changed (RN 6.40).
- `[6.42]` the Python–C++ layer was **replaced by "cppjit"**, which relies on Clang's AST and Cling. Alpha
  Python wheels ship for macOS and ARM Linux (RN 6.42, Introduction).
- **6.42 PyROOT pitfalls met while writing `format/tests/`** (observed with Python 3.15 on Homebrew):
  - The templated-getter subscript `f.Get["ROOT::RNTuple"]("name")` raises
    `TypeError: 'method' object is not subscriptable`.
  - Passing an anchor or creating `ROOT.Experimental.RNTupleInspector` from Python crashed the interpreter
    inside `cppjit::cpyrt::CreateScopeProxy`. The workaround is a small C++ helper declared with
    `gInterpreter.Declare` that returns plain numbers.
  - A histogram taken from a temporary `ROOT.TFile.Open(path).Get(...)` dangles once the file is garbage
    collected (segfault). Keep the `TFile` referenced while you use its objects, in line with the 6.40 ownership
    change.
  - `gSystem.RedirectOutput` swaps file descriptor 1, so unflushed Python output ends up in the redirect target.
    Flush first, or run `TFile::Map()` in a child process.

**uproot 5.x** (scikit-hep, *not* part of ROOT) is a pure-Python reader and writer. Source: GitHub release
notes, <https://github.com/scikit-hep/uproot5/releases>. Latest checked: v5.7.8, 2026-11-24.
- **Reading RNTuple:**
  - 5.0.0 (2022-12): first reader.
  - 5.3.2: RC2.
  - **5.5.1 (2024-11): RNTuple 1.0.0.0.**
  - 5.7.2: 1.0.1.0 (attribute set record frame).
- **Writing RNTuple:** basic writing in **5.6.0 (2025-03)**. "Switch to writing RNTuples by default" in
  **5.7.0 (2026-01)**; the docs were updated to say so in 5.7.4. Per scikit-hep/uproot5#1556, the change is
  that `file[name] = data` (`__setitem__`) now writes an RNTuple instead of a TTree.
- Strict dependencies (README): Awkward, Cramjam, xxhash, fsspec, NumPy and packaging. `s3fs` is needed for
  `s3://`, and the `xrootd` Python package for `root://`.
- ⚠ UNVERIFIED: whether uproot reads RNTuples carrying the 1.1 feature flag.

**JSROOT** is ROOT's JavaScript reader and drawer:
- **Versions bundled per tag:**

  | ROOT | JSROOT | Where read |
  |---|---|---|
  | 6.28.00 | `7.3.x` | `js/modules/core.mjs` |
  | 6.30.00 | 7.5.2 | `js/modules/core.mjs` |
  | 6.32.00 | 7.7.0 | `js/modules/core.mjs` |
  | 6.34.00 | 7.8.0 | `js/modules/core.mjs` |
  | 6.36.00 | 7.9.1 | `js/modules/core.mjs` |
  | 6.38.00 | **7.10.1** | `js/modules/core.mjs` |
  | 6.40.00 | 7.11.0 | `js/modules/core.mjs` |
  | 6.42.00 | 7.12.0 | RN 6.42 "Built-in packages"; installed `HttpServ.JSRootPath` |

  RN 6.38 lists JSROOT 7.10.0, while the tag holds 7.10.1.
- **Capabilities:**
  - Reads ROOT files over HTTP and draws objects.
  - Reads and draws `TTree` data (JSROOT docs, `docs/JSROOT.md` in root-project/jsroot).
  - `RNTuple` support and `RTreeMapPainter` arrived with JSROOT 7.10 (RN 6.38).
  - ⚠ UNVERIFIED: whether JSROOT writes binary `.root` files. It is not documented, so this report makes no
    claim.

---

## 4. Schema evolution and compression

### 4.1 Class versions, checksums and I/O customization rules

Source: manual <https://root.cern/manual/io/> ("Dealing with changes in class layouts").

**Class version and checksum.**
- Each written class records its **class version** (`ClassDef`) and a **checksum** of its layout in its
  `TStreamerInfo` (§1.3; the §6 run prints both).
- Classes without `ClassDef` (version unset) are identified by checksum.
- A version-0 class is not persistent.

**Automatic schema evolution** handles:
- reordering members;
- adding a member (it keeps its constructor value) or removing one;
- moving a member between base and derived classes;
- changing a simple type, including to or from `Double32_t`/`Float16_t`;
- adding or removing a base class;
- converting between `T*`, `T` and `unique_ptr<T>`;
- converting between C arrays and `std::array`, and between `//[n]` arrays and `std::vector`;
- converting between STL sequence kinds, and between associative kinds and `vector<pair<K,V>>`.

**I/O customization rules** (`#pragma read` in LinkDef, or `TSchemaRule` / `TSchemaRuleSet` through the C++
API):

```text
#pragma read sourceClass="ClassA" source="double m_a; double m_b" version="[4-5,7,12-]" \
             checksum="[12345]" targetClass="ClassB" target="m_x" embed="true" include="cmath" \
             code="{ m_x = onfile.m_a * onfile.m_b; }"
```

The rule arguments:
- `sourceClass`, `targetClass`, `source` and `target` are mandatory.
- At least one of `version` or `checksum` must be given.
- `embed` (default true) writes the rule into the output file. This is the `listOfRules` record seen in §6.
- The code can use `newObj`, `oldObj`, the target members, and `onfile.<member>`.
- `#pragma readraw` exists for raw-buffer rules. ⚠ UNVERIFIED: it is not covered on the current manual page.

**Changes by version:**
- `[6.36]` a `CanIgnore` attribute silences the warning when a rule's input is missing (RN 6.36).
- **RNTuple** supports I/O rules from 6.30 (transient-member targets, RN 6.30). It gained **automatic** schema
  evolution in 6.38 (RN 6.38; `tree/ntuple/doc/SchemaEvolution.md`).

### 4.2 Compression

Sources: src@v6-42-00 `core/foundation/inc/Compression.h` (installed as `Compression.h`) and
`core/zip/src/RZip.cxx`; release notes as cited.

**Encoding.** `settings = algorithm*100 + level`.
`RCompressionSetting::AlgorithmFromCompressionSettings(s) = min(kUndefined, s/100)`. Level 0 means
uncompressed.

| Algorithm id | Name | Block header magic (`RZip.cxx`) | Available since |
|---|---|---|---|
| 0 | `kUseGlobal` (use `R__ZipMode`) | — | — |
| 1 | ZLIB | `'Z' 'L' 0x08` | all versions |
| 2 | LZMA | `'X' 'Z' 0x00` | before 6.08 (present at v6-08-00) |
| 3 | old algorithm (deprecated) | `'C' 'S' 0x08` | legacy |
| 4 | LZ4 | `'L' '4' <major>` | **6.12** (first in dev tag v6-11-02; absent at v6-10-00). Read support backported to 5.34/38, 6.08/06, 6.10/08 and 6.12/02 (RN 6.14). |
| 5 | ZSTD | `'Z' 'S' 0x01` | **6.20** (RN 6.20; `core/zstd` first at v6-20-00) |
| 6 | `kUndefined` | — | — |

**Block framing.**
- Each compressed chunk carries a **9-byte header**: 3 bytes of algorithm magic, a 3-byte little-endian
  compressed size, and a 3-byte little-endian uncompressed size (`HDRSIZE 9` in `RZip.cxx`; RNTuple spec
  "Compression Block").
- A chunk holds at most 2²⁴−1 bytes uncompressed, so larger buffers are split into several chunks.
- `[6.42]` fixed a bug where buffers of just over 2²⁴ bytes were written uncompressed (RN 6.42, issue
  #23706).

**Named presets** (`RCompressionSetting::EDefaults`, confirmed by the §6 run):

| Preset | Value |
|---|---|
| `kUseCompiledDefault` | 101 |
| `kUseAnalysis` | 404 |
| `kUseGeneralPurpose` | 505 |
| `kUseSmallest` | 207 |

**Per-algorithm default levels** (`ELevel`):

| Algorithm | Default level |
|---|---|
| ZLIB | 1 |
| LZ4 | 4 |
| ZSTD | 5 |
| old algorithm | 6 |
| LZMA | 7 |

**LZ4 levels `[6.42]`** follow the `lz4` CLI:

| Level | Compressor |
|---|---|
| 1 | fast |
| 2 | LZ4 1.10 "faster HC" |
| 3–9 | HC |

Before 6.42, levels 1–3 produced identical output. The format is unchanged (RN 6.42).

**Defaults by container:**

| Container | Default | Since / source |
|---|---|---|
| `TFile` | 101 (ZLIB-1) | Constructor default `kUseCompiledDefault`. History: ZLIB until 6.12, **LZ4-4 in 6.14**, back to ZLIB-1 in 6.16 because of LZ4 "corner cases" (RN 6.14, 6.16). `Root.CompressionAlgorithm: 0` in `system.rootrc` defers to `R__ZipMode` (= ZLIB). The `compression_default` build option was removed in 6.40 because "it didn't actually work" (RN 6.40). |
| `TTree` / `TBranch` | Inherits the file's setting when the branch is created (`TBranch::Init`: `compress == -1` → `file->GetCompressionSettings()`) | §6 prints `TBranch x compression = 101`. |
| `RNTuple` | 505 (ZSTD-5) | `RNTupleWriteOptions::fCompression{kUseGeneralPurpose}` at 6.34–6.42. The manual "io" says: "The default compression for RNTuple is ZSTD level 5; for everything else it's zlib with compression level 1." |
| `RDataFrame::Snapshot` | See the table in §3.2 | 6.38: 505; 6.40: TTree 101, RNTuple 505 |
| `hadd` | 101 unless `-f[0-9]…`, `-ff` or `-fk` is given | §5.3 |

---

## 5. Version timeline

### 5.1 Comparison table

| Topic | ROOT 5 (≤5.34) | Early ROOT 6 (6.00–6.26) | 6.28–6.34 | 6.36–6.42 |
|---|---|---|---|---|
| Interpreter / dictionaries | CINT, `rootcint`, Reflex/`genreflex` | **Cling** (6.00). `rootcling` emits `.pcm`, and `rootcint` redirects to it (RN 6.00). | Cling on LLVM 18 at 6.34 (RN 6.34) | LLVM 20 at 6.38 (RN 6.38), LLVM 22 at 6.42. PyROOT moved to cppjit in 6.42. |
| Default `TFile` compression | ZLIB | ZLIB, except **LZ4-4 in 6.14**, then ZLIB-1 again from 6.16 | ZLIB-1 (101) | ZLIB-1 (101) |
| Compression algorithms | ZLIB, LZMA, old; LZ4 reading backported to 5.34/38 | LZ4 from 6.12; **ZSTD from 6.20** | same | LZ4 levels remapped in 6.42 |
| Dataframe | — | `TDataFrame` (Experimental) 6.10; **`RDataFrame` 6.14** | RNTuple data source (Experimental); format inference 6.32 | RNTuple data source in `ROOT::RDF` (6.36). Snapshot→RNTuple: 6.36 single-threaded, 6.38 multithreaded. |
| `Snapshot` default compression | — | 404 at 6.14, then 101 | 101 | 101 (6.36), **505 (6.38)**, then 101 for TTree and 505 for RNTuple (6.40+) |
| `RNTuple` | — | Experimental, format v0, then v1 draft (6.26) | Experimental API. Format RC2 at 6.32; **binary format 1.0.0.0 final at 6.34**, which breaks with older experimental data. Anchor class is `ROOT::RNTuple` from 6.34 (was `ROOT::Experimental::RNTuple`, version 4, at 6.32). | **Public API in `ROOT::` (6.36)**; parallel writer (6.38); processor single/chain, attributes and SoA (6.42). Format 1.0.0.1 to 1.1.0.2. |
| Remote I/O | `TNetFile`/`rootd`, `TWebFile`, `TXNetFile` | `TNetXNGFile`, Davix for HTTP and S3, `TS3WebFile` | same | curl HTTP backend (6.40, default 6.42). `TWebFile`, `TNetFile` and `TS3WebFile` removed in 6.42. |
| JSROOT bundled | — | — | 7.3.x / 7.5.2 / 7.7.0 / 7.8.0 | 7.9.1 / 7.10.1 / 7.11.0 / 7.12.0 |

### 5.2 Breakdown: ROOT 5 to 6

- **CINT to Cling `[6.00]`.** ROOT 6.00.00 was released 2014-05-30 with Cling, a C++11 interpreter on
  Clang/LLVM, replacing CINT. `rootcling` succeeds `rootcint`, and `genreflex` remains. The tools now generate
  **pcm files** that "must reside in the same directory of the libraries". `rlibmap` was dropped. Classes with
  an external `Streamer` are no longer split. Source: <https://root.cern/root/html600/notes/release-notes.html>.
- **File format continuity.** ROOT 6 reads ROOT 5 files: the container (§1) and `TStreamerInfo` are shared.
  ⚠ UNVERIFIED: no single release note states the general guarantee. It follows from the format documentation
  and from `TFile::Init` accepting any `fVersion`, which warns only on certain mismatches. JSROOT 7.10 added
  reading of `TBranch` from "very old ROOT files with custom streamers" (RN 6.38).
- **RDataFrame `[6.14]`.** Promoted from `ROOT::Experimental::TDataFrame` (introduced 6.10) to
  `ROOT::RDataFrame` (RN 6.10, 6.14).
- **LZ4.** The request said "LZ4 in 6.10"; that is **not accurate**. LZ4 code is absent at v6-10-00 and first
  appears at dev tag v6-11-02, so the 6.12 series. It became the default in 6.14 and was reverted in 6.16. Read
  support was backported to 6.10/08 (RN 6.14).
- **ZSTD `[6.20]`.** Added with `SetCompressionSettings(505)` or `kUseGeneralPurpose` (RN 6.20).

### 5.3 Breakdown: 6.28–6.34

- **RNTuple** was in `ROOT::Experimental` throughout, with breaking format changes:
  - 6.30: 64-bit offsets by default, split/zigzag encodings, late model extension, `RNTupleImporter`.
  - 6.32: format RC2 (older RNTuples unreadable), `RNTupleParallelWriter`, `RNTupleInspector`, `hadd`
    merging, `Real16`.
  - **6.34: binary format 1.0 finalized.** "Future versions of ROOT will be able to read back RNTuple data
    written as of this release", but the API is "not yet moving out of `ROOT::Experimental`". Also in 6.34:
    the streamer field, truncated and quantized floats, the first `RNTupleProcessor`, and Direct I/O for
    writing.
  - Sources: RN 6.30, 6.32, 6.34.
- **"Snapshot to RNTuple" in 6.28–6.34: corrected.** No release note in 6.28–6.34 adds it. Single-threaded
  Snapshot to RNTuple appears in **6.36** (RN 6.36).
- **"Large files" in 6.28–6.34: not supported by the sources.** No release note in 6.28–6.34 introduces large
  `TFile` support. The >2 GB layout (§1.1) is much older. The 1 GiB `TKey` limit is handled for RNTuple by the
  anchor's `MaxKeySize`, which already exists in spec 1.0.0.0 at v6-34-00.

### 5.4 Breakdown: 6.36–6.42

**The RNTuple namespace promotion `[6.36]`: confirmed.** About fifty types moved from `ROOT::Experimental`
to `ROOT`, following the HEP-CCE review. They include `RNTupleReader`, `RNTupleWriter`, `RNTupleModel`,
`RNTupleDescriptor`, `REntry`, `RField*`, `RNTupleView`, `RNTupleReadOptions` and `RNTupleWriteOptions`.
Renames: `EColumnType`→`ENTupleColumnType`, `RNTupleClusterRange`→`RNTupleLocalRange`, and
`REntry::RFieldToken`→`RFieldToken` (RN 6.36). Then:
- `[6.38]` `RNTupleParallelWriter` and `RNTupleFillContext` moved (RN 6.38).
- `[6.40]` `RRawPtrWriteEntry` became `ROOT::Detail` (RN 6.40).
- `[6.42]` `RNTupleProcessor` (single/chain), attributes and SoA moved; `RFile` became `ROOT::RFile`
  (RN 6.42).

**"Alias removal in 6.38": not confirmed; corrected.**
- At tag v6-36-00, and at the latest 6.36 patch tag v6-36-14, the RNTuple headers contain no
  `ROOT::Experimental::RNTupleReader`/`RNTupleWriter`/… compatibility aliases. The only `using` declarations
  go the other way, re-exporting `ROOT::Experimental::RNTupleProcessor`.
- Neither RN 6.36 nor RN 6.38 mentions transitional aliases or their removal.
- The 6.36 move was therefore a **direct break** for code spelling `ROOT::Experimental::RNTupleReader`. In
  6.42, `ROOT::Experimental::RNTupleReader`, `RNTupleWriter` and `RNTuple` do not exist (§6).
- Two deprecations scheduled in 6.38 for removal in 6.42 are unrelated to the promotion:
  `RFieldBase::RCategory`→`ECategory` and `ENTupleStructure::kLeaf`→`kPlain`. Source: `R__DEPRECATED(6, 42,
  …)` in `RField.hxx` and `RNTupleTypes.hxx` at v6-38-00.

**Snapshot default compression 101 → 505 in 6.38: confirmed, and reverted for TTree in 6.40.**
- RN 6.38: "changed from 101 (ZLIB level 1, the TTree default) to 505 (ZSTD level 5)". `RSnapshotOptions.hxx`
  at v6-38-00 has `kZSTD`/5.
- RN 6.40: "The change of default compression settings used by Snapshot for the TTree output data format
  introduced in 6.38 … is reverted". ZSTD did not always outperform ZLIB, notably for collection branches that
  are mostly empty. The new defaults are `kUndefined`/0, resolved to 101 for TTree and 505 for RNTuple.
- So **505 is the TTree Snapshot default only in 6.38.**

**Snapshot template arguments, deprecated in 6.38: confirmed. "Removed in 6.40": wrong; corrected.**
- RN 6.38: `Snapshot<int,float>(…)` is redundant, "The Snapshot template is now deprecated … scheduled for
  removal in ROOT 6.40". At v6-38-00 the overload carries `R__DEPRECATED(6, 40, …)`.
- At v6-40-00 **and** v6-42-00 the templated overload still exists, now marked `[[deprecated("Snapshot is not
  any more a template. You can safely remove the template parameters.")]]`.
- Neither RN 6.40 nor RN 6.42 lists its removal.

**`hadd` and `TFileMerger` options `[6.36+]`** (RN 6.36). Pass them through `TFileMerger::SetMergeOptions`
as whitespace-separated strings:

| Option | Effect |
|---|---|
| `FirstSrcCompression` | The class-specific merger uses the first source's compression. Currently honoured only by the RNTuple merger. |
| `DefaultCompression` | Use the class-specific default: for RNTuple, ZSTD instead of the `TFile`'s ZLIB. `hadd` sets this automatically when no compression option is given. |
| `rntuple.MergingMode=(Filter\|Union\|Strict)` | RNTuple merging mode. |
| `rntuple.ErrBehavior=(Abort\|Skip)` | Behaviour on error. |
| `rntuple.ExtraVerbose` | More output. |

In src@v6-42-00 `main/src/hadd.cxx`:
- With no `-f…`: output compression is `kUseCompiledDefault` (101) for `TFile` and metadata, and
  `DefaultCompression` is set, so RNTuples are written as 505.
- With `-ff` or `-fk`: the first input's setting is used, plus `FirstSrcCompression`.
- `-f[0-9]…` takes `algo*100+level`. The documented default is 101.
- `hadd` has no dedicated flag for `rntuple.MergingMode`; it is reachable only through `TFileMerger`.
- RNTuple merging was declared **stable in 6.42** (RN 6.42).

**Verified on real files** (`format/tests/verify_merge_and_recovery.py`, 6.42):
- Default `hadd` of two ZLIB-101 TTree files keeps 101 and **copies the baskets without recompressing them**:
  the output's zipped bytes equal the sum of the inputs. This is `TFileMerger`'s `" fast"` path, taken when the
  compression does not change.
- `hadd -f505` recompresses the baskets.
- `TFileMerger` with `kOnlyListed` and `AddObjectNames("h1")` writes only `h1`.
- For RNTuple inputs written at 207, default `hadd` outputs **505** (`DefaultCompression`), and `hadd -ff`
  keeps **207** (`FirstSrcCompression`).

**Unclosed files** (same test):
- If the crash came after `TTree::AutoSave("SaveSelf")`, the file opens normally with no recovery.
- After a plain `AutoSave()`, opening triggers `TFile::Recover`: it logs `recovered key TTree:t at address …`,
  sets `TFile::kRecovered`, and the tree comes back at its last auto-save.
- With `TFile.Recover` set to 0, the same file opens as a zombie.

**JSROOT.** 7.9.1 at 6.36.00, 7.10.1 at 6.38.00, 7.11.0 at 6.40.00, 7.12.0 at 6.42 (§3.3).

**Forward and backward compatibility rules** (each item sourced as noted):

| Topic | Rule |
|---|---|
| Classic files: backward | Newer ROOT reads older files through `TStreamerInfo` and schema evolution (§4.1). |
| Classic files: forward | Not guaranteed in general. Specific cases: (1) LZ4-compressed files need ≥ 5.34/38, 6.08/06, 6.10/08 or 6.12/02 (RN 6.14). (2) ZSTD needs ≥ 6.20 (RN 6.20). (3) Since 6.30, files need `TFile.v630forwardCompatibility: yes` to be read correctly by unpatched releases older than 6.30 (`TFile.h`, `system.rootrc`). (4) `TStreamerInfo` v10 `[6.36]` marks files that may hold non-32-bit `enum class` (RN 6.36). (5) 6.42 LZ4 levels 2 and 3 stay readable by older ROOT (RN 6.42). |
| RNTuple | Pre-1.0 (epoch 0) data is **not readable** by 6.34+ (RN 6.34; spec "Versioning Notes"). Data written as 1.x is promised to be readable by future ROOT (RN 6.34). Forward compatibility is decided by **feature flags**: a reader must abort on unknown flags. Flag 0 (1.1.0.0) is set only when a nested deferred column exists. Minor-version features are ignorable by older readers (spec). RN 6.38 fixes reading 6.34 RNTuples without normalized type names (#19442). RN 6.42 fixes merging RNTuples produced with ROOT ≤ 6.34 (#22130). |

### 5.5 Summary of the request's hypotheses

| Hypothesis | Verdict | Evidence |
|---|---|---|
| RNTuple namespace promotion in 6.36 | **Confirmed** | RN 6.36 "RNTuple"; v6-36-00 headers |
| Alias removal in 6.38 | **Not supported**: no aliases existed to remove | v6-36-00 and v6-36-14 headers; RN 6.36 and 6.38 silent |
| Snapshot default 101→505 in 6.38 | **Confirmed**, but **reverted for TTree in 6.40** | RN 6.38, RN 6.40; `RSnapshotOptions.hxx` at 6.38 and 6.40 |
| Snapshot templates deprecated in 6.38 | **Confirmed** | RN 6.38; `R__DEPRECATED(6,40,…)` at v6-38-00 |
| Snapshot templates removed in 6.40 | **Wrong**: still present, deprecated, in 6.40 and 6.42 | `RInterface.hxx` at v6-40-00 and v6-42-00 |
| RDataFrame in 6.14 | **Confirmed** (as the rename of 6.10's `TDataFrame`) | RN 6.10, 6.14 |
| LZ4 in 6.10 | **Corrected**: code first in the 6.12 series; reading backported to 6.10/08; default only in 6.14 | Tag trees; RN 6.14, 6.16 |
| ZSTD in 6.20 | **Confirmed** | RN 6.20; `core/zstd` at v6-20-00 |
| Snapshot to RNTuple in 6.28–6.34 | **Corrected**: added in 6.36 (single-threaded), 6.38 (multithreaded) | RN 6.36, 6.38 |
| "Large files" in 6.28–6.34 | **Not supported by sources** | §5.3 |

---

## 6. Verification appendix

### 6.1 Script

The script is a Cling macro, `verify_root_io.C`. Run it with `root -l -b -q verify_root_io.C`. It writes
`verify_root_io.root` (about 10 kB) in the current directory, and peaked at about 640 MB RSS.

```cpp
// verify_root_io.C -- prints the facts the ROOT I/O reference relies on.
// Usage:  root -l -b -q verify_root_io.C
// Writes one small file, verify_root_io.root, in the current directory.
#include <TROOT.h>
#include <TEnv.h>
#include <TFile.h>
#include <TKey.h>
#include <TH1F.h>
#include <TObjString.h>
#include <TParameter.h>
#include <TTree.h>
#include <TBranch.h>
#include <TStreamerInfo.h>
#include <TStreamerElement.h>
#include <TClass.h>
#include <TList.h>
#include <Compression.h>
#include <ROOT/RNTuple.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RSnapshotOptions.hxx>

#include <cstdint>
#include <cstdio>
#include <fstream>
#include <vector>

namespace {
std::uint32_t be32(const unsigned char *p) { return (std::uint32_t(p[0]) << 24) | (p[1] << 16) | (p[2] << 8) | p[3]; }
std::uint64_t be64(const unsigned char *p) { return (std::uint64_t(be32(p)) << 32) | be32(p + 4); }
std::uint16_t be16(const unsigned char *p) { return std::uint16_t((p[0] << 8) | p[1]); }
} // namespace

void verify_root_io(const char *fname = "verify_root_io.root")
{
   printf("== 1. ROOT version\n");
   printf("gROOT->GetVersion()    = %s\n", gROOT->GetVersion());
   printf("gROOT->GetVersionInt() = %d\n", gROOT->GetVersionInt());
   printf("gROOT->GetGitCommit()  = %s\n", gROOT->GetGitCommit());

   printf("\n== 2. Compression defaults\n");
   using RCS = ROOT::RCompressionSetting;
   printf("EDefaults: kUseGlobal=%d kUseCompiledDefault=%d kUseAnalysis=%d kUseGeneralPurpose=%d kUseSmallest=%d\n",
          RCS::EDefaults::kUseGlobal, RCS::EDefaults::kUseCompiledDefault, RCS::EDefaults::kUseAnalysis,
          RCS::EDefaults::kUseGeneralPurpose, RCS::EDefaults::kUseSmallest);
   printf("EAlgorithm: kZLIB=%d kLZMA=%d kOldCompressionAlgo=%d kLZ4=%d kZSTD=%d kUndefined=%d\n",
          RCS::EAlgorithm::kZLIB, RCS::EAlgorithm::kLZMA, RCS::EAlgorithm::kOldCompressionAlgo,
          RCS::EAlgorithm::kLZ4, RCS::EAlgorithm::kZSTD, RCS::EAlgorithm::kUndefined);
   printf("rootrc Root.CompressionAlgorithm = %d\n", gEnv->GetValue("Root.CompressionAlgorithm", -999));
   ROOT::RNTupleWriteOptions wopts;
   printf("RNTupleWriteOptions().GetCompression() = %u\n", wopts.GetCompression());
   printf("RNTupleWriteOptions: approxZippedCluster=%zu maxUnzippedPage=%zu pageChecksums=%d\n",
          wopts.GetApproxZippedClusterSize(), wopts.GetMaxUnzippedPageSize(), (int)wopts.GetEnablePageChecksums());
   ROOT::RDF::RSnapshotOptions sopts;
   printf("RSnapshotOptions: fCompressionAlgorithm=%d fCompressionLevel=%d fSplitLevel=%d fAutoFlush=%d fMode=%s\n",
          (int)sopts.fCompressionAlgorithm, sopts.fCompressionLevel, sopts.fSplitLevel, sopts.fAutoFlush,
          sopts.fMode.c_str());

   printf("\n== 3. Write a small file: %s\n", fname);
   {
      std::unique_ptr<TFile> f(TFile::Open(fname, "RECREATE"));
      printf("new TFile GetCompressionSettings() = %d (algorithm %d, level %d)\n", f->GetCompressionSettings(),
             f->GetCompressionAlgorithm(), f->GetCompressionLevel());
      TH1F h("h", "a histogram", 10, 0., 1.);
      h.Fill(0.5);
      h.Write();
      TObjString s("hello");
      f->WriteObject(&s, "str");
      TParameter<double> p("par", 3.14);
      p.Write();
      TTree t("t", "a tree");
      float x = 0;
      std::vector<int> v;
      auto bx = t.Branch("x", &x, "x/F");
      t.Branch("v", &v);
      printf("TBranch x compression = %d (inherited from the file)\n", bx->GetCompressionSettings());
      for (int i = 0; i < 5; ++i) {
         x = i;
         v.assign(i, i);
         t.Fill();
      }
      t.Write();
      auto model = ROOT::RNTupleModel::Create();
      auto pt = model->MakeField<float>("pt");
      auto ws = model->MakeField<std::vector<float>>("ws");
      auto writer = ROOT::RNTupleWriter::Append(std::move(model), "ntpl", *f);
      for (int i = 0; i < 5; ++i) {
         *pt = i;
         ws->assign(i, 1.f);
         writer->Fill();
      }
      writer.reset(); // commits the RNTuple
      h.SetDirectory(nullptr); // already written explicitly; keep Close() from writing it again
      t.SetDirectory(nullptr);
   }

   printf("\n== 4. File header bytes (first 100 bytes, big-endian)\n");
   std::vector<unsigned char> hdr(100);
   {
      std::ifstream in(fname, std::ios::binary);
      in.read(reinterpret_cast<char *>(hdr.data()), hdr.size());
   }
   for (int i = 0; i < 100; ++i)
      printf("%02x%s", hdr[i], (i % 20 == 19) ? "\n" : " ");
   const unsigned char *b = hdr.data();
   std::uint32_t version = be32(b + 4);
   bool big = version >= 1000000;
   printf("magic          = '%c%c%c%c'\n", b[0], b[1], b[2], b[3]);
   printf("fVersion       = %u (%s header)\n", version, big ? "large, 8-byte" : "small, 4-byte");
   printf("fBEGIN         = %u\n", be32(b + 8));
   if (!big) {
      printf("fEND           = %u\n", be32(b + 12));
      printf("fSeekFree      = %u\n", be32(b + 16));
      printf("fNbytesFree    = %u\n", be32(b + 20));
      printf("nfree          = %u\n", be32(b + 24));
      printf("fNbytesName    = %u\n", be32(b + 28));
      printf("fUnits         = %u\n", b[32]);
      printf("fCompress      = %u\n", be32(b + 33));
      printf("fSeekInfo      = %u\n", be32(b + 37));
      printf("fNbytesInfo    = %u\n", be32(b + 41));
      printf("fUUID version  = %u\n", be16(b + 45));
   } else {
      printf("fEND           = %llu\n", (unsigned long long)be64(b + 12));
      printf("fSeekFree      = %llu\n", (unsigned long long)be64(b + 20));
      printf("fUnits         = %u\n", b[40]);
      printf("fCompress      = %u\n", be32(b + 41));
      printf("fSeekInfo      = %llu\n", (unsigned long long)be64(b + 45));
   }

   printf("\n== 5. Keys and TStreamerInfo listing\n");
   std::unique_ptr<TFile> f(TFile::Open(fname, "READ"));
   printf("TFile::GetVersion()=%d GetBEGIN()=%lld GetEND()=%lld GetSeekInfo()=%lld GetSeekFree()=%lld\n",
          f->GetVersion(), f->GetBEGIN(), f->GetEND(), f->GetSeekInfo(), f->GetSeekFree());
   for (auto *obj : *f->GetListOfKeys()) {
      auto *k = static_cast<TKey *>(obj);
      printf("key %-6s class=%-22s cycle=%d version=%d keylen=%d nbytes=%d objlen=%d seekkey=%lld\n", k->GetName(),
             k->GetClassName(), k->GetCycle(), k->GetVersion(), k->GetKeylen(), k->GetNbytes(), k->GetObjlen(),
             k->GetSeekKey());
   }
   std::unique_ptr<TList> infos(f->GetStreamerInfoList());
   for (auto *obj : *infos) {
      auto *si = dynamic_cast<TStreamerInfo *>(obj);
      if (!si) {
         printf("  [non-TStreamerInfo record] %s (%s)\n", obj->GetName(), obj->ClassName());
         continue;
      }
      printf("  StreamerInfo %-28s classversion=%-3d checksum=0x%08x elements=%d\n", si->GetName(),
             si->GetClassVersion(), si->GetCheckSum(), si->GetElements() ? si->GetElements()->GetEntries() : 0);
   }
   printf("TStreamerInfo::Class_Version() = %d\n", TStreamerInfo::Class_Version());
   printf("TKey::Class_Version()          = %d\n", TKey::Class_Version());
   printf("TFile::Class_Version()         = %d\n", TFile::Class_Version());
   printf("TTree::Class_Version()         = %d\n", TTree::Class_Version());

   printf("\n== 6. RNTuple\n");
   auto anchor = f->Get<ROOT::RNTuple>("ntpl");
   printf("anchor version on file = %u.%u.%u.%u; RNTuple::GetCurrentVersion() = 0x%016llx\n",
          anchor->GetVersionEpoch(), anchor->GetVersionMajor(), anchor->GetVersionMinor(), anchor->GetVersionPatch(),
          (unsigned long long)ROOT::RNTuple::GetCurrentVersion());
   auto reader = ROOT::RNTupleReader::Open(*anchor);
   printf("RNTupleReader entries = %llu\n", (unsigned long long)reader->GetNEntries());
   const char *names[] = {"ROOT::RNTuple",
                          "ROOT::RNTupleReader",
                          "ROOT::RNTupleWriter",
                          "ROOT::RNTupleModel",
                          "ROOT::RNTupleParallelWriter",
                          "ROOT::RNTupleFillContext",
                          "ROOT::RNTupleProcessor",
                          "ROOT::RNTupleDescriptor",
                          "ROOT::RNTupleInspector",
                          "ROOT::Experimental::RNTupleInspector",
                          "ROOT::Experimental::RNTupleProcessor",
                          "ROOT::Experimental::RNTupleReader",
                          "ROOT::Experimental::RNTupleWriter",
                          "ROOT::Experimental::RNTuple",
                          "ROOT::Experimental::RNTupleImporter",
                          "ROOT::RNTupleImporter",
                          "ROOT::RFile",
                          "ROOT::Experimental::RFile"};
   for (auto n : names) {
      TClass *cl = TClass::GetClass(n, true, true);
      bool known = cl && (cl->HasDictionary() || cl->GetClassInfo());
      printf("  %-40s %s\n", n, known ? (cl->HasDictionary() ? "available (dictionary)" : "available (interpreter)")
                                     : "NOT available");
   }
}
```

### 6.2 Real output

Environment: ROOT 6.42.00 (Homebrew, `/opt/homebrew/Cellar/root/6.42.00`), macOS on Apple silicon, run
2026-12-03.

```text
Processing verify_root_io.C...
== 1. ROOT version
gROOT->GetVersion()    = 6.42.00
gROOT->GetVersionInt() = 64200
gROOT->GetGitCommit()  = 6-42-00

== 2. Compression defaults
EDefaults: kUseGlobal=0 kUseCompiledDefault=101 kUseAnalysis=404 kUseGeneralPurpose=505 kUseSmallest=207
EAlgorithm: kZLIB=1 kLZMA=2 kOldCompressionAlgo=3 kLZ4=4 kZSTD=5 kUndefined=6
rootrc Root.CompressionAlgorithm = 0
RNTupleWriteOptions().GetCompression() = 505
RNTupleWriteOptions: approxZippedCluster=134217728 maxUnzippedPage=1048576 pageChecksums=1
RSnapshotOptions: fCompressionAlgorithm=6 fCompressionLevel=0 fSplitLevel=99 fAutoFlush=0 fMode=RECREATE

== 3. Write a small file: verify_root_io.root
new TFile GetCompressionSettings() = 101 (algorithm 1, level 1)
TBranch x compression = 101 (inherited from the file)

== 4. File header bytes (first 100 bytes, big-endian)
72 6f 6f 74 00 00 fa c8 00 00 00 64 00 00 29 9d 00 00 29 5e
00 00 00 3f 00 00 00 01 00 00 00 4a 04 00 00 00 65 00 00 0c
da 00 00 1c 84 00 01 f2 7a 65 f1 d0 eb 4e 84 97 1f 43 98 68
97 8c 74 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
magic          = 'root'
fVersion       = 64200 (small, 4-byte header)
fBEGIN         = 100
fEND           = 10653
fSeekFree      = 10590
fNbytesFree    = 63
nfree          = 1
fNbytesName    = 74
fUnits         = 4
fCompress      = 101
fSeekInfo      = 3290
fNbytesInfo    = 7300
fUUID version  = 1

== 5. Keys and TStreamerInfo listing
TFile::GetVersion()=64200 GetBEGIN()=100 GetEND()=10653 GetSeekInfo()=3290 GetSeekFree()=10590
key h      class=TH1F                   cycle=2 version=4 keylen=45 nbytes=268 objlen=584 seekkey=2142
key h      class=TH1F                   cycle=1 version=4 keylen=45 nbytes=268 objlen=584 seekkey=234
key str    class=TObjString             cycle=1 version=4 keylen=66 nbytes=88 objlen=22 seekkey=502
key par    class=TParameter<double>     cycle=1 version=4 keylen=50 nbytes=78 objlen=28 seekkey=590
key t      class=TTree                  cycle=2 version=4 keylen=41 nbytes=489 objlen=1329 seekkey=2410
key t      class=TTree                  cycle=1 version=4 keylen=41 nbytes=489 objlen=1329 seekkey=895
key ntpl   class=ROOT::RNTuple          cycle=1 version=4 keylen=46 nbytes=124 objlen=78 seekkey=2018
  StreamerInfo TNamed                       classversion=1   checksum=0xdfb74a3c elements=3
  StreamerInfo TObject                      classversion=1   checksum=0x901bc02d elements=2
  StreamerInfo THashList                    classversion=0   checksum=0xcc7e49c1 elements=1
  StreamerInfo TList                        classversion=5   checksum=0x69c5c3bb elements=1
  StreamerInfo TSeqCollection               classversion=0   checksum=0xfc6c3bc6 elements=1
  StreamerInfo TCollection                  classversion=3   checksum=0x57e3cb9c elements=3
  StreamerInfo TH1F                         classversion=3   checksum=0xe2939644 elements=2
  StreamerInfo TH1                          classversion=8   checksum=0x1c3740c4 elements=26
  StreamerInfo TAttLine                     classversion=2   checksum=0x94074549 elements=3
  StreamerInfo TAttFill                     classversion=2   checksum=0xffd92a92 elements=2
  StreamerInfo TAttMarker                   classversion=3   checksum=0x291d8bec elements=3
  StreamerInfo TAxis                        classversion=10  checksum=0x5a496e70 elements=13
  StreamerInfo TAttAxis                     classversion=4   checksum=0x5c6fff3e elements=11
  StreamerInfo TString                      classversion=2   checksum=0x00017419 elements=0
  StreamerInfo TObjString                   classversion=1   checksum=0x9c8e4800 elements=2
  StreamerInfo TParameter<double>           classversion=2   checksum=0x755b05d8 elements=3
  StreamerInfo TTree                        classversion=20  checksum=0x7264e07f elements=33
  StreamerInfo ROOT::TIOFeatures            classversion=1   checksum=0x1aa12f10 elements=1
  StreamerInfo TBranch                      classversion=13  checksum=0x10978aac elements=22
  StreamerInfo TLeafF                       classversion=1   checksum=0x3add9d72 elements=3
  StreamerInfo TLeaf                        classversion=2   checksum=0x6d1e8152 elements=7
  StreamerInfo TBranchElement               classversion=10  checksum=0xe74f5e63 elements=12
  StreamerInfo TLeafElement                 classversion=1   checksum=0xa04f8893 elements=3
  StreamerInfo TBranchRef                   classversion=1   checksum=0x2360b3fd elements=2
  StreamerInfo TRefTable                    classversion=3   checksum=0x8c895b85 elements=5
  StreamerInfo TObjArray                    classversion=3   checksum=0xa99e6552 elements=3
  StreamerInfo ROOT::RNTuple                classversion=2   checksum=0x4ba21bf5 elements=11
  [non-TStreamerInfo record] listOfRules (TList)
TStreamerInfo::Class_Version() = 10
TKey::Class_Version()          = 4
TFile::Class_Version()         = 8
TTree::Class_Version()         = 20

== 6. RNTuple
anchor version on file = 1.1.0.2; RNTuple::GetCurrentVersion() = 0x0001000100000002
RNTupleReader entries = 5
  ROOT::RNTuple                            available (dictionary)
  ROOT::RNTupleReader                      available (interpreter)
  ROOT::RNTupleWriter                      available (interpreter)
  ROOT::RNTupleModel                       available (interpreter)
  ROOT::RNTupleParallelWriter              available (interpreter)
  ROOT::RNTupleFillContext                 available (interpreter)
  ROOT::RNTupleProcessor                   available (interpreter)
  ROOT::RNTupleDescriptor                  available (interpreter)
  ROOT::RNTupleInspector                   NOT available
  ROOT::Experimental::RNTupleInspector     available (interpreter)
  ROOT::Experimental::RNTupleProcessor     NOT available
  ROOT::Experimental::RNTupleReader        NOT available
  ROOT::Experimental::RNTupleWriter        NOT available
  ROOT::Experimental::RNTuple              NOT available
  ROOT::Experimental::RNTupleImporter      available (interpreter)
  ROOT::RNTupleImporter                    NOT available
  ROOT::RFile                              available (interpreter)
  ROOT::Experimental::RFile                NOT available
```

### 6.3 What the output confirms

**The header (§1.1).**
- Byte 33 is `fUnits = 04`.
- Bytes 34–37 are `00 00 00 65`, so `fCompress = 101`.
- Bytes 46–47 are `00 01`, the UUID version, followed by the 16-byte UUID.
- Bytes 64–100 are zero, which satisfies the reserved-zero rule for bytes 96–99.

**Defaults (§4.2, §3.2).** A new `TFile` and a new `TBranch` both get 101. `RNTupleWriteOptions` gives 505.
`RSnapshotOptions` is `kUndefined`/0, matching 6.40+.

**Keys (§1.2).**
- Every key listed in the directories is `TKey` version 4, the small form. The `TBasket` and `RBlob` records
  are not listed; a raw walk shows the baskets at version 1004 (§1.2, `format/tests/verify_binary_layout.py`).
- The second cycles of `h` and `t` sit at offsets after the RNTuple anchor key (2018). They were written by
  the `TFile::Write()` that `RNTupleWriter` commit performs (§3.2).
- The `listOfRules` record sits in the StreamerInfo key (§4.1).

**RNTuple (§2.6, §5.4).**
- The anchor version is 1.1.0.2.
- The promoted classes exist under `ROOT::`, and the old `ROOT::Experimental::RNTupleReader`/`Writer`/`RNTuple`
  names do not.
- `RNTupleImporter` and `RNTupleInspector` are still experimental in 6.42.

### 6.4 Re-running against another ROOT version

The macro uses 6.42-era names. Expect these differences on other versions:
- **Before 6.36:** replace `ROOT::RNTupleModel`, `RNTupleWriter`, `RNTupleReader` and `RNTupleWriteOptions`
  with `ROOT::Experimental::…`. Before 6.34, also replace the anchor `ROOT::RNTuple` with
  `ROOT::Experimental::RNTuple`.
- **Before 6.36:** drop `RSnapshotOptions::fOutputFormat`.
- **Before 6.20:** drop `kZSTD`.

### 6.5 Executable test suite

Part 1 claims are also asserted by the scripts in [`format/tests/`](../format/tests/README.md): twelve tests,
419 `[PASS]` checks and 0 failures on 6.42.00. The full log is
[`format/tests/EXPECTED_OUTPUT_6.42.txt`](../format/tests/EXPECTED_OUTPUT_6.42.txt). Byte-level details,
benchmarks and tuning are in [Part 2](root-io-internals.md). A language-agnostic reader/writer specification
built on both parts is [root-file-format-spec.md](root-file-format-spec.md).

---

## 7. Items left unverified

| Item | Why it is unverified |
|---|---|
| The ROOT release that introduced the large-file layout (`fVersion+1000000`, `fUnits=8`) | No primary source with the version was found; it predates ROOT 6. |
| The version that added typed `TDirectory::Get<T>` | Not traced in the release notes. |
| `#pragma readraw` | Not described on the current manual page. |
| A documented recipe for storing raw `TBufferFile` bytes as a payload | The API exists; no recipe page was checked. |
| Whether 6.36 Snapshot to RNTuple used 101 or 505 by default | The options struct said ZLIB/1; no note covers RNTuple output. |
| JSROOT writing binary `.root` files | Not documented; no claim is made. |
| uproot's handling of RNTuple feature flag 0 (format 1.1) | Not tested. The 5.7 default change is now resolved: it is `__setitem__`, per PR #1556. |
| An official statement of ROOT 6 reading every ROOT 5 file | Inferred from format continuity, not stated in a release note. |

**Out-of-date official page.** The live manual page <https://root.cern/manual/trees/> still calls RNTuple
"the experimental evolution of TTree". RN 6.34 (format final) and RN 6.36 (public API) supersede that
wording.
