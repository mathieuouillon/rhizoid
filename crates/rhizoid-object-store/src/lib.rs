//! Read ROOT files from object stores with **rhizoid**, and write new ones
//! ([`ObjectStoreSink`]): S3, GCS, Azure, HTTP and local files, through the
//! [`object_store`] crate.
//!
//! ```
//! use std::sync::Arc;
//! use object_store::local::LocalFileSystem;
//! use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadCache};
//! use rhizoid_io::{File, ReadOptions};
//! use rhizoid_object_store::{ObjectStoreSource, Runtime};
//! # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data");
//!
//! // One per process, shared by every sync source and sink.
//! let rt = Runtime::start()?;
//! let store = Arc::new(LocalFileSystem::new_with_prefix(dir)?);
//! let source = ObjectStoreSource::new(&rt, store, "uproot_trees.root")?;
//! // Coalesced and cached, as remote files are best read.
//! let source = ReadCache::new(Coalesce::new(source, CoalesceOptions::new()));
//! let file = File::from_source(source, ReadOptions::new())?;
//! assert_eq!(file.tree("events")?.len(), 1001);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! With the `aws`, `gcp`, `azure` or `http` feature,
//! [`ObjectStoreSource::from_url`] opens `s3://…`, `gs://…`, `az://…` or
//! `https://…` URLs, configured from the environment as `object_store`
//! does.
//!
//! # Sync and async
//!
//! - [`ObjectStoreSource`] and [`ObjectStoreSink`] are the sync API. Their
//!   requests run on a [`Runtime`], which nothing starts but
//!   [`Runtime::start`]. **Start one per process and share it**: a store
//!   pools its connections on the runtime that opened them. A sync call
//!   blocks the thread that makes it, as std's I/O does; from async code,
//!   make it in `spawn_blocking`.
//! - [`AsyncObjectStoreSource`] is the async API: its requests run on the
//!   caller's tokio runtime, and it takes no [`Runtime`]. Writing has no
//!   async type: finish an [`ObjectStoreSink`]'s file in `spawn_blocking`.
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
//! - Each range is one `get` with a byte range, or one for each 8 MiB of
//!   it; several run concurrently (10 at a time). `object_store`'s own `get_ranges` is not used: it
//!   merges ranges across 1 MiB gaps, which on ROOT's interleaved baskets
//!   can download most of a file. Wrap the source in
//!   [`Coalesce`](rhizoid_io::io::Coalesce) for merging within rhizoid's
//!   bounds, and in [`ReadCache`](rhizoid_io::io::ReadCache) for a cache
//!   of the head and recent metadata reads, as the example above does.
//! - Every request carries the `ETag` seen at open (`If-Match`), or the date
//!   when the `ETag` is weak, and those of every answer are compared with
//!   them, so a file replaced while it is read is an error, not a mix of two
//!   versions.
//! - Every response's length is checked against the request.
//! - Use one store object for sync sources and sinks, and another for
//!   async sources. A connection pooled by a tokio runtime that is not
//!   running at the moment stalls the request that picks it up. (One
//!   pooled by a runtime since dropped was closed with it: the request
//!   opens another.)
//!
//! Versioned with `object_store`: this release uses `object_store` 0.14.

use std::future::Future;
use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::time::SystemTime;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::{StreamExt as _, TryStreamExt as _};
use object_store::path::Path;
use object_store::{GetOptions, GetRange, ObjectMeta, ObjectStore, ObjectStoreExt as _};
use rhizoid_source::requests::{Pieces, Version};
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

/// Threads of a [`Runtime`]'s blocking pool: DNS lookups and local file
/// I/O.
const BLOCKING_THREADS: usize = 4;

