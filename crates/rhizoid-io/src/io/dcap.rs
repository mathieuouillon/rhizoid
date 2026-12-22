//! A `dcap://` source: dCache's own protocol (dcap) over TCP, in pure Rust
//! (no `libdcap`), as libdcap's client speaks it to a dCache door and pool.
//!
//! - The door's control line is text, one command per line: `<session>
//!   <command> <who> <verb> <arguments…>`. The client says `hello`, the
//!   door answers `welcome`; the client asks to `open` the file for
//!   reading, and the door answers `connect <host> <port> <challenge>`:
//!   the pool that holds the file waits there (dcap's passive mode, the
//!   one dCache's pools use), or `failed <code> "<message>" [errno]`.
//! - The client connects to the pool, sends its session number and the
//!   challenge, then binary commands, every integer big-endian and every
//!   command preceded by its length: `IOCMD_SEEK` to the end gives the
//!   size; `IOCMD_SEEK_READ` reads one range, `IOCMD_READV` several (at
//!   most 1024 at once, as libdcap sends). The pool acknowledges each
//!   command (`IOCMD_ACK`), sends the bytes as blocks with their length,
//!   and ends with `IOCMD_FIN`.
//! - Every answer is checked against the request: the command it answers,
//!   each block's length against what is left to send, the total. dCache
//!   ends a vector read early (a range past the end of its copy, a disk
//!   error) by sending its `IOCMD_FIN` where bytes were due: a block shaped
//!   as that answer has the ranges read again one at a time, whose answers
//!   say where they end, so the pool's words come back, not a timeout. Lines
//!   are at most 4096 bytes, replies at most 128 KiB, and a door that
//!   answers with other lines than the one awaited is given 64 of them.
//! - One request at a time on one connection: reads from many threads take
//!   turns. Transient failures (connection lost, a timeout, a pool error,
//!   a door that asks to retry) are retried on a new session, from the
//!   door, with exponential backoff. The file must not change meanwhile: a
//!   reopened file must have the size seen at first.
//! - The client says who it is as libdcap does: its process id, and on
//!   Unix its user's and group's ids (`-uid`, `-gid`), which a door uses
//!   as the owner of what is written, never to authorize.
//! - `gsidcap://` (feature `dcap-gsi`) authenticates the door's line with
//!   GSI, as dCache's GSI door (`DssSocket`, `ServerGsiEngine`) and
//!   libdcap's `gsiTunnel` speak it: see `dcap/gsi.rs`. The pool's line is
//!   the same as for `dcap://`, neither encrypted nor authenticated: the
//!   door gave the pool's challenge over the authenticated line.
//! - libdcap's other tunnels (`ssldcap://`, `krbdcap://`, `telnetdcap://`)
//!   are refused by `File::open_url`. No thread is started; dropping the
//!   source closes its two connections, which dCache takes as the end of
//!   the transfer.

use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::ops::Range;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use rhizoid_source::{FileOffset, ReadAt};
#[cfg(feature = "dcap-gsi")]
use std::path::PathBuf;

#[cfg(feature = "dcap-gsi")]
mod gsi;

/// The door's port of `dcap://` URLs that name none (libdcap's
/// `DEFAULT_DOOR_PORT`).
const DEFAULT_PORT: u16 = 22125;
/// The door's port of `gsidcap://` URLs that name none: dCache's
/// (`dcap.net.port.gsi`), which libdcap finds as `gsidcap` in
/// `/etc/services`.
#[cfg(feature = "dcap-gsi")]
const DEFAULT_GSI_PORT: u16 = 22128;
/// The session of this client on its control line: one file per line.
const SESSION: i32 = 1;
/// The longest control line read (libdcap's `MAXLINELEN`).
const MAX_LINE: usize = 4096;
/// Lines read while one answer is awaited before giving up.
const MAX_LINES: usize = 64;
/// The longest acknowledgement read: three integers and a message.
const MAX_REPLY: i32 = 128 << 10;
/// The most ranges in one `IOCMD_READV` (libdcap's `IOV_MAX`).
const MAX_READV: usize = 1024;
/// The most bytes asked by one range of a request.
const MAX_PIECE: u64 = 8 << 20;
/// The most bytes asked by one request.
const MAX_REQUEST: u64 = 16 << 20;

// Data channel commands and replies (`dcap_protocol.h`).
const IOCMD_SEEK: i32 = 3;
const IOCMD_ACK: i32 = 6;
const IOCMD_FIN: i32 = 7;
const IOCMD_DATA: i32 = 8;
const IOCMD_SEEK_READ: i32 = 11;
const IOCMD_READV: i32 = 13;
const IOCMD_SEEK_SET: i32 = 0;
const IOCMD_SEEK_END: i32 = 2;

/// How a dcap source connects, waits and retries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DcapOptions {
    retries: u32,
    backoff: Duration,
    timeout: Duration,
    #[cfg(feature = "dcap-gsi")]
    x509_proxy: Option<PathBuf>,
    #[cfg(feature = "dcap-gsi")]
    x509_cert_dir: Option<PathBuf>,
}

impl Default for DcapOptions {
    /// 3 retries from 100 ms, a 60 s timeout; no credentials.
    fn default() -> Self {
        Self {
            retries: 3,
            backoff: Duration::from_millis(100),
            timeout: Duration::from_secs(60),
            #[cfg(feature = "dcap-gsi")]
            x509_proxy: None,
            #[cfg(feature = "dcap-gsi")]
            x509_cert_dir: None,
        }
    }
}

impl DcapOptions {
    /// The default options: 3 retries from 100 ms, a 60 s timeout; no
    /// credentials.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The default options, with the grid's credentials where libdcap's GSI
    /// (Globus) finds them, looked for now and only here (feature
    /// `dcap-gsi`):
    ///
    /// - the grid's authorities: `X509_CERT_DIR`, then
    ///   `/etc/grid-security/certificates` if it is there;
    /// - the X.509 proxy: `X509_USER_PROXY`, then `/tmp/x509up_u<uid>` if
    ///   it is there and is not a link.
    ///
    /// `<uid>` is the user's effective id (on Unix; elsewhere the default
    /// proxy is not looked for).
    ///
    /// # Errors
    ///
    /// `NotFound` if a variable names a file or a directory that is not
    /// there, `InvalidInput` if `X509_CERT_DIR` names a file;
    /// `PermissionDenied` if the default proxy is a link.
    #[cfg(feature = "dcap-gsi")]
    pub fn from_env() -> io::Result<Self> {
        Self::default().with_env(
            &|name| std::env::var_os(name),
            super::xrootd_env::effective_uid(),
        )
    }

    /// These options, with what [`from_env`](Self::from_env) finds with
    /// `var` for the variables and `uid` for the user.
    #[cfg(feature = "dcap-gsi")]
    fn with_env(
        mut self,
        var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
        uid: Option<u32>,
    ) -> io::Result<Self> {
        let (dir, proxy) =
            super::xrootd_env::grid(var, uid, &["X509_CERT_DIR"], &["X509_USER_PROXY"])?;
        if dir.is_some() {
            self.x509_cert_dir = dir;
        }
        if proxy.is_some() {
            self.x509_proxy = proxy;
        }
        Ok(self)
    }

    /// The X.509 proxy that `gsidcap://` logs in with (feature
    /// `dcap-gsi`): a file of certificates and a key in PEM, as
    /// `voms-proxy-init` writes it, the user's own and readable by no one
    /// else. Its key must be RSA, of at least 2048 bits. None by default;
    /// [`from_env`](Self::from_env) finds the one libdcap would.
    #[cfg(feature = "dcap-gsi")]
    #[must_use]
    pub fn x509_proxy(mut self, path: impl Into<PathBuf>) -> Self {
        self.x509_proxy = Some(path.into());
        self
    }

