//! Reading: [`File`], [`Directory`], [`KeyInfo`].

use core::fmt;
use core::ops::Range;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use rhizoid_source::{FileOffset, ReadAt};

use crate::compress;
use crate::core::buffer::RBuffer;
use crate::core::directory::{DirectoryRecord, FreeSegment, decode_free_list, decode_key_list};
use crate::core::error::{
    Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result, ResultExt, at_path,
};
use crate::core::header::FileHeader;
use crate::core::key::KeyHeader;
use crate::core::names::instead;
use crate::core::walk::{Step, walk};
use crate::ntuple::RNTuple;
use crate::other_files::{OtherFiles, Target, is_url, lexically_resolved, locate};
use crate::streamer::{
    self, Decoder, DynObject, FromDyn, OnMismatch, StreamerInfo, StreamerSet, Undecoded, Value,
};
use crate::tree::Tree;
use crate::url_hint::{PathUse, hint_url};

/// How tolerant reading is.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Strictness {
    /// Tolerate what ROOT tolerates (unclosed files, …) and report a
    /// [`Diagnostic`]. The default.
    #[default]
    Lenient,
    /// Turn every tolerated irregularity into an error. An object this
    /// version cannot decode is kept as its bytes in either mode: it is
    /// not irregular.
    Strict,
}

/// Bounds on what a file may make the reader allocate.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ReadLimits {
    max_object_bytes: u64,
    /// Read where the fuzz targets make their decoders themselves.
    pub(crate) max_deep_threads: u32,
}

impl ReadLimits {
    /// The default limits: 1 GiB per object, and 131 072 threads to read
    /// one with [`ReadOptions::deep_threads`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_object_bytes: 1 << 30,
            max_deep_threads: 1 << 17,
        }
    }

    /// Tight limits for untrusted input: 64 MiB per object, and 4096
    /// threads to read one with [`ReadOptions::deep_threads`].
    pub const fn untrusted() -> Self {
        Self {
            max_object_bytes: 64 << 20,
            max_deep_threads: 4096,
        }
    }

    /// Sets the largest decompressed object accepted. The default is 1 GiB.
    /// One read (of an object, a branch, a field) decodes to at most 8 times
    /// this, plus 64 bytes for each byte of the file. The baskets of a tree
    /// that a batch holds unpacked at once take no more than this together,
    /// however many threads read it, and so do those a reader keeps from one
    /// batch to the next; a batch of an `RNTuple` holds no more unpacked
    /// than the pages of its columns.
    #[must_use]
    pub const fn max_object_bytes(mut self, bytes: u64) -> Self {
        self.max_object_bytes = bytes;
        self
    }

    /// Sets the most threads reading one object may start with
    /// [`ReadOptions::deep_threads`]: 131 072 by default, 4096 for
    /// [`untrusted`](Self::untrusted). Past it, the read fails with
    /// [`ErrorKind::LimitExceeded`](crate::ErrorKind::LimitExceeded), whose
    /// message names this limit; at 0, so does any read that would continue
    /// on a thread of its own. Without `deep_threads`, no thread is started,
    /// and this does nothing.
    ///
    /// A read continues on a thread of its own when a step crosses 64 KiB
    /// below where it started: each value of a collection there starts one.
    /// The values of a file are as many as its bytes allow, so a small file
    /// could start a thread for each of thousands (about 20 µs each); this
    /// bounds them. The limit is for one object: a read of many objects (a
    /// basket or page of them) may start up to this many for each.
    ///
    /// A debug build starts far more than a release build (one for each
    /// branch of some trees, 20 540 at most in scikit-hep-testdata): with
    /// [`untrusted`](Self::untrusted), raise it in debug builds.
    #[must_use]
    pub const fn max_deep_threads(mut self, threads: u32) -> Self {
        self.max_deep_threads = threads;
        self
    }
}

/// The most bytes values made of a column may take, where the limits of the
/// file it was read from are not at hand: those of the default limits.
pub(crate) const DEFAULT_READ_BUDGET: u64 = OBJECTS_PER_READ << 30;

impl Default for ReadLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// Splits `FILE:path`, as ROOT, uproot and the `rhizoid` command name an
/// object of a file: the file, and the path inside it, empty if there is
/// none. The colons of a URL's scheme and port, and of a Windows drive, are
/// the file's.
///
/// ```
/// use rhizoid_io::split_target;
///
/// assert_eq!(split_target("run.root:dir/Events"), ("run.root", "dir/Events"));
/// assert_eq!(split_target("run.root"), ("run.root", ""));
/// let (file, path) = split_target("root://host:1094//data/run.root:Events");
/// assert_eq!((file, path), ("root://host:1094//data/run.root", "Events"));
/// ```
pub fn split_target(target: &str) -> (&str, &str) {
    let search_from = if let Some((scheme, rest)) = target.split_once("://") {
        let host_end = rest.find('/').unwrap_or(rest.len());
        scheme.len() + 3 + host_end
    } else if target.get(1..2) == Some(":") && target.starts_with(|c: char| c.is_ascii_alphabetic())
    {
        2
    } else {
        0
    };
    let searched = target.get(search_from..).unwrap_or_default();
    match searched.split_once(':') {
        Some((file, path)) => (
            target.get(..search_from + file.len()).unwrap_or(target),
            path,
        ),
        None => (target, ""),
    }
}

/// Options for opening a file: set some, then open it with them.
/// [`File::open`] and the like open one with the default options.
///
/// ```no_run
/// use rhizoid_io::{ReadLimits, ReadOptions};
///
/// // A file from a stranger.
/// let file = ReadOptions::new()
///     .limits(ReadLimits::untrusted())
///     .open("upload.root")?;
/// println!("{} keys", file.keys().count());
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[derive(Clone, Debug, Default)]
pub struct ReadOptions {
    strictness: Strictness,
    limits: ReadLimits,
    decoders: Arc<streamer::Decoders>,
    #[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
    xrootd: Option<crate::io::XrootdOptions>,
    #[cfg(all(feature = "dcap", not(target_arch = "wasm32")))]
    dcap: Option<crate::io::DcapOptions>,
    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    http: crate::io::HttpOptions,
    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    http_pool: crate::io::HttpPoolOptions,
    #[cfg(all(
        any(feature = "http", feature = "xrootd", feature = "dcap"),
        not(target_arch = "wasm32")
    ))]
    coalesce: crate::io::CoalesceOptions,
    other_files: OtherFiles,
    deep: streamer::Deep,
}

impl ReadOptions {
    /// The default options: lenient, with the default limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the strictness. The default is [`Strictness::Lenient`].
    #[must_use]
    pub fn strictness(mut self, s: Strictness) -> Self {
        self.strictness = s;
        self
    }

    /// Sets the allocation limits. The default is [`ReadLimits::default`].
    #[must_use]
    pub fn limits(mut self, l: ReadLimits) -> Self {
        self.limits = l;
        self
    }

    /// Whether objects that nest deeper than the caller's thread holds (a
    /// geometry's volumes and nodes, hundreds deep) are read on threads of
    /// rhizoid's own. The default is `false`.
    ///
    /// Off, a read of objects inside objects goes 256 KiB below where it
    /// starts on the stack of the thread that calls it, and one level more:
    /// past that, it fails with
    /// [`ErrorKind::LimitExceeded`](crate::ErrorKind::LimitExceeded) and a
    /// message that names this option, and starts no thread. A thread of
    /// 512 KiB holds that (Rust's threads have 2 MiB); one of less should
    /// set this option. A tree's branches take 70 KiB of it in a debug
    /// build, a small geometry 136 KiB (8 KiB and 27 KiB in a release
    /// build).
    ///
    /// Set it to read deeply nested objects (geometries): whether a file
    /// fits without it can depend on the build, as frames are larger in a
    /// debug build. For untrusted files, leave it off unless such objects
    /// must be read: a file nested too deep then fails with an error and
    /// starts no thread.
    ///
    /// On, past 64 KiB of the caller's stack, the read continues on a thread
    /// it starts, named `rhizoid-deep`, with a stack of 16 MiB, and on
    /// another one past 12 MiB of that one. A thread is started for each
    /// step that crosses that depth (each value of a collection there
    /// starts one), and each ends before the read returns (the read waits
    /// for it). Reading one object starts at most
    /// [`ReadLimits::max_deep_threads`], past which the read fails with
    /// [`ErrorKind::LimitExceeded`](crate::ErrorKind::LimitExceeded). If no
    /// thread can be had, the read continues where it is, and tries again at
    /// each step deeper; only threads started count. The
    /// [`decoders`](Self::decoders) registered for the classes of those
    /// objects run on those threads. The files a tree's baskets and friends
    /// are in are read with this setting too, and so are the trees and
    /// objects that [`merge`](crate::merge) and [`compact`](crate::compact)
    /// read ([`MergeOptions::read`](crate::MergeOptions::read),
    /// [`CompactOptions::read`](crate::CompactOptions::read)).
    ///
    /// On `wasm32`, which has no threads, this does nothing: objects nest
    /// at most 64 deep there, which its stack holds.
    #[must_use]
    pub fn deep_threads(mut self, yes: bool) -> Self {
        self.deep = streamer::Deep::read(yes);
        self
    }

    /// The same options, objects nested deep read as `deep` says: an
    /// update's, a merge's, a compaction's, whose errors name their own
    /// option.
    pub(crate) fn with_deep(mut self, deep: streamer::Deep) -> Self {
        self.deep = deep;
        self
    }

    /// Whether objects nested deep are read on threads of rhizoid's own,
    /// and how many one object may start.
    pub(crate) fn deep(&self) -> streamer::Deep {
        self.deep.at_most(self.limits.max_deep_threads)
    }

    /// Decodes the objects of the classes `decoders` names with them,
    /// before the built-in decoders and the file's class descriptions: for
    /// classes whose hand-written streamers the file does not describe (see
    /// [`Decoders`](crate::streamer::Decoders)). The files a tree's
    /// baskets and friends are in are read with them too.
    #[must_use]
    pub fn decoders(mut self, decoders: impl Into<Arc<streamer::Decoders>>) -> Self {
        self.decoders = decoders.into();
        self
    }

    /// How `root://` and `roots://` URLs are opened (feature `xrootd`):
    /// retries, timeouts and credentials, such as
    /// [`XrootdOptions::from_env`](crate::io::XrootdOptions::from_env)
    /// finds. The files a tree's baskets and friends are in are opened with
    /// them too. The default is
    /// [`XrootdOptions::default`](crate::io::XrootdOptions), which has no
    /// credentials.
    #[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
    #[must_use]
    pub fn xrootd(mut self, options: crate::io::XrootdOptions) -> Self {
        self.xrootd = Some(options);
        self
    }

    /// How `dcap://` and `gsidcap://` URLs are opened (feature `dcap`):
    /// retries, timeouts and, for `gsidcap://` (feature `dcap-gsi`), the
    /// proxy and the authorities, such as `DcapOptions::from_env` finds.
    /// The other files a tree names are opened with them too. The
    /// default is [`DcapOptions::default`](crate::io::DcapOptions).
    #[cfg(all(feature = "dcap", not(target_arch = "wasm32")))]
    #[must_use]
    pub fn dcap(mut self, options: crate::io::DcapOptions) -> Self {
        self.dcap = Some(options);
        self
    }

    /// How `http://`, `https://`, `dav://` and `davs://` URLs are read
    /// (feature `http`): retries and how requests are split. The other
    /// files a tree names are read with them too. The default is
    /// [`HttpOptions::new`](crate::io::HttpOptions::new).
    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    #[must_use]
    pub fn http(mut self, options: crate::io::HttpOptions) -> Self {
        self.http = options;
        self
    }

