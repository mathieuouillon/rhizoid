//! Lists a remote file: over HTTP(S) or `WebDAV`, XRootD (`root://`,
//! `roots://`) or dCache's dcap (`dcap://`, `gsidcap://`). XRootD logs in
//! with a token or the grid's proxy, and `gsidcap://` with the proxy, found
//! where XRootD's and dCache's own clients find them.
//!
//! ```text
//! cargo run -p rhizoid-io --features http,xrootd-tls,xrootd-gsi,dcap-gsi --example remote -- URL
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::io::{DcapOptions, XrootdOptions};
use rhizoid_io::{File, ReadOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::args().nth(1).ok_or("usage: remote URL")?;
    // The library reads no environment: `from_env` looks, here and once.
    let file = File::open_url(
        &url,
        ReadOptions::new()
            .xrootd(XrootdOptions::from_env()?)
            .dcap(DcapOptions::from_env()?),
    )?;
    for key in file.keys() {
        println!("{};{}  {}", key.name(), key.cycle(), key.class_name());
    }
    println!("{} bytes", file.len());
    Ok(())
}
