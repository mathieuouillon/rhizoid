---
sidebar_position: 10
---

# User classes

`#[derive(Root)]`, the derive of a [row](typed-rows.md), gives a struct a ROOT class description: the same members,
the same types and the same **checksum** as ROOT computes for the C++ class. Files
written with it are read by ROOT with the class's dictionary, or without one (but
an older version beside a newer one may then be misread:
[reading other versions](#reading-other-versions)), and by uproot.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::{Named, Object};
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

/// class Hit : public TObject { Int_t fId; Float_t fE[3]; ClassDef(Hit, 1) };
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,                  // Int_t fId
    e: [f32; 3],              // Float_t fE[3]
}

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Run", version = 3, rename_all = "root")]
struct Run {
    #[root(base)]
    named: Named,
    number: i32,              // Int_t fNumber
    n: i32,                   // Int_t fN
    #[root(count = n)]
    pt: Vec<f32>,             // Float_t* fPt;  //[fN]
    tag: String,              // TString fTag
    #[root(std_string)]
    label: String,            // std::string fLabel
    ids: Vec<i32>,            // std::vector<int> fIds
    names: Vec<String>,       // std::vector<std::string> fNames
    hit: Hit,                 // Hit fHit
}

let run = Run {
    named: Named::new("r7", "run 7"),
    number: 7,
    n: 2,
    pt: vec![41.5, 20.25],
    tag: "physics".into(),
    label: "2026".into(),
    ids: vec![1, 2, 3],
    names: vec!["a".into()],
    hit: Hit { object: Object::default(), id: 42, e: [1.0, 2.0, 3.0] },
};

let f = FileWriter::create("run.root", WriteOptions::new())?;
f.put("run", &run)?;
f.finish()?;
let back: Run = File::open("run.root", ReadOptions::new())?.get("run")?;
assert_eq!(back.hit, run.hit);
assert_eq!(back.pt, run.pt);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Attributes

On the struct:

| Attribute | Default | Meaning |
|---|---|---|
| `class = "Name"` | the struct's name | the C++ class |
| `version = N` | 1 | `ClassDef`'s version, 1 to 16383 |
| `rename_all = "root"` | – | `event_number` is stored as `fEventNumber` |
| `crate = "path"` | `rhizoid_io` | where the crate is |

On a field:

| Attribute | Meaning |
|---|---|
| `base` | a base class: `Object`, `Named`, or another derived class; read from any depth of the bases |
| `rename = "fX"` | the stored name |
| `alias = "fOld"` | a name it is also read from; may be repeated |
| `count = n` | a `Vec` of numbers stored as a `//[fN]` array; `n` is an earlier `i32` field, and is written as the length of the `Vec` |
| `count = "nMuon"` | in a row: the counter branch of a `Vec` |
| `std_string` | a `String` stored as `std::string` instead of `TString` |
| `default` | in a row: `Default` when there is no such column |
| `skip` | not stored; `Default` when read |

Mistakes are compile errors at the place they are made, and all of them are
reported in one build.

## Members

Numbers, `bool`, `String`, `[T; N]` of numbers, `Vec` of numbers, strings or
classes, and other derived classes. A struct with members ROOT's class descriptions
have no place for here, such as an enum, is a record of an `RNTuple`, and is refused
elsewhere, with a message that names the member.

## One layout a version

A file describes a class once a version, so it has one layout for it. When the
members change, change `version`: writing the new ones under the old number, in
a file that has the old ones, is refused.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root, Debug, PartialEq)]
#[root(class = "Hit")]
struct Hit { id: i32 }

// The class with a member more, under the same number.
#[derive(Root)]
#[root(class = "Hit")]
struct Forgot { id: i32, e: f32 }

#[derive(Root, Debug, PartialEq)]
#[root(class = "Hit", version = 2)]
struct HitV2 { id: i32, e: f32 }

let f = FileWriter::create("hits.root", WriteOptions::new())?;
f.put("old", &Hit { id: 1 })?;
f.finish()?;

let f = FileWriter::update("hits.root", UpdateOptions::new()).expect("open");
let e = f.put("new", &Forgot { id: 2, e: 0.5 }).unwrap_err();
f.abort().expect("abort");
assert_eq!(e.kind(), ErrorKind::Unsupported);
println!("{e}");      // … has two layouts, with no such member in one and `e: float` in the other …

let f = FileWriter::update("hits.root", UpdateOptions::new())?;
f.put("new", &HitV2 { id: 2, e: 0.5 })?;
f.finish()?;
let file = File::open("hits.root", ReadOptions::new())?;
assert_eq!(file.get::<Hit>("old")?, Hit { id: 1 });
assert_eq!(file.get::<HitV2>("new")?, HitV2 { id: 2, e: 0.5 });
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

- Two structs that happen to share a name are two classes: name one of them with
  `class = "cal::Hit"`.
