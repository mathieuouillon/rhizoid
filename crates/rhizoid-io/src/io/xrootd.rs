//! A `root://` source: the XRootD protocol over TCP, in pure Rust (no
//! `libXrdCl`).
//!
//! - One connection per source, multiplexed: requests carry stream ids, a
//!   reader thread hands each response to its request, so reads from many
//!   threads (or tasks) are in flight together.
//! - Opening follows the protocol: handshake, `kXR_protocol`, `kXR_login`
//!   (anonymous, or the `unix` protocol when the server asks for it),
//!   `kXR_open` with the file's stat. Redirects (`kXR_redirect`, as EOS
//!   managers send to their storage nodes, with capabilities in the CGI)
//!   are followed, waits (`kXR_wait`, `kXR_waitresp`) honoured.
//! - Reads: `kXR_read`, and `kXR_readv` for several ranges (at most 1024
//!   elements of at most 2 MiB each, as servers accept).
//! - Every answer is checked against the request (lengths, offsets, file
//!   handle); a response larger than asked closes the connection.
//! - Transient failures are retried with exponential backoff. A request the
//!   server answers with an error of its own (an I/O error, an overload) is
//!   sent again on the same connection, which the other reads keep. A
//!   connection lost, a timeout, or a file the server no longer has open
//!   takes a new connection, from the URL first given. The reads cut off
//!   because another one closed the connection start again without it
//!   counting as one of their retries, up to `MAX_GIVEN_UP` times. The file
//!   must not change while it is read: a reopened file must have the size
//!   and modification time seen at first.
//! - Authentication: none, `unix`, a bearer token (`ztn`), or an X.509
//!   proxy or a user's certificate and key (`gsi`, feature `xrootd-gsi`,
//!   see `xrootd_gsi`), which may delegate the proxy when allowed. Kerberos
//!   is `Unsupported`: there is no maintained pure-Rust Kerberos client.
//! - Signed requests (`kXR_sigver`, see `xrootd_sign`): the security level
//!   the server announces in its `kXR_protocol` answer is asked for, and
//!   after the login, requests are signed as it says.
//! - TLS (feature `xrootd-tls`): for `roots://`, for a server that says to
//!   (`kXR_gotoTLS`) or requires it further on, and for a login by token.
//!   It starts after the `kXR_protocol` answer, which is in the clear;
//!   everything else, the login first, goes through it.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
#[cfg(feature = "async")]
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use rhizoid_source::{FileOffset, ReadAt};

use super::xrootd_proto::{
    self as proto, ATTN, FileHandle, Header, MAX_CONTROL_BODY, MAX_READV_ELEMENT,
    MAX_READV_ELEMENTS, OK, OKSOFAR, Outcome, Stat, StreamId, Url, WAITRESP,
};
use super::xrootd_sign::{Key, Requirements, Signer};

/// The most bytes asked by one request.
const MAX_REQUEST: u64 = 16 << 20;
/// The most `kXR_wait`s honoured for one request.
pub(super) const MAX_WAITS: u32 = 10;
/// The most times one read starts again for free because another read
/// closed the connection; past it, each time is one of its retries.
pub(super) const MAX_GIVEN_UP: u32 = 16;

/// How an XRootD source connects, waits, retries and logs in.
///
/// The default reads nothing of the environment: no token, no proxy, the
/// operating system's authorities for TLS. [`XrootdOptions::from_env`]
/// starts from what XRootD's own client would find.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XrootdOptions {
    pub(super) retries: u32,
    pub(super) backoff: Duration,
    pub(super) timeout: Duration,
    pub(super) max_redirects: u32,
    pub(super) max_in_flight: usize,
    pub(super) token: Option<String>,
    #[cfg(feature = "xrootd-tls")]
    pub(super) tls: Option<super::xrootd_tls::TlsConfig>,
    #[cfg(any(feature = "xrootd-tls", feature = "xrootd-gsi"))]
    pub(super) x509_cert_dir: Option<std::path::PathBuf>,
    #[cfg(feature = "xrootd-gsi")]
    pub(super) x509: Option<X509Credential>,
    #[cfg(feature = "xrootd-gsi")]
    pub(super) delegate_proxy: bool,
}

/// What a GSI login is made with.
#[cfg(feature = "xrootd-gsi")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum X509Credential {
    /// A proxy file.
    Proxy(std::path::PathBuf),
    /// A user's certificate and key files.
    CertAndKey(std::path::PathBuf, std::path::PathBuf),
}

impl Default for XrootdOptions {
    /// 3 retries from 100 ms, a 60 s timeout, 16 redirects, 8 requests in
    /// flight per read; no credentials.
    fn default() -> Self {
        Self {
            retries: 3,
            backoff: Duration::from_millis(100),
            timeout: Duration::from_secs(60),
            max_redirects: 16,
            max_in_flight: 8,
            token: None,
            #[cfg(feature = "xrootd-tls")]
            tls: None,
            #[cfg(any(feature = "xrootd-tls", feature = "xrootd-gsi"))]
            x509_cert_dir: None,
            #[cfg(feature = "xrootd-gsi")]
            x509: None,
            #[cfg(feature = "xrootd-gsi")]
            delegate_proxy: false,
        }
    }
}

impl XrootdOptions {
    /// The default options: 3 retries from 100 ms, a 60 s timeout, 16
    /// redirects, 8 requests in flight per read; no credentials.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The default options, with the credentials XRootD's own client
    /// would find, looked for now and only here:
    ///
    /// - a bearer token: `BEARER_TOKEN`, the file `BEARER_TOKEN_FILE`
    ///   names, then `bt_u<uid>` in `XDG_RUNTIME_DIR` and in `/tmp`;
    /// - the grid's authorities (with `xrootd-tls` or `xrootd-gsi`):
    ///   `XrdSecGSICADIR`, `X509_CERT_DIR`, then
    ///   `/etc/grid-security/certificates` if it is there;
    /// - a bundle of authorities for TLS (with `xrootd-tls`):
    ///   `X509_CERT_FILE`, left out on a processor rhizoid's TLS does not
    ///   run on (a server that wants TLS is then refused, saying why);
    /// - the X.509 proxy (with `xrootd-gsi`): `XrdSecGSIUSERPROXY`,
    ///   `X509_USER_PROXY`, then `/tmp/x509up_u<uid>` if it is there and is
    ///   not a link.
    ///
    /// `<uid>` is the user's effective id (on Unix; elsewhere the default
    /// files are not looked for). A token file must be the user's own and
    /// readable by no one else.
    ///
    /// Not read: `X509_USER_CERT` and `X509_USER_KEY` (give them with
    /// [`x509_cert_and_key`](Self::x509_cert_and_key)), and
    /// `XrdSecGSIDELEGPROXY` (delegation lets a server act as you, so it is
    /// asked for in code, with [`delegate_proxy`](Self::delegate_proxy)).
    ///
    /// # Errors
    ///
    /// `NotFound` if a variable names a file or a directory that is not
    /// there, `InvalidInput` if it names a file where a directory is
    /// meant; those of reading a token file (`PermissionDenied` if others
    /// can read it, or it is not the user's) or the bundle of authorities;
    /// `PermissionDenied` if the default proxy is a link.
    pub fn from_env() -> io::Result<Self> {
        #[cfg(feature = "xrootd-tls")]
        let tls = super::tls::cpu_supported();
        #[cfg(not(feature = "xrootd-tls"))]
        let tls = false;
        Self::default().with_env(
            &|name| std::env::var_os(name),
            super::xrootd_env::effective_uid(),
            tls,
        )
    }

