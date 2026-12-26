//! `root://` files: every fixture reads through `XrootdSource` (and,
//! with `async`, `AsyncXrootdSource`) as it does locally, against a test
//! server that speaks the XRootD protocol (`support/xrootd_server.rs`):
//! vector reads, responses in parts, a manager's redirect with a token,
//! `unix` and GSI authentication, waits and asynchronous answers, transient
//! faults retried on a new connection (another replica's, when a manager
//! gives one) while the other reads go on, and what is refused (other
//! authentication, TLS, missing files, directories, a file that changed).
//!
//! With `RHIZOID_XROOTD_NETWORK=1`, a CMS Open Data file is read from
//! `root://eospublic.cern.ch`. With `RHIZOID_XROOTD_SERVER` naming a
//! directory of a real xrootd server that holds the fixtures (say
//! `root://127.0.0.1:21094//fixtures`), every fixture reads from it as
//! locally; with `RHIZOID_XROOTD_WRITABLE` naming a directory of it that
//! can be written, a file is written, updated in place and aborted there.
//! With `RHIZOID_ROOT` naming a `root` built
//! with XRootD, ROOT reads a fixture from the test server, a check of the
//! server the client is tested against.

#![cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]

mod support;

use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use rhizoid_io::columnar::Column;
use rhizoid_io::columnar::Scalars;
use rhizoid_io::io::{FileOffset, ReadAt, XrootdOptions, XrootdSource};
use rhizoid_io::{File, ReadOptions, WriteOptions};
use support::xrootd_server::{Auth, Refuse, Server};

const FIXTURES: [&str; 4] = [
    "uproot_trees.root",
    "uproot_hists.root",
    "uproot_rntuple.root",
    "root_tree.root",
];

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn server() -> Server {
    Server::start(
        FIXTURES
            .iter()
            .map(|n| ((*n).to_owned(), std::fs::read(data(n)).expect("fixture")))
            .collect(),
    )
}

fn fast() -> XrootdOptions {
    XrootdOptions::new()
        .backoff(Duration::from_millis(1))
        .timeout(Duration::from_secs(10))
}

fn open(source: impl ReadAt + 'static) -> File {
    File::from_source(source, ReadOptions::new()).expect("open")
}

/// Keys, objects and the first entries of every readable column, as text.
fn fingerprint(file: &File) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        match k.class_name() {
            "TTree" | "TNtuple" | "TNtupleD" => {
                let tree = file.tree(&name).expect("tree");
                for b in tree.readable_branches() {
                    let col = tree.read(b.name(), ..);
                    out.push(format!(
                        "{}: {:?}",
                        b.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "ROOT::RNTuple" => {
                let nt = file.rntuple(&name).expect("rntuple");
                for f in nt.fields() {
                    let col = nt.read(f.name(), ..);
                    out.push(format!(
                        "{}: {:?}",
                        f.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "TDirectory" | "TDirectoryFile" => {}
            _ => out.push(format!(
                "{:?}",
                file.get_dyn(&name).map_err(|e| e.to_string())
            )),
        }
    }
    out
}

fn at(r: Range<u64>) -> Range<FileOffset> {
    FileOffset::new(r.start)..FileOffset::new(r.end)
}

/// Deterministic ranges over `len` bytes: small and large, some empty,
/// some overlapping.
fn ranges(len: u64, n: usize) -> Vec<Range<u64>> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let start = x % len;
            let size = match x % 5 {
                0 => 0,
                1 => x % 7,
                _ => x % 4000,
            };
            start..(start + size).min(len)
        })
        .collect()
}

#[test]
fn every_fixture_reads_like_a_local_file() {
    let server = server();
    for name in FIXTURES {
        let local = fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
        let url = server.url(name);
        assert_eq!(
            fingerprint(&File::open_url(&url, ReadOptions::new()).expect("open_url")),
            local,
            "{name} through File::open_url"
        );
        assert_eq!(
            fingerprint(&open(XrootdSource::new(&url, fast()).expect("xrootd"))),
            local,
            "{name} through XrootdSource, uncached"
        );
    }
    let b = &server.behaviour;
    assert!(
        b.readvs.load(Ordering::Relaxed) > 0,
        "vector reads were used"
    );
    assert!(b.reads.load(Ordering::Relaxed) > 0);
}

#[test]
fn vector_reads_return_the_bytes_asked() {
    let server = server();
    let name = "uproot_trees.root";
    let bytes = std::fs::read(data(name)).expect("fixture");
    let len = u64::try_from(bytes.len()).expect("len");
    let src = XrootdSource::new(&server.url(name), fast()).expect("open");
    assert_eq!(src.len().expect("len"), len);
    let check = |label: &str, src: &XrootdSource| {
        let rs = ranges(len, 3000);
        let asked: Vec<Range<FileOffset>> = rs.iter().cloned().map(at).collect();
        let got = src.read_ranges(&asked).expect("readv");
        for (r, g) in rs.iter().zip(&got) {
            let want = &bytes
                [usize::try_from(r.start).expect("start")..usize::try_from(r.end).expect("end")];
            assert_eq!(&g[..], want, "{label}: {r:?}");
        }
        assert_eq!(
            &src.read_at(at(0..len)).expect("all")[..],
            &bytes[..],
            "{label}"
        );
    };
    check("whole answers", &src);
    // Answers in parts (`kXR_oksofar`), joined.
    server.behaviour.part_size.store(1000, Ordering::Relaxed);
    check("answers in parts", &src);
    // More than 1024 ranges: several kXR_readv, none over the limit
    // (the server asserts it).
    assert!(server.behaviour.readvs.load(Ordering::Relaxed) >= 6);
    // Out of bounds.
    let e = src.read_at(at(len - 1..len + 1)).expect_err("past the end");
    assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
    // Empty ranges need no request.
    let before = server.behaviour.reads.load(Ordering::Relaxed);
    assert!(src.read_ranges(&[at(5..5)]).expect("empty")[0].is_empty());
    assert_eq!(server.behaviour.reads.load(Ordering::Relaxed), before);
}

#[test]
fn threads_share_one_connection() {
    let server = server();
    let name = "uproot_trees.root";
    let bytes = std::fs::read(data(name)).expect("fixture");
    let len = u64::try_from(bytes.len()).expect("len");
    let src = XrootdSource::new(&server.url(name), fast()).expect("open");
    std::thread::scope(|s| {
        for t in 0..8u64 {
            let (src, bytes) = (&src, &bytes);
            s.spawn(move || {
                for r in ranges(len - t, 200) {
                    let got = src.read_at(at(r.clone())).expect("read");
                    let want = &bytes[usize::try_from(r.start).expect("start")
                        ..usize::try_from(r.end).expect("end")];
                    assert_eq!(&got[..], want);
                }
            });
        }
    });
    assert_eq!(server.behaviour.connections.load(Ordering::Relaxed), 1);
}

#[test]
fn managers_redirect_with_a_token() {
    let data_server = server();
    data_server
        .behaviour
        .require_token
        .store(true, Ordering::Relaxed);
    let manager = Server::start(Vec::new());
    manager
        .behaviour
        .redirect_to
        .store(data_server.port(), Ordering::Relaxed);
    let name = "uproot_hists.root";
    let file = File::open_url(&manager.url(name), ReadOptions::new()).expect("redirected");
    assert_eq!(
        fingerprint(&file),
        fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"))
    );
    let opened = data_server.behaviour.opened.lock().expect("opened").clone();
    assert_eq!(opened, [format!("/{name}?token=secret&x=1")]);
    // Without the manager's token, the data server refuses.
    let e = XrootdSource::new(&data_server.url(name), fast()).expect_err("no token");
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
    // A manager that redirects to itself forever.
    let lost = Server::start(Vec::new());
    lost.behaviour
        .redirect_to
        .store(lost.port(), Ordering::Relaxed);
    let e = XrootdSource::new(&lost.url(name), fast().max_redirects(3)).expect_err("loop");
    assert!(e.to_string().contains("more than 3 redirects"), "{e}");
}

#[test]
fn logins_authenticate_with_unix_or_refuse() {
    let server = server();
    let name = "uproot_hists.root";
    *server.behaviour.auth.lock().expect("auth") = Auth::Unix;
    let url = format!("root://reader@127.0.0.1:{}//{name}", server.port());
    let src = XrootdSource::new(&url, fast()).expect("unix");
    assert!(open(src).check().expect("check").is_ok());
    // Without a user in the URL, a generic name: the local user name is
    // not sent.
    XrootdSource::new(&server.url(name), fast()).expect("unix");
    assert_eq!(
        *server.behaviour.users.lock().expect("users"),
        ["reader", "rhizoid"]
    );
    *server.behaviour.auth.lock().expect("auth") = Auth::GsiOnly;
    // What is supported, and what to do for ztn and gsi, by the features.
    let supported = match (cfg!(feature = "xrootd-tls"), cfg!(feature = "xrootd-gsi")) {
        (true, true) => "unix, ztn and gsi are",
        (true, false) => "unix and ztn are",
        (false, true) => "unix and gsi are",
        (false, false) => "unix is",
    };
    let ztn = if cfg!(feature = "xrootd-tls") {
        "no bearer token was given for ztn: name it with XrootdOptions::token, or start from \
         XrootdOptions::from_env()"
    } else {
        "ztn (bearer tokens) needs rhizoid-io's `xrootd-tls` feature"
    };
    let gsi = if cfg!(feature = "xrootd-gsi") {
        "no X.509 proxy was given for gsi: name it with XrootdOptions::x509_proxy (or a \
         certificate and key with XrootdOptions::x509_cert_and_key), or start from \
         XrootdOptions::from_env() (make a proxy with voms-proxy-init or grid-proxy-init)"
    } else {
        "gsi (X.509 proxies) needs rhizoid-io's `xrootd-gsi` feature"
    };
    // No proxy given (or the feature missing): said so.
    let e = XrootdSource::new(&url, fast()).expect_err("gsi");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        format!(
            "127.0.0.1:{} requires authentication by gsi; {supported} supported; {gsi}",
            server.port()
        )
    );
    // With it, a proxy named that is not there (named, so that this
    // machine's own proxy is not looked for).
    #[cfg(feature = "xrootd-gsi")]
    {
        let missing = std::env::temp_dir().join("rhizoid-no-such-proxy");
        let e = XrootdSource::new(&url, fast().x509_proxy(&missing)).expect_err("gsi");
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to 127.0.0.1:{}: the proxy {} (XrootdOptions::x509_proxy) does not \
                 exist: make one with voms-proxy-init or grid-proxy-init",
                server.port(),
                missing.display()
            )
        );
    }
    // A token, where none is to be had (and TLS is not built in).
    *server.behaviour.auth.lock().expect("auth") = Auth::Ztn;
    let e = XrootdSource::new(&url, fast().token("")).expect_err("ztn");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        format!(
            "127.0.0.1:{} requires authentication by gsi, ztn; {supported} supported; {ztn}; \
             {gsi}",
            server.port()
        )
    );
    // Kerberos: refused, said why.
    *server.behaviour.auth.lock().expect("auth") = Auth::Krb5;
    let e = XrootdSource::new(&url, fast()).expect_err("krb5");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        format!(
            "127.0.0.1:{} requires authentication by krb5; {supported} supported; krb5 \
             (Kerberos) is not supported: no maintained Kerberos client in pure Rust makes the \
             ticket request XRootD's krb5 sends; ask the server's administrators for another \
             login",
            server.port()
        )
    );
    *server.behaviour.auth.lock().expect("auth") = Auth::None;
    // TLS, without the feature for it: refused, and said so.
    #[cfg(not(feature = "xrootd-tls"))]
    {
        server.behaviour.tls_required.store(true, Ordering::Relaxed);
        let e = XrootdSource::new(&url, fast()).expect_err("tls");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            format!(
                "127.0.0.1:{} requires TLS, which needs rhizoid-io's `xrootd-tls` feature",
                server.port()
            )
        );
        let e = XrootdSource::new(&url.replace("root://", "roots://"), XrootdOptions::new())
            .expect_err("roots");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }
}

/// The requests a server's signing requirements cover, signed, as its
/// own check (`XrdSecProtect::Verify`) finds; and whether the data of
/// writes was signed.
fn signed(server: &Server) -> (std::collections::BTreeSet<u16>, bool) {
    let b = &server.behaviour;
    assert_eq!(
        b.needless_signatures.load(Ordering::Relaxed),
        0,
        "no request is signed that need not be"
    );
    let signed = b.signed.lock().expect("signed");
    let codes = signed.iter().map(|(code, _)| *code).collect();
    // The data of every write signed, or of none.
    let writes: Vec<bool> = signed
        .iter()
        .filter(|(code, _)| *code == 3019)
        .map(|(_, data)| *data)
        .collect();
    assert!(writes.windows(2).all(|w| w[0] == w[1]), "{writes:?}");
    (codes, writes.first().copied().unwrap_or(false))
}

/// After a `unix` login there is no key: requests are signed with their
/// bare hash only where the server forces it (`sec.level ... force`).
#[test]
fn requests_are_signed_without_a_key_only_when_forced() {
    use support::xrootd_server::Signing;
    let name = "uproot_hists.root";
    for force in [false, true] {
        let server = server();
        *server.behaviour.auth.lock().expect("auth") = Auth::Unix;
        *server.behaviour.signing.lock().expect("signing") = Some(Signing {
            level: 4,
            force,
            ..Signing::default()
        });
        let src = XrootdSource::new(&server.url(name), fast()).expect("open");
        let local = File::open(data(name), ReadOptions::new()).expect("local");
        assert_eq!(
            fingerprint(&open(src)),
            fingerprint(&local),
            "force {force}"
        );
        let (codes, _) = signed(&server);
        if force {
            // Opened and read, signed: pedantic (and nothing else asked).
            assert!(codes.contains(&3010) && codes.contains(&3013), "{codes:?}");
            assert!(
                codes
                    .iter()
                    .all(|c| [3003, 3010, 3013, 3016, 3017, 3025].contains(c)),
                "{codes:?}"
            );
        } else {
            assert!(codes.is_empty(), "{codes:?}");
        }
    }

    // A server that requires signatures without saying so: what it
    // answers is the error.
    let server = server();
    *server.behaviour.auth.lock().expect("auth") = Auth::Unix;
    *server.behaviour.signing.lock().expect("signing") = Some(Signing {
        level: 2,
        force: true,
        ..Signing::default()
    });
    server
        .behaviour
        .signing_unannounced
        .store(true, Ordering::Relaxed);
    let connections = server.behaviour.connections.load(Ordering::Relaxed);
    let e = XrootdSource::new(&server.url(name), fast()).expect_err("unsigned");
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    // Not retried: it would be refused again.
    assert_eq!(
        server.behaviour.connections.load(Ordering::Relaxed),
        connections + 1
    );
    assert_eq!(
        e.to_string(),
        "XRootD error 3022: the server refuses the request's signature (kXR_SigVerErr): Request \
         not signed; the server may require signatures it did not announce: tell its \
         administrators, with its sec.level"
    );
}

