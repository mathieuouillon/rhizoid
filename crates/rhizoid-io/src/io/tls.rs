//! The cryptography of every TLS connection rhizoid makes (`https://`,
//! `roots://`, `gsidcap://`): rustls with graviola's provider, Rust and
//! formally verified assembly, no C.
//!
//! graviola runs on `x86_64` and `aarch64` processors that have the
//! instructions it needs, and stops the program on others. So it is not
//! called until [`provider`] has checked the processor; where it cannot
//! run, TLS is an `Unsupported` error that says so, and connections
//! without TLS work as before.

use std::io;
use std::sync::Arc;

use rustls::crypto::CryptoProvider;

/// Why TLS cannot be used here, and what to do.
#[cfg(target_arch = "x86_64")]
const UNSUPPORTED: &str = "TLS cannot be used on this computer: rhizoid's TLS is graviola's, \
    which needs an x86_64 processor with the adx, aes, avx, avx2, bmi1 and pclmulqdq instructions \
    (Intel's Core since Broadwell, 2014, not every Pentium, Celeron or Atom; AMD's since Zen, \
    2017), and this one lacks some; use a URL without TLS (root://, dcap://, http://), or a \
    computer that has them";
#[cfg(target_arch = "aarch64")]
const UNSUPPORTED: &str = "TLS cannot be used on this computer: rhizoid's TLS is graviola's, \
    which needs an aarch64 processor with the neon, aes, pmull and sha2 instructions (Apple's, \
    and most servers'; not the Raspberry Pi 4's), and this one lacks some; use a URL without \
    TLS (root://, dcap://, http://), or a computer that has them";
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const UNSUPPORTED: &str = "TLS cannot be used on this computer: rhizoid's TLS is graviola's, \
    which runs on x86_64 and aarch64 processors only, and this one is neither; use a URL without \
    TLS (root://, dcap://; http:// needs a reqwest client of yours, given to \
    HttpPool::with_client), or a computer that has one";

/// Whether graviola runs on this processor.
pub(crate) fn cpu_supported() -> bool {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        graviola::util::is_cpu_supported()
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        false
    }
}

/// The error of TLS where graviola cannot run.
pub(crate) fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, UNSUPPORTED)
}

/// Whether `message` is (or holds) the error of [`unsupported`]: what an
/// HTTP request on such a processor fails with, deep in reqwest's error.
#[cfg(feature = "http")]
pub(crate) fn is_unsupported(message: &str) -> bool {
    message.contains(UNSUPPORTED)
}

/// The provider of every TLS connection rhizoid makes: graviola's.
///
/// # Errors
///
/// `Unsupported` where graviola cannot run (see the module).
#[cfg(any(feature = "xrootd-tls", feature = "dcap-gsi", test))]
pub(crate) fn provider() -> io::Result<Arc<CryptoProvider>> {
    provider_on(cpu_supported())
}

/// [`provider`], on a processor graviola runs on or not: what tests give
/// to see the error of the other kind.
pub(crate) fn provider_on(cpu_supported: bool) -> io::Result<Arc<CryptoProvider>> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if cpu_supported {
        return Ok(Arc::new(rustls_graviola::default_provider()));
    }
    let _ = cpu_supported;
    Err(unsupported())
}

/// The TLS of rhizoid's HTTP clients: graviola, with the operating
/// system's verifier and trusted roots.
///
/// Where graviola cannot run, a client must still read `http://`, and
/// reqwest builds none without TLS: the configuration then has a key
/// exchange that refuses every handshake with the error of
/// [`unsupported`], before graviola is called (TLS 1.3, which this offers,
/// starts its key exchange before anything else).
///
/// # Errors
///
/// If the platform's verifier cannot be set up; `Unsupported` on an
/// architecture graviola does not build for, where there is no provider at
/// all to make a configuration with.
#[cfg(feature = "http")]
pub(crate) fn http_config() -> io::Result<rustls::ClientConfig> {
    http_config_on(cpu_supported())
}

