//! The XRootD wire format (protocol 5, as in `XProtocol.hh`): the requests
//! the client sends, the response frames, and the bodies it reads. Pure
//! functions over bytes, shared by the blocking and async sources and
//! reached by a fuzz target: nothing here trusts a length it reads.
//!
//! Every integer is big-endian. A request is a 24-byte header
//! (`streamid[2] requestid:u16 params[16] dlen:i32`) and `dlen` bytes; a
//! response is an 8-byte header (`streamid[2] status:u16 dlen:i32`) and
//! `dlen` bytes.

use std::io;
use std::time::Duration;

use bytes::Bytes;

/// The port of `root://` URLs that name none.
pub(super) const DEFAULT_PORT: u16 = 1094;
/// The protocol version announced: 5.0.0, the first that negotiates TLS,
/// so a server that requires TLS says so instead of failing later.
const PROTOCOL_VERSION: u32 = 0x0000_0500;

// Request codes (`XRequestTypes`).
const AUTH: u16 = 3000;
const CLOSE: u16 = 3003;
const PROTOCOL: u16 = 3006;
const LOGIN: u16 = 3007;
const OPEN: u16 = 3010;
const READ: u16 = 3013;
const SYNC: u16 = 3016;
const STAT: u16 = 3017;
const WRITE: u16 = 3019;
const TRUNCATE: u16 = 3028;
const READV: u16 = 3025;

// Response status codes (`XResponseType`).
pub(super) const OK: u16 = 0;
pub(super) const OKSOFAR: u16 = 4000;
pub(super) const ATTN: u16 = 4001;
pub(super) const AUTHMORE: u16 = 4002;
pub(super) const ERROR: u16 = 4003;
pub(super) const REDIRECT: u16 = 4004;
pub(super) const WAIT: u16 = 4005;
pub(super) const WAITRESP: u16 = 4006;

/// `kXR_attn` action: an asynchronous response, embedded.
const ASYNRESP: i32 = 5008;

// `kXR_protocol` response flags.
const GOTO_TLS: u32 = 0x4000_0000;
/// `kXR_tlsData`, `kXR_tlsGPF`, `kXR_tlsLogin`, `kXR_tlsSess`: what a
/// client that logs in and reads may need TLS for.
const TLS_REQUIREMENTS: u32 = 0x0F00_0000;
/// `kXR_secreqs`, `kXR_ableTLS` and `kXR_wantTLS`, flags of the
/// `kXR_protocol` request: return the signing requirements, TLS can be
/// done, TLS is wanted.
pub(super) const SEC_REQS: u8 = 0x01;
// Said only by a client that has TLS (`xrootd-tls`).
#[cfg_attr(not(feature = "xrootd-tls"), allow(dead_code))]
pub(super) const ABLE_TLS: u8 = 0x02;
#[cfg_attr(not(feature = "xrootd-tls"), allow(dead_code))]
pub(super) const WANT_TLS: u8 = 0x04;

/// The most elements in one `kXR_readv` (`XrdProto::maxRvecsz`).
pub(super) const MAX_READV_ELEMENTS: usize = 1024;
/// The most bytes in one `kXR_readv` element (`XrdProto::maxRVdsz`).
pub(super) const MAX_READV_ELEMENT: u64 = 2_097_136;
/// The most body bytes accepted for a response that carries no file data
/// (errors, redirects, login and open replies).
pub(super) const MAX_CONTROL_BODY: usize = 256 << 10;
/// The longest wait a server may impose at once.
pub(super) const MAX_WAIT: Duration = Duration::from_secs(60);
/// The longest path and query accepted, in bytes.
const MAX_PATH: usize = 16 << 10;

/// Identifies a request on a connection, echoed by its response.
pub(super) type StreamId = [u8; 2];
/// A file handle, as `kXR_open` returns it.
pub(super) type FileHandle = [u8; 4];

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}

/// A request: the 24-byte header and its data.
fn frame(sid: StreamId, request: u16, params: [u8; 16], data: &[u8]) -> Vec<u8> {
    // Data is a path (bounded by `Url::parse`), a credential or a readv
    // list (bounded by `MAX_READV_ELEMENTS`): never near 2 GiB.
    let dlen = u32::try_from(data.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(24 + data.len());
    out.extend_from_slice(&sid);
    out.extend_from_slice(&request.to_be_bytes());
    out.extend_from_slice(&params);
    out.extend_from_slice(&dlen.to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// The initial handshake (`0 0 0 4 2012`), then `kXR_protocol`, sent
/// together as clients do.
pub(super) fn handshake_and_protocol(sid: StreamId, flags: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&4u32.to_be_bytes());
    out.extend_from_slice(&2012u32.to_be_bytes());
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    // flags: the signing requirements asked for, whether TLS can be done,
    // and is wanted. Then what comes next: kXR_ExpLogin.
    p[4] = flags;
    p[5] = 3;
    out.extend_from_slice(&frame(sid, PROTOCOL, p, &[]));
    out
}

/// `kXR_login` as user `user` (at most 8 bytes are sent).
pub(super) fn login(sid: StreamId, pid: u32, user: &str) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&pid.to_be_bytes());
    for (d, s) in p[4..12].iter_mut().zip(user.bytes()) {
        *d = s;
    }
    // ability2 (p[12]) and ability (p[13]) 0: plain redirects only;
    // capver: kXR_ver004 (asynchronous kXR_attn responses not asked).
    p[14] = 4;
    frame(sid, LOGIN, p, b"xrd.appname=rhizoid")
}

