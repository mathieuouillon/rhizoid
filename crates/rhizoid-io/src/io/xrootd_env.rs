//! What XRootD's own client, and libdcap's, find in the environment: the
//! variables and default files of the grid, read only by
//! `XrootdOptions::from_env` and `DcapOptions::from_env`, and the files of
//! credentials, read only if their owner alone can.
//!
//! The lookup takes the variables as a function, so that each order and
//! each error is tested without changing the process's environment.

use std::ffi::OsString;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

/// The most bytes of a token file.
#[cfg(feature = "xrootd")]
const MAX_TOKEN: u64 = 64 << 10;

/// The user's effective id: what names the grid's default files
/// (`/tmp/x509up_u<uid>`, `bt_u<uid>`), and who must own a credential.
#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "None where the id is not known, off Unix"
)]
pub(super) fn effective_uid() -> Option<u32> {
    Some(rustix::process::geteuid().as_raw())
}

#[cfg(not(unix))]
pub(super) fn effective_uid() -> Option<u32> {
    None
}

/// The bytes of a file of credentials (`what`, as "the proxy"), or `None`
/// if there is none: it must be a file, the user's own (`uid`, when it is
/// known), that no one else can read, of at most `limit` bytes. What is
/// checked is the file opened, not the path.
pub(super) fn read_private(
    path: &Path,
    what: &str,
    limit: u64,
    uid: Option<u32>,
) -> io::Result<Option<Vec<u8>>> {
    let at = |e: io::Error| io::Error::new(e.kind(), format!("{what} {}: {e}", path.display()));
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(at(e)),
    };
    let metadata = file.metadata().map_err(at)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{what} {} is not a file", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let Some(uid) = uid
            && metadata.uid() != uid
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{what} {} belongs to the user of id {}, not to this one ({uid}): it is \
                     not used",
                    path.display(),
                    metadata.uid()
                ),
            ));
        }
        // Nothing for the group, nothing for the others.
        if metadata.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{what} {} can be read by others: it is not used (chmod 600 it)",
                    path.display()
                ),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = uid;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(at)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{what} {} is larger than {limit} bytes: is it the right file?",
                path.display()
            ),
        ));
    }
    Ok(Some(bytes))
}

/// What the environment names, as XRootD's client finds it.
#[cfg(feature = "xrootd")]
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Found {
    /// A bearer token (`ztn`).
    pub(super) token: Option<String>,
    /// The grid's authorities (GSI, and TLS unless a bundle is named).
    pub(super) cert_dir: Option<PathBuf>,
    /// A bundle of authorities for TLS.
    pub(super) cert_file: Option<PathBuf>,
    /// An X.509 proxy (GSI).
    pub(super) proxy: Option<PathBuf>,
}

/// Looks where XRootD's client does, with `var` for the variables and
/// `uid` for the default files' names:
///
/// - the token: `BEARER_TOKEN`, the file `BEARER_TOKEN_FILE` names, then
///   `bt_u<uid>` in `XDG_RUNTIME_DIR`, then in `/tmp`
///   (`XrdSecProtocolztn`);
/// - the authorities: `XrdSecGSICADIR`, `X509_CERT_DIR`, then
///   `/etc/grid-security/certificates` when it is there;
/// - a bundle for TLS: `X509_CERT_FILE`;
/// - the proxy: `XrdSecGSIUSERPROXY`, `X509_USER_PROXY`, then
///   `/tmp/x509up_u<uid>` (`XrdSecProtocolgsi`).
///
/// A file or directory a variable names must be there; a default one may
/// not be.
#[cfg(feature = "xrootd")]
pub(super) fn lookup(
    var: &dyn Fn(&str) -> Option<OsString>,
    uid: Option<u32>,
) -> io::Result<Found> {
    lookup_in(var, uid, Path::new("/tmp"), Path::new(GRID_CERTIFICATES))
}

/// The default directory of the grid's authorities.
pub(super) const GRID_CERTIFICATES: &str = "/etc/grid-security/certificates";

