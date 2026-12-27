---
sidebar_position: 4
---

# Integration tests

Each file of `crates/rhizoid-io/tests` is a program using the public API only: 70
files, about 710 tests. By subject, with the main tests of some:

## Reading

### `trees.rs`

Trees written by uproot, with known values.

| Test | Checks |
|---|---|
| `reads_every_leaf_type` | every number type, arrays, values at their limits |
| `reads_jagged_branches` | jagged branches, empty entries |
| `ranges_across_baskets_match_full_reads` | ranges starting and ending anywhere in a basket |
| `reads_fetch_only_the_baskets_they_need` | counts baskets and bytes |
| `wrong_types_names_and_ranges_are_errors` | kinds and messages |
| `empty_trees_read_as_empty` | |
| `batches_follow_clusters_projection_and_selection` | the reader builder |
| `sparse_selections_skip_baskets` | baskets with no selected entry are not read |
| `parallel_batches_equal_sequential_ones` | rayon |
| `whole_objects_per_entry` | unsplit branches |
| `leaf_lists_read_as_root_reads_them` | `x/F:y/F`, counted arrays, strings |
| `uproot_cross_check_trees` | uproot reads the same |

### `rntuple.rs`, `rntuple_types.rs`

RNTuples from uproot and ROOT: packed reals, records and bases, arrays, bitsets, atomics
and enums, nested collections, variants, projected fields across clusters, ranges as
parts of the whole, what cannot be read and why. `we_read_the_types_this_root_writes`
makes the installed ROOT write the file afresh.

### `odd.rs`, `gaps.rs`, `batches_cut.rs`

- `odd.rs`: what ROOT's users write and tests seldom do: counts of every type, arrays of
  several dimensions, truncated numbers, strings at the limits, names of any letters,
  standard collections, unsplit objects of ROOT's classes, trees saved in any state (with
  baskets in memory, with a codec to each branch), offsets made from counts.
- `gaps.rs`: where a file has less than it says, and where two things have one name.
  Damaged files are read as ROOT does, or refused, and never written over. Names being
  written are taken, and given back; a class has one layout a version, in a file, an object
  and a row; removed directories, cycles and failed writers lose nothing; errors say where.
- `batches_cut.rs`: batches that end inside `RNTuple` pages are what a read of their entries
  is, in pages that ROOT stored once for several.

### `members.rs`, `codecs.rs`, `checksum.rs`

- `members.rs`: members on the decoder's rare paths, as ROOT writes them: object-wise and
  member-wise maps, bitsets, `TRef`, `TMap`, undecoded members.
- `codecs.rs`: one file from ROOT with every codec; every codec rhizoid writes; updates
  keep a file's codec.
- `checksum.rs`: our class checksums against the ones ROOT stored, for every description
  in every ROOT 6 file at hand, but those that do not give it (`std::array` and
  `std::unique_ptr` members, classes read as collections).

### `cases.rs`: data-driven {#cases}

Each case of `tests/cases/*.toml` names a file, something in it, and the answer:

```toml
[[case]]
name = "a-missing-directory"
file = "root_dirs.root"
object = "a/nothing/n"
error = "NotFound"
```

Every case runs through **every source**: memory, a local file, an HTTP server with
multi-range answers, one without, and the async API. All must give the expected answer,
so a bug in one path shows as a difference. Adding a case needs no Rust.

### `corpus.rs`, `coverage.rs`

Real files, compared with uproot and ROOT: [cross-checks](cross-checks.md).

### Objects and classes

- `classes.rs`: ROOT's own classes, which rhizoid has no model of, read as objects
  from a file with their descriptions and from one without; schema rules; references in
  STL collections.
- `custom_streamers.rs`: classes whose hand-written streamers the file does not
  describe, read by the built-in decoders and by a reader's own; with the corpus, the
  classes of KM3NeT, RooFit, STAR, nEXO and JUNO, against what uproot reads of them, and
  MGDO's events, against their bytes.