- A base is a `base` field at every version: the members of a base written as the
  struct's own, where the file or ROOT has the class with that base, are refused
  ([below](#reading-other-versions)), and so is a `base` field where the file has the
  base's members as the class's own. Other versions may move, add, remove or retype
  members.
- A class of ROOT's (`TAttLine`, `TParameter<double>`, …) at a version ROOT describes
  must have ROOT's layout: another is refused, as ROOT reads its own classes in its
  layout.
- The layout is what is stored, not how it is spelled: `std::vector<long>` in a file of
  ROOT and `Vec<i64>` are one, `Double32_t` and `f64` are two.
- A tree has one version of a class: write two trees, or an `RNTuple`.
- An `RNTuple` describes its own fields, and has what it likes, though its classes are
  in the file for what is put, copied or merged later.
- What was removed from a file leaves its description there, and keeps its number.
- `merge` and `copy_from` keep the bytes they copy, so they take a class only if both
  files describe it alike. If not, read what one has, and write it again.

## Reading other versions

A struct reads *any* version of its class. Members are matched by name:

- a member is looked for in the class, then in each base in turn, its own members
  before its bases; the first found is read (a derived class's member hides a base's,
  as in C++);
- a member the file does not have is zero or empty;
- a member the struct does not have is skipped;
- numbers convert between types: one that is out of range fails, a float is rounded to
  what the type holds, and any number but 0 is `true`;
- an array of another length is cut, or filled with zeros;
- `alias` follows a member that was renamed.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};

#[derive(Root)]
#[root(class = "Config", version = 1)]
struct ConfigV1 { threshold: f32, channels: i16, obsolete: bool }

#[derive(Root)]
#[root(class = "Config", version = 2)]
struct Config {
    #[root(alias = "threshold")]
    cut: f64,                 // renamed and widened
    channels: i32,            // widened
    comment: String,          // new
}

let f = FileWriter::create("old.root", WriteOptions::new())?;
f.put("config", &ConfigV1 { threshold: 12.5, channels: 64, obsolete: true })?;
f.finish()?;

let new: Config = File::open("old.root", ReadOptions::new())?.get("config")?;
assert_eq!((new.cut, new.channels, new.comment.as_str()), (12.5, 64, ""));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

So a field may read a member of a base: `#[root(rename = "fName")] name: String` in a
model of `TGeoVolume`, whose `fName` is in `TNamed`. A field of a type the member does
not convert to fails, the message naming the base: `rename` the field if it is meant
for another member. Written, that field would be a member of the struct's own class:
another layout than ROOT's. Writing it is refused, at any version, where the file (as
it was, or what was written or copied into it) or ROOT's own description has the class
with that base. Without the class's dictionary, ROOT would read the objects of one of
the two layouts empty. With the dictionary of the layout without the base, it would
lose the other's members of that base. Only with the dictionary of the layout with
the base does it read both right. The message names the member and the base. To write ROOT's layout,
give the struct its bases with `base` fields, each a class with its own `base` fields
down to `Object` or `Named`.

The reverse is refused too: a `base` field where the file has the class with that base's
members as its own (written by a program that declared them in the class). The message
names the base and the member. Write the base's members as fields of the struct's own,
as the file does, or write the class to another file or under another `class` name.

Other changes between versions are written as ROOT writes them; read such files in ROOT
with the class's dictionary. Without it, ROOT 6.42 lays the class out as its newest
version and reads an older one's members at the places of the older layout
(`TStreamerInfo::BuildOld`): where a member the two share lies elsewhere in the newest,
because a member or a base was added, removed or changed before it, the older version is
read wrong, in ROOT's own files too (`Hit` version 1 `{fId, fE}` beside version 2
`{fX, fId, fE}` reads version 1's `fId` as 0). With the dictionary of either version, ROOT
reads both right.

A dictionary may put schema rules in the files it writes (`#pragma read`): C++ code that
ROOT runs to turn an older version into the newest. rhizoid runs no C++: it reads each
object as the file describes its version, and `File::schema_rules` gives the rules'
text, to do by hand what they say.

## In trees {#in-trees}

A field of a row may be a user class, or a `Vec` of one. It is written as ROOT
splits it (one sub-branch per member; those of the objects in the items of a `Vec` too)
and read back whole:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::columnar::Jagged;
use rhizoid_io::objects::Object;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};
use rhizoid_io::tree::TreeOptions;

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
}

#[derive(Root)]
struct Event {
    run: i32,
    hits: Vec<Hit>,
}

let hit = |id| Hit { object: Object::default(), id, e: [0.5, 1.0, 1.5] };
let f = FileWriter::create("hits.root", WriteOptions::new())?;
let mut t = f.tree::<Event>("events", TreeOptions::new())?;
t.fill(&Event { run: 1, hits: vec![hit(1), hit(2)] })?;
t.fill(&Event { run: 1, hits: vec![] })?;
t.finish()?;
f.finish()?;