/// TLS (`roots://`, or a server that requires it) and logins by token.
#[cfg(feature = "xrootd-tls")]
mod tls {
    use std::sync::Arc;

    use rhizoid_io::io::TlsConfig;

    use super::*;

    /// A client configuration that trusts `cert` and nothing else.
    pub(super) fn trusting(cert: rustls::pki_types::CertificateDer<'static>) -> TlsConfig {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).expect("a certificate");
        let provider = Arc::new(rustls_graviola::default_provider());
        TlsConfig::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("versions")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    fn fingerprint(file: &File) -> Vec<String> {
        let mut out: Vec<String> = file.keys().map(|k| k.to_string()).collect();
        out.push(format!("{:?}", file.check().expect("check")));
        out
    }

    #[test]
    fn files_read_over_tls_like_local_ones() {
        let server = server();
        let options = fast().tls(trusting(server.enable_tls()));
        let b = &server.behaviour;
        for name in FIXTURES {
            let local = fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
            let url = server.url(name).replace("root://", "roots://");
            let before = b.tls_sessions.load(Ordering::Relaxed);
            let src = XrootdSource::new(&url, options.clone()).expect("roots");
            assert_eq!(fingerprint(&open(src)), local, "{name}");
            assert!(
                b.tls_sessions.load(Ordering::Relaxed) > before,
                "{name}: no TLS"
            );
        }
        // Many ranges at once, and whole: requests and answers interleave
        // on one session.
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("read");
        let url = server.url(name).replace("root://", "roots://");
        let src = XrootdSource::new(&url, options.clone()).expect("roots");
        let len = u64::try_from(bytes.len()).expect("len");
        let ranges: Vec<Range<FileOffset>> = (0..200)
            .map(|i| {
                let at = (i * 7919) % (len - 300);
                FileOffset::new(at)..FileOffset::new(at + 1 + i % 300)
            })
            .collect();
        let got = src.read_ranges(&ranges).expect("ranges");
        for (r, g) in ranges.iter().zip(&got) {
            let (a, b) = (
                usize::try_from(r.start.get()).expect("a"),
                usize::try_from(r.end.get()).expect("b"),
            );
            assert_eq!(&g[..], &bytes[a..b]);
        }
        let all = src
            .read_at(FileOffset::new(0)..FileOffset::new(len))
            .expect("all");
        assert_eq!(&all[..], &bytes[..]);

        // A plain URL, to a server that offers TLS and asks for none: plain.
        let before = b.tls_sessions.load(Ordering::Relaxed);
        XrootdSource::new(&server.url(name), options).expect("root");
        assert_eq!(b.tls_sessions.load(Ordering::Relaxed), before);
    }

    #[test]
    fn a_server_that_requires_tls_gets_it() {
        let server = server();
        let options = fast().tls(trusting(server.enable_tls()));
        let b = &server.behaviour;
        let url = server.url("uproot_hists.root");
        // Now (kXR_gotoTLS), or to log in (kXR_tlsLogin): then the client
        // connects again, asking for it.
        b.tls_required.store(true, Ordering::Relaxed);
        let src = XrootdSource::new(&url, options.clone()).expect("goto");
        assert!(open(src).check().expect("check").is_ok());
        assert_eq!(b.tls_sessions.load(Ordering::Relaxed), 1);
        b.tls_required.store(false, Ordering::Relaxed);
        b.tls_for_login.store(true, Ordering::Relaxed);
        let src = XrootdSource::new(&url, options).expect("for login");
        assert!(open(src).check().expect("check").is_ok());
        assert_eq!(b.tls_sessions.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn tls_that_cannot_be_trusted_or_had_is_refused() {
        let server = server();
        let url = server
            .url("uproot_hists.root")
            .replace("root://", "roots://");
        // No TLS on the server.
        let e = XrootdSource::new(&url, fast()).expect_err("no tls");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert!(e.to_string().contains("does not offer TLS"), "{e}");
        // A certificate nothing vouches for: of this server, with the
        // operating system's roots; and of another server.
        let _its_own = server.enable_tls();
        let e = XrootdSource::new(&url, fast()).expect_err("unknown issuer");
        assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
        let other = super::server();
        let options = fast().tls(trusting(other.enable_tls()));
        let logins = server.behaviour.logins.load(Ordering::Relaxed);
        let e = XrootdSource::new(&url, options).expect_err("another's certificate");
        assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
        assert!(e.to_string().contains("TLS"), "{e}");
        // Nothing was sent to a server that was not who it should be.
        assert_eq!(server.behaviour.logins.load(Ordering::Relaxed), logins);
    }

    #[test]
    fn logins_by_token_go_over_tls() {
        use support::xrootd_server::TOKEN;
        let server = server();
        let options = fast().tls(trusting(server.enable_tls()));
        let b = &server.behaviour;
        *b.auth.lock().expect("auth") = Auth::Ztn;
        let name = "uproot_hists.root";
        // A plain URL: the token makes the client ask for TLS.
        let src = XrootdSource::new(&server.url(name), options.clone().token(TOKEN)).expect("ztn");
        assert!(open(src).check().expect("check").is_ok());
        assert_eq!(*b.tokens.lock().expect("tokens"), [TOKEN]);
        assert_eq!(b.tls_sessions.load(Ordering::Relaxed), 1);
        // Surrounding space is not the token's.
        let url = server.url(name).replace("root://", "roots://");
        XrootdSource::new(&url, options.clone().token(format!("  {TOKEN}\n"))).expect("ztn");
        assert_eq!(b.tokens.lock().expect("tokens").len(), 2);
        assert_eq!(b.tokens.lock().expect("tokens")[1], TOKEN);

        // A token the server does not take; and none at all.
        let e = XrootdSource::new(&url, options.clone().token("another")).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        let e = XrootdSource::new(&url, options.token("")).expect_err("none");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let supported = if cfg!(feature = "xrootd-gsi") {
            "unix, ztn and gsi are"
        } else {
            "unix and ztn are"
        };
        let gsi = if cfg!(feature = "xrootd-gsi") {
            "no X.509 proxy was given for gsi: name it with XrootdOptions::x509_proxy (or a \
             certificate and key with XrootdOptions::x509_cert_and_key), or start from \
             XrootdOptions::from_env() (make a proxy with voms-proxy-init or grid-proxy-init)"
        } else {
            "gsi (X.509 proxies) needs rhizoid-io's `xrootd-gsi` feature"
        };
        assert_eq!(
            e.to_string(),
            format!(
                "127.0.0.1:{} requires authentication by gsi, ztn; {supported} supported; no \
                 bearer token was given for ztn: name it with XrootdOptions::token, or start \
                 from XrootdOptions::from_env(); {gsi}",
                server.port()
            )
        );
    }

    #[cfg(feature = "async")]
    #[test]
    fn the_async_source_reads_over_tls() {
        use rhizoid_io::io::{AsyncReadAt, AsyncXrootdSource};
        use support::xrootd_server::TOKEN;
        let server = server();
        let options = fast().tls(trusting(server.enable_tls())).token(TOKEN);
        *server.behaviour.auth.lock().expect("auth") = Auth::Ztn;
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("read");
        let url = server.url(name).replace("root://", "roots://");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let src = AsyncXrootdSource::new(&url, options).await.expect("roots");
            let len = src.len().await.expect("len");
            assert_eq!(len, u64::try_from(bytes.len()).expect("len"));
            let ranges = vec![
                FileOffset::new(0)..FileOffset::new(100),
                FileOffset::new(len - 50)..FileOffset::new(len),
            ];
            let got = src.read_ranges(ranges).await.expect("ranges");
            assert_eq!(&got[0][..], &bytes[..100]);
            assert_eq!(&got[1][..], &bytes[bytes.len() - 50..]);
        });
        assert_eq!(*server.behaviour.tokens.lock().expect("tokens"), [TOKEN]);
    }

    /// Authorities given as PEM, as a bundle file and as the grid's
    /// directory (`x509_cert_dir`): the server signed by one is trusted,
    /// another is not.
    #[test]
    fn authorities_are_read_from_pem_files_and_directories() {
        let server = server();
        let (_, pem) = server.enable_tls_pem();
        let other = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])
            .expect("cert")
            .cert
            .pem();
        let dir = std::env::temp_dir().join(format!("rhizoid-xrd-ca-{}", std::process::id()));
        let (good, bad, empty) = (dir.join("good"), dir.join("bad"), dir.join("empty"));
        for d in [&good, &bad, &empty] {
            std::fs::create_dir_all(d).expect("dir");
        }
        // A grid directory: hashed names, with policies and lists beside.
        std::fs::write(good.join("5fca1cb1.0"), &pem).expect("ca");
        std::fs::write(good.join("other.pem"), &other).expect("another ca");
        std::fs::write(good.join("5fca1cb1.signing_policy"), "access_id_CA").expect("policy");
        std::fs::write(good.join("broken.pem"), "-----BEGIN CERTIFICATE-----\n!!\n").expect("junk");
        std::fs::write(bad.join("other.pem"), &other).expect("another ca");
        std::fs::write(empty.join("notes.txt"), &pem).expect("not a certificate file");
        let bundle = dir.join("bundle.pem");
        std::fs::write(&bundle, format!("{other}\n{pem}")).expect("bundle");

