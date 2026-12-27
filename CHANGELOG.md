# Changelog

All notable changes, per release.

## Unreleased

### Added

- **A failed rerun can keep the earlier output.** With
  `WriteOptions::replace_on_finish(true)`, `WriteOptions::create` writes
  `.NAME.rhizoid-new` beside the file, and `finish` renames it over the
  file, which is as it was until then, and after an error, an `abort`, a
  drop or a panic. The default is unchanged: `create` empties the file at
  once, which the quick start and the README now say.
  `WriteOptions::create_in` refuses the option (`Unsupported`).
- **RNTuple fields ROOT 6.40 and later write.** Collections stored from a
  struct of arrays (SoA fields, format 1.0.2) read as the `std::vector` of
  their record type that is on disk, and sub-fields a schema extension adds
  to a record of the header read as zeros and empty before they were added:
  both are now tested against files ROOT 6.42 wrote. The internals page
  lists what each format version since 1.0.0.1 adds.
- Built-in decoders of MGDO's `MGTEvent` (version 9), `MGTWaveform` (5),
  `MGTClonesArray` (2) and `MGTVDigitizerData` (1), after LEGEND's reader
  (`LegendUpROOTIO.jl`) and the bytes of `uproot-issue-607.root`: GERDA's
  tree of `MGTEvent`s reads, its waveforms' samples decoded (`fData`),
  where the branch was refused. Other versions of these are refused.
- **Project:** the benchmarks read a wide tree, every one of 169 branches
  shaped like CMS's NanoAOD, with LZMA (`read/wide/lzma`) and Zstandard
  (`read/wide/zstd`), in rhizoid, uproot and ROOT. The others read one
  branch of zlib or LZ4, and did not show that ROOT reads such files
  faster on one thread.
- `with_entries` on histograms and profiles gives the number of fills as
  they are built. Without it ROOT says a histogram built from cells has 0
  entries, mean 0 and standard deviation 0, as it did of the README's; with
  it, ROOT computes the mean and the standard deviation from the bins
  (checked with ROOT 6.42 in 1D, 2D and 3D). The examples of the docs use it.
  The docs of profiles now say to give their sums of squares (`with_sumw2`),
  without which ROOT 6.42 crashes, and the recipe that merges histograms
  refuses a pair of which only one has its sums, where its mean was wrong.
- **Columns that share a counter.** `TreeOptions::counters([("Muon_*",
  "nMuon")])` names the branch that counts columns of lists, in `put_tree`
  and `tree_columns`, where each had one of its own (`n_Muon_pt`). The
  counter may be a column too, whose values are checked, or is made from
  the lists. `Tree::counters` gives those of a tree that is read, so a skim
  keeps its layout: one of a NanoAOD file has its 1,504 branches, where it
  had 1,967. The skim recipe shows it.
- With `replace_on_finish`, and in `merge` and `compact`, a new file that is
  whole is no longer removed when only its rename fails: it stays beside the
  old one, and the error says where.
- `FileWriter::finish_reported`: as `finish`, and says when an update kept bytes
  it no longer needs because something left in the file could not be read, how
  many at most, and why (`DiagnosticKind::SpaceKept`).

### Changed

- **The `bytes` of `Value::Opaque` are an `Undecoded`**, not a `Vec<u8>`:
  they know what they name by its place in the key they were read from (see
  Fixed). It is read as a `[u8]`. Where a `Vec<u8>` is needed, write
  `bytes.to_vec()`; where a value is made of one, `bytes.into()`. A value made
  so is refused when it is written if its bytes say a class by its place: put
  the value that was read, or a clone of it. Compare as slices
  (`*bytes == *vec`).
- **Files open without options.** `File::open("a.root")`, and
  `ReadOptions::new().limits(l).open("a.root")` when something is set, as
  `std::fs::File` and `OpenOptions` do. The same for `open_url`,
  `from_source` (`ReadOptions::open_source`), `open_async`,
  `open_local_async`, `Chain::open` and `glob` (`ReadOptions::open_chain`,
  `glob_chain`), `FileWriter::create`, `create_in`, `update`, `update_in`
  and `update_xrootd`, `merge` and `compact`. 2.0.0 made options an
  argument of these, and most calls in the docs gave only `new()`. Trees,
  `RNTuple`s, sources and sinks take theirs as before.
  **Do not take the compiler's advice to remove the argument where it sets
  something**: a file would be read with the default limits. Start from the
  options instead.
- **The columns of a batch are read in parallel** with the `rayon` feature:
  by `reader().build()`, `rows`, `read_columns` and the async streams, of
  trees, `RNTuple`s and chains. Only the baskets of one branch were
  unpacked together, which is of no use in files that have one for each
  branch and cluster, as CMS's. On 8 threads of a Ryzen 7 9700X, 200
  branches of 32,000 events of a CMS file take 0.19 s instead of 0.69 s,
  26 of 1.2 million of an LHCb file 84 ms instead of 350 ms, and all 863 of
  an ATLAS file 2.6 s instead of 4.8 s, with a peak of 590 MB of memory
  instead of 230 MB. Values and errors are the same. Each thread holds the
  stored bytes and an unpacked basket of its column, the baskets no more
  than `ReadLimits::max_object_bytes` together. `par_batches` does so when
  there are fewer batches than threads.
- **Small batches of a tree read each basket once.** A reader of a tree
  (`reader().build()`, `rows`, of a chain too, and the async streams) keeps
  the basket of each branch that a batch ends inside of for the next one,
  as that of an `RNTuple` keeps its pages. It unpacked it again, and
  fetched it again, for each batch that held part of it. 200 branches of
  32,000 events of a CMS file, in batches of 1,000, take 1.0 s instead of
  3.1 s (one thread of a Ryzen 7 9700X, 104 MB unpacked instead of 312 MB).
  The cost is the memory of one unpacked basket for each branch read, and
  two while a batch goes from one to the next, of no more than
  `ReadLimits::max_object_bytes` together, until the last batch.
  `par_batches` and `par_rows` keep none. The async streams of an `RNTuple`,
  and the readers of a chain of them, now keep their pages too.
- **A column of lists is a `Vec<T>`**, as in a row:
  `tree.column::<Vec<f32>>("Muon_pt")` in place of `Jagged<f32>`, which is
  gone. It still gives a `JaggedVec<f32>`. Listings, errors and the command
  say `Vec<f32>` too. A column written with offsets, lengths or tags
  that do not fit its values is refused saying which, where the error named
  its type.
- **Zstandard is read by structured-zstd**, which already wrote it, in place
  of ruzstd: about 1550 MB/s against 345 MB/s on the baskets of a CMS file
  (one thread of a Ryzen 7 9700X). The price is that a file's bytes reach
  a decoder with hundreds of `unsafe` blocks, where ruzstd has a few dozen;
  the safety page says what stands against a mistake there, and a new fuzz target, `zstd_frames`,
  compares the two decoders. A frame is now decoded straight into its
  block's room, so the window it claims is never allocated: frames with a
  window of more than 128 MiB, which were refused, read. A damaged frame
  that holds another size than it declares, sets a reserved bit, or has
  Huffman data that do not end where they should, is an error; ruzstd let
  them pass. One with Huffman codes of 12 bits, which ruzstd refused, can
  read.
- `merge` and `compact` refuse (`InvalidInput`) to replace a link to a file
  that is not there, which they replaced by the new file, and what is not a
  regular file. They sync the directory once the new file is in place, as a
  `copy_on_write` update does. Where files cannot be locked (some network
  filesystems), they replace a file without a lock, as `create` does,
  instead of failing.
- Several columns read together from a remote file are fetched in one
  request, not one for each: a batch of `reader`, `rows`, `par_batches` or
  `par_rows`, of a tree, an `RNTuple` or a chain, and `read_columns`. 152
  branches of 8,000 events of a CMS file at CERN take 0.5 s over XRootD
  instead of 3.4 s. The compressed bytes of a batch are in memory until it
  is decoded. A batch of a single `RNTuple` field is one request too, where
  it took one for each column the field is made of. An `RNTuple`'s cluster
  read in part takes one more request for each level of collections. Files on
  a local disk are read as before.
- The HTTP sources ask for at most 8 MiB at a time, in one request or in
  several single ranges, so that a long read that fails is made again in
  part. `Coalesce` merges up to that size, and object stores make a request
  for each 8 MiB of a range.
- `ReadStats::requests` counts such a batch as the one request it is, sync
  and async: it counted one for each branch.
- `read_columns` of a chain opens each file once, not once for each column.
- Writing a `std::tuple` in an object or in a collection kept whole stays
  refused, now for a measured reason the error gives: without a
  dictionary, ROOT 6.26 to 6.38 on Linux read only the backwards layout
  and ROOT 6.42 on macOS only the forwards one, so no file is read right
  by both (the compatibility page has the table). It moves from the
  roadmap's items to its "Not planned" list.
- An `RNTuple` of no entry is written without a cluster group, as ROOT
  writes it: format 1.1.0.1 forbids a group of no cluster.
- An RNTuple field of an array of no item (`[T; 0]`) is refused when the
  writer is made, as `Bitset<0>` was: format 1.1.0.2 forbids both, and the
  field would have read as its item.
- The error for an `RNTuple` with an unknown feature flag names the flag
  and says what to do.
- **Project:** every mutant a full sweep left alive is killed by a test or
  excluded in `.cargo/mutants.toml` with its reason; the item leaves the
  roadmap. The tests need one more ROOT fixture, arrays counted by 64-bit
  leaves (`root_counter_64.root`).
- **Project:** a pull request no longer waits for its mutants, which took
  half an hour and up to 75 minutes: they are tested the night after the
  merge, or by hand on the branch. The suite on macOS and Windows runs in
  a job of its own (`test`), beside clippy and the builds with fewer
  features, the longest tests first, and the longest test with ROOT is four
  that run side by side.
- **Project:** the workflows of pull requests name their version of Rust
  (1.101), and the nightly tries the newest: a release no longer fails every
  pull request. The files of scikit-hep-testdata are asked for again when
  GitHub answers with an error.

### Fixed

- **Objects that are not decoded name what they did, wherever they are
  written.** ROOT says a class it named before, and an object, by its place
  in the key. An object kept as its bytes (`Value::Opaque`) had those places
  written as they were read: put under a longer name, after another item of
  a list, or in the user info of a tree that is extended or given a branch,
  it pointed to nothing or to another object in ROOT, which said nothing or
  crashed. The place of a class is now written anew, in `merge` too, which
  refused it. A number that may be the place of an object that has moved is
  refused (`Unsupported`), before a tree takes any row: `copy_from` copies
  its key as it is.
- **An RNTuple field of objects that ROOT streams is read whole.** What its
  elements decode to was counted together against the limit of one object:
  past 64 MiB, reading many was an error (`objects expand too far`). The
  limit is for each, and that of the read for all.
- **The key of a list has the title ROOT gives it.** A `TList`, a `THashList`
  or a `TObjArray` that is put has no title of its own: ROOT titles its key
  with its class's (`Doubly linked list`), and rhizoid left it empty, so that a
  list put back under its own name was 18 bytes nearer to its key's start than
  ROOT had it.
- The async streams of an `RNTuple` read batches with a page in several keys
  (one larger than the file's largest key, 1 GiB in what ROOT writes), which
  failed with "a batch needed more than 4096 dependent requests".
- An object store source refuses an empty range past the end of the object
  (`UnexpectedEof`), as the other sources do.
- **References in copied objects name the object they did.** `merge` and
  `copy_from` left the number of the process (`TProcessID`) of a `TRef`, a
  `TRefArray` or an object referred to as it was in its file, where another
  file's process may have it in the new one: of two files with an object and a
  reference each, both references gave one object. The number is now
  rewritten, and the process brought, once, if the file has it not, as `hadd`
  does. An object not all decoded is refused (`Unsupported`) if its file's
  processes have other numbers there, and so is a tree that holds one in its
  user info. A reference to an object of a process that its file has not still
  names nothing. A reference to a merged tree, or to what its user info holds,
  still names it if it is of the first file, whose tree is the one kept. A
  tree with references is copied by `copy_from` with its processes, or refused
  where they have other numbers, as ROOT takes those in a basket as they are;
  and `merge` gives the processes of the first tree the first numbers,
  whatever comes before it. `copy_from` copies a `ProcessID` key under the
  next free number, or not at all if the file has that process.
- **`compact`, `copy_from` and `merge` copy the baskets of a tree in a list**,
  or in another object, and `compact` and `copy_from` those of a tree in
  another tree's user info. The copy named the places the baskets had in the
  old file, where the new one has something else, and nothing said so. Refused
  (`Unsupported`): merging a tree with another in its user info, a tree in a
  list with baskets in another file, and an object with a part that is not
  decoded and refers to a class of branches. Objects are now unpacked to be
  looked into; baskets and pages are still not. One past
  `ReadLimits::max_object_bytes` is then refused; the command line has
  `--max-object-bytes` to allow it. A list copied within the file it is in no
  longer shares its tree's baskets with it.
- `compact`, `copy_from` and `merge` refuse a tree whose branches keep baskets
  with references in another file (`TBranch::SetFile`), if that file has
  processes (`TProcessID`s) that the tree's has not: the references were lost,
  or named other objects. So is a tree with a branch of `TRef`s or
  `TRefArray`s whose process no file has any more, where there are others:
  `copy_from` and `merge` left it naming their objects. A tree with
  collections of them, which may be empty, is copied. Only a tree with a table
  of references was refused, and that even if both files had the same
  processes.
- `merge` refuses a tree with an object that is not decoded in its user info,
  if that object points to another by its place in the tree's key and the place
  changes: ROOT read another object, or none. `compact` and `copy_from` do so
  for a tree they write again, one with baskets in another file. A pointer to
  a branch, a leaf or the user info list of the tree is not noticed.
- A list with an object that is not decoded, and after it one whose class was
  first named inside that object, is read: it was an error (`reference to
  unknown class tag`).
- `merge` refuses a branch that is signed in one file and unsigned in
  another (`x/I` and `x/i`), as it does other branches that differ: it
  joined them, and 4,000,000,000 read as −294,967,296. ROOT's `hadd` still
  joins them.
- An update of a file with free space that has no marker (some of ATLAS's
  files, and those of uproot) dropped that space, and all the free space
  after it, from the file's list, and `File::check` could then refuse the
  file. It stays in the list now, for ROOT to use; rhizoid still writes
  nothing there, as it cannot check that it is free.
  Space that still holds a whole old record is dropped as before.
- An update of a file whose free list names the same space twice wrote two
  objects there, one over the other, and `File::check` saw nothing. Such a
  list is damaged, and is dropped.
- **A file replaced on an HTTP server that ignores `If-Match` is an
  error**, where the new file's bytes were read as the old one's. The HTTP
  and object-store sources compare the `ETag` of every answer, or its date
  where there is none, with the one seen at open, and the HTTP ones the
  length of the file in an answer of several ranges as in one of a single
  range. An `ETag` that differs with the same date is that of a mirror, and
  is read; an answer that differs is asked for again before it is an error.
  A server that refuses the condition (412) is an error at once, as before,
  a mirror that knows only its own `ETag` too. A date of less than a minute
  at open is not compared, as some servers give the present one in every
  answer.
- **A slow link no longer fails an HTTP read that goes on.** The timeout
  (`HttpPoolOptions::timeout`, and that of `AsyncHttpSource::client_builder`),
  30 s by default, was for a whole answer, and is for silence now. An
  answer longer than what was asked for is no longer kept whole in memory.
- Three faults of remote reads. An answer of several ranges over HTTP whose
  `Content-Range` holds a number too large is an error, where it panicked.
  `HttpSource` and `AsyncHttpSource` open a file whose server refuses `HEAD`
  in any way, not only with 405 or 501, by asking for its first byte: a link
  signed for `GET` may answer 403 to `HEAD`. `ObjectStoreSource` and
  `AsyncObjectStoreSource` read an object whose `ETag` is weak: they sent it
  in `If-Match`, which never matches a weak one, and now send the date.
- Writing a file with the default options works on `wasm32-unknown-unknown`
  (the browser, Node), where it panicked with "time not implemented on this
  platform". With the `async` feature, the date and the random UUIDs come
  from JavaScript (`js-sys`, which that feature's dependencies already
  use). Without it, there is no clock, and the fixed date and zero UUIDs of
  `WriteOptions::reproducible` are always written, as its documentation and
  the WASM guide say. The WASM tests now write files too.
- A URL given to a call that takes a local path is an error that says so, and
  what to call instead, with the feature it needs: `File::open` names
  `File::open_url`; `Chain::open` and `Chain::glob`, `from_fn`;
  `FileWriter::create`, `HttpSink`, `XrootdSink` or `ObjectStoreSink`; `merge`,
  `compact` and the command's `new`, a local copy. They said "No such file or
  directory" alone. A local path with `://` in it still opens.
- The first example of the README and of the website reads a tree of any
  length: `read(0..1000)` is an error for one of fewer entries. The install
  lines of `rhizoid-io`'s and `rhizoid-cli`'s READMEs, and of the API pages of
  `rhizoid-io` and `rhizoid-source`, give the tag of a release: they named
  versions on crates.io, where nothing is yet.
- **A read that fails while a file is opened is returned as its error.**
  A refused request (403, 412), a server that stays unavailable (503) or a
  lost connection was taken for a file not closed: `File::open`,
  `open_url` and `from_source` then gave a file with only the keys that
  could be reached, and a diagnostic. Only bytes that are there and wrong,
  or a file that is too short, are recovered from, and a read that fails
  during the recovery is an error too. Strict reading, and updates, said of
  an answer cut short (`UnexpectedEof`) that the file was damaged. The
  async API was right, but for a source that answers fewer bytes than were
  asked: that is an error of the source now, not of the file.
- A read that fails while a file is opened or checked says where in the file
  it was, and what was read: "cannot read the key list: … (at offset
  0x1f3a0)".
