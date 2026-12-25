---
sidebar_position: 7
---

# The update protocol

`FileWriter::update` must leave the old file or the new one, whatever happens in between, on a
format whose own writer does not promise that.

## The idea

1. **Never write over anything the old file refers to.** New records go past the old
   end.
2. **Copy on write, up to the root.** A directory that changed gets a new key list at a
   new place, and, for a subdirectory, a new record; so its parent changed too, and so
   on.
3. **Commit with one small write**, inside one 512-byte sector.

```mermaid
sequenceDiagram
    participant F as file
    Note over F: old header, old root directory
    F->>F: append baskets, objects, trees
    F->>F: append new key lists, StreamerInfo, free list
    F->>F: sync
    F->>F: write header (same start, larger fEND)
    F->>F: sync
    Note over F: still reads as before: the old root directory
    F->>F: write the root directory record (60 bytes)
    F->>F: sync
    Note over F: reads as updated
    F->>F: header again: list what became garbage as free
```

Before the first write in place, the file is the old one with unreferenced bytes at its
end. After the header write it still is: `fEND` is larger, `fSeekInfo` points at a
*superset* of the class descriptions, and the root directory is untouched. The write of
the root directory record is the commit. Afterwards it reads as updated.

A tree or an `RNTuple` that goes on from an old one lists the old one's baskets or pages
with its own, so the update keeps which old key each new one continues.

What an update removes or replaces, others may refer to as well. So everything it would
free goes through one check before the commit (`write/used.rs`): the records are sorted,
then each byte that the keys left in the file refer to is looked up among them, and only
a record with none of these bytes is freed.

- Every commit reads every directory, and looks up its keys and key lists. A directory
  that cannot be read may refer to anything: then nothing is freed.
- If baskets or pages may be freed, every object left is read too. One that names a
  branch's or a leaf's class in its bytes (ROOT writes the name before the first object of
  a class) is decoded, and the baskets of each branch in it are looked up, at any depth: a
  tree's, those of its table of references, those of a tree in a `TList`, in a tree's user
  info, or continued by this update. Those a branch has in another file are too:
  `SetFile` with the file the tree is in leaves its name in the branch.
- If one of these objects cannot be read, or has a part that is not decoded and may hold a
  tree, no basket and no page is freed. The same when no object was read. A key or a key
  list then is, if the record there is one by its own header, and not a basket's, a page's
  or an `RNTuple`'s.

Nothing is kept of what is looked up, however much it is. Each record is read once,
whichever keys are on it, and all of them together to at most twice the size of the file:
records do not overlap, but a crafted file's keys can. Past that, or past 64 bytes
decompressed for each of the file and 64 MiB (for directories, which are not compressed,
twice the file's size), it counts as not read.

Three uses are not looked for: a tree in an entry of another tree; an `RNTuple` in another
object; and, unless baskets or pages are freed, a basket inside a key's record or a key
list, which no writer makes.

The last header write lists replaced records (old key lists, old directory records,
replaced tree cycles) as free space. It can be lost: the space leaks, and nothing else
happens. It can never give away space that something still refers to.

A last write marks the free list the commit wrote, which the new one replaced, as a gap.
Lost, it leaks that list's bytes.

## Free space

New records go past the old end, or into space the old file lists as free: an object, a
key list or the class descriptions takes the first free segment that holds it, and what
is left of the segment is marked as a gap again. Only segments that the records bear
out are used: the free list names them and a walk of the file finds a gap there. The old
file refers to none of that space, so the first rule holds, and a file updated many
times stays near the size of what it holds. Baskets, `RNTuple` pages and the free list
itself always go to the end.

## An update that fails

Until the header is written, nothing the file refers to has changed. An update that
ends before that gives back the bytes it appended, and a `copy_on_write` update removes
its copy, which has the original's permissions from the moment it holds data. That is
`FileWriter::abort`, which returns an error if it cannot be done; the caller calls it on
an error, and a commit that fails before writing the header does so itself. An update
in which a writer was dropped before `finish` is not committed either. An update
dropped without `finish` or `abort` does no I/O: its appended bytes stay past the end
of the file, which still refers to none of them, until the next update reuses or cuts
them.

The error of a commit that fails says how far it went: until the root directory
record is written, not committed (and undone, if the header was not written
yet); from that write until its sync, not known; afterwards, committed. An abort
that cannot give the file its size back says that the file still reads as it was.
Last, `finish` closes the sink, once (`WriteAt::close`; `kXR_close` over XRootD), and
a close that fails is an error too: storage that settles a file when it is closed
(EOS) needs it. `abort`, and a `finish` that fails, close it as well, after undoing the
update, so that the server lets the file go; their error says both, the undoing first.
Over a connection already lost there is nothing to close: the server closed the file
with it.

A file longer than its end holds what an update not committed appended (one dropped, or
one whose abort could not give the file its size back). Once committed, an update gives
that space back: it cuts the file to its end. If that fails, its error says the update
was committed, and only the space was not given back.

A sink gives its file its size back through `WriteAt::set_len`. A sink without it (one
that sends whole files, such as `HttpSink` or an object store's) is refused when the
update opens, before anything is written: aborting would have replaced the file with
what the update appended.

A `FileWriter` dropped uncommitted (a panic, say) is not undone: nothing is written
from a `Drop`, which only releases the lock, or ends the XRootD connection. The file
reads as it was. Updated in place, it keeps the bytes past its end until the next
committed update gives them back; a `copy_on_write` update leaves its copy,
`.NAME.rhizoid-update`, next to the file, and the next one removes it (a link at that
name too, never writing through it) and makes a new one. One caveat: if the file's key
list is later found damaged, recovery walks the records to the length of the file, not
to its end, and can bring back records of such an uncommitted update.

## What it relies on

- A `sync` makes earlier writes durable before later ones start.
- A write inside one 512-byte sector happens entirely or not at all. The header and the
  root directory record each lie inside one; if the record does not (a file with a long
  name), the update is refused in favour of `copy_on_write`.

Network and FUSE filesystems may not give the second. `UpdateOptions::copy_on_write`
updates a copy and renames it over the original, needing only an atomic rename.

## An update over XRootD

The same steps run on a file opened with `kXR_open_updt`: writes are `kXR_write`,
syncs `kXR_sync`, the undo `kXR_truncate`, and the old file is read on the same
handle (the server refuses a second open while one is for update). A request of
60 bytes is written by the server in one write, so a lost connection never tears
the commit write: it is done or not. Whether the server's storage then keeps it
whole on a crash is the storage's guarantee, as for a local disk. There is no
`copy_on_write`, and no undo from `Drop`.

## Locks

The file is locked exclusively for the whole session. A second writer fails at once.

A file renamed over this one while it was being opened (the end of another writer's
`copy_on_write` update) is noticed once locked, and the new one is opened instead.

## Readers during an update

Readers are not locked out, and one that opens the file at any moment reads the old
content or the new. A `File` opened *before* an update and still in use after it is
another matter: the records the update replaced (key lists of changed directories, the
class descriptions) become free space, their first bytes a gap marker, and may hold
other records after the next update. What such a handle has not read yet (a
subdirectory, the class descriptions) may then fail to read. Open the file again after
an update; ROOT's readers have the same limit.

## Interplay with ROOT

The result is an ordinary file. ROOT reads it without a warning, can update it in turn,
and reuses the free space rhizoid listed; a test does all three.

[The crash harness](../testing/crash.md) simulates every crash.
