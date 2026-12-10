---
sidebar_position: 7
---

# The crash harness

`FileWriter::update` promises the old file or the new one. `tests/crash.rs` checks it at every point
where a machine can die.

## Method

1. An update runs against a **recording sink**: it logs each write (offset and bytes) and
   each `sync`.
2. The update does something of every kind: new objects, a new cycle, a change deep in
   existing directories, new directories, a class the file had no description of, and an
   extended tree.
3. For each point between two syncs, every file a crash could leave is built:
   - everything synced so far, **plus every subset** of the writes since (a disk may
     reorder them), for up to 8 pending writes; beyond, every prefix of them and 256
     random subsets;
   - each pending write also **torn** at 512-byte sector boundaries.
4. Each such file must:
   - open cleanly, without recovery, and pass `check`;
   - hold exactly the old content or exactly the new, never a mixture;
   - accept a **second update**, and then hold its content too. This is what tests the
     free list: space given away by mistake would be overwritten here.

```mermaid
flowchart LR
    L["log: W W S W S W S"] --> P["each crash point"]
    P --> S1["subset of pending writes"]
    P --> S2["torn write"]
    S1 & S2 --> FILE["the file left"]
    FILE --> C1["opens, checks"] --> C2["old or new"] --> C3["second update"]
```

The test also checks the order of the commit itself: everything else synced, the header
alone, a sync, and the root directory record alone.

## Why subsets

Between syncs a disk may write in any order. A protocol that happens to work when writes
land in program order fails as soon as a commit record lands before what it commits. Every
subset is exhaustive where it matters: the commit phases have few pending writes.

## With ROOT

With ROOT installed, it opens a sample of these files, without recovery, and reads every
object. Updated files are also read and updated in turn by ROOT (`update.rs`).
