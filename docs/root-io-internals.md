# CERN ROOT I/O, Part 2: binary internals, tuning, concurrency and interoperability

For a language-agnostic reader/writer specification, see [root-file-format-spec.md](root-file-format-spec.md).

This builds on [Part 1](root-io-reference.md), which covers the container, the data taxonomy, the APIs and the
version timeline; definitions from Part 1 are not repeated. The conventions are the same:
- **Sources.** "src@vX" is `github.com/root-project/root` at tag `vX`. "RN 6.xx" is
  `https://root.cern/doc/v6xx/release-notes.html`.
- **Version tags.** `[6.36+]` marks a version.
- **⚠ UNVERIFIED** marks what could not be confirmed.

Part 2 also has **executable evidence**: every "Test N" reference points to a script in
[`format/tests/`](../format/tests/README.md). Each script asserts the claim against a real file. All of them were
run on ROOT 6.42.00 with 0 failures, and the full log is in
[`format/tests/EXPECTED_OUTPUT_6.42.txt`](../format/tests/EXPECTED_OUTPUT_6.42.txt). Behaviour seen only in
those runs is labelled **observed (6.42)**.

## Common claims, corrected

Claims often made about ROOT's I/O, and what the sources and the tests show.

| Claim | What the sources and tests show |
|---|---|
| "RNTuple binary specification v1.0.x" | ROOT 6.42.00 writes format **1.1.0.2**: anchor version and `RNTuple.hxx` `kVersion*`, plus Part 1 §2.6. The 1.0.x series covers 6.34–6.40. |
| "approx. zipped page size", "approx. uncompressed cluster size" options | No such options exist. `RNTupleWriteOptions` has `ApproxZippedClusterSize`, `MaxUnzippedClusterSize`, `InitialUnzippedPageSize`, `MaxUnzippedPageSize` and `PageBufferBudget` (§2.2). |
| `RNTupleReadOptions` "page coalescing" | Not a public option. The public ones are `ClusterCache`, `UseImplicitMT`, `MetadataMode` and `EnableMetrics`. The cluster bunch size is reachable only via `Internal::RNTupleReadOptionsManip` (§2.2). |
| "RNTuple eliminates `TKey` overhead per basket" | Only partly true. Pages are still stored in `TKey` records (class `RBlob`), but one `RBlob` can hold many pages. Observed (6.42): 4 `RBlob` records vs 593 `TBasket` records for the same 200k events (Test 4, §1.3). |
| "`ROOT::RNTuple` in `ROOT::` from 6.36, Experimental before" | The anchor class `ROOT::RNTuple` has been in `ROOT::` since **6.34**. `RNTupleReader`, `RNTupleWriter` and `RNTupleModel` moved in **6.36** (Part 1 §5.4). The tests guard on that split. |
| "verify the Snapshot default (101 vs 505)" | It depends on the version and the output format: 404 in 6.14, 101 in 6.16–6.36, 505 in 6.38, then 101 (TTree) or 505 (RNTuple) from 6.40. Test 4 asserts the value for the running version. |
| `TBufferMerger` queue and auto-save tuning | The queue was removed in **6.32**. `GetQueueSize()`, `GetBuffered()`, `GetAutoSave()` and `SetAutoSave()` are stubs marked `_R__DEPRECATED_LATER("The queuing mechanism in TBufferMerger was removed in ROOT v6.32")` (`ROOT/TBufferMerger.hxx`, 6.42). |
| Schema evolution `EventV1` → `EventV2` as two class names | Evolution applies to **one class name across versions**. Test 3 uses `SchemaEvent` v1 and v2 in two processes. A process cannot load two versions of one class. |

---

## 1. Byte-level layout and serialization

### 1.1 `TFile` header and `TKey`: what the bytes look like in practice

The field tables are in Part 1 §1.1–1.2. Test 1 (`verify_binary_layout.py` with `rootfile_layout.py`) parses
them with `struct` before ROOT is imported, then matches every value against `TFile::GetVersion/GetBEGIN/
GetEND/GetSeekFree/GetNbytesFree/GetSeekInfo/GetNbytesInfo/GetCompressionSettings/GetSeekKeys/GetSeekDir/
GetUUID`, against each `TKey`, and against `TFile::Map()`. Points that matter for a reader implementation:

| Fact | Evidence |
|---|---|
| The top directory record is at `fBEGIN + fNbytesName`, **not** right after the key. `fNbytesName` counts the `TFile` key header plus the `TNamed` (name and title). In Test 1, `fNbytesName = 196` = key length 114 (long path as name) + 82. | `TFile::Init`: `buffer = header+fBEGIN+fNbytesName` (src@v6-42-00 `io/io/src/TFile.cxx`). Test 1 asserts `fSeekDir == 100` and `fSeekParent == 0` there. |
| The file's own key list is a `TFile`-class key at `fSeekKeys` (from the directory record). The free-segments record is a `TFile`-class key at `fSeekFree`. The StreamerInfo is a `TList` key named `StreamerInfo` at `fSeekInfo`. | Raw walk in Test 1. `TFile::Map()` **relabels** these three by offset as `KeysList`, `FreeSegments` and `StreamerInfo` (`WalkTKeys`, `TFile.cxx`). The on-disk class names are `TFile`, `TFile` and `TList`. |
| **`TBasket` keys always use the 8-byte form** (version 1004), even in a small file. | `TBasket::TBasket` does `fVersion += 1000` unconditionally (src@v6-42-00 `tree/tree/src/TBasket.cxx`, line 71). Test 1 asserts it. |
| A subdirectory key has the on-disk class name **`TDirectory`**. `TKey::GetClassName()` reports `TDirectoryFile`. | Test 1 (raw `TDirectory`, in-memory `TDirectoryFile`). |
| Deleting a key (for example via `Purge`) writes `-Nbytes` into the first 4 bytes of the freed record: a **gap**. A linear reader must skip it. | `TFile.cxx` comment "4 bytes of the freed record … are overwritten by GAPSIZE". Test 5 finds a gap of 177 bytes after `Purge()`. |
| A file written by `RNTupleWriter::Recreate` is produced by RNTuple's own container writer, not by `TFile`. **Every** key has version 1004, the header `fCompress` is the RNTuple setting (505), and the UUID is all zero. Observed (6.42). | `RTFKey`, `RTFHeader` and `RTFUUID` in src@v6-42-00 `tree/ntuple/src/RMiniFile.cxx`. Test 4 prints `key versions [1004], header fCompress=505, UUID=000…0`. |
| `TFile::WalkTKeys()` (the iterator behind `Map()`) is public `[6.36+]`. | Absent in `TFile.h` at v6-34-00, present at v6-36-00. |

**Compressed payloads.** Every compressed key payload is a sequence of 9-byte block headers (Part 1 §4.2).
Test 1 checks that every compressed key in a ZLIB file starts with `ZL\x08`.

### 1.2 `TBufferFile` streaming rules

Source: src@v6-42-00 `io/io/src/TBufferFile.cxx`, `TBufferIO.h`, `TClass.h`.

**Byte order.** `TBufferFile` writes big-endian (`tobuf`/`frombuf` in `Bytes.h`). RNTuple **pages and
envelopes** are little-endian; only its anchor is big-endian (spec "Anchor schema").

**Object header.**
- `[byte count | kByteCountMask (0x40000000)]`, then a 2-byte version.
- `WriteVersion` sets `kByteCountVMask = 0x4000` on the version when a byte count is used. Versions are limited
  to `kMaxVersion = 0x3FFF`.
- A member-wise collection adds `kStreamedMemberWise = BIT(14)` to its version.

**Pointer deduplication.** `WriteObjectAny` and `operator<<` on pointers go through the object map
(`fMap`, `kMapSize = 503` initial entries):
- An object already written in the same buffer is written as its map offset (`+kMapOffset = 2`).
- A null pointer is written as `kNullTag = 0`.
- A new class is introduced by `kNewClassTag = 0xFFFFFFFF` plus the class name. Later references use
  `index | kClassMask (0x80000000)`.
