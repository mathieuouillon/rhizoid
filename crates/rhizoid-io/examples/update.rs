//! Adds to a file in steps, each all or nothing, and shows that a failed one
//! leaves no trace.
//!
//! ```text
//! cargo run -p rhizoid-io --example update
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::objects::Named;
use rhizoid_io::{Error, File, Root};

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
            let mut t = f.tree_with::<Sample>(
                "samples",
                rhizoid_io::tree::TreeOptions::new().if_exists(rhizoid_io::tree::IfExists::Extend),
            )?;
            t.extend(samples(hour))?;
            t.finish()
        })?;
        let n = File::open(&path)?.tree("samples")?.len();
        println!("hour {hour}: {n} entries");
    }

    // An update that fails.
    let failed = rhizoid_io::update(&path, |f| {
        f.mkdir("notes")?.put("a", &Named::new("a", "never"))?;
        Err::<(), _>(Error::custom("the detector stopped"))
    });
    println!("failed: {:?}", failed.err().map(|e| e.to_string()));

    let file = File::open(&path)?;
    println!("notes: {}", file.root().subdir("notes").is_ok());
    let report = file.check()?;
    println!("{} records, sound: {}", report.records, report.is_ok());
    Ok(())
}