- `File::check` returns the errors of the source, as its documentation
  says: it reported them as damage of the file.
- `File::references` returns the error of a source that refuses a read as
  `Unsupported` (a server that ignores byte ranges): it passed over the
  object, as one of a class it does not know.
- `merge` returns a read that fails while it compares the attribute sets of
  the files: if the same read then succeeded, sets that are not alike were
  copied, not written again.
- An update returns a read that fails while it looks for the file's gaps,
  or for the records of an `RNTuple` it removes: it went on without them,
  and did not use or free their space.
- `File::check` and `rhizoid check` no longer say that a file is sound when
  it was not closed, is truncated, or has a damaged key list, and opened only
  by recovery: `CheckReport::is_ok` is false, the new field
  `CheckReport::recovered` holds the diagnostic, and the command prints it as
  an error and exits with 1. It printed a warning, then "OK", and exited
  with 0. A file that ROOT saved with `AutoSave("SaveSelf")` and did not
  close opens without recovery, and fails too, with an error in
  `CheckReport::errors`: its list of free space is missing or older than
  its header.
- Two `merge`s or `compact`s at once to one path where there is no file:
  the second, refused, removed the file the first was writing, or could
  empty it just before its rename. They no longer write through a link at
  the name of their new file, `.NAME.rhizoid-new`.
- `merge` and `compact` to a path with no file no longer replace one that
  another writer made there meanwhile and still writes: they fail (`Io`).
- `FileWriter::create` could open a file just before another writer (a
  `merge`, a `compact`, a `copy_on_write` update) renamed its own over it,
  write into the one replaced, and report success for an output that was
  nowhere. It now opens the path again.
- An update of a file that cannot be locked says so, names the file, and
  says what to do. It gave the system's error alone.
- An XRootD read that fails no longer makes the reads beside it fail. Its
  retry closed the connection they share, and each lost one of its own
  retries: 4 of 20 reads failed beside a range that always does. The retry
  still takes a new connection, on which a manager may choose another
  replica, but the other reads finish on the old one, which closes with the
  last of them. Requests answered beside one that failed are not sent again.
- An update frees no byte that something left in the file uses. Later
  updates wrote over these, and data was lost without an error, after
  `remove` of:
  - a tree whose baskets another is on too: under another key
    (`t.Write(); t.Write("backup")` in ROOT, in one directory or two, or a
    tree read with `get_dyn` and `put` under another name), in a list
    written with one key, in another tree's user info, or with
    `TBranch::SetFile` given the file it is in. Only cycles of one name
    were compared.
  - a tree with a branch whose baskets are in another file: the bytes of
    this file at the places they have in that one.
  - a directory whose record a key that stays is on too. Of two cycles of a
    directory, what was in the newest was freed with either.

  To know what is used, finishing an update reads every directory of the
  file and, if a tree or an `RNTuple` was removed, every object left in it
  (not the baskets, nor the pages). If an object cannot be read, no basket
  and no page is freed; if a directory cannot, nothing is. The time it takes
  no longer grows with the square of the number of baskets. Records are read
  together, up to 8 MiB at a time: on a server, finishing takes two requests
  or so for each level of directories, not two for each directory. A source
  that fails meanwhile is an error, and the update is undone. How much a
  crafted file can make an update read and decompress is bounded.
- `Function1::new` refuses more formulas that ROOT 6.42 cannot use, and
  says why. ROOT crashes on these, or does not compile them, when it builds
  the function or reads the file:
  - brackets that do not match (`gaus)`, `)x)^2`, `(x`, `x]`). ROOT counts
    brackets in strings too, and so does rhizoid.
  - `++` inside brackets (`sin(x++1)`).
  - an operator without a value (`x+`, `*x`, `2^^^3`, `x!`), an empty
    argument (`max(x,)`) or empty parentheses (`x*()`).
  - a power beside a comma or the `:` of `?:`. ROOT makes
    `max(pow(x,2,3))` of `max(x^2,3)`. Put the power in parentheses:
    `max((x^2),3)`.
  - a power that starts with `!`, two signs, or a sign and `(` (`x^!x`,
    `x^--x`). ROOT makes `pow(x,-(x)+1)` of `x^-(x+1)`, a different
    function. Write `x^(-(x+1))`.
  - braces inside the expression (`{x}+1`, `std::max({x,1.0})`). ROOT
    compiles them, then stores the formula without them, so the file holds
    another formula. Braces around the whole expression (`{x*2}`) are
    still taken.
- The parameters of `gaus[x,x]`, `gaus[x,x,x]` and `bigaus[x,x]` alone are
  named as ROOT names them (`Constant`, `MeanX`, `SigmaX`, `MeanY`,
  `SigmaY`, then `MeanZ`, `SigmaZ` or `Rho`), not `p0`, `p1`, ….
- Pointers to `std::string` that collections hold (`std::vector<std::string*>`,
  a list, a set, a map's keys or values, a vector of vectors of them) are
  read and written as ROOT 6.42 writes them: the string alone, a null one
  as an empty string, which is what ROOT reads back. They were read as
  pointers to objects, null and said to be malformed, and an object
  rhizoid wrote back was too short for ROOT to read. A `TString*` stays a
  pointer to an object, behind a class tag, as ROOT writes it, and is now
  written too where a collection or a member holds one: it was refused,
  saying it expected an object; a string is still refused where the
  pointer is to any other class (a `TObject*`, the items of a `TList`),
  as ROOT would not read it. Two pointers to one `TString` are written
  as two. A split branch of a `std::string*` member reads: its header
  was read as the string's length.
- Read asynchronously, a split object, a collection of pointers
  (`TBranchSTL`), the objects of a split collection as values, and a leaf
  list that another branch counts take one request, as the other columns
  do: each branch they are made of was fetched on its own, 17 requests for
  an object of 31 members. A batch of them taken with `next_cluster` is
  decoded: that failed, saying that its plan had not fetched the bytes. So
  does a part of an array whose baskets have no entry offsets
  (`kGenerateOffsetMap`), and an object that cannot be read whole is
  refused before any of its members is fetched.
- An array that a damaged tree says is counted by itself, or by an array
  that it counts, is an error that names the branch: reading it overflowed
  the stack.
- `StreamerInfo::compute_checksum` gives the checksum ROOT does for members
  described by ROOT's names of C++ types (`Int_t`, hashed as `int`), and by
  `long long` outside a collection (hashed as `Long64_t`); and takes the
  checksum of a base that it is not given from the description. A
  `const int` member is not hashed as an enum, and an array of enums is.
- A `gsidcap://` door that closes the connection during the TLS 1.3
  handshake, before the client has shown its proxy, is tried again: the
  login stopped, saying that the door refused the proxy, when the door had
  asked for a second hello or sent its own hello alone.
- A `std::tuple` in an object or a split branch that ROOT wrote on Linux
  is read right: libstdc++ lays it out backwards, and its members are now
  taken by name (`_0`, `_1`, …), not by position, where they were read
  last first. A tuple without one of the members asked for is an error.
- Columns of such tuples are written to an RNTuple by the members' names:
  they were refused, or, of members of one type, written last first.
- An object read from a file is no longer written with the `std::tuple` it
  holds, in the layout of the ROOT that wrote it: it is refused as a tuple
  of a Rust type is. `copy_from` copies its key as it is.
- An RNTuple field of an array or a bitset of no item (`std::array<T, 0>`,
  `std::bitset<0>`), which ROOT before 6.42 and rhizoid 2.0.0 wrote and
  format 1.1.0.2 forbids, is refused, naming the field, instead of read as
  its item. The fields after one, in a record inside a collection, read in
  every cluster: those after the first said "offsets go backwards".
- `merge`, and an update that adds entries to an `RNTuple`, leave out the
  cluster groups of no cluster that rhizoid 2.0.0 and the `hadd` of ROOT
  before 6.42 wrote for no entry, which format 1.1.0.1 forbids.
- `merge` refuses an `RNTuple` whose cluster group lists another number of
  clusters than it says, as reading it does: it was copied as it is.
- `merge` and `copy_from` take `RNTuple`s of ROOT on macOS and on Linux, or of
  rhizoid, together. ROOT describes the anchor's 64-bit members as `unsigned
  long long` on the one and `unsigned long` on the other, which was refused
  as another class layout.
- `merge` joins branches whose titles alone differ (`TBranch::SetTitle`),
  and keeps the first file's, as `hadd` does. It refused them
  (`InvalidInput`). Where branches or leaves do differ, the error says in
  which member.
- `merge` compares the largest and smallest values of integer leaves
  (`fMaximum`, `fMinimum`) as integers. Past 2^53, where two integers can
  be one `f64`, it could keep the wrong one.
- `compact` and `merge` take a class that derives from `TTree` through
  more than eight bases for a tree. They copied its object alone, without
  its baskets.
- Objects that decoders read, each behind a pointer of the one around it
  (RooFit's `RooLinkedList`, or a class of your own `Decoders`), count
  against the 256 KiB of the caller's stack a read may take, as others do:
  past it, `LimitExceeded`, or threads with `deep_threads`. Nested 250
  deep, they overflowed a thread of 512 KiB.
- Reading many objects whose decoders read pointers, or that are kept as
  their bytes, no longer takes time that grows as the square of their
  number.
- A type that nests deep is parsed in one pass over its name. Each level
  read the rest of the name twice, up to 256 levels, and the type of a
  member is parsed for each object: 1400 small objects of a class with one
  empty collection, whose type has a name of 48 KB, took 25 s in a release
  build (Apple M4 Pro, 2026-12-14). Writing parses it once too: 50 objects
  of a type 60 deep around a name of 60 KB took 288 ms to write, and 6 ms
  to read.
- A class described twice at one version, with a type that nests thousands
  deep, no longer overflows the stack when an object of it is read, which
  ended the program. Types nested past the limit of collections (256) are
  the same only if spelled the same; else the class has two layouts, and
  its objects are refused, as before.
- An object of a class described many times at one version is read in a time
  that grows with the number of descriptions, not with its square, and so
  are the values of a split branch: one object took 4.5 s with 100
  descriptions of types 250 deep.
- A type with more than 4096 `<`, `>` and `,` in its name is refused
  (`LimitExceeded`): parsing one took up to about a hundred times the
  memory of its name. Those nested deeper than 256 are not counted.
- Writing a collection nested deeper than 256 is refused, as reading it
  is (`LimitExceeded`): it overflowed the stack. Past 256 KiB of the
  caller's stack it needs `deep_threads`, as nested objects do.
- A type is parsed, and two are compared, without recursion: one nested 250
  deep took up to 180 KB of the stack, over the 256 KiB of it a read may
  take.
- Writing objects of many layouts of a class, read from a file that
  describes it many times, takes a time that grows as the square of their
  number at most, not as its cube: an object that holds one of each of 2000
  layouts took 11 s to write a second time into a file.
- Pointers to collections that a collection holds (`vector<vector<int>*>`)
  are read: ROOT writes a class tag before each, or 0 for a null one, and
  the tag was taken for the collection, an error. They are written as ROOT
  writes them, where they were refused; one pointed to twice is read, and
  written, as two, and the objects it points to (`vector<vector<Hit*>*>`)
  are the same objects in both.
- Collections of a class inside a template (`vector<A<B>::C>`) are written
  as they are read. They were refused.
- On Linux, a `copy_on_write` update goes on when a signal interrupts the
  copy of the file. It failed with "Interrupted system call", and left the
  file as it was: `std::io::copy` does not call Linux's `copy_file_range`
  again, against its documentation.
- Entries here and there (one in ten, or the entries that pass a cut) read
  within the limits that reading all of them is within, from a tree and
  from an `RNTuple`. Each basket or page counted against what one read may
  decode to once for each run of entries taken from it, so one column of a
  3.4-million-entry tree failed with `LimitExceeded` at one entry in 100;
  it counts once now. `RNTuple::read` and `column` fetch and decode a page
  once for all the runs in it, no longer once for each: one entry in ten
  of 30,000 took 911 ms, and takes 1.4 ms (ATLAS file, 2026-12-25).
- **Project:** the nightly fuzzes with AddressSanitizer's
  `detect_stack_use_after_return` off. With it, locals live on the heap,
  rhizoid cannot measure how deep a read is, and `sources_agree` saw lists
  65 deep read through one source and refused through the next. The `crash`
  job also runs an update whose copy is interrupted (`strace`).
- An update stores the description of a class in a layout the file does not
  have yet, when it has two others at the same version (a class without a
  `ClassDef`, whose objects say their layout by its checksum). Descriptions
  were compared by name and version alone: an object of a third layout was
  written without its description, and could not be read.
- A tree that an update extends (`IfExists::Extend`) keeps its title, weight,
  aliases, friends, user information, table of references and settings, such
  as its colours. They were lost without a word: the title was empty and the
  weight 1. `TreeOptions::title` gives it another title. The entries of a
  cluster (`fAutoFlush`) and the compression of its branches become those of
  the new entries. Given no entries, the tree is left as it is. Its index
  (`TTree::BuildIndex`) is still dropped, which the documentation now says:
  it does not have the new entries. The table of references has a row for each
  new entry, which names no branch.
  A tree that holds an object rhizoid does not write (a `TMap`, a
  `TClonesArray` or a `TRefArray` in its user information) cannot be
  extended: it is refused at once, before any row is taken, as it now is too
  when it is given branches (`IfExists::AddBranches`).

## 2.0.0 — 2026-12-11

One way per task: every open, create and update takes its options as an
argument and ends in `finish` or `abort`, and nothing is done in `Drop`.
Nothing starts a thread unasked: `rhizoid-object-store`'s runtime starts
when asked, and objects nested past 256 KiB of the caller's stack fail
with an error unless `deep_threads` is set, which reads them on rhizoid's
own threads, at most `ReadLimits::max_deep_threads` for one object.
`rhizoid-object-store` is 0.2.0.

### Added

- `ReadLimits::max_deep_threads` bounds the threads reading one object
  starts with `deep_threads`.
- **Project:** the nightly cross-checks ROOT 6.36.14 and 6.38.06 too, and
  6.34 at 6.34.10 (root.cern's builds; Docker Hub has only the `.00`
  releases). A failed or timed-out scheduled night opens an issue, "nightly
  failed", or comments on the open one; a night that passes closes it.
- **Project:** mutation testing has its own workflow (`mutants.yml`): a pull
  request's changed lines, each night the lines changed since the last
  nightly run that finished (passed or failed; without one, since a day
  ago), each week those since the last release, in parts of about 80
  mutants, 4 to 20 of them. `.cargo/mutants.toml` builds the mutants with
  every feature.
- **Project:** the fuzz corpora are kept as 90-day artifacts of the nights
  on `main` (the Actions cache evicted them within a day); only `main`
  saves Rust caches.
- **Project:** one list, `tools/root-skip.txt`, names the fixtures ROOT
  cannot read without their dictionaries (`tools/root-smoke.sh`,
  `tests/coverage.rs`); `tests/cross/requirements.txt` pins the Python of
  every job. The `root` job runs its tests under nextest; the `wasm` job
  reads a fixture over HTTP through `fetch`; the MSRV job runs the unit
  tests. Every job has a time limit, and third-party actions are pinned to
  commits.

- **Project:** the nightly's `survey` and `survey-uproot` read
  `tools/real-files.txt` in 10 and 16 shares, on as many runners at once
  (`examples/survey.rs --shard I/N`, `RHIZOID_CORPUS_SHARD`), from programs
  one job builds. The list gives the seconds each file took each job,
  which balance the shares; a file longer than a share's even part is
  read in parts, its branches split by a hash of their names (the
  uproot scripts take `--part=J/P`), no two parts in one share. A file
  read in parts must allow nothing refused or undecoded, and more shares
  than files are refused. uproot's answers are kept in the Actions cache
  (`RHIZOID_ORACLE_CACHE`), keyed by its version and scripts: a night reads
  with uproot only the files the cache has no answer for. An answer that
  holds an error that may not come again (the memory limit, the network,
  an error of a kind not known to come again) is not kept.

- **Project:** a fuzz target, `dcap_replies`, gives the `dcap://` client
  what a door and a pool may send: the door's answers to `hello` and
  `open`, its GSI token lines, and the pool's replies and data blocks to
  single and vector reads. Its findings are replayed by
  `tests/fuzz_regressions.rs` with the `dcap` feature.
- **Project:** with `RHIZOID_CORPUS_REQUIRED` set, no corpus test passes
  without comparing anything. Every test that reads `RHIZOID_CORPUS` (or
  `RHIZOID_CORPUS_LIST`) fails when the corpus, the oracle's Python or a
  file it reads is not there, instead of skipping; `corpus_matches_uproot`
  and `rntuples_match_uproot` also fail when they compared no file though
  some hold trees (or `RNTuple`s) or the network failed for some, or when
  the network failed for more than one file and a quarter of them
  (`tests/support/corpus.rs`). The nightly's `survey-uproot` shares set it. It was only `custom_streamers` and
  `geometry`; the others passed with nothing compared.
- **Project:** the `survey` example reads a tree's branches `WORKERS` (8)
  at a time, as it read the fields of an `RNTuple`: its time is round
  trips to the server, not CPU. CMS 2016 MiniAOD (2354 branches) over
  XRootD from an Apple M4 Pro in Europe on 2026-12-09: 24 s, was 165 s
  (4.1 s of CPU either way). On the nightly, the whole list (26 files)
  took 73 minutes, and its limit is 110 minutes; `survey-uproot` took 133
  minutes, and its limit is 200. The nightly's fuzz jobs start from their
  own findings in `tests/data/fuzz` too.

### Changed

- **One way per task.** Options are an argument, and each task has one
  function: `FileWriter::create(path, WriteOptions)`,
  `FileWriter::create_in(sink, name, WriteOptions)`,
  `FileWriter::update(path, UpdateOptions)`,
  `FileWriter::update_in(source, sink, UpdateOptions)` and
  `FileWriter::update_xrootd(url, XrootdOptions, UpdateOptions)`, ended by
  `finish` or `abort`; `tree`, `rntuple`, `tree_columns`,
  `rntuple_columns`, `put_tree` and `put_rntuple` with their
  `TreeOptions` or `RNTupleOptions`, on `FileWriter` and `DirWriter`;
  `File::open`, `open_url`, `from_source`, `open_async` and
  `open_local_async` with a `ReadOptions`; `Chain::open(paths, name,
  ReadOptions)` and `Chain::glob(pattern, name, ReadOptions)`, the same for
  `RNTupleChain`; `merge(from, to, MergeOptions)` and
  `compact(from, to, CompactOptions)`; `HttpPool::new(HttpPoolOptions)`
  and `HttpPool::with_client(client, max_in_flight)`;
  `HttpSource::new(url, pool, HttpOptions)`, `HttpSink::new`,
  `XrootdSource::new`, `XrootdSink::new`, `DcapSource::new`,
  `AsyncHttpSource::new` and `AsyncXrootdSource::new` with their options,
  and `Coalesce::new(inner, CoalesceOptions)`.
  - `File::open_url` is the way to read a remote file: `ReadOptions::http`,
    `http_pool` and `coalesce` join `xrootd` and `dcap`.
  - `create_in` and `update_in` take any `WriteAt` sink (`impl WriteAt +
    'static`, no `Box`); `Box<dyn WriteAt>` is a `WriteAt`.
  - `TreeOptions` and `RNTupleOptions` are at the crate's root too, and
    every options type has `new()`: `XrootdOptions`, `DcapOptions`,
    `HttpOptions`, `CoalesceOptions`, `ReadLimits` and `HttpPoolOptions`.
  - An `HttpPool` no longer records whether its client has TLS: an
    `https://` request with a client without it fails, with the same
    `Unsupported` error, not retried, whichever constructor made the pool.
  - Gone: `rhizoid_io::create`, `rhizoid_io::update`, `FileWriter::scope`
    and the `*_with` methods; `ReadOptions::open`, `open_source`,
    `open_url`, `open_async` and `open_local_async`;
    `WriteOptions::create` and `to_sink`; `UpdateOptions::update`,
    `update_in` and `update_xrootd`; `MergeOptions::merge` and
    `CompactOptions::compact`; the `with` and `open` of `HttpSource`,
    `XrootdSource`, `DcapSource`, `AsyncHttpSource` and
    `AsyncXrootdSource`; `HttpSink::with` and `create`; `XrootdSink::with`,
    `create` and `update`; `Coalesce::with_options` and
    `AsyncFile::from_source`; `ObjectStoreSource::open`,
    `AsyncObjectStoreSource::open` and `ObjectStoreSink::create`;
    `HttpPool::with_limits`. `FileWriter::to_sink` is now
    `FileWriter::create_in`.
- An update dropped without `finish` or `abort`, or ended by a panic, is no
  longer undone in `Drop`: only `FileWriter::abort` undoes an update. The
  file still reads as it was; updated in place, it keeps what the update
  appended past its end until the next committed update, which now cuts
  the file back to its end; a `copy_on_write` update leaves its copy,
  `.NAME.rhizoid-update`, next to the file.
- `FileWriter::abort`, and a `finish` that fails, close the sink after
  undoing the update (`WriteAt::close`): over XRootD the file is let go at
  once, and can be opened again. An error closing is reported after the
  error undoing, if both fail.
- A `copy_on_write` update removes what is at the name of its copy (a copy
  an earlier update left, or a link) and makes a new file, instead of
  opening it: a link's target is never written to.
- XRootD files and sinks dropped unclosed send nothing and wait for
  nothing (no `kXR_close`): the connection ends, and the server closes the
  file with it.
- An error said with a second one (an update that fails, then cannot be
  undone) names the file once.
- **`rhizoid-object-store`'s runtime starts only when asked.**
  `Runtime::start` starts it (two threads, and up to 4 more for DNS
  lookups and local file I/O, until its last clone is dropped);
  `ObjectStoreSource::new`, `from_url` and `ObjectStoreSink::new` take it
  as their first argument. No runtime is started on first
  use any more. A sync call works from any thread, `spawn_blocking`
  included.
- **Threads for deep recursion start only when asked.** Objects whose
  nesting takes more than 256 KiB of the caller's stack (a large geometry,
  in a debug build) are refused with `LimitExceeded`, whose message names
  the option to set, unless `ReadOptions::deep_threads(true)` (or
  `WriteOptions::deep_threads`, `UpdateOptions::deep_threads`) asks for
  threads of rhizoid's own: then, as before, a scoped `rhizoid-deep`
  thread of 16 MiB past 64 KiB of the caller's stack, and another past
  12 MiB of that one. `merge` and `compact` follow the `ReadOptions` they
  are given, and their errors name `MergeOptions::read` and
  `CompactOptions::read`. The `rhizoid` CLI asks for threads.
  `DynObject::expanded`, `Value::expanded` and `ObjectIndex::expand` no
  longer recurse: they start no thread, and need no option; nor does the
  renumbering of `with_canonical_ids`, though the `clone` it starts from
  still recurses. A type name of many `*`s is parsed in a loop.