    /// The directory of the grid's authorities, as grid sites install them
    /// (`/etc/grid-security/certificates`): certificates as `<hash>.0`,
    /// revocation lists as `<hash>.r0`. The door's certificate of a
    /// `gsidcap://` URL must be issued through them (feature `dcap-gsi`).
    /// None by default; [`from_env`](Self::from_env) finds the one libdcap
    /// would.
    #[cfg(feature = "dcap-gsi")]
    #[must_use]
    pub fn x509_cert_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.x509_cert_dir = Some(path.into());
        self
    }

    /// Retries after a transient failure. The default is 3.
    #[must_use]
    pub fn retries(mut self, n: u32) -> Self {
        self.retries = n;
        self
    }

    /// The first wait before a retry, doubled each time. The default is
    /// 100 ms.
    #[must_use]
    pub fn backoff(mut self, first: Duration) -> Self {
        self.backoff = first;
        self
    }

    /// How long to wait to connect, for each answer of the door and for
    /// the whole answer of the pool to each request (at most 16 MiB), at
    /// least 1 ms. It is also sent to the door, in whole seconds, as the
    /// time the open may take. A file staged from tape is opened when it is
    /// on disk: give the door the time that takes. The default is 60 s.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(Duration::from_millis(1));
        self
    }
}

/// A `dcap://host[:port]/path` URL, or `gsidcap://`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Url {
    /// `dcap`, or `gsidcap` (GSI on the door's line).
    scheme: &'static str,
    host: String,
    port: u16,
    /// What follows the host's `/`, as given.
    path: String,
}

impl Url {
    fn parse(url: &str) -> io::Result<Self> {
        let bad = |why: &str| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{url:?} is not a dcap URL, [gsi]dcap://host[:port]/path: {why}"),
            )
        };
        let (scheme, rest) = url
            .split_once("://")
            .ok_or_else(|| bad("the scheme is not dcap"))?;
        let (scheme, default_port) = if scheme.eq_ignore_ascii_case("dcap") {
            ("dcap", DEFAULT_PORT)
        } else if scheme.eq_ignore_ascii_case("gsidcap") {
            #[cfg(feature = "dcap-gsi")]
            {
                ("gsidcap", DEFAULT_GSI_PORT)
            }
            #[cfg(not(feature = "dcap-gsi"))]
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("{url:?}: gsidcap:// needs rhizoid-io's `dcap-gsi` feature"),
            ));
        } else {
            return Err(bad("the scheme is not dcap"));
        };
        let (authority, path) = rest.split_once('/').ok_or_else(|| bad("no path"))?;
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (host, after) = v6.split_once(']').ok_or_else(|| bad("no `]`"))?;
            let port = match after.strip_prefix(':') {
                None if after.is_empty() => None,
                None => return Err(bad("text after `]` that is not a port")),
                port => port,
            };
            (host, port)
        } else {
            match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            }
        };
        if host.is_empty() {
            return Err(bad("no door: name its host"));
        }
        if host.contains('@') {
            return Err(bad("a user name, which dcap does not take"));
        }
        if host.bytes().any(|b| b.is_ascii_whitespace() || b == b'"') {
            return Err(bad("blanks or quotes in the host"));
        }
        let port = match port {
            None => default_port,
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|&p| p != 0)
                .ok_or_else(|| bad("the port is not a number from 1 to 65535"))?,
        };
        if path.is_empty() {
            return Err(bad("no path"));
        }
        Ok(Self {
            scheme,
            host: host.to_owned(),
            port,
            path: path.to_owned(),
        })
    }

    /// `host` as it is written in a URL: an IPv6 address in brackets.
    fn host_in_url(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// The door: `host:port`, for connecting and for messages.
    fn endpoint(&self) -> String {
        format!("{}:{}", self.host_in_url(), self.port)
    }

    /// The file as the `open` command names it, as libdcap does
    /// (`get_url_string`): the URL without the port, its scheme as given
    /// (`gsidcap://` too), the path percent-encoded but for letters,
    /// digits, `-_.~/` (so it is one token of the line).
    fn to_open(&self) -> String {
        let mut path = String::with_capacity(self.path.len());
        for b in self.path.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
                path.push(char::from(b));
            } else {
                let _ = write!(path, "%{b:02X}");
            }
        }
        format!("{}://{}/{path}", self.scheme, self.host_in_url())
    }
}

/// Why an attempt failed: for good, or for now; or a vector read whose
/// answer cannot be told apart from the pool's end of it.
#[derive(Debug)]
enum Failure {
    Fatal(io::Error),
    Retry(io::Error),
    /// A block of a vector read that has the shape of the pool's
    /// `IOCMD_FIN` or `IOCMD_ACK` to it: dCache ends a vector read so when
    /// a range is past the end of its copy or its disk fails, without
    /// saying how much it sent. It may also be data that looks like one;
    /// `DcapSource::read_ranges` reads the ranges again one at a time,
    /// whose answers say where they end.
    Ambiguous(io::Error),
}

/// A socket error: data the client refused, or a refusal of the door's
/// GSI, is for good; the rest (a lost connection, a timeout) for now.
fn transport(e: io::Error) -> Failure {
    match e.kind() {
        io::ErrorKind::InvalidData
        | io::ErrorKind::OutOfMemory
        | io::ErrorKind::PermissionDenied => Failure::Fatal(e),
        _ => Failure::Retry(e),
    }
}

fn invalid(message: String) -> Failure {
    Failure::Fatal(io::Error::new(io::ErrorKind::InvalidData, message))
}

/// Connects to `endpoint`, trying each of its addresses.
fn connect(endpoint: &str, what: &str, timeout: Duration) -> Result<TcpStream, Failure> {
    let addrs = endpoint.to_socket_addrs().map_err(|e| {
        Failure::Retry(io::Error::new(
            e.kind(),
            format!("cannot find the dcap {what} {endpoint}: {e}"),
        ))
    })?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                stream.set_nodelay(true).map_err(transport)?;
                stream.set_write_timeout(Some(timeout)).map_err(transport)?;
                return Ok(stream);
            }
            Err(e) => last = e,
        }
    }
    Err(Failure::Retry(io::Error::new(
        last.kind(),
        format!("cannot connect to the dcap {what} {endpoint}: {last}"),
    )))
}

/// A line to the door or a pool, as a session speaks on it: what it reads,
/// what it sends, and when its reads end. A socket ([`Timed`], the GSI
/// tunnel); in fuzz builds, bytes in memory.
trait Wire: Read {
    /// Sends `bytes` (in one token of the GSI tunnel).
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// Ends the reads at `deadline`.
    fn set_deadline(&mut self, deadline: Instant);
}

/// A connection whose reads end at a deadline, so that a timeout bounds a
/// whole answer, not each piece of it (which a server sending a byte at a
/// time would make endless).
#[derive(Debug)]
struct Timed {
    stream: TcpStream,
    deadline: Instant,
}

impl Timed {
    fn new(stream: TcpStream, timeout: Duration) -> Self {
        Self {
            stream,
            deadline: Instant::now() + timeout,
        }
    }

    /// Reads without waiting, when the timeout could not be set: macOS
    /// refuses options on a socket shut both ways, as a reset leaves it
    /// (`EINVAL`), and the read then says what happened (the reset, or the
    /// end), as it would have with the timeout. A socket that would wait
    /// gives back `set_error`, rather than be read without a timeout, which
    /// could wait without end.
    fn read_now(&mut self, buf: &mut [u8], set_error: io::Error) -> io::Result<usize> {
        if self.stream.set_nonblocking(true).is_err() {
            return Err(set_error);
        }
        let read = self.stream.read(buf);
        // The read's news first: the line it says ended needs no mode.
        if let Err(e) = self.stream.set_nonblocking(false)
            && matches!(read, Ok(n) if n > 0)
        {
            return Err(e);
        }
        match read {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(set_error),
            other => other,
        }
    }
}

impl Wire for Timed {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stream.write_all(bytes)
    }

    fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = deadline;
    }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Err(e) = self.stream.set_read_timeout(Some(left)) {
            return self.read_now(buf, e);
        }
        self.stream.read(buf)
    }
}

/// The door's line, as the client reads and writes it: the socket, or the
/// GSI tunnel over it.
#[derive(Debug)]
enum Control {
    Plain(Timed),
    #[cfg(feature = "dcap-gsi")]
    Gsi(Box<gsi::Tunnel>),
}

impl Wire for Control {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(timed) => timed.send(bytes),
            #[cfg(feature = "dcap-gsi")]
            Self::Gsi(tunnel) => tunnel.send(bytes),
        }
    }

    fn set_deadline(&mut self, deadline: Instant) {
        match self {
            Self::Plain(timed) => timed.set_deadline(deadline),
            #[cfg(feature = "dcap-gsi")]
            Self::Gsi(tunnel) => tunnel.set_deadline(deadline),
        }
    }
}