    /// These options, with what [`from_env`](Self::from_env) finds with
    /// `var` for the variables and `uid` for the user; the bundle of
    /// authorities only if rhizoid's TLS runs here (`tls`).
    pub(super) fn with_env(
        mut self,
        var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
        uid: Option<u32>,
        tls: bool,
    ) -> io::Result<Self> {
        #[cfg(not(feature = "xrootd-tls"))]
        let _ = tls;
        let found = super::xrootd_env::lookup(var, uid)?;
        if found.token.is_some() {
            self.token = found.token;
        }
        #[cfg(any(feature = "xrootd-tls", feature = "xrootd-gsi"))]
        if found.cert_dir.is_some() {
            self.x509_cert_dir = found.cert_dir;
        }
        // Where rhizoid's TLS cannot run, there is nothing to trust it for:
        // a server that wants TLS is refused, saying why, and the others
        // are read.
        #[cfg(feature = "xrootd-tls")]
        if let Some(file) = found.cert_file
            && tls
        {
            let config = super::xrootd_tls::TlsConfig::from_pem_file(&file).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "the bundle of authorities {} (X509_CERT_FILE): {e}",
                        file.display()
                    ),
                )
            })?;
            self.tls = Some(config);
        }
        #[cfg(feature = "xrootd-gsi")]
        if let Some(proxy) = found.proxy {
            self.x509 = Some(X509Credential::Proxy(proxy));
        }
        Ok(self)
    }

    /// Retries of a read, or of an open, after a transient failure. A read
    /// cut off because another one closed the connection they share (after
    /// a timeout, for one) starts again without it counting, up to 16
    /// times. The default is 3.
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

    /// How long to wait to connect, and for each response (longer when
    /// the server asks to wait), at least 1 ms. The default is 60 s.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Redirects followed for one open or read. The default is 16.
    #[must_use]
    pub fn max_redirects(mut self, n: u32) -> Self {
        self.max_redirects = n;
        self
    }

    /// Requests of one read in flight at once (at least 1). The default
    /// is 8.
    #[must_use]
    pub fn max_in_flight(mut self, n: usize) -> Self {
        self.max_in_flight = n.max(1);
        self
    }

    /// The bearer token to log in with where a server asks for one (the
    /// `ztn` protocol, which goes over TLS: feature `xrootd-tls`). None by
    /// default; [`from_env`](Self::from_env) finds the one XRootD's client
    /// would.
    #[must_use]
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// How TLS is set up: the certificates trusted, above all. It comes
    /// before [`x509_cert_dir`](Self::x509_cert_dir) for TLS. The default
    /// is the grid's authorities when a directory of them is given, the
    /// operating system's ([`TlsConfig::platform`]) otherwise. A GSI login
    /// over TLS takes Diffie-Hellman groups from 512 bits (dCache's), on
    /// the strength of TLS: a configuration given here must check the
    /// server's certificate.
    ///
    /// [`TlsConfig::platform`]: super::TlsConfig::platform
    #[cfg(feature = "xrootd-tls")]
    #[must_use]
    pub fn tls(mut self, config: super::TlsConfig) -> Self {
        self.tls = Some(config);
        self
    }

    /// The directory of the grid's authorities, as grid sites install them
    /// (`/etc/grid-security/certificates`): certificates as `<hash>.0`,
    /// revocation lists as `<hash>.r0`. They are trusted for a GSI
    /// server's certificate (feature `xrootd-gsi`), and for TLS (feature
    /// `xrootd-tls`) unless [`tls`](Self::tls) is given. None by default;
    /// [`from_env`](Self::from_env) finds the one XRootD's client would.
    #[cfg(any(feature = "xrootd-tls", feature = "xrootd-gsi"))]
    #[must_use]
    pub fn x509_cert_dir(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.x509_cert_dir = Some(path.into());
        self
    }

    /// The X.509 proxy to log in with where a server asks for GSI (feature
    /// `xrootd-gsi`): a file of certificates and an RSA key in PEM, as
    /// `voms-proxy-init` writes it, the user's own and readable by no one
    /// else. It replaces a certificate and key given by
    /// [`x509_cert_and_key`](Self::x509_cert_and_key). None by default;
    /// [`from_env`](Self::from_env) finds the one XRootD's client would.
    #[cfg(feature = "xrootd-gsi")]
    #[must_use]
    pub fn x509_proxy(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.x509 = Some(X509Credential::Proxy(path.into()));
        self
    }

    /// The user's certificate and key to log in with as they are, without
    /// a proxy, where a server asks for GSI (feature `xrootd-gsi`), as
    /// XRootD's client does with `XrdSecGSICREATEPROXY=0`: servers of GSI
    /// version 10600 and later take them. The certificate file
    /// (`usercert.pem`) holds the certificate in PEM; the key file
    /// (`userkey.pem`) an RSA key in PEM, not encrypted (an encrypted key is
    /// refused: no passphrase is asked for; a personal key usually has one,
    /// so this is for a service's or a robot's certificate), the user's own and readable by
    /// no one else. It replaces a proxy given by
    /// [`x509_proxy`](Self::x509_proxy); [`from_env`](Self::from_env) does
    /// not look for these.
    #[cfg(feature = "xrootd-gsi")]
    #[must_use]
    pub fn x509_cert_and_key(
        mut self,
        cert: impl Into<std::path::PathBuf>,
        key: impl Into<std::path::PathBuf>,
    ) -> Self {
        self.x509 = Some(X509Credential::CertAndKey(cert.into(), key.into()));
        self
    }

    /// Whether to delegate the proxy to the GSI servers logged in to
    /// (feature `xrootd-gsi`), as XRootD's client does with
    /// `XrdSecGSIDELEGPROXY=1`: the client asks each GSI server to request
    /// a delegated proxy (`kOptsDlgPxy`), then signs a new proxy of its own
    /// proxy for a key the server made, so that the server can act as the
    /// user (to copy a file from another server, for one). The delegated
    /// proxy is valid as long as the user's proxy. Off by default: the
    /// client then neither asks nor offers, and a server that asks all the
    /// same is refused. With it on, a proxy of path length 0
    /// (`xrdgsiproxy`'s default), which RFC 3820 forbids to sign proxies,
    /// makes the login fail. A certificate and key
    /// ([`x509_cert_and_key`](Self::x509_cert_and_key)) are never
    /// delegated.
    #[cfg(feature = "xrootd-gsi")]
    #[must_use]
    pub fn delegate_proxy(mut self, delegate: bool) -> Self {
        self.delegate_proxy = delegate;
        self
    }
}

/// The bearer token to log in with, if one is given.
fn given_token(options: &XrootdOptions) -> Option<String> {
    options
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

/// Why an attempt failed.
#[derive(Debug)]
pub(super) enum Failure {
    /// The request failed, not the connection: worth another attempt.
    Retry(io::Error),
    /// The connection is lost, or the file no longer open on it: worth
    /// another attempt, on a new connection.
    Lost(io::Error),
    /// Another read closed the connection: worth another attempt, on a new
    /// connection, and no fault of this one.
    GivenUp(io::Error),
    /// Go there and start again.
    Redirect(Url),
    Fatal(io::Error),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// A final response: status and body (the `kXR_oksofar` parts joined).
#[derive(Debug)]
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) body: Vec<u8>,
}

/// Where a response is gathered for its request.
#[derive(Debug)]
struct Slot {
    state: Mutex<SlotState>,
    ready: Condvar,
    /// The most data bytes the request may receive.
    max_body: usize,
}

#[derive(Debug, Default)]
struct SlotState {
    body: Vec<u8>,
    done: Option<Result<Reply, Failure>>,
    #[cfg(feature = "async")]
    waker: Option<Waker>,
    /// Time the server asked for with `kXR_waitresp`.
    extra: Duration,
}

impl Slot {
    fn finish(&self, result: Result<Reply, Failure>) {
        let mut s = lock(&self.state);
        if s.done.is_none() {
            s.done = Some(result);
        }
        #[cfg(feature = "async")]
        if let Some(w) = s.waker.take() {
            w.wake();
        }
        drop(s);
        self.ready.notify_all();
    }
}

/// The requests in flight on a connection, by stream id.
#[derive(Debug, Default)]
pub(super) struct Demux {
    slots: Mutex<Slots>,
}

#[derive(Debug, Default)]
struct Slots {
    map: HashMap<StreamId, Arc<Slot>>,
    next: u16,
    /// Why the connection is gone.
    broken: Option<Broken>,
}

/// Why a connection is gone.
#[derive(Debug)]
enum Broken {
    /// It failed.
    Lost(io::ErrorKind, String),
    /// It was closed here, for one of its reads.
    GivenUp,
}

impl Broken {
    fn lost(e: &io::Error) -> Self {
        Self::Lost(e.kind(), format!("XRootD connection lost: {e}"))
    }

    /// What it is to a request on the connection.
    fn failure(&self) -> Failure {
        match self {
            Self::Lost(kind, why) => transport(io::Error::new(*kind, why.clone())),
            Self::GivenUp => Failure::GivenUp(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the XRootD connection was closed because another read on it failed or was \
                 redirected",
            )),
        }
    }
}

impl Demux {
    fn register(&self, max_body: usize) -> Result<(StreamId, Arc<Slot>), Failure> {
        let mut s = lock(&self.slots);
        if let Some(why) = &s.broken {
            return Err(why.failure());
        }
        if s.map.len() >= 0x8000 {
            return Err(Failure::Retry(io::Error::other(
                "too many XRootD requests in flight",
            )));
        }
        let sid = loop {
            s.next = s.next.wrapping_add(1).max(1); // 0 is the server's own
            let sid = s.next.to_be_bytes();
            if !s.map.contains_key(&sid) {
                break sid;
            }
        };
        let slot = Arc::new(Slot {
            state: Mutex::new(SlotState::default()),
            ready: Condvar::new(),
            max_body,
        });
        s.map.insert(sid, Arc::clone(&slot));
        Ok((sid, slot))
    }

    fn get(&self, sid: StreamId) -> Option<Arc<Slot>> {
        lock(&self.slots).map.get(&sid).cloned()
    }

    fn remove(&self, sid: StreamId, slot: &Arc<Slot>) {
        let mut s = lock(&self.slots);
        if s.map.get(&sid).is_some_and(|x| Arc::ptr_eq(x, slot)) {
            s.map.remove(&sid);
        }
    }

    fn is_broken(&self) -> bool {
        lock(&self.slots).broken.is_some()
    }

    /// Fails every request in flight and every later one, with `why` or
    /// what broke the connection before: that failure.
    fn break_with(&self, why: Broken) -> Failure {
        let mut guard = lock(&self.slots);
        let s = &mut *guard;
        let why = s.broken.get_or_insert(why);
        let failure = why.failure();
        let failed: Vec<(Arc<Slot>, Failure)> = s
            .map
            .drain()
            .map(|(_, slot)| (slot, why.failure()))
            .collect();
        drop(guard);
        for (slot, failure) in failed {
            slot.finish(Err(failure));
        }
        failure
    }

