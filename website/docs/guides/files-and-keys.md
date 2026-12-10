---
sidebar_position: 1
---

# Files, directories and keys

## Opening a file

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root"), "run.root")?;
use rhizoid_io::File;

let file = File::open("run.root")?;
println!("{} bytes, {:?}", file.len(), file.name());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Opening reads the header, the root directory and its key list. Nothing else is
read until you ask for it, whatever the size of the file.

A `File` is cheap to clone (it is an `Arc` inside), `Send` and `Sync`, and
every read takes `&self`. Share one between threads instead of opening it
several times.

| To open | Use |
|---|---|
| a local path | `File::open(path)` |
| with options | `options.open(path)` |
| a URL (`https://`, `root://`, `dcap://`, …) | `File::open_url(url)`, [remote files](remote-files.md) |
| bytes, or your own source | `options.open_source(source)` |
| asynchronously | `File::open_async(source)`, [async](async.md) |

Bytes in memory are a source, so a file that arrived in a message needs no
temporary file:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root"), "run.root")?;
use rhizoid_io::{File, ReadOptions};

let bytes: Vec<u8> = std::fs::read("run.root")?;
let file = File::from_source(bytes)?;
assert!(file.keys().count() > 0);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Listing keys

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root"), "run.root")?;
use rhizoid_io::{Directory, File};

fn walk(dir: &Directory, depth: usize) -> rhizoid_io::Result<()> {
    for key in dir.keys() {
        println!("{:depth$}{};{} ({})", "", key.name(), key.cycle(), key.class_name());
        if key.is_directory() {
            walk(&dir.subdir(key.name())?, depth + 2)?;
        }
    }
    Ok(())
}

let file = File::open("run.root")?;
walk(&file.root(), 0)?;

let names: Vec<String> = file.keys().map(|k| k.name().to_owned()).collect();
assert_eq!(names, ["n", "a", "c"]);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A key knows its object's class without reading the object, plus its title,
date, offset and sizes:

| Method | Meaning |
|---|---|
| `name()`, `title()`, `class_name()`, `cycle()` | what the key says |
| `is_directory()` | whether `subdir` opens it |
| `offset()` | where the record starts |
| `stored_len()` | bytes in the file, key header included |
| `object_len()` | bytes once decompressed |
| `datime()` | when it was written, with ROOT's one-second resolution |

## Paths and cycles

Every method that takes a path accepts subdirectories and a cycle:

| Path | Meaning |
|---|---|
| `"h"` | newest cycle of `h` |
| `"h;2"` | cycle 2 of `h` |
| `"calib/run2/h"` | `h` in a subdirectory |
| `"calib/run2/h;1"` | and a cycle |

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{ErrorKind, File};

rhizoid_io::create("cycles.root", |f| {
    f.put("note", &Named::new("note", "old"))?;
    f.put("note", &Named::new("note", "new"))
})?;

let file = File::open("cycles.root")?;
assert_eq!(file.get::<Named>("note")?.title(), "new");
assert_eq!(file.get::<Named>("note;1")?.title(), "old");
assert_eq!(file.get::<Named>("note;7").unwrap_err().kind(), ErrorKind::NotFound);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Writing a name twice keeps both, as ROOT does, and lists the newest first, where
ROOT's `Get` looks. A damaged or hand-made file may have two keys of one name and
cycle: `"h;2"` then reads the first in the key list, as ROOT does.

## Writing a file

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::{Compression, WriteOptions};

let h = Hist1::<f32>::new("h", "", Axis::uniform(10, 0.0, 1.0)?);

let options = WriteOptions::new()
    .title("calibration, run 2")
    .compression(Compression::zstd::<5>());

options.create("calib.root")?.scope(|f| {
    f.put("h", &h)?;
    let dir = f.mkdir("run2/ecal")?;        // makes `run2` too, as `put("run2/ecal/h", …)` does
    assert_eq!(dir.path(), "run2/ecal");
    dir.put("comment", &Named::new("comment", "pedestals"))?;
    dir.put("h", &h)
})?;

let file = rhizoid_io::File::open("calib.root")?;
assert_eq!(file.title(), "calibration, run 2");
assert!(file.get::<Hist1<f32>>("run2/ecal/h").is_ok());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The writers you get inside the closure borrow the file, so none can outlive it:
using a tree writer after the file has closed does not compile.