impl Read for Control {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(timed) => timed.read(buf),
            #[cfg(feature = "dcap-gsi")]
            Self::Gsi(tunnel) => tunnel.read(buf),
        }
    }
}

/// A timeout says how long was waited; other socket errors pass.
fn waited(e: &io::Error, who: &str, timeout: Duration) -> io::Error {
    if matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("no answer from the dcap {who} within {timeout:?}"),
        )
    } else {
        io::Error::new(e.kind(), format!("the dcap {who}: {e}"))
    }
}

/// The words of a control line: split at blanks, but for what is between
/// double quotes, which are taken away.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_with(String::new);
            }
            ' ' | '\t' | '\r' | '\n' if !quoted => out.extend(word.take()),
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    out.extend(word);
    out
}

/// An answer of the door: `<session> <command> <who> <verb> <arguments…>`.
#[derive(Debug)]
struct Line {
    verb: String,
    args: Vec<String>,
    text: String,
}

/// The door's control line.
#[derive(Debug)]
struct Door<W = Control> {
    reader: BufReader<W>,
    endpoint: String,
    timeout: Duration,
}

impl<W: Wire> Door<W> {
    fn send(&mut self, line: &str) -> Result<(), Failure> {
        self.reader
            .get_mut()
            .send(line.as_bytes())
            .map_err(|e| transport(waited(&e, &format!("door {}", self.endpoint), self.timeout)))
    }

    /// Reads one line, at most [`MAX_LINE`] bytes.
    fn line(&mut self) -> Result<String, Failure> {
        let mut buf = Vec::new();
        let limit = u64::try_from(MAX_LINE).unwrap_or(u64::MAX);
        (&mut self.reader)
            .take(limit)
            .read_until(b'\n', &mut buf)
            .map_err(|e| transport(waited(&e, &format!("door {}", self.endpoint), self.timeout)))?;
        if buf.last() != Some(&b'\n') {
            return Err(if buf.len() >= MAX_LINE {
                invalid(format!(
                    "the dcap door {} sent a line longer than {MAX_LINE} bytes",
                    self.endpoint
                ))
            } else {
                Failure::Retry(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("the dcap door {} closed the connection", self.endpoint),
                ))
            });
        }
        Ok(String::from_utf8_lossy(&buf).trim_end().to_owned())
    }

    /// The next line of `session` whose verb is one of `verbs`; others
    /// (comments, other sessions, verbs libdcap passes over too) are passed
    /// over, [`MAX_LINES`] at most.
    fn answer(&mut self, session: i32, to: &str, verbs: &[&str]) -> Result<Line, Failure> {
        self.reader
            .get_mut()
            .set_deadline(Instant::now() + self.timeout);
        for _ in 0..MAX_LINES {
            let text = self.line()?;
            let mut w = words(&text).into_iter();
            let (Some(s), Some(_command), Some(_who), Some(verb)) =
                (w.next(), w.next(), w.next(), w.next())
            else {
                continue;
            };
            if s.parse::<i32>().ok() != Some(session) || !verbs.contains(&verb.as_str()) {
                continue;
            }
            return Ok(Line {
                verb,
                args: w.collect(),
                text,
            });
        }
        Err(invalid(format!(
            "the dcap door {} sent {MAX_LINES} lines and no answer to `{to}`",
            self.endpoint
        )))
    }
}

/// The pool's data connection.
#[derive(Debug)]
struct Pool<W = Timed> {
    reader: BufReader<W>,
    endpoint: String,
    timeout: Duration,
}

/// What `IOCMD_ACK` and `IOCMD_FIN` say: success, and what follows.
#[derive(Debug)]
struct Reply {
    code: i32,
    rest: Vec<u8>,
}

fn command_name(cmd: i32) -> &'static str {
    match cmd {
        IOCMD_SEEK => "seek",
        IOCMD_SEEK_READ => "read",
        IOCMD_READV => "vector read",
        _ => "command",
    }
}

impl<W: Wire> Pool<W> {
    /// Starts the time the answer to a request may take.
    fn arm(&mut self) {
        self.reader
            .get_mut()
            .set_deadline(Instant::now() + self.timeout);
    }

    fn io(&self, e: &io::Error) -> Failure {
        transport(waited(e, &format!("pool {}", self.endpoint), self.timeout))
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        self.reader.get_mut().send(bytes).map_err(|e| self.io(&e))
    }

    fn int(&mut self) -> Result<i32, Failure> {
        let mut b = [0u8; 4];
        self.reader.read_exact(&mut b).map_err(|e| self.io(&e))?;
        Ok(i32::from_be_bytes(b))
    }

    /// One reply block: its length, then that many bytes, the first four
    /// its code.
    fn reply(&mut self) -> Result<Reply, Failure> {
        let len = self.int()?;
        if !(4..=MAX_REPLY).contains(&len) {
            return Err(invalid(format!(
                "the dcap pool {} sent a reply of {len} bytes (from 4 to {MAX_REPLY})",
                self.endpoint
            )));
        }
        let mut body = vec![0u8; usize::try_from(len).unwrap_or(0)];
        self.reader.read_exact(&mut body).map_err(|e| self.io(&e))?;
        let Some((code, rest)) = body.split_first_chunk::<4>() else {
            return Err(invalid(format!(
                "the dcap pool {} sent an empty reply",
                self.endpoint
            )));
        };
        Ok(Reply {
            code: i32::from_be_bytes(*code),
            rest: rest.to_vec(),
        })
    }

    /// The `IOCMD_ACK` (`want`) or `IOCMD_FIN` of `cmd`; what follows its
    /// three integers.
    fn status(&mut self, want: i32, cmd: i32) -> Result<Vec<u8>, Failure> {
        let what = command_name(cmd);
        let r = self.reply()?;
        let field = |i: usize| {
            r.rest
                .get(i * 4..i * 4 + 4)
                .and_then(|b| <[u8; 4]>::try_from(b).ok())
                .map(i32::from_be_bytes)
        };
        let (Some(answers), Some(result)) = (field(0), field(1)) else {
            return Err(invalid(format!(
                "the dcap pool {} sent a reply of {} bytes to a {what}, too short",
                self.endpoint,
                r.rest.len() + 4
            )));
        };
        if r.code != want || answers != cmd {
            return Err(invalid(format!(
                "the dcap pool {} answered a {what} with code {} to command {answers}, \
                 not {want} to {cmd}",
                self.endpoint, r.code
            )));
        }
        let rest = r.rest.get(8..).unwrap_or_default();
        if result != 0 {
            // A message in Java's `writeUTF`: a 16-bit length, then the text.
            let text = rest
                .split_first_chunk::<2>()
                .map(|(n, text)| {
                    let n = usize::from(u16::from_be_bytes(*n));
                    String::from_utf8_lossy(text.get(..n).unwrap_or(text))
                })
                .unwrap_or_default();
            let e = io::Error::other(format!(
                "the dcap pool {} failed the {what}: {text} (error {result})",
                self.endpoint
            ));
            // dCache's codes for a request it cannot take (an invalid
            // command, a protocol violation) do not change on a retry; a
            // pool's other errors (a disk, a mover) may.
            return Err(if matches!(result, 9 | 44) {
                Failure::Fatal(e)
            } else {
                Failure::Retry(e)
            });
        }
        Ok(rest.to_vec())
    }

    /// The `IOCMD_DATA` that starts the bytes.
    fn data_header(&mut self, cmd: i32) -> Result<(), Failure> {
        let r = self.reply()?;
        if r.code != IOCMD_DATA {
            return Err(invalid(format!(
                "the dcap pool {} sent code {} where the data of a {} starts",
                self.endpoint,
                r.code,
                command_name(cmd)
            )));
        }
        Ok(())
    }

