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
the next member. Written back, the bytes are unchanged.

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

## Objects referred to more than once

ROOT writes an object behind a pointer once in a key; another pointer to it
is a reference to the first. rhizoid reads the object where it was first,
with an id (`DynObject::id`: the key's object is 0, then each object behind
a pointer in the order read), and the other pointers as `Value::Ref`, which
names that id. A pointer may name an object that contains it: a geometry's
node points to the volume it is in, a `TPieSlice` to its `TPie`. An
`ObjectIndex` finds the object a reference names:

```rust,no_run
use rhizoid_io::File;

let file = File::open("geometry.root")?;
let geometry = file.get_dyn("Geometry")?;
let index = geometry.index();
let top = index.resolve(geometry.member("fMasterVolume")?).expect("a volume");
println!("top volume: {}", top.str("fName")?);
# Ok::<(), rhizoid_io::Error>(())
```

`expanded()` gives the value with each reference replaced by a copy of the
object it names, as a typed model holds it, and is what `File::get` and the
typed columns of trees do. A reference to an object that contains it cannot
be copied (the copy would contain itself): it is an error. Copies are
bounded ([Safety](../internals/safety.md) has the numbers). In a tree, ROOT
maps objects entry by entry: references are to objects of the same entry.

Written back, a reference is written as ROOT wrote it, to the object
written with that id, before it or around it in the same key; a reference
to an object not written there is refused.

Objects can nest hundreds deep: a geometry's levels of volumes take four
objects each. rhizoid reads up to 512 (64 on `wasm32`).