/// [`lookup`], with the default places of `/tmp` and of the authorities
/// given (for tests).
#[cfg(feature = "xrootd")]
fn lookup_in(
    var: &dyn Fn(&str) -> Option<OsString>,
    uid: Option<u32>,
    tmp: &Path,
    grid: &Path,
) -> io::Result<Found> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let named = |names: &[&'static str]| {
        names
            .iter()
            .find_map(|name| set(name).map(|v| (*name, PathBuf::from(v))))
    };
    let missing = |what: &str, path: &Path, name: &str, todo: &str| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{what} {} ({name}) does not exist: {todo}", path.display()),
        )
    };

    let mut found = Found::default();

    // The token.
    if let Some(token) = set("BEARER_TOKEN") {
        let token = token.to_string_lossy().trim().to_owned();
        found.token = Some(token).filter(|t| !t.is_empty());
    } else {
        let mut files = Vec::new();
        if let Some((name, path)) = named(&["BEARER_TOKEN_FILE"]) {
            if !path.exists() {
                return Err(missing(
                    "the token file",
                    &path,
                    name,
                    "correct BEARER_TOKEN_FILE, or unset it",
                ));
            }
            files.push(path);
        } else if let Some(uid) = uid {
            if let Some(dir) = set("XDG_RUNTIME_DIR") {
                files.push(Path::new(&dir).join(format!("bt_u{uid}")));
            }
            files.push(tmp.join(format!("bt_u{uid}")));
        }
        for path in files {
            let Some(bytes) = read_private(&path, "the token file", MAX_TOKEN, uid)? else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes).trim().to_owned();
            if !text.is_empty() {
                found.token = Some(text);
                break;
            }
        }
    }

    let (cert_dir, proxy) = grid_in(
        var,
        uid,
        &["XrdSecGSICADIR", "X509_CERT_DIR"],
        &["XrdSecGSIUSERPROXY", "X509_USER_PROXY"],
        tmp,
        grid,
    )?;
    found.cert_dir = cert_dir;
    found.proxy = proxy;
    if let Some((name, file)) = named(&["X509_CERT_FILE"]) {
        if !file.exists() {
            return Err(missing(
                "the bundle of authorities",
                &file,
                name,
                "correct X509_CERT_FILE, or unset it",
            ));
        }
        found.cert_file = Some(file);
    }

    Ok(found)
}

/// The grid's authorities and proxy, where the variables `dir_vars` and
/// `proxy_vars` (the first set of each) name them, else in the default
/// places: `/etc/grid-security/certificates` when it is there, and
/// `/tmp/x509up_u<uid>` when it is there and is not a link.
#[cfg(feature = "dcap-gsi")]
pub(super) fn grid(
    var: &dyn Fn(&str) -> Option<OsString>,
    uid: Option<u32>,
    dir_vars: &[&'static str],
    proxy_vars: &[&'static str],
) -> io::Result<(Option<PathBuf>, Option<PathBuf>)> {
    grid_in(
        var,
        uid,
        dir_vars,
        proxy_vars,
        Path::new("/tmp"),
        Path::new(GRID_CERTIFICATES),
    )
}

/// [`grid`], with the default places of `/tmp` and of the authorities
/// given (for tests).
pub(super) fn grid_in(
    var: &dyn Fn(&str) -> Option<OsString>,
    uid: Option<u32>,
    dir_vars: &[&'static str],
    proxy_vars: &[&'static str],
    tmp: &Path,
    grid: &Path,
) -> io::Result<(Option<PathBuf>, Option<PathBuf>)> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let named = |names: &[&'static str]| {
        names
            .iter()
            .find_map(|name| set(name).map(|v| (*name, PathBuf::from(v))))
    };
    let missing = |what: &str, path: &Path, name: &str, todo: &str| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{what} {} ({name}) does not exist: {todo}", path.display()),
        )
    };
    let mut found = (None, None);

    // The authorities.
    if let Some((name, dir)) = named(dir_vars) {
        check_dir(&dir, name, &format!("correct {name}, or unset it"))?;
        found.0 = Some(dir);
    } else if grid.is_dir() {
        found.0 = Some(grid.to_owned());
    }
    // The proxy.
    if let Some((name, path)) = named(proxy_vars) {
        if !path.exists() {
            return Err(missing(
                "the proxy",
                &path,
                name,
                "make one with voms-proxy-init or grid-proxy-init, or correct the variable",
            ));
        }
        found.1 = Some(path);
    } else if let Some(uid) = uid {
        let path = tmp.join(format!("x509up_u{uid}"));
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "the proxy {} is a symbolic link: it is not used (a proxy in {} must be \
                         the user's own file; remove the link and make one with voms-proxy-init)",
                        path.display(),
                        tmp.display()
                    ),
                ));
            }
            Ok(_) => found.1 = Some(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("the proxy {}: {e}", path.display()),
                ));
            }
        }
    }
    Ok(found)
}