    /// Fills `out` with the blocks of a read (`IOCMD_SEEK_READ`), up to
    /// their end (`-1`); returns how many bytes came, fewer than asked when
    /// the pool ended early.
    fn read_blocks(&mut self, out: &mut [u8]) -> Result<usize, Failure> {
        let mut filled = 0;
        // Every turn fills one byte or more, or returns.
        loop {
            let n = self.int()?;
            if n == -1 {
                return Ok(filled);
            }
            let left = out.len() - filled;
            let size = usize::try_from(n).ok().filter(|&s| s > 0 && s <= left);
            let Some(size) = size else {
                return Err(self.bad_block(n, left));
            };
            let end = filled + size;
            if let Some(block) = out.get_mut(filled..end) {
                self.reader.read_exact(block).map_err(|e| self.io(&e))?;
            }
            filled = end;
        }
    }

    /// Fills `out` with the blocks of a vector read (`IOCMD_READV`), which
    /// has no end mark: dCache sends the ranges' bytes and then its
    /// `IOCMD_FIN`, also when it sent fewer (a range past the end of its
    /// copy, a disk error). A block shaped as that answer is
    /// [`Failure::Ambiguous`].
    fn readv_blocks(&mut self, out: &mut [u8]) -> Result<(), Failure> {
        let (mut filled, total) = (0, out.len());
        // Every turn fills one byte or more, or returns.
        while filled < total {
            let n = self.int()?;
            let left = total - filled;
            let Some(size) = usize::try_from(n).ok().filter(|&s| s > 0) else {
                return Err(self.bad_block(n, left));
            };
            if size > left {
                // Too long for data: the pool's answer, or an error.
                if n > MAX_REPLY {
                    return Err(self.bad_block(n, left));
                }
                let mut body = vec![0u8; size];
                self.reader.read_exact(&mut body).map_err(|e| self.io(&e))?;
                return Err(self
                    .ended(&body, filled, total)
                    .unwrap_or_else(|| self.bad_block(n, left)));
            }
            let end = filled + size;
            if let Some(block) = out.get_mut(filled..end) {
                self.reader.read_exact(block).map_err(|e| self.io(&e))?;
                if let Some(ended) = self.ended(block, filled, total) {
                    return Err(ended);
                }
            }
            filled = end;
        }
        Ok(())
    }

    /// A block of `n` bytes with `left` to send, refused.
    fn bad_block(&self, n: i32, left: usize) -> Failure {
        invalid(format!(
            "the dcap pool {} sent a block of {n} bytes, with {left} left to send",
            self.endpoint
        ))
    }

    /// Whether `body`, read as a block of a vector read after `filled` of
    /// `total` bytes, is the pool's end of it: `IOCMD_FIN` or `IOCMD_ACK`
    /// to `IOCMD_READV`, with no error and nothing after, or with an error
    /// and its message, as long as the block.
    fn ended(&self, body: &[u8], filled: usize, total: usize) -> Option<Failure> {
        let int = |i: usize| {
            body.get(i..i + 4)
                .and_then(|b| <[u8; 4]>::try_from(b).ok())
                .map(i32::from_be_bytes)
        };
        let (code, cmd, result) = (int(0)?, int(4)?, int(8)?);
        if !matches!(code, IOCMD_FIN | IOCMD_ACK) || cmd != IOCMD_READV {
            return None;
        }
        let why = if result == 0 {
            if body.len() != 12 {
                return None;
            }
            String::new()
        } else {
            let (n, text) = body.get(12..)?.split_first_chunk::<2>()?;
            if usize::from(u16::from_be_bytes(*n)) != text.len() {
                return None;
            }
            format!(": {} (error {result})", String::from_utf8_lossy(text))
        };
        Some(Failure::Ambiguous(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "the dcap pool {} ended a vector read after {filled} of its {total} bytes{why}",
                self.endpoint
            ),
        )))
    }

    /// The size of the file: a seek to its end.
    fn size(&mut self) -> Result<u64, Failure> {
        self.arm();
        let mut cmd = Vec::with_capacity(20);
        cmd.extend_from_slice(&16_i32.to_be_bytes());
        cmd.extend_from_slice(&IOCMD_SEEK.to_be_bytes());
        cmd.extend_from_slice(&0_i64.to_be_bytes());
        cmd.extend_from_slice(&IOCMD_SEEK_END.to_be_bytes());
        self.send(&cmd)?;
        let rest = self.status(IOCMD_ACK, IOCMD_SEEK)?;
        let at = rest
            .get(..8)
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map(i64::from_be_bytes);
        at.and_then(|at| u64::try_from(at).ok()).ok_or_else(|| {
            invalid(format!(
                "the dcap pool {} gave no size of the file: {at:?}",
                self.endpoint
            ))
        })
    }

    /// Reads `pieces` (offset, length) in one request.
    fn read(&mut self, pieces: &[(u64, usize)]) -> Result<Vec<Bytes>, Failure> {
        self.arm();
        let total = pieces.iter().map(|p| p.1).sum();
        let mut buf = BytesMut::zeroed(total);
        let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "a range too large");
        if let [(at, len)] = pieces {
            let at = i64::try_from(*at).map_err(|_| Failure::Fatal(too_big()))?;
            let len = i64::try_from(*len).map_err(|_| Failure::Fatal(too_big()))?;
            let mut cmd = Vec::with_capacity(28);
            cmd.extend_from_slice(&24_i32.to_be_bytes());
            cmd.extend_from_slice(&IOCMD_SEEK_READ.to_be_bytes());
            cmd.extend_from_slice(&at.to_be_bytes());
            cmd.extend_from_slice(&IOCMD_SEEK_SET.to_be_bytes());
            cmd.extend_from_slice(&len.to_be_bytes());
            self.send(&cmd)?;
            self.status(IOCMD_ACK, IOCMD_SEEK_READ)?;
            self.data_header(IOCMD_SEEK_READ)?;
            let filled = self.read_blocks(&mut buf)?;
            // A pool that ends early says why in its `IOCMD_FIN` (dCache's
            // disk errors), or not (a range that ends past the end of its
            // copy). A range that starts past it dCache reads from where the
            // copy was left, without an error: no range is asked past the
            // size the pool gave (`read_ranges`), and a session reopened
            // with another size is refused (`attempt`).
            self.status(IOCMD_FIN, IOCMD_SEEK_READ)?;
            if filled != buf.len() {
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "the dcap pool {} sent {filled} of the {} bytes at {at}: its copy of \
                         the file is shorter than the size it gave (damaged or replaced); ask \
                         the site to check it",
                        self.endpoint,
                        buf.len()
                    ),
                )));
            }
        } else {
            let count = i32::try_from(pieces.len()).map_err(|_| Failure::Fatal(too_big()))?;
            let mut cmd = Vec::with_capacity(12 + 12 * pieces.len());
            cmd.extend_from_slice(&(8 + 12 * count).to_be_bytes());
            cmd.extend_from_slice(&IOCMD_READV.to_be_bytes());
            cmd.extend_from_slice(&count.to_be_bytes());
            for &(at, len) in pieces {
                let at = i64::try_from(at).map_err(|_| Failure::Fatal(too_big()))?;
                let len = i32::try_from(len).map_err(|_| Failure::Fatal(too_big()))?;
                cmd.extend_from_slice(&at.to_be_bytes());
                cmd.extend_from_slice(&len.to_be_bytes());
            }
            self.send(&cmd)?;
            self.status(IOCMD_ACK, IOCMD_READV)?;
            self.data_header(IOCMD_READV)?;
            self.readv_blocks(&mut buf)?;
            self.status(IOCMD_FIN, IOCMD_READV)?;
        }
        let mut buf = buf.freeze();
        Ok(pieces.iter().map(|p| buf.split_to(p.1)).collect())
    }
}

/// A file open on a pool, with the door's line it was opened on. Dropped,
/// it closes both connections.
#[derive(Debug)]
struct Session {
    /// Held open: the door ends the transfer when it closes.
    _door: Door,
    pool: Pool,
    len: u64,
}

/// The user's and group's ids (real, as libdcap sends them: `getuid`,
/// `getgid`), on Unix; elsewhere none is sent (libdcap sends made-up
/// ones).
#[derive(Clone, Copy, Debug)]
struct Ids {
    ids: Option<(u32, u32)>,
}

impl Ids {
    #[cfg(unix)]
    fn of_process() -> Self {
        Self {
            ids: Some((
                rustix::process::getuid().as_raw(),
                rustix::process::getgid().as_raw(),
            )),
        }
    }

    #[cfg(not(unix))]
    fn of_process() -> Self {
        Self { ids: None }
    }