    /// Reads one response from the server and hands it to its request.
    /// An error means the stream can no longer be trusted.
    pub(super) fn pump(&self, r: &mut impl Read) -> io::Result<()> {
        let mut h = [0u8; 8];
        r.read_exact(&mut h)?;
        let mut header = proto::parse_header(h)?;
        if header.status == ATTN {
            let Some(rest) = header.len.checked_sub(16) else {
                return discard(r, header.len);
            };
            let mut head = [0u8; 16];
            r.read_exact(&mut head)?;
            match proto::parse_asynresp(&head)? {
                Some(inner) if inner.len == rest => header = inner,
                Some(_) => return Err(invalid("kXR_asynresp lengths disagree")),
                None => return discard(r, rest),
            }
        }
        let Some(slot) = self.get(header.sid) else {
            // A request given up (timed out, or its future dropped).
            return discard(r, header.len);
        };
        let data = matches!(header.status, OK | OKSOFAR);
        let room = if data {
            slot.max_body.saturating_sub(lock(&slot.state).body.len())
        } else {
            MAX_CONTROL_BODY
        };
        if header.len > room {
            return Err(invalid(format!(
                "the server sent {} bytes, more than the request asked",
                header.len
            )));
        }
        let body = read_body(r, header.len)?;
        match header.status {
            OKSOFAR => {
                let mut s = lock(&slot.state);
                if s.body.is_empty() {
                    s.body = body;
                } else {
                    s.body.extend_from_slice(&body);
                }
            }
            WAITRESP => {
                lock(&slot.state).extra = proto::parse_wait(&body);
            }
            status => {
                self.remove(header.sid, &slot);
                let body = if status == OK {
                    let mut s = lock(&slot.state);
                    let mut all = std::mem::take(&mut s.body);
                    if all.is_empty() {
                        all = body;
                    } else {
                        all.extend_from_slice(&body);
                    }
                    all
                } else {
                    body
                };
                slot.finish(Ok(Reply { status, body }));
            }
        }
        Ok(())
    }
}

fn read_body(r: &mut impl Read, len: usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    body.try_reserve_exact(len)
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "response too large"))?;
    let n = r
        .take(u64::try_from(len).unwrap_or(u64::MAX))
        .read_to_end(&mut body)?;
    if n != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the connection closed inside a response",
        ));
    }
    Ok(body)
}

fn discard(r: &mut impl Read, len: usize) -> io::Result<()> {
    let len = u64::try_from(len).unwrap_or(u64::MAX);
    if io::copy(&mut r.take(len), &mut io::sink())? != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the connection closed inside a response",
        ));
    }
    Ok(())
}

/// A request sent, its response awaited.
#[derive(Debug)]
pub(super) struct Ticket {
    sid: StreamId,
    slot: Arc<Slot>,
    demux: Arc<Demux>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.demux.remove(self.sid, &self.slot);
    }
}

pub(super) fn timed_out(timeout: Duration) -> Failure {
    Failure::Lost(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("no XRootD response within {timeout:?}"),
    ))
}

impl Ticket {
    /// Waits for the response, blocking, at most `timeout` (plus what the
    /// server asked with `kXR_waitresp`).
    pub(super) fn wait(&self, timeout: Duration) -> Result<Reply, Failure> {
        let start = Instant::now();
        let mut s = lock(&self.slot.state);
        loop {
            if let Some(done) = s.done.take() {
                return done;
            }
            let total = timeout + s.extra;
            let left = total.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(timed_out(total));
            }
            s = self
                .slot
                .ready
                .wait_timeout(s, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Polls for the response.
    #[cfg(feature = "async")]
    pub(super) fn poll(&self, cx: &Context<'_>) -> Poll<Result<Reply, Failure>> {
        let mut s = lock(&self.slot.state);
        if let Some(done) = s.done.take() {
            return Poll::Ready(done);
        }
        s.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// Time the server asked to wait for this response.
    #[cfg(feature = "async")]
    pub(super) fn extra(&self) -> Duration {
        lock(&self.slot.state).extra
    }
}

/// A logged-in connection, its responses read by a thread of its own.
#[derive(Debug)]
pub(super) struct Connection {
    demux: Arc<Demux>,
    writer: Mutex<Writer>,
    /// What the server asks of signatures (its `kXR_protocol` answer).
    required: Option<Requirements>,
}

/// What requests go through: the wire, and once logged in, what signs
/// them; one lock, so that a `kXR_sigver` and its request go out together
/// and in the order of their sequence numbers.
#[derive(Debug)]
struct Writer {
    wire: Wire,
    signer: Option<Signer>,
}

/// What requests are written to: the socket, or a TLS session over it.
#[derive(Debug)]
enum Wire {
    Plain(TcpStream),
    #[cfg(feature = "xrootd-tls")]
    Tls(Arc<super::xrootd_tls::Shared>),
}

impl Wire {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.write_all(bytes),
            #[cfg(feature = "xrootd-tls")]
            Self::Tls(shared) => shared.write_all(bytes),
        }
    }

    fn shutdown(&self) {
        match self {
            Self::Plain(stream) => {
                let _ = stream.shutdown(Shutdown::Both);
            }
            #[cfg(feature = "xrootd-tls")]
            Self::Tls(shared) => shared.shutdown(),
        }
    }
}

impl Connection {
    /// Hands the connection to a thread that reads its responses.
    fn start(stream: TcpStream, required: Option<Requirements>) -> io::Result<Self> {
        stream.set_read_timeout(None)?;
        let reader = stream.try_clone()?;
        Self::spawn(Wire::Plain(stream), reader.try_clone()?, reader, required)
    }

    /// The same, once the connection is a TLS session with `host`.
    #[cfg(feature = "xrootd-tls")]
    fn start_tls(
        stream: TcpStream,
        host: &str,
        config: &super::xrootd_tls::TlsConfig,
        required: Option<Requirements>,
    ) -> io::Result<Self> {
        let socket = stream.try_clone()?;
        let (shared, reader) = super::xrootd_tls::start(stream, host, config)?;
        socket.set_read_timeout(None)?;
        Self::spawn(Wire::Tls(shared), socket, reader, required)
    }

    fn spawn(
        wire: Wire,
        socket: TcpStream,
        mut reader: impl Read + Send + 'static,
        required: Option<Requirements>,
    ) -> io::Result<Self> {
        let demux = Arc::new(Demux::default());
        let d = Arc::clone(&demux);
        std::thread::Builder::new()
            .name("rhizoid-xrootd".into())
            .spawn(move || {
                let e = loop {
                    if let Err(e) = d.pump(&mut reader) {
                        break e;
                    }
                };
                d.break_with(Broken::lost(&e));
                let _ = socket.shutdown(Shutdown::Both);
            })?;
        Ok(Self {
            demux,
            writer: Mutex::new(Writer { wire, signer: None }),
            required,
        })
    }

    /// Whether the connection is encrypted.
    fn is_tls(&self) -> bool {
        !matches!(lock(&self.writer).wire, Wire::Plain(_))
    }

    /// After a login with `key` (none for `unix`, `ztn`), signs requests
    /// from now on as the server asks, if it does.
    fn sign_after_login(&self, key: Option<Key>) {
        if let Some(required) = &self.required {
            lock(&self.writer).signer = Signer::new(required, key);
        }
    }

    /// Sends the request `build` makes with its stream id.
    pub(super) fn submit(
        &self,
        max_body: usize,
        build: impl FnOnce(StreamId) -> Vec<u8>,
    ) -> Result<Ticket, Failure> {
        let (sid, slot) = self.demux.register(max_body)?;
        let ticket = Ticket {
            sid,
            slot,
            demux: Arc::clone(&self.demux),
        };
        let bytes = build(sid);
        let mut w = lock(&self.writer);
        let signature = match w.signer.as_mut().map(|s| s.sign(&bytes)) {
            Some(Err(e)) => return Err(transport(e)),
            Some(Ok(signature)) => signature,
            None => None,
        };
        let written = match &signature {
            Some(sigver) => w.wire.write_all(sigver),
            None => Ok(()),
        }
        .and_then(|()| w.wire.write_all(&bytes));
        if let Err(e) = written {
            w.wire.shutdown();
            drop(w);
            return Err(self.demux.break_with(Broken::lost(&e)));
        }
        Ok(ticket)
    }

    pub(super) fn is_broken(&self) -> bool {
        self.demux.is_broken()
    }

    /// Closes the connection because of one of its reads: the others in
    /// flight are told so.
    fn give_up(&self) {
        self.demux.break_with(Broken::GivenUp);
        self.shutdown();
    }

    pub(super) fn shutdown(&self) {
        lock(&self.writer).wire.shutdown();
    }
}

impl Drop for Connection {
    /// Ends the reader thread, which holds a clone of the socket.
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Reads one whole response from a stream not yet handed to a reader
/// thread (the handshake and `kXR_protocol`).
fn read_frame(stream: &mut TcpStream) -> io::Result<(Header, Vec<u8>)> {
    let mut h = [0u8; 8];
    stream.read_exact(&mut h)?;
    let header = proto::parse_header(h)?;
    if header.len > MAX_CONTROL_BODY {
        return Err(invalid("oversized response during the handshake"));
    }
    let body = read_body(stream, header.len)?;
    Ok((header, body))
}

pub(super) fn transport(e: io::Error) -> Failure {
    match e.kind() {
        io::ErrorKind::OutOfMemory | io::ErrorKind::InvalidData => Failure::Fatal(e),
        _ => Failure::Lost(e),
    }
}

/// A server that asks for TLS of a client built without it.
#[cfg(not(feature = "xrootd-tls"))]
fn no_tls(url: &Url) -> Failure {
    Failure::Fatal(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "{} requires TLS, which needs rhizoid-io's `xrootd-tls` feature",
            url.endpoint()
        ),
    ))
}

