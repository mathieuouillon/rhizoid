//! A class whose streamer was written by hand: the file does not describe
//! its bytes, and a decoder of your own reads them. ROOT's own such classes
//! need none: their decoders are built in.
//!
//! ```text
//! cargo run -p rhizoid-io --example decoder
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::streamer::Decoders;
use rhizoid_io::{DynObject, File, ReadOptions, Value};

/// Written by ROOT (`tests/cross/root_custom_streamers.C`).
const PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/root_custom_streamers.root"
);

fn main() -> rhizoid_io::Result<()> {
    // `TCanvas`, `TTime` and `RooRealVar` have streamers of their own,
    // read by the built-in decoders.
    let file = File::open(PATH)?;
    let canvas = file.get_dyn("canvas")?;
    println!(
        "{} {:?}, {} x {}",
        canvas.class(),
        canvas.str("fTitle")?,
        canvas.member("fCw")?,
        canvas.member("fCh")?
    );
    println!("TTime: {} ms", file.get_dyn("time")?.member("fMilliSec")?);
    let x = file.get_dyn("x")?;
    println!("RooRealVar x = {} ± {}", x.f64("_value")?, x.f64("_error")?);

    // `CsBase::Streamer` writes `fB` alone: no header, no version. The
    // file describes a header, then `fB`, so read so it is not right.
    let tree = file.tree("t")?;
    match tree.column::<Value>("base").and_then(|c| c.read(..)) {
        Ok(values) => println!("as described: {values:?}"),
        Err(e) => println!("as described: {e}"),
    }

    // A decoder reads what the streamer wrote.
    let decoders = Decoders::new().register("CsBase", |r| {
        let base = DynObject::new("CsBase").with("fB", r.read_i32()?);
        Ok(Value::Object(Box::new(base)))
    });
    let file = ReadOptions::new().decoders(decoders).open(PATH)?;
    let tree = file.tree("t")?;
    for (entry, value) in tree.column::<Value>("base")?.read(..)?.iter().enumerate() {
        if let Some(base) = value.as_object() {
            println!(
                "entry {entry}: {} fB = {}",
                base.class(),
                base.member("fB")?
            );
        }
    }
    Ok(())
}
