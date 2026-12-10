//! Read ROOT files from object stores with **rhizoid**, and write new ones
//! ([`ObjectStoreSink`]): S3, GCS, Azure, HTTP and local files, through the
//! [`object_store`] crate.
//!
//! ```
//! use std::sync::Arc;
//! use object_store::local::LocalFileSystem;
//! use rhizoid_object_store::{ObjectStoreSource, Runtime};
//! # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data");
//!
//! let rt = Runtime::start()?;   // two threads, until the last clone is dropped
//! let store = Arc::new(LocalFileSystem::new_with_prefix(dir)?);
//! let source = ObjectStoreSource::open(&rt, store, "uproot_trees.root")?;   // coalesced and cached
//! let file = rhizoid_io::File::from_source(source)?;
//! assert_eq!(file.tree("events")?.len(), 1001);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! With the `aws`, `gcp`, `azure` or `http` feature,
//! [`ObjectStoreSource::from_url`] opens `s3://…`, `gs://…`, `az://…` or
//! `https://…` URLs, configured from the environment as `object_store`
//! does.
//!
//! # No C
//!
//! The crate is Rust alone, with every feature. Its features turn on
//! `object_store`'s `*-base` ones, without the aws-lc-rs (C) of
//! `object_store`'s `aws`, `gcp`, `azure` and `http`: the stores of
//! `from_url` sign their requests with `RustCrypto` and send them with
//! rhizoid-io's HTTP client (graviola's TLS, the operating system's trusted
//! roots, rhizoid's user agent unless `user_agent` is set). A store you
//! build yourself gets the same with [`WithRhizoid::with_rhizoid`], called
//! on its builder before `build`: credentials, retries and client options
//! set in code apply, and those rhizoid's client cannot apply (root
//! certificates among them) are an error that names them. Without it, an
//! S3, GCS, Azure or HTTP builder has no HTTP client: its `build` is an
//! error. Where rhizoid's TLS cannot run (a processor without the
//! instructions graviola needs, or an architecture other than `x86_64` and
//! `aarch64`), these stores refuse `https://` at once, with an error that
//! says so, and are not retried.
//!
//! The example `s3` (`examples/s3.rs`) reads a file through an S3 store
//! built in code.
//!
//! # How reads are made
//!
//! - Each range is one `get` with a byte range; several run concurrently
//!   (10 at a time). `object_store`'s own `get_ranges` is not used: it
//!   merges ranges across 1 MiB gaps, which on ROOT's interleaved baskets
//!   can download most of a file. Wrap the source in
//!   [`Coalesce`] (as [`ObjectStoreSource::open`]
//!   does) for merging within rhizoid's bounds.
//! - Every request carries the `ETag` seen at open (`If-Match`), so a file
//!   replaced while it is read is an error, not a mix of two versions.
//! - Every response's length is checked against the request.
//! - The sync constructors and `ReadAt` run the requests on the
//!   [`Runtime`] they are given, which the caller starts with
//!   [`Runtime::start`]: two threads, until its last clone is dropped.
//!   From inside an async runtime, use the [`AsyncReadAt`] implementation
//!   and the `_async` constructors instead, which take no runtime (the
//!   sync methods return an error there rather than block it).
//! - A store pools its connections on the runtime that opened them. Give
//!   every sync source and sink of a store the same [`Runtime`], and use
//!   another store for async sources: a connection pooled by a runtime
//!   that is not running stalls the request that picks it up.
//!
//! Versioned with `object_store`: this release uses `object_store` 0.14.

use std::future::Future;
use std::io;
use std::ops::Range;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::{StreamExt as _, TryStreamExt as _};
use object_store::path::Path;
use object_store::{GetOptions, GetRange, ObjectStore, ObjectStoreExt as _};
use rhizoid_io::io::{Coalesce, ReadCache};
use rhizoid_source::{AsyncReadAt, FileOffset, ReadAt};

#[cfg(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http"))]
mod builders;
#[cfg(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http"))]
mod connector;
#[cfg(any(feature = "aws", feature = "gcp", feature = "azure"))]
mod crypto;
mod stores;
/// The HTTP file server of rhizoid-io's tests.
#[cfg(all(test, feature = "http"))]
#[path = "../../rhizoid-io/tests/support/server.rs"]
mod test_server;

#[cfg(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http"))]
pub use builders::WithRhizoid;