/// The runtime of the sync API: the threads (named
/// `rhizoid-object-store`) that run the requests of [`ObjectStoreSource`]
/// and [`ObjectStoreSink`], and keep driving the connections a store pools
/// between calls. Two of them run from [`start`](Self::start); up to 4 more
/// are started when needed, for DNS lookups and local file I/O.
///
/// Nothing starts it but [`Runtime::start`]. **Start one per process and
/// share it** across every sync source and sink: a store pools its
/// connections on the runtime that opened them, so a store used on two
/// runtimes keeps connections on each. A clone is cheap (a reference
/// count); each source and sink keeps one, so the threads run until the
/// last clone is dropped.
///
/// Dropping the last clone tells the threads to stop, and does not wait
/// for them (tokio's `shutdown_background`): it never blocks, inside an
/// async runtime either. A DNS lookup still running ends on its own.
#[derive(Clone)]
pub struct Runtime {
    handle: tokio::runtime::Handle,
    #[expect(dead_code, reason = "held for its drop, which stops the threads")]
    owned: Arc<OwnedRuntime>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime").finish_non_exhaustive()
    }
}

/// The tokio runtime, shut down without waiting when dropped: tokio's own
/// drop waits for every blocking task without bound, and panics inside an
/// async runtime.
struct OwnedRuntime(Option<tokio::runtime::Runtime>);

impl Drop for OwnedRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

impl Runtime {
    /// Starts the threads of the sync API: two, and up to 4 more when
    /// needed (see [`Runtime`]).
    ///
    /// # Errors
    ///
    /// If the operating system cannot start its threads.
    pub fn start() -> io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(BLOCKING_THREADS)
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
            handle: rt.handle().clone(),
            owned: Arc::new(OwnedRuntime(Some(rt))),
        })
    }

    /// Runs `f` on the runtime's threads, and blocks the calling thread
    /// until it ends. The calling thread only waits, so this works from
    /// any thread, one of an async runtime included (where it blocks that
    /// thread, as std's I/O would).
    fn block_on<F>(&self, f: F) -> io::Result<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.handle.spawn(async move {
            // The receiver is gone only if the caller's thread is: nothing
            // is left to tell.
            let _ = tx.send(f.await);
        });
        rx.recv().map_err(|_| {
            io::Error::other(
                "a request of rhizoid-object-store ended without an answer: its task panicked",
            )
        })
    }
}

/// How often a request answered with another version is made again: as often
/// as an HTTP source's by default.
const VERSION_RETRIES: u32 = 3;

/// An object and its length as seen at open: what both sources read.
#[derive(Debug)]
struct Object {
    store: Arc<dyn ObjectStore>,
    path: Path,
    len: u64,
    /// The precondition that pins the version seen at open.
    pinned: GetOptions,
    /// That version, which every answer is compared with.
    version: Version,
}

/// Whether the store said a date: `object_store` gives 1970 for an HTTP
/// server that says none.
fn dated(meta: &ObjectMeta) -> bool {
    meta.last_modified.timestamp() != 0
}

fn version(meta: &ObjectMeta) -> Version {
    Version {
        e_tag: meta.e_tag.clone(),
        date: dated(meta).then(|| meta.last_modified.to_rfc3339()),
    }
}