/// `kXR_auth` with the `unix` protocol's credentials: `unix\0user\0`.
pub(super) fn auth_unix(sid: StreamId, user: &str) -> Vec<u8> {
    let mut cred = b"unix\0".to_vec();
    cred.extend_from_slice(user.as_bytes());
    cred.push(0);
    auth(sid, "unix", &cred)
}

/// `kXR_open` for reading, asking for the file's stat (`kXR_retstat`).
pub(super) fn open(sid: StreamId, path: &str) -> Vec<u8> {
    let mut p = [0u8; 16];
    // mode (p[0..2]) 0; options: kXR_open_read | kXR_retstat.
    p[2..4].copy_from_slice(&(0x0010u16 | 0x0400).to_be_bytes());
    frame(sid, OPEN, p, path.as_bytes())
}

/// `kXR_open` of a new file for writing: it replaces one that is there
/// (`kXR_delete`), its directories are made (`kXR_mkpath`), and it is
/// readable by all and writable by its owner.
pub(super) fn open_new(sid: StreamId, path: &str) -> Vec<u8> {
    let mut p = [0u8; 16];
    // kXR_ur | kXR_uw | kXR_gr | kXR_or: the bits of 0644.
    p[..2].copy_from_slice(&0o644u16.to_be_bytes());
    // kXR_delete | kXR_open_updt | kXR_mkpath.
    p[2..4].copy_from_slice(&(0x0002u16 | 0x0020 | 0x0100).to_be_bytes());
    frame(sid, OPEN, p, path.as_bytes())
}

/// `kXR_open` of a file there is, to read and write it in place
/// (`kXR_open_updt`), asking for its stat (`kXR_retstat`). Servers let one
/// client at a time have a file open this way.
pub(super) fn open_update(sid: StreamId, path: &str) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[2..4].copy_from_slice(&(0x0020u16 | 0x0400).to_be_bytes());
    frame(sid, OPEN, p, path.as_bytes())
}

/// `kXR_truncate` of an open file to `len` bytes.
pub(super) fn truncate(sid: StreamId, fh: FileHandle, len: u64) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&fh);
    p[4..12].copy_from_slice(&len.to_be_bytes());
    frame(sid, TRUNCATE, p, &[])
}

/// `kXR_write` of `data` at `offset`.
pub(super) fn write(sid: StreamId, fh: FileHandle, offset: u64, data: &[u8]) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&fh);
    p[4..12].copy_from_slice(&offset.to_be_bytes());
    frame(sid, WRITE, p, data)
}

/// `kXR_sync`: what was written is on the server's storage.
pub(super) fn sync(sid: StreamId, fh: FileHandle) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&fh);
    frame(sid, SYNC, p, &[])
}

/// `kXR_stat` of an open file, by handle.
pub(super) fn stat(sid: StreamId, fh: FileHandle) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[12..].copy_from_slice(&fh);
    frame(sid, STAT, p, &[])
}

/// `kXR_read` of `len` bytes at `offset`.
pub(super) fn read(sid: StreamId, fh: FileHandle, offset: u64, len: u32) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&fh);
    p[4..12].copy_from_slice(&offset.to_be_bytes());
    p[12..].copy_from_slice(&len.to_be_bytes());
    frame(sid, READ, p, &[])
}

/// `kXR_readv` of `(offset, len)` elements, each at most
/// [`MAX_READV_ELEMENT`] bytes, at most [`MAX_READV_ELEMENTS`] of them.
pub(super) fn readv(sid: StreamId, fh: FileHandle, elements: &[(u64, u32)]) -> Vec<u8> {
    let mut list = Vec::with_capacity(16 * elements.len());
    for &(offset, len) in elements {
        list.extend_from_slice(&fh);
        list.extend_from_slice(&len.to_be_bytes());
        list.extend_from_slice(&offset.to_be_bytes());
    }
    frame(sid, READV, [0; 16], &list)
}

/// `kXR_close`.
pub(super) fn close(sid: StreamId, fh: FileHandle) -> Vec<u8> {
    let mut p = [0u8; 16];
    p[..4].copy_from_slice(&fh);
    frame(sid, CLOSE, p, &[])
}

/// A response header.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Header {
    pub(super) sid: StreamId,
    pub(super) status: u16,
    pub(super) len: usize,
}

/// Decodes a response header; a negative length is an error.
pub(super) fn parse_header(b: [u8; 8]) -> io::Result<Header> {
    let dlen = i32::from_be_bytes([b[4], b[5], b[6], b[7]]);
    let len =
        usize::try_from(dlen).map_err(|_| invalid(format!("negative response length {dlen}")))?;
    Ok(Header {
        sid: [b[0], b[1]],
        status: u16::from_be_bytes([b[2], b[3]]),
        len,
    })
}

/// The header embedded in a `kXR_attn` body that carries an asynchronous
/// response (`actnum = kXR_asynresp`, 4 reserved bytes, then the header);
/// `None` for the other actions.
pub(super) fn parse_asynresp(head: &[u8; 16]) -> io::Result<Option<Header>> {
    let action = i32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    if action != ASYNRESP {
        return Ok(None);
    }
    let mut h = [0u8; 8];
    h.copy_from_slice(&head[8..]);
    parse_header(h).map(Some)
}