- `geometry.rs`: geometries (`TGeoManager`), objects that point to one another, from
  ROOT and, with the corpus, nEXO's and EDepSim's.
- `referenced.rs`: split objects a `TRef` refers to, whose `fBits` carries a process ID;
  referenced objects found in the members of a base of a base; a reference is not the
  object it names.
- `layouts.rs`: a class described with two layouts at one version: each object read
  with its own, and written again with it.
- `base_members.rs`, `bases_as_members.rs`, `base_checksums.rs`: typed models find
  members in the bases of their class; a class written with a base's members as its
  own, or the reverse, is refused, saying why; descriptions say each base's checksum,
  as ROOT's.
- `loops.rs`, `member_wise.rs`, `member_wise_arrays.rs`, `object_arrays.rs`: arrays
  of objects counted by a member, collections of pointers to collections and to
  strings, collections streamed member by member, fixed arrays of them, and fixed arrays of objects in a
  split `TClonesArray`.
- `any_hist.rs`: histograms of any class, read as their own cells or wider ones, and
  written back as that class.

### Trees

- `other_files.rs`: a branch that keeps its baskets in another file, read next to the
  tree's file or from where `ReadOptions::other_files` allows, and refused elsewhere.
- `kept_baskets.rs`: batches that end inside baskets, of every small tree of the test
  data: each is what its entries are, each basket is fetched and unpacked once, and what
  is kept stays within the limits.
- `peak_memory.rs`: the most memory a batch takes, on one thread and on eight, against
  the limit (Linux).
- `switched_off.rs`, `unread.rs`: branches that hold none of their tree's entries;
  branches ROOT writes that rhizoid once could not read.
- `chain.rs`, `reading.rs`, `tolerant.rs`, `bounds.rs`: chains of files; patterns,
  messages and paths; rows read from files that differ from them; what a crafted file
  costs to open.
- `tuples.rs`: `std::tuple`s as ROOT on Linux writes them, their members last first: read
  by name, in an object and in branches; their columns written to an RNTuple by name; an
  object that holds one refused, and its key copied.
- `batches_and_columns.rs`: the batches a reader plans, unknown columns told with the
  closest name, the columns of chains, what a column writer typed at run time refuses,
  parallel rows of files that lack a field, a file created over a longer one cut to its
  own length, and the baskets a removed directory frees.

## Writing

### `objects.rs`, `round_trip.rs`

Histograms and other objects written and read back; objects read and rewritten keep what
the models do not show; reproducible files are identical byte for byte; an aborted file
is left not closed, and recovered as one (`an_aborted_file_is_left_not_closed`); unclosed and truncated files are recovered, or
refused when strict, and fail their check, as does a file saved but not closed; garbage is not a ROOT file. An object read from a file, whole or as
a row's value, is written to another with the class descriptions only its file has.

### `tree_write.rs`

| Test | Checks |
|---|---|
| `every_leaf_type_reads_back_as_written` | values |
| `we_read_our_tree_as_we_read_roots` | the same rows, ROOT's file and ours |
| `tree_object_matches_roots` | **every member** of the tree object equals ROOT's |
| `clusters_hold_the_same_entries_in_every_branch` | clusters |
| `the_first_cluster_ends_at_the_byte_budget_and_sets_the_size` | ROOT's rule |
| `baskets_are_bounded_within_clusters`, `one_entry_costs_one_bounded_basket` | basket sizes |
| `byte_totals_are_the_baskets`, `the_byte_budget_counts_values_and_starts` | accounting |
| `fields_can_share_a_counter`, `tuples_name_their_branches` | rows |
| `empty_trees_and_long_strings` | edges |
| `what_cannot_be_written_is_refused` | errors |
| `finish_writes_the_tree_at_once` | no waiting for the file to close |
| `uproot_reads_our_tree_as_roots`, `root_reads_our_tree_as_its_own` | the judges |
| `root_reads_a_large_tree` | many clusters |
| `we_read_the_tree_this_root_writes` | the installed ROOT |

