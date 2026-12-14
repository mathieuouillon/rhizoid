//! `dcap://` files: every fixture reads through `DcapSource` as it does
//! locally, against a test dCache that speaks the dcap protocol
//! (`support/dcap_server.rs`): single and vector reads in blocks, what
//! the client says to the door, transient faults retried on a new
//! session, and what is refused (a client not welcome, missing files,
//! hostile or broken answers, a file that changed, other dcap schemes).
//!
//! It is tested against this server, written from the protocol, and, in
//! `served::dcache`, against a real dCache when `RHIZOID_DCAP_URL` names
//! one (the CI job `dcache`, `tests/dcache/README.md`).

#![cfg(all(
    any(feature = "dcap", feature = "http", feature = "xrootd"),
    not(target_arch = "wasm32")
))]

mod support;

use rhizoid_io::{File, ReadOptions};

/// Schemes of dCache that are not read say why, and what to use.
#[test]
fn other_dcap_schemes_say_what_to_use() {
    let tail = "read the file over gsidcap://, dcap:// if the door takes it without \
                authentication, or root:// or https://";
    let cases = [
        (
            "ssldcap://door.example.org/pnfs/run.root",
            format!(
                "\"ssldcap://door.example.org/pnfs/run.root\": dcap over TLS with a password \
                 (libdcap's ssl tunnel) is not read: dCache has no door for it (its dcap doors \
                 are plain, password, Kerberos and GSI); {tail}"
            ),
        ),
        (
            "krbdcap://door.example.org/pnfs/run.root",
            "\"krbdcap://door.example.org/pnfs/run.root\": dcap with Kerberos authentication \
             is not read: it needs Kerberos (GSSAPI), which has no maintained pure-Rust \
             client; read the file over gsidcap://, dcap:// if the door takes it without \
             authentication, or root:// or https://"
                .to_owned(),
        ),
        (
            "telnetdcap://door.example.org/pnfs/run.root",
            format!(
                "\"telnetdcap://door.example.org/pnfs/run.root\": dcap with a password \
                 (libdcap's telnet tunnel) is not read; {tail}"
            ),
        ),
        (
            "dcaps://door.example.org/pnfs/run.root",
            "\"dcaps://door.example.org/pnfs/run.root\": dCache's client has no dcaps://; read \
             the file over gsidcap://, dcap://, root:// or https://"
                .to_owned(),
        ),
        (
            "dcache://pnfs/example.org/run.root",
            "\"dcache://pnfs/example.org/run.root\": dcache: names a file of a mounted dCache \
             namespace, whose door libdcap finds there; name the door instead: \
             dcap://host:22125/pnfs/…"
                .to_owned(),
        ),
    ];
    for (url, says) in cases {
        let e = File::open_url(url, ReadOptions::new()).expect_err(url);
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{url}");
        assert_eq!(e.to_string(), says, "{url}");
    }
}

/// Without `dcap-gsi`, a `gsidcap://` URL names the features it needs.
#[cfg(not(feature = "dcap-gsi"))]
#[test]
fn gsidcap_urls_name_their_feature() {
    let url = "gsidcap://door.example.org/pnfs/run.root";
    let e = File::open_url(url, ReadOptions::new()).expect_err("no feature");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported);
    let says = if cfg!(feature = "dcap") {
        format!("{url:?}: gsidcap:// needs rhizoid-io's `dcap-gsi` feature (in file `{url}`)")
    } else {
        "gsidcap:// URLs need rhizoid-io's `dcap-gsi` feature".to_owned()
    };
    assert_eq!(e.to_string(), says);
}

/// Without the `dcap` feature, a `dcap://` URL names it.
#[cfg(not(feature = "dcap"))]
#[test]
fn dcap_urls_name_their_feature() {
    let e = File::open_url("dcap://door.example.org/pnfs/run.root", ReadOptions::new())
        .expect_err("no feature");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "dcap:// URLs need rhizoid-io's `dcap` feature"
    );
}

#[cfg(feature = "dcap")]
mod served {
    use std::io::ErrorKind;
    use std::ops::Range;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use rhizoid_io::io::{DcapOptions, DcapSource, FileOffset, ReadAt};
    use rhizoid_io::{File, ReadOptions};

    use super::support::dcap_server::{Fault, Server};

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

    fn fast() -> DcapOptions {
        DcapOptions::new()
            .backoff(Duration::from_millis(1))
            .timeout(Duration::from_secs(10))
    }