fn be_i32(body: &[u8], at: usize) -> Option<i32> {
    let b = body.get(at..at + 4)?;
    Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Text from the server: up to the first NUL, lossily decoded.
fn text(body: &[u8]) -> String {
    let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
    String::from_utf8_lossy(&body[..end]).trim().to_owned()
}

/// The answer to the handshake: protocol version and server type.
pub(super) fn check_handshake(header: Header, body: &[u8]) -> io::Result<()> {
    if header.sid != [0, 0] || header.status != OK || body.len() != 8 {
        return Err(invalid(
            "the server did not answer the XRootD handshake (is it an XRootD server?)",
        ));
    }
    Ok(())
}

/// What a `kXR_protocol` answer says of TLS.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Tls {
    /// The connection goes on as it is.
    No,
    /// The server has TLS and requires it for what a client does after
    /// logging in, without asking for it now: asked for, it gives it.
    Required,
    /// TLS starts now, before anything else is sent (`kXR_gotoTLS`).
    Now,
}

/// The `kXR_protocol` answer: what the server says of TLS.
pub(super) fn check_protocol(body: &[u8]) -> io::Result<Tls> {
    let flags = be_i32(body, 4).ok_or_else(|| invalid("short kXR_protocol response"))?;
    let flags = u32::from_be_bytes(flags.to_be_bytes());
    Ok(if flags & GOTO_TLS != 0 {
        Tls::Now
    } else if flags & TLS_REQUIREMENTS != 0 {
        Tls::Required
    } else {
        Tls::No
    })
}

/// `kXR_auth` with the `ztn` protocol's credentials, a bearer token: the
/// header `ztn\0`, version 0, `T`, two reserved bytes; the token's length
/// with its NUL, in two bytes; the token and the NUL.
pub(super) fn auth_ztn(sid: StreamId, token: &str) -> io::Result<Vec<u8>> {
    let len = u16::try_from(token.len() + 1)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the token is too long"))?;
    let mut cred = b"ztn\0\0T\0\0".to_vec();
    cred.extend_from_slice(&len.to_be_bytes());
    cred.extend_from_slice(token.as_bytes());
    cred.push(0);
    Ok(auth(sid, "ztn", &cred))
}

/// The security protocols a `kXR_login` answer asks for, each with its
/// parameters: the body is a 16-byte session id, then, when
/// authentication is required, a token such as
/// `&P=unix&P=gsi,v:10000,c:ssl`. Empty when none is required.
pub(super) fn login_protocols(body: &[u8]) -> io::Result<Vec<(String, String)>> {
    let sec = body
        .get(16..)
        .ok_or_else(|| invalid("short kXR_login response"))?;
    let sec = text(sec);
    Ok(sec
        .split('&')
        .filter_map(|p| p.strip_prefix("P="))
        .map(|p| {
            let (name, params) = p.split_once(',').unwrap_or((p, ""));
            (name.to_owned(), params.to_owned())
        })
        .filter(|(name, _)| !name.is_empty())
        .collect())
}

/// `kXR_auth` with credentials of protocol `name` (at most 4 bytes, NUL
/// padded).
pub(super) fn auth(sid: StreamId, name: &str, credentials: &[u8]) -> Vec<u8> {
    let mut p = [0u8; 16];
    for (d, s) in p[12..].iter_mut().zip(name.bytes()) {
        *d = s;
    }
    frame(sid, AUTH, p, credentials)
}

/// A `kXR_error` body: code and message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ServerError {
    pub(super) code: i32,
    pub(super) message: String,
}

pub(super) fn parse_error(body: &[u8]) -> ServerError {
    ServerError {
        code: be_i32(body, 0).unwrap_or(0),
        message: body.get(4..).map(text).unwrap_or_default(),
    }
}

impl ServerError {
    /// Whether the same request may succeed if sent again.
    fn transient(&self) -> bool {
        matches!(
            self.code,
            3007 // kXR_IOError
            | 3012 // kXR_ServerError
            | 3014 // kXR_noserver
            | 3017 // kXR_Cancelled
            | 3020 // kXR_inProgress
            | 3024 // kXR_Overloaded
            | 3034 // kXR_ReqTimedOut
            | 3035 // kXR_TimerExpired
        )
    }

    fn kind(&self) -> io::ErrorKind {
        match self.code {
            3011 | 3029 => io::ErrorKind::NotFound, // kXR_NotFound, kXR_noReplicas
            // kXR_NotAuthorized, kXR_SigVerErr, kXR_AuthFailed
            3010 | 3022 | 3030 => io::ErrorKind::PermissionDenied,
            3013 | 3028 => io::ErrorKind::Unsupported, // kXR_Unsupported, kXR_TLSRequired
            // kXR_ArgInvalid..kXR_ArgTooLong, kXR_NotFile, kXR_isDirectory
            3000..=3002 | 3015 | 3016 => io::ErrorKind::InvalidInput,
            _ => io::ErrorKind::Other,
        }
    }

    fn into_io(self) -> io::Error {
        let message = if self.code == 3022 {
            // kXR_SigVerErr: a server that requires signatures it did not
            // announce, or that checks them otherwise.
            format!(
                "XRootD error 3022: the server refuses the request's signature (kXR_SigVerErr): \
                 {}; the server may require signatures it did not announce: tell its \
                 administrators, with its sec.level",
                self.message
            )
        } else {
            format!("XRootD error {}: {}", self.code, self.message)
        };
        io::Error::new(self.kind(), message)
    }
}

/// A `kXR_wait` body: seconds (at most [`MAX_WAIT`]) and a message.
pub(super) fn parse_wait(body: &[u8]) -> Duration {
    let secs = be_i32(body, 0).unwrap_or(0);
    Duration::from_secs(u64::try_from(secs).unwrap_or(0)).min(MAX_WAIT)
}

