//! TLS for XRootD (`roots://`, feature `xrootd-tls`): the handshake after
//! `kXR_protocol`, and one TLS session shared by the thread that reads
//! responses and the callers that write requests.
//!
//! A TLS session is one state machine for both directions, where the plain
//! client gives each direction a clone of the socket. So the session is
//! behind a lock: the reader blocks on the socket *without* it, then takes
//! it to decrypt what arrived; a writer takes it to encrypt and send. What
//! the session must send in answer to what it read (a key update) goes out
//! under the same lock, so that records never interleave.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use std::path::Path;

use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore};

/// How TLS is set up for XRootD: the certificates trusted, the protocol
/// versions, a client certificate. A wrapper so that options compare (two
/// are equal when they are the same configuration).
#[derive(Clone)]
pub struct TlsConfig(Arc<ClientConfig>);

impl TlsConfig {
    /// A configuration of yours: grid sites are often signed by
    /// authorities (IGTF) the operating system does not know. Its
    /// cryptography is the provider you build it with, as rustls is built
    /// here without one of its own: rhizoid's is
    /// `rustls_graviola::default_provider()`, which stops the program on a
    /// processor graviola does not run on (`graviola::util::is_cpu_supported`
    /// says).
    pub fn new(config: ClientConfig) -> Self {
        Self(Arc::new(config))
    }

    /// The operating system's certificate verifier and trusted roots.
    ///
    /// # Errors
    ///
    /// If the platform's verifier cannot be set up; `Unsupported` on a
    /// processor rhizoid's TLS (graviola) does not run on.
    pub fn platform() -> io::Result<Self> {
        use rustls_platform_verifier::BuilderVerifierExt as _;
        let provider = super::tls::provider()?;
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_platform_verifier()
            .map_err(io::Error::other)?
            .with_no_client_auth();
        Ok(Self::new(config))
    }

    /// Trusts the authorities in `pem`, one or more certificates in PEM,
    /// and no other: those of the operating system are left out.
    ///
    /// # Errors
    ///
    /// `InvalidData` if `pem` holds no certificate, or one that cannot be
    /// read; `Unsupported` on a processor rhizoid's TLS (graviola) does not
    /// run on.
    pub fn from_pem(pem: &[u8]) -> io::Result<Self> {
        let mut roots = RootCertStore::empty();
        let added = add_pem(&mut roots, pem)?;
        if added == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "no certificate in the PEM given",
            ));
        }
        Self::trusting(roots)
    }

    /// As [`from_pem`](Self::from_pem), from a file: a bundle of
    /// authorities, such as `X509_CERT_FILE` names (which
    /// [`XrootdOptions::from_env`](super::XrootdOptions::from_env) reads).
    ///
    /// # Errors
    ///
    /// Those of reading the file, and of [`from_pem`](Self::from_pem).
    pub fn from_pem_file(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_pem(&std::fs::read(path)?)
    }

    /// Trusts the grid's authorities in `dir`, as grid sites install them
    /// (`/etc/grid-security/certificates`): the certificates of the files
    /// named `*.pem` and `*.0` to `*.9`, and the revocation lists of the
    /// files `*.r0` to `*.r9` (PEM or DER), which are checked for each
    /// certificate of the server's chain and must be up to date. What
    /// [`XrootdOptions::x509_cert_dir`](super::XrootdOptions::x509_cert_dir)
    /// sets up when no [`tls`](super::XrootdOptions::tls) is given.
    pub(super) fn from_grid_dir(dir: &Path) -> io::Result<Self> {
        let mut roots = RootCertStore::empty();
        let mut crls = Vec::new();
        let mut added = 0;
        let listing = std::fs::read_dir(dir).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "the directory of trusted authorities {}: {e}",
                    dir.display()
                ),
            )
        })?;
        for entry in listing {
            let path = entry?.path();
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default();
            let digit = |s: &str| s.len() == 1 && s.bytes().all(|b| b.is_ascii_digit());
            if let Some(n) = extension.strip_prefix('r')
                && digit(n)
            {
                let bytes = std::fs::read(&path).map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("the revocation list {}: {e}", path.display()),
                    )
                })?;
                if bytes.starts_with(b"-----") {
                    for crl in CertificateRevocationListDer::pem_slice_iter(&bytes) {
                        crls.push(crl.map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "the revocation list {} is not PEM that can be read: update \
                                     it (fetch-crl), or remove it",
                                    path.display()
                                ),
                            )
                        })?);
                    }
                } else {
                    crls.push(CertificateRevocationListDer::from(bytes));
                }
                continue;
            }
            if !(digit(extension) || extension == "pem") {
                continue;
            }
            // A link to nothing, a key, a signing policy: not what the
            // directory is trusted for.
            if let Ok(pem) = std::fs::read(&path) {
                added += add_pem(&mut roots, &pem).unwrap_or(0);
            }
        }
        if added == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "no certificate in the directory of trusted authorities {}: install the \
                     grid's (IGTF) there, or name another with XrootdOptions::x509_cert_dir",
                    dir.display()
                ),
            ));
        }
        let provider = super::tls::provider()?;
        let mut verifier =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider));
        if !crls.is_empty() {
            verifier = verifier
                .with_crls(crls)
                .allow_unknown_revocation_status()
                .enforce_revocation_expiration();
        }
        let verifier = verifier.build().map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "the authorities of {} cannot be used for TLS: {e} (a revocation list of \
                     version 1, without extensions, is not read for TLS): update them \
                     (fetch-crl), or give TLS its own with XrootdOptions::tls",
                    dir.display()
                ),
            )
        })?;
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_webpki_verifier(verifier)
            .with_no_client_auth();
        Ok(Self::new(config))
    }

    /// A configuration that trusts `roots`.
    fn trusting(roots: RootCertStore) -> io::Result<Self> {
        let provider = super::tls::provider()?;
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self::new(config))
    }
}

