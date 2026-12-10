//! Lists a file in an S3 bucket, through a store built in code: the
//! credentials, region and client options of the environment, as
//! `AmazonS3Builder::from_env` reads them, and a timeout set here. With
//! `with_rhizoid`, the store signs and sends its requests with rhizoid's
//! Rust (no C). For a URL alone, without options in code,
//! `ObjectStoreSource::from_url` builds the store from the environment.
//!
//! ```text
//! cargo run -p rhizoid-object-store --features aws --example s3 -- s3://BUCKET/KEY
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use std::sync::Arc;

use object_store::ClientConfigKey;
use object_store::aws::{AmazonS3Builder, AmazonS3ConfigKey};
use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadCache};
use rhizoid_object_store::{ObjectStoreSource, Runtime, WithRhizoid as _};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::args().nth(1).ok_or("usage: s3 s3://BUCKET/KEY")?;
    // The key as it is named in the bucket, not percent-encoded.
    let (bucket, key) = url
        .strip_prefix("s3://")
        .and_then(|rest| rest.split_once('/'))
        .filter(|(_, key)| !key.is_empty())
        .ok_or("not an s3://BUCKET/KEY URL")?;
    // `with_config` keeps the client options `from_env` read, where
    // `with_client_options` would replace them all.
    let timeout = AmazonS3ConfigKey::Client(ClientConfigKey::Timeout);
    let store = AmazonS3Builder::from_env()
        .with_bucket_name(bucket)
        .with_config(timeout, "120s")
        .with_rhizoid()
        .build()?;
    // The runtime the requests run on: two threads, until it is dropped.
    let rt = Runtime::start()?;
    let file = rhizoid_io::File::from_source(
        ReadCache::new(Coalesce::new(
            ObjectStoreSource::new(&rt, Arc::new(store), key)?,
            CoalesceOptions::default(),
        )),
        rhizoid_io::ReadOptions::new(),
    )?;
    for key in file.keys() {
        println!("{};{}  {}", key.name(), key.cycle(), key.class_name());
    }
    Ok(())
}