/// Requests in flight for one `read_ranges` call.
const MAX_PARALLEL: usize = 10;

/// The runtime of the sync API: two worker threads (named
/// `rhizoid-object-store`) that run the requests of the sync constructors,
/// of [`ReadAt`] and of [`ObjectStoreSink`]'s upload, and keep driving the
/// connections a store pools between calls.
///
/// Nothing starts it but [`Runtime::start`]. Its threads run until the
/// last clone is dropped. A clone is cheap (a reference count), and each
/// sync source and sink keeps one. Start one and share it across all sync
/// sources and sinks: a store pools its connections on the runtime that
/// opened them, and a connection pooled by a runtime that is no longer
/// running stalls the request that picks it up.
///
/// Dropping the last clone stops the threads, and waits for them, out of
/// an async runtime. Inside one, where waiting would block it, it tells
/// them to stop and returns at once (tokio's `shutdown_background`).
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<OwnedRuntime>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime").finish_non_exhaustive()
    }
}

/// The tokio runtime, held so that its `Drop` cannot panic: tokio's
/// panics when dropped inside an async runtime.
struct OwnedRuntime(Option<tokio::runtime::Runtime>);

impl Drop for OwnedRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            rt.shutdown_background();
        }
    }
}

impl Runtime {
    /// Starts a runtime of two threads, for the sync API.
    ///
    /// # Errors
    ///
    /// If the operating system cannot start its threads.
    pub fn start() -> io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("rhizoid-object-store")
            .enable_all()
            .build()
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("the threads of rhizoid-object-store's runtime could not start: {e}"),
                )
            })?;
        Ok(Self {
            inner: Arc::new(OwnedRuntime(Some(rt))),
        })
    }

    /// Runs `f` to completion, unless called from inside an async
    /// runtime, where blocking would stall (or panic) it.
    fn block_on<F: Future>(&self, f: F) -> io::Result<F::Output> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a synchronous call of rhizoid-object-store was made from inside an async \
                 runtime, which it would block; use the `_async` constructors and the \
                 AsyncReadAt implementation there",
            ));
        }
        match &self.inner.0 {
            Some(rt) => Ok(rt.block_on(f)),
            // Taken only by `Drop`, after which no clone is left.
            None => Err(io::Error::other(
                "rhizoid-object-store's runtime was shut down",
            )),
        }
    }
}

/// A file in an object store, readable by `rhizoid-io`.
#[derive(Debug)]
pub struct ObjectStoreSource {
    store: Arc<dyn ObjectStore>,
    path: Path,
    len: u64,
    e_tag: Option<String>,
    /// The runtime of [`ReadAt`]: none for a source opened from async code.
    runtime: Option<Runtime>,
}

