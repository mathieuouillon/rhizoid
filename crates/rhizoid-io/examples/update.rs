//! Adds to a file in steps, each all or nothing, shows that a failed one
//! leaves no trace, then removes what is not needed and compacts the file.
//!
//! ```text
//! cargo run -p rhizoid-io --example update
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{Error, File, IfExists, Root};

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

fn main() -> rhizoid_io::Result<()> {
    let path = std::env::temp_dir().join("rhizoid-example-update.root");
    rhizoid_io::create(&path, |f| f.tree::<Sample>("samples")?.finish())?;

    for hour in 0..3 {
        rhizoid_io::update(&path, |f| {
            let extend = TreeOptions::new().if_exists(IfExists::Extend);
            let mut t = f.tree_with::<Sample>("samples", extend)?;
            t.extend(samples(hour))?;
            // The name is the writer's until it is finished.
            let taken = f.put("samples", &Named::new("samples", "a note"));
            println!("meanwhile: {:?}", taken.err().map(|e| e.kind()));
            t.finish()?;
            f.put(
                &format!("notes/hour{hour}"),
                &Named::new("note", "taken at the end"),
            )
        })?;
        let n = File::open(&path)?.tree("samples")?.len();
        println!("hour {hour}: {n} entries");
    }

    // An update that fails.
    let failed = rhizoid_io::update(&path, |f| {
        f.put("never/a", &Named::new("a", "never"))?;
        Err::<(), _>(Error::custom("the detector stopped"))
    });
    println!("failed: {:?}", failed.err().map(|e| e.to_string()));

    let file = File::open(&path)?;
    println!("a trace of it: {}", file.contains("never/a"));
    let report = file.check()?;
    println!("{} records, sound: {}", report.records, report.is_ok());

    // What is removed, by its path, leaves space that later updates use. A
    // copy without it is shorter.
    rhizoid_io::update(&path, |f| {
        f.remove("notes/hour0")?;
        f.remove("notes/hour1")
    })?;
    let compact = path.with_extension("compact.root");
    let len = rhizoid_io::compact(&path, &compact)?;
    let before = std::fs::metadata(&path)?.len();
    let file = File::open(&compact)?;
    println!("{before} bytes, {len} compacted");
    println!(
        "{} samples, notes of hour 0: {}, of hour 2: {}",
        file.tree("samples")?.len(),
        file.contains("notes/hour0"),
        file.contains("notes/hour2"),
    );
    Ok(())
}
