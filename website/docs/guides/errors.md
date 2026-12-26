---
sidebar_position: 18
---

# Errors and diagnostics

Every fallible call returns `rhizoid_io::Result<T>`. The error is one pointer
wide, has a **kind** to match on, a message, and **context** gathered on the way
up: which object, column, class, member and byte, and which file when it is
opened, or when there are several.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{ErrorKind, File, ReadOptions};

let file = File::open("hists.root", ReadOptions::new())?;
let e = file.get_dyn("nothing/here").unwrap_err();
match e.kind() {
    ErrorKind::NotFound => println!("no such object: {e}"),
    ErrorKind::Io => println!("the disk or the network: {e}"),
    kind => println!("{kind}: {e}"),
}
assert_eq!(e.kind(), ErrorKind::NotFound);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Corrupt data says where:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{File, ReadOptions};

let offset = {
    let file = File::open("hists.root", ReadOptions::new())?;
    let key = file.keys().find(|k| k.name() == "h1d").expect("h1d");
    key.offset().get() as usize + 200
};
let mut bytes = std::fs::read("hists.root")?;
bytes[offset] ^= 0xFF;

let file = File::from_source(bytes, ReadOptions::new())?;
let e = file.get_dyn("h1d").unwrap_err();
println!("{e}");                                   // names the object
println!("{:?} {:?}", e.object_path(), e.offset());
for context in e.context() {
    println!("  {context:?}");
}
assert_eq!(e.object_path(), Some("h1d"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

What is wrong in a column is of the column and of its tree, and in a class of the
member, so `object_path` is always the path of a key:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{Context, ErrorKind, File, FileWriter, ReadOptions, TreeOptions, WriteOptions};

let f = FileWriter::create("f.root", WriteOptions::new())?;
f.put_tree("data/Events", [("met", vec![0.5_f32].into())], TreeOptions::new())?;
f.finish()?;
let tree = File::open("f.root", ReadOptions::new())?.tree("data/Events")?;

let e = tree.column::<i32>("met").unwrap_err();
assert_eq!(e.kind(), ErrorKind::TypeMismatch);
assert_eq!(e.object_path(), Some("data/Events"));
assert!(e.context().any(|c| *c == Context::Column("met".into())));
assert_eq!(
    e.to_string(),
    "the column holds f32, not i32 (in column `met`, in key `data/Events`)"
);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| `Context` | Says | From |
|---|---|---|
| `Offset` | the byte | the innermost one is `offset()` |
| `Class`, `Member` | the class, and its member | decoding and encoding objects |
| `Column` | the branch or field | reading and writing trees and RNTuples |
| `Key` | the path in the file | the first is `object_path()` |
| `File` | the file | opening and writing one, and reading several: chains, `merge` |

`Context` may gain variants too.

## Kinds

| Kind | Typical cause | What to do |
|---|---|---|
| `Io` | disk, network, a locked file, a TLS certificate that does not check | the system's error, if any, is in `source()` |
| `UnexpectedEof` | a truncated file, read; an answer of a server cut short | get the file again; try again |
| `NotRootFile` | not a ROOT file | check the path |
| `Malformed` | an inconsistent structure | report it, with the file, if ROOT reads it |
| `UnsupportedVersion` | a structure newer than this release | update, or report it |
| `UnknownCompression`, `Decompress` | damaged data; or, when the message says a codec panicked, a bug in the codec | get the file again; report a panic, with the file |
| `Compress` | a codec's error or bug, caught while writing | report it, with the data |
| `LimitExceeded` | larger than [`ReadLimits`](untrusted-files.md) allow, or than the format can hold; objects nested past 256 KiB of the caller's stack, or needing more than `ReadLimits::max_deep_threads` threads | raise the limit if you trust the file; write smaller; `deep_threads(true)` or a higher `max_deep_threads`, whichever the message names |
| `NotFound`, `InvalidPath` | a name, a cycle, a path; a file, URL or credential that is not there | list the keys; check the path or the URL |
| `PermissionDenied` | a server refused the login or the file; a proxy, token or key others can read; a grid certificate that does not check (GSI) | the message says which; fix the credential, or ask the site |
| `Unsupported` | a feature or type not handled; two layouts of a class; a base written as members, or as a `base` field where the file has the base's members as the class's own; a class of ROOT's in another layout; a file not closed, to write from; a login the server asks for that rhizoid has not (Kerberos); TLS on a processor graviola does not run on ([compatibility](../reference/compatibility.md#remote)) | see the message |
| `Strict` | strict mode met an irregularity | read leniently if you accept it |
| `ClassMismatch` | `get::<Hist1<f32>>` on a `TH1D`; a path through an object | ask for the right type |
| `TypeMismatch` | `column::<f32>` on a `/D` branch | the message says what it holds |
| `InvalidInput` | an argument, or a value that cannot be written; a file's `finish` after a writer was dropped before its own `finish` | the message says why, and names the writer |
| `AlreadyExists` | a name that is taken, or being written | `if_exists`, or another name |
| `Other` | `Error::custom`, from your own code | – |

An error of a source or a sink (`std::io::Error`) keeps its kind when its kind is
one of these: `UnexpectedEof`, `NotFound`, `PermissionDenied`, `Unsupported` and
`InvalidInput`. The others are `Io`. Either way the `io::Error` is in `source()`.

`ErrorKind` may gain variants, so a `match` needs a `_` arm.

## Your own errors

Adapter code can make rhizoid errors:

```rust
use rhizoid_io::{Error, ErrorKind};

let e = Error::new(ErrorKind::Unsupported, "this detector has no calibration");
assert_eq!(e.kind(), ErrorKind::Unsupported);
let e = Error::custom("anything that displays");
assert_eq!(e.kind(), ErrorKind::Other);
```

## Diagnostics

Some irregularities are tolerated, as ROOT tolerates them: an unclosed file, a
byte count that disagrees by a little. They are not errors, but neither are they
silent:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{File, ReadOptions};

let file = File::open("hists.root", ReadOptions::new())?;
for d in file.diagnostics() {
    eprintln!("warning: {:?}: {} at {:?}", d.kind(), d.message(), d.offset());
}
assert!(file.diagnostics().is_empty());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`Strictness::Strict` turns each of them into an error. `File::check` fails a
file with a `DiagnosticKind::Recovered`, which was not closed or is damaged; an
`Irregular` one is of an object that was read all the same, and does not count.

A read that fails (a lost connection, a refused request, a disk error) is not an
irregularity: it is an error in either mode, and the file is not recovered from the
part that could be read.