    /// The pool each HTTP file is read through (feature `http`): its cap
    /// on requests in flight and its timeout. The other files a tree names
    /// are read with it too. The default is
    /// [`HttpPoolOptions::new`](crate::io::HttpPoolOptions::new). For a
    /// client of yours (what every request must carry, a proxy), make the
    /// source yourself and open it with [`File::from_source`].
    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    #[must_use]
    pub fn http_pool(mut self, options: crate::io::HttpPoolOptions) -> Self {
        self.http_pool = options;
        self
    }

    /// How the reads of a remote file are merged: the largest gap merged
    /// over and the most a merged request may over-read. The default is
    /// [`CoalesceOptions::new`](crate::io::CoalesceOptions::new).
    #[cfg(all(
        any(feature = "http", feature = "xrootd", feature = "dcap"),
        not(target_arch = "wasm32")
    ))]
    #[must_use]
    pub fn coalesce(mut self, options: crate::io::CoalesceOptions) -> Self {
        self.coalesce = options;
        self
    }

    /// Reads the other files a tree names (of its baskets, or of its
    /// friends) by an absolute path, a URL or a name with `..`, when that
    /// file is in one of the places `places` allows; the default allows
    /// none, and reads only the files named next to the tree's. See
    /// [`OtherFiles`]. Those files are opened with these options too.
    #[must_use]
    pub fn other_files(mut self, places: OtherFiles) -> Self {
        self.other_files = places;
        self
    }

    /// Opens a local file with these options, as [`File::open`] does with
    /// the default ones.
    ///
    /// # Errors
    ///
    /// As [`File::open`]. With [`Strictness::Strict`], `Strict` for a file
    /// that was not closed, or is truncated, which is not recovered.
    pub fn open(self, path: impl AsRef<Path>) -> Result<File> {
        File::open_local(path.as_ref(), PathUse::Open, self)
    }

    /// Opens a remote file with these options, as [`File::open_url`] does
    /// with the default ones, which have no credentials.
    ///
    /// # Errors
    ///
    /// As [`File::open_url`] and [`open`](Self::open).
    #[cfg(all(
        any(feature = "http", feature = "xrootd", feature = "dcap"),
        not(target_arch = "wasm32")
    ))]
    pub fn open_url(self, url: &str) -> Result<File> {
        // A local path, as ROOT takes `file:`: `file:/p`, `file:///p`,
        // `file://localhost/p`, percent-encoded; on Windows, `file:///C:/p`
        // and `file://C:/p`.
        if let Some(rest) = url.strip_prefix("file:") {
            return self.open(crate::other_files::file_url_path(url, rest)?);
        }
        let scheme = url
            .split_once("://")
            .map(|(s, _)| s.to_ascii_lowercase())
            .unwrap_or_default();
        match scheme.as_str() {
            // WebDAV is HTTP: ROOT reads `dav[s]:` through Davix.
            #[cfg(feature = "http")]
            "dav" | "davs" => {
                let rest = url.split_once("://").map_or(url, |(_, r)| r);
                let http = if scheme == "davs" { "https" } else { "http" };
                remote_http(format!("{http}://{rest}"), &self)
                    .and_then(|source| self.open_source(source))
                    .map(|file| file.located(url))
                    .context(Context::File(url.to_owned()))
            }
            #[cfg(feature = "http")]
            "http" | "https" => remote_http(url.to_owned(), &self)
                .and_then(|source| self.open_source(source))
                .map(|file| file.located(url))
                .context(Context::File(url.to_owned())),
            #[cfg(feature = "xrootd")]
            "root" | "xroot" | "roots" | "xroots" => {
                crate::io::XrootdSource::new(url, self.xrootd.clone().unwrap_or_default())
                    .map(|source| remote(source, &self))
                    .map_err(Error::from)
            }
            .and_then(|source| self.open_source(source))
            .map(|file| file.located(url))
            .context(Context::File(url.to_owned())),
            #[cfg(feature = "dcap")]
            "dcap" | "gsidcap" => {
                crate::io::DcapSource::new(url, self.dcap.clone().unwrap_or_default())
                    .map(|source| remote(source, &self))
                    .map_err(Error::from)
            }
            .and_then(|source| self.open_source(source))
            .map(|file| file.located(url))
            .context(Context::File(url.to_owned())),
            #[cfg(not(feature = "http"))]
            "http" | "https" | "dav" | "davs" => Err(Error::unsupported(
                "http(s):// and dav(s):// URLs need rhizoid-io's `http` feature",
            )),
            #[cfg(not(feature = "xrootd"))]
            "root" | "xroot" | "roots" | "xroots" => Err(Error::unsupported(
                "root:// URLs need rhizoid-io's `xrootd` feature",
            )),
            "s3" | "s3a" | "gs" | "az" | "adl" | "azure" | "abfs" | "abfss" => {
                Err(Error::unsupported(format!(
                    "{url:?}: object stores are read by the `rhizoid-object-store` crate \
                     (`Runtime::start`, `ObjectStoreSource::from_url`, then `File::from_source`)"
                )))
            }
            #[cfg(not(feature = "dcap"))]
            "dcap" | "gsidcap" => Err(Error::unsupported(format!(
                "{scheme}:// URLs need rhizoid-io's `{}` feature",
                if scheme == "gsidcap" {
                    "dcap-gsi"
                } else {
                    "dcap"
                }
            ))),
            // libdcap's other tunnels: a prefix to `dcap` names a library
            // that authenticates or encrypts the door's line.
            "krbdcap" => Err(Error::unsupported(format!(
                "{url:?}: dcap with Kerberos authentication is not read: it needs Kerberos \
                 (GSSAPI), which has no maintained pure-Rust client; read the file over \
                 gsidcap://, dcap:// if the door takes it without authentication, or \
                 root:// or https://"
            ))),
            "ssldcap" => Err(Error::unsupported(format!(
                "{url:?}: dcap over TLS with a password (libdcap's ssl tunnel) is not read: \
                 dCache has no door for it (its dcap doors are plain, password, Kerberos and \
                 GSI); read the file over gsidcap://, dcap:// if the door takes it without \
                 authentication, or root:// or https://"
            ))),
            "telnetdcap" => Err(Error::unsupported(format!(
                "{url:?}: dcap with a password (libdcap's telnet tunnel) is not read; read the \
                 file over gsidcap://, dcap:// if the door takes it without authentication, or \
                 root:// or https://"
            ))),
            "dcaps" => Err(Error::unsupported(format!(
                "{url:?}: dCache's client has no dcaps://; read the file over gsidcap://, \
                 dcap://, root:// or https://"
            ))),
            "dcache" => Err(Error::unsupported(format!(
                "{url:?}: dcache: names a file of a mounted dCache namespace, whose door \
                 libdcap finds there; name the door instead: dcap://host:22125/pnfs/…"
            ))),
            "rootd" | "rootk" | "rootug" | "rootup" => Err(Error::unsupported(format!(
                "{url:?}: ROOT's own file daemon, which ROOT no longer has; \
                 open the file over root:// (XRootD)"
            ))),
            _ => Err(Error::unsupported(format!(
                "not a URL rhizoid can open (file, http, https, dav, davs, root, roots, dcap, gsidcap): {url:?}"
            ))),
        }
    }

    /// Opens any [`ReadAt`] source with these options, as
    /// [`File::from_source`] does with the default ones.
    ///
    /// # Errors
    ///
    /// As [`open`](Self::open).
    pub fn open_source(self, source: impl ReadAt + 'static) -> Result<File> {
        File::from_arc(Arc::new(source), self)
    }
}

/// A remote source as remote files are best read: coalesced reads and a
/// cache of the head and recent metadata reads.
#[cfg(all(
    any(feature = "http", feature = "xrootd", feature = "dcap"),
    not(target_arch = "wasm32")
))]
fn remote<S: ReadAt>(
    source: S,
    options: &ReadOptions,
) -> crate::io::ReadCache<crate::io::Coalesce<S>> {
    crate::io::ReadCache::new(crate::io::Coalesce::new(source, options.coalesce))
}

/// A file served over HTTP(S), with a pool of its own, read as [`remote`]
/// says.
#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
fn remote_http(
    url: String,
    options: &ReadOptions,
) -> Result<crate::io::ReadCache<crate::io::Coalesce<crate::io::HttpSource>>> {
    let pool = crate::io::HttpPool::new(options.http_pool)?;
    let source = crate::io::HttpSource::new(url, pool, options.http)?;
    Ok(remote(source, options))
}

/// How many times the object limit one read may decode to, and how many
/// bytes for each byte of the file: far more than any file ROOT writes, and
/// a bound on what a crafted one expands to.
const OBJECTS_PER_READ: u64 = 8;
const DECODED_PER_BYTE: u64 = 64;

/// Reads `len` bytes at `at`, once the source is known to hold them: a size
/// read from a file is a claim, and a source may allocate what it is asked
/// for before it finds the end.
pub(crate) fn fetch(
    source: &dyn ReadAt,
    at: FileOffset,
    len: u64,
    file_len: u64,
) -> Result<bytes::Bytes> {
    match at.checked_add(len) {
        Some(end) if end.get() <= file_len => source.read_at(at..end).map_err(Error::from),
        _ => Err(Error::unexpected_eof(format!(
            "{len} bytes at {at} are past the end of the file ({file_len} bytes)"
        ))),
    }
    .context(Context::Offset(at))
}

/// A source with parts of it in memory, in file order.
struct Held {
    source: Arc<dyn ReadAt>,
    parts: Vec<(Range<FileOffset>, bytes::Bytes)>,
}

impl ReadAt for Held {
    fn len(&self) -> std::io::Result<u64> {
        self.source.len()
    }

    fn read_at(&self, range: Range<FileOffset>) -> std::io::Result<bytes::Bytes> {
        let i = self.parts.partition_point(|(r, _)| r.start <= range.start);
        let held = i.checked_sub(1).and_then(|i| self.parts.get(i));
        if let Some((at, bytes)) = held
            && let Ok(from) = usize::try_from(range.start.get() - at.start.get())
            && let Ok(n) = usize::try_from(range.end.get().saturating_sub(range.start.get()))
            && from.checked_add(n).is_some_and(|to| to <= bytes.len())
        {
            return Ok(bytes.slice(from..from + n));
        }
        self.source.read_at(range)
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> std::io::Result<Vec<bytes::Bytes>> {
        self.source.read_ranges(ranges)
    }
}

/// What reading objects of a file may still take, all together: bytes read
/// of the file, and bytes those decompress to. Records do not overlap, so
/// each read once they are no more than the file has; in a crafted file, any
/// number of keys can be on the same bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Allowance {
    stored: u64,
    decoded: u64,
}

impl Allowance {
    /// What the objects of `file` take, each read once, with room for the
    /// few records that `RNTuple`s share (page lists). They are decompressed
    /// one at a time: how much in all bounds the time, not the memory.
    pub(crate) fn of_file(file: &File) -> Self {
        Self {
            stored: file.len().saturating_mul(2),
            decoded: file.read_budget(),
        }
    }

    /// The same, of its directories alone: no writer compresses them, and a
    /// key takes several times its bytes in memory.
    pub(crate) fn of_directories(len: u64) -> Self {
        let stored = len.saturating_mul(2);
        Self {
            stored,
            decoded: stored,
        }
    }

    /// No bound but those of each read.
    pub(crate) fn unbounded() -> Self {
        Self {
            stored: u64::MAX,
            decoded: u64::MAX,
        }
    }

