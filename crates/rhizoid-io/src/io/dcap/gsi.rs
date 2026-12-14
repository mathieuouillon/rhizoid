//! GSI on a dcap door's line (`gsidcap://`, feature `dcap-gsi`), as
//! dCache's GSI door and libdcap's `gsiTunnel` speak it.
//!
//! - The door wraps its socket in a `javatunnel.DssSocket` with
//!   `ServerGsiEngineDssContextFactory`: GSI is TLS (dCache's
//!   `SslEngineDssContext`), the client showing its X.509 proxy chain and
//!   the door its host certificate, and every token of it is a line,
//!   `enc <base64>\n` (`Base64TokenReader`, `Base64TokenWriter`); libdcap's
//!   `gssIoTunnel.c` sends and reads the same lines around Globus's
//!   `gss_wrap` and `gss_unwrap`.
//! - The handshake's records go as tokens until TLS is done. Then the
//!   client sends one byte in a record of its own: `0`, no delegation
//!   (dCache's `ClientGsiEngine` and `ServerGsiEngine`, Globus's GSSAPI
//!   without `GSS_C_DELEG_FLAG`, as libdcap asks for it). The door reads
//!   that record first, before the control lines.
//! - Then each control line goes as one token of whole records, which the
//!   door unwraps as one (`UnwrappingInputStream`); the door's tokens may
//!   carry any number of records, or part of one.
//! - The door's certificate is checked as for XRootD's GSI: issued through
//!   the authorities of [`DcapOptions::x509_cert_dir`], valid now, for
//!   the host of the URL (`src/io/x509.rs`). Only its own certificate is
//!   taken from the door; its authorities come from the directory. libdcap
//!   checks the name the peer's address resolves to instead: a door
//!   reached by an alias its certificate does not name is refused here.
//! - dCache refuses a proxy by closing the connection, without a TLS
//!   alert: a line closed or reset after the client showed its
//!   certificate, before the door's first answer, is taken as that
//!   refusal, for good.
//!
//! [`DcapOptions::x509_cert_dir`]: super::DcapOptions::x509_cert_dir

use std::io::{self, BufRead, BufReader, Read, Write as _};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use rsa::pkcs8::EncodePrivateKey as _;
use rustls::client::ResolvesClientCert;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, OtherError,
    ProtocolVersion, SignatureScheme,
};

use super::super::x509::{Authorities, Cert, Proxy, authorities, check_server};
use super::{DcapOptions, Failure, Timed};

/// The longest token line read: a TLS flight of the door, its chain and
/// the names of the authorities it trusts (a few hundred for the grid's),
/// in base64.
const MAX_TOKEN_LINE: u64 = 1 << 20;

/// The byte that asks for no delegation (`NO_DELEGATION_CHAR`).
const NO_DELEGATION: u8 = b'0';

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64, with padding, as Guava's `BaseEncoding.base64()`
/// writes it.
fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                let index = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or(0);
                out.push(char::from(BASE64.get(index).copied().unwrap_or(b'A')));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64, padded or not; `None` for other text.
fn base64_decode(text: &[u8]) -> Option<Vec<u8>> {
    let text = match text {
        [rest @ .., b'=', b'='] | [rest @ .., b'='] => rest,
        all => all,
    };
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for chunk in text.chunks(4) {
        let mut n = 0u32;
        for &c in chunk {
            let v = BASE64.iter().position(|&b| b == c)?;
            n = n << 6 | u32::try_from(v).ok()?;
        }
        // The bits of a short chunk, at the top of 24.
        n <<= 6 * (4 - chunk.len());
        let [_, b0, b1, b2] = n.to_be_bytes();
        out.extend_from_slice([b0, b1, b2].get(..chunk.len() - 1)?);
    }
    Some(out)
}

/// Checks the door's certificate against the grid's authorities, as for
/// XRootD's GSI; the handshake's signatures as TLS does.
#[derive(Debug)]
struct GridVerifier {
    authorities: Authorities,
    host: String,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for GridVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let now = Duration::from_secs(now.as_secs());
        Cert::from_der(end_entity.to_vec())
            .and_then(|cert| check_server(&cert, &self.host, &self.authorities, now))
            .map(|_| ServerCertVerified::assertion())
            .map_err(|e| {
                rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(e))))
            })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// A TLS error as an I/O error: what the verifier found keeps its kind
