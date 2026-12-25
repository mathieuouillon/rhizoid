//! A small XRootD server for source tests, written from the protocol
//! (`XProtocol.hh`): handshake, `kXR_protocol`, `kXR_login`, `kXR_auth`
//! (`unix`), `kXR_open`, `kXR_stat`, `kXR_read`, `kXR_readv`, `kXR_close`;
//! to write, `kXR_open` of a new file or for update, `kXR_write`,
//! `kXR_sync`, `kXR_truncate`. As XRootD's own server does, it lets one
//! client have a file open for writing, and no reader meanwhile.
//! Switchable behaviours: a manager that redirects opens to a data server
//! with a token, authentication required (`unix`, a bearer token by
//! `ztn`, or an X.509 proxy by `gsi`, feature `xrootd-gsi`, with
//! `gsi_server.rs`), TLS offered or required (feature `xrootd-tls`),
//! signed requests required (`kXR_sigver`, [`Signing`]), and injected
//! faults (waits, asynchronous answers, transient errors, dropped
//! connections, stalls, redirects while reading, a file that changes).
//!
//! Signatures are checked as `XrdXrootdProtocol::Process2` and
//! `XrdSecProtect::Verify` (6.2.1) do, from the table of
//! `XrdSecProtect.cc` written out again here: after a login by `gsi`
//! (the hash encrypted with the session key), or by `unix` or `ztn` when
//! forced (the bare hash); a request that needs one and has none, or a
//! wrong one, is answered `kXR_SigVerErr` and the connection is closed.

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
    /// Kerberos only, which no client here speaks.
    Krb5,
}

/// What `sec.level` asks: a level (1 compatible to 4 pedantic), `force`
/// (sign without an encryption key), `data` (`kXR_secOData`: the data of
/// writes too), and overrides (`sec.level` `+`/`-` request names), each a
/// request's index (its code less 3000) and 0, 1 or 2 (ignore, likely,
/// needed).
#[derive(Clone, Debug, Default)]
pub(crate) struct Signing {
    pub(crate) level: u8,
    pub(crate) force: bool,
    pub(crate) data: bool,
    pub(crate) overrides: Vec<(u8, u8)>,
}

/// From what level a request needs a signature, and from what level it
/// is "likely" (signed when it changes something), as `secTable` of
/// `XrdSecProtect.cc` (6.2.1) has them.
fn levels(request: u16) -> (Option<u8>, Option<u8>) {
    match request {
        // chmod, gpfile, mv, chkpoint, rm, rmdir, fattr, truncate.
        3002 | 3005 | 3009 | 3012 | 3014 | 3015 | 3020 | 3028 => (Some(1), None),
        3008 => (Some(2), None),    // mkdir
        3010 => (Some(2), Some(1)), // open
        3018 => (Some(3), Some(1)), // set
        // close, write, endsess, bind, pgwrite, pgread.
        3003 | 3019 | 3023 | 3024 | 3026 | 3030 => (Some(3), None),
        3001 => (Some(4), Some(3)), // query
        // dirlist, read, sync, stat, prepare, statx, readv, locate.
        3004 | 3013 | 3016 | 3017 | 3021 | 3022 | 3025 | 3027 => (Some(4), None),
        _ => (None, None),
    }
}

/// Whether request `h` needs a signature (`NEED2SECURE`).
fn needs_signature(signing: &Signing, h: &[u8; 24]) -> bool {
    let request = u16::from_be_bytes([h[2], h[3]]);
    let level = signing.level.min(4);
    let (needed, likely) = levels(request);
    let mut need = if needed.is_some_and(|n| level >= n) {
        2
    } else {
        u8::from(likely.is_some_and(|n| level >= n))
    };
    if let Some(index) = request.checked_sub(3000).and_then(|i| u8::try_from(i).ok()) {
        for &(i, n) in &signing.overrides {
            if i == index {
                need = n.min(2);
            }
        }
    }
    match need {
        0 => false,
        1 => match request {
            // kXR_delete, kXR_new, kXR_open_updt, kXR_open_apnd.
            3010 => u16::from_be_bytes([h[6], h[7]]) & 0x022a != 0,
            // kXR_Qopaque, kXR_Qopaquf, kXR_Qopaqug.
            3001 => matches!(u16::from_be_bytes([h[4], h[5]]), 16 | 32 | 64),
            // A modifier.
            3018 => h[19] != 0,
            _ => true,
        },
        _ => true,
    }
}