- **`AsyncObjectStoreSource` reads from async code** (`AsyncReadAt`), with
  `new` and `from_url` as async functions: what
  `ObjectStoreSource::new_async` and `from_url_async` did.
  `ObjectStoreSource` is now sync only (`ReadAt`).

### Fixed

- **Reading one object starts at most `ReadLimits::max_deep_threads`
  threads** with `ReadOptions::deep_threads(true)`: 131 072 by default,
  4096 with `ReadLimits::untrusted()`. Each value of a collection at the
  depth where threads start starts one, and a file of 14 bytes made
  120 000 (#135). Past the limit, the read fails with
  `LimitExceeded`, whose message names it. Merges and compactions read
  under the limits of their `ReadOptions`, updates under the default
  ones; writes have none.
- An XRootD read that reconnects to another data server no longer stops
  with "changed on the server while it was read" when only the
  modification time differs: replicas of one file on EOS give each their
  own. The size must still be the same everywhere, and the time the same
  on the server that gave it first. The message now says which of the two
  changed, and where.

### Performance

- Tree branches read as values (`column::<Value>`) take the time they took
  in 1.6.0 again. 1.7.0 made an allocation for every entry and went over
  every value twice, numbers included, to give objects their file's
  descriptions. The `read/value_f32/tree_lz4` and
  `read/value_jagged_f32/tree_lz4` benchmarks (a million entries), on an
  Apple M4 Pro on 2026-12-09: floats 1.84 ms (15.9 ms in 1.7.0, 1.83 ms in
  1.6.0), lists of floats 20.9 ms (35.6 ms in 1.7.0, 21.4 ms in 1.6.0).
- Under AddressSanitizer with `detect_stack_use_after_return` (its
  default on Linux), a collection's values no longer start a thread each.
  The depth of a recursion is measured by the addresses of locals, which
  the sanitizer moves to the heap, so that each of 60 000 values seemed
  deep. The `nested` fuzz target's input `nested-a-thread-per-value.bin`,
  with `ASAN_OPTIONS=detect_stack_use_after_return=1` on an Apple M4 Pro
  on 2026-12-09: 5.8 s before, 0.23 s after; 13 s before on the nightly's
  Linux runner, past libFuzzer's 10 s limit.
- Objects whose byte counts end before what they read no longer make the
  decoder read the same bytes again and again. Each goes back to where its
  count says it ends, and what follows was read again: at every level of
  a list of branches, twice. Going back over more than 64 KiB plus 4 times
  the bytes of the key, entry or element being read is now
  `LimitExceeded`. A file of 97 KB whose objects' buffer is 15 KB, found
  by the `sources_agree` fuzz target and kept in
  `crates/rhizoid-io/tests/data/fuzz/tree-objects-reading-past-their-byte-counts.bin`,
  on an Apple M4 Pro on 2026-12-10: 60 ms for each read before, 2.5 ms
  after; 12 s under the fuzzer before, 0.5 s after.

## 1.7.0 — 2026-12-09

No rhizoid crate builds C any more: TLS is graviola's, and
`rhizoid-object-store` signs and connects in Rust. Files are read over
dCache's dcap and `gsidcap://`, and XRootD logs in by GSI and signs
requests; both are tested against real servers each week. Branches whose
baskets are in other files, fields inside `RNTuple` variants and
collections of pointers read; `merge` and `compact` take what ROOT's
`hadd` writes. A writer or update ends only with `finish` or `abort`:
dropped, it writes nothing (see Breaking).

### Breaking

- **TLS is graviola's: no rhizoid crate builds C cryptography.**
  rustls's aws-lc-rs provider (C and assembly) is replaced by graviola's
  (`rustls-graviola`: Rust and formally verified assembly that rustc
  builds) for every TLS connection: `https://`, `roots://` and
  `gsidcap://`. graviola runs on x86_64 processors with adx, aes, avx,
  avx2, bmi1 and pclmulqdq (Intel's Core since 2014, not every Pentium,
  Celeron or Atom; AMD's since 2017) and on aarch64 ones with neon, aes,
  pmull and sha2 (not the Raspberry Pi 4's). On another processor TLS is
  an `Unsupported` error that says so, checked before graviola is called
  (it would stop the program): `http://`, `root://` and `dcap://` work as
  before, the XRootD client no longer tells servers it can do TLS, and
  `XrootdOptions::from_env` leaves `X509_CERT_FILE` out. On an
  architecture other than x86_64 and aarch64 the features build, TLS is
  that error, and reqwest is built without TLS: rhizoid's HTTP clients read
  `http://`, and its sources refuse `https://` before any request, saying
  to give `HttpPool::with_client` a client of yours. A client without TLS
  given to `AsyncHttpSource::with` or `HttpPool::with_client` is refused
  `https://` with the same kind of error, not retried.
  reqwest is now built with `rustls-no-provider`: in a program that has
  rhizoid-io's `http`, a reqwest client made without a TLS configuration
  (by rhizoid's builders below, `tls_backend_preconfigured`, or a provider
  installed as the process's default) stops the program. `TlsConfig::new`
  takes a configuration built with a provider of yours.
  `rhizoid-object-store` too, below.
- **`rhizoid-object-store` is Rust alone, with every feature.** Its `aws`,
  `gcp`, `azure` and `http` features turn on `object_store`'s `aws-base`,
  `gcp-base`, `azure-base` and `http-base`, not `aws`, `gcp`, `azure` and
  `http`, which brought aws-lc-rs (C and assembly, built with a C compiler).
  `ObjectStoreSource::from_url` makes each store itself, for the URLs
  `object_store::parse_url_opts` recognises and with the same options from
  the environment, and gives it a signing provider (SHA-256, HMAC-SHA256,
  and RS256 for Google's service accounts, PKCS#8 or PKCS#1 keys: RustCrypto)
  and rhizoid-io's HTTP client (graviola's TLS, the operating system's
  trusted roots, rhizoid's user agent unless `user_agent` is set), set up
  from the store's options as `object_store`'s own. Options it cannot honour
  are an `Unsupported` error that names them: `allow_invalid_certificates`,
  `disable_system_certificates`, `http2_only`, and `proxy_ca_certificate`
  with a proxy. A URL of a store whose feature is off is an `Unsupported`
  error that names the feature; errors show URLs without their query or
  password. The features now build on processors other than x86_64 and
  aarch64 too; there, these stores refuse `https://` with an error that
  says so, not retried. A store built by hand gets the same with
  `WithRhizoid` (below); without it, its `build` is an error.
- **HTTP clients of yours start from rhizoid's builders.**
  `HttpPool::client_builder()` (for `HttpPool::with_client`) and
  `AsyncHttpSource::client_builder()` (for `AsyncHttpSource::with`), which
  replaces `AsyncHttpSource::client()`, give reqwest's builder with
  rhizoid's user agent, timeout and TLS.
- **An update of a sink is undone by `abort`, and needs `WriteAt::set_len`.**
  `UpdateOptions::update_in` gives the file its size back through the new
  `WriteAt::set_len` when the update is aborted, where it left what it had
  appended. A sink without it (default: `Unsupported`) is refused when the
  update opens, before anything is written: one that sends whole files,
  such as `HttpSink` or an object store's, would have replaced the file with
  what the update wrote. `Vec<u8>`, `std::fs::File` and `MemorySink` have it.
- **The library reads no environment for XRootD.** `XrootdOptions::default()`
  has no token, no proxy and trusts the operating system's roots;
  `XrootdOptions::from_env()` looks, once, where XRootD's own client does
  (`BEARER_TOKEN`, `BEARER_TOKEN_FILE`, `bt_u<uid>`; `XrdSecGSICADIR`,
  `X509_CERT_DIR`, `/etc/grid-security/certificates`; `X509_CERT_FILE`;
  `XrdSecGSIUSERPROXY`, `X509_USER_PROXY`, `/tmp/x509up_u<uid>`) and keeps
  what it finds in the options. The `rhizoid` command starts from it.
  `TlsConfig::from_env` and `TlsConfig::from_ca_dir` are gone: the grid's
  directory is `XrootdOptions::x509_cert_dir`, trusted by TLS (with its
  revocation lists) unless `XrootdOptions::tls` is given, and by GSI.
- **Errors keep their kind through `File`.** An `io::Error` of kind
  `NotFound`, `PermissionDenied`, `Unsupported` or `InvalidInput` (a source
  that is not there, credentials or a server refused, a login not supported)
  is now an `Error` of the same kind, where it was `Io`.
  `ErrorKind::PermissionDenied` is new.

- **A writer dropped before `finish` writes nothing.** A `TreeWriter`,
  `RNTupleWriter` or `ColumnWriter` dropped unfinished was finished when the
  file closed, out of sight. Now the file's `finish` fails (`InvalidInput`),
  naming each such writer: "the writer of `events` was dropped before
  `finish` …". Their names stay taken, and the error for one says so. Call
  `finish` on every writer. The writers are `#[must_use]`.
- **Dropped writers and failed bodies leave a new file not closed.** When a
  writer was dropped before `finish`, or the closure of `create` or `scope`
  returns an error, a new file is no longer completed: it is left "not
  closed", nothing is synced (an `ObjectStoreSink` uploads nothing), and
  `File::open` recovers what was finished, with a diagnostic. An update is
  not committed. `put_tree` and `put_rntuple` that fail leave their name
  free.
- **An object of a class described with two layouts at its version is
  refused when nothing says which it was written with** (`Unsupported`),
  naming both layouts and where they differ. It was read with one of the
  descriptions, as ROOT reads it (with the first, and a warning), so the
  objects of the other layout read wrongly. Such an object is one with a
  version alone: a key or member of a class with a `ClassDef`, an object of
  a `TClonesArray` streamed member by member, and the items of a collection
  that say only their version. Descriptions that lay out the same bytes (a
  member renamed, an enum named otherwise, a vector of `ROOT::Math` with
  its default `DefaultCoordinateSystemTag` spelled out or not) are one
  layout: CMS's AOD of 2010 describes `reco::LeafCandidate` and
  `reco::TrackBase` both ways. Such a second description is written
  without being refused, too.
- **A class written with the members of a base as its own, or with a base
  whose members the file has as its own, is refused**
  (`Unsupported`), at any version, where the file (as it was, or what was
  written or copied into it) or ROOT's description has the class with that
  base: a struct named like `TParameter<double>` with `fUniqueID` as a field,
  or like a class deriving from `TNamed` with `fName`. Without the class's
  dictionary, ROOT reads the objects of one of the two layouts empty. The
  message names the member and the base, and says to model the base as a
  `#[root(base)]` field. Objects read from files are written as they are.
  Keys, trees and the classes of `RNTuple`s are checked. The reverse is
  refused too, with its own message: a class written with a `#[root(base)]`
  field where the file (as it was, or what was copied into it) has the
  class with that base's members as its own; the message says to write the
  base's members as fields of its own, as the file does, or to write to
  another file or under another `class` name.
- **A class of ROOT's written in another layout at ROOT's version is
  refused** (`Unsupported`), naming where the layouts differ: ROOT reads its
  own classes in its layout.
- **Zstandard is written as small as ROOT's, in pure Rust; the `zstd-c`
  feature is gone.** Level `L` is the library's level `2 L`, as ROOT asks
  for it, written by structured-zstd. On the baskets and pages of the test
  corpus (210 MB uncompressed) its files are within 0.2 % of the C
  library's at every level, where rhizoid's own match finder made them 14
  to 17 % larger. Remove `zstd-c` from your features. Reading is still
  ruzstd's.
- **Objects referred to more than once:** a pointer to an object already
  read in the same key (or tree entry), or to one that contains it, reads
  as `Value::Ref`, a reference to the object's id (`DynObject::id`), where
  it was a copy of the object. `ObjectIndex` (`obj.index()`) finds the
  object a reference names; `expanded()` copies them in place, and refuses
  a reference to an object that contains it. Typed models take the copies
  (`File::get`, typed columns), and a reference to an object around them
  (a slice's pie, a node's mother volume), or any other that would copy
  itself, as null. Written back, a reference is the
  reference ROOT wrote: `TPie`, `TH2Poly` and geometries are written byte
  for byte. `as_object()` is `None` for a reference: code that took such
  members with it resolves them through an index.
- The `Value::Opaque` of class `@reference:…` that stood for a pointer to
  the key's own object, or to a branch of the same tree, is gone: those
  are `Value::Ref`s.
- `DynObject`'s ids are part of its equality. Every key's object, and each
  tree entry's whole object, has id 0, which `Debug` and `rhizoid dump`
  (`#0`) show.
- A null array counted by a member that is not 0 is `Value::Null`, where it
  was an empty array.

### Added

- **Stores built by hand without C: `rhizoid_object_store::WithRhizoid`.**
  `with_rhizoid()` on `object_store`'s `AmazonS3Builder`,
  `GoogleCloudStorageBuilder`, `MicrosoftAzureBuilder` or `HttpBuilder` (with
  the crate's feature of the same name) gives it the signing and HTTP client
  of `from_url`, which now builds its stores this way. Client options set in
  code apply, default headers and DNS resolvers too; what the client cannot
  apply is an error that names it, never dropped
  (`object_store::Error::NotSupported` from `build`, `Unsupported` from
  `from_url`): root certificates (rhizoid's TLS trusts the operating
  system's roots), a user agent that is not ASCII text, or an option of a
  newer `object_store`. With `with_timeout_disabled`, requests have no
  timeout, where rhizoid-io's 30 s stayed.
  `https://` on a processor graviola cannot run on now fails at once, where
  `object_store` retried it.

- **The `rhizoid` command reads `roots://` and `gsidcap://`, and logs in
  by token and GSI.** It is built with `xrootd-tls`, `xrootd-gsi` and
  `dcap-gsi`; a `gsidcap://` file or `--other-files` prefix takes the grid's
  credentials from `DcapOptions::from_env()`, as XRootD's do from
  `XrootdOptions::from_env()`.
- **RNTuple attribute sets written new**: `RNTupleWriter::attribute_set::<A>`
  makes a set of the fields of `A` (a struct that derives `Root`), and
  `RNTupleWriter::attribute(name, range, &value)` gives it an entry for a
  range of the entries filled so far. The set is written with its
  `RNTuple`, by `finish`, as ROOT 6.42's `CreateAttributeSet` and
  `CommitRange` write one (schema version 1.0, the same fields, columns and
  hidden anchor; checked with ROOT). ROOT marks that API a prototype which
  may change.
- **`merge` merges attribute sets of one name but other fields** into one
  of all their fields, as `hadd` does, where it refused them: the fields of
  the first file's set, then those later files add; the entries of a file
  whose set lacks a field take its default value (zeros, empty strings and
  collections). A missing field of a class or a `std::variant`, whose
  default only C++ knows, is refused (`Unsupported`), and a field of one
  name and two types (`InvalidInput`). Such a set is read and written
  again, as `hadd` writes it, and refused (`Unsupported`, naming the field
  and both forms) if rhizoid would write a field otherwise than it is
  stored (a float of fewer bits, an enum, another type version or
  checksum). A set whose fields and columns are the same in every file is still
  copied, its pages as they are stored, its entries not read: which sets
  are written again is known first, from the anchors, headers and footers
  of every file.
- **`gsidcap://` files**, with the new `dcap-gsi` feature: dcap whose door
  logs the client in by GSI, as dCache's GSI door and libdcap's GSI tunnel
  speak it (TLS, its records in `enc <base64>` lines, no delegation). The
  proxy and the authorities are `DcapOptions::x509_proxy` and
  `DcapOptions::x509_cert_dir`, or what `DcapOptions::from_env()` finds
  where libdcap does (`X509_USER_PROXY`, `/tmp/x509up_u<uid>`,
  `X509_CERT_DIR`, `/etc/grid-security/certificates`); the door's
  certificate is checked as XRootD's GSI login checks a server's, by the
  same code. `ReadOptions::dcap` gives `File::open_url` the options for
  `dcap://` and `gsidcap://`. TLS is rustls's, with graviola, as for
  `xrootd-tls`. A user the site does not map (dCache's door says code 2
  and `internalError : login failed` on the open) is `PermissionDenied`,
  not `NotFound`. Tested against a test door written from dCache's and
  libdcap's sources, and in the `dcache` CI job against dCache 12.1.1's
  GSI dcap door (a test authority made there, gPlazma mapping the user):
  the fixtures read as local copies, a missing file, a proxy of an
  untrusted authority and an unmapped user refused.
- **A codec's panic is an error, not a crash.** Compressing or decompressing a
  block runs the codec (zlib-rs, lzma-rust2, lz4_flex, structured-zstd, ruzstd)
  under `catch_unwind`; a panic in it is returned as `Decompress`, or as the new
  `ErrorKind::Compress` when writing (which an encoder's own error now is too,
  where it was `Io`), naming the codec and its message. Rust's panic hook still
  prints its report first. A program built with `panic = "abort"` cannot be kept
  from ending there.
- **`merge` and `compact` take what ROOT's `hadd` merges**, where they
  refused it:
  - a branch's baskets in another file (`TBranch::SetFile`) are copied
    into the new file, as they are stored, and the branch no longer names
    the other file. That file is read as the `ReadOptions` allow:
    the new `MergeOptions::read` and `CompactOptions::read` take them
    (`compact` is `CompactOptions::new().compact`);
  - `merge` writes the baskets a tree's object keeps (saved by `AutoSave`,
    or a tree filled in memory) as baskets of their own, under the key ROOT
    kept them with; `compact` keeps them in the object, as before, unless
    the tree also keeps baskets in another file;
  - `RNTuple` blobs in several keys are read whole and written again:
    `compact` in as many keys, `merge` in keys of ROOT's default size
    (1 GiB), as `hadd` writes them. `RNTuple`s of keys of other sizes
    merge;
  - trees of Geant4's g4tools (ROOT 3's layout: counts as doubles, basket
    places in 32 bits) merge and compact, and keep their layout.

  ROOT reads every merged and compacted fixture with the values it reads
  in the originals.
- **`merge` and `compact` take what they refused**, as `hadd` writes it:
  - a tree with a table of references (`TBranchRef`): the table's baskets
    are copied as the others; each tree brings its file's processes
    (`TProcessID`s), written again as `ProcessID0`, `ProcessID1`, … after
    those before, and a basket's long key says how many those were (its
    pid offset; a short key has no room for it, and no reader uses it in a
    basket). A tree with a table after one without is refused: `hadd`
    writes a table that ROOT finds for no entry; so is one after a tree
    whose table is short, a tree without one coming before;
  - a branch with fewer entries than its tree (filled alone): they stay
    the tree's first. Merged before a file that adds entries, it is
    refused, saying why: `hadd` merges it so that ROOT reads values past
    its last basket;
  - an `RNTuple` whose schema was extended: the first file's extension is
    kept, and each file's entries before its fields were added read as
    zeros and empty, files that added them at other entries included.
    (`hadd` writes zeros for those, as many as entries for an array of
    several values, which ROOT 6.42 then aborts on.)
- **`rhizoid --other-files DIR_OR_URL`**, on every command, once for each
  place: the directories and URL prefixes that the files a tree names
  (of baskets and of friends) may be read from, as `OtherFiles` allows
  them; `compact` and `merge` read those baskets so. An XRootD prefix
  takes the grid's credentials from the environment; a `file:` URL is
  refused, saying to give the directory as a path. An error about a file
  not allowed says the flag to use.
- **`compact` takes a tree with a table of references, and branches with
  fewer entries than their tree**; still refused: a tree with a table
  whose baskets are in another file that has processes (ROOT finds those
  the references name there, and they are not copied).
- **Files on an XRootD server are updated in place**:
  `XrootdSink::update(url)`, or `UpdateOptions::update_xrootd(url,
  xrootd_options)`. The file is opened for update (`kXR_open_updt`), read and
  written on one handle, and committed as a local file is, each step synced
  (`kXR_sync`); `abort` truncates it (`kXR_truncate`). The server keeps
  others out meanwhile: a file being read is not updated, and a file being
  updated is not read. What cannot hold remotely is said in
  `update_xrootd`'s documentation: no `copy_on_write` (`Unsupported`), no
  undo from a `Drop` or after a lost connection (the file then reads as it
  was, with bytes past its end), and a 60-byte write happens whole only if
  the server's storage says so. Tested against a test server and XRootD
  6.2.1 (`RHIZOID_XROOTD_WRITABLE`). HTTP is not updated: XRootD's HTTP
  server takes a `PUT` with `Content-Range` as the whole file, and dCache's
  files cannot be changed; a URL given to the local `update` says so.

- **A `TF1` built from a formula**: `Function1::new(name, expression, xmin,
  xmax, parameters)` writes the `TF1` that `TF1(name, expression, xmin,
  xmax)` then `SetParameters` make, which ROOT compiles when it reads it
  (checked against ROOT 6.42: `Eval`, parameters and names as built).
  Parameters are `[0]`, `[1]`, … or `[name]`, their values in ROOT's order
  (`par_names`). rhizoid does not evaluate it. ROOT's shortcuts (`gaus`,
  `expo`, `landau`, `crystalball`, `breitwigner`, `chebN`, `polN`,
  normalized, numbered, `xgaus`, `gaus[x]`) are expanded and named as ROOT
  6.42 expands them, byte for byte; so are powers (`x^2` is stored
  `TMath::Sq(x)`), linear parts (`x ++ sin(x)`, with ROOT's linear-fit
  parts) and convolutions (`CONV(f,g)`, a `TF1Convolution`). Refused,
  saying why: an empty expression, values not one per parameter, `xmin` not
  below `xmax`, a variable other than x, a shortcut ROOT would expand into
  something else or misname (`polar`, `pol1+pol10`, `gaus(2)` alone), `NSUM`
  (its terms' integrals need evaluating them), ranges of parameters, linear
  parts with parameters or powers, lambda expressions and numbered
  parameters with a leading zero, among others. New on every `Function1`:
  `set_parameters`, `set_par_errors`, `par_limits` and `set_par_limits`,
  `npx` and `set_npx`, `saved` and `set_saved` (values saved from the
  function, given by the caller), `set_fit`, `set_title`; a function read is
  written back with them.
- **A `TF1` of sampled points**: `Function1::sampled(name, values, xmin,
  xmax)` writes a function of values at evenly spaced points alone, as ROOT
  writes a function defined in C++ code, which ROOT draws and evaluates by
  interpolating them (checked against ROOT 6.42's `Eval`). Functions
  defined in C++ code are not built: ROOT needs their code.
- **`merge`, `compact` and `copy_from` carry `RNTuple` attribute sets**
  (format 1.0.1, experimental in ROOT 6.42), where they refused them.
  `compact` and `copy_from` copy them as they are. `merge` makes one set of
  each name, as ROOT's `RNTupleMerger` (`hadd`) does: its entries in the
  order of the files, each `_rangeStart` moved by the entries of the files
  before its own (its `_rangeStart` pages written again, the others copied as they are,
  when its fields and columns are the same in every file).
  A set that a file in the middle lacks still counts that file's entries,
  which ROOT 6.42 does not.
- **XRootD logins by GSI** (feature `xrootd-gsi`, pure Rust with
  RustCrypto): a server that asks for GSI is logged in to with the X.509
  proxy given (`XrootdOptions::x509_proxy`, or found by `from_env`), or
  with a user's certificate and key as they are
  (`XrootdOptions::x509_cert_and_key`, servers of GSI version 10600 and
  later, as XRootD's client with `XrdSecGSICREATEPROXY=0`). The proxy must
  be one (RFC 3820 or the older form); a key, the user's own and readable
  by no one else. The server's certificate is checked first against the
  grid's authorities (`XrootdOptions::x509_cert_dir`), with their
  revocation lists, and must name the host: SHA-2 signatures, RSA keys of
  2048 bits or more, no critical extension not understood. Logins go in the
  order token, gsi, unix, whatever the server's. The proxy is delegated
  only when allowed (`XrootdOptions::delegate_proxy(true)`, as XRootD's
  client with `XrdSecGSIDELEGPROXY=1`): a new RFC 3820 proxy signed for the
  server's key, as `XrdCryptosslX509SignProxyReq` makes it; a server that
  asks when it is not allowed is refused, and the error says how to allow
  it. With delegation allowed, a proxy of path length 0 (`xrdgsiproxy`'s
  default), which RFC 3820 forbids to sign proxies, makes the login fail,
  saying to make one with `-path-length 1` or `voms-proxy-init`; a
  certificate and key are never delegated. Not supported: keys other
  than RSA (nor does XRootD's GSI take them), keys encrypted with a
  passphrase, servers older than GSI version 10400 (XRootD 4.6), Kerberos.
  The server's Diffie-Hellman group must have 2048 bits or more, or 512
  over TLS, which then protects the login (dCache's GSI uses a fixed
  512-bit group). The digest named is the first of the server's that is
  SHA-256 or SHA-1, as XRootD's client chooses (dCache offers `sha1:md5`;
  nothing is computed with it). A login the server refuses
  (`kXR_AuthFailed`, `kXR_NotAuthorized`, or a code of GSI's own, from
  10000, as dCache sends) is `PermissionDenied`, not retried.
  GSI does not protect the data: use `roots://`. Tested against a mock
  server, an exchange recorded with XRootD 6.2.1, weekly in CI against
  Homebrew's newest XRootD server (EOS takes GSI logins through the same
  XRootD plugin), and in the `dcache` CI job against dCache 12.1.1's
  xrootd door over TLS.
- **Signed XRootD requests** (`kXR_sigver`, feature `xrootd`): a server
  that requires them (`sec.level`) gets each request its level and
  overrides name signed as `XrdSecProtect` signs it: SHA-256 of the
  sequence number, the request and its data (a write's data only when the
  server asks), encrypted with the GSI session key, or bare after a `unix`
  or token login when the server forces it. The bare signature is checked
  byte for byte against XRootD 6.2.1's own `XrdSecProtect`, the encrypted
  one against an XRootD 6.2.1 server at each level. A server's refusal of
  a signature (`kXR_SigVerErr`) is a `PermissionDenied` error.
- **`DynObject::layout_checksum`**: the checksum of the layout an object
  was read with, when its file describes its class with two layouts at its
  version; it is written with that layout again.
- **`ReadOptions::other_files`** and `OtherFiles`: branches whose baskets
  are in another file (`TBranch::SetFile`) are read, since 1.6.0, when it is
  named next to the tree's file. Now a file named by an absolute path, a URL
  or a name with `..` is read too, when it is in a directory, or under a URL
  prefix, that the caller allows. Paths are checked with their `..` and
  symbolic links resolved; URLs with their `..` resolved, and with no byte a
  server may read as another path. A URL opens as `open_url` opens one. The
  error for any other name now names the option. The files of friend trees
  that `Tree::references` opens are allowed the same way.
- **`Tree::references(entry)`** collects the objects that the references
  of one entry of a tree can name: the tree's table of references
  (`TBranchRef`, made by `TTree::BranchRef`) names the branches that hold
  them, sub-branches of split objects included, and each is read at that
  entry, as whole objects. A reference to an object of another entry finds
  none, where ROOT may give an object still in memory. Each call reads the
  baskets that hold the entry: a loop over all entries decompresses each
  basket once per entry it holds. A tree without a table (`Tree::has_reference_table` says whether it has
  one) is `NotFound`, an
  entry past the tree's `InvalidInput`, a damaged table `Malformed`; each
  names the tree, and those about one entry of the table name the entry.
  The tables of the tree's friends are searched too, as ROOT's
  `TBranchRef` searches them, after the tree's own: a friend in another
  file is opened next to the tree's, or where `ReadOptions::other_files`
  allows, once per tree, and stays open while the tree lives. A friend that
  cannot be opened or searched does not fail the call: its error, which
  names it and says what to do, is in `References::not_searched`.
- **`FileWriter::abort`** ends the writing without completing the file: an
  update is undone, and `abort` returns the error when it cannot be (the copy
  of a `copy_on_write` update not removed, or the file not truncated); a new
  file is left not closed. Dropping an uncommitted update still undoes it, as
  a last resort that cannot report an error. `update` and `scope` call
  `abort` when their closure fails, and so does a commit that fails before
  writing the header.
- `streamer::Decoders`, `ReadOptions::decoders` and `ObjectReader`:
  decoders of classes whose hand-written streamers write what the file's
  descriptions do not say, by class name and version range. They read such
  objects wherever their streamer wrote them: keys, members (kStreamer ones
  too), bases, items of collections, objects behind pointers, tree branches
  that hold the class whole, `RNTuple` streamer fields, sync and async. One
  declines an object by an `Unsupported` error before reading it; after,
  the error keeps the object as `Opaque` where its byte count gives its end.
  Objects a decoder read, and those holding them, cannot be written (copy
  their keys with `copy_from`, `compact` or `merge`), nor can objects built
  anew of a class a built-in decoder reads.
- Built-in decoders (`Decoders::builtin`), at the versions their sources
  document: `TCanvas`, `TChainElement`, `TTime`, `TBtree`,
  `TPointsArray3D`, `RooAbsBinning`, `RooLinkedList`, `RooRealVar`,
  `RooRefArray`, `RooWorkspace::CodeRepo`; and KM3NeT's DAQ classes, with
  and without their namespace (`JDAQPreamble`, `JDAQHit`,
  `JDAQKeyHit`/`JDAQSnapshotHit`, `JDAQTriggeredHit`, `JDAQSummaryFrame`);
  and, as the experiments' own streamers write them, which the files do not
  describe, STAR's `StIOEvent` (`St_base`, version 1), read as its
  `TObject` and `fObj`, the object it holds, and the `SmartRef` of nEXO and
  JUNO (`nEXO::SmartRef`, `JM::SmartRef`, of JUNO's `EDMUtil`, which nEXO's
  offline software shares), read as its `TObject`, `fPID` and `m_entry`.
  nEXO's event headers and navigators (scikit-hep-testdata's
  `uproot-issue475.root`, `uproot-issue475b.root`) read whole.
  `THashTable`, `TOrdCollection` and `TSortedList` read as the collections
  they stream as (`TCollection`'s and `TList`'s streamers); `TQObject` is
  read and written as the nothing its streamer writes, so pads are written.
- STAR's tables, ROOT 5's `TTable`s (`misc/table`, which ROOT 6.10
  removed), as `TTable::Streamer` writes them, at versions 3 and 4: every
  `St_<struct>` class the file does not describe, and `TGenericTable`; their
  `TTableDescriptor`s, which the tables of one class in a key share by
  reference; and `TTableMap`. A table reads as its `TDataSet`,
  `descriptor`, `fN`, `fMaxIndex`, `fSize` and `fTable`, its rows: objects
  of the row's C structure (`g2t_tpc_hit_st`), a member for each column, a
  number or an array. Columns of `unsigned short`, which `TTable::Streamer`
  does not write, are left out of the rows, said in a diagnostic. STAR's
  `StTree` and `StBranch` read as rootcint's streamers write them, which
  files do not describe. The events of scikit-hep-testdata's
  `uproot-issue-418.root` read whole.
- Collections of classes of templates with hand-written streamers
  (`vector<TMatrixTSym<double>>`), and bases of the elements of split
  collections (branches of type 41), also when a split collection is read
  whole.
- Loop members (`T* a; //[n]`) of split collections (branches of type 41),
  and of collections streamed member by member, which share one header.
- `File::open_url` and the CLI open `file://` and WebDAV URLs (`dav://`,
  `davs://`), as ROOT does. Object-store URLs, dCache's own protocol and
  ROOT's old file daemon are refused, with what to use instead.
- `File::schema_rules`: the schema rules a file holds (`#pragma read`), as
  their text. They are C++, which rhizoid does not run.
- `RNTuple::attribute_sets` and `RNTuple::attributes`: an `RNTuple`'s
  attribute sets (format 1.0.1), each an `RNTuple` of its own whose entries
  give metadata to ranges of the main one's. ROOT 6.42 writes them as
  experimental.
- `File::references` and `References`: the object a `TRef` or a `TRefArray`
  refers to, among the objects of the file's keys, or of a tree's entry
  (`References::from_values`). A referenced object's `TObject` has `fPID`,
  the index of its process ID, offset by its key's as ROOT does. References
  to other entries, which ROOT follows through a tree's `TBranchRef`, are
  not followed.
- **`std::atomic<T>`, `std::bitset<N>` and `std::unique_ptr<T>` fields
  are written to RNTuples**, record for record as ROOT 6.42 writes them
  (`tests/cross/root_ntuple_std.C`), bitsets of any `N` and null pointers
  too. In a row: `AtomicBool`, `AtomicI8` … `AtomicU64`, and the new
  `columnar::Bitset<N>` and `columnar::Owned<T>` (none or one `T`, as an
  `Option<Box<T>>`). As columns: `FieldType::Atomic` (of floats too),
  `FieldType::Bitset` and `FieldType::Owned`. Trees refuse them, saying
  which.
- `RNTupleOptions::float_precision` and `FloatPrecision`: a `float` field
  in fewer bits, in half precision, truncated or quantized, as ROOT's
  `SetHalfPrecision`, `SetTruncated` and `SetQuantized`. ROOT reads them.
- `RNTupleOptions::max_key_size`: the most bytes a key holds (ROOT's
  `MaxKeySize`, 1 GiB by default). A larger page or envelope is written in
  several keys, as ROOT writes them, and a larger cluster in several blobs:
  one of more than 1 GiB once compressed was refused.
- `Branch::path`: a branch's path from the tree, its parents' names and its
  own joined by `/`, as uproot names it (`ChannelSet/BLM1/TObject`).
  `Tree::find_branch`, `column` and `read` take a path too.
- Objects referred to more than once: `Value::Ref` and `ObjectRef`;
  `ObjectIndex` (`get`, `resolve`, `follow`, `items`, `expand`, …);
  `DynObject::{id, set_id, with_id, index, expanded, with_canonical_ids}`;
  `Value::{index, expanded, as_object_ref, with_canonical_ids}`; `From<ObjectRef>`
  for `Value`.
- Example programs `decoder` (a decoder of your own, and the built-in
  ones) and `geometry` (a `TGeoManager`'s volumes and nodes, through
  references), and the cookbook pages "Read a geometry" and "Read a class
  the file does not describe".
- **`dcap://` files**, dCache's own protocol, with the new `dcap` feature
  (off by default; on Unix, rustix for the user's ids): `io::DcapSource`
  and `DcapOptions`,
  and `File::open_url`. Written in Rust from the protocol, without
  authentication: the door is asked to open the file, the pool it names is
  read with `IOCMD_SEEK_READ` and `IOCMD_READV`, every answer checked and
  bounded, transient failures retried on a new session. A vector read
  that the pool ends early (dCache sends its last answer where bytes were
  due) is read again one range at a time and reported with the pool's or
  door's words, not after a timeout; a missing file (dCache's code 2, no
  errno) is `NotFound`. Tested against a test server written from the
  protocol, and in a CI job, `dcache`, against dCache 12.1.1.
  `ssldcap://`, `krbdcap://`, `telnetdcap://`, `dcaps://` and
  `dcache://` are refused, each saying what to use instead: Kerberos needs
  a GSSAPI client, of which there is no maintained one in pure Rust, and
  dCache has no door for `ssldcap://`. The client says who it is as
  libdcap does: its process id and, on Unix, the user's and group's ids
  (`-uid`, `-gid`), which a door uses as the owner of what is written. The
  command line reads `dcap://` too.
- **Project:** the nightly follows the references of the corpus's trees.
  `examples/measure.rs` calls `Tree::references` on the first
  `MEASURE_REF_ENTRIES` entries (100 by default) of every tree with a table
  of references, as an item of kind `references`: refused if an entry or a
  friend's table fails, saying the first and how many. A friend tree that
  could not be reached (`References::not_searched`, its file or tree not
  there or its place not allowed) is the new status `noted`, listed apart
  in the summary, not a failure.
- **`ObjectReader::pid_offset`**: the key's process-ID offset, which a
  decoder that reads a process-ID index adds, as `TRef::Streamer` does.
- **Project:** the ROOT tests pass with an arm64 ROOT. A ROOT built to
  fuse a multiply and an add (arm64 builds: `fmadd` in
  `TAxis::GetBinLowEdge`) computes uniform bin edges that differ in the
  last bits from those of a build that rounds twice (x86-64 ones without
  FMA): 2.2e-16 where the other gives 0. `tests/cross/root_dump.C` now
  prints what an axis stores (`binning`: `fNbins`, `fXmin`, `fXmax`,
  `fXbins`), compared exactly; edges computed by a live ROOT are compared
  within 4 ε of the axis's largest edge, and those of the fixture exactly.
- **Project:** test runs do not share ACLiC's build folder. Each test that
  compiles a macro has a folder of its own, removed when it ends, and so
  has each run of `tools/root-user.sh`. It was `/tmp/rhizoid-aclic` for
  all, and runs from two checkouts at once broke each other's builds.
- **Project:** a weekly CI job, `xrootd-gsi`, logs in by GSI to Homebrew's
  newest XRootD on macOS at each `sec.level`, with a delegated proxy and
  with a certificate and key (`tests/data/gsi/xrootd-6.2.1/signed.sh`,
  which now takes XRootD 6.2.1 or newer and fails if the test did not
  run).
### Changed

- **The refusals of a base written as members, and the reverse, say how
  ROOT reads such files right**: with the dictionary of the layout with the
  base (with that of the other, ROOT loses the base's members).
- The docs say what ROOT 6.42 misreads without a class's dictionary: an
  older version whose members lie elsewhere in the newest (a member or a
  base added, removed or changed before them), ROOT's own files included,
  as `TStreamerInfo::BuildOld` reads it at the places of its own layout.
  rhizoid writes those as ROOT does; with either version's dictionary ROOT
  reads them right.
- **Rust 1.92 is needed** (1.89 before), for structured-zstd.
- **A commit that fails says how far it went.** Its error ends with what
  the file then holds: not committed (it reads as it was), not known (it
  reads as it was or as updated, whole either way), or committed. An abort
  that cannot give the file its size back says the file still reads as it
  was.
- **Writers close their sink.** The new `WriteAt::close` (default: nothing)
  is called once, last, by `finish`: `XrootdSink` sends `kXR_close` there
  and reports its error, which its `Drop` could not.
- `Field::field_type` says `Bitset<N>`, `AtomicI32` (`FieldType::Atomic`)
  and `Owned<T>` (`FieldType::Owned`) for `std::bitset<N>`,
  `std::atomic<T>` and `std::unique_ptr<T>` fields, where it said
  `[bool; N]`, `T` and `Vec<T>`. They still read as `[bool; N]`, their
  number and `Jagged<T>`.
- `#[derive(Root)]` refuses a type that holds itself (`Owned<Self>`,
  `Vec<Self>`) at compile time, saying its fields would nest without end.
  Types that hold one another in a cycle (`A` a `Vec<B>`, `B` an
  `Owned<A>`) are a compile error too, the compiler's own (E0275,
  "overflow evaluating the requirement `A: Element`"), at each field on the
  way round; raising the recursion limit it suggests does not help.

- **A file a tree keeps baskets in must stay where it is named.** A name
  next to the tree's file that is a symbolic link out of the tree's
  directory is refused, unless `ReadOptions::other_files` allows where it
  leads; so is a file that is not a regular file (a pipe, a device). Next to
  a tree read by URL, a name with a `%`, `;`, `#`, `\`, `?` or a control
  character is refused; its spaces and non-ASCII characters are sent
  escaped. A tree's file opened by a
  relative path finds them from where it was when it was opened.

- Objects of the classes the built-in decoders read (`TChain`'s elements,
  RooFit's, `TCanvas`, `TTime`, …), read with `get_dyn`, are no longer
  written back with `put`: copy their keys with `copy_from`, `compact` or
  `merge`. Trees holding such objects are merged and have branches added
  as before.

### Performance

- Objects decoded without a Rust model take less memory: those of a class
  share its name and their members' names, and objects read member by
  member have room for just their parts. A member-wise
  `vector<AnalysisTree::Particle>` peaks at about a third of the memory it
  took.
- Compressed `RNTuple` columns of numbers read in about 80 % of the time
  they took: a zlib page is inflated in one call, without zlib's Adler-32
  when the page's own checksum vouches for it, and 8-byte columns are put
  together from two halves of four.
- With the `rayon` feature, compressed baskets and `RNTuple` pages are
  decompressed and decoded on rayon's pool, a few per thread at a time, and
  baskets are compressed so when written: jagged tree columns read in a
  third of the time with zlib (three quarters with LZ4), `RNTuple` columns
  in about half, and trees written with zlib in under half. Baskets stored
  uncompressed are read and written as before.

### Fixes

Reading:

- `rhizoid-object-store`'s `from_url` passes over environment variables
  whose name or value is not Unicode, where it stopped the program.
- Of two keys of one name and cycle, `get` reads the first in the key
  list, as ROOT does; it read the last. A name without a cycle is still
  its highest cycle, wherever it is in the list.
- **A class described with two layouts at one version is read with the
  layout each object was written with.** Files written by two builds of a
  class without a `ClassDef` (merged, or updated) describe both at version
  1; objects were read with the first description or the last, so those of
  the other layout read wrongly, without an error. Now an object is read
  with the layout of the checksum it says: an object of a class without a
  `ClassDef` writes its own after a version 0, and a branch says its
  class's (`fCheckSum`), in keys, members, collections and trees, as ROOT
  reads it with the dictionary of its layout (ROOT 6.42 reads the second
  layout wrongly without one). A checksum that no description has is read
  with the description of the version, with a diagnostic. Such an object
  written back keeps its layout and says its checksum at version 1 or less,
  as ROOT writes it; objects of both layouts go to one file when each says
  its own, else are refused ("write them to separate files").
- A pointed-to object whose byte count ended inside its own class tag, in
  a damaged file, overflowed a subtraction and panicked once the object
  could not be decoded (found by fuzzing). Such a tag is `Malformed`,
  naming the class and where its byte count ends; a buffer position past
  32 bits is `LimitExceeded`.
- A damaged tree whose list of branches refers to a branch that contains
  it overflowed the stack and aborted the process. Each branch is built
  once, at most 64 deep: such a list is `Malformed`, naming the branch,
  and a deeper branch `LimitExceeded`. Past 64 KiB of a thread's stack,
  branches are built on a thread of their own.
- An error in a branch inside other branches said "in column" once for
  each of them, the innermost first. It names the column once, by its path
  (``in column `events/b` ``).
- Of branches of one name (the `TObject`, `fUniqueID` and `fBits` of each
  split object in a branch named without a trailing dot, ATLAS metadata's
  `m_folderName`), only the first read. Each now reads: the first by its
  name, each other by its path, as uproot names it
  (`ChannelSet/BLM1/TObject`), or, of siblings of one name, by its class
  (`hits.BitsHit::fBits`). A name reads the first branch uproot finds by
  it. An array's counts, and a counted leaf's, are the branches ROOT refers
  to (`fBranchCount2`, a `TBranch` leaf's `fLeafCount`), or the nearest of
  their name, not the first.
- Geometries (`TGeoManager`) were refused as nested more than 64 deep, or,
  deeper, as expanding too far: each pointer to a volume read before was a
  copy of it, nodes and all. They read, at the size of their bytes
  (nEXO's in 9 MB, EDepSim's 8.5 MB object in 160 MB), as ROOT reads them.
  Objects nest up to 256 deep (64 on `wasm32`): past 64 KiB of a
  thread's stack, decoding, encoding and copying go on on a thread of
  their own.
- What an object decoded to kept a copy of every object behind a pointer,
  each counted in the budget again at every level it was in.
- The decoder of an `RNTuple` streamer field kept the objects of one element
  for the next: a tag of one could name an object of another.
- A null array counted by a member that is not 0 (a `TGeoMixture`'s
  `fNatoms`) read as empty, and could not be written back. It is
  `Value::Null`, written as the null pointer it was.
- A tree entry's tags were read as counted from the entry's place in its
  basket, also where ROOT moved it (`fDisplacement`). They count from
  where it was written.
- Arrays counted by a member of pointers (`T** fX //[fN]`, as
  `TPie::fPieSlices`) and of strings (`TString* fX //[fN]`, as ROOT 5's
  `TFormula::fNames`) were read as objects in place. They read, and are
  written, as ROOT streams them: `TPie` and ROOT 5's `TF1` read. A pointer
  back to the key's own object (a slice's `fPie`), read as null, is a
  reference to it (`Value::Ref`); null, said so, where a decoder of a
  hand-written streamer reads the key's object as another value.
- The object of a key of a class the file does not describe (`MGTRun`,
  `CalibrationCoefficient`, …), or of a hand-written streamer
  rhizoid has no decoder for, was refused. Read as a `Value`, it is kept as
  its bytes (`Value::Opaque`), with a diagnostic, as a member of one is;
  `get_dyn` and typed models still refuse it, saying why.
- A recovered file (unclosed, or truncated) listed its `StreamerInfo`
  record as a key and left its class descriptions unread. As ROOT does, it
  takes them from the last such record, which is no longer a key.
- Files written by Geant4's g4tools were refused: their `StreamerInfo`
  list, a `TList` of version 4, has an option after each entry, and their
  trees, of ROOT 3's layout, count in doubles. They read.
- The split `fBits` of an object a `TRef` refers to, which ROOT follows
  with the object's process ID, was refused (`24 bytes for 4 values`). It
  reads, in split objects as it did in split collections.
- Such an object written again split kept `kIsReferenced` in its `fBits`
  without the process ID it announces: rhizoid and ROOT misread it. The
  bit is cleared.
- A fixed array of collections of a class in an object
  (`std::vector<Hit> fX[2]`), which ROOT streams member by member, was
  read as streamed object by object and refused. It reads.
- A fixed array of objects in the elements of a split `TClonesArray`
  (Delphes's `Jet.TrimmedP4[5]`, `TLorentzVector[5]`; `TNamed fX[2]`) was
  refused. It reads, a list of arrays per entry.
- `ROOT::VecOps::RVec<T>` branches and members, and vectors with an
  allocator of their own (`vector<float,ROOT::Detail::VecOps::RAdoptAllocator<float>>`),
  were kept undecoded. They read as `vector<T>`.
- `TRefArray` and `TExMap` objects were kept undecoded or refused. They
  read. A `TRef` to an object of a UUID read its UUID as a number.
- An `RNTuple` that ROOT 6.42 merged from parts whose collections' items
  took other column representations (feature flag 0, format 1.1) was
  refused. It reads.
- An `RNTuple` page or envelope larger than a key, which ROOT writes in
  several keys, was refused, or, a page without a checksum, read wrong. It
  reads.
- A branch of no entries of a type rhizoid cannot read (KM3NeT's
  `JDAQSuperFrame.buffer`), or an object of such branches, was refused.
  `Tree::read` gives it as empty: there is nothing to decode.
- A branch that holds none of its tree's entries (switched off when the tree
  was copied, or added after it was filled) made a split object or
  collection that has it as a member fail to read. Such members are left out
  of the objects, with a diagnostic, as ROOT reads nothing into them. The
  tree's columns (`readable_branches`, readers) leave such branches out;
  read alone, one gives no entries, and a selection of entries says why it
  is refused. Merging such a tree is refused.
- A tree filled in memory, then saved, has all its baskets in the tree
  object, none on disk: its branches were refused. They read. So do those
  with a basket of no entries among the others (its key alone), and those
  whose tree object holds baskets that do not decode besides those on disk
  that hold every entry.
- A file over HTTP from a server that refuses a request for several byte
  ranges with `501` (raw.githubusercontent.com), `416` or `400` failed
  after retries. The source reads one range at a time from it, as from a
  server that answers `200`. Once refused, the rest of a read went on in
  multi-range requests, each answered with the whole file by a server that
  answers `200`; they go as single ranges. A `501` to one range is no
  longer retried.
- A typed model's field whose member is in a base class read as zero or
  empty: a field the class lacks but a base has (`fName`, `fBits`…) now
  reads the base's value. It is looked for in the class, then in each base
  in turn, its own members before its bases, as `DynObject::get` and
  uproot do: in an object, and in the columns of a split branch or of an
  `RNTuple`. A field of a type the base's member does not convert to now
  fails, as one of the class's own members does, the message naming the
  base. Written, such a field is still a member of the struct's own class.
  A `base` field also finds its class below other bases (`TNamed` in a
  `TGeoNodeMatrix`); in columns, by its class first, then by its place.

Writing:

- **The description of a class with a base says the base's checksum**, as
  ROOT's does: the base's element (`TStreamerBase`) held 0 where ROOT
  stores the checksum of the base's layout (`fBaseCheckSum`, in
  `fMaxIndex[1]`), for classes derived with `#[root(base)]` (a user base,
  `TObject` or `TNamed`). ROOT finds the layout of a base without a
  `ClassDef` by it, and compares it between descriptions. ROOT 6.42's
  descriptions and ours are now the same element by element
  (`tests/cross/root_base_checksums.C`).
- **Records with `std::atomic`, `std::bitset`, `std::optional`,
  `std::unique_ptr` or `std::variant` members name their class's version
  and checksum in RNTuples**, as records of other classes did: such a field
  had version 0 and no checksum, and the file no description of the class.
  So do records with collections, arrays, pairs and tuples of these, and
  optional values and pointers of them (`Vec<Owned<T>>`, `[AtomicI32; 3]`,
  `Option<Owned<T>>`, `Owned<E>` of an enum). Both are now those ROOT 6.42
  makes from the class's dictionary (`tests/cross/root_record_members.C`,
  `root_record_checksums.C`): a collection of `std::unique_ptr`s is stored
  as one of pointers (`vector<Inner*>`) and hashed by its type. ROOT reads
  them with it as its own, without a warning. ROOT 6.42 itself refuses a
  field of a class with a `std::optional` member, and aborts on one with a
  map of `std::unique_ptr`s. What ROOT makes no dictionary for still has no
  class version: a collection of `std::atomic`s (one behind a pointer or in
  an optional value has one), or of items holding a
  `std::unique_ptr` other than as the item itself
  (`Vec<Option<Owned<T>>>`), and an array holding a `std::unique_ptr`;
  nor does an array of arrays of these.