        let name = "uproot_trees.root";
        let url = server.url(name).replace("root://", "roots://");
        let local = fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
        for options in [
            fast().tls(TlsConfig::from_pem(pem.as_bytes()).expect("pem")),
            fast().tls(TlsConfig::from_pem_file(&bundle).expect("bundle")),
            fast().x509_cert_dir(&good),
            // `tls` comes before the grid's directory.
            fast()
                .x509_cert_dir(&bad)
                .tls(TlsConfig::from_pem(pem.as_bytes()).expect("pem")),
        ] {
            let src = XrootdSource::new(&url, options).expect("trusted");
            assert_eq!(fingerprint(&open(src)), local);
        }
        for options in [
            fast().tls(TlsConfig::from_pem(other.as_bytes()).expect("pem")),
            fast().x509_cert_dir(&bad),
        ] {
            let err = XrootdSource::new(&url, options).expect_err("not trusted");
            assert_eq!(err.kind(), ErrorKind::InvalidData, "{err}");
        }
        let err = XrootdSource::new(&url, fast().x509_cert_dir(&empty)).expect_err("empty");
        assert_eq!(err.kind(), ErrorKind::InvalidData, "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "no certificate in the directory of trusted authorities {}: install the grid's \
                 (IGTF) there, or name another with XrootdOptions::x509_cert_dir",
                empty.display()
            )
        );
        // A revocation list that cannot be read is an error, not one less.
        std::fs::write(good.join("5fca1cb1.r0"), "-----BEGIN X509 CRL-----\n!!\n").expect("crl");
        let err = XrootdSource::new(&url, fast().x509_cert_dir(&good)).expect_err("crl");
        assert_eq!(err.kind(), ErrorKind::InvalidData, "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "the revocation list {} is not PEM that can be read: update it (fetch-crl), or \
                 remove it",
                good.join("5fca1cb1.r0").display()
            )
        );
        // A list of version 1 (no extensions), which webpki does not read,
        // where GSI does.
        std::fs::copy(data("gsi/checks/crl-none.pem"), good.join("5fca1cb1.r0")).expect("crl");
        let err = XrootdSource::new(&url, fast().x509_cert_dir(&good)).expect_err("v1");
        assert_eq!(err.kind(), ErrorKind::InvalidData, "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "the authorities of {} cannot be used for TLS: provided CRL could not be \
                 parsed: ParseError (a revocation list of version 1, without extensions, is not \
                 read for TLS): update them (fetch-crl), or give TLS its own with \
                 XrootdOptions::tls",
                good.display()
            )
        );

        // Nothing to trust is an error, not a configuration that trusts
        // nothing.
        for err in [
            TlsConfig::from_pem(b"no certificate here").expect_err("no PEM"),
            TlsConfig::from_pem(b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n")
                .expect_err("not base64"),
        ] {
            assert_eq!(err.kind(), ErrorKind::InvalidData, "{err}");
        }
        assert!(TlsConfig::from_pem_file(dir.join("missing.pem")).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A server that asks for TLS and has none hangs up as the handshake
    /// starts: a lost connection, retried as many times as asked, not a
    /// certificate that does not check.
    #[test]
    fn a_tls_handshake_the_server_hangs_up_on_is_retried() {
        let server = Server::start(Vec::new());
        server.behaviour.tls_required.store(true, Ordering::Relaxed);
        let provider = Arc::new(rustls_graviola::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let options = fast().retries(2).tls(TlsConfig::new(config));
        let e = XrootdSource::new(&server.url("f.root"), options).expect_err("no TLS");
        assert!(e.to_string().contains("(after 2 retries)"), "{e}");
        assert_eq!(server.behaviour.connections.load(Ordering::Relaxed), 3);
    }
}

/// Logins by GSI (feature `xrootd-gsi`), against the server side of
/// `support/gsi_server.rs`: an X.509 proxy, the server's certificate
/// checked against a directory of authorities.
#[cfg(feature = "xrootd-gsi")]
mod gsi {
    use std::sync::Arc;

    use rhizoid_io::FileWriter;

    use support::gsi_server::{Delegation, Fault, Pki, ServerCert};
    use support::xrootd_server::Signing;

    use super::*;

    fn gsi_server(pki: &Pki) -> Server {
        let server = server();
        *server.behaviour.auth.lock().expect("auth") = Auth::Gsi;
        *server.behaviour.gsi.lock().expect("gsi") = Some(Arc::clone(&pki.server));
        server
    }

    fn options(pki: &Pki) -> XrootdOptions {
        fast()
            .x509_proxy(&pki.proxy)
            .x509_cert_dir(&pki.authorities)
    }

    #[test]
    fn files_read_after_a_gsi_login() {
        for (name, cert, version, padded, host) in [
            ("cn", ServerCert::CommonName, 10_700, true, "127.0.0.1"),
            ("san", ServerCert::AltName, 10_700, true, "localhost"),
            ("sub", ServerCert::Intermediate, 10_700, true, "127.0.0.1"),
            // Before 10700, random tags are signed as they are.
            ("old", ServerCert::CommonName, 10_400, true, "127.0.0.1"),
            // Secrets without their leading zeros.
            ("nopad", ServerCert::CommonName, 10_700, false, "127.0.0.1"),
        ] {
            let pki = Pki::with(name, cert, false, version, Fault::None, padded);
            let server = gsi_server(&pki);
            let file = "uproot_hists.root";
            let url = format!("root://{host}:{}//{file}", server.port());
            let src = XrootdSource::new(&url, options(&pki)).expect("gsi");
            let local = File::open(data(file), ReadOptions::new()).expect("local");
            assert_eq!(fingerprint(&open(src)), fingerprint(&local), "{name}");
            assert_eq!(
                *server.behaviour.gsi_users.lock().expect("users"),
                [pki.user.as_str()],
                "{name}"
            );
            // The buckets sent: the request, its main buffer, the
            // certificate, its main buffer. The outer ones are in the
            // order `xrdfs` 6.2.1 sends them (see the recorded exchange).
            assert_eq!(
                *pki.server.received.lock().expect("received"),
                [
                    (1000, vec![3000, 3014, 3023, 3019, 3001]),
                    (1000, vec![3006]),
                    (1001, vec![3000, 3001, 3025, 3026, 3005, 3004]),
                    (1001, vec![3007, 3022, 3006]),
                ],
                "{name}"
            );
        }
    }

    /// The error of logging in with `pki`'s credentials to a server that
    /// has them.
    fn refused(pki: &Pki) -> (std::io::Error, String) {
        let server = gsi_server(pki);
        let url = server.url("uproot_hists.root");
        let e = XrootdSource::new(&url, options(pki)).expect_err("refused");
        assert!(
            server.behaviour.gsi_users.lock().expect("users").is_empty(),
            "logged in"
        );
        (e, format!("GSI login to 127.0.0.1:{}", server.port()))
    }

    #[test]
    fn servers_that_cannot_be_trusted_are_refused() {
        let pki = Pki::new("untrusted", ServerCert::Untrusted, false);
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the signature of C=CH, O=rhizoid tests, CN=xrootd/127.0.0.1 does not \
                 check with the key of C=CH, O=rhizoid tests, CN=rhizoid test CA in {}",
                pki.authorities.display()
            )
        );

        let pki = Pki::new("other-host", ServerCert::OtherHost, false);
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the server's certificate (C=CH, O=rhizoid tests, \
                 CN=xrootd/eos.example.org) is not for 127.0.0.1: it names eos.example.org; \
                 open the file by a name the certificate holds"
            )
        );

        let pki = Pki::new("expired", ServerCert::Expired, false);
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the server's certificate (C=CH, O=rhizoid tests, CN=xrootd/127.0.0.1) \
                 expired on 2020-01-01T00:00:00Z: check this computer's clock, or tell the \
                 server's administrators"
            )
        );

        // A server that signs with a key that is not its certificate's.
        let pki = Pki::with(
            "wrong-key",
            ServerCert::CommonName,
            false,
            10_700,
            Fault::WrongKey,
            true,
        );
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(
            e.to_string(),
            format!("{at}: the server's Diffie-Hellman value is not signed by the server's key")
        );

        // A "tag" of the server's choosing is not signed.
        let pki = Pki::with(
            "long-tag",
            ServerCert::CommonName,
            false,
            10_700,
            Fault::LongTag,
            true,
        );
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
        assert_eq!(
            e.to_string(),
            format!("{at}: the server's random tag is not 8 characters of [a-zA-Z0-9./]")
        );

        // An authority's directory that is not there.
        let pki = Pki::new("no-dir", ServerCert::CommonName, false);
        std::fs::remove_dir_all(&pki.authorities).expect("remove");
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the directory of trusted authorities {} (XrootdOptions::x509_cert_dir) \
                 does not exist: name one that is there",
                pki.authorities.display()
            )
        );
    }

    #[test]
    fn proxies_that_cannot_be_used_are_refused() {
        let pki = Pki::new("proxy-expired", ServerCert::CommonName, true);
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the proxy {}: its certificate (C=CH, O=rhizoid tests, CN=Test User, \
                 CN=1234567890) expired on 2020-01-01T00:00:00Z: renew it with voms-proxy-init \
                 or grid-proxy-init",
                pki.proxy.display()
            )
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let pki = Pki::new("proxy-open", ServerCert::CommonName, false);
            std::fs::set_permissions(&pki.proxy, std::fs::Permissions::from_mode(0o644))
                .expect("chmod");
            let (e, at) = refused(&pki);
            assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
            assert_eq!(
                e.to_string(),
                format!(
                    "{at}: the proxy {} can be read by others: it is not used (chmod 600 it)",
                    pki.proxy.display()
                )
            );
        }

        // A file with the user's certificate only.
        let pki = Pki::new("proxy-alone", ServerCert::CommonName, false);
        let text = std::fs::read_to_string(&pki.proxy).expect("read");
        let end = text.rfind("-----BEGIN CERTIFICATE-----").expect("user's");
        support::gsi_server::write_private(&pki.proxy, &text.as_bytes()[..end]);
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the proxy {}: the file holds the proxy without the user's certificate, \
                 which issued it: make a new proxy with voms-proxy-init or grid-proxy-init",
                pki.proxy.display()
            )
        );

        // A proxy named and not there.
        let pki = Pki::new("proxy-missing", ServerCert::CommonName, false);
        std::fs::remove_file(&pki.proxy).expect("remove");
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the proxy {} (XrootdOptions::x509_proxy) does not exist: make one with \
                 voms-proxy-init or grid-proxy-init",
                pki.proxy.display()
            )
        );
    }

    /// Through `File::open_url`, the kinds stay: a proxy that is not
    /// there, a server that is not trusted.
    #[test]
    fn open_url_keeps_the_kinds_of_gsi_errors() {
        let pki = Pki::new("open-url", ServerCert::Untrusted, false);
        let server = gsi_server(&pki);
        let url = server.url("uproot_hists.root");
        let open = |options: XrootdOptions| {
            ReadOptions::new()
                .xrootd(options)
                .open_url(&url)
                .expect_err("refused")
                .kind()
        };
        assert_eq!(open(options(&pki)), rhizoid_io::ErrorKind::PermissionDenied);
        let missing = pki.dir.join("no-such-proxy");
        assert_eq!(
            open(options(&pki).x509_proxy(missing)),
            rhizoid_io::ErrorKind::NotFound
        );
    }

    /// A server that answers as dCache's xrootd door: a 512-bit
    /// Diffie-Hellman group, taken over TLS only; the digests `sha1:md5`,
    /// and the client names `sha1` (the mock checks it); a chain it refuses
    /// said with its own code, `kGSErrError`, a refusal all the same, as
    /// XRootD's `kXR_AuthFailed` is. None is retried.
    #[test]
    fn logins_to_dcache_s_gsi() {
        let pki = Pki::new("like-dcache", ServerCert::CommonName, false);
        pki.server.like_dcache.store(true, Ordering::Relaxed);
        let server = gsi_server(&pki);
        let url = server.url("uproot_hists.root");
        let e = XrootdSource::new(&url, options(&pki)).expect_err("512 bits in the clear");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to 127.0.0.1:{}: the server's Diffie-Hellman group has a 512-bit \
                 prime; 2048 to 8192 bits are accepted, or from 512 over TLS, which then \
                 protects the login: open the file with roots://",
                server.port()
            )
        );
        // Refused once its offer was read, not retried.
        assert_eq!(pki.server.received.lock().expect("received").len(), 2);
        assert!(server.behaviour.gsi_users.lock().expect("users").is_empty());

        #[cfg(feature = "xrootd-tls")]
        {
            let options = options(&pki).tls(tls::trusting(server.enable_tls()));
            let url = url.replace("root://", "roots://");
            let src = XrootdSource::new(&url, options.clone()).expect("a gsi login over TLS");
            assert!(src.len().expect("len") > 0);
            assert_eq!(
                *server.behaviour.gsi_users.lock().expect("users"),
                [pki.user.as_str()]
            );

            // dCache's GSI code, XRootD's kXR_AuthFailed, kXR_NotAuthorized
            // (dCache's for a user it does not map): refusals; another
            // error keeps its kind (kXR_Unsupported).
            pki.server.refuse_client.store(true, Ordering::Relaxed);
            let says = |source: &str, code: i32| {
                format!(
                    "GSI login to 127.0.0.1:{}: the server refused it ({source} error {code}: no \
                     ca identity is recognized.); check that the proxy or certificate is valid \
                     (voms-proxy-info), and that the server trusts its authority and knows its \
                     subject",
                    server.port()
                )
            };
            for (code, kind, message) in [
                (10_026, ErrorKind::PermissionDenied, says("GSI", 10_026)),
                (3030, ErrorKind::PermissionDenied, says("XRootD", 3030)),
                (3010, ErrorKind::PermissionDenied, says("XRootD", 3010)),
                (
                    3013,
                    ErrorKind::Unsupported,
                    "XRootD error 3013: no ca identity is recognized.".to_owned(),
                ),
            ] {
                pki.server.refusal.store(code, Ordering::Relaxed);
                let messages = pki.server.received.lock().expect("received").len();
                let e = XrootdSource::new(&url, options.clone()).expect_err("refused");
                assert_eq!((e.kind(), e.to_string()), (kind, message), "{code}");
                // One login, not retried: the first message and its main
                // buffer, and the second, refused.
                assert_eq!(
                    pki.server.received.lock().expect("received").len(),
                    messages + 3,
                    "retried"
                );
            }
        }
    }

    /// Writes `fill`'s file through a sink at `url`.
    fn write(url: &str, options: XrootdOptions) {
        let sink = rhizoid_io::io::XrootdSink::new(url, options).expect("open for writing");
        let file = FileWriter::create_in(sink, "new.root", WriteOptions::new()).expect("writer");
        file.put("note", &rhizoid_io::objects::Named::new("note", "signed"))
            .expect("put");
        file.finish().expect("finish");
    }

    /// After a GSI login, requests are signed with the session key as the
    /// server's level (and overrides) asks: each level's requests, the
    /// data of writes only when asked (`kXR_secOData`).
    #[test]
    fn requests_are_signed_as_the_server_requires() {
        /// Level, data, overrides, writing; what is signed, with data.
        type Case = (u8, bool, Vec<(u8, u8)>, bool, &'static [u16], bool);
        /// One of the server's fault counters.
        type Fault = fn(&support::xrootd_server::Behaviour) -> &std::sync::atomic::AtomicUsize;
        let pki = Pki::new("signed", ServerCert::CommonName, false);
        let cases: [Case; 7] = [
            // A read-only open is "likely": not signed at level 1.
            (1, false, vec![], false, &[], false),
            (2, false, vec![], false, &[3010], false),
            (1, false, vec![], true, &[3010], false),
            (3, false, vec![], true, &[3003, 3010, 3019], false),
            (3, true, vec![], true, &[3003, 3010, 3019], true),
            (4, false, vec![], true, &[3003, 3010, 3016, 3019], false),
            // Writes needed, opens ignored; an index past the table is
            // ignored, a level past "needed" is "needed".
            (
                1,
                false,
                vec![(10, 0), (19, 7), (40, 2)],
                true,
                &[3019],
                false,
            ),
        ];
        for (level, data_too, overrides, writing, expected, with_data) in cases {
            let server = gsi_server(&pki);
            *server.behaviour.signing.lock().expect("signing") = Some(Signing {
                level,
                data: data_too,
                overrides: overrides.clone(),
                ..Signing::default()
            });
            let case = format!("level {level}, data {data_too}, {overrides:?}, {writing}");
            if writing {
                write(&server.url("out/signed.root"), options(&pki));
            } else {
                let name = "uproot_hists.root";
                let src = XrootdSource::new(&server.url(name), options(&pki)).expect(&case);
                let local = File::open(data(name), ReadOptions::new()).expect("local");
                assert_eq!(fingerprint(&open(src)), fingerprint(&local), "{case}");
            }
            let (codes, data_signed) = signed(&server);
            assert_eq!(codes.into_iter().collect::<Vec<_>>(), expected, "{case}");
            assert_eq!(data_signed, with_data, "{case}");
        }

        // Pedantic: reads too, and a login with a certificate and key.
        let server = gsi_server(&pki);
        *server.behaviour.signing.lock().expect("signing") = Some(Signing {
            level: 4,
            ..Signing::default()
        });
        let name = "uproot_trees.root";
        let cert_and_key = fast()
            .x509_cert_and_key(&pki.user_cert, &pki.user_key)
            .x509_cert_dir(&pki.authorities);
        let src = XrootdSource::new(&server.url(name), cert_and_key).expect("pedantic");
        let local = File::open(data(name), ReadOptions::new()).expect("local");
        assert_eq!(fingerprint(&open(src)), fingerprint(&local));
        let (codes, _) = signed(&server);
        assert!(codes.contains(&3010) && codes.contains(&3013), "{codes:?}");

        // Pedantic, through waits, asynchronous answers, a lost
        // connection (a new login, a new sequence) and a redirect.
        let faults: [(&str, Fault); 4] = [
            ("wait", |b| &b.wait_next),
            ("waitresp", |b| &b.waitresp_next),
            ("drop", |b| &b.drop_next),
            ("redirect", |b| &b.redirect_read_next),
        ];
        for (fault, counter) in faults {
            let server = gsi_server(&pki);
            *server.behaviour.signing.lock().expect("signing") = Some(Signing {
                level: 4,
                ..Signing::default()
            });
            let name = "uproot_hists.root";
            let src = XrootdSource::new(&server.url(name), options(&pki)).expect(fault);
            counter(&server.behaviour).store(2, Ordering::Relaxed);
            let local = File::open(data(name), ReadOptions::new()).expect("local");
            assert_eq!(fingerprint(&open(src)), fingerprint(&local), "{fault}");
            assert_eq!(
                counter(&server.behaviour).load(Ordering::Relaxed),
                0,
                "{fault}"
            );
            let (codes, _) = signed(&server);
            assert!(
                codes.contains(&3013) || codes.contains(&3025),
                "{fault}: {codes:?}"
            );
        }
    }

    /// A user's certificate and key log in as they are, with servers from
    /// GSI version 10600: one certificate sent, `kOptsCreatePxy` not set.
    #[test]
    fn a_certificate_and_key_log_in_without_a_proxy() {
        let pki = Pki::new("cert-key", ServerCert::CommonName, false);
        let server = gsi_server(&pki);
        let options = || {
            fast()
                .x509_cert_and_key(&pki.user_cert, &pki.user_key)
                .x509_cert_dir(&pki.authorities)
        };
        let name = "uproot_hists.root";
        let src = XrootdSource::new(&server.url(name), options()).expect("cert and key");
        let local = File::open(data(name), ReadOptions::new()).expect("local");
        assert_eq!(fingerprint(&open(src)), fingerprint(&local));
        assert_eq!(
            *server.behaviour.gsi_users.lock().expect("users"),
            [pki.user.as_str()]
        );
        assert_eq!(*pki.server.options.lock().expect("options"), [0]);

        // A server before 10600 takes proxies only.
        let old = Pki::with(
            "cert-key-old",
            ServerCert::CommonName,
            false,
            10_400,
            Fault::None,
            true,
        );
        let server = gsi_server(&old);
        let e = XrootdSource::new(
            &server.url(name),
            fast()
                .x509_cert_and_key(&old.user_cert, &old.user_key)
                .x509_cert_dir(&old.authorities),
        )
        .expect_err("old server");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to 127.0.0.1:{}: the server runs GSI version 10400, which takes \
                 proxies only (a certificate and key from 10600): log in with a proxy \
                 (XrootdOptions::x509_proxy)",
                server.port()
            )
        );

        // A proxy given as the certificate: refused, said what to give.
        let server = gsi_server(&pki);
        let e = XrootdSource::new(
            &server.url(name),
            fast()
                .x509_cert_and_key(&pki.proxy, &pki.user_key)
                .x509_cert_dir(&pki.authorities),
        )
        .expect_err("a proxy as the certificate");
        assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to 127.0.0.1:{}: the certificate {} and key {}: the key's certificate \
                 (C=CH, O=rhizoid tests, CN=Test User, CN=1234567890) is not a user's: a proxy \
                 is given with XrootdOptions::x509_proxy",
                server.port(),
                pki.proxy.display(),
                pki.user_key.display()
            )
        );
    }

    /// Delegation: only when allowed, then a proxy of the proxy, for the
    /// server's key, signed and checked; a server that asks when it is not
    /// allowed is refused, and told how to allow it.
    #[test]
    fn proxies_are_delegated_only_when_allowed() {
        let pki = Pki::new("delegate", ServerCert::CommonName, false);
        *pki.server.delegation.lock().expect("delegation") = Delegation::Request;
        let name = "uproot_hists.root";
        let local = File::open(data(name), ReadOptions::new()).expect("local");

        // Not allowed: not offered, so not asked.
        let server = gsi_server(&pki);
        let src = XrootdSource::new(&server.url(name), options(&pki)).expect("login");
        assert_eq!(fingerprint(&open(src)), fingerprint(&local));
        assert!(pki.server.delegated.lock().expect("delegated").is_empty());

        // Allowed: asked for (kOptsDlgPxy, kOptsSigReq), delegated; then
        // requests are signed with the same session key.
        let server = gsi_server(&pki);
        *server.behaviour.signing.lock().expect("signing") = Some(Signing {
            level: 4,
            ..Signing::default()
        });
        pki.server.received.lock().expect("received").clear();
        let src = XrootdSource::new(&server.url(name), options(&pki).delegate_proxy(true))
            .expect("delegated");
        assert_eq!(fingerprint(&open(src)), fingerprint(&local));
        assert_eq!(
            *pki.server.options.lock().expect("options"),
            [128, 128 | 1 | 4]
        );
        let delegated = pki.server.delegated.lock().expect("delegated").clone();
        assert_eq!(delegated.len(), 1, "one proxy delegated");
        let pem = &delegated[0];
        let cert = x509_cert::Certificate::load_pem_chain(pem.as_bytes()).expect("PEM");
        assert_eq!(
            cert[0].tbs_certificate().subject().to_string(),
            "CN=1610329101,CN=1234567890,CN=Test User,O=rhizoid tests,C=CH"
        );
        // The last two messages: kXGC_sigpxy and its main buffer (the
        // signed tag, the new proxy; no user named in the URL).
        let received = pki.server.received.lock().expect("received").clone();
        assert_eq!(
            received[received.len() - 2..],
            [(1002, vec![3001]), (1002, vec![3007, 3022])]
        );
        assert!(!signed(&server).0.is_empty(), "signed after delegating");

        // A certificate and key: not delegated, so neither asked for nor
        // offered; and refused when a server asks all the same.
        pki.server.delegated.lock().expect("delegated").clear();
        pki.server.options.lock().expect("options").clear();
        let server = gsi_server(&pki);
        let cert_and_key = || {
            fast()
                .x509_cert_and_key(&pki.user_cert, &pki.user_key)
                .x509_cert_dir(&pki.authorities)
                .delegate_proxy(true)
        };
        XrootdSource::new(&server.url(name), cert_and_key()).expect("cert and key");
        assert!(pki.server.delegated.lock().expect("delegated").is_empty());
        assert_eq!(*pki.server.options.lock().expect("options"), [0]);
        *pki.server.delegation.lock().expect("delegation") = Delegation::Always;
        let server = gsi_server(&pki);
        let e = XrootdSource::new(&server.url(name), cert_and_key()).expect_err("cert and key");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to 127.0.0.1:{}: the server asks for a delegated proxy \
                 (kXGS_pxyreq), and the login is by a certificate and key, which are not \
                 delegated: log in with a proxy (XrootdOptions::x509_proxy) to delegate it",
                server.port()
            )
        );

        // A server that asks all the same, not allowed: refused.
        *pki.server.delegation.lock().expect("delegation") = Delegation::Always;
        let (e, at) = refused(&pki);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{at}: the server asks for a delegated proxy (kXGS_pxyreq), which is given only \
                 when allowed: allow it with XrootdOptions::delegate_proxy(true) if the server \
                 is to act as you"
            )
        );
    }

    #[test]
    fn server_certificates_are_checked_up_to_a_root() {
        let server = "C=CH, O=rhizoid tests, CN=xrootd/127.0.0.1";
        let sub = "C=CH, O=rhizoid tests, CN=rhizoid test sub CA";
        let root = "C=CH, O=rhizoid tests, CN=rhizoid test CA";
        for (name, cert, expected) in [
            (
                "san-other",
                ServerCert::AltNameOtherHost,
                format!(
                    "the server's certificate ({server}) is not for 127.0.0.1: it names \
                     eos.example.org; open the file by a name the certificate holds"
                ),
            ),
            (
                "authority",
                ServerCert::Authority,
                format!("the server's certificate ({server}) is an authority's, not a host's"),
            ),
            (
                "not-ca",
                ServerCert::IssuerNotCa,
                format!("{sub} in {{dir}} is not a certificate authority"),
            ),
            (
                "no-cert-sign",
                ServerCert::IssuerNoCertSign,
                format!("{sub} in {{dir}} may not sign certificates (its key usage)"),
            ),
            (
                "path-len",
                ServerCert::PathTooLong,
                format!(
                    "{root} in {{dir}} allows fewer authorities below it than the chain of \
                     {server} has"
                ),
            ),
            (
                "revoked",
                ServerCert::Revoked,
                format!(
                    "the certificate of {server} is revoked (the revocation list \
                     {{list}}): it is not trusted"
                ),
            ),
        ] {
            let pki = Pki::new(name, cert, false);
            let (e, at) = refused(&pki);
            assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{name}: {e}");
            let expected = expected
                .replace("{dir}", &pki.authorities.display().to_string())
                .replace(
                    "{list}",
                    &pki.authorities.join("601068e3.r0").display().to_string(),
                );
            assert_eq!(e.to_string(), format!("{at}: {expected}"), "{name}");
        }
    }
}

