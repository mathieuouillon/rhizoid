//! Lists a remote file and says what that took: over HTTP(S), XRootD
//! (`root://`, `roots://`) or dCache's dcap (`dcap://`, `gsidcap://`). The
//! XRootD and dcap logins use the credentials XRootD's and dCache's own
//! clients would find: a token, or the grid's proxy and authorities.
//!
//! ```text
//! cargo run -p rhizoid-io --features http,xrootd-tls,xrootd-gsi,dcap-gsi --example remote -- URL
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::io::{
    Coalesce, Counted, DcapOptions, DcapSource, HttpSource, ReadCache, XrootdOptions, XrootdSource,
};
use rhizoid_io::{File, ReadAt};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let url = std::env::args().nth(1).ok_or("usage: remote URL")?;
    // The library reads no environment: `from_env` is asked for here.
    match url.split_once("://").map(|(scheme, _)| scheme) {
        Some("root" | "roots") => list(XrootdSource::with(&url, XrootdOptions::from_env()?)?),
        Some("dcap" | "gsidcap") => list(DcapSource::with(&url, DcapOptions::from_env()?)?),
        _ => list(HttpSource::new(url.as_str())?),
    }
}

/// Lists the keys of the file `source` reads, and the bytes and requests
/// that took.
fn list(source: impl ReadAt + 'static) -> Result<()> {
    let source = Counted::new(source);
    let stats = source.stats_handle();
    // As `File::open_url` reads: coalesced, with a cache of the metadata.
    let file = File::from_source(ReadCache::new(Coalesce::new(source)))?;
    for key in file.keys() {
        println!("{};{}  {}", key.name(), key.cycle(), key.class_name());
    }
    let s = stats();
    println!(
        "{} of {} bytes, in {} requests",
        s.bytes,
        file.len(),
        s.calls
    );
    Ok(())
}