let tree = File::open("hits.root", ReadOptions::new())?.tree("events")?;

// Whole objects.
let first = tree.rows::<Event>()?.next().expect("an entry")?;
assert_eq!(first.hits, [hit(1), hit(2)]);

// Or one member, without reading the others.
let ids = tree.column::<Jagged<i32>>("hits.fId")?.read(..)?;
assert_eq!(ids.get(0), Some(&[1, 2][..]));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## In RNTuples {#in-rntuples}

The same rows go to an `RNTuple`. There an object is a record field with a
sub-field for each member, as ROOT makes the field of a class, and a `Vec` of
objects is a collection of records:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::columnar::Jagged;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, WriteOptions};
use rhizoid_io::ntuple::RNTupleOptions;

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    id: i32,
    e: [f32; 3],
    #[root(std_string)]
    layer: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    best: Hit,
    hits: Vec<Hit>,
}

let hit = |id| Hit { id, e: [0.5, 1.0, 1.5], layer: "inner".into() };
let event = Event { run: 1, best: hit(7), hits: vec![hit(1), hit(2)] };
let f = FileWriter::create("hits.root", WriteOptions::new())?;
let mut nt = f.rntuple::<Event>("events", RNTupleOptions::new())?;
nt.fill(&event)?;
nt.finish()?;
f.finish()?;

let nt = File::open("hits.root", ReadOptions::new())?.rntuple("events")?;
assert_eq!(nt.rows::<Event>()?.next().expect("an entry")?, event);

// One member, without reading the others.
assert_eq!(nt.column::<i32>("best.fId")?.read(..)?, [7]);
let ids = nt.column::<Jagged<i32>>("hits._0.fId")?.read(..)?;
assert_eq!(ids.get(0), Some(&[1, 2][..]));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A member may be anything a [field](typed-rows.md#fields) may, and the class may have
base classes (the sub-fields `:_0`, `:_1`, …). An `RNTuple` has no field for a
`TString`, nor for an array behind a pointer: a `String` is a `std::string` there,
and a counted `Vec` a `std::vector`; the record then differs from the class, and has
no checksum of it. Atomic, bitset, `Option`, `Owned` and enum (`std::variant`)
members, and collections, arrays, pairs, tuples, optional values and pointers of them
(`Vec<Owned<T>>`, `[AtomicI32; 3]`, `Owned<E>`), are named as ROOT's dictionary names
them, with the class's checksum. What ROOT makes no dictionary for (`Vec<AtomicI32>`,
`Vec<Option<Owned<T>>>`, an array holding an `Owned`) and arrays of arrays leave the
record with no checksum. A class with a `TNamed`
base is refused when the writer is made.

### Variants

An enum that derives `Root` is a `std::variant` field: its variants are the
alternatives, in order, and each holds one value, of any type a field may have.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, Value, WriteOptions};
use rhizoid_io::ntuple::RNTupleOptions;

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    id: i32,
}

/// std::variant<float, std::string, Hit>
#[derive(Root, Clone, Debug, PartialEq)]
enum Seed {
    Radius(f32),
    Label(String),
    Hit(Hit),
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    seed: Seed,
}

let events = [
    Event { run: 1, seed: Seed::Radius(0.5) },
    Event { run: 1, seed: Seed::Hit(Hit { id: 7 }) },
    Event { run: 2, seed: Seed::Label("none".into()) },
];
let f = FileWriter::create("seeds.root", WriteOptions::new())?;
let mut nt = f.rntuple::<Event>("events", RNTupleOptions::new())?;
nt.extend(&events)?;
nt.finish()?;
f.finish()?;

let nt = File::open("seeds.root", ReadOptions::new())?.rntuple("events")?;
let back = nt.rows::<Event>()?.collect::<rhizoid_io::Result<Vec<_>>>()?;
assert_eq!(back, events);

// Without the enum, an entry reads as what it holds.
let held = nt.column::<Value>("seed")?.read(..)?;
assert_eq!(held[0], Value::F32(0.5));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A variant is a field of an `RNTuple` only: a tree has no branch for one, and a row
with one is refused there. Reading an `RNTuple` whose variant has other
alternatives than the enum is a `TypeMismatch`. ROOT reads the field as the
`std::variant` it names, given the classes among its alternatives.

## Checking against your C++ class

The checksum ROOT compares is in the description. Print both and compare:

```rust
use rhizoid_io::Root;

#[derive(Root)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit { id: i32 }              // Int_t fId

println!("{:#x}", Hit::streamer_info()?.checksum());
# Ok::<(), rhizoid_io::Error>(())
```

and in ROOT, `TClass::GetClass("Hit")->GetCheckSum()`. When they match, ROOT
reads your objects without a warning. `rhizoid streamers file.root -c Hit` prints
the description a file holds.
