//! `dcap://` files: every fixture reads through `DcapSource` as it does
//! locally, against a test dCache that speaks the dcap protocol
//! (`support/dcap_server.rs`): single and vector reads in blocks, what
//! the client says to the door, transient faults retried on a new
//! session, and what is refused (a client not welcome, missing files,
//! hostile or broken answers, a file that changed, other dcap schemes).
//!
//! It is tested against this server, written from the protocol, and not
//! yet against a real dCache.

#![cfg(all(
    any(feature = "dcap", feature = "http", feature = "xrootd"),
    not(target_arch = "wasm32")
))]

mod support;

use rhizoid_io::File;

/// Schemes of dCache that are not read say why, and what to use.
#[test]
fn other_dcap_schemes_say_what_to_use() {
    let tail = "is not read, only plain dcap://; read the file over dcap:// if the door \
                takes it without authentication, or over root:// or https://";
    let cases = [
        (
            "gsidcap://door.example.org:22128/pnfs/run.root",
            format!(
                "\"gsidcap://door.example.org:22128/pnfs/run.root\": dcap with GSI \
                 authentication (an X.509 proxy) {tail}"
            ),
        ),
        (
            "ssldcap://door.example.org/pnfs/run.root",
            format!(
                "\"ssldcap://door.example.org/pnfs/run.root\": dcap over TLS with a password \
                 {tail}"
            ),
        ),
        (
            "krbdcap://door.example.org/pnfs/run.root",
            format!(
                "\"krbdcap://door.example.org/pnfs/run.root\": dcap with Kerberos \
                 authentication {tail}"
            ),
        ),
        (
            "telnetdcap://door.example.org/pnfs/run.root",
            format!(
                "\"telnetdcap://door.example.org/pnfs/run.root\": dcap with a password \
                 (libdcap's telnet tunnel) {tail}"
            ),
        ),
        (
            "dcaps://door.example.org/pnfs/run.root",
            "\"dcaps://door.example.org/pnfs/run.root\": dCache's client has no dcaps://; its \
             dcap over TLS is ssldcap://, which is not read; read the file over dcap://, \
             root:// or https://"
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
        let e = File::open_url(url).expect_err(url);
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{url}");
        assert_eq!(e.to_string(), says, "{url}");
    }
}

/// Without the `dcap` feature, a `dcap://` URL names it.
#[cfg(not(feature = "dcap"))]
#[test]
fn dcap_urls_name_their_feature() {
    let e = File::open_url("dcap://door.example.org/pnfs/run.root").expect_err("no feature");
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

    use rhizoid_io::File;
    use rhizoid_io::io::{DcapOptions, DcapSource, FileOffset, ReadAt};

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
        DcapOptions::default()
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
            let local = fingerprint(&File::open(data(name)).expect("local"));
            let url = server.url(name);
            assert_eq!(
                fingerprint(&File::open_url(&url).expect("open_url")),
                local,
                "{name} through File::open_url"
            );
            let source = DcapSource::with(&url, fast()).expect("dcap");
            assert_eq!(source.url(), url);
            assert_eq!(
                fingerprint(&File::from_source(source).expect("open")),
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

    /// What the client says to the door: libdcap's hello and a passive open
    /// of the file, named by its URL without the port.
    #[test]
    fn the_door_is_spoken_to_as_libdcap_does() {
        let server = Server::start(vec![("my run #1.root".to_owned(), b"0123456789".to_vec())]);
        let src = DcapSource::with(&server.url("my run #1.root"), fast()).expect("open");
        assert_eq!(src.len().expect("len"), 10);
        assert_eq!(&src.read_at(at(2..5)).expect("read")[..], b"234");
        let lines = server.behaviour.lines.lock().expect("lines").clone();
        assert_eq!(
            lines,
            [
                format!(
                    "0 0 client hello 0 0 2 47 12 \"rhizoid-{}\" -pid={}",
                    env!("CARGO_PKG_VERSION"),
                    std::process::id()
                ),
                "1 0 client open \"dcap://127.0.0.1/my%20run%20%231.root\" r 0.0.0.0 0 \
                 -timeout=10 -passive"
                    .to_owned(),
            ]
        );
        server.check();
    }

    #[test]
    fn vector_reads_return_the_bytes_asked() {
        let server = server();
        let name = "uproot_trees.root";
        let bytes = std::fs::read(data(name)).expect("fixture");
        let len = u64::try_from(bytes.len()).expect("len");
        let url = server.url(name);
        let src = DcapSource::with(&url, fast()).expect("open");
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
        let src = DcapSource::with(&server.url(name), fast()).expect("open");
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
        let src = DcapSource::with(&server.url("big.root"), fast()).expect("open");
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
        let e = DcapSource::with(&server.url("missing.root"), fast()).expect_err("missing");
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} cannot open /missing.root: no such file or directory \
                 (error 2, ENOENT)"
            )
        );
        // Through `File::open_url`, the URL is named.
        let url = server.url("missing.root");
        let e = File::open_url(&url).expect_err("missing");
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} cannot open /missing.root: no such file or directory \
                 (error 2, ENOENT) (in file `{url}`)"
            )
        );

        let url = server.url("root_tree.root");
        let refused = [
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
            let e = DcapSource::with(&url, fast()).expect_err(line);
            assert_eq!(e.kind(), kind, "{line}");
            assert_eq!(e.to_string(), format!("the dcap door {door} {says}"));
        }

        b.fail(Fault::Reject, 1);
        let e = DcapSource::with(&url, fast()).expect_err("rejected");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "the dcap door {door} did not welcome the client: \
                 0 0 server reject 1 \"client version rejected\""
            )
        );

        b.fail(Fault::LongLine, 1);
        let e = DcapSource::with(&url, fast()).expect_err("long");
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            format!("the dcap door {door} sent a line longer than 4096 bytes")
        );
        // A line of 4096 bytes, newline included, is read; and 62 lines of
        // other sessions with the door's comment make 63 passed over.
        b.chatter.store(62, Ordering::Relaxed);
        b.chatter_len.store(4096, Ordering::Relaxed);
        DcapSource::with(&url, fast()).expect("62 lines of chatter");
        // One more is too many.
        b.chatter.store(63, Ordering::Relaxed);
        let e = DcapSource::with(&url, fast()).expect_err("chatter");
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            format!("the dcap door {door} sent 64 lines and no answer to `open`")
        );

        // A door that asks to retry, or says goodbye, is retried, then given
        // up on: one session per attempt.
        let sessions = b.sessions.load(Ordering::Relaxed);
        b.fail(Fault::Retry, 1);
        let src = DcapSource::with(&url, fast()).expect("retried");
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
        let e = DcapSource::with(&url, fast().retries(2)).expect_err("retry");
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
        DcapSource::with(&url, fast()).expect("after a goodbye");

        // A pool given as an IPv6 address in brackets, where none listens.
        *b.open_answer.lock().expect("answer") =
            Some("1 0 client connect [::1] 1 abc\n".to_owned());
        let e = DcapSource::with(&url, fast().retries(0)).expect_err("no pool");
        assert!(
            e.to_string()
                .starts_with("cannot connect to the dcap pool [::1]:1: "),
            "{e}"
        );

        // No door there: nothing listens on port 1.
        let url = "dcap://127.0.0.1:1/f.root";
        let e = DcapSource::with(url, fast().retries(0)).expect_err("no door");
        assert_eq!(e.kind(), ErrorKind::ConnectionRefused, "{e}");
        // The system's words in the middle.
        let said = e.to_string();
        assert!(
            said.starts_with("cannot connect to the dcap door 127.0.0.1:1: ")
                && said.ends_with(&format!(" (after 0 retries) for {url}")),
            "{said}"
        );
        // Not a dcap URL.
        let e = DcapSource::new("dcap:///pnfs/f.root").expect_err("no host");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            "\"dcap:///pnfs/f.root\" is not a dcap URL, dcap://host[:port]/path: no door: \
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
        let src = DcapSource::with(&url, fast()).expect("open");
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
        let src = DcapSource::with(&url, fast().timeout(timeout).retries(1)).expect("open");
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
        let src = DcapSource::with(&url, fast().retries(1)).expect("open");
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
        let src = DcapSource::with(&url, fast()).expect("open");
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
            (Fault::Short, "sent 100 of the 200 bytes of a read", false),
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
}
