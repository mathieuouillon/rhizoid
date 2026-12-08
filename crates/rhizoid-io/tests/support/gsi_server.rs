//! The server side of XRootD's GSI login, for tests, written from
//! `XrdSecProtocolgsi.cc` (`Authenticate`, `ServerDoCertreq`,
//! `ServerDoCert`): it answers `kXGC_certreq` with its certificate, its
//! signed Diffie-Hellman value and the client's tag signed, then checks
//! the client's `kXGC_cert` as XRootD does (the proxy chain up to the
//! authority, the signatures, the public key). When the client asks for
//! it (`kOptsDlgPxy`), or offers to sign (`kOptsSigReq`) and the server is
//! to ask (`-dlgpxy:request`), it sends `kXGS_pxyreq` with a certificate
//! request, as `ServerDoCert` does, and checks the proxy that `kXGC_sigpxy` returns (as
//! `ServerDoSigpxy`, more strictly: its issuer, subject, key, signature
//! and `ProxyCertInfo`). A user's certificate and key, without a proxy
//! (`kOptsCreatePxy` not set), are taken as XRootD 5.6 and later do.
//!
//! The certificates are made by rcgen when a test starts, from the RSA
//! keys in `tests/data/gsi` (made by `openssl genpkey -algorithm RSA
//! -pkeyopt rsa_keygen_bits:2048`).

#![allow(dead_code, reason = "each test file uses part of it")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt as _, BlockModeEncrypt as _, KeyIvInit as _};
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CertifiedIssuer,
    CustomExtension, DistinguishedName, DnType, IsCa, Issuer, KeyIdMethod, KeyPair,
    KeyUsagePurpose, PKCS_RSA_SHA256, RevokedCertParams, SanType, SerialNumber,
};
use rsa::pkcs8::{DecodePrivateKey as _, DecodePublicKey as _, EncodePublicKey as _};
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Sign, PrivateKey, PublicKey};
use sha2::{Digest as _, Sha256};
use x509_cert::Certificate;
use x509_cert::der::asn1::BitString;
use x509_cert::der::{Decode as _, Encode as _, EncodePem as _};
use x509_cert::name::{Name, RdnSequence, RelativeDistinguishedName};
use x509_cert::request::{CertReq, CertReqInfo};
use x509_cert::spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};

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
}

impl GsiServer {
    /// The server's offer, as `&P=` gives it.
    pub(crate) fn offer(&self) -> String {
        let module = if self.padded { "ssl" } else { "sslnopad" };
        format!("gsi,v:{},c:{module},ca:{CA_HASH}", self.version)
    }

    fn record(&self, buffer: &Buffer) {
        let kinds = buffer.buckets.iter().map(|(k, _)| *k).collect();
        if let Ok(mut received) = self.received.lock() {
            received.push((buffer.step, kinds));
        }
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

/// An `XrdSutBuffer`, as the test server reads and writes it.
#[derive(Debug, Default)]
struct Buffer {
    step: i32,
    buckets: Vec<(u32, Vec<u8>)>,
}

impl Buffer {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let rest = bytes.strip_prefix(b"gsi\0").ok_or("not a gsi buffer")?;
        let int = |b: &[u8], at: usize| -> Result<u32, String> {
            Ok(u32::from_be_bytes(
                b.get(at..at + 4).ok_or("truncated")?.try_into().expect("4"),
            ))
        };
        let step = int(rest, 0)?.cast_signed();
        let mut at = 4;
        let mut buckets = Vec::new();
        loop {
            let kind = int(rest, at)?;
            if kind == 0 {
                break;
            }
            let len = usize::try_from(int(rest, at + 4)?).expect("len");
            let data = rest.get(at + 8..at + 8 + len).ok_or("bucket too long")?;
            buckets.push((kind, data.to_vec()));
            at += 8 + len;
        }
        Ok(Self { step, buckets })
    }

    fn serialize(&self) -> Vec<u8> {
        let mut out = b"gsi\0".to_vec();
        out.extend_from_slice(&self.step.to_be_bytes());
        for (kind, data) in &self.buckets {
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&u32::try_from(data.len()).expect("len").to_be_bytes());
            out.extend_from_slice(data);
        }
        out.extend_from_slice(&[0; 4]);
        out
    }