fn store_error(e: &object_store::Error) -> io::Error {
    let kind = match e {
        object_store::Error::NotFound { .. } => io::ErrorKind::NotFound,
        object_store::Error::Precondition { .. } => io::ErrorKind::InvalidData,
        object_store::Error::NotSupported { .. } => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    let message = match e {
        object_store::Error::Precondition { .. } => {
            format!("the object changed in the store while it was read: {e}")
        }
        _ => e.to_string(),
    };
    io::Error::new(kind, message)
}

impl ObjectStoreSource {
    /// The object at `path` in `store`, read on `runtime` (its metadata
    /// now, its bytes by [`ReadAt`]).
    ///
    /// # Errors
    ///
    /// `Unsupported` if called from inside an async runtime; if the
    /// object's metadata cannot be read (`NotFound` if it does not exist).
    pub fn new(
        runtime: &Runtime,
        store: Arc<dyn ObjectStore>,
        path: impl Into<Path>,
    ) -> io::Result<Self> {
        let path = path.into();
        let meta = runtime
            .block_on(store.head(&path))?
            .map_err(|e| store_error(&e))?;
        Ok(Self::with_meta(store, path, meta, Some(runtime.clone())))
    }

    /// The object at `path` in `store`, from async code (for
    /// [`AsyncReadAt`], `rhizoid_io::File::open_async`). Its [`ReadAt`]
    /// is an error: it has no [`Runtime`].
    ///
    /// # Errors
    ///
    /// If the object's metadata cannot be read (`NotFound` if it does not
    /// exist).
    pub async fn new_async(store: Arc<dyn ObjectStore>, path: impl Into<Path>) -> io::Result<Self> {
        let path = path.into();
        let meta = store.head(&path).await.map_err(|e| store_error(&e))?;
        Ok(Self::with_meta(store, path, meta, None))
    }

    /// [`new_async`](Self::new_async), with bounded coalescing.
    ///
    /// # Errors
    ///
    /// As [`new_async`](Self::new_async).
    pub async fn open_async(
        store: Arc<dyn ObjectStore>,
        path: impl Into<Path>,
    ) -> io::Result<Coalesce<Self>> {
        Ok(Coalesce::new(Self::new_async(store, path).await?))
    }

    fn with_meta(
        store: Arc<dyn ObjectStore>,
        path: Path,
        meta: object_store::ObjectMeta,
        runtime: Option<Runtime>,
    ) -> Self {
        Self {
            store,
            path,
            len: meta.size,
            e_tag: meta.e_tag,
            runtime,
        }
    }

    /// [`new`](Self::new), wrapped as remote files are best read: bounded
    /// coalescing and a cache of the head and recent metadata reads.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn open(
        runtime: &Runtime,
        store: Arc<dyn ObjectStore>,
        path: impl Into<Path>,
    ) -> io::Result<ReadCache<Coalesce<Self>>> {
        Ok(ReadCache::new(Coalesce::new(Self::new(
            runtime, store, path,
        )?)))
    }

    /// The object named by a URL (`s3://bucket/key`, `gs://…`, `az://…`,
    /// `https://…`, `file:///…`), with the store configured from the
    /// environment (credentials, region, client options), as
    /// `object_store::parse_url_opts` does with `std::env::vars()`; the
    /// store signs with `RustCrypto` and sends with rhizoid-io's HTTP client
    /// (see [No C](crate#no-c)).
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a URL that names no store, or a store that cannot
    /// be set up from it and the environment (an option rhizoid's client
    /// cannot honour, such as `allow_invalid_certificates`, is named);
    /// `Unsupported` for a store whose feature (`aws`, `gcp`, `azure`,
    /// `http`) is off; then as [`new`](Self::new).
    pub fn from_url(runtime: &Runtime, url: &str) -> io::Result<Self> {
        let (store, path) = stores::store_for(url, stores::environment())?;
        Self::new(runtime, store, path)
    }

    /// [`from_url`](Self::from_url), from async code.
    ///
    /// # Errors
    ///
    /// As [`from_url`](Self::from_url).
    pub async fn from_url_async(url: &str) -> io::Result<Self> {
        let (store, path) = stores::store_for(url, stores::environment())?;
        Self::new_async(store, path).await
    }

    /// The object's path in its store.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The runtime of the sync reads, or an error for a source opened from
    /// async code.
    fn runtime(&self) -> io::Result<&Runtime> {
        self.runtime.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{}: the source was opened from async code (`new_async`, `open_async` or \
                     `from_url_async`), and has no runtime for synchronous reads; open it \
                     with `new`, `open` or `from_url`, or read it through AsyncReadAt",
                    self.path
                ),
            )
        })
    }

    fn get(&self, r: Range<u64>) -> impl Future<Output = io::Result<Bytes>> + Send + 'static {
        let (store, path, e_tag, len) = (
            Arc::clone(&self.store),
            self.path.clone(),
            self.e_tag.clone(),
            self.len,
        );
        async move {
            if r.start >= r.end {
                return Ok(Bytes::new());
            }
            if r.end > len {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{r:?} is beyond the {len} bytes of the object"),
                ));
            }
            let options = GetOptions {
                range: Some(GetRange::Bounded(r.clone())),
                if_match: e_tag,
                ..GetOptions::default()
            };
            let bytes = store
                .get_opts(&path, options)
                .await
                .map_err(|e| store_error(&e))?
                .bytes()
                .await
                .map_err(|e| store_error(&e))?;
            if u64::try_from(bytes.len()).ok() != Some(r.end - r.start) {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{} bytes received for {r:?}", bytes.len()),
                ));
            }
            Ok(bytes)
        }
    }

    fn get_many(
        &self,
        ranges: &[Range<FileOffset>],
    ) -> impl Future<Output = io::Result<Vec<Bytes>>> + Send + 'static {
        let requests: Vec<_> = ranges
            .iter()
            .map(|r| self.get(r.start.get()..r.end.get()))
            .collect();
        futures_util::stream::iter(requests)
            .buffered(MAX_PARALLEL)
            .try_collect()
    }
}