/// A `kXR_redirect` body (`port:i32`, then `host[?cgi]` or a whole URL),
/// resolved against the URL being opened: the path stays, the redirect's
/// CGI (capabilities, tokens) replaces the query.
pub(super) fn parse_redirect(body: &[u8], current: &Url) -> io::Result<Url> {
    let port = be_i32(body, 0).ok_or_else(|| invalid("short kXR_redirect response"))?;
    let target = text(body.get(4..).unwrap_or_default());
    if target.is_empty() {
        return Err(invalid("kXR_redirect names no host"));
    }
    let (place, cgi) = match target.split_once('?') {
        // A second `?` (an extra token) joins the query.
        Some((p, q)) => (p, Some(q.replace('?', "&"))),
        None => (target.as_str(), None),
    };
    let cgi = cgi.filter(|q| !q.is_empty());
    if place.contains("://") {
        let mut url = Url::parse(place)?;
        if url.path == "/" {
            url.path.clone_from(&current.path);
        }
        url.user.clone_from(&current.user);
        url.query = cgi.or(url.query);
        // A redirect does not take a connection out of TLS.
        url.tls |= current.tls;
        return Ok(url);
    }
    let (host, port_in_host) = split_host_port(place)?;
    let port = match (u16::try_from(port), port_in_host) {
        (Ok(p), _) if p > 0 => p,
        (_, Some(p)) => p,
        _ => DEFAULT_PORT,
    };
    Ok(Url {
        host,
        port,
        user: current.user.clone(),
        path: current.path.clone(),
        query: cgi.or_else(|| current.query.clone()),
        tls: current.tls,
    })
}

/// What `kXR_stat` (or `kXR_open` with `kXR_retstat`) says of a file.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Stat {
    pub(super) size: u64,
    pub(super) flags: u32,
    pub(super) mtime: i64,
}

/// Stat text: `id size flags modtime` (newer servers add fields).
pub(super) fn parse_stat(body: &[u8]) -> io::Result<Stat> {
    let t = text(body);
    let mut fields = t.split_ascii_whitespace();
    let bad = || invalid(format!("malformed stat response {t:?}"));
    let _id = fields.next().ok_or_else(bad)?;
    let size = fields.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let flags = fields.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let mtime = fields.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    Ok(Stat { size, flags, mtime })
}

impl Stat {
    /// Fails for a directory or anything that is not a plain file.
    pub(super) fn check_file(self) -> io::Result<Self> {
        // kXR_isDir = 2, kXR_other = 4.
        if self.flags & 2 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path is a directory",
            ));
        }
        if self.flags & 4 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path is not a regular file",
            ));
        }
        Ok(self)
    }
}

/// A `kXR_open` answer: the handle, and the stat when the server sent it
/// (`fhandle[4] cpsize:i32 cptype[4] stat...`).
pub(super) fn parse_open(body: &[u8]) -> io::Result<(FileHandle, Option<Stat>)> {
    let fh: FileHandle = body
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| invalid("short kXR_open response"))?;
    let stat = match body.get(12..) {
        Some(s) if !text(s).is_empty() => Some(parse_stat(s)?),
        _ => None,
    };
    Ok((fh, stat))
}

/// Splits a `kXR_readv` answer into the elements asked, in order: each is
/// a 16-byte header (`fhandle rlen offset`) and its bytes. The headers
/// must match the request.
pub(super) fn split_readv(
    body: &Bytes,
    fh: FileHandle,
    elements: &[(u64, u32)],
) -> io::Result<Vec<Bytes>> {
    let mut out = Vec::with_capacity(elements.len());
    let mut pos = 0usize;
    for &(offset, len) in elements {
        let head = body.get(pos..pos + 16).ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "truncated kXR_readv response")
        })?;
        let got_len = be_i32(head, 4).unwrap_or(-1);
        let got_offset = head
            .get(8..16)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_be_bytes);
        if head[..4] != fh || got_offset != Some(offset) {
            return Err(invalid(format!(
                "kXR_readv element {got_offset:?} does not match the requested offset {offset}"
            )));
        }
        if u32::try_from(got_len).ok() != Some(len) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("kXR_readv gave {got_len} bytes at {offset}, {len} were asked"),
            ));
        }
        let start = pos + 16;
        let end = start + usize::try_from(len).map_err(|_| invalid("element too large"))?;
        if end > body.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated kXR_readv response",
            ));
        }
        out.push(body.slice(start..end));
        pos = end;
    }
    if pos != body.len() {
        return Err(invalid("kXR_readv response has trailing bytes"));
    }
    Ok(out)
}

/// What a response to a data request means for the caller.
#[derive(Debug)]
pub(super) enum Outcome {
    /// `kXR_ok`: the body.
    Done(Vec<u8>),
    /// `kXR_wait`: send the request again after this long.
    Wait(Duration),
    /// `kXR_redirect`: go there and start again.
    Redirect(Url),
    /// The request failed: worth another attempt.
    Retry(io::Error),
    /// The file is no longer open on this connection: worth another
    /// attempt on a new one.
    NotOpen(io::Error),
    Fatal(io::Error),
}