/// [`http_config`], on a processor graviola runs on or not.
#[cfg(feature = "http")]
pub(crate) fn http_config_on(cpu_supported: bool) -> io::Result<rustls::ClientConfig> {
    use rustls::ClientConfig;
    use rustls_platform_verifier::BuilderVerifierExt as _;
    if let Ok(provider) = provider_on(cpu_supported) {
        return Ok(ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_platform_verifier()
            .map_err(io::Error::other)?
            .with_no_client_auth());
    }
    refusing()
}

/// A configuration whose every handshake fails with [`unsupported`].
#[cfg(all(feature = "http", any(target_arch = "x86_64", target_arch = "aarch64")))]
fn refusing() -> io::Result<rustls::ClientConfig> {
    let provider = CryptoProvider {
        kx_groups: vec![&Refuse],
        ..rustls_graviola::default_provider()
    };
    Ok(
        rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth(),
    )
}

#[cfg(all(
    feature = "http",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
fn refusing() -> io::Result<rustls::ClientConfig> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "an HTTP client of rhizoid's cannot be made on this computer: its TLS is graviola's, \
         which runs on x86_64 and aarch64 processors only, and this one is neither; read with \
         HttpSource::with, giving it HttpPool::with_client over a reqwest client built with \
         reqwest's rustls feature (AsyncHttpSource::with for async)",
    ))
}

/// The key exchange of [`refusing`].
#[cfg(all(feature = "http", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[derive(Debug)]
struct Refuse;

#[cfg(all(feature = "http", any(target_arch = "x86_64", target_arch = "aarch64")))]
impl rustls::crypto::SupportedKxGroup for Refuse {
    fn start(&self) -> Result<Box<dyn rustls::crypto::ActiveKeyExchange>, rustls::Error> {
        Err(rustls::Error::General(UNSUPPORTED.to_owned()))
    }

    fn name(&self) -> rustls::NamedGroup {
        rustls::NamedGroup::X25519
    }
}

#[cfg(test)]
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn graviola_runs_where_the_tests_do() {
        // Under an emulator without the instructions, there is nothing to
        // check here: the other tests see the refusal.
        if cpu_supported() {
            assert!(provider().is_ok());
        }
    }

    #[test]
    fn tls_is_refused_where_graviola_cannot_run() {
        let e = provider_on(false).expect_err("refused");
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(
            e.to_string(),
            "TLS cannot be used on this computer: rhizoid's TLS is graviola's, which needs an \
             aarch64 processor with the neon, aes, pmull and sha2 instructions (Apple's, and most \
             servers'; not the Raspberry Pi 4's), and this one lacks some; use a URL without TLS \
             (root://, dcap://, http://), or a computer that has them"
        );
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            e.to_string(),
            "TLS cannot be used on this computer: rhizoid's TLS is graviola's, which needs an \
             x86_64 processor with the adx, aes, avx, avx2, bmi1 and pclmulqdq instructions \
             (Intel's Core since Broadwell, 2014, not every Pentium, Celeron or Atom; AMD's since \
             Zen, 2017), and this one lacks some; use a URL without TLS (root://, dcap://, \
             http://), or a computer that has them"
        );
    }

    /// Where graviola cannot run, an HTTP client reads `http://` and
    /// refuses `https://` with the error that says why, not retried.
    #[cfg(feature = "http")]
    #[test]
    fn http_without_tls_where_graviola_cannot_run() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        use super::super::http_common::{Failure, transport};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        // The `http://` request only: the `https://` one connects (the
        // listener, kept, takes it in its backlog) and is refused before
        // anything is sent.
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 1024];
            if stream.read(&mut request).unwrap_or(0) > 0 {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                );
            }
            listener
        });
        let client = reqwest::blocking::Client::builder()
            .tls_backend_preconfigured(http_config_on(false).expect("config"))
            .no_proxy()
            .build()
            .expect("client");
        let plain = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .expect("http://");
        assert_eq!(plain.text().expect("body"), "ok");
        let _listener = server.join().expect("server");
        let e = client
            .get(format!("https://127.0.0.1:{port}/"))
            .send()
            .expect_err("https:// refused");
        let Failure::Fatal(e) = transport(&e) else {
            unreachable!("retried")
        };
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert_eq!(e.to_string(), UNSUPPORTED);
    }
}