    /// Takes what a read of `stored` bytes that decompress to `decoded` does.
    ///
    /// # Errors
    ///
    /// `LimitExceeded` if that is more than what is left.
    pub(crate) fn take(&mut self, stored: u64, decoded: u64) -> Result<()> {
        let left = |have: u64, n: u64| {
            have.checked_sub(n).ok_or_else(|| {
                Error::limit_exceeded(
                    "what the file's keys refer to is too much to read: more than twice the \
                     bytes of the file, so they overlap, or more than an update decompresses",
                )
            })
        };
        (self.stored, self.decoded) = (left(self.stored, stored)?, left(self.decoded, decoded)?);
        Ok(())
    }

    /// The most bytes one more object may decompress to.
    pub(crate) fn decoded(&self) -> u64 {
        self.decoded
    }
}

/// The most directories a file remembers the keys of.
const MAX_CACHED_DIRS: usize = 1024;

/// An open ROOT file. Cheap to clone; `Send + Sync`; reads take `&self`.
#[derive(Clone)]
pub struct File {
    inner: Arc<Inner>,
    /// Outside `inner`, so a handle can be pointed at another source of the
    /// same bytes ([`File::with_source`]).
    source: Arc<dyn ReadAt>,
    kind: SourceKind,
    /// Of a handle that reads one of the columns of a batch.
    apart: Option<Arc<Apart>>,
}

/// How one of several columns is read, so that all are what they are when
/// read one after the other.
struct Apart {
    /// With others read at the same time, each on a thread: it then stays on
    /// its own. One that waited there for others to unpack its baskets might
    /// be given a whole column to read meanwhile, and in that one another,
    /// with no bound but the stack's end.
    beside: Option<Beside>,
    /// Whether it was given up, for want of room beside the others.
    crowded: AtomicBool,
    /// What was tolerated in it, to be recorded in the columns' order.
    diagnostics: Mutex<Vec<Diagnostic>>,
}

/// What the columns read at the same time have in common: the bytes of the
/// baskets they hold unpacked, all together.
#[derive(Clone, Debug, Default)]
pub struct Beside(Arc<Mutex<u64>>);

/// The bytes of the baskets a column holds unpacked beside others, until
/// this is dropped.
pub(crate) struct Room {
    beside: Beside,
    bytes: u64,
}

impl Beside {
    fn held(&self) -> MutexGuard<'_, u64> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        *self.beside.held() -= self.bytes;
    }
}

/// What a file's source is, for how a batch asks it for bytes.
#[derive(Copy, Clone, PartialEq, Eq)]
enum SourceKind {
    /// A file on a local disk ([`File::open`]), which is read a range at a time, however many
    /// are asked for at once.
    Disk,
    /// Any other, which may take a round trip for each call.
    Any,
    /// Bytes fetched before; whoever fetches them counts the requests.
    Prefetched,
}

/// The keys of a directory, in the order of its key list, and (once a key
/// is looked up) their order by name and cycle.
pub(crate) struct KeyList {
    keys: Vec<KeyHeader>,
    by_name: OnceLock<Vec<u32>>,
}

impl KeyList {
    fn new(keys: Vec<KeyHeader>) -> Self {
        Self {
            keys,
            by_name: OnceLock::new(),
        }
    }

    /// The key of `name`: of that cycle, or of the highest cycle, whatever
    /// their order in the list. Of keys of one cycle, the first in the list
    /// is the one, as in ROOT, which reads the first that matches.
    fn find(&self, name: &str, cycle: Option<u16>) -> Option<&KeyHeader> {
        let order = self.by_name.get_or_init(|| {
            let mut order: Vec<u32> =
                (0..u32::try_from(self.keys.len()).unwrap_or(u32::MAX)).collect();
            order.sort_by_key(|&i| {
                let k = self.at(i);
                (
                    k.map(|k| k.name.as_str()),
                    k.map(|k| k.cycle.unsigned_abs()),
                    core::cmp::Reverse(i),
                )
            });
            order
        });
        let name_of = |i: &u32| self.at(*i).map_or("", |k| k.name.as_str());
        let lo = order.partition_point(|i| name_of(i) < name);
        let hi = order.partition_point(|i| name_of(i) <= name);
        let same = order.get(lo..hi)?;
        match cycle {
            Some(c) => same
                .iter()
                .rev()
                .filter_map(|&i| self.at(i))
                .find(|k| k.cycle.unsigned_abs() == c),
            None => same.last().and_then(|&i| self.at(i)),
        }
    }

    fn at(&self, i: u32) -> Option<&KeyHeader> {
        self.keys.get(usize::try_from(i).ok()?)
    }
}

impl core::ops::Deref for KeyList {
    type Target = [KeyHeader];
    fn deref(&self) -> &[KeyHeader] {
        &self.keys
    }
}

struct Inner {
    len: u64,
    header: FileHeader,
    name: String,
    title: String,
    root: Arc<KeyList>,
    /// The keys of the subdirectories opened so far, by where each
    /// directory's key is: a path is not walked from the disk twice.
    dirs: Mutex<HashMap<FileOffset, Arc<KeyList>>>,
    options: ReadOptions,
    diagnostics: Mutex<Vec<Diagnostic>>,
    streamers: OnceLock<Arc<StreamerSet>>,
    /// The path or URL it was opened from, if it was.
    location: OnceLock<String>,
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("File")
            .field("name", &self.inner.name)
            .field("len", &self.inner.len)
            .field("version", &self.inner.header.version())
            .field("keys", &self.inner.root.len())
            .finish_non_exhaustive()
    }
}