/// Classifies a final response.
pub(super) fn classify(status: u16, body: Vec<u8>, current: &Url) -> Outcome {
    match status {
        OK => Outcome::Done(body),
        WAIT => Outcome::Wait(parse_wait(&body)),
        REDIRECT => match parse_redirect(&body, current) {
            Ok(url) => Outcome::Redirect(url),
            Err(e) => Outcome::Fatal(e),
        },
        ERROR => {
            let e = parse_error(&body);
            if e.code == 3004 {
                // kXR_FileNotOpen: the server restarted.
                Outcome::NotOpen(e.into_io())
            } else if e.transient() {
                Outcome::Retry(e.into_io())
            } else {
                Outcome::Fatal(e.into_io())
            }
        }
        AUTHMORE => Outcome::Fatal(unsupported(
            "the server asks for more authentication than the unix protocol gives",
        )),
        other => Outcome::Fatal(invalid(format!(
            "unexpected XRootD response status {other}"
        ))),
    }
}

/// A `root://` URL: `root://[user@]host[:port]//path[?query]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Url {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) user: Option<String>,
    /// Absolute: `root://host//eos/f.root` is `/eos/f.root`.
    pub(super) path: String,
    pub(super) query: Option<String>,
    /// `roots://`: TLS, or nothing.
    pub(super) tls: bool,
}

/// `host`, `host:port`, `[v6]` or `[v6]:port`.
fn split_host_port(s: &str) -> io::Result<(String, Option<u16>)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, format!("bad host {s:?}"));
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']').ok_or_else(bad)?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p),
            None if after.is_empty() => None,
            None => return Err(bad()),
        };
        if h.is_empty()
            || !h
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return Err(bad());
        }
        (h.to_owned(), port)
    } else {
        let (h, port) = match s.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (s, None),
        };
        let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
        if h.is_empty() || h.len() > 255 || !h.chars().all(ok) {
            return Err(bad());
        }
        (h.to_owned(), port)
    };
    let port = match port {
        Some(p) => Some(p.parse::<u16>().ok().filter(|&p| p > 0).ok_or_else(bad)?),
        None => None,
    };
    Ok((host, port))
}

impl Url {
    /// Parses a `root://` or `xroot://` URL. `roots://` (TLS) is
    /// `Unsupported`.
    pub(super) fn parse(s: &str) -> io::Result<Self> {
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, format!("{why}: {s:?}"));
        let (scheme, rest) = s.split_once("://").ok_or_else(|| bad("not a URL"))?;
        let tls = match scheme.to_ascii_lowercase().as_str() {
            "root" | "xroot" => false,
            "roots" | "xroots" if cfg!(feature = "xrootd-tls") => true,
            "roots" | "xroots" => {
                return Err(unsupported(
                    "roots:// (XRootD over TLS) needs rhizoid-io's `xrootd-tls` feature",
                ));
            }
            _ => return Err(bad("not a root:// URL")),
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        let (user, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, authority),
        };
        let user = match user {
            Some(u) => {
                // `user:password` is not a thing in XRootD.
                let u = u.split(':').next().unwrap_or_default();
                if u.is_empty()
                    || !u
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                {
                    return Err(bad("bad user name"));
                }
                Some(u.to_owned())
            }
            None => None,
        };
        let (host, port) = split_host_port(hostport)?;
        if path.len() > MAX_PATH {
            return Err(bad("path too long"));
        }
        let (path, query) = match path.split_once('?') {
            Some((p, q)) => (p, Some(q.to_owned()).filter(|q| !q.is_empty())),
            None => (path, None),
        };
        if path.bytes().any(|b| b == 0 || b.is_ascii_control()) {
            return Err(bad("control characters in the path"));
        }
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        Ok(Self {
            host,
            port: port.unwrap_or(DEFAULT_PORT),
            user,
            path,
            query,
            tls,
        })
    }

    /// The path sent with `kXR_open`: path and query.
    pub(super) fn open_path(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }

    /// `host:port`, as `connect` takes it.
    pub(super) fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The URL without its query (which may hold tokens), for messages.
    pub(super) fn display(&self) -> String {
        let scheme = if self.tls { "roots" } else { "root" };
        format!("{scheme}://{}/{}", self.endpoint(), self.path)
    }
}

