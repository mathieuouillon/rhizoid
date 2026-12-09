//! Lists a file in an S3 bucket, through a store built in code: the
//! credentials and region of the environment, as `AmazonS3Builder::from_env`
//! reads them, and a timeout that a URL does not give. With
//! `with_rhizoid`, the store signs and sends its requests with rhizoid's
//! Rust (no C). For a URL alone, `ObjectStoreSource::from_url` does the same.
//!
//! ```text
//! cargo run -p rhizoid-object-store --features aws --example s3 -- s3://BUCKET/KEY
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use std::sync::Arc;
use std::time::Duration;

use object_store::ClientOptions;
use object_store::aws::AmazonS3Builder;
use rhizoid_object_store::{ObjectStoreSource, WithRhizoid as _};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::args().nth(1).ok_or("usage: s3 s3://BUCKET/KEY")?;
    let (bucket, key) = url
        .strip_prefix("s3://")
        .and_then(|rest| rest.split_once('/'))
        .ok_or("not an s3://BUCKET/KEY URL")?;
    let store = AmazonS3Builder::from_env()
        .with_bucket_name(bucket)
        .with_client_options(ClientOptions::new().with_timeout(Duration::from_secs(120)))
        .with_rhizoid()
        .build()?;
    let file = rhizoid_io::File::from_source(ObjectStoreSource::open(Arc::new(store), key)?)?;
    for key in file.keys() {
        println!("{};{}  {}", key.name(), key.cycle(), key.class_name());
    }
    Ok(())
}