    /// Keys, objects and every readable column, as text.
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
            let source = DcapSource::new(&url, fast()).expect("dcap");
            assert_eq!(source.url(), url);
            assert_eq!(
                fingerprint(&File::from_source(source, ReadOptions::new()).expect("open")),
                local,
                "{name} through DcapSource, uncached"
            );
        }
        let b = &server.behaviour;
        assert!(
            b.readvs.load(Ordering::Relaxed) > 0,
            "vector reads were used"
        );
        assert!(
            b.reads.load(Ordering::Relaxed) > 0,
            "single reads were used"
        );
        server.check();
    }

    /// What the client says to the door of `scheme`, as libdcap says it
    /// (`sayHello`, `ascii_open_conversation`): its version, the user's id,
    /// its process's and the group's id (on Unix), then a passive open of
    /// the file, named by its URL without the port, and the user's id.
    pub(super) fn said(scheme: &str) -> [String; 2] {
        #[cfg(unix)]
        let (uid, gid) = (
            format!(" -uid={}", rustix::process::getuid().as_raw().cast_signed()),
            format!(" -gid={}", rustix::process::getgid().as_raw().cast_signed()),
        );
        #[cfg(not(unix))]
        let (uid, gid) = (String::new(), String::new());
        [
            format!(
                "0 0 client hello 0 0 2 47 12 \"rhizoid-{}\"{uid} -pid={}{gid}",
                env!("CARGO_PKG_VERSION"),
                std::process::id()
            ),
            format!(
                "1 0 client open \"{scheme}://127.0.0.1/my%20run%20%231.root\" r 0.0.0.0 0 \
                 -timeout=10 -passive{uid}"
            ),
        ]
    }

    /// What the client says to the door: libdcap's hello and a passive open
    /// of the file, named by its URL without the port.
    #[test]
    fn the_door_is_spoken_to_as_libdcap_does() {
        let server = Server::start(vec![("my run #1.root".to_owned(), b"0123456789".to_vec())]);
        let src = DcapSource::new(&server.url("my run #1.root"), fast()).expect("open");
        assert_eq!(src.len().expect("len"), 10);
        assert_eq!(&src.read_at(at(2..5)).expect("read")[..], b"234");
        let lines = server.behaviour.lines.lock().expect("lines").clone();
        assert_eq!(lines, said("dcap"));
        server.check();
    }

    #[test]
    fn vector_reads_return_the_bytes_asked() {
        let server = server();
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("fixture");
        let len = u64::try_from(bytes.len()).expect("len");
        let url = server.url(name);
        let src = DcapSource::new(&url, fast()).expect("open");
        assert_eq!(src.len().expect("len"), len);
        let check = |label: &str| {
            let rs = ranges(len, 3000);
            let asked: Vec<Range<FileOffset>> = rs.iter().cloned().map(at).collect();
            let got = src.read_ranges(&asked).expect("readv");
            for (r, g) in rs.iter().zip(&got) {
                let want = &bytes[usize::try_from(r.start).expect("start")
                    ..usize::try_from(r.end).expect("end")];
                assert_eq!(&g[..], want, "{label}: {r:?}");
            }
            assert_eq!(
                &src.read_at(at(0..len)).expect("all")[..],
                &bytes[..],
                "{label}"
            );
        };
        check("blocks of 1000 bytes");
        // Blocks that end inside ranges and cross from one to the next.
        server.behaviour.block.store(7, Ordering::Relaxed);
        check("blocks of 7 bytes");
        // More than 1024 ranges: several IOCMD_READV, none over the limit
        // (the server checks it).
        assert!(server.behaviour.readvs.load(Ordering::Relaxed) >= 6);
        server.check();
        // Out of bounds.
        let e = src.read_at(at(len - 1..len + 1)).expect_err("past the end");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(
            e.to_string(),
            format!(
                "{}..{} is beyond the {len} bytes of {url}",
                len - 1,
                len + 1
            )
        );
        // Empty ranges need no request.
        let before = server.behaviour.reads.load(Ordering::Relaxed);
        assert!(src.read_ranges(&[at(5..5)]).expect("empty")[0].is_empty());
        assert_eq!(server.behaviour.reads.load(Ordering::Relaxed), before);
    }

    #[test]
    fn threads_take_turns_on_one_session() {
        let server = server();
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("fixture");
        let len = u64::try_from(bytes.len()).expect("len");
        let src = DcapSource::new(&server.url(name), fast()).expect("open");
        std::thread::scope(|s| {
            for t in 0..8u64 {
                let (src, bytes) = (&src, &bytes);
                s.spawn(move || {
                    for r in ranges(len - t, 100) {
                        let got = src.read_at(at(r.clone())).expect("read");
                        let want = &bytes[usize::try_from(r.start).expect("start")
                            ..usize::try_from(r.end).expect("end")];
                        assert_eq!(&got[..], want);
                    }
                });
            }
        });
        assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 1);
        server.check();
    }

    /// Ranges larger than 8 MiB are read in pieces, requests of at most
    /// 16 MiB, and joined.
    #[test]
    fn large_ranges_are_read_in_pieces() {
        let bytes: Vec<u8> = (0..20u32 << 20).map(|i| (i % 251) as u8).collect();
        let server = Server::start(vec![("big.root".to_owned(), bytes.clone())]);
        let src = DcapSource::new(&server.url("big.root"), fast()).expect("open");
        let len = u64::try_from(bytes.len()).expect("len");
        assert_eq!(&src.read_at(at(0..len)).expect("all")[..], &bytes[..]);
        let b = &server.behaviour;
        // Pieces of 8, 8 and 4 MiB: a vector read of two, then a read.
        assert_eq!(b.readvs.load(Ordering::Relaxed), 1);
        assert_eq!(b.reads.load(Ordering::Relaxed), 1);
        let mib = 1u64 << 20;
        let rs = [8 * mib - 3..8 * mib + 3, 5..9 * mib, 16 * mib + 1..len];
        let got = src
            .read_ranges(&rs.iter().cloned().map(at).collect::<Vec<_>>())
            .expect("ranges");
        for (r, g) in rs.iter().zip(&got) {
            let r = usize::try_from(r.start).expect("start")..usize::try_from(r.end).expect("end");
            assert_eq!(&g[..], &bytes[r.clone()], "{r:?}");
        }
        server.check();
    }

    /// What the door refuses: an error with the door's words.
    #[test]
    #[expect(clippy::too_many_lines, reason = "every refusal of the door, in turn")]
    fn doors_that_refuse_say_why() {
        let server = server();
        let b = &server.behaviour;
        let door = format!("127.0.0.1:{}", server.port);
        let e = DcapSource::new(&server.url("missing.root"), fast()).expect_err("missing");
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} cannot open /missing.root: No such file or directory \
                 (error 2)"
            )
        );
        // Through `File::open_url`, the URL is named.
        let url = server.url("missing.root");
        let e = File::open_url(&url, ReadOptions::new()).expect_err("missing");
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} cannot open /missing.root: No such file or directory \
                 (error 2) (in file `{url}`)"
            )
        );

        let url = server.url("root_tree.root");
        let refused = [
            (
                "1 0 client failed 2 \"Not yours\" EACCES\n",
                ErrorKind::PermissionDenied,
                "cannot open /root_tree.root: Not yours (error 2, EACCES)",
            ),
            (
                "1 0 client failed 10001 \"File not found\" ENOENT\n",
                ErrorKind::NotFound,
                "cannot open /root_tree.root: File not found (error 10001, ENOENT)",
            ),
            (
                "1 0 client failed 19 \"Permission denied\" EACCES\n",
                ErrorKind::PermissionDenied,
                "cannot open /root_tree.root: Permission denied (error 19, EACCES)",
            ),
            (
                "1 0 client failed 17 \"Path is a Directory\" EISDIR\n",
                ErrorKind::InvalidInput,
                "cannot open /root_tree.root: Path is a Directory (error 17, EISDIR)",
            ),
            // dCache's words when gPlazma maps no user.
            (
                "1 0 client failed 2 \"internalError : login failed\"\n",
                ErrorKind::PermissionDenied,
                "refused the client permission to open /root_tree.root: internalError : login \
                 failed (error 2); the site may not map the client to a user (with gsidcap://, \
                 the proxy's subject: voms-proxy-info -identity), or not let it open the file: \
                 ask its administrators",
            ),
            (
                "1 0 client failed 33 \"No pools available\"\n",
                ErrorKind::Other,
                "cannot open /root_tree.root: No pools available (error 33)",
            ),
            (
                "1 0 client connect 127.0.0.1 0 abc\n",
                ErrorKind::InvalidData,
                "named no pool to connect to: 1 0 client connect 127.0.0.1 0 abc",
            ),
            (
                "1 0 client connect 127.0.0.1 22\n",
                ErrorKind::InvalidData,
                "named no pool to connect to: 1 0 client connect 127.0.0.1 22",
            ),
        ];
        for (line, kind, says) in refused {
            *b.open_answer.lock().expect("answer") = Some(line.to_owned());
            let sessions = b.sessions.load(Ordering::Relaxed);
            let e = DcapSource::new(&url, fast()).expect_err(line);
            assert_eq!(e.kind(), kind, "{line}");
            assert_eq!(e.to_string(), format!("the dcap door {door} {says}"));
            // Refused, not retried.
            assert_eq!(b.sessions.load(Ordering::Relaxed), sessions + 1, "{line}");
        }

        b.fail(Fault::Reject, 1);
        let e = DcapSource::new(&url, fast()).expect_err("rejected");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} did not welcome the client: \
                 0 0 server reject 1 \"client version rejected\""
            )
        );

        b.fail(Fault::LongLine, 1);
        let e = DcapSource::new(&url, fast()).expect_err("long");
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            format!("the dcap door {door} sent a line longer than 4096 bytes")
        );
        // A line of 4096 bytes, newline included, is read; and 62 lines of
        // other sessions with the door's comment make 63 passed over.
        b.chatter.store(62, Ordering::Relaxed);
        b.chatter_len.store(4096, Ordering::Relaxed);
        DcapSource::new(&url, fast()).expect("62 lines of chatter");
        // One more is too many.
        b.chatter.store(63, Ordering::Relaxed);
        let e = DcapSource::new(&url, fast()).expect_err("chatter");
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            format!("the dcap door {door} sent 64 lines and no answer to `open`")
        );

        // A door that asks to retry, or says goodbye, is retried, then given
        // up on: one session per attempt.
        let sessions = b.sessions.load(Ordering::Relaxed);
        b.fail(Fault::Retry, 1);
        let src = DcapSource::new(&url, fast()).expect("retried");
        assert_eq!(
            src.len().expect("len"),
            u64::try_from(
                std::fs::read(data("root_tree.root"))
                    .expect("fixture")
                    .len()
            )
            .expect("len")
        );
        assert_eq!(b.sessions.load(Ordering::Relaxed), sessions + 2);
        b.fail(Fault::Retry, usize::MAX);
        let e = DcapSource::new(&url, fast().retries(2)).expect_err("retry");
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} asked to try again: 1 0 client retry (after 2 retries) \
                 for {url}"
            )
        );
        assert_eq!(b.sessions.load(Ordering::Relaxed), sessions + 5);
        b.fail(Fault::Retry, 0);
        *b.open_answer.lock().expect("answer") = Some("1 0 client byebye\n".to_owned());
        DcapSource::new(&url, fast()).expect("after a goodbye");

        // A pool given as an IPv6 address in brackets, where none listens.
        *b.open_answer.lock().expect("answer") =
            Some("1 0 client connect [::1] 1 abc\n".to_owned());
        let e = DcapSource::new(&url, fast().retries(0)).expect_err("no pool");
        assert!(
            e.to_string()
                .starts_with("cannot connect to the dcap pool [::1]:1: "),
            "{e}"
        );

        // No door there: nothing listens on port 1.
        let url = "dcap://127.0.0.1:1/f.root";
        let e = DcapSource::new(url, fast().retries(0)).expect_err("no door");
        assert_eq!(e.kind(), ErrorKind::ConnectionRefused, "{e}");
        // The system's words in the middle.
        let said = e.to_string();
        assert!(
            said.starts_with("cannot connect to the dcap door 127.0.0.1:1: ")
                && said.ends_with(&format!(" (after 0 retries) for {url}")),
            "{said}"
        );
        // Not a dcap URL.
        let e = DcapSource::new("dcap:///pnfs/f.root", DcapOptions::new()).expect_err("no host");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            "\"dcap:///pnfs/f.root\" is not a dcap URL, [gsi]dcap://host[:port]/path: no door: \
             name its host"
        );
        server.check();
    }

    /// Transient faults are retried on a new session; broken answers are
    /// errors that say what was wrong, and nothing is read from them.
    #[test]
    #[expect(clippy::too_many_lines, reason = "every fault of the pool, in turn")]
    fn faults_are_retried_or_reported() {
        let server = server();
        let b = &server.behaviour;
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("fixture");
        let url = server.url(name);
        let one = at(100..300);
        let many = [at(10..20), at(1000..1200)];
        let pool = || format!("127.0.0.1:{}", b.pool_port.load(Ordering::Relaxed));
        let sessions = || b.sessions.load(Ordering::Relaxed);

        // A connection dropped while reading: read again on a new session.
        let src = DcapSource::new(&url, fast()).expect("open");
        b.fail(Fault::Drop, 1);
        assert_eq!(
            &src.read_at(one.clone()).expect("retried")[..],
            &bytes[100..300]
        );
        assert_eq!(sessions(), 2);
        b.fail(Fault::Drop, 1);
        let got = src.read_ranges(&many).expect("retried");
        assert_eq!(&got[1][..], &bytes[1000..1200]);
        assert_eq!(sessions(), 3);

        // Every attempt stalls: a timeout, after the retries.
        let timeout = Duration::from_millis(500);
        let src = DcapSource::new(&url, fast().timeout(timeout).retries(1)).expect("open");
        b.fail(Fault::Stall, usize::MAX);
        let before = sessions();
        let e = src.read_at(one.clone()).expect_err("stalls");
        assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "no answer from the dcap pool {} within 500ms (after 1 retries) for {url}",
                pool()
            )
        );
        assert_eq!(sessions(), before + 1);
        b.fail(Fault::Stall, 0);
        // A pool that sends a byte at a time: the timeout bounds the whole
        // answer.
        b.fail(Fault::Trickle, usize::MAX);
        let e = src.read_at(one.clone()).expect_err("trickles");
        assert_eq!(e.kind(), ErrorKind::TimedOut, "{e}");
        b.fail(Fault::Trickle, 0);

        // The pool fails every read: its message, after the retries.
        let src = DcapSource::new(&url, fast().retries(1)).expect("open");
        b.fail(Fault::Fail, usize::MAX);
        let before = sessions();
        let e = src.read_at(one.clone()).expect_err("fails");
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap pool {} failed the read: disk on fire (error 204) (after 1 retries) \
                 for {url}",
                pool()
            )
        );
        assert_eq!(sessions(), before + 1);
        let e = src.read_ranges(&many).expect_err("fails");
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap pool {} failed the vector read: disk on fire (error 204) \
                 (after 1 retries) for {url}",
                pool()
            )
        );
        b.fail(Fault::Fail, 0);

        // Broken answers: errors at once, not retried; the next read is on
        // a new session, and right.
        let src = DcapSource::new(&url, fast()).expect("open");
        let broken = [
            (
                Fault::Oversized,
                "sent a block of 204 bytes, with 200 left to send",
                false,
            ),
            (
                Fault::Oversized,
                "sent a block of 214 bytes, with 210 left to send",
                true,
            ),
            (
                Fault::HugeReply,
                "sent a reply of 1073741824 bytes (from 4 to 131072)",
                false,
            ),
            (
                Fault::WrongAck,
                "answered a read with code 6 to command 3, not 6 to 11",
                false,
            ),
            (
                Fault::WrongAck,
                "answered a vector read with code 6 to command 3, not 6 to 13",
                true,
            ),
        ];
        let check = |says: &str, e: std::io::Error| {
            assert_eq!(e.kind(), ErrorKind::InvalidData, "{says}");
            assert_eq!(e.to_string(), format!("the dcap pool {} {says}", pool()));
        };
        for (fault, says, vector) in broken {
            let before = sessions();
            b.fail(fault, 1);
            if vector {
                check(says, src.read_ranges(&many).expect_err(says));
            } else {
                check(says, src.read_at(one.clone()).expect_err(says));
            }
            assert_eq!(
                &src.read_at(one.clone()).expect("after")[..],
                &bytes[100..300]
            );
            assert_eq!(sessions(), before + 1, "{says}");
        }

        // A copy shorter than the pool said: the bytes that came, and why.
        b.fail(Fault::Short, 1);
        let e = src.read_at(one.clone()).expect_err("short");
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap pool {} sent 100 of the 200 bytes at 100: its copy of the file is \
                 shorter than the size it gave (damaged or replaced); ask the site to check it",
                pool()
            )
        );

        // Answers of the pool, byte by byte.
        let int = |v: i32| v.to_be_bytes().to_vec();
        let ack =
            |code: i32, cmd: i32, result: i32| [int(12), int(code), int(cmd), int(result)].concat();
        let data_header = [int(4), int(8)].concat();
        let raw: [(Vec<u8>, &str); 9] = [
            (int(0), "sent a reply of 0 bytes (from 4 to 131072)"),
            (int(-1), "sent a reply of -1 bytes (from 4 to 131072)"),
            (
                [int(8), int(6), int(11)].concat(),
                "sent a reply of 8 bytes to a read, too short",
            ),
            (
                [ack(6, 11, 0), int(4), int(7)].concat(),
                "sent code 7 where the data of a read starts",
            ),
            (
                [ack(6, 11, 0), data_header.clone(), int(0)].concat(),
                "sent a block of 0 bytes, with 200 left to send",
            ),
            (
                [ack(6, 11, 0), data_header.clone(), int(-2)].concat(),
                "sent a block of -2 bytes, with 200 left to send",
            ),
            (
                [
                    ack(6, 11, 0),
                    data_header.clone(),
                    int(200),
                    vec![7; 200],
                    int(-1),
                    ack(6, 11, 0),
                ]
                .concat(),
                "answered a read with code 6 to command 11, not 7 to 11",
            ),
            (
                [int(13), int(6), int(11), int(9), vec![0]].concat(),
                "failed the read:  (error 9)",
            ),
            (
                [int(16), int(6), int(11), int(9), vec![0, 5], b"xy".to_vec()].concat(),
                "failed the read: xy (error 9)",
            ),
        ];
        for (answer, says) in raw {
            *b.raw_answer.lock().expect("raw") = Some(answer);
            let e = src.read_at(one.clone()).expect_err(says);
            assert_eq!(
                e.to_string(),
                format!("the dcap pool {} {says}", pool()),
                "{says}"
            );
        }

        // The file changed between sessions: refused, not mixed.
        b.fail(Fault::Drop, 1);
        b.fail(Fault::Grown, 1);
        let e = src.read_at(one.clone()).expect_err("changed");
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        let len = bytes.len();
        assert_eq!(
            e.to_string(),
            format!(
                "{url} changed on the server while it was read ({} bytes, was {len})",
                len + 1
            )
        );
        // As it was before, it reads again.
        assert_eq!(&src.read_at(one).expect("again")[..], &bytes[100..300]);
        server.check();
    }

    /// A pool that sends fewer bytes than asked, as dCache does: a read
    /// ends its data early and says why in its `IOCMD_FIN`; a vector read
    /// sends its `IOCMD_FIN` where the bytes go on, which is read again a
    /// range at a time: the bytes, or what the pool said, never a wait for
    /// bytes that do not come.
    #[test]
    fn short_answers_say_why() {
        let server = server();
        let b = &server.behaviour;
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("fixture");
        let url = server.url(name);
        let one = at(100..300);
        let many = [at(10..20), at(1000..1200)];
        let pool = || format!("127.0.0.1:{}", b.pool_port.load(Ordering::Relaxed));
        let count = |n: &std::sync::atomic::AtomicUsize| n.load(Ordering::Relaxed);
        let src = DcapSource::new(&url, fast().retries(1)).expect("open");

        // A vector read ended after its first range, a disk that fails once
        // midway (its `IOCMD_FIN` within the bytes left, or longer), a mover
        // interrupted (`IOCMD_ACK` with -1): read again, a range at a time,
        // on a new session, at once (not after the 10 s of `fast`).
        let cases = [
            (Fault::ShortVector, many.to_vec()),
            (Fault::DiskError, many.to_vec()),
            (Fault::DiskError, vec![at(10..20), at(30..40)]),
            (Fault::Interrupted, many.to_vec()),
        ];
        for (fault, asked) in cases {
            let (sessions, singles, vectors) =
                (count(&b.sessions), count(&b.reads), count(&b.readvs));
            b.fail(fault, 1);
            let started = std::time::Instant::now();
            let got = src.read_ranges(&asked).expect("read again");
            assert!(started.elapsed() < Duration::from_secs(5), "{fault:?}");
            for (r, g) in asked.iter().zip(&got) {
                let r = usize::try_from(r.start.get()).expect("start")
                    ..usize::try_from(r.end.get()).expect("end");
                assert_eq!(&g[..], &bytes[r], "{fault:?}");
            }
            assert_eq!(count(&b.sessions), sessions + 1, "{fault:?}");
            assert_eq!(count(&b.reads), singles + 2, "{fault:?}");
            assert_eq!(count(&b.readvs), vectors + 1, "{fault:?}");
        }

        // A disk that keeps failing: the pool's words, after the retries; for
        // a vector read, with what started the reading again.
        b.fail(Fault::DiskError, usize::MAX);
        let e = src.read_at(one.clone()).expect_err("disk");
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap pool {} failed the read: FIN : SEEK_READ failed (IO not ok) (error 204) \
                 (after 1 retries) for {url}",
                pool()
            )
        );
        let e = src.read_ranges(&many).expect_err("disk").to_string();
        // The vector read was on a pool of its own, whose port is not known
        // here.
        let (head, tail) = (
            format!(
                "the dcap pool {} failed the read: FIN : SEEK_READ failed (IO not ok) (error 204) \
                 (reading again a range at a time, as the dcap pool 127.0.0.1:",
                pool()
            ),
            format!(
                " ended a vector read after 105 of its 210 bytes: FIN : READV failed (IO not ok) \
                 (error 204)) (after 1 retries) for {url}"
            ),
        );
        let port = e
            .strip_prefix(head.as_str())
            .and_then(|rest| rest.strip_suffix(tail.as_str()));
        assert!(port.is_some_and(|p| p.parse::<u16>().is_ok()), "{e}");
        b.fail(Fault::DiskError, 0);
        assert_eq!(&src.read_at(one).expect("after")[..], &bytes[100..300]);

        // Data shaped as the pool's end of a vector read (`IOCMD_FIN` to
        // `IOCMD_READV`, no error), in a block of its own, is read again a
        // range at a time, and right.
        let fin: Vec<u8> = [12_i32, 7, 13, 0]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        let file: Vec<u8> = [&fin[4..], &fin[4..], b"tail"].concat();
        let server = Server::start(vec![("fin.root".to_owned(), file.clone())]);
        server.behaviour.block.store(12, Ordering::Relaxed);
        let src = DcapSource::new(&server.url("fin.root"), fast()).expect("open");
        let got = src
            .read_ranges(&[at(0..12), at(12..28)])
            .expect("data like a FIN");
        assert_eq!(&got[0][..], &file[..12]);
        assert_eq!(&got[1][..], &file[12..]);
        let fb = &server.behaviour;
        assert_eq!(fb.reads.load(Ordering::Relaxed), 2);
        assert_eq!(fb.readvs.load(Ordering::Relaxed), 1);
        assert_eq!(fb.sessions.load(Ordering::Relaxed), 2);
        server.check();
    }

    /// Against a real dCache: `RHIZOID_DCAP_URL` names a directory of its
    /// anonymous `dcap://` door that holds the fixtures, as the CI job
    /// `dcache` seeds it (`tests/dcache/README.md`).
    /// Unset, these tests say so and pass.
    #[expect(clippy::print_stderr, reason = "says what is skipped")]
    mod dcache {
        use std::io::ErrorKind;
        use std::time::{Duration, Instant};

        use rhizoid_io::io::{DcapOptions, DcapSource, ReadAt};
        use rhizoid_io::{File, ReadOptions};

        use super::{FIXTURES, at, data, fingerprint, ranges};

        /// The fixture stored under a name that needs percent-encoding.
        const ODD_NAME: &str = "my run #1.root";
        /// The file `RHIZOID_DCAP_SHRINK` cuts short, and its sizes.
        const SHRINK: &str = "shrink.bin";
        const SHRINK_LEN: u64 = 300_001;
        const SHRUNK_LEN: u64 = 100_000;

        /// The directory's URL, or `None` (said) when it is not set.
        fn base(test: &str) -> Option<String> {
            if let Ok(url) = std::env::var("RHIZOID_DCAP_URL") {
                return Some(url.trim_end_matches('/').to_owned());
            }
            eprintln!(
                "{test}: skipped, RHIZOID_DCAP_URL is not set (a dcap:// directory of a real \
                 dCache holding the fixtures: see tests/dcache/README.md)"
            );
            None
        }

        /// The door (`host:port`) and directory of a directory's URL
        /// (`dcap://host:port/dir`, or `gsidcap://`), as the client's
        /// messages name them.
        fn door_and_dir(base: &str) -> (String, String) {
            let (door, dir) = base
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('/'))
                .expect("the URL is dcap://host:port/dir or gsidcap://host:port/dir");
            (door.to_owned(), dir.to_owned())
        }

        fn options() -> DcapOptions {
            DcapOptions::new()
                .backoff(Duration::from_millis(100))
                .timeout(Duration::from_secs(30))
        }

        /// Every fixture reads as it does locally: through `File::open_url`,
        /// whole, and in vector reads of more than 1024 ranges.
        #[test]
        fn fixtures_read_as_local_files() {
            let Some(base) = base("fixtures_read_as_local_files") else {
                return;
            };
            for (name, stored) in FIXTURES
                .iter()
                .map(|n| (*n, *n))
                .chain([("uproot_trees.root", ODD_NAME)])
            {
                let bytes = std::fs::read(data(name)).expect("fixture");
                let local =
                    fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
                let url = format!("{base}/{stored}");
                assert_eq!(
                    fingerprint(&File::open_url(&url, ReadOptions::new()).expect("open_url")),
                    local,
                    "{url}"
                );
                let src = DcapSource::new(&url, options()).expect("open");
                let len = src.len().expect("len");
                assert_eq!(len, u64::try_from(bytes.len()).expect("len"), "{url}");
                assert_eq!(&src.read_at(at(0..len)).expect("all")[..], &bytes[..]);
                let rs = ranges(len, 2500);
                let got = src
                    .read_ranges(&rs.iter().cloned().map(at).collect::<Vec<_>>())
                    .expect("vector read");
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
            let Some(base) = base("missing_files_are_named") else {
                return;
            };
            let url = format!("{base}/missing.root");
            let e = DcapSource::new(&url, options()).expect_err("missing");
            assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
            let (door, dir) = door_and_dir(&base);
            // dCache's words, code 2 and no errno.
            assert_eq!(
                e.to_string(),
                format!(
                    "the dcap door {door} cannot open /{dir}/missing.root: No such file or \
                     directory (error 2)"
                )
            );
        }

        /// The pool's copy cut short while it is read (`RHIZOID_DCAP_SHRINK`
        /// does it): dCache ends a vector read where the copy ends and sends
        /// its `IOCMD_FIN` where bytes were due. The client sees it and reads
        /// the ranges again one at a time on a new session, in the same
        /// attempt (no retry is allowed here), where the door refuses the
        /// copy, which the pool found broken when the first transfer ended
        /// (or the pool gives its new size): their words, with what
        /// started the reading again, at once, not a timeout.
        #[test]
        fn copies_cut_short_are_found_at_once() {
            let Some(base) = base("copies_cut_short_are_found_at_once") else {
                return;
            };
            let Ok(shrink) = std::env::var("RHIZOID_DCAP_SHRINK") else {
                eprintln!(
                    "copies_cut_short_are_found_at_once: skipped, RHIZOID_DCAP_SHRINK is not set \
                     (the path of a program that cuts the pool's copy of {SHRINK} to {SHRUNK_LEN} bytes)"
                );
                return;
            };
            let url = format!("{base}/{SHRINK}");
            let src = DcapSource::new(&url, options().retries(0)).expect("open");
            assert_eq!(src.len().expect("len"), SHRINK_LEN);
            src.read_ranges(&[at(0..10), at(200_000..200_100)])
                .expect("before");
            let status = std::process::Command::new(&shrink)
                .status()
                .expect("RHIZOID_DCAP_SHRINK runs");
            assert!(status.success(), "{shrink}: {status}");
            let started = Instant::now();
            let e = src
                .read_ranges(&[at(0..10), at(150_000..150_100), at(250_000..250_100)])
                .expect_err("cut short");
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{e}, after {:?}",
                started.elapsed()
            );
            // The pool marks the copy broken when the first transfer ends,
            // which may be after the client asks again: the door refuses
            // the copy, or the pool gives its new size.
            let (door, dir) = door_and_dir(&base);
            let said = e.to_string();
            let changed = format!(
                "{base}/{SHRINK} changed on the server while it was read ({SHRUNK_LEN} bytes, was \
                 {SHRINK_LEN}) ("
            );
            let refused = format!(
                "the dcap door {door} cannot open /{dir}/{SHRINK}: Failed to read the file, \
                 because file is Broken. (error 10004) ("
            );
            assert!(
                said.starts_with(&refused) || said.starts_with(&changed),
                "{said}"
            );
            assert!(
                said.contains("(reading again a range at a time, as the dcap pool ")
                    && said.ends_with(" ended a vector read after 10 of its 210 bytes)"),
                "{said}"
            );
        }

        /// `gsidcap://` (feature `dcap-gsi`): `RHIZOID_GSIDCAP_URL` names
        /// the same directory through dCache's GSI dcap door, and
        /// `RHIZOID_DCACHE_PKI` the credentials `tests/dcache/pki.sh` made
        /// for it: the authorities in `grid-security/certificates`, the
        /// proxy of the user gPlazma maps (`proxy.pem`), and two it
        /// refuses. Unset, these tests say so and pass.
        #[cfg(feature = "dcap-gsi")]
        mod gsi {
            use std::io::ErrorKind;
            use std::path::{Path, PathBuf};

            use rhizoid_io::io::{DcapOptions, DcapSource, ReadAt};
            use rhizoid_io::{File, ReadOptions};

            use super::super::{FIXTURES, at, data, fingerprint, ranges};
            use super::{ODD_NAME, door_and_dir, options};

            /// The directory's URL and the credentials' directory, or
            /// `None` (said) when the URL is not set.
            fn base(test: &str) -> Option<(String, PathBuf)> {
                let Ok(url) = std::env::var("RHIZOID_GSIDCAP_URL") else {
                    eprintln!(
                        "{test}: skipped, RHIZOID_GSIDCAP_URL is not set (a gsidcap:// \
                         directory of a real dCache holding the fixtures: see \
                         tests/dcache/README.md)"
                    );
                    return None;
                };
                let pki = std::env::var_os("RHIZOID_DCACHE_PKI")
                    .expect("RHIZOID_DCACHE_PKI names what tests/dcache/pki.sh made");
                Some((url.trim_end_matches('/').to_owned(), PathBuf::from(pki)))
            }

            /// Logging in with the proxy `proxy` of `pki`.
            fn with(pki: &Path, proxy: &str) -> DcapOptions {
                options()
                    .x509_proxy(pki.join(proxy))
                    .x509_cert_dir(pki.join("grid-security").join("certificates"))
            }

            /// Every fixture reads as it does locally, through
            /// `File::open_url` with the options and through the source,
            /// whole and in vector reads.
            #[test]
            fn fixtures_read_through_gsi() {
                let Some((base, pki)) = base("fixtures_read_through_gsi") else {
                    return;
                };
                for (name, stored) in FIXTURES
                    .iter()
                    .map(|n| (*n, *n))
                    .chain([("uproot_trees.root", ODD_NAME)])
                {
                    let bytes = std::fs::read(data(name)).expect("fixture");
                    let local =
                        fingerprint(&File::open(data(name), ReadOptions::new()).expect("local"));
                    let url = format!("{base}/{stored}");
                    let file =
                        File::open_url(&url, ReadOptions::new().dcap(with(&pki, "proxy.pem")))
                            .expect("open_url");
                    assert_eq!(fingerprint(&file), local, "{url}");
                    let src = DcapSource::new(&url, with(&pki, "proxy.pem")).expect("open");
                    let len = src.len().expect("len");
                    assert_eq!(len, u64::try_from(bytes.len()).expect("len"), "{url}");
                    assert_eq!(&src.read_at(at(0..len)).expect("all")[..], &bytes[..]);
                    let rs = ranges(len, 2500);
                    let got = src
                        .read_ranges(&rs.iter().cloned().map(at).collect::<Vec<_>>())
                        .expect("vector read");
                    for (r, g) in rs.iter().zip(&got) {
                        let want = &bytes[usize::try_from(r.start).expect("start")
                            ..usize::try_from(r.end).expect("end")];
                        assert_eq!(&g[..], want, "{url}: {r:?}");
                    }
                }
            }

            /// A file that is not there: the door's words, as on the plain
            /// door.
            #[test]
            fn missing_files_are_named_through_gsi() {
                let Some((base, pki)) = base("missing_files_are_named_through_gsi") else {
                    return;
                };
                let url = format!("{base}/missing.root");
                let e = DcapSource::new(&url, with(&pki, "proxy.pem")).expect_err("missing");
                assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
                let (door, dir) = door_and_dir(&base);
                assert_eq!(
                    e.to_string(),
                    format!(
                        "the dcap door {door} cannot open /{dir}/missing.root: No such file or \
                         directory (error 2)"
                    )
                );
            }

            /// A proxy of an authority dCache does not trust, and one of a
            /// user gPlazma does not map: refused, not retried, and said.
            #[test]
            fn logins_dcache_refuses_say_why() {
                let Some((base, pki)) = base("logins_dcache_refuses_say_why") else {
                    return;
                };
                let url = format!("{base}/root_tree.root");
                let (door, dir) = door_and_dir(&base);
                let refused = |proxy: &str| {
                    // Not retried: a retry would wait 20 s first.
                    let started = std::time::Instant::now();
                    let e = DcapSource::new(
                        &url,
                        with(&pki, proxy).backoff(std::time::Duration::from_secs(20)),
                    )
                    .expect_err(proxy);
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(10),
                        "{proxy}: retried"
                    );
                    (e.kind(), e.to_string())
                };
                // The authority: the door closes the connection once the
                // TLS handshake is done. The user: gPlazma's refusal, as
                // the door answers the open.
                assert_eq!(
                    [
                        refused("untrusted-proxy.pem"),
                        refused("unmapped-proxy.pem")
                    ],
                    [
                        (
                            ErrorKind::PermissionDenied,
                            format!(
                                "the dcap door {door}: it closed the connection after the TLS \
                                 handshake, before answering: it refused the login; check that \
                                 the proxy is valid (voms-proxy-info) and that the door trusts \
                                 its authority"
                            )
                        ),
                        (
                            ErrorKind::PermissionDenied,
                            format!(
                                "the dcap door {door} refused the client permission to open \
                                 /{dir}/root_tree.root: internalError : login failed (error 2); \
                                 the site may not map the client to a user (with gsidcap://, the \
                                 proxy's subject: voms-proxy-info -identity), or not let it open \
                                 the file: ask its administrators"
                            )
                        ),
                    ]
                );
            }
        }
    }
}