    /// ` -uid=<uid>`, or nothing.
    fn uid(self) -> String {
        self.ids
            .map(|(u, _)| format!(" -uid={}", u.cast_signed()))
            .unwrap_or_default()
    }

    /// ` -gid=<gid>`, or nothing.
    fn gid(self) -> String {
        self.ids
            .map(|(_, g)| format!(" -gid={}", g.cast_signed()))
            .unwrap_or_default()
    }
}

/// Says hello to the door, opens the file and connects to its pool.
fn open_session(url: &Url, options: &DcapOptions) -> Result<Session, Failure> {
    let endpoint = url.endpoint();
    // The credentials, before the door is called.
    #[cfg(feature = "dcap-gsi")]
    let login = match url.scheme {
        "gsidcap" => Some(gsi::Login::new(&url.host, options).map_err(|e| {
            Failure::Fatal(io::Error::new(
                e.kind(),
                format!("GSI login to the dcap door {endpoint}: {e}"),
            ))
        })?),
        _ => None,
    };
    let stream = connect(&endpoint, "door", options.timeout)?;
    let timed = Timed::new(stream, options.timeout);
    #[cfg(feature = "dcap-gsi")]
    let control = match login {
        Some(login) => Control::Gsi(Box::new(gsi::Tunnel::start(
            timed,
            login,
            &endpoint,
            options.timeout,
        )?)),
        None => Control::Plain(timed),
    };
    #[cfg(not(feature = "dcap-gsi"))]
    let control = Control::Plain(timed);
    let mut door = Door {
        reader: BufReader::new(control),
        endpoint,
        timeout: options.timeout,
    };
    let (host, port, challenge) = hello_and_open(&mut door, url)?;
    let pool_endpoint = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let stream = connect(&pool_endpoint, "pool", options.timeout)?;
    let mut pool = Pool {
        reader: BufReader::new(Timed::new(stream, options.timeout)),
        endpoint: pool_endpoint,
        timeout: options.timeout,
    };
    let len = pool_hello(&mut pool, &challenge)?;
    Ok(Session {
        _door: door,
        pool,
        len,
    })
}

/// Says hello to the door and asks it to open the file: the pool to
/// connect to, with its challenge.
fn hello_and_open<W: Wire>(
    door: &mut Door<W>,
    url: &Url,
) -> Result<(String, u16, String), Failure> {
    let endpoint = door.endpoint.clone();
    let ids = Ids::of_process();
    // As libdcap 2.47 says it (`sayHello`): version 2.47.12, and who we
    // are.
    door.send(&format!(
        "0 0 client hello 0 0 2 47 12 \"rhizoid-{}\"{} -pid={}{}\n",
        env!("CARGO_PKG_VERSION"),
        ids.uid(),
        std::process::id(),
        ids.gid(),
    ))?;
    let hello = door.answer(0, "hello", &["welcome", "reject", "failed"])?;
    if hello.verb != "welcome" {
        return Err(Failure::Fatal(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the dcap door {endpoint} did not welcome the client: {}",
                hello.text
            ),
        )));
    }
    let target = url.to_open();
    // Read only; the pool waits for the client (`-passive`); the user's id
    // last, as libdcap ends every command (`ascii_open_conversation`).
    door.send(&format!(
        "{SESSION} 0 client open \"{target}\" r 0.0.0.0 0 -timeout={} -passive{}\n",
        door.timeout.as_secs().max(1),
        ids.uid()
    ))?;
    open_answer(door, url)
}

/// Tells the pool the session and the door's `challenge`; the size of the
/// file.
fn pool_hello<W: Wire>(pool: &mut Pool<W>, challenge: &str) -> Result<u64, Failure> {
    let challenge_len = i32::try_from(challenge.len()).unwrap_or(i32::MAX);
    let mut hello = Vec::with_capacity(8 + challenge.len());
    hello.extend_from_slice(&SESSION.to_be_bytes());
    hello.extend_from_slice(&challenge_len.to_be_bytes());
    hello.extend_from_slice(challenge.as_bytes());
    pool.send(&hello)?;
    pool.size()
}

/// The door's answer to `open`: the pool to connect to, with its challenge.
fn open_answer<W: Wire>(door: &mut Door<W>, url: &Url) -> Result<(String, u16, String), Failure> {
    let endpoint = door.endpoint.clone();
    let line = door.answer(
        SESSION,
        "open",
        &["connect", "failed", "retry", "byebye", "shutdown"],
    )?;
    let arg = |i: usize| line.args.get(i).map(String::as_str);
    match line.verb.as_str() {
        "connect" => {
            let port = arg(1).and_then(|p| p.parse::<u16>().ok());
            match (arg(0), port, arg(2)) {
                (Some(host), Some(port), Some(challenge)) if port != 0 && !host.is_empty() => {
                    // A host may come in brackets, an IPv6 address as in a URL.
                    let host = host
                        .strip_prefix('[')
                        .and_then(|h| h.strip_suffix(']'))
                        .unwrap_or(host);
                    Ok((host.to_owned(), port, challenge.to_owned()))
                }
                _ => Err(invalid(format!(
                    "the dcap door {endpoint} named no pool to connect to: {}",
                    line.text
                ))),
            }
        }
        "failed" => {
            let code = arg(0).unwrap_or("?");
            let message = arg(1).unwrap_or("");
            let errno = arg(2);
            // dCache's door refuses a client permission (gPlazma maps no
            // user, bans one, or the open is not allowed) with code 2 too,
            // its message after `internalError : ` (`DCapDoorInterpreterV3`:
            // `PermissionDeniedCacheException` in `start`, `commandFailed`);
            // a missing file has no such prefix.
            let refused = errno.is_none() && code == "2" && message.starts_with("internalError : ");
            if refused {
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "the dcap door {endpoint} refused the client permission to open /{}: \
                         {message} (error {code}); the site may not map the client to a user \
                         (with gsidcap://, the proxy's subject: voms-proxy-info -identity), or \
                         not let it open the file: ask its administrators",
                        url.path
                    ),
                )));
            }
            let kind = match errno {
                // dCache's door says a file it cannot open for reading is
                // not there with code 2 and no errno.
                Some("ENOENT") => io::ErrorKind::NotFound,
                None if code == "2" => io::ErrorKind::NotFound,
                Some("EACCES" | "EPERM") => io::ErrorKind::PermissionDenied,
                Some("EISDIR") => io::ErrorKind::InvalidInput,
                _ => io::ErrorKind::Other,
            };
            let errno = errno.map(|e| format!(", {e}")).unwrap_or_default();
            Err(Failure::Fatal(io::Error::new(
                kind,
                format!(
                    "the dcap door {endpoint} cannot open /{}: {message} (error {code}{errno})",
                    url.path
                ),
            )))
        }
        "retry" | "byebye" | "shutdown" => Err(Failure::Retry(io::Error::other(format!(
            "the dcap door {endpoint} asked to try again: {}",
            line.text
        )))),
        _ => Err(invalid(format!(
            "the dcap door {endpoint} answered `open` with: {}",
            line.text
        ))),
    }
}

/// Runs `attempt` until it succeeds, fails for good, or the retries of
/// `options` run out, waiting longer each time.
fn retrying<T>(
    options: &DcapOptions,
    url: &str,
    mut attempt: impl FnMut() -> Result<T, Failure>,
) -> io::Result<T> {
    let mut wait = options.backoff;
    let mut n = 0;
    loop {
        match attempt() {
            Ok(v) => return Ok(v),
            // `read_ranges` reads an ambiguous vector read again: none
            // comes here, but one would be given up on, not repeated.
            Err(Failure::Fatal(e) | Failure::Ambiguous(e)) => return Err(e),
            Err(Failure::Retry(e)) if n == options.retries => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("{e} (after {n} retries) for {url}"),
                ));
            }
            Err(Failure::Retry(_)) => {
                n += 1;
                std::thread::sleep(wait);
                wait = wait.saturating_mul(2);
            }
        }
    }
}