/// and words; an alert of the door says the door refused.
fn tls_error(e: rustls::Error) -> io::Error {
    match e {
        rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(inner))) => {
            match inner.downcast_ref::<io::Error>() {
                Some(found) => io::Error::new(found.kind(), found.to_string()),
                None => io::Error::new(io::ErrorKind::PermissionDenied, inner.to_string()),
            }
        }
        rustls::Error::AlertReceived(alert) => io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "it ended TLS ({alert:?}): check that the proxy is valid (voms-proxy-info) \
                 and that the door trusts its authority"
            ),
        ),
        other => io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {other}")),
    }
}

/// The door closed its line after the client's certificate, before any
/// answer: dCache's way of refusing a proxy (`DssSocket` closes the socket
/// when the login fails, without an alert).
fn refused_proxy() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "it closed the connection after the TLS handshake, before answering: it refused the \
         login; check that the proxy is valid (voms-proxy-info) and that the door trusts its \
         authority",
    )
}

/// The line was closed or reset, as a read or a write finds it: how a
/// door's refusal reaches the client. macOS may answer a write to a socket
/// it is tearing down after a reset with `EPROTOTYPE`.
fn closed(e: &io::Error) -> bool {
    #[cfg(target_vendor = "apple")]
    if e.raw_os_error() == Some(libc::EPROTOTYPE) {
        return true;
    }
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    )
}

/// The TLS set-up of a login: the proxy's chain and key for the client,
/// the authorities and `host` for the door.
fn config(proxy: &Proxy, authorities: Authorities, host: &str) -> io::Result<ClientConfig> {
    let provider = crate::io::tls::provider()?;
    let verifier = GridVerifier {
        authorities,
        host: host.to_owned(),
        algorithms: provider.signature_verification_algorithms,
    };
    // The proxies and the user's certificate, without the authorities.
    let chain: Vec<CertificateDer<'static>> = proxy
        .chain
        .iter()
        .take_while(|c| !(c.is_ca() || c.self_issued()))
        .map(|c| CertificateDer::from(c.der.clone()))
        .collect();
    let key = proxy
        .key
        .to_pkcs8_der()
        .map_err(|e| io::Error::other(format!("the proxy's key: {e}")))?;
    // rustls owns this copy of the key from here, and does not wipe it.
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.as_bytes().to_vec()));
    let signer = provider.key_provider.load_private_key(key).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the proxy {} cannot sign for TLS ({e}): its key must be RSA of 2048 bits or \
                 more (voms-proxy-init -bits 2048)",
                proxy.path.display()
            ),
        )
    })?;
    // As it is: TLS's own reading of a certificate (webpki) refuses the
    // proxy's critical `ProxyCertInfo`, which the door understands.
    let client = ProxyCertificate(Arc::new(CertifiedKey::new(chain, signer)));
    Ok(with_provider(provider)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_cert_resolver(Arc::new(client)))
}

/// The proxy's chain and key, shown to every door that asks.
#[derive(Debug)]
struct ProxyCertificate(Arc<CertifiedKey>);

impl ResolvesClientCert for ProxyCertificate {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }

    fn has_certs(&self) -> bool {
        true
    }
}

fn with_provider(
    provider: Arc<CryptoProvider>,
) -> io::Result<rustls::ConfigBuilder<ClientConfig, rustls::WantsVerifier>> {
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)
}

/// Reads a token of the door, `enc <base64>` on a line of at most
/// [`MAX_TOKEN_LINE`] bytes; `None` if the door closed the line between two.
fn read_token(lines: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    lines.take(MAX_TOKEN_LINE).read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(
            if u64::try_from(line.len()).unwrap_or(u64::MAX) >= MAX_TOKEN_LINE {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a GSI token line longer than {MAX_TOKEN_LINE} bytes"),
                )
            } else {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the door closed the connection inside a GSI token",
                )
            },
        );
    }
    // The line's end only: `enc ` with nothing after it is an empty
    // token.
    let text = line.strip_suffix(b"\n").unwrap_or(&line);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    let Some(encoded) = text.strip_prefix(b"enc ") else {
        let shown = String::from_utf8_lossy(text.get(..80).unwrap_or(text)).into_owned();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the door sent {shown:?} where a GSI token (`enc <base64>`) was expected: is \
                 it a gsidcap door?"
            ),
        ));
    };
    base64_decode(encoded).map(Some).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the door sent a GSI token that is not base64",
        )
    })
}

