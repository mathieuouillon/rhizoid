//! A small XRootD server for source tests, written from the protocol
//! (`XProtocol.hh`): handshake, `kXR_protocol`, `kXR_login`, `kXR_auth`
//! (`unix`), `kXR_open`, `kXR_stat`, `kXR_read`, `kXR_readv`, `kXR_close`;
//! to write, `kXR_open` of a new file or for update, `kXR_write`,
//! `kXR_sync`, `kXR_truncate`. As XRootD's own server does, it lets one
//! client have a file open for writing, and no reader meanwhile.
//! Switchable behaviours: a manager that redirects opens to a data server
//! with a token, authentication required (`unix`, a bearer token by
//! `ztn`, or an X.509 proxy by `gsi`, feature `xrootd-gsi`, with
//! `gsi_server.rs`), TLS offered or required (feature `xrootd-tls`), and injected
//! faults (waits, asynchronous answers, transient errors, dropped
//! connections, stalls, redirects while reading, a file that changes).

#![allow(dead_code, reason = "each test file uses part of it")]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const OK: u16 = 0;
const OKSOFAR: u16 = 4000;
const ATTN: u16 = 4001;
const AUTHMORE: u16 = 4002;
const ERROR: u16 = 4003;
const REDIRECT: u16 = 4004;
const WAIT: u16 = 4005;
const WAITRESP: u16 = 4006;

/// What the server asks of logins.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Auth {
    #[default]
    None,
    Unix,
    GsiOnly,
    /// A bearer token ([`TOKEN`]), by `ztn`: over TLS only.
    Ztn,
    /// An X.509 proxy, by `gsi` ([`Behaviour::gsi`]), or `unix`.
    Gsi,
}

/// The bearer token the server takes.
pub(crate) const TOKEN: &str = "a.bearer.token";

/// A connection: the socket, or a TLS session over it.
enum Conn {
    Plain(TcpStream),
    #[cfg(feature = "xrootd-tls")]
    Tls(Box<rustls::StreamOwned<rustls::ServerConnection, TcpStream>>),
}

impl Conn {
    fn shutdown(&self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.shutdown(Shutdown::Both),
            #[cfg(feature = "xrootd-tls")]
            Self::Tls(s) => s.sock.shutdown(Shutdown::Both),
        }
    }

    fn is_tls(&self) -> bool {
        !matches!(self, Self::Plain(_))
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            #[cfg(feature = "xrootd-tls")]
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            #[cfg(feature = "xrootd-tls")]
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            #[cfg(feature = "xrootd-tls")]
            Self::Tls(s) => s.flush(),
        }
    }
}

