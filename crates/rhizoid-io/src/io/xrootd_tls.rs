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

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection};

/// How TLS is set up for XRootD: the certificates trusted, the protocol
/// versions, a client certificate. A wrapper so that options compare (two
/// are equal when they are the same configuration).
#[derive(Clone)]
pub struct TlsConfig(Arc<ClientConfig>);

impl TlsConfig {
    /// A configuration of yours: grid sites are often signed by
    /// authorities (IGTF) the operating system does not know.
    pub fn new(config: ClientConfig) -> Self {
        Self(Arc::new(config))
    }

    /// The operating system's certificate verifier and trusted roots.
    ///
    /// # Errors
    ///
    /// If the platform's verifier cannot be set up.
    pub fn platform() -> io::Result<Self> {
        use rustls_platform_verifier::BuilderVerifierExt as _;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_platform_verifier()
            .map_err(io::Error::other)?
            .with_no_client_auth();
        Ok(Self::new(config))
    }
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
        session.writer().write_all(bytes)?;
        self.flush(&mut session)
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
