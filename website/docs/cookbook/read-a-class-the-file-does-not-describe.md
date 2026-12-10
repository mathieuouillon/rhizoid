---
sidebar_position: 13
---

# Read a class the file does not describe

A class whose `Streamer` was written by hand writes bytes its description in the
file does not cover. Give rhizoid a
[decoder](../guides/dynamic-objects.md#classes-with-hand-written-streamers) that
reads them as the streamer wrote them. Here `CsBase::Streamer` writes its `fB`
alone, without a header, in each entry of the branch `base`:

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_custom_streamers.root"), "custom.root")?;
use rhizoid_io::streamer::Decoders;
use rhizoid_io::{DynObject, File, ReadOptions, Value};

let decoders = Decoders::new().register("CsBase", |r| {
    let base = DynObject::new("CsBase").with("fB", r.read_i32()?);
    Ok(Value::Object(Box::new(base)))
});
let file = File::open("custom.root", ReadOptions::new().decoders(decoders))?;
let tree = file.tree("t")?;
for value in tree.column::<Value>("base")?.read(..)? {
    let base = value.as_object().ok_or("an object")?;
    println!("fB = {}", base.member("fB")?);
}

// ROOT's own such classes need nothing: their decoders are built in.
let canvas = file.get_dyn("canvas")?;
println!("{} {}", canvas.class(), canvas.str("fTitle")?);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Without the decoder, the branch reads as the description says (a header, then
`fB`), and does not read what the streamer wrote (an error, or wrong numbers).
[`examples/decoder.rs`](https://github.com/mathieuouillon/rhizoid/blob/main/crates/rhizoid-io/examples/decoder.rs)
shows both.
