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
use rhizoid_io::File;

let file = File::open("events.root")?;
let tree = file.tree("events")?;

println!("{}: {} entries, {} clusters", tree.name(), tree.num_entries(), tree.clusters().len());
for b in tree.branches() {
    match b.interpretation() {
        Ok(i) => println!("{:10} {i:20} {} -> {} bytes", b.name(), b.uncompressed_bytes(), b.compressed_bytes()),
        Err(e) => println!("{:10} not readable: {e}", b.name()),
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Opening a tree reads its description (branches and where every basket is) and no
data. A `Tree` is cheap to clone and can be shared between threads.

`interpretation()` says how a branch reads. A branch this version cannot read
gives an `Unsupported` error there, and the other branches are unaffected.
`tree.readable_branches()` lists every one that does read, sub-branches
included.

## One branch, typed

Name the type, check it once, read what you want:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::columnar::Jagged;

let file = rhizoid_io::File::open("events.root")?;
let tree = file.tree("events")?;

let x: Vec<f32> = tree.branch::<f32>("f32")?.read(..)?;           // a number
let p: Vec<[f32; 3]> = tree.branch::<[f32; 3]>("xyz")?.read(..)?;  // a fixed array
let pt = tree.branch::<Jagged<f32>>("jet_pt")?.read(0..100)?;      // a variable array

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
| `x[n]/F`, `vector<float>` | `Jagged<f32>` | `JaggedVec<f32>` |
| `s/C`, `string`, `TString` | `String` | `Vec<String>` |
| objects, nested collections | `Value` | `Vec<Value>` |

A mismatch is reported when the branch is opened, and says what the branch holds:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::ErrorKind;

let tree = rhizoid_io::File::open("events.root")?.tree("events")?;
let e = tree.branch::<f64>("jet_pt").unwrap_err();
assert_eq!(e.kind(), ErrorKind::TypeMismatch);
assert!(e.to_string().contains("holds Jagged<f32>"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## One branch, untyped

`read` gives a `Column` holding whatever the branch holds. It is what generic
tools (a converter, a viewer) use:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
use rhizoid_io::columnar::Column;

let tree = rhizoid_io::File::open("events.root")?.tree("events")?;
for name in ["f32", "xyz", "jet_pt"] {
    match tree.read(name, 0..10)? {
        Column::Values(a) => println!("{name}: {} {}", a.len(), a.type_name()),
        Column::Fixed { len, values } => println!("{name}: {len} {} each", values.type_name()),
        Column::Jagged { offsets, values } => {
            println!("{name}: {} entries, {} values", offsets.len() - 1, values.len());
        }
        Column::Strings(s) => println!("{name}: {} strings", s.len()),
        other => println!("{name}: {} objects", other.len()),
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
use rhizoid_io::File;

let tree = File::open("user.root")?.tree("t")?;
for b in tree.branches() {
    println!("{} ({}), {} sub-branches", b.name(), b.class_name(), b.branches().len());
}
let runs: Vec<i32> = tree.branch::<i32>("event.fRun")?.read(..)?;
assert_eq!(runs, [100, 101, 102, 103, 104]);

// A std::vector<Hit> is split into one jagged branch per member.
use rhizoid_io::columnar::Jagged;
let ids = tree.branch::<Jagged<i32>>("hits.fId")?.read(..)?;
assert_eq!(ids.get(2), Some(&[20, 21][..]));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

To read such a branch back as whole Rust objects, use a
[row with your class in it](user-classes.md#in-trees).

## Objects that are not split

Nested collections (`vector<vector<float>>`), strings in vectors, maps, and
classes written unsplit read as one `Value` per entry:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_unsplit.root"), "unsplit.root")?;
use rhizoid_io::{File, Value};

let tree = {
    let file = File::open("unsplit.root")?;
    let key = file.keys().find(|k| k.class_name() == "TTree").map(|k| k.name().to_owned());
    file.tree(&key.expect("a tree"))?
};
for b in tree.readable_branches() {
    if let Ok(reader) = tree.branch::<Value>(b.name()) {
        let values = reader.read(0..1)?;
        println!("{}: {}", b.name(), values[0].type_name());
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## What a read costs

Only the baskets that hold selected entries of the branch are fetched, with one
request, then decompressed. `read_stats` counts:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/uproot_trees.root"), "events.root")?;
let tree = rhizoid_io::File::open("events.root")?.tree("events")?;
tree.branch::<f32>("f32")?.read(0..1)?;
let s = tree.read_stats();
assert_eq!((s.requests, s.baskets), (1, 1));
println!("{} bytes read, {} decompressed", s.bytes_read, s.bytes_decompressed);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Chains

There is no `TChain`. Reading a list of files is a loop, or with rayon a parallel
iterator; a file is cheap to open. The
[cookbook](../cookbook/many-files.md) has both.