/// A file served by a dCache door over dcap (`dcap://`, or `gsidcap://`
/// with the `dcap-gsi` feature), read with `IOCMD_SEEK_READ` and
/// `IOCMD_READV` on one pool connection.
///
/// - The source holds two connections, to the door and to the pool, until
///   it is dropped.
/// - The pool answers one request at a time: reads from many threads take
///   turns, and gain nothing from being many.
/// - A lost connection, a timeout, a pool's error or a door that asks to
///   retry is retried on a new session, from the door, with exponential
///   backoff ([`DcapOptions`]). The file must not change meanwhile: a file
///   reopened with another size is an error.
/// - A vector read whose answer cannot be told apart from the pool's end of
///   it (dCache ends one so where a range is past the end of its copy or
///   its disk fails) is read again on a new session, one request per range
///   (up to 1024), as are its retries: the bytes, or what the pool or door
///   said, at once rather than after the timeout.
///
/// Wrap it in [`Coalesce`](super::Coalesce) and
/// [`ReadCache`](super::ReadCache) for remote use: coalesced ranges and a
/// cache of the head and metadata, as for HTTP and XRootD; so
/// [`File::open_url`](crate::File::open_url) reads it. Only `open_url`
/// knows dCache's other schemes
/// (`krbdcap://` and the like), to refuse them.
#[derive(Debug)]
pub struct DcapSource {
    url: Url,
    given: String,
    options: DcapOptions,
    len: u64,
    /// The open session; none after a failure, until the next read.
    session: Mutex<Option<Session>>,
}

impl DcapSource {
    /// Opens `url` (`dcap://host[:port]/path`, port 22125 by default, or
    /// `gsidcap://`, port 22128) with `options`. This connects to
    /// the door and to the pool that holds the file, and keeps both
    /// connections until the source is dropped. A `gsidcap://` URL needs
    /// a proxy: the default options have none ([`DcapOptions::from_env`]
    /// finds it).
    ///
    /// # Errors
    ///
    /// - `InvalidInput` if the URL is not a `dcap://` or `gsidcap://` URL
    ///   with a host and a path (other schemes included);
    /// - `Unsupported` for `gsidcap://` without the `dcap-gsi` feature;
    /// - `PermissionDenied` if the door does not welcome the client, and
    ///   for `gsidcap://` if the door's certificate is not trusted, has
    ///   expired or names another host, or if the door refuses the proxy;
    /// - for `gsidcap://`, `NotFound` without a proxy or authorities, and
    ///   the errors of reading them;
    /// - when the door refuses to open the file, with its message:
    ///   `NotFound` (`ENOENT`, or code 2 and no errno, as dCache says a
    ///   file is not there), `PermissionDenied` (`EACCES`, `EPERM`, and
    ///   a client refused, as dCache says it of one the site does not map
    ///   to a user: code 2 and `internalError`),
    ///   `InvalidInput` (`EISDIR`), `Other` otherwise;
    /// - `InvalidData` for an answer that breaks the protocol;
    /// - network errors and timeouts, after the retries.
    pub fn new(url: &str, options: DcapOptions) -> io::Result<Self> {
        let parsed = Url::parse(url)?;
        let session = retrying(&options, url, || open_session(&parsed, &options))?;
        Ok(Self {
            url: parsed,
            given: url.to_owned(),
            options,
            len: session.len,
            session: Mutex::new(Some(session)),
        })
    }

    /// The URL, as given.
    pub fn url(&self) -> &str {
        &self.given
    }

    /// Reads `pieces` in one request on the session, opening one first if
    /// there is none. After a failure the session is closed: what it was
    /// in the middle of is not known.
    fn attempt(&self, pieces: &[(u64, usize)]) -> Result<Vec<Bytes>, Failure> {
        // A thread that panicked holding the session left it in an unknown
        // state: it is closed.
        let mut slot = self.session.lock().unwrap_or_else(|poisoned| {
            self.session.clear_poison();
            let mut slot = poisoned.into_inner();
            *slot = None;
            slot
        });
        if slot.is_none() {
            let session = open_session(&self.url, &self.options)?;
            if session.len != self.len {
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} changed on the server while it was read ({} bytes, was {})",
                        self.given, session.len, self.len
                    ),
                )));
            }
            *slot = Some(session);
        }
        let Some(session) = slot.as_mut() else {
            return Err(Failure::Retry(io::Error::other("no session")));
        };
        let done = session.pool.read(pieces);
        if done.is_err() {
            *slot = None;
        }
        done
    }

    /// Reads `pieces` one request each (single reads, whose answers say
    /// where they end), after a vector read of them that was `ambiguous`:
    /// its words are added to any failure.
    fn singly(&self, pieces: &[(u64, usize)], ambiguous: &str) -> Result<Vec<Bytes>, Failure> {
        let context = |e: io::Error| {
            io::Error::new(
                e.kind(),
                format!("{e} (reading again a range at a time, as {ambiguous})"),
            )
        };
        let mut out = Vec::with_capacity(pieces.len());
        for piece in pieces {
            match self.attempt(std::slice::from_ref(piece)) {
                Ok(bytes) => out.extend(bytes),
                Err(Failure::Retry(e)) => return Err(Failure::Retry(context(e))),
                Err(Failure::Fatal(e) | Failure::Ambiguous(e)) => {
                    return Err(Failure::Fatal(context(e)));
                }
            }
        }
        Ok(out)
    }
}

/// The requests that read some ranges.
#[derive(Debug)]
struct Plan {
    /// Pieces (offset, length) read by one request each.
    requests: Vec<Vec<(u64, usize)>>,
    /// For each range, its pieces, by their number in request order.
    owners: Vec<Range<usize>>,
}

/// Splits `ranges` into pieces of at most [`MAX_PIECE`] bytes, and the
/// pieces into requests of at most [`MAX_READV`] pieces and
/// [`MAX_REQUEST`] bytes.
fn plan(ranges: &[Range<u64>]) -> io::Result<Plan> {
    let mut requests: Vec<Vec<(u64, usize)>> = Vec::new();
    let mut owners = Vec::with_capacity(ranges.len());
    let (mut pieces, mut bytes) = (0usize, 0u64);
    for r in ranges {
        let first = pieces;
        let mut at = r.start;
        while at < r.end {
            let len = (r.end - at).min(MAX_PIECE);
            let fits = requests
                .last()
                .is_some_and(|q| q.len() < MAX_READV && bytes + len <= MAX_REQUEST);
            if !fits {
                requests.push(Vec::new());
                bytes = 0;
            }
            let size = usize::try_from(len).map_err(|_| io::Error::other("a range too large"))?;
            if let Some(q) = requests.last_mut() {
                q.push((at, size));
            }
            bytes += len;
            pieces += 1;
            at += len;
        }
        owners.push(first..pieces);
    }
    Ok(Plan { requests, owners })
}

impl ReadAt for DcapSource {
    fn len(&self) -> io::Result<u64> {
        Ok(self.len)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let mut out = self.read_ranges(std::slice::from_ref(&range))?;
        out.pop().ok_or_else(|| io::Error::other("no bytes read"))
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        let rs: Vec<Range<u64>> = ranges
            .iter()
            .map(|r| r.start.get()..r.end.get().max(r.start.get()))
            .collect();
        if let Some(r) = rs.iter().find(|r| r.end > self.len) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{r:?} is beyond the {} bytes of {}", self.len, self.given),
            ));
        }
        let Plan { requests, owners } = plan(&rs)?;
        let mut pieces = Vec::new();
        for request in &requests {
            // After an ambiguous vector read, the retries read the ranges
            // one at a time too.
            let mut ambiguous: Option<String> = None;
            pieces.extend(retrying(&self.options, &self.given, || {
                if let Some(why) = &ambiguous {
                    return self.singly(request, why);
                }
                match self.attempt(request) {
                    Err(Failure::Ambiguous(e)) => {
                        let why = e.to_string();
                        let done = self.singly(request, &why);
                        ambiguous = Some(why);
                        done
                    }
                    done => done,
                }
            })?);
        }
        owners
            .into_iter()
            .map(|own| match pieces.get(own.clone()) {
                Some([]) => Ok(Bytes::new()),
                Some([one]) => Ok(one.clone()),
                Some(many) => {
                    let mut out = BytesMut::new();
                    for p in many {
                        out.extend_from_slice(p);
                    }
                    Ok(out.freeze())
                }
                None => Err(io::Error::other("a piece was not read")),
            })
            .collect()
    }
}