- This is what preserves pointer networks and cycles (manual "io", "Storing networks of objects").

**Checksums.**
- `TClass::GetCheckSum(ECheckSum code = kCurrentCheckSum)` hashes the class layout: members, types, bases and,
  by default, ranges and comments. The enum keeps legacy variants (`kNoEnum`, `kReflexNoComment`, `kNoRange`,
  `kWithTypeDef`, `kReflex`, `kNoRangeCheck`, `kNoBaseCheckSum`) so checksums of files written by older ROOT
  still match (`TClass.h`; the comments name the ROOT 5 versions concerned).
- Each `TStreamerInfo` records the checksum. When a file has the **same class version but a different
  checksum** than memory, ROOT treats it as a different layout. That is how silent layout changes without a
  version bump are caught.
- ⚠ UNVERIFIED: the exact warning text in that case was not exercised. Test 3 covers the version-bump path
  instead.
- Test 3 shows the on-file v1 checksum `0x0818b10d` equal to the writer's `TClass::GetCheckSum()`, and
  different from v2's `0x187c5b1e`.

**Element offsets.** A `TStreamerInfo` read from a file (`GetStreamerInfoList()`) prints `offset=0` for its
elements. Offsets are filled only when the info is built against an in-memory class. Observed (6.42), Test 3
stage A.

### 1.3 `TBasket` vs RNTuple storage, measured

**`TBasket`.** Each basket is a `TKey` (`TBasket : TKey`). On top of the key header it adds `fBufferSize`,
`fNevBufSize`, `fNevBuf`, `fLast` and a header-only flag (`TBasket.h`). It optionally adds an entry-offset
array for variable-size entries; then come the compressed payload blocks.

**RNTuple.** Data lives in pages grouped by cluster. The envelopes are:
- **Header**: schema, fields and columns.
- **Footer**: schema extensions, cluster groups, and links to page lists.
- **Page list**: page locations per cluster.

Each is framed by type and length and closed with an XXH3 checksum (spec "Envelopes"). In a ROOT file every
page and envelope blob is an `RBlob` key that is **not** in the directory's key list (Part 1 §2.6).

**Columns.**
- Fixed-width columns hold one element per value.
- A collection stores an **offset column** (`(Split)Index32/64`) giving the cumulative child count at the end
  of each entry, relative to the cluster. The child field `_0` holds the flattened values.
- `TTree` stores `std::vector<float>` as a `TBranchElement` whose basket holds the serialized vectors plus a
  per-entry offset array.

**Measured on identical data** (Test 4: 200 000 events, Poisson(3) muons each with pt/η/φ as
`std::vector<float>`, ROOT 6.42, Apple silicon, warm page cache):

| Output | File bytes | Bytes/event | Uncompressed/compressed | Records | Read (s, RDataFrame) |
|---|---|---|---|---|---|
| TTree ZLIB-1 (101) | 9 982 005 | 49.91 | 1.65 | 593 `TBasket` | 0.056 |
| TTree LZ4-4 (404) | 11 376 192 | 56.88 | 1.45 | 593 `TBasket` | 0.043 |
| TTree ZSTD-5 (505) | 9 528 721 | 47.64 | 1.73 | 593 `TBasket` | 0.048 |
| RNTuple ZSTD-5 (505) | 6 203 421 | 31.02 | 2.01 | 4 `RBlob` | 0.022 |

Notes on the measurement:
- RDataFrame sums of pt, η, `nMuon` and the entry count are bit-identical across all four files (asserted).
- The `RBlob` sizes were `[6201820, 274, 261, 128]`: one blob holds all pages of the single cluster, and three
  small blobs hold the header, footer and page list. This follows from buffered writing (`UseBufferedWrite`
  defaults to true), which writes a cluster's pages together.
- `RNTupleInspector::GetCompressedSize()` reported 6 365 042 bytes, **more** than the 6 203 421-byte file.
  ⚠ UNVERIFIED cause; the likely one is same-page merging (`EnableSamePageMerging`, default on): duplicate
  pages are stored once but counted per use.
- These are single-run figures for one synthetic data set. They are not a general performance claim.

