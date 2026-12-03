# ROOT format verification tests

Executable checks for the claims in [`docs/root-io-reference.md`](../../docs/root-io-reference.md) (Part 1),
[`docs/root-io-internals.md`](../../docs/root-io-internals.md) (Part 2) and the format specification
[`docs/root-file-format-spec.md`](../../docs/root-file-format-spec.md). Each script prints one `[PASS]` or
`[FAIL]` line per check, with the values it read from disk. Its exit status is the number of failed checks.

They test CERN ROOT, not rhizoid. They need `root` and a PyROOT-enabled `python3` on `PATH`, and nothing else.
Outputs and ACLiC build products go to `build/` and next to the macros; both are git-ignored.

| Script | What it checks | Run |
|---|---|---|
| `verify_binary_layout.py` (+ `rootfile_layout.py`) | Parses the 100-byte `TFile` header, the top `TDirectory` record and every `TKey` with `struct`, without ROOT. Then checks the parse against `TFile` getters, `TKey`s and `TFile::Map()`. | `python3 format/tests/verify_binary_layout.py` |
| `verify_types_roundtrip.C` | Writes and reads back primitives, `Double32_t`/`Float16_t` precision, arrays, STL, `RVec`, histograms, graphs, `TF1`, `TCanvas`, containers and metadata objects. Also covers negative cases (no dictionary, `std::optional` in classic I/O) and RNTuple `std::optional`. | `root -l -b -q 'format/tests/verify_types_roundtrip.C+'` |
| `verify_schema_evolution.C` (+ `schema_stage_a.C`, `schema_stage_b.C`) | Writes v1, then reads it as v2 in a separate process: a rename and a derived member through `#pragma read`, plus float→double widening and a new member with its default. Also checks `TStreamerInfo` checksums. | `root -l -b -q format/tests/verify_schema_evolution.C` |
| `verify_ntuple_and_versions.py` | Version-dependent defaults (Snapshot compression, RNTuple namespace). Benchmarks TTree ZLIB/LZ4/ZSTD against RNTuple on identical nested data, checks the anchor and `RBlob` keys, and confirms the sums are identical. | `python3 format/tests/verify_ntuple_and_versions.py [N]` |
| `verify_spec_conformance.py` (+ `rootspec_reference.py`) | Exercises the format spec both ways. A stdlib-only reference reader decodes a ROOT-written file: keys list, free segments, the whole StreamerInfo record, objects including a shared-object back-reference, and flat and `std::vector<float>` baskets. A reference writer builds a file from scratch that ROOT must open cleanly. | `python3 format/tests/verify_spec_conformance.py` |
| `gen_object_catalog.py` (+ `catalog_writer.C`) | ROOT writes one object of every common family (histograms, graphs, functions, canvas, containers, metadata, matrices, trees, RooFit, an RNTuple anchor). The reference `GenericDecoder` then decodes each one without ROOT and must consume each key exactly. Generates the object catalogue in the spec (`--update-spec`). | `python3 format/tests/gen_object_catalog.py` |
| `verify_generic_codec.py` (+ `rootobject.py`, `compare_objects.C`) | The general object codec of spec §14, tested three ways. Every catalogue object goes through the value model and back byte-identically. The rewritten objects go into a new file, and ROOT finds them identical to the originals. A `TH1D` built only from its `TStreamerInfo`, and an edited `TH1F`, read correctly in ROOT. | `python3 format/tests/verify_generic_codec.py` |
| `verify_memberwise.py` (+ `memberwise_writer.C`) | Member-wise collections in the general codec, using an ACLiC-compiled class with `vector<Hit>`, `map<int,Hit>`, `vector<pair<int,string>>`, `list<Hit>` and `vector<Hit>[2]`, where `Hit` has a base, a `Double32_t`, a nested vector and a string. Values match ROOT's view, and the re-encode is byte-identical. Converting to object-wise storage reproduces ROOT's own object-wise bytes exactly. Edits read back in ROOT. | `python3 format/tests/verify_memberwise.py` |
| `verify_collections.py` (+ `collections_writer.C`) | Remaining member and collection kinds: `vector<bool>`, `bitset`, `set`/`multiset`/`unordered_*`, `deque`, nested `vector<vector<Leaf>>`, nested member-wise `map<int,vector<Leaf>>`, `std::array`, `enum class : short`, `unique_ptr`, `T*`, `T* //->`, `T[2]`, `TString[3]`, `Double32_t[2]`, `TUUID`. Values match ROOT's view, the round trip is byte-identical, object-wise conversion equals ROOT's own output, and edits read back in ROOT. | `python3 format/tests/verify_collections.py` |
| `verify_codecs.py` (+ `xxhash_py.py`, `lz4_py.py`, `rootchecksum.py`) | XXH64 and XXH3-64 against `xxhsum`; RNTuple anchor and envelope checksums; class checksums recomputed from `TStreamerInfo`; reading ROOT files in all five compression algorithms; ROOT reading reference-written files in ZLIB, LZMA, LZ4 and ZSTD. | `python3 format/tests/verify_codecs.py` |
| `verify_ttree.py` (+ `tree_writer.C`, `roottree.py`) | Reading and writing TTrees without ROOT. All entries of trees with leaf lists, `[n]` arrays, `/C`, `/O`, STL, `std::string`, split and unsplit objects, split `vector<Track>` and split `TClonesArray` must equal ROOT's dump. This covers baskets embedded in the TTree object and multiple baskets per branch. A TTree built from schemas is read by ROOT. | `python3 format/tests/verify_ttree.py` |
| `verify_custom_streamers.py` (+ `custom_streamers_writer.C`) | Classes with hand-written streamers and `TStreamerLoop` members (spec §6.6, A.2): `TMatrixTSym<double/float>`, a `TCanvas` with sub-pads, `TSpline3/5`, `TH2Poly`, `TPie`. Each decodes completely and re-encodes byte-identically; matrix values equal ROOT's; ROOT reads the re-encoded objects identically. | `python3 format/tests/verify_custom_streamers.py` |
| `verify_evolution.py` (+ `evolution_stage_a.C`, `evolution_stage_b.C`) | Automatic schema evolution (spec §11.1) in two processes: numeric conversions, arrays, collection kinds, map → vector<pair>, Double32_t, object → pointer (with and without `//->`), removed/added/renamed members; the stored `listOfRules` format, and that ROOT does not apply it. | `python3 format/tests/verify_evolution.py` |
| `verify_tree_corners.py` (+ `tree_corners_writer.C`) | TTree corners (spec §7.3–7.6): `kGenerateOffsetMap` baskets, split `std::map` members, `TRef` resolution through `TBranchRef`, friends, an old-style `TBranchObject`. Every entry equals ROOT's reading. | `python3 format/tests/verify_tree_corners.py` |
| `verify_tree_extras.py` (+ `tree_extras_writer.C`) | `TTreeIndex` lookups, `TEntryList` blocks (bits, list, several blocks) and `TChain` file lists (spec §7.6) equal ROOT's. | `python3 format/tests/verify_tree_extras.py` |
| `verify_rntuple.py` (+ `rntuple_writer.C`, `rntuple.py`) | An RNTuple reader written from spec §8 alone. ROOT-written RNTuples with every column encoding and field kind, and (given a corpus directory) the corpus RNTuples, must equal ROOT's `RNTupleReader::Show`. | `python3 format/tests/verify_rntuple.py [CORPUS]` |
| `verify_large_file.py` (+ `large_file_writer.C`) | A real 2.2 GB file: large header layout, keys and baskets beyond 2^31, read with `mmap`. Deletes the file afterwards. | `python3 format/tests/verify_large_file.py` |
| `verify_corpus.py` | The spec against a corpus of real files (scikit-hep-testdata): containers, compression, StreamerInfo, every key round-tripped, every branch of every tree decoded, RNTuple envelopes. One file per subprocess under a memory watchdog. | `python3 format/tests/verify_corpus.py DIR -j 2` |
| `verify_merge_and_recovery.py` | Cycles, `kOverwrite`, `Purge` and gaps; recovery of unclosed files; `hadd` fast-copy vs recompression; `TFileMerger` `kOnlyListed`; RNTuple `hadd` compression options. | `python3 format/tests/verify_merge_and_recovery.py` |

Run everything, one job at a time:

```bash
format/tests/run_all.sh
```

`EXPECTED_OUTPUT_6.42.txt` is the real output of `run_all.sh` on ROOT 6.42.00 (Homebrew, macOS arm64). The
suite reported 419 `[PASS]` lines and 0 failures. Timings in the benchmark depend on the machine and are read
with a warm page cache.

Version guards: the C++ macros switch on `ROOT_VERSION_CODE` and the Python scripts on
`ROOT.gROOT.GetVersionInt()`.
- The RNTuple writer, reader and model live in `ROOT::` from 6.36 and in `ROOT::Experimental::` before.
- The anchor class has been `ROOT::RNTuple` since 6.34.
- The expected Snapshot compression is 404 in 6.14, 101 in 6.16–6.36, 505 in 6.38, and 101 (TTree) or 505
  (RNTuple) from 6.40.

Only 6.42.00 has been run. Older versions are handled by the guards but are untested.