/// The precondition that pins the version of `meta`: its `ETag`, or its date
/// when that is weak, which `If-Match` never matches (RFC 9110, 13.1.1), as
/// `HttpSource` does.
fn pinned(meta: &ObjectMeta) -> GetOptions {
    let weak = meta.e_tag.as_ref().is_some_and(|t| t.starts_with("W/"));
    GetOptions {
        if_match: meta.e_tag.clone().filter(|_| !weak),
        if_unmodified_since: (weak && dated(meta)).then_some(meta.last_modified),
        ..GetOptions::default()
    }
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

impl Object {
    /// The object's metadata, read now.
    async fn head(store: Arc<dyn ObjectStore>, path: Path) -> io::Result<Self> {
        let meta = store.head(&path).await.map_err(|e| store_error(&e))?;
        // By this machine's clock: the store's is not in the metadata.
        let age = SystemTime::now().duration_since(meta.last_modified.into());
        Ok(Self {
            store,
            path,
            len: meta.size,
            pinned: pinned(&meta),
            version: version(&meta).at_open(age.ok()),
        })
    }

    /// One range, not empty, in one request. An answer of another version is
    /// asked for again, as mirrors that answer in turn may give the first
    /// one's next: at once, as no server is to recover.
    fn get(&self, r: Range<u64>) -> impl Future<Output = io::Result<Bytes>> + Send + use<> {
        let (store, path) = (Arc::clone(&self.store), self.path.clone());
        let opened = self.version.clone();
        let options = GetOptions {
            range: Some(GetRange::Bounded(r.clone())),
            ..self.pinned.clone()
        };
        async move {
            let mut retries = VERSION_RETRIES;
            let answer = loop {
                let answer = store
                    .get_opts(&path, options.clone())
                    .await
                    .map_err(|e| store_error(&e))?;
                let Some(how) = opened.differs(&version(&answer.meta)) else {
                    break answer;
                };
                if retries == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("the object changed in the store while it was read: {how}"),
                    ));
                }
                retries -= 1;
            };
            let bytes = answer.bytes().await.map_err(|e| store_error(&e))?;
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
    ) -> impl Future<Output = io::Result<Vec<Bytes>>> + Send + use<> {
        let ranges: Vec<_> = ranges.iter().map(|r| r.start.get()..r.end.get()).collect();
        let past = ranges
            .iter()
            .find(|r| r.start < r.end && r.end > self.len)
            .map(|r| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{r:?} is beyond the {} bytes of the object", self.len),
                )
            });
        // Nothing is cut, however long, that is not in the object.
        let pieces = Pieces::new(if past.is_none() { &ranges } else { &[] });
        let requests: Vec<_> = pieces
            .as_slice()
            .iter()
            .map(|r| self.get(r.clone()))
            .collect();
        async move {
            if let Some(e) = past {
                return Err(e);
            }
            let got = futures_util::stream::iter(requests)
                .buffered(MAX_PARALLEL)
                .try_collect()
                .await?;
            pieces.join(got)
        }
    }

    fn get_one(
        &self,
        range: Range<FileOffset>,
    ) -> impl Future<Output = io::Result<Bytes>> + Send + use<> {
        let read = self.get_many(&[range]);
        async move { Ok(read.await?.into_iter().next().unwrap_or_default()) }
    }
}

/// A file in an object store, read from sync code by `rhizoid-io`
/// ([`ReadAt`]), on a [`Runtime`].
#[derive(Debug)]
pub struct ObjectStoreSource {
    object: Object,
    runtime: Runtime,
}

impl ObjectStoreSource {
    /// The object at `path` in `store`, read on `runtime`: its metadata
    /// now, its bytes by [`ReadAt`].
    ///
    /// # Errors
    ///
    /// If the object's metadata cannot be read (`NotFound` if it does not
    /// exist).
    pub fn new(
        runtime: &Runtime,
        store: Arc<dyn ObjectStore>,
        path: impl Into<Path>,
    ) -> io::Result<Self> {
        let object = runtime.block_on(Object::head(store, path.into()))??;
        Ok(Self {
            object,
            runtime: runtime.clone(),
        })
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

    /// The object's path in its store.
    pub fn path(&self) -> &Path {
        &self.object.path
    }
}

impl ReadAt for ObjectStoreSource {
    fn len(&self) -> io::Result<u64> {
        Ok(self.object.len)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        self.runtime.block_on(self.object.get_one(range))?
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        self.runtime.block_on(self.object.get_many(ranges))?
    }
}

/// A file in an object store, read from async code by `rhizoid-io`
/// ([`AsyncReadAt`], `rhizoid_io::File::open_async`), on the caller's
/// tokio runtime.
#[derive(Debug)]
pub struct AsyncObjectStoreSource {
    object: Object,
}

impl AsyncObjectStoreSource {
    /// The object at `path` in `store`: its metadata now, its bytes by
    /// [`AsyncReadAt`].
    ///
    /// # Errors
    ///
    /// If the object's metadata cannot be read (`NotFound` if it does not
    /// exist).
    pub async fn new(store: Arc<dyn ObjectStore>, path: impl Into<Path>) -> io::Result<Self> {
        Ok(Self {
            object: Object::head(store, path.into()).await?,
        })
    }

