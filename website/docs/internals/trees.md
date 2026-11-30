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
  own records, not compressed.
- `TLeafC` strings have a one-byte length, or 255 and four bytes.
- A counter may be shared by several branches, and a collection may be nested in
  another, whose counts are yet another branch.

### Straight into columns

Values are big-endian on disk. Earlier versions decoded each basket to a vector and
concatenated; now selected entries are decoded **straight into the final column**,
reserved once from the number of entries and the compressed size (never more than 16
times what is stored, since the entry count is the file's word). What a read decodes
to is counted against a budget ([safety](safety.md)). On ROOT's own files
this took jagged reads from 39 to 16 ms with LZ4 and from 56 to 35 ms with zlib, with
a peak of 25 MiB. Baskets are decoded one at a time, and their bytes released, so
memory follows the output and not the tree.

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
each branch's buffer is cut into baskets of bounded size, compressed and written; the
tree object is written last, in `finish`. Until then nothing refers to the baskets, so
a crash leaves a file without the tree rather than with half of one.

Extending a tree in an update reads the old tree object, checks that the branches are
the same, and writes a new object whose tables hold the old baskets and the new.
