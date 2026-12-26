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

| To open | Use | With options |
|---|---|---|
| a local path | `File::open(path)` | `options.open(path)` |
| a URL (`https://`, `root://`, `dcap://`, …), see [remote files](remote-files.md) | `File::open_url(url)` | `options.open_url(url)` |
| bytes, or your own source | `File::from_source(source)` | `options.open_source(source)` |
| asynchronously, see [async](async.md) | `File::open_async(source)` | `options.open_async(source)` |
| several files as one, see [chains](reading-trees.md#chains) | `Chain::open(paths, name)` | `options.open_chain(paths, name)` |

To set something, start from the options:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root"), "run.root")?;
use rhizoid_io::{ReadLimits, ReadOptions, Strictness};

let file = ReadOptions::new()
    .limits(ReadLimits::untrusted())      // a file from a stranger
    .strictness(Strictness::Strict)       // one that was not closed is an error
    .open("run.root")?;
# drop(file);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

It is the same for the other calls that open or make a file: `FileWriter::create` and
`WriteOptions`, `FileWriter::update` and `UpdateOptions`, `merge` and `MergeOptions`,
`compact` and `CompactOptions`. A call uses its options up: `clone` them to open
several files.

Bytes in memory are a source, so a file that arrived in a message needs no
temporary file:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root"), "run.root")?;
use rhizoid_io::File;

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
use rhizoid_io::{ErrorKind, File, FileWriter};

let f = FileWriter::create("cycles.root")?;
f.put("note", &Named::new("note", "old"))?;
f.put("note", &Named::new("note", "new"))?;
f.finish()?;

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
use rhizoid_io::{Compression, File, WriteOptions};

let h = Hist1::<f32>::new("h", "", Axis::uniform(10, 0.0, 1.0)?);

let options = WriteOptions::new()
    .title("calibration, run 2")
    .compression(Compression::zstd::<5>());

let f = options.create("calib.root")?;
f.put("h", &h)?;
let ecal = f.mkdir("run2/ecal")?;       // makes `run2` too, as `put("run2/ecal/h", …)` does
assert_eq!(ecal.path(), "run2/ecal");
ecal.put("comment", &Named::new("comment", "pedestals"))?;
ecal.put("h", &h)?;
f.finish()?;

let file = File::open("calib.root")?;
assert_eq!(file.title(), "calibration, run 2");
assert!(file.get::<Hist1<f32>>("run2/ecal/h").is_ok());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The writers a `FileWriter` gives borrow it, so none can outlive it: using a
tree writer after the file is finished does not compile.

`finish` completes the file. When something fails part way, call `abort`
instead: it leaves the file not closed. `File::open` recovers it, with a
diagnostic: the objects put and the trees finished before can be read. (With
[`replace_on_finish`](#running-a-job-again), `abort` removes it.) A tree
or `RNTuple` whose writer was dropped before `finish` is not in the file:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{File, FileWriter, TreeOptions};

#[derive(rhizoid_io::Root)]
struct Event { run: i32 }

let f = FileWriter::create("half.root")?;
f.put("ok", &Named::new("ok", "written"))?;
let mut events = f.tree::<Event>("events", TreeOptions::new())?;
events.fill(Event { run: 1 })?;
// The generator stops: the tree is not finished.
drop(events);
f.abort()?;
// Not closed, so recovered: what was put is there, the tree is not.
let file = File::open("half.root")?;
assert_eq!(file.diagnostics().len(), 1);
assert!(file.contains("ok") && !file.contains("events"));
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Running a job again

`FileWriter::create` empties a file already at its path at once. If the job then fails,
what the run before wrote is lost. With `WriteOptions::replace_on_finish(true)`, the new
file is written beside the old one, and `finish` renames it over it:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{File, WriteOptions};

let options = WriteOptions::new().replace_on_finish(true);
let f = options.clone().create("hists.root")?;
f.put("run", &Named::new("run", "first"))?;
f.finish()?;

// The second run fails before `finish`.
let f = options.create("hists.root")?;
f.put("run", &Named::new("run", "second"))?;
f.abort()?;

let run: Named = File::open("hists.root")?.get("run")?;
assert_eq!(run.title(), "first");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The new file is `.hists.root.rhizoid-new`, in the same directory, which needs room for
both. What becomes of it, and of the file at the path:

| The writing ends with | At the path | The new file |
|---|---|---|
| `finish` | the new file, whole | renamed over the old one, whose permissions it has |
| `abort`, or a `finish` that fails | what was there, or nothing | removed: nothing of it can be recovered |
| a `finish` whose error says that the new file is in place (its directory could not be synced) | the new file, whole | renamed over the old one |
| a `finish` whose error says that the new file is kept (only the rename failed) | what was there, or nothing | left there, whole: move it before the next run with the option, which writes over it |
| a drop, a panic, or the job killed | what was there, or nothing | left there, not closed: `File::open` recovers it; the next run with the option writes over it |

- A second writer of the same path is refused at once (`Io`, "it is locked"): any
  writer if there is a file there, one with this option, `merge` or `compact` if there
  is none. If a writer without the option made one there meanwhile, `finish` fails
  (`Io`) while that writer is still writing, and replaces the file once it is finished.
  Readers see the old file meanwhile; on Windows, the lock keeps them out.
- Some network filesystems cannot lock files. The option works there, but nothing keeps
  two writers of one path apart, with or without it: run one at a time.
- A symbolic link stays, and the file it names is replaced. A link to a file that is not
  there, a directory, a device or a pipe is refused (`InvalidInput`).
- It is for files on a local or mounted disk. `WriteOptions::create_in` refuses it
  (`Unsupported`): on a server, [the sinks' table](remote-files.md#writing) says what a
  failure leaves.

### Finishing, aborting and dropping

A [`FileWriter`](pathname:///rhizoid/api/rhizoid_io/struct.FileWriter.html)
is a value: it can be kept in a struct, or outlive a function. Its methods
take `&self`, so several trees are filled side by side. You must call
`finish`, or `abort` to leave a new file not closed (or, with `replace_on_finish`, remove
it) or undo an update. A `FileWriter` dropped without either does no I/O: it leaves a new
file not closed, and an update not undone (the file reads as it was, with what the
update appended past its end until the next committed update). Only `abort` undoes an
update.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{File, FileWriter};

let out = FileWriter::create("plain.root")?;
out.put("a", &Named::new("a", "top"))?;
let sub = out.mkdir("sub")?;
sub.put("b", &Named::new("b", "below"))?;
out.finish()?;

let file = File::open("plain.root")?;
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
instead, so that outputs compare byte for byte. In [WebAssembly](wasm.md#writing)
without the `async` feature, they are always written.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::WriteOptions;
use rhizoid_io::objects::Named;

for name in ["one.root", "two.root"] {
    let f = WriteOptions::new().reproducible(true).create(name)?;
    f.put("n", &Named::new("n", "same"))?;
    f.finish()?;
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
use rhizoid_io::File;

let report = File::open("run.root")?.check()?;
assert!(report.is_ok());
println!("{} records, {} compressed, {} gaps", report.records, report.compressed, report.gaps);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

A file that [was not closed](#files-that-were-not-closed) is not sound, even if
no record in it is damaged: `is_ok` is false, and `report.recovered` says why. If
it needed no recovery, as ROOT had saved it with `AutoSave("SaveSelf")`,
`report.errors` says so. A job killed after a complete save (`TFile::Write`, or
the close before an update) leaves a file that is whole as of that save, and
passes: bytes after the end its header gives are not checked.

On the command line: `rhizoid check run.root`, whose exit code is 0 only if
the file is sound.

## Files that were not closed

A job that was killed leaves a file without a key list. Like ROOT, rhizoid
recovers it by walking the records, and says so. The last record named
`StreamerInfo` holds the class descriptions, which the header of such a file
may not name: it is read for them, and is not listed as a key. Only the bytes
decide: if they cannot be read, as when a server refuses or a connection is lost,
opening returns that error and recovers nothing.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::objects::Named;
use rhizoid_io::{DiagnosticKind, File, FileWriter, ReadOptions, Strictness};

let out = FileWriter::create("killed.root")?;
out.put("n", &Named::new("n", "saved"))?;
drop(out);                                   // not closed

let file = File::open("killed.root")?;
assert_eq!(file.get::<Named>("n")?.title(), "saved");
for d in file.diagnostics() {
    println!("{:?}: {}", d.kind(), d.message());
}
assert!(!file.diagnostics().is_empty());
assert!(!file.check()?.is_ok());             // what was not written is lost

// Strict mode refuses what lenient mode repairs.
let strict = ReadOptions::new().strictness(Strictness::Strict);
assert!(strict.open("killed.root").is_err());
# let _ = DiagnosticKind::Recovered;
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```