impl File {
    /// Opens a local file, with the default options: lenient, and bounded by
    /// [`ReadLimits::default`]. [`ReadOptions::open`] opens it with others,
    /// such as tighter limits for a file from a stranger.
    ///
    /// # Errors
    ///
    /// I/O errors, `NotRootFile`, or `Malformed` if the header or root
    /// directory cannot be decoded. Unclosed or truncated files are recovered
    /// (see [`File::diagnostics`]); with [`Strictness::Strict`], they are an
    /// error. A read that fails is an error in either mode, never taken for
    /// damage.
    /// The error for a URL says what opens it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        ReadOptions::new().open(path)
    }

    /// [`File::open`], for a call that has another way to take a URL.
    pub(crate) fn open_local(
        path: &Path,
        given_for: PathUse,
        options: ReadOptions,
    ) -> Result<Self> {
        let f = std::fs::File::open(path).map_err(|e| {
            // `FILE:path`, which names an object in a file.
            let target = path.to_str().unwrap_or_default();
            let (file, inside) = split_target(target);
            if !inside.is_empty() && Path::new(file).is_file() {
                return Error::not_found(format!(
                    "no file `{target}`; `{inside}` in `{file}` is opened by the file, then by name"
                ));
            }
            hint_url(path, given_for, at_path("open", path, e))
        })?;
        let mut file = Self::from_arc(Arc::new(f), options)
            .map_err(|e| e.with_context(Context::file(path)))?;
        file.kind = SourceKind::Disk;
        // Others are found next to it, from where it is now: a later
        // change of the current directory changes nothing. A path that is
        // no string is nowhere.
        let here = std::path::absolute(path).map(|p| lexically_resolved(&p));
        Ok(match here.as_deref().ok().and_then(Path::to_str) {
            Some(here) => file.located(here),
            None => file,
        })
    }

    /// Opens a remote file, with the default options, which have no
    /// credentials: [`ReadOptions::open_url`] opens it with others. Its
    /// reads are coalesced ([`Coalesce`](crate::io::Coalesce)) and its
    /// metadata cached ([`ReadCache`](crate::io::ReadCache)), as remote
    /// files are best read:
    ///
    /// - `file:` URLs (`file:///p`, `file://localhost/p`, `file:/p`), as
    ///   the local paths they name ([`File::open`]);
    /// - `http://` and `https://`, and `WebDAV`'s `dav://` and `davs://` as
    ///   those (feature `http`):
    ///   [`HttpSource`](crate::io::HttpSource), with a pool of its own;
    /// - `root://` and `xroot://`, as `root://host[:port]//path` (feature
    ///   `xrootd`), and `roots://` and `xroots://` (feature `xrootd-tls`):
    ///   [`XrootdSource`](crate::io::XrootdSource), with the options of
    ///   [`ReadOptions::xrootd`]: give credentials there, such as
    ///   `XrootdOptions::from_env` finds;
    /// - `dcap://`, as `dcap://host[:port]/path` (feature `dcap`), and
    ///   `gsidcap://` (feature `dcap-gsi`):
    ///   [`DcapSource`](crate::io::DcapSource), with the options of
    ///   [`ReadOptions::dcap`]. `gsidcap://` needs a proxy: give it there,
    ///   such as `DcapOptions::from_env` finds.
    ///
    /// # Errors
    ///
    /// As [`File::open`], plus network errors; `Unsupported` for a scheme
    /// whose feature is not enabled, or another scheme: object stores
    /// (`s3://`, `gs://`, `az://`: the `rhizoid-object-store` crate reads
    /// them) and dcap with Kerberos or a password (`krbdcap://`,
    /// `ssldcap://`, `telnetdcap://`) are refused, naming what to use
    /// instead.
    #[cfg(all(
        any(feature = "http", feature = "xrootd", feature = "dcap"),
        not(target_arch = "wasm32")
    ))]
    pub fn open_url(url: &str) -> Result<Self> {
        ReadOptions::new().open_url(url)
    }

    /// Opens any [`ReadAt`] source (bytes in memory, a file, a source of
    /// yours), with the default options: [`ReadOptions::open_source`] opens
    /// it with others.
    ///
    /// # Errors
    ///
    /// As [`File::open`].
    pub fn from_source(source: impl ReadAt + 'static) -> Result<Self> {
        ReadOptions::new().open_source(source)
    }

    pub(crate) fn from_arc(source: Arc<dyn ReadAt>, options: ReadOptions) -> Result<Self> {
        let len = source.len()?;
        let probe = len.min(FileHeader::PROBE_LEN);
        let probe = fetch(&*source, FileOffset::new(0), probe, len)
            .map_err(|e| e.reading("the file header"))?;
        let mut header = FileHeader::decode(&probe)?;

        // The TFile key at fBEGIN: key header, then TNamed (name, title), then
        // the root directory record.
        let begin = header.begin();
        let file_rec_len = u64::from(header.nbytes_name) + 60;
        let rec = fetch(&*source, begin, file_rec_len, len)?;
        let mut r = RBuffer::new(&rec, 0).at(begin);
        KeyHeader::decode(&mut r).context(Context::Offset(begin))?;
        let name = r.read_string()?;
        let title = r.read_string()?;
        let dir_at = usize::try_from(header.nbytes_name)
            .map_err(|_| Error::malformed("fNbytesName too large"))?;
        let dir_bytes = rec
            .get(dir_at..)
            .ok_or_else(|| Error::malformed("root directory record is truncated"))?;
        let root_dir = DirectoryRecord::decode(
            &mut RBuffer::new(dir_bytes, 0)
                .at(FileOffset::new(begin.get() + u64::from(header.nbytes_name))),
        )?;

        let mut diagnostics = Vec::new();
        let limit = options.limits.max_object_bytes;
        let keys = match read_keys(&*source, &root_dir, len, header.end, limit) {
            Ok(keys) => keys,
            Err(e) => {
                // What was not read may be whole: only bytes that are there,
                // and wrong, are recovered from.
                if e.source_failed() {
                    return Err(e);
                }
                let damage = matches!(e.kind(), ErrorKind::Malformed | ErrorKind::UnexpectedEof);
                if options.strictness == Strictness::Strict && !damage {
                    return Err(e);
                }
                if options.strictness == Strictness::Strict {
                    return Err(Error::new(
                        ErrorKind::Strict,
                        format!("the key list is unreadable and recovery is disabled: {e}"),
                    ));
                }
                let (keys, info) = recover(&*source, &header, &root_dir, len)?;
                if let Some(info) = info {
                    header.seek_info = info.seek_key;
                    header.nbytes_info = info.nbytes;
                }
                diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Recovered,
                    format!("file was not closed or is truncated ({e}); recovered {} keys by walking the records", keys.len()),
                    None,
                ));
                keys
            }
        };

        Ok(Self {
            source,
            kind: SourceKind::Any,
            apart: None,
            inner: Arc::new(Inner {
                len,
                header,
                name,
                title,
                root: Arc::new(KeyList::new(keys)),
                dirs: Mutex::new(HashMap::new()),
                options,
                diagnostics: Mutex::new(diagnostics),
                streamers: OnceLock::new(),
                location: OnceLock::new(),
            }),
        })
    }

    /// The file header.
    pub fn header(&self) -> &FileHeader {
        &self.inner.header
    }

    /// The file's name, as stored in the file.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The file's title.
    pub fn title(&self) -> &str {
        &self.inner.title
    }

    /// The size of the file in bytes.
    pub fn len(&self) -> u64 {
        self.inner.len
    }

    /// Whether the file has no bytes (never true for a valid file).
    pub fn is_empty(&self) -> bool {
        self.inner.len == 0
    }

    /// The root directory.
    pub fn root(&self) -> Directory {
        Directory {
            file: self.clone(),
            path: String::new(),
            keys: Arc::clone(&self.inner.root),
        }
    }

    /// The keys of the root directory, every cycle, in the order of the key list (a name's
    /// cycles newest first, as ROOT lists them).
    pub fn keys(&self) -> impl Iterator<Item = KeyInfo<'_>> {
        self.inner.root.iter().map(KeyInfo)
    }

    /// Irregularities tolerated while reading (lenient mode).
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.inner
            .diagnostics
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether [`diagnostics`](Self::diagnostics) holds as many as a file
    /// keeps: what is tolerated from then on is not recorded.
    pub fn diagnostics_full(&self) -> bool {
        self.inner
            .diagnostics
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
            >= streamer::MAX_DIAGNOSTICS
    }

    pub(crate) fn source(&self) -> &dyn ReadAt {
        &*self.source
    }

    /// The source, if fetching the bytes of several columns from it in one
    /// call may be quicker than in one for each: none of a local disk, where
    /// it would only hold them in memory for longer.
    pub(crate) fn batch_source(&self) -> Option<Arc<dyn ReadAt>> {
        (self.kind != SourceKind::Disk).then(|| Arc::clone(&self.source))
    }

    /// Whether it reads bytes fetched before ([`File::with_source`]).
    pub(crate) fn is_prefetched(&self) -> bool {
        self.kind == SourceKind::Prefetched
    }

    /// The same file, reading its bytes from `source` instead: a batch and
    /// an async read point handles at the bytes they have fetched.
    pub(crate) fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            source,
            kind: SourceKind::Prefetched,
            apart: self.apart.clone(),
        }
    }

    /// The same file, taken for one on a local disk.
    #[cfg(all(test, feature = "rayon"))]
    pub(crate) fn on_disk(self) -> Self {
        Self {
            kind: SourceKind::Disk,
            ..self
        }
    }

    /// The same file, to read one of several columns with, on one thread
    /// `beside` those read at the same time, or alone: what is tolerated in
    /// it is given by [`told`](Self::told), and not recorded.
    pub(crate) fn apart(&self, beside: Option<&Beside>) -> Self {
        Self {
            apart: Some(Arc::new(Apart {
                beside: beside.cloned(),
                crowded: AtomicBool::new(false),
                diagnostics: Mutex::default(),
            })),
            ..self.clone()
        }
    }

    /// What was tolerated through this handle of [`apart`](Self::apart).
    #[cfg(feature = "rayon")]
    pub(crate) fn told(&self) -> Vec<Diagnostic> {
        self.apart.as_ref().map_or_else(Vec::new, |apart| {
            let mut told = apart
                .diagnostics
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            core::mem::take(&mut *told)
        })
    }

    /// Whether the column read through this handle of [`apart`](Self::apart)
    /// was given up, and is to be read alone.
    #[cfg(feature = "rayon")]
    pub(crate) fn crowded(&self) -> bool {
        let crowded = |apart: &Arc<Apart>| apart.crowded.load(Ordering::Relaxed);
        self.apart.as_ref().is_some_and(crowded)
    }

    /// Room to unpack baskets of so many bytes, beside the columns read at
    /// the same time, if there are: all together they hold no more than the
    /// largest object. Past that this column is given up, and does not wait:
    /// it may itself hold what others wait for.
    pub(crate) fn room(&self, bytes: u64) -> Result<Option<Room>> {
        let Some(apart) = &self.apart else {
            return Ok(None);
        };
        let Some(beside) = &apart.beside else {
            return Ok(None);
        };
        let mut held = beside.held();
        let all = held.checked_add(bytes);
        let Some(all) = all.filter(|&all| all <= self.max_object_bytes()) else {
            apart.crowded.store(true, Ordering::Relaxed);
            return Err(Error::limit_exceeded(
                "the baskets of the columns read together are too large",
            ));
        };
        *held = all;
        Ok(Some(Room {
            beside: beside.clone(),
            bytes,
        }))
    }

    /// `f` of each of `items`: as [`par_map`](crate::par_map), but on this
    /// thread when others read other columns.
    pub(crate) fn par_map<T: Sync, R: Send>(
        &self,
        items: &[T],
        f: impl Fn(&T) -> R + Sync + Send,
    ) -> Vec<R> {
        if self.one_thread() {
            return items.iter().map(f).collect();
        }
        crate::par_map(items, f)
    }

    /// How many baskets are unpacked at once: as
    /// [`par_window`](crate::par_window), but one when other threads read
    /// other columns.
    pub(crate) fn par_window(&self) -> usize {
        if self.one_thread() {
            return 1;
        }
        crate::par_window()
    }

    fn one_thread(&self) -> bool {
        self.apart
            .as_ref()
            .is_some_and(|apart| apart.beside.is_some())
    }

    /// The same file, noted as opened from `location`.
    fn located(self, location: &str) -> Self {
        let _ = self.inner.location.set(location.to_owned());
        self
    }

    /// The file `name` that a tree of this file names (of a branch's
    /// baskets, or of a friend), opened with this file's options, where the
    /// options' [`OtherFiles`] allow (see there).
    pub(crate) fn beside(&self, name: &str) -> Result<File> {
        let here = self.inner.location.get().map(String::as_str);
        let options = self.inner.options.clone();
        match locate(&options.other_files, here, name)? {
            Target::Local(file, path) => {
                let file = File::from_arc(Arc::new(file), options)
                    .map_err(|e| e.with_context(Context::file(&path)))?;
                Ok(match path.to_str() {
                    Some(path) => file.located(path),
                    None => file,
                })
            }
            Target::Url(url) => open_any(options, &url),
        }
    }

    pub(crate) fn max_object_bytes(&self) -> u64 {
        self.inner.options.limits.max_object_bytes
    }

    /// The most bytes one read may decode to: what the object limit allows,
    /// and what the file's size bears out.
    pub(crate) fn read_budget(&self) -> u64 {
        self.max_object_bytes()
            .saturating_mul(OBJECTS_PER_READ)
            .saturating_add(self.inner.len.saturating_mul(DECODED_PER_BYTE))
    }

    /// Whether the file has an object or a directory at `path`
    /// (`"dir/sub/name"`, optionally `";cycle"`).
    pub fn contains(&self, path: &str) -> bool {
        self.root().contains(path)
    }

    /// Opens an `RNTuple` by path (its anchor key, class `ROOT::RNTuple`).
    ///
    /// # Errors
    ///
    /// `NotFound`, `ClassMismatch` if the key is not an `RNTuple` anchor;
    /// `UnsupportedVersion` for another format epoch; `Unsupported` for
    /// unknown format features; read and format errors.
    pub fn rntuple(&self, path: &str) -> Result<RNTuple> {
        self.root().rntuple(path)
    }

    /// Opens a `TTree` (or a class derived from it, such as `TNtuple`) by
    /// path.
    ///
    /// # Errors
    ///
    /// As [`File::get_dyn`], plus `ClassMismatch` if the object is not a
    /// tree.
    pub fn tree(&self, path: &str) -> Result<Tree> {
        self.root().tree(path)
    }

    /// Records diagnostics, once each: reading the same thing again (or an
    /// async read retried after fetching more bytes) does not repeat them.
    pub(crate) fn add_diagnostics(&self, more: Vec<Diagnostic>) {
        let apart = self.apart.as_ref().map(|apart| &apart.diagnostics);
        Self::add_to(apart.unwrap_or(&self.inner.diagnostics), more);
    }

    fn add_to(all: &Mutex<Vec<Diagnostic>>, more: Vec<Diagnostic>) {
        if !more.is_empty() {
            let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
            for d in more {
                if all.len() >= streamer::MAX_DIAGNOSTICS {
                    break;
                }
                if !all.contains(&d) {
                    all.push(d);
                }
            }
        }
    }

    /// Reads an object by path (`"dir/sub/name"`, optionally `";cycle"`)
    /// into its typed model. Pointers to objects read before are copies of
    /// them ([`Value::expanded`]), a pointer to an object around it (a
    /// slice's pie, a node's mother volume) null; `Value`, `DynObject` and
    /// collections of `Value` keep them as [`Value::Ref`]s.
    ///
    /// Read as a [`Value`], an object this version cannot decode (of a
    /// class the file does not describe, or of a hand-written streamer
    /// rhizoid has no decoder for) is [`Value::Opaque`], its bytes, with a
    /// diagnostic, in either [`Strictness`]: it is not irregular. Its bytes
    /// are laid out for its key (the positions of the objects inside count
    /// from its start): [`DirWriter::copy_from`](crate::DirWriter::copy_from),
    /// `compact` and `merge` copy such a key byte for byte. Put into another
    /// object, they are written for their new place, or refused
    /// ([`Value::Opaque`]).
    ///
    /// # Errors
    ///
    /// As [`File::get_dyn`], plus `ClassMismatch` if the object is not of
    /// the model's class, and those of copying references. A typed model of
    /// an object this version cannot decode refuses it with `Unsupported`,
    /// saying why.
    pub fn get<T: FromDyn>(&self, path: &str) -> Result<T> {
        self.root().get(path)
    }

    /// Reads an object by path, decoded from its class description.
    ///
    /// # Errors
    ///
    /// `NotFound`, `InvalidPath`; `ClassMismatch` for a path through what is
    /// not a directory; `Unsupported` for classes this version
    /// cannot decode, saying why (read as a [`Value`] with
    /// [`get`](Self::get), such an object is kept as its bytes); read,
    /// decompression and format errors.
    pub fn get_dyn(&self, path: &str) -> Result<DynObject> {
        self.root().get_dyn(path)
    }

    /// [`get_dyn`](Self::get_dyn) without decoders of hand-written
    /// streamers; see [`Directory::get_dyn_undecoded`].
    pub(crate) fn get_dyn_undecoded(&self, path: &str) -> Result<DynObject> {
        self.root().get_dyn_undecoded(path)
    }

    /// The class descriptions stored in the file.
    ///
    /// # Errors
    ///
    /// Read and format errors of the `StreamerInfo` record.
    pub fn streamer_infos(&self) -> Result<Vec<StreamerInfo>> {
        Ok(self
            .streamer_set()?
            .iter()
            .map(|i| StreamerInfo::clone(i))
            .collect())
    }

    /// The schema rules the file holds (ROOT's `#pragma read` rules, which
    /// a dictionary embeds in the files it writes): their text, one each,
    /// as `sourceClass="…" … code="{…}"`. They are C++, which rhizoid does
    /// not run; it reads objects as the file describes them.
    ///
    /// # Errors
    ///
    /// Read, decompression and format errors of the `StreamerInfo` record.
    pub fn schema_rules(&self) -> Result<Vec<String>> {
        let h = &self.inner.header;
        if h.seek_info.get() == 0 || h.nbytes_info == 0 {
            return Ok(Vec::new());
        }
        let at = h.seek_info;
        let rec = fetch(&*self.source, at, u64::from(h.nbytes_info), self.inner.len)?;
        let key = KeyHeader::decode(&mut RBuffer::new(&rec, 0).at(at))?;
        let data = self.read_object(&key, "StreamerInfo")?;
        streamer::decode_rules(&data, u32::from(key.key_len), self.deep())
            .context(Context::Key("StreamerInfo".to_owned()))
    }

    pub(crate) fn streamer_set(&self) -> Result<Arc<StreamerSet>> {
        if let Some(set) = self.inner.streamers.get() {
            return Ok(Arc::clone(set));
        }
        let h = &self.inner.header;
        let set = if h.seek_info.get() == 0 || h.nbytes_info == 0 {
            StreamerSet::default()
        } else {
            let at = h.seek_info;
            let rec = fetch(&*self.source, at, u64::from(h.nbytes_info), self.inner.len)?;
            let key = KeyHeader::decode(&mut RBuffer::new(&rec, 0).at(at))?;
            let data = self.read_object(&key, "StreamerInfo")?;
            let (infos, diagnostics) = streamer::decode_list(&data, u32::from(key.key_len))
                .context(Context::Key("StreamerInfo".to_owned()))?;
            // Of the file, whichever column is the first to need it.
            Self::add_to(&self.inner.diagnostics, diagnostics);
            StreamerSet::new(infos)
        };
        Ok(Arc::clone(
            self.inner.streamers.get_or_init(|| Arc::new(set)),
        ))
    }

    /// The decoders the reader registered.
    pub(crate) fn decoders(&self) -> Arc<streamer::Decoders> {
        Arc::clone(&self.inner.options.decoders)
    }

    /// Whether objects nested deep are read on threads of rhizoid's own
    /// ([`ReadOptions::deep_threads`]), and how many one object may start
    /// ([`ReadLimits::max_deep_threads`]).
    pub(crate) fn deep(&self) -> streamer::Deep {
        self.inner.options.deep()
    }

    pub(crate) fn on_mismatch(&self) -> OnMismatch {
        match self.inner.options.strictness {
            Strictness::Lenient => OnMismatch::Reposition,
            Strictness::Strict => OnMismatch::Fail,
        }
    }

    /// Where every record of the file starts, and its length, in file
    /// order: what the walk of the file finds between its gaps.
    pub(crate) fn records(&self) -> Result<Vec<(u64, u32)>> {
        let h = &self.inner.header;
        let end = FileOffset::new(h.end.get().min(self.inner.len));
        let free = self.free_list()?;
        let mut records = Vec::new();
        let stopped = walk(&*self.source, h.begin(), end, &free, &mut |step| {
            if let Step::Record(key) = step {
                records.push((key.seek_key.get(), key.nbytes));
            }
            Ok(())
        })?;
        match stopped {
            Some(e) => Err(e),
            None => Ok(records),
        }
    }

    /// A record as it is stored: its key, then its data, compressed or
    /// not.
    pub(crate) fn stored_record(&self, seek: FileOffset, nbytes: u32) -> Result<Vec<u8>> {
        Ok(fetch(&*self.source, seek, u64::from(nbytes), self.inner.len)?.to_vec())
    }

    /// Reads and decompresses a record's object data.
    pub(crate) fn read_object(&self, key: &KeyHeader, path: &str) -> Result<Vec<u8>> {
        let limit = self.inner.options.limits.max_object_bytes;
        if u64::from(key.obj_len) > limit {
            return Err(Error::limit_exceeded(format!(
                "object of {} bytes exceeds the {limit}-byte limit \
                 (`ReadLimits::max_object_bytes`)",
                key.obj_len
            )))
            .context(Context::Key(path.to_owned()));
        }
        let rec = fetch(
            &*self.source,
            key.seek_key,
            u64::from(key.nbytes),
            self.inner.len,
        )
        .context(Context::Key(path.to_owned()))?;
        let data = rec
            .get(usize::from(key.key_len)..)
            .ok_or_else(|| Error::malformed("record shorter than its key"))?;
        let obj_len =
            usize::try_from(key.obj_len).map_err(|_| Error::malformed("ObjLen too large"))?;
        let out = if key.is_compressed() {
            compress::decompress(data, obj_len)
        } else {
            Ok(data.to_vec())
        };
        out.context(Context::Offset(key.seek_key))
            .context(Context::Key(path.to_owned()))
    }

    /// The record and the keys of the directory under `key` (`path` is its
    /// path, for errors), whose key list decompresses to `limit` bytes at
    /// most.
    pub(crate) fn directory_at(
        &self,
        key: &KeyHeader,
        path: &str,
        limit: u64,
    ) -> Result<(DirectoryRecord, Vec<KeyHeader>)> {
        let data = self.read_object(key, path)?;
        let record = DirectoryRecord::decode(
            &mut RBuffer::new(&data, u32::from(key.key_len)).at(key.seek_key),
        )
        .context(Context::Key(path.to_owned()))?;
        // ROOT writes no key list for an empty directory.
        if record.seek_keys.get() == 0 {
            return Ok((record, Vec::new()));
        }
        let keys = read_keys(
            &*self.source,
            &record,
            self.inner.len,
            self.inner.header.end,
            limit.min(self.max_object_bytes()),
        )
        .context(Context::Key(path.to_owned()))?;
        Ok((record, keys))
    }

    /// The same file, with the records at `places` read at once, in as few
    /// requests as the source makes of them, and served from memory. Those
    /// past the end of the file are left to the read that asks for them.
    pub(crate) fn holding(&self, places: &[(FileOffset, u32)]) -> Result<Self> {
        let mut ranges: Vec<_> = places
            .iter()
            .filter_map(|&(at, n)| Some(at..at.checked_add(u64::from(n))?))
            .filter(|r| r.end.get() <= self.inner.len && r.start < r.end)
            .collect();
        ranges.sort_unstable_by_key(|r| (r.start, r.end));
        ranges.dedup();
        let parts = self.source.read_ranges(&ranges)?;
        Ok(self.with_source(Arc::new(Held {
            source: Arc::clone(&self.source),
            parts: ranges.into_iter().zip(parts).collect(),
        })))
    }

    /// What the key `key` holds, `full` its path; see [`Directory::value`].
    pub(crate) fn object_at(
        &self,
        key: &KeyHeader,
        full: String,
        decoders: bool,
    ) -> Result<(Value, Option<Kept>)> {
        let data = self.read_object(key, &full)?;
        let set = self.streamer_set()?;
        let registered = self.decoders();
        let mut decoder = Decoder::new(&set, streamer::builtin(), self.on_mismatch())
            .deep(self.deep())
            .decoders(&registered)
            .using_decoders(decoders)
            .within(self.read_budget())
            .pid_offset(key.pid_offset);
        let mut r = RBuffer::new(&data, u32::from(key.key_len));
        if !key.is_compressed()
            && let Some(at) = key.seek_key.checked_add(u64::from(key.key_len))
        {
            r = r.at(at);
        }
        let mut value = match decoder.key(&mut r, &key.class_name) {
            Ok(value) => value,
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                let error = e.with_context(Context::Key(full));
                let mut diagnostics = decoder.into_diagnostics();
                diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Irregular,
                    format!(
                        "kept an object of class {} undecoded: {error}",
                        key.class_name
                    ),
                    Some(key.seek_key),
                ));
                let bytes = Undecoded::whole(data, key.key_len, &key.class_name)?;
                let value = Value::Opaque {
                    class: key.class_name.clone(),
                    bytes,
                };
                return Ok((value, Some(Kept { error, diagnostics })));
            }
            Err(e) => return Err(e).context(Context::Key(full)),
        };
        decoder.note_named(&mut value);
        self.add_diagnostics(decoder.into_diagnostics());
        if let Value::Object(object) = &mut value {
            object.set_source(set);
        }
        Ok((value, None))
    }

    /// The tree under `key`. Found by its key, not by a path, one is read
    /// whatever its name is, and whichever of the cycles of a directory it
    /// is in.
    pub(crate) fn tree_at(&self, key: &KeyHeader) -> Result<Tree> {
        match self.object_at(key, key.name.clone(), true)? {
            (Value::Object(object), _) => Tree::from_dyn(self.clone(), key.name.clone(), &object),
            _ => Err(Error::unsupported(format!(
                "`{}` is a {} that is not decoded",
                key.name, key.class_name
            ))),
        }
    }

    /// Walks every record in the file and checks it: key headers, gap
    /// markers, and decompression of every record's data. A file that
    /// opening had to recover, as it was not closed or is truncated, is not
    /// sound, even if no record in it is damaged: the report says so in
    /// [`CheckReport::recovered`]. Neither is one that opened without
    /// recovery but whose list of free space is missing or older than its
    /// header, as in a file that ROOT saved with `AutoSave("SaveSelf")` and
    /// did not close: that is one of [`CheckReport::errors`].
    ///
    /// The walk ends where the header says the file does, which in a file
    /// that was not closed may be before records that recovery found. Bytes
    /// after that end are not checked, and are no error: a writer that was
    /// stopped leaves them after a file that was whole when last saved.
    ///
    /// # Errors
    ///
    /// Only I/O errors of the source; format problems are collected in the
    /// returned report.
    pub fn check(&self) -> Result<CheckReport> {
        let h = &self.inner.header;
        let end = FileOffset::new(h.end.get().min(self.inner.len));
        let mut report = CheckReport {
            recovered: self
                .diagnostics()
                .into_iter()
                .find(|d| d.kind() == DiagnosticKind::Recovered),
            ..CheckReport::default()
        };
        let free = match self.free_list() {
            Ok(segments) if report.recovered.is_some() || self.free_list_is_current(&segments) => {
                segments
            }
            // Its segments would hide the records written since.
            Ok(_) => {
                report.errors.push((
                    h.seek_free,
                    format!(
                        "the file was not closed, and what was written after its last save is \
                         lost: it has no list of free space for its end, {}",
                        h.end
                    ),
                ));
                Vec::new()
            }
            Err(e) if e.source_failed() => return Err(e),
            Err(e) => {
                report.errors.push((h.seek_free, format!("free list: {e}")));
                Vec::new()
            }
        };
        report.free_segments = u64::try_from(free.len()).unwrap_or(u64::MAX);
        let stopped = walk(&*self.source, h.begin(), end, &free, &mut |s| {
            let (at, read) = match s {
                Step::Gap { len } => {
                    report.gaps += 1;
                    report.gap_bytes += len;
                    return Ok(());
                }
                // An RNTuple blob holds what its metadata describes, not
                // one object: ROOT packs a cluster's pages, each compressed
                // on its own and followed by its checksum, into one blob
                // whose `ObjLen` is their uncompressed total. Its bytes
                // only have to be there; `rntuple` reads check the pages.
                Step::Record(key) if key.class_name == "RBlob" => {
                    report.records += 1;
                    let nbytes = u64::from(key.nbytes);
                    let read = fetch(&*self.source, key.seek_key, nbytes, self.inner.len);
                    let read = read.map_err(|e| e.reading("an RNTuple blob"));
                    (key.seek_key, read.map(|_| ()))
                }
                Step::Record(key) => {
                    report.records += 1;
                    if key.is_compressed() {
                        report.compressed += 1;
                    }
                    let label = format!("{};{} ({})", key.name, key.cycle, key.class_name);
                    (key.seek_key, self.read_object(&key, &label).map(|_| ()))
                }
            };
            match read {
                Err(e) if e.source_failed() => return Err(e),
                Err(e) => report.errors.push((at, e.to_string())),
                Ok(()) => {}
            }
            Ok(())
        })?;
        report.stopped = stopped.map(|e| e.to_string());
        Ok(report)
    }

    /// The free list (update mode keeps it).
    pub(crate) fn free_list(&self) -> Result<Vec<FreeSegment>> {
        if self.inner.header.seek_free.get() == 0 {
            return Ok(Vec::new());
        }
        self.read_free_list()
    }

    /// Whether the free list, read as `segments`, was written with the
    /// header, as closing a file does. ROOT's `AutoSave("SaveSelf")` moves
    /// the header's end and leaves the list as it was, or missing.
    pub(crate) fn free_list_is_current(&self, segments: &[FreeSegment]) -> bool {
        let h = &self.inner.header;
        // The space past the end is free. Some files of ROOT 6.18 say it
        // starts 10 bytes before; there, the list is the last record.
        segments.iter().any(|s| s.first == h.end)
            || h.seek_free.checked_add(u64::from(h.nbytes_free)) == Some(h.end)
    }

    /// The record at `seek` (`nbytes` long): its key and decompressed
    /// object.
    pub(crate) fn raw_record(&self, seek: FileOffset, nbytes: u32) -> Result<RawRecord> {
        let rec = fetch(&*self.source, seek, u64::from(nbytes), self.inner.len)?;
        let mut r = RBuffer::new(&rec, 0).at(seek);
        let key = KeyHeader::decode(&mut r)?;
        let object = self.read_object(&key, &key.name)?;
        Ok(RawRecord {
            key_len: key.key_len,
            object,
        })
    }

    fn read_free_list(&self) -> Result<Vec<FreeSegment>> {
        let h = &self.inner.header;
        let at = h.seek_free;
        let rec = fetch(&*self.source, at, u64::from(h.nbytes_free), self.inner.len)
            .map_err(|e| e.reading("the free list"))?;
        let mut r = RBuffer::new(&rec, 0).at(at);
        let key = KeyHeader::decode(&mut r)?;
        let segments = decode_free_list(&mut RBuffer::new(
            r.take(usize::try_from(key.data_len()).unwrap_or(0))?,
            u32::from(key.key_len),
        ))?;
        for s in &segments {
            if s.first > s.last {
                return Err(Error::malformed(format!(
                    "inverted free segment {}..{}",
                    s.first, s.last
                )));
            }
        }
        Ok(segments)
    }
}

