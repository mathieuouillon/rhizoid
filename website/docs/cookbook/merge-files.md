---
sidebar_position: 10
---

# Merge files

Jobs leave a file each. `merge` makes one of them: the trees and the `RNTuple`s of one path
become one, the entries of each file after those of the files before it. Baskets and pages
are copied as they are stored, so it takes the time of a copy.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, MergeOptions, ReadOptions, Repeated, TreeOptions, WriteOptions};

for job in 0..4 {
    let f = FileWriter::create(format!("job{job}.root"), WriteOptions::new())?;
    f.put_tree("Events", [("job", vec![job; 25].into())], TreeOptions::new())?;
    f.finish()?;
}
let jobs = (0..4).map(|job| format!("job{job}.root"));
rhizoid_io::merge(jobs, "all.root", MergeOptions::new())?;
assert_eq!(File::open("all.root", ReadOptions::new())?.tree("Events")?.len(), 100);

// What to do about the other objects that several files have.
let options = MergeOptions::new().repeated(Repeated::Cycles);
rhizoid_io::merge(["job0.root", "job1.root"], "two.root", options)?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

From a shell: `rhizoid merge all.root job*.root`.

- **Histograms are not added**: that is a histogram library's job. An object that several
  files have is refused, unless it is the same in all of them. `Repeated::First` keeps the
  first, `Repeated::Cycles` all of them, as `h;1`, `h;2`, ….
- Trees must have the same branches, and `RNTuple`s the same fields (`InvalidInput`).
  Branches may have other titles (`TBranch::SetTitle`): the first file's are kept, as
  `hadd` keeps them.
- An `RNTuple`'s attribute sets are merged as ROOT's `hadd` merges them: one set of each
  name, whose ranges are moved by the entries of the files before.
  - A set whose fields and columns are the same in every file is copied, its pages as
    they are stored.
  - A set of other fields in some files is read and written again, of all their fields.
    The entries of a file whose set lacks a field take its default value (zero,
    empty). They are held in memory until the merged file is written, as `hadd` holds
    them.
  - Refused: a missing field whose default only C++ knows (a class, a `std::variant`:
    `Unsupported`), a field of one name and two types (`InvalidInput`), and one rhizoid
    would write otherwise than it is stored (a float of fewer bits, an enum:
    `Unsupported`).
  - Which sets are written again is known first, from the anchors, headers and footers
    of every file. A set that a file lacks still counts that file's entries, which ROOT
    6.42's `hadd` does not.
- A class that two files have at the same version must be described alike in both
  (`Unsupported`): [one layout a version](../guides/user-classes.md#one-layout-a-version).
- A file that is damaged, truncated or not closed is refused, and named; nothing is
  written then.
- A tree's index is left out, as it is of the entries of one file. A tree that holds
  another, in its user info, is refused (`Unsupported`); a tree in a list is copied, with
  its baskets.
- The merged file holds all its data, as ROOT's `hadd` writes it: baskets that a
  branch keeps in another file (`TBranch::SetFile`) are copied into it, the other file
  read as `MergeOptions::read` allows
  ([files a tree names](../guides/untrusted-files.md#files-a-tree-names)); baskets that
  a tree's object keeps (`AutoSave`, a tree filled in memory) become baskets of their
  own; an `RNTuple`'s blobs are in keys of ROOT's default size. Trees of Geant4's
  g4tools merge too, and keep their layout.
- A tree's table of references (`TBranchRef`) merges as `hadd` merges it: each tree
  brings its file's processes (`TProcessID`s), written after those before, unless they are there. Trees
  without a table may follow. A tree with a table after one without is refused
  (`Unsupported`): `hadd` writes a table that ROOT finds for no entry, or reads in the
  wrong basket.
- References (`TRef`, `TRefArray`) in objects name the objects they did, as with `hadd`:
  the processes they name are written, each once, and their numbers in the objects
  changed. A reference to an object of a process that its file has not names nothing, as
  there; a tree with a branch of `TRef` or `TRefArray`, of a file without any process, is
  refused (`Unsupported`) where there are others. One with collections of them, or
  pointers to them, is copied, as these may be empty: references in them whose process is
  lost may name other objects. A merged tree is the first file's, with its user info:
  references to these name them still, and those to the trees of the files after name
  nothing. An object that is not all decoded, or a tree with one in its user info, is
  refused (`Unsupported`) if it may name one whose number changes: give the file of that
  tree first, or take the object out of the tree with ROOT. So is a tree with one that
  names a class or an object by its place in the tree's key (of two pointers to objects of
  one class, the second does), if the place changes. A pointer from such an object to a
  branch, a leaf or the user info list of the tree is not noticed, as its number is like
  any small integer: ROOT may then read another object or nothing. A number that happens
  to equal another such place is taken for a pointer, so an object with a large table of
  integers, in a tree of very few branches, may be refused: take it out of the tree with
  ROOT, and write it under a key of its own. `copy_from` does the same, and refuses a tree
  with references if its file's processes have other numbers in the new file: copy that
  tree first.
- A branch with fewer entries than its tree (filled alone) keeps them as the tree's first
  when no later file adds entries. Otherwise it is refused (`Unsupported`): `hadd` would
  merge it so that ROOT reads values past its last basket.
- An `RNTuple` whose schema was extended (fields added after the first entries) merges, the
  entries of each file before its fields were added reading as zeros and empty.
- To read several files as one without writing them, use a
  [chain](../guides/reading-trees.md#chains).

`copy_from` copies one object, tree, `RNTuple` or directory, the same way:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# let f = FileWriter::create("all.root", WriteOptions::new())?;
# f.put_tree("Events", [("x", vec![1, 2].into())], TreeOptions::new())?;
# f.finish()?;
use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};

let all = File::open("all.root", ReadOptions::new())?;
let f = FileWriter::create("events.root", WriteOptions::new())?;
f.copy_from(&all, "Events")?;
f.finish()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
