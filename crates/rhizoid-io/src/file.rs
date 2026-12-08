//! Reading: [`File`], [`Directory`], [`KeyInfo`].

use core::fmt;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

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
use crate::streamer::{
    self, Decoder, DynObject, FromDyn, OnMismatch, StreamerInfo, StreamerSet, Value,
};
use crate::tree::Tree;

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
}

impl ReadLimits {
    /// Tight limits for untrusted input (64 MiB per object).
    pub const fn untrusted() -> Self {
        Self {
            max_object_bytes: 64 << 20,
        }
    }

    /// Sets the largest decompressed object accepted. The default is 1 GiB.
    /// One read (of an object, a branch, a field) decodes to at most 8 times
    /// this, plus 64 bytes for each byte of the file.
    #[must_use]
    pub const fn max_object_bytes(mut self, bytes: u64) -> Self {
        self.max_object_bytes = bytes;
        self
    }
}

/// The most bytes values made of a column may take, where the limits of the
/// file it was read from are not at hand: those of the default limits.
pub(crate) const DEFAULT_READ_BUDGET: u64 = OBJECTS_PER_READ << 30;

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_object_bytes: 1 << 30,
        }
    }
}

/// The places outside a tree's directory that the files its branches keep
/// their baskets in (`TBranch::SetFile`) may be read from: directories and
/// URL prefixes, none by default.
///
/// A tree names those files itself, so by default rhizoid reads only those
/// named next to the tree's file (`baskets.root`, `sub/baskets.root`). An
/// absolute path, a URL or a name with `..` would let a file make the
/// reader open any file, or reach any host: such a name is read only when
/// it is in one of these places, which [`ReadOptions::basket_files`] sets.
///
/// - A path, absolute or relative to the tree's file, is read when it is
///   in one of the [`directory`](Self::directory) ones, or below. Both are
///   made absolute and their `.` and `..` resolved, then resolved again
///   through the file system, so that a symbolic link does not lead out
///   either. The path opened is the one the file system resolved.
/// - A URL (`root://`, `https://`, …), or a name relative to a tree's file
///   opened by URL, is read when, its `.` and `..` segments resolved, it
///   starts with one of the [`url_prefix`](Self::url_prefix) ones, ending
///   at a `/`: `root://eos.example//data` allows
///   `root://eos.example//data/run1.root`, not
///   `root://eos.example//database.root`. It is opened as
///   [`ReadOptions::open_url`] opens one: it needs the `http` or `xrootd`
///   feature, and reads the network. A URL whose path holds an escaped `.`,
///   `/` or `\` is refused.
///
/// ```
/// use rhizoid_io::{BasketFiles, ReadOptions};
///
/// let options = ReadOptions::new().basket_files(
///     BasketFiles::new()
///         .directory("/data/baskets")
///         .url_prefix("root://eos.example//data"),
/// );
/// # let _ = options;
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BasketFiles {
    directories: Vec<PathBuf>,
    url_prefixes: Vec<String>,
}

impl BasketFiles {
    /// No place: only files named next to the tree's are read. The default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allows the files in `dir` and below it. A relative `dir` is taken
    /// from the current directory when a file is looked for.
    #[must_use]
    pub fn directory(mut self, dir: impl Into<PathBuf>) -> Self {
        self.directories.push(dir.into());
        self
    }

