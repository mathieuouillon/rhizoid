//! The server side of XRootD's GSI login, for tests, written from
//! `XrdSecProtocolgsi.cc` (`Authenticate`, `ServerDoCertreq`,
//! `ServerDoCert`): it answers `kXGC_certreq` with its certificate, its
//! signed Diffie-Hellman value and the client's tag signed, then checks
//! the client's `kXGC_cert` as XRootD does (the proxy chain up to the
//! authority, the signatures, the public key). When the client asks for
//! it (`kOptsDlgPxy`), or offers to sign (`kOptsSigReq`) and the server is
//! to ask (`-dlgpxy:request`), it sends `kXGS_pxyreq` with a certificate
//! request, as `ServerDoCert` does, and checks the proxy that
//! `kXGC_sigpxy` returns (as `ServerDoSigpxy`, more strictly: its issuer,
//! subject, key, signature and `ProxyCertInfo`). A user's certificate and key, without a proxy
//! (`kOptsCreatePxy` not set), are taken as XRootD 5.6 and later do.
//!
//! Its certificates serve dcap's GSI door too (`dcap_server.rs`), which is
//! TLS with them; the XRootD messages are in `gsi_server/xrootd.rs`.
//!
//! The certificates are made by rcgen when a test starts, from the RSA
//! keys in `tests/data/gsi` (made by `openssl genpkey -algorithm RSA
//! -pkeyopt rsa_keygen_bits:2048`).

#![allow(dead_code, reason = "each test file uses part of it")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CertifiedIssuer,
    CustomExtension, DistinguishedName, DnType, IsCa, Issuer, KeyIdMethod, KeyPair,
    KeyUsagePurpose, PKCS_RSA_SHA256, RevokedCertParams, SanType, SerialNumber,
};
use rsa::pkcs8::DecodePrivateKey as _;
use rsa::{PrivateKey, PublicKey};

/// The hash of the test authority's name, as `openssl x509 -hash` gives
/// it for `/C=CH/O=rhizoid tests/CN=rhizoid test CA`.
pub(crate) const CA_HASH: &str = "601068e3";

/// The same for `/C=CH/O=rhizoid tests/CN=rhizoid test sub CA`.
pub(crate) const SUB_CA_HASH: &str = "d02c873a";

/// XRootD's Diffie-Hellman group (`XrdCryptosslCipher.cc`), as
/// `PEM_write_bio_Parameters` writes it.
const DH_PARAMS: &str = "-----BEGIN DH PARAMETERS-----
MIIBiAKCAYEAzcEAf3ZCkm0FxJLgKd1YoT16Hietl7QV8VgJNc5CYKmRu/gKylxT
MVZJqtUmoh2IvFHCfbTGEmZM5LdVaZfMLQf7yXjecg0nSGklYZeQQ3P0qshFLbI9
u3z1XhEeCbEZPq84WWwXacSAAxwwRRrN5nshgAavqvyDiGNi+GqYpqGPb9JE38R3
GJ51FTPutZlvQvEycjCbjyajhpItBB+XvIjWj2GQyvi+cqB0WrPQAsxCOPrBTCZL
OjM0NfJ7PQfllw3RDQev2u1Q+Rt8QyScJQCFUj/SWoxpw2ydpWdgAkrqTmdVYrev
x5AoXE52cVIC8wfOxaaJ4cBpnJui3Y0jZcOQj0FtC0wf4WcBpHnLLBzKSOQwbxts
WE8LkskPnwwrup/HqWimFFg40bC9F5Lm3CTDCb45mtlBxi3DydIbRLFhGAjlKzV3
s9G3opHwwfgXpFf3+zg7NPV3g1//HLgWCvooOvMqaO+X7+lXczJJLMafEaarcAya
Kyo8PGKIAORrAgEF
-----END DH PARAMETERS-----
";

fn key_pem(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/gsi")
        .join(format!("{name}.pem"));
    std::fs::read_to_string(path).expect("a test key")
}

fn rcgen_key(name: &str) -> KeyPair {
    KeyPair::from_pem_and_sign_algo(&key_pem(name), &PKCS_RSA_SHA256).expect("an RSA key")
}

fn rsa_key(name: &str) -> PrivateKey {
    PrivateKey::from_pkcs8_pem(&key_pem(name)).expect("an RSA key")
}

fn dn(parts: &[(DnType, &str)]) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    for (t, v) in parts {
        dn.push(t.clone(), *v);
    }
    dn
}

