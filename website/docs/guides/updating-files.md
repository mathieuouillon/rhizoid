---
sidebar_position: 11
---

# Updating files

`FileWriter::update` adds to an existing file. It is **all or nothing**: until it has
finished, the file reads exactly as before. An error, a panic, a kill or a power
cut leaves the old file, not a broken one.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};
use rhizoid_io::objects::Named;

# let f = FileWriter::create("f.root", WriteOptions::new())?;
# f.put("a", &Named::new("a", "first"))?;
# f.finish()?;
let f = FileWriter::update("f.root", UpdateOptions::new())?;
f.put("a", &Named::new("a", "second"))?;      // a new cycle of `a`
f.mkdir("new/dir")?.put("b", &Named::new("b", "deep"))?;
f.finish()?;

let file = File::open("f.root", ReadOptions::new())?;
assert_eq!(file.get::<Named>("a")?.title(), "second");
assert_eq!(file.get::<Named>("a;1")?.title(), "first");
assert_eq!(file.get::<Named>("new/dir/b")?.title(), "deep");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

An update is committed by `finish`, or undone by `abort`. `abort` returns an error
if the update cannot be undone: the copy of a `copy_on_write` update cannot be
removed, or the file cannot be given its size back. Call one of them: only `abort` undoes an update.
An update dropped without either, or ended by a panic, does no I/O and is not
undone. The file still reads as it was: updated in place, it keeps what the update
appended past the end it refers to, until the next committed update, which gives that
space back; with `copy_on_write`, the file is untouched and the copy
(`.f.root.rhizoid-update` for `f.root`) stays next to it, until you remove it or the
next `copy_on_write` update of the file does. `abort`, and a `finish` that fails,
close the sink too: a file on an XRootD server is let go at once.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};
use rhizoid_io::objects::Named;

# let f = FileWriter::create("f.root", WriteOptions::new())?;
# f.put("a", &Named::new("a", "first"))?;
# f.finish()?;
let file = FileWriter::update("f.root", UpdateOptions::new())?;
file.put("b", &Named::new("b", "never seen"))?;
file.abort()?;
assert!(File::open("f.root", ReadOptions::new())?.get_dyn("b").is_err());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## When something fails

`?` inside an update returns early and drops the `FileWriter` without `abort`: the
file still reads as it was, but what the update appended stays past its end until the
next update. Put the body of the update in a function of its own, then `finish` on `Ok`
and `abort` on `Err`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{FileWriter, UpdateOptions, WriteOptions};

# let f = FileWriter::create("f.root", WriteOptions::new())?;
# f.finish()?;
fn add(file: &FileWriter) -> rhizoid_io::Result<()> {
    file.put("b", &Named::new("b", "added"))?;
    file.mkdir("more")?.put("c", &Named::new("c", "deeper"))?;
    Ok(())
}

let file = FileWriter::update("f.root", UpdateOptions::new())?;
match add(&file) {
    Ok(()) => file.finish()?,
    Err(e) => {
        file.abort()?;      // the file is as it was, appended bytes included
        return Err(e.into());
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Extending a tree

A tree is not written where there is one of its name already (`AlreadyExists`),
unless the options say what to do about it. `IfExists::Extend` continues it, with the
same row type. The old baskets are not touched; a new cycle of the tree describes old
and new entries together.

The tree keeps its title (unless `TreeOptions::title` gives another), weight, aliases,
friends, user information and settings, but two: the entries of a cluster
(`TTree::SetAutoFlush`) and the compression of its branches become those of the new
entries, from the `TreeOptions` or the file. ROOT follows them if it fills the tree
further: set them again there first if they do not suit it (a tree extended by one entry
has clusters of one). Given no entries, the tree is left as it is, its title and index
too.

A tree that holds an object rhizoid reads but does not write (a `TMap`, a `TClonesArray`
or a `TRefArray` in its user information) cannot be extended: `tree` says so
(`Unsupported`), before any row is taken.

Its index (`TTree::BuildIndex`) is dropped: it does not have the new entries, and ROOT,
which keeps it, does not find them by it. Build it again with ROOT. Its table of references (`TTree::BranchRef`) keeps its rows,
and has one for each new entry, whose references it says name no branch. A table that has
fewer rows than the tree has entries (merged with a tree without one) stays as it is.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{IfExists, TreeOptions};
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root)]
struct Event { run: i32, x: f32 }

let f = FileWriter::create("f.root", WriteOptions::new())?;
let mut t = f.tree::<Event>("t", TreeOptions::new())?;
t.extend(&[Event { run: 1, x: 0.5 }, Event { run: 1, x: 1.5 }])?;
t.finish()?;
f.finish()?;