/// The result of [`File::check`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CheckReport {
    /// Records walked.
    pub records: u64,
    /// Records whose data is compressed.
    pub compressed: u64,
    /// Free gaps found between records.
    pub gaps: u64,
    /// Total bytes in free gaps.
    pub gap_bytes: u64,
    /// Segments in the free list.
    pub free_segments: u64,
    /// What is wrong, with its offset: records that failed to decode or
    /// decompress, a damaged list of free space, or one that is missing or
    /// older than the header, as the file was not closed.
    pub errors: Vec<(FileOffset, String)>,
    /// Why the walk stopped early, if it did.
    pub stopped: Option<String>,
    /// What opening the file said, if it had to recover it: the file was not
    /// closed, is truncated, or its key list is damaged, and what was not
    /// written yet, or was cut off, is lost. The file's other diagnostics
    /// ([`DiagnosticKind::Irregular`]) are of objects that were read all the
    /// same, and are not in the report.
    pub recovered: Option<Diagnostic>,
}

impl CheckReport {
    /// Whether the file is sound: it was saved whole, and every record in it
    /// checked out.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty() && self.stopped.is_none() && self.recovered.is_none()
    }
}

fn read_keys(
    source: &dyn ReadAt,
    dir: &DirectoryRecord,
    len: u64,
    end: FileOffset,
    limit: u64,
) -> Result<Vec<KeyHeader>> {
    if end.get() > len {
        return Err(Error::unexpected_eof(format!(
            "file is truncated (fEND {end}, size {len})"
        )));
    }
    if dir.seek_keys.get() == 0 {
        return Err(Error::malformed("the directory has no key list"));
    }
    let start = dir.seek_keys;
    let rec = fetch(source, start, u64::from(dir.nbytes_keys), len)
        .map_err(|e| e.reading("the key list"))?;
    let mut r = RBuffer::new(&rec, 0).at(start);
    let key = KeyHeader::decode(&mut r)?;
    let data = rec
        .get(usize::from(key.key_len)..)
        .ok_or_else(|| Error::malformed("key list shorter than its key"))?;
    let decompressed;
    let data = if key.is_compressed() {
        if u64::from(key.obj_len) > limit {
            return Err(Error::limit_exceeded(format!(
                "a key list of {} bytes exceeds the {limit}-byte limit",
                key.obj_len
            )));
        }
        decompressed = compress::decompress(
            data,
            usize::try_from(key.obj_len).map_err(|_| Error::malformed("ObjLen"))?,
        )?;
        &decompressed[..]
    } else {
        data
    };
    decode_key_list(&mut RBuffer::new(data, u32::from(key.key_len)), len)
        .context(Context::Offset(start))
}