/// How the test server's certificate is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServerCert {
    /// For `127.0.0.1`, by XRootD's common name `xrootd/127.0.0.1`.
    CommonName,
    /// For `localhost`, by an alternative name.
    AltName,
    /// For another host.
    OtherHost,
    /// Issued by an authority the client does not trust.
    Untrusted,
    /// Expired.
    Expired,
    /// For `127.0.0.1` by its common name, but with an alternative name
    /// for another host, which is the one that counts.
    AltNameOtherHost,
    /// Issued by an intermediate authority (in the directory).
    Intermediate,
    /// Issued by an intermediate authority while the root allows none.
    PathTooLong,
    /// Issued by a certificate of the directory that is not an authority.
    IssuerNotCa,
    /// Issued by an authority whose key may not sign certificates.
    IssuerNoCertSign,
    /// Revoked by the authority's list (`<hash>.r0`).
    Revoked,
    /// An authority's certificate (its own issuer), which names the host.
    Authority,
}

/// What the server does wrong, to test that the client notices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fault {
    #[default]
    None,
    /// Signs with a key that is not its certificate's.
    WrongKey,
    /// Asks the client to sign 40 bytes of its choosing as a "tag".
    LongTag,
}

/// When the server asks for a delegated proxy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Delegation {
    #[default]
    Never,
    /// As `-dlgpxy:request`: when the client offers to sign one.
    Request,
    /// Whatever the client offers, a certificate and key too, as no
    /// XRootD server does.
    Always,
}

/// The server's half: its certificate and key, the authority it trusts
/// for clients, its version, crypto module, faults and delegation; and
/// what it was sent: each message's step and bucket types, the main
/// buffer's after, the client's options, the delegated proxies.
#[derive(Debug)]
pub(crate) struct GsiServer {
    cert_pem: String,
    key: PrivateKey,
    ca_key: PublicKey,
    pub(crate) version: i32,
    /// `ssl`, or `sslnopad` (secrets without their leading zeros).
    pub(crate) padded: bool,
    pub(crate) fault: Fault,
    pub(crate) delegation: Mutex<Delegation>,
    pub(crate) received: Mutex<Vec<(i32, Vec<u32>)>>,
    /// `kXRS_clnt_opts` of each login.
    pub(crate) options: Mutex<Vec<i32>>,
    /// The proxies delegated, in PEM.
    pub(crate) delegated: Mutex<Vec<String>>,
    /// Answers as dCache's xrootd door (its own GSI, in Java): its
    /// 512-bit Diffie-Hellman group, and the digests `sha1:md5`, so the
    /// client names `sha1`.
    pub(crate) like_dcache: AtomicBool,
    /// Refuses the client's chain, as dCache does one from an authority
    /// it does not trust (with its words).
    pub(crate) refuse_client: AtomicBool,
    /// The error code of a refused login: XRootD's `kXR_AuthFailed`
    /// (3030) by default; dCache's GSI says `kGSErrError` (10026).
    pub(crate) refusal: AtomicI32,
}

impl GsiServer {
    /// The server's certificate, in PEM.
    pub(crate) fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The server's key, in PEM (PKCS#8).
    pub(crate) fn key_pem() -> String {
        key_pem("server")
    }

    /// The digests offered, and the one the client must name.
    pub(crate) fn digests(&self) -> (&'static [u8], &'static [u8]) {
        if self.like_dcache.load(Ordering::Relaxed) {
            (b"sha1:md5", b"sha1")
        } else {
            (b"sha256", b"sha256")
        }
    }

    /// The error code of a refused login (`kXR_error`).
    pub(crate) fn refusal_code(&self) -> i32 {
        self.refusal.load(Ordering::Relaxed)
    }

    /// The server's offer, as `&P=` gives it.
    pub(crate) fn offer(&self) -> String {
        let module = if self.padded { "ssl" } else { "sslnopad" };
        format!("gsi,v:{},c:{module},ca:{CA_HASH}", self.version)
    }
}

/// What the test's client is given: the authorities' directory, the
/// proxy file, the user's certificate and key; and the server's half.
#[derive(Debug)]
pub(crate) struct Pki {
    pub(crate) dir: PathBuf,
    pub(crate) authorities: PathBuf,
    pub(crate) proxy: PathBuf,
    pub(crate) user_cert: PathBuf,
    pub(crate) user_key: PathBuf,
    /// The user's subject, as the server reports it.
    pub(crate) user: String,
    pub(crate) server: Arc<GsiServer>,
}