/// `gsidcap://` (feature `dcap-gsi`), against the test door made a GSI
/// door (`support/dcap_server.rs`), with the authority, proxy and host
/// certificates of `support/gsi_server.rs`.
#[cfg(feature = "dcap-gsi")]
mod gsi {
    use std::io::ErrorKind;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use rhizoid_io::io::{DcapOptions, DcapSource, FileOffset, ReadAt};

    use super::served::said;
    use super::support::dcap_server::{Fault, Server, gsi::decode};
    use super::support::gsi_server::{GsiServer, Pki, ServerCert};

    const NAME: &str = "my run #1.root";

    fn door(pki: &Pki) -> Server {
        let tree =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_tree.root");
        Server::start_gsi(
            vec![
                (NAME.to_owned(), b"0123456789".to_vec()),
                (
                    "root_tree.root".to_owned(),
                    std::fs::read(tree).expect("fixture"),
                ),
            ],
            pki.server.cert_pem(),
            &GsiServer::key_pem(),
        )
    }

    fn options(pki: &Pki) -> DcapOptions {
        DcapOptions::new()
            .backoff(Duration::from_millis(1))
            .timeout(Duration::from_secs(10))
            .x509_proxy(&pki.proxy)
            .x509_cert_dir(&pki.authorities)
    }