If your closure returns an error, `create` gives you back your error and leaves
the file not closed. `File::open` recovers it, with a diagnostic: the objects put
and the trees finished before the error can be read. A tree or `RNTuple` whose
writer the error dropped before `finish` is not in the file. Any error type works
as long as it can be made from `rhizoid_io::Error`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use std::error::Error;

#[derive(rhizoid_io::Root)]
struct Event { run: i32 }

let result: Result<(), Box<dyn Error>> = rhizoid_io::create("half.root", |f| {
    f.put("ok", &rhizoid_io::objects::Named::new("ok", "written"))?;
    let mut events = f.tree::<Event>("events")?;
    events.fill(Event { run: 1 })?;
    Err("the generator stopped")?;
    events.finish()?;
    Ok(())
});
assert_eq!(result.unwrap_err().to_string(), "the generator stopped");
// Not closed, so recovered: what was put is there, the tree is not.
let file = rhizoid_io::File::open("half.root")?;
assert_eq!(file.diagnostics().len(), 1);
assert!(file.contains("ok") && !file.contains("events"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Without a closure

[`FileWriter`](pathname:///rhizoid/api/rhizoid_io/struct.FileWriter.html)
is what the closure is given, and it can be held as a value: for a writer
kept in a struct, or one that outlives a function. Its methods take `&self`,
so several trees are filled side by side. You must call `finish`, or `abort` to
undo an update. A `FileWriter` dropped without either does no I/O: it leaves a new
file not closed, and an update not undone (the file reads as it was, with what the
update appended past its end until the next committed update). Only `abort` undoes an
update.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::FileWriter;
use rhizoid_io::objects::Named;

let out = FileWriter::create("plain.root")?;
out.put("a", &Named::new("a", "top"))?;
let sub = out.mkdir("sub")?;
sub.put("b", &Named::new("b", "below"))?;
out.finish()?;

let file = rhizoid_io::File::open("plain.root")?;
assert!(file.contains("sub/b") && !file.contains("sub/c"));

// Every directory, parents first.
for dir in file.root().walk() {
    let dir = dir?;
    for key in dir.keys() {
        println!("{}/{} ({})", dir.path(), key.name(), key.class_name());
    }
}
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Reproducible output

Two runs of a program normally write different bytes: keys have dates, files
have UUIDs. `WriteOptions::reproducible(true)` writes ROOT's fixed values
instead, so that outputs compare byte for byte.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::WriteOptions;
use rhizoid_io::objects::Named;

for name in ["one.root", "two.root"] {
    WriteOptions::new().reproducible(true).create(name)?.scope(|f| {
        f.put("n", &Named::new("n", "same"))
    })?;
}
// The same bytes, apart from the file's own name.
let (one, two) = (std::fs::read("one.root")?, std::fs::read("two.root")?);
assert_eq!(one.len(), two.len());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Files over 2 GB

Offsets are 32-bit in small files and 64-bit in large ones. rhizoid switches
where ROOT does, at 2,000,000,000 bytes, for records and headers alike. There
is nothing to set.

## Checking a file

`check` walks every record from the start of the file to its end, decompresses
each, and verifies the free list, the way a filesystem check does:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "run.root")?;
let report = rhizoid_io::File::open("run.root")?.check()?;
assert!(report.is_ok());
println!("{} records, {} compressed, {} gaps", report.records, report.compressed, report.gaps);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

On the command line: `rhizoid check run.root`, whose exit code is 0 only if
the file is sound.

## Files that were not closed

A job that was killed leaves a file without a key list. Like ROOT, rhizoid
recovers it by walking the records, and says so. The last record named
`StreamerInfo` holds the class descriptions, which the header of such a file
may not name: it is read for them, and is not listed as a key.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{DiagnosticKind, File, ReadOptions, Strictness, FileWriter};

let out = FileWriter::create("killed.root")?;
out.put("n", &Named::new("n", "saved"))?;
drop(out);                                   // not closed

let file = File::open("killed.root")?;
assert_eq!(file.get::<Named>("n")?.title(), "saved");
for d in file.diagnostics() {
    println!("{:?}: {}", d.kind(), d.message());
}
assert!(!file.diagnostics().is_empty());

// Strict mode refuses what lenient mode repairs.
let strict = ReadOptions::new().strictness(Strictness::Strict);
assert!(strict.open("killed.root").is_err());
# let _ = DiagnosticKind::Recovered;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