/// Fuzz entry: a door's token lines, read until one is refused or the
/// line ends.
#[cfg(feature = "_fuzz")]
pub(super) fn fuzz_tokens(data: &[u8]) {
    let mut lines = data;
    // Every token read takes a line, of one byte or more.
    while let Ok(Some(_)) = read_token(&mut lines) {}
}

/// The GSI tunnel on the door's line: TLS, its records as `enc` lines.
pub(super) struct Tunnel {
    lines: BufReader<Timed>,
    tls: ClientConnection,
    /// The door's latest token, and how much of it TLS has taken.
    token: Vec<u8>,
    taken: usize,
    /// TLS refused what the door sent (its certificate, a record).
    refused: bool,
    /// Tokens sent.
    sent: usize,
    /// The door has sent plaintext.
    heard: bool,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tunnel").finish_non_exhaustive()
    }
}

/// What a login needs, read before the door is called: the TLS set-up
/// with the proxy and authorities, and the door's name.
pub(super) struct Login {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl Login {
    /// Reads the proxy and finds the authorities of `options`, for the
    /// door named `host` in the URL.
    pub(super) fn new(host: &str, options: &DcapOptions) -> io::Result<Self> {
        let Some(proxy) = &options.x509_proxy else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no X.509 proxy was given: name it with DcapOptions::x509_proxy, or start from \
                 DcapOptions::from_env() (make one with voms-proxy-init or grid-proxy-init)",
            ));
        };
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let proxy = Proxy::load(proxy, now, "DcapOptions")?;
        let authorities = authorities(options.x509_cert_dir.as_deref(), "DcapOptions")?;
        let config = config(&proxy, authorities, host)?;
        let name = ServerName::try_from(host.to_owned()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{host:?} is not a name TLS can check"),
            )
        })?;
        Ok(Self {
            config: Arc::new(config),
            name,
        })
    }
}