- **Objects read from a tree are written back with their file's
  descriptions**, as objects read from keys are: `put` of one, of a class
  the file describes once, failed with "no description of class Track is
  known, so it cannot be written". Whole, split, in collections
  (`TBranchSTL` too) and in other objects, written back, they read in ROOT
  6.42, with their classes' dictionary, as in the tree
  (`tests/cross/root_layouts.C`).
- **Records with `std::atomic`, `std::bitset`, `std::optional` or
  `std::unique_ptr` members name their class's version and checksum in
  RNTuples**, as records of other classes did: such a field had version 0
  and no checksum, and the file no description of the class. Both are now
  those ROOT 6.42 makes from the class's dictionary
  (`tests/cross/root_record_members.C`), and ROOT reads them with it as its
  own, without a warning. ROOT 6.42 itself refuses a field of a class with
  a `std::optional` member. Collections of these members
  (`std::vector<std::unique_ptr<T>>`) still have no class version.
- **ROOT reads the newest cycle of a name in files rhizoid writes.** A
  directory listed its keys oldest first, and ROOT's `Get("h")` takes the
  first key of the name in the list: after two `put`s of one name, or an
  update adding a cycle, ROOT read `h;1` and ROOT's `ls` showed it as the
  current cycle. Keys are now listed as ROOT keeps them, a name's cycles
  together and the newest first, in new files, updates (of ROOT's files
  too), subdirectories, `compact` and `merge`. `keys()` gives them in that
  order.
