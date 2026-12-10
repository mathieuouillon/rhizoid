//! Moving bytes: the source traits (re-exported from
//! `rhizoid-source`), adapters that make remote reads cheap
//! ([`Coalesce`], [`ReadCache`]), and remote sources: HTTP(S) with the
//! `http` feature ([`HttpSource`], [`HttpPool`]), XRootD (`root://`) with
//! the `xrootd` feature ([`XrootdSource`]) and `roots://` with
//! `xrootd-tls`, dCache's dcap (`dcap://`) with the `dcap` feature
//! ([`DcapSource`]), and `gsidcap://` with `dcap-gsi`. Their options
//! ([`XrootdOptions`], [`DcapOptions`]) have no credentials by default:
//! their `from_env` finds them where XRootD's and dCache's own clients do.
//!
//! Adapters compose: a remote file is typically read through
//! `ReadCache<Coalesce<HttpSource>>`, as [`File::open_url`](crate::File::open_url) builds it.
//!
//! Files are written through sinks: [`MemorySink`], and with their features
//! `HttpSink` (a new file, sent whole when it is finished) and `XrootdSink`
//! (a new file on an XRootD server, or one updated there in place).

mod cache;
mod coalesce;
#[cfg(all(feature = "dcap", not(target_arch = "wasm32")))]
pub(crate) mod dcap;
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
mod http;
#[cfg(all(feature = "http", feature = "async"))]
mod http_async;
#[cfg(feature = "http")]
mod http_common;
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
mod http_sink;
mod inline;
mod memory;
mod stats;
#[cfg(all(
    any(feature = "http", feature = "xrootd-tls", feature = "dcap-gsi"),
    not(target_arch = "wasm32")
))]
pub(crate) mod tls;
#[cfg(all(
    any(feature = "xrootd-gsi", feature = "dcap-gsi"),
    not(target_arch = "wasm32")
))]
mod x509;
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub(crate) mod xrootd;
#[cfg(all(feature = "xrootd", feature = "async", not(target_arch = "wasm32")))]
mod xrootd_async;
#[cfg(all(
    any(feature = "xrootd", feature = "dcap-gsi"),
    not(target_arch = "wasm32")
))]
mod xrootd_env;
#[cfg(all(feature = "xrootd-gsi", not(target_arch = "wasm32")))]
pub(crate) mod xrootd_gsi;
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub(crate) mod xrootd_proto;
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
mod xrootd_sign;
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub(crate) mod xrootd_sink;
#[cfg(all(feature = "xrootd-tls", not(target_arch = "wasm32")))]
mod xrootd_tls;

pub use rhizoid_source::{AsyncReadAt, FileOffset, LocalAsyncReadAt, ReadAt, WriteAt};

pub use cache::ReadCache;
pub use coalesce::{Coalesce, CoalesceOptions};
#[cfg(all(feature = "dcap", not(target_arch = "wasm32")))]
pub use dcap::{DcapOptions, DcapSource};
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
pub use http::{HttpPool, HttpPoolOptions, HttpSource};
#[cfg(all(feature = "http", feature = "async"))]
pub use http_async::AsyncHttpSource;
#[cfg(feature = "http")]
pub use http_common::HttpOptions;
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
pub use http_sink::HttpSink;
pub use inline::Inline;
pub use memory::MemorySink;
pub use stats::{Counted, SourceStats};
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub use xrootd::{XrootdOptions, XrootdSource};
#[cfg(all(feature = "xrootd", feature = "async", not(target_arch = "wasm32")))]
pub use xrootd_async::AsyncXrootdSource;
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub use xrootd_sink::XrootdSink;
#[cfg(all(feature = "xrootd-tls", not(target_arch = "wasm32")))]
pub use xrootd_tls::TlsConfig;