/// A new ROOT file in an object store: what is written is kept in memory,
/// and uploaded as one object when the file is finished. An object store
/// has no write at a position, and a ROOT file's header is written last;
/// so the object appears whole, or not at all. A file that is not
/// completed is not uploaded: dropped, aborted, or whose `finish` fails
/// (a tree or `RNTuple` writer dropped before its own `finish`, say).
///
/// ```
/// use std::sync::Arc;
/// use object_store::memory::InMemory;
/// use rhizoid_io::objects::Named;
/// use rhizoid_object_store::{ObjectStoreSink, ObjectStoreSource, Runtime};
///
/// let rt = Runtime::start()?;
/// let store = Arc::new(InMemory::new());
/// let file = ObjectStoreSink::create(&rt, store.clone(), "out/run.root")?;
/// file.put("note", &Named::new("note", "written to a store"))?;
/// file.finish()?; // uploaded here, on `rt`
///
/// let source = ObjectStoreSource::open(&rt, store, "out/run.root")?;
/// let back: Named = rhizoid_io::File::from_source(source)?.get("note")?;
/// assert_eq!(back.title(), "written to a store");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// The file takes its size in memory until it is finished. From inside an
/// async runtime, finish it in `spawn_blocking`: the upload blocks.
pub struct ObjectStoreSink {
    runtime: Runtime,
    store: Arc<dyn ObjectStore>,
    path: Path,
    data: Vec<u8>,
}

impl std::fmt::Debug for ObjectStoreSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectStoreSink")
            .field("path", &self.path)
            .field("bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

impl ObjectStoreSink {
    /// A sink for the object at `path` of `store`, for
    /// [`WriteOptions::to_sink`](rhizoid_io::WriteOptions::to_sink),
    /// uploaded on `runtime`.
    pub fn new(runtime: &Runtime, store: Arc<dyn ObjectStore>, path: impl Into<Path>) -> Self {
        Self {
            runtime: runtime.clone(),
            store,
            path: path.into(),
            data: Vec::new(),
        }
    }

    /// Starts a file at `path` of `store`, with the default options: a
    /// [`FileWriter`](rhizoid_io::FileWriter) whose `finish` uploads it
    /// on `runtime`.
    ///
    /// # Errors
    ///
    /// As [`FileWriter::to_sink`](rhizoid_io::FileWriter::to_sink).
    pub fn create(
        runtime: &Runtime,
        store: Arc<dyn ObjectStore>,
        path: impl Into<Path>,
    ) -> rhizoid_io::Result<rhizoid_io::FileWriter> {
        let path = path.into();
        let name = path.filename().unwrap_or_default().to_owned();
        rhizoid_io::FileWriter::to_sink(Box::new(Self::new(runtime, store, path)), name)
    }
}

impl rhizoid_source::WriteAt for ObjectStoreSink {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        self.data.write_all_at(offset, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Uploads the file as it is: the object is replaced whole.
    fn sync(&mut self) -> io::Result<()> {
        let payload = object_store::PutPayload::from(Bytes::copy_from_slice(&self.data));
        self.runtime
            .block_on(self.store.put(&self.path, payload))?
            .map_err(|e| store_error(&e))?;
        Ok(())
    }
}

impl ReadAt for ObjectStoreSource {
    fn len(&self) -> io::Result<u64> {
        Ok(self.len)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        self.runtime()?
            .block_on(self.get(range.start.get()..range.end.get()))?
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        self.runtime()?.block_on(self.get_many(ranges))?
    }
}

impl AsyncReadAt for ObjectStoreSource {
    fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
        let len = self.len;
        Box::pin(async move { Ok(len) })
    }

    fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
        Box::pin(self.get(range.start.get()..range.end.get()))
    }

    fn read_ranges(&self, ranges: Vec<Range<FileOffset>>) -> BoxFuture<'_, io::Result<Vec<Bytes>>> {
        Box::pin(self.get_many(&ranges))
    }
}

/// The README's examples, compiled and run as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

/// The examples of the documentation site, compiled and run as doctests.
#[cfg(doctest)]
#[doc = include_str!("../../../website/docs/guides/object-stores.md")]
struct SiteObjectStores;