- A typed object whose own member has the name of a member of its base
  (`fId` in a class and in its base) was written with the base's member
  set to the class's value, and the class's own missing. Each is written
  where it is.
- Entries of whole objects in a tree were written with one map of
  classes for all, and their tags counted from the entry, not from the
  basket's key: a class or an object named twice was named wrong. Each
  entry has its own map, and its tags count as ROOT reads them.
- Two equal leaves of a tree read from a file (a leaf `v` in each of two
  branches) were written as one object, the second a reference to the
  first. Each is written once, itself.
- Extending an `RNTuple` with attribute sets dropped them, and an update
  could write over their blobs. An update keeps them, and refuses to extend
  it.
- An update kept only the first key of an `RNTuple` blob in several, and
  could write over the others. It keeps them all. `compact` and `merge`
  copied such a blob as if it were one key; they refuse it, as `merge` does
  `RNTuple`s of other largest keys.

## 1.6.0 — 2026-12-03

More of what experiments wrote reads, and an `RNTuple` writes in about two
thirds of the time. Every branch of the fourteen CERN Open Data files the
nightly surveys reads, from CMS RAW and AOD of 2010 to ATLAS PHYSLITE; most
of what was found refused is in Fixes. Errors say which file, column and
member they are of, and some are of other kinds (see Changed).

