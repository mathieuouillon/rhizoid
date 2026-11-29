//! Lists a file on the web or on an XRootD server, and says what that took.
//!
//! ```text
//! cargo run -p rhizoid-io --features http,xrootd --example remote -- URL
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::io::{Coalesce, Counted, HttpSource, ReadCache, XrootdSource};
use rhizoid_io::{File, ReadOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::args().nth(1).ok_or("usage: remote URL")?;
    let options = ReadOptions::default();
    let (file, calls): (File, Box<dyn Fn() -> rhizoid_io::io::SourceStats>) =
        if url.starts_with("root://") {
            let source = Counted::new(XrootdSource::new(&url)?);
            let stats = source.stats_handle();
            let file = File::from_source(ReadCache::new(Coalesce::new(source)), options)?;
            (file, Box::new(stats))
        } else {
            let source = Counted::new(HttpSource::new(url.as_str())?);
            let stats = source.stats_handle();
            let file = File::from_source(ReadCache::new(Coalesce::new(source)), options)?;
            (file, Box::new(stats))
        };
    for key in file.keys() {
        println!("{};{}  {}", key.name(), key.cycle(), key.class_name());
    }
    let s = calls();
    println!(
        "{} of {} bytes, in {} requests",
        s.bytes,
        file.len(),
        s.calls
    );
    Ok(())
}
