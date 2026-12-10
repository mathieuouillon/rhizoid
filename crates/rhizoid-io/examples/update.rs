//! Adds to a file in steps, each all or nothing, shows that a failed one
//! leaves no trace, then removes what is not needed and compacts the file.
//!
//! ```text
//! cargo run -p rhizoid-io --example update
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::objects::Named;
use rhizoid_io::{
    CompactOptions, File, FileWriter, IfExists, ReadOptions, Root, TreeOptions, UpdateOptions,
    WriteOptions,
};

#[derive(Root)]
struct Sample {
    time: u64,
    value: f32,
}

fn samples(hour: u16) -> Vec<Sample> {
    (0..60_u16)
        .map(|m| Sample {
            time: u64::from(hour) * 60 + u64::from(m),
            value: f32::from(hour) + f32::from(m) / 60.0,
        })
        .collect()
}

/// The samples of an hour, and a note.
fn add_hour(f: &FileWriter, hour: u16) -> rhizoid_io::Result<()> {
    let extend = TreeOptions::new().if_exists(IfExists::Extend);
    let mut t = f.tree::<Sample>("samples", extend)?;
    t.extend(samples(hour))?;
    // The name is the writer's until it is finished.
    let taken = f.put("samples", &Named::new("samples", "a note"));
    println!("meanwhile: {:?}", taken.err().map(|e| e.kind()));
    t.finish()?;
    f.put(
        &format!("notes/hour{hour}"),
        &Named::new("note", "taken at the end"),
    )
}

fn main() -> rhizoid_io::Result<()> {
    let path = std::env::temp_dir().join("rhizoid-example-update.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.tree::<Sample>("samples", TreeOptions::new())?.finish()?;
    f.finish()?;

    for hour in 0..3 {
        // Each update is finished if it all went well, and aborted if not:
        // `?` alone would drop it, leaving what it appended past the end of
        // the file until the next update.
        let f = FileWriter::update(&path, UpdateOptions::new())?;
        match add_hour(&f, hour) {
            Ok(()) => f.finish()?,
            Err(e) => {
                f.abort()?;
                return Err(e);
            }
        }
        let n = File::open(&path, ReadOptions::new())?
            .tree("samples")?
            .len();
        println!("hour {hour}: {n} entries");
    }

    // An update that is aborted: the file is as it was.
    let f = FileWriter::update(&path, UpdateOptions::new())?;
    f.put("never/a", &Named::new("a", "never"))?;
    f.abort()?;

    let file = File::open(&path, ReadOptions::new())?;
    println!("a trace of it: {}", file.contains("never/a"));
    let report = file.check()?;
    println!("{} records, sound: {}", report.records, report.is_ok());

    // What is removed, by its path, leaves space that later updates use. A
    // copy without it is shorter.
    let f = FileWriter::update(&path, UpdateOptions::new())?;
    f.remove("notes/hour0")?;
    f.remove("notes/hour1")?;
    f.finish()?;
    let compact = path.with_extension("compact.root");
    let len = rhizoid_io::compact(&path, &compact, CompactOptions::new())?;
    let before = std::fs::metadata(&path)?.len();
    let file = File::open(&compact, ReadOptions::new())?;
    println!("{before} bytes, {len} compacted");
    println!(
        "{} samples, notes of hour 0: {}, of hour 2: {}",
        file.tree("samples")?.len(),
        file.contains("notes/hour0"),
        file.contains("notes/hour2"),
    );
    Ok(())
}