let extend = TreeOptions::new().if_exists(IfExists::Extend);
let f = FileWriter::update("f.root", UpdateOptions::new())?;
let mut t = f.tree::<Event>("t", extend.clone())?;
t.fill(Event { run: 2, x: 2.5 })?;
t.finish()?;
f.finish()?;

let tree = File::open("f.root", ReadOptions::new())?.tree("t")?;
assert_eq!(tree.column::<i32>("run")?.read(..)?, [1, 1, 2]);

// The rows must be the same: another type is refused, and the file kept.
#[derive(Root)]
struct Other { run: i32, y: f64 }
let f = FileWriter::update("f.root", UpdateOptions::new())?;
let refused = f.tree::<Other>("t", extend).map(drop);
assert_eq!(refused.unwrap_err().kind(), ErrorKind::InvalidInput);

// Without saying so, a tree is not added to one that is there.
let refused = f.tree::<Event>("t", TreeOptions::new()).map(drop);
assert_eq!(refused.unwrap_err().kind(), ErrorKind::AlreadyExists);
f.abort()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`RNTuple`s are continued the same way, with `RNTupleOptions::if_exists`. What differs is
in the message: the branch or the field, and the class and version it holds. A field that
was added, or a class that has a new version, needs a new tree or `RNTuple`.

## One writer a name

A name is taken from when its writer is opened to when it is finished. A writer dropped
before `finish` keeps its name taken, and then the file's `finish` fails: a new file is
left not closed (or, with `replace_on_finish`, removed), an update is not committed. Meanwhile `put`, `mkdir` and another writer
of that name are `AlreadyExists`, and `remove` is `InvalidInput`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{ErrorKind, FileWriter, Root, TreeOptions, WriteOptions};

#[derive(Root)]
struct Event { run: i32 }

let f = FileWriter::create("f.root", WriteOptions::new())?;
let mut t = f.tree::<Event>("t", TreeOptions::new())?;
t.fill(Event { run: 1 })?;

let e = f.put("t", &Named::new("t", "a note")).unwrap_err();
assert_eq!(e.kind(), ErrorKind::AlreadyExists);
let e = f.remove("t").unwrap_err();
assert_eq!(e.kind(), ErrorKind::InvalidInput);

t.finish()?;
f.remove("t")?;                     // finished, so it can go
f.finish()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Adding branches

`IfExists::AddBranches` adds branches to a tree, for the entries it has: a score
computed from them, say. The others are neither read nor copied.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{FileWriter, IfExists, ReadOptions, TreeOptions, UpdateOptions, WriteOptions};
use rhizoid_io::File;

let f = FileWriter::create("f.root", WriteOptions::new())?;
f.put_tree("t", [("x", vec![0.5_f32, 1.5].into())], TreeOptions::new())?;
f.finish()?;

let x = File::open("f.root", ReadOptions::new())?.tree("t")?.column::<f32>("x")?.read(..)?;
let f = FileWriter::update("f.root", UpdateOptions::new())?;
let add = TreeOptions::new().if_exists(IfExists::AddBranches).column_names(["twice"]);
let mut t = f.tree::<(f32,)>("t", add)?;
t.extend(x.iter().map(|x| (2.0 * x,)))?;
t.finish()?;
f.finish()?;