/// What the server does; change it while it runs.
#[derive(Debug, Default)]
pub(crate) struct Behaviour {
    pub(crate) auth: Mutex<Auth>,
    /// Flags `kXR_gotoTLS` in the protocol answer.
    pub(crate) tls_required: AtomicBool,
    /// Flags `kXR_tlsLogin`: TLS is required to log in, and started only
    /// for a client that asks for it.
    pub(crate) tls_for_login: AtomicBool,
    /// The certificate and key the server does TLS with, when it has TLS.
    #[cfg(feature = "xrootd-tls")]
    pub(crate) tls: Mutex<Option<Arc<rustls::ServerConfig>>>,
    /// Connections that went to TLS.
    pub(crate) tls_sessions: AtomicU64,
    /// Tokens received by `kXR_auth`.
    pub(crate) tokens: Mutex<Vec<String>>,
    /// The server's side of GSI, for [`Auth::Gsi`].
    #[cfg(feature = "xrootd-gsi")]
    pub(crate) gsi: Mutex<Option<Arc<super::gsi_server::GsiServer>>>,
    /// The subjects of the users logged in by GSI.
    pub(crate) gsi_users: Mutex<Vec<String>>,
    /// Redirect every open to this port (with `?token=secret`).
    pub(crate) redirect_to: AtomicU16,
    /// Refuse opens without `token=secret` in the CGI.
    pub(crate) require_token: AtomicBool,
    /// Answer opens without the stat (the client then asks `kXR_stat`).
    pub(crate) no_stat_in_open: AtomicBool,
    /// Data answers go out in `kXR_oksofar` parts of this many bytes.
    pub(crate) part_size: AtomicUsize,
    /// Answer the next N data requests with `kXR_wait 0`.
    pub(crate) wait_next: AtomicUsize,
    /// Answer the next N data requests with `kXR_waitresp`, then the
    /// answer inside `kXR_attn`.
    pub(crate) waitresp_next: AtomicUsize,
    /// Answer the next N data requests with `kXR_Overloaded`.
    pub(crate) overloaded_next: AtomicUsize,
    /// Close the connection on the next N data requests.
    pub(crate) drop_next: AtomicUsize,
    /// Never answer the next N data requests.
    pub(crate) stall_next: AtomicUsize,
    /// Redirect the next N data requests to this same server.
    pub(crate) redirect_read_next: AtomicUsize,
    /// Add this to the size reported for opens.
    pub(crate) size_skew: AtomicU64,
    /// Return this many bytes too few for the next N `kXR_read`s.
    pub(crate) short_next: AtomicUsize,
    /// Cut the last byte of the next N `kXR_readv` answers.
    pub(crate) short_readv_next: AtomicUsize,
    /// Answer the next N data requests with a `kXR_attn` whose lengths
    /// disagree (data the client cannot trust).
    pub(crate) bad_attn_next: AtomicUsize,
    /// Close the next N connections as soon as they are accepted.
    pub(crate) hangup_next: AtomicUsize,
    /// Close the connection after answering the next N data requests.
    pub(crate) hangup_after_next: AtomicUsize,
    /// How long a `kXR_waitresp` answer takes, in ms (0: 20 ms).
    pub(crate) waitresp_delay_ms: AtomicU64,
    /// Connections ended (by either side).
    pub(crate) disconnects: AtomicU64,
    pub(crate) connections: AtomicU64,
    pub(crate) logins: AtomicU64,
    pub(crate) opens: AtomicU64,
    pub(crate) reads: AtomicU64,
    pub(crate) readvs: AtomicU64,
    pub(crate) readv_elements: AtomicU64,
    pub(crate) closes: AtomicU64,
    pub(crate) stats: AtomicU64,
    /// User names received by `kXR_auth`.
    pub(crate) users: Mutex<Vec<String>>,
    /// Paths (with CGI) received by `kXR_open`.
    pub(crate) opened: Mutex<Vec<String>>,
    /// Files opened for writing, by path: what was written to them.
    pub(crate) written: Mutex<HashMap<String, Vec<u8>>>,
    pub(crate) writes: AtomicU64,
    pub(crate) syncs: AtomicU64,
    /// Answer this many writes with "no space left".
    pub(crate) full_next: AtomicUsize,
    /// Close the connection on a write.
    pub(crate) drop_writes: AtomicBool,
    /// Close the connection on the next write at an offset in this range:
    /// before writing it (`false`), or after, without answering (`true`).
    pub(crate) drop_write_at: Mutex<Option<(std::ops::Range<u64>, bool)>>,
    /// After a write at an offset in this range, answer the next write
    /// with "no space left".
    pub(crate) full_after_write_at: Mutex<Option<std::ops::Range<u64>>>,
    /// Answer closes with an error (the file is closed all the same).
    pub(crate) fail_close: AtomicBool,
    pub(crate) truncates: AtomicU64,
    /// Who has each file open: readers, and whether a writer.
    pub(crate) held: Mutex<HashMap<String, (usize, bool)>>,
}

pub(crate) struct Server {
    port: u16,
    pub(crate) behaviour: Arc<Behaviour>,
}

