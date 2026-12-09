//! Stores built by hand, without C: [`WithRhizoid`].

/// Gives an `object_store` builder rhizoid's HTTP client and signing, so
/// that a store built by hand (credentials, retries or a region set in
/// code) needs no C: the builders of S3 (`aws`), GCS (`gcp`), Azure
/// (`azure`) and HTTP (`http`) servers, with this crate's feature of the
/// same name.
///
/// ```rust,no_run
/// # #[cfg(feature = "aws")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
///
/// use object_store::aws::AmazonS3Builder;
/// use rhizoid_object_store::{ObjectStoreSource, WithRhizoid as _};
///
/// let store = AmazonS3Builder::new()
///     .with_bucket_name("runs")
///     .with_region("eu-west-3")
///     .with_access_key_id("AKIA…")
///     .with_secret_access_key("…")
///     .with_rhizoid()
///     .build()?;
/// let source = ObjectStoreSource::open(Arc::new(store), "2026/events.root")?;
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "aws"))]
/// # fn main() {}
/// ```
///
/// The client is rhizoid-io's: TLS by rustls with graviola, checked
/// against the operating system's trusted roots; its options
/// (`with_client_options`, or the builder's own `with_*`) apply as they do
/// to `object_store`'s own client. Those it cannot apply are an error of
/// `build` (or of the first request whose client needs them) that names
/// them: root certificates (`ClientOptions::with_root_certificate`; add
/// them to the system's), `allow_invalid_certificates`,
/// `disable_system_certificates`, `http2_only`, `proxy_ca_certificate` with
/// a proxy. Requests carry rhizoid's user agent unless one is set.
///
/// Without it, a builder has no HTTP client with this crate's features
/// alone (`build` fails with "no built-in HTTP transport"); `object_store`'s
/// own (its `aws`, `gcp`, `azure` or `http` feature) brings aws-lc-rs, C.
/// [`ObjectStoreSource::from_url`](crate::ObjectStoreSource::from_url)
/// builds its stores this way.
pub trait WithRhizoid: sealed::Sealed + Sized {
    /// The builder, with rhizoid's HTTP client and, for the stores that
    /// sign their requests, rhizoid's signing (SHA-256, HMAC-SHA256,
    /// RS256: `RustCrypto`).
    #[must_use]
    fn with_rhizoid(self) -> Self;
}

mod sealed {
    /// Only the builders this crate knows take [`super::WithRhizoid`].
    pub trait Sealed {}
}

#[cfg(feature = "aws")]
impl sealed::Sealed for object_store::aws::AmazonS3Builder {}

#[cfg(feature = "aws")]
impl WithRhizoid for object_store::aws::AmazonS3Builder {
    fn with_rhizoid(self) -> Self {
        self.with_crypto_provider(std::sync::Arc::new(crate::crypto::RustCrypto))
            .with_http_connector(crate::connector::Connector)
    }
}

#[cfg(feature = "gcp")]
impl sealed::Sealed for object_store::gcp::GoogleCloudStorageBuilder {}

#[cfg(feature = "gcp")]
impl WithRhizoid for object_store::gcp::GoogleCloudStorageBuilder {
    fn with_rhizoid(self) -> Self {
        self.with_crypto_provider(std::sync::Arc::new(crate::crypto::RustCrypto))
            .with_http_connector(crate::connector::Connector)
    }
}

#[cfg(feature = "azure")]
impl sealed::Sealed for object_store::azure::MicrosoftAzureBuilder {}

#[cfg(feature = "azure")]
impl WithRhizoid for object_store::azure::MicrosoftAzureBuilder {
    fn with_rhizoid(self) -> Self {
        self.with_crypto_provider(std::sync::Arc::new(crate::crypto::RustCrypto))
            .with_http_connector(crate::connector::Connector)
    }
}

#[cfg(feature = "http")]
impl sealed::Sealed for object_store::http::HttpBuilder {}

#[cfg(feature = "http")]
impl WithRhizoid for object_store::http::HttpBuilder {
    /// The builder, with rhizoid's HTTP client (an HTTP store signs
    /// nothing).
    fn with_rhizoid(self) -> Self {
        self.with_http_connector(crate::connector::Connector)
    }
}