    /// Allows the URLs that start with `prefix`, ending at a `/`.
    #[must_use]
    pub fn url_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.url_prefixes.push(prefix.into());
        self
    }

    fn is_empty(&self) -> bool {
        self.directories.is_empty() && self.url_prefixes.is_empty()
    }

    fn listed_directories(&self) -> String {
        if self.directories.is_empty() {
            return "none".to_owned();
        }
        self.directories
            .iter()
            .map(|d| format!("`{}`", d.display()))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Where `path` (absolute, its `.` and `..` resolved) is read from, if
    /// one of the directories holds it, as written and as the file system
    /// resolves both: the path it resolves to.
    fn allowed_path(&self, path: &Path, name: &str) -> Result<PathBuf> {
        let outside = |real: Option<&Path>| {
            let real = real.map_or_else(String::new, |r| format!(", which is `{}`,", r.display()));
            Error::unsupported(format!(
                "`{}` (named `{name}`){real} is not in a directory that \
                 `ReadOptions::basket_files` allows ({}): add its directory \
                 with `BasketFiles::directory`",
                path.display(),
                self.listed_directories()
            ))
        };
        // As written first, so that a file outside is refused without
        // asking the file system whether it is there.
        let written = self
            .directories
            .iter()
            .filter_map(|d| std::path::absolute(d).ok())
            .any(|d| path.starts_with(lexically_resolved(&d)));
        if !written {
            return Err(outside(None));
        }
        let real = std::fs::canonicalize(path).map_err(|e| at_path("open", path, e))?;
        let resolved = self
            .directories
            .iter()
            .filter_map(|d| std::fs::canonicalize(d).ok())
            .any(|d| real.starts_with(d));
        if resolved {
            Ok(real)
        } else {
            Err(outside(Some(&real)))
        }
    }

    /// Whether `url` (its `.` and `..` segments resolved) starts with one
    /// of the prefixes, ending at a `/`.
    fn allowed_url(&self, url: &str, name: &str) -> Result<()> {
        let candidate = comparable_url(url).unwrap_or_default();
        let inside = self.url_prefixes.iter().any(|prefix| {
            let Some(prefix) = resolved_url(prefix).as_deref().and_then(comparable_url) else {
                return false;
            };
            candidate.strip_prefix(prefix.as_str()).is_some_and(|rest| {
                prefix.ends_with('/') || rest.is_empty() || rest.starts_with(['/', '?', '#'])
            })
        });
        if inside {
            return Ok(());
        }
        let listed = if self.url_prefixes.is_empty() {
            "none".to_owned()
        } else {
            self.url_prefixes
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        Err(Error::unsupported(format!(
            "`{url}` (named `{name}`) does not start with a URL prefix that \
             `ReadOptions::basket_files` allows ({listed}): add one with \
             `BasketFiles::url_prefix`"
        )))
    }
}

/// `path` with its `.` and `..` resolved as written: `..` at the root stays
/// there, as the file system takes it.
fn lexically_resolved(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // Not above the root, or a Windows prefix.
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `url` with the `.` and `..` segments of its path resolved. `None` for a
/// URL whose path holds an escaped `.`, `/` or `\`, or a `\`, which a
/// server may take as those, or whose `..` goes above its root.
fn resolved_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let (path, tail) = path
        .find(['?', '#'])
        .map_or((path, ""), |i| path.split_at(i));
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c", "\\"]
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    let mut parts = path.split('/').peekable();
    while let Some(segment) = parts.next() {
        let last = parts.peek().is_none();
        match segment {
            "." => {}
            ".." => {
                // The first segment is the empty one before the path's `/`.
                if segments.len() < 2 {
                    return None;
                }
                segments.pop();
            }
            s => segments.push(s),
        }
        // `dir/.` and `dir/..` name a directory: they end with a `/`.
        if last && matches!(segment, "." | "..") {
            segments.push("");
        }
    }
    Some(format!(
        "{scheme}://{authority}{}{tail}",
        segments.join("/")
    ))
}

/// A URL as it is compared: its scheme and host in lower case.
fn comparable_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    Some(format!(
        "{}://{}{path}",
        scheme.to_ascii_lowercase(),
        authority.to_ascii_lowercase()
    ))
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

/// Options for opening a file.
#[derive(Clone, Debug, Default)]
pub struct ReadOptions {
    strictness: Strictness,
    limits: ReadLimits,
    decoders: Arc<streamer::Decoders>,
    basket_files: BasketFiles,
}

impl ReadOptions {
    /// The default options: lenient, with the default limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a local file with these options, as [`File::open`] does with
    /// the default ones.
    ///
    /// # Errors
    ///
    /// As [`File::open`].
    pub fn open(self, path: impl AsRef<Path>) -> Result<File> {
        let path = path.as_ref();
        let f = std::fs::File::open(path).map_err(|e| {
            // `FILE:path`, which names an object in a file.
            let target = path.to_str().unwrap_or_default();
            let (file, inside) = split_target(target);
            if !inside.is_empty() && Path::new(file).is_file() {
                return Error::not_found(format!(
                    "no file `{target}`; `{inside}` in `{file}` is opened by the file, then by name"
                ));
            }
            at_path("open", path, e)
        })?;
        let file =
            File::from_arc(Arc::new(f), self).map_err(|e| e.with_context(Context::file(path)))?;
        // A path that is no string is nowhere others can be found next to.
        Ok(match path.to_str() {
            Some(path) => file.located(path),
            None => file,
        })
    }

    /// Opens any [`ReadAt`] source with these options, as
    /// [`File::from_source`] does with the default ones.
    ///
    /// # Errors
    ///
    /// As [`File::open`].
    pub fn open_source(self, source: impl ReadAt + 'static) -> Result<File> {
        File::from_arc(Arc::new(source), self)
    }

    /// Opens a remote file with these options, as [`File::open_url`] does
    /// with the default ones.
    ///
    /// # Errors
    ///
    /// As [`File::open_url`].
    #[cfg(all(any(feature = "http", feature = "xrootd"), not(target_arch = "wasm32")))]
    pub fn open_url(self, url: &str) -> Result<File> {
        // A local path, as ROOT takes `file:`: `file:/p`, `file:///p`,
        // `file://localhost/p`, percent-encoded; on Windows, `file:///C:/p`
        // and `file://C:/p`.
        if let Some(rest) = url.strip_prefix("file:") {
            return self.open(file_url_path(url, rest)?);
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
                crate::io::HttpSource::open(format!("{http}://{rest}"))
                    .map_err(Error::from)
                    .and_then(|source| self.open_source(source))
                    .map(|file| file.located(url))
                    .context(Context::File(url.to_owned()))
            }
            #[cfg(feature = "http")]
            "http" | "https" => crate::io::HttpSource::open(url)
                .map_err(Error::from)
                .and_then(|source| self.open_source(source))
                .map(|file| file.located(url))
                .context(Context::File(url.to_owned())),
            #[cfg(feature = "xrootd")]
            "root" | "xroot" | "roots" | "xroots" => crate::io::XrootdSource::open(url)
                .map_err(Error::from)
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
                     (`ObjectStoreSource::from_url`, then `File::from_source`)"
                )))
            }
            "dcap" | "dcaps" | "gsidcap" | "dcache" => Err(Error::unsupported(format!(
                "{url:?}: dCache's own protocol is not read; dCache serves files over \
                 root:// and https:// too"
            ))),
            "rootd" | "rootk" | "rootug" | "rootup" => Err(Error::unsupported(format!(
                "{url:?}: ROOT's own file daemon, which ROOT no longer has; \
                 open the file over root:// (XRootD)"
            ))),
            _ => Err(Error::unsupported(format!(
                "not a URL rhizoid can open (file, http, https, dav, davs, root): {url:?}"
            ))),
        }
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

    /// Decodes the objects of the classes `decoders` names with them,
    /// before the built-in decoders and the file's class descriptions: for
    /// classes whose hand-written streamers the file does not describe (see
    /// [`Decoders`](crate::streamer::Decoders)). The files a tree's
    /// baskets are in are read with them too.
    #[must_use]
    pub fn decoders(mut self, decoders: impl Into<Arc<streamer::Decoders>>) -> Self {
        self.decoders = decoders.into();
        self
    }

    /// Reads the baskets a tree keeps in another file named by an absolute
    /// path, a URL or a name with `..`, when that file is in one of the
    /// places `places` allows; the default allows none, and reads only the
    /// files named next to the tree's. See [`BasketFiles`]. The files a
    /// tree's baskets are in are opened with these options too.
    #[must_use]
    pub fn basket_files(mut self, places: BasketFiles) -> Self {
        self.basket_files = places;
        self
    }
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
        Some(end) if end.get() <= file_len => Ok(source.read_at(at..end)?),
        _ => Err(Error::unexpected_eof(format!(
            "{len} bytes at {at} are past the end of the file ({file_len} bytes)"
        ))
        .with_context(Context::Offset(at))),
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
}