### Added

- `File::diagnostics_full`: whether a file holds as many diagnostics as it
  keeps, past which what is tolerated is not recorded.
- `remove` takes a path, as `put` does.
- A `Vec<T>` in a row reads a `TClonesArray` that is not split, of objects of
  `T`'s class.
- Branches of unsplit objects of ROOT's classes (`TBranchObject`),
  `TClonesArray` and `TProcessID` are read.
- `Context::File`, `Context::Column` and `Context::Member`: the file, the column
  and the member an error is of.
- `Branch::unique_name`: the name a branch reads by. When a split item has a
  member named as one of its `TObject`'s (`fBits`), ROOT writes two branches
  `hits.fBits`: that name reads the first, as in ROOT, and
  `hits.BitsHit::fBits` the member. A diagnostic says so.

### Changed

- A class has one layout a version in a file. Writing another one (a struct
  whose members changed, or another struct of the same name) was accepted, in
  one file, object or row, and what was in one of them read as something else.
  It is `Unsupported`: give a class that changed another `version`, and another
  class another `class` name in `#[root(…)]`. So are two versions of a class in
  one tree, and a struct with other members than ROOT wrote a class with. An
  `RNTuple` describes its fields itself, and may have them.
- A name is taken from when its writer is opened to when it is finished, or
  for good if the writer is dropped: `put`, `mkdir`, `remove` and another
  writer are refused. Removing a tree or an `RNTuple` that a writer was
  extending destroyed it, and a second writer of a tree lost the entries of
  one of them.
- Kinds of errors. A member or a `Value` of another type than asked for is
  `TypeMismatch` (it was `Malformed`), a compression setting that is none is
  `InvalidInput` (it was `Unsupported`), what is too large for the format is
  `LimitExceeded` (it was also `Malformed`, `InvalidInput` or `Unsupported`),
  and a path through what is not a directory is `ClassMismatch` when read, as
  when written (it was `NotFound`).
- A `put` of a struct that cannot be a class says why.
- An error in a column is of the key of its tree or `RNTuple` and of the
  column (`object_path` gave `"tree:column"`), and one in a member keeps its
  cause: the member is in its context, not in a message made of the other
  one's. One in a file of a chain or of a merge is of that `Context::File`
  (`object_path` gave the file).
- A name, a class and an alias in `#[root(…)]` are not empty.

### Performance

- An `RNTuple` takes 50 to 70 % of the time it did to write, depending on the
  processor and the codec: the byte planes of its pages are made with vector
  instructions.
- Lists in an `RNTuple` take about 80 % of the time they did to read: their
  offsets are checked a page at a time.
- Batches of an `RNTuple` that end inside pages take about a tenth of the time:
  a reader keeps the page a batch ends in. They read less of the source.
- `put` into a directory of many keys takes constant time, for a new name.
- Uncompressed baskets are read where they are: 10 to 60 % less time. Lists in a
  tree, and integers in an `RNTuple`, take less too.
- Nested lists in a tree take 40 % less time to write, histograms 15 % to `put`,
  and `get_dyn` a third less.
- Most lists of numbers in a tree take about 10 % less time to read: their
  offsets, in order, are not checked one by one again.
- A column of numbers read as values (`Value`, as the CLI and objects read)
  takes less than half the time.

### Fixes

Writing:

- What was written into a directory after it was removed, in the same session,
  was lost. A path makes the directory again; a writer of it from before is
  refused.
- A writer of which a cluster could not be written (an I/O error that `fill`
  returned) could still be finished, without it. It is an error.
- A failed `remove`, or a `mkdir` of a directory that is there, kept the
  directory from being removed by the same update.
- `IfExists::AddBranches` wrote a new tree, or `RNTuple`, if there was none of
  the name. It is `NotFound` for a tree, and always `Unsupported` for an
  `RNTuple`.
- Removing an older cycle of a tree, or an `RNTuple`, extended or given
  branches in the same update freed the baskets they share.
- Objects of classes a file of uproot does not describe could not be added to
  it.
- `put` refuses a name that a directory has: the object hid the directory.
- Extending or merging a tree that lists clusters past its entries overflowed.
- An update that adds class descriptions to a list that is damaged is refused.
  It could lose them all.
- A file that was not closed is `Unsupported` to `update`, as documented, and
  to `compact`, `merge` and `copy_from`.

Reading:

- An object of no members at a version a file does not describe (CMS's
  `edm::RefCore::CheckTransientOnWrite`, in files of 2010), whole or split, was
  refused. It reads as empty.
- A member that names a `ROOT::Math` vector without its default coordinate
  system, or a class without the spaces before its `>`s, did not find its
  class's description (CMS AOD of 2010).
- A split `TClonesArray` read whole failed when it has a `std::bitset`
  member, of which ROOT 6.08 writes no byte. The items leave it out, and
  `File::diagnostics` says so.
- `rhizoid scan` says how many values an array has past the 8 it shows, as
  it does for a list.
- A tree saved while some of its baskets were still in memory (`AutoSave`,
  `WriteTObject`), with others on disk, did not read.
- An entry of as many bytes as its basket has offsets read as empty, in a
  basket held by the tree's object.
- In a tree with `kGenerateOffsetMap`, strings and arrays behind pointers did
  not read.
- A column of pointers to an abstract class did not read if one was null.
- Opening a tree whose object holds baskets or an index no longer reports a
  diagnostic.
- A collection of a class the file does not describe was refused, or kept
  undecoded, even with no items (CMS MiniAOD: `vector<reco::PFCandidate>` in a
  `pat::Jet`).
- A pointer to a class of a template (`BaseHolder<reco::Track>*`) was read as
  a collection.
- Enums in collections, or as the keys of maps
  (`vector<trigger::TriggerObjectType>`), were refused. They read as numbers.