impl Tunnel {
    /// Logs in on `stream`, the line of the door at `endpoint`: the TLS
    /// handshake, then no delegation.
    pub(super) fn start(
        stream: Timed,
        login: Login,
        endpoint: &str,
        timeout: Duration,
    ) -> Result<Self, Failure> {
        let context = |e: io::Error| {
            io::Error::new(
                e.kind(),
                format!("GSI login to the dcap door {endpoint}: {e}"),
            )
        };
        let tls = ClientConnection::new(login.config, login.name)
            .map_err(|e| Failure::Fatal(context(tls_error(e))))?;
        let mut tunnel = Self {
            lines: BufReader::new(stream),
            tls,
            token: Vec::new(),
            taken: 0,
            refused: false,
            sent: 0,
            heard: false,
        };
        tunnel.set_deadline(Instant::now() + timeout);
        // What TLS refused is for good; a lost line or a timeout, for now.
        let failed = |e: io::Error, tunnel: &Self| {
            if tunnel.refused {
                return Failure::Fatal(context(e));
            }
            // After the client's certificate, the door's refusal.
            if tunnel.shown() && closed(&e) {
                return Failure::Fatal(context(refused_proxy()));
            }
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                return Failure::Retry(context(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("no answer within {timeout:?}"),
                )));
            }
            super::transport(context(e))
        };
        loop {
            if let Err(e) = tunnel.flush() {
                return Err(failed(e, &tunnel));
            }
            if !tunnel.tls.is_handshaking() {
                break;
            }
            let took = tunnel.feed();
            if !took.map_err(|e| failed(e, &tunnel))? {
                // After the client's certificate, the door's refusal.
                if tunnel.shown() {
                    return Err(Failure::Fatal(context(refused_proxy())));
                }
                return Err(Failure::Retry(context(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the door closed the connection during the TLS handshake",
                ))));
            }
        }
        if let Err(e) = tunnel.send(&[NO_DELEGATION]) {
            return Err(failed(e, &tunnel));
        }
        Ok(tunnel)
    }

    /// Whether the client's certificate was sent to the door. In TLS 1.2
    /// the client's second token holds it. In TLS 1.3 only its last token
    /// of the handshake does: one before may hold a second hello, which a
    /// door can ask for, or a `ChangeCipherSpec` alone.
    fn shown(&self) -> bool {
        match self.tls.protocol_version() {
            Some(ProtocolVersion::TLSv1_2) => self.sent > 1,
            _ => !self.tls.is_handshaking(),
        }
    }

    pub(super) fn set_deadline(&mut self, deadline: Instant) {
        self.lines.get_mut().deadline = deadline;
    }

    /// Sends what TLS has to send, as one token, if it has some.
    fn flush(&mut self) -> io::Result<()> {
        let mut records = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut records)?;
        }
        if records.is_empty() {
            return Ok(());
        }
        let line = format!("enc {}\n", base64_encode(&records));
        self.sent += 1;
        self.lines.get_mut().stream.write_all(line.as_bytes())
    }

    /// Encrypts `bytes` and sends them as one token of whole records.
    pub(super) fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.tls.writer().write_all(bytes)?;
        self.flush().map_err(|e| {
            if !self.heard && closed(&e) {
                refused_proxy()
            } else {
                e
            }
        })
    }

    /// Reads the door's next token; `false` if the door closed the line
    /// between two.
    fn next_token(&mut self) -> io::Result<bool> {
        let Some(token) = read_token(&mut self.lines)? else {
            return Ok(false);
        };
        self.token = token;
        self.taken = 0;
        Ok(true)
    }

    /// Gives TLS more of the door's bytes: the rest of the latest token,
    /// or the next one; `false` if the door closed the line.
    fn feed(&mut self) -> io::Result<bool> {
        // Empty tokens hold nothing for TLS, which takes no bytes as the
        // end; the deadline bounds how many are read.
        while self.taken == self.token.len() {
            if !self.next_token()? {
                return Ok(false);
            }
        }
        let mut rest = self.token.get(self.taken..).unwrap_or_default();
        let before = rest.len();
        self.tls.read_tls(&mut rest)?;
        self.taken += before - rest.len();
        if let Err(e) = self.tls.process_new_packets() {
            self.refused = true;
            // The alert that says why goes to the door, as TLS does.
            let _ = self.flush();
            return Err(tls_error(e));
        }
        Ok(true)
    }
}

