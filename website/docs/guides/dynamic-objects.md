---
sidebar_position: 4
---

# Dynamic objects

Every object in a ROOT file can be decoded without knowing its class in advance,
because the file describes its classes. The result is a `DynObject`: members by
name, with their values.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::File;

let file = File::open("hists.root")?;
let obj = file.get_dyn("h1d")?;

assert_eq!(obj.class(), "TH1D");
assert_eq!(obj.version(), 3);

// Members are found through base classes: fTitle is TNamed's.
assert_eq!(obj.str("fTitle")?, "a TH1D");
println!("{} entries", obj.f64("fEntries")?);

// A member may be an object.
let axis = obj.member("fXaxis")?.as_object().expect("an axis");
println!("{} bins", axis.f64("fNbins")?);

// Or an array.
let cells = obj.member("fArray")?.as_array().expect("an array");
println!("{} cells of {}", cells.len(), cells.type_name());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Walking an object

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{DynObject, File, Value};

fn print(obj: &DynObject, depth: usize) {
    for base in obj.bases() {
        println!("{:depth$}[{} v{}]", "", base.class(), base.version());
        print(base, depth + 2);
    }
    for (name, value) in obj.members() {
        match value {
            Value::Object(o) => {
                println!("{:depth$}{name}: {}", "", o.class());
                print(o, depth + 2);
            }
            Value::List(items) => println!("{:depth$}{name}: {} items", "", items.len()),
            Value::Array(a) => println!("{:depth$}{name}: [{}; {}]", "", a.type_name(), a.len()),
            other => println!("{:depth$}{name}: {other:?}", ""),
        }
    }
}

