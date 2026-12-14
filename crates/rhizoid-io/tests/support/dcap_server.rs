//! A small dCache for source tests, written from the dcap protocol as
//! libdcap (`dcap.c`, `dcap_read.c`, `passive.c`) and dCache's door and
//! mover (`DCapDoorInterpreterV3`, `DCapProtocol_3_nio`) speak it: a door
//! whose control line answers `hello` and `open` (with `connect`, as the
//! door of a passive pool does), and a pool per opened file, that checks
//! the session and challenge, then answers `IOCMD_SEEK`, `IOCMD_SEEK_READ`,
//! `IOCMD_READV` and `IOCMD_CLOSE`, sending data in blocks as dCache does.
//! Switchable faults: a door that rejects the client, chatters, sends a
//! line too long or answers `open` with a given line; a pool that drops the
//! connection, stalls, trickles, fails a read, sends too much, too little
//! (and ends a vector read early, or fails its disk midway, as dCache
//! does), a reply too long, given bytes, or a file that changed. What the client
//! sends against the protocol is recorded, for [`Server::check`].
//!
//! With `dcap-gsi`, [`Server::start_gsi`] makes it a GSI door, as dCache's
//! (`javatunnel.DssSocket`, `SslEngineDssContext`, `ServerGsiEngine`) and
//! libdcap's `gssIoTunnel.c` speak it: TLS with a client certificate
//! required, every token a line `enc <base64>\n`; after the handshake one
//! record holding the delegation byte alone (`0`, none); then each control
//! line of the client one token of whole records. What breaks that framing
//! is recorded too.

#![allow(dead_code, reason = "each test file uses part of it")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

const IOCMD_SEEK: i32 = 3;
const IOCMD_CLOSE: i32 = 4;
const IOCMD_ACK: i32 = 6;
const IOCMD_FIN: i32 = 7;
const IOCMD_DATA: i32 = 8;
const IOCMD_SEEK_READ: i32 = 11;
const IOCMD_READV: i32 = 13;

/// The challenge the pool gives through the door, as base64.
pub(crate) const CHALLENGE: &str = "Y2hhbGxlbmdlLTE=";

/// What goes wrong.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The door rejects the client's hello.
    Reject,
    /// The door sends a line longer than libdcap reads.
    LongLine,
    /// The door asks to retry the open.
    Retry,
    /// The pool closes the connection when asked to read.
    Drop,
    /// The pool does not answer reads (until the client goes).
    Stall,
    /// The pool answers a read a byte at a time, every 20 ms.
    Trickle,
    /// The pool fails reads, with a message.
    Fail,
    /// The pool sends a block larger than asked.
    Oversized,
    /// The pool sends fewer bytes than asked, then the end of the data.
    Short,
    /// The pool ends a vector read after its first range: its `IOCMD_FIN`,
    /// without error, where the bytes go on, as dCache sends it when the
    /// other ranges are past the end of its copy.
    ShortVector,
    /// The pool's mover fails halfway through a vector read, as dCache
    /// answers then (its `catch`): `IOCMD_ACK` with -1 and the exception.
    Interrupted,
    /// The pool's disk fails halfway through a read, as dCache says it:
    /// half the bytes, the end of the data (a read only), then `IOCMD_FIN`
    /// with error 204.
    DiskError,
    /// The pool sends a reply that says it is 1 GiB long.
    HugeReply,
    /// The pool acknowledges another command.
    WrongAck,
    /// The pool says the file is 1 byte longer.
    Grown,
    /// The GSI door answers the handshake with a plain line.
    NotGsi,
    /// The GSI door answers the handshake with a token that is not base64.
    GsiBadBase64,
    /// The GSI door answers the handshake with a token line over 1 MiB.
    GsiLongToken,
    /// The GSI door refuses the client as dCache does: it closes the
    /// connection, without a TLS alert.
    GsiSilentRefusal,
    /// The GSI door sends an empty token before each answer, and the
    /// answer's records cut across two tokens.
    GsiFragmented,
    /// The GSI door speaks TLS 1.2 only, where the client's certificate
    /// goes before the handshake ends.
    GsiTls12,
    /// The GSI door takes keys on the curve P-384 only, which the client
    /// offers without a key: it asks for a second hello.
    GsiSecondHello,
    /// The GSI door's line ends after the first TLS record it sends, its
    /// hello, the client's answer to it read.
    GsiHelloOnly,
    /// The GSI door closes the line once it has read the client's n-th
    /// token, without answering it.
    GsiHangUp(usize),
    /// The same, after half a token line.
    GsiCut(usize),
}