let tree = File::open("f.root", ReadOptions::new())?.tree("t")?;
assert_eq!(tree.column::<f32>("twice")?.read(..)?, [1.0, 3.0]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

As many entries as the tree has must be written (`InvalidInput` otherwise, and the file
is kept). The tree must be there (`NotFound`). Trees that ROOT wrote take branches too;
an `RNTuple` does not (`Unsupported`). New branches of a class the tree has already must
have its version: [a tree has one](user-classes.md#one-layout-a-version).

## Two programs at once

The file is locked while it is updated. A second `FileWriter::update` fails at once with an
`Io` error rather than waiting or corrupting. Where files cannot be locked (some network
filesystems), the update is refused: update a copy on a local disk. Programs that only read are not
blocked on Unix, where the lock is advisory: they see the file as it was. On
Windows the lock keeps every other program out until the update is done.

## Storage without atomic sectors

The commit relies on 512-byte sectors being written whole, which disks
guarantee and network filesystems may not. For those, and for files you cannot
afford to lose, work on a copy:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{FileWriter, UpdateOptions, WriteOptions};
use rhizoid_io::objects::Named;

# let f = FileWriter::create("f.root", WriteOptions::new())?;
# f.put("a", &Named::new("a", "first"))?;
# f.finish()?;
let options = UpdateOptions::new().copy_on_write(true);
let f = FileWriter::update("f.root", options)?;
f.put("b", &Named::new("b", "safe"))?;
f.finish()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The copy is renamed over the original when it is complete, which is atomic on
every filesystem. It needs room for a second copy while it runs. The copy of
`f.root` is `.f.root.rhizoid-update`, in the same directory; `abort` removes it, and
an update dropped without `finish` or `abort` leaves it there. The next
`copy_on_write` update removes whatever is at that name, a link included, and makes a
new copy.

## Files on a server

A file on an XRootD server (feature `xrootd`) is updated in place, with the same
commit:

```rust,no_run
# #[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
# fn main() -> Result<(), Box<dyn std::error::Error>> {
use rhizoid_io::io::XrootdOptions;
use rhizoid_io::objects::Named;
use rhizoid_io::{FileWriter, UpdateOptions};

let url = "root://storage.example.org//store/user/run.root";
// The XRootD options carry a token or a proxy, and TLS.
let xrootd = XrootdOptions::from_env()?;
let file = FileWriter::update_xrootd(url, xrootd, UpdateOptions::new())?;
file.put("note", &Named::new("note", "added over XRootD"))?;
file.finish()?;      // committed here, or `abort()` to truncate it back
# Ok(())
# }
# #[cfg(not(all(feature = "xrootd", not(target_arch = "wasm32"))))]
# fn main() {}
```

The file is read and written through one connection, which holds it open for
update until `finish` or `abort`. Every step of the commit is synced on the
server (`kXR_sync`), and `abort` truncates the file (`kXR_truncate`). What
differs from a local file:

| | Local file | XRootD |
|---|---|---|
| Others while it is updated | writers fail at once; readers read the old file (Unix) | the server lets nobody else open it: a reader is refused, and an update of a file being read is too |
| `abort` | gives the file its size back | truncates it on the server; if the connection is lost, it cannot, and says so: the file reads as it was, with bytes past its end |
| Dropped without `finish` or `abort` (call `abort` instead) | not undone: it reads as it was, with bytes past its end (or the copy left, for `copy_on_write`) | not undone, nothing sent: the connection ends, the server closes the file, and it reads as it was, with bytes past its end |
| A 60-byte write happens whole | disks do | the server's storage must: a plain XRootD server on a disk does; storage that spreads a file over servers may not |
| What `finish` reads to know what is still used ([Removing](#removing)) | a read for each batch | a round trip for each: two or so for each level of directories, however many there are, and after a removal, one for each 8 MiB of the objects left |
| `copy_on_write` | yes | no (`Unsupported`): the server has no copy to make |

A write that fails is not sent again on another connection. The error of a
commit says how far it went: not committed (the file reads as it was), not
known (a connection lost while the commit was written: the file reads as it was
or as updated, whole either way), or committed.

dCache does not let a file be changed, over any protocol: its server refuses the
open. A file on an HTTP server cannot be updated: HTTP has no standard way to
write part of a file, and a server that does not know `Content-Range` on a `PUT`
takes the bytes for the whole file (XRootD 6.2.1's HTTP server does), so the
file would be lost. Update it over `root://` if the server speaks it, or copy it
here, update it, and send it back. A URL given to `FileWriter::update` is refused with that
advice.

## Removing

`remove` takes an object out of a directory: every cycle of a name, or one
(`"h;2"`). The name may be a path (`"a/b/h"`), as for `put`. What only it referred to becomes free space: a tree's baskets, an
`RNTuple`'s pages, and everything in and under a directory.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteOptions};

let f = FileWriter::create("f.root", WriteOptions::new())?;
f.put("draft", &Named::new("draft", "to go"))?;
f.put("old/n", &Named::new("n", "to go too"))?;
f.put("runs/r1", &Named::new("r1", "to go, from its directory"))?;
f.put("kept", &Named::new("kept", "to stay"))?;
f.finish()?;
let f = FileWriter::update("f.root", UpdateOptions::new())?;
f.remove("draft")?;
f.remove("old")?;
f.remove("runs/r1")?;
f.finish()?;

let file = File::open("f.root", ReadOptions::new())?;
assert!(!file.contains("draft") && !file.contains("old/n") && file.contains("kept"));
assert!(file.contains("runs") && !file.contains("runs/r1"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Like the rest of an update, nothing is removed until it is committed. A tree that shares
its baskets with one that stays frees only what is its own: a cycle ROOT kept as a
backup, or a copy under another name or in another directory
(`t.Write(); t.Write("backup")`), also if the one that stays was extended, or given
branches, by the same update. So does a tree that is also in a list, or in another
tree's user info.

To know what is shared, finishing an update that removed a tree or an `RNTuple` reads
and decompresses every object left in the file, but not the baskets, nor the pages: in a
file of many gigabytes of histograms, this takes a while. Any other update reads the
directories only. When it cannot tell, the bytes
stay in the file, unused ([`compact`](#compacting) gets them back):

- no basket and no page is freed if an object cannot be read, or may hold a tree and is
  of a class that is not decoded;
- nothing is freed if a directory cannot be read;
- a branch that keeps its baskets in another file gives only their places there, and that
  file may be this one: while the tree stays, what is at these places here is not freed.
  When it is removed, its baskets are left alone, in whichever file they are.

In the first two cases, `finish_reported`, in place of `finish`, says how many bytes were
kept at most, and what could not be read.

A directory this update has written to cannot be removed by it. One
that it removed is made again by a path into it; a `DirWriter` of it from before is
refused.

The description of a class stays in the file when the last object of it is removed, and
with it [the version it is of](user-classes.md#one-layout-a-version).

## Compacting

An update never makes a file shorter: what it removed or replaced stays as free
space, which later updates fill. `compact` writes the file again without it:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{CompactOptions, FileWriter, UpdateOptions, WriteOptions};

let f = FileWriter::create("run.root", WriteOptions::new())?;
f.put("status", &Named::new("status", "started"))?;
f.finish()?;
for pass in 0..50 {
    let f = FileWriter::update("run.root", UpdateOptions::new())?;
    f.remove("status")?;
    f.put("status", &Named::new("status", format!("pass {pass}")))?;
    f.finish()?;
}

let new_len = rhizoid_io::compact("run.root", "run.compact.root", CompactOptions::new())?;
assert!(new_len <= std::fs::metadata("run.root")?.len());
std::fs::rename("run.compact.root", "run.root")?;     // replace the old file
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

- The old file is only read. The new one is whole when `compact` returns; rename
  it over the old one to replace it.
- Baskets and pages are not decompressed: records are copied as they are stored, so it
  takes the time of a copy, and every object, basket and page keeps its bytes. Only what
  names a place in the file is rewritten: a tree's list of baskets, an `RNTuple`'s anchor,
  footer and page lists. An object is unpacked to see whether it holds a tree, as a list
  may, whose baskets are copied too.
- Objects keep their names, cycles, titles and times, and the file its class
  descriptions. Records that no key refers to any more are left behind, with the
  free space.
- Files of ROOT and of uproot compact too, Geant4's g4tools' included, and
  `RNTuple`s with their attribute sets. A tree whose branches keep baskets in
  another file (`TBranch::SetFile`) has them in the new file, as `hadd` writes it:
  the other file is read as `CompactOptions::read` allows
  ([files a tree names](untrusted-files.md#files-a-tree-names)). An `RNTuple`
  blob in several keys is written again in as many. Refused (`Unsupported`): a
  branch with more entries than its tree; a tree with references (`TRef`)
  whose baskets are in another file, if that file has processes (`TProcessID`s) that the
  tree's has not; a tree in a list, or in another tree, whose baskets are in another
  file; and an object with a part that is not decoded and may hold a tree. An object larger than
  `ReadLimits::max_object_bytes` is refused too (`LimitExceeded`), as it is not looked
  into. From a shell, `--other-files DIR_OR_URL` allows other places, and
  `--max-object-bytes BYTES` larger objects.

From a shell: `rhizoid compact run.root run.compact.root`.

## What an update cannot do

- It does not overwrite an object in place: write a new cycle, and remove the old.
- It does not shrink a file. What it replaced is listed as free inside the
  file, and later updates (ROOT's included) write into that space;
  [`compact`](#compacting) writes a copy without it.
- It does not keep a `File` opened before it valid: open the file again
  after an update.
- It does not repair a file that was not closed (`Unsupported`), and neither do
  `compact`, `merge` and `copy_from`. `File::open` recovers it: read its objects and rows,
  and write them to a new file.
- It does not add to a list of class descriptions that is damaged (`Unsupported`):
  the file might lose them all.
- It does not extend an `RNTuple` that has attribute sets (`Unsupported`): its
  new footer would not name them. Nor does it remove or replace one whose
  attribute sets cannot be read (`Malformed`): what is theirs is not known.

[The update protocol](../internals/updates.md) explains how this works, and
[the crash harness](../testing/crash.md) how it is tested.