print(&File::open("hists.root")?.get_dyn("g")?, 0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

On the command line, `rhizoid dump hists.root:g` does this.

## Values

| `Value` | C++ member |
|---|---|
| `Null` | a null pointer; an array behind a pointer that is null though its count member is not 0 (a `TGeoMixture`'s `fNatoms`), written back as that null pointer |
| `Bool`, `I8` … `U64`, `F32`, `F64` | basic types (`Float16_t` and `Double32_t` are unpacked) |
| `String` | `TString`, `std::string`, `char*` |
| `Array` | an array of a basic type, fixed or counted, and `std::vector` of one |
| `List` | `TList`, `TObjArray`, `std::vector`, `std::set`, `std::map` … of other things |
| `Object` | an object, or a pointer to one |
| `Ref` | a pointer to an object [read before it, or around it](#objects-referred-to-more-than-once) |
| `Opaque` | [bytes only the class's own code understands](#opaque-members) |

Conversions that cannot fail silently: `as_f64`, `as_i64`, `as_str`, `as_array`,
`as_list`, `as_object`, each returning an `Option`. `DynObject::f64` and
`DynObject::str` are the same with an error that names the member.

## Class descriptions

The descriptions themselves can be listed:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_user.root"), "events.root")?;
use rhizoid_io::File;

let file = File::open("events.root")?;
for info in file.streamer_infos()? {
    println!("{} v{} (checksum {:#x})", info.class_name(), info.class_version(), info.checksum());
    for e in info.elements() {
        println!("    {} {}", e.type_name(), e.name());
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Building and writing one

Any class with a known description can be written from a dynamic object. Known
means described by the crate itself (ROOT's common classes), or by the file the
object was read from. Members are matched to the description by name, wherever
in the bases they belong; members you do not set are zero or empty.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{DynObject, File, FileWriter};

let note = DynObject::new("TNamed").with("fName", "note").with("fTitle", "built by hand");
let f = FileWriter::create("dyn.root")?;
f.put("note", &note)?;
f.finish()?;
assert_eq!(File::open("dyn.root")?.get_dyn("note")?.str("fTitle")?, "built by hand");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Objects that were read, from a key or from a tree's entries (whole, split or in a
collection), keep their file's descriptions, so a class this crate has never heard of
can be copied:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_user.root"), "events.root")?;
use rhizoid_io::{File, FileWriter};

let mut event = File::open("events.root")?.get_dyn("ev0")?;
assert_eq!(event.class(), "UserEvent");
event.set("fRun", 4242);

let f = FileWriter::create("edited.root")?;
f.put("ev0", &event)?;
f.finish()?;
let back = File::open("edited.root")?.get_dyn("ev0")?;
assert_eq!(back.f64("fRun")?, 4242.0);
assert_eq!(back.str("fTag")?, event.str("fTag")?);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A file may describe a class with two layouts at one version (two builds of a class
without a `ClassDef`, merged). Each object is read with the layout its checksum names,
keeps it (`DynObject::layout_checksum`), and is written with it again. An object that
names none, of such a class, is refused (`Unsupported`), naming both layouts.

For a class you own, a struct with
[`#[derive(Root)]`](user-classes.md) is better: the compiler checks it.

## Opaque members

Some classes have streamers written by hand in C++, whose bytes their
description does not cover. ROOT records how many bytes such a member has, so
rhizoid keeps them, unread, as `Value::Opaque { class, bytes }`, and goes on with
the next member. A [decoder](#classes-with-hand-written-streamers) reads them.

`bytes` is an `Undecoded`, read as a `[u8]`. Written back, the bytes hold what they
did, wherever the object goes: ROOT names a class once in a key and then says it by
its place, and rhizoid writes the new place. A pointer to another object is such a
number too, but looks like any integer. If the number is the place of an object of the
key, the value is written only where that object has not moved, and refused
(`Unsupported`) elsewhere, though it may be an integer, or a piece of other data: copy
the key with `copy_from`, or register a decoder. Bytes of your own are made with
`.into()` from a `Vec<u8>`, and are refused if they say a class by its place, as nothing
says which.

The object of a key is kept as its bytes too, if the file does not describe its class,
or if that has a hand-written streamer rhizoid has no decoder for:
`file.get::<Value>(name)` gives `Value::Opaque`, with a diagnostic, and walking the
file does not stop there. `get_dyn` and typed models refuse it, saying why. Its bytes
are laid out for its key: `copy_from`, `compact` and `merge` copy the key as it is. All
three refuse it if it may hold a tree (it names a class of branches), whose
baskets would stay behind; `copy_from` and `merge`, if its file has processes
(`TProcessID`s) that have other numbers in the new file, as a reference in it
may name one. Copied first, into a new file, it brings them with their numbers.

## Classes with hand-written streamers

A decoder reads such a class: what its `Streamer` wrote, from its first byte,
to a `Value`. Register it with the options the file is opened with. It reads the
objects of its class wherever their streamer wrote them: the object of a key, a
member or a base of another, an item of a collection, an object behind a pointer,
a tree branch that holds the class whole, a streamer field of an `RNTuple`; in
sync and async reads alike. Branches that hold an object's members one by one,
split or not, are read as the file describes the class, as ROOT wrote them.

```rust,no_run
use rhizoid_io::streamer::Decoders;
use rhizoid_io::{DynObject, ReadOptions, Value};

// `Point::Streamer` writes a header, then `x` and `y`; versions 1 and 2.
let decoders = Decoders::new().register_versions("Point", 1..=2, |r| {
    let header = r.read_header()?;
    let point = DynObject::new("Point")
        .with("x", r.read_f32()?)
        .with("y", r.read_f32()?);
    r.finish(header)?;
    Ok(Value::Object(Box::new(point)))
});
let file = ReadOptions::new().decoders(decoders).open("points.root")?;
let point = file.get_dyn("point")?;
# let _ = point;
# Ok::<(), rhizoid_io::Error>(())
```

The reader (`ObjectReader`) has the numbers ROOT writes (big-endian), strings, headers
(`read_header`, then `finish` to check the byte count; that of a header the object
starts with is checked anyway), the objects inside (`read_object`,
`read_whole`, `read_pointer`, `read_value`), read as their own decoders or
descriptions say, and the key's process-ID offset (`pid_offset`), which a
streamer that reads a process-ID index adds, as `TRef`'s does. Where the
object's end is known, the reader ends there. Where an object is expected
(a base, an `RNTuple` field, `read_object`), a decoder must return
`Value::Object`. An `Arc<Decoders>` can be shared by several options. With
`ReadOptions::deep_threads(true)`, a decoder may run on a `rhizoid-deep`
thread that a deep read starts
([untrusted files](untrusted-files.md#what-is-checked)): keep no state in
thread-locals.

`register_versions` limits a decoder to some versions of its class, read ahead
from the object's header: a class whose streamer writes no version first is
registered with `register`. A decoder declines an object by returning an
`Unsupported` error before reading any of its bytes (having looked at
`r.class()` or `r.remaining()`, say): the next decoder of the class reads it,
else the file's description where there is one (a member of a streamer of its
own is then kept as `Opaque`). After reading, the error keeps the object as
`Opaque` where its end is known (a member or an item with a byte count, an
object behind a pointer, a member of a streamer of its own). In a base, a tree
branch or an `RNTuple` field it fails the read, as any other error does; the
object of a key is treated as any key whose class cannot be decoded.

Built in (`Decoders::builtin`) are decoders of ROOT classes that files do not
describe as they are written (`TCanvas`, `TChainElement`, `TTime`, `TBtree`,
`TPointsArray3D`, `RooAbsBinning`, `RooLinkedList`, `RooRealVar`,
`RooRefArray`, `RooWorkspace::CodeRepo`), each at the versions its source
documents, and of KM3NeT's DAQ classes, with and without their namespace
(`JDAQPreamble`, `JDAQHit`, `JDAQKeyHit`, `JDAQSnapshotHit`, `JDAQTriggeredHit`,
`JDAQSummaryFrame`), of STAR's `StIOEvent`, `StTree` and `StBranch`, of
the `SmartRef` of nEXO's and JUNO's (`nEXO::SmartRef`, `JM::SmartRef`), each
as the experiment's own source writes it, and of MGDO's (GERDA's and
MAJORANA's) `MGTEvent` (version 9), `MGTWaveform` (5), `MGTClonesArray` (2)
and `MGTVDigitizerData` (1), as LEGEND's own reader reads them: the trees
of `MGTEvent`s read, with their waveforms' samples decoded into `fData`.
Another version of these four is an `Unsupported` error. `tail` is rhizoid's
name for the byte that ends an `MGTClonesArray`, whose meaning is not known.
MGDO's `MGTRun` and the `CalibrationCoefficient` of CAEN's CoMPASS have no
decoder: their layouts are not documented, and they are kept as their
bytes. `THashTable`, `TOrdCollection` and
`TSortedList` read as the collections they stream as. `TDatime`, `TBits` and
`TMatrixTSym` are read by rhizoid's own decoding, not by `Decoders`: no
decoder is needed for them.

STAR's tables, ROOT 5's `TTable`s, read as `TTable::Streamer` writes them, at
versions 3 and 4: every `St_<struct>` class the file does not describe (one
it describes is read by its description), and `TGenericTable`. Each is an
object of its class with its `TDataSet` and, in this order, `descriptor` (its
`TTableDescriptor`, or a `Value::Ref` to the one an earlier table of the
class in the key holds), `fN` (rows allocated), `fMaxIndex` (rows filled),
`fSize` (bytes of a row in memory) and `fTable`, a list of rows. A row is an
object of the C structure (`g2t_tpc_hit_st`), a member for each column of the
descriptor: a number, or an array for a column of dimensions; `char` arrays
stay arrays of `i8`. A column of `unsigned short`, which `TTable::Streamer`
does not write, is left out, with a diagnostic. A descriptor's own rows are
`tableDescriptor_st`: `fColumnName` (32 `i8`), `fIndexArray` (3 `u32`),
`fOffset`, `fSize`, `fTypeSize`, `fDimensions` and `fType`. A column of
`TTableMap*` holds a `TTableMap`: `fTable`, the table it maps, and `rows`, its
row numbers (`i64`). `descriptor` and `rows` are rhizoid's names; ROOT has no
member for either.

Objects a decoder read cannot be written, nor objects that hold one: what
rhizoid would write is the file's description of their class, which is not what
their streamer reads. Writing one is an `Unsupported` error; copy its key whole
instead, with `copy_from`, `compact` or `merge` ([what they
refuse](#opaque-members)). Nor can an object built anew of
a class a built-in decoder reads be written. `TQObject` streams as nothing and no
decoder reads it, so a `TPad` (or a canvas's `TPad` part, taken out of it) is
written as its description says, edited or not. An object you build of a class
you registered a decoder for is written by the file's description of the class
when it sits in an object read from that file (refused otherwise, for want of a
description). That is not what its streamer reads, so neither ROOT nor your
decoder reads it back.

## References

A `TRef` or a `TRefArray` names objects by their unique ID and the index of
their process ID: an object one names has `fPID` on its `TObject`.
`File::references` collects the objects of the file's keys that references
name, and finds those a `TRef` or a `TRefArray` refers to.

In a tree written with `TTree::BranchRef`, a table of references (the
`TBranchRef`) says, entry by entry, which branches hold the objects the
entry's references name. `Tree::references(entry)` reads that entry of the
table, then each branch it names at that entry only, as whole objects (a
split branch with all its sub-branches, as `Tree::column::<Value>` reads
it), and collects their objects.

A reference is followed within its entry only. ROOT reads only the table of
the reference's entry too, but then gives whatever object it has in memory
with that ID: one read from another entry earlier, or one since overwritten
by a later entry's. rhizoid gives no object. If the writer reset the object
count each entry (`TProcessID::SetObjectCount`, as ROOT advises for large
trees), unique IDs repeat from entry to entry, and a reference to an object
of another entry finds this entry's object with the same ID.

The tables of the tree's friends (`TTree::AddFriend`) are searched too, as
ROOT searches them for an object the tree's table does not place: each
friend's table at the same entry, in the order of the friends, then the
branches it names in the friend tree. The objects the tree's own table
places come first. A friend's own friends are not searched, nor a friend
without a table or with fewer entries. A friend in another file is opened
where the tree names it, as the [files a tree names](untrusted-files.md#files-a-tree-names)
are: next to the tree's file, or where `ReadOptions::other_files` allows. A
friend named by a URL, or next to a tree read by URL, reads the network. It
is opened on the first call, and stays open while the tree or a clone of it
lives. A friend that cannot be opened or searched does not fail the call:
`References::not_searched` holds its error, which names it and says what to
do, and the objects of the tree and of the other friends are found. ROOT
starts from the table it read last, which is a friend's once a branch of
that friend is read; rhizoid always starts from the tree's. Where an object
is in a branch no table names for its unique ID, ROOT, which goes by the
tables alone, may find a friend's object where rhizoid finds the tree's.

Each call fetches and decompresses the baskets that hold the entry, of the
tables and of each branch they name (the friends' too, even when the tree's
table places every object), and keeps nothing but the friends it opened: a
loop over all entries decompresses each basket once per entry it holds.

`Tree::has_reference_table` says whether a tree has a table. In a tree
without one, read the branches that hold the objects as
whole objects and collect them with `References::from_values`.

```rust,no_run
use rhizoid_io::File;

let file = File::open("refs.root")?;
let refs = file.references()?;
let r#ref = file.get_dyn("ref")?;
if let Some(object) = refs.get(&r#ref) {
    println!("it refers to a {}", object.class());
}

// In a tree, entry 2: its references, and the objects they name.
let tree = file.tree("t")?;
let to_hit = tree.column::<rhizoid_io::Value>("to_hit")?.read(2..3)?;
let entry = tree.references(2)?;
if let Some(r#ref) = to_hit[0].as_object() {
    println!("{:?}", entry.get(r#ref).map(|o| o.class()));
}
# Ok::<(), rhizoid_io::Error>(())
```

## Objects referred to more than once

ROOT writes an object behind a pointer once in a key; another pointer to it
is a reference to the first. rhizoid reads the object where it was first,
with an id (`DynObject::id`: the key's object is 0, then each object behind
a pointer in the order read), and the other pointers as `Value::Ref`, which
names that id. A pointer may name an object that contains it: a geometry's
node points to the volume it is in, a `TPieSlice` to its `TPie`. An
`ObjectIndex` finds the object a reference names:

```rust,no_run
use rhizoid_io::ReadOptions;

let file = ReadOptions::new()
    .deep_threads(true)
    .open("geometry.root")?;
let geometry = file.get_dyn("geometry")?;
let index = geometry.index();
let top = index.follow(&geometry, "fMasterVolume")?;
for node in index.items(top, "fNodes")? {
    println!("{}", index.follow(node, "fVolume")?.str("fName")?);
}
# Ok::<(), rhizoid_io::Error>(())
```

A `TString` behind a pointer (`TString*`, `std::vector<TString*>`) is read
as its string, a `Value::String`, without an id. Two pointers to the same
`TString` are two equal strings, and are written back as two `TString`s:
ROOT reads the same strings, but the pointers no longer share one.

`Value::Ref` is a pointer within one key, by id. A `TRef` is something
else: a reference across keys, by the object's `fUniqueID`, which
[`File::references`](#references) follows.

`expanded()` gives the value with each reference replaced by a copy of the
object it names. `File::get` does so for a typed model, and so do the typed
columns of trees. A reference to an object around it (a slice's pie, a
node's mother volume), which a model cannot hold, is null there, as is any
reference whose copy would hold itself (*a* to *b* to *a*), without a
note; so are the items of split collections read as `Value`s, which are
taken out of their entries. `Value`, `DynObject` and collections of
`Value` keep the references, at any depth. A reference to an
object that contains it cannot be copied (the copy would contain itself):
it is an error. Copies are bounded ([Safety](../internals/safety.md) has the
numbers). In a tree, ROOT maps objects entry by entry, the entry's object
first: references are to objects of the same entry.

`as_object` is `None` for a `Value::Ref`: resolve it with an `ObjectIndex`
(`obj.index().resolve(v)`), or take it with `as_object_ref`. A reference
prints as `→ TPie #0`.

Two objects are equal when their ids are, as well as the rest: two values
read from the same objects are equal; one built in code, without ids, is
not equal to one read. Ids count the objects read before, in the same key
or entry: the same object read from another place (an item of a list,
rather than a key's object; a tree's user information after a branch is
added, or a merge) has another id, and is not equal. A key's object is id
0: compare one built in code with `.with_id(0)`. `with_canonical_ids()`
gives the ids of a canonical read: the objects references name numbered
0, 1, … in the order they come, the references with them, the others
without ids; two reads that differ only in their ids are equal so.

Ids are those of one read. Objects of two reads put in one value may have
the same id, and a reference to it names either: following it, copying it
and writing it are refused. `expanded()` them, or give them ids of their
own (`set_id`).

Written back, a reference is written as ROOT wrote it, to the object
written with that id before it, or around it, in the same key. A reference
to an object written after it, or not at all, is refused: write the object
first (where it was read, it is).

Objects can nest hundreds deep: a geometry's levels of volumes take four
objects each. rhizoid reads up to 256. By default a native read uses at
most 256 KiB of the caller's stack, past which it fails with
`LimitExceeded`, naming `ReadOptions::deep_threads(true)`: with it, the
read continues on threads of rhizoid's own, as the geometry above is read.
On `wasm32`, which has no threads, the limit is 64 deep instead, and the
option does nothing.