/// What the server does and saw.
#[derive(Debug, Default)]
pub(crate) struct Behaviour {
    /// Faults, and how many more times each happens (`usize::MAX`: always).
    faults: Mutex<Vec<(Fault, usize)>>,
    /// The largest block of data the pool sends.
    pub(crate) block: AtomicUsize,
    /// Door connections (one per session).
    pub(crate) sessions: AtomicUsize,
    pub(crate) reads: AtomicUsize,
    pub(crate) readvs: AtomicUsize,
    /// The port of the latest pool.
    pub(crate) pool_port: AtomicU16,
    /// The lines the door read, in order.
    pub(crate) lines: Mutex<Vec<String>>,
    /// What the client did that breaks the protocol (see [`Server::check`]).
    violations: Mutex<Vec<String>>,
    /// Comment lines the door sends before it answers `open`, and their
    /// length with the newline.
    pub(crate) chatter: AtomicUsize,
    pub(crate) chatter_len: AtomicUsize,
    /// What the door answers to the next `open`, instead of `connect`.
    pub(crate) open_answer: Mutex<Option<String>>,
    /// What the pool answers to the next read, instead of the data; then
    /// it closes the connection.
    pub(crate) raw_answer: Mutex<Option<Vec<u8>>>,
    /// The URL scheme the door serves: `dcap`, or `gsidcap`.
    scheme: &'static str,
    /// The GSI door's TLS (feature `dcap-gsi`): 1.3, 1.2 for
    /// [`Fault::GsiTls12`], and 1.3 for [`Fault::GsiSecondHello`].
    #[cfg(feature = "dcap-gsi")]
    gsi: Option<[Arc<rustls::ServerConfig>; 3]>,
    /// The GSI door refuses the client's certificate.
    pub(crate) refuse_client: Arc<std::sync::atomic::AtomicBool>,
    /// The certificates each GSI client showed, in DER, the first first.
    pub(crate) client_chains: Mutex<Vec<Vec<Vec<u8>>>>,
    /// Each GSI client's tokens, as base64 lines without `enc `, in order
    /// (handshake, delegation, then control lines).
    pub(crate) tokens: Mutex<Vec<String>>,
}

impl Behaviour {
    /// Makes `fault` happen `times` more times (`usize::MAX`: always; 0:
    /// no more).
    pub(crate) fn fail(&self, fault: Fault, times: usize) {
        let mut f = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        f.retain(|(x, _)| *x != fault);
        f.push((fault, times));
    }

    fn violate(&self, what: String) {
        self.violations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(what);
    }

    /// Whether `fault` happens now; counts it down.
    fn now(&self, fault: Fault) -> bool {
        let mut f = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        match f.iter_mut().find(|(x, n)| *x == fault && *n > 0) {
            Some((_, n)) => {
                if *n != usize::MAX {
                    *n -= 1;
                }
                true
            }
            None => false,
        }
    }
}

/// The server: a door on a port of 127.0.0.1, serving files by name.
#[derive(Debug)]
pub(crate) struct Server {
    pub(crate) port: u16,
    pub(crate) behaviour: Arc<Behaviour>,
}

impl Server {
    pub(crate) fn start(files: Vec<(String, Vec<u8>)>) -> Self {
        Self::serve(
            files,
            Behaviour {
                block: AtomicUsize::new(1000),
                scheme: "dcap",
                ..Behaviour::default()
            },
        )
    }

    /// A GSI door (`gsidcap://`) with the certificate and key in PEM,
    /// requiring a client certificate.
    #[cfg(feature = "dcap-gsi")]
    pub(crate) fn start_gsi(files: Vec<(String, Vec<u8>)>, cert_pem: &str, key_pem: &str) -> Self {
        let refuse = Arc::default();
        Self::serve(
            files,
            Behaviour {
                block: AtomicUsize::new(1000),
                scheme: "gsidcap",
                gsi: Some(
                    [
                        (&rustls::version::TLS13, false),
                        (&rustls::version::TLS12, false),
                        (&rustls::version::TLS13, true),
                    ]
                    .map(|(version, p384)| {
                        gsi::config(cert_pem, key_pem, Arc::clone(&refuse), version, p384)
                    }),
                ),
                refuse_client: refuse,
                ..Behaviour::default()
            },
        )
    }

