---
sidebar_position: 19
---

# Untrusted files

A file may be damaged, or made to break whoever opens it. For any bytes, rhizoid
promises not to panic, not to abort, not to run forever and not to allocate what a
length field claims.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "upload.root")?;
use rhizoid_io::{ErrorKind, File, ReadLimits, ReadOptions, Strictness};

let options = ReadOptions::new()
    .limits(ReadLimits::untrusted())          // 64 MiB per object
    .strictness(Strictness::Strict);

match File::open("upload.root", options) {
    Ok(file) => println!("{} keys", file.keys().count()),
    Err(e) if e.kind() == ErrorKind::LimitExceeded => println!("too large: {e}"),
    Err(e) => println!("refused: {e}"),
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Setting | Default | `untrusted()` |
|---|---|---|
| largest decompressed object | 1 GiB | 64 MiB |
| what one read may decode to | 8 GiB, plus 64 times the file | 512 MiB, plus 64 times the file |
| Threads started to read one object, with `deep_threads` | 131 072 | 4096 |

`max_object_bytes` sets the first to anything else; the second is 8 times it. A read
that goes past it fails with `LimitExceeded`: read fewer entries at a time.
Entries picked here and there take no more of it than a read of every entry: a
basket or a page counts once, however many runs of entries are taken from it.
`max_deep_threads` sets the third (see below).

## What you still have to bound

Limits are per object and per read. A program that keeps the results of many reads
decides how much that is: read in
[batches](selections-and-batches.md) rather than with `..`, check
`tree.len()` first, and give the work a time limit if it serves strangers.

## Files a tree names

A branch can keep its baskets in another file (ROOT's `TBranch::SetFile`), which
the tree names; so can a friend tree (`TTree::AddFriend`), whose file
`Tree::references` opens. By default, rhizoid reads only a file named next to the tree's
file, in its directory or below (`baskets.root`, `sub/baskets.root`). An absolute
path, a URL, or a name with `..` would let a file make the reader open any file or
reach any host, so those are refused unless `ReadOptions::other_files` allows
where they lead:

```rust
use rhizoid_io::{OtherFiles, ReadOptions};

let options = ReadOptions::new().other_files(
    OtherFiles::new()
        .directory("/data/run3")                      // and below it
        .url_prefix("root://eos.example//data/run3"), // and below it
);
# let _ = options;
```

- rhizoid takes every relative name, of baskets and of friends, from the directory
  of the tree's file. ROOT does so for the baskets of a tree opened by an absolute
  path; it takes a friend's name, and the baskets' of a tree opened by a relative
  path, from the current directory. rhizoid does not expand `$VARIABLE` or `~` in the name, as
  ROOT does: such a name is read as it is written.
- A path is checked as written, its `.` and `..` resolved, then as the file system
  resolves it, symbolic links followed. A name next to the tree's file is checked
  the same way against the tree's directory: a symbolic link there that leads out
  of it is refused, unless it leads into an allowed directory. Only a regular file
  is read, not a pipe or a device.
- A URL is checked once its `.` and `..` segments are resolved, and must continue
  the prefix at a `/`. A URL with a `%`, `;`, `#`, `\`, a space, or a control or
  non-ASCII character is refused, as is a `..` above its root: a server may read
  those as another path. A name next to a tree read by URL is refused for a `%`,
  `;`, `#`, `\`, `?` or a control character; its spaces and non-ASCII characters
  are sent escaped (`%20`, `%C3%A9`).
- The file is opened with the same `ReadOptions`, limits included. A URL is opened
  as `File::open_url` opens one, with the tree's file's options (features
  `http`, `xrootd`), and reads the network. A server under an allowed
  prefix is trusted with its redirections, which may lead anywhere.
- `merge` and `compact` copy those baskets into the file they write, and read the
  other file the same way: `MergeOptions::read` and `CompactOptions::read` take
  the `ReadOptions`.
- From a shell, `rhizoid --other-files DIR_OR_URL` allows a directory or a URL
  prefix, once for each, for every command; an XRootD prefix takes the grid's
  credentials from the environment.

When a file is refused, the error names it, the branch, and the option to change.
It lists the allowed directories and prefixes, and where a symbolic link leads:
a service that shows errors to the people who send it files shows them these too.

## What is checked

- Every length, count and offset against the bytes that are really there, before
  anything is allocated.
- The depth of nested objects, fields and directories.
- What an object, or one read, decodes to: references, long names and packed pages
  could otherwise expand a small file without end.
- The checksums ROOT stores: LZ4 blocks, and every `RNTuple` envelope and page.
- Decompressed sizes against what the header said.
- The codecs, which are other crates': a panic in one is an error (`Decompress` when
  reading, `Compress` when writing), not a crash, unless the program is built with
  `panic = "abort"`.

Deep structures do not overflow the stack. A read of objects inside objects goes
256 KiB below where it starts on the calling thread's stack, and one level more:
past that, it fails with `LimitExceeded`, whose message names
`ReadOptions::deep_threads`, and starts no thread. A thread of less than 512 KiB
should set that option, and so should an application that must read deeply nested
objects (geometries): whether a file fits without it can depend on the build
(frames are larger in a debug build). With
`ReadOptions::deep_threads(true)`, decoding continues past 64 KiB of the calling
thread's stack on a thread of its own, named `rhizoid-deep`, which the read waits
for: a read of a deeply nested object (a geometry, a damaged file) may start one,
and starts one for each value of a collection at the depth where they start. One
object starts at most `ReadLimits::max_deep_threads` of them (4096 with
`ReadLimits::untrusted()`), past which the read fails with `LimitExceeded`. A debug
build starts many more than a release build (an ATLAS `MetaData` tree needs 20 540 in
a debug build, none in release): with `untrusted()`, a debug build refuses such trees
unless `max_deep_threads` is raised. The limit is for one object: a basket or page of
many small objects, each nested to where threads start, may start up to the limit for
each, so such a read is slower per byte than others (about 20 µs a thread). For
untrusted files, leave `deep_threads` off unless you must read deeply nested
objects: a file nested too deep then fails with an error and starts no thread. Your
[decoders](dynamic-objects.md#classes-with-hand-written-streamers) may run on a
`rhizoid-deep` thread, so they should keep no state in thread-locals.

[Safety](../internals/safety.md) lists each limit, and
[fuzzing](../testing/fuzzing.md) how they are tested.

## Reporting

An input that makes rhizoid panic, abort, hang or allocate without bound is a
security bug: report it privately, through **Security → Report a vulnerability**
on the repository.