fn take(counter: &AtomicUsize) -> bool {
    let mut n = counter.load(Ordering::Relaxed);
    while n > 0 {
        match counter.compare_exchange(n, n - 1, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => n = now,
        }
    }
    false
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Server {
    /// Serves `files` (name → bytes) at `root://127.0.0.1:PORT//NAME`.
    pub(crate) fn start(files: Vec<(String, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let behaviour = Arc::new(Behaviour::default());
        let files: Arc<HashMap<String, Vec<u8>>> = Arc::new(
            files
                .into_iter()
                .map(|(n, d)| (format!("/{n}"), d))
                .collect(),
        );
        let b = Arc::clone(&behaviour);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (files, b) = (Arc::clone(&files), Arc::clone(&b));
                b.connections.fetch_add(1, Ordering::Relaxed);
                if take(&b.hangup_next) {
                    drop(stream);
                    b.disconnects.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                std::thread::spawn(move || {
                    let mut open = HashMap::new();
                    let _ = serve(stream, &files, &b, port, &mut open);
                    // The server closes what a connection left open.
                    for (path, _, writing) in open.into_values() {
                        release(&b, &path, writing);
                    }
                    b.disconnects.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        Self { port, behaviour }
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn url(&self, name: &str) -> String {
        format!("root://127.0.0.1:{}//{name}", self.port)
    }

    /// Gives the server TLS, with a certificate of its own for
    /// `127.0.0.1`: the certificate, for a client to trust.
    #[cfg(feature = "xrootd-tls")]
    pub(crate) fn enable_tls(&self) -> rustls::pki_types::CertificateDer<'static> {
        self.enable_tls_pem().0
    }

    /// As [`enable_tls`](Self::enable_tls), with the certificate in PEM
    /// too.
    #[cfg(feature = "xrootd-tls")]
    pub(crate) fn enable_tls_pem(&self) -> (rustls::pki_types::CertificateDer<'static>, String) {
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("cert");
        let pem = made.cert.pem();
        let cert = made.cert.der().clone();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key)
            .expect("server config");
        *lock(&self.behaviour.tls) = Some(Arc::new(config));
        (cert, pem)
    }
}

/// Lets a client have `path` open, as XRootD's server does: one writer,
/// and no reader meanwhile. The error answer otherwise.
fn hold(b: &Behaviour, path: &str, writing: bool) -> Result<(), String> {
    let mut held = lock(&b.held);
    let (readers, writer) = held.entry(path.to_owned()).or_default();
    if *writer {
        let which = if writing { "Output" } else { "Input" };
        return Err(format!(
            "{which} file {path} is already opened by 1 writer; open denied."
        ));
    }
    if writing && *readers > 0 {
        return Err(format!(
            "Output file {path} is already opened by {readers} reader{}; open denied.",
            if *readers == 1 { "" } else { "s" }
        ));
    }
    if writing {
        *writer = true;
    } else {
        *readers += 1;
    }
    Ok(())
}

fn release(b: &Behaviour, path: &str, writing: bool) {
    if let Some((readers, writer)) = lock(&b.held).get_mut(path) {
        if writing {
            *writer = false;
        } else {
            *readers = readers.saturating_sub(1);
        }
    }
}

/// What a file holds now: what was written to it, else the fixture.
fn content<'a>(
    written: &'a HashMap<String, Vec<u8>>,
    files: &'a HashMap<String, Vec<u8>>,
    path: &str,
) -> &'a [u8] {
    written
        .get(path)
        .or_else(|| files.get(path))
        .map_or(&[], Vec::as_slice)
}

fn frame(sid: [u8; 2], status: u16, body: &[u8]) -> Vec<u8> {
    let mut f = sid.to_vec();
    f.extend_from_slice(&status.to_be_bytes());
    f.extend_from_slice(&u32::try_from(body.len()).expect("len").to_be_bytes());
    f.extend_from_slice(body);
    f
}

fn error(sid: [u8; 2], code: i32, message: &str) -> Vec<u8> {
    let mut body = code.to_be_bytes().to_vec();
    body.extend_from_slice(message.as_bytes());
    body.push(0);
    frame(sid, ERROR, &body)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b.try_into().expect("4 bytes"))
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b.try_into().expect("8 bytes"))
}