impl Drop for Pki {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Pki {
    /// An authority, a server certificate, a user certificate and a proxy
    /// of it, in a new directory named after `name`.
    pub(crate) fn new(name: &str, server_cert: ServerCert, proxy_expired: bool) -> Self {
        Self::with(name, server_cert, proxy_expired, 10_700, Fault::None, true)
    }

    pub(crate) fn with(
        name: &str,
        server_cert: ServerCert,
        proxy_expired: bool,
        version: i32,
        fault: Fault,
        padded: bool,
    ) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-gsi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let authorities = dir.join("certificates");
        std::fs::create_dir_all(&authorities).expect("directory");

        let ca_dn = [
            (DnType::CountryName, "CH"),
            (DnType::OrganizationName, "rhizoid tests"),
            (DnType::CommonName, "rhizoid test CA"),
        ];
        let mut ca = CertificateParams::new(Vec::<String>::new()).expect("params");
        ca.distinguished_name = dn(&ca_dn);
        ca.is_ca = IsCa::Ca(if server_cert == ServerCert::PathTooLong {
            BasicConstraints::Constrained(0)
        } else {
            BasicConstraints::Unconstrained
        });
        let ca = CertifiedIssuer::self_signed(ca, rcgen_key("ca")).expect("CA");
        std::fs::write(authorities.join(format!("{CA_HASH}.0")), ca.pem()).expect("write CA");

        let server_cert_pem = server_pem(server_cert, &ca, &ca_dn, &authorities);
        let user_dn = [
            (DnType::CountryName, "CH"),
            (DnType::OrganizationName, "rhizoid tests"),
            (DnType::CommonName, "Test User"),
        ];
        let mut user = CertificateParams::new(Vec::<String>::new()).expect("params");
        user.distinguished_name = dn(&user_dn);
        let user_key = rcgen_key("user");
        let user_cert = user.signed_by(&user_key, &ca).expect("user");
        let user_issuer = Issuer::new(user, user_key);
        let mut proxy = CertificateParams::new(Vec::<String>::new()).expect("params");
        let mut proxy_dn = user_dn.to_vec();
        // A second common name: rcgen keeps one value per type, so it
        // goes in under its object identifier.
        proxy_dn.push((DnType::CustomDnType(vec![2, 5, 4, 3]), "1234567890"));
        proxy.distinguished_name = dn(&proxy_dn);
        // RFC 3820's ProxyCertInfo, critical: no path length, the policy
        // `id-ppl-inheritAll`, as voms-proxy-init writes it.
        let mut info = CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 14],
            vec![
                0x30, 0x0c, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x15, 0x01,
            ],
        );
        info.set_criticality(true);
        proxy.custom_extensions = vec![info];
        // As voms-proxy-init writes it; XRootD delegates no proxy without.
        proxy.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        if proxy_expired {
            proxy.not_after = rcgen::date_time_ymd(2020, 1, 1);
        }
        let proxy_cert = proxy
            .signed_by(&rcgen_key("proxy"), &user_issuer)
            .expect("proxy");
        // As voms-proxy-init writes it: the proxy, its key, the user's.
        let file = format!(
            "{}{}{}",
            proxy_cert.pem(),
            key_pem("proxy"),
            user_cert.pem()
        );
        let proxy_path = dir.join("x509up");
        write_private(&proxy_path, file.as_bytes());
        let user_cert_path = dir.join("usercert.pem");
        std::fs::write(&user_cert_path, user_cert.pem()).expect("write user certificate");
        let user_key_path = dir.join("userkey.pem");
        write_private(&user_key_path, key_pem("user").as_bytes());

        let ca_key = rsa_key("ca").to_public_key();
        let server = GsiServer {
            cert_pem: server_cert_pem,
            key: rsa_key("server"),
            ca_key,
            version,
            padded,
            fault,
            delegation: Mutex::new(Delegation::Never),
            received: Mutex::new(Vec::new()),
            options: Mutex::new(Vec::new()),
            delegated: Mutex::new(Vec::new()),
            like_dcache: AtomicBool::new(false),
            refuse_client: AtomicBool::new(false),
            refusal: AtomicI32::new(3030),
        };
        Self {
            dir,
            authorities,
            proxy: proxy_path,
            user_cert: user_cert_path,
            user_key: user_key_path,
            // As x509-cert shows it (RFC 4514, last name first).
            user: "CN=Test User,O=rhizoid tests,C=CH".to_owned(),
            server: Arc::new(server),
        }
    }
}