    fn get(&self, kind: u32) -> Result<&[u8], String> {
        self.buckets
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, d)| d.as_slice())
            .ok_or_else(|| format!("bucket {kind} missing"))
    }
}

/// `EncryptPrivate`: unprefixed PKCS#1 v1.5 signatures of pieces.
fn sign(key: &PrivateKey, data: &[u8]) -> Vec<u8> {
    data.chunks(key.size() - 11)
        .flat_map(|c| key.sign(Pkcs1v15Sign::new_unprefixed(), c).expect("sign"))
        .collect()
}

/// `DecryptPublic`.
fn recover(key: &PublicKey, data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for chunk in data.chunks(key.size()) {
        let c =
            BoxedUint::from_be_slice(chunk, key.n_bits_precision()).map_err(|e| e.to_string())?;
        let m = rsa::hazmat::rsa_encrypt(key, &c).map_err(|e| e.to_string())?;
        let m = m.to_be_bytes();
        let m = &m[m.len() - key.size()..];
        let body = m.strip_prefix(&[0, 1]).ok_or("bad padding")?;
        let zero = body.iter().position(|&b| b == 0).ok_or("bad padding")?;
        out.extend_from_slice(&body[zero + 1..]);
    }
    Ok(out)
}

fn rtag_value(tag: &[u8], version: i32) -> Vec<u8> {
    if version >= 10_700 {
        Sha256::new()
            .chain_update(b"XRD-GSI-RTAG-v1")
            .chain_update(tag)
            .finalize()
            .to_vec()
    } else {
        tag.to_vec()
    }
}

fn dh_group() -> (BoxedMontyParams, BoxedUint) {
    let (_, der) = x509_cert::der::pem::decode_vec(DH_PARAMS.as_bytes()).expect("DH PEM");
    // SEQUENCE (4 bytes of header) { INTEGER p (4 bytes of header, 385
    // bytes: a 0 then 384), INTEGER g }.
    let p = &der[9..9 + 384];
    let p = BoxedUint::from_be_slice(p, 3072).expect("p");
    let g = BoxedUint::from_be_slice(&[5], 3072).expect("g");
    (BoxedMontyParams::new_vartime(Odd::new(p).expect("odd")), g)
}

/// What the server keeps between the first two messages.
#[derive(Debug)]
pub(crate) struct State {
    rtag: Vec<u8>,
    exponent: BoxedUint,
    client_version: i32,
    options: i32,
}

/// A login done: the user's subject and the session key.
#[derive(Debug)]
pub(crate) struct Login {
    pub(crate) user: String,
    pub(crate) key: [u8; 16],
}

/// What follows `kXGC_cert`.
#[derive(Debug)]
pub(crate) enum Next {
    Done(Login),
    /// `kXGS_pxyreq` to send; `kXGC_sigpxy` is awaited.
    Delegate(Vec<u8>, Box<Delegating>),
}

/// What the server keeps while it awaits the delegated proxy.
#[derive(Debug)]
pub(crate) struct Delegating {
    login: Login,
    rtag: Vec<u8>,
    version: i32,
    client_key: PublicKey,
    proxy: Certificate,
    request: CertReqInfo,
}