/// Rebuilds the root directory's keys by walking the records, as ROOT's
/// `TFile::Recover` does: every record whose parent is the root directory,
/// except bookkeeping records (the key list and the free segments, of class
/// `TFile`, baskets, blobs). A `TList` named `StreamerInfo` is not a key
/// but the class descriptions: the last one found is returned apart, to
/// read them from, whatever the header said. The walk ends where the bytes
/// do, or make no sense; a source that fails is an error, as the keys past
/// that place would be missing.
fn recover(
    source: &dyn ReadAt,
    header: &FileHeader,
    root: &DirectoryRecord,
    len: u64,
) -> Result<(Vec<KeyHeader>, Option<KeyHeader>)> {
    // The free list of an unclosed file is not trustworthy: walk without it.
    let mut keys = Vec::new();
    let mut info = None;
    walk(
        source,
        header.begin(),
        FileOffset::new(len),
        &[],
        &mut |s| {
            if let Step::Record(k) = s
                && k.seek_pdir == root.seek_dir
                && k.seek_key != root.seek_keys
                && k.seek_key != header.seek_free
                && !k.class_name.contains("TFile")
                && k.class_name != "TBasket"
                && k.class_name != "RBlob"
            {
                if k.name == "StreamerInfo" && k.class_name == "TList" {
                    info = Some(k);
                } else {
                    keys.push(k);
                }
            }
            Ok(())
        },
    )?;
    Ok((keys, info))
}

/// Why the object of a key was kept as its bytes, and what to report when
/// it is taken so.
pub(crate) struct Kept {
    error: Error,
    diagnostics: Vec<Diagnostic>,
}

/// A record's key length and decompressed object.
pub(crate) struct RawRecord {
    pub(crate) key_len: u16,
    pub(crate) object: Vec<u8>,
}

/// A directory of a file.
#[derive(Clone)]
pub struct Directory {
    file: File,
    path: String,
    keys: Arc<KeyList>,
}

impl fmt::Debug for Directory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Directory")
            .field("path", &self.path)
            .field("keys", &self.keys.len())
            .finish_non_exhaustive()
    }
}

impl Directory {
    /// The path of this directory from the root (`""` for the root).
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The key headers, as stored.
    pub(crate) fn raw_keys(&self) -> &[KeyHeader] {
        &self.keys
    }

    /// A subdirectory's record and key headers (update mode loads them).
    pub(crate) fn dir_raw(&self, path: &str) -> Result<(DirectoryRecord, Vec<KeyHeader>)> {
        let (parent, name) = match path.rsplit_once('/') {
            Some((p, n)) => (self.subdir(p)?, n),
            None => (self.clone(), path),
        };
        let key = parent.key(name, None).filter(KeyInfo::is_directory);
        let key = key.ok_or_else(|| Error::not_found(format!("no directory `{path}`")))?;
        parent
            .file
            .directory_at(key.0, path, parent.file.max_object_bytes())
    }