    fn serve(files: Vec<(String, Vec<u8>)>, behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let files: Arc<HashMap<String, Vec<u8>>> = Arc::new(files.into_iter().collect());
        let behaviour = Arc::new(behaviour);
        let b = Arc::clone(&behaviour);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (files, b) = (Arc::clone(&files), Arc::clone(&b));
                std::thread::spawn(move || door(stream, &files, &b));
            }
        });
        Self { port, behaviour }
    }

    /// Asserts that the client kept to the protocol, as far as the server
    /// saw.
    pub(crate) fn check(&self) {
        let v = self
            .behaviour
            .violations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert!(v.is_empty(), "the client broke the protocol: {v:?}");
    }

    /// The URL of `name`.
    pub(crate) fn url(&self, name: &str) -> String {
        format!("{}://127.0.0.1:{}/{name}", self.behaviour.scheme, self.port)
    }
}

fn decode(path: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut b = path.bytes();
    while let Some(c) = b.next() {
        if c == b'%' {
            let h: Vec<u8> = b.by_ref().take(2).collect();
            let v = std::str::from_utf8(&h)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            out.push(v?);
        } else {
            out.push(c);
        }
    }
    String::from_utf8(out).ok()
}

/// One door connection: plain, or GSI first.
fn door(stream: TcpStream, files: &HashMap<String, Vec<u8>>, b: &Arc<Behaviour>) {
    b.sessions.fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "dcap-gsi")]
    if let Some([tls13, tls12, p384]) = &b.gsi {
        let config = if b.now(Fault::GsiTls12) {
            tls12
        } else if b.now(Fault::GsiSecondHello) {
            p384
        } else {
            tls13
        };
        if let Some((lines, out)) = gsi::accept(stream, config, b) {
            talk(lines, out, files, b);
        }
        return;
    }
    let out = stream.try_clone().expect("clone");
    talk(BufReader::new(stream), out, files, b);
}

/// One control line: hello, open, then whatever the client sends.
fn talk(lines: impl BufRead, mut out: impl Write, files: &HashMap<String, Vec<u8>>, b: &Behaviour) {
    let mut lines = lines.lines();
    let mut next = || {
        let line = lines.next()?.ok()?;
        b.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.clone());
        Some(line)
    };
    let Some(hello) = next() else { return };
    if !hello.starts_with("0 0 client hello 0 0 2 47 12 \"rhizoid-") {
        b.violate(format!("a hello not as libdcap says it: {hello}"));
        return;
    }
    if b.now(Fault::Reject) {
        let _ = out.write_all(b"0 0 server reject 1 \"client version rejected\"\n");
        return;
    }
    if b.now(Fault::LongLine) {
        let _ = out.write_all(&[b'x'; 5000]);
        return;
    }
    let _ = out.write_all(b"0 0 server welcome 2 47\n");
    let Some(open) = next() else { return };
    let words: Vec<&str> = open.split(' ').collect();
    // The user's id last, on Unix.
    let words = match words.as_slice() {
        [rest @ .., uid] if uid.starts_with("-uid=") => rest,
        all => all,
    };
    let prefix = format!("\"{}://127.0.0.1/", b.scheme);
    let path = match words {
        [
            "1",
            "0",
            "client",
            "open",
            target,
            "r",
            _,
            "0",
            timeout,
            "-passive",
        ] if timeout.starts_with("-timeout=") => target
            .strip_prefix(prefix.as_str())
            .and_then(|t| t.strip_suffix('"'))
            .and_then(decode),
        _ => None,
    };
    let Some(path) = path else {
        b.violate(format!("an open not as libdcap sends it: {open}"));
        return;
    };
    for _ in 0..b.chatter.swap(0, Ordering::Relaxed) {
        let len = b.chatter_len.load(Ordering::Relaxed).max(19);
        let line = format!("2 1 client {}\n", "x".repeat(len - 12));
        let _ = out.write_all(line.as_bytes());
    }
    let scripted = b
        .open_answer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(line) = scripted {
        let _ = out.write_all(line.as_bytes());
        return;
    }
    if b.now(Fault::Retry) {
        let _ = out.write_all(b"1 0 client retry\n");
        return;
    }
    let Some(data) = files.get(&path) else {
        // As dCache's door says it to a read (`DCapDoorInterpreterV3`): code
        // 2, its message, and an empty errno.
        let _ = out.write_all(b"1 0 client failed 2 \"No such file or directory\" \n");
        return;
    };
    let pool = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = pool.local_addr().expect("addr").port();
    b.pool_port.store(port, Ordering::Relaxed);
    // A comment of the door, as dCache's `sendComment` sends, then where
    // the pool waits.
    let _ = out.write_all(b"1 1 client opened\n");
    let _ = out.write_all(format!("1 0 client connect 127.0.0.1 {port} {CHALLENGE}\n").as_bytes());
    if let Ok((conn, _)) = pool.accept() {
        mover(conn, data, b);
    }
    // The door's line stays open until the client goes.
    while next().is_some() {}
}

