---
sidebar_position: 7
---

# Typed rows

A row type describes one entry: a struct that derives `Root`, or a tuple. The same type
reads trees and `RNTuple`s, and writes both.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions, Root};

#[derive(Root)]
struct Event {
    i32: i32,
    xyz: [f32; 3],
    #[root(rename = "jet_pt")]
    jets: Vec<f32>,
}

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let mut n = 0;
for event in tree.rows::<Event>()? {
    let event = event?;
    n += event.jets.len();
}
assert_eq!(n, 1500);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`rows` checks every field against its branch before anything is read. After that,
only I/O and malformed data can fail, entry by entry. Rows are read a cluster at a
time underneath, so iterating is not one read per entry.

## Fields

| Field type | Reads | Writes to a tree | Writes to an RNTuple |
|---|---|---|---|
| `bool`, `i8` … `u64`, `f32`, `f64` | a number | `x/F` | `float`, `std::int32_t`, … |
| `[T; N]` | a fixed array | `x[N]/F` | `std::array<T, N>` |
| `Vec<T>` of numbers | a variable array | `x[n_x]/F` behind a counter | `std::vector<T>` |
| `Vec<Vec<T>>` of numbers | arrays of arrays | a branch of `std::vector<std::vector<T>>`, kept whole | `std::vector<std::vector<T>>` |
| `String` | a string | `x/C` | `std::string` |
| a struct that derives `Root` | a split or unsplit object, a record | a split branch | a record of its members |
| `Vec` of one | a collection of objects | a split collection (kept whole if a member is an array behind a counter) | a collection of records |
| an enum that derives `Root` | a `std::variant` of an RNTuple | no | a `std::variant` of its variants |
| `Vec<String>`, `Vec<Vec<String>>` | collections of strings | a branch of `std::vector<std::string>` (or of vectors of them), kept whole | `std::vector<std::string>`, … |
| `Vec<[T; N]>` of numbers | a variable array of arrays | `x[n_x][N]/F` behind a counter | `std::vector<std::array<T,N>>` |
| `Option<T>` | a `std::optional` of an RNTuple, or any `T` | no | `std::optional<T>` |
| `Owned<T>` (`columnar`) | a `std::unique_ptr` or a `std::optional` of an RNTuple, or any `T` | no | `std::unique_ptr<T>` |
| `AtomicBool`, `AtomicI8` … `AtomicU64` | a number, a `std::atomic` | no | `std::atomic<bool>`, `std::atomic<std::int32_t>`, … |
| `Bitset<N>` (`columnar`) | a `std::bitset<N>`, a fixed array of `bool` | no | `std::bitset<N>` |
| `BTreeMap<K, V>`, `HashMap<K, V>` | a map | a split `std::map`, `std::unordered_map` | `std::map<K,V>`, `std::unordered_map<K,V>` |
| `BTreeSet<T>`, `HashSet<T>` | a set, or a list | a branch of `std::set`, `std::unordered_set`, kept whole | `std::set<T>`, `std::unordered_set<T>` |
| `(A, B)` | a pair | a split `std::pair` | `std::pair<A,B>` |
| `(A, B, C)`, … | a tuple | a split `std::tuple`; not in an object or a collection that is kept whole | `std::tuple<A,B,C>` |
| `Vec` of a pair or a tuple | a collection of these | a split collection | `std::vector<std::pair<A,B>>` |
| `Vec` of a map, of a set, of a `Vec` of records or pairs | collections of these | a branch of the `std::vector`, kept whole | `std::vector` of these |
| `Vec` of an `Option`, of an enum | collections of these | no | `std::vector` of these |
| `Value` | any object | no | no |

Any of these nest in any other, to any depth, in an `RNTuple`: `Option<Vec<Option<Hit>>>`,
`BTreeMap<(i32, i32), Vec<f32>>`. A tuple's members are the fields `_0`, `_1`, …:
`"pair._1"` reads the second of each entry. What a tree has no branch for is refused when
its writer is made; what is no field at all is a compile error that says what can be.
Nesting ends: a type that holds itself (`next: Owned<Self>`) is a compile error that
says so, and types that hold one another in a cycle (`A` a `Vec<B>`, `B` an `Owned<A>`)
are refused by the compiler (E0275, "overflow evaluating the requirement `A: Element`")
at each field on the way round; raising the recursion limit it suggests does not help.

