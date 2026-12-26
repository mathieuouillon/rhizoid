---
sidebar_position: 4
---

# Trees

A `TTree` is an *object*: it holds its branches, and every branch holds the table of
its baskets. Opening a tree decodes that object with the ordinary object decoder and
keeps what matters.

## Branches and leaves

| ROOT class | What it is | How it is read |
|---|---|---|
| `TBranch` with one leaf | `x/F`, `x[3]/F`, `x[n]/F`, `s/C` | a plain column |
| `TBranch` with several leaves | `x/F:y/F` | an object per entry, with a member per leaf |
| `TBranchElement`, a member | a split object's `fId` | a plain column |
| `TBranchElement`, a container | `event.`, `hits` | a group |
| `TBranchElement`, unsplit | whole objects per entry | values |

For each, opening the tree computes an **interpretation** (what Rust type it reads
as) and a **codec** (how its bytes become that). A branch that cannot be interpreted
carries its error, and does not prevent reading the others.

The list of branches is the file's claim. Each branch is built once, at most 64 deep: a
list that refers to a branch already built, or to one that contains it, is `Malformed`.
They are built on the caller's thread, past 256 KiB of its stack refused, unless the
file was opened with `ReadOptions::deep_threads(true)`: then, past 64 KiB of it, they
are built on threads of their own, one for each branch at that depth, and at most
`ReadLimits::max_deep_threads` for the tree.

Several branches may have one name: the `TObject`, `fUniqueID` and `fBits` of each
split object in a branch named without a trailing dot, for instance. Each is found: the
first by its name, the others by their path from the tree (`ChannelSet/BLM1/TObject`),
or, of siblings of one name, by their class (`hits.BitsHit::fBits`), as uproot names
them. An array's counts are the branch ROOT refers to (`fBranchCount2`, a leaf's
`fLeafCount`), not the first of its name.

A branch that holds none of its tree's entries (switched off when the tree was copied,
or added after it was filled) is left out of the tree's columns and of the objects it
is a member of, with a diagnostic, as ROOT reads nothing into it. Read alone, it gives
no entries.

## Baskets

A basket is a record whose key is followed by a few numbers, then entries, then, if
entries vary in size, where each one starts:

```text
┌─────────┬──────────────┬──────────────────────┬───────────────────┐
│ key     │ basket fields│ entry 0 │ entry 1 │ …│ offsets (optional)│
└─────────┴──────────────┴──────────────────────┴───────────────────┘
                          └───────── compressed together ───────────┘
```

Details that only real files teach:

- Offsets count from the start of the key, and the last one is sometimes zero.
- Some baskets have no offsets where they need them: for `x[n]/F` the sizes are then
  taken from the counter branch.
- The last baskets of a tree may be **inside the tree object** instead of in their
  own records, not compressed; in a tree filled in memory, then saved, all of them are.
- A basket may be in **another file**, which the branch names (`TBranch::SetFile`). It
  is read from next to the tree's file, or from a directory or URL prefix that the
  caller allows (`ReadOptions::other_files`). The name is checked first. Refused: a
  symbolic link out of the tree's directory, a file that is not a regular file, and,
  next to a tree read by URL, a name with a character a server may read as another
  path.
- A byte of flags says whether offsets are stored, and how: none at 0, when the
  remainder by 10 is 2, and from 80 on, where they are to be made from counts.
- A table of *displacements* may follow the offsets: where each entry was when it was
  written, if ROOT moved it since (a circular tree does). Its flag says so above 40 in a
  basket inside the tree object; on disk the flag is 0, and the table is there when it
  fills what follows the offsets exactly. The tags of objects in an entry count from
  where the entry was written.
- An entry may be as long as its basket has offsets, so a length says nothing of which
  is which.
- `TLeafC` strings have a one-byte length, or 255 and four bytes; an empty one may be
  stored as nothing at all.
- A counter may be shared by several branches, and a collection may be nested in
  another, whose counts are yet another branch.

### Straight into columns