fn int(r: &mut impl Read) -> Option<i32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(i32::from_be_bytes(b))
}

fn ack(out: &mut Vec<u8>, code: i32, cmd: i32) {
    for v in [12, code, cmd, 0] {
        out.extend_from_slice(&i32::to_be_bytes(v));
    }
}

/// dCache's `code` (`IOCMD_ACK`, `IOCMD_FIN`) to `cmd` with an error
/// (204 is `ERROR_IO_DISK`) and its message.
fn reply_error(out: &mut Vec<u8>, code: i32, cmd: i32, error: i32, message: &str) {
    let len = i32::try_from(12 + 2 + message.len()).expect("len");
    for v in [len, code, cmd, error] {
        out.extend_from_slice(&i32::to_be_bytes(v));
    }
    out.extend_from_slice(&u16::try_from(message.len()).expect("message").to_be_bytes());
    out.extend_from_slice(message.as_bytes());
}

/// Sends `bytes` as blocks of at most `block` bytes.
fn blocks(out: &mut Vec<u8>, bytes: &[u8], block: usize) {
    for chunk in bytes.chunks(block.max(1)) {
        out.extend_from_slice(&i32::try_from(chunk.len()).expect("block").to_be_bytes());
        out.extend_from_slice(chunk);
    }
}

fn slice(data: &[u8], at: i64, len: i64) -> &[u8] {
    let at = usize::try_from(at).unwrap_or(usize::MAX).min(data.len());
    let end = at
        .saturating_add(usize::try_from(len).unwrap_or(0))
        .min(data.len());
    &data[at..end]
}