/// The server's certificate, of kind `server_cert`, and the authorities
/// and revocation list it needs in `authorities`.
fn server_pem(
    server_cert: ServerCert,
    ca: &CertifiedIssuer<'static, KeyPair>,
    ca_dn: &[(DnType, &str)],
    authorities: &Path,
) -> String {
    // An intermediate authority, in the directory as the grid's are.
    let sub = {
        let mut p = CertificateParams::new(Vec::<String>::new()).expect("params");
        p.distinguished_name = dn(&[
            (DnType::CountryName, "CH"),
            (DnType::OrganizationName, "rhizoid tests"),
            (DnType::CommonName, "rhizoid test sub CA"),
        ]);
        if server_cert != ServerCert::IssuerNotCa {
            p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        }
        if server_cert == ServerCert::IssuerNoCertSign {
            p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        }
        CertifiedIssuer::signed_by(p, rcgen_key("proxy"), ca).expect("sub CA")
    };
    std::fs::write(authorities.join(format!("{SUB_CA_HASH}.0")), sub.pem()).expect("write sub CA");

    // A second authority, of the same name but another key, for a
    // server the client must not trust.
    let rogue = {
        let mut p = CertificateParams::new(Vec::<String>::new()).expect("params");
        p.distinguished_name = dn(ca_dn);
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        CertifiedIssuer::self_signed(p, rcgen_key("user")).expect("rogue CA")
    };

    let (host_names, cn) = match server_cert {
        ServerCert::AltName => (
            vec![SanType::DnsName("localhost".try_into().expect("dns"))],
            "xrootd server",
        ),
        ServerCert::OtherHost => (Vec::new(), "xrootd/eos.example.org"),
        ServerCert::AltNameOtherHost => (
            vec![SanType::DnsName("eos.example.org".try_into().expect("dns"))],
            "xrootd/127.0.0.1",
        ),
        _ => (Vec::new(), "xrootd/127.0.0.1"),
    };
    let mut server = CertificateParams::new(Vec::<String>::new()).expect("params");
    server.subject_alt_names = host_names;
    server.distinguished_name = dn(&[
        (DnType::CountryName, "CH"),
        (DnType::OrganizationName, "rhizoid tests"),
        (DnType::CommonName, cn),
    ]);
    if server_cert == ServerCert::Expired {
        server.not_after = rcgen::date_time_ymd(2020, 1, 1);
    }
    server.serial_number = Some(SerialNumber::from_slice(&[0x12, 0x34]));
    let server_key = rcgen_key("server");
    let server_cert_pem = match server_cert {
        ServerCert::Untrusted => server.signed_by(&server_key, &rogue).expect("server").pem(),
        ServerCert::Intermediate
        | ServerCert::PathTooLong
        | ServerCert::IssuerNotCa
        | ServerCert::IssuerNoCertSign => {
            server.signed_by(&server_key, &sub).expect("server").pem()
        }
        ServerCert::Authority => {
            server.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            CertifiedIssuer::self_signed(server, server_key)
                .expect("server")
                .pem()
        }
        _ => server.signed_by(&server_key, ca).expect("server").pem(),
    };
    if server_cert == ServerCert::Revoked {
        let crl = CertificateRevocationListParams {
            this_update: rcgen::date_time_ymd(2020, 1, 1),
            next_update: rcgen::date_time_ymd(2100, 1, 1),
            crl_number: SerialNumber::from_slice(&[1]),
            issuing_distribution_point: None,
            revoked_certs: vec![RevokedCertParams {
                serial_number: SerialNumber::from_slice(&[0x12, 0x34]),
                revocation_time: rcgen::date_time_ymd(2020, 1, 1),
                reason_code: None,
                invalidity_date: None,
            }],
            key_identifier_method: KeyIdMethod::Sha256,
        };
        let crl = crl.signed_by(ca).expect("CRL");
        std::fs::write(
            authorities.join(format!("{CA_HASH}.r0")),
            crl.pem().expect("CRL PEM"),
        )
        .expect("write CRL");
    }

    server_cert_pem
}

/// Writes a file only its owner can read, as a proxy is.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

#[cfg(feature = "xrootd-gsi")]
mod xrootd;
#[cfg(feature = "xrootd-gsi")]
pub(crate) use xrootd::{Delegating, Login, Next, State, cert, certreq, sigpxy};