/// What the client says of TLS in `kXR_protocol`: able only where it has
/// TLS (a configuration of the caller's, or rhizoid's on a processor it
/// runs on), so that a server that upgrades the clients able to does not
/// make a `root://` read fail; wanting it, there or not at all.
#[cfg(feature = "xrootd-tls")]
fn tls_flags(options: &XrootdOptions, want_tls: bool, cpu_supported: bool) -> io::Result<u8> {
    if options.tls.is_none() && !cpu_supported {
        return if want_tls {
            Err(super::tls::unsupported())
        } else {
            Ok(0)
        };
    }
    Ok(proto::ABLE_TLS | if want_tls { proto::WANT_TLS } else { 0 })
}

/// Connects, shakes hands and checks the protocol answer; goes to TLS when
/// the server says to, which it does when `want_tls` asks.
fn connect(url: &Url, options: &XrootdOptions, want_tls: bool) -> Result<Connection, Failure> {
    let want_tls = want_tls || url.tls;
    // The server's signing requirements are asked for always.
    #[cfg(feature = "xrootd-tls")]
    let flags = proto::SEC_REQS
        | tls_flags(options, want_tls, super::tls::cpu_supported()).map_err(Failure::Fatal)?;
    #[cfg(not(feature = "xrootd-tls"))]
    let flags = proto::SEC_REQS;
    let addrs = url.endpoint().to_socket_addrs().map_err(Failure::Retry)?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the host has no address");
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, options.timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let mut stream = stream.ok_or_else(|| {
        Failure::Retry(io::Error::new(
            last.kind(),
            format!("cannot connect to {}: {last}", url.endpoint()),
        ))
    })?;
    stream.set_nodelay(true).map_err(transport)?;
    stream
        .set_read_timeout(Some(options.timeout))
        .map_err(transport)?;
    stream
        .set_write_timeout(Some(options.timeout))
        .map_err(transport)?;
    stream
        .write_all(&proto::handshake_and_protocol([0, 1], flags))
        .map_err(transport)?;
    let (h, body) = read_frame(&mut stream).map_err(transport)?;
    proto::check_handshake(h, &body).map_err(Failure::Fatal)?;
    let (h, body) = read_frame(&mut stream).map_err(transport)?;
    if h.sid != [0, 1] {
        return Err(Failure::Fatal(invalid("unexpected answer to kXR_protocol")));
    }
    let (tls, required) = match proto::classify(h.status, body, url) {
        Outcome::Done(body) => (
            proto::check_protocol(&body).map_err(Failure::Fatal)?,
            Requirements::parse(&body).map_err(Failure::Fatal)?,
        ),
        other => return Err(outcome_failure(other)),
    };
    match tls {
        proto::Tls::Now => {
            #[cfg(feature = "xrootd-tls")]
            {
                let config = match (&options.tls, &options.x509_cert_dir) {
                    (Some(config), _) => config.clone(),
                    (None, Some(dir)) => {
                        super::xrootd_tls::TlsConfig::from_grid_dir(dir).map_err(Failure::Fatal)?
                    }
                    (None, None) => {
                        super::xrootd_tls::TlsConfig::platform().map_err(Failure::Fatal)?
                    }
                };
                // A certificate that does not check will not on a retry.
                Connection::start_tls(stream, &url.host, &config, required).map_err(|e| {
                    if e.kind() == io::ErrorKind::InvalidData {
                        Failure::Fatal(e)
                    } else {
                        transport(e)
                    }
                })
            }
            #[cfg(not(feature = "xrootd-tls"))]
            Err(no_tls(url))
        }
        // Asked for and not given: the server has no TLS.
        _ if want_tls => Err(Failure::Fatal(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{} does not offer TLS", url.endpoint()),
        ))),
        // Required further on, and not started: asked for, it is.
        proto::Tls::Required => {
            #[cfg(feature = "xrootd-tls")]
            {
                drop(stream);
                connect(url, options, true)
            }
            #[cfg(not(feature = "xrootd-tls"))]
            Err(no_tls(url))
        }
        proto::Tls::No => Connection::start(stream, required).map_err(transport),
    }
}

pub(super) fn outcome_failure(o: Outcome) -> Failure {
    match o {
        Outcome::Done(_) => Failure::Fatal(invalid("unexpected answer")),
        Outcome::Wait(_) => Failure::Retry(io::Error::other("the server keeps asking to wait")),
        Outcome::Redirect(url) => Failure::Redirect(url),
        Outcome::Retry(e) => Failure::Retry(e),
        Outcome::NotOpen(e) => Failure::Lost(e),
        Outcome::Fatal(e) => Failure::Fatal(e),
    }
}

/// One control request, waits honoured: the body of its `kXR_ok`.
pub(super) fn call(
    conn: &Connection,
    url: &Url,
    options: &XrootdOptions,
    build: impl Fn(StreamId) -> Vec<u8>,
) -> Result<Vec<u8>, Failure> {
    for _ in 0..=MAX_WAITS {
        let ticket = conn.submit(MAX_CONTROL_BODY, &build)?;
        let reply = ticket.wait(options.timeout)?;
        match proto::classify(reply.status, reply.body, url) {
            Outcome::Done(body) => return Ok(body),
            Outcome::Wait(d) => std::thread::sleep(d),
            other => return Err(outcome_failure(other)),
        }
    }
    Err(outcome_failure(Outcome::Wait(Duration::ZERO)))
}

/// An open file on a logged-in connection. Dropped, it sends nothing:
/// its connection ends (`Connection`'s `Drop`), and the server closes the
/// file with it.
#[derive(Debug)]
pub(super) struct Session {
    pub(super) conn: Connection,
    pub(super) fh: FileHandle,
    pub(super) stat: Stat,
    /// Where the file was opened (after redirects).
    pub(super) url: Url,
}

/// How a login ended.
#[derive(Debug)]
enum Login {
    /// Without authentication.
    Anonymous,
    /// Authenticated, with the protocol's session key if it has one.
    Authenticated(Option<Key>),
    /// The server takes a token, which goes over TLS only: the connection
    /// must be made again, asking for it.
    NeedsTls,
}

/// Logs in, authenticating when the server asks for it, in this order
/// whatever the server's: with the bearer token given (`ztn`, over TLS),
/// else with the X.509 proxy given (`gsi`), else with `unix`.
fn login(conn: &Connection, url: &Url, options: &XrootdOptions) -> Result<Login, Failure> {
    let user = url.user.as_deref().unwrap_or("rhizoid");
    let pid = std::process::id();
    let body = call(conn, url, options, |sid| proto::login(sid, pid, user))?;
    let protocols = proto::login_protocols(&body).map_err(Failure::Fatal)?;
    if protocols.is_empty() {
        return Ok(Login::Anonymous);
    }
    let offer = |name: &str| {
        protocols
            .iter()
            .find(|(p, _)| p == name)
            .map(|(_, params)| params.as_str())
    };
    if offer("ztn").is_some()
        && cfg!(feature = "xrootd-tls")
        && let Some(token) = given_token(options)
    {
        if !conn.is_tls() {
            return Ok(Login::NeedsTls);
        }
        let request = |sid| proto::auth_ztn(sid, &token);
        // Built once to refuse a token too long, then for each attempt.
        request([0, 0]).map_err(Failure::Fatal)?;
        return call(conn, url, options, |sid| request(sid).unwrap_or_default())
            .map(|_| Login::Authenticated(None));
    }
    #[cfg(feature = "xrootd-gsi")]
    if let Some(params) = offer("gsi")
        && let Some(credential) = &options.x509
    {
        return login_gsi(conn, url, options, params, credential)
            .map(|key| Login::Authenticated(Some(Key::Gsi(key))));
    }
    if offer("unix").is_none() {
        let mut hints = Vec::new();
        if offer("ztn").is_some() {
            hints.push(if cfg!(feature = "xrootd-tls") {
                "no bearer token was given for ztn: name it with XrootdOptions::token, or start \
                 from XrootdOptions::from_env()"
                    .to_owned()
            } else {
                "ztn (bearer tokens) needs rhizoid-io's `xrootd-tls` feature".to_owned()
            });
        }
        if offer("gsi").is_some() {
            #[cfg(feature = "xrootd-gsi")]
            hints.push(
                "no X.509 proxy was given for gsi: name it with XrootdOptions::x509_proxy (or a \
                 certificate and key with XrootdOptions::x509_cert_and_key), or start from \
                 XrootdOptions::from_env() (make a proxy with voms-proxy-init or \
                 grid-proxy-init)"
                    .to_owned(),
            );
            #[cfg(not(feature = "xrootd-gsi"))]
            hints.push("gsi (X.509 proxies) needs rhizoid-io's `xrootd-gsi` feature".to_owned());
        }
        if offer("krb5").is_some() {
            hints.push(
                "krb5 (Kerberos) is not supported: no maintained Kerberos client in pure Rust \
                 makes the ticket request XRootD's krb5 sends; ask the server's administrators \
                 for another login"
                    .to_owned(),
            );
        }
        let hint: String = hints.iter().fold(String::new(), |mut all, h| {
            all.push_str("; ");
            all.push_str(h);
            all
        });
        let supported = match (cfg!(feature = "xrootd-tls"), cfg!(feature = "xrootd-gsi")) {
            (true, true) => "unix, ztn and gsi are",
            (true, false) => "unix and ztn are",
            (false, true) => "unix and gsi are",
            (false, false) => "unix is",
        };
        return Err(Failure::Fatal(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{} requires authentication by {}; {supported} supported{hint}",
                url.endpoint(),
                protocols
                    .iter()
                    .map(|(p, _)| p.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )));
    }
    call(conn, url, options, |sid| proto::auth_unix(sid, user)).map(|_| Login::Authenticated(None))
}