---

## 2. Performance tuning

### 2.1 `TTree`

**Defaults** (`TTree.h` and `TTree.cxx`, 6.42):

| Setting | Default |
|---|---|
| `Branch(…, bufsize = 32000, splitlevel = 99)` | 32 000 bytes, split 99 |
| `SetBasketSize(bname, buffsize = 16000)` default argument | 16 000 |
| `SetAutoFlush(autof = -30000000)` | flush a cluster every ~30 MB of compressed data; a positive value means N entries |
| `fAutoSave` | `-300000000` |
| `fgMaxTreeSize` | 100 GB, then `ChangeFile` |
| `OptimizeBaskets(maxMemory = 10000000, minComp = 1.1, option = "")` | re-balances basket sizes inside a memory budget |
| `kOnlyFlushAtCluster` (BIT(14)) | the tree flushes baskets only at cluster boundaries |

**Split level** (manual "trees", "io"):
- 0 writes the whole object into one branch. Every read deserializes the whole object, and the data compresses
  less well because types are mixed.
- 99 gives one branch per member, recursively. You read only the members you need, and each column holds one
  type, which compresses better.
- 1 splits top-level members only.
- `//||` stops splitting at one member.
- A class with a custom `Streamer` is never split (manual "io").
- `TTree::kSplitCollectionOfPointers = 100` also splits pointees.

**`TTreeCache`.**
- `TTree::SetCacheSize(cachesize = -1)`.
- `SetCacheLearnEntries(n = 10)` sets the learning-phase length. The static default when nothing is set is
  `TTreeCache::fgLearnEntries = 100` (`TTreeCache.cxx`).
- `AddBranchToCache(bname, subbranches = false)` registers branches explicitly.
- `TTreeCache::SetLearnPrefill(kNoPrefill | kAllBranches)` controls prefilling during learning.
- rootrc settings (`system.rootrc`, 6.42):
  - `TTreeCache.Size` is a factor of the estimated cluster size: 1.0 by default, 0 disables the automatic
    cache. The environment variable `ROOT_TTREECACHE_SIZE` overrides it.
  - `TTreeCache.Prefill` defaults to 1 (all branches). `ROOT_TTREECACHE_PREFILL` overrides it.
- The cache turns many basket reads into a few vectored `TFile::ReadBuffers(buf, pos, len, nbuf)` calls.

**Prefetching.**
- `TFile.AsyncPrefetching` (rootrc, default off) enables `TFilePrefetch`. Together with a read cache it
  "asynchronously grab[s] … the 'next' cluster".
- `TFile.AsyncReading` defaults to yes (`system.rootrc` comment).
- `TFile::SetReadaheadSize(bufsize = 256000)` (`TFile.h`).

**Implicit multithreading.** `ROOT::EnableImplicitMT()` sets `TTree::fIMTEnabled` on new trees, and
`TTree::SetImplicitMT(bool)` turns it on or off per tree. In src@v6-42-00 `TTree.cxx`, IMT is used in three
places:
- `TTree::Fill`;
- `TTree::FlushBasketsImpl`, which compresses baskets in parallel;
- `TTree::GetEntry`, which reads branches in parallel when there is more than one branch and
  `TTreeCacheUnzip::IsParallelUnzip()` is off.

### 2.2 RNTuple

**`RNTupleWriteOptions`** (6.42 header table, values printed by Part 1 §6):

| Option | Default |
|---|---|
| `Compression` | 505 |
| `ApproxZippedClusterSize` | 128 MiB `[6.36+]` (100 MB at 6.34) |
| `MaxUnzippedClusterSize` | 1280 MiB |
| `InitialUnzippedPageSize` | 16 B (pages grow up to `MaxUnzippedPageSize`) |
| `MaxUnzippedPageSize` | 1 MiB |
| `PageBufferBudget` | 0 = auto from the cluster size; see `RNTupleModel::EstimateWriteMemoryUsage()` |
| `UseBufferedWrite` | true |
| `UseDirectIO` | false (`[6.34+]`, RN 6.34) |
| `WriteBufferSize` | 4 MiB |
| `UseImplicitMT` | `kDefault`: parallel page compression when IMT is on |
| `EnablePageChecksums` | true |
| `EnableSamePageMerging` | true (requires checksums) |
| `MaxKeySize` | 1 GiB, internal setter only |