/// Answers `kXGC_certreq` with `kXGS_cert`.
pub(crate) fn certreq(server: &GsiServer, data: &[u8]) -> Result<(Vec<u8>, State), String> {
    let request = Buffer::parse(data)?;
    server.record(&request);
    if request.step != 1000 {
        return Err(format!(
            "step {} where kXGC_certreq was expected",
            request.step
        ));
    }
    let module: &[u8] = if server.padded { b"ssl" } else { b"sslnopad" };
    if request.get(3000)? != module {
        return Err(format!(
            "crypto module {:?}",
            String::from_utf8_lossy(request.get(3000)?)
        ));
    }
    let client_version = i32::from_be_bytes(request.get(3014)?.try_into().map_err(|_| "version")?);
    // `ParseCAlist`: hashes split by `|`, `.0` added where missing.
    let hashes = String::from_utf8_lossy(request.get(3023)?).into_owned();
    if !hashes
        .split('|')
        .any(|h| h.strip_suffix(".0").unwrap_or(h) == CA_HASH)
    {
        return Err(format!(
            "unknown CA: cannot verify client credentials ({:?})",
            String::from_utf8_lossy(request.get(3023)?)
        ));
    }
    let options = i32::from_be_bytes(request.get(3019)?.try_into().map_err(|_| "options")?);
    // kOptsCreatePxy (a proxy, not a certificate and key), kOptsSigReq,
    // kOptsDlgPxy.
    if options & !(128 | 4 | 1) != 0 {
        return Err(format!("client options {options}"));
    }
    if let Ok(mut all) = server.options.lock() {
        all.push(options);
    }
    let main = Buffer::parse(request.get(3001)?)?;
    server.record(&main);
    let client_rtag = main.get(3006)?;

    let signer = if server.fault == Fault::WrongKey {
        rsa_key("user")
    } else {
        server.key.clone()
    };
    let rtag: Vec<u8> = if server.fault == Fault::LongTag {
        vec![b'a'; 40]
    } else {
        b"srv.Tag9".to_vec()
    };
    let mut main_out = Buffer {
        step: 2001,
        buckets: vec![
            (
                3007,
                sign(
                    &signer,
                    &rtag_value(client_rtag, client_version.min(server.version)),
                ),
            ),
            (3006, rtag.clone()),
        ],
    };
    main_out.step = 2001;

    let (params, g) = dh_group();
    let mut exponent = [0u8; 32];
    getrandom::fill(&mut exponent).expect("random");
    let exponent = BoxedUint::from_be_slice(&exponent, 3072).expect("x");
    let public = BoxedMontyForm::new(g, &params)
        .pow_bounded_exp(&exponent, 256)
        .retrieve();
    let hex = public
        .to_be_bytes()
        .iter()
        .fold(String::new(), |mut hex, b| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02X}");
            hex
        });
    let dh = format!(
        "{DH_PARAMS}---BPUB---{}---EPUB---",
        hex.trim_start_matches('0')
    );

    let answer = Buffer {
        step: 2001,
        buckets: vec![
            (3000, b"ssl".to_vec()),
            (3001, main_out.serialize()),
            (3005, sign(&signer, dh.as_bytes())),
            (3025, b"aes-128-cbc:bf-cbc:des-ede3-cbc".to_vec()),
            (3026, b"sha256".to_vec()),
            (3022, server.cert_pem.clone().into_bytes()),
        ],
    };
    Ok((
        answer.serialize(),
        State {
            rtag,
            exponent,
            client_version,
            options,
        },
    ))
}

fn signed_by(cert: &Certificate, key: &PublicKey) -> bool {
    let (Ok(tbs), Some(signature)) = (cert.tbs_certificate().to_der(), cert.signature().as_bytes())
    else {
        return false;
    };
    key.verify(
        Pkcs1v15Sign::new::<Sha256>(),
        &Sha256::digest(tbs),
        signature,
    )
    .is_ok()
}

fn spki(cert: &Certificate) -> Result<PublicKey, String> {
    let der = cert
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .map_err(|e| e.to_string())?;
    PublicKey::from_public_key_der(&der).map_err(|e| e.to_string())
}

fn encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut iv = [0u8; 16];
    getrandom::fill(&mut iv).expect("random");
    let mut out = iv.to_vec();
    out.extend(
        cbc::Encryptor::<aes::Aes128>::new(key.into(), (&iv).into())
            .encrypt_padded_vec::<Pkcs7>(data),
    );
    out
}

fn decrypt(key: &[u8; 16], data: &[u8]) -> Result<Vec<u8>, String> {
    let (iv, body) = data
        .split_first_chunk::<16>()
        .ok_or("a main buffer shorter than its IV")?;
    cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into())
        .decrypt_padded_vec::<Pkcs7>(body)
        .map_err(|_| "error decrypting main buffer with session cipher".to_owned())
}

/// `sha256WithRSAEncryption`.
fn sha256_with_rsa() -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid: x509_cert::der::oid::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11"),
        parameters: Some(x509_cert::der::asn1::Null.into()),
    }
}