#[test]
fn missing_files_and_directories_are_refused() {
    let server = server();
    let gone = server.behaviour.disconnects.load(Ordering::Relaxed);
    let e = XrootdSource::new(&server.url("missing.root"), fast()).expect_err("404");
    assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
    let e = XrootdSource::new(&server.url("dir"), fast()).expect_err("dir");
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    // Both refused connections are closed.
    assert!(
        passes(&server.behaviour.disconnects, gone + 1),
        "a refused connection stays"
    );
    let e =
        XrootdSource::new("http://example.org/f.root", XrootdOptions::new()).expect_err("scheme");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    // Nobody listening: retried, then reported.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        l.local_addr().expect("addr").port()
    };
    let e = XrootdSource::new(
        &format!("root://127.0.0.1:{port}//f.root"),
        fast().retries(1),
    )
    .expect_err("refused");
    assert!(e.to_string().contains("after 1 retries"), "{e}");
}

#[test]
fn waits_and_asynchronous_answers_are_honoured() {
    let server = server();
    let name = "uproot_trees.root";
    let src = XrootdSource::new(&server.url(name), fast()).expect("open");
    let b = &server.behaviour;
    let rs: Vec<Range<FileOffset>> = ranges(20_000, 50).into_iter().map(at).collect();
    let want = src.read_ranges(&rs).expect("read");
    b.wait_next.store(3, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("after waits"), want);
    b.waitresp_next.store(2, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("asynchronous"), want);
    assert_eq!(b.connections.load(Ordering::Relaxed), 1, "no reconnection");
    // The stat comes from kXR_stat when the open does not give it.
    b.no_stat_in_open.store(true, Ordering::Relaxed);
    let src = XrootdSource::new(&server.url(name), fast()).expect("open");
    assert_eq!(
        src.len().expect("len"),
        std::fs::metadata(data(name)).expect("meta").len()
    );
    assert_eq!(b.stats.load(Ordering::Relaxed), 1);
}

#[test]
fn transient_faults_are_retried() {
    let server = server();
    let name = "uproot_hists.root";
    let local = fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
    let b = &server.behaviour;
    let src = XrootdSource::new(&server.url(name), fast()).expect("open");
    let rs: Vec<Range<FileOffset>> = ranges(4000, 20).into_iter().map(at).collect();
    let want = src.read_ranges(&rs).expect("read");

    b.overloaded_next.store(2, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("overloaded, retried"), want);
    b.drop_next.store(1, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("dropped, retried"), want);
    b.short_next.store(1, Ordering::Relaxed);
    let short = src.read_at(at(0..100)).expect("short, retried");
    assert_eq!(short, std::fs::read(data(name)).expect("fixture")[..100]);
    b.redirect_read_next.store(1, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("redirected"), want);
    // Each took a new connection.
    assert_eq!(b.connections.load(Ordering::Relaxed), 6);
    assert_eq!(fingerprint(&open(src)), local);

    // A stall: the request times out, and is retried.
    let src = XrootdSource::new(
        &server.url(name),
        fast().timeout(Duration::from_millis(300)),
    )
    .expect("open");
    let before = b.connections.load(Ordering::Relaxed);
    b.stall_next.store(1, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("stalled, retried"), want);
    assert_eq!(b.connections.load(Ordering::Relaxed), before + 1);
    // Every attempt stalls: an error naming the retries.
    b.stall_next.store(10, Ordering::Relaxed);
    let src = XrootdSource::new(
        &server.url(name),
        fast().timeout(Duration::from_millis(100)).retries(2),
    )
    .expect("open");
    let e = src.read_ranges(&rs).expect_err("gives up");
    assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
    assert!(e.to_string().contains("after 2 retries"), "{e}");
    b.stall_next.store(0, Ordering::Relaxed);

    // The file changes between connections: refused, not mixed.
    let src = XrootdSource::new(&server.url(name), fast()).expect("open");
    b.size_skew.store(10, Ordering::Relaxed);
    b.drop_next.store(1, Ordering::Relaxed);
    let e = src.read_ranges(&rs).expect_err("changed");
    assert!(e.to_string().contains("changed"), "{e}");
}

/// What reads ranges of an open file, by either source.
type Reader = Box<dyn Fn(&[Range<u64>]) -> std::io::Result<Vec<bytes::Bytes>> + Sync>;

/// Opens a URL with the source under test.
type Open = fn(&str, XrootdOptions) -> Reader;

fn blocking(url: &str, options: XrootdOptions) -> Reader {
    let src = XrootdSource::new(url, options).expect("open");
    Box::new(move |rs| src.read_ranges(&rs.iter().cloned().map(at).collect::<Vec<_>>()))
}

/// The file the tests below read, a range the server refuses when asked
/// to, and one it does not.
const NAME: &str = "uproot_hists.root";
const REFUSED: Range<u64> = 1000..1010;
const HEALTHY: Range<u64> = 0..10;

/// Waits until `n` of the server's connections are open.
fn left_open(server: &Server, n: u64) -> bool {
    let b = &server.behaviour;
    (0..200).any(|_| {
        let ended = b.disconnects.load(Ordering::Relaxed);
        let open = b.connections.load(Ordering::Relaxed) - ended == n;
        if !open {
            std::thread::sleep(Duration::from_millis(10));
        }
        open
    })
}

/// Eight threads read, their answers held by the server while it refuses
/// other reads twelve times (each error, or `None`, a redirect): they all
/// get their bytes, though losing their connection twice would fail them.
/// Each refusal makes one new connection, and the old ones close.
fn healthy_reads_go_on(open: Open) {
    let server = server();
    let b = &server.behaviour;
    let bytes = std::fs::read(data(NAME)).expect("fixture");
    // A refused read is refused twice.
    let read = &open(&server.url(NAME), fast().retries(1).max_redirects(1));
    for error in [Some(3004), Some(3007), Some(3012), Some(3024), None] {
        let before = b.connections.load(Ordering::Relaxed);
        let held = b.held_reads.load(Ordering::Relaxed);
        *b.refuse.lock().expect("refuse") = Some(Refuse {
            at: REFUSED.start,
            error,
            left: 12,
        });
        std::thread::scope(|s| {
            for t in 0..8 {
                let bytes = &bytes;
                s.spawn(move || {
                    for i in 0..5 {
                        let at = t * 10 + i;
                        let got = read(std::slice::from_ref(&(at..at + 10)))
                            .expect("beside a refused read");
                        let at = usize::try_from(at).expect("offset");
                        assert_eq!(got[0], bytes[at..at + 10]);
                    }
                });
            }
            assert!(passes(&b.held_reads, held + 7), "eight reads in flight");
            for _ in 0..6 {
                let e = read(&[REFUSED]).expect_err("refused").to_string();
                let why = error.map_or("more than 1 redirects".to_owned(), |code| {
                    format!("XRootD error {code}: refused (after 1 retries)")
                });
                assert!(e.contains(&why), "{e}");
            }
        });
        *b.refuse.lock().expect("refuse") = None;
        read(&[HEALTHY]).expect("after");
        let made = b.connections.load(Ordering::Relaxed) - before;
        assert_eq!(made, 12, "{error:?}");
        assert!(left_open(&server, 1), "{error:?}: old connections stay");
    }
}