    /// The keys of this directory, every cycle, in the order of the key list (a name's
    /// cycles newest first, as ROOT lists them).
    pub fn keys(&self) -> impl Iterator<Item = KeyInfo<'_>> {
        self.keys.iter().map(KeyInfo)
    }

    /// Finds a key by name; without a cycle, the highest one.
    pub fn key(&self, name: &str, cycle: Option<u16>) -> Option<KeyInfo<'_>> {
        self.keys.find(name, cycle).map(KeyInfo)
    }

    /// Opens a subdirectory, by a `/`-separated path relative to this one.
    ///
    /// # Errors
    ///
    /// `NotFound` if a component is missing, `ClassMismatch` if it is not a
    /// directory; read and format errors of the directory records.
    pub fn subdir(&self, path: &str) -> Result<Directory> {
        let mut dir = self.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let (name, cycle) = split_cycle(part)?;
            let full = dir.full_path(name);
            let key = dir.key(name, cycle).ok_or_else(|| {
                let there = dir.keys().filter(KeyInfo::is_directory);
                let there: Vec<_> = there.map(|k| k.0.name.as_str()).collect();
                Error::not_found(format!("no directory `{full}`{}", instead(name, there)))
            })?;
            if !key.is_directory() {
                return Err(Error::class_mismatch(format!(
                    "`{full}` is a {}, not a directory",
                    key.class_name()
                )));
            }
            let key = key.0.clone();
            let cached = dir
                .file
                .inner
                .dirs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&key.seek_key)
                .cloned();
            let keys = if let Some(keys) = cached {
                keys
            } else {
                let limit = dir.file.max_object_bytes();
                let (_, keys) = dir.file.directory_at(&key, &full, limit)?;
                let keys = Arc::new(KeyList::new(keys));
                let mut dirs = dir
                    .file
                    .inner
                    .dirs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if dirs.len() < MAX_CACHED_DIRS {
                    dirs.insert(key.seek_key, Arc::clone(&keys));
                }
                keys
            };
            dir = Directory {
                file: dir.file.clone(),
                path: full,
                keys,
            };
        }
        Ok(dir)
    }

    /// Whether this directory has an object or a directory at `path`,
    /// relative to it (`"sub/name"`, optionally `";cycle"`). A directory on
    /// the way that cannot be read counts as not there.
    pub fn contains(&self, path: &str) -> bool {
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => match self.subdir(dir) {
                Ok(dir) => (dir, name),
                Err(_) => return false,
            },
            None => (self.clone(), path),
        };
        split_cycle(name).is_ok_and(|(name, cycle)| dir.key(name, cycle).is_some())
    }

    /// This directory and every directory under it, parents before
    /// children, in the order of their keys: to list or read a whole file.
    ///
    /// ```
    /// # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_dirs.root");
    /// use rhizoid_io::File;
    ///
    /// let file = File::open(path)?;
    /// for dir in file.root().walk() {
    ///     let dir = dir?;
    ///     for key in dir.keys().filter(|k| !k.is_directory()) {
    ///         println!("{}/{} ({})", dir.path(), key.name(), key.class_name());
    ///     }
    /// }
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// A directory that cannot be read is an `Err` item, and the walk goes
    /// on with the others. A crafted file cannot make it endless: a
    /// directory is not entered inside itself, nor more than 256 deep.
    pub fn walk(&self) -> Walk {
        Walk {
            pending: vec![Ok((self.clone(), Vec::new()))],
        }
    }

    /// Reads an object by path relative to this directory, into its typed
    /// model. See [`File::get`].
    ///
    /// # Errors
    ///
    /// As [`File::get`].
    pub fn get<T: FromDyn>(&self, path: &str) -> Result<T> {
        let (value, kept) = self.value(path)?;
        match (T::from_stored(&value), kept) {
            // Kept as bytes, and taken so: say so.
            (Ok(t), Some(kept)) => {
                self.file.add_diagnostics(kept.diagnostics);
                Ok(t)
            }
            (Ok(t), None) => Ok(t),
            (Err(e), kept) => {
                Err(kept.map_or(e, |k| k.error)).context(Context::Key(self.full_path(path)))
            }
        }
    }

    /// Reads an object by path relative to this directory, decoded from its
    /// class description. See [`File::get_dyn`].
    ///
    /// # Errors
    ///
    /// As [`File::get_dyn`].
    pub fn get_dyn(&self, path: &str) -> Result<DynObject> {
        match self.value(path)? {
            // As it is, not a copy of it.
            (Value::Object(object), _) => Ok(*object),
            (other, kept) => DynObject::from_stored(&other)
                .map_err(|e| kept.map_or(e, |k| k.error))
                .context(Context::Key(self.full_path(path))),
        }
    }

    /// What the key `name;cycle` of this directory holds, as
    /// [`value`](Self::value) reads it, without the reason an object was
    /// kept as bytes. For [`File::references`], which reads every key: by
    /// name and cycle, not by path, a key of any name is read, an empty
    /// one too; and the value is not copied, as `get::<Value>` would.
    pub(crate) fn stored(&self, name: &str, cycle: u16) -> Result<Value> {
        self.key_value(name, Some(cycle), &format!("{name};{cycle}"), true)
            .map(|(value, _)| value)
    }

    /// What a key holds: an object, or an STL collection. An object this
    /// version cannot decode (of a class the file does not describe, or
    /// of a hand-written streamer) is kept as its bytes, as a member is,
    /// with why: the error for a caller that wants more than bytes, the
    /// diagnostics for one that takes them. A damaged object is refused.
    fn value(&self, path: &str) -> Result<(Value, Option<Kept>)> {
        self.value_with(path, true)
    }

    /// An object as [`get_dyn`](Self::get_dyn) reads it, but without
    /// decoders of hand-written streamers: what they would read is kept
    /// undecoded where its byte count allows, and is written back as it
    /// was. How a tree object is read to be written again.
    pub(crate) fn get_dyn_undecoded(&self, path: &str) -> Result<DynObject> {
        match self.value_with(path, false)? {
            (Value::Object(object), _) => Ok(*object),
            (other, kept) => DynObject::from_stored(&other)
                .map_err(|e| kept.map_or(e, |k| k.error))
                .context(Context::Key(self.full_path(path))),
        }
    }

    fn value_with(&self, path: &str, decoders: bool) -> Result<(Value, Option<Kept>)> {
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (self.subdir(dir)?, name),
            None => (self.clone(), path),
        };
        let (base, cycle) = split_cycle(name)?;
        dir.key_value(base, cycle, name, decoders)
    }

    /// What the key `name` (of `cycle`, else the last) holds, `path` as
    /// the caller named it; see [`value`](Self::value).
    fn key_value(
        &self,
        name: &str,
        cycle: Option<u16>,
        path: &str,
        decoders: bool,
    ) -> Result<(Value, Option<Kept>)> {
        let full = self.full_path(path);
        let key = self.key(name, cycle).ok_or_else(|| self.missing(path))?.0;
        if key.is_directory() {
            return Err(Error::invalid_path(format!(
                "`{full}` is a directory: `file.root().subdir(…)` opens it"
            )));
        }
        self.file.object_at(key, full, decoders)
    }

    /// Opens an `RNTuple` by path relative to this directory; see
    /// [`File::rntuple`].
    ///
    /// # Errors
    ///
    /// As [`File::rntuple`].
    pub fn rntuple(&self, path: &str) -> Result<RNTuple> {
        let (dir, name) = match path.rsplit_once('/') {
            Some((d, n)) => (self.subdir(d)?, n),
            None => (self.clone(), path),
        };
        let (base, cycle) = split_cycle(name)?;
        let key = dir.key(base, cycle).ok_or_else(|| dir.missing(name))?;
        if key.class_name() != "ROOT::RNTuple" {
            return Err(Error::class_mismatch(format!(
                "`{}` is a {}, not an RNTuple",
                dir.full_path(name),
                key.class_name()
            )));
        }
        let anchor = dir.read_raw(name)?;
        RNTuple::open(self.file.clone(), dir.full_path(name), &anchor)
            .map_err(|e| e.with_context(Context::Key(dir.full_path(name))))
    }

    /// Opens a `TTree` by path relative to this directory; see
    /// [`File::tree`].
    ///
    /// # Errors
    ///
    /// As [`File::tree`].
    pub fn tree(&self, path: &str) -> Result<Tree> {
        let obj = self.get_dyn(path)?;
        Tree::from_dyn(self.file.clone(), self.full_path(path), &obj)
    }

    /// The same directory, reading through `source` (see
    /// [`File::with_source`]).
    #[cfg(feature = "async")]
    pub(crate) fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Self {
            file: self.file.with_source(source),
            path: self.path.clone(),
            keys: Arc::clone(&self.keys),
        }
    }

    /// The error for a name this directory has no key for: it names the
    /// directory searched.
    fn missing(&self, name: &str) -> Error {
        let place = if self.path.is_empty() {
            "the top directory".to_owned()
        } else {
            format!("directory `{}`", self.path)
        };
        Error::not_found(format!(
            "no key `{name}` in {place}{}",
            instead(name, self.keys.iter().map(|k| k.name.as_str()))
        ))
    }

    pub(crate) fn full_path(&self, name: &str) -> String {
        if self.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.path)
        }
    }

    /// Reads an object's decompressed bytes (its streamed form), by name with
    /// an optional `;cycle`.
    ///
    /// # Errors
    ///
    /// `NotFound`, `InvalidPath`, limits, read and decompression errors.
    pub fn read_raw(&self, name: &str) -> Result<Vec<u8>> {
        let (name, cycle) = split_cycle(name)?;
        let key = self.key(name, cycle).ok_or_else(|| self.missing(name))?;
        self.file.read_object(key.0, &self.full_path(name))
    }
}

/// The deepest directory [`Directory::walk`] enters.
const MAX_WALK_DEPTH: usize = 256;

/// The directories of a walk still to give, last first: each with where
/// the keys of the directories above it are, down from where the walk
/// started.
type Pending = Result<(Directory, Vec<FileOffset>)>;

/// A directory and every directory under it; made by [`Directory::walk`].
#[derive(Debug)]
pub struct Walk {
    pending: Vec<Pending>,
}

impl Iterator for Walk {
    type Item = Result<Directory>;

    fn next(&mut self) -> Option<Result<Directory>> {
        let (dir, above) = match self.pending.pop()? {
            Ok(next) => next,
            Err(e) => return Some(Err(e)),
        };
        let mut children: Vec<Pending> = Vec::new();
        for key in dir.keys().filter(KeyInfo::is_directory) {
            // The highest cycle of a name is the directory; and none is
            // entered inside itself.
            let latest = dir.key(key.name(), None).map(|k| k.offset());
            if latest != Some(key.offset())
                || above.contains(&key.offset())
                || above.len() >= MAX_WALK_DEPTH
            {
                continue;
            }
            children.push(dir.subdir(key.name()).map(|child| {
                let mut chain = above.clone();
                chain.push(key.offset());
                (child, chain)
            }));
        }
        self.pending.extend(children.into_iter().rev());
        Some(Ok(dir))
    }
}

impl core::iter::FusedIterator for Walk {}

pub(crate) fn split_cycle(part: &str) -> Result<(&str, Option<u16>)> {
    match part.split_once(';') {
        None => Ok((part, None)),
        Some((name, c)) => {
            let c: u16 = c
                .parse()
                .map_err(|_| Error::invalid_path(format!("bad cycle in `{part}`")))?;
            if name.is_empty() || c == 0 {
                return Err(Error::invalid_path(format!("bad object path `{part}`")));
            }
            Ok((name, Some(c)))
        }
    }
}

/// A key in a directory listing.
#[derive(Copy, Clone)]
pub struct KeyInfo<'a>(&'a KeyHeader);

impl KeyInfo<'_> {
    /// The key's header.
    #[cfg(test)]
    pub(crate) fn header(&self) -> &KeyHeader {
        self.0
    }

    /// The object's name.
    pub fn name(&self) -> &str {
        &self.0.name
    }
    /// The object's title.
    pub fn title(&self) -> &str {
        &self.0.title
    }
    /// The object's class name.
    pub fn class_name(&self) -> &str {
        &self.0.class_name
    }
    /// The cycle number (absolute value; ROOT's "keep" cycles are negative).
    pub fn cycle(&self) -> u16 {
        self.0.cycle.unsigned_abs()
    }
    /// Whether the key holds a directory.
    pub fn is_directory(&self) -> bool {
        self.0.is_directory()
    }
    /// The record's position in the file.
    pub fn offset(&self) -> FileOffset {
        self.0.seek_key
    }
    /// Bytes on disk (key + data).
    pub fn stored_len(&self) -> u32 {
        self.0.nbytes
    }
    /// Uncompressed object size.
    pub fn object_len(&self) -> u32 {
        self.0.obj_len
    }
    /// When the record was written.
    pub fn datime(&self) -> crate::Datime {
        self.0.datime
    }
}

impl fmt::Debug for KeyInfo<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyInfo")
            .field("name", &self.0.name)
            .field("cycle", &self.0.cycle)
            .field("class", &self.0.class_name)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for KeyInfo<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{};{}  {}  {}",
            self.name(),
            self.cycle(),
            self.class_name(),
            self.title()
        )
    }
}

