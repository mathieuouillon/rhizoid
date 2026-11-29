---
sidebar_position: 7
---

# The update protocol

`update` must leave the old file or the new one, whatever happens in between, on a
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

The last header write lists replaced records (old key lists, old directory records,
replaced tree cycles) as free space. It can be lost: the space leaks, and nothing else
happens. It can never give away space that something still refers to.

## What it relies on

- A `sync` makes earlier writes durable before later ones start.
- A write inside one 512-byte sector happens entirely or not at all. The header and the
  root directory record each lie inside one; if the record does not (a file with a long
  name), the update is refused in favour of `copy_on_write`.

Network and FUSE filesystems may not give the second. `UpdateOptions::copy_on_write`
updates a copy and renames it over the original, needing only an atomic rename.

## Locks

The file is locked exclusively for the whole session. A second writer fails at once.

## Interplay with ROOT

The result is an ordinary file. ROOT reads it without a warning, can update it in turn,
and reuses the free space rhizoid listed; a test does all three.

[The crash harness](../testing/crash.md) simulates every crash.