### `tree_write_metadata.rs`, `tree_branches.rs`

What the writer stores that reading the values back does not show: the checksums and
type codes of collections kept whole, maps of objects kept whole, the cluster size of
one cluster cut into baskets, two counters each shared by two fields; each leaf's name,
title and class and which one counts the others; a split object's compression of its
own, set by its field's name; a split object read from the middle of its tree.

### `column_counters.rs`

Trees written from columns whose lists share a counter: made from the lists or a column
of any integer type, before what it counts; lists that disagree with it, or have more
values than it can say, refused, naming the entry; counters that cannot be refused. The counters of a tree that is read, and a
skim that keeps them: ROOT and uproot find the same counters, and the same values.

### `ntuple_write.rs`, `ntuple_writers.rs`

The same for RNTuples: every field type, clusters and pages by size, empty ones and long
strings, what is refused, extension in an update, damaged pages and backward offsets
refused; `std::atomic`, `std::bitset` and `std::unique_ptr` fields from rows and from
columns. ROOT reads them with its checks on, through `RNTupleReader` and
`RNTupleInspector`, without a warning; the atomics, bitsets and pointers through their
C++ types, as it reads its own (`root_ntuple_std.C`). Attribute sets take neither the
description nor the float precisions of their `RNTuple`, and their entries are cut into
clusters by size; an `RNTuple` with a schema extension is not extended by an update.

### `writing.rs`, `writing_split.rs`, `columns.rs`, `nested.rs`, `tree_strings.rs`

Columns, rows, paths and existing trees; collections of classes, maps, pairs and sets as
ROOT splits them; columns typed at run time; nested arrays; collections of strings.
ROOT reads each.

### `ntuple_records.rs`, `ntuple_nested.rs`, `ntuple_variants.rs`

`RNTuple` fields of user classes, of nested collections, optional values and maps, and
of enums as `std::variant`s: read back as written, and shown by ROOT with the same
values.

### `split.rs`

User classes in trees: ROOT's split tree reads into the Rust twins of its classes; ours
reads back; the tree object **equals ROOT's**; ROOT reads ours with its dictionary; the
two byte totals agree; trees are extended, and only by their own rows; a collection
larger than its members is refused; the bases of a split object read as records are
numbered in order.

### `twin_names.rs`

Branches of one name: each has a name of its own and is found by it and by its path;
names are found as uproot finds them, and the paths are uproot's keys; each reads its
own values, counted by the counts ROOT refers to, through columns, rows, readers and
whole objects.

### `derive.rs`, `record_members.rs`, `ui.rs`

- `derive.rs`: descriptions equal those ROOT makes for the C++ twins, checksum included;
  ROOT's objects read; ours are read by ROOT with its dictionary; newer versions read
  older objects; rows of trees and RNTuples.
- `record_members.rs`: RNTuples of classes with `std::atomic`, `std::bitset`,
  `std::unique_ptr` and `std::optional` members, and collections, arrays, pairs,
  tuples and pointers of these and of `std::variant`: the descriptions stored beside them
  equal ROOT's; ROOT, with the classes' dictionary, prints the same of ours as of its own
  (descriptions, field versions and checksums, entries), and no warning.
- `ui.rs`: 18 mistakes that must not compile, each with its message: a bad version, a
  counter that is not earlier, a generic class, a type that holds itself (`Owned<Self>`,
  `Vec<Self>`), a writer that outlives its file, a writer
  used after `finish`, a row of the wrong type…

### Changing files

- `remove.rs`, `compact.rs`, `merge.rs`: what is removed is gone and its space used again,
  but for the baskets another tree is on; random sessions of updates keep all that is left;
  compacted and merged files hold what they did, of ROOT and uproot too; what does not go
  together is refused, and nothing written.