/// The keys of a directory, in file order, and (once a key is looked up)
/// their order by name and cycle.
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

    /// The key of `name`: of that cycle (the first in the file, if several
    /// have it), or of the highest cycle (the last in the file).
    fn find(&self, name: &str, cycle: Option<u16>) -> Option<&KeyHeader> {
        let order = self.by_name.get_or_init(|| {
            let mut order: Vec<u32> =
                (0..u32::try_from(self.keys.len()).unwrap_or(u32::MAX)).collect();
            order.sort_by_key(|&i| {
                let k = self.at(i);
                (
                    k.map(|k| k.name.as_str()),
                    k.map(|k| k.cycle.unsigned_abs()),
                    i,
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
    /// Opens a local file, with the default options; see
    /// [`ReadOptions::open`] for others.
    ///
    /// # Errors
    ///
    /// I/O errors, `NotRootFile`, or `Malformed` if the header or root
    /// directory cannot be decoded. Unclosed or truncated files are recovered
    /// (see [`File::diagnostics`]) unless [`Strictness::Strict`] is set.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        ReadOptions::new().open(path)
    }

    /// Opens a remote file, with coalesced reads and a metadata cache, and
    /// the default options (see [`ReadOptions::open_url`] for others):
    ///
    /// - `http://` and `https://` (feature `http`):
    ///   [`HttpSource::open`](crate::io::HttpSource::open);
    /// - `root://` and `xroot://`, as `root://host[:port]//path` (feature
    ///   `xrootd`): [`XrootdSource::open`](crate::io::XrootdSource::open).
    ///
    /// # Errors
    ///
    /// As [`File::open`], plus network errors; `Unsupported` for a scheme
    /// whose feature is not enabled, or another scheme.
    #[cfg(all(any(feature = "http", feature = "xrootd"), not(target_arch = "wasm32")))]
    pub fn open_url(url: &str) -> Result<Self> {
        ReadOptions::new().open_url(url)
    }

    /// Opens any [`ReadAt`] source (bytes in memory, a file, a source of
    /// yours), with the default options; see [`ReadOptions::open_source`]
    /// for others.
    ///
    /// # Errors
    ///
    /// As [`File::open`].
    pub fn from_source(source: impl ReadAt + 'static) -> Result<Self> {
        ReadOptions::new().open_source(source)
    }

    pub(crate) fn from_arc(source: Arc<dyn ReadAt>, options: ReadOptions) -> Result<Self> {
        let len = source.len()?;
        let probe =
            source.read_at(FileOffset::new(0)..FileOffset::new(len.min(FileHeader::PROBE_LEN)))?;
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
                let (keys, info) = recover(&*source, &header, &root_dir, len);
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

    /// The keys of the root directory, every cycle, in file order.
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

    /// The same file, reading its bytes from `source` instead: the async
    /// driver points handles at the bytes it has fetched.
    pub(crate) fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            source,
        }
    }

    /// The same file, noted as opened from `location`.
    fn located(self, location: &str) -> Self {
        let _ = self.inner.location.set(location.to_owned());
        self
    }

    /// The file `name` that a branch of a tree of this file keeps its
    /// baskets in, opened with this file's options. One named next to this
    /// file, in its directory or below, is read. A file says what it names,
    /// so an absolute path, a URL or a name with `..` is read only in a
    /// place the options' [`BasketFiles`] allow.
    ///
    /// `Unsupported` for a name not allowed, and for a name next to a file
    /// opened from a source, which is nowhere.
    pub(crate) fn beside(&self, name: &str) -> Result<File> {
        let next_to = !is_url(name)
            && Path::new(name)
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
        let places = &self.inner.options.basket_files;
        if !next_to && places.is_empty() {
            return Err(Error::unsupported(format!(
                "`{name}` is not a name next to this file: rhizoid opens only those, \
                 unless `ReadOptions::basket_files` allows the place it names"
            )));
        }
        let options = self.inner.options.clone();
        // A name of plain parts, `file:/p` too, is next to this file
        // whatever the options allow: one name, one meaning.
        if let Some(rest) = name.strip_prefix("file:").filter(|_| !next_to) {
            let path = std::path::absolute(file_url_path(name, rest)?)
                .map_err(|e| at_path("find", Path::new(name), e))?;
            let real = places.allowed_path(&lexically_resolved(&path), name)?;
            return options.open(real);
        }
        if is_url(name) {
            let url = resolved_url(name).ok_or_else(|| escaped_url(name))?;
            places.allowed_url(&url, name)?;
            return open_any(options, &url);
        }
        if Path::new(name).has_root() || Path::new(name).is_absolute() {
            let path =
                std::path::absolute(name).map_err(|e| at_path("find", Path::new(name), e))?;
            let real = places.allowed_path(&lexically_resolved(&path), name)?;
            return options.open(real);
        }
        let here = self
            .inner
            .location
            .get()
            .map(String::as_str)
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "`{name}` is next to this file, which was not opened by a path or a URL"
                ))
            })?;
        if is_url(here) {
            // In place of the last part of the URL's path; its query stays.
            let (path, query) = here
                .split_once('?')
                .map_or((here, None), |(p, q)| (p, Some(q)));
            let base = path.rsplit_once('/').map_or(path, |(dir, _)| dir);
            let url = match query {
                Some(query) => format!("{base}/{name}?{query}"),
                None => format!("{base}/{name}"),
            };
            if next_to {
                return open_any(options, &url);
            }
            let url = resolved_url(&url).ok_or_else(|| escaped_url(&url))?;
            places.allowed_url(&url, name)?;
            return open_any(options, &url);
        }
        let path = Path::new(here).parent().unwrap_or(Path::new("")).join(name);
        if next_to {
            return options.open(path);
        }
        let path = std::path::absolute(&path).map_err(|e| at_path("find", &path, e))?;
        let real = places.allowed_path(&lexically_resolved(&path), name)?;
        options.open(real)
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
        if !more.is_empty() {
            let mut all = self
                .inner
                .diagnostics
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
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
    /// `compact` and `merge` copy such a key byte for byte.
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
        streamer::decode_rules(&data, u32::from(key.key_len))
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
            self.add_diagnostics(diagnostics);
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
        });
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
                "object of {} bytes exceeds the {limit}-byte limit",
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

    /// Walks every record in the file and checks it: key headers, gap
    /// markers, and decompression of every record's data.
    ///
    /// # Errors
    ///
    /// Only I/O errors of the source; format problems are collected in the
    /// returned report.
    pub fn check(&self) -> Result<CheckReport> {
        let h = &self.inner.header;
        let end = FileOffset::new(h.end.get().min(self.inner.len));
        let mut report = CheckReport::default();
        let free = if h.seek_free.get() > 0 {
            match self.read_free_list() {
                Ok(segments) => segments,
                Err(e) => {
                    report.errors.push((h.seek_free, format!("free list: {e}")));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        report.free_segments = u64::try_from(free.len()).unwrap_or(u64::MAX);
        let stopped = walk(&*self.source, h.begin(), end, &free, &mut |s| match s {
            Step::Gap { len } => {
                report.gaps += 1;
                report.gap_bytes += len;
            }
            // An RNTuple blob holds what its metadata describes, not
            // one object: ROOT packs a cluster's pages, each compressed
            // on its own and followed by its checksum, into one blob
            // whose `ObjLen` is their uncompressed total. Its bytes
            // only have to be there; `rntuple` reads check the pages.
            Step::Record(key) if key.class_name == "RBlob" => {
                report.records += 1;
                if let Err(e) = fetch(
                    &*self.source,
                    key.seek_key,
                    u64::from(key.nbytes),
                    self.inner.len,
                ) {
                    report.errors.push((key.seek_key, e.to_string()));
                }
            }
            Step::Record(key) => {
                report.records += 1;
                if key.is_compressed() {
                    report.compressed += 1;
                }
                let label = format!("{};{} ({})", key.name, key.cycle, key.class_name);
                if let Err(e) = self.read_object(&key, &label) {
                    report.errors.push((key.seek_key, e.to_string()));
                }
            }
        });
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
        let rec = fetch(&*self.source, at, u64::from(h.nbytes_free), self.inner.len)?;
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
    /// Records that failed to decode or decompress, with their offsets.
    pub errors: Vec<(FileOffset, String)>,
    /// Why the walk stopped early, if it did.
    pub stopped: Option<String>,
}

impl CheckReport {
    /// Whether everything checked out.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty() && self.stopped.is_none()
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
    let rec = fetch(source, start, u64::from(dir.nbytes_keys), len)?;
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
/// read them from, whatever the header said.
fn recover(
    source: &dyn ReadAt,
    header: &FileHeader,
    root: &DirectoryRecord,
    len: u64,
) -> (Vec<KeyHeader>, Option<KeyHeader>) {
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
        },
    );
    (keys, info)
}

/// Why the object of a key was kept as its bytes, and what to report when
/// it is taken so.
struct Kept {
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
        let key = key.0.clone();
        let data = parent.file.read_object(&key, path)?;
        let record = DirectoryRecord::decode(
            &mut RBuffer::new(&data, u32::from(key.key_len)).at(key.seek_key),
        )?;
        let keys = self.subdir(path)?.keys.to_vec();
        Ok((record, keys))
    }

    /// The keys of this directory, every cycle, in file order.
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
                let keys = Arc::new(KeyList::new(dir.read_subdir_keys(&key, &full)?));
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
    /// let file = rhizoid_io::File::open(path)?;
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

    /// Reads the keys of the subdirectory under `key` (`full` is its path).
    fn read_subdir_keys(&self, key: &KeyHeader, full: &str) -> Result<Vec<KeyHeader>> {
        let data = self.file.read_object(key, full)?;
        let record = DirectoryRecord::decode(
            &mut RBuffer::new(&data, u32::from(key.key_len)).at(key.seek_key),
        )
        .context(Context::Key(full.to_owned()))?;
        // ROOT writes no key list for an empty directory.
        if record.seek_keys.get() == 0 {
            return Ok(Vec::new());
        }
        read_keys(
            &*self.file.source,
            &record,
            self.file.inner.len,
            self.file.inner.header.end,
            self.file.max_object_bytes(),
        )
        .context(Context::Key(full.to_owned()))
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
        let file = &self.file;
        let data = file.read_object(key, &full)?;
        let set = file.streamer_set()?;
        let registered = file.decoders();
        let mut decoder = Decoder::new(&set, streamer::builtin(), file.on_mismatch())
            .decoders(&registered)
            .using_decoders(decoders)
            .within(file.read_budget())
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
                let value = Value::Opaque {
                    class: key.class_name.clone(),
                    bytes: data,
                };
                return Ok((value, Some(Kept { error, diagnostics })));
            }
            Err(e) => return Err(e).context(Context::Key(full)),
        };
        file.add_diagnostics(decoder.into_diagnostics());
        if let Value::Object(object) = &mut value {
            object.set_source(set);
        }
        Ok((value, None))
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

/// Whether a location is a URL (`scheme://…`).
fn is_url(location: &str) -> bool {
    location.contains("://")
}

/// Opens a path or, with a remote feature, a URL.
fn open_any(options: ReadOptions, location: &str) -> Result<File> {
    if is_url(location) {
        #[cfg(all(any(feature = "http", feature = "xrootd"), not(target_arch = "wasm32")))]
        return options.open_url(location);
        #[cfg(not(all(any(feature = "http", feature = "xrootd"), not(target_arch = "wasm32"))))]
        return Err(Error::unsupported(format!(
            "`{location}`: URLs need rhizoid-io's `http` or `xrootd` feature"
        )));
    }
    options.open(location)
}

/// The path of a `file:` URL `url`, `rest` after its `file:`, as ROOT takes
/// it: `file:/p`, `file:///p`, `file://localhost/p`, percent-encoded; on
/// Windows, `file:///C:/p` and `file://C:/p`.
fn file_url_path(url: &str, rest: &str) -> Result<String> {
    let drive = |p: &str| {
        let b = p.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    let path = match rest.strip_prefix("//") {
        None => rest,
        Some(r) if r.starts_with('/') => r,
        Some(r) if drive(r) => r,
        Some(r) => r
            .strip_prefix("localhost")
            .filter(|p| p.starts_with('/'))
            .ok_or_else(|| Error::unsupported(format!("{url:?}: a file of another host")))?,
    };
    // `/C:/p` is `C:/p`.
    let path = path.strip_prefix('/').filter(|p| drive(p)).unwrap_or(path);
    Ok(percent_decoded(path))
}

/// The error for a URL a tree names that is not opened: one with an escaped
/// `.`, `/` or `\`, which a server may take as those, or that goes above
/// its root.
fn escaped_url(url: &str) -> Error {
    Error::unsupported(format!(
        "`{url}` holds an escaped `.`, `/` or `\\`, or a `..` above its root: \
         rhizoid does not read baskets from it"
    ))
}

/// A URL's path with its `%XX` escapes decoded; one that is not a byte, or
/// not UTF-8, is kept as it is.
fn percent_decoded(path: &str) -> String {
    let mut out = Vec::with_capacity(path.len());
    // What is left to decode: shorter at every step.
    let mut rest = path.as_bytes();
    while let [b, tail @ ..] = rest {
        // Two hex digits, no sign.
        let hex = tail
            .get(..2)
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit))
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        if let (b'%', Some(v), Some(after)) = (b, hex, tail.get(2..)) {
            out.push(v);
            rest = after;
        } else {
            out.push(*b);
            rest = tail;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `.` and `..` are resolved as written, `..` not above the root.
    #[test]
    fn paths_resolve_their_dots() {
        for (path, resolved) in [
            ("/a/./b/../c", "/a/c"),
            ("/a/b/../../..", "/"),
            ("/../a", "/a"),
            ("a/../../b", "b"),
            ("/a//b/./", "/a/b"),
        ] {
            assert_eq!(
                lexically_resolved(Path::new(path)),
                Path::new(resolved),
                "{path}"
            );
        }
    }

    /// The `.` and `..` segments of a URL's path are resolved; a `..`
    /// above its root, an escaped dot, slash or backslash, or a backslash
    /// is refused. The query is kept as it is.
    #[test]
    fn urls_resolve_their_dots() {
        for (url, resolved) in [
            ("https://h/a/./b/../c", Some("https://h/a/c")),
            ("https://h/a/..", Some("https://h/")),
            ("https://h/a/.", Some("https://h/a/")),
            ("root://h//data/../x.root", Some("root://h//x.root")),
            (
                "https://h/a/x.root?p=../..",
                Some("https://h/a/x.root?p=../.."),
            ),
            ("https://h", Some("https://h")),
            ("https://h/..", None),
            ("https://h/a/../../b", None),
            ("https://h/a/%2e%2E/b", None),
            ("https://h/a%2Fb", None),
            ("https://h/a%5cb", None),
            ("https://h/a\\b", None),
            ("not a url", None),
        ] {
            assert_eq!(resolved_url(url).as_deref(), resolved, "{url}");
        }
    }

    /// A prefix allows the URLs under it at a `/`, its scheme and host in
    /// any case; nothing else.
    #[test]
    fn url_prefixes_end_at_a_slash() {
        let places = BasketFiles::new().url_prefix("HTTPS://Host.example/data");
        for (url, allowed) in [
            ("https://host.example/data/x.root", true),
            ("https://host.example/data", true),
            ("https://host.example/data?x", true),
            ("https://host.example/database.root", false),
            ("https://host.example/Data/x.root", false),
            ("https://host.example@evil.example/data/x.root", false),
            ("http://host.example/data/x.root", false),
        ] {
            assert_eq!(places.allowed_url(url, url).is_ok(), allowed, "{url}");
        }
        let slash = BasketFiles::new().url_prefix("https://h/data/");
        assert!(slash.allowed_url("https://h/data/x.root", "x").is_ok());
        assert!(slash.allowed_url("https://h/datax.root", "x").is_err());
        // A prefix that is no URL allows nothing.
        let nothing = BasketFiles::new().url_prefix("h/data");
        assert!(nothing.allowed_url("https://h/data/x.root", "x").is_err());
    }

    /// `%XX` escapes are decoded; a `%` not followed by two hex digits, or
    /// escapes that are not UTF-8, are kept as they are.
    #[cfg(all(any(feature = "http", feature = "xrootd"), not(target_arch = "wasm32")))]
    #[test]
    fn percent_escapes_decode_in_file_urls() {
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
}