/// The pool's side: the session and challenge, then commands.
#[allow(
    clippy::too_many_lines,
    reason = "one command per arm, as the mover has them"
)]
fn mover(mut conn: TcpStream, data: &[u8], b: &Behaviour) {
    let (Some(session), Some(len)) = (int(&mut conn), int(&mut conn)) else {
        return;
    };
    let mut challenge = vec![0u8; usize::try_from(len).unwrap_or(0).min(4096)];
    if conn.read_exact(&mut challenge).is_err() || session != 1 || challenge != CHALLENGE.as_bytes()
    {
        b.violate(format!("session {session}, challenge {challenge:?}"));
        return;
    }
    let size = i64::try_from(data.len()).expect("size") + i64::from(b.now(Fault::Grown));
    loop {
        let Some(len) = int(&mut conn) else { return };
        let Some(len) = usize::try_from(len)
            .ok()
            .filter(|l| (4..=1 << 20).contains(l))
        else {
            b.violate(format!("a command of {len} bytes"));
            return;
        };
        let mut body = vec![0u8; len];
        if conn.read_exact(&mut body).is_err() {
            return;
        }
        // Past the end, zeros: a short command is a violation found below.
        let i32_at = |i: usize| {
            body.get(i..i + 4)
                .map_or(0, |b| i32::from_be_bytes(b.try_into().expect("4")))
        };
        let i64_at = |i: usize| {
            body.get(i..i + 8)
                .map_or(0, |b| i64::from_be_bytes(b.try_into().expect("8")))
        };
        let mut out = Vec::new();
        let block = b.block.load(Ordering::Relaxed);
        match i32_at(0) {
            IOCMD_SEEK => {
                if (len, i64_at(4), i32_at(12)) != (16, 0, 2) {
                    b.violate(format!("a seek other than to the end: {body:?}"));
                }
                for v in [20, IOCMD_ACK, IOCMD_SEEK, 0] {
                    out.extend_from_slice(&i32::to_be_bytes(v));
                }
                out.extend_from_slice(&size.to_be_bytes());
            }
            cmd @ (IOCMD_SEEK_READ | IOCMD_READV) => {
                if cmd == IOCMD_SEEK_READ {
                    b.reads.fetch_add(1, Ordering::Relaxed);
                } else {
                    b.readvs.fetch_add(1, Ordering::Relaxed);
                }
                if b.now(Fault::Drop) {
                    return;
                }
                if b.now(Fault::Stall) {
                    // Until the client goes.
                    let _ = conn.read_to_end(&mut Vec::new());
                    return;
                }
                if b.now(Fault::Trickle) {
                    ack(&mut out, IOCMD_ACK, cmd);
                    out.extend_from_slice(&4_i32.to_be_bytes());
                    out.extend_from_slice(&IOCMD_DATA.to_be_bytes());
                    out.extend_from_slice(&1_000_000_i32.to_be_bytes());
                    for byte in out.into_iter().chain(std::iter::repeat(0)) {
                        if conn.write_all(&[byte]).is_err() {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    return;
                }
                let raw = b
                    .raw_answer
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                if let Some(raw) = raw {
                    let _ = conn.write_all(&raw);
                    let _ = conn.read_to_end(&mut Vec::new());
                    return;
                }
                if b.now(Fault::Fail) {
                    let msg = b"disk on fire";
                    let len = i32::try_from(12 + 2 + msg.len()).expect("len");
                    for v in [len, IOCMD_ACK, cmd, 204] {
                        out.extend_from_slice(&i32::to_be_bytes(v));
                    }
                    out.extend_from_slice(&u16::try_from(msg.len()).expect("msg").to_be_bytes());
                    out.extend_from_slice(msg);
                    let _ = conn.write_all(&out);
                    continue;
                }
                if b.now(Fault::HugeReply) {
                    out.extend_from_slice(&(1_i32 << 30).to_be_bytes());
                    let _ = conn.write_all(&out);
                    return;
                }
                let answered = if b.now(Fault::WrongAck) {
                    IOCMD_SEEK
                } else {
                    cmd
                };
                ack(&mut out, IOCMD_ACK, answered);
                out.extend_from_slice(&4_i32.to_be_bytes());
                out.extend_from_slice(&IOCMD_DATA.to_be_bytes());
                let oversized = b.now(Fault::Oversized);
                if cmd == IOCMD_SEEK_READ {
                    if (len, i32_at(12)) != (24, 0) {
                        b.violate(format!("a read not from the start: {body:?}"));
                    }
                    let mut bytes = slice(data, i64_at(4), i64_at(16)).to_vec();
                    if b.now(Fault::Short) {
                        bytes.truncate(bytes.len() / 2);
                    }
                    if b.now(Fault::DiskError) {
                        bytes.truncate(bytes.len() / 2);
                        blocks(&mut out, &bytes, block);
                        out.extend_from_slice(&(-1_i32).to_be_bytes());
                        reply_error(
                            &mut out,
                            IOCMD_FIN,
                            cmd,
                            204,
                            "FIN : SEEK_READ failed (IO not ok)",
                        );
                        if conn.write_all(&out).is_err() {
                            return;
                        }
                        continue;
                    }
                    if oversized {
                        bytes.extend_from_slice(b"more");
                        blocks(&mut out, &bytes, bytes.len());
                    } else {
                        blocks(&mut out, &bytes, block);
                    }
                    out.extend_from_slice(&(-1_i32).to_be_bytes());
                } else {
                    let count = usize::try_from(i32_at(4)).unwrap_or(0);
                    if !(2..=1024).contains(&count) || len != 8 + 12 * count {
                        b.violate(format!("a vector read of {count} ranges in {len} bytes"));
                        return;
                    }
                    // The bytes of all ranges, in blocks that may cross from
                    // one range to the next (dCache's do not; libdcap takes
                    // them either way).
                    let mut bytes = Vec::new();
                    let short = b.now(Fault::ShortVector);
                    let disk_error = b.now(Fault::DiskError);
                    let interrupted = b.now(Fault::Interrupted);
                    for k in 0..count {
                        let at = 8 + 12 * k;
                        let size = i32_at(at + 8);
                        if size <= 0 || size > 8 << 20 {
                            b.violate(format!("a range of {size} bytes"));
                        }
                        bytes.extend_from_slice(slice(data, i64_at(at), i64::from(size)));
                        if short {
                            break;
                        }
                    }
                    if disk_error || interrupted {
                        bytes.truncate(bytes.len() / 2);
                        blocks(&mut out, &bytes, block);
                        if interrupted {
                            reply_error(
                                &mut out,
                                IOCMD_ACK,
                                cmd,
                                -1,
                                "java.lang.InterruptedException",
                            );
                        } else {
                            reply_error(
                                &mut out,
                                IOCMD_FIN,
                                cmd,
                                204,
                                "FIN : READV failed (IO not ok)",
                            );
                        }
                        if conn.write_all(&out).is_err() {
                            return;
                        }
                        continue;
                    }
                    if oversized {
                        bytes.extend_from_slice(b"more");
                        blocks(&mut out, &bytes, bytes.len());
                    } else {
                        blocks(&mut out, &bytes, block);
                    }
                }
                ack(&mut out, IOCMD_FIN, cmd);
            }
            IOCMD_CLOSE => {
                ack(&mut out, IOCMD_ACK, IOCMD_CLOSE);
                let _ = conn.write_all(&out);
                return;
            }
            other => {
                b.violate(format!("command {other}"));
                let msg = format!("Invalid mover command : {other}");
                let len = i32::try_from(12 + 2 + msg.len()).expect("len");
                for v in [len, IOCMD_ACK, 666, 9] {
                    out.extend_from_slice(&i32::to_be_bytes(v));
                }
                out.extend_from_slice(&u16::try_from(msg.len()).expect("msg").to_be_bytes());
                out.extend_from_slice(msg.as_bytes());
            }
        }
        if conn.write_all(&out).is_err() {
            return;
        }
    }
}

/// The GSI door's half: TLS over `enc` lines, as dCache's `DssSocket`.
#[cfg(feature = "dcap-gsi")]
pub(crate) mod gsi {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use rustls::pki_types::pem::PemObject as _;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
    use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
    use rustls::{
        DigitallySignedStruct, DistinguishedName, ServerConfig, ServerConnection, SignatureScheme,
    };

    use super::{Behaviour, Fault};

    const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    /// Base64 with padding, as Guava's `BaseEncoding.base64()`.
    fn encode(bytes: &[u8]) -> String {
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let mut b = [0u8; 3];
            b[..chunk.len()].copy_from_slice(chunk);
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(char::from(BASE64[((n >> (18 - 6 * i)) & 63) as usize]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// Strict base64 with padding, as Guava reads it.
    pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
        if !text.len().is_multiple_of(4) {
            return None;
        }
        let mut out = Vec::new();
        let last = (text.len() / 4).saturating_sub(1);
        for (i, chunk) in text.as_bytes().chunks(4).enumerate() {
            let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
            // At most two, in the last group only.
            if pad > 2 || (pad > 0 && i != last) {
                return None;
            }
            let mut n = 0u32;
            for &c in &chunk[..4 - pad] {
                n = (n << 6) | u32::try_from(BASE64.iter().position(|&b| b == c)?).ok()?;
            }
            n <<= 6 * pad;
            out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
        }
        Some(out)
    }

    /// Takes any client certificate the client signs with (the test checks
    /// the chain), unless told to refuse.
    #[derive(Debug)]
    struct AnyClient(Arc<rustls::crypto::CryptoProvider>, Arc<AtomicBool>);

    impl ClientCertVerifier for AnyClient {
        fn root_hint_subjects(&self) -> &[DistinguishedName] {
            &[]
        }

        fn verify_client_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _now: UnixTime,
        ) -> Result<ClientCertVerified, rustls::Error> {
            if self.1.load(Ordering::Relaxed) {
                return Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::UnknownIssuer,
                ));
            }
            Ok(ClientCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General(
                "the test door speaks TLS 1.3 only".to_owned(),
            ))
        }

        /// The signature checked with the key of the certificate, read
        /// here: rustls's own reading refuses a proxy's critical
        /// `ProxyCertInfo`.
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            use x509_cert::der::{Decode as _, Encode as _};
            let cert = x509_cert::Certificate::from_der(cert).expect("client certificate");
            let spki = cert
                .tbs_certificate()
                .subject_public_key_info()
                .to_der()
                .expect("key");
            rustls::crypto::verify_tls13_signature_with_raw_key(
                message,
                &rustls::pki_types::SubjectPublicKeyInfoDer::from(spki),
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    pub(super) fn config(
        cert_pem: &str,
        key_pem: &str,
        refuse: Arc<AtomicBool>,
        version: &'static rustls::SupportedProtocolVersion,
        p384: bool,
    ) -> Arc<ServerConfig> {
        let mut provider = rustls_graviola::default_provider();
        if p384 {
            provider
                .kx_groups
                .retain(|g| g.name() == rustls::NamedGroup::secp384r1);
        }
        let provider = Arc::new(provider);
        let certs = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .expect("certificate");
        let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).expect("key");
        let mut config = ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[version])
            .expect("versions")
            .with_client_cert_verifier(Arc::new(AnyClient(provider, refuse)))
            .with_single_cert(certs, key)
            .expect("server config");
        // In TLS 1.2 the door's hello and its certificate go in one record:
        // in short ones, the first holds the hello and not all the rest.
        if version.version == rustls::ProtocolVersion::TLSv1_2 {
            config.max_fragment_size = Some(256);
        }
        Arc::new(config)
    }

    /// Reads one `enc` token; `None` at the end, or for what is not one
    /// (recorded).
    fn token(lines: &mut impl BufRead, b: &Behaviour) -> Option<Vec<u8>> {
        let mut line = String::new();
        if lines.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let Some(text) = line.strip_suffix('\n').and_then(|l| l.strip_prefix("enc ")) else {
            b.violate(format!("not a GSI token line: {line:?}"));
            return None;
        };
        b.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(text.to_owned());
        let Some(bytes) = decode(text) else {
            b.violate(format!("a token that is not padded base64: {text:?}"));
            return None;
        };
        Some(bytes)
    }

    /// Sends what TLS has to send, as one token.
    fn flush(conn: &mut ServerConnection, out: &mut TcpStream) -> io::Result<()> {
        let mut records = Vec::new();
        while conn.wants_write() {
            conn.write_tls(&mut records)?;
        }
        if !records.is_empty() {
            out.write_all(format!("enc {}\n", encode(&records)).as_bytes())?;
        }
        Ok(())
    }

    /// The door's end of the tunnel: plaintext of whole tokens.
    pub(super) struct Inbound {
        lines: BufReader<TcpStream>,
        conn: Arc<Mutex<ServerConnection>>,
        plain: Vec<u8>,
        at: usize,
        b: Arc<Behaviour>,
    }

    impl Read for Inbound {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.at == self.plain.len() {
                let Some(token) = token(&mut self.lines, &self.b) else {
                    return Ok(0);
                };
                let mut conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
                conn.read_tls(&mut token.as_slice())?;
                conn.process_new_packets()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                self.plain.clear();
                self.at = 0;
                let _ = conn.reader().read_to_end(&mut self.plain);
                // dCache's `UnwrappingInputStream` takes a token without
                // data as the end.
                if self.plain.is_empty() {
                    self.b
                        .violate("a GSI token that holds no whole record of data".to_owned());
                    return Ok(0);
                }
                // libdcap sends each control line as one token: its first
                // line end is its last byte.
                if self.plain.iter().position(|&c| c == b'\n') != Some(self.plain.len() - 1) {
                    self.b.violate(format!(
                        "a GSI token that is not one control line: {:?}",
                        String::from_utf8_lossy(&self.plain)
                    ));
                    return Ok(0);
                }
            }
            let n = buf.len().min(self.plain.len() - self.at);
            buf[..n].copy_from_slice(&self.plain[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    /// Each write, one token.
    pub(super) struct Out {
        stream: TcpStream,
        conn: Arc<Mutex<ServerConnection>>,
        /// An empty token first, and the records cut across two tokens.
        fragment: bool,
    }

    impl Write for Out {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
            conn.writer().write_all(buf)?;
            if !self.fragment {
                flush(&mut conn, &mut self.stream)?;
                return Ok(buf.len());
            }
            let mut records = Vec::new();
            while conn.wants_write() {
                conn.write_tls(&mut records)?;
            }
            let (head, tail) = records.split_at(records.len() / 2);
            let text = format!("enc \nenc {}\nenc {}\n", encode(head), encode(tail));
            self.stream.write_all(text.as_bytes())?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Closes as a door does after its last answer: stops writing, then
    /// reads what the client still sends until it closes. Closing with
    /// unread data would reset the connection, and a reset may drop the
    /// answer before the client reads it.
    fn close_gently(out: &TcpStream, lines: &mut BufReader<TcpStream>) {
        let _ = out.shutdown(std::net::Shutdown::Write);
        let _ = lines
            .get_ref()
            .set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let _ = io::copy(lines, &mut io::sink());
    }

    /// Whether the door hangs up on the client's `n`-th token, as
    /// [`Fault::GsiHangUp`] and [`Fault::GsiCut`] say: it closes the line,
    /// gently, after half a token line or not.
    fn hangs_up(
        n: usize,
        out: &mut TcpStream,
        lines: &mut BufReader<TcpStream>,
        b: &Behaviour,
    ) -> bool {
        let cut = b.now(Fault::GsiCut(n));
        if !cut && !b.now(Fault::GsiHangUp(n)) {
            return false;
        }
        if cut {
            let _ = out.write_all(b"enc AAAA");
        }
        close_gently(out, lines);
        true
    }

    /// The handshake, then the delegation byte; the two ends of the
    /// tunnel, or `None` if the client went or broke the framing.
    pub(super) fn accept(
        stream: TcpStream,
        config: &Arc<ServerConfig>,
        b: &Arc<Behaviour>,
    ) -> Option<(BufReader<Inbound>, Out)> {
        let mut out = stream.try_clone().expect("clone");
        let mut lines = BufReader::new(stream);
        if b.now(Fault::NotGsi) {
            let _ = out.write_all(b"0 0 server welcome 2 47\n");
            close_gently(&out, &mut lines);
            return None;
        }
        let mut conn = ServerConnection::new(Arc::clone(config)).expect("TLS");
        let mut read = 0;
        while conn.is_handshaking() {
            let token = token(&mut lines, b)?;
            read += 1;
            if hangs_up(read, &mut out, &mut lines, b) {
                return None;
            }
            if b.now(Fault::GsiBadBase64) {
                let _ = out.write_all(b"enc @@@@\n");
                close_gently(&out, &mut lines);
                return None;
            }
            if b.now(Fault::GsiLongToken) {
                let long = format!("enc {}\n", "A".repeat((1 << 20) + 4));
                let _ = out.write_all(long.as_bytes());
                close_gently(&out, &mut lines);
                return None;
            }
            conn.read_tls(&mut token.as_slice()).ok()?;
            let processed = conn.process_new_packets();
            if processed.is_err() && b.now(Fault::GsiSilentRefusal) {
                // dCache closes with the client's next token unread, as the
                // TLS 1.3 client sends it without waiting: a reset. Waits
                // for it, so that the close is always one.
                if lines.buffer().is_empty() {
                    let inner = lines.get_ref();
                    let _ = inner.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let _ = inner.peek(&mut [0]);
                }
                return None;
            }
            if b.now(Fault::GsiHelloOnly) {
                let mut records = Vec::new();
                while conn.wants_write() {
                    conn.write_tls(&mut records).expect("records");
                }
                // A record: its type, version and length, then its bytes.
                let len = 5 + usize::from(u16::from_be_bytes([records[3], records[4]]));
                let hello = format!("enc {}\n", encode(&records[..len]));
                let _ = out.write_all(hello.as_bytes());
                close_gently(&out, &mut lines);
                return None;
            }
            // An alert to the client, or the next flight.
            flush(&mut conn, &mut out).ok()?;
            if processed.is_err() {
                close_gently(&out, &mut lines);
                return None;
            }
        }
        if let Some(chain) = conn.peer_certificates() {
            b.client_chains
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(chain.iter().map(|c| c.to_vec()).collect());
        }
        // The delegation byte, in a record of its own.
        let token = token(&mut lines, b)?;
        if hangs_up(read + 1, &mut out, &mut lines, b) {
            return None;
        }
        conn.read_tls(&mut token.as_slice()).ok()?;
        conn.process_new_packets().ok()?;
        let mut delegation = Vec::new();
        let _ = conn.reader().read_to_end(&mut delegation);
        if delegation != b"0" {
            b.violate(format!(
                "the first data after the handshake is {delegation:?}, not the byte 0 alone"
            ));
            return None;
        }
        let conn = Arc::new(Mutex::new(conn));
        Some((
            BufReader::new(Inbound {
                lines,
                conn: Arc::clone(&conn),
                plain: Vec::new(),
                at: 0,
                b: Arc::clone(b),
            }),
            Out {
                stream: out,
                conn,
                fragment: b.now(Fault::GsiFragmented),
            },
        ))
    }
}