Lowering `ApproxZippedClusterSize` gives finer-grained parallel reads at the cost of more metadata.

**`RNTupleReadOptions`** (6.42 header table):

| Option | Default |
|---|---|
| `ClusterCache` | `kOn`: the prefetcher, including its thread |
| `UseImplicitMT` | `kDefault`: parallel page decompression under IMT; RDataFrame disables it when it manages the threads |
| `MetadataMode` | `kOnDemand` `[6.42]`, was eager before (RN 6.42) |
| `EnableMetrics` | false |

Internal only: `ClusterBunchSize` (default 1) and `MaxEnvelopeSize` (1 GiB), through
`Internal::RNTupleReadOptionsManip`.

### 2.3 Remote I/O

Backends per version are in Part 1 §1.5. The tuning knobs (`system.rootrc`, 6.42):

| Knob | Where | Notes |
|---|---|---|
| Vector reads | `TFile::ReadBuffers` | `TTreeCache`/`TFilePrefetch` batch basket reads into it. XRootD and HTTP backends implement it as vector or multi-range requests. ⚠ UNVERIFIED: per-backend request limits were not measured. |
| `NetXNG.QueryReadVParams` | XRootD | Ask the server for acceptable vector-read parameters (set from `$(ROOT_XRD_QUERY_READV_PARAMS)`). |
| `NetXNG.ConnectionWindow`, `ConnectionRetry`, `RequestTimeout`, `SubStreamsPerChannel`, `RedirectLimit`, `WorkerThreads`, `CPChunkSize`, `CPParallelChunks`, `PollerPreference` | XRootD | Passed to the XRootD client. |
| `Davix.Debug`, `Davix.GSI.*`, `Davix.S3.*` (or `S3_ACCESS_KEY`, `S3_SECRET_KEY`, `S3_REGION`, `S3_TOKEN`) | Davix | Authentication and debugging. |
| `Curl.ReplaceDavix` | HTTP | `yes` in 6.42: curl handles `http(s)` `[6.40+]`, default `[6.42]`. |
| `TFile.CrossProtocolRedirects: yes` | all | — |
| Local caching | `TFile::SetCacheFileDir` / `TFile::Cp` | ⚠ UNVERIFIED: not exercised here. |

---

## 3. Parallel writing, merging and recovery

### 3.1 Concurrency

**`TFile` and `TTree`.**
- Writing one `TFile` or `TTree` from several threads at once is not supported. ROOT's answers are per-thread
  files or `TBufferMerger`, which exists "to facilitate writing data in parallel from multiple threads, while
  writing to a single output file" (`ROOT/TBufferMerger.hxx`).
- ⚠ UNVERIFIED: no single official sentence stating "TFile is not thread-safe" was located. The rule is
  inferred from the existence and documentation of `TBufferMerger`.

**`TBufferMerger`.**
- Each thread calls `GetFile()` to get a `TBufferMergerFile`, an in-memory file. Writing it merges its content
  into the output.
- Its doc says the user must reset `kMustCleanup` on attached objects and delete them, to avoid races.
- `SetMergeOptions("fast")` disables recompression.
- The queue was removed in 6.32 (see the corrections table).

**`RDataFrame::Snapshot` under `ROOT::EnableImplicitMT()`.**
- TTree output goes through per-thread buffers merged with `TBufferMerger`. ⚠ UNVERIFIED internal detail;
  reading the RDF source was out of scope.
- RNTuple output is multithreaded `[6.38+]` (RN 6.38).
- Entry order is not preserved under IMT.

**`RNTupleParallelWriter`** `[6.32]` Experimental, `[6.38+]` `ROOT::`:
- `CreateFillContext()` is thread-safe and gives each thread its own `RNTupleFillContext`, which prepares
  independent clusters. `CommitDataset()` finishes the dataset.