- `copied_objects.rs`: what names a place or a process of its file still does once copied:
  a tree in a list its baskets, a reference its object, as ROOT follows it; what cannot is
  refused.
- `undecoded_moved.rs`: an object that is not decoded, put elsewhere than it was read
  from, holds what it did, as ROOT reads it, or is refused; tables of random numbers are
  always written, and the elements of an RNTuple's streamed field are read and put.
- `update.rs`: what is there stays; a failed update changes nothing; trees and RNTuples
  extended; freed space listed and marked; locking; copy on write; ROOT reads our updates
  and updates them itself.
- `options.rs`: each method of the options that opens or makes a file does what they
  say, over each URL scheme too, and the call without options what the default ones say.
- `replace_on_finish.rs`: the file at the path is as it was until the new one is
  finished, and after an error, an abort, a drop, a panic or a second writer; a
  file made there meanwhile; links, permissions, what is not a file; jobs that race.
- `cycles.rs`: a name's cycles are listed newest first, as ROOT lists them, in new
  files, updates, subdirectories, `compact` and `merge`; ROOT's `Get` reads the newest.
- `crash.rs`: [every crash](crash.md).

## Everywhere

### `api.rs`

The contract: paths and cycles; a directory listed inside itself walked once; misuse and its errors; limits; edge values; reproducible
output; handles shared across threads; a `Send + Sync` check of every public type; a
directory handle of one file refused by another.

### `sources.rs`, `one_request.rs`, `http_ranges.rs`, `http_answers.rs`, `asynchronous.rs`, `async_handles.rs`, `xrootd.rs`, `dcap.rs`

- `sources.rs`: every file through every source, HTTP servers with four behaviours;
  injected faults (truncated bodies, wrong ranges, 503, dropped connections, a file that
  changes) are retried or reported, never decoded; the over-read bound holds.
- `source_errors.rs`: a source that fails at any place, with errors of eight kinds, is the
  error of what read it, sync and async (opening, recovery, `check`, an update, a batch), and never
  damage; the same file cut short or not closed still recovers.
- `one_request.rs`: several columns read together, of a tree, an RNTuple or a chain, are
  fetched in one call to the source and are what each reads alone.
- `http_ranges.rs`: the ranges an HTTP source asks for, sync and async: reads that end at
  the end of the file, empty ranges not requested, one range never sent as a multi-range
  request, one part answering several ranges, a connection hung up on retried.
- `http_answers.rs`: servers that are wrong, odd or slow, sync and async: a
  `Content-Range` with a number too large, `HEAD` refused in five ways, an answer of
  another version or size, dates too recent to tell, mirrors with an `ETag` each, an
  answer slower than the timeout, one that stops, one longer than asked or without an
  end, one that says it is of 2^63 bytes.
- `asynchronous.rs`: everything the sync API reads, the async API reads the same; a column
  is one request; futures are `Send`; damage fails the same way.
- `async_handles.rs`: what async handles say of themselves: the title and description,
  whether they are empty, what a read costs, a stream's columns, the batches it has left,
  and the entries of a fetched batch.