    /// The object named by a URL, as
    /// [`ObjectStoreSource::from_url`] names it.
    ///
    /// # Errors
    ///
    /// As [`ObjectStoreSource::from_url`].
    pub async fn from_url(url: &str) -> io::Result<Self> {
        let (store, path) = stores::store_for(url, stores::environment())?;
        Self::new(store, path).await
    }

    /// The object's path in its store.
    pub fn path(&self) -> &Path {
        &self.object.path
    }
}

impl AsyncReadAt for AsyncObjectStoreSource {
    fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
        let len = self.object.len;
        Box::pin(async move { Ok(len) })
    }

    fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
        Box::pin(self.object.get_one(range))
    }

    fn read_ranges(&self, ranges: Vec<Range<FileOffset>>) -> BoxFuture<'_, io::Result<Vec<Bytes>>> {
        Box::pin(self.object.get_many(&ranges))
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
/// use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
/// use rhizoid_object_store::{ObjectStoreSink, ObjectStoreSource, Runtime};
///
/// let rt = Runtime::start()?;
/// let store = Arc::new(InMemory::new());
/// let sink = ObjectStoreSink::new(&rt, store.clone(), "out/run.root");
/// let file = FileWriter::create_in(sink, "run.root", WriteOptions::new())?;
/// file.put("note", &Named::new("note", "written to a store"))?;
/// file.finish()?; // uploaded here, on `rt`
///
/// let source = ObjectStoreSource::new(&rt, store, "out/run.root")?;
/// let back: Named = File::from_source(source, ReadOptions::new())?.get("note")?;
/// assert_eq!(back.title(), "written to a store");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// The file takes its size in memory until it is finished. `finish`
/// blocks its thread until the upload ends: from async code, finish the
/// file in `spawn_blocking`.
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
    /// A sink for the object at `path` of `store`, uploaded on `runtime`:
    /// give it to [`FileWriter::create_in`](rhizoid_io::FileWriter::create_in),
    /// whose `finish` uploads it.
    pub fn new(runtime: &Runtime, store: Arc<dyn ObjectStore>, path: impl Into<Path>) -> Self {
        Self {
            runtime: runtime.clone(),
            store,
            path: path.into(),
            data: Vec::new(),
        }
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
        let (store, path) = (Arc::clone(&self.store), self.path.clone());
        self.runtime
            .block_on(async move { store.put(&path, payload).await })?
            .map_err(|e| store_error(&e))?;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A store's error keeps its kind: an object not there, an object that
    /// changed while read, an operation the store does not do, and any other.
    #[test]
    fn store_errors_keep_their_kind() {
        let missing = store_error(&object_store::Error::NotFound {
            path: "f.root".into(),
            source: "no such key".into(),
        });
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            missing.to_string(),
            "Object at location f.root not found: no such key"
        );
        let changed = store_error(&object_store::Error::Precondition {
            path: "f.root".into(),
            source: "etag differs".into(),
        });
        assert_eq!(changed.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            changed.to_string(),
            "the object changed in the store while it was read: \
             Request precondition failure for path f.root: etag differs"
        );
        let unsupported = store_error(&object_store::Error::NotSupported {
            source: "no ranges".into(),
        });
        assert_eq!(unsupported.kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            unsupported.to_string(),
            "Operation not supported: no ranges"
        );
        let other = store_error(&object_store::Error::Generic {
            store: "S3",
            source: "broken".into(),
        });
        assert_eq!(other.kind(), io::ErrorKind::Other);
        assert_eq!(other.to_string(), "Generic S3 error: broken");
    }
}