impl Read for Tunnel {
    /// The door's plaintext; 0 bytes when it closed the line.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.tls.reader().read(buf) {
                // No plaintext yet: more records are needed.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Ok(n) => {
                    self.heard |= n > 0;
                    return Ok(n);
                }
                other => return other,
            }
            match self.feed() {
                Ok(true) => {}
                Ok(false) if self.heard => return Ok(0),
                Err(e) if self.heard || !closed(&e) => return Err(e),
                Ok(false) | Err(_) => return Err(refused_proxy()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_is_the_standard_one() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (&[0xFB, 0xFF, 0xBF][..], "+/+/"),
        ] {
            assert_eq!(base64_encode(bytes), text);
            assert_eq!(base64_decode(text.as_bytes()).as_deref(), Some(bytes));
        }
        assert_eq!(base64_decode(b"Zm8").as_deref(), Some(&b"fo"[..]));
        for bad in [&b"Z"[..], b"Zm9vY", b"Zm 9", b"Zm=v", b"Zg==="] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_closed_line_is_told_from_other_errors() {
        for kind in [
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::UnexpectedEof,
        ] {
            assert!(closed(&kind.into()), "{kind:?}");
        }
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::InvalidInput] {
            assert!(!closed(&kind.into()), "{kind:?}");
        }
        #[cfg(target_vendor = "apple")]
        assert!(closed(&io::Error::from_raw_os_error(libc::EPROTOTYPE)));
    }

    /// The proxy recorded with XRootD 6.2.1 (its certificate, its key, the
    /// user's certificate), with the authority's own certificates after
    /// them: an intermediate one, and the root.
    fn proxy_and_authorities() -> Proxy {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi");
        let path = data.join("xrootd-6.2.1/proxy.pem");
        let bytes = std::fs::read(&path).expect("proxy");
        let mut proxy =
            Proxy::parse(&path, &bytes, Duration::from_secs(1_796_723_204)).expect("proxy");
        for name in ["sub.pem", "root.pem"] {
            let pem = std::fs::read(data.join("checks").join(name)).expect(name);
            let (_, der) = x509_cert::der::pem::decode_vec(&pem).expect("pem");
            proxy.chain.push(Cert::from_der(der).expect("cert"));
        }
        proxy
    }

    fn authorities() -> Authorities {
        Authorities {
            dir: std::env::temp_dir(),
            options: "DcapOptions",
        }
    }

    /// The door is shown the proxy and the user's certificate, not the
    /// authorities that follow them.
    #[test]
    fn the_proxy_is_shown_without_its_authorities() {
        let proxy = proxy_and_authorities();
        let config = config(&proxy, authorities(), "localhost").expect("config");
        let resolver = &config.client_auth_cert_resolver;
        assert!(resolver.has_certs());
        let shown = resolver.resolve(&[], &[]).expect("a certificate");
        let expected: Vec<&[u8]> = proxy.chain.iter().take(2).map(|c| &c.der[..]).collect();
        let shown: Vec<&[u8]> = shown.cert.iter().map(|c| &c[..]).collect();
        assert_eq!(shown, expected);
    }

    /// A tunnel before the handshake, and the door's end of its line.
    fn tunnel() -> (Tunnel, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let stream =
            std::net::TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
        let (door, _) = listener.accept().expect("accept");
        let config = config(&proxy_and_authorities(), authorities(), "localhost").expect("config");
        let name = ServerName::try_from("localhost").expect("name");
        let tunnel = Tunnel {
            lines: BufReader::new(Timed::new(stream, Duration::from_secs(10))),
            tls: ClientConnection::new(Arc::new(config), name).expect("TLS"),
            token: Vec::new(),
            taken: 0,
            refused: false,
            sent: 0,
            heard: false,
        };
        (tunnel, door)
    }

    /// The end of the door's line is told from its tokens. In this order,
    /// each check fails before code that does not tell them apart could
    /// read the ended line for ever: here, and in a handshake.
    #[test]
    fn the_doors_tokens_are_fed_until_its_line_ends() {
        let (mut tunnel, mut door) = tunnel();
        // The first two bytes of a TLS record, which TLS keeps, with an
        // empty token between them.
        door.write_all(b"enc Fg==\nenc \nenc Aw==\n")
            .expect("tokens");
        drop(door);
        tunnel.set_deadline(Instant::now());
        let e = tunnel.next_token().expect_err("too late");
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        tunnel.set_deadline(Instant::now() + Duration::from_secs(10));
        assert!(tunnel.next_token().expect("a token"));
        assert_eq!((&tunnel.token[..], tunnel.taken), (&[22][..], 0));
        for byte in [22, 3] {
            assert!(tunnel.feed().expect("a token"));
            assert_eq!((&tunnel.token[..], tunnel.taken), (&[byte][..], 1));
        }
        assert!(!tunnel.next_token().expect("the end"));
        assert!(!tunnel.feed().expect("the end"));
    }

    /// A line closed before the door answered is the door's refusal; after,
    /// it is lost, as any line can be.
    #[test]
    fn a_line_closed_before_the_door_answers_is_its_refusal() {
        let refused = |heard| {
            let (mut tunnel, _door) = tunnel();
            tunnel.heard = heard;
            let stream = &tunnel.lines.get_ref().stream;
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown");
            tunnel.send(b"x").expect_err("closed")
        };
        let e = refused(false);
        assert_eq!(
            (e.kind(), e.to_string()),
            (io::ErrorKind::PermissionDenied, refused_proxy().to_string())
        );
        let e = refused(true);
        assert!(closed(&e), "{e}");
    }
}