- A split object was refused where its class has members that I/O rules add
  (CMSSW's L1T `BXVector`s); its member branches read.
- A whole object of a class of a template (a `pair`, LHCb's `KeyedContainer`)
  did not read: it was read as if it had a header.
- A whole `pair` did not read at a version its description does not have.
- A fixed array of pointers in an object (`TGeoHMatrix* fPHOSMatrix[5]`, in
  ALICE's `AliESDRun`) was read as one pointer, and what followed it from the
  wrong place (a diagnostic of a byte count). Each pointer is read.
- Empty maps of a type with a long name took as long to read as their names
  are long, each: a crafted object of many of them, seconds. They are read
  without it, and naming the items of collections streamed member by member
  is counted against the read limits.
- A member of the branch of a class of a `TBranchSTL`, read as `Value`, was
  refused for the entries before the class's first object (`entries … are in
  no basket`). They are empty, as when the member is read alone.

Messages:

- They say why a tree cannot be extended, which of several files failed, and
  the path of a file that is locked or is not a ROOT file; where an error
  happened is in parentheses. The compiler says what a column can be read as.

## 1.5.0 — 2026-12-01

One way to do each thing: one derive, one trait for what a field can be, one
model of nested data. The API breaks where there were several; the crates
stay on 1.x, as nothing is on crates.io yet.

### Breaking

- **One derive:** `#[derive(Root)]`, with `#[root(…)]` attributes, replaces
  `RootObject`, `Row` and `Variant` (and `#[row(…)]`, `#[variant(…)]`). A
  struct that derives it is a class and a row; an enum, a `std::variant`.
- **One trait:** `Element` is what a field can be, in place of `RootType`,
  `RowField`, `Alternative` and their helpers; `Row` and `Root` are built on
  it. `Root::streamer_info` gives a `Result`: a class may have members no
  description has a place for.
- **Nested columns:** `Column` has `List`, `Array`, `Struct` and `Union`.
  Nested fields of an `RNTuple`, and collections of collections or strings in
  a tree, read untyped as these, where they were `Objects`. Asking for
  `Value` gives what it did.
- **Strings:** `Column::Strings` holds `columnar::Strings`, packed in one
  buffer, in place of a `Vec<String>`.
- **Columns typed at run time:** `tree_columns` and `rntuple_columns` take
  `columnar::FieldType`s, in place of `Interpretation`s.
- **Arrow:** `rhizoid-arrow` is removed. It was never published; v1.4.1 is the
  last tag with it.
- **Counters:** the field a `#[root(count = n)]` names is written as the
  length of what it counts, whatever it holds.
- **Chains:** `Chain` opens its files as they are reached, so what needs the
  number of entries may fail: `num_entries()` is a `Result`, in place of
  `len` and `is_empty`; `num_parts` and `part` replace `trees`. A batch holds
  entries of one file. Its readers are `ChainReader` and `ChainRows`.
- **Rows of tuples:** `rows_of::<(i32, f32)>(["run", "met"])` has no `N`, and
  a wrong number of names does not compile.
- **Trees that are there:** in an update, `tree` and `rntuple` refuse a name
  that is taken (`AlreadyExists`), where they extended what had it. Say
  `TreeOptions::if_exists(IfExists::Extend)`, or the same of
  `RNTupleOptions`.
- **Paths:** the names `put`, `tree` and `rntuple` take may be paths
  (`put("a/b/h", …)`), whose directories are made.
- **Rows by value:** `fill` and `extend` take rows or references to them.
- **One word for a column:** `column::<T>(name)` reads one of a tree, an
  `RNTuple`, a chain and their async handles, in place of `branch` and
  `field`, and gives a `read::ColumnReader` in place of five types.
  `TreeOptions::column_names` and `RNTupleOptions::column_names` replace
  `branch_names` and `field_names`.
- **One place for a name:** what reads is in `read` (`EntrySelection`,
  `Projection`, `BatchSize`, `Reader`, …), columns and their types in
  `columnar` (`Batch`, `Scalar` and `Scalars` too); `Chain`, `RNTupleChain`,
  `IfExists` and `ColumnWriter` are at the root. The aliases `TreeReader`,
  `RNTupleReader`, `TreeRows`, `TreeStream`, … are gone.
- **`Scalars`** is the vector of one basic type, which was `Array`: `Array`
  is a kind of column, of type and of value.
- **Types of branches and fields:** `field_type()` gives a `FieldType`, to any
  depth, in place of `interpretation()` and `Interpretation`.

### Added

- **`prelude`:** the names most programs use, in one `use`.
- **Columns in one line:** `f.put_tree("Events", [("x", x.into()), …])` and
  `put_rntuple`, `Column` from a `Vec` of anything a field can be, and
  `FieldType::of::<Vec<f32>>()`.
- **More in trees:** collections of classes with strings, collections and
  objects in them, split as ROOT splits them; `std::map`, pairs and tuples,
  and vectors of these, split; vectors of arrays (`x[n][2]/F`); sets, and
  nested collections of anything, whole. A class may have members that are
  maps, sets and pairs.
- **Branches added** to a tree that is there, ours or ROOT's:
  `IfExists::AddBranches`.
- **Compression** of a tree, an `RNTuple` or a branch of its own.
- **Merging and copying** without decompressing: `rhizoid_io::merge`,
  `MergeOptions` and `rhizoid merge` make one tree and one `RNTuple` of those
  of several files; `copy_from` copies an object, a tree, an `RNTuple` or a
  directory from another file.
- **Any histogram:** `get::<Box<dyn Histogram>>`; and `Hist1<f64>` reads a
  `TH1F`, as any histogram does one whose values all fit its cells.
  `Histogram` has the name, the title and the class.
- **Rows in parallel:** `par_rows` and `par_rows_of`. **Columns by name and
  type:** `reader().retain(|name, ty| …)`.
- **Arrays of objects** counted by a member (`TH2Poly`, `TSpline3`) are read
  and written.
- **Bin labels** can be set: `Axis::set_label`, `Axis::categories`.
- **More of what ROOT writes is read:** collections of classes streamed
  member by member (its default for a `std::vector` of objects that is not
  split), of pairs and in members; strings in the items of split
  collections and of maps; `std::list`, `deque` and `set` of numbers as
  arrays; and STL collections under a key: `file.get::<Vec<f32>>("v")`, or
  `Value` for anything. Collections of pairs are written as ROOT does.
- **Tolerant rows:** `#[root(default)]` for a field that what is read may
  lack, and `alias` in rows; `Option` of what every entry has; narrower
  numbers read as wider ones, whose values all fit, in branches, fields and
  rows.
- **Choosing columns:** `*` and `?` in a projection's names;
  `read_columns::<(f32, Jagged<f32>)>`; `Batch::take`, without a copy;
  `Reader::columns`.
- **Chains** of `RNTuple`s (`RNTupleChain`), of files found by a pattern
  (`Chain::glob`) and from any source (`Chain::from_fn`); a field with
  `default` may be in some of the files only.
- **Async:** rows as a `Stream`, and `read_columns`.
- **`RNTuple` paths** reach any field inside collections, however deep.
- **Messages:** the closest name, or those there are, for one that is not;
  the path of a file that cannot be opened, created or updated; what a
  batch's column holds. `Display` for trees, `RNTuple`s, branches and fields.
  `split_target` for `FILE:path`.
- Run-time columns of nested types: lists of anything, records, optional
  values, maps, sets, tuples and variants.
- In an `RNTuple`, a `String` member of a class is a `std::string` and a
  counted array a `std::vector`, where the class was refused.
- `Column::get`: an entry as a `Value`, whatever the column.
- Rows of up to sixteen fields nest as tuples; row types nest in others.

### Performance

Against 1.4.1, on one machine: an `RNTuple` of floats is read in 41 % of the
time, and of jagged arrays in 55 %, as the byte planes of a page are put
together with vector instructions; the benchmark's rows are written to an
`RNTuple` in 69 to 73 % of the time and to a tree in 76 to 93 %.
Uncompressed: rows of objects are written to a tree 40 times as fast and to
an `RNTuple` 15 times, and read 20 and 13 times as fast; rows with optional
values, maps and variants, 9 and 6 times; rows of numbers are 1.4 times as
fast to write. Strings are 20 % slower to write to a tree.

### Fixes

- A `std::vector` member of the objects of a split collection read as empty
  in rows. It reads as it was written.
- An object in the objects of a split collection (`items.part.x`) read as
  its default. It reads as it was written.
- A C string branch of ROOT's (`c/C`) with an empty string in it, or a leaf
  list with one at its end, was an error.
- Entries of a branch that are in no basket, as when it was made after its
  tree was filled, were left out of what was read. They are an error. Neither
  `merge` nor an extension takes a tree with such a branch, which they
  corrupted.
- A crafted tree could claim so many clusters that opening it took all the
  memory.
- An update of a file whose root record is not where the header says, or with
  records past its end, could lose objects. It is refused.
- `merge` and `compact` write a new file and rename it: on an error, the one
  that was there is as it was. They emptied their source when their target
  was a hard link to it.
- Creating a file that another writer holds is refused, as updating it was.
- A `double` member too large for the `f32` it is read as is an error, not
  infinity.
- `Chain::glob` skips directories that its pattern matches and that do not
  have the path after it.

## 1.4.1 — 2026-11-30

### Added

- **Sets, pairs and tuples in `RNTuple` rows:** `BTreeSet` and `HashSet`
  (`std::set`, `std::unordered_set`), and tuples of two to six (`std::pair`,
  `std::tuple`), as row fields, in collections, maps and variants. ROOT
  reads them.
- **Collections of strings in trees:** a row field `Vec<String>` is a
  branch of `std::vector<std::string>`, and `Vec<Vec<String>>` one of
  vectors of them, kept whole as ROOT writes them, read back as rows and
  extended in updates. ROOT reads them; the second needs its dictionary.
- **Tests:** a fuzz target (`write_nested`) for rows of nested types,
  read back whole and from any entry.

### Fixes

- **Writing over XRootD with TLS failed on large writes:** a request
  larger than what the TLS session buffers (a write of a few megabytes,
  so any file of some size sent to a `roots://` server) ended in "failed
  to write whole buffer". It is now encrypted and sent in turns. Found by
  writing to a real server with TLS; the test server's writes had been
  small.

## 1.4.0 — 2026-11-30

### Added

- **Writing over XRootD:** `io::XrootdSink` writes a new file to a
  `root://` or `roots://` server as it is produced (`kXR_open` of a new
  file, `kXR_write`, `kXR_sync`, `kXR_close`), following the redirect of
  a manager, with the logins of the source.
- **Writing over HTTP(S) and WebDAV:** `io::HttpSink` sends a new file
  with one `PUT` when it is finished, with the retries of `HttpOptions`.
- **More nested types in `RNTuple` rows:** `Option<T>` (`std::optional`),
  `BTreeMap` and `HashMap` (`std::map`, `std::unordered_map`),
  `Vec<String>`, `Vec<[T; N]>`, and `Vec` of options, maps and `Variant`
  enums, with numbers, strings, `RootObject` types, enums and these same
  types inside, to any depth. They are written as the fields ROOT makes
  for the C++ types, read back as the rows written, and read by ROOT.
  Classes, variants and these types now go through one writer, which
  walks each entry once.
- **Zstandard as small as ROOT's** (feature `zstd-c`): the C library
  writes the frames, at the levels ROOT asks it for. On a tree of 600 000
  entries, level 5 gives 3.7 MB where the pure-Rust encoder gives 4.9 MB.
  It is the only feature with a C dependency, and it is off by default.
- **Grid authorities for XRootD over TLS:** `TlsConfig::from_pem`,
  `from_pem_file` and `from_ca_dir` trust a bundle or a directory of
  certificates, and `TlsConfig::from_env`, now the default for `roots://`,
  trusts what `X509_CERT_FILE` or `X509_CERT_DIR` names when one is set,
  as XRootD's own client does.

### Fixes

- **Collections of fixed arrays read wrong past the first cluster:** in an
  `RNTuple`, the items of a `std::vector<std::array<T, N>>` (and of an
  optional array, and an array among a variant's alternatives) were found
  from the wrong place in every cluster after the first, because the
  place was counted in numbers where the offsets count arrays. Entries
  then read other entries' arrays. Found by writing them.

## 1.3.0 — 2026-11-30

### The API, revised

Breaking changes, in a 1.x release: nothing is on crates.io yet. Each
replaces several ways of doing one thing by one, named as the standard
library names it.

- **One writer, `FileWriter`,** replaces `WritableFile` and `FileScope`.
  Its methods take `&self`, so trees and `RNTuple`s are filled side by side
  without a closure; `mkdir` gives a `DirWriter` as it did in `create`.
  `DirId` and `put_in` are gone, and `close()` is `finish()`, as for a
  tree. `create(path, |f| …)` and `update(path, |f| …)` are unchanged, and
  `FileWriter::scope` is what they do, for a file opened with options.

  | Before | Now |
  |---|---|
  | `WritableFile::create(p)` … `f.close()` | `FileWriter::create(p)` … `f.finish()` |
  | `let d = f.mkdir("a")?; f.put_in(d, "n", &o)` | `f.mkdir("a")?.put("n", &o)` |
  | `create_with(p, options, body)` | `options.create(p)?.scope(body)` |
  | `update_with(p, options, body)` | `options.update(p)?.scope(body)` |
  | `WritableFile::to_sink(sink, name, options)` | `options.to_sink(sink, name)` |
  | `WritableFile::update_in(source, sink, options)` | `options.update_in(source, sink)` |

- **Options open what they describe,** as `std::fs::OpenOptions` does, and
  the `_with` functions are gone. Every options type has `new()`.

  | Before | Now |
  |---|---|
  | `File::open_with(p, options)` | `options.open(p)` |
  | `File::from_source(source, ReadOptions::default())` | `File::from_source(source)` |
  | `File::from_source(source, options)` | `options.open_source(source)` |
  | `File::open_url_with(url, options)` | `options.open_url(url)` |
  | `File::open_async_with(source, options)` | `options.open_async(source)` |
  | `AsyncFile::from_source(source, options)` | `AsyncFile::from_source(source)`, or `options.open_async(source)` |

- **Tuple rows are named in the options:** `tree_of` and `rntuple_of` are
  `tree_with(name, TreeOptions::new().branch_names([…]))` and
  `rntuple_with(name, RNTupleOptions::new().field_names([…]))`.
- **`len()` and `is_empty()`** replace `num_entries()` on `Tree`, `Branch`,
  `RNTuple`, `Batch` and their async twins, and `entries()` on
  `TreeWriter` and `RNTupleWriter`. (A histogram's `entries()` is a stored
  statistic, and stays.)
- **`find_branch` and `find_field`** replace `get_branch` and `get_field`.
- **The steps of a reader builder do not fail:** `projection`, `selection`,
  `with_row` and `with_row_names` return the builder, and `build()` (now a
  `Result`, as `par_batches()` is) reports the first that failed:
  `tree.reader().projection(["x"]).selection(..10).build()?`.
- **Added:** `Hist1::get(i)`, `Hist2::get(ix, iy)` and `Hist3::get(ix, iy,
  iz)`, one in-range cell; `Directory::walk()`, a directory and every
  directory under it; `File::contains(path)` and `Directory::contains`.

### Added

- **Chains:** `tree::Chain` reads the trees of several files as one
  (`TChain`): a branch, batches, typed rows, in parallel with `rayon`.
- **Removing:** `FileWriter::remove` and `DirWriter::remove` take an object,
  a tree, an `RNTuple` or a directory out of a file, and free what only it
  referred to (baskets, pages, everything under a directory) for later
  writes.
- **`RNTuple`s:** a number inside a collection of records reads as a jagged
  column (`"muons._0.pt"`), and a field stored by a ROOT streamer reads as an
  object, from the class's description in the file. Both were `Unsupported`.
- **Arrow:** `RNTupleExt` and `ChainExt` give record batches of an `RNTuple`
  and of a chain; `RecordBatches` takes the reader of any of the three.
- **Columns typed at run time:** `tree_columns` and `rntuple_columns` give a
  `tree::ColumnWriter`, which writes batches of columns (numbers, fixed and
  jagged arrays, strings) to a tree or an `RNTuple`; `Batch::from_columns`
  makes one.
- **Arrow, written:** `rhizoid_arrow::fields_of`, `from_arrow` and
  `from_record_batch` write Arrow record batches through it.
- **Object stores, written:** `ObjectStoreSink` uploads a new file as one
  object when it is finished.
- **Trees:** `Tree::aliases`, `Tree::friends` and `Tree::index` read what
  `SetAlias`, `AddFriend` and `BuildIndex` recorded; `TreeIndex::entry`
  finds the entry of a run and an event.
- **Nested arrays:** a row field `Vec<Vec<T>>` of numbers is written to a
  tree (a branch of `std::vector<std::vector<T>>`, kept whole, as ROOT
  writes it) and to an `RNTuple` (nested fields), and read back.
- **XRootD over TLS, and tokens** (feature `xrootd-tls`, with rustls):
  `roots://` URLs, servers that require TLS, and logins by bearer token
  (`ztn`): `XrootdOptions::tls`, `XrootdOptions::token`, `io::TlsConfig`.
  The token is the one given, or the one XRootD's client would find
  (`BEARER_TOKEN`, `BEARER_TOKEN_FILE`, `bt_u<uid>`). `XrootdOptions` is no
  longer `Copy`.
- **Compacting:** `rhizoid_io::compact(from, to)` (and `rhizoid compact`)
  writes a file again without the free space its updates left. Records are
  copied as they are stored, with nothing decompressed; only what names a
  place in the file is rewritten (a tree's baskets, an `RNTuple`'s anchor,
  footer and page lists). It works on ROOT's and uproot's files, and ROOT
  reads the copy as it reads the original.
- **Records in `RNTuple`s:** a row field of a `RootObject` class is written
  as a record with a sub-field per member, and a `Vec` of them as a
  collection of records: numbers, fixed arrays, vectors of numbers,
  `std::string`s, embedded objects and base classes. They read back as
  typed rows, and ROOT reads them.
- **Variants in `RNTuple`s:** `#[derive(Variant)]` makes an enum a
  `std::variant` field, its variants the alternatives in order: numbers,
  `bool`, `String` and `RootObject` types (the new `Alternative` trait).
  It is written with a switch column and a sub-field per alternative, read
  back as the enum, and read by ROOT as the `std::variant` it names. A
  tree has no branch for one, and refuses the row.
- **Leaf lists counted by another branch:** an array at the end of a leaf
  list, whose length is a leaf of another branch, is read; its length in
  each entry is what the entry's bytes leave. It was `Unsupported`.
- **Zstandard levels:** `Compression::zstd::<L>()` now compresses harder as
  `L` rises, with a match finder of its own (hash chains, lazy matching)
  behind ruzstd's frame writer, still in pure Rust. On a tree of 14 MB,
  level 1 goes from 66 % of the size to 48 %, level 5 gives 42 % and
  level 9 39 %; the C library gives 50 %, 39 % and 38 % at its levels 1, 5
  and 9. ROOT reads every level.
- **Writing into memory:** `io::MemorySink` is a sink whose bytes can be
  taken back once the file is finished: for writing where there is no
  filesystem, and from async code, where the bytes are then uploaded with
  `.await`.
- **Tests:** fuzz targets for `compact` and for the Zstandard match
  finder, and compile-time tests of what `#[derive(Variant)]` refuses.
- **Project:** mutation testing runs at night, on what changed since the
  last release, instead of on every pull request.

### Fixes


- **Fixed — a crafted file that exhausted the reader on `File::open`:** an
  unclosed file whose tail is gap markers was recovered a step for each
  marker, each kept: a 32 MB file took 3.6 GB and ten seconds. A gap shorter
  than its marker now ends the walk, gaps that touch are one, steps are not
  kept, and the walker reads ahead instead of twice for each record.
- **Fixed:** sizes read from a file (`fNbytesKeys`, `fNbytesInfo`, a key's
  `Nbytes`) are compared with the file's length before the source is asked
  for them; a local file refuses a large range past its end before
  allocating; a compressed record reserves room as its blocks are found, not
  the size it claims.
- **Fixed:** `File::check` no longer takes time in proportion to records
  times free segments.
- **Changed:** an update reuses the space the file lists as free, and frees
  the free list its commit wrote: a file updated 400 times was 59 times the
  size of its content, and is now twice it, with no record left that
  nothing refers to. One more
  `sync` ends an update that freed something.
- **Fixed:** a `copy_on_write` update gave the file the default permissions
  (`0600` became `0644`); the copy is now created private and given the
  original's. Its copy is removed when the update fails, and a failed update
  in place gives back the bytes it appended.
- **Fixed:** an update that locks a file another `copy_on_write` update has
  just replaced opens the new one, instead of updating a file no name
  refers to any more (Unix).
- **Added:** `io::HttpPool::with_client`, a pool over your own
  `reqwest::blocking::Client` (credentials, proxies, certificates).
- **Changed:** a directory's keys are read from the source once for each
  file, and a key is found by bisection, not by a scan of the directory.

## 1.2.3 — 2026-11-30

- **Changed:** LZMA is read by lzma-rust2, which wrote it already, instead of
  lzma-rs: 1.6 times as fast on ROOT's libraries, in bounded memory, and
  three dependencies fewer. Dictionaries past 64 MiB, which no preset has,
  are refused.
- **Fixed:** split objects count against a read's budget: their classes'
  names, and bases many times over, could take far more than the file.
- **Fixed:** the type of a nested collection was parsed again for each of its
  elements: a long type name and many elements took minutes (found by the new
  fuzz target).
- **Project:** a fuzz target that builds nested structures, and tests of what
  every read counts, to the byte.
- **Documentation:** the site has a search.

## 1.2.2 — 2026-11-30

- **Fixed — crafted files that aborted the reader**, by exhausting memory or
  the stack:
  - objects referring many times to others that do too: references are
    copies, which are now bounded, and chains of them count as nesting;
  - key lists of any claimed size, and xz and Zstandard blocks that hold more
    than they declare (found by fuzzing);
  - objects, tree branches and `RNTuple` fields that expand when decoded, by
    long class names, packed pages or pages listed many times. An object
    decodes to at most 64 MiB plus 64 times its size, and one read to at most
    8 times the object limit plus 64 times the file's size
    (`LimitExceeded`: read fewer entries at a time, or raise
    `ReadLimits::max_object_bytes`);
  - xz streams whose footer overflowed a sum in lzma-rs (a panic in builds
    with overflow checks only; found by fuzzing);
  - split collections whose size their members do not bear out, and split
    objects of entries no basket holds;
  - classes described as their own bases, in split collections;
  - `rhizoid ls -r` on a directory inside itself, and `rhizoid rntuple` on
    fields nested thousands deep.
- **Fixed:** an update with `copy_on_write` of a file given by its bare name
  (`f.root`) reported an error on Unix, though it had been applied.
- **Fixed:** opening an unclosed file asynchronously took a request or two per
  record, and failed past 4096 of them; after a few requests a read now
  fetches ahead.
- **Documentation:** a site, <https://mathieuouillon.github.io/rhizoid/>, whose
  examples are tests, and example programs (`crates/rhizoid-io/examples`).
- **Project:** the nightly benchmarks the last tag and the commit on one
  machine (`tools/bench-compare.sh`), not against the night before.

## 1.2.1 — 2026-11-29

- **Fixed — wrong values:** `RNTuple` fields of type
  `ROOT::RNTupleCardinality` (a projected collection size, as CMS NanoAOD's
  counters) read a wrong first value in every cluster after the first: its
  stored offset less the last of the cluster before.
- **Fixed — crafted files that aborted the reader:** `RNTuple` fields, and
  collections named by their type (`vector<vector<…>>`), nested thousands
  deep overflowed the stack. They are refused (`Unsupported` past 256
  fields, `LimitExceeded` past 64 collections).
- **Fixed:** `RNTuple` offsets that go backwards are malformed; they gave
  jagged columns whose offsets contradicted their values. Array items past
  `u64` are malformed, and records are bounded by the read limits.
- **Tests:** an `RNTuple` of composed types as ROOT writes them
  (`root_ntuple_types.root`), and every kind of Arrow conversion.

## 1.2.0 — 2026-11-29

- **Added:** leaf lists with an array counted by an earlier leaf of the
  list (`n/I:x[n]/F`) or with a C string (`name/C`) are read, as ROOT reads
  them (`tests/data/root_leaflist.root`, written by ROOT). A counter in
  another branch is still refused.
- **Added:** `RNTuple`s can be extended in update mode (`rntuple` on one
  the file has): the same fields continue it, as a new cluster group after
  its own, under its header; ROOT and uproot read it as ROOT's own. Rows of
  other fields are refused, and so are `RNTuple`s with a schema extension.
- **Added:** trees with split branches (user classes, collections of
  them) can be extended in update mode, as flat trees could: each branch
  continues its baskets, and ROOT reads the tree as its own. Rows of
  another shape are refused.
- **Added:** `TMap` objects are read: each entry as a `[key, value]` list,
  as `std::map` entries are. Writing them is refused, as before.
- **Fixed:** a `TMap` kept undecoded hid the classes first written inside
  it, so a later object of one of them failed with "reference to unknown
  class tag".
- **Fixed:** `double` `RNTuple` fields stored in fewer bits (truncated,
  quantized, half precision) read as `f64`, as ROOT reads them; they were
  refused as `f32`.
- **Fixed:** a damaged `RNTuple` whose offsets, variant indices or
  cluster ranges ran past `u64` panicked on overflow (with overflow checks
  on) or wrapped; it is refused as malformed. Found by fuzzing.
- **Changed — zlib level 2 by default**, not 1 (`fCompress` 102): on ROOT's
  own Event data the ratio is 2.22 instead of 1.70 (the C zlib ROOT uses
  has 2.16 at its level 1). It compresses at 87 MB/s instead of 158 and
  inflates at 476 instead of 821, both faster than the C zlib's level 1.
  `WriteOptions::compression(Compression::zlib::<1>())` is as before. Files
  updated keep their own setting.
- **Smaller baskets:** trees are written in baskets of at most 128000
  bytes (`TreeOptions::basket_bytes`), several to a branch's part of a
  cluster, not one of up to 30 MB. Reading 100 entries of a jagged branch
  of a million takes 0.15 ms instead of 20 ms with zlib. Clusters stay as
  they were. Files are about 1 to 2 % larger with zlib, LZ4 and Zstandard
  on the data measured, 13 to 29 % with LZMA: raise `basket_bytes` there
  when branches are read whole. A tree of one cluster cut into baskets has
  its entry count as `fAutoFlush`.
- **Faster, smaller reads:** a branch's baskets are decompressed one at a
  time, straight into a column whose room is made once (still fetched in
  one vector read). A jagged branch of a million entries in ROOT's own
  32 KB baskets reads in 16 ms instead of 39 (LZ4) and 35 instead of 56
  (zlib), and takes 25 MiB at its peak instead of 38 to 42.
- **Fixed:** async reads of a branch failed when its counter's baskets lay
  past the end of the file, even when they were not needed; they now read
  as sync ones do. Found by fuzzing.
- **Tests:** ROOT fixtures for members on the decoder's rarer paths
  (`root_members.root`: object-wise maps, bitsets, `TRef`, `TMap`, members
  kept undecoded) and for packed `RNTuple` reals and a field added late
  (`root_ntuple_packed.root`); tests for the survivors of mutation testing
  on the decoders and the XRootD client; the inputs the fuzzers found.
- **Faster zlib:** zlib-rs is built with runtime CPU detection, which
  flate2 left off in 1.1.0. Measured on real data (CMS NanoAOD floats)
  against miniz_oxide, the backend before 1.1.0: reading as fast or faster;
  writing at levels 2 and up 1.2 to 7 times faster at the same or a better
  ratio; at level 1 as fast but about 25 % larger (zlib-ng's
  quick strategy). Against C zlib at level 1, as ROOT uses: 7 to 9 %
  larger on floats of the HZZ and Zmumu samples, 1.9 times on a branch of
  small integers, 2.9 times on a counter; level 2 writes the first two as
  small as C zlib does.
- **Project:** release-plz runs by hand until the crates are on crates.io
  (it needs a published version to compare with).

## 1.1.0 — 2026-11-28

- **Breaking — Rust-style names for the data models** (released as 1.1.0
  by the owner's choice, though semver calls for 2.0). Rename in your code;
  ROOT's class names in files are unchanged:

  | Before | After |
  |---|---|
  | `TAxis` | `Axis` |
  | `TH1<T>`, `TH2<T>`, `TH3<T>` | `Hist1<T>`, `Hist2<T>`, `Hist3<T>` |
  | `TH1D`, `TH2F`, … (`TH{1,2,3}{C,S,I,L,F,D}`) | removed: `Hist1<f64>`, `Hist2<f32>`, … (`i8`, `i16`, `i32`, `i64`, `f32`, `f64`) |
  | `TProfile`, `TProfile2D`, `TProfile3D` | `Profile1`, `Profile2`, `Profile3` |
  | `TGraph`, `TGraphErrors`, `TGraphAsymmErrors` | `Graph`, `GraphErrors`, `GraphAsymErrors` |
  | `TF1` | `Function1` |
  | `TNamed`, `TObject`, `TObjString` | `Named`, `Object`, `StringObject` |

  A type alias is gone with its type: `Hist1::<f64>::new(…)` replaces
  `TH1D::new(…)`.
- **Added — XRootD (`root://`)**, feature `xrootd`: `io::XrootdSource`
  and, with `async`, `io::AsyncXrootdSource` (any executor), the protocol
  in pure Rust over TCP, no `libXrdCl` and no new dependency.
  `File::open_url` and every `rhizoid` command take
  `root://host[:port]//path` (and `xroot://`).
  - One multiplexed connection per file: reads from many threads or tasks
    are in flight together. Several ranges go in `kXR_readv` (at most
    1024 elements of at most 2 MiB each); large ranges are read with
    `kXR_read`, 16 MiB at a time.
  - Redirects followed (an EOS manager's to its storage node, with the
    capabilities in the CGI); `kXR_wait` and `kXR_waitresp` honoured.
  - Every answer is checked against its request. Transient failures (a
    lost connection, a timeout, an overloaded or restarted server) are
    retried on a new connection with backoff (`XrootdOptions`); a file
    reopened with another size or modification time is an error.
  - Logins are anonymous, or by the `unix` protocol when the server asks
    for it. GSI, Kerberos, tokens and TLS (`roots://`) are `Unsupported`.
  - Tested against an XRootD server written for the tests (faults
    injected; ROOT's own client reads from it too), against a real xrootd
    (5.6) with `RHIZOID_XROOTD_SERVER`, and with
    `RHIZOID_XROOTD_NETWORK=1` against CERN Open Data on
    `eospublic.cern.ch`. Fuzz target `xrootd_responses`.
  - Fixed during testing against the real server: opening a directory is
    `InvalidInput`, as for the test server (xrootd answers
    `kXR_isDirectory`).
- **Added — writing every codec ROOT writes**: Zstandard
  (`Compression::zstd::<L>()`, ROOT's recommended 505), LZMA
  (`Compression::lzma::<L>()`, ROOT's smallest is 207) and ROOT's old
  algorithm (setting 3xx), besides zlib and LZ4. `Compression::new`
  accepts every algorithm, and no setting is refused when a file is
  created any more.
  - Zstandard: ruzstd (already a dependency), one speed, about zstd's
    level 1, whatever the level asked (ROOT asks zstd for twice the ROOT
    level).
  - LZMA: lzma-rust2 (pure Rust, Apache-2.0; new dependency, with `sha2`),
    an `.xz` stream as ROOT writes it: LZMA2 at the level's preset, a CRC32
    check, the dictionary at most a quarter of the block. lzma-rs, which
    decodes, has an encoder that stores the data uncompressed.
  - ROOT 6.42 and uproot read the files; uproot reads no file of the old
    algorithm, its own or ROOT's.
- **Fixed — ROOT's old algorithm (`CS` blocks) is read**: it is raw deflate
  (RFC 1951), which ROOT 6.42 still writes for settings 3xx. Reading such
  a record failed with `Unsupported`, and the documentation called the
  codec "read only".
- **Fixed:** updating a file whose setting is LZMA, Zstandard or the old
  algorithm compressed new records with zlib 1; they use the file's
  setting now, as ROOT does.
- **Tests:** `tests/data/root_codecs.root`, written by ROOT
  (`tests/cross/root_codecs.C`): an object and a tree per setting (101,
  109, 207, 306, 404, 505, none), read by every test run.

- **Added:** `AsyncFile::check`. A `DirId` belongs to the file that made
  it: `put_in` refuses another file's with `InvalidInput` (it wrote into
  whichever directory had the same index). The thread-safety of the API's
  types is asserted by a test.
- **Faster reads:** arrays are converted from one slice, not value by
  value, and jagged branches' entry offsets are parsed and turned into
  column offsets without a check or division per entry. On 1M entries:
  a flat `f32` branch (LZ4) 2.4 → 1.5 ms, a jagged one 61 → 43 ms (LZ4)
  and 75 → 58 ms (zlib).
- **zlib through zlib-rs:** flate2's `zlib-rs` backend (pure Rust, a port
  of zlib-ng) replaces miniz_oxide. Measured on the benchmark files:
  reading about the same, writing a zlib tree slower (12.7 → 20.5 ms for
  100k rows).
- **Fixed:** a file holding objects of two versions of one class (a
  `RootObject` at version 3 and at version 4, say) kept only one version's
  description, so the other version's objects could not be read back. Every
  version written is kept now.
- **Fixed:** split members whose `fID` counts members that I/O rules added
  in memory (CMSSW MiniAOD's `reco::ParticleState`: `pdgId_`, `status_`)
  were refused; the member is now found by name. Across CMS NanoAOD
  (Run 1 and 2), MiniAOD and ATLAS PHYSLITE files, every branch ROOT reads
  reads the same in rhizoid.
- **Fixed:** in an object read from a file, a reference to an object it is
  part of (a split collection's members to the collection, by
  `fBranchCount`) was read as null, so a tree copied with `get_dyn` and
  `put` lost it; it is kept now, and ROOT's objects are written again as
  ROOT's bytes.
- **Project:** a README per crate, whose examples run as doctests;
  `SECURITY.md` (what rhizoid promises on untrusted input, private
  reporting) and `CONTRIBUTING.md`; release pull requests by release-plz.
- **Fuzzing:** the corpus each target grows is kept between nightly runs
  (minimized), so the fuzzing time adds up. New targets: update mode
  against a model (`update_ops`), every source reading alike
  (`sources_agree`), split objects and every field type (`write_split`).
  Differential: nightly, ROOT and uproot read the files the `write_rows`
  corpus makes rhizoid write, and must find exactly its rows
  (`fuzz/differential`); on the first 300 files they did.
- **Benchmarks** (`crates/rhizoid-io/benches`): opening, reading flat and
  jagged columns of trees and `RNTuple`s, writing; `compare.py` times
  uproot and ROOT on the same files; nightly, a regression of more than 25%
  against the previous night fails.
- **Documented:** ROOT reads a tree's `String` field (`TLeafC`) up to its
  first NUL byte; rhizoid and uproot read all of it.
- **Fixed:** a forged `RNTuple` (element offsets past the column's pages)
  made a read allocate whatever the file claimed (2^60 bytes); such reads
  are now checked against `ReadLimits` and fail with `LimitExceeded`.
  Found by fuzzing.
- **Fixed:** `Compression::new` accepted LZMA, Zstandard and ROOT's old
  codec, which the writer cannot produce, and writing then failed after
  the data was written; such settings are now refused when made, and by
  `create_with` before the file is touched. Found by fuzzing.
- **Fixed:** `TAxis::uniform` accepted more bins than ROOT can store
  (`fNbins` is an `i32`).
- **Fixed:** a missing key's error names the directory searched ("no key
  `x` in directory `a/b`") instead of repeating the key; the `rhizoid`
  command no longer prints an I/O error's cause twice.
- **Testing:** fuzz targets (`fuzz/`, `cargo fuzz`) for every decoder of
  untrusted bytes and for the writing API, run nightly; their findings
  are replayed on every CI run (`tests/fuzz_regressions.rs`). Contract
  tests of the API (`tests/api.rs`), and unit and property tests for
  selections, `RNTuple` envelopes, the read cache, the object encoder,
  row layouts and the Arrow conversions. Code coverage is measured in CI
  (`cargo llvm-cov`), with a floor; tests for what it showed untested: the
  packing of `Double32_t`/`Float16_t` members when written, the encoder's
  refusals, every async accessor against its sync twin, the byte-source
  traits, and the `rhizoid` command.

## 1.0.0 — 2026-11-27

First release: `rhizoid-io`, `rhizoid-derive`, `rhizoid-source` and the
`rhizoid` command at 1.0.0; `rhizoid-arrow` and `rhizoid-object-store` at
0.1.0 (each makes a breaking release with each `arrow` / `object_store`
major, whose types are in their API).

- **Objects:** any object reads through the class descriptions stored in
  the file. Histograms (TH1/TH2/TH3 of every cell type), profiles, graphs,
  `TF1`, `TNamed` and `TObjString` read and write as data models.
- **User classes:** `#[derive(RootObject)]` gives a struct its own class
  description, checksum included; it is written with it and read back from
  any version of the class, by member name.
- **Trees:** `TTree` branches read typed or untyped, flat or split
  (`std::vector`, `TClonesArray`, maps, whole objects), with projections,
  entry selections, parallel batches and Arrow output. Typed rows
  (`#[derive(Row)]`, tuples) read trees and write them: numbers, fixed and
  variable-size arrays, strings, in clusters; fields of user classes as
  split branches, as ROOT splits them.
- **RNTuple:** every column type and encoding of format 1.0, read typed or
  untyped; written from typed rows, pages compressed in parallel.
- **Sources:** local files, HTTP(S) and object stores (S3, GCS, Azure),
  with bounded range coalescing; synchronous or `async` (feature
  `async`); builds for WASM and reads in the browser through `fetch`.
- **Updates:** subdirectories, and `update` adds objects, directories,
  trees (an existing tree extended as a new cycle) and `RNTuple`s to a
  file, all or nothing; other writers are locked out meanwhile.
- **Compatibility:** ROOT 6.26 and later reads our trees and objects, ROOT
  6.34 and later our `RNTuple`s (CI and nightly against ROOT 6.26, 6.30,
  6.34 and 6.42). `TH1L`/`TH2L`/`TH3L` need ROOT 6.32, the first version
  with those classes.
- **Coverage:** against ROOT 6.42, all 2130 branches of numbers ROOT reads
  in 58 files match (`tests/cross/coverage-report.md`, with what is not
  covered); against uproot, 4178 branches and 1938 `RNTuple` fields match
  (`tests/cross/corpus-report.md`, `tests/cross/rntuple-report.md`).