/// How a server answers a `kXR_auth`.
#[cfg(feature = "xrootd-gsi")]
enum AuthAnswer {
    Done,
    /// `kXR_authmore`: the protocol's next message.
    More(Vec<u8>),
}

/// One `kXR_auth` of protocol `name`, waits honoured.
#[cfg(feature = "xrootd-gsi")]
fn auth(
    conn: &Connection,
    url: &Url,
    options: &XrootdOptions,
    name: &str,
    credentials: &[u8],
) -> Result<AuthAnswer, Failure> {
    for _ in 0..=MAX_WAITS {
        let ticket = conn.submit(MAX_CONTROL_BODY, |sid| proto::auth(sid, name, credentials))?;
        let reply = ticket.wait(options.timeout)?;
        if reply.status == proto::AUTHMORE {
            return Ok(AuthAnswer::More(reply.body));
        }
        // A refused login: XRootD's server says `kXR_AuthFailed` (3030),
        // dCache `kXR_NotAuthorized` (3010) for a user gPlazma does not
        // map, and the GSI's own codes (`kGSErr*`, from 10000: 10026 for
        // an authority it does not trust). Other errors keep their kinds.
        if reply.status == proto::ERROR {
            let e = proto::parse_error(&reply.body);
            if matches!(e.code, 3010 | 3030 | 10_000..=10_099) {
                let source = if e.code >= 10_000 { "GSI" } else { "XRootD" };
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "{} login to {}: the server refused it ({source} error {}: {}); check \
                         that the proxy or certificate is valid (voms-proxy-info), and that \
                         the server trusts its authority and knows its subject",
                        name.to_uppercase(),
                        url.endpoint(),
                        e.code,
                        e.message
                    ),
                )));
            }
        }
        match proto::classify(reply.status, reply.body, url) {
            Outcome::Done(_) => return Ok(AuthAnswer::Done),
            Outcome::Wait(d) => std::thread::sleep(d),
            other => return Err(outcome_failure(other)),
        }
    }
    Err(outcome_failure(Outcome::Wait(Duration::ZERO)))
}

/// Logs in by GSI with `credential`: the server's certificate is checked
/// against the trusted authorities, then the proxy's chain (or the user's
/// certificate) is sent, and the proxy delegated if the server asks and
/// the options allow it (see `xrootd_gsi`). The session key, which signs
/// requests.
#[cfg(feature = "xrootd-gsi")]
fn login_gsi(
    conn: &Connection,
    url: &Url,
    options: &XrootdOptions,
    params: &str,
    credential: &X509Credential,
) -> Result<super::xrootd_gsi::SessionKey, Failure> {
    use super::x509::{Proxy, authorities};
    use super::xrootd_gsi::{Handshake, Login, Offer};
    let context = |e: io::Error| {
        Failure::Fatal(io::Error::new(
            e.kind(),
            format!("GSI login to {}: {e}", url.endpoint()),
        ))
    };
    let offer = Offer::parse(params).map_err(context)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let proxy = match credential {
        X509Credential::Proxy(path) => Proxy::load(path, now, "XrootdOptions"),
        X509Credential::CertAndKey(cert, key) => Proxy::load_cert_and_key(cert, key, now),
    }
    .map_err(context)?;
    let authorities =
        authorities(options.x509_cert_dir.as_deref(), "XrootdOptions").map_err(context)?;
    let login = Login {
        host: &url.host,
        user: url.user.as_deref(),
        delegate: options.delegate_proxy,
        tls: conn.is_tls(),
    };
    let (mut handshake, first) =
        Handshake::start(&login, offer, proxy, authorities).map_err(context)?;
    let fatal = |what: &str| {
        Failure::Fatal(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("GSI login to {}: {what}", url.endpoint()),
        ))
    };
    let AuthAnswer::More(answer) = auth(conn, url, options, "gsi", &first)? else {
        return Err(fatal(
            "the server ends the login before it shows its certificate",
        ));
    };
    let second = handshake.answer(&answer).map_err(context)?;
    if let AuthAnswer::More(third) = auth(conn, url, options, "gsi", &second)? {
        let fourth = handshake.after_certificate(&third).map_err(context)?;
        if let AuthAnswer::More(_) = auth(conn, url, options, "gsi", &fourth)? {
            return Err(fatal(
                "the server goes on after the delegated proxy, where the login was to end",
            ));
        }
    }
    handshake.into_key().map_err(context)
}

/// Connects to `start` and logs in, then does what `open` does there,
/// following where it is redirected.
pub(super) fn opened<T>(
    start: &Url,
    options: &XrootdOptions,
    open: impl Fn(Connection, &Url) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let mut url = start.clone();
    for _ in 0..=options.max_redirects {
        let attempt = (|| {
            let mut conn = connect(&url, options, false)?;
            let mut done = login(&conn, &url, options)?;
            if matches!(done, Login::NeedsTls) {
                conn = connect(&url, options, true)?;
                done = login(&conn, &url, options)?;
            }
            match done {
                Login::NeedsTls => {
                    return Err(Failure::Fatal(invalid("the connection did not go to TLS")));
                }
                Login::Anonymous => {}
                Login::Authenticated(key) => conn.sign_after_login(key),
            }
            open(conn, &url)
        })();
        match attempt {
            Err(Failure::Redirect(to)) => url = to,
            other => return other,
        }
    }
    Err(Failure::Fatal(io::Error::other(format!(
        "more than {} redirects opening {}",
        options.max_redirects,
        start.display()
    ))))
}

/// Connects to `start`, follows redirects, logs in and opens the file.
pub(super) fn open_session(start: &Url, options: &XrootdOptions) -> Result<Session, Failure> {
    opened(start, options, |conn, url| {
        let path = url.open_path();
        let body = call(&conn, url, options, |sid| proto::open(sid, &path))?;
        let (fh, info) = proto::parse_open(&body).map_err(Failure::Fatal)?;
        let info = if let Some(s) = info {
            s
        } else {
            let body = call(&conn, url, options, |sid| proto::stat(sid, fh))?;
            proto::parse_stat(&body).map_err(Failure::Fatal)?
        };
        Ok(Session {
            conn,
            fh,
            stat: info.check_file().map_err(Failure::Fatal)?,
            url: url.clone(),
        })
    })
}

/// One request of a read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Read { offset: u64, len: u32 },
    ReadV(Vec<(u64, u32)>),
}

impl Op {
    pub(super) fn request(&self, sid: StreamId, fh: FileHandle) -> Vec<u8> {
        match self {
            Self::Read { offset, len } => proto::read(sid, fh, *offset, *len),
            Self::ReadV(elements) => proto::readv(sid, fh, elements),
        }
    }

    pub(super) fn max_body(&self) -> usize {
        let n = match self {
            Self::Read { len, .. } => u64::from(*len),
            Self::ReadV(e) => e.iter().map(|&(_, l)| u64::from(l) + 16).sum(),
        };
        usize::try_from(n).unwrap_or(usize::MAX)
    }

    /// The bytes of each element, checked against the request.
    pub(super) fn decode(&self, body: Vec<u8>, fh: FileHandle) -> Result<Vec<Bytes>, Failure> {
        let body = Bytes::from(body);
        match self {
            Self::Read { offset, len } => {
                if u64::try_from(body.len()).ok() != Some(u64::from(*len)) {
                    return Err(Failure::Retry(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!(
                            "kXR_read gave {} bytes at {offset}, {len} were asked",
                            body.len()
                        ),
                    )));
                }
                Ok(vec![body])
            }
            Self::ReadV(elements) => proto::split_readv(&body, fh, elements).map_err(|e| {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    Failure::Retry(e)
                } else {
                    Failure::Fatal(e)
                }
            }),
        }
    }
}

/// The requests that read some ranges, and which parts make each range.
#[derive(Debug, Default)]
pub(super) struct Plan {
    pub(super) ops: Vec<Op>,
    /// Per range: `(op, element)` in order.
    parts: Vec<Vec<(usize, usize)>>,
}

