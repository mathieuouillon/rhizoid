---
sidebar_position: 3
---

# Compatibility

## ROOT versions

| | Reads files of | Writes files for |
|---|---|---|
| Objects, histograms | ROOT 5 and 6 (tested from 5.23) | ROOT 6.26 and later |
| Trees | ROOT 5 and 6 | ROOT 6.26 and later |
| RNTuples | format 1.x: ROOT 6.34 and later, to 1.1.0.2 (ROOT 6.42) | ROOT 6.34 and later, as format 1.1.0.2 |
| `TH1L`, `TH2L`, `TH3L` | 6.32 and later | 6.32 and later |

Earlier RNTuple versions (0.x, from experimental releases of ROOT) are refused, and so is an
RNTuple whose feature flags name a feature rhizoid does not know, as the format asks.

## Reading

| | Status |
|---|---|
| Any class with a description | yes |
| ROOT's common classes in a file without their descriptions (`TLorentzVector`, `TVector3`, `TMatrixT`, `TParameter`, …) | yes, by descriptions rhizoid has |
| Classes with hand-written streamers, or that the file does not describe | ROOT's common ones and KM3NeT's built in: `TDatime`, `TBits` and `TMatrixTSym` read by rhizoid itself; `TCanvas`, `TChainElement`, `TTime`, `TBtree`, `TPointsArray3D`, RooFit's, KM3NeT's, STAR's `StIOEvent`, `StTree`, `StBranch` and tables (`St_*` and `TGenericTable`, ROOT 5's `TTable`, with `TTableDescriptor` and `TTableMap`), nEXO's and JUNO's `SmartRef` and MGDO's `MGTEvent`, `MGTWaveform`, `MGTClonesArray` and `MGTVDigitizerData` by `Decoders::builtin`; others with a [decoder you register](../guides/dynamic-objects.md#classes-with-hand-written-streamers), else kept as opaque bytes, members and objects of keys alike |
| Fixed arrays of objects, strings and collections (`TNamed fX[2]`, `std::array<std::string, 2>`) | yes, in the elements of split `TClonesArray`s too, and collections of a class member by member (`std::vector<Hit> fX[2]`) |
| `std::forward_list`, collections of pointers, `std::unique_ptr` | yes |
| `TTree`: flat, split, unsplit, leaf lists | yes |
| Unsplit objects of ROOT's classes (`TBranchObject`), `TClonesArray` | yes |
| Trees saved with baskets still in memory (`AutoSave`) | yes; `merge` writes those baskets as baskets of their own, as `hadd` does; `compact` keeps them in the tree's object; extending refuses them |
| Arrays counted by a member, of objects, pointers or strings (`TH2Poly`, `TSpline3`, `TPie`, ROOT 5's `TFormula`) | yes |
| Objects that several pointers refer to, or that refer to an object around them (a `TH2Poly`'s bins, a pointer repeated, a geometry's volumes and nodes, `TGeoManager`) | yes, as `Value::Ref`; written back as ROOT wrote them. Nested up to 256 deep (64 on `wasm32`, where nEXO's geometry (72 deep) and EDepSim's (88) do not read); past 256 KiB of the caller's stack, as a geometry is, only with `ReadOptions::deep_threads(true)` |
| Collections of classes streamed member-wise (ROOT's default), pairs, maps | yes |
| `std::tuple` in objects and split branches, as ROOT on Linux (members last first) and on macOS writes it | yes, each member by its name (`_0`, `_1`, …) |
| Strings and collections in split collections | yes |
| Objects and pointers in split collections (`std::vector<Track>` with a `TLorentzVector` or a `Hit*` member) | yes |
| Collections of pointers split by class (`TBranchSTL`) | yes |
| Split `TClonesArray`s of ROOT 3 and 4 (`TBranchClones`) | no |
| Files of Geant4's g4tools (`TList` v4, trees of ROOT 3's layout with counts as doubles) | yes; `merge` and `compact` keep their trees' layout; update refuses them |
| Branches with their baskets in another file (`TBranch::SetFile`) | yes, when it is named next to the tree's file (and stays in its directory), of a file opened by a path or a URL; an absolute path, a URL or a name with `..` only in the directories and URL prefixes `ReadOptions::other_files` allows ([untrusted files](../guides/untrusted-files.md#files-a-tree-names)). The name is taken from the tree's directory, without `$VARIABLE` or `~` expanded; `merge` and `compact` copy those baskets into the new file, as `hadd` does, reading the other file as `MergeOptions::read` and `CompactOptions::read` allow |
| STL collections under a key (`WriteObject`) | yes: `file.get::<Vec<f32>>("v")` |
| A leaf list counted by other branches | yes |
| `TChain` | yes: `Chain`, and `RNTupleChain` |
| Friends | named (`Tree::friends`); read both trees. `Tree::references` opens them to search their tables of references, from where the tree names them, as the [files a tree names](../guides/untrusted-files.md#files-a-tree-names) are; a friend it cannot open is reported (`References::not_searched`), not an error |
| `TTree` aliases, index | read (`Tree::aliases`, `Tree::index`); formulas are not evaluated |
| `TTree` user info | read as objects, not used |
| RNTuple: every column type and encoding, schema extensions, projections | yes |
| RNTuple: classes stored by a ROOT streamer | yes, as objects |
| RNTuple: a field inside collections | yes, as lists |
| RNTuple: a field inside a variant | yes, as none or one value an entry |
| RNTuple: collections ROOT stores from a struct of arrays (its SoA fields, format 1.0.2; ROOT 6.40 and later) | yes, as the `std::vector` of their record type that is on disk, named for the SoA class |
| RNTuple: arrays and bitsets of no item (`std::array<T, 0>`, `std::bitset<0>`), which ROOT before 6.42 wrote and format 1.1.0.2 forbids | refused, naming the field, as ROOT 6.42 refuses them; the other fields read |
| `TProcessID` references (`TRef`, `TRefArray`) | followed among the objects of the file's keys (`File::references`), and of a tree's entry, in the branches its `TBranchRef` names for that entry (`Tree::references`), or in values read (`References::from_values`); within the entry only, as ROOT's `TBranchRef` (no object from another entry, where ROOT may give one still in memory); then in the tables of the tree's friends, as ROOT's `TBranchRef` searches them (rhizoid always starts from the tree's table, where ROOT starts from the table it read last); a referenced object's split `fBits` reads |
| RNTuple: attribute sets (format 1.0.1; experimental in ROOT 6.42) | yes: `RNTuple::attributes` |
| RNTuple: merged parts of other column representations (feature flag 0) | yes |
| RNTuple: pages and envelopes larger than a key, in several keys | yes |
| Files with several layouts of a class at one version | yes: each object with the layout its own checksum, or its branch's, names; refused, naming both layouts, where neither names one (ROOT reads those with the first description and prints a warning) |

## Writing

| | Status |
|---|---|
| Histograms, profiles, graphs, strings | yes |
| `TF1` | read and written back; built from a formula of x with its parameters (`Function1::new`), which ROOT compiles when it reads it: ROOT's shortcuts (`gaus`, `expo`, `landau`, `crystalball`, `breitwigner`, `chebN`, `polN`, also of x twice or thrice, `gaus[x,x]`) expanded and named as ROOT 6.42 does, linear parts (`++`) and convolutions (`CONV(f,g)`) included; built from sampled points alone (`Function1::sampled`), which ROOT interpolates |
| `TF1` not built | functions defined in C++ code (ROOT needs the code); `NSUM` (ROOT stores integrals of its terms, which only evaluating them gives); shortcuts ROOT expands into a different function, or not at all |
| Dynamic objects | any class with a known description |
| Structs that derive `Root` | yes, alone, split in trees and as records of RNTuples |
| Trees: numbers, fixed and variable arrays, strings | yes |
| Trees and RNTuples from columns typed at run time | yes |
| `ROOT::VecOps::RVec<T>`, and vectors with an allocator of their own (`RAdoptAllocator`) | yes, as `vector<T>` |
| Trees: `std::vector<std::vector<T>>` of numbers | yes, as a collection kept whole |
| Trees: `std::vector<std::string>`, and vectors of them | yes, as a collection kept whole |
| Trees: vectors of classes, with strings, collections and objects in them | yes, split; whole if a member is an array behind a pointer |
| Trees: `std::map`, `std::pair`, `std::tuple`, vectors of pairs and tuples | yes, split |
| Trees: vectors of arrays of numbers | yes: `x[n][2]/F` |
| Trees: `std::set`, vectors of maps, sets and vectors of classes | yes, as a collection kept whole |
| Trees: `std::optional`, `std::variant` | no: ROOT has no branch for them |
| `std::tuple` in an object, or in a collection kept whole | no: no layout is read right by every ROOT; see below |
| Trees: branches added to one that is there | yes |
| RNTuples: numbers, arrays, vectors, strings | yes |
| RNTuples: `std::vector<std::vector<T>>` of numbers | yes |
| RNTuples: records of user classes, and vectors of them | yes |
| RNTuples: a record's class version and checksum, as ROOT's dictionary gives them | yes, members of `std::atomic`, `std::bitset`, `std::optional`, `std::unique_ptr` and `std::variant` included, and collections, arrays, pairs, tuples, optional values and pointers of these (`Vec<Owned<T>>`, `[AtomicI32; 3]`, `Owned<E>`); not those ROOT makes no dictionary for (a collection of `std::atomic`s, or of items holding a `std::unique_ptr` other than as the item, an array holding a `std::unique_ptr`), nor arrays of arrays of these. ROOT 6.42 refuses a field of a class with a `std::optional` member, and aborts on one with a map of `std::unique_ptr`s |
| RNTuples: `std::variant` | yes: an enum that derives `Root` |
| RNTuples: `std::optional`, `std::map`, `std::set` (and unordered), `std::pair`, `std::tuple`, vectors of strings, of arrays and of these, to any depth | yes |
| RNTuples: `std::atomic` of numbers and `bool`, `std::bitset`, `std::unique_ptr` | yes: `AtomicI32`, …, `Bitset<N>`, `Owned<T>` |
| RNTuples: floats in fewer bits (half precision, truncated, quantized) | yes: `RNTupleOptions::float_precision` |
| RNTuples: attribute sets | yes: `RNTupleWriter::attribute_set` and `attribute`, as ROOT 6.42 writes them (schema version 1.0; ROOT marks its API a prototype). `compact` and `copy_from` copy them. `merge` makes one set of each name, as `hadd` does: copied if its fields and columns are the same in every file, else written again of all their fields, a field a file lacks taking its default value (not of a class or a `std::variant`); a set that a file lacks still counts that file's entries, which ROOT 6.42 does not. An update keeps them, and does not extend an RNTuple that has some |
| RNTuples: arrays and bitsets of no item (`[T; 0]`, `Bitset<0>`) | no: format 1.1.0.2 forbids them; refused, naming the column |
| RNTuples: cluster groups | none of no cluster, which format 1.1.0.1 forbids: an `RNTuple` of no entry has none, as ROOT writes it. `merge`, and an update that adds entries, leave out those of older files; `compact` copies an RNTuple with the groups it has |
| RNTuples: blobs larger than a key | yes, in several keys: `RNTupleOptions::max_key_size`; `compact` writes them again in as many keys, `merge` in keys of ROOT's default size (1 GiB), as `hadd` does |
| Updates: objects, directories, trees, RNTuples | yes, of files of ROOT and uproot too |
| Removing objects, trees, RNTuples, directories | yes: their space is reused |
| Several cycles of a name | yes, listed newest first as ROOT lists them, so that ROOT's `Get("h")` reads the newest |
| Merging files, copying from one to another | yes: `merge`, `copy_from`, without decompressing. Histograms are not added; classes must be described alike |
| Merging trees with a table of references (`TBranchRef`), branches with fewer entries than their tree, RNTuples whose schema was extended | yes, as `hadd` merges them: each tree brings its file's `TProcessID`s; extended fields read as zeros and empty before they were added (where `hadd` writes zero pages that ROOT 6.42 aborts on for some fields). Refused where `hadd` writes what ROOT misreads: a table after a tree without one, a short branch (a short table included) before more entries |
| Two layouts of a class at one version | objects read from such a file keep their layout and are written with it, both layouts in one file when each object names its checksum, refused otherwise; for a struct that derives `Root`, one layout a version, but in an RNTuple |
| Versions of a class whose members sit at other places (a member or a base added, removed or changed) | yes, as ROOT writes them. Without the class's dictionary, ROOT 6.42 reads an older version wrong where a member it shares with the newest lies elsewhere in it, ROOT's own files included: it lays the class out as its newest version, and reads the older one's members at the places of the older layout (`TStreamerInfo::BuildOld`). With the dictionary of either version, it reads both right |
| A class with the members of a base as its own, where the file or ROOT has the class with that base | no, at any version: without the class's dictionary, ROOT reads the objects of one of the two layouts empty; with the dictionary of the layout without the base, it loses the base's members of the other. With the dictionary of the layout with the base, it reads both right |
| A class with a base, where the file has the class with that base's members as its own | no, at any version, for the same reason |
| A class of ROOT's in another layout at ROOT's version | no: ROOT reads its own classes in its layout |
| Compacting a file (no free space left) | yes: `compact`, into a new file |

### `std::tuple` in an object

libstdc++ (Linux) lays a `std::tuple` out backwards and libc++ (macOS)
forwards, and ROOT describes one as its C++ library lays it out: the
members of `std::tuple<int, double, short>` are `_2`, `_1`, `_0` in a file
of ROOT on Linux (checksum `0x2133bbda`), and `_0`, `_1`, `_2` on macOS
(`0xaec9034c`), at version 1 on both. Without a dictionary for the tuple,
ROOT reads an object only in the order of its own library, whatever the
file describes; with one, it reads both. Measured on 11 December 2026
with a class holding a `std::tuple<int, double, short>` and a vector of
them, read with `TKey::ReadObjectAny` and the values compared:

| Written as | ROOT 6.26.14, 6.30.06, 6.36.00, 6.38.00 on Linux, no dictionary | ROOT 6.42.00 on macOS, no dictionary | Any of these, with a dictionary |
|---|---|---|---|
| ROOT on Linux writes it (backwards, version 1) | right | wrong values, an error | right |
| ROOT on macOS writes it (forwards, version 1) | wrong values, an error | right | right |
| forwards, version 1, the object of no checksum | wrong values, no error | right | right |
| backwards, version 1, the object of no checksum | right | wrong values, no error | right |
| forwards or backwards at version 2 | right only backwards | right only forwards | wrong values on one of them |

No layout is read right everywhere, so rhizoid writes a `std::tuple` only
split into the branches of a tree (each member a branch of its name, read
right everywhere) or in an RNTuple, and refuses one in an object or in a
collection kept whole, one read from a file too; `copy_from` copies a key
as it is, in the layout it has. Pairs are laid out alike everywhere and are
written.

## Compression

| Codec | Read | Written |
|---|---|---|
| zlib (`ZL`) | yes | yes |
| LZMA (`XZ`) | yes | yes |
| LZ4 (`L4`) | yes | yes |
| Zstandard (`ZS`) | yes | yes, at ROOT's levels (the library's 2 to 18), as small as ROOT's within 0.2 % |
| ROOT's old algorithm (`CS`) | yes | yes |