- `xrootd.rs`: a server written for the tests that speaks the protocol: vector reads,
  partial answers, redirections with tokens, logins, waits, asynchronous answers, reads
  that go on beside others the server refuses, bad replicas behind a manager, a server that
  never answers, lost
  connections (a TLS handshake hung up on among them), refusals, GSI logins and delegation, requests signed at each
  `sec.level`, updates in place (commit, abort by `kXR_truncate`, lost connections, and
  a real server's under `RHIZOID_XROOTD_WRITABLE`). `a_real_gsi_server_serves_every_fixture` logs in to a real
  gsi-only `xrootd` when `RHIZOID_GSI_SERVER` is the URL of a directory with the fixtures on one (the
  `xrootd-gsi` job of [continuous integration](continuous-integration.md#every-week),
  through `tests/data/gsi/xrootd-6.2.1/signed.sh`); unset, it says so and passes.
- `dcap.rs`: a dCache written for the tests from the protocol, a door and its pools:
  single and vector reads in blocks, what the client says to the door, lost
  connections, stalls and pool errors retried, broken answers reported, refused
  schemes and their messages. With `dcap-gsi`, the door is a GSI door: TLS in
  `enc` lines, a client certificate required, the delegation byte and the framing
  of each line checked; doors whose certificates are for another host, untrusted
  or expired are refused, as is a door that refuses the proxy. Its
  `served::dcache` tests read files from a real dCache when `RHIZOID_DCAP_URL`
  names a directory of one (the `dcap` job of
  [continuous integration](continuous-integration.md#every-week), which also sets
  `RHIZOID_DCAP_SHRINK`), and through its GSI door when `RHIZOID_GSIDCAP_URL`
  and `RHIZOID_DCACHE_PKI` are set: the fixtures, a missing file, and proxies it
  refuses (an untrusted authority, an unmapped user); unset, they say so and pass.
  In `xrootd.rs`, the `dcache` tests do the same through its xrootd door, by GSI
  over TLS (`RHIZOID_DCACHE_XROOTD_URL`).

### `fuzz_regressions.rs`, `wasm.rs`, `root.rs`

Replayed findings ([fuzzing](fuzzing.md)); WASM against native, and files written there; object models against ROOT
([cross-checks](cross-checks.md)).

## The other crates

| Crate | Tests |
|---|---|
| `rhizoid-cli` | 17: each command's output and exit code, directories inside themselves, the grid's credentials an XRootD or `gsidcap://` file takes from the environment |
| `rhizoid-object-store` | 7: a local store reads like a local file; async like sync; a replaced object is refused; the sync API works from async code (`spawn_blocking`, a worker thread); the caller's runtime runs until its last clone is dropped, which never panics, for sources and sinks; files are uploaded whole; a builder without `with_rhizoid` has no client. In the crate, 46: SHA-256, HMAC-SHA256 and RS256 against published vectors and OpenSSL; S3 (SigV4, an upload in parts too, a store built by hand with `with_rhizoid` and options set in code), GCS (RS256 tokens) and Azure (Shared Key) requests signed, checked by a local server against signers written from the specifications; HTTP stores read files as they are, with a weak `ETag` too, never one replaced meanwhile, from mirrors in turn, from a server that dates each answer, and on a second runtime after the first is dropped; each client option applied or refused by name, root certificates, unknown options and unknown forms too; timeouts, and a disabled one; the environment's Unicode variables as options; errors classed for retries as `object_store` classes them; URLs and their errors |
| `rhizoid-derive` | In the crate, 7: a type that holds itself refused, by its name, as `Self` or in an array, and one that only names a path through itself (`Self::LEN`, `other::Node`) accepted; a count names an earlier member; skipped fields not bound to be elements; a variant holds one value; every error of an expansion given; `rename_all = "none"`. What the derived code does is tested in `rhizoid-io`'s `derive.rs` and `ui.rs` |

## Fixtures

| File | Written by | Holds |
|---|---|---|
| `root_hists.root` | ROOT, `root_make.C` | every histogram class, profiles, graphs, a fitted function |
| `root_tree.root` | ROOT, `root_tree.C` | every leaf type |
| `root_leaflist.root` | ROOT, `root_leaflist.C` | leaf lists |
| `root_gaps.root` | ROOT, `root_gaps.C` | what is stored as nothing: empty C strings, a branch made after its tree was filled |
| `root_odd_leaves.root`, `root_odd_objects.root`, `root_odd_layout.root` | ROOT, `root_odd.C` | what ROOT's users write and tests seldom do; not compressed |
| `root_unsplit.root` | ROOT, `root_unsplit.C` | unsplit objects and collections |
| `root_loops.root` | ROOT, `root_loops.C` | `TH2Poly` and splines: arrays of objects counted by a member |
| `root_collection_pointers.root` | ROOT, `root_collection_pointers.C` | pointers to collections that collections, maps and pairs hold, null and repeated, one of them holding pointers to objects; in keys, and in a tree unsplit and split |
| `root_string_pointers.root` | ROOT, `root_string_pointers.C` | pointers to `std::string` and to `TString` that collections, maps and vectors of vectors hold, null and not, and members of these types, of an object and of the objects of a vector; in keys, and in a tree unsplit and split |
| `root_pointer_loops.root` | ROOT, `root_pointer_loops.C` | arrays of pointers and of strings counted by a member, a pointer repeated; a `TPie`, whose slices point to it |
| `root_geometry.root` | ROOT, `root_geometry.C` | a geometry (`TGeoManager`): objects referring to one another and to those around them; trees of objects whose entries refer to their own objects, and a circular one whose entries ROOT moved |
| `root_holders.root` | ROOT, `root_holders.C` | a split object whose member's objects point to the object holding it |
| `root_deep_lists.root` | ROOT, `root_deep_lists.C` | lists in lists, 63 and 65 deep: as deep as wasm32 reads, and deeper |
| `root_member_wise.root` | ROOT, `root_member_wise.C` | collections of classes, pairs and maps, strings in split collections, STL collections under keys |
| `root_split_vectors.root` | ROOT, `root_split_vectors.C` | vectors in the objects of a split collection |
| `root_twin_names.root` | ROOT, `root_twin_names.C` | branches of one name: split objects in branches named without a dot, counted by a base class's and by their items' members |
| `root_layouts.root`, `root_layout_once.root`, `root_layout_third.root` | ROOT, `root_layouts.C` | classes without a ClassDef in keys and trees: described with two layouts at one version (two sessions), once (the first alone), and with the first layout and a third |
| `root_described_tree.root` | ROOT, `root_described_tree.C` | a tree with a title, weight, alias, friend, index, user information, table of references and settings, which extending it keeps or drops |
| `root_mapped_tree.root` | ROOT, `root_described_tree.C` | a tree with a `TMap` in its user information, which is not extended |
| `root_user.root`, `root_user_tree.root` | ROOT, `user_classes.C` | user classes, split trees |
| `root_counter_64.root` | ROOT, `root_counter_64.C` | arrays counted by 64-bit leaves, signed and unsigned |
| `root_flat_hit.root` | ROOT, `root_flat_hit.C` | a class with the members of its base `TObject` as its own: a class written with the base beside it is refused |
| `root_members.root` | ROOT, `root_members.C` | rare members |
| `root_codecs.root` | ROOT, `root_codecs.C` | every codec |
| `root_dirs.root` | ROOT, `root_dirs.C` | nested and empty directories |
| `root_ntuple.root`, `root_ntuple_packed.root`, `root_ntuple_types.root` | ROOT | RNTuples |
| `root_ntuple_merged.root` | ROOT, `root_ntuple_merged.C` | equal pages of an RNTuple, stored once |
| `root_ntuple_std.root` | ROOT, `root_ntuple_std.C` | `std::atomic`, `std::bitset` (of 5, 12, 70 and 128 bits) and `std::unique_ptr` fields, null ones too: what rhizoid writes for them is compared with it record for record |
| `root_record_members.root` | ROOT, `root_record_members.C` (ACLiC) | an RNTuple of classes with `std::atomic`, `std::bitset` and `std::unique_ptr` members (of a number, a class, a `TObject`, a vector), with vectors, arrays, pairs, tuples and pointers of these and of `std::variant`, and the descriptions of two with `std::optional`s: rhizoid's descriptions of them are compared with ROOT's, element by element. `root_record_checksums.C` prints the checksums and elements the unit tests compare with, of maps and sets of these too |
| `root_base_checksums.root` | ROOT, `root_base_checksums.C` (ACLiC) | classes with a user base two deep and a `TObject` base: rhizoid's descriptions are compared with ROOT's element by element, the bases' checksums included |
| `root_cycles.root` | ROOT, `root_cycles.C` | two cycles of a tree, on the same baskets |
| `root_shared_trees.root` | ROOT, `root_shared_trees.C` | trees on the same baskets: a `TNtuple` under two names, one whose branch names this file as that of its baskets, one also in a `TList` and in a tree's user info |
| `root_shared_baskets*.root` | ROOT, `root_shared_baskets.C` | a tree under three keys, one in a directory, on the same baskets; a tree with its baskets in another file |
| `root_custom_streamers.root`, `root_empty.root` | ROOT, `root_custom_streamers.C`, `root_empty.C` | classes whose hand-written streamers the file does not describe |
| `root_in_memory.root` | ROOT, `root_in_memory.C` | a tree filled in memory, then saved: every basket in the tree object |
| `root_switched_off.root` | ROOT, `root_switched_off.C` | a tree copied with branches switched off |
| `root_short_branch*.root` | ROOT, `root_short_branch.C` | a branch with fewer entries than its tree |
| `paths/trees/root_paths.root` | ROOT, `root_paths.C` | a branch whose baskets are in a file of a sibling directory, named with `..` |
| `root_tuples.root` | ROOT 6.38 on Linux, `root_tuples.C` (ACLiC) | a class with a `std::tuple` and a vector of them, under a key and in a tree, split and kept whole: their members last first, as libstdc++ lays them out |
| `root_references.root`, `root_tree_references.root`, `root_stl_references.root`, `root_referenced.root` | ROOT, macros of the same names | `TRef`s and `TRefArray`s in keys, trees and STL collections; a tree's table of references; referenced split objects |
| `root_process_references_*.root`, `root_copied_objects.root` | ROOT, `root_process_references.C`, `root_copied_objects.C` | references to objects of two ROOT processes; trees that hold numbers of processes, are in a list, keep baskets elsewhere, are referred to, or hold an object that is not described; such an object that holds a tree, or a list |
| `root_undecoded_moved.root` | ROOT, `root_undecoded_moved.C` (ACLiC) | lists, a histogram, trees, classes with members and a branch that hold objects of classes that are not described: with pointers to objects of a class named before, to objects before or after them, to their owner, and with numbers only |
| `root_ntuple_undecoded.root` | ROOT 6.42, `root_ntuple_undecoded.C` (ACLiC) | an RNTuple with a field of lists that ROOT streams, each with an object of a class that is not described, which points to another item |
| `root_branch_ref*.root`, `root_friend_references*.root` | ROOT, `root_branch_ref.C`, `root_friend_references.C` | tables of references, with baskets elsewhere, and in friend trees; references without a table, in another file |
| `root_member_wise_arrays.root`, `root_object_arrays.root` | ROOT, macros of the same names | fixed arrays of member-wise collections; fixed arrays of objects in a split `TClonesArray` |
| `root_function_kinds.root` | ROOT, `root_function_kinds.C` | a `TF1` of each kind rhizoid builds: shortcuts (of x twice or thrice too, `gaus[x,x]`), linear parts, sampled points, `CONV`, powers in parentheses beside a comma or a `:` |
| `root_rules.root` | ROOT, `root_rules.C` | a schema rule embedded in the class descriptions |
| `root_ntuple_attributes*.root` | ROOT, `root_ntuple_attributes*.C` | `RNTuple` attribute sets, of the same fields and of others, merged |
| `root_ntuple_chunked.root`, `root_ntuple_extended*.root`, `root_ntuple_flagged.root` | ROOT, macros of the same names | `RNTuple` pages and headers in several keys; a schema extended; feature flag 0 |
| `uproot_*.root` | uproot | histograms, trees, RNTuples |

The macros are in `tests/cross`, so each can be made again with another ROOT.
