---
sidebar_position: 5
---

# Reading trees

## Opening and describing

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions};

let file = File::open("events.root", ReadOptions::new())?;
let tree = file.tree("events")?;

println!("{}: {} entries, {} clusters", tree.name(), tree.len(), tree.clusters().len());
for b in tree.branches() {
    match b.field_type() {
        Ok(ty) => println!("{:10} {ty:20} {} -> {} bytes", b.name(), b.uncompressed_bytes(), b.compressed_bytes()),
        Err(e) => println!("{:10} not readable: {e}", b.name()),
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Opening a tree reads its description (branches and where every basket is) and no
data. A `Tree` is cheap to clone and can be shared between threads.

`field_type()` says what a branch holds, as the type of a [row](typed-rows.md)'s field:
`Vec<f32>`, for example. A branch this version cannot read
gives an `Unsupported` error there, and the other branches are unaffected.
`tree.readable_branches()` lists every one that does read, sub-branches
included. It leaves out the branches that hold none of the tree's entries
(`tree.holds_none_of(branch)`): switched off when the tree was copied, or
added after it was filled. Read alone, such a branch gives only an empty
selection, and says why any other is refused; in an object read whole, its
member is left out, with a diagnostic, as ROOT reads nothing into it.
`merge` refuses such a tree. A chain reads each file's tree as it is: a
branch on in one file and off in another is refused at the file where it
is off, saying why.

## One branch, typed

Name the type, check it once, read what you want:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions};

let file = File::open("events.root", ReadOptions::new())?;
let tree = file.tree("events")?;

let x: Vec<f32> = tree.column::<f32>("f32")?.read(..)?;           // a number
let p: Vec<[f32; 3]> = tree.column::<[f32; 3]>("xyz")?.read(..)?;  // a fixed array
let pt = tree.column::<Vec<f32>>("jet_pt")?.read(0..100)?;         // a variable array

assert_eq!((x.len(), p.len(), pt.len()), (1001, 1001, 100));

// Jagged data is flat: all the values, and where each entry starts.
assert_eq!(pt.offsets().len(), 101);
for (entry, jets) in pt.iter().enumerate() {
    assert_eq!(jets.len(), entry % 4);
}
let total: f32 = pt.values().iter().sum();
println!("{total}");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Branch | Type to ask for | What you get |
|---|---|---|
| `x/F` | `f32` | `Vec<f32>` |
| `x[3]/F` | `[f32; 3]` | `Vec<[f32; 3]>` |
| `x[n]/F`, `vector<float>` | `Vec<f32>` | `JaggedVec<f32>` |
| `s/C`, `string`, `TString` | `String` | `Vec<String>` |
| objects, nested collections | `Value` | `Vec<Value>` |
| a split object (`event.`) | `Value` | `Vec<Value>`: the object of each entry |
| the count of a split collection (`tracks`) | `i32`, or `Value` | the counts, or the items of each entry |

The type is what one entry holds. Lists come back as a `JaggedVec`, one slice for each
entry; lists of arrays (`x[n][3]/F`, listed as `Vec<f32> (×3)`) read flat, as `Vec<f32>`.

Any branch reads as `Value` too, one an entry; but a split object of ROOT 3's style
(`TTree::BranchOld`), which holds nothing of its own, reads only by its sub-branches. A branch says what to ask for:
`tree.find_branch("tracks")` shows `tracks: i32 (counts), or Value (its Track items)`.

A mismatch is reported when the branch is opened, and says what the branch holds:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{ErrorKind, File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let e = tree.column::<f64>("jet_pt").unwrap_err();
assert_eq!(e.kind(), ErrorKind::TypeMismatch);
assert!(e.to_string().contains("holds Vec<f32>"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Several branches at once

`read_columns` reads several, each as its own type, after checking every type:

```rust
# let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root");
use rhizoid_io::{File, ReadOptions};

let tree = File::open(path, ReadOptions::new())?.tree("events")?;
let (x, pt) = tree.read_columns::<(f32, Vec<f32>)>(["f32", "jet_pt"], 0..100)?;
assert_eq!((x.len(), pt.len()), (100, 100));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`println!("{tree}")` lists the branches, with the type to ask for to read each.

## One branch, untyped

`read` gives a `Column` holding whatever the branch holds. It is what generic
tools (a converter, a viewer) use:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::columnar::Column;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
for name in ["f32", "xyz", "jet_pt"] {
    match tree.read(name, 0..10)? {
        Column::Values(a) => println!("{name}: {} {}", a.len(), a.type_name()),
        Column::Fixed { len, values } => println!("{name}: {len} {} each", values.type_name()),
        Column::Jagged { offsets, values } => {
            println!("{name}: {} entries, {} values", offsets.len() - 1, values.len());
        }
        Column::Strings(s) => println!("{name}: {} strings", s.len()),
        // Lists, records, objects: nested columns.
        other => println!("{name}: {} entries", other.len()),
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Split objects

When ROOT *splits* a class it makes one branch per member: a branch `event.` of
class `UserEvent` gets sub-branches `event.fRun`, `event.fHit.fId`, and so on.
They read like any other branch, by the names ROOT gives them:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_user_tree.root"), "user.root")?;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("user.root", ReadOptions::new())?.tree("t")?;
for b in tree.branches() {
    println!("{} ({}), {} sub-branches", b.name(), b.class_name(), b.branches().len());
}
let runs: Vec<i32> = tree.column::<i32>("event.fRun")?.read(..)?;
assert_eq!(runs, [100, 101, 102, 103, 104]);

// A std::vector<Hit> is split into one jagged branch per member.
let ids = tree.column::<Vec<i32>>("hits.fId")?.read(..)?;
assert_eq!(ids.get(2), Some(&[20, 21][..]));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

To read such a branch back as whole Rust objects, use a
[row with your class in it](user-classes.md#in-trees).

### Branches of one name

A split object in a branch named without a trailing dot (`t->Branch("a", &obj)`)
names its sub-branches without its own name: `fX`, `TObject`, `fUniqueID`. Two such
objects, or each member's `TObject`, give branches of one name. A name finds the first,
looked for as uproot does: among the tree's branches, then among each one's
sub-branches before theirs. Every branch is also found by its path, its parents' names
and its own joined by `/`, as uproot names it (`b/fX`, `ChannelSet/BLM1/TObject`). Names
joined by `/` that are no path are looked for as uproot does, each within the one
before at any depth (`BLM1/TObject`); after a leading `/`, the first is of the top
level alone. `Branch::unique_name` gives the name that reads each branch, which
listings and reader columns show: its own for the first of a name, its path for the
others. Two siblings of one name, whose paths are alike, read by their class
(`hits.BitsHit::fBits`); a name still taken is numbered (`b/fX#2`). Across a chain,
read by path: which branch a bare name finds is each file's.

```rust
use rhizoid_io::{File, ReadOptions};

let file = File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_twin_names.root"), ReadOptions::new())?;
let tree = file.tree("t")?;
// `a` and `b` are both split objects with a member `fX`.
assert_eq!(tree.column::<i32>("fX")?.read(..)?, [0, 1, 2, 3]);
assert_eq!(tree.column::<i32>("b/fX")?.read(..)?, [100, 101, 102, 103]);
assert_eq!(tree.find_branch("b/fX").map(|b| b.unique_name()), Some("b/fX"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Objects that are not split

Nested collections (`vector<vector<float>>`) and strings in vectors read untyped as
nested columns, lists of lists. Maps and classes written unsplit read as one `Value` per
entry, and any branch does when asked for as one. An entry of a map is a pair, an object
of class `pair<K,V>` with members `first` and `second`, wherever the map is: split, unsplit,
in an object, or a `TMap`.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_unsplit.root"), "unsplit.root")?;
use rhizoid_io::{File, ReadOptions, Value};

let tree = {
    let file = File::open("unsplit.root", ReadOptions::new())?;
    let key = file.keys().find(|k| k.class_name() == "TTree").map(|k| k.name().to_owned());
    file.tree(&key.expect("a tree"))?
};
for b in tree.readable_branches() {
    let values = tree.column::<Value>(b.name())?.read(0..1)?;
    println!("{}: {}", b.name(), values[0].type_name());
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A `TClonesArray` that is not split reads as a `Vec` of a struct that derives `Root`, in a
row: `hits: Vec<Hit>`, or `Vec<Option<Hit>>` if it has empty slots. Branches of one whole
object of ROOT's classes (`TBranchObject`) read as objects.

## What a read costs

Only the baskets that hold selected entries of the branch are fetched, with one
request, then decompressed. Several branches read together from a remote file are
[one request too](remote-files.md#one-request-a-batch). `read_stats` counts:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
tree.column::<f32>("f32")?.read(0..1)?;
let s = tree.read_stats();
assert_eq!((s.requests, s.baskets), (1, 1));
println!("{} bytes read, {} decompressed", s.bytes_read, s.bytes_decompressed);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Aliases, friends and the index

A tree may carry more than branches. rhizoid reads what ROOT recorded, and leaves its
use to you:

- `tree.aliases()` gives the names set with `TTree::SetAlias` and the formulas they
  stand for, as text (`"pt*pt"`): rhizoid does not evaluate them.
- `tree.friends()` names the trees added with `TTree::AddFriend`, and the file each is
  in. A friend is a tree of as many entries: open it, and read both over the same
  entries. `tree.references(entry)` opens the friends itself, to search their
  tables of references as ROOT does.
- `tree.index()` is the index built with `TTree::BuildIndex`:
  `index.entry(run, event)` is the entry that holds them.

```rust
# let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_extras.root");
use rhizoid_io::{File, ReadOptions};

let file = File::open(path, ReadOptions::new())?;
let tree = file.tree("events")?;
assert_eq!(tree.alias("heavy"), Some("pt>15"));

let friend = file.tree(tree.friends()[0].tree())?;
assert_eq!(friend.len(), tree.len());

let index = tree.index().expect("an index");
let entry = index.entry(2, 4).expect("run 2, event 4");
assert_eq!(tree.column::<i32>("event")?.read(entry..entry + 1)?, [4]);
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Chains

A `Chain` reads the trees of several files as one, like ROOT's `TChain`: its entries
are those of the first file, then of the second, and so on. It reads as a tree does:
a branch, a reader of batches, typed rows.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{FileWriter, ReadOptions, Root, TreeOptions, WriteOptions};
use rhizoid_io::Chain;

#[derive(Root)]
struct Event {
    run: i32,
}

for (run, name) in [(1, "run1.root"), (2, "run2.root")] {
    let f = FileWriter::create(name, WriteOptions::new())?;
    let mut t = f.tree::<Event>("Events", TreeOptions::new())?;
    t.extend(&[Event { run }, Event { run }, Event { run }])?;
    t.finish()?;
    f.finish()?;
}

let chain = Chain::open(["run1.root", "run2.root"], "Events", ReadOptions::new())?;
assert_eq!(chain.num_entries()?, 6);
// Entries 2..4 are the last of the first file and the first of the second.
assert_eq!(chain.column::<i32>("run")?.read(2..4)?, [1, 2]);
for batch in chain.reader().projection(["run"]).build()? {
    println!("{} entries", batch?.len());
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`Chain::glob("run*.root", "Events", ReadOptions::new())` finds the files by a pattern.
Each file is opened with the `ReadOptions` given (its strictness, limits and
decoders); the first is opened when the chain is made, and names the branches and their types; the others as
they are reached, and few are kept open. What needs to know how many entries there are,
such as `num_entries`, opens each once. A file that holds a branch with another type is
an error when its entries are read; a field of a row with `#[root(default)]` may be in
some of the files only.

`Chain::new` takes trees you opened yourself, and `Chain::from_fn` opens them with a
function of yours, from any source. `RNTupleChain` is the same for `RNTuple`s.
To read many files *independently*, in parallel, see the
[cookbook](../cookbook/many-files.md).
