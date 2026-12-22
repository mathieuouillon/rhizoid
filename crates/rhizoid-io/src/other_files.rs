//! Where the other files a tree names may be read from: those its branches
//! keep their baskets in, and those its friends are in. [`OtherFiles`],
//! and the checks of each name a tree gives.

use std::path::{Component, Path, PathBuf};

use crate::core::error::{Error, Result, at_path};

/// The places outside a tree's directory that the other files a tree names
/// may be read from: directories and URL prefixes, none by default. A tree
/// names the files its branches keep their baskets in (`TBranch::SetFile`),
/// and those its friend trees are in (`TTree::AddFriend`), which
/// [`Tree::references`](crate::Tree::references) opens.
///
/// A tree names those files itself, and rhizoid takes every relative name,
/// of baskets and of friends, from the directory of the tree's file. ROOT
/// does so for the baskets of a tree opened by an absolute path; it takes
/// a friend's name, and the baskets' of a tree opened by a relative path,
/// from the current directory. Neither `$VARIABLE` nor `~` is expanded, as
/// ROOT does: such a name is read as it is written.
///
/// By default, rhizoid reads only a file named next to the tree's file, in
/// its directory or below: a name of plain parts (`baskets.root`,
/// `sub/baskets.root`). An absolute path, a URL or a name with `..` would
/// let a file make the reader open any file, or reach any host: such a name
/// is read only from one of these places, which
/// [`ReadOptions::other_files`](crate::ReadOptions::other_files) sets.
///
/// - A path, absolute, relative to the tree's file, or a `file:` URL, is
///   read when it is in one of the [`directory`](Self::directory) ones, or
///   below: first as written, made absolute with its `.` and `..`
///   resolved, then as the file system resolves it, symbolic links
///   followed. A name next to the tree's file is checked the same way
///   against the tree's directory: a symbolic link there that leads out of
///   it is refused, unless it leads into one of these directories. Only a
///   regular file is read: not a device, a pipe or a directory, and on
///   Windows no name such as `CON` or `nul.root`.
/// - A URL (`root://`, `https://`, …), or a name with `..` relative to a
///   tree's file opened by URL, is read when, its `.` and `..` segments
///   resolved, it starts with one of the [`url_prefix`](Self::url_prefix)
///   ones, ending at a `/`: `root://eos.example//data` allows
///   `root://eos.example//data/run1.root`, not
///   `root://eos.example//database.root`. A URL with a `%`, `;`, `#`, `\`,
///   a space, or a control or non-ASCII character is refused, as is a `..`
///   above its root: a server may read those as another path. A name
///   next to a tree's file opened by URL is refused for a `%`, `;`, `#`,
///   `\`, `?` or a control character; its spaces and non-ASCII characters
///   are sent escaped (`%20`, `%C3%A9`). A URL is opened as
///   [`File::open_url`](crate::File::open_url) opens one,
///   with the tree's file's options: it needs the `http` or
///   `xrootd` feature, and reads the network. A server under a prefix is
///   trusted with its redirections, which may lead anywhere.
///
/// The file is opened with the same [`ReadOptions`](crate::ReadOptions),
/// limits included.
///
/// The checks assume that no one else can change the allowed directories
/// while they are read: on Unix, a file replaced between the check and the
/// opening is refused, but a path changed and changed back in that time is
/// not seen.
///
/// ```
/// use rhizoid_io::{OtherFiles, ReadOptions};
///
/// let options = ReadOptions::new().other_files(
///     OtherFiles::new()
///         .directory("/data/baskets")
///         .url_prefix("root://eos.example//data"),
/// );
/// # let _ = options;
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OtherFiles {
    directories: Vec<PathBuf>,
    url_prefixes: Vec<String>,
}

impl OtherFiles {
    /// No place: only files named next to the tree's are read. The default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Also allows the files in `dir` and below it; call again for each
    /// directory. A relative `dir` is made absolute from the current
    /// directory now, so that changing it later changes nothing.
    #[must_use]
    pub fn directory(mut self, dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        // `absolute` fails only for an empty path, which then allows
        // nothing: the error of a file refused says so.
        let dir =
            std::path::absolute(dir).map_or_else(|_| dir.to_path_buf(), |d| lexically_resolved(&d));
        self.directories.push(dir);
        self
    }