    fn at(r: std::ops::Range<u64>) -> std::ops::Range<FileOffset> {
        FileOffset::new(r.start)..FileOffset::new(r.end)
    }

    /// The certificates of a PEM file, in DER.
    fn certificates(path: &std::path::Path) -> Vec<Vec<u8>> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject as _;
        CertificateDer::pem_file_iter(path)
            .expect("PEM")
            .map(|c| c.expect("certificate").to_vec())
            .collect()
    }

    /// The door is spoken to as through libdcap's GSI tunnel: TLS in `enc`
    /// lines, the proxy's chain shown, no delegation, then the same lines
    /// as on a plain door, each a token of its own (the door checks the
    /// framing).
    #[test]
    fn files_are_read_through_gsi() {
        let pki = Pki::new("dcap-read", ServerCert::CommonName, false);
        let server = door(&pki);
        let src = DcapSource::new(&server.url(NAME), options(&pki)).expect("open");
        assert_eq!(src.len().expect("len"), 10);
        assert_eq!(&src.read_at(at(2..5)).expect("read")[..], b"234");
        let lines = server.behaviour.lines.lock().expect("lines").clone();
        assert_eq!(lines, said("gsidcap"));
        // The proxy, then the user's certificate, which issued it.
        let chains = server
            .behaviour
            .client_chains
            .lock()
            .expect("chains")
            .clone();
        assert_eq!(chains, [certificates(&pki.proxy)]);
        assert_eq!(chains[0].len(), 2);
        // The first token is a TLS record of the handshake (22), version
        // 3.x, holding a ClientHello (1).
        let tokens = server.behaviour.tokens.lock().expect("tokens").clone();
        let first = decode(&tokens[0]).expect("base64");
        assert_eq!((first[0], first[1], first[5]), (22, 3, 1));
        server.check();

        // Through `File::open_url`, with the options given.
        let file = rhizoid_io::File::open_url(
            &server.url("root_tree.root"),
            rhizoid_io::ReadOptions::new().dcap(options(&pki)),
        )
        .expect("a ROOT file over gsidcap://");
        assert!(file.keys().next().is_some());
        assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 2);
        server.check();
    }

    /// What the client refuses of the door's certificate ends the login,
    /// without a retry.
    #[test]
    fn doors_that_are_not_trusted_are_refused() {
        for kind in [
            ServerCert::OtherHost,
            ServerCert::Untrusted,
            ServerCert::Expired,
        ] {
            let pki = Pki::new(&format!("dcap-{kind:?}"), kind, false);
            let says = match kind {
                ServerCert::OtherHost => "the server's certificate (C=CH, O=rhizoid tests, \
                                          CN=xrootd/eos.example.org) is not for 127.0.0.1: it \
                                          names eos.example.org; open the file by a name the \
                                          certificate holds"
                    .to_owned(),
                ServerCert::Untrusted => format!(
                    "the signature of C=CH, O=rhizoid tests, CN=xrootd/127.0.0.1 does not check \
                     with the key of C=CH, O=rhizoid tests, CN=rhizoid test CA in {}",
                    pki.authorities.display()
                ),
                _ => "the server's certificate (C=CH, O=rhizoid tests, CN=xrootd/127.0.0.1) \
                      expired on 2020-01-01T00:00:00Z: check this computer's clock, or tell the \
                      server's administrators"
                    .to_owned(),
            };
            let server = door(&pki);
            let e = DcapSource::new(&server.url(NAME), options(&pki)).expect_err("refused");
            assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{kind:?}: {e}");
            assert_eq!(
                e.to_string(),
                format!(
                    "GSI login to the dcap door 127.0.0.1:{}: {says}",
                    server.port
                ),
                "{kind:?}"
            );
            assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 1);
        }
    }

    /// Without a proxy or authorities, nothing is sent; a door that does
    /// not speak GSI is named.
    #[test]
    fn logins_without_what_they_need_say_what_to_do() {
        let pki = Pki::new("dcap-missing", ServerCert::CommonName, false);
        let server = door(&pki);
        let door = format!("127.0.0.1:{}", server.port);
        let url = server.url(NAME);
        let fast = DcapOptions::new()
            .backoff(Duration::from_millis(1))
            .timeout(Duration::from_secs(10));
        let e = DcapSource::new(&url, fast.clone()).expect_err("no proxy");
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to the dcap door {door}: no X.509 proxy was given: name it with \
                 DcapOptions::x509_proxy, or start from DcapOptions::from_env() (make one with \
                 voms-proxy-init or grid-proxy-init)"
            )
        );
        let e = DcapSource::new(&url, fast.x509_proxy(&pki.proxy)).expect_err("no authorities");
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to the dcap door {door}: no directory of trusted authorities was \
                 given: name it with DcapOptions::x509_cert_dir, or install the grid's (IGTF) \
                 in /etc/grid-security/certificates and start from DcapOptions::from_env()"
            )
        );

        // A door that refuses the proxy says so once the handshake is done,
        // as TLS 1.3 does: refused, not retried.
        server
            .behaviour
            .refuse_client
            .store(true, Ordering::Relaxed);
        let e = DcapSource::new(&url, options(&pki)).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door}: it ended TLS (UnknownCA): check that the proxy is valid \
                 (voms-proxy-info) and that the door trusts its authority"
            )
        );
        assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 1);
        server
            .behaviour
            .refuse_client
            .store(false, Ordering::Relaxed);

        server.behaviour.fail(Fault::NotGsi, 1);
        let e = DcapSource::new(&url, options(&pki)).expect_err("not GSI");
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            format!(
                "GSI login to the dcap door {door}: the door sent \"0 0 server welcome 2 47\" \
                 where a GSI token (`enc <base64>`) was expected: is it a gsidcap door?"
            )
        );
        // The proxy and the authorities are read before the door is called:
        // the door saw the two last attempts only, none retried.
        assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 2);
        server.check();
    }

    /// dCache refuses a proxy by closing the connection, without an alert:
    /// that is a refusal, not a lost line to retry.
    #[test]
    fn doors_that_close_on_the_proxy_refuse_it() {
        let pki = Pki::new("dcap-silent", ServerCert::CommonName, false);
        let server = door(&pki);
        server
            .behaviour
            .refuse_client
            .store(true, Ordering::Relaxed);
        server.behaviour.fail(Fault::GsiSilentRefusal, usize::MAX);
        let e = DcapSource::new(&server.url(NAME), options(&pki)).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert!(
            e.to_string().ends_with(
                "it closed the connection after the TLS handshake, before answering: it \
                 refused the login; check that the proxy is valid (voms-proxy-info) and that \
                 the door trusts its authority"
            ),
            "{e}"
        );
        assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 1);
        server.check();
    }

    /// Tokens the door breaks are named, and not retried; tokens that are
    /// empty or cut records in two are read as dCache may send them.
    #[test]
    fn the_doors_tokens_are_checked() {
        let pki = Pki::new("dcap-tokens", ServerCert::CommonName, false);
        let server = door(&pki);
        let door = format!("127.0.0.1:{}", server.port);
        for (fault, says) in [
            (
                Fault::GsiBadBase64,
                "the door sent a GSI token that is not base64".to_owned(),
            ),
            (
                Fault::GsiLongToken,
                format!("a GSI token line longer than {} bytes", 1 << 20),
            ),
        ] {
            let before = server.behaviour.sessions.load(Ordering::Relaxed);
            server.behaviour.fail(fault, 1);
            let e = DcapSource::new(&server.url(NAME), options(&pki)).expect_err("broken");
            assert_eq!(e.kind(), ErrorKind::InvalidData, "{fault:?}: {e}");
            assert_eq!(
                e.to_string(),
                format!("GSI login to the dcap door {door}: {says}"),
                "{fault:?}"
            );
            assert_eq!(
                server.behaviour.sessions.load(Ordering::Relaxed),
                before + 1,
                "{fault:?}"
            );
        }

        server.behaviour.fail(Fault::GsiFragmented, usize::MAX);
        let src = DcapSource::new(&server.url(NAME), options(&pki)).expect("fragmented");
        assert_eq!(&src.read_at(at(2..5)).expect("read")[..], b"234");
        server.behaviour.fail(Fault::GsiFragmented, 0);

        // A token longer than TLS takes at once (4096 bytes): a comment of
        // the door as long as a line may be.
        server.behaviour.chatter.store(1, Ordering::Relaxed);
        server.behaviour.chatter_len.store(4096, Ordering::Relaxed);
        DcapSource::new(&server.url(NAME), options(&pki).retries(0)).expect("a long token");
        server.check();
    }

    /// A door that hangs up before the client showed its certificate is
    /// tried again; after, it refused the proxy, for good: in TLS 1.2,
    /// whose handshake goes on after the client's certificate, or once
    /// the login is done, before the door's first answer. After that
    /// answer, a lost line is tried again.
    #[test]
    fn doors_that_hang_up_refuse_the_proxy_once_it_is_shown() {
        let pki = Pki::new("dcap-hang-up", ServerCert::CommonName, false);
        let server = door(&pki);
        let door = format!("127.0.0.1:{}", server.port);
        let url = server.url(NAME);
        let refused = "it closed the connection after the TLS handshake, before answering: it \
                       refused the login; check that the proxy is valid (voms-proxy-info) and \
                       that the door trusts its authority";
        let login = format!("GSI login to the dcap door {door}");
        let lost = || {
            format!(
                "{login}: the door closed the connection during the TLS handshake (after 0 \
                 retries) for {url}"
            )
        };
        let cases = [
            // After the door's hello alone: in TLS 1.3 the client answers
            // it with a `ChangeCipherSpec`, its second token; in TLS 1.2,
            // with nothing.
            (vec![Fault::GsiHelloOnly], ErrorKind::UnexpectedEof, lost()),
            (
                vec![Fault::GsiTls12, Fault::GsiHelloOnly],
                ErrorKind::UnexpectedEof,
                lost(),
            ),
            // On the client's second hello, its second token, which does
            // not show the certificate either.
            (
                vec![Fault::GsiSecondHello, Fault::GsiHangUp(2)],
                ErrorKind::UnexpectedEof,
                lost(),
            ),
            (
                vec![Fault::GsiSecondHello, Fault::GsiCut(2)],
                ErrorKind::UnexpectedEof,
                format!(
                    "{login}: the door closed the connection inside a GSI token (after 0 \
                     retries) for {url}"
                ),
            ),
            // On the client's hello.
            (vec![Fault::GsiHangUp(1)], ErrorKind::UnexpectedEof, lost()),
            (
                vec![Fault::GsiCut(1)],
                ErrorKind::UnexpectedEof,
                format!(
                    "{login}: the door closed the connection inside a GSI token (after 0 \
                     retries) for {url}"
                ),
            ),
            // On its certificate, in TLS 1.2.
            (
                vec![Fault::GsiTls12, Fault::GsiHangUp(2)],
                ErrorKind::PermissionDenied,
                format!("{login}: {refused}"),
            ),
            (
                vec![Fault::GsiTls12, Fault::GsiCut(2)],
                ErrorKind::PermissionDenied,
                format!("{login}: {refused}"),
            ),
            // On the byte that says no delegation, in TLS 1.3.
            (
                vec![Fault::GsiHangUp(3)],
                ErrorKind::PermissionDenied,
                format!("the dcap door {door}: {refused}"),
            ),
            (
                vec![Fault::GsiCut(3)],
                ErrorKind::PermissionDenied,
                format!("the dcap door {door}: {refused}"),
            ),
        ];
        for (faults, kind, says) in cases {
            for fault in &faults {
                server.behaviour.fail(*fault, 1);
            }
            let before = server.behaviour.sessions.load(Ordering::Relaxed);
            let e = DcapSource::new(&url, options(&pki).retries(0)).expect_err("hung up");
            assert_eq!((e.kind(), e.to_string()), (kind, says), "{faults:?}");
            assert_eq!(
                server.behaviour.sessions.load(Ordering::Relaxed),
                before + 1,
                "{faults:?}"
            );
        }

        // Lost before the certificate was shown, the login is tried again;
        // a door that asks for a second hello is then logged in to.
        server.behaviour.fail(Fault::GsiSecondHello, 2);
        server.behaviour.fail(Fault::GsiHangUp(2), 1);
        let before = server.behaviour.sessions.load(Ordering::Relaxed);
        let src = DcapSource::new(&url, options(&pki).retries(1)).expect("tried again");
        assert_eq!(&src.read_at(at(2..5)).expect("read")[..], b"234");
        assert_eq!(
            server.behaviour.sessions.load(Ordering::Relaxed),
            before + 2
        );
        drop(src);

        // The door welcomes the client, then hangs up on its `open`.
        *server.behaviour.open_answer.lock().expect("answer") = Some(String::new());
        let e = DcapSource::new(&url, options(&pki).retries(0)).expect_err("lost");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::UnexpectedEof,
                format!("the dcap door {door} closed the connection (after 0 retries) for {url}")
            )
        );
        server.check();
    }

    /// An expired proxy is refused before the door is called.
    #[test]
    fn expired_proxies_are_refused() {
        let pki = Pki::new("dcap-expired-proxy", ServerCert::CommonName, true);
        let server = door(&pki);
        let e = DcapSource::new(&server.url(NAME), options(&pki)).expect_err("expired");
        assert_eq!(server.behaviour.sessions.load(Ordering::Relaxed), 0, "{e}");
        assert!(e.to_string().contains("expired"), "{e}");
    }
}