/// A certificate request for the server's key, as
/// `XrdCryptosslX509CreateProxyReq` makes it: the proxy's subject and a
/// number as one more common name.
fn proxy_request(proxy: &Certificate, key: &PrivateKey) -> Result<(String, CertReqInfo), String> {
    let mut subject = RdnSequence::from(proxy.tbs_certificate().subject().clone());
    subject.push(
        "CN=1610329101"
            .parse::<RelativeDistinguishedName>()
            .map_err(|e| e.to_string())?,
    );
    let public = key
        .to_public_key()
        .to_public_key_der()
        .map_err(|e| e.to_string())?;
    let info = CertReqInfo {
        version: x509_cert::request::Version::V1,
        // The same DER: a SEQUENCE of RDNs.
        subject: Name::from_der(&subject.to_der().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?,
        public_key: SubjectPublicKeyInfoOwned::from_der(public.as_bytes())
            .map_err(|e| e.to_string())?,
        attributes: x509_cert::der::asn1::SetOfVec::default(),
    };
    let tbs = info.to_der().map_err(|e| e.to_string())?;
    let signature = key
        .sign(Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(&tbs))
        .map_err(|e| e.to_string())?;
    let request = CertReq {
        info: info.clone(),
        algorithm: sha256_with_rsa(),
        signature: BitString::from_bytes(&signature).map_err(|e| e.to_string())?,
    };
    let pem = request
        .to_pem(x509_cert::der::pem::LineEnding::LF)
        .map_err(|e| e.to_string())?;
    Ok((pem, info))
}

/// Checks `kXGC_cert`: the user's login, or the request of a delegated
/// proxy to send.
#[expect(
    clippy::too_many_lines,
    reason = "ServerDoCert's checks, then the delegation, in order"
)]
pub(crate) fn cert(server: &GsiServer, state: &State, data: &[u8]) -> Result<Next, String> {
    let request = Buffer::parse(data)?;
    server.record(&request);
    if request.step != 1001 {
        return Err(format!(
            "step {} where kXGC_cert was expected",
            request.step
        ));
    }
    if request.get(3025)? != b"aes-128-cbc#16" || request.get(3026)? != b"sha256" {
        return Err("cipher or digest".to_owned());
    }
    let puk = std::str::from_utf8(request.get(3004)?).map_err(|e| e.to_string())?;
    let client_key = PublicKey::from_public_key_pem(puk).map_err(|e| e.to_string())?;
    let dh = recover(&client_key, request.get(3005)?)?;
    let dh = String::from_utf8(dh).map_err(|e| e.to_string())?;
    let hex = dh
        .split_once("---BPUB---")
        .and_then(|(_, r)| r.split_once("---EPUB---"))
        .ok_or("no BPUB")?
        .0;
    let hex = if hex.len() % 2 == 1 {
        format!("0{hex}")
    } else {
        hex.to_owned()
    };
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| {
            hex.get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or("a value that is not hexadecimal")
        })
        .collect::<Result<_, _>>()?;
    let (params, _) = dh_group();
    let y = BoxedUint::from_be_slice(&bytes, 3072).map_err(|e| e.to_string())?;
    let secret = BoxedMontyForm::new(y, &params)
        .pow_bounded_exp(&state.exponent, 256)
        .retrieve();
    let secret = secret.to_be_bytes();
    // 384 bytes, the prime's; `sslnopad` drops the leading zeros.
    let secret = secret
        .get(secret.len().saturating_sub(384)..)
        .unwrap_or_default();
    let secret = if server.padded {
        secret
    } else {
        let zeros = secret.iter().take_while(|&&b| b == 0).count();
        &secret[zeros..]
    };
    let key: [u8; 16] = *secret.first_chunk().ok_or("a short secret")?;

    let main = decrypt(&key, request.get(3001)?)?;
    let main = Buffer::parse(&main)?;
    server.record(&main);
    if main.step != 1001 {
        return Err("main step".to_owned());
    }
    let signed = recover(&client_key, main.get(3007)?)?;
    if signed != rtag_value(&state.rtag, state.client_version.min(server.version)) {
        return Err("random tag content mismatch".to_owned());
    }
    let client_rtag = main.get(3006)?;
    let certs = Certificate::load_pem_chain(main.get(3022)?).map_err(|e| e.to_string())?;
    // A proxy and its user's certificate; or, without kOptsCreatePxy, the
    // user's certificate alone.
    let (leaf, user) = match (certs.as_slice(), state.options & 128 != 0) {
        ([proxy, user], true) => {
            if !signed_by(proxy, &spki(user)?) {
                return Err("certificate chain verification failed".to_owned());
            }
            (proxy, user)
        }
        ([user], false) => (user, user),
        _ => return Err(format!("{} certificates", certs.len())),
    };
    if !signed_by(user, &server.ca_key) {
        return Err("certificate chain verification failed".to_owned());
    }
    // `cpubcert != cpub`: the bucket's key, as OpenSSL writes the
    // certificate's.
    let from_cert = spki(leaf)?
        .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
        .map_err(|e| e.to_string())?;
    if from_cert != puk {
        return Err("client public key does not match the one from the bucket!".to_owned());
    }
    let login = Login {
        user: user.tbs_certificate().subject().to_string(),
        key,
    };

    // `needReq`: asked for (kOptsDlgPxy), or the server's setting and
    // kOptsSigReq; and a proxy to sign from (`ParseBucket(...) > 1`).
    let delegation = *server.delegation.lock().map_err(|e| e.to_string())?;
    let asked = state.options & 1 != 0
        || match delegation {
            Delegation::Never => false,
            Delegation::Request => state.options & 4 != 0,
            Delegation::Always => true,
        };
    if !asked || (certs.len() < 2 && delegation != Delegation::Always) {
        return Ok(Next::Done(login));
    }
    let version = state.client_version.min(server.version);
    let rtag = b"dlg.Tag7".to_vec();
    let (pem, request) = proxy_request(leaf, &server.key)?;
    let main = Buffer {
        step: 2002,
        buckets: vec![
            (3007, sign(&server.key, &rtag_value(client_rtag, version))),
            (3006, rtag.clone()),
            (3024, pem.into_bytes()),
        ],
    };
    let answer = Buffer {
        step: 2002,
        buckets: vec![(3001, encrypt(&key, &main.serialize()))],
    };
    Ok(Next::Delegate(
        answer.serialize(),
        Box::new(Delegating {
            login,
            rtag,
            version,
            client_key,
            proxy: leaf.clone(),
            request,
        }),
    ))
}

