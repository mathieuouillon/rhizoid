//! A small dCache for source tests, written from the dcap protocol as
//! libdcap (`dcap.c`, `dcap_read.c`, `passive.c`) and dCache's door and
//! mover (`DCapDoorInterpreterV3`, `DCapProtocol_3_nio`) speak it: a door
//! whose control line answers `hello` and `open` (with `connect`, as the
//! door of a passive pool does), and a pool per opened file, that checks
//! the session and challenge, then answers `IOCMD_SEEK`, `IOCMD_SEEK_READ`,
//! `IOCMD_READV` and `IOCMD_CLOSE`, sending data in blocks as dCache does.
//! Switchable faults: a door that rejects the client, chatters or sends a
//! line too long; a pool that drops the connection, stalls, fails a read,
//! sends too much, too little, a reply too long, or a file that changed.

#![allow(dead_code, reason = "each test file uses part of it")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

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
    /// The door sends comments and never answers `open`.
    Chatter,
    /// The door asks to retry the open.
    Retry,
    /// The pool closes the connection when asked to read.
    Drop,
    /// The pool does not answer reads.
    Stall,
    /// The pool fails reads, with a message.
    Fail,
    /// The pool sends a block larger than asked.
    Oversized,
    /// The pool sends fewer bytes than asked, then the end of the data.
    Short,
    /// The pool sends a reply that says it is 1 GiB long.
    HugeReply,
    /// The pool acknowledges another command.
    WrongAck,
    /// The pool says the file is 1 byte longer.
    Grown,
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
}

impl Behaviour {
    /// Makes `fault` happen `times` more times (`usize::MAX`: always; 0:
    /// no more).
    pub(crate) fn fail(&self, fault: Fault, times: usize) {
        let mut f = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        f.retain(|(x, _)| *x != fault);
        f.push((fault, times));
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
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let files: Arc<HashMap<String, Vec<u8>>> = Arc::new(files.into_iter().collect());
        let behaviour = Arc::new(Behaviour {
            block: AtomicUsize::new(1000),
            ..Behaviour::default()
        });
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

    /// The URL of `name`.
    pub(crate) fn url(&self, name: &str) -> String {
        format!("dcap://127.0.0.1:{}/{name}", self.port)
    }
}

fn decode(path: &str) -> String {
    let mut out = Vec::new();
    let mut b = path.bytes();
    while let Some(c) = b.next() {
        if c == b'%' {
            let h: Vec<u8> = b.by_ref().take(2).collect();
            let v = std::str::from_utf8(&h)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            out.push(v.expect("an escape"));
        } else {
            out.push(c);
        }
    }
    String::from_utf8(out).expect("utf-8")
}

/// One control line: hello, open, then whatever the client sends.
fn door(stream: TcpStream, files: &HashMap<String, Vec<u8>>, b: &Behaviour) {
    b.sessions.fetch_add(1, Ordering::Relaxed);
    let mut out = stream.try_clone().expect("clone");
    let mut lines = BufReader::new(stream).lines();
    let mut next = || {
        let line = lines.next()?.ok()?;
        b.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.clone());
        Some(line)
    };
    let Some(hello) = next() else { return };
    assert!(hello.starts_with("0 0 client hello "), "{hello}");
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
    assert_eq!(
        words.get(..4),
        Some(&["1", "0", "client", "open"][..]),
        "{open}"
    );
    let target = words[4].trim_matches('"');
    let path = target
        .strip_prefix("dcap://127.0.0.1/")
        .map(decode)
        .expect("a URL of this door");
    if b.now(Fault::Chatter) {
        for _ in 0..100 {
            let _ = out.write_all(b"1 1 client still thinking\n");
        }
        return;
    }
    if b.now(Fault::Retry) {
        let _ = out.write_all(b"1 0 client retry\n");
        return;
    }
    let Some(data) = files.get(&path) else {
        let _ = out.write_all(b"1 0 client failed 2 \"no such file or directory\" ENOENT\n");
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

/// Sends `bytes` as blocks of at most `block` bytes.
fn blocks(out: &mut Vec<u8>, bytes: &[u8], block: usize) {
    for chunk in bytes.chunks(block.max(1)) {
        out.extend_from_slice(&i32::try_from(chunk.len()).expect("block").to_be_bytes());
        out.extend_from_slice(chunk);
    }
}

fn slice(data: &[u8], at: i64, len: i64) -> &[u8] {
    let at = usize::try_from(at).expect("offset").min(data.len());
    let end = at
        .saturating_add(usize::try_from(len).expect("length"))
        .min(data.len());
    &data[at..end]
}

/// The pool's side: the session and challenge, then commands.
fn mover(mut conn: TcpStream, data: &[u8], b: &Behaviour) {
    let (Some(session), Some(len)) = (int(&mut conn), int(&mut conn)) else {
        return;
    };
    let mut challenge = vec![0u8; usize::try_from(len).expect("challenge")];
    if conn.read_exact(&mut challenge).is_err() || session != 1 || challenge != CHALLENGE.as_bytes()
    {
        return;
    }
    let size = i64::try_from(data.len()).expect("size") + i64::from(b.now(Fault::Grown));
    loop {
        let Some(len) = int(&mut conn) else { return };
        let mut body = vec![0u8; usize::try_from(len).expect("command")];
        if conn.read_exact(&mut body).is_err() {
            return;
        }
        let i32_at = |i: usize| i32::from_be_bytes(body[i..i + 4].try_into().expect("4"));
        let i64_at = |i: usize| i64::from_be_bytes(body[i..i + 8].try_into().expect("8"));
        let mut out = Vec::new();
        let block = b.block.load(Ordering::Relaxed);
        match i32_at(0) {
            IOCMD_SEEK => {
                assert_eq!((i64_at(4), i32_at(12)), (0, 2), "a seek to the end");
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
                    std::thread::sleep(Duration::from_secs(5));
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
                if cmd == IOCMD_SEEK_READ {
                    assert_eq!(i32_at(12), 0, "SEEK_SET");
                    let mut bytes = slice(data, i64_at(4), i64_at(16)).to_vec();
                    if b.now(Fault::Short) {
                        bytes.truncate(bytes.len() / 2);
                    }
                    if b.now(Fault::Oversized) {
                        bytes.extend_from_slice(b"more");
                        blocks(&mut out, &bytes, bytes.len());
                    } else {
                        blocks(&mut out, &bytes, block);
                    }
                    out.extend_from_slice(&(-1_i32).to_be_bytes());
                } else {
                    let count = usize::try_from(i32_at(4)).expect("count");
                    assert!(count <= 1024, "at most 1024 ranges");
                    assert_eq!(body.len(), 8 + 12 * count, "the command's length");
                    for k in 0..count {
                        let at = 8 + 12 * k;
                        let bytes = slice(data, i64_at(at), i64::from(i32_at(at + 8)));
                        blocks(&mut out, bytes, block);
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