impl Plan {
    /// Large ranges are read with `kXR_read` (16 MiB at a time); small ones
    /// go together in `kXR_readv` requests.
    pub(super) fn new(ranges: &[Range<u64>]) -> Self {
        let mut plan = Self {
            ops: Vec::new(),
            parts: vec![Vec::new(); ranges.len()],
        };
        let mut batch: Vec<(u64, u32)> = Vec::new();
        let mut owners: Vec<usize> = Vec::new();
        let mut bytes = 0u64;
        for (i, r) in ranges.iter().enumerate() {
            let len = r.end.saturating_sub(r.start);
            if len == 0 {
                continue;
            }
            if len > MAX_READV_ELEMENT {
                let mut at = r.start;
                while at < r.end {
                    let n = (r.end - at).min(MAX_REQUEST);
                    plan.parts[i].push((plan.ops.len(), 0));
                    plan.ops.push(Op::Read {
                        offset: at,
                        len: u32::try_from(n).unwrap_or(u32::MAX),
                    });
                    at += n;
                }
                continue;
            }
            if batch.len() == MAX_READV_ELEMENTS || bytes + len > MAX_REQUEST {
                plan.flush(&mut batch, &mut owners);
                bytes = 0;
            }
            batch.push((r.start, u32::try_from(len).unwrap_or(u32::MAX)));
            owners.push(i);
            bytes += len;
        }
        plan.flush(&mut batch, &mut owners);
        plan
    }

    fn flush(&mut self, batch: &mut Vec<(u64, u32)>, owners: &mut Vec<usize>) {
        if batch.is_empty() {
            return;
        }
        let op = self.ops.len();
        for (k, &owner) in owners.iter().enumerate() {
            self.parts[owner].push((op, k));
        }
        self.ops.push(if let [(offset, len)] = batch[..] {
            Op::Read { offset, len }
        } else {
            Op::ReadV(batch.clone())
        });
        batch.clear();
        owners.clear();
    }

    /// The bytes of each range, from the bytes of each op.
    pub(super) fn assemble(&self, results: &[Vec<Bytes>]) -> io::Result<Vec<Bytes>> {
        let part = |&(op, k): &(usize, usize)| {
            results
                .get(op)
                .and_then(|r| r.get(k))
                .ok_or_else(|| io::Error::other("a read part is missing"))
        };
        self.parts
            .iter()
            .map(|parts| match parts.as_slice() {
                [] => Ok(Bytes::new()),
                [one] => part(one).cloned(),
                many => {
                    let mut out = BytesMut::new();
                    for p in many {
                        out.extend_from_slice(part(p)?);
                    }
                    Ok(out.freeze())
                }
            })
            .collect()
    }
}

/// Checks ranges against the length; returns them as `u64` ranges.
pub(super) fn check_ranges(ranges: &[Range<FileOffset>], len: u64) -> io::Result<Vec<Range<u64>>> {
    let rs: Vec<Range<u64>> = ranges
        .iter()
        .map(|r| r.start.get()..r.end.get().max(r.start.get()))
        .collect();
    if let Some(r) = rs.iter().find(|r| r.end > len) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{r:?} is beyond the {len} bytes of the file"),
        ));
    }
    Ok(rs)
}

/// What the blocking and async sources share: the URL, the file seen at
/// first open, and the current session.
#[derive(Debug)]
pub(super) struct Core {
    pub(super) url: Url,
    pub(super) given: String,
    pub(super) options: XrootdOptions,
    pub(super) len: u64,
    /// The data server the file was first opened on, and the modification
    /// time it gave.
    seen: Seen,
    state: Mutex<State>,
}

/// A file as one data server shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    host: String,
    port: u16,
    size: u64,
    mtime: i64,
}

impl Seen {
    fn of(session: &Session) -> Self {
        Self {
            host: session.url.host.clone(),
            port: session.url.port,
            size: session.stat.size,
            mtime: session.stat.mtime,
        }
    }

    /// Why `now`, a later open, is not the file first seen, if it is not.
    /// The size must be the same everywhere. The modification time is
    /// compared only on the same data server: replicas of one file on
    /// other servers (EOS, dCache pools) give each their own time.
    fn changed(&self, now: &Seen) -> Option<String> {
        if now.size != self.size {
            return Some(format!("{} bytes, was {}", now.size, self.size));
        }
        let same_server = now.host == self.host && now.port == self.port;
        (same_server && now.mtime != self.mtime).then(|| {
            format!(
                "{}:{} gives it the modification time {}, was {} (same {} bytes)",
                now.host, now.port, now.mtime, self.mtime, now.size
            )
        })
    }
}

#[derive(Debug, Default)]
struct State {
    session: Option<Arc<Session>>,
    /// Where the next session starts, after a redirect while reading.
    next: Option<Url>,
}

impl Core {
    /// `start` is where reconnections start: the URL given, not the node
    /// a manager redirected to.
    pub(super) fn new(
        start: Url,
        given: &str,
        options: XrootdOptions,
        first: Arc<Session>,
    ) -> Self {
        Self {
            url: start,
            given: given.to_owned(),
            options,
            len: first.stat.size,
            seen: Seen::of(&first),
            state: Mutex::new(State {
                session: Some(first),
                next: None,
            }),
        }
    }

    /// The live session, if any.
    pub(super) fn current(&self) -> Option<Arc<Session>> {
        let s = lock(&self.state);
        s.session.as_ref().filter(|s| !s.conn.is_broken()).cloned()
    }

    /// Where a new session starts.
    pub(super) fn start(&self) -> Url {
        lock(&self.state)
            .next
            .take()
            .unwrap_or_else(|| self.url.clone())
    }

    /// Makes `session` current, if it opened the file first seen.
    pub(super) fn install(&self, session: Session) -> Result<Arc<Session>, Failure> {
        if let Some(why) = self.seen.changed(&Seen::of(&session)) {
            return Err(Failure::Fatal(invalid(format!(
                "{} changed on the server while it was read ({why})",
                self.url.display()
            ))));
        }
        let session = Arc::new(session);
        lock(&self.state).session = Some(Arc::clone(&session));
        Ok(session)
    }

    /// Drops `session` (if still current), to start again from `next`.
    pub(super) fn invalidate(&self, session: &Arc<Session>, next: Option<Url>) {
        let current = {
            let mut s = lock(&self.state);
            if next.is_some() {
                s.next = next;
            }
            s.session.take_if(|x| Arc::ptr_eq(x, session))
        };
        // Without the lock: a request being written holds the connection
        // for up to the timeout, and the other reads need not wait for it.
        if let Some(session) = current {
            session.conn.give_up();
        }
    }

    /// After a failed attempt on `session`: a lost connection or a redirect
    /// starts on a new one. A request that failed alone leaves it to the
    /// other reads.
    pub(super) fn after<T>(&self, session: &Arc<Session>, done: &Result<T, Failure>) {
        match done {
            Err(Failure::Lost(_)) => self.invalidate(session, None),
            Err(Failure::Redirect(to)) => self.invalidate(session, Some(to.clone())),
            _ => {}
        }
    }

    /// The error after the last retry.
    pub(super) fn exhausted(&self, e: &io::Error) -> io::Error {
        io::Error::new(
            e.kind(),
            format!(
                "{e} (after {} retries) for {}",
                self.options.retries,
                self.url.display()
            ),
        )
    }
}

/// A file served by XRootD (`root://`), read with `kXR_read` and
/// `kXR_readv` over one multiplexed connection.
///
/// For remote use, wrap it in [`ReadCache`](super::ReadCache) and
/// [`Coalesce`](super::Coalesce), as [`File::open_url`](crate::File::open_url)
/// does: coalesced ranges and a cache of the head and metadata.
#[derive(Debug)]
pub struct XrootdSource {
    core: Core,
    /// Held while a new session is made: one connection attempt at a time.
    connecting: Mutex<()>,
}

impl XrootdSource {
    /// Opens `url` (`root://host[:port]//path`, or `roots://` with the
    /// `xrootd-tls` feature) with `options`: the default ones have no
    /// token and no proxy ([`XrootdOptions::from_env`] finds those).
    ///
    /// Each read is one request: wrap the source in
    /// [`Coalesce`](super::Coalesce) and [`ReadCache`](super::ReadCache)
    /// (as [`File::open_url`](crate::File::open_url) does) to read a ROOT
    /// file the way remote files are best read.
    ///
    /// # Errors
    ///
    /// If the URL is not a `root://` or `roots://` URL, the server cannot
    /// be reached, or the file does not exist or is a directory;
    /// `Unsupported` if the server asks for a login these options and
    /// features cannot make (the message names what it asked for, and what
    /// is supported), or for TLS without the `xrootd-tls` feature or on a
    /// processor rhizoid's TLS does not run on; `PermissionDenied` if the
    /// server's certificate does not check or the server refuses the
    /// login.
    pub fn new(url: &str, options: XrootdOptions) -> io::Result<Self> {
        let start = Url::parse(url)?;
        let first = retrying(&options, &start, || open_session(&start, &options))?;
        Ok(Self {
            core: Core::new(start, url, options, Arc::new(first)),
            connecting: Mutex::new(()),
        })
    }

    /// The URL, as given.
    pub fn url(&self) -> &str {
        &self.core.given
    }

    fn session(&self) -> Result<Arc<Session>, Failure> {
        if let Some(s) = self.core.current() {
            return Ok(s);
        }
        let _one = lock(&self.connecting);
        // Another thread may have connected meanwhile.
        if let Some(s) = self.core.current() {
            return Ok(s);
        }
        let start = self.core.start();
        let session = open_session(&start, &self.core.options)?;
        self.core.install(session)
    }