/// A manager gives a server that cannot read a range, then one that can:
/// each retry goes back to the manager, and so does the next read after
/// one that failed.
fn a_bad_replica_is_left_for_another(open: Open) {
    let bytes = std::fs::read(data(NAME)).expect("fixture");
    let want = &bytes[1000..1010];
    for code in [3004, 3007, 3012, 3024] {
        let (manager, bad, good) = (Server::start(Vec::new()), server(), server());
        *bad.behaviour.refuse.lock().expect("refuse") = Some(Refuse {
            at: REFUSED.start,
            error: Some(code),
            left: 0,
        });
        let made = |s: &Server| s.behaviour.connections.load(Ordering::Relaxed);
        let opened = |bads: usize, then: &Server, retries| {
            let mut ports = vec![bad.port(); bads];
            ports.push(then.port());
            *manager.behaviour.replicas.lock().expect("replicas") = ports;
            open(&manager.url(NAME), fast().retries(retries))
        };
        let read = opened(1, &good, 3);
        assert_eq!(read(&[REFUSED]).expect("the second")[0], want);
        assert_eq!((made(&manager), made(&bad), made(&good)), (2, 1, 1));
        let read = opened(2, &good, 3);
        assert_eq!(read(&[REFUSED]).expect("the third")[0], want);
        assert_eq!((made(&manager), made(&bad), made(&good)), (5, 3, 2));
        let read = opened(1, &good, 0);
        read(&[REFUSED]).expect_err("no retry");
        assert_eq!(read(&[REFUSED]).expect("a later read")[0], want);
        assert!(left_open(&bad, 0), "bad ones stay open");

        let before = made(&bad);
        let read = opened(0, &bad, 3);
        let e = read(&[REFUSED]).expect_err("bad only").to_string();
        let why = format!("XRootD error {code}: refused (after 3 retries) for root://");
        assert!(e.starts_with(&why), "{e}");
        assert_eq!(made(&bad), before + 4);
        // The source lives on, with none.
        assert!(left_open(&bad, 0), "one that failed stays open");
        drop(read);
    }
}

/// Reads side by side on a server that opens files and answers no read
/// make each its own tries, and no more: they wait for the same answers
/// at the same time.
fn a_silent_server_costs_each_read_its_tries(open: Open) {
    let server = server();
    let stall = &server.behaviour.stall_next;
    stall.store(1000, Ordering::Relaxed);
    let options = fast().timeout(Duration::from_millis(500)).retries(3);
    let read = &open(&server.url(NAME), options);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(move || {
                let e = read(&[HEALTHY]).expect_err("silent");
                assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
                assert!(e.to_string().contains("after 3 retries"), "{e}");
            });
        }
    });
    let sent = 1000 - stall.load(Ordering::Relaxed);
    assert!(
        (8..=32).contains(&sent),
        "{sent} requests, 8 reads of 4 tries"
    );
}

/// Of three requests sent together, the one refused is alone sent again;
/// when none is answered, their timeouts are one.
fn requests_sent_together(open: Open) {
    let server = Server::start(vec![("big".to_owned(), vec![7; 8 << 20])]);
    // Each takes a request.
    let len = 5 << 19;
    let rs = [0, len, 2 * len].map(|start| start..start + len);
    let b = &server.behaviour;
    let read = open(&server.url("big"), fast().retries(1));
    b.overloaded_next.store(1, Ordering::Relaxed);
    let got = read(&rs).expect("read");
    assert!(got.iter().all(|g| g.len() == 5 << 19));
    assert_eq!(b.reads.load(Ordering::Relaxed), 3, "answered once each");
    assert_eq!(b.connections.load(Ordering::Relaxed), 2);

    let options = fast().retries(0).timeout(Duration::from_secs(2));
    let read = open(&server.url("big"), options);
    b.stall_next.store(3, Ordering::Relaxed);
    let start = std::time::Instant::now();
    let e = read(&rs).expect_err("silent");
    assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
    let took = start.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}, not one timeout");
}

#[test]
fn healthy_reads_go_on_beside_failing_ones() {
    healthy_reads_go_on(blocking);
}

#[test]
fn bad_replicas_are_left_for_others() {
    a_bad_replica_is_left_for_another(blocking);
}

#[test]
fn a_silent_server_is_bounded() {
    a_silent_server_costs_each_read_its_tries(blocking);
}

#[test]
fn requests_sent_together_fail_alone_or_time_out_once() {
    requests_sent_together(blocking);
}