/// Opens a path or, with a remote feature, a URL.
fn open_any(options: ReadOptions, location: &str) -> Result<File> {
    if is_url(location) {
        #[cfg(all(
            any(feature = "http", feature = "xrootd", feature = "dcap"),
            not(target_arch = "wasm32")
        ))]
        return options.open_url(location);
        #[cfg(not(all(
            any(feature = "http", feature = "xrootd", feature = "dcap"),
            not(target_arch = "wasm32")
        )))]
        return Err(Error::unsupported(format!(
            "`{location}`: reading a URL needs rhizoid-io's `http`, `xrootd` or `dcap` feature"
        )));
    }
    options.open(location)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allowance_is_taken_once() {
        let mut allowed = Allowance::of_directories(50);
        assert!(allowed.take(60, 70).is_ok());
        assert_eq!(allowed.decoded(), 30);
        // Neither part of one that is refused is taken.
        assert!(allowed.take(41, 0).is_err() && allowed.take(0, 31).is_err());
        assert!(allowed.take(40, 30).is_ok() && allowed.take(0, 1).is_err());
    }

    /// What is held is not read again; what is not, or only in part, is.
    #[test]
    fn records_held_are_read_once() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root");
        let bytes = std::fs::read(path).expect("read");
        let source = crate::io::Counted::new(bytes.clone());
        let stats = source.stats_handle();
        let file = File::from_source(source).expect("open");
        let at = |a: u64, n: u32| (FileOffset::new(a), n);
        let before = stats().calls;
        let past = at(bytes.len() as u64 - 1, 2);
        // One said to have no bytes does not hide the one it is in.
        let places = [at(200, 50), at(100, 20), at(100, 20), at(205, 0), past];
        let held = file.holding(&places).expect("held");
        assert_eq!(held.source().len().expect("a length"), bytes.len() as u64);
        assert_eq!(stats().calls, before + 1);
        let read = |a: usize, b: usize| {
            let range = FileOffset::new(a as u64)..FileOffset::new(b as u64);
            let read = held.source().read_at(range).expect("read");
            assert_eq!(read[..], bytes[a..b]);
            stats().calls - before
        };
        assert_eq!([read(100, 120), read(105, 110), read(249, 250)], [1; 3]);
        assert_eq!([read(119, 121), read(90, 101), read(0, 9)], [2, 3, 4]);
    }

    /// `%XX` escapes are decoded; a `%` not followed by two hex digits, or
    /// escapes that are not UTF-8, are kept as they are.
    #[cfg(all(
        any(feature = "http", feature = "xrootd", feature = "dcap"),
        not(target_arch = "wasm32")
    ))]
    #[test]
    fn percent_escapes_decode_in_file_urls() {
        use crate::other_files::percent_decoded;
        for (path, decoded) in [
            ("/data/run.root", "/data/run.root"),
            ("/my%20data/run%201.root", "/my data/run 1.root"),
            ("%41%42c", "ABc"),
            ("/a%2", "/a%2"),
            ("/a%zz%41", "/a%zzA"),
            ("%", "%"),
            ("/a%+5", "/a%+5"),
            ("100%", "100%"),
            ("/caf%C3%A9", "/caf\u{e9}"),
            ("/bad%FF", "/bad%FF"),
        ] {
            assert_eq!(percent_decoded(path), decoded, "{path}");
        }
    }

    /// A file keeps so many diagnostics, and says when it is full.
    #[test]
    fn diagnostics_say_when_they_are_full() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let file = File::open(path).expect("open");
        assert!(!file.diagnostics_full());
        let some = |n: usize| {
            (0..n)
                .map(|i| Diagnostic::new(DiagnosticKind::Recovered, format!("d{i}"), None))
                .collect::<Vec<_>>()
        };
        file.add_diagnostics(some(streamer::MAX_DIAGNOSTICS - 1));
        assert!(!file.diagnostics_full());
        file.add_diagnostics(some(streamer::MAX_DIAGNOSTICS + 5));
        assert!(file.diagnostics_full());
        assert_eq!(file.diagnostics().len(), streamer::MAX_DIAGNOSTICS);
    }

    /// Without a cycle, the highest is found, wherever it is in the list;
    /// of keys of one cycle, the first in the list, as ROOT finds it.
    #[test]
    fn the_highest_cycle_is_found_in_any_order() {
        use crate::core::key::KeyForm;
        let key = |cycle: i16, at: u64| {
            let at = FileOffset::new(at);
            KeyHeader::for_record(
                KeyForm::ByPosition,
                at,
                at,
                "TNamed",
                "a",
                "",
                0,
                0,
                cycle,
                crate::Datime::REPRODUCIBLE,
            )
            .expect("key")
        };
        let list = KeyList::new(vec![key(1, 100), key(3, 200), key(2, 300), key(3, 400)]);
        let at = |cycle| list.find("a", cycle).map(|k| k.seek_key.get());
        assert_eq!(at(None), Some(200));
        assert_eq!(at(Some(3)), Some(200));
        assert_eq!(at(Some(2)), Some(300));
        assert_eq!(at(Some(1)), Some(100));
        assert_eq!(at(Some(4)), None);
        assert_eq!(list.find("b", None).map(|k| k.cycle), None);
    }

    #[test]
    fn cycles_parse() {
        assert_eq!(split_cycle("h").expect("ok"), ("h", None));
        assert_eq!(split_cycle("h;2").expect("ok"), ("h", Some(2)));
        assert_eq!(
            split_cycle("h;0").expect_err("zero").kind(),
            ErrorKind::InvalidPath
        );
        assert_eq!(
            split_cycle(";2").expect_err("empty").kind(),
            ErrorKind::InvalidPath
        );
        assert_eq!(
            split_cycle("h;x").expect_err("nan").kind(),
            ErrorKind::InvalidPath
        );
    }

    /// The limits for untrusted input are tighter than the default ones,
    /// in each of them.
    #[test]
    fn untrusted_limits_are_tighter() {
        assert_eq!(
            ReadLimits::untrusted(),
            ReadLimits::new()
                .max_object_bytes(64 << 20)
                .max_deep_threads(4096)
        );
        assert_eq!(ReadLimits::new().max_object_bytes, 1 << 30);
        assert_eq!(ReadLimits::new().max_deep_threads, 1 << 17);
        assert_eq!(ReadLimits::default(), ReadLimits::new());
    }

    /// A key list obeys the read limits: the size it claims is the file's.
    #[test]
    fn key_lists_obey_the_limits() {
        let at = FileOffset::new(100);
        let mut data = Vec::new();
        {
            let key = KeyHeader::for_record(
                crate::core::key::KeyForm::ByPosition,
                at,
                at,
                "TFile",
                "f.root",
                "",
                1 << 27,
                40,
                1,
                crate::Datime::from_raw(1),
            )
            .expect("key");
            let mut w = crate::core::buffer::WBuffer::with_origin(0);
            key.encode(&mut w).expect("encode");
            data.resize(100, 0_u8);
            data.extend_from_slice(&w.into_inner());
            data.resize(data.len() + 40, 0);
        }
        let len = u64::try_from(data.len()).expect("len");
        let dir = DirectoryRecord {
            version: 5,
            created: crate::Datime::from_raw(1),
            modified: crate::Datime::from_raw(1),
            nbytes_keys: u32::try_from(len - 100).expect("small"),
            nbytes_name: 0,
            seek_dir: at,
            seek_parent: FileOffset::new(0),
            seek_keys: at,
            uuid: crate::Uuid::NIL,
        };
        let read = |limit| {
            read_keys(&data, &dir, len, FileOffset::new(len), limit)
                .expect_err("no key list")
                .kind()
        };
        assert_eq!(read((1 << 27) - 1), ErrorKind::LimitExceeded);
        assert_ne!(read(1 << 27), ErrorKind::LimitExceeded);
    }

    #[test]
    fn handles_are_thread_safe() {
        fn is<T: Send + Sync + 'static>() {}
        is::<File>();
        is::<Directory>();
    }

    /// The colons of a Windows drive and of a URL's scheme and host are the
    /// file's; a digit before a colon is no drive.
    #[test]
    fn targets_split_after_drives_and_hosts() {
        assert_eq!(split_target("root://h/a:b"), ("root://h/a", "b"));
        assert_eq!(split_target("1:x"), ("1", "x"));
        assert_eq!(
            split_target("C:/data/run.root:Events"),
            ("C:/data/run.root", "Events")
        );
    }

    /// Values read as `Value` away from a file have the default budget,
    /// 8 GiB: two numbers fit.
    #[test]
    fn values_read_away_from_a_file_have_a_budget() {
        use crate::columnar::{Column, ColumnType};
        use crate::streamer::{Scalars, Value};
        assert_eq!(DEFAULT_READ_BUDGET, 8 << 30);
        let values = <Value as ColumnType>::from_column(Column::Values(Scalars::I32(vec![1, 2])))
            .expect("within the budget");
        assert_eq!(values, [Value::I32(1), Value::I32(2)]);
    }

    /// A check is ok only with no error, no early stop and no recovery.
    #[test]
    fn a_check_is_ok_only_without_errors_a_stop_or_a_recovery() {
        let mut report = CheckReport::default();
        assert!(report.is_ok());
        report.stopped = Some("a record past the end".to_owned());
        assert!(!report.is_ok());
        report.stopped = None;
        report
            .errors
            .push((FileOffset::new(100), "damaged".to_owned()));
        assert!(!report.is_ok());
        report.errors.clear();
        report.recovered = Some(Diagnostic::new(
            DiagnosticKind::Recovered,
            "not closed",
            None,
        ));
        assert!(!report.is_ok());
    }

    /// An irregularity met while reading an object is not damage to the
    /// file: a check made after it says the file is sound.
    #[test]
    fn an_irregular_object_does_not_fail_a_check() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let file = File::open(path).expect("open");
        file.add_diagnostics(vec![Diagnostic::new(
            DiagnosticKind::Irregular,
            "a byte count that disagrees",
            None,
        )]);
        let report = file.check().expect("check");
        assert_eq!(report.recovered, None);
        assert!(report.is_ok(), "{report:?}");
    }

    /// A free segment of one byte (first and last the same) is read; one
    /// that ends before it starts is refused, and `check` reports it.
    #[test]
    fn free_segments_of_one_byte_are_read_and_inverted_ones_refused() {
        let dir =
            std::env::temp_dir().join(format!("rhizoid-free-segments-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("free.root");
        let f = crate::FileWriter::create(&path).expect("create");
        f.finish().expect("finish");
        let bytes = std::fs::read(&path).expect("read");
        std::fs::remove_dir_all(&dir).ok();
        let file = File::from_source(bytes.clone()).expect("open");
        assert!(!file.is_empty());
        let segments = match file.free_list() {
            Ok(segments) => segments,
            Err(e) => unreachable!("free list: {e}"),
        };
        assert!(!segments.is_empty(), "a file lists the space past its end");
        assert!(file.check().expect("check").is_ok());
        let h = &file.inner.header;
        let at = usize::try_from(h.seek_free.get()).expect("small");
        let len = usize::try_from(h.nbytes_free).expect("small");
        let key = KeyHeader::decode(&mut RBuffer::new(&bytes[at..at + len], 0)).expect("key");
        // The first segment: its version, then its first and last places.
        let data = at + usize::from(key.key_len);
        let version = i16::from_be_bytes([bytes[data], bytes[data + 1]]);
        let width = if version > 1000 { 8 } else { 4 };
        let place = |b: &[u8]| b.iter().fold(0_u64, |acc, &x| (acc << 8) | u64::from(x));
        let last = place(&bytes[data + 2 + width..data + 2 + 2 * width]);
        assert_eq!(last, segments[0].last.get());
        let with_first = |first: u64| {
            let mut patched = bytes.clone();
            patched[data + 2..data + 2 + width].copy_from_slice(&first.to_be_bytes()[8 - width..]);
            File::from_source(patched).expect("open")
        };
        let one = match with_first(last).free_list() {
            Ok(segments) => segments,
            Err(e) => unreachable!("a segment of one byte: {e}"),
        };
        assert_eq!((one[0].first.get(), one[0].last.get()), (last, last));
        let inverted = with_first(last + 1);
        match inverted.free_list() {
            Ok(_) => unreachable!("an inverted segment is refused"),
            Err(e) => assert_eq!(e.kind(), ErrorKind::Malformed, "{e}"),
        }
        let report = inverted.check().expect("check");
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert!(!report.is_ok());
    }

    /// An error in the root directory record reports its offset in the
    /// file: the record starts fNbytesName bytes after fBEGIN, and its
    /// fNbytesKeys 10 bytes into it.
    #[test]
    fn a_bad_root_directory_record_reports_its_offset() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let mut bytes = std::fs::read(path).expect("read");
        let header = FileHeader::decode(&bytes).expect("header");
        let at = header.begin().get() + u64::from(header.nbytes_name) + 10;
        let i = usize::try_from(at).expect("offset");
        bytes
            .get_mut(i..i + 4)
            .expect("in the file")
            .copy_from_slice(&(-1i32).to_be_bytes());
        let e = File::from_source(bytes).expect_err("negative fNbytesKeys");
        assert!(e.to_string().contains("negative fNbytesKeys"), "{e}");
        assert_eq!(e.offset(), Some(FileOffset::new(at)), "{e}");
    }
}