/// A data answer, in `kXR_oksofar` parts when asked.
fn data_frames(sid: [u8; 2], data: &[u8], part: usize) -> Vec<u8> {
    if part == 0 || data.len() <= part {
        return frame(sid, OK, data);
    }
    let mut out = Vec::new();
    let mut chunks = data.chunks(part).peekable();
    while let Some(c) = chunks.next() {
        let status = if chunks.peek().is_some() { OKSOFAR } else { OK };
        out.extend(frame(sid, status, c));
    }
    out
}

#[expect(
    clippy::too_many_lines,
    reason = "one request handler, read top to bottom"
)]
fn serve(
    stream: TcpStream,
    files: &HashMap<String, Vec<u8>>,
    b: &Behaviour,
    port: u16,
    // Open files by handle: path, size when opened, whether for writing.
    open: &mut HashMap<[u8; 4], (String, u64, bool)>,
) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut stream = Conn::Plain(stream);
    let mut hs = [0u8; 20];
    stream.read_exact(&mut hs)?;
    assert_eq!(&hs[12..], &[0, 0, 0, 4, 0, 0, 0x07, 0xDC], "handshake");
    let mut reply = vec![0, 0, 0, 0, 0, 0, 0, 8];
    reply.extend_from_slice(&0x520u32.to_be_bytes());
    reply.extend_from_slice(&1u32.to_be_bytes()); // kXR_DataServer
    stream.write_all(&reply)?;
    let mut next_fh = 1u32;
    let mut logged_in = false;
    #[cfg(feature = "xrootd-gsi")]
    let mut gsi_state: Option<super::gsi_server::State> = None;
    loop {
        let mut h = [0u8; 24];
        if stream.read_exact(&mut h).is_err() {
            return Ok(());
        }
        let sid = [h[0], h[1]];
        let request = u16::from_be_bytes([h[2], h[3]]);
        let params = &h[4..20];
        let dlen = usize::try_from(be32(&h[20..])).expect("dlen");
        let mut data = vec![0u8; dlen];
        stream.read_exact(&mut data)?;
        let is_data = matches!(request, 3013 | 3025);
        if is_data {
            if take(&b.drop_next) {
                stream.shutdown()?;
                return Ok(());
            }
            if take(&b.stall_next) {
                continue;
            }
            if take(&b.wait_next) {
                let mut body = 0i32.to_be_bytes().to_vec();
                body.extend_from_slice(b"busy\0");
                stream.write_all(&frame(sid, WAIT, &body))?;
                continue;
            }
            if take(&b.overloaded_next) {
                stream.write_all(&error(sid, 3024, "overloaded"))?;
                continue;
            }
            if take(&b.bad_attn_next) {
                let mut attn = 5008i32.to_be_bytes().to_vec();
                attn.extend_from_slice(&[0; 4]);
                attn.extend_from_slice(&frame(sid, OK, &[1, 2, 3, 4])[..4]);
                attn.extend_from_slice(&99u32.to_be_bytes());
                attn.extend_from_slice(&[1, 2, 3, 4]);
                stream.write_all(&frame([0, 0], ATTN, &attn))?;
                continue;
            }
            if take(&b.redirect_read_next) {
                let mut body = i32::from(port).to_be_bytes().to_vec();
                body.extend_from_slice(b"127.0.0.1");
                stream.write_all(&frame(sid, REDIRECT, &body))?;
                continue;
            }
        }
        let out = match request {
            3006 => {
                let mut flags = 1u32; // kXR_isServer
                // kXR_ableTLS and kXR_wantTLS, of the request.
                let (able, want) = (params[4] & 0x02 != 0, params[4] & 0x04 != 0);
                #[cfg(feature = "xrootd-tls")]
                let config = lock(&b.tls).clone();
                #[cfg(not(feature = "xrootd-tls"))]
                let config: Option<()> = None;
                if config.is_some() {
                    flags |= 0x8000_0000; // kXR_haveTLS
                }
                if b.tls_for_login.load(Ordering::Relaxed) {
                    flags |= 0x0400_0000; // kXR_tlsLogin
                }
                let goto =
                    b.tls_required.load(Ordering::Relaxed) || (config.is_some() && able && want);
                if goto {
                    flags |= 0x4000_0000; // kXR_gotoTLS
                }
                let mut body = 0x520u32.to_be_bytes().to_vec();
                body.extend_from_slice(&flags.to_be_bytes());
                // The answer goes out as the connection is; TLS starts
                // after it.
                stream.write_all(&frame(sid, OK, &body))?;
                if goto {
                    #[cfg(feature = "xrootd-tls")]
                    if let (Some(config), Conn::Plain(plain)) = (config, &stream) {
                        let session =
                            rustls::ServerConnection::new(config).map_err(std::io::Error::other)?;
                        let mut tls = rustls::StreamOwned::new(session, plain.try_clone()?);
                        while tls.conn.is_handshaking() {
                            tls.conn.complete_io(&mut tls.sock)?;
                        }
                        b.tls_sessions.fetch_add(1, Ordering::Relaxed);
                        stream = Conn::Tls(Box::new(tls));
                        continue;
                    }
                    // A server that asks for TLS and has none: it hangs up.
                    stream.shutdown()?;
                    return Ok(());
                }
                continue;
            }
            3007 => {
                b.logins.fetch_add(1, Ordering::Relaxed);
                let mut body = vec![7u8; 16];
                match *lock(&b.auth) {
                    Auth::None => logged_in = true,
                    Auth::Unix => body.extend_from_slice(b"&P=gsi,v:10400,c:ssl&P=unix\0"),
                    Auth::GsiOnly => body.extend_from_slice(b"&P=gsi,v:10400,c:ssl\0"),
                    Auth::Ztn => {
                        body.extend_from_slice(b"&P=gsi,v:10400,c:ssl&P=ztn,TLS:0:4096:\0");
                    }
                    Auth::Gsi => {
                        #[cfg(feature = "xrootd-gsi")]
                        let gsi = lock(&b.gsi)
                            .as_ref()
                            .map_or_else(|| "gsi,v:10700,c:ssl".to_owned(), |g| g.offer());
                        #[cfg(not(feature = "xrootd-gsi"))]
                        let gsi = "gsi,v:10700,c:ssl";
                        body.extend_from_slice(format!("&P={gsi}&P=unix\0").as_bytes());
                    }
                }
                frame(sid, OK, &body)
            }
            // `ztn`: a header, the token's length with its NUL, the token.
            3000 if &params[12..] == b"ztn\0" => {
                let token = (data.len() > 10
                    && data.starts_with(b"ztn\0\0T\0\0")
                    && usize::from(u16::from_be_bytes([data[8], data[9]])) == data.len() - 10
                    && data.ends_with(b"\0"))
                .then(|| String::from_utf8_lossy(&data[10..data.len() - 1]).into_owned());
                if !stream.is_tls() {
                    error(sid, 3028, "ztn is for TLS connections")
                } else if let Some(token) = token {
                    let ok = token == TOKEN;
                    lock(&b.tokens).push(token);
                    if ok {
                        logged_in = true;
                        frame(sid, OK, &[])
                    } else {
                        error(sid, 3030, "the token is not valid")
                    }
                } else {
                    error(sid, 3030, "malformed ztn credentials")
                }
            }
            // `gsi`: two messages, as `gsi_server.rs` answers them.
            #[cfg(feature = "xrootd-gsi")]
            3000 if &params[12..] == b"gsi\0" => {
                let server = lock(&b.gsi).clone();
                match (server, gsi_state.take()) {
                    (None, _) => error(sid, 3030, "gsi is not configured on this server"),
                    (Some(server), None) => match super::gsi_server::certreq(&server, &data) {
                        Ok((answer, state)) => {
                            gsi_state = Some(state);
                            frame(sid, AUTHMORE, &answer)
                        }
                        Err(e) => error(sid, 3030, &e),
                    },
                    (Some(server), Some(state)) => {
                        match super::gsi_server::cert(&server, &state, &data) {
                            Ok(user) => {
                                lock(&b.gsi_users).push(user);
                                logged_in = true;
                                frame(sid, OK, &[])
                            }
                            Err(e) => error(sid, 3030, &e),
                        }
                    }
                }
            }
            3000 if &params[12..] != b"unix" => error(sid, 3030, "no such protocol"),
            3000 => {
                let ok = data.starts_with(b"unix\0") && data.ends_with(b"\0");
                if ok {
                    let user = String::from_utf8_lossy(&data[5..data.len() - 1]).into_owned();
                    lock(&b.users).push(user);
                    logged_in = true;
                    frame(sid, OK, &[])
                } else {
                    error(sid, 3030, "bad credentials")
                }
            }
            _ if !logged_in => error(sid, 3010, "not logged in"),
            3010 => {
                b.opens.fetch_add(1, Ordering::Relaxed);
                let full = String::from_utf8_lossy(&data).into_owned();
                lock(&b.opened).push(full.clone());
                let (path, cgi) = full.split_once('?').unwrap_or((&full, ""));
                let options = u16::from_be_bytes([params[2], params[3]]);
                // kXR_delete: a new file; kXR_open_updt alone: an update.
                let new = options & 0x0002 != 0;
                let update = !new && options & 0x0020 != 0;
                if new {
                    assert_eq!(options, 0x0002 | 0x0020 | 0x0100, "a new file, updated");
                    assert_eq!(u16::from_be_bytes([params[0], params[1]]), 0o644, "mode");
                } else if update {
                    assert_eq!(options, 0x0020 | 0x0400, "an update, with the stat");
                    assert_eq!(u16::from_be_bytes([params[0], params[1]]), 0, "mode");
                } else {
                    assert_eq!(options & 0x0010, 0x0010, "kXR_open_read");
                }
                let to = b.redirect_to.load(Ordering::Relaxed);
                let there = lock(&b.written).contains_key(path) || files.contains_key(path);
                if (new || update) && to == 0 {
                    if path.starts_with("/readonly/") {
                        error(sid, 3010, "not authorized to write")
                    } else if update && !there {
                        error(sid, 3011, "no such file")
                    } else if let Err(e) = hold(b, path, true) {
                        error(sid, 3003, &e)
                    } else {
                        let mut written = lock(&b.written);
                        if new {
                            // kXR_delete: a file that was there is replaced.
                            written.insert(path.to_owned(), Vec::new());
                        } else if !written.contains_key(path) {
                            let fixture = files.get(path).cloned().unwrap_or_default();
                            written.insert(path.to_owned(), fixture);
                        }
                        let size = written.get(path).map_or(0, Vec::len) as u64;
                        let fh = next_fh.to_be_bytes();
                        next_fh += 1;
                        open.insert(fh, (path.to_owned(), size, true));
                        let mut body = fh.to_vec();
                        if update && !b.no_stat_in_open.load(Ordering::Relaxed) {
                            body.extend_from_slice(&[0; 8]);
                            body.extend_from_slice(format!("42 {size} 16 1700000000\0").as_bytes());
                        }
                        frame(sid, OK, &body)
                    }
                } else if to != 0 {
                    let mut body = i32::from(to).to_be_bytes().to_vec();
                    body.extend_from_slice(b"127.0.0.1?token=secret&x=1");
                    frame(sid, REDIRECT, &body)
                } else if b.require_token.load(Ordering::Relaxed)
                    && !cgi.split('&').any(|kv| kv == "token=secret")
                {
                    error(sid, 3010, "no token")
                } else if !there {
                    if path == "/dir" {
                        let fh = next_fh.to_be_bytes();
                        let mut body = fh.to_vec();
                        body.extend_from_slice(&[0; 8]);
                        body.extend_from_slice(b"1 4096 2 1700000000\0");
                        frame(sid, OK, &body)
                    } else {
                        error(sid, 3011, "no such file")
                    }
                } else if let Err(e) = hold(b, path, false) {
                    error(sid, 3003, &e)
                } else {
                    let len = content(&lock(&b.written), files, path).len();
                    let fh = next_fh.to_be_bytes();
                    next_fh += 1;
                    let size =
                        u64::try_from(len).expect("size") + b.size_skew.load(Ordering::Relaxed);
                    open.insert(fh, (path.to_owned(), size, false));
                    let mut body = fh.to_vec();
                    if options & 0x0400 != 0 && !b.no_stat_in_open.load(Ordering::Relaxed) {
                        body.extend_from_slice(&[0; 8]);
                        body.extend_from_slice(format!("42 {size} 16 1700000000\0").as_bytes());
                    }
                    frame(sid, OK, &body)
                }
            }
            3017 => {
                b.stats.fetch_add(1, Ordering::Relaxed);
                let fh: [u8; 4] = params[12..].try_into().expect("fh");
                match open.get(&fh) {
                    // As a server does: the size the file has now.
                    Some((path, _, _)) => {
                        let size = content(&lock(&b.written), files, path).len() as u64
                            + b.size_skew.load(Ordering::Relaxed);
                        frame(sid, OK, format!("42 {size} 16 1700000000\0").as_bytes())
                    }
                    None => error(sid, 3004, "file not open"),
                }
            }
            3013 => {
                b.reads.fetch_add(1, Ordering::Relaxed);
                let fh: [u8; 4] = params[..4].try_into().expect("fh");
                let offset = usize::try_from(be64(&params[4..12])).expect("offset");
                let len = usize::try_from(be32(&params[12..])).expect("len");
                match open.get(&fh) {
                    Some((path, _, _)) => {
                        let written = lock(&b.written);
                        let file = content(&written, files, path);
                        let end = (offset + len).min(file.len());
                        let mut bytes = file.get(offset.min(end)..end).unwrap_or_default();
                        if take(&b.short_next) && !bytes.is_empty() {
                            bytes = &bytes[..bytes.len() - 1];
                        }
                        data_frames(sid, bytes, b.part_size.load(Ordering::Relaxed))
                    }
                    None => error(sid, 3004, "file not open"),
                }
            }
            3025 => {
                b.readvs.fetch_add(1, Ordering::Relaxed);
                assert!(dlen % 16 == 0 && dlen / 16 <= 1024, "readv list");
                let mut body = Vec::new();
                let mut bad = None;
                for e in data.as_chunks::<16>().0 {
                    b.readv_elements.fetch_add(1, Ordering::Relaxed);
                    let fh: [u8; 4] = e[..4].try_into().expect("fh");
                    let len = usize::try_from(be32(&e[4..8])).expect("len");
                    let offset = usize::try_from(be64(&e[8..])).expect("offset");
                    assert!(len <= 2_097_136, "readv element of {len} bytes");
                    let Some((path, _, _)) = open.get(&fh) else {
                        bad = Some(error(sid, 3004, "file not open"));
                        break;
                    };
                    let written = lock(&b.written);
                    let file = content(&written, files, path);
                    let end = (offset + len).min(file.len());
                    let bytes = file.get(offset.min(end)..end).unwrap_or_default();
                    body.extend_from_slice(&fh);
                    body.extend_from_slice(&u32::try_from(bytes.len()).expect("len").to_be_bytes());
                    body.extend_from_slice(&u64::try_from(offset).expect("offset").to_be_bytes());
                    body.extend_from_slice(bytes);
                }
                if take(&b.short_readv_next) {
                    body.pop();
                }
                bad.unwrap_or_else(|| data_frames(sid, &body, b.part_size.load(Ordering::Relaxed)))
            }
            3019 if b.drop_writes.load(Ordering::Relaxed) => {
                stream.shutdown()?;
                return Ok(());
            }
            3019 => {
                b.writes.fetch_add(1, Ordering::Relaxed);
                let fh: [u8; 4] = params[..4].try_into().expect("fh");
                let offset = usize::try_from(be64(&params[4..12])).expect("offset");
                let drop_here = {
                    let mut at = lock(&b.drop_write_at);
                    match &*at {
                        Some((range, after)) if range.contains(&(offset as u64)) => {
                            let after = *after;
                            *at = None;
                            Some(after)
                        }
                        _ => None,
                    }
                };
                let mut written = lock(&b.written);
                let target = open
                    .get(&fh)
                    .filter(|(_, _, writing)| *writing)
                    .and_then(|(path, _, _)| written.get_mut(path));
                match target {
                    _ if drop_here == Some(false) => {
                        stream.shutdown()?;
                        return Ok(());
                    }
                    _ if take(&b.full_next) => error(sid, 3008, "no space left on device"),
                    Some(file) => {
                        if file.len() < offset + data.len() {
                            file.resize(offset + data.len(), 0);
                        }
                        file[offset..offset + data.len()].copy_from_slice(&data);
                        let mut after = lock(&b.full_after_write_at);
                        if after.as_ref().is_some_and(|r| r.contains(&(offset as u64))) {
                            *after = None;
                            b.full_next.store(1, Ordering::Relaxed);
                        }
                        drop(after);
                        if drop_here == Some(true) {
                            stream.shutdown()?;
                            return Ok(());
                        }
                        frame(sid, OK, &[])
                    }
                    None => error(sid, 3004, "file not open for writing"),
                }
            }
            3028 => {
                b.truncates.fetch_add(1, Ordering::Relaxed);
                let fh: [u8; 4] = params[..4].try_into().expect("fh");
                let len = usize::try_from(be64(&params[4..12])).expect("len");
                let mut written = lock(&b.written);
                let target = open
                    .get(&fh)
                    .filter(|(_, _, writing)| *writing)
                    .and_then(|(path, _, _)| written.get_mut(path));
                match target {
                    Some(file) => {
                        file.resize(len, 0);
                        frame(sid, OK, &[])
                    }
                    None => error(sid, 3004, "file not open for writing"),
                }
            }
            3016 => {
                b.syncs.fetch_add(1, Ordering::Relaxed);
                frame(sid, OK, &[])
            }
            3003 => {
                b.closes.fetch_add(1, Ordering::Relaxed);
                let fh: [u8; 4] = params[..4].try_into().expect("fh");
                if let Some((path, _, writing)) = open.remove(&fh) {
                    release(b, &path, writing);
                }
                if b.fail_close.load(Ordering::Relaxed) {
                    error(sid, 3007, "close failed")
                } else {
                    frame(sid, OK, &[])
                }
            }
            _ => error(sid, 3013, "unsupported request"),
        };
        if is_data && take(&b.waitresp_next) {
            // "Wait for an answer", then the answer, asynchronously.
            stream.write_all(&frame(sid, WAITRESP, &1i32.to_be_bytes()))?;
            let delay = match b.waitresp_delay_ms.load(Ordering::Relaxed) {
                0 => 20,
                ms => ms,
            };
            std::thread::sleep(Duration::from_millis(delay));
            let mut attn = 5008i32.to_be_bytes().to_vec();
            attn.extend_from_slice(&[0; 4]);
            // One embedded response: join the parts.
            let joined = join_parts(&out);
            attn.extend_from_slice(&joined);
            stream.write_all(&frame([0, 0], ATTN, &attn))?;
            continue;
        }
        stream.write_all(&out)?;
        if is_data && take(&b.hangup_after_next) {
            stream.shutdown()?;
            return Ok(());
        }
    }
}

/// The frames of an answer as one `kXR_ok` frame.
fn join_parts(frames: &[u8]) -> Vec<u8> {
    let mut sid = [0u8; 2];
    let mut status = OK;
    let mut body = Vec::new();
    let mut pos = 0;
    while pos + 8 <= frames.len() {
        sid = [frames[pos], frames[pos + 1]];
        status = u16::from_be_bytes([frames[pos + 2], frames[pos + 3]]);
        let len = usize::try_from(be32(&frames[pos + 4..pos + 8])).expect("len");
        body.extend_from_slice(&frames[pos + 8..pos + 8 + len]);
        pos += 8 + len;
    }
    frame(sid, if status == OKSOFAR { OK } else { status }, &body)
}