/// Waits until `counter` passes `above`, for at most two seconds.
fn passes(counter: &std::sync::atomic::AtomicU64, above: u64) -> bool {
    for _ in 0..200 {
        if counter.load(Ordering::Relaxed) > above {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// What the options bound: waits and redirects past them are errors, each
/// redirect reading on a new connection; the time the server asks for
/// with `kXR_waitresp` adds to the timeout.
#[test]
fn waits_and_redirects_are_bounded() {
    let server = server();
    let url = server.url("uproot_hists.root");
    let b = &server.behaviour;
    let src = XrootdSource::new(&url, fast().retries(0).max_redirects(2)).expect("open");
    assert_eq!(src.url(), url);
    let want = src.read_at(at(0..100)).expect("read");
    // Ten waits are honoured, not eleven.
    b.wait_next.store(10, Ordering::Relaxed);
    assert_eq!(src.read_at(at(0..100)).expect("ten waits"), want);
    b.wait_next.store(11, Ordering::Relaxed);
    assert!(src.read_at(at(0..100)).is_err(), "eleven waits");
    b.wait_next.store(0, Ordering::Relaxed);
    assert_eq!(src.read_at(at(0..100)).expect("again"), want);
    // Two redirects, each to a new connection; not three.
    let before = b.connections.load(Ordering::Relaxed);
    b.redirect_read_next.store(2, Ordering::Relaxed);
    assert_eq!(src.read_at(at(0..100)).expect("two redirects"), want);
    assert_eq!(b.connections.load(Ordering::Relaxed), before + 2);
    b.redirect_read_next.store(3, Ordering::Relaxed);
    let e = src.read_at(at(0..100)).expect_err("three redirects");
    assert!(e.to_string().contains("more than 2 redirects"), "{e}");
    b.redirect_read_next.store(0, Ordering::Relaxed);
    // An answer announced for one second comes after 600 ms, past the
    // 300 ms timeout: still in time.
    let src = XrootdSource::new(&url, fast().retries(0).timeout(Duration::from_millis(300)))
        .expect("open");
    b.waitresp_delay_ms.store(600, Ordering::Relaxed);
    b.waitresp_next.store(1, Ordering::Relaxed);
    assert_eq!(src.read_at(at(0..100)).expect("late answer"), want);
    b.waitresp_delay_ms.store(0, Ordering::Relaxed);
}

/// A short vector read is retried; data that cannot be trusted is not;
/// connections refused while opening are retried; a dropped source ends
/// its connection, with which the server closes its file, and sends
/// nothing; a refused connection is closed too.
#[test]
fn faults_are_retried_or_not_and_sources_close() {
    let server = server();
    let url = server.url("uproot_hists.root");
    let b = &server.behaviour;
    let src = XrootdSource::new(&url, fast()).expect("open");
    let rs: Vec<Range<FileOffset>> = ranges(4000, 20).into_iter().map(at).collect();
    let want = src.read_ranges(&rs).expect("read");
    b.short_readv_next.store(1, Ordering::Relaxed);
    assert_eq!(src.read_ranges(&rs).expect("short, retried"), want);
    b.bad_attn_next.store(1, Ordering::Relaxed);
    let e = src.read_ranges(&rs).expect_err("untrusted");
    assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
    // A connection the server closed while idle is seen as gone: the next
    // read opens a new one, with no retry needed.
    let once = XrootdSource::new(&url, fast().retries(0)).expect("open");
    let gone = b.disconnects.load(Ordering::Relaxed);
    b.hangup_after_next.store(1, Ordering::Relaxed);
    assert_eq!(once.read_ranges(&rs).expect("answered, then closed"), want);
    assert!(passes(&b.disconnects, gone), "still open");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(once.read_ranges(&rs).expect("on a new connection"), want);

    b.hangup_next.store(2, Ordering::Relaxed);
    let src = XrootdSource::new(&url, fast().retries(2)).expect("after two hang-ups");
    assert_eq!(src.read_ranges(&rs).expect("read"), want);
    b.hangup_next.store(1, Ordering::Relaxed);
    assert!(XrootdSource::new(&url, fast().retries(0)).is_err());

    let (closes, gone) = (
        b.closes.load(Ordering::Relaxed),
        b.disconnects.load(Ordering::Relaxed),
    );
    drop(src);
    assert!(passes(&b.disconnects, gone), "the connection stays");
    assert_eq!(b.closes.load(Ordering::Relaxed), closes, "a kXR_close sent");
    // A connection refused after the handshake is closed too.
    b.tls_required.store(true, Ordering::Relaxed);
    let gone = b.disconnects.load(Ordering::Relaxed);
    assert!(XrootdSource::new(&url, fast()).is_err());
    assert!(passes(&b.disconnects, gone), "the refused connection stays");
}

#[cfg(feature = "async")]
mod asynchronous {
    use std::future::Future;
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    use rhizoid_io::io::{AsyncReadAt, AsyncXrootdSource, Coalesce, CoalesceOptions};

    use super::*;

    struct Unpark(std::thread::Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = pin!(f);
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park();
        }
    }

    #[test]
    fn async_reads_match_the_blocking_source() {
        let server = server();
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("fixture");
        let len = u64::try_from(bytes.len()).expect("len");
        let src = block_on(AsyncXrootdSource::new(&server.url(name), fast())).expect("open");
        assert_eq!(block_on(AsyncReadAt::len(&src)).expect("len"), len);
        let rs = ranges(len, 1500);
        let got = block_on(src.read_ranges(rs.iter().cloned().map(at).collect())).expect("read");
        for (r, g) in rs.iter().zip(&got) {
            let want = &bytes
                [usize::try_from(r.start).expect("start")..usize::try_from(r.end).expect("end")];
            assert_eq!(&g[..], want, "{r:?}");
        }
        // Faults: retried on a new connection, opened on a thread.
        server.behaviour.drop_next.store(1, Ordering::Relaxed);
        server.behaviour.waitresp_next.store(1, Ordering::Relaxed);
        let again = block_on(src.read_ranges(rs.iter().cloned().map(at).collect())).expect("again");
        assert_eq!(again, got);
        // Timeouts.
        let slow = block_on(AsyncXrootdSource::new(
            &server.url(name),
            fast().timeout(Duration::from_millis(100)).retries(1),
        ))
        .expect("open");
        server.behaviour.stall_next.store(10, Ordering::Relaxed);
        let e = block_on(slow.read_at(at(0..10))).expect_err("stalled");
        assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
        server.behaviour.stall_next.store(0, Ordering::Relaxed);
        // A whole file, through AsyncFile.
        let file = block_on(File::open_async(
            Coalesce::new(
                block_on(AsyncXrootdSource::new(
                    &server.url(name),
                    XrootdOptions::new(),
                ))
                .expect("open"),
                CoalesceOptions::new(),
            ),
            ReadOptions::new(),
        ))
        .expect("async file");
        let tree = block_on(file.tree("events")).expect("tree");
        let col = block_on(tree.read("jet_pt", ..)).expect("column");
        let local = File::open(data(name), ReadOptions::new()).expect("local");
        assert_eq!(
            format!("{col:?}"),
            format!(
                "{:?}",
                local
                    .tree("events")
                    .expect("tree")
                    .read("jet_pt", ..)
                    .expect("column")
            )
        );
    }

    /// As [`blocking`], with the async source.
    fn awaiting(url: &str, options: XrootdOptions) -> Reader {
        let src = block_on(AsyncXrootdSource::new(url, options)).expect("open");
        Box::new(move |rs| block_on(src.read_ranges(rs.iter().cloned().map(at).collect())))
    }

    #[test]
    fn async_healthy_reads_go_on_beside_failing_ones() {
        healthy_reads_go_on(awaiting);
    }

    #[test]
    fn async_bad_replicas_are_left_for_others() {
        a_bad_replica_is_left_for_another(awaiting);
    }

    #[test]
    fn async_a_silent_server_is_bounded() {
        a_silent_server_costs_each_read_its_tries(awaiting);
    }

    #[test]
    fn async_requests_sent_together_fail_alone_or_time_out_once() {
        requests_sent_together(awaiting);
    }

    /// As `waits_and_redirects_are_bounded`, asynchronously; and reads
    /// started together share one connection.
    #[test]
    fn async_waits_and_redirects_are_bounded() {
        let server = server();
        let url = server.url("uproot_hists.root");
        let b = &server.behaviour;
        let src = block_on(AsyncXrootdSource::new(
            &url,
            fast().retries(0).max_redirects(2),
        ))
        .expect("open");
        assert_eq!(src.url(), url);
        let read = |src: &AsyncXrootdSource| block_on(src.read_at(at(0..100)));
        let want = read(&src).expect("read");
        b.wait_next.store(10, Ordering::Relaxed);
        assert_eq!(read(&src).expect("ten waits"), want);
        b.wait_next.store(11, Ordering::Relaxed);
        assert!(read(&src).is_err(), "eleven waits");
        b.wait_next.store(0, Ordering::Relaxed);
        assert_eq!(read(&src).expect("again"), want);
        let before = b.connections.load(Ordering::Relaxed);
        b.redirect_read_next.store(2, Ordering::Relaxed);
        assert_eq!(read(&src).expect("two redirects"), want);
        assert_eq!(b.connections.load(Ordering::Relaxed), before + 2);
        b.redirect_read_next.store(3, Ordering::Relaxed);
        let e = read(&src).expect_err("three redirects");
        assert!(e.to_string().contains("more than 2 redirects"), "{e}");
        b.redirect_read_next.store(0, Ordering::Relaxed);
        // After a dropped connection, reads started together reconnect once.
        b.drop_next.store(1, Ordering::Relaxed);
        assert!(read(&src).is_err(), "dropped, no retry");
        let before = b.connections.load(Ordering::Relaxed);
        let both = block_on(async {
            let (mut x, mut y) = (
                pin!(src.read_at(at(0..100))),
                pin!(src.read_at(at(100..200))),
            );
            let (mut first, mut second) = (None, None);
            std::future::poll_fn(|cx| {
                if first.is_none()
                    && let Poll::Ready(v) = x.as_mut().poll(cx)
                {
                    first = Some(v);
                }
                if second.is_none()
                    && let Poll::Ready(v) = y.as_mut().poll(cx)
                {
                    second = Some(v);
                }
                if first.is_some() && second.is_some() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            (first.expect("first"), second.expect("second"))
        });
        assert!(both.0.is_ok() && both.1.is_ok(), "{both:?}");
        assert_eq!(b.connections.load(Ordering::Relaxed), before + 1);
        let slow = block_on(AsyncXrootdSource::new(
            &url,
            fast().retries(0).timeout(Duration::from_millis(300)),
        ))
        .expect("open");
        b.waitresp_delay_ms.store(600, Ordering::Relaxed);
        b.waitresp_next.store(1, Ordering::Relaxed);
        assert_eq!(read(&slow).expect("late answer"), want);
        b.waitresp_delay_ms.store(0, Ordering::Relaxed);
    }

    /// With `RHIZOID_XROOTD_SERVER`: the async source against a real
    /// xrootd server, every fixture as locally.
    #[test]
    fn async_reads_from_a_real_server() {
        let Some(base) = real_server() else {
            return;
        };
        for name in REAL_FIXTURES {
            let url = format!("{base}/{name}");
            let file = block_on(File::open_async(
                Coalesce::new(
                    block_on(AsyncXrootdSource::new(&url, XrootdOptions::new())).expect("open"),
                    CoalesceOptions::new(),
                ),
                ReadOptions::new(),
            ))
            .expect("async file");
            assert!(block_on(file.check()).expect("check").is_ok(), "{name}");
            let bytes = std::fs::read(data(name)).expect("fixture");
            let len = u64::try_from(bytes.len()).expect("len");
            let src = block_on(AsyncXrootdSource::new(&url, XrootdOptions::new())).expect("open");
            let rs = ranges(len, 1500);
            let got =
                block_on(src.read_ranges(rs.iter().cloned().map(at).collect())).expect("read");
            for (r, g) in rs.iter().zip(&got) {
                let want = &bytes[usize::try_from(r.start).expect("start")
                    ..usize::try_from(r.end).expect("end")];
                assert_eq!(&g[..], want, "{name} {r:?}");
            }
        }
    }
}

/// The fixtures a real server is expected to hold, for
/// `RHIZOID_XROOTD_SERVER`.
const REAL_FIXTURES: [&str; 5] = [
    "uproot_trees.root",
    "uproot_hists.root",
    "uproot_rntuple.root",
    "root_tree.root",
    "root_codecs.root",
];

/// `RHIZOID_XROOTD_SERVER`, without a trailing slash.
fn real_server() -> Option<String> {
    let base = std::env::var("RHIZOID_XROOTD_SERVER").ok()?;
    Some(base.trim_end_matches('/').to_owned()).filter(|b| !b.is_empty())
}

/// A real xrootd server (`RHIZOID_XROOTD_SERVER` names a directory of it
/// holding the fixtures): every fixture reads as locally, through
/// `File::open_url` and the bare source, and vector reads return the
/// bytes asked.
#[test]
fn a_real_server_serves_every_fixture() {
    let Some(base) = real_server() else {
        return;
    };
    for name in REAL_FIXTURES {
        let url = format!("{base}/{name}");
        let local = fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
        assert_eq!(
            fingerprint(&File::open_url(&url, ReadOptions::new()).expect("open_url")),
            local,
            "{name} through File::open_url"
        );
        let src = XrootdSource::new(&url, XrootdOptions::new()).expect("xrootd");
        let bytes = std::fs::read(data(name)).expect("fixture");
        let len = u64::try_from(bytes.len()).expect("len");
        assert_eq!(src.len().expect("len"), len);
        let rs = ranges(len, 3000);
        let asked: Vec<Range<FileOffset>> = rs.iter().cloned().map(at).collect();
        let got = src.read_ranges(&asked).expect("readv");
        for (r, g) in rs.iter().zip(&got) {
            let want = &bytes
                [usize::try_from(r.start).expect("start")..usize::try_from(r.end).expect("end")];
            assert_eq!(&g[..], want, "{name} {r:?}");
        }
        assert_eq!(&src.read_at(at(0..len)).expect("all")[..], &bytes[..]);
        assert_eq!(fingerprint(&open(src)), local, "{name} uncached");
    }
    let e = XrootdSource::new(&format!("{base}/missing.root"), XrootdOptions::new())
        .expect_err("missing");
    assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
    let e = XrootdSource::new(&base, XrootdOptions::new()).expect_err("a directory");
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
}

/// A real xrootd server that only takes gsi (`RHIZOID_GSI_SERVER` names a
/// directory of it holding the fixtures): the proxy and the authorities are
/// found as the CLI finds them, by `XrootdOptions::from_env`
/// (`X509_USER_PROXY`, `X509_CERT_DIR`), and every fixture reads as locally.
/// With `RHIZOID_GSI_DELEGATE=1` the proxy is delegated to a server that
/// asks; with `RHIZOID_GSI_CERT` and `RHIZOID_GSI_KEY` the login is by that
/// certificate and key instead; with `RHIZOID_GSI_WRITABLE` naming a
/// directory of it, a file is written there and read back.
/// `tests/data/gsi/xrootd-6.2.1/signed.sh` runs it against XRootD 6.2.1 or
/// newer requiring signed requests (the weekly `xrootd-gsi` job). Unset, it
/// says so and passes.
#[cfg(feature = "xrootd-gsi")]
#[test]
#[expect(clippy::print_stderr, reason = "says what is skipped")]
fn a_real_gsi_server_serves_every_fixture() {
    let Some(base) = std::env::var("RHIZOID_GSI_SERVER").ok() else {
        eprintln!("RHIZOID_GSI_SERVER is not set: no real gsi server to log in to");
        return;
    };
    let base = base.trim_end_matches('/');
    let mut options = XrootdOptions::from_env().expect("the grid's credentials");
    if std::env::var("RHIZOID_GSI_DELEGATE").as_deref() == Ok("1") {
        options = options.delegate_proxy(true);
    }
    if let (Some(cert), Some(key)) = (
        std::env::var_os("RHIZOID_GSI_CERT"),
        std::env::var_os("RHIZOID_GSI_KEY"),
    ) {
        options = options.x509_cert_and_key(cert, key);
    }
    if let Ok(dir) = std::env::var("RHIZOID_GSI_WRITABLE") {
        let url = format!("{}/signed.root", dir.trim_end_matches('/'));
        let write = |sink: Box<dyn rhizoid_io::io::WriteAt>| {
            let file = WriteOptions::new()
                .reproducible(true)
                .create_in(sink, "signed.root")
                .expect("writer");
            file.put("note", &rhizoid_io::objects::Named::new("note", "signed"))
                .expect("put");
            file.finish().expect("finish");
        };
        let sink = rhizoid_io::io::XrootdSink::new(&url, options.clone()).expect("a sink");
        write(Box::new(sink));
        let local = rhizoid_io::io::MemorySink::new();
        write(Box::new(local.clone()));
        let local = local.take();
        let src = XrootdSource::new(&url, options.clone()).expect("read back");
        let len = u64::try_from(local.len()).expect("len");
        assert_eq!(&src.read_at(at(0..len)).expect("all")[..], &local[..]);
    }
    for name in REAL_FIXTURES {
        let url = format!("{base}/{name}");
        if std::fs::metadata(data(name)).is_err() {
            continue;
        }
        let src = XrootdSource::new(&url, options.clone()).expect("a gsi login");
        let bytes = std::fs::read(data(name)).expect("fixture");
        let len = u64::try_from(bytes.len()).expect("len");
        assert_eq!(
            &src.read_at(at(0..len)).expect("all")[..],
            &bytes[..],
            "{name}"
        );
        assert_eq!(
            fingerprint(&open(src)),
            fingerprint(&File::open(data(name), ReadOptions::new()).expect("local")),
            "{name}"
        );
    }
}

/// dCache's xrootd door, which logs in by GSI (dCache's own, in Java) over
/// TLS: `RHIZOID_DCACHE_XROOTD_URL` names a directory of it holding the
/// fixtures and `RHIZOID_DCACHE_PKI` the credentials `tests/dcache/pki.sh`
/// made for it, as the CI job `dcache` sets them (`tests/dcache/README.md`).
/// Unset, these tests say so and pass.
#[cfg(all(feature = "xrootd-gsi", feature = "xrootd-tls"))]
#[expect(clippy::print_stderr, reason = "says what is skipped")]
mod dcache {
    use super::*;

    /// The directory's URL and the credentials' directory, or `None`
    /// (said) when the URL is not set.
    fn base(test: &str) -> Option<(String, PathBuf)> {
        let Ok(url) = std::env::var("RHIZOID_DCACHE_XROOTD_URL") else {
            eprintln!(
                "{test}: skipped, RHIZOID_DCACHE_XROOTD_URL is not set (a root:// directory of \
                 a real dCache holding the fixtures: see tests/dcache/README.md)"
            );
            return None;
        };
        let pki = std::env::var_os("RHIZOID_DCACHE_PKI")
            .expect("RHIZOID_DCACHE_PKI names what tests/dcache/pki.sh made");
        Some((url.trim_end_matches('/').to_owned(), PathBuf::from(pki)))
    }

    /// Logging in with the proxy `proxy` of `pki`.
    fn with(pki: &Path, proxy: &str) -> XrootdOptions {
        XrootdOptions::new()
            .backoff(Duration::from_millis(100))
            .timeout(Duration::from_secs(30))
            .x509_proxy(pki.join(proxy))
            .x509_cert_dir(pki.join("grid-security").join("certificates"))
    }

    /// What the client says of a login the door refuses with `error`.
    fn refusal(door: &str, error: &str) -> String {
        format!(
            "GSI login to {door}: the server refused it ({error}); check that the \
             proxy or certificate is valid (voms-proxy-info), and that the server trusts its \
             authority and knows its subject"
        )
    }

    /// The door (`host:port`) of a directory's URL.
    fn door(base: &str) -> String {
        base.split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(door, _)| door.to_owned())
            .expect("the URL is root://host:port//dir")
    }

    /// Every fixture reads as it does locally, through `File::open_url`
    /// with the options and through the source, whole and in vector reads
    /// (on the pool the door redirects to, over TLS too).
    #[test]
    fn fixtures_read_after_a_gsi_login() {
        let Some((base, pki)) = base("fixtures_read_after_a_gsi_login") else {
            return;
        };
        for name in FIXTURES {
            let url = format!("{base}/{name}");
            let bytes = std::fs::read(data(name)).expect("fixture");
            let local = fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
            let file = ReadOptions::new()
                .xrootd(with(&pki, "proxy.pem"))
                .open_url(&url)
                .expect("open_url");
            assert_eq!(fingerprint(&file), local, "{url}");
            let src = XrootdSource::new(&url, with(&pki, "proxy.pem")).expect("a gsi login");
            let len = u64::try_from(bytes.len()).expect("len");
            assert_eq!(src.len().expect("len"), len, "{url}");
            assert_eq!(&src.read_at(at(0..len)).expect("all")[..], &bytes[..]);
            let rs = ranges(len, 3000);
            let got = src
                .read_ranges(&rs.iter().cloned().map(at).collect::<Vec<_>>())
                .expect("readv");
            for (r, g) in rs.iter().zip(&got) {
                let want = &bytes[usize::try_from(r.start).expect("start")
                    ..usize::try_from(r.end).expect("end")];
                assert_eq!(&g[..], want, "{url}: {r:?}");
            }
        }
    }

    /// A file that is not there: the door's words.
    #[test]
    fn missing_files_are_named() {
        let Some((base, pki)) = base("missing_files_are_named") else {
            return;
        };
        let e = XrootdSource::new(&format!("{base}/missing.root"), with(&pki, "proxy.pem"))
            .expect_err("missing");
        assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
        assert_eq!(e.to_string(), "XRootD error 3011: No such file");
    }

    /// A proxy of an authority dCache does not trust, and one of a user
    /// gPlazma does not map: refused, not retried, and said.
    #[test]
    fn logins_dcache_refuses_say_why() {
        let Some((base, pki)) = base("logins_dcache_refuses_say_why") else {
            return;
        };
        let url = format!("{base}/root_tree.root");
        let door = door(&base);
        let refused = |proxy: &str| {
            // Not retried: a retry would wait 20 s first.
            let started = std::time::Instant::now();
            let e = XrootdSource::new(&url, with(&pki, proxy).backoff(Duration::from_secs(20)))
                .expect_err(proxy);
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{proxy}: retried"
            );
            (e.kind(), e.to_string())
        };
        assert_eq!(
            [
                refused("untrusted-proxy.pem"),
                refused("unmapped-proxy.pem")
            ],
            [
                (
                    ErrorKind::PermissionDenied,
                    refusal(&door, "GSI error 10026: no ca identity is recognized.")
                ),
                (
                    ErrorKind::PermissionDenied,
                    refusal(&door, "XRootD error 3010: login failed")
                ),
            ]
        );
    }
}

/// A public file from CERN Open Data (CMS `NanoAOD`, 19 MB), opened through
/// the EOS manager's redirect. Reads the tree's metadata and two columns.
#[test]
fn eospublic() {
    if std::env::var_os("RHIZOID_XROOTD_NETWORK").is_none() {
        return;
    }
    let url = "root://eospublic.cern.ch//eos/opendata/cms/Run2016H/BTagCSV/NANOAOD/\
               UL2016_MiniAODv2_NanoAODv9-v1/260000/D0EF4579-C811-5B47-A066-4C6013CEA1AA.root";
    let file = File::open_url(url, ReadOptions::new()).expect("open");
    let tree = file.tree("Events").expect("Events");
    let n = tree.len();
    assert!(n > 0);
    let run = tree.read("run", ..).expect("run");
    let Column::Values(Scalars::U32(runs)) = run else {
        unreachable!("run is a UInt_t branch: {run:?}")
    };
    assert_eq!(runs.len(), usize::try_from(n).expect("entries"));
    // Run2016H: runs 281613 to 284044.
    assert!(
        runs.iter().all(|r| (281_613..=284_044).contains(r)),
        "{:?}",
        &runs[..runs.len().min(10)]
    );
    let pt = tree.read("Jet_pt", 0..n.min(1000)).expect("Jet_pt");
    let Column::Jagged {
        values: Scalars::F32(pts),
        ..
    } = pt
    else {
        unreachable!("Jet_pt is a jagged float branch: {pt:?}")
    };
    assert!(!pts.is_empty() && pts.iter().all(|p| *p > 0.0 && p.is_finite()));
}

/// ROOT (its XRootD client) reads a fixture from the test server: the
/// server the client is tested against speaks the protocol as ROOT
/// expects. Skipped when ROOT cannot load its XRootD client
/// (`libXrdCl`).
#[test]
fn root_reads_from_the_test_server() {
    let Some(root) = std::env::var_os("RHIZOID_ROOT").filter(|r| !r.is_empty()) else {
        return;
    };
    let server = server();
    let url = server.url("root_tree.root");
    let script = format!(
        "{{ auto f = TFile::Open(\"{url}\"); if (!f || f->IsZombie()) {{ printf(\"OPEN FAILED\\n\"); return; }} \
         auto t = f->Get<TTree>(\"t\"); if (!t) {{ printf(\"NO TREE\\n\"); return; }} \
         Long64_t bytes = 0; for (Long64_t i = 0; i < t->GetEntries(); ++i) bytes += t->GetEntry(i); \
         printf(\"ENTRIES %lld READ %lld\\n\", t->GetEntries(), bytes); }}"
    );
    let dir = std::env::temp_dir().join(format!("rhizoid-xrd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let mac = dir.join("read.C");
    std::fs::write(&mac, script).expect("macro");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(&mac)
        .output()
        .expect("run root");
    let _ = std::fs::remove_dir_all(&dir);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if text.contains("libXrdCl") {
        // This ROOT was built with XRootD, but its client library is not
        // installed (`TNetXNGFile` cannot load): nothing to check.
        return;
    }
    let local = File::open(data("root_tree.root"), ReadOptions::new()).expect("local");
    let entries = local.tree("t").expect("tree").len();
    assert!(
        text.contains(&format!("ENTRIES {entries} READ")),
        "ROOT read from the test server:\n{text}"
    );
    assert!(server.behaviour.opens.load(Ordering::Relaxed) >= 1);
}

/// New files written over XRootD: what the server holds when the writer is
/// finished is the file, byte for byte what a local write gives.
mod writing {
    use rhizoid_io::io::{WriteAt, XrootdSink};
    use rhizoid_io::objects::Named;
    use rhizoid_io::{FileWriter, WriteOptions};

    use super::*;

    /// A file of an object, a directory and a tree of several baskets.
    fn fill(file: &FileWriter) -> rhizoid_io::Result<()> {
        file.put("note", &Named::new("note", "over the wire"))?;
        let options = rhizoid_io::tree::TreeOptions::new()
            .column_names(["run", "pt"])
            .basket_bytes(512);
        let mut tree = file
            .mkdir("data")?
            .tree::<(i32, Vec<f32>)>("events", options)?;
        for i in 0..2000_u16 {
            let pt = (0..i % 5).map(|k| f32::from(i) + f32::from(k)).collect();
            tree.fill(&(i32::from(i), pt))?;
        }
        tree.finish()
    }

    fn written(server: &Server, path: &str) -> Vec<u8> {
        server
            .behaviour
            .written
            .lock()
            .expect("written")
            .get(path)
            .cloned()
            .expect("the file was opened for writing")
    }

    #[test]
    fn a_file_written_to_a_server_is_the_file_written_locally() {
        let server = server();
        let b = &server.behaviour;
        let url = server.url("out/deep/new.root");
        let sink = XrootdSink::new(&url, fast()).expect("open for writing");
        assert_eq!(sink.url(), url);
        let file = WriteOptions::new()
            .reproducible(true)
            .create_in(sink, "new.root")
            .expect("writer");
        fill(&file).expect("fill");
        let closes = b.closes.load(Ordering::Relaxed);
        file.finish().expect("finish");
        assert!(b.writes.load(Ordering::Relaxed) > 20, "written as it goes");
        assert_eq!(b.syncs.load(Ordering::Relaxed), 1, "synced at the end");
        assert_eq!(b.closes.load(Ordering::Relaxed), closes + 1, "and closed");

        let local = rhizoid_io::io::MemorySink::new();
        let file = WriteOptions::new()
            .reproducible(true)
            .create_in(local.clone(), "new.root")
            .expect("writer");
        fill(&file).expect("fill");
        file.finish().expect("finish");
        let remote = written(&server, "/out/deep/new.root");
        assert_eq!(remote, local.take());

        let back = open(remote);
        assert!(back.check().expect("check").is_ok());
        assert_eq!(back.tree("data/events").expect("tree").len(), 2000);
    }

    #[test]
    fn create_names_the_file_after_its_path() {
        let server = server();
        let file = FileWriter::create_in(
            Box::new(
                XrootdSink::new(&server.url("runs/run7.root"), XrootdOptions::new())
                    .expect("create"),
            ),
            "run7.root",
            WriteOptions::new(),
        )
        .expect("create");
        assert_eq!(file.name(), "run7.root");
        file.put("note", &Named::new("note", "kept")).expect("put");
        file.finish().expect("finish");
        let back = open(written(&server, "/runs/run7.root"));
        assert_eq!(back.get::<Named>("note").expect("note").title(), "kept");
        // Written again, it replaces what was there.
        let file = FileWriter::create_in(
            Box::new(
                XrootdSink::new(&server.url("runs/run7.root"), XrootdOptions::new())
                    .expect("create"),
            ),
            "run7.root",
            WriteOptions::new(),
        )
        .expect("create");
        file.finish().expect("finish");
        assert_eq!(open(written(&server, "/runs/run7.root")).keys().count(), 0);
    }

    #[test]
    fn large_writes_are_sent_in_parts_at_their_offsets() {
        let server = server();
        let b = &server.behaviour;
        let mut sink = XrootdSink::new(&server.url("big.bin"), fast()).expect("open");
        let bytes: Vec<u8> = (0..20_000_000_u32)
            .map(|i| i.to_le_bytes()[0] ^ 0x5A)
            .collect();
        sink.write_all_at(FileOffset::new(1000), &bytes)
            .expect("write");
        assert_eq!(b.writes.load(Ordering::Relaxed), 3, "8 MiB at a time");
        sink.write_all_at(FileOffset::new(0), &[7; 1000])
            .expect("the head");
        sink.flush().expect("flush");
        sink.sync().expect("sync");
        drop(sink);
        let got = written(&server, "/big.bin");
        assert_eq!(got.len(), 1000 + bytes.len());
        assert!(got[..1000].iter().all(|&x| x == 7));
        assert!(got[1000..] == bytes[..]);
    }

    #[test]
    fn what_a_server_refuses_is_an_error() {
        let server = server();
        let b = &server.behaviour;
        let err = XrootdSink::new(&server.url("readonly/f.root"), fast()).expect_err("refused");
        assert_eq!(err.kind(), ErrorKind::PermissionDenied, "{err}");
        assert!(XrootdSink::new("https://example.org/f.root", XrootdOptions::new()).is_err());

        // A write the server cannot take ends the file: it is not sent again.
        let file = FileWriter::create_in(
            Box::new(
                XrootdSink::new(&server.url("full.root"), XrootdOptions::new()).expect("create"),
            ),
            "full.root",
            WriteOptions::new(),
        )
        .expect("create");
        let writes = b.writes.load(Ordering::Relaxed);
        b.full_next.store(1, Ordering::Relaxed);
        let err = file
            .put("note", &Named::new("note", "too much"))
            .expect_err("no space");
        assert!(err.to_string().contains("no space"), "{err}");
        assert!(err.to_string().contains("full.root"), "{err}");
        assert_eq!(b.writes.load(Ordering::Relaxed), writes + 1);

        // A connection lost while writing is an error too, with no retry
        // that would open, and empty, the file again.
        let mut sink = XrootdSink::new(&server.url("lost.bin"), fast()).expect("open");
        let opens = b.opens.load(Ordering::Relaxed);
        b.drop_writes.store(true, Ordering::Relaxed);
        assert!(sink.write_all_at(FileOffset::new(0), b"abc").is_err());
        assert!(sink.write_all_at(FileOffset::new(3), b"def").is_err());
        b.drop_writes.store(false, Ordering::Relaxed);
        assert_eq!(b.opens.load(Ordering::Relaxed), opens);
    }

    /// Over TLS, a write far larger than a TLS record, and than what the
    /// session buffers, arrives whole.
    #[cfg(feature = "xrootd-tls")]
    #[test]
    fn large_writes_go_over_tls() {
        use rhizoid_io::io::TlsConfig;

        let server = server();
        let (_, pem) = server.enable_tls_pem();
        let tls = TlsConfig::from_pem(pem.as_bytes()).expect("pem");
        let url = server.url("tls/big.bin").replace("root://", "roots://");
        let mut sink = XrootdSink::new(&url, fast().tls(tls)).expect("open");
        let bytes: Vec<u8> = (0..11_000_000_u32)
            .map(|i| i.to_le_bytes()[1] ^ i.to_le_bytes()[0])
            .collect();
        sink.write_all_at(FileOffset::new(0), &bytes)
            .expect("write");
        sink.sync().expect("sync");
        drop(sink);
        assert!(server.behaviour.tls_sessions.load(Ordering::Relaxed) >= 1);
        assert!(written(&server, "/tls/big.bin") == bytes);
    }

    /// A manager sends the open to a data server, where the file is written.
    #[test]
    fn opens_for_writing_follow_redirects() {
        let data_server = server();
        let manager = server();
        manager
            .behaviour
            .redirect_to
            .store(data_server.port(), Ordering::Relaxed);
        let file = FileWriter::create_in(
            Box::new(
                XrootdSink::new(&manager.url("moved.root"), XrootdOptions::new()).expect("create"),
            ),
            "moved.root",
            WriteOptions::new(),
        )
        .expect("create");
        file.put("note", &Named::new("note", "there")).expect("put");
        file.finish().expect("finish");
        let back = open(written(&data_server, "/moved.root"));
        assert_eq!(back.get::<Named>("note").expect("note").title(), "there");
        assert!(
            manager
                .behaviour
                .written
                .lock()
                .expect("written")
                .is_empty()
        );
    }
}

/// Files updated in place over XRootD: the server's file is, byte for
/// byte, what a local update gives; an abort, a failed write and a lost
/// connection leave it reading as it was, or say that it may not; and the
/// server keeps readers out while it is updated.
mod updating {
    use std::time::Instant;

    use rhizoid_io::io::{MemorySink, XrootdSink};
    use rhizoid_io::objects::Named;
    use rhizoid_io::{FileWriter, UpdateOptions};

    use super::*;

    const NAME: &str = "root_tree.root";

    fn original() -> Vec<u8> {
        std::fs::read(data(NAME)).expect("fixture")
    }

    /// What the server holds of `NAME` now.
    fn held(server: &Server) -> Vec<u8> {
        server
            .behaviour
            .written
            .lock()
            .expect("written")
            .get(&format!("/{NAME}"))
            .cloned()
            .expect("opened for update")
    }

    /// Waits until no client has `NAME` open: a source closes its file
    /// without waiting for the answer.
    fn released(server: &Server) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while server
            .behaviour
            .held
            .lock()
            .expect("held")
            .get(&format!("/{NAME}"))
            .is_some_and(|&(readers, writer)| readers > 0 || writer)
        {
            assert!(Instant::now() < deadline, "the file is still open");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn options() -> UpdateOptions {
        UpdateOptions::new().reproducible(true)
    }

    fn updating(server: &Server) -> FileWriter {
        options()
            .update_xrootd(&server.url(NAME), fast())
            .expect("open for update")
    }

    /// An object, a directory, and a tree.
    fn fill(file: &FileWriter) -> rhizoid_io::Result<()> {
        file.put("note", &Named::new("note", "added over the wire"))?;
        file.mkdir("more")?
            .put("deep", &Named::new("deep", "in a new directory"))?;
        let options = rhizoid_io::tree::TreeOptions::new().column_names(["n"]);
        let mut tree = file.tree::<(i32,)>("added", options)?;
        tree.extend((0..1000).map(|i| (i,)))?;
        tree.finish()
    }

    #[test]
    fn an_update_over_xrootd_is_the_update_of_a_local_file() {
        let server = server();
        let b = &server.behaviour;
        let file = updating(&server);
        fill(&file).expect("fill");
        let syncs = b.syncs.load(Ordering::Relaxed);
        file.finish().expect("commit");
        assert!(
            b.syncs.load(Ordering::Relaxed) >= syncs + 3,
            "synced at each step"
        );
        assert_eq!(b.truncates.load(Ordering::Relaxed), 0);

        let local = MemorySink::new();
        let mut copy = local.clone();
        rhizoid_io::WriteAt::write_all_at(&mut copy, FileOffset::new(0), &original())
            .expect("copy");
        let file = options()
            .update_in(original(), local.clone())
            .expect("local update");
        fill(&file).expect("fill");
        file.finish().expect("commit");
        assert!(
            held(&server) == local.to_vec(),
            "the bytes of a local update"
        );

        released(&server);
        let back = File::open_url(&server.url(NAME), ReadOptions::new()).expect("read back");
        assert!(back.check().expect("check").is_ok());
        assert_eq!(
            back.get::<Named>("more/deep").expect("deep").title(),
            "in a new directory"
        );
        assert_eq!(back.tree("added").expect("tree").len(), 1000);
        assert_eq!(
            back.tree("t").expect("the old tree").len(),
            File::open(data(NAME), ReadOptions::new())
                .expect("local")
                .tree("t")
                .expect("t")
                .len()
        );
    }

    /// `FileWriter::update_xrootd` is the update with the default options, and
    /// follows a manager's redirect; a server that answers the open without
    /// the stat is asked for it.
    #[test]
    fn update_follows_redirects_and_asks_the_size() {
        let data_server = server();
        let manager = server();
        manager
            .behaviour
            .redirect_to
            .store(data_server.port(), Ordering::Relaxed);
        data_server
            .behaviour
            .no_stat_in_open
            .store(true, Ordering::Relaxed);
        let file = FileWriter::update_xrootd(
            &manager.url(NAME),
            XrootdOptions::new(),
            UpdateOptions::new(),
        )
        .expect("open for update");
        file.put("note", &Named::new("note", "there")).expect("put");
        file.finish().expect("commit");
        assert!(data_server.behaviour.stats.load(Ordering::Relaxed) >= 1);
        let back = open(held(&data_server));
        assert_eq!(back.get::<Named>("note").expect("note").title(), "there");
        assert!(
            manager
                .behaviour
                .written
                .lock()
                .expect("written")
                .is_empty()
        );
    }

    #[test]
    fn abort_gives_the_file_its_size_back_on_the_server() {
        let server = server();
        let file = updating(&server);
        fill(&file).expect("fill");
        assert!(held(&server).len() > original().len(), "appended");
        let closes = server.behaviour.closes.load(Ordering::Relaxed);
        file.abort().expect("abort");
        assert_eq!(server.behaviour.truncates.load(Ordering::Relaxed), 1);
        assert_eq!(
            server.behaviour.closes.load(Ordering::Relaxed),
            closes + 1,
            "closed by the abort"
        );
        assert!(held(&server) == original(), "as it was");
        // Closed, the file is let go at once: it is updated again.
        updating(&server).abort().expect("open again, and abort");
    }

    /// A write the server refuses in the middle of an update is an error
    /// that names the file; the update is then aborted, and the file is as
    /// it was. One refused while committing is aborted by `finish`, whose
    /// error says the update was not committed.
    #[test]
    fn a_write_that_fails_mid_update_is_undone() {
        let server = server();
        let b = &server.behaviour;
        let url = server.url(NAME);
        let file = updating(&server);
        file.put("first", &Named::new("first", "kept until the abort"))
            .expect("put");
        b.full_next.store(1, Ordering::Relaxed);
        let e = file
            .put("second", &Named::new("second", "refused"))
            .expect_err("no space");
        assert_eq!(
            e.to_string(),
            format!(
                "writing to {url}: XRootD error 3008: no space left on device (in file `{url}`)"
            )
        );
        let closes = b.closes.load(Ordering::Relaxed);
        file.abort().expect("abort");
        assert_eq!(b.closes.load(Ordering::Relaxed), closes + 1, "closed");
        assert!(held(&server) == original());

        // Closed by the abort, the file is opened again at once.
        let file = updating(&server);
        fill(&file).expect("fill");
        b.full_next.store(1, Ordering::Relaxed);
        let closes = b.closes.load(Ordering::Relaxed);
        let e = file.finish().expect_err("no space");
        assert_eq!(b.closes.load(Ordering::Relaxed), closes + 1, "closed");
        assert_eq!(
            e.to_string(),
            format!(
                "writing to {url}: XRootD error 3008: no space left on device; the update was \
                 not committed: the file reads as it was (in file `{url}`)"
            )
        );
        assert!(held(&server) == original(), "undone by finish");
        updating(&server).abort().expect("open again, and abort");
    }

    /// A connection lost in the middle of an update: the abort cannot
    /// truncate the file, and says so; the file keeps what was appended,
    /// past the end it refers to, and reads as it was.
    #[test]
    fn a_connection_lost_mid_update_leaves_the_file_as_it_was() {
        let server = server();
        let b = &server.behaviour;
        let url = server.url(NAME);
        let file = updating(&server);
        file.put("first", &Named::new("first", "appended"))
            .expect("put");
        b.drop_writes.store(true, Ordering::Relaxed);
        let e = file
            .put("second", &Named::new("second", "lost"))
            .expect_err("lost");
        b.drop_writes.store(false, Ordering::Relaxed);
        assert!(
            e.to_string().starts_with(&format!("writing to {url}: ")),
            "{e}"
        );
        let e = file.abort().expect_err("cannot truncate");
        let len = original().len();
        let message = e.to_string();
        assert!(
            message.starts_with(&format!(
                "cannot give the file back its size of {len} bytes, undoing the update: \
                 truncating {url}: "
            )),
            "{e}"
        );
        assert!(
            message.ends_with(&format!(
                "; the file reads as it was, with what the update appended past the end it \
                 refers to (in file `{url}`)"
            )),
            "{e}"
        );
        let left = held(&server);
        assert!(left.len() > len && left[..len] == original()[..]);
        let file = open(left);
        assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
        assert!(!file.contains("first"));

        // The next update starts from there.
        released(&server);
        let file = updating(&server);
        file.put("next", &Named::new("next", "after")).expect("put");
        file.finish().expect("commit");
        let back = open(held(&server));
        assert!(back.contains("next") && !back.contains("first"));
    }

    /// A connection lost while the commit is written. Lost at the header,
    /// the update is not committed: under the new header the file reads as
    /// it was. Lost at the root directory's record, the error says that the
    /// update may or may not be in the file, which is whole either way.
    #[test]
    fn a_connection_lost_while_committing_says_how_far_it_went() {
        let lost = |server: &Server, at: Range<u64>, after: bool| {
            let file = updating(server);
            fill(&file).expect("fill");
            let disconnects = server.behaviour.disconnects.load(Ordering::Relaxed);
            *server.behaviour.drop_write_at.lock().expect("drop") = Some((at, after));
            let e = file.finish().expect_err("lost");
            assert!(
                server
                    .behaviour
                    .drop_write_at
                    .lock()
                    .expect("drop")
                    .is_none()
            );
            assert!(passes(&server.behaviour.disconnects, disconnects));
            let url = server.url(NAME);
            let message = e.to_string();
            assert!(message.starts_with(&format!("writing to {url}: ")), "{e}");
            message
        };
        let ends = |message: &str, end: &str, url: &str| {
            assert!(
                message.ends_with(&format!("; {end} (in file `{url}`)")),
                "{message}"
            );
        };
        let not = "the update was not committed: the file reads as it was";
        let unknown = "it is not known whether the update was committed: the file reads as it \
                       was or as updated, whole either way; open it again to see which";

        // Lost before the header is written, or after it, before its
        // answer: as it was, the appended bytes kept for the new header.
        for after in [false, true] {
            let server = server();
            let message = lost(&server, 0..1, after);
            ends(&message, not, &server.url(NAME));
            let file = open(held(&server));
            assert!(file.check().expect("check").is_ok());
            assert!(!file.contains("note"));
        }

        // Lost after the root directory's record is written: updated. The
        // record is the first write into the sector after the header's.
        let server = server();
        let message = lost(&server, 1..512, true);
        ends(&message, unknown, &server.url(NAME));
        let file = open(held(&server));
        assert!(file.check().expect("check").is_ok());
        assert_eq!(file.tree("added").expect("tree").len(), 1000);
    }

    /// A write refused after the commit (listing what the update freed)
    /// says the update is in the file; so does a close refused.
    #[test]
    fn what_fails_after_the_commit_says_it_was_committed() {
        let server = server();
        let url = server.url(NAME);
        let file = updating(&server);
        fill(&file).expect("fill");
        *server.behaviour.full_after_write_at.lock().expect("full") = Some(1..512);
        let e = file.finish().expect_err("no space");
        assert_eq!(
            e.to_string(),
            format!(
                "writing to {url}: XRootD error 3008: no space left on device; the update was \
                 committed; only what it replaced is not all listed as free space, which later \
                 updates then leave unused (`compact` gets it back) (in file `{url}`)"
            )
        );
        let back = open(held(&server));
        assert!(back.check().expect("check").is_ok());
        assert_eq!(back.tree("added").expect("tree").len(), 1000);

        released(&server);
        let file = updating(&server);
        file.put("late", &Named::new("late", "closed badly"))
            .expect("put");
        server.behaviour.fail_close.store(true, Ordering::Relaxed);
        let e = file.finish().expect_err("close refused");
        assert_eq!(
            e.to_string(),
            format!(
                "closing {url}: XRootD error 3007: close failed; the update was committed and \
                 synced; closing the file failed, which storage that settles a file when it is \
                 closed needs: open it again to check (in file `{url}`)"
            )
        );
        assert!(open(held(&server)).contains("late"));

        // A new file says so too.
        let file = FileWriter::create_in(
            Box::new(
                XrootdSink::new(&server.url("new.root"), XrootdOptions::new()).expect("create"),
            ),
            "new.root",
            WriteOptions::new(),
        )
        .expect("create");
        let e = file.finish().expect_err("close refused");
        let new = server.url("new.root");
        assert_eq!(
            e.to_string(),
            format!("closing {new}: XRootD error 3007: close failed")
        );
    }

    /// A read the update needs, lost or redirected, is an error naming the
    /// update; it is not made again on another connection, where the file
    /// is not open for it.
    #[test]
    fn a_read_that_fails_mid_update_is_not_retried_elsewhere() {
        let server = server();
        let b = &server.behaviour;
        let url = server.url(NAME);
        for redirect in [false, true] {
            released(&server);
            let connections = b.connections.load(Ordering::Relaxed);
            // The first read is of the file's header, as the update opens.
            if redirect {
                b.redirect_read_next.store(1, Ordering::Relaxed);
            } else {
                b.drop_next.store(1, Ordering::Relaxed);
            }
            let e = options().update_xrootd(&url, fast()).expect_err("lost");
            let message = e.to_string();
            assert!(
                message.starts_with(&format!(
                    "cannot read the file header: reading {url} to update it: "
                )),
                "{e}"
            );
            if redirect {
                assert!(
                    message.contains(&format!(
                        "redirected to root://127.0.0.1:{}//{NAME} with the file open",
                        server.port()
                    )),
                    "{e}"
                );
            }
            assert_eq!(
                b.connections.load(Ordering::Relaxed),
                connections + 1,
                "one connection"
            );
        }
    }

    /// Dropped without `finish` or `abort`, an update sends nothing: it
    /// ends the connection, with which the server closes the file. What it
    /// appended stays, and the file reads as it was.
    #[test]
    fn a_dropped_update_sends_nothing() {
        let server = server();
        let file = updating(&server);
        fill(&file).expect("fill");
        let closes = server.behaviour.closes.load(Ordering::Relaxed);
        drop(file);
        released(&server);
        assert_eq!(server.behaviour.closes.load(Ordering::Relaxed), closes);
        assert_eq!(server.behaviour.truncates.load(Ordering::Relaxed), 0);
        let left = held(&server);
        assert!(left.len() > original().len());
        let file = open(left);
        assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
        assert!(!file.contains("note"));
    }

    /// The server lets one client at a time have the file open for
    /// writing, and no reader meanwhile: an update of a file being read is
    /// refused, and so is a read, or a second update, of a file being
    /// updated. Once committed, readers see the update.
    #[test]
    fn readers_and_an_update_keep_each_other_out() {
        let server = server();
        let url = server.url(NAME);
        let reader = XrootdSource::new(&url, fast()).expect("a reader");
        let e = options()
            .update_xrootd(&url, fast())
            .expect_err("being read");
        assert_eq!(
            e.to_string(),
            format!(
                "XRootD error 3003: Output file /{NAME} is already opened by 1 reader; open \
                 denied. (in file `{url}`)"
            )
        );
        drop(reader);
        released(&server);

        let file = updating(&server);
        file.put("note", &Named::new("note", "being added"))
            .expect("put");
        let e = File::open_url(&url, ReadOptions::new()).expect_err("being updated");
        assert_eq!(
            e.to_string(),
            format!(
                "XRootD error 3003: Input file /{NAME} is already opened by 1 writer; open \
                 denied. (in file `{url}`)"
            )
        );
        let e = options()
            .update_xrootd(&url, fast())
            .expect_err("updated once at a time");
        assert_eq!(
            e.to_string(),
            format!(
                "XRootD error 3003: Output file /{NAME} is already opened by 1 writer; open \
                 denied. (in file `{url}`)"
            )
        );
        file.finish().expect("commit");

        let back = File::open_url(&url, ReadOptions::new()).expect("read after");
        assert_eq!(
            back.get::<Named>("note").expect("note").title(),
            "being added"
        );
    }

    #[test]
    fn what_cannot_be_updated_is_refused() {
        let server = server();
        let url = server.url("missing.root");
        let e = options().update_xrootd(&url, fast()).expect_err("missing");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::NotFound, "{e}");
        assert_eq!(
            e.to_string(),
            format!("XRootD error 3011: no such file (in file `{url}`)")
        );

        let url = server.url(NAME);
        let opens = server.behaviour.opens.load(Ordering::Relaxed);
        let e = options()
            .copy_on_write(true)
            .update_xrootd(&url, fast())
            .expect_err("no copy");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "`copy_on_write` updates a copy of a local file, then renames it over the \
                 original; a file on an XRootD server is updated in place (to update a copy, \
                 copy the file here, update it, and write it back with `FileWriter::create_in` and an `XrootdSink`) (in \
                 file `{url}`)"
            )
        );
        assert_eq!(
            server.behaviour.opens.load(Ordering::Relaxed),
            opens,
            "not opened"
        );

        let url = server.url("readonly/f.root");
        let e = options().update_xrootd(&url, fast()).expect_err("refused");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::PermissionDenied, "{e}");
        assert_eq!(
            e.to_string(),
            format!("XRootD error 3010: not authorized to write (in file `{url}`)")
        );
    }
}

/// A real xrootd server (`RHIZOID_XROOTD_WRITABLE` names a directory of it
/// that can be written, say `root://127.0.0.1:21094//scratch`): a file is
/// written there, updated, aborted, and read back; while it is read, it is
/// not updated, and while it is updated, it is not read. The file,
/// `rhizoid-update-<pid>.root`, stays there.
#[test]
fn a_real_server_updates_a_file_in_place() {
    use std::time::Instant;

    use rhizoid_io::io::XrootdSink;
    use rhizoid_io::objects::Named;
    use rhizoid_io::{FileWriter, UpdateOptions};

    let Ok(base) = std::env::var("RHIZOID_XROOTD_WRITABLE") else {
        return;
    };
    let url = format!(
        "{}/rhizoid-update-{}.root",
        base.trim_end_matches('/'),
        std::process::id()
    );
    // A reader dropped ends its connection, and sends nothing: the server
    // closes its file with the connection, and may hold it open a moment.
    let update = || -> FileWriter {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match FileWriter::update_xrootd(&url, XrootdOptions::new(), UpdateOptions::new()) {
                Err(e) if e.to_string().contains("open denied") && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                done => return done.expect("update"),
            }
        }
    };
    let sink = XrootdSink::new(&url, XrootdOptions::new()).expect("create");
    let file = FileWriter::create_in(sink, "f.root", WriteOptions::new()).expect("create");
    file.put("a", &Named::new("a", "first")).expect("put");
    file.finish().expect("finish");
    let size = || {
        XrootdSource::new(&url, XrootdOptions::new())
            .expect("stat")
            .len()
            .expect("len")
    };
    let len = size();
    let before = fingerprint(&File::open_url(&url, ReadOptions::new()).expect("read"));

    // Being read, the file is not updated.
    let reader = XrootdSource::new(&url, XrootdOptions::new()).expect("a reader");
    let e = FileWriter::update_xrootd(&url, XrootdOptions::new(), UpdateOptions::new())
        .expect_err("being read");
    assert!(e.to_string().contains("open denied"), "{e}");
    drop(reader);

    // Aborted: as it was, to the byte.
    let file = update();
    file.put("b", &Named::new("b", "never seen")).expect("put");
    file.abort().expect("abort");
    assert_eq!(size(), len, "truncated back");
    assert_eq!(
        fingerprint(&File::open_url(&url, ReadOptions::new()).expect("read")),
        before
    );

    // Being updated, the file is not read.
    let file = update();
    file.put("a", &Named::new("a", "second")).expect("put");
    file.mkdir("d")
        .and_then(|d| d.put("c", &Named::new("c", "deep")))
        .expect("mkdir");
    let e = File::open_url(&url, ReadOptions::new()).expect_err("being updated");
    assert!(e.to_string().contains("open denied"), "{e}");
    file.finish().expect("commit");

    let back = File::open_url(&url, ReadOptions::new()).expect("read back");
    assert!(back.check().expect("check").is_ok());
    assert_eq!(back.get::<Named>("a;2").expect("a;2").title(), "second");
    assert_eq!(back.get::<Named>("a;1").expect("a;1").title(), "first");
    assert_eq!(back.get::<Named>("d/c").expect("c").title(), "deep");
}