- Entries are only **partially ordered**: in order within a context, not across contexts.
- All contexts must be destroyed before commit, "or data could be lost".
- `RNTupleModel::CreateBare` is recommended. Incremental model updates are not supported.
- Source: `ROOT/RNTupleParallelWriter.hxx`, 6.42.

### 3.2 Merging

**`TFileMerger::EPartialMergeType`** (`TFileMerger.h`):

| Flag | Meaning |
|---|---|
| `kRegular` | 0 |
| `kIncremental` | BIT(1) |
| `kResetable` / `kNonResetable` | BIT(2) / BIT(3); `kAll` = BIT(2)\|BIT(3) |
| `kDelayWrite` | BIT(4) |
| `kOnlyListed` | BIT(5): only names given to `AddObjectNames` |
| `kSkipListed` | BIT(6) |
| `kKeepCompression` | BIT(7) |

Error behaviour is `EErrorBehavior::kFailOnError` by default.

**Fast cloning vs re-streaming.**
- `TFileMerger::MergeRecursive` appends `" fast"` to the merge options when
  `fFastMethod && ((type & kKeepCompression) || !fCompressionChange)`. TTrees are then merged by copying the
  compressed baskets without decompressing them (src@v6-42-00 `io/io/src/TFileMerger.cxx`).
- Test 5 shows it. Default `hadd` of two ZLIB-101 inputs gives an output whose zipped basket bytes **equal the
  sum of the inputs** (372 243). `hadd -f505` recompresses: compression 505, different size.

**`hadd` flags (6.42).**
- `-f[0-9]…` sets the output compression, `-fk` keeps the input baskets' compression, `-ff` uses the first
  input's, and `-O` re-optimizes baskets.
- `-L <file>` with `-Ltype SkipListed|OnlyListed` maps to `kSkipListed`/`kOnlyListed`.
- `-j` runs in parallel processes, `-n` caps open files, `-k` skips bad inputs, and `-T` skips trees.
- Test 5 checks `kOnlyListed` through `TFileMerger::AddObjectNames("h1")`.

**RNTuple merging.**
- Added in 6.32, declared stable in 6.42.
- Without a flag, `hadd` sets `DefaultCompression`: RNTuples are written at 505 even when the inputs used 207
  (Test 5).
- `-ff` sets `FirstSrcCompression` and keeps 207 (Test 5).
- `rntuple.MergingMode=Filter|Union|Strict` and `rntuple.ErrBehavior` go through
  `TFileMerger::SetMergeOptions` (Part 1 §5.4).

### 3.3 Cycles, overwrite and recovery

**Cycles.** Each `Write()` of an existing name adds cycle n+1. `Get("h")` returns the highest cycle, and
`Get("h;1")` a specific one. `Write("", TObject::kOverwrite)` replaces the key and leaves one cycle.
`TDirectoryFile::Purge(nkeep = 1)` deletes older cycles and leaves gaps (§1.1). All of this is checked in
Test 5.

**Unclosed files** (Test 5, observed 6.42):

| What happened before the crash | Result on reopening |
|---|---|
| `TTree::AutoSave("SaveSelf")` | Keys list and header were rewritten. The file opens **normally, with no recovery**, at the auto-saved 10 000 entries. |
| `AutoSave()` without `SaveSelf` | The header still has the creation-time `fEND` (362) and `fSeekFree = 0`. Opening triggers recovery: `TFile::Recover` scans the records and logs `recovered key TTree:t at address 12699`. `TFile::kRecovered` is set, and the tree comes back at its last auto-save (10 000 of 20 000 entries). |
| `TFile.Recover: no`, or `gEnv` `TFile.Recover=0` | The same file opens as a **zombie** (`system.rootrc`: "by default an attempt to recover the file is made"). |

---

## 4. Schema evolution and dictionaries

### 4.1 `#pragma read` in practice

Syntax and argument meanings are in Part 1 §4.1. Test 3 (`schema_stage_b.C`) proves this combination when
reading `SchemaEvent` v1 data into v2:

```text
#pragma read sourceClass="SchemaEvent" version="[1]" targetClass="SchemaEvent" source="int id" \
             target="eventId" code="{ eventId = onfile.id; }"                       // rename
#pragma read sourceClass="SchemaEvent" version="[1]" targetClass="SchemaEvent" source="float energy" \
             target="energyMeV" code="{ energyMeV = 1000. * onfile.energy; }"       // derived member
```

Without any rule, `energy` widens from `float` to `double` exactly, and the new `pt` keeps its in-class default
of −1. The checks pass both for a standalone key and for every entry of a split `TTree` branch.

Mechanics confirmed:
- **ACLiC works.** The pragmas sit in an `#ifdef __ROOTCLING__` block inside the macro. ACLiC hands the macro
  to rootcling, which compiles the rules into the dictionary: `TClass::GetSchemaRules()` reports 2.
- **A rule's source can also feed automatic evolution.** One `onfile` member (`energy`) served a rule target
  (`energyMeV`) and also its automatic same-name conversion (`energy`).
- **Not tested:** rule execution order between several rules targeting the same member, and `#pragma readraw`.
  ⚠ UNVERIFIED.

### 4.2 Dictionaries, `rdict.pcm` and `MakeProject`

**What rootcling produces.** From headers plus a LinkDef (or, with ACLiC, the macro itself) it emits:
- a C++ dictionary source, `G__<name>.cxx` or `<macro>_ACLiC_dict.cxx`;
- a `<name>_rdict.pcm` file;
- with `--rmf`, a rootmap.

`[6.00+]` the pcm "must reside in the same directory of the libraries" (RN 6.00).

**A missing `_rdict.pcm`.** Observed (6.42) by moving `verify_types_roundtrip_C_ACLiC_dict_rdict.pcm` away
and loading the library:
- ROOT prints `Error in <TCling::LoadPCM>: ROOT PCM …_rdict.pcm file does not exist`, followed by a list of
  "In-memory ROOT PCM candidate" infos.
- The compiled dictionary in the `.so` still bootstraps the class: `TClass::GetState() == kHasTClassInit` and
  `HasDictionary() == true`.
- Objects still read correctly.
- ⚠ UNVERIFIED: effects of a missing pcm on interpreter-only use (header-less class lookup, auto-parsing).
  `ROOT_INCLUDE_PATH` matters for header auto-parsing, which this test does not exercise.

**`TFile::MakeProject(dirname, classes = "*", option)`.** Observed (6.42) on `build/types_roundtrip.root`
with `"recreate"`, which generates the files without compiling them:
- It produced `RTEvent.h`, `rtprojProjectHeaders.h` and `rtprojProjectSource.cxx` from the `TStreamerInfo`
  alone. ROOT warned "no dictionary for class RTEvent is available".
- The header kept every persistent member with its comment, including the `[0,100,10]` ranges and the `//[fN]`
  array, and dropped the transient member.
- It rendered `std::map<std::string,int>` as `std::vector<std::pair<std::string,int>>`. The on-file layout is
  reproduced, not the original source.
- Options `"+"`/`"++"` also build a library (`TFile` class doc). They were not run here.

---

## 5. Non-ROOT tools

### 5.1 uproot 5 and Awkward Array

Sources:
- uproot README: <https://github.com/scikit-hep/uproot5> (strict dependencies "Awkward, Cramjam, xxhash,
  fsspec, NumPy, packaging"; `s3fs` for `s3://`; the `xrootd` Python package for `root://`; HTTP built in);
- GitHub releases (Part 1 §3.3);
- PR scikit-hep/uproot5#1556.

| Capability | Status (uproot 5.7.x) | Source |
|---|---|---|
| Decompression of ZLIB, LZMA, LZ4, ZSTD | Through the strict dependencies (Cramjam, xxhash) | README. ⚠ UNVERIFIED per codec: not run. |
| Read TTree: flat, jagged (`std::vector`) and many STL/class branches through `TStreamerInfo` | Supported. Exotic custom streamers can fail. | Release notes; ⚠ UNVERIFIED coverage |
| Write TTree with flat and jagged columns | Supported | — |
| `TH1`/`TH2`/`TH3`, `TProfile` | Read and write; `to_boost()`/`to_hist()` | README |
| Read RNTuple | Format 1.0.0.0 since 5.5.1; 1.0.1.0 support in 5.7.2 | Releases |
| Write RNTuple | Since 5.6.0. **5.7.0 made `file[name] = …` (`__setitem__`) write an RNTuple instead of a TTree.** | PR #1556 |
| RNTuple 1.1 feature flag (ROOT 6.42 output) | ⚠ UNVERIFIED | — |