    /// Runs the ops on `session`, filling `results`.
    fn run_on(
        &self,
        session: &Session,
        ops: &[Op],
        results: &mut [Option<Vec<Bytes>>],
    ) -> Result<(), Failure> {
        let open = (&session.conn, session.fh, &session.url);
        run_ops(open, &self.core.options, ops, results)
    }

    fn run(&self, ops: &[Op]) -> io::Result<Vec<Vec<Bytes>>> {
        let mut results: Vec<Option<Vec<Bytes>>> = vec![None; ops.len()];
        let options = &self.core.options;
        let (mut retries, mut redirects, mut given_up) = (0, 0, 0);
        let mut wait = options.backoff;
        loop {
            let attempt = self.session().and_then(|session| {
                let done = self.run_on(&session, ops, &mut results);
                self.core.after(&session, &done);
                done
            });
            match attempt {
                Ok(()) => {
                    return results
                        .into_iter()
                        .map(|r| r.ok_or_else(|| io::Error::other("a read was not done")))
                        .collect();
                }
                Err(Failure::Fatal(e)) => return Err(e),
                Err(Failure::Redirect(_)) => {
                    redirects += 1;
                    if redirects > options.max_redirects {
                        return Err(io::Error::other(format!(
                            "more than {} redirects reading {}",
                            options.max_redirects,
                            self.core.url.display()
                        )));
                    }
                }
                Err(Failure::GivenUp(_)) if given_up < MAX_GIVEN_UP => given_up += 1,
                Err(Failure::Retry(e) | Failure::Lost(e) | Failure::GivenUp(e)) => {
                    if retries == options.retries {
                        return Err(self.core.exhausted(&e));
                    }
                    retries += 1;
                    std::thread::sleep(wait);
                    wait = wait.saturating_mul(2);
                }
            }
        }
    }
}

/// Runs read ops on the file open as `fh` on `conn`, filling the
/// `results` not yet filled, at most `max_in_flight` at a time. After a
/// request that failed alone, the answers of those sent with it are still
/// taken: they are not asked again, and none is left to come on a
/// connection that goes on.
pub(super) fn run_ops(
    (conn, fh, url): (&Connection, FileHandle, &Url),
    options: &XrootdOptions,
    ops: &[Op],
    results: &mut [Option<Vec<Bytes>>],
) -> Result<(), Failure> {
    let todo: Vec<usize> = (0..ops.len()).filter(|&i| results[i].is_none()).collect();
    for window in todo.chunks(options.max_in_flight) {
        let mut tickets = Vec::with_capacity(window.len());
        for &i in window {
            let op = &ops[i];
            let t = conn.submit(op.max_body(), |sid| op.request(sid, fh))?;
            tickets.push((i, t));
        }
        let mut failed = Ok(());
        for (i, ticket) in tickets {
            match answer((conn, fh, url), options, &ops[i], ticket) {
                Ok(parts) => results[i] = Some(parts),
                Err(Failure::Retry(e)) => failed = Err(Failure::Retry(e)),
                Err(other) => return Err(other),
            }
        }
        failed?;
    }
    Ok(())
}

/// The bytes of `op`, sent as `ticket`, waits honoured.
fn answer(
    (conn, fh, url): (&Connection, FileHandle, &Url),
    options: &XrootdOptions,
    op: &Op,
    mut ticket: Ticket,
) -> Result<Vec<Bytes>, Failure> {
    let mut waits = 0;
    loop {
        let reply = ticket.wait(options.timeout)?;
        match proto::classify(reply.status, reply.body, url) {
            Outcome::Done(body) => return op.decode(body, fh),
            Outcome::Wait(d) if waits < MAX_WAITS => {
                waits += 1;
                std::thread::sleep(d);
                ticket = conn.submit(op.max_body(), |sid| op.request(sid, fh))?;
            }
            other => return Err(outcome_failure(other)),
        }
    }
}

/// Runs `attempt` until it succeeds, fails for good, or the retries run
/// out; redirects are the attempt's own business.
pub(super) fn retrying<T>(
    options: &XrootdOptions,
    url: &Url,
    mut attempt: impl FnMut() -> Result<T, Failure>,
) -> io::Result<T> {
    let mut wait = options.backoff;
    for n in 0..=options.retries {
        match attempt() {
            Ok(v) => return Ok(v),
            Err(Failure::Fatal(e)) => return Err(e),
            Err(Failure::Redirect(u)) => {
                return Err(io::Error::other(format!(
                    "unexpected redirect to {}",
                    u.display()
                )));
            }
            Err(Failure::Retry(e) | Failure::Lost(e) | Failure::GivenUp(e)) => {
                if n == options.retries {
                    return Err(io::Error::new(
                        e.kind(),
                        format!(
                            "{e} (after {} retries) for {}",
                            options.retries,
                            url.display()
                        ),
                    ));
                }
                std::thread::sleep(wait);
                wait = wait.saturating_mul(2);
            }
        }
    }
    Err(io::Error::other("no attempt was made"))
}

impl ReadAt for XrootdSource {
    fn len(&self) -> io::Result<u64> {
        Ok(self.core.len)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let mut out = self.read_ranges(std::slice::from_ref(&range))?;
        out.pop().ok_or_else(|| io::Error::other("no bytes read"))
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        let rs = check_ranges(ranges, self.core.len)?;
        let plan = Plan::new(&rs);
        if plan.ops.is_empty() {
            return Ok(vec![Bytes::new(); rs.len()]);
        }
        let results = self.run(&plan.ops)?;
        plan.assemble(&results)
    }
}