/// Checks `kXGC_sigpxy`: the delegated proxy, signed by the client's
/// proxy for the server's request, which is kept.
pub(crate) fn sigpxy(
    server: &GsiServer,
    state: Box<Delegating>,
    data: &[u8],
) -> Result<Login, String> {
    let request = Buffer::parse(data)?;
    server.record(&request);
    if request.step != 1002 {
        return Err(format!(
            "step {} where kXGC_sigpxy was expected",
            request.step
        ));
    }
    let main = Buffer::parse(&decrypt(&state.login.key, request.get(3001)?)?)?;
    server.record(&main);
    if main.step != 1002 {
        return Err("main step".to_owned());
    }
    let signed = recover(&state.client_key, main.get(3007)?)?;
    if signed != rtag_value(&state.rtag, state.version) {
        return Err("random tag content mismatch".to_owned());
    }
    let pem = std::str::from_utf8(main.get(3022)?).map_err(|e| e.to_string())?;
    let certs = Certificate::load_pem_chain(pem.as_bytes()).map_err(|e| e.to_string())?;
    let [cert] = certs.as_slice() else {
        return Err(format!(
            "{} certificates where one was expected",
            certs.len()
        ));
    };
    let tbs = cert.tbs_certificate();
    let info = &state.request;
    let spki_der = |s: &SubjectPublicKeyInfoOwned| s.to_der().map_err(|e| e.to_string());
    if !signed_by(cert, &spki(&state.proxy)?)
        || tbs.issuer() != state.proxy.tbs_certificate().subject()
        || tbs.subject() != &info.subject
        || spki_der(tbs.subject_public_key_info())? != spki_der(&info.public_key)?
    {
        return Err("the delegated proxy is not the one asked for".to_owned());
    }
    let critical_info = tbs
        .extensions()
        .into_iter()
        .flatten()
        .any(|e| e.extn_id.to_string() == "1.3.6.1.5.5.7.1.14" && e.critical);
    if !critical_info {
        return Err("the delegated proxy has no critical ProxyCertInfo".to_owned());
    }
    if let Ok(mut delegated) = server.delegated.lock() {
        delegated.push(pem.to_owned());
    }
    Ok(state.login)
}