ROOT reads a tree's branch of `std::vector<std::vector<T>>` once it has a dictionary
for the collection, as for one it wrote itself: in a macro,
`gInterpreter->GenerateDictionary("vector<vector<float> >", "vector")`. An `RNTuple`
needs none.

## Attributes

| Attribute | Meaning |
|---|---|
| `#[root(rename = "Muon_pt")]` | the branch or field name, when it is not the field's |
| `#[root(count = "nMuon")]` | the counter branch a `Vec` is written with |
| `#[root(alias = "pt")]` | another name it is read from; may be repeated |
| `#[root(default)]` | `Default` when what is read does not have it |
| `#[root(skip)]` | not stored; `Default` when read |
| `#[root(crate = "path")]` | where `rhizoid_io` is, for re-exports |

A row and a [class](user-classes.md) are the same derive: the attributes of a class work
in a row, and a row type can be a field of another.

### Files that differ

A row reads numbers of its own types or narrower ones, whose values all fit (`f32` as
`f64`, `u8` as `i32`). An `Option` reads what every entry has as `Some`. A field with
`default` may be missing from what is read, so one row type reads files of several years:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};
use rhizoid_io::tree::TreeOptions;

#[derive(Root)]
struct Event2024 { run: i32, met: f32 }

#[derive(Root, Debug, PartialEq)]
struct Event {
    run: i64,
    #[root(alias = "met")]
    pf_met: f64,
    #[root(default)]
    trigger: Option<String>,    // not in 2024
}

let f = FileWriter::create("2024.root", WriteOptions::new())?;
let mut t = f.tree::<Event2024>("Events", TreeOptions::new())?;
t.fill(&Event2024 { run: 1, met: 12.5 })?;
t.finish()?;
f.finish()?;
let mut rows = File::open("2024.root", ReadOptions::new())?.tree("Events")?.rows::<Event>()?;
let first = rows.next().expect("an entry")?;
assert_eq!(first, Event { run: 1, pf_met: 12.5, trigger: None });
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Several `Vec` fields may share one counter, as ROOT trees often do. Then their
lengths must agree in every entry, which `fill` checks:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, WriteOptions};
use rhizoid_io::tree::TreeOptions;

#[derive(Root)]
struct Muons {
    #[root(rename = "Muon_pt", count = "nMuon")]
    pt: Vec<f32>,
    #[root(rename = "Muon_charge", count = "nMuon")]
    charge: Vec<i32>,
}

let f = FileWriter::create("muons.root", WriteOptions::new())?;
let mut t = f.tree::<Muons>("Events", TreeOptions::new())?;
t.fill(&Muons { pt: vec![41.5, 20.0], charge: vec![1, -1] })?;
let wrong = t.fill(&Muons { pt: vec![1.0], charge: vec![] }).unwrap_err();
assert_eq!(wrong.kind(), ErrorKind::InvalidInput);   // this row is not written
t.finish()?;
f.finish()?;

let tree = File::open("muons.root", ReadOptions::new())?.tree("Events")?;
assert_eq!(tree.len(), 1);
assert_eq!(tree.column::<i32>("nMuon")?.read(..)?, [2]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Tuples

Tuples of up to 16 fields are rows too, with the names given when reading:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions};

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
for row in tree.rows_of::<(i32, Vec<f32>)>(["i32", "jet_pt"])? {
    let (i, jets) = row?;
    assert!(jets.len() < 4, "{i}");
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

And when writing:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::prelude::*;

let f = FileWriter::create("pairs.root", WriteOptions::new())?;
let options = TreeOptions::new().column_names(["run", "x"]);
let mut t = f.tree::<(i32, f64)>("t", options)?;
for i in 0..10 {
    t.fill(&(1, f64::from(i)))?;
}
t.finish()?;
f.finish()?;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Some rows

Rows go through the same reader, so selections, limits and batch sizes apply:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::{File, ReadOptions, Root};

#[derive(Root)]
struct E { i32: i32 }

let tree = File::open("events.root", ReadOptions::new())?.tree("events")?;
let rows: Vec<E> = tree.reader().selection(100..).limit(5).rows::<E>()?.collect::<Result<_, _>>()?;
assert_eq!(rows.len(), 5);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Rows or columns?

Rows are read from columns, and written to them: both cost little more than the columns
themselves. What rows add is a `Vec` or a `String` allocated for each such field of each
entry. Use rows where the code is clearer and columns where the time goes.