/// Bytes in memory as a door's or a pool's line, for the fuzz target:
/// what the client sends goes nowhere, and the bytes end every read.
#[cfg(feature = "_fuzz")]
struct Replay<'a>(&'a [u8]);

#[cfg(feature = "_fuzz")]
impl Read for Replay<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

#[cfg(feature = "_fuzz")]
impl Wire for Replay<'_> {
    fn send(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn set_deadline(&mut self, _: Instant) {}
}

/// Fuzz entry: what a door and a pool send the client. The first two bytes
/// (big-endian) are how many of the rest the door sends, the pool sends
/// what is left. The door's bytes are read as the answers to `hello` and
/// `open` (and, with `dcap-gsi`, as GSI token lines); the pool's as the
/// answer to the session's hello, then to single and vector reads, until
/// one fails, as a session ends at its first failure.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_replies(data: &[u8]) {
    let Some((n, rest)) = data.split_first_chunk::<2>() else {
        return;
    };
    let n = usize::from(u16::from_be_bytes(*n)).min(rest.len());
    let (door_bytes, pool_bytes) = rest.split_at(n);
    #[cfg(feature = "dcap-gsi")]
    gsi::fuzz_tokens(door_bytes);
    let timeout = Duration::from_secs(1);
    let Ok(url) = Url::parse("dcap://door.example.org/pnfs/example.org/f.root") else {
        return;
    };
    let mut door = Door {
        reader: BufReader::new(Replay(door_bytes)),
        endpoint: url.endpoint(),
        timeout,
    };
    let _ = hello_and_open(&mut door, &url);
    let mut pool = Pool {
        reader: BufReader::new(Replay(pool_bytes)),
        endpoint: "pool.example.org:33115".to_owned(),
        timeout,
    };
    if pool_hello(&mut pool, "challenge").is_err() {
        return;
    }
    let requests: [&[(u64, usize)]; 4] = [
        &[(0, 64)],
        &[(0, 16), (100, 48)],
        &[(8, 1)],
        &[(0, 1), (1, 1), (2, 1)],
    ];
    for pieces in requests {
        if pool.read(pieces).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_parse_as_libdcap_reads_them() {
        let u =
            Url::parse("dcap://door.example.org/pnfs/example.org/data/run 1.root").expect("url");
        assert_eq!(u.endpoint(), "door.example.org:22125");
        assert_eq!(
            u.to_open(),
            "dcap://door.example.org/pnfs/example.org/data/run%201.root"
        );
        let u = Url::parse("DCAP://[::1]:3000//pnfs/f\"x\u{e9}.root").expect("v6");
        assert_eq!(u.endpoint(), "[::1]:3000");
        assert_eq!(u.to_open(), "dcap://[::1]//pnfs/f%22x%C3%A9.root");
        #[cfg(feature = "dcap-gsi")]
        {
            let u = Url::parse("GSIdcap://door.example.org/pnfs/f").expect("gsidcap");
            assert_eq!(u.endpoint(), "door.example.org:22128");
            assert_eq!(u.to_open(), "gsidcap://door.example.org/pnfs/f");
        }
        #[cfg(not(feature = "dcap-gsi"))]
        {
            let e = Url::parse("gsidcap://door.example.org/pnfs/f").expect_err("no feature");
            assert_eq!(e.kind(), io::ErrorKind::Unsupported);
            assert_eq!(
                e.to_string(),
                "\"gsidcap://door.example.org/pnfs/f\": gsidcap:// needs rhizoid-io's `dcap-gsi` \
                 feature"
            );
        }
        for (url, why) in [
            ("root://h//f", "the scheme is not dcap"),
            ("dcap://h", "no path"),
            ("dcap://h/", "no path"),
            ("dcap:///pnfs/f", "no door: name its host"),
            ("dcap://h:0/f", "the port is not a number from 1 to 65535"),
            ("dcap://h:x/f", "the port is not a number from 1 to 65535"),
            ("dcap://[::1/f", "no `]`"),
            ("dcap://[::1]junk/f", "text after `]` that is not a port"),
            ("dcap://me@door/f", "a user name, which dcap does not take"),
            ("dcap://do\"or/f", "blanks or quotes in the host"),
        ] {
            let e = Url::parse(url).expect_err(url);
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                e.to_string(),
                format!("{url:?} is not a dcap URL, [gsi]dcap://host[:port]/path: {why}")
            );
        }
    }

    #[test]
    fn ids_are_said_signed_as_libdcap_prints_them() {
        let ids = Ids {
            ids: Some((u32::MAX - 1, 20)),
        };
        assert_eq!(
            (ids.uid(), ids.gid()),
            (" -uid=-2".into(), " -gid=20".into())
        );
        let none = Ids { ids: None };
        assert_eq!((none.uid(), none.gid()), (String::new(), String::new()));
    }

    #[test]
    fn lines_split_into_words_with_quotes() {
        assert_eq!(
            words("1 0 client failed 2 \"no such  file\" ENOENT\r\n"),
            ["1", "0", "client", "failed", "2", "no such  file", "ENOENT"]
        );
        assert_eq!(words("  a \"\" b"), ["a", "", "b"]);
        assert_eq!(words("x\"y z\"w"), ["xy zw"]);
        assert_eq!(words(" \t "), Vec::<String>::new());
    }

    #[test]
    fn plans_split_large_ranges_and_batch_small_ones() {
        let Plan { requests, owners } =
            plan(&[0..10, 5..5, 20..(20 + 3 * MAX_PIECE)]).expect("plan");
        let sizes: Vec<Vec<usize>> = requests
            .iter()
            .map(|q| q.iter().map(|p| p.1).collect())
            .collect();
        let piece = usize::try_from(MAX_PIECE).expect("piece");
        assert_eq!(sizes, [vec![10, piece], vec![piece, piece]]);
        assert_eq!(owners, [0..1, 1..1, 1..4]);
        let many: Vec<Range<u64>> = (0..2500u64).map(|i| i * 10..i * 10 + 5).collect();
        let Plan { requests, owners } = plan(&many).expect("plan");
        assert_eq!(
            requests.iter().map(Vec::len).collect::<Vec<_>>(),
            [1024, 1024, 452]
        );
        assert_eq!(owners.len(), 2500);
    }

    /// `from_env` looks where libdcap's GSI (Globus) does: the variables,
    /// then the default proxy of the user; a variable that names nothing
    /// is an error.
    #[cfg(feature = "dcap-gsi")]
    #[test]
    fn the_environment_names_the_grids_credentials() {
        use std::collections::HashMap;
        use std::ffi::OsString;
        let dir = std::env::temp_dir().join(format!("rhizoid-dcap-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = dir.join("proxy");
        std::fs::write(&proxy, "x").expect("proxy");
        let env = |vars: &[(&str, &std::path::Path)]| {
            let vars: HashMap<String, OsString> = vars
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.as_os_str().to_owned()))
                .collect();
            DcapOptions::new().with_env(&|name| vars.get(name).cloned(), None)
        };
        let o = env(&[("X509_USER_PROXY", &proxy), ("X509_CERT_DIR", &dir)]).expect("env");
        assert_eq!(o.x509_proxy.as_deref(), Some(proxy.as_path()));
        assert_eq!(o.x509_cert_dir.as_deref(), Some(dir.as_path()));
        // XRootD's own names are not libdcap's.
        let o = env(&[("XrdSecGSIUSERPROXY", &proxy)]).expect("env");
        assert_eq!(o.x509_proxy, None);
        let missing = dir.join("missing");
        let e = env(&[("X509_USER_PROXY", &missing)]).expect_err("missing");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy {} (X509_USER_PROXY) does not exist: make one with voms-proxy-init \
                 or grid-proxy-init, or correct the variable",
                missing.display()
            )
        );
        let e = env(&[("X509_CERT_DIR", &proxy)]).expect_err("a file");
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn options_keep_what_they_are_given() {
        let o = DcapOptions::new()
            .retries(7)
            .backoff(Duration::from_millis(5))
            .timeout(Duration::ZERO);
        assert_eq!(o.retries, 7);
        assert_eq!(o.backoff, Duration::from_millis(5));
        assert_eq!(o.timeout, Duration::from_millis(1));
    }

    /// A line the peer reset reads as reset, or as its end once the reset
    /// was taken: macOS refuses to set the timeout of a socket a reset shut
    /// (`EINVAL`), and that error must not stand for the reset, which on a
    /// GSI door is its refusal.
    #[test]
    fn a_reset_line_reads_as_reset() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let mut client =
            TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        // Data the server has not read when it closes: a reset.
        client.write_all(b"unread").expect("write");
        let mut seen = [0; 6];
        while server.peek(&mut seen).expect("peek") < seen.len() {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(server);
        // The reset arrived, as the socket's pending error (taken here); the
        // read then finds the line ended.
        #[cfg(unix)]
        {
            let deadline = Instant::now() + Duration::from_secs(5);
            let reset = loop {
                if let Some(e) = client.take_error().expect("error") {
                    break e;
                }
                assert!(Instant::now() < deadline, "no reset within 5 s");
                std::thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(reset.kind(), io::ErrorKind::ConnectionReset, "{reset}");
        }
        let mut timed = Timed::new(client, Duration::from_secs(5));
        let read = timed.read(&mut [0; 8]);
        #[cfg(unix)]
        assert!(matches!(read, Ok(0)), "{read:?}");
        #[cfg(not(unix))]
        assert!(
            read.as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionReset),
            "{read:?}"
        );
    }

    /// A pool's line in memory: what it sends is read from `answer`, what
    /// the client sends is kept, and so is the last deadline set.
    #[derive(Default)]
    struct Script {
        answer: io::Cursor<Vec<u8>>,
        sent: Vec<u8>,
        deadline: Option<Instant>,
    }

    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.answer.read(buf)
        }
    }

    impl Wire for Script {
        fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.sent.extend_from_slice(bytes);
            Ok(())
        }

        fn set_deadline(&mut self, deadline: Instant) {
            self.deadline = Some(deadline);
        }
    }

    fn scripted(answer: Vec<u8>) -> Pool<Script> {
        Pool {
            reader: BufReader::new(Script {
                answer: io::Cursor::new(answer),
                ..Script::default()
            }),
            endpoint: "pool:1".to_owned(),
            timeout: Duration::from_secs(60),
        }
    }

    /// Integers as the pool sends them, big-endian.
    fn ints(values: &[i32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// A failure's kind, in a word, and its message.
    fn told(f: Failure) -> (&'static str, String) {
        match f {
            Failure::Fatal(e) => ("fatal", e.to_string()),
            Failure::Retry(e) => ("retry", e.to_string()),
            Failure::Ambiguous(e) => ("ambiguous", e.to_string()),
        }
    }

    #[test]
    fn commands_are_named_in_messages() {
        assert_eq!(
            [IOCMD_SEEK, IOCMD_SEEK_READ, IOCMD_READV, IOCMD_DATA].map(command_name),
            ["seek", "read", "vector read", "command"]
        );
    }

    #[test]
    fn a_door_in_brackets_may_have_no_port() {
        let u = Url::parse("dcap://[::1]/pnfs/f").expect("v6 without a port");
        assert_eq!(u.endpoint(), "[::1]:22125");
    }

    /// A vector read is asked in one command, its length counted in, and
    /// its answer read in blocks whose last one ends where the bytes do;
    /// the time the answer may take starts with the request.
    #[test]
    fn a_vector_read_is_asked_and_read_as_dcache_answers_it() {
        let mut answer = ints(&[12, IOCMD_ACK, IOCMD_READV, 0]);
        answer.extend(ints(&[4, IOCMD_DATA]));
        answer.extend(ints(&[5]));
        answer.extend(b"abcde");
        answer.extend(ints(&[12, IOCMD_FIN, IOCMD_READV, 0]));
        let mut pool = scripted(answer);
        let before = Instant::now();
        let got = pool.read(&[(0, 2), (10, 3)]).map_err(told).expect("read");
        assert_eq!(
            got,
            vec![Bytes::from_static(b"ab"), Bytes::from_static(b"cde")]
        );
        let mut asked = ints(&[8 + 12 * 2, IOCMD_READV, 2]);
        asked.extend(0_i64.to_be_bytes());
        asked.extend(2_i32.to_be_bytes());
        asked.extend(10_i64.to_be_bytes());
        asked.extend(3_i32.to_be_bytes());
        let script = pool.reader.get_ref();
        assert_eq!(script.sent, asked);
        let deadline = script.deadline.expect("a deadline");
        assert!(deadline >= before + pool.timeout);
    }

    /// A block longer than what is left of a read is refused, after other
    /// blocks too; in a vector read, one that is the pool's end of it is
    /// told as such.
    #[test]
    fn blocks_longer_than_what_is_left_are_refused() {
        let mut answer = ints(&[4]);
        answer.extend(b"abcd");
        answer.extend(ints(&[8]));
        answer.extend([0xFF; 8]);
        let mut out = [0; 8];
        let e = scripted(answer)
            .read_blocks(&mut out)
            .err()
            .expect("too long");
        assert_eq!(
            told(e),
            (
                "fatal",
                "the dcap pool pool:1 sent a block of 8 bytes, with 4 left to send".to_owned()
            )
        );

        let mut answer = ints(&[4]);
        answer.extend(b"abcd");
        answer.extend(ints(&[12, IOCMD_FIN, IOCMD_READV, 0]));
        let mut out = [0; 8];
        let e = scripted(answer)
            .readv_blocks(&mut out)
            .err()
            .expect("ended");
        assert_eq!(
            told(e),
            (
                "ambiguous",
                "the dcap pool pool:1 ended a vector read after 4 of its 8 bytes".to_owned()
            )
        );
    }

    /// Only `IOCMD_FIN` or `IOCMD_ACK` to `IOCMD_READV` ends a vector read.
    #[test]
    fn only_the_answer_to_a_vector_read_ends_it() {
        let pool = scripted(Vec::new());
        let ends = |words: &[i32]| pool.ended(&ints(words), 0, 8).is_some();
        assert!(ends(&[IOCMD_FIN, IOCMD_READV, 0]));
        assert!(ends(&[IOCMD_ACK, IOCMD_READV, 0]));
        assert!(!ends(&[IOCMD_FIN, IOCMD_SEEK_READ, 0]));
        assert!(!ends(&[IOCMD_DATA, IOCMD_READV, 0]));
    }

    /// A read with nothing to read, when the timeout could not be set,
    /// gives the error of setting it rather than wait.
    #[test]
    fn a_read_that_would_wait_gives_the_timeouts_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let client = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
        let (_server, _) = listener.accept().expect("accept");
        let mut timed = Timed::new(client, Duration::from_secs(5));
        let e = timed
            .read_now(&mut [0; 8], io::Error::other("no timeout could be set"))
            .expect_err("nothing to read");
        assert_eq!(e.to_string(), "no timeout could be set");
    }

    /// Retries stop after as many as the options give, with the last
    /// error.
    #[test]
    fn retries_end_after_as_many_as_asked() {
        let options = DcapOptions::new().retries(2).backoff(Duration::ZERO);
        let mut calls = 0;
        let e = retrying(&options, "dcap://h/f", || -> Result<(), Failure> {
            calls += 1;
            Err(if calls < 10 {
                Failure::Retry(io::Error::other("busy"))
            } else {
                Failure::Fatal(io::Error::other("given up"))
            })
        })
        .expect_err("retried");
        assert_eq!(calls, 3);
        assert_eq!(e.to_string(), "busy (after 2 retries) for dcap://h/f");
    }

    /// In a vector read, a block too long for what is left may be the
    /// pool's answer up to the largest reply, and is read: a line that ends
    /// in it is lost, for now. One longer than any reply is refused for
    /// good.
    #[test]
    fn long_blocks_are_read_up_to_the_largest_reply() {
        let mut out = [0; 8];
        let e = scripted(ints(&[MAX_REPLY]))
            .readv_blocks(&mut out)
            .err()
            .expect("cut short");
        assert_eq!(told(e).0, "retry");
        let e = scripted(ints(&[MAX_REPLY + 1]))
            .readv_blocks(&mut out)
            .err()
            .expect("too long");
        assert_eq!(
            told(e),
            (
                "fatal",
                format!(
                    "the dcap pool pool:1 sent a block of {} bytes, with 8 left to send",
                    MAX_REPLY + 1
                )
            )
        );
    }
}