/// Fuzz entry: every parser of server bytes, on arbitrary input.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_parsers(data: &[u8]) {
    let current = Url {
        host: "h".into(),
        port: DEFAULT_PORT,
        user: None,
        path: "/f".into(),
        query: Some("a=b".into()),
        tls: false,
    };
    if let Some(h) = data.first_chunk::<8>() {
        let _ = parse_header(*h);
    }
    if let Some(h) = data.first_chunk::<16>() {
        let _ = parse_asynresp(h);
    }
    let _ = check_protocol(data);
    let _ = login_protocols(data);
    let _ = parse_error(data);
    let _ = parse_wait(data);
    let _ = parse_redirect(data, &current);
    let _ = parse_stat(data);
    let _ = parse_open(data);
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = Url::parse(s);
    }
    let body = Bytes::copy_from_slice(data);
    let elements: Vec<(u64, u32)> = data
        .as_chunks::<12>()
        .0
        .iter()
        .take(8)
        .map(|c| {
            let mut o = [0u8; 8];
            o.copy_from_slice(&c[..8]);
            let mut l = [0u8; 4];
            l.copy_from_slice(&c[8..]);
            (u64::from_be_bytes(o), u32::from_be_bytes(l) % (1 << 16))
        })
        .collect();
    let _ = split_readv(&body, [0, 0, 0, 1], &elements);
    for status in [OK, WAIT, REDIRECT, ERROR, AUTHMORE, 1] {
        let _ = classify(status, data.to_vec(), &current);
    }
    #[cfg(feature = "xrootd-gsi")]
    super::xrootd_gsi::fuzz_parsers(data);
    super::xrootd_sign::fuzz_parsers(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn urls_parse() {
        let u = url("root://eospublic.cern.ch//eos/opendata/f.root");
        assert_eq!(
            (u.host.as_str(), u.port, u.path.as_str()),
            ("eospublic.cern.ch", 1094, "/eos/opendata/f.root")
        );
        let u = url("xroot://me@h.org:2000/data/f.root?authz=x&y=1");
        assert_eq!(u.user.as_deref(), Some("me"));
        assert_eq!((u.port, u.path.as_str()), (2000, "/data/f.root"));
        assert_eq!(u.open_path(), "/data/f.root?authz=x&y=1");
        assert_eq!(u.display(), "root://h.org:2000//data/f.root");
        let u = url("root://[::1]:1095//f");
        assert_eq!(
            (u.host.as_str(), u.endpoint()),
            ("::1", "[::1]:1095".into())
        );
        // TLS, with the feature for it; refused without.
        if cfg!(feature = "xrootd-tls") {
            let u = Url::parse("roots://h//f").expect("tls");
            assert!(u.tls && u.display() == "roots://h:1094//f");
            assert!(!Url::parse("root://h//f").expect("plain").tls);
        } else {
            assert_eq!(
                Url::parse("roots://h//f").expect_err("tls").kind(),
                io::ErrorKind::Unsupported
            );
        }
        for bad in [
            "http://h/f",
            "root://",
            "root://h:0//f",
            "root://h:99999//f",
            "root://bad host//f",
            "root://[zz]//f",
            "root://h//f\n",
            "root://@h//f",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    /// What the `kXR_protocol` answer says of TLS: now, required for
    /// what follows, or not at all.
    #[test]
    fn protocol_answers_say_when_tls_starts() {
        let answer = |flags: u32| {
            let mut body = 0x520u32.to_be_bytes().to_vec();
            body.extend_from_slice(&flags.to_be_bytes());
            check_protocol(&body).expect("an answer")
        };
        assert_eq!(answer(0x0000_0001), Tls::No);
        // kXR_haveTLS alone: offered, not asked for.
        assert_eq!(answer(0x8000_0001), Tls::No);
        // kXR_gotoTLS, with or without what it is for.
        assert_eq!(answer(0xC000_0001), Tls::Now);
        assert_eq!(answer(0xC400_0001), Tls::Now);
        // kXR_tlsLogin, kXR_tlsSess, kXR_tlsData, kXR_tlsGPF.
        for bit in [0x0400_0000, 0x0800_0000, 0x0100_0000, 0x0200_0000] {
            assert_eq!(answer(0x8000_0001 | bit), Tls::Required, "{bit:#x}");
        }
        // kXR_tlsTPC is of no concern to a client that reads.
        assert_eq!(answer(0x9000_0001), Tls::No);
        assert!(check_protocol(&[0; 7]).is_err());
    }

    /// A redirect does not take a connection out of TLS.
    #[test]
    fn redirects_keep_tls() {
        let current = Url {
            host: "manager".into(),
            port: DEFAULT_PORT,
            user: None,
            path: "/f".into(),
            query: None,
            tls: true,
        };
        let mut body = 1095i32.to_be_bytes().to_vec();
        body.extend_from_slice(b"node");
        let to = parse_redirect(&body, &current).expect("redirect");
        assert!(to.tls && to.host == "node" && to.port == 1095);
        assert!(to.display().starts_with("roots://"));
        let mut body = 0i32.to_be_bytes().to_vec();
        body.extend_from_slice(b"root://other:2000//g");
        let to = parse_redirect(&body, &current).expect("redirect");
        assert!(to.tls && to.host == "other");
    }

    #[test]
    #[expect(clippy::many_single_char_names, reason = "one letter per request")]
    fn requests_have_the_wire_layout() {
        let hs = handshake_and_protocol([0, 1], 0);
        assert_eq!(hs.len(), 44);
        assert_eq!(&hs[12..20], &[0, 0, 0, 4, 0, 0, 0x07, 0xDC]);
        assert_eq!(&hs[20..24], &[0, 1, 0x0B, 0xBE]); // sid, kXR_protocol
        let r = read([0, 2], [1, 2, 3, 4], 0x1_0000_0000, 77);
        assert_eq!(r.len(), 24);
        assert_eq!(&r[2..4], &3013u16.to_be_bytes());
        assert_eq!(&r[4..8], &[1, 2, 3, 4]);
        assert_eq!(&r[8..16], &0x1_0000_0000u64.to_be_bytes());
        assert_eq!(&r[16..20], &77u32.to_be_bytes());
        let v = readv([0, 3], [9, 9, 9, 9], &[(5, 6), (100, 7)]);
        assert_eq!(v.len(), 24 + 32);
        assert_eq!(&v[20..24], &32u32.to_be_bytes());
        assert_eq!(&v[24..28], &[9, 9, 9, 9]);
        assert_eq!(&v[28..32], &6u32.to_be_bytes());
        assert_eq!(&v[32..40], &5u64.to_be_bytes());
        // Whether TLS can be done and is wanted, then what comes next.
        let hs = handshake_and_protocol([0, 1], ABLE_TLS | WANT_TLS);
        assert_eq!(&hs[28..30], &[0x06, 3]);
        assert_eq!(handshake_and_protocol([0, 1], 0)[28], 0);
        // A token: `ztn`, version 0, `T`; its length with the NUL; itself.
        let z = auth_ztn([0, 6], "tok.en").expect("ztn");
        assert_eq!(&z[16..20], b"ztn\0");
        assert_eq!(&z[20..24], &17u32.to_be_bytes());
        assert_eq!(&z[24..], b"ztn\0\0T\0\0\0\x07tok.en\0");
        assert!(auth_ztn([0, 6], &"x".repeat(70_000)).is_err());
        let a = auth_unix([0, 4], "me");
        assert_eq!(&a[16..20], b"unix");
        assert_eq!(&a[24..], b"unix\0me\0");
        let l = login([0, 5], 7, "averylongname");
        assert_eq!(&l[8..16], b"averylon");
        let o = open([0, 6], "/f?x=1");
        assert_eq!(&o[6..8], &0x0410u16.to_be_bytes());
        assert_eq!(&o[24..], b"/f?x=1");
    }

    /// An open for update: no mode, `kXR_open_updt | kXR_retstat`, neither
    /// `kXR_delete` nor `kXR_new`; a truncate: the handle, then the size.
    #[test]
    fn update_requests_have_the_wire_layout() {
        let o = open_update([0, 6], "/f");
        assert_eq!(&o[2..4], &OPEN.to_be_bytes());
        assert_eq!(&o[4..8], &[0, 0, 0x04, 0x20]);
        assert_eq!(&o[24..], b"/f");
        let t = truncate([0, 7], [5, 6, 7, 8], 0x1_0000_0001);
        assert_eq!(t.len(), 24);
        assert_eq!(&t[2..4], &3028u16.to_be_bytes());
        assert_eq!(&t[4..8], &[5, 6, 7, 8]);
        assert_eq!(&t[8..16], &0x1_0000_0001u64.to_be_bytes());
        assert_eq!(&t[16..24], &[0; 8]);
    }

    #[test]
    fn close_has_the_wire_layout() {
        let c = close([0, 7], [5, 6, 7, 8]);
        assert_eq!(c.len(), 24);
        assert_eq!(&c[..2], &[0, 7]);
        assert_eq!(&c[2..4], &CLOSE.to_be_bytes());
        assert_eq!(&c[4..8], &[5, 6, 7, 8]);
        assert_eq!(&c[8..24], &[0; 16]);
    }

    /// The handshake answer: stream 0, status OK, 8 bytes.
    #[test]
    fn handshakes_are_checked() {
        let header = |sid, status, len| Header { sid, status, len };
        assert!(check_handshake(header([0, 0], OK, 8), &[0; 8]).is_ok());
        for (h, body) in [
            (header([0, 1], OK, 8), &[0; 8][..]),
            (header([0, 0], 4000, 8), &[0; 8][..]),
            (header([0, 0], OK, 7), &[0; 7][..]),
        ] {
            assert!(check_handshake(h, body).is_err(), "{h:?}");
        }
    }

    /// Server errors map to the kinds callers act on.
    #[test]
    fn server_errors_have_kinds() {
        let kind = |code: i32| {
            let mut body = code.to_be_bytes().to_vec();
            body.extend_from_slice(b"why\0");
            parse_error(&body).into_io().kind()
        };
        for (code, expected) in [
            (3011, io::ErrorKind::NotFound),
            (3029, io::ErrorKind::NotFound),
            (3010, io::ErrorKind::PermissionDenied),
            (3030, io::ErrorKind::PermissionDenied),
            (3022, io::ErrorKind::PermissionDenied),
            (3013, io::ErrorKind::Unsupported),
            (3028, io::ErrorKind::Unsupported),
            (3001, io::ErrorKind::InvalidInput),
            (3016, io::ErrorKind::InvalidInput),
            (3007, io::ErrorKind::Other),
        ] {
            assert_eq!(kind(code), expected, "{code}");
        }
    }

    /// Hosts: `[v6]` with nothing or a port after it; names of up to 255
    /// characters. Paths of up to `MAX_PATH` bytes.
    #[test]
    fn hosts_and_paths_are_bounded() {
        assert_eq!(
            split_host_port("[::1]").expect("v6"),
            ("::1".to_owned(), None)
        );
        assert!(split_host_port("[::1]x").is_err());
        let name = "h".repeat(255);
        assert_eq!(split_host_port(&name).expect("255").0, name);
        assert!(split_host_port(&"h".repeat(256)).is_err());
        let path = |n: usize| format!("root://h/{}", "a".repeat(n));
        assert!(Url::parse(&path(MAX_PATH)).is_ok());
        assert!(Url::parse(&path(MAX_PATH + 1)).is_err());
    }

    #[test]
    fn redirects_resolve_against_the_current_url() {
        let cur = url("root://mgm.org//eos/f.root?orig=1");
        let mut body = 1095i32.to_be_bytes().to_vec();
        body.extend_from_slice(b"fst.org?cap.sym=abc&cap.msg=def\0");
        let r = parse_redirect(&body, &cur).expect("redirect");
        assert_eq!((r.host.as_str(), r.port), ("fst.org", 1095));
        assert_eq!(r.open_path(), "/eos/f.root?cap.sym=abc&cap.msg=def");
        // No CGI: the original query stays; port 0 is the default.
        let mut body = 0i32.to_be_bytes().to_vec();
        body.extend_from_slice(b"other.org");
        let r = parse_redirect(&body, &cur).expect("redirect");
        assert_eq!((r.port, r.open_path()), (1094, "/eos/f.root?orig=1".into()));
        // A whole URL, with a negative port (flags).
        let mut body = (-1i32).to_be_bytes().to_vec();
        body.extend_from_slice(b"root://x.org:2000//new/path?t=1");
        let r = parse_redirect(&body, &cur).expect("redirect");
        assert_eq!((r.port, r.open_path()), (2000, "/new/path?t=1".into()));
        // Port 0, the port with the host.
        let mut body = 0i32.to_be_bytes().to_vec();
        body.extend_from_slice(b"other.org:2001");
        let r = parse_redirect(&body, &cur).expect("redirect");
        assert_eq!((r.host.as_str(), r.port), ("other.org", 2001));
        assert!(parse_redirect(&[0, 0, 4], &cur).is_err());
        assert!(parse_redirect(&[0, 0, 0, 1], &cur).is_err());
        assert!(parse_redirect(b"\0\0\0\x01bad host", &cur).is_err());
    }

    #[test]
    fn open_stat_and_login_parse() {
        let mut body = vec![1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        body.extend_from_slice(b"1234 5678 16 1700000000\0");
        let (fh, stat) = parse_open(&body).expect("open");
        assert_eq!(fh, [1, 2, 3, 4]);
        assert_eq!(
            stat,
            Some(Stat {
                size: 5678,
                flags: 16,
                mtime: 1_700_000_000
            })
        );
        assert_eq!(parse_open(&[1, 2, 3, 4]).expect("bare").1, None);
        // The compression fields, then an empty stat: none sent.
        let mut empty = [0u8; 13];
        empty[..4].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(parse_open(&empty[..12]).expect("no stat").1, None);
        assert_eq!(parse_open(&empty).expect("empty stat").1, None);
        assert!(parse_open(&[1, 2]).is_err());
        assert!(parse_stat(b"1 x 0 0").is_err());
        assert!(
            Stat {
                size: 0,
                flags: 2,
                mtime: 0
            }
            .check_file()
            .is_err()
        );
        let mut login = vec![0u8; 16];
        assert_eq!(login_protocols(&login).expect("none"), []);
        login.extend_from_slice(b"&P=gsi,v:10000,c:ssl&P=unix\0");
        assert_eq!(
            login_protocols(&login).expect("sec"),
            [
                ("gsi".to_owned(), "v:10000,c:ssl".to_owned()),
                ("unix".to_owned(), String::new())
            ]
        );
        assert!(login_protocols(&[0; 3]).is_err());
    }

    #[test]
    fn readv_answers_are_checked() {
        let fh = [0, 0, 0, 7];
        let mut body = Vec::new();
        for (off, data) in [(10u64, &b"abc"[..]), (50, &b"de"[..])] {
            body.extend_from_slice(&fh);
            body.extend_from_slice(&u32::try_from(data.len()).expect("len").to_be_bytes());
            body.extend_from_slice(&off.to_be_bytes());
            body.extend_from_slice(data);
        }
        let body = Bytes::from(body);
        let parts = split_readv(&body, fh, &[(10, 3), (50, 2)]).expect("readv");
        assert_eq!(parts, [&b"abc"[..], &b"de"[..]]);
        assert!(split_readv(&body, fh, &[(10, 3), (51, 2)]).is_err());
        assert!(split_readv(&body, fh, &[(10, 3)]).is_err()); // trailing
        assert!(split_readv(&body, fh, &[(10, 3), (50, 2), (60, 1)]).is_err());
        assert!(split_readv(&body.slice(..20), fh, &[(10, 3), (50, 2)]).is_err());
        assert!(split_readv(&body, [1, 0, 0, 7], &[(10, 3), (50, 2)]).is_err());
    }

    #[test]
    fn errors_and_waits_classify() {
        let cur = url("root://h//f");
        let err = |code: i32| {
            let mut b = code.to_be_bytes().to_vec();
            b.extend_from_slice(b"msg\0");
            classify(ERROR, b, &cur)
        };
        assert!(matches!(err(3024), Outcome::Retry(_)));
        assert!(matches!(err(3004), Outcome::NotOpen(_)));
        // What a real xrootd answers when asked to open a directory.
        assert!(matches!(err(3016), Outcome::Fatal(e) if e.kind() == io::ErrorKind::InvalidInput));
        match err(3011) {
            Outcome::Fatal(e) => assert_eq!(e.kind(), io::ErrorKind::NotFound),
            other => unreachable!("{other:?}"),
        }
        match classify(WAIT, 1000i32.to_be_bytes().to_vec(), &cur) {
            Outcome::Wait(d) => assert_eq!(d, MAX_WAIT),
            other => unreachable!("{other:?}"),
        }
        assert!(matches!(classify(WAIT, vec![], &cur), Outcome::Wait(d) if d.is_zero()));
        assert!(matches!(classify(4999, vec![], &cur), Outcome::Fatal(_)));
        assert!(matches!(classify(OK, vec![1], &cur), Outcome::Done(b) if b == [1]));
    }

    #[test]
    fn headers_reject_negative_lengths() {
        assert!(parse_header([0, 1, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        let h = parse_header([0, 1, 0x0F, 0xA0, 0, 0, 1, 0]).expect("header");
        assert_eq!((h.sid, h.status, h.len), ([0, 1], OKSOFAR, 256));
        let mut attn = [0u8; 16];
        attn[..4].copy_from_slice(&5008i32.to_be_bytes());
        attn[8..].copy_from_slice(&[0, 9, 0, 0, 0, 0, 0, 3]);
        assert_eq!(
            parse_asynresp(&attn).expect("ok"),
            Some(Header {
                sid: [0, 9],
                status: OK,
                len: 3
            })
        );
        attn[3] = 2;
        assert_eq!(parse_asynresp(&attn).expect("ok"), None);
    }
}
