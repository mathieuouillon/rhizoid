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
| `Null` | a null pointer |
| `Bool`, `I8` … `U64`, `F32`, `F64` | basic types (`Float16_t` and `Double32_t` are unpacked) |
| `String` | `TString`, `std::string`, `char*` |
| `Array` | an array of a basic type, fixed or counted, and `std::vector` of one |
| `List` | `TList`, `TObjArray`, `std::vector`, `std::set`, `std::map` … of other things |
| `Object` | an object, or a pointer to one |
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
let file = rhizoid_io::File::open("events.root")?;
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
use rhizoid_io::{DynObject, File};

let note = DynObject::new("TNamed").with("fName", "note").with("fTitle", "built by hand");
rhizoid_io::create("dyn.root", |f| f.put("note", &note))?;
assert_eq!(File::open("dyn.root")?.get_dyn("note")?.str("fTitle")?, "built by hand");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Objects that were read keep their file's descriptions, so a class this crate has
never heard of can be copied:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_user.root"), "events.root")?;
use rhizoid_io::File;

let mut event = File::open("events.root")?.get_dyn("ev0")?;
assert_eq!(event.class(), "UserEvent");
event.set("fRun", 4242);

rhizoid_io::create("edited.root", |f| f.put("ev0", &event))?;
let back = File::open("edited.root")?.get_dyn("ev0")?;
assert_eq!(back.f64("fRun")?, 4242.0);
assert_eq!(back.str("fTag")?, event.str("fTag")?);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

For a class you own, a struct with
[`#[derive(Root)]`](user-classes.md) is better: the compiler checks it.

## Opaque members

Some classes have streamers written by hand in C++, whose bytes their
description does not cover. ROOT records how many bytes such a member has, so
rhizoid keeps them, unread, as `Value::Opaque { class, bytes }`, and goes on with
the next member. Written back, the bytes are unchanged. A
[decoder](#classes-with-hand-written-streamers) reads them.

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

The reader has the numbers ROOT writes (big-endian), strings, headers
(`read_header`, then `finish` to check the byte count; that of a header the object
starts with is checked anyway), and the objects inside (`read_object`,
`read_whole`, `read_pointer`, `read_value`), read as their own decoders or
descriptions say. Where the object's end is known, the reader ends there. Where
an object is expected (a base, an `RNTuple` field, `read_object`), a decoder must
return `Value::Object`. An `Arc<Decoders>` can be shared by several options.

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
`JDAQSummaryFrame`). `THashTable`, `TOrdCollection` and `TSortedList` read as
the collections they stream as.

Objects a decoder read cannot be written, nor objects that hold one: what
rhizoid would write is the file's description of their class, which is not what
their streamer reads. Writing one is an `Unsupported` error; copy its key whole
instead, with `copy_from`, `compact` or `merge`. Nor can an object built anew of
a class a built-in decoder reads be written. `TQObject` streams as nothing and no
decoder reads it, so a `TPad` (or a canvas's `TPad` part, taken out of it) is
written as its description says, edited or not. An object you build of a class
you registered a decoder for is written by the file's description of the class
when it sits in an object read from that file (refused otherwise, for want of a
description). That is not what its streamer reads, so neither ROOT nor your
decoder reads it back.

So is the object of a key of a class the file does not describe, or of a
hand-written streamer rhizoid has no decoder for: `file.get::<Value>(name)`
gives `Value::Opaque`, with a diagnostic, and walking the file does not stop
there. `get_dyn` and typed models refuse it, saying why. Its bytes are laid
out for its key: `copy_from`, `compact` and `merge` copy the key as it is.

## References

A `TRef` or a `TRefArray` names objects by their unique ID and the index of
their process ID: an object one names has `fPID` on its `TObject`.
`File::references` collects the objects of the file's keys that references
name, and finds those a `TRef` or a `TRefArray` refers to. In a tree, collect
those of an entry with `References::from_values`; references to other
entries, which ROOT follows through the tree's `TBranchRef`, are not followed.

```rust,no_run
use rhizoid_io::File;

let file = File::open("refs.root")?;
let refs = file.references()?;
let r#ref = file.get_dyn("ref")?;
if let Some(object) = refs.get(&r#ref) {
    println!("it refers to a {}", object.class());
}
# Ok::<(), rhizoid_io::Error>(())
```

## Limits

Objects can point to each other, and even to themselves. rhizoid follows a
pointer to an object that was already read by copying its value, up to a limit
on depth and on the total size of such copies, so that no file can make this
expand without end. [Safety](../internals/safety.md) has the numbers.

Two pointers are not copies: a pointer back to the key's own object (a
`TPieSlice`'s `fPie`, to its `TPie`), and one of a tree's branches or leaves
to another. Each is a `Value::Opaque` whose `class` is `@reference:` and the
class referred to, and whose bytes name the object (`\0key` for the key's
own); it prints as `→ TPie (the key's object)`, and is written back as the
reference it was. A reference to the key's object is written only under a
key of that class.

A pointer repeated in an array of pointers is read as a copy, and written
as one: the objects are equal, no longer the same object.