## Remote

| | Status |
|---|---|
| HTTP, HTTPS; WebDAV (`dav://`, `davs://`); `file://` | yes; HTTPS where rhizoid's TLS runs (below) |
| XRootD, anonymous or `unix` | yes |
| XRootD over TLS (`roots://`), bearer tokens (`ztn`) | with the `xrootd-tls` feature, where rhizoid's TLS runs (below) |
| XRootD with GSI (X.509 proxies, or a certificate and key) | with the `xrootd-gsi` feature; RSA keys (as XRootD's GSI); the proxy delegated when allowed (`XrootdOptions::delegate_proxy`); dCache's xrootd door taken over TLS only (its GSI's Diffie-Hellman group has 512 bits); tested against a mock server, a recorded XRootD 6.2.1 exchange and, weekly in CI, Homebrew's newest XRootD server (EOS takes GSI logins through the same plugin) and dCache 12.1.1's xrootd door |
| XRootD signed requests (`kXR_sigver`, `sec.level`) | yes, at every level, with the GSI session key or, when forced, without; the GSI-keyed ones checked weekly in CI against Homebrew's newest XRootD, the bare one against XRootD 6.2.1's own `XrdSecProtect` |
| XRootD with Kerberos | no: no maintained pure-Rust Kerberos client |
| S3, GCS, Azure | with `rhizoid-object-store` |
| Writing to S3, GCS, Azure | new files, with `rhizoid-object-store` |
| Writing over XRootD | new files: `io::XrootdSink` |
| Writing over HTTP(S), WebDAV | new files, with one `PUT`: `io::HttpSink` |
| Updating a remote file in place over XRootD | yes: `FileWriter::update_xrootd`; not `copy_on_write`; tested against XRootD 6.2.1, not yet EOS; dCache does not let a file be changed |
| Updating a remote file in place over HTTP(S), WebDAV | no: HTTP has no standard way to write part of a file |
| dCache's own protocol (`dcap://`), without authentication | with the `dcap` feature; tested against a test server written from the protocol, and in CI against dCache 12.1.1 (an anonymous door) |
| dcap with GSI (`gsidcap://`), with an X.509 proxy | with the `dcap-gsi` feature, where rhizoid's TLS runs (below): the door's line by GSI over TLS, as dCache's GSI door speaks it; no delegation; tested against a test door written from dCache's and libdcap's sources and against dCache 12.1.1's GSI dcap door (CI) |
| dcap with Kerberos or a password (`krbdcap://`, `ssldcap://`, `telnetdcap://`), `dcaps://`, `dcache://` | no: refused, naming what to use instead. Kerberos needs a GSSAPI client, of which there is no maintained one in pure Rust; dCache has no door for `ssldcap://` |
| ROOT's old file daemon (`rootd`, gone from ROOT 6.42) | no: refused, naming `root://` |

TLS (`https://`, `roots://`, `gsidcap://`) is rustls with graviola, Rust and formally
verified assembly, no C. It runs on x86_64 processors with the adx, aes, avx, avx2,
bmi1 and pclmulqdq instructions (Intel's Core since 2014, not every Pentium, Celeron or
Atom; AMD's since 2017)
and on aarch64 ones with neon, aes, pmull and sha2 (Apple's, most servers'; not the
Raspberry Pi 4's). On another processor those URLs are refused with an `Unsupported`
error that says so, and `http://`, `root://` and `dcap://` are read as anywhere; on
another architecture, rhizoid's HTTP client has no TLS, and `https://` needs a client
of yours (`HttpPool::with_client`).