### 5.2 JSROOT and the CLI tools

**JSROOT** reads files over HTTP with **range requests**: `docs/JSROOT.md` documents a `maxrange` option for
"maximal number of ranges in single HTTP request". Cross-origin hosting needs CORS headers exposing
`content-range`, `content-length` and `accept-ranges` and allowing the `range` header. JSROOT decodes ROOT's
streamer-based format in JavaScript from the file's `TStreamerInfo`. The versions bundled per ROOT release are
in Part 1 §3.3.

**CLI tools** in the 6.42 `bin/`:

| Tool | Purpose |
|---|---|
| `rootls` | `-1 -l -t -r`, `-c/--allCycles` `[6.40+]` |
| `rootcp`, `rootrm`, `rootmv`, `rootmkdir` | Copy, remove, move and create objects in files |
| `rooteventselector` | Copy subsets of trees: `-f/-l` entry range, `-s` selection, `-i/-e` branch include/exclude, `-c` compression |
| `rootslimtree` | Copy trees keeping a subset of branches (`-i`/`-e`, `-c`) |
| `rootreadspeed` | Read-throughput benchmark with `--threads` |
| `rootprint`, `rootbrowse`, `rootdrawtree`, `hadd` | Print, browse, draw, merge |

Native C++ rewrites without Python:
- `rootls` and `rootbrowse` `[6.38]` (RN 6.38);
- `rootcp` and `rootrm` `[6.40]` (RN 6.40).

**CVMFS** (<https://root.cern/install/>, "LCG releases on CVMFS"):
- Standalone builds: `source /cvmfs/sft.cern.ch/lcg/app/releases/ROOT/<version>/<platform>/bin/thisroot.sh`.
- Full LCG views: `source /cvmfs/sft.cern.ch/lcg/views/LCG_<version>/<platform>/setup.sh`.
- Use the system's default compiler that matches the build.

---

## 6. Diagnostic scripts

The diagnostics are the tests themselves:

| Request | Where |
|---|---|
| Raw header parse (magic, `fVersion`, `fBEGIN`, `fEND`, `fSeekInfo`) | `format/tests/rootfile_layout.py` and `verify_binary_layout.py` |
| `TFile::Map()` offsets checked against the raw key walk | `verify_binary_layout.py` |
| `TStreamerInfo` and elements listing | `schema_stage_a.C` (elements, types, codes, checksum), plus Part 1 §6 |
| Throughput and compression ratio, TTree (ZLIB/LZ4/ZSTD) vs RNTuple | `verify_ntuple_and_versions.py [N]` |

Run them all with `format/tests/run_all.sh`. The 6.42 result is 419 `[PASS]` lines and 0 failures.

---

## Unverified items in Part 2

| Item | Why unverified |
|---|---|
| The exact warning for a checksum mismatch with an unchanged class version | Not exercised |
| `#pragma read` ordering between rules with the same target, and `readraw` | Not tested |
| Missing-pcm effects on interpreter-only use | Only the compiled-dictionary case was run |
| Snapshot under IMT using `TBufferMerger` internally | RDataFrame source not read |
| Per-backend vector-read limits | Not measured |
| `TFile::SetCacheFileDir` local caching | Not exercised |
| Cause of `RNTupleInspector` compressed size exceeding the file size | Same-page merging is the likely cause, not confirmed |
| uproot per-codec decompression, exotic-streamer coverage, and support for the RNTuple 1.1 flag | Not run; from release notes only |
| A single official statement that `TFile` is not thread-safe for concurrent writes | Not located; inferred from `TBufferMerger` |