Values are big-endian on disk. Selected entries are decoded **straight into the final
column**, reserved once from the number of entries and the compressed size (never more
than 16 times what is stored, since the entry count is the file's word), not into a
vector for each basket then concatenated. What a read decodes to is counted against a
budget ([safety](safety.md)). What this saves in time and memory, against a vector for
each basket, is on [the benchmarks page](../benchmarks/results.mdx#memory). Baskets are
decoded a window at a time: one without `rayon`; with it, two per thread of the pool
for a column read on its own, decompressed in parallel, and one for a column read beside
others. Those of all the columns read at once are no more together than the largest
basket allowed. Their values are taken in order and their bytes released, so memory
follows the output and not the tree; but a reader keeps the basket of each branch that a
batch ends inside of, for the next one. A window of baskets that are not compressed is
decoded on the calling thread: each is read where it was fetched, and nothing is copied
before its values are.

Offsets are checked **together**, then converted: they are in order, and the last is in
the basket, which says it of all. Only when that fails are they looked at one by one, to
say which is wrong. The loops left have no branches.

## Clusters

Cluster boundaries are in the tree as ranges (`fClusterRangeEnd`, `fClusterSize`), or
implied by the auto-flush setting; when that counts bytes, clusters are where the baskets
of every branch end together, as ROOT's own iterator deduces. `tree.clusters()` gives them as entry ranges whatever the origin.

## Split objects

Splitting turns a class into branches: one per member, recursively, bases included. A
`std::vector` of objects becomes a counter branch and one *jagged* branch per member.

```text
event.            (container)
├─ TNamed         (container, a base)
├─ event.fRun
├─ event.fHit     (container, a member)
│  ├─ event.fHit.fId
│  └─ event.fHit.fE[3]
hits_             (count)
├─ hits.fId[hits_]
└─ hits.fE[hits_][3]
```

Members read as columns need nothing more. Reading a class whole (a row with your
type in it) reads the branches of its members, then builds each entry's objects from
the values, following the class description. The number of objects is checked against
the members' own data **before** anything is made.

Writing follows ROOT to the byte: names, titles, types and the flags that ROOT 6.42
sets. A test compares the tree object with the one ROOT writes for the same class.

## Writing

Rows are buffered per branch, already in their stored form. At the end of a cluster,
each branch's buffer is cut into baskets of bounded size, compressed (a window at a time,
in parallel with `rayon`) and written in order; the
tree object is written last, in `finish`. Until then nothing refers to the baskets, so
a crash leaves a file without the tree rather than with half of one.

Extending a tree in an update reads the old tree object, checks that the branches are
the same, and writes it again with tables that hold the old baskets and the new: the
counts and tables change, `fAutoFlush` and the branches' `fCompress` become those of the
new entries, the index is dropped, and every other member stays. The table of references
gets a row for each new entry, of no object: ROOT finds a row by its entry, and `merge`
refuses a table shorter than its tree. Extending, merging and splitting read a stored tree with one module (`tree/stored.rs`), so what one
checks (baskets that hold all the entries, clusters that end with them) the others do.

A cluster that could not be written leaves the writer failed: it does not finish.
A writer dropped before `finish` writes nothing more, and its name stays taken: the
file's `finish` then fails, naming it, and a new file is left not closed, so that
`File::open` recovers what was finished (with `replace_on_finish`, it is removed).

`merge` and `compact` copy baskets as they are stored. Baskets in another file are
copied into the new one, and the branch no longer names that file. Baskets that a
tree's object keeps are written by `merge` as baskets of their own; `compact` keeps
them in the object, unless the tree keeps baskets in another file: it is then written
again, and they become baskets of their own. A branch with fewer entries than its tree
stays the tree's first; merged before a file that adds entries, it is refused, as is a
tree with a table of references after one without. Trees of Geant4's g4tools (ROOT 3's layout: counts as doubles,
basket places in 32 bits) keep their layout. A tree with a table of references
(`TBranchRef`) brings its file's process IDs, written after those of the files before
unless they are there, and each basket's long key says what is added to their numbers
(its pid offset).

## References

A tree's table of references (`TBranchRef`, made by `TTree::BranchRef`) says, for each
entry, which branches hold the objects that a `TRef` may name. `Tree::references(entry)`
reads that entry of the table, then each branch it names at that entry, as whole
objects, sub-branches of split objects included. The tables of the tree's friends are
searched after its own; a friend that cannot be opened or searched is reported in
`References::not_searched`, not an error of the call.