    /// Also allows the URLs that start with `prefix`, ending at a `/`; call
    /// again for each prefix.
    #[must_use]
    pub fn url_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.url_prefixes.push(prefix.into());
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.directories.is_empty() && self.url_prefixes.is_empty()
    }

    /// The directories, as an error lists them: each that cannot allow
    /// anything says why.
    fn listed_directories(&self) -> String {
        if self.directories.is_empty() {
            return "none".to_owned();
        }
        self.directories
            .iter()
            .map(|d| match std::fs::canonicalize(d) {
                _ if !d.is_absolute() => format!("`{}`, which is not a directory", d.display()),
                Ok(_) => format!("`{}`", d.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    format!("`{}`, which is not there", d.display())
                }
                Err(e) => format!("`{}`, which cannot be resolved: {e}", d.display()),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The prefixes, as an error lists them: each that cannot allow
    /// anything says why.
    fn listed_prefixes(&self) -> String {
        if self.url_prefixes.is_empty() {
            return "none".to_owned();
        }
        self.url_prefixes
            .iter()
            .map(|p| match resolved_url(p) {
                Some(_) => format!("`{p}`"),
                None => format!("`{p}`, which is not a URL rhizoid can check"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Opens `path` (absolute, its `.` and `..` resolved), named `name`, if
    /// it is a regular file in `tree_dir` (for a name next to the tree's
    /// file) or in one of the directories: as written, and as the file
    /// system resolves it. Returns the file and the path it resolves to.
    fn open_path(
        &self,
        path: &Path,
        name: &str,
        tree_dir: Option<&Path>,
    ) -> Result<(std::fs::File, PathBuf)> {
        let dirs: Vec<&Path> = tree_dir
            .into_iter()
            .chain(self.directories.iter().map(PathBuf::as_path))
            .collect();
        let resolved_dirs: Vec<PathBuf> = dirs
            .iter()
            .filter(|d| d.is_absolute())
            .filter_map(|d| std::fs::canonicalize(d).ok())
            .collect();
        let refused = |real: Option<&Path>| {
            let real = real.map_or_else(String::new, |r| format!(", which is `{}`,", r.display()));
            let tree = if tree_dir.is_some() {
                "in the tree's directory or "
            } else {
                ""
            };
            Error::unsupported(format!(
                "`{}` (named `{name}`){real} is not {tree}in a directory that \
                 `ReadOptions::other_files` allows ({}): add its directory with \
                 `OtherFiles::directory`",
                path.display(),
                self.listed_directories()
            ))
        };
        // As written first, so that a file outside is refused without
        // asking the file system about it: whether it is there, or where.
        let written = dirs.iter().any(|d| d.is_absolute() && path.starts_with(d))
            || resolved_dirs.iter().any(|d| path.starts_with(d));
        if !written {
            return Err(refused(None));
        }
        #[cfg(windows)]
        if is_device_name(path) {
            return Err(not_a_file(path));
        }
        let real = std::fs::canonicalize(path).map_err(|e| at_path("open", path, e))?;
        if !resolved_dirs.iter().any(|d| real.starts_with(d)) {
            return Err(refused(Some(&real)));
        }
        let file = open_regular(&real)?;
        // Elsewhere, the allowed directories are assumed not to change while
        // a file is opened (see `OtherFiles`).
        #[cfg(unix)]
        unchanged(&file, &real)?;
        Ok((file, real))
    }

    /// Whether `url` (resolved by [`resolved_url`]) starts with one of the
    /// prefixes, ending at a `/`.
    fn allowed_url(&self, url: &str, name: &str) -> Result<()> {
        let candidate = comparable_url(url).unwrap_or_default();
        let inside = self.url_prefixes.iter().any(|prefix| {
            let Some(prefix) = resolved_url(prefix).as_deref().and_then(comparable_url) else {
                return false;
            };
            candidate.strip_prefix(prefix.as_str()).is_some_and(|rest| {
                prefix.ends_with('/') || rest.is_empty() || rest.starts_with(['/', '?'])
            })
        });
        if inside {
            return Ok(());
        }
        Err(Error::unsupported(format!(
            "`{url}` (named `{name}`) does not start with a URL prefix that \
             `ReadOptions::other_files` allows ({}): add one with \
             `OtherFiles::url_prefix`",
            self.listed_prefixes()
        )))
    }
}

/// Where a file a tree names is read from, once it is checked.
pub(crate) enum Target {
    /// A local file, opened, and the path it resolves to.
    Local(std::fs::File, PathBuf),
    /// A URL, its `.` and `..` resolved.
    Url(String),
}

/// Where the file `name` that a tree names (of a branch's baskets, or of a
/// friend) is read from:
/// next to the tree's file at `here` (its path, absolute, or URL), or in
/// the places `places` allows. `Unsupported` for a name not allowed, and
/// for a name next to a tree's file that is nowhere (`here` is `None`).
pub(crate) fn locate(places: &OtherFiles, here: Option<&str>, name: &str) -> Result<Target> {
    // Under a tree read by URL, a name's parts are split at `/` alone, on
    // every system: a `\` is then one more byte the URL check refuses.
    let next_to = !is_url(name)
        && if here.is_some_and(is_url) {
            !name.starts_with('/') && name.split('/').all(|part| part != "..")
        } else {
            Path::new(name)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        };
    if !next_to && places.is_empty() {
        return Err(Error::unsupported(format!(
            "`{name}` is not next to this file: rhizoid reads the files a tree names from elsewhere only \
             where `ReadOptions::other_files` allows; allow its directory or URL prefix there"
        )));
    }
    // A name of plain parts is next to this file whatever the options
    // allow: one name, one meaning. `file:/p` is one too (its parts are
    // `file:` and `p`); `file:///p` is not.
    if let Some(rest) = name.strip_prefix("file:").filter(|_| !next_to) {
        let path = absolute(file_url_path(name, rest)?)?;
        let (file, real) = places.open_path(&path, name, None)?;
        return Ok(Target::Local(file, real));
    }
    if is_url(name) {
        let url = resolved_url(name).ok_or_else(|| escaped_url(name, name))?;
        places.allowed_url(&url, name)?;
        return Ok(Target::Url(url));
    }
    let as_path = Path::new(name);
    if as_path.has_root() || as_path.is_absolute() {
        let path = absolute(name)?;
        let (file, real) = places.open_path(&path, name, None)?;
        return Ok(Target::Local(file, real));
    }
    let here = here.ok_or_else(|| {
        Error::unsupported(format!(
            "`{name}` is next to this file, which was not opened by a path or a URL"
        ))
    })?;
    if is_url(here) {
        return beside_url(places, here, name, next_to).map(Target::Url);
    }
    let dir = absolute(Path::new(here).parent().unwrap_or(Path::new("")))?;
    let path = lexically_resolved(&dir.join(name));
    let (file, real) = places.open_path(&path, name, next_to.then_some(dir.as_path()))?;
    Ok(Target::Local(file, real))
}

/// The URL of `name`, relative to the tree's file at the URL `here`: in
/// place of the last part of its path, its query kept. A name next to it
/// stays under its directory; another is read where `places` allows.
fn beside_url(places: &OtherFiles, here: &str, name: &str, next_to: bool) -> Result<String> {
    let (before, query) = here
        .split_once('?')
        .map_or((here, None), |(b, q)| (b, Some(q)));
    let joined = |path: &str| match query {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    let base = before.rsplit_once('/').map_or(before, |(dir, _)| dir);
    // The tree's URL is the caller's; only the name is checked. A space or
    // a non-ASCII character is part of a file's name, and is sent escaped;
    // the others would change what the URL means.
    if name
        .bytes()
        .any(|b| b < b' ' || b == 0x7f || matches!(b, b'%' | b';' | b'#' | b'\\' | b'?'))
    {
        return Err(Error::unsupported(format!(
            "`{base}/{name}` (named `{name}`) has a `%`, `;`, `#`, `\\`, `?` or control \
             character, which a server may read as another path: rhizoid does not read it"
        )));
    }
    let encoded = percent_encoded(name);
    let escaped = || escaped_url(&joined(&format!("{base}/{encoded}")), name);
    let (scheme, rest) = base.split_once("://").ok_or_else(escaped)?;
    let (authority, dir) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let path = resolved_dots(&format!("{dir}/{encoded}")).ok_or_else(escaped)?;
    let url = joined(&format!("{scheme}://{authority}{path}"));
    if next_to {
        // A name of plain parts cannot leave the directory: checked still.
        if !path.starts_with(&format!("{dir}/")) {
            return Err(escaped());
        }
        return Ok(url);
    }
    places.allowed_url(&url, name)?;
    Ok(url)
}

/// `path` made absolute from the current directory, its `.` and `..`
/// resolved.
fn absolute(path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref();
    std::path::absolute(path)
        .map(|p| lexically_resolved(&p))
        .map_err(|e| at_path("find", path, e))
}

/// Whether a location is a URL (`scheme://…`).
pub(crate) fn is_url(location: &str) -> bool {
    location.contains("://")
}

/// Opens `path` if it is a regular file. On Unix, without waiting: a pipe
/// would block the opening until someone writes to it.
fn open_regular(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| at_path("open", path, e))?;
    let is_file = file
        .metadata()
        .map_err(|e| at_path("open", path, e))?
        .is_file();
    if is_file {
        Ok(file)
    } else {
        Err(not_a_file(path))
    }
}

fn not_a_file(path: &Path) -> Error {
    Error::unsupported(format!(
        "`{}` is not a regular file: rhizoid reads only regular files",
        path.display()
    ))
}

/// Checks that the file opened at `real` is still the one `real` names:
/// that no part of the path was made a link elsewhere since it was checked.
#[cfg(unix)]
fn unchanged(file: &std::fs::File, real: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let again = std::fs::canonicalize(real).map_err(|e| at_path("open", real, e))?;
    let named = std::fs::metadata(&again).map_err(|e| at_path("open", real, e))?;
    let opened = file.metadata().map_err(|e| at_path("open", real, e))?;
    if again == real && named.dev() == opened.dev() && named.ino() == opened.ino() {
        Ok(())
    } else {
        Err(Error::unsupported(format!(
            "`{}` changed while it was opened: rhizoid reads only a file that \
             stays where it was checked",
            real.display()
        )))
    }
}

/// Whether a part of `path` is a name Windows takes for a device (`CON`,
/// `NUL`, `COM1`, …), with or without an extension.
#[cfg(any(windows, test))]
fn is_device_name(path: &Path) -> bool {
    path.components().any(|c| {
        let Component::Normal(part) = c else {
            return false;
        };
        let part = part.to_string_lossy();
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        let stem = stem.to_ascii_uppercase();
        let numbered = |prefix: &str| {
            stem.strip_prefix(prefix)
                .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
        };
        matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || numbered("COM")
            || numbered("LPT")
    })
}

/// `path` with its `.` and `..` resolved as written: `..` at the root stays
/// there, as the file system takes it.
pub(crate) fn lexically_resolved(path: &Path) -> PathBuf {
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

/// Whether a server may read byte `b` of a URL as something else: a `%`
/// (escaping a `.` or a `/`), a `;` (path parameters), a `#` (sent as part
/// of the path by `XRootD`), a `\` (a `/` to HTTP clients), a space, a
/// control character (which HTTP clients drop) or a byte of a non-ASCII
/// character.
fn is_unsafe_in_url(b: u8) -> bool {
    b <= b' ' || b >= 0x7f || matches!(b, b'%' | b';' | b'#' | b'\\')
}

/// `url` with the `.` and `..` segments of its path resolved, its query
/// kept. `None` for a URL with a byte a server may read as something else
/// ([`is_unsafe_in_url`]) anywhere after its scheme, or whose `..` goes
/// above its root.
pub(crate) fn resolved_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme_ok = !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !scheme_ok || rest.bytes().any(is_unsafe_in_url) {
        return None;
    }
    let (before, query) = rest
        .split_once('?')
        .map_or((rest, None), |(b, q)| (b, Some(q)));
    let (authority, path) = before
        .find('/')
        .map_or((before, ""), |i| before.split_at(i));
    let path = resolved_dots(path)?;
    Some(match query {
        Some(query) => format!("{scheme}://{authority}{path}?{query}"),
        None => format!("{scheme}://{authority}{path}"),
    })
}

/// The path of a URL with its `.` and `..` segments resolved; `None` if a
/// `..` goes above its root.
fn resolved_dots(path: &str) -> Option<String> {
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
    Some(segments.join("/"))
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

/// The error for a URL a tree names, `url` once joined to the tree's, that
/// a server may read as another path.
fn escaped_url(url: &str, name: &str) -> Error {
    Error::unsupported(format!(
        "`{url}` (named `{name}`) has a `%`, `;`, `#` or `\\`, a space, a control or \
         non-ASCII character, or a `..` above its root, which a server may read as another \
         path: rhizoid does not read it"
    ))
}

/// `name` with its spaces and the bytes of its non-ASCII characters
/// escaped (`%20`, `%C3%A9`), as a URL's path holds them.
fn percent_encoded(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b == b' ' || !b.is_ascii() {
            let hex = |n: u8| char::from_digit(u32::from(n), 16).map(|c| c.to_ascii_uppercase());
            out.push('%');
            out.extend(hex(b >> 4));
            out.extend(hex(b & 0xf));
        } else {
            out.push(char::from(b));
        }
    }
    out
}

/// The path of a `file:` URL `url`, `rest` after its `file:`, as ROOT takes
/// it: `file:/p`, `file:///p`, `file://localhost/p`, percent-encoded; on
/// Windows, `file:///C:/p` and `file://C:/p`.
pub(crate) fn file_url_path(url: &str, rest: &str) -> Result<String> {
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

/// A URL's path with its `%XX` escapes decoded; one that is not a byte, or
/// not UTF-8, is kept as it is.
pub(crate) fn percent_decoded(path: &str) -> String {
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

    /// A file replaced at its path after it was opened is not the one the
    /// path names: the same path, another inode.
    #[cfg(unix)]
    #[test]
    fn a_file_replaced_after_it_was_opened_is_refused() {
        let dir = std::env::temp_dir().join(format!("rhizoid-unchanged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let real = std::fs::canonicalize(&dir).expect("real").join("x.root");
        std::fs::write(&real, b"first").expect("write");
        let opened = std::fs::File::open(&real).expect("open");
        unchanged(&opened, &real).expect("the file as opened");
        let other = real.with_extension("new");
        std::fs::write(&other, b"second").expect("write");
        std::fs::rename(&other, &real).expect("replace");
        let e = unchanged(&opened, &real).expect_err("replaced");
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(e.kind(), crate::core::error::ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            format!(
                "`{}` changed while it was opened: rhizoid reads only a file that stays where \
                 it was checked",
                real.display()
            )
        );
    }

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
    /// above its root, or a byte a server may read as something else
    /// anywhere after the scheme, is refused. The query is kept.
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
            ("https://h/a/%252e/b", None),
            ("https://h/a%2Fb", None),
            ("https://h/a\\b", None),
            ("https://h/data/.\t./.\t./etc/x", None),
            ("https://h/data/a\nb", None),
            ("https://h/data/a b", None),
            ("https://h/data/\u{ff0e}\u{ff0e}/x", None),
            ("https://h/data/..;/x", None),
            ("root://h//data/x.root#/../../../etc/passwd", None),
            ("https://h#/x", None),
            ("https://h/x?a=%2e", None),
            ("ht tp://h/x", None),
            ("://h/x", None),
            ("not a url", None),
        ] {
            assert_eq!(resolved_url(url).as_deref(), resolved, "{url:?}");
        }
    }

    /// A prefix allows the URLs under it at a `/`, its scheme and host in
    /// any case; nothing else.
    #[test]
    fn url_prefixes_end_at_a_slash() {
        let places = OtherFiles::new().url_prefix("HTTPS://Host.example/data");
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
        let slash = OtherFiles::new().url_prefix("https://h/data/");
        assert!(slash.allowed_url("https://h/data/x.root", "x").is_ok());
        assert!(slash.allowed_url("https://h/datax.root", "x").is_err());
        // A prefix with `..` is resolved before it is compared.
        let dots = OtherFiles::new().url_prefix("https://h/data/sub/..");
        assert!(dots.allowed_url("https://h/data/x.root", "x").is_ok());
        // A prefix that is no URL, or not one rhizoid can check, allows
        // nothing, and the error says so.
        let nothing = OtherFiles::new()
            .url_prefix("h/data")
            .url_prefix("https://h/%2e");
        let e = nothing
            .allowed_url("https://h/data/x.root", "x")
            .expect_err("nothing allowed");
        assert_eq!(
            e.to_string(),
            "`https://h/data/x.root` (named `x`) does not start with a URL prefix that \
             `ReadOptions::other_files` allows (`h/data`, which is not a URL rhizoid can \
             check, `https://h/%2e`, which is not a URL rhizoid can check): add one with \
             `OtherFiles::url_prefix`"
        );
    }

    /// Windows' device names, in any case, with or without an extension.
    #[test]
    fn device_names_are_known() {
        for (path, device) in [
            ("CON", true),
            ("dir/nul.root", true),
            ("com1", true),
            ("LPT9.txt", true),
            ("conin$", true),
            ("aux .root", true),
            ("COM0", false),
            ("COM10", false),
            ("console.root", false),
            ("dir/x.root", false),
        ] {
            assert_eq!(is_device_name(Path::new(path)), device, "{path}");
        }
    }

    /// A directory is made absolute when it is given.
    #[test]
    fn directories_are_absolute_at_once() {
        let places = OtherFiles::new().directory("a/../b");
        let here = std::env::current_dir().expect("cwd");
        assert_eq!(places.directories, [lexically_resolved(&here.join("b"))]);
    }

    /// A directory that could not be made absolute (an empty one) is said
    /// to be none, not to be missing.
    #[test]
    fn a_relative_directory_is_listed_as_none() {
        let places = OtherFiles::new().directory("");
        assert_eq!(places.listed_directories(), "``, which is not a directory");
    }
}