/// Checks that `dir`, the authorities' directory `name` gives, is one.
pub(super) fn check_dir(dir: &Path, name: &str, todo: &str) -> io::Result<()> {
    match std::fs::metadata(dir) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the directory of trusted authorities {} ({name}) is not a directory: {todo}",
                dir.display()
            ),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "the directory of trusted authorities {} ({name}) does not exist: {todo}",
                dir.display()
            ),
        )),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!(
                "the directory of trusted authorities {} ({name}): {e}",
                dir.display()
            ),
        )),
    }
}

#[cfg(all(test, feature = "xrootd"))]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// A directory of the test's own, removed when it ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("rhizoid-env-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn private(path: &Path, text: &str) {
        std::fs::write(path, text).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
    }

    fn found(vars: &[(&str, &Path)], tmp: &Path, grid: &Path) -> io::Result<Found> {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.as_os_str().to_owned()))
            .collect();
        lookup_in(&|name| vars.get(name).cloned(), effective_uid(), tmp, grid)
    }

    #[test]
    fn nothing_is_found_where_nothing_is() {
        let dir = TempDir::new("nothing");
        let none = dir.0.join("none");
        assert_eq!(found(&[], &dir.0, &none).expect("found"), Found::default());
        // Empty variables are not set.
        let empty = Path::new("");
        let f = found(
            &[
                ("X509_USER_PROXY", empty),
                ("X509_CERT_DIR", empty),
                ("BEARER_TOKEN", empty),
            ],
            &dir.0,
            &none,
        )
        .expect("found");
        assert_eq!(f, Found::default());
    }

    #[test]
    fn variables_come_before_the_default_places() {
        let dir = TempDir::new("order");
        let grid = dir.0.join("grid");
        let first = dir.0.join("first");
        let second = dir.0.join("second");
        for d in [&grid, &first, &second] {
            std::fs::create_dir_all(d).expect("dir");
        }
        let a = dir.0.join("a");
        let b = dir.0.join("b");
        private(&a, "");
        private(&b, "");
        // Defaults: the grid's directory and /tmp/x509up_u<uid>.
        let f = found(&[], &dir.0, &grid).expect("defaults");
        assert_eq!(f.cert_dir.as_deref(), Some(grid.as_path()));
        assert_eq!(f.proxy, None);
        if let Some(uid) = effective_uid() {
            let default = dir.0.join(format!("x509up_u{uid}"));
            private(&default, "");
            let f = found(&[], &dir.0, &grid).expect("default proxy");
            assert_eq!(f.proxy.as_deref(), Some(default.as_path()));
        }
        // XrdSecGSI* first, then X509_*.
        let f = found(
            &[
                ("XrdSecGSICADIR", &first),
                ("X509_CERT_DIR", &second),
                ("XrdSecGSIUSERPROXY", &a),
                ("X509_USER_PROXY", &b),
            ],
            &dir.0,
            &grid,
        )
        .expect("named");
        assert_eq!(f.cert_dir.as_deref(), Some(first.as_path()));
        assert_eq!(f.proxy.as_deref(), Some(a.as_path()));
        let f = found(
            &[
                ("X509_CERT_DIR", &second),
                ("X509_USER_PROXY", &b),
                ("X509_CERT_FILE", &a),
            ],
            &dir.0,
            &grid,
        )
        .expect("X509");
        assert_eq!(f.cert_dir.as_deref(), Some(second.as_path()));
        assert_eq!(f.proxy.as_deref(), Some(b.as_path()));
        assert_eq!(f.cert_file.as_deref(), Some(a.as_path()));
    }

    #[test]
    fn what_a_variable_names_must_be_there() {
        let dir = TempDir::new("named");
        let none = dir.0.join("none");
        let file = dir.0.join("file");
        private(&file, "");
        let e = found(&[("X509_USER_PROXY", &none)], &dir.0, &none).expect_err("proxy");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy {} (X509_USER_PROXY) does not exist: make one with voms-proxy-init \
                 or grid-proxy-init, or correct the variable",
                none.display()
            )
        );
        let e = found(&[("XrdSecGSICADIR", &none)], &dir.0, &none).expect_err("dir");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "the directory of trusted authorities {} (XrdSecGSICADIR) does not exist: \
                 correct XrdSecGSICADIR, or unset it",
                none.display()
            )
        );
        let e = found(&[("X509_CERT_DIR", &file)], &dir.0, &none).expect_err("not a dir");
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            format!(
                "the directory of trusted authorities {} (X509_CERT_DIR) is not a directory: \
                 correct X509_CERT_DIR, or unset it",
                file.display()
            )
        );
        let e = found(&[("X509_CERT_FILE", &none)], &dir.0, &none).expect_err("bundle");
        assert_eq!(
            e.to_string(),
            format!(
                "the bundle of authorities {} (X509_CERT_FILE) does not exist: correct \
                 X509_CERT_FILE, or unset it",
                none.display()
            )
        );
        let e = found(&[("BEARER_TOKEN_FILE", &none)], &dir.0, &none).expect_err("token");
        assert_eq!(
            e.to_string(),
            format!(
                "the token file {} (BEARER_TOKEN_FILE) does not exist: correct \
                 BEARER_TOKEN_FILE, or unset it",
                none.display()
            )
        );
    }

    #[test]
    fn tokens_are_found_in_order() {
        let dir = TempDir::new("tokens");
        let none = dir.0.join("none");
        let file = dir.0.join("token");
        private(&file, "  from the file \n");
        let value = Path::new(" from the variable ");
        let f = found(
            &[("BEARER_TOKEN", value), ("BEARER_TOKEN_FILE", &file)],
            &dir.0,
            &none,
        )
        .expect("variable");
        assert_eq!(f.token.as_deref(), Some("from the variable"));
        let f = found(&[("BEARER_TOKEN_FILE", &file)], &dir.0, &none).expect("file");
        assert_eq!(f.token.as_deref(), Some("from the file"));
        if let Some(uid) = effective_uid() {
            let runtime = dir.0.join("runtime");
            std::fs::create_dir_all(&runtime).expect("dir");
            private(&dir.0.join(format!("bt_u{uid}")), "in tmp");
            let f = found(&[("XDG_RUNTIME_DIR", &runtime)], &dir.0, &none).expect("tmp");
            assert_eq!(f.token.as_deref(), Some("in tmp"));
            private(
                &runtime.join(format!("bt_u{uid}")),
                "in the runtime directory",
            );
            let f = found(&[("XDG_RUNTIME_DIR", &runtime)], &dir.0, &none).expect("runtime");
            assert_eq!(f.token.as_deref(), Some("in the runtime directory"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn credentials_must_be_the_users_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TempDir::new("private");
        let file = dir.0.join("cred");
        private(&file, "secret");
        assert_eq!(
            read_private(&file, "the proxy", 100, effective_uid()).expect("read"),
            Some(b"secret".to_vec())
        );
        for mode in [0o640, 0o604] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).expect("chmod");
            let e = read_private(&file, "the proxy", 100, effective_uid()).expect_err("open");
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                e.to_string(),
                format!(
                    "the proxy {} can be read by others: it is not used (chmod 600 it)",
                    file.display()
                )
            );
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let other = effective_uid().map_or(1, |u| u.wrapping_add(1));
        let e = read_private(&file, "the proxy", 100, Some(other)).expect_err("owner");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        let owner = effective_uid().unwrap_or_default();
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy {} belongs to the user of id {owner}, not to this one ({other}): it \
                 is not used",
                file.display()
            )
        );
        let e = read_private(&file, "the proxy", 3, effective_uid()).expect_err("large");
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy {} is larger than 3 bytes: is it the right file?",
                file.display()
            )
        );
        let e = read_private(&dir.0, "the proxy", 3, effective_uid()).expect_err("dir");
        assert_eq!(
            e.to_string(),
            format!("the proxy {} is not a file", dir.0.display())
        );
        assert_eq!(
            read_private(&dir.0.join("none"), "the proxy", 3, None).expect("none"),
            None
        );
        // A link at the default place of the proxy.
        let uid = effective_uid().unwrap_or_default();
        let link = dir.0.join(format!("x509up_u{uid}"));
        std::os::unix::fs::symlink(&file, &link).expect("link");
        let e = found(&[], &dir.0, &dir.0.join("none")).expect_err("link");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy {} is a symbolic link: it is not used (a proxy in {} must be the \
                 user's own file; remove the link and make one with voms-proxy-init)",
                link.display(),
                dir.0.display()
            )
        );
    }

    /// A credential of exactly the size allowed is read.
    #[test]
    fn credentials_may_be_as_large_as_allowed() {
        let dir = TempDir::new("limit");
        let file = dir.0.join("token");
        private(&file, "12345");
        assert_eq!(
            read_private(&file, "the token", 5, effective_uid()).expect("read"),
            Some(b"12345".to_vec())
        );
        let e = read_private(&file, "the token", 4, effective_uid()).expect_err("large");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }
}