/// SHA-256 of `parts`, where sha2 is had (rhizoid-io's `xrootd`; other
/// crates' tests that share this server never sign, and get nothing).
#[cfg(feature = "xrootd")]
fn sha256(parts: &[&[u8]]) -> Vec<u8> {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

#[cfg(not(feature = "xrootd"))]
fn sha256(_: &[&[u8]]) -> Vec<u8> {
    Vec::new()
}

/// The server's half of signing, after a login: the session key, if any,
/// and the last sequence number.
struct Protect {
    signing: Signing,
    key: Option<[u8; 16]>,
    last: u64,
}

impl Protect {
    /// `New4Server`: none without a key unless forced.
    fn after_login(b: &Behaviour, key: Option<[u8; 16]>) -> Option<Self> {
        let signing = lock(&b.signing).clone()?;
        (key.is_some() || signing.force).then_some(Self {
            signing,
            key,
            last: 0,
        })
    }

    /// `Verify`: the request `h` with its data, against its `kXR_sigver`.
    fn verify(
        &mut self,
        sigver: Option<([u8; 24], Vec<u8>)>,
        h: &[u8; 24],
        data: &[u8],
    ) -> Result<bool, &'static str> {
        let Some((sig, signature)) = sigver else {
            return Err("Request not signed");
        };
        let seqno = be64(&sig[8..16]);
        if seqno <= self.last {
            return Err("Incorrect signature sequence");
        }
        if sig[..2] != h[..2] {
            return Err("Signature streamid mismatch");
        }
        if sig[4..6] != h[2..4] {
            return Err("Signature requestid mismatch");
        }
        if sig[6] != 0 {
            return Err("Unsupported signature version");
        }
        if sig[16] & 0x0f != 0x01 {
            return Err("Unsupported signature hash");
        }
        if sig[16] & 0x80 != 0 {
            return Err("Unsupported signature key");
        }
        let hash = match self.key {
            #[cfg(feature = "xrootd-gsi")]
            Some(key) => {
                use aes::cipher::block_padding::Pkcs7;
                use aes::cipher::{BlockModeDecrypt as _, KeyIvInit as _};
                let (iv, body) = signature
                    .split_first_chunk::<16>()
                    .ok_or("Invalid signature hash length")?;
                cbc::Decryptor::<aes::Aes128>::new(&key.into(), iv.into())
                    .decrypt_padded_vec::<Pkcs7>(body)
                    .map_err(|_| "Signature decryption failed")?
            }
            _ => signature,
        };
        if hash.len() != 32 {
            return Err("Invalid signature hash length");
        }
        let with_data = !data.is_empty() && sig[7] & 0x01 == 0;
        let parts: [&[u8]; 3] = [&sig[8..16], h, if with_data { data } else { &[] }];
        let computed = sha256(&parts);
        if computed.as_slice() != hash.as_slice() {
            return Err("Signature hash mismatch");
        }
        self.last = seqno;
        Ok(with_data)
    }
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

/// Reads the server refuses beside others that wait: see
/// [`Behaviour::refuse`].
#[derive(Copy, Clone, Debug)]
pub(crate) struct Refuse {
    /// The offset of the `kXR_read`s refused.
    pub(crate) at: u64,
    /// How: an error of this code, or (`None`) a redirect to this server.
    pub(crate) error: Option<i32>,
    /// While more than 0, answers to the other `kXR_read`s are held (without TLS); each
    /// refusal takes one, and the last sends what is held.
    pub(crate) left: usize,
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
    /// Signed requests required, after the login.
    pub(crate) signing: Mutex<Option<Signing>>,
    /// The requests whose signature checked: each one's code, and whether
    /// its data was signed.
    pub(crate) signed: Mutex<Vec<(u16, bool)>>,
    /// Signatures required, but not announced in the protocol answer.
    pub(crate) signing_unannounced: AtomicBool,
    /// Signatures sent for requests that needed none.
    pub(crate) needless_signatures: AtomicU64,
    /// Tokens received by `kXR_auth`.
    pub(crate) tokens: Mutex<Vec<String>>,
    /// The server's side of GSI, for [`Auth::Gsi`].
    #[cfg(feature = "xrootd-gsi")]
    pub(crate) gsi: Mutex<Option<Arc<super::gsi_server::GsiServer>>>,
    /// The subjects of the users logged in by GSI.
    pub(crate) gsi_users: Mutex<Vec<String>>,
    /// Redirect every open to this port (with `?token=secret`).
    pub(crate) redirect_to: AtomicU16,
    /// Redirect each open to the next of these ports, the last again and
    /// again: a manager's choice of replicas.
    pub(crate) replicas: Mutex<Vec<u16>>,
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
    /// Refuse the reads at one offset, the others in flight meanwhile.
    pub(crate) refuse: Mutex<Option<Refuse>>,
    /// Answers held for [`refuse`](Self::refuse), in all.
    pub(crate) held_reads: AtomicU64,
    /// Those answers, and where they go.
    pub(crate) held_answers: Mutex<Vec<(TcpStream, Vec<u8>)>>,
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
        let provider = Arc::new(rustls_graviola::default_provider());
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

/// A redirect to this server, at `port`.
fn redirect(sid: [u8; 2], port: u16) -> Vec<u8> {
    let mut body = i32::from(port).to_be_bytes().to_vec();
    body.extend_from_slice(b"127.0.0.1");
    frame(sid, REDIRECT, &body)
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
    let mut protect: Option<Protect> = None;
    let mut sigver: Option<([u8; 24], Vec<u8>)> = None;
    #[cfg(feature = "xrootd-gsi")]
    let mut gsi_state: Option<super::gsi_server::State> = None;
    #[cfg(feature = "xrootd-gsi")]
    let mut delegating: Option<Box<super::gsi_server::Delegating>> = None;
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
        // A signature, for the request that follows.
        if request == 3029 {
            sigver = Some((h, data));
            continue;
        }
        match &mut protect {
            Some(p) if needs_signature(&p.signing, &h) => {
                match p.verify(sigver.take(), &h, &data) {
                    Ok(with_data) => lock(&b.signed).push((request, with_data)),
                    Err(e) => {
                        stream.write_all(&error(sid, 3022, e))?;
                        stream.shutdown()?;
                        return Ok(());
                    }
                }
            }
            _ => {
                if sigver.take().is_some() {
                    b.needless_signatures.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let is_data = matches!(request, 3013 | 3025);
        if request == 3013
            && let Some(refuse) = lock(&b.refuse).as_mut()
            && be64(&params[4..12]) == refuse.at
        {
            stream.write_all(&match refuse.error {
                Some(code) => error(sid, code, "refused"),
                None => redirect(sid, port),
            })?;
            refuse.left = refuse.left.saturating_sub(1);
            if refuse.left == 0 {
                for (mut to, answer) in std::mem::take(&mut *lock(&b.held_answers)) {
                    // The client may be gone.
                    let _ = to.write_all(&answer);
                }
            }
            continue;
        }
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
                stream.write_all(&redirect(sid, port))?;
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
                // kXR_secreqs asked: the signing requirements.
                let announced =
                    params[4] & 0x01 != 0 && !b.signing_unannounced.load(Ordering::Relaxed);
                if let (Some(s), true) = (lock(&b.signing).clone(), announced) {
                    let options = u8::from(s.data) | (u8::from(s.force) << 1);
                    let count = u8::try_from(s.overrides.len()).expect("overrides");
                    body.extend_from_slice(&[b'S', 0, 0, options, s.level, count]);
                    for (index, need) in &s.overrides {
                        body.extend_from_slice(&[*index, *need]);
                    }
                }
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
                    Auth::Krb5 => body.extend_from_slice(b"&P=krb5,xrootd/localhost@EXAMPLE.ORG\0"),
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
                        protect = Protect::after_login(b, None);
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
                use super::gsi_server::{Login, Next};
                // The login done, or the next message to send.
                let server = lock(&b.gsi).clone();
                let step: Result<Result<Login, Vec<u8>>, String> =
                    match (server, gsi_state.take(), delegating.take()) {
                        (None, ..) => Err("gsi is not configured on this server".to_owned()),
                        (Some(server), _, Some(state)) => {
                            super::gsi_server::sigpxy(&server, state, &data).map(Ok)
                        }
                        (Some(server), None, None) => super::gsi_server::certreq(&server, &data)
                            .map(|(answer, state)| {
                                gsi_state = Some(state);
                                Err(answer)
                            }),
                        (Some(server), Some(state), None) => {
                            super::gsi_server::cert(&server, &state, &data).map(|next| match next {
                                Next::Done(login) => Ok(login),
                                Next::Delegate(answer, state) => {
                                    delegating = Some(state);
                                    Err(answer)
                                }
                            })
                        }
                    };
                match step {
                    Ok(Ok(login)) => {
                        lock(&b.gsi_users).push(login.user);
                        logged_in = true;
                        protect = Protect::after_login(b, Some(login.key));
                        frame(sid, OK, &[])
                    }
                    Ok(Err(answer)) => frame(sid, AUTHMORE, &answer),
                    Err(e) => {
                        let code = lock(&b.gsi).as_ref().map_or(3030, |g| g.refusal_code());
                        error(sid, code, &e)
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
                    protect = Protect::after_login(b, None);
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
                let mut to = b.redirect_to.load(Ordering::Relaxed);
                {
                    let mut replicas = lock(&b.replicas);
                    if let Some(&next) = replicas.first() {
                        to = next;
                        if replicas.len() > 1 {
                            replicas.remove(0);
                        }
                    }
                }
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
        if request == 3013
            && let Conn::Plain(to) = &stream
        {
            // Locked until it is held: the last refusal sends what is.
            let refuse = lock(&b.refuse);
            if refuse.is_some_and(|r| r.left > 0) {
                lock(&b.held_answers).push((to.try_clone()?, out));
                b.held_reads.fetch_add(1, Ordering::Relaxed);
                continue;
            }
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