/// Fuzz entry: a server's byte stream through the response demultiplexer,
/// with requests of each kind in flight.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_stream(data: &[u8]) {
    let demux = Demux::default();
    let mut tickets = Vec::new();
    for max in [0, 16, 4096, MAX_CONTROL_BODY] {
        if let Ok((sid, slot)) = demux.register(max) {
            tickets.push((sid, slot));
        }
    }
    let mut r = data;
    while demux.pump(&mut r).is_ok() {}
    demux.break_with(Broken::lost(&io::Error::other("end")));
    for (_, slot) in tickets {
        let _ = lock(&slot.state).done.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reconnection to another data server may give another modification
    /// time for the same file, and is taken; another size, or another time
    /// from the same server, is a changed file, and the message says which.
    #[test]
    fn a_file_changed_is_told_from_a_replica() {
        let seen = |host: &str, size, mtime| Seen {
            host: host.to_owned(),
            port: 1095,
            size,
            mtime,
        };
        let first = seen("fst1.cern.ch", 2_286_901_718, 100);
        assert_eq!(
            first.changed(&seen("fst1.cern.ch", 2_286_901_718, 100)),
            None
        );
        assert_eq!(
            first.changed(&seen("fst2.cern.ch", 2_286_901_718, 200)),
            None
        );
        assert_eq!(
            first
                .changed(&seen("fst1.cern.ch", 2_286_901_718, 200))
                .as_deref(),
            Some(
                "fst1.cern.ch:1095 gives it the modification time 200, was 100 (same 2286901718 bytes)"
            )
        );
        assert_eq!(
            first.changed(&seen("fst2.cern.ch", 5, 100)).as_deref(),
            Some("5 bytes, was 2286901718")
        );
        let other_port = Seen {
            port: 1096,
            ..seen("fst1.cern.ch", 2_286_901_718, 200)
        };
        assert_eq!(first.changed(&other_port), None);
    }

    /// Without rhizoid's TLS, the client says it is not able to (so that
    /// a server does not upgrade a `root://` read it cannot do), and a
    /// `roots://` read is refused before connecting, saying why; a
    /// configuration of the caller's is used as it is.
    #[cfg(feature = "xrootd-tls")]
    #[test]
    fn tls_is_offered_only_where_it_runs() {
        let none = XrootdOptions::new();
        assert_eq!(tls_flags(&none, false, false).expect("plain"), 0);
        let e = tls_flags(&none, true, false).expect_err("roots://");
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert_eq!(e.to_string(), super::super::tls::unsupported().to_string());
        assert_eq!(
            tls_flags(&none, false, true).expect("able"),
            proto::ABLE_TLS
        );
        assert_eq!(
            tls_flags(&none, true, true).expect("wanted"),
            proto::ABLE_TLS | proto::WANT_TLS
        );
        let config = rustls::ClientConfig::builder_with_provider(
            super::super::tls::provider().expect("provider"),
        )
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
        let given = XrootdOptions::new().tls(super::super::TlsConfig::new(config));
        assert_eq!(
            tls_flags(&given, true, false).expect("given"),
            proto::ABLE_TLS | proto::WANT_TLS
        );
    }

    /// `X509_CERT_FILE` is read where rhizoid's TLS runs, and left out
    /// where it does not.
    #[cfg(feature = "xrootd-tls")]
    #[test]
    fn the_bundle_of_authorities_needs_tls() {
        let dir = std::env::temp_dir().join(format!("rhizoid-cert-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("bundle.pem");
        std::fs::write(&file, b"no certificate").expect("write");
        let var = |name: &str| (name == "X509_CERT_FILE").then(|| file.clone().into_os_string());
        let skipped = XrootdOptions::new()
            .with_env(&var, None, false)
            .expect("left out");
        assert!(skipped.tls.is_none());
        let e = XrootdOptions::new()
            .with_env(&var, None, true)
            .expect_err("read");
        assert_eq!(
            e.to_string(),
            format!(
                "the bundle of authorities {} (X509_CERT_FILE): no certificate in the PEM given",
                file.display()
            )
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn plans_batch_small_ranges_and_split_large_ones() {
        let big = MAX_REQUEST * 2 + 5;
        let ranges = vec![0..10, 20..20, 30..40, 100..100 + big, 50..60];
        let plan = Plan::new(&ranges);
        assert_eq!(
            plan.ops,
            vec![
                Op::Read {
                    offset: 100,
                    len: u32::try_from(MAX_REQUEST).expect("16 MiB")
                },
                Op::Read {
                    offset: 100 + MAX_REQUEST,
                    len: u32::try_from(MAX_REQUEST).expect("16 MiB")
                },
                Op::Read {
                    offset: 100 + 2 * MAX_REQUEST,
                    len: 5
                },
                Op::ReadV(vec![(0, 10), (30, 10), (50, 10)]),
            ]
        );
        let results = vec![
            vec![Bytes::from(vec![1u8; 16 << 20])],
            vec![Bytes::from(vec![2u8; 16 << 20])],
            vec![Bytes::from_static(b"abcde")],
            vec![
                Bytes::from_static(b"0123456789"),
                Bytes::from_static(b"3333333333"),
                Bytes::from_static(b"5555555555"),
            ],
        ];
        let out = plan.assemble(&results).expect("assemble");
        assert_eq!(&out[0][..], b"0123456789");
        assert!(out[1].is_empty());
        assert_eq!(u64::try_from(out[3].len()).expect("len"), big);
        assert_eq!(&out[3][out[3].len() - 5..], b"abcde");
        assert_eq!(&out[4][..], b"5555555555");
    }

    #[test]
    fn plans_respect_the_readv_limits() {
        let ranges: Vec<Range<u64>> = (0..3000u64).map(|i| i * 10..i * 10 + 5).collect();
        let plan = Plan::new(&ranges);
        assert_eq!(plan.ops.len(), 3);
        assert!(plan.ops.iter().all(|op| match op {
            Op::ReadV(e) => e.len() <= MAX_READV_ELEMENTS,
            Op::Read { .. } => false,
        }));
        let ranges: Vec<Range<u64>> = (0..20u64)
            .map(|i| i * MAX_READV_ELEMENT..(i + 1) * MAX_READV_ELEMENT)
            .collect();
        let plan = Plan::new(&ranges);
        assert!(
            plan.ops
                .iter()
                .all(|op| u64::try_from(op.max_body()).expect("size") <= MAX_REQUEST + 16 * 1024)
        );
        assert_eq!(Plan::new(&[5..5, 7..7]).ops, vec![]);
    }

    fn frame(sid: StreamId, status: u16, body: &[u8]) -> Vec<u8> {
        let mut f = sid.to_vec();
        f.extend_from_slice(&status.to_be_bytes());
        f.extend_from_slice(&u32::try_from(body.len()).expect("len").to_be_bytes());
        f.extend_from_slice(body);
        f
    }

    #[test]
    #[expect(clippy::many_single_char_names, reason = "stream ids a to d")]
    fn the_demux_joins_parts_and_checks_sizes() {
        let demux = Demux::default();
        let (a, slot_a) = demux.register(6).expect("a");
        let (b, slot_b) = demux.register(4).expect("b");
        let mut stream = frame(a, OKSOFAR, b"abc");
        stream.extend(frame([0, 99], OK, b"stray")); // nobody asked: skipped
        stream.extend(frame(b, WAITRESP, &5i32.to_be_bytes()));
        // b's answer, as an asynchronous response inside kXR_attn.
        let inner = frame(b, OK, b"wxyz");
        let mut attn = 5008i32.to_be_bytes().to_vec();
        attn.extend_from_slice(&[0; 4]);
        attn.extend_from_slice(&inner);
        stream.extend(frame([0, 0], ATTN, &attn));
        stream.extend(frame(a, OK, b"def"));
        let mut r = &stream[..];
        while !r.is_empty() {
            demux.pump(&mut r).expect("pump");
        }
        let take = |s: &Arc<Slot>| lock(&s.state).done.take().expect("done").expect("ok");
        assert_eq!(take(&slot_a).body, b"abcdef");
        assert_eq!(lock(&slot_b.state).extra, Duration::from_secs(5));
        assert_eq!(take(&slot_b).body, b"wxyz");
        // More than asked: the stream is refused.
        let (c, _slot) = demux.register(2).expect("c");
        let bad = frame(c, OK, b"toolong");
        assert!(demux.pump(&mut &bad[..]).is_err());
        // An error body is control-sized whatever the request.
        let (d, slot_d) = demux.register(0).expect("d");
        let mut err = 3011i32.to_be_bytes().to_vec();
        err.extend_from_slice(b"no such file\0");
        demux
            .pump(&mut &frame(d, proto::ERROR, &err)[..])
            .expect("error");
        assert_eq!(take(&slot_d).status, proto::ERROR);
        // A broken connection fails what is in flight and what comes.
        let (_, slot_e) = demux.register(10).expect("e");
        assert!(!demux.is_broken());
        demux.break_with(Broken::lost(&io::Error::other("gone")));
        assert!(demux.is_broken());
        assert!(lock(&slot_e.state).done.take().expect("done").is_err());
        assert!(demux.register(1).is_err());
        // The first reason stays: what follows from it is not a new one.
        let failure = demux.break_with(Broken::GivenUp);
        assert!(matches!(failure, Failure::Lost(e) if e.to_string().ends_with("lost: gone")));
    }

    /// Too many requests in flight is no fault of the connection.
    #[test]
    fn a_full_connection_is_not_a_lost_one() {
        let demux = Demux::default();
        for _ in 0..0x8000 {
            demux.register(0).expect("room");
        }
        let failure = demux.register(0).expect_err("full");
        assert!(
            matches!(&failure, Failure::Retry(e) if e.to_string().contains("too many")),
            "{failure:?}"
        );
        assert!(!demux.is_broken());
    }

    /// Closing a connection waits for the request being written on it; the
    /// other reads do not wait, and are told at once.
    #[test]
    fn closing_a_connection_does_not_hold_the_other_reads() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let stream = TcpStream::connect(addr).expect("connect");
        let _server = listener.accept().expect("accept");
        let url = Url::parse("root://127.0.0.1//f").expect("url");
        let session = Arc::new(Session {
            conn: Connection::start(stream, None).expect("start"),
            fh: [0; 4],
            stat: Stat {
                size: 1,
                flags: 0,
                mtime: 0,
            },
            url: url.clone(),
        });
        let core = Core::new(url, "f", XrootdOptions::new(), Arc::clone(&session));
        let ticket = session.conn.submit(1, |_| Vec::new()).expect("submit");
        let writing = lock(&session.conn.writer);
        std::thread::scope(|s| {
            s.spawn(|| core.invalidate(&session, None));
            let failure = ticket.wait(Duration::from_secs(10)).expect_err("closed");
            assert!(matches!(failure, Failure::GivenUp(_)), "{failure:?}");
            assert!(core.state.try_lock().is_ok(), "held while it closes");
            assert!(core.current().is_none());
            drop(writing);
        });
    }

    /// A request given up leaves the demux, unless its stream id was
    /// handed to another since.
    #[test]
    fn requests_given_up_are_forgotten() {
        let demux = Arc::new(Demux::default());
        let (a, slot_a) = demux.register(1).expect("a");
        let (_, other) = demux.register(1).expect("other");
        demux.remove(a, &other);
        assert!(demux.get(a).is_some(), "not its slot");
        demux.remove(a, &slot_a);
        assert!(demux.get(a).is_none());
        let (b, slot) = demux.register(1).expect("b");
        drop(Ticket {
            sid: b,
            slot,
            demux: Arc::clone(&demux),
        });
        assert!(demux.get(b).is_none(), "dropped ticket");
    }

    /// An asynchronous answer whose lengths disagree breaks the stream.
    #[test]
    fn asynchronous_answers_must_agree_on_their_length() {
        let demux = Demux::default();
        let (a, _slot) = demux.register(8).expect("a");
        let mut attn = 5008i32.to_be_bytes().to_vec();
        attn.extend_from_slice(&[0; 4]);
        let mut inner = frame(a, OK, b"wxyz");
        inner[4..8].copy_from_slice(&5u32.to_be_bytes());
        attn.extend_from_slice(&inner);
        let e = demux
            .pump(&mut &frame([0, 0], ATTN, &attn)[..])
            .expect_err("disagree");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
    }

    #[test]
    fn options_keep_what_they_are_given() {
        let o = XrootdOptions::new()
            .retries(5)
            .backoff(Duration::from_millis(7))
            .timeout(Duration::ZERO)
            .max_redirects(3)
            .max_in_flight(0);
        assert_eq!(
            (
                o.retries,
                o.backoff,
                o.timeout,
                o.max_redirects,
                o.max_in_flight
            ),
            (5, Duration::from_millis(7), Duration::from_millis(1), 3, 1)
        );
        assert_eq!(XrootdOptions::new().max_in_flight(4).max_in_flight, 4);
    }
}