/// Adds the certificates of `pem` to `roots`: how many there were.
fn add_pem(roots: &mut RootCertStore, pem: &[u8]) -> io::Result<usize> {
    let bad = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
    let mut added = 0;
    for certificate in CertificateDer::pem_slice_iter(pem) {
        let certificate = certificate.map_err(|e| bad(format!("a certificate in PEM: {e}")))?;
        roots
            .add(certificate)
            .map_err(|e| bad(format!("a certificate that cannot be trusted: {e}")))?;
        added += 1;
    }
    Ok(added)
}

impl core::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TlsConfig").finish_non_exhaustive()
    }
}

impl PartialEq for TlsConfig {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for TlsConfig {}

// A configuration is not changed once made; what rustls keeps in it that
// changes (the session cache) is behind its own lock. So options that hold
// one stay safe to unwind through, as `ReadOptions` are.
impl std::panic::UnwindSafe for TlsConfig {}
impl std::panic::RefUnwindSafe for TlsConfig {}

fn tls_error(e: &rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {e}"))
}

/// The session and the socket it sends on.
pub(super) struct Shared {
    session: Mutex<ClientConnection>,
    socket: TcpStream,
}

impl core::fmt::Debug for Shared {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("xrootd_tls::Shared").finish_non_exhaustive()
    }
}

impl Shared {
    fn session(&self) -> MutexGuard<'_, ClientConnection> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends what the session has to send.
    fn flush(&self, session: &mut ClientConnection) -> io::Result<()> {
        while session.wants_write() {
            session.write_tls(&mut &self.socket)?;
        }
        Ok(())
    }

    /// Encrypts and sends `bytes`.
    pub(super) fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        let mut session = self.session();
        // The session holds only so much plaintext at once: a write of
        // megabytes goes in as many turns as it takes, each sent before
        // the next is taken.
        let mut rest = bytes;
        while !rest.is_empty() {
            let taken = session.writer().write(rest)?;
            self.flush(&mut session)?;
            if taken == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "the TLS session takes no more data",
                ));
            }
            rest = rest.get(taken..).unwrap_or_default();
        }
        Ok(())
    }

    /// Says the session is over, as TLS asks, and closes the socket.
    pub(super) fn shutdown(&self) {
        let mut session = self.session();
        session.send_close_notify();
        let _ = self.flush(&mut session);
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// The reading side: plaintext, decrypted as the socket gives records.
pub(super) struct Reader {
    shared: Arc<Shared>,
    socket: TcpStream,
    /// Records as they come off the socket.
    raw: Vec<u8>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.shared.session().reader().read(buf) {
                // No plaintext yet: more records are needed.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                other => return other,
            }
            // Blocked on the socket without the lock: writers go on.
            let n = self.socket.read(&mut self.raw)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let mut session = self.shared.session();
            let mut arrived = self.raw.get(..n).unwrap_or_default();
            while !arrived.is_empty() {
                if session.read_tls(&mut arrived)? == 0 {
                    return Err(io::Error::other("the TLS session takes no more records"));
                }
                session.process_new_packets().map_err(|e| tls_error(&e))?;
            }
            self.shared.flush(&mut session)?;
        }
    }
}

/// Makes `stream` a TLS connection to `host`, after the server asked for
/// it in its `kXR_protocol` answer: the two sides of the session.
pub(super) fn start(
    mut stream: TcpStream,
    host: &str,
    config: &TlsConfig,
) -> io::Result<(Arc<Shared>, Reader)> {
    let name = ServerName::try_from(host.to_owned()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{host:?} is not a name TLS can check"),
        )
    })?;
    let mut session =
        ClientConnection::new(Arc::clone(&config.0), name).map_err(|e| tls_error(&e))?;
    // With the timeouts the connection has: the reader thread lifts them.
    while session.is_handshaking() {
        session
            .complete_io(&mut stream)
            .map_err(|e| io::Error::new(e.kind(), format!("TLS handshake with {host}: {e}")))?;
    }
    let socket = stream.try_clone()?;
    let shared = Arc::new(Shared {
        session: Mutex::new(session),
        socket: stream,
    });
    Ok((
        Arc::clone(&shared),
        Reader {
            shared,
            socket,
            raw: vec![0; 16 * 1024],
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only files named `*.pem` or `*.0` to `*.9` are authorities: one
    /// without an extension, or with a letter or two digits, is not.
    #[test]
    fn only_pem_and_hash_files_are_authorities() {
        let dir = std::env::temp_dir().join(format!("rhizoid-grid-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let cert = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/checks/root.pem"),
        )
        .expect("a certificate");
        for name in ["authority", "authority.x", "authority.12"] {
            std::fs::write(dir.join(name), &cert).expect("write");
        }
        let e = TlsConfig::from_grid_dir(&dir).err().expect("none trusted");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(
            e.to_string().starts_with("no certificate in the directory"),
            "{e}"
        );
        std::fs::write(dir.join("authority.7"), &cert).expect("write");
        let trusted = TlsConfig::from_grid_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(trusted.is_ok());
    }
}
