//! GSI logins for XRootD (feature `xrootd-gsi`): the client side of
//! XRootD's `XrdSecgsi`, with an X.509 proxy, in pure Rust (`RustCrypto`).
//!
//! The exchange, as `XrdSecProtocolgsi.cc` has it, in two round trips:
//!
//! 1. The client sends `kXGC_certreq`: the crypto module (`ssl`), its
//!    version, the hash of the authority that issued the user's
//!    certificate, its options and a random tag.
//! 2. The server answers `kXGS_cert`: its certificate, its Diffie-Hellman
//!    parameters and public value signed with its key (RSA, PKCS#1 v1.5
//!    padding, no digest), the ciphers and digests it accepts, and the
//!    client's random tag signed with its key.
//! 3. The client checks the server's certificate against the authorities
//!    it trusts and the host it connected to, checks both signatures,
//!    agrees on a session key (AES-128-CBC, the first 16 bytes of the
//!    Diffie-Hellman secret) and sends `kXGC_cert`: its Diffie-Hellman
//!    public value signed with the proxy's key, the proxy's public key, and,
//!    encrypted with the session key, its certificate chain (the proxy and
//!    the user's certificate) and the server's random tag signed.
//! 4. The server checks the chain and the signatures, and answers
//!    `kXR_ok`.
//!
//! Messages are `XrdSutBuffer`s: the protocol name with its NUL, a step,
//! then buckets (type, length, bytes), all integers big-endian, and a type
//! 0 to end.
//!
//! Before the server's certificate is checked, the client sends only step
//! 1: the proxy's chain and any signature go after it.
//!
//! When the client allows it (`XrootdOptions::delegate_proxy`, which sets
//! `kOptsDlgPxy` and `kOptsSigReq` in its options, as XRootD's client does
//! with `XrdSecGSIDELEGPROXY=1`), the server asks for a delegated proxy
//! after step 3 (`kXGS_pxyreq`; a server set to `-dlgpxy:request` would ask
//! on `kOptsSigReq` alone, but XRootD 6.2.1 drops that setting when it
//! reads its configuration): a certificate request, encrypted with the session key,
//! which the client signs with its proxy's key (`delegate`) and sends back
//! (`kXGC_sigpxy`). The session key also signs requests (`xrootd_sign`).
//!
//! A user's certificate and key log in as they are (not a proxy, no
//! `kOptsCreatePxy`) with servers from version 10600, as XRootD's client
//! does with `XrdSecGSICREATEPROXY=0`.
//!
//! What is not done: keys other than RSA (GSI signs with raw RSA, which
//! XRootD's crypto module does with RSA keys only), keys encrypted with a
//! passphrase, forwarding the proxy's key itself (`kOptsFwdPxy`), and
//! servers older than XRootD's protocol version 10400 (XRootD 4.6), whose
//! Diffie-Hellman values are not signed. The server's certificate must
//! have an RSA key, and its authorities must sign with RSA and SHA-2. GSI
//! authenticates the login, not the data: without TLS or signed requests,
//! the stream can be changed, or `gsi` stripped from the server's offer.
//!
//! Tested against `tests/support/gsi_server.rs` (written from
//! `XrdSecProtocolgsi.cc`), and against an exchange recorded between
//! XRootD 6.2.1's `xrdfs` and `xrootd` (`tests/data/gsi/xrootd-6.2.1`).

use std::fmt::{self, Write as _};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt as _, BlockModeEncrypt as _, KeyIvInit as _};
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use rsa::hazmat::rsa_encrypt;
use rsa::pkcs1::DecodeRsaPrivateKey as _;
use rsa::pkcs8::{DecodePrivateKey as _, DecodePublicKey as _, EncodePublicKey as _};
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Sign, PrivateKey, PublicKey};
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha384, Sha512};
use x509_cert::Certificate;
use x509_cert::crl::CertificateList;
use x509_cert::der::asn1::UintRef;
use x509_cert::der::oid::ObjectIdentifier;
use x509_cert::der::pem::LineEnding;
use x509_cert::der::{Decode as _, Encode as _, Header, Reader as _, SliceReader, Tag};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAltName};
use x509_cert::name::Name;
use zeroize::{Zeroize as _, Zeroizing};

mod delegate;

// XRootD's values, as its sources (6.2.1, the same in its headers as
// Homebrew installs them) define them: `XrdSecProtocolgsi.hh`,
// `XrdSut/XrdSutAux.hh` and `XrdSecgsiRtag.hh`, at the lines given.

/// The version announced: 10700, the first that signs a digest of the
/// random tags rather than the tags (`XrdSecgsiVERSION`,
/// XrdSecProtocolgsi.hh:69).
pub(super) const VERSION: i32 = 10_700;
/// Servers older than this send their Diffie-Hellman value unsigned
/// (`XrdSecgsiVersDHsigned`, XrdSecProtocolgsi.hh:77).
const VERSION_DH_SIGNED: i32 = 10_400;
/// From this version on, a random tag is signed as a digest
/// (`XrdSecgsiVersRtagHash`, XrdSecProtocolgsi.hh:81).
const VERSION_RTAG_HASH: i32 = 10_700;

// Steps (`kgsiClientSteps`, `kgsiServerSteps`, XrdSecProtocolgsi.hh:94-109:
// `kXGC_certreq = 1000`, then `kXGC_cert` and `kXGC_sigpxy`;
// `kXGS_init = 2000`, then `kXGS_cert` and `kXGS_pxyreq`).
const CLIENT_CERTREQ: i32 = 1000;
const CLIENT_CERT: i32 = 1001;
const CLIENT_SIGPXY: i32 = 1002;
const SERVER_CERT: i32 = 2001;
const SERVER_PXYREQ: i32 = 2002;

// Bucket types (`kXRSBucketTypes`, XrdSutAux.hh:55-83: `kXRS_none = 0`,
// `kXRS_inactive = 1`, `kXRS_cryptomod = 3000`, then one by one, their
// values in comments there: `kXRS_main` 3001, `kXRS_puk` 3004,
// `kXRS_cipher` 3005, `kXRS_rtag` 3006, `kXRS_signed_rtag` 3007,
// `kXRS_user` 3008, `kXRS_message` 3011, `kXRS_version` 3014,
// `kXRS_clnt_opts` 3019, `kXRS_x509` 3022, `kXRS_issuer_hash` 3023,
// `kXRS_x509_req` 3024, `kXRS_cipher_alg` 3025, `kXRS_md_alg` 3026).
const END: u32 = 0;
const INACTIVE: u32 = 1;
const CRYPTOMOD: u32 = 3000;
const MAIN: u32 = 3001;
const PUBLIC_KEY: u32 = 3004;
const CIPHER: u32 = 3005;
const RTAG: u32 = 3006;
const SIGNED_RTAG: u32 = 3007;
const USER: u32 = 3008;
const MESSAGE: u32 = 3011;
const VERSION_BUCKET: u32 = 3014;
const CLIENT_OPTIONS: u32 = 3019;
const X509: u32 = 3022;
const ISSUER_HASH: u32 = 3023;
const X509_REQ: u32 = 3024;
const CIPHER_ALG: u32 = 3025;
const MD_ALG: u32 = 3026;

/// `kOptsCreatePxy` (XrdSecProtocolgsi.hh:120): the client logs in with a
/// proxy (at least two certificates), as XRootD's own client does by
/// default.
const OPTIONS_PROXY: i32 = 128;
/// `kOptsDlgPxy` (XrdSecProtocolgsi.hh:113): the client asks the server to
/// ask for a delegated proxy.
const OPTIONS_DELEGATE: i32 = 1;
/// `kOptsSigReq` (XrdSecProtocolgsi.hh:115): the client accepts to sign a
/// delegated proxy, which a server set to `-dlgpxy:request` then asks for.
const OPTIONS_SIGN_REQUEST: i32 = 4;
/// From this version on, a server takes a user's certificate and key
/// without a proxy (`XrdSecgsiVersCertKey`, XrdSecProtocolgsi.hh:79).
const VERSION_CERT_KEY: i32 = 10_600;
/// The only cipher used for the session key.
const CIPHER_NAME: &str = "aes-128-cbc";
/// The only digest.
const DIGEST_NAME: &str = "sha256";
/// The context of a random tag's digest (`kXRSrtagCtx`,
/// XrdSecgsiRtag.hh:61).
const RTAG_CONTEXT: &[u8] = b"XRD-GSI-RTAG-v1";
/// The length of a random tag (`kXRSrtagLen`, XrdSecgsiRtag.hh:57).
const RTAG_LEN: usize = 8;
/// The characters of a random tag, as `XrdSutRndm::GetRndmTag` draws them
/// (XrdSutRndm.cc:247, "8 chars in [a-zA-Z0-9./]").
const RTAG_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789./";

/// The smallest Diffie-Hellman group accepted, in bits: XRootD's servers
/// use 3072 since 5.4; older ones made 512-bit groups, which give no
/// protection.
const MIN_DH_BITS: u32 = 2048;
/// The largest, which bounds the work a server can ask for.
const MAX_DH_BITS: u32 = 8192;
/// The bits of the client's Diffie-Hellman exponent.
const DH_EXPONENT_BITS: u32 = 512;
/// The most authorities between a certificate and its root.
const MAX_DEPTH: usize = 8;
/// The most certificates read from a proxy file, or files tried for one
/// authority hash (`<hash>.0`, `<hash>.1`, ...).
const MAX_CERTIFICATES: usize = 16;
/// The largest proxy or certificate file read.
const MAX_FILE: u64 = 4 << 20;
/// The largest revocation list read: some national authorities' are
/// tens of MiB.
const MAX_CRL: u64 = 256 << 20;
/// The smallest RSA key trusted in the server's chain.
const MIN_RSA_BITS: u32 = 2048;

// Signature algorithms: RSA with these digests (SHA-1, no longer trusted,
// to name it).
const SHA1_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.5");
const SHA256_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
const SHA384_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
const SHA512_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");
/// The common name, in a subject.
const COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
/// RFC 3820's `ProxyCertInfo`, and the one of the Globus proxies before it.
const PROXY_CERT_INFO: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.1.14");
const PROXY_CERT_INFO_GT3: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.4.1.3536.1.222");
/// `serverAuth` and `anyExtendedKeyUsage`, of the extended key usage.
const SERVER_AUTH: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1");
const ANY_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37.0");
/// The extensions of a certificate understood here: basic constraints, key
/// usage, extended key usage, alternative names, policies, key ids. A
/// critical extension of another kind (name constraints, policy
/// constraints) makes a certificate untrusted, as RFC 5280 says.
const KNOWN_EXTENSIONS: [ObjectIdentifier; 7] = [
    ObjectIdentifier::new_unwrap("2.5.29.19"),
    ObjectIdentifier::new_unwrap("2.5.29.15"),
    ObjectIdentifier::new_unwrap("2.5.29.37"),
    ObjectIdentifier::new_unwrap("2.5.29.17"),
    ObjectIdentifier::new_unwrap("2.5.29.32"),
    ObjectIdentifier::new_unwrap("2.5.29.14"),
    ObjectIdentifier::new_unwrap("2.5.29.35"),
];
/// The extensions of a revocation list understood here: its number and
/// the authority's key id. A delta list (2.5.29.27) is refused by name.
const KNOWN_CRL_EXTENSIONS: [ObjectIdentifier; 2] = [
    ObjectIdentifier::new_unwrap("2.5.29.20"),
    ObjectIdentifier::new_unwrap("2.5.29.35"),
];
const DELTA_CRL: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.27");

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}

fn denied(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

fn random(buf: &mut [u8]) -> io::Result<()> {
    getrandom::fill(buf).map_err(|e| io::Error::other(format!("the system's random numbers: {e}")))
}

/// An `XrdSutBuffer`: a protocol name, a step and buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Buffer {
    pub(super) protocol: String,
    pub(super) step: i32,
    pub(super) buckets: Vec<(u32, Vec<u8>)>,
}

impl Buffer {
    fn new(step: i32) -> Self {
        Self {
            protocol: "gsi".to_owned(),
            step,
            buckets: Vec::new(),
        }
    }

    /// Reads a buffer from the peer. Inactive buckets are dropped, as
    /// XRootD does; a length that goes past the end is an error.
    pub(super) fn parse(bytes: &[u8]) -> io::Result<Self> {
        fn int(rest: &mut &[u8], what: &str) -> io::Result<u32> {
            let (head, tail) = rest
                .split_first_chunk::<4>()
                .ok_or_else(|| invalid(format!("a GSI message cut before its {what}")))?;
            *rest = tail;
            Ok(u32::from_be_bytes(*head))
        }
        // `XrdSecPROTOIDSIZE`: the name and its NUL in 8 bytes.
        let name_len = bytes
            .iter()
            .take(8)
            .position(|&b| b == 0)
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid("a GSI message without a protocol name"))?;
        let protocol = String::from_utf8_lossy(bytes.get(..name_len).unwrap_or_default());
        let mut rest = bytes.get(name_len + 1..).unwrap_or_default();
        let step = int(&mut rest, "step")?.cast_signed();
        let mut buckets = Vec::new();
        loop {
            // XRootD's buffers end with a type 0; one cut right after a
            // bucket is read as ended, as XRootD reads it.
            if rest.is_empty() {
                break;
            }
            let kind = match int(&mut rest, "end")? {
                END => break,
                kind => kind,
            };
            let len = usize::try_from(int(&mut rest, "bucket length")?)
                .map_err(|_| invalid("a GSI bucket too long"))?;
            let data = rest.get(..len).ok_or_else(|| {
                invalid(format!(
                    "a GSI bucket (type {kind}) of {len} bytes, where {} are left",
                    rest.len()
                ))
            })?;
            if kind != INACTIVE {
                buckets.push((kind, data.to_vec()));
            }
            rest = rest.get(len..).unwrap_or_default();
        }
        Ok(Self {
            protocol: protocol.into_owned(),
            step,
            buckets,
        })
    }

    /// The bytes sent to the peer (`XrdSutBuffer::Serialized`).
    pub(super) fn serialize(&self) -> Vec<u8> {
        let mut out = self.protocol.as_bytes().to_vec();
        out.push(0);
        out.extend_from_slice(&self.step.to_be_bytes());
        for (kind, data) in &self.buckets {
            out.extend_from_slice(&kind.to_be_bytes());
            // Buckets are certificates, keys and values of a few KiB.
            let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(data);
        }
        out.extend_from_slice(&END.to_be_bytes());
        out
    }

    pub(super) fn get(&self, kind: u32) -> Option<&[u8]> {
        self.buckets
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, d)| d.as_slice())
    }

    /// The bucket's bytes, or an error that names it.
    fn need(&self, kind: u32, what: &str) -> io::Result<&[u8]> {
        self.get(kind)
            .ok_or_else(|| invalid(format!("the server's GSI answer has no {what}")))
    }

    /// Replaces the bucket of this type, or adds one.
    pub(super) fn set(&mut self, kind: u32, data: Vec<u8>) {
        match self.buckets.iter_mut().find(|(k, _)| *k == kind) {
            Some(slot) => slot.1 = data,
            None => self.buckets.push((kind, data)),
        }
    }

    pub(super) fn remove(&mut self, kind: u32) {
        self.buckets.retain(|(k, _)| *k != kind);
    }
}

/// What a server's `&P=gsi,...` offer says: its version, whether its
/// Diffie-Hellman secrets are padded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Offer {
    pub(super) version: i32,
    pub(super) padded: bool,
}

impl Offer {
    /// Reads the parameters of the offer, such as
    /// `v:10400,c:ssl,ca:4339b4bc|8d7a4b4b`.
    pub(super) fn parse(params: &str) -> io::Result<Self> {
        let field = |name: &str| {
            params
                .split(',')
                .find_map(|f| f.strip_prefix(name).and_then(|f| f.strip_prefix(':')))
        };
        let version = field("v")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .ok_or_else(|| invalid(format!("the server's GSI offer has no version: {params:?}")))?;
        if version < VERSION_DH_SIGNED {
            return Err(unsupported(format!(
                "the server runs GSI version {version}, which does not sign its \
                 Diffie-Hellman values; at least {VERSION_DH_SIGNED} (XRootD 4.6) is required"
            )));
        }
        let modules = field("c").unwrap_or("ssl");
        // `ssl`, or `sslnopad` for a server whose secrets are not padded.
        let padded = match modules.split('|').find(|m| m.starts_with("ssl")) {
            Some("ssl") => true,
            Some("sslnopad") => false,
            _ => {
                return Err(unsupported(format!(
                    "the server's GSI offers the crypto modules {modules:?}; only ssl is supported"
                )));
            }
        };
        Ok(Self { version, padded })
    }
}

/// A certificate, and the bytes it was read from.
#[derive(Clone, Debug)]
struct Cert {
    der: Vec<u8>,
    cert: Certificate,
}

impl Cert {
    fn from_der(der: Vec<u8>) -> io::Result<Self> {
        let cert = Certificate::from_der(&der)
            .map_err(|e| invalid(format!("a certificate that cannot be read: {e}")))?;
        Ok(Self { der, cert })
    }

    fn subject(&self) -> &Name {
        self.cert.tbs_certificate().subject()
    }

    fn issuer(&self) -> &Name {
        self.cert.tbs_certificate().issuer()
    }

    fn self_issued(&self) -> bool {
        self.subject() == self.issuer()
    }

    fn is_ca(&self) -> bool {
        matches!(
            self.cert
                .tbs_certificate()
                .get_extension::<BasicConstraints>(),
            Ok(Some((_, BasicConstraints { ca: true, .. })))
        )
    }

    /// How many authorities may come between this one and a host's or a
    /// user's certificate (`pathLenConstraint`), when it says.
    fn path_len(&self) -> Option<u8> {
        match self
            .cert
            .tbs_certificate()
            .get_extension::<BasicConstraints>()
        {
            Ok(Some((_, constraints))) => constraints.path_len_constraint,
            _ => None,
        }
    }

    /// Whether the certificate's key may sign certificates: its key usage
    /// says so, or it says nothing.
    fn signs_certificates(&self) -> bool {
        match self.cert.tbs_certificate().get_extension::<KeyUsage>() {
            Ok(Some((_, usage))) => usage.key_cert_sign(),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Whether the certificate's key may sign revocation lists.
    fn signs_revocation_lists(&self) -> bool {
        match self.cert.tbs_certificate().get_extension::<KeyUsage>() {
            Ok(Some((_, usage))) => usage.crl_sign(),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Checks that every critical extension is one understood here.
    fn check_critical(&self, whose: &str) -> io::Result<()> {
        let extensions = self.cert.tbs_certificate().extensions();
        for extension in extensions.into_iter().flatten() {
            if extension.critical && !KNOWN_EXTENSIONS.contains(&extension.extn_id) {
                return Err(denied(format!(
                    "{whose} ({}) has a critical extension that is not understood here ({}): \
                     it is not trusted",
                    Shown(self.subject()),
                    extension.extn_id
                )));
            }
        }
        Ok(())
    }

    /// Whether the certificate is an X.509 proxy: it says so (RFC 3820's
    /// `ProxyCertInfo`, or the Globus one before it), or it is a legacy
    /// Globus proxy, named as its issuer with one more `CN=proxy` or
    /// `CN=limited proxy`.
    fn is_proxy(&self) -> bool {
        let extensions = self.cert.tbs_certificate().extensions();
        if extensions
            .into_iter()
            .flatten()
            .any(|e| e.extn_id == PROXY_CERT_INFO || e.extn_id == PROXY_CERT_INFO_GT3)
        {
            return true;
        }
        let subject: Vec<_> = self.subject().iter_rdn().collect();
        let issuer: Vec<_> = self.issuer().iter_rdn().collect();
        let Some((last, head)) = subject.split_last() else {
            return false;
        };
        let legacy_cn = last.iter().count() == 1
            && last.iter().all(|ava| {
                ava.oid == COMMON_NAME
                    && matches!(
                        string_value(ava.value.header().tag(), ava.value.value()).as_deref(),
                        Some("proxy" | "limited proxy")
                    )
            });
        legacy_cn && head == issuer.as_slice()
    }

    fn public_key(&self) -> io::Result<PublicKey> {
        let spki = self
            .cert
            .tbs_certificate()
            .subject_public_key_info()
            .to_der()
            .map_err(|e| invalid(e.to_string()))?;
        PublicKey::from_public_key_der(&spki).map_err(|e| {
            unsupported(format!(
                "the key of {} is not an RSA key that can be used ({e})",
                Shown(self.subject())
            ))
        })
    }

    /// Its key, an RSA key of at least [`MIN_RSA_BITS`] bits.
    fn strong_key(&self, whose: &str) -> io::Result<PublicKey> {
        let key = self.public_key()?;
        let bits = key.n().as_ref().bit_width();
        if bits < MIN_RSA_BITS {
            return Err(denied(format!(
                "{whose} ({}) has a {bits}-bit RSA key; at least {MIN_RSA_BITS} bits are \
                 trusted",
                Shown(self.subject())
            )));
        }
        Ok(key)
    }

    /// When the certificate is valid, or why not.
    fn check_time(&self, now: Duration, whose: &str) -> io::Result<()> {
        let validity = self.cert.tbs_certificate().validity();
        if now < validity.not_before.to_unix_duration() {
            return Err(denied(format!(
                "{whose} ({}) is valid from {} only",
                Shown(self.subject()),
                validity.not_before.to_date_time()
            )));
        }
        if now > validity.not_after.to_unix_duration() {
            return Err(denied(format!(
                "{whose} ({}) expired on {}",
                Shown(self.subject()),
                validity.not_after.to_date_time()
            )));
        }
        Ok(())
    }

    fn pem(&self) -> io::Result<String> {
        x509_cert::der::pem::encode_string("CERTIFICATE", LineEnding::LF, &self.der)
            .map_err(|e| invalid(e.to_string()))
    }

    /// Whether `issuer` signed this certificate.
    fn signed_by(&self, issuer: &PublicKey) -> io::Result<bool> {
        let tbs = signed_part(&self.der)?;
        let signature = self
            .cert
            .signature()
            .as_bytes()
            .ok_or_else(|| invalid("a certificate signature that is not whole bytes"))?;
        verify(
            issuer,
            &self.cert.signature_algorithm().oid,
            tbs,
            signature,
            &format!("the signature of {}", Shown(self.subject())),
        )
    }
}

/// The first element of a signed structure (a certificate, a revocation
/// list), as it was signed: its bytes, not a new encoding.
fn signed_part(der: &[u8]) -> io::Result<&[u8]> {
    fn part(der: &[u8]) -> x509_cert::der::Result<&[u8]> {
        let mut reader = SliceReader::new(der)?;
        // The outer `SEQUENCE`'s header, then its first element.
        Header::decode(&mut reader)?
            .tag()
            .assert_eq(Tag::Sequence)?;
        reader.tlv_bytes()
    }
    part(der).map_err(|e| invalid(e.to_string()))
}

/// A revocation list, version 1 ones too: RFC 5280 makes the version
/// optional, absent for version 1 (as `openssl ca -gencrl` writes a list
/// without extensions), which x509-cert 0.3 requires; it is given as 0
/// (v1) for the reading only, the signature being checked on the bytes
/// as they are.
fn decode_crl(der: &[u8]) -> x509_cert::der::Result<CertificateList> {
    fn with_version(der: &[u8]) -> x509_cert::der::Result<Option<Vec<u8>>> {
        let mut outer = SliceReader::new(der)?;
        Header::decode(&mut outer)?.tag().assert_eq(Tag::Sequence)?;
        let tbs = outer.tlv_bytes()?;
        let rest = outer.read_slice(outer.remaining_len())?;
        let mut inner = SliceReader::new(tbs)?;
        Header::decode(&mut inner)?.tag().assert_eq(Tag::Sequence)?;
        let content = inner.read_slice(inner.remaining_len())?;
        if content.first() != Some(&0x30) {
            return Ok(None);
        }
        let sequence = |content: &[u8]| -> x509_cert::der::Result<Vec<u8>> {
            let mut out = Header::new(Tag::Sequence, content.len().try_into()?).to_der()?;
            out.extend_from_slice(content);
            Ok(out)
        };
        let mut versioned = vec![0x02, 0x01, 0x00];
        versioned.extend_from_slice(content);
        let mut whole = sequence(&versioned)?;
        whole.extend_from_slice(rest);
        sequence(&whole).map(Some)
    }
    CertificateList::from_der(der).or_else(|e| match with_version(der) {
        Ok(Some(versioned)) => CertificateList::from_der(&versioned),
        _ => Err(e),
    })
}

/// Whether `signature` is `key`'s over `data` (RSA, PKCS#1 v1.5).
fn verify(
    key: &PublicKey,
    algorithm: &ObjectIdentifier,
    data: &[u8],
    signature: &[u8],
    what: &str,
) -> io::Result<bool> {
    let ok = match *algorithm {
        SHA1_RSA => {
            return Err(denied(format!(
                "{what} uses RSA with SHA-1, which is no longer trusted; RSA with SHA-256, \
                 SHA-384 or SHA-512 is"
            )));
        }
        SHA256_RSA => key.verify(
            Pkcs1v15Sign::new::<Sha256>(),
            &Sha256::digest(data),
            signature,
        ),
        SHA384_RSA => key.verify(
            Pkcs1v15Sign::new::<Sha384>(),
            &Sha384::digest(data),
            signature,
        ),
        SHA512_RSA => key.verify(
            Pkcs1v15Sign::new::<Sha512>(),
            &Sha512::digest(data),
            signature,
        ),
        other => {
            return Err(unsupported(format!(
                "{what} uses the algorithm {other}; RSA with SHA-256, SHA-384 or SHA-512 is \
                 supported"
            )));
        }
    };
    Ok(ok.is_ok())
}

/// Reads `what` (as "the certificate") at `path`, of at most `limit`
/// bytes; `None` when it does not exist.
fn read_small(path: &Path, what: &str, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("{what} {}: {e}", path.display()),
            ));
        }
    };
    let mut bytes = Vec::new();
    io::Read::read_to_end(
        &mut io::Read::take(file, limit.saturating_add(1)),
        &mut bytes,
    )
    .map_err(|e| io::Error::new(e.kind(), format!("{what} {}: {e}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(invalid(format!(
            "{what} {} is larger than {limit} bytes: is it the right file?",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

/// The PEM blocks of a text: their labels and bytes.
fn pem_blocks(text: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
    const BEGIN: &str = "-----BEGIN ";
    let text = String::from_utf8_lossy(text);
    let mut blocks = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find(BEGIN) {
        let block = rest.get(start..).unwrap_or_default();
        let label_end = block
            .get(BEGIN.len()..)
            .and_then(|b| b.find("-----"))
            .ok_or_else(|| invalid("a PEM block without the end of its first line"))?;
        let label = block
            .get(BEGIN.len()..BEGIN.len() + label_end)
            .unwrap_or_default();
        let end_line = format!("-----END {label}-----");
        let end = block
            .find(&end_line)
            .ok_or_else(|| invalid(format!("a PEM block {label:?} without its END line")))?;
        let whole = block.get(..end + end_line.len()).unwrap_or_default();
        let (found, der) = x509_cert::der::pem::decode_vec(whole.as_bytes())
            .map_err(|e| invalid(format!("a PEM block {label:?} that cannot be read: {e}")))?;
        blocks.push((found.to_owned(), der));
        rest = block.get(end + end_line.len()..).unwrap_or_default();
    }
    Ok(blocks)
}

/// The OpenSSL hash of a name (`X509_NAME_hash`): the first 4 bytes, as a
/// little-endian number, of the SHA-1 of its canonical encoding. Grid
/// authorities are installed as `<hash>.0`, and servers find the
/// authority of a client by it.
pub(super) fn name_hash(name: &Name) -> io::Result<String> {
    let canon = canonical_name(name)?;
    let digest = Sha1::digest(&canon);
    let head = digest
        .first_chunk::<4>()
        .ok_or_else(|| invalid("a short SHA-1"))?;
    Ok(format!("{:08x}", u32::from_le_bytes(*head)))
}

/// OpenSSL's canonical encoding of a name (`x509_name_canon`): each
/// relative name as a DER `SET`, one after the other (no outer
/// `SEQUENCE`), with string values in UTF-8, lower case, without leading,
/// trailing and repeated white space.
fn canonical_name(name: &Name) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for rdn in name.iter_rdn() {
        let mut values = Vec::new();
        for ava in rdn.iter() {
            let oid = ava.oid.to_der().map_err(|e| invalid(e.to_string()))?;
            let value = match canonical_string(ava.value.header().tag(), ava.value.value()) {
                Some(text) => tlv(0x0C, text.as_bytes()),
                None => ava.value.to_der().map_err(|e| invalid(e.to_string()))?,
            };
            values.push(tlv(0x30, &[oid, value].concat()));
        }
        // DER orders the members of a SET by their encodings.
        values.sort();
        out.extend(tlv(0x31, &values.concat()));
    }
    Ok(out)
}

/// A string value of a name, in its canonical form; `None` for a value
/// that is not one of the string types OpenSSL makes canonical.
fn canonical_string(tag: Tag, bytes: &[u8]) -> Option<String> {
    let text = string_value(tag, bytes)?;
    // OpenSSL's `ossl_isspace`: space, \t, \n, \v, \f, \r.
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r');
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.trim_matches(space).chars() {
        if space(c) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c.to_ascii_lowercase());
            in_space = false;
        }
    }
    Some(out)
}

/// A string value of a name as text; `None` for a value that is not one
/// of the string types.
fn string_value(tag: Tag, bytes: &[u8]) -> Option<String> {
    let text: String = match tag {
        Tag::Utf8String => String::from_utf8_lossy(bytes).into_owned(),
        Tag::PrintableString | Tag::Ia5String | Tag::VisibleString | Tag::TeletexString => {
            // One byte per character, as OpenSSL reads them (Latin-1).
            bytes.iter().map(|&b| char::from(b)).collect()
        }
        Tag::BmpString => char::decode_utf16(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c)),
        )
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect(),
        // UniversalString, which `der` has no name for.
        t if t.is_universal() && !t.is_constructed() && t.number().0 == 28 => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| char::from_u32(u32::from_be_bytes(*c)).unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
        _ => return None,
    };
    Some(text)
}

/// A name as people read it in messages, in the order of the
/// certificate (`C=CH, O=Grid, CN=Jane Doe`), values as they are.
struct Shown<'a>(&'a Name);

impl fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for rdn in self.0.iter_rdn() {
            for ava in rdn.iter() {
                if !first {
                    f.write_str(", ")?;
                }
                first = false;
                match short_name(&ava.oid) {
                    Some(key) => f.write_str(key)?,
                    None => write!(f, "{}", ava.oid)?,
                }
                f.write_str("=")?;
                match string_value(ava.value.header().tag(), ava.value.value()) {
                    Some(text) => f.write_str(&text)?,
                    None => f.write_str("#")?,
                }
            }
        }
        Ok(())
    }
}

/// The short names of the attributes found in grid certificates.
fn short_name(oid: &ObjectIdentifier) -> Option<&'static str> {
    const NAMES: [(ObjectIdentifier, &str); 9] = [
        (ObjectIdentifier::new_unwrap("2.5.4.6"), "C"),
        (ObjectIdentifier::new_unwrap("2.5.4.8"), "ST"),
        (ObjectIdentifier::new_unwrap("2.5.4.7"), "L"),
        (ObjectIdentifier::new_unwrap("2.5.4.10"), "O"),
        (ObjectIdentifier::new_unwrap("2.5.4.11"), "OU"),
        (ObjectIdentifier::new_unwrap("2.5.4.3"), "CN"),
        (
            ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.1"),
            "emailAddress",
        ),
        (
            ObjectIdentifier::new_unwrap("0.9.2342.19200300.100.1.25"),
            "DC",
        ),
        (
            ObjectIdentifier::new_unwrap("0.9.2342.19200300.100.1.1"),
            "UID",
        ),
    ];
    NAMES.iter().find(|(o, _)| o == oid).map(|(_, n)| *n)
}

/// A DER element: tag, length, content.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = content.len();
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|&&b| b == 0).count();
        let significant = bytes.get(skip..).unwrap_or_default();
        out.push(0x80 | u8::try_from(significant.len()).unwrap_or(0));
        out.extend_from_slice(significant);
    }
    out.extend_from_slice(content);
    out
}

/// What the user logs in with: a proxy and its certificate chain (the
/// proxy first, then who issued it up to the user's certificate) and the
/// proxy's key; or the user's certificate and key.
pub(super) struct Proxy {
    path: PathBuf,
    chain: Vec<Cert>,
    key: PrivateKey,
    /// The user's own certificate, not a proxy: it is never delegated.
    user_certificate: bool,
}

impl fmt::Debug for Proxy {
    /// The path and the subjects, not the key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy")
            .field("path", &self.path)
            .field(
                "chain",
                &self
                    .chain
                    .iter()
                    .map(|c| Shown(c.subject()).to_string())
                    .collect::<Vec<_>>(),
            )
            .field("user_certificate", &self.user_certificate)
            .finish_non_exhaustive()
    }
}

/// What to do about a credential that cannot be used.
const REMAKE_PROXY: &str = "make a new proxy with voms-proxy-init or grid-proxy-init";
const CHECK_CERT: &str = "check XrootdOptions::x509_cert_and_key";

impl Proxy {
    /// Reads a proxy file (as `voms-proxy-init` and `grid-proxy-init` write
    /// them): certificates and an unencrypted RSA key, in PEM. The file
    /// must be the user's own, readable by no one else.
    pub(super) fn load(path: &Path, now: Duration) -> io::Result<Self> {
        let at =
            |e: io::Error| io::Error::new(e.kind(), format!("the proxy {}: {e}", path.display()));
        let uid = super::xrootd_env::effective_uid();
        let bytes = super::xrootd_env::read_private(path, "the proxy", MAX_FILE, uid)?
            .map(Zeroizing::new)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "the proxy {} (XrootdOptions::x509_proxy) does not exist: make one with \
                         voms-proxy-init or grid-proxy-init",
                        path.display()
                    ),
                )
            })?;
        Self::parse(path, &bytes, now).map_err(at)
    }

    /// Reads a user's certificate (`usercert.pem`: the certificate, and
    /// maybe its authorities) and key (`userkey.pem`, not encrypted, the
    /// user's own and readable by no one else), in PEM.
    pub(super) fn load_cert_and_key(cert: &Path, key: &Path, now: Duration) -> io::Result<Self> {
        let missing = |path: &Path, what: &str| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{what} {} (XrootdOptions::x509_cert_and_key) does not exist",
                    path.display()
                ),
            )
        };
        let certs = read_small(cert, "the certificate", MAX_FILE)?
            .ok_or_else(|| missing(cert, "the certificate"))?;
        let uid = super::xrootd_env::effective_uid();
        let mut bytes = super::xrootd_env::read_private(key, "the key", MAX_FILE, uid)?
            .map(Zeroizing::new)
            .ok_or_else(|| missing(key, "the key"))?;
        bytes.extend_from_slice(b"\n");
        bytes.extend_from_slice(&certs);
        Self::parse_as(cert, &bytes, now, false).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "the certificate {} and key {}: {e}",
                    cert.display(),
                    key.display()
                ),
            )
        })
    }

    fn parse(path: &Path, bytes: &[u8], now: Duration) -> io::Result<Self> {
        Self::parse_as(path, bytes, now, true)
    }

    /// Reads a proxy (`proxy`), or a user's certificate and key.
    #[expect(
        clippy::too_many_lines,
        reason = "the checks of a proxy file, in order"
    )]
    fn parse_as(path: &Path, bytes: &[u8], now: Duration, proxy: bool) -> io::Result<Self> {
        let remedy = if proxy { REMAKE_PROXY } else { CHECK_CERT };
        let passphrase = || {
            if proxy {
                invalid(
                    "the key is encrypted: a proxy's is not (is this the user's key? make a \
                     proxy with voms-proxy-init or grid-proxy-init)",
                )
            } else {
                unsupported(
                    "the key is encrypted with a passphrase, which is not asked for: make a \
                     proxy with voms-proxy-init or grid-proxy-init and log in with it \
                     (XrootdOptions::x509_proxy)",
                )
            }
        };
        // OpenSSL's older encrypted keys say so in a header of the block,
        // which PEM as RFC 7468 has it does not allow: before reading it.
        if String::from_utf8_lossy(bytes).contains("Proc-Type: 4,ENCRYPTED") {
            return Err(passphrase());
        }
        let mut certs = Vec::new();
        let mut key = None;
        for (label, der) in pem_blocks(bytes)? {
            let der = Zeroizing::new(der);
            match label.as_str() {
                "CERTIFICATE" if certs.len() < MAX_CERTIFICATES => {
                    certs.push(Cert::from_der(der.to_vec())?);
                }
                "CERTIFICATE" => {
                    return Err(invalid(format!(
                        "more than {MAX_CERTIFICATES} certificates: is it the right file?"
                    )));
                }
                "RSA PRIVATE KEY" => {
                    key = Some(PrivateKey::from_pkcs1_der(&der).map_err(|e| {
                        invalid(format!("the RSA key cannot be read ({e}): {remedy}"))
                    })?);
                }
                "PRIVATE KEY" => {
                    key = Some(PrivateKey::from_pkcs8_der(&der).map_err(|e| {
                        unsupported(format!(
                            "the key is not an RSA key that can be read ({e}): GSI signs with \
                             RSA keys only, as XRootD does"
                        ))
                    })?);
                }
                "EC PRIVATE KEY" => {
                    return Err(unsupported(
                        "the key is an elliptic-curve key: GSI signs with RSA keys only, as \
                         XRootD does (ask your authority for an RSA certificate)",
                    ));
                }
                "ENCRYPTED PRIVATE KEY" => return Err(passphrase()),
                _ => {}
            }
        }
        let key = key.ok_or_else(|| {
            invalid(if proxy {
                "no private key in the file: a proxy holds its key (make one with \
                 voms-proxy-init or grid-proxy-init)"
            } else {
                "no private key in the key file: give the key (userkey.pem) as \
                 XrootdOptions::x509_cert_and_key's second file"
            })
        })?;
        let public = key.to_public_key();
        // The proxy is the certificate of the key; then each issuer, by
        // name, among the other certificates of the file, each checked by
        // its signature.
        let first = certs
            .iter()
            .position(|c| c.public_key().is_ok_and(|k| k == public))
            .ok_or_else(|| invalid(format!("no certificate of the file is the key's: {remedy}")))?;
        let mut chain = vec![certs.swap_remove(first)];
        while let Some(last) = chain.last() {
            if last.self_issued() {
                break;
            }
            let Some(next) = certs.iter().position(|c| c.subject() == last.issuer()) else {
                break;
            };
            let next = certs.swap_remove(next);
            let signed = next
                .public_key()
                .and_then(|k| last.signed_by(&k))
                .unwrap_or(false);
            if !signed {
                return Err(invalid(format!(
                    "the certificate {} is not signed by the key of {}, which the file holds: \
                     {remedy}",
                    Shown(last.subject()),
                    Shown(next.subject())
                )));
            }
            chain.push(next);
        }
        // A proxy, or proxies of proxies, then the user's certificate.
        let proxies = chain.iter().take_while(|c| c.is_proxy()).count();
        let lead = chain.first().map(|c| Shown(c.subject()).to_string());
        if proxy {
            let user = chain.get(proxies);
            if proxies == 0 || user.is_none_or(|c| c.is_ca() || c.self_issued() || c.is_proxy()) {
                return Err(invalid(match (proxies, lead) {
                    (0, Some(lead)) => format!(
                        "the key's certificate ({lead}) is not a proxy: give a user's \
                         certificate and key with XrootdOptions::x509_cert_and_key"
                    ),
                    _ => format!(
                        "the file holds the proxy without the user's certificate, which issued \
                         it: {REMAKE_PROXY}"
                    ),
                }));
            }
        } else if proxies > 0 || chain.first().is_none_or(|c| c.is_ca() || c.self_issued()) {
            return Err(invalid(format!(
                "the key's certificate ({}) is not a user's: {}",
                lead.unwrap_or_default(),
                if proxies > 0 {
                    "a proxy is given with XrootdOptions::x509_proxy"
                } else {
                    "it is an authority's"
                }
            )));
        }
        let renew = if proxy {
            "renew it with voms-proxy-init or grid-proxy-init"
        } else {
            "renew it with your authority"
        };
        for (i, cert) in chain.iter().enumerate() {
            let whose = if i == 0 {
                "its certificate"
            } else {
                "a certificate of its chain"
            };
            cert.check_time(now, whose)
                .map_err(|e| io::Error::new(e.kind(), format!("{e}: {renew}")))?;
        }
        Ok(Self {
            path: path.to_owned(),
            chain,
            key,
            user_certificate: !proxy,
        })
    }

    /// The certificates sent to the server, the proxy first, without the
    /// authorities (`XrdCryptosslX509ExportChain`).
    fn chain_pem(&self) -> io::Result<Vec<u8>> {
        let mut out = String::new();
        for cert in &self.chain {
            if cert.is_ca() || cert.self_issued() {
                break;
            }
            out.push_str(&cert.pem()?);
        }
        Ok(out.into_bytes())
    }

    /// The hash of the authority that issued the user's certificate, by
    /// which the server finds it.
    fn issuer_hash(&self) -> io::Result<String> {
        // The first authority of the chain when the file holds some
        // (`XrdSecProtocolgsi` sends the lowest), else the issuer of its
        // last certificate; named as the file in the authorities'
        // directory, `<hash>.0`, as XRootD's client names it.
        let name = match self.chain.iter().find(|c| c.is_ca() || c.self_issued()) {
            Some(authority) => authority.subject(),
            None => self
                .chain
                .last()
                .ok_or_else(|| invalid("an empty proxy chain"))?
                .issuer(),
        };
        Ok(format!("{}.0", name_hash(name)?))
    }

    /// The proxy's public key as OpenSSL writes it (`PEM_write_bio_PUBKEY`),
    /// which the server compares with the certificate's.
    fn public_pem(&self) -> io::Result<Vec<u8>> {
        self.key
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .map(String::into_bytes)
            .map_err(|e| invalid(e.to_string()))
    }

    /// `XrdCryptosslRSA::EncryptPrivate`: PKCS#1 v1.5 signatures without a
    /// digest, of pieces of at most the key's size less 11 bytes.
    fn sign(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        let piece = self.key.size().saturating_sub(11).max(1);
        let mut out = Vec::new();
        for chunk in data.chunks(piece) {
            let signed = self
                .key
                .sign_with_rng(
                    &mut getrandom::SysRng,
                    Pkcs1v15Sign::new_unprefixed(),
                    chunk,
                )
                .map_err(|e| io::Error::other(format!("signing with the proxy's key: {e}")))?;
            out.extend(signed);
        }
        Ok(out)
    }
}

/// `XrdCryptosslRSA::DecryptPublic`: what `key`'s owner signed with
/// [`Proxy::sign`]'s scheme, recovered.
fn recover(key: &PublicKey, data: &[u8], what: &str) -> io::Result<Vec<u8>> {
    let size = key.size();
    if size == 0 || data.is_empty() || !data.len().is_multiple_of(size) {
        return Err(invalid(format!(
            "{what}: {} bytes, not a whole number of {size}-byte signatures",
            data.len()
        )));
    }
    let bad = || denied(format!("{what} is not signed by the server's key"));
    let mut out = Vec::new();
    for chunk in data.chunks(size) {
        let c = BoxedUint::from_be_slice(chunk, key.n_bits_precision()).map_err(|_| bad())?;
        if c >= *key.n().as_ref() {
            return Err(bad());
        }
        let m = rsa_encrypt(key, &c).map_err(|_| bad())?;
        let bytes = m.to_be_bytes();
        // The value, in `size` bytes: 00 01 FF.. 00 data.
        let padded = bytes
            .get(bytes.len().saturating_sub(size)..)
            .ok_or_else(bad)?;
        let rest = padded.strip_prefix(&[0, 1]).ok_or_else(bad)?;
        let ones = rest.iter().take_while(|&&b| b == 0xFF).count();
        if ones < 8 {
            return Err(bad());
        }
        let message = rest
            .get(ones..)
            .and_then(|r| r.strip_prefix(&[0]))
            .ok_or_else(bad)?;
        out.extend_from_slice(message);
    }
    Ok(out)
}

/// The trusted authorities: a directory of certificates named by the hash
/// of their subject (`<hash>.0`), and revocation lists (`<hash>.r0`).
#[derive(Debug)]
pub(super) struct Authorities {
    pub(super) dir: PathBuf,
}

impl Authorities {
    /// What to do when the directory lacks an authority, or has an old one.
    fn update(&self) -> String {
        format!(
            "install the grid's authorities (IGTF) in {}, or name another directory with \
             XrootdOptions::x509_cert_dir",
            self.dir.display()
        )
    }

    /// The authorities whose subject is `name`.
    fn named(&self, name: &Name) -> io::Result<(String, Vec<Cert>)> {
        let hash = name_hash(name)?;
        let mut found = Vec::new();
        for i in 0..MAX_CERTIFICATES {
            let path = self.dir.join(format!("{hash}.{i}"));
            let Some(bytes) = read_small(&path, "the authority", MAX_FILE)? else {
                break;
            };
            let bad = |e: io::Error| {
                invalid(format!(
                    "the authority {}: {e}: {}",
                    path.display(),
                    self.update()
                ))
            };
            for (label, der) in pem_blocks(&bytes).map_err(bad)? {
                if label == "CERTIFICATE" {
                    let cert = Cert::from_der(der).map_err(bad)?;
                    if cert.subject() == name {
                        found.push(cert);
                    }
                }
            }
        }
        Ok((hash, found))
    }

    /// Checks the revocation lists of `authority` (`<hash>.r0`, `.r1`...),
    /// when there are some, for `cert`: one of them must be signed by
    /// `authority`, be up to date and complete (not a delta), and not
    /// revoke `cert`.
    fn check_revoked(
        &self,
        authority: &Cert,
        key: &PublicKey,
        cert: &Cert,
        now: Duration,
    ) -> io::Result<()> {
        let hash = name_hash(authority.subject())?;
        let mut unsigned = None;
        for i in 0..MAX_CERTIFICATES {
            let path = self.dir.join(format!("{hash}.r{i}"));
            let Some(der) = read_crl(&path)? else {
                break;
            };
            let what = format!("the revocation list {}", path.display());
            let crl = decode_crl(&der).map_err(|e| {
                invalid(format!(
                    "{what} cannot be read ({e}): update it (fetch-crl), or remove it"
                ))
            })?;
            let signature = crl.signature.as_bytes().ok_or_else(|| {
                invalid(format!(
                    "{what} has a signature that is not whole bytes: update it (fetch-crl), or \
                     remove it"
                ))
            })?;
            // Another authority of the same name (a new key) has its own.
            if crl.tbs_cert_list.issuer != *authority.subject()
                || !verify(
                    key,
                    &crl.signature_algorithm.oid,
                    signed_part(&der)?,
                    signature,
                    &what,
                )?
            {
                unsigned.get_or_insert(what);
                continue;
            }
            if !authority.signs_revocation_lists() {
                return Err(denied(format!(
                    "{what} is signed by {}, whose key may not sign revocation lists (its key \
                     usage): {}",
                    Shown(authority.subject()),
                    self.update()
                )));
            }
            let extensions = crl.tbs_cert_list.crl_extensions.iter().flatten();
            for extension in extensions {
                if extension.extn_id == DELTA_CRL {
                    return Err(denied(format!(
                        "{what} is a delta list, which is not supported: install the complete \
                         list (fetch-crl)"
                    )));
                }
                if extension.critical && !KNOWN_CRL_EXTENSIONS.contains(&extension.extn_id) {
                    return Err(denied(format!(
                        "{what} has a critical extension that is not understood here ({}): \
                         update it (fetch-crl), or remove it",
                        extension.extn_id
                    )));
                }
            }
            let this_update = crl.tbs_cert_list.this_update.to_unix_duration();
            if now < this_update {
                return Err(denied(format!(
                    "{what} is valid from {} only: check the clock, or update it (fetch-crl)",
                    crl.tbs_cert_list.this_update.to_date_time()
                )));
            }
            if let Some(next) = crl.tbs_cert_list.next_update
                && now > next.to_unix_duration()
            {
                return Err(denied(format!(
                    "{what} is out of date (its next update was due on {}): refresh it \
                     (fetch-crl)",
                    next.to_date_time()
                )));
            }
            let serial = cert.cert.tbs_certificate().serial_number();
            let revoked = crl
                .tbs_cert_list
                .revoked_certificates
                .iter()
                .flatten()
                .any(|r| r.serial_number == *serial);
            if revoked {
                return Err(denied(format!(
                    "the certificate of {} is revoked ({what}): it is not trusted",
                    Shown(cert.subject())
                )));
            }
            return Ok(());
        }
        match unsigned {
            Some(what) => Err(denied(format!(
                "{what} is not signed by {}: update it (fetch-crl), or remove it",
                Shown(authority.subject())
            ))),
            None => Ok(()),
        }
    }

    /// Checks that `cert` is issued, through authorities of the directory,
    /// by a root of it, that each is valid now, may sign certificates,
    /// signs with SHA-2 and a key of at least 2048 bits, has no critical
    /// extension not understood here, and has not revoked the one below;
    /// the key of `cert`.
    fn verify(&self, cert: &Cert, now: Duration) -> io::Result<PublicKey> {
        let key = cert.strong_key("the server's certificate")?;
        let mut current = cert.clone();
        for below in 0..MAX_DEPTH {
            let (hash, candidates) = self.named(current.issuer())?;
            if candidates.is_empty() {
                return Err(denied(format!(
                    "{} is issued by {}, which is not a trusted authority: {} has no {hash}.0 \
                     ({})",
                    Shown(current.subject()),
                    Shown(current.issuer()),
                    self.dir.display(),
                    self.update()
                )));
            }
            // The first that signed it; one with a key that is not RSA is
            // passed over.
            let mut issuer = None;
            let mut not_rsa = None;
            for candidate in candidates {
                let candidate_key = match candidate.public_key() {
                    Ok(k) => k,
                    Err(e) => {
                        not_rsa.get_or_insert(e);
                        continue;
                    }
                };
                if current.signed_by(&candidate_key)? {
                    issuer = Some((candidate, candidate_key));
                    break;
                }
            }
            let Some((issuer, issuer_key)) = issuer else {
                return Err(not_rsa.unwrap_or_else(|| {
                    denied(format!(
                        "the signature of {} does not check with the key of {} in {}",
                        Shown(current.subject()),
                        Shown(current.issuer()),
                        self.dir.display()
                    ))
                }));
            };
            let in_dir = format!("the authority in {}", self.dir.display());
            if !issuer.is_ca() {
                return Err(denied(format!(
                    "{} in {} is not a certificate authority",
                    Shown(issuer.subject()),
                    self.dir.display()
                )));
            }
            if !issuer.signs_certificates() {
                return Err(denied(format!(
                    "{} in {} may not sign certificates (its key usage)",
                    Shown(issuer.subject()),
                    self.dir.display()
                )));
            }
            // `below` authorities between it and the certificate checked.
            if issuer.path_len().is_some_and(|n| below > usize::from(n)) {
                return Err(denied(format!(
                    "{} in {} allows fewer authorities below it than the chain of {} has",
                    Shown(issuer.subject()),
                    self.dir.display(),
                    Shown(cert.subject())
                )));
            }
            issuer.check_critical(&in_dir)?;
            issuer.strong_key(&in_dir)?;
            issuer
                .check_time(now, &in_dir)
                .map_err(|e| io::Error::new(e.kind(), format!("{e}: {}", self.update())))?;
            self.check_revoked(&issuer, &issuer_key, &current, now)?;
            if issuer.self_issued() {
                return Ok(key);
            }
            current = issuer;
        }
        Err(denied(format!(
            "the certificate of {} is more than {MAX_DEPTH} authorities from a root",
            Shown(cert.subject())
        )))
    }
}

/// The DER of a revocation list file (PEM or DER), or `None` if there is
/// none.
fn read_crl(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let Some(bytes) = read_small(path, "the revocation list", MAX_CRL)? else {
        return Ok(None);
    };
    if !bytes.starts_with(b"-----") {
        return Ok(Some(bytes));
    }
    let bad = |e: String| {
        invalid(format!(
            "the revocation list {}: {e}: update it (fetch-crl), or remove it",
            path.display()
        ))
    };
    pem_blocks(&bytes)
        .map_err(|e| bad(e.to_string()))?
        .into_iter()
        .find(|(label, _)| label == "X509 CRL")
        .map(|(_, der)| Some(der))
        .ok_or_else(|| bad("no X509 CRL in it".to_owned()))
}

/// Whether a certificate's name (`*.cern.ch`, `eos.cern.ch`) is `host`'s:
/// without regard to case or a final dot; a wildcard stands for one label,
/// the first, of a name of at least three (`*.ch` matches nothing), and
/// never for an address.
fn host_matches(pattern: &str, host: &str) -> bool {
    let tidy = |s: &str| s.trim_end_matches('.').to_ascii_lowercase();
    let (pattern, host) = (tidy(pattern), tidy(host));
    match pattern.strip_prefix("*.") {
        Some(domain) => {
            domain.contains('.')
                && host.parse::<std::net::IpAddr>().is_err()
                && host
                    .split_once('.')
                    .is_some_and(|(label, rest)| !label.is_empty() && rest == domain)
        }
        None => !pattern.is_empty() && pattern == host,
    }
}

/// Checks that the server's certificate is a host's: it names `host` in its
/// alternative names when it has some (names or addresses), else in its
/// first common name, which XRootD writes `[*/]host` (as
/// `XrdSecProtocolgsi` without `TrustDNS`); its extended key usage, if it
/// has one, allows a server; its key usage, if it has one, allows signing.
fn check_host(cert: &Cert, host: &str) -> io::Result<()> {
    let whose = format!("the server's certificate ({})", Shown(cert.subject()));
    let tbs = cert.cert.tbs_certificate();
    match tbs.get_extension::<ExtendedKeyUsage>() {
        Ok(None) => {}
        Ok(Some((_, ExtendedKeyUsage(usages))))
            if usages
                .iter()
                .any(|u| *u == SERVER_AUTH || *u == ANY_KEY_USAGE) => {}
        Ok(Some(_)) => {
            return Err(denied(format!(
                "{whose} is not a server's: its extended key usage has no serverAuth"
            )));
        }
        Err(e) => {
            return Err(invalid(format!(
                "{whose} has an extended key usage that cannot be read ({e})"
            )));
        }
    }
    match tbs.get_extension::<KeyUsage>() {
        Ok(None) => {}
        Ok(Some((_, usage))) if usage.digital_signature() => {}
        Ok(Some(_)) => {
            return Err(denied(format!(
                "{whose} may not sign (its key usage has no digitalSignature)"
            )));
        }
        Err(e) => {
            return Err(invalid(format!(
                "{whose} has a key usage that cannot be read ({e})"
            )));
        }
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let address = host.parse::<std::net::IpAddr>().ok();
    let mut names = Vec::new();
    let mut matched = false;
    let alternatives = tbs.get_extension::<SubjectAltName>().map_err(|e| {
        invalid(format!(
            "{whose} has alternative names that cannot be read ({e})"
        ))
    })?;
    let mut has_alternatives = false;
    for name in alternatives.iter().flat_map(|(_, SubjectAltName(g))| g) {
        match name {
            GeneralName::DnsName(dns) => {
                has_alternatives = true;
                matched |= host_matches(dns.as_str(), host);
                names.push(dns.to_string());
            }
            GeneralName::IpAddress(ip) => {
                has_alternatives = true;
                let bytes = ip.as_bytes();
                let ip = match bytes.len() {
                    4 => <[u8; 4]>::try_from(bytes).ok().map(std::net::IpAddr::from),
                    16 => <[u8; 16]>::try_from(bytes).ok().map(std::net::IpAddr::from),
                    _ => None,
                };
                if let Some(ip) = ip {
                    matched |= Some(ip) == address;
                    names.push(ip.to_string());
                }
            }
            _ => {}
        }
    }
    if !has_alternatives {
        let cn = cert.subject().iter().find(|a| a.oid == COMMON_NAME);
        if let Some(cn) = cn.and_then(|a| canonical_string(a.value.header().tag(), a.value.value()))
        {
            // `host/eos.cern.ch`: the part after the service.
            let name = cn
                .split_once('/')
                .map_or(cn.as_str(), |(_, h)| h)
                .to_owned();
            matched |= host_matches(&name, host);
            names.push(name);
        }
    }
    if matched {
        return Ok(());
    }
    Err(denied(format!(
        "{whose} is not for {host}: it names {}; open the file by a name the certificate holds",
        if names.is_empty() {
            "no host".to_owned()
        } else {
            names.join(", ")
        }
    )))
}

/// The server's Diffie-Hellman offer: its parameters, as text to send
/// back, the prime, the generator and its public value.
struct DhOffer {
    params_text: Vec<u8>,
    p: BoxedUint,
    g: BoxedUint,
    public: BoxedUint,
}

impl DhOffer {
    /// Reads `-----BEGIN DH PARAMETERS-----...---BPUB---<hex>---EPUB---`
    /// (`XrdCryptosslCipher::Public`).
    fn parse(text: &[u8]) -> io::Result<Self> {
        let find = |needle: &[u8]| text.windows(needle.len()).position(|w| w == needle);
        let (Some(begin), Some(end)) = (find(b"---BPUB---"), find(b"---EPUB---")) else {
            return Err(invalid(
                "the server's Diffie-Hellman value has no ---BPUB--- part",
            ));
        };
        let hex = text.get(begin + 10..end).unwrap_or_default();
        let blocks = pem_blocks(text.get(..begin).unwrap_or_default())?;
        let der = blocks
            .iter()
            .find(|(label, _)| label == "DH PARAMETERS")
            .map(|(_, der)| der)
            .ok_or_else(|| invalid("the server's Diffie-Hellman value has no DH PARAMETERS"))?;
        // PKCS #3: SEQUENCE { prime, base, [privateValueLength] }.
        let mut reader = SliceReader::new(der).map_err(|e| invalid(e.to_string()))?;
        let (p, g) = reader
            .sequence(|r| {
                let p = UintRef::decode(r)?;
                let g = UintRef::decode(r)?;
                while !r.is_finished() {
                    r.tlv_bytes()?;
                }
                Ok::<_, x509_cert::der::Error>((p.as_bytes().to_vec(), g.as_bytes().to_vec()))
            })
            .map_err(|e| invalid(format!("the server's DH PARAMETERS cannot be read: {e}")))?;
        // The prime's bits, from its first byte that is not zero.
        let zeros = p.iter().take_while(|&&b| b == 0).count();
        let p = p.get(zeros..).unwrap_or_default().to_vec();
        let top = p.first().map_or(0, |b| 8 - b.leading_zeros());
        let bits = u32::try_from(p.len().saturating_sub(1).saturating_mul(8))
            .unwrap_or(u32::MAX)
            .saturating_add(top);
        if !(MIN_DH_BITS..=MAX_DH_BITS).contains(&bits) {
            return Err(unsupported(format!(
                "the server's Diffie-Hellman group has a {bits}-bit prime; \
                 {MIN_DH_BITS} to {MAX_DH_BITS} bits are accepted"
            )));
        }
        let precision = u32::try_from(p.len().saturating_mul(8))
            .unwrap_or(u32::MAX)
            .next_multiple_of(64);
        let number = |bytes: &[u8]| {
            BoxedUint::from_be_slice(bytes, precision)
                .map_err(|_| invalid("a Diffie-Hellman number larger than its prime"))
        };
        let public = hex_number(hex)?;
        if public.len() > p.len() {
            return Err(invalid(
                "the server's Diffie-Hellman value is larger than its prime",
            ));
        }
        Ok(Self {
            // Written anew, never the server's bytes: what is sent back is
            // signed with the proxy's key, raw, and bytes of the server's
            // choosing would make that signature one over anything.
            params_text: params_pem(&p, &g)?,
            p: number(&p)?,
            g: number(&g)?,
            public: number(&public)?,
        })
    }
}

/// Diffie-Hellman parameters as OpenSSL writes them
/// (`PEM_write_bio_DHparams`): PKCS #3 `SEQUENCE { prime, base }` in PEM.
fn params_pem(p: &[u8], g: &[u8]) -> io::Result<Vec<u8>> {
    let integer = |bytes: &[u8]| {
        let zeros = bytes.iter().take_while(|&&b| b == 0).count();
        let bytes = bytes.get(zeros..).unwrap_or_default();
        let mut content = Vec::with_capacity(bytes.len() + 1);
        if bytes.first().is_none_or(|&b| b & 0x80 != 0) {
            content.push(0);
        }
        content.extend_from_slice(bytes);
        tlv(0x02, &content)
    };
    let der = tlv(0x30, &[integer(p), integer(g)].concat());
    x509_cert::der::pem::encode_string("DH PARAMETERS", LineEnding::LF, &der)
        .map(String::into_bytes)
        .map_err(|e| invalid(e.to_string()))
}

/// The bytes of a hexadecimal number (`BN_bn2hex`).
fn hex_number(hex: &[u8]) -> io::Result<Vec<u8>> {
    let digit = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
            .ok_or_else(|| invalid("a Diffie-Hellman value that is not hexadecimal"))
    };
    if hex.is_empty() {
        return Err(invalid("an empty Diffie-Hellman value"));
    }
    let mut out = Vec::with_capacity(hex.len() / 2 + 1);
    let (head, rest) = hex.split_at(hex.len() % 2);
    if let Some(&c) = head.first() {
        out.push(digit(c)?);
    }
    for &[high, low] in rest.as_chunks::<2>().0 {
        out.push(digit(high)? << 4 | digit(low)?);
    }
    Ok(out)
}

/// The client's side of the Diffie-Hellman agreement: its public value,
/// as text to send, and the session key.
struct Agreement {
    text: Vec<u8>,
    /// Wiped when dropped.
    key: Zeroizing<[u8; 16]>,
}

/// `XrdCryptosslCipher` with a peer's public part: a key of our own in
/// the server's group, and the secret (padded to the prime's length or
/// not), of which the first 16 bytes are the AES-128 key.
fn agree(offer: &DhOffer, padded: bool, exponent: &[u8]) -> io::Result<Agreement> {
    let p = Odd::new(offer.p.clone())
        .into_option()
        .ok_or_else(|| invalid("the server's Diffie-Hellman prime is even"))?;
    let one = BoxedUint::one_with_precision(offer.p.bits_precision());
    let p_minus_one = offer.p.wrapping_sub(&one);
    // Values in 2..p-2: 0, 1 and p-1 give away the secret.
    let in_range = |v: &BoxedUint| v > &one && v < &p_minus_one;
    if !in_range(&offer.g) || !in_range(&offer.public) {
        return Err(invalid(
            "the server's Diffie-Hellman generator or value is out of range",
        ));
    }
    let params = BoxedMontyParams::new_vartime(p);
    let mut x = BoxedUint::from_be_slice(exponent, offer.p.bits_precision())
        .map_err(|_| invalid("a Diffie-Hellman exponent too long"))?;
    let ours = BoxedMontyForm::new(offer.g.clone(), &params)
        .pow_bounded_exp(&x, DH_EXPONENT_BITS)
        .retrieve();
    let mut secret = BoxedMontyForm::new(offer.public.clone(), &params)
        .pow_bounded_exp(&x, DH_EXPONENT_BITS)
        .retrieve();
    x.zeroize();
    // A group that is not one (a prime that is not) can give these.
    if !in_range(&ours) || !in_range(&secret) {
        secret.zeroize();
        return Err(invalid(
            "the Diffie-Hellman values are degenerate: the server's group is not a good one",
        ));
    }
    let size = offer.p.bit_width().div_ceil(8);
    let size = usize::try_from(size).map_err(|_| invalid("a prime too long"))?;
    let full = Zeroizing::new(secret.to_be_bytes());
    secret.zeroize();
    let full = full
        .get(full.len().saturating_sub(size)..)
        .unwrap_or_default();
    let secret = if padded {
        full
    } else {
        let zeros = full.iter().take_while(|&&b| b == 0).count();
        full.get(zeros..).unwrap_or_default()
    };
    let key = Zeroizing::new(
        secret
            .first_chunk::<16>()
            .copied()
            .ok_or_else(|| invalid("a Diffie-Hellman secret shorter than a key"))?,
    );
    let mut text = offer.params_text.clone();
    text.extend_from_slice(b"---BPUB---");
    let mut hex = String::new();
    for b in &ours.to_be_bytes() {
        let _ = write!(hex, "{b:02X}");
    }
    text.extend_from_slice(hex.trim_start_matches('0').as_bytes());
    text.extend_from_slice(b"---EPUB---");
    Ok(Agreement { text, key })
}

/// `XrdCryptoCipher::Encrypt` with an IV: the IV, then the data in
/// AES-128-CBC with PKCS #7 padding.
fn encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = iv.to_vec();
    out.extend(
        cbc::Encryptor::<aes::Aes128>::new(key.into(), iv.into()).encrypt_padded_vec::<Pkcs7>(data),
    );
    out
}

/// `XrdCryptoCipher::Decrypt` with an IV: the data after the IV, in
/// AES-128-CBC with PKCS #7 padding.
fn decrypt(key: &[u8; 16], data: &[u8], what: &str) -> io::Result<Vec<u8>> {
    let (iv, body) = data
        .split_first_chunk::<16>()
        .ok_or_else(|| invalid(format!("{what} is shorter than its IV")))?;
    cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into())
        .decrypt_padded_vec::<Pkcs7>(body)
        .map_err(|_| denied(format!("{what} does not decrypt with the session key")))
}

/// The session key a GSI login agreed on (AES-128-CBC), which signs
/// requests (`XrdSecProtocolgsi::Encrypt`). Wiped when dropped.
pub(super) struct SessionKey(Zeroizing<[u8; 16]>);

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey(..)")
    }
}

impl SessionKey {
    /// `data` encrypted with a new random IV, the IV first.
    pub(super) fn encrypt(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        let mut iv = [0u8; 16];
        random(&mut iv)?;
        Ok(encrypt(&self.0, &iv, data))
    }
}

/// What is signed of a random tag: from version 10700 on, the digest
/// `SHA-256(context || tag)`, before it the tag (`XrdSecgsiRtagDigest`).
fn rtag_signed_value(tag: &[u8], version: i32) -> Vec<u8> {
    if version >= VERSION_RTAG_HASH {
        Sha256::new()
            .chain_update(RTAG_CONTEXT)
            .chain_update(tag)
            .finalize()
            .to_vec()
    } else {
        tag.to_vec()
    }
}

/// A new random tag: 8 characters of `[a-zA-Z0-9./]`.
fn new_rtag() -> io::Result<Vec<u8>> {
    let mut bytes = [0u8; RTAG_LEN];
    random(&mut bytes)?;
    Ok(rtag_from(bytes))
}

/// The tag of 8 random bytes: each byte's low 6 bits pick one of the 64
/// characters, so each is as likely.
fn rtag_from(bytes: [u8; RTAG_LEN]) -> Vec<u8> {
    bytes
        .iter()
        .map(|&b| RTAG_CHARS.get(usize::from(b % 64)).copied().unwrap_or(b'.'))
        .collect()
}

/// What the login agreed on once the server's certificate checked: the
/// session key, the server's key, and the random tag the client sent last,
/// which the server signs if it goes on (`kXGS_pxyreq`).
struct Session {
    key: SessionKey,
    server_key: PublicKey,
    rtag: Vec<u8>,
}

/// The client's state between the messages it sends.
pub(super) struct Handshake {
    host: String,
    user: Option<String>,
    offer: Offer,
    proxy: Proxy,
    authorities: Authorities,
    now: Duration,
    /// Whether the client signs a delegated proxy if the server asks.
    delegate: bool,
    /// The random tag sent, which the server must sign.
    rtag: Vec<u8>,
    /// Once the server's certificate checked.
    session: Option<Session>,
}

impl fmt::Debug for Handshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handshake")
            .field("host", &self.host)
            .field("offer", &self.offer)
            .field("proxy", &self.proxy)
            .field("delegate", &self.delegate)
            .finish_non_exhaustive()
    }
}

/// How the client logs in, beyond its credentials: to which host, as
/// whom, and whether it delegates its proxy when the server asks.
#[derive(Clone, Debug)]
pub(super) struct Login<'a> {
    pub(super) host: &'a str,
    pub(super) user: Option<&'a str>,
    pub(super) delegate: bool,
}

impl Handshake {
    /// The first message (`kXGC_certreq`), for a server that offers
    /// `offer`.
    pub(super) fn start(
        login: &Login<'_>,
        offer: Offer,
        proxy: Proxy,
        authorities: Authorities,
    ) -> io::Result<(Self, Vec<u8>)> {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        Self::start_with(login, offer, proxy, authorities, new_rtag()?, now)
    }

    /// [`start`](Self::start) with the tag and the time given.
    fn start_with(
        login: &Login<'_>,
        offer: Offer,
        proxy: Proxy,
        authorities: Authorities,
        rtag: Vec<u8>,
        now: Duration,
    ) -> io::Result<(Self, Vec<u8>)> {
        if proxy.user_certificate && offer.version < VERSION_CERT_KEY {
            return Err(unsupported(format!(
                "the server runs GSI version {}, which takes proxies only (a certificate and \
                 key from {VERSION_CERT_KEY}): log in with a proxy (XrootdOptions::x509_proxy)",
                offer.version
            )));
        }
        let mut main = Buffer::new(CLIENT_CERTREQ);
        main.set(RTAG, rtag.clone());
        let mut out = Buffer::new(CLIENT_CERTREQ);
        let module = if offer.padded { "ssl" } else { "sslnopad" };
        out.set(CRYPTOMOD, module.as_bytes().to_vec());
        out.set(VERSION_BUCKET, VERSION.to_be_bytes().to_vec());
        out.set(ISSUER_HASH, proxy.issuer_hash()?.into_bytes());
        let mut options = if proxy.user_certificate {
            0
        } else {
            OPTIONS_PROXY
        };
        // Only a proxy is delegated: a proxy signed by the user's own
        // certificate would last as long as it.
        if login.delegate && !proxy.user_certificate {
            options |= OPTIONS_DELEGATE | OPTIONS_SIGN_REQUEST;
        }
        out.set(CLIENT_OPTIONS, options.to_be_bytes().to_vec());
        out.set(MAIN, main.serialize());
        let handshake = Self {
            host: login.host.to_owned(),
            user: login.user.map(str::to_owned),
            offer,
            proxy,
            authorities,
            now,
            delegate: login.delegate,
            rtag,
            session: None,
        };
        Ok((handshake, out.serialize()))
    }

    /// The second message (`kXGC_cert`), in answer to the server's
    /// `kXGS_cert`; the server's certificate and signatures are checked
    /// first.
    pub(super) fn answer(&mut self, server: &[u8]) -> io::Result<Vec<u8>> {
        let mut iv = [0u8; 16];
        random(&mut iv)?;
        let mut exponent = Zeroizing::new([0u8; 64]);
        random(exponent.as_mut())?;
        self.answer_with(server, &iv, exponent.as_ref())
    }

    fn answer_with(
        &mut self,
        server: &[u8],
        iv: &[u8; 16],
        exponent: &[u8],
    ) -> io::Result<Vec<u8>> {
        let mut global = Buffer::parse(server)?;
        if global.protocol != "gsi" {
            return Err(invalid(format!(
                "the server answers the GSI login with protocol {:?}",
                global.protocol
            )));
        }
        if global.step != SERVER_CERT {
            return Err(invalid(format!(
                "the server's GSI answer is step {}, where {SERVER_CERT} (kXGS_cert) was \
                 expected",
                global.step
            )));
        }
        let ciphers =
            String::from_utf8_lossy(global.need(CIPHER_ALG, "list of ciphers")?).into_owned();
        if !ciphers.split(':').any(|c| c == CIPHER_NAME) {
            return Err(unsupported(format!(
                "the server's GSI ciphers are {ciphers:?}; only {CIPHER_NAME} is supported"
            )));
        }
        if let Some(digests) = global.get(MD_ALG) {
            let digests = String::from_utf8_lossy(digests);
            if !digests.split(':').any(|d| d == DIGEST_NAME) {
                return Err(unsupported(format!(
                    "the server's GSI digests are {digests:?}; only {DIGEST_NAME} is supported"
                )));
            }
        }

        // The server's certificate, checked before anything it signed.
        let certs: Vec<Cert> = pem_blocks(global.need(X509, "certificate")?)?
            .into_iter()
            .filter(|(label, _)| label == "CERTIFICATE")
            .map(|(_, der)| Cert::from_der(der))
            .collect::<io::Result<_>>()?;
        let [server_cert] = certs.as_slice() else {
            return Err(invalid(format!(
                "the server sends {} certificates; XRootD sends its own only",
                certs.len()
            )));
        };
        if server_cert.is_ca() || server_cert.self_issued() {
            return Err(denied(format!(
                "the server's certificate ({}) is an authority's, not a host's",
                Shown(server_cert.subject())
            )));
        }
        server_cert
            .check_time(self.now, "the server's certificate")
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "{e}: check this computer's clock, or tell the server's administrators"
                    ),
                )
            })?;
        server_cert.check_critical("the server's certificate")?;
        check_host(server_cert, &self.host)?;
        let server_key = self.authorities.verify(server_cert, self.now)?;

        let dh = recover(
            &server_key,
            global.need(CIPHER, "Diffie-Hellman value")?,
            "the server's Diffie-Hellman value",
        )?;
        let agreement = agree(&DhOffer::parse(&dh)?, self.offer.padded, exponent)?;

        // The server's main buffer: our tag signed, and one to sign.
        let mut main = Buffer::parse(global.need(MAIN, "main buffer")?)?;
        self.check_signed_rtag(&main, &self.rtag, &server_key)?;
        main.remove(SIGNED_RTAG);
        self.sign_rtag(&mut main)?;
        main.remove(MESSAGE);
        main.set(X509, self.proxy.chain_pem()?);
        if let Some(user) = &self.user {
            main.set(USER, user.as_bytes().to_vec());
        }
        let rtag = new_rtag()?;
        main.set(RTAG, rtag.clone());
        main.step = CLIENT_CERT;

        global.remove(X509);
        global.remove(CIPHER);
        global.set(CIPHER_ALG, format!("{CIPHER_NAME}#16").into_bytes());
        global.set(MD_ALG, DIGEST_NAME.as_bytes().to_vec());
        global.set(
            MAIN,
            encrypt(&agreement.key, iv, &Zeroizing::new(main.serialize())),
        );
        global.set(CIPHER, self.proxy.sign(&agreement.text)?);
        global.set(PUBLIC_KEY, self.proxy.public_pem()?);
        global.step = CLIENT_CERT;
        self.session = Some(Session {
            key: SessionKey(agreement.key),
            server_key,
            rtag,
        });
        Ok(global.serialize())
    }

    /// Checks that `main` holds `rtag` signed by `server_key`
    /// (`CheckRtag`).
    fn check_signed_rtag(
        &self,
        main: &Buffer,
        rtag: &[u8],
        server_key: &PublicKey,
    ) -> io::Result<()> {
        let signed = main
            .get(SIGNED_RTAG)
            .ok_or_else(|| invalid("the server's GSI answer does not sign the client's tag"))?;
        let recovered = recover(server_key, signed, "the client's random tag")?;
        if recovered != rtag_signed_value(rtag, self.offer.version) {
            return Err(denied(
                "the server signs another random tag than the client's: not the server's key",
            ));
        }
        Ok(())
    }

    /// Signs the server's random tag in `main`, if it sent one, in its
    /// place (`AddSerialized`).
    fn sign_rtag(&self, main: &mut Buffer) -> io::Result<()> {
        if let Some(tag) = main.get(RTAG) {
            // Only a tag can be signed. A value of the server's choosing,
            // signed without a digest (before version 10700, which a server
            // may claim), could be a signature of anything: its length is
            // what guards that, as no `DigestInfo` fits in 8 bytes. Its
            // characters are checked too, as XRootD draws them.
            if tag.len() != RTAG_LEN || !tag.iter().all(|b| RTAG_CHARS.contains(b)) {
                return Err(invalid(
                    "the server's random tag is not 8 characters of [a-zA-Z0-9./]",
                ));
            }
            let signed = self
                .proxy
                .sign(&rtag_signed_value(tag, self.offer.version))?;
            main.remove(RTAG);
            main.set(SIGNED_RTAG, signed);
        }
        Ok(())
    }

    /// The answer to a server that goes on after the client's certificate,
    /// where the login was to end: to `kXGS_pxyreq`, the delegated proxy
    /// (`kXGC_sigpxy`) if the client allows it.
    pub(super) fn after_certificate(&self, answer: &[u8]) -> io::Result<Vec<u8>> {
        let mut iv = [0u8; 16];
        random(&mut iv)?;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        self.after_certificate_with(answer, &iv, now)
    }

    fn after_certificate_with(
        &self,
        answer: &[u8],
        iv: &[u8; 16],
        now: Duration,
    ) -> io::Result<Vec<u8>> {
        let mut global = Buffer::parse(answer)?;
        if global.step != SERVER_PXYREQ {
            return Err(invalid(format!(
                "the server's GSI answer to the client's certificate is step {}, where the \
                 login was to end",
                global.step
            )));
        }
        if !self.delegate {
            return Err(unsupported(
                "the server asks for a delegated proxy (kXGS_pxyreq), which is given only when \
                 allowed: allow it with XrootdOptions::delegate_proxy(true) if the server is \
                 to act as you",
            ));
        }
        if self.proxy.user_certificate {
            return Err(unsupported(
                "the server asks for a delegated proxy (kXGS_pxyreq), and the login is by a \
                 certificate and key, which are not delegated: log in with a proxy \
                 (XrootdOptions::x509_proxy) to delegate it",
            ));
        }
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| invalid("the server asks for a delegated proxy before the login"))?;
        let what = "the server's request for a delegated proxy";
        let main = Zeroizing::new(decrypt(
            &session.key.0,
            global.need(MAIN, "main buffer")?,
            what,
        )?);
        let mut main = Buffer::parse(&main)?;
        self.check_signed_rtag(&main, &session.rtag, &session.server_key)?;
        main.remove(SIGNED_RTAG);
        self.sign_rtag(&mut main)?;
        let request = main
            .get(X509_REQ)
            .ok_or_else(|| invalid(format!("{what} holds no certificate request")))?;
        let delegated = delegate::sign_request(&self.proxy, request, now)?;
        main.remove(X509_REQ);
        main.remove(MESSAGE);
        main.set(X509, delegated);
        if let Some(user) = &self.user {
            main.set(USER, user.as_bytes().to_vec());
        }
        main.step = CLIENT_SIGPXY;
        global.set(
            MAIN,
            encrypt(&session.key.0, iv, &Zeroizing::new(main.serialize())),
        );
        global.step = CLIENT_SIGPXY;
        Ok(global.serialize())
    }

    /// The session key, once the login is done.
    pub(super) fn into_key(self) -> io::Result<SessionKey> {
        self.session
            .map(|s| s.key)
            .ok_or_else(|| invalid("the GSI login ended before the server's certificate"))
    }
}

/// The directory of trusted authorities given, which must be one.
pub(super) fn authorities(given: Option<&Path>) -> io::Result<Authorities> {
    let Some(dir) = given else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "no directory of trusted authorities was given: name it with \
                 XrootdOptions::x509_cert_dir, or install the grid's (IGTF) in {} and start \
                 from XrootdOptions::from_env()",
                super::xrootd_env::GRID_CERTIFICATES
            ),
        ));
    };
    super::xrootd_env::check_dir(
        dir,
        "XrootdOptions::x509_cert_dir",
        "name one that is there",
    )?;
    Ok(Authorities {
        dir: dir.to_owned(),
    })
}

/// What reads a server's bytes, and a proxy file's, for the fuzz target
/// `xrootd_responses`.
#[cfg(feature = "_fuzz")]
pub(super) fn fuzz_parsers(data: &[u8]) {
    let _ = Buffer::parse(data);
    let _ = Offer::parse(&String::from_utf8_lossy(data));
    let _ = DhOffer::parse(data);
    let _ = Proxy::parse(Path::new("fuzz"), data, Duration::ZERO);
    let _ = Cert::from_der(data.to_vec()).map(|c| check_host(&c, "h"));
}

/// The fuzz target `gsi_answer`: what the client makes of a server's
/// answer to its first message, with the proxy and the authorities of the
/// recorded exchange (`tests/data/gsi/xrootd-6.2.1`), then of its answer
/// to the second (a request for a delegated proxy).
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_answer(data: &[u8]) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/xrootd-6.2.1");
    let now = Duration::from_hours(500_000);
    let Ok(pem) = std::fs::read(dir.join("proxy.pem")) else {
        return;
    };
    let (Ok(proxy), Ok(offer)) = (Proxy::parse(&dir, &pem, now), Offer::parse("v:10700,c:ssl"))
    else {
        return;
    };
    let authorities = Authorities {
        dir: dir.join("certs"),
    };
    let tag = b"L1fFd7Nq".to_vec();
    let login = Login {
        host: "localhost",
        user: None,
        delegate: true,
    };
    if let Ok((mut handshake, _)) =
        Handshake::start_with(&login, offer, proxy, authorities, tag, now)
    {
        let _ = handshake.answer_with(data, &[0; 16], &[1; 64]);
        let _ = handshake.after_certificate_with(data, &[0; 16], now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
    }

    #[test]
    fn buffers_have_the_wire_layout() {
        let mut b = Buffer::new(CLIENT_CERTREQ);
        b.set(CRYPTOMOD, b"ssl".to_vec());
        b.set(VERSION_BUCKET, 10_700i32.to_be_bytes().to_vec());
        let bytes = b.serialize();
        // "gsi\0", step 1000, (3000, 3, "ssl"), (3014, 4, 10700), 0.
        let mut expected = b"gsi\0".to_vec();
        expected.extend_from_slice(&[0, 0, 0x03, 0xE8]);
        expected.extend_from_slice(&[0, 0, 0x0B, 0xB8, 0, 0, 0, 3]);
        expected.extend_from_slice(b"ssl");
        expected.extend_from_slice(&[0, 0, 0x0B, 0xC6, 0, 0, 0, 4, 0, 0, 0x29, 0xCC]);
        expected.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(bytes, expected);
        assert_eq!(Buffer::parse(&bytes).expect("parse"), b);
        // Inactive buckets are dropped; a missing end is an end.
        let mut with_inactive = expected[..expected.len() - 4].to_vec();
        with_inactive.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 2, 9, 9]);
        assert_eq!(Buffer::parse(&with_inactive).expect("parse"), b);
        // A bucket longer than what is left, a name without its NUL.
        let mut long = expected[..expected.len() - 4].to_vec();
        long.extend_from_slice(&[0, 0, 0x0B, 0xBA, 0, 0, 0, 9, 1]);
        let e = Buffer::parse(&long).expect_err("long");
        assert_eq!(
            e.to_string(),
            "a GSI bucket (type 3002) of 9 bytes, where 1 are left"
        );
        // A length that would wrap a 32-bit count.
        let mut huge = expected[..expected.len() - 4].to_vec();
        huge.extend_from_slice(&[0, 0, 0x0B, 0xBA, 0xFF, 0xFF, 0xFF, 0xFF, 1]);
        let e = Buffer::parse(&huge).expect_err("huge");
        assert_eq!(
            e.to_string(),
            "a GSI bucket (type 3002) of 4294967295 bytes, where 1 are left"
        );
        let e = Buffer::parse(b"gsixxxxxxx").expect_err("no NUL");
        assert_eq!(e.to_string(), "a GSI message without a protocol name");
        let e = Buffer::parse(b"gsi\0\0\0").expect_err("short");
        assert_eq!(e.to_string(), "a GSI message cut before its step");
    }

    #[test]
    fn offers_are_read() {
        let o = Offer::parse("v:10400,c:ssl,ca:4339b4bc|8d7a4b4b").expect("offer");
        assert_eq!(
            o,
            Offer {
                version: 10_400,
                padded: true
            }
        );
        let o = Offer::parse("v:10700,c:sslnopad").expect("offer");
        assert!(!o.padded);
        let e = Offer::parse("v:10300,c:ssl").expect_err("old");
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "the server runs GSI version 10300, which does not sign its Diffie-Hellman values; \
             at least 10400 (XRootD 4.6) is required"
        );
        let e = Offer::parse("c:ssl").expect_err("no version");
        assert_eq!(
            e.to_string(),
            "the server's GSI offer has no version: \"c:ssl\""
        );
        let e = Offer::parse("v:10400,c:gcrypt").expect_err("module");
        assert_eq!(
            e.to_string(),
            "the server's GSI offers the crypto modules \"gcrypt\"; only ssl is supported"
        );
    }

    /// A real exchange, recorded between `xrdfs` and `xrootd` 6.2.1 (both
    /// XRootD's own) logging in with gsi through a recording proxy, on
    /// 2026-12-08: the server's offer, the client's first message and the
    /// server's answer to it. Its tag and time given, the client sends
    /// what `xrdfs` sent, and checks and answers what the server sent.
    #[test]
    fn a_real_servers_answer_is_checked_and_answered() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/xrootd-6.2.1");
        let read = |name: &str| std::fs::read(dir.join(name)).expect(name);
        let recorded = Buffer::parse(&read("client-certreq.bin")).expect("client");
        let tag = Buffer::parse(recorded.get(MAIN).expect("main"))
            .expect("main")
            .get(RTAG)
            .expect("tag")
            .to_vec();
        let now = Duration::from_secs(1_796_723_204);
        let start = |host: &str, tag: &[u8]| {
            let offer = Offer::parse("v:10700,c:ssl,ca:9f4ae3c8.0|77421d77.0").expect("offer");
            let proxy =
                Proxy::parse(&dir.join("proxy.pem"), &read("proxy.pem"), now).expect("proxy");
            let authorities = Authorities {
                dir: dir.join("certs"),
            };
            let login = Login {
                host,
                user: None,
                delegate: false,
            };
            Handshake::start_with(&login, offer, proxy, authorities, tag.to_vec(), now)
                .expect("start")
        };
        let (mut handshake, first) = start("localhost", &tag);
        let first = Buffer::parse(&first).expect("first");
        assert_eq!(first.step, recorded.step);
        // `xrdfs` names its issuer by both of OpenSSL's hashes, the old (MD5) one too.
        assert_eq!(first.get(ISSUER_HASH), Some(&b"9f4ae3c8.0"[..]));
        assert_eq!(
            recorded.get(ISSUER_HASH),
            Some(&b"9f4ae3c8.0|77421d77.0"[..])
        );
        for kind in [CRYPTOMOD, VERSION_BUCKET, CLIENT_OPTIONS, MAIN] {
            assert_eq!(first.get(kind), recorded.get(kind), "bucket {kind}");
        }
        let answer = read("server-cert.bin");
        let ours = handshake
            .answer_with(&answer, &[7; 16], &[9; 64])
            .expect("the real server's answer");
        let ours = Buffer::parse(&ours).expect("ours");
        assert_eq!(ours.step, CLIENT_CERT);
        assert_eq!(ours.get(MD_ALG), Some(&b"sha256"[..]));
        assert_eq!(ours.get(CIPHER_ALG), Some(&b"aes-128-cbc#16"[..]));

        // Another tag, another host, another time: refused.
        let (mut other, _) = start("localhost", b"AAAAAAAA");
        let e = other
            .answer_with(&answer, &[7; 16], &[9; 64])
            .expect_err("another tag");
        assert_eq!(
            e.to_string(),
            "the server signs another random tag than the client's: not the server's key"
        );
        let (mut other, _) = start("127.0.0.1", &tag);
        let e = other
            .answer_with(&answer, &[7; 16], &[9; 64])
            .expect_err("another host");
        assert_eq!(
            e.to_string(),
            "the server's certificate (C=CH, O=rhizoid real, CN=localhost) is not for \
             127.0.0.1: it names localhost; open the file by a name the certificate holds"
        );
        // A byte of the server's signed Diffie-Hellman value changed.
        let mut forged = Buffer::parse(&answer).expect("answer");
        let mut dh = forged.get(CIPHER).expect("dh").to_vec();
        if let Some(b) = dh.get_mut(10) {
            *b ^= 1;
        }
        forged.set(CIPHER, dh);
        let e = handshake
            .answer_with(&forged.serialize(), &[7; 16], &[9; 64])
            .expect_err("forged");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman value is not signed by the server's key"
        );
    }

    /// What the client says of the recorded server's answer once `change`
    /// has changed it (with the server's key, to sign anew).
    fn answer_changed(change: impl Fn(&mut Buffer, &Proxy)) -> String {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/xrootd-6.2.1");
        let read = |name: &str| std::fs::read(dir.join(name)).expect(name);
        let recorded = Buffer::parse(&read("client-certreq.bin")).expect("client");
        let tag = Buffer::parse(recorded.get(MAIN).expect("main"))
            .expect("main")
            .get(RTAG)
            .expect("tag")
            .to_vec();
        let now = now();
        let offer = Offer::parse("v:10700,c:ssl").expect("offer");
        let proxy = Proxy::parse(&dir.join("proxy.pem"), &read("proxy.pem"), now).expect("proxy");
        let authorities = Authorities {
            dir: dir.join("certs"),
        };
        let login = Login {
            host: "localhost",
            user: None,
            delegate: false,
        };
        let (mut handshake, _) =
            Handshake::start_with(&login, offer, proxy, authorities, tag, now).expect("start");
        let server = Proxy {
            path: PathBuf::from("host.key"),
            chain: Vec::new(),
            key: PrivateKey::from_pkcs8_pem(&String::from_utf8(read("host.key")).expect("text"))
                .expect("key"),
            user_certificate: true,
        };
        let mut answer = Buffer::parse(&read("server-cert.bin")).expect("answer");
        change(&mut answer, &server);
        match handshake.answer_with(&answer.serialize(), &[7; 16], &[9; 64]) {
            Ok(_) => "ok".to_owned(),
            Err(e) => e.to_string(),
        }
    }

    /// The main buffer of `answer`, changed by `change`.
    fn main_changed(answer: &mut Buffer, change: impl Fn(&mut Buffer)) {
        let mut main = Buffer::parse(answer.get(MAIN).expect("main")).expect("main");
        change(&mut main);
        answer.set(MAIN, main.serialize());
    }

    /// The server's Diffie-Hellman text with `params` and `public`, signed.
    fn dh_signed(answer: &mut Buffer, server: &Proxy, params: &str, public: &str) {
        let text = format!("{params}---BPUB---{public}---EPUB---");
        answer.set(CIPHER, server.sign(text.as_bytes()).expect("sign"));
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one case per line of a table")]
    fn odd_answers_from_the_server_are_refused() {
        let checks = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/checks");
        let cert = |name: &str| std::fs::read(checks.join(name)).expect(name);
        // A 9008-bit "prime" (its size only is looked at).
        let mut p = vec![0x80];
        p.resize(1125, 0);
        p.push(1);
        let mut der = vec![0x30, 0x82, 0x04, 0x6E, 0x02, 0x82, 0x04, 0x67, 0x00];
        der.extend_from_slice(&p);
        der.extend_from_slice(&[0x02, 0x01, 0x02]);
        let big =
            x509_cert::der::pem::encode_string("DH PARAMETERS", LineEnding::LF, &der).expect("pem");
        let cases: Vec<(&str, String)> = vec![
            ("as recorded", answer_changed(|_, _| {})),
            (
                "a delegated proxy asked",
                answer_changed(|a, _| a.step = SERVER_PXYREQ),
            ),
            ("another step", answer_changed(|a, _| a.step = 2005)),
            (
                "another protocol",
                answer_changed(|a, _| a.protocol = "krb5".to_owned()),
            ),
            (
                "no AES",
                answer_changed(|a, _| a.set(CIPHER_ALG, b"bf-cbc:des-ede3-cbc".to_vec())),
            ),
            (
                "no SHA-256",
                answer_changed(|a, _| a.set(MD_ALG, b"sha1:md5".to_vec())),
            ),
            (
                "no certificate",
                answer_changed(|a, _| a.set(X509, Vec::new())),
            ),
            (
                "two certificates",
                answer_changed(|a, _| {
                    let mut two = a.get(X509).expect("cert").to_vec();
                    two.extend_from_slice(&two.clone());
                    a.set(X509, two);
                }),
            ),
            (
                "an EC certificate",
                answer_changed(|a, _| a.set(X509, cert("ec.pem"))),
            ),
            (
                "a SHA-1 certificate",
                answer_changed(|a, _| a.set(X509, cert("sha1.pem"))),
            ),
            (
                "an unknown critical extension",
                answer_changed(|a, _| a.set(X509, cert("critical.pem"))),
            ),
            (
                "a group too large",
                answer_changed(|a, s| dh_signed(a, s, &big, "05")),
            ),
            (
                "a value of 1",
                answer_changed(|a, s| dh_signed(a, s, DH_PARAMS, "1")),
            ),
            (
                "a value that is not hexadecimal",
                answer_changed(|a, s| dh_signed(a, s, DH_PARAMS, "XYZ")),
            ),
            (
                "the client's tag not signed",
                answer_changed(|a, _| main_changed(a, |m| m.remove(SIGNED_RTAG))),
            ),
            (
                "a tag of 40 bytes to sign",
                answer_changed(|a, _| main_changed(a, |m| m.set(RTAG, vec![b'a'; 40]))),
            ),
            (
                "a tag of other characters",
                answer_changed(|a, _| main_changed(a, |m| m.set(RTAG, b"abc!efgh".to_vec()))),
            ),
        ];
        let expected: Vec<(&str, String)> = vec![
            ("as recorded", "ok".to_owned()),
            (
                "a delegated proxy asked",
                "the server's GSI answer is step 2002, where 2001 (kXGS_cert) was expected"
                    .to_owned(),
            ),
            (
                "another step",
                "the server's GSI answer is step 2005, where 2001 (kXGS_cert) was \
                 expected"
                    .to_owned(),
            ),
            (
                "another protocol",
                "the server answers the GSI login with protocol \"krb5\"".to_owned(),
            ),
            (
                "no AES",
                "the server's GSI ciphers are \"bf-cbc:des-ede3-cbc\"; only aes-128-cbc is \
                 supported"
                    .to_owned(),
            ),
            (
                "no SHA-256",
                "the server's GSI digests are \"sha1:md5\"; only sha256 is supported".to_owned(),
            ),
            (
                "no certificate",
                "the server sends 0 certificates; XRootD sends its own only".to_owned(),
            ),
            (
                "two certificates",
                "the server sends 2 certificates; XRootD sends its own only".to_owned(),
            ),
            (
                "an EC certificate",
                "the key of C=CH, O=rhizoid real, CN=localhost is not an RSA key that can \
                 be used (unknown/unsupported algorithm OID: 1.2.840.10045.2.1)"
                    .to_owned(),
            ),
            (
                "a SHA-1 certificate",
                "the signature of C=CH, O=rhizoid real, CN=localhost uses RSA with SHA-1, \
                 which is no longer trusted; RSA with SHA-256, SHA-384 or SHA-512 is"
                    .to_owned(),
            ),
            (
                "an unknown critical extension",
                "the server's certificate (C=CH, O=rhizoid real, CN=localhost) has a \
                 critical extension that is not understood here (1.2.3.4): it is not \
                 trusted"
                    .to_owned(),
            ),
            (
                "a group too large",
                "the server's Diffie-Hellman group has a 9008-bit prime; 2048 to 8192 \
                 bits are accepted"
                    .to_owned(),
            ),
            (
                "a value of 1",
                "the server's Diffie-Hellman generator or value is out of range".to_owned(),
            ),
            (
                "a value that is not hexadecimal",
                "a Diffie-Hellman value that is not hexadecimal".to_owned(),
            ),
            (
                "the client's tag not signed",
                "the server's GSI answer does not sign the client's tag".to_owned(),
            ),
            (
                "a tag of 40 bytes to sign",
                "the server's random tag is not 8 characters of [a-zA-Z0-9./]".to_owned(),
            ),
            (
                "a tag of other characters",
                "the server's random tag is not 8 characters of [a-zA-Z0-9./]".to_owned(),
            ),
        ];
        assert_eq!(cases, expected);
    }

    #[test]
    fn tags_are_drawn_from_64_characters() {
        // Each byte modulo 64: 0 and 64 are the first, 63 and 255 the last.
        assert_eq!(rtag_from([0, 63, 64, 255, 1, 26, 52, 62]), b"a/a/bA0.");
        let tag = new_rtag().expect("random");
        assert_eq!(tag.len(), RTAG_LEN);
        assert!(tag.iter().all(|b| RTAG_CHARS.contains(b)), "{tag:?}");
    }

    #[test]
    fn hosts_match_names_and_wildcards() {
        assert!(host_matches("eos.cern.ch", "EOS.cern.ch"));
        assert!(host_matches("*.cern.ch", "eos.cern.ch"));
        assert!(!host_matches("*.cern.ch", "a.eos.cern.ch"));
        assert!(!host_matches("*.cern.ch", "cern.ch"));
        assert!(!host_matches("eos.cern.ch", "eos.cern.ch.evil"));
        // A final dot on either side; a wildcard over a top-level domain,
        // an address, an empty label; an empty name.
        assert!(host_matches("eos.cern.ch.", "eos.cern.ch"));
        assert!(host_matches("*.cern.ch", "eos.cern.ch."));
        assert!(!host_matches("*.ch", "cern.ch"));
        assert!(!host_matches("*.0.0.1", "127.0.0.1"));
        assert!(!host_matches("*.cern.ch", ".cern.ch"));
        assert!(!host_matches("", ""));
        assert!(!host_matches("*", "localhost"));
    }

    #[test]
    fn hex_numbers_are_read() {
        assert_eq!(hex_number(b"1FF").expect("hex"), [1, 0xFF]);
        assert_eq!(hex_number(b"abcd").expect("hex"), [0xAB, 0xCD]);
        assert!(hex_number(b"12G4").is_err());
        assert!(hex_number(b"").is_err());
    }

    #[test]
    fn rtags_are_signed_as_digests_from_10700() {
        assert_eq!(rtag_signed_value(b"abcdefgh", 10_600), b"abcdefgh");
        // printf 'XRD-GSI-RTAG-v1abcdefgh' | openssl dgst -sha256
        let digest = rtag_signed_value(b"abcdefgh", 10_700);
        let hex = to_hex(&digest);
        assert_eq!(hex, RTAG_DIGEST);
        let tag = new_rtag().expect("tag");
        assert_eq!(tag.len(), 8);
        assert!(tag.iter().all(|b| RTAG_CHARS.contains(b)));
    }

    /// A self-signed authority made by `openssl req -x509` with subject
    /// `/C=CH/O=Test  Grid/OU=Some Unit/CN=  Mixed Case   Name `, and its
    /// key (`openssl genrsa -traditional 1024`).
    const CERT: &str = "-----BEGIN CERTIFICATE-----
MIICiDCCAfGgAwIBAgIUMVmrGn5f/OxTctkZ2itC3T6DmbMwDQYJKoZIhvcNAQEL
BQAwVTELMAkGA1UEBhMCQ0gxEzARBgNVBAoMClRlc3QgIEdyaWQxEjAQBgNVBAsM
CVNvbWUgVW5pdDEdMBsGA1UEAwwUICBNaXhlZCBDYXNlICAgTmFtZSAwIBcNMjYx
MjA4MDgzODQ1WhgPMjEyNjExMTQwODM4NDVaMFUxCzAJBgNVBAYTAkNIMRMwEQYD
VQQKDApUZXN0ICBHcmlkMRIwEAYDVQQLDAlTb21lIFVuaXQxHTAbBgNVBAMMFCAg
TWl4ZWQgQ2FzZSAgIE5hbWUgMIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDt
fYnIyDFw28oK07mC7m2q2DwlbHMg/QqGo/TpZsobFjSQU0hX3GQprWrrj1kt8zDl
1lvghMqVWaCqUd20oHH7joOFXDJq3Q2HZ6xgYdBgVVsAQ3RftpT7NEHcLqfqTeYG
i5E5pZk6u0LM+tX8P6f3C6oCRdhBHBMcNQ59OBKeCQIDAQABo1MwUTAdBgNVHQ4E
FgQUvu89w28GzB3RqKkgwgDTdJJZGtYwHwYDVR0jBBgwFoAUvu89w28GzB3RqKkg
wgDTdJJZGtYwDwYDVR0TAQH/BAUwAwEB/zANBgkqhkiG9w0BAQsFAAOBgQApXOXs
YBOEVTqYtGnPp/Wzc009CJMd2ZMfv2H3SXOtO/2c6VOnoakHcfFMqfT0vvfIdeoZ
sACRZPc/lwkhY31K+A1zi+md3PSoAfmBRpoRjHtDwNyNu+NQ5MyIdlND7Kx8LKsz
1J3j89XnBoVOjdiCSk7/LTiZM0qYpGOXWGhi8A==
-----END CERTIFICATE-----
";
    const KEY: &str = "-----BEGIN RSA PRIVATE KEY-----
MIICXgIBAAKBgQDtfYnIyDFw28oK07mC7m2q2DwlbHMg/QqGo/TpZsobFjSQU0hX
3GQprWrrj1kt8zDl1lvghMqVWaCqUd20oHH7joOFXDJq3Q2HZ6xgYdBgVVsAQ3Rf
tpT7NEHcLqfqTeYGi5E5pZk6u0LM+tX8P6f3C6oCRdhBHBMcNQ59OBKeCQIDAQAB
AoGBANutDN9hdoIrfBdJw0Z+X4jxnakMSO5RwgPK80dWYkpt3s9Fihxja281zzn3
jgk385oWD0R98Jn3nusM8OQcqXC8LexQvhJmdTcdMNByvWW+p4DFO/MSzDdsJEfw
OOU1XA9vDgl/WrTtrYrUuwMhEfEDiSNGecSVtRGY2aa99wSBAkEA+fviLcyESHle
mAqEbY+po9g5cimiCEOsY+JTcTX1PKnIYXRhhAqXRHFyTuscqCwiUs9j4Navu1nz
WDmqBu19mQJBAPM0rwps3R95NusSx0aywb+3QOibrDLuElXf9U096FJEi8lGJY2b
8rb70W/YtxwviM3Owu7oG38DBakOi8zdCfECQQCKBhoewXI0ddbVydDOkWjPzz4A
m54cRAk16Su7MVijUvcRX+nLtvFIV/8ONeBPtnaJFHsIFGFY51Rl3QjU5GHZAkAe
Ql3M9EKG2fQFR27X0wHcMpa22jeQlqJdYOIKXDt9kN27iyi897w5HBewzMvri9Z/
lMwYIXTaVqvrns2yDYZhAkEA+UksCXyuTFvk9Wsw7t5tWAh0/KsLmsG9rFAr+FUK
LqdF4mTwW+9NN0QKs48kEL1O9E3wdinofbWBPK2T/aiigA==
-----END RSA PRIVATE KEY-----
";

    /// A fixed time, 2027-01-15, when every test certificate is valid.
    fn now() -> Duration {
        Duration::from_hours(500_000)
    }

    /// A directory removed when the test ends, passed or not.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("rhizoid-gsi-unit-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The proxy recorded with XRootD 6.2.1 (made by `xrdgsiproxy`): its
    /// certificate, its key, the user's certificate.
    fn real_proxy() -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/xrootd-6.2.1/proxy.pem"),
        )
        .expect("proxy")
    }

    /// The PEM blocks of `text`, each with its lines.
    fn blocks(text: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(text);
        text.split_inclusive("-----\n")
            .collect::<String>()
            .split("-----BEGIN ")
            .filter(|b| !b.is_empty())
            .map(|b| format!("-----BEGIN {b}"))
            .collect()
    }

    fn cert() -> Cert {
        let (_, der) = x509_cert::der::pem::decode_vec(CERT.as_bytes()).expect("pem");
        Cert::from_der(der).expect("cert")
    }

    #[test]
    fn names_hash_as_openssl_does() {
        // `openssl x509 -hash`: the canonical name is lower case, its
        // spaces trimmed and collapsed.
        let cert = cert();
        assert_eq!(name_hash(cert.subject()).expect("hash"), "deafc2fd");
        assert_eq!(name_hash(cert.issuer()).expect("hash"), "deafc2fd");
        assert_eq!(
            canonical_string(Tag::Utf8String, b"  Mixed\tCase   NAME "),
            Some("mixed case name".to_owned())
        );
        assert_eq!(
            canonical_string(Tag::BmpString, &[0, b'A', 0, b'b']),
            Some("ab".to_owned())
        );
        assert_eq!(canonical_string(Tag::Integer, b"A"), None);
    }

    /// The proxy-like holder of the test key, with the test certificate.
    fn holder() -> Proxy {
        Proxy {
            path: PathBuf::from("test"),
            chain: vec![cert()],
            key: PrivateKey::from_pkcs1_pem(KEY).expect("key"),
            user_certificate: true,
        }
    }

    #[test]
    fn signatures_are_openssls_without_a_digest() {
        let proxy = holder();
        // `openssl pkeyutl -sign -pkeyopt rsa_padding_mode:pkcs1` of
        // `abcdefgh`: PKCS#1 v1.5 signatures are deterministic.
        let signed = proxy.sign(b"abcdefgh").expect("sign");
        let hex = to_hex(&signed);
        assert_eq!(hex, SIGNED_TAG);
        let public = proxy.key.to_public_key();
        assert_eq!(
            recover(&public, &signed, "a tag").expect("recover"),
            b"abcdefgh"
        );
        // In pieces of the key's size less 11 bytes, as XRootD's.
        let long = vec![7u8; 300];
        let signed = proxy.sign(&long).expect("sign");
        assert_eq!(signed.len(), 3 * 128);
        assert_eq!(recover(&public, &signed, "a value").expect("recover"), long);
        let mut forged = signed.clone();
        forged[5] ^= 1;
        let e = recover(&public, &forged, "a value").expect_err("forged");
        assert_eq!(e.to_string(), "a value is not signed by the server's key");
        let e = recover(&public, &signed[..100], "a value").expect_err("short");
        assert_eq!(
            e.to_string(),
            "a value: 100 bytes, not a whole number of 128-byte signatures"
        );
        // The public key, byte for byte as `openssl rsa -pubout` writes it.
        assert_eq!(
            String::from_utf8(proxy.public_pem().expect("pem")).expect("text"),
            PUBLIC_PEM
        );
    }

    const SIGNED_TAG: &str = "9c0614bf95ad4c702253ecc2fab17c21d1e4bc4c1b9258fd397da351d96daf0d\
        8e2b88a01bc5dee28ab03a71ff37c727845752d0181aeb40db0030f10ab289f7a9f46e1542943af08c5970e5\
        8ca2553de38a7aa264f5839faedb64e2ab97e25d2c6d94679a661a807806d90c40152f0117aa709ddedc1a6da\
        00481e963d7def2";

    const PUBLIC_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDtfYnIyDFw28oK07mC7m2q2Dwl
bHMg/QqGo/TpZsobFjSQU0hX3GQprWrrj1kt8zDl1lvghMqVWaCqUd20oHH7joOF
XDJq3Q2HZ6xgYdBgVVsAQ3RftpT7NEHcLqfqTeYGi5E5pZk6u0LM+tX8P6f3C6oC
RdhBHBMcNQ59OBKeCQIDAQAB
-----END PUBLIC KEY-----
";

    #[test]
    fn proxies_need_the_certificate_that_issued_them() {
        // A real proxy (RFC 3820), and the user's certificate after it.
        let real = real_proxy();
        let proxy = Proxy::parse(Path::new("p"), &real, now()).expect("a real proxy");
        assert_eq!(proxy.chain.len(), 2);
        assert_eq!(proxy.issuer_hash().expect("hash"), "9f4ae3c8.0");
        let [cert, key, user] = blocks(&real).try_into().expect("three blocks");
        // Without the user's certificate.
        let e = Proxy::parse(Path::new("p"), format!("{cert}{key}").as_bytes(), now())
            .expect_err("alone");
        assert_eq!(
            e.to_string(),
            "the file holds the proxy without the user's certificate, which issued it: make a \
             new proxy with voms-proxy-init or grid-proxy-init"
        );
        // Not yet valid, then expired.
        let e = Proxy::parse(Path::new("p"), &real, Duration::from_secs(1_700_000_000))
            .expect_err("early");
        assert_eq!(
            e.to_string(),
            "its certificate (C=CH, O=rhizoid real, CN=Real User, CN=1610329101) is valid from \
             2026-12-08T09:43:46Z only: renew it with voms-proxy-init or grid-proxy-init"
        );
        let e = Proxy::parse(Path::new("p"), &real, Duration::from_secs(1_900_000_000))
            .expect_err("late");
        assert_eq!(
            e.to_string(),
            "its certificate (C=CH, O=rhizoid real, CN=Real User, CN=1610329101) expired on \
             2027-11-06T17:43:46Z: renew it with voms-proxy-init or grid-proxy-init"
        );
        // A user's certificate and key, not a proxy (B1).
        let text = format!("{CERT}{KEY}");
        let e = Proxy::parse(Path::new("p"), text.as_bytes(), now()).expect_err("not a proxy");
        assert_eq!(
            e.to_string(),
            "the key's certificate (C=CH, O=Test  Grid, OU=Some Unit, CN=  Mixed Case   Name ) \
             is not a proxy: give a user's certificate and key with \
             XrootdOptions::x509_cert_and_key"
        );
        // The user's certificate is not the issuer's key.
        let e = Proxy::parse(
            Path::new("p"),
            format!("{cert}{key}{user}{CERT}").as_bytes(),
            now(),
        );
        assert!(e.is_ok(), "an unrelated certificate is left aside: {e:?}");
        // Zero certificates, the key's missing, no key.
        let e = Proxy::parse(Path::new("p"), key.as_bytes(), now()).expect_err("no certificate");
        assert_eq!(
            e.to_string(),
            "no certificate of the file is the key's: make a new proxy with voms-proxy-init or \
             grid-proxy-init"
        );
        let e = Proxy::parse(Path::new("p"), format!("{user}{key}").as_bytes(), now())
            .expect_err("not the key's");
        assert_eq!(
            e.to_string(),
            "no certificate of the file is the key's: make a new proxy with voms-proxy-init or \
             grid-proxy-init"
        );
        let e = Proxy::parse(Path::new("p"), CERT.as_bytes(), now()).expect_err("no key");
        assert_eq!(
            e.to_string(),
            "no private key in the file: a proxy holds its key (make one with voms-proxy-init \
             or grid-proxy-init)"
        );
        let encrypted =
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
        let e = Proxy::parse(
            Path::new("p"),
            format!("{CERT}{encrypted}").as_bytes(),
            now(),
        )
        .expect_err("encrypted");
        assert_eq!(
            e.to_string(),
            "the key is encrypted: a proxy's is not (is this the user's key? make a proxy with \
             voms-proxy-init or grid-proxy-init)"
        );
        let e = pem_blocks(b"-----BEGIN CERTIFICATE-----\nAAAA\n").expect_err("no end");
        assert_eq!(
            e.to_string(),
            "a PEM block \"CERTIFICATE\" without its END line"
        );
    }

    /// A user's key that cannot be used: each said why, and what to do.
    #[test]
    fn keys_that_cannot_be_used_say_why() {
        let block = |label: &str| format!("-----BEGIN {label}-----\nAAAA\n-----END {label}-----\n");
        let legacy = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: \
                      AES-256-CBC,00\n\nAAAA\n-----END RSA PRIVATE KEY-----\n";
        let passphrase = "the key is encrypted with a passphrase, which is not asked for: make a \
                          proxy with voms-proxy-init or grid-proxy-init and log in with it \
                          (XrootdOptions::x509_proxy)";
        for (key, kind, expected) in [
            (
                block("ENCRYPTED PRIVATE KEY"),
                io::ErrorKind::Unsupported,
                passphrase,
            ),
            (legacy.to_owned(), io::ErrorKind::Unsupported, passphrase),
            (
                block("EC PRIVATE KEY"),
                io::ErrorKind::Unsupported,
                "the key is an elliptic-curve key: GSI signs with RSA keys only, as XRootD does \
                 (ask your authority for an RSA certificate)",
            ),
            (
                String::new(),
                io::ErrorKind::InvalidData,
                "no private key in the key file: give the key (userkey.pem) as \
                 XrootdOptions::x509_cert_and_key's second file",
            ),
        ] {
            let e = Proxy::parse_as(
                Path::new("c"),
                format!("{key}{CERT}").as_bytes(),
                now(),
                false,
            )
            .expect_err(expected);
            assert_eq!((e.kind(), e.to_string().as_str()), (kind, expected));
        }
        // An old encrypted key in a proxy file.
        let e = Proxy::parse(Path::new("p"), format!("{CERT}{legacy}").as_bytes(), now())
            .expect_err("legacy");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    fn real_ca() -> (Cert, Vec<u8>) {
        let pem = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/gsi/xrootd-6.2.1/certs/9f4ae3c8.0"),
        )
        .expect("CA");
        let (_, der) = x509_cert::der::pem::decode_vec(&pem).expect("pem");
        (Cert::from_der(der).expect("cert"), pem)
    }

    #[test]
    fn authorities_are_found_by_hash() {
        let dir = TempDir::new("hash");
        let authorities = Authorities { dir: dir.0.clone() };
        let (ca, pem) = real_ca();
        // Not there, then there as `<hash>.0`: a root is its own issuer.
        let e = authorities.verify(&ca, now()).expect_err("missing");
        let d = dir.0.display();
        assert_eq!(
            e.to_string(),
            format!(
                "C=CH, O=rhizoid real, CN=rhizoid real CA is issued by C=CH, O=rhizoid real, \
                 CN=rhizoid real CA, which is not a trusted authority: {d} has no 9f4ae3c8.0 \
                 (install the grid's authorities (IGTF) in {d}, or name another directory with \
                 XrootdOptions::x509_cert_dir)"
            )
        );
        std::fs::write(dir.0.join("9f4ae3c8.0"), &pem).expect("write");
        let key = authorities.verify(&ca, now()).expect("verify");
        assert_eq!(key, ca.public_key().expect("key"));
        // Before it is valid, after it expires.
        let e = authorities
            .verify(&ca, Duration::from_secs(1_700_000_000))
            .expect_err("early");
        let hint = format!(
            "install the grid's authorities (IGTF) in {d}, or name another directory with \
             XrootdOptions::x509_cert_dir"
        );
        assert_eq!(
            e.to_string(),
            format!(
                "the authority in {d} (C=CH, O=rhizoid real, CN=rhizoid real CA) is valid from \
                 2026-12-08T09:41:40Z only: {hint}"
            )
        );
        let e = authorities
            .verify(&ca, Duration::from_secs(5_000_000_000))
            .expect_err("expired");
        assert_eq!(
            e.to_string(),
            format!(
                "the authority in {d} (C=CH, O=rhizoid real, CN=rhizoid real CA) expired on \
                 2036-12-05T09:41:40Z: {hint}"
            )
        );
        // A 1024-bit key is not trusted, even one of the directory's.
        std::fs::write(dir.0.join("deafc2fd.0"), CERT).expect("write");
        let e = authorities.verify(&cert(), now()).expect_err("1024 bits");
        assert_eq!(
            e.to_string(),
            "the server's certificate (C=CH, O=Test  Grid, OU=Some Unit, CN=  Mixed Case   \
             Name ) has a 1024-bit RSA key; at least 2048 bits are trusted"
        );
    }

    /// A certificate of `tests/data/gsi/checks` (made by OpenSSL under
    /// the authority of the recorded exchange; see `make.sh` there).
    fn checked(name: &str) -> Cert {
        let pem = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/gsi/checks")
                .join(name),
        )
        .expect(name);
        let (_, der) = x509_cert::der::pem::decode_vec(&pem).expect("pem");
        Cert::from_der(der).expect("cert")
    }

    /// A directory of authorities: each file of `tests/data/gsi/checks`
    /// under its name there.
    fn authorities_of(files: &[(&str, &str)]) -> (TempDir, Authorities) {
        let dir = TempDir::new(
            &files
                .iter()
                .map(|(_, to)| *to)
                .collect::<Vec<_>>()
                .join("+"),
        );
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/checks");
        for (name, to) in files {
            std::fs::copy(from.join(name), dir.0.join(to)).expect("copy");
        }
        let authorities = Authorities { dir: dir.0.clone() };
        (dir, authorities)
    }

    /// What checking `leaf` against `files` at `now` says: `ok`, or the
    /// error, its directory written `DIR`.
    fn verdict(leaf: &str, files: &[(&str, &str)], now: Duration) -> String {
        let (dir, authorities) = authorities_of(files);
        match authorities.verify(&checked(leaf), now) {
            Ok(_) => "ok".to_owned(),
            // `DIR/`, as on Unix, whatever the system's separator.
            Err(e) => e
                .to_string()
                .replace(&dir.0.display().to_string(), "DIR")
                .replace("DIR\\", "DIR/"),
        }
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one case per line of a table")]
    fn server_chains_are_checked_up_to_a_root() {
        const ROOT: (&str, &str) = ("root.pem", "9f4ae3c8.0");
        let at = now();
        let cases: Vec<(&str, String)> = vec![
            ("leaf", verdict("leaf.pem", &[ROOT], at)),
            ("SHA-1", verdict("sha1.pem", &[ROOT], at)),
            ("EC leaf", verdict("ec.pem", &[ROOT], at)),
            (
                "1024-bit authority",
                verdict("weak-leaf.pem", &[("weak-root.pem", "3ba3632a.0")], at),
            ),
            (
                "intermediate",
                verdict("sub-leaf.pem", &[ROOT, ("sub.pem", "02e8d53e.0")], at),
            ),
            (
                "intermediate not yet valid",
                verdict(
                    "sub-leaf.pem",
                    &[ROOT, ("sub.pem", "02e8d53e.0")],
                    Duration::from_secs(1_796_723_204),
                ),
            ),
            (
                "root expired",
                verdict("leaf.pem", &[ROOT], Duration::from_secs(2_200_000_000)),
            ),
            (
                "eight intermediates",
                verdict(
                    "deep-leaf.pem",
                    &[
                        ROOT,
                        ("deep1.pem", "d6afc5a0.0"),
                        ("deep2.pem", "949cced2.0"),
                        ("deep3.pem", "7dd931b7.0"),
                        ("deep4.pem", "e402466f.0"),
                        ("deep5.pem", "16e2e63c.0"),
                        ("deep6.pem", "5aa12664.0"),
                        ("deep7.pem", "859e4be0.0"),
                        ("deep8.pem", "eb117a0d.0"),
                    ],
                    at,
                ),
            ),
            (
                "another key of the root's name first",
                verdict(
                    "leaf.pem",
                    &[("rogue.pem", "9f4ae3c8.0"), ("root.pem", "9f4ae3c8.1")],
                    at,
                ),
            ),
            (
                "another key of the root's name only",
                verdict("leaf.pem", &[("rogue.pem", "9f4ae3c8.0")], at),
            ),
            (
                "an EC authority of the root's name first",
                verdict(
                    "leaf.pem",
                    &[("ec-root.pem", "9f4ae3c8.0"), ("root.pem", "9f4ae3c8.1")],
                    at,
                ),
            ),
            (
                "an EC authority only",
                verdict("leaf.pem", &[("ec-root.pem", "9f4ae3c8.0")], at),
            ),
        ];
        let expected: Vec<(&str, String)> = vec![
            ("leaf", "ok".to_owned()),
            (
                "SHA-1",
                "the signature of C=CH, O=rhizoid real, CN=localhost uses RSA with SHA-1, \
                 which is no longer trusted; RSA with SHA-256, SHA-384 or SHA-512 is"
                    .to_owned(),
            ),
            (
                "EC leaf",
                "the key of C=CH, O=rhizoid real, CN=localhost is not an RSA key that can \
                 be used (unknown/unsupported algorithm OID: 1.2.840.10045.2.1)"
                    .to_owned(),
            ),
            (
                "1024-bit authority",
                "the authority in DIR (C=CH, O=rhizoid real, CN=rhizoid weak CA) has a \
                 1024-bit RSA key; at least 2048 bits are trusted"
                    .to_owned(),
            ),
            ("intermediate", "ok".to_owned()),
            (
                "intermediate not yet valid",
                "the authority in DIR (C=CH, O=rhizoid real, CN=rhizoid real sub CA) is \
                 valid from 2026-12-08T09:51:59Z only: install the grid's authorities \
                 (IGTF) in DIR, or name another directory with \
                 XrootdOptions::x509_cert_dir"
                    .to_owned(),
            ),
            (
                "root expired",
                "the authority in DIR (C=CH, O=rhizoid real, CN=rhizoid real CA) expired \
                 on 2036-12-05T09:41:40Z: install the grid's authorities (IGTF) in DIR, \
                 or name another directory with XrootdOptions::x509_cert_dir"
                    .to_owned(),
            ),
            (
                "eight intermediates",
                "the certificate of C=CH, O=rhizoid real, CN=localhost is more than 8 \
                 authorities from a root"
                    .to_owned(),
            ),
            ("another key of the root's name first", "ok".to_owned()),
            (
                "another key of the root's name only",
                "the signature of C=CH, O=rhizoid real, CN=localhost does not check with \
                 the key of C=CH, O=rhizoid real, CN=rhizoid real CA in DIR"
                    .to_owned(),
            ),
            ("an EC authority of the root's name first", "ok".to_owned()),
            (
                "an EC authority only",
                "the key of C=CH, O=rhizoid real, CN=rhizoid real CA is not an RSA key \
                 that can be used (unknown/unsupported algorithm OID: 1.2.840.10045.2.1)"
                    .to_owned(),
            ),
        ];
        assert_eq!(cases, expected);
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one case per line of a table")]
    fn revocation_lists_are_checked() {
        const ROOT: (&str, &str) = ("root.pem", "9f4ae3c8.0");
        let at = now();
        let list = |name: &'static str| [ROOT, (name, "9f4ae3c8.r0")];
        let cases: Vec<(&str, String)> = vec![
            (
                "none revoked",
                verdict("leaf.pem", &list("crl-none.pem"), at),
            ),
            (
                "none revoked, DER",
                verdict("leaf.pem", &list("crl-none.der"), at),
            ),
            ("revoked", verdict("leaf.pem", &list("crl-leaf.pem"), at)),
            (
                "revoked, DER",
                verdict("leaf.pem", &list("crl-leaf.der"), at),
            ),
            (
                "out of date",
                verdict("leaf.pem", &list("crl-expired.pem"), at),
            ),
            ("delta", verdict("leaf.pem", &list("crl-delta.pem"), at)),
            (
                "another key's",
                verdict("leaf.pem", &list("crl-rogue.pem"), at),
            ),
            (
                "the intermediate revoked",
                verdict(
                    "sub-leaf.pem",
                    &[
                        ROOT,
                        ("sub.pem", "02e8d53e.0"),
                        ("crl-sub.pem", "9f4ae3c8.r0"),
                    ],
                    at,
                ),
            ),
            (
                "each key of the name its own list",
                verdict(
                    "leaf.pem",
                    &[
                        ("rogue.pem", "9f4ae3c8.0"),
                        ("root.pem", "9f4ae3c8.1"),
                        ("crl-rogue.pem", "9f4ae3c8.r0"),
                        ("crl-leaf.pem", "9f4ae3c8.r1"),
                    ],
                    at,
                ),
            ),
            (
                "an authority that may not sign lists",
                verdict(
                    "nocrl-leaf.pem",
                    &[
                        ("nocrl-root.pem", "c8a29e52.0"),
                        ("crl-nocrl.pem", "c8a29e52.r0"),
                    ],
                    at,
                ),
            ),
            (
                "not a list",
                verdict("leaf.pem", &[ROOT, ("leaf.pem", "9f4ae3c8.r0")], at),
            ),
        ];
        let expected: Vec<(&str, String)> = vec![
            ("none revoked", "ok".to_owned()),
            ("none revoked, DER", "ok".to_owned()),
            (
                "revoked",
                "the certificate of C=CH, O=rhizoid real, CN=localhost is revoked (the \
                 revocation list DIR/9f4ae3c8.r0): it is not trusted"
                    .to_owned(),
            ),
            (
                "revoked, DER",
                "the certificate of C=CH, O=rhizoid real, CN=localhost is revoked (the \
                 revocation list DIR/9f4ae3c8.r0): it is not trusted"
                    .to_owned(),
            ),
            (
                "out of date",
                "the revocation list DIR/9f4ae3c8.r0 is out of date (its next update was \
                 due on 2026-12-08T10:51:59Z): refresh it (fetch-crl)"
                    .to_owned(),
            ),
            (
                "delta",
                "the revocation list DIR/9f4ae3c8.r0 is a delta list, which is not \
                 supported: install the complete list (fetch-crl)"
                    .to_owned(),
            ),
            (
                "another key's",
                "the revocation list DIR/9f4ae3c8.r0 is not signed by C=CH, O=rhizoid \
                 real, CN=rhizoid real CA: update it (fetch-crl), or remove it"
                    .to_owned(),
            ),
            (
                "the intermediate revoked",
                "the certificate of C=CH, O=rhizoid real, CN=rhizoid real sub CA is \
                 revoked (the revocation list DIR/9f4ae3c8.r0): it is not trusted"
                    .to_owned(),
            ),
            (
                "each key of the name its own list",
                "the certificate of C=CH, O=rhizoid real, CN=localhost is revoked (the \
                 revocation list DIR/9f4ae3c8.r1): it is not trusted"
                    .to_owned(),
            ),
            (
                "an authority that may not sign lists",
                "the revocation list DIR/c8a29e52.r0 is signed by C=CH, O=rhizoid real, \
                 CN=rhizoid no CRL CA, whose key may not sign revocation lists (its key \
                 usage): install the grid's authorities (IGTF) in DIR, or name another \
                 directory with XrootdOptions::x509_cert_dir"
                    .to_owned(),
            ),
            (
                "not a list",
                "the revocation list DIR/9f4ae3c8.r0: no X509 CRL in it: update it \
                 (fetch-crl), or remove it"
                    .to_owned(),
            ),
        ];
        assert_eq!(cases, expected);
    }

    #[test]
    fn server_certificates_must_be_a_hosts() {
        let host = |name: &str, host: &str| match check_host(&checked(name), host) {
            Ok(()) => "ok".to_owned(),
            Err(e) => e.to_string(),
        };
        let critical = |name: &str| match checked(name).check_critical("the server's certificate") {
            Ok(()) => "ok".to_owned(),
            Err(e) => e.to_string(),
        };
        let cases: Vec<(&str, String)> = vec![
            ("by its name", host("leaf.pem", "localhost")),
            (
                "by its name, upper case, final dot",
                host("leaf.pem", "LOCALHOST."),
            ),
            ("another name", host("leaf.pem", "127.0.0.1")),
            ("by its address", host("ip.pem", "127.0.0.1")),
            (
                "not by the address's common name",
                host("ip.pem", "localhost"),
            ),
            ("for clients only", host("client.pem", "localhost")),
            ("may not sign", host("encipher.pem", "localhost")),
            ("no unknown critical extension", critical("leaf.pem")),
            ("an unknown critical extension", critical("critical.pem")),
        ];
        let expected: Vec<(&str, String)> = vec![
            ("by its name", "ok".to_owned()),
            ("by its name, upper case, final dot", "ok".to_owned()),
            (
                "another name",
                "the server's certificate (C=CH, O=rhizoid real, CN=localhost) is not for \
                 127.0.0.1: it names localhost; open the file by a name the certificate \
                 holds"
                    .to_owned(),
            ),
            ("by its address", "ok".to_owned()),
            (
                "not by the address's common name",
                "the server's certificate (C=CH, O=rhizoid real, CN=127.0.0.1 server) is \
                 not for localhost: it names 127.0.0.1; open the file by a name the \
                 certificate holds"
                    .to_owned(),
            ),
            (
                "for clients only",
                "the server's certificate (C=CH, O=rhizoid real, CN=localhost) is not a \
                 server's: its extended key usage has no serverAuth"
                    .to_owned(),
            ),
            (
                "may not sign",
                "the server's certificate (C=CH, O=rhizoid real, CN=localhost) may not \
                 sign (its key usage has no digitalSignature)"
                    .to_owned(),
            ),
            ("no unknown critical extension", "ok".to_owned()),
            (
                "an unknown critical extension",
                "the server's certificate (C=CH, O=rhizoid real, CN=localhost) has a \
                 critical extension that is not understood here (1.2.3.4): it is not \
                 trusted"
                    .to_owned(),
            ),
        ];
        assert_eq!(cases, expected);
    }

    #[test]
    fn diffie_hellman_agrees_with_another_computation() {
        // XRootD's group, the server's value for the exponent 1..=64, and
        // the client's 101..=164: values by Python's `pow`.
        let mut text = DH_PARAMS.as_bytes().to_vec();
        text.extend_from_slice(b"---BPUB---");
        text.extend_from_slice(SERVER_PUBLIC.as_bytes());
        text.extend_from_slice(b"---EPUB---");
        let offer = DhOffer::parse(&text).expect("offer");
        let exponent: Vec<u8> = (101..=164).collect();
        let agreement = agree(&offer, true, &exponent).expect("agree");
        let key = to_hex(agreement.key.as_ref());
        assert_eq!(key, "827c6e858d13d236803ddfc8988f36ae");
        // A secret whose first byte is zero (Python's `pow`, the exponent's
        // last byte 27): `ssl` keeps it, `sslnopad` (BN_bn2bin) drops it.
        let mut zero_led = exponent.clone();
        if let Some(last) = zero_led.last_mut() {
            *last = 27;
        }
        let padded = agree(&offer, true, &zero_led).expect("padded");
        assert_eq!(
            to_hex(padded.key.as_ref()),
            "005d6b792bdcf094dc565cf54348bee0"
        );
        let unpadded = agree(&offer, false, &zero_led).expect("not padded");
        assert_eq!(
            to_hex(unpadded.key.as_ref()),
            "5d6b792bdcf094dc565cf54348bee0a4"
        );
        assert_eq!(padded.text, unpadded.text);
        let mut expected = DH_PARAMS.as_bytes().to_vec();
        expected.extend_from_slice(b"---BPUB---");
        expected.extend_from_slice(CLIENT_PUBLIC.as_bytes());
        expected.extend_from_slice(b"---EPUB---");
        assert_eq!(
            String::from_utf8_lossy(&agreement.text),
            String::from_utf8_lossy(&expected)
        );

        // Values that give the secret away, small groups.
        let mut one = DH_PARAMS.as_bytes().to_vec();
        one.extend_from_slice(b"---BPUB---1---EPUB---");
        let e = agree(&DhOffer::parse(&one).expect("offer"), true, &exponent)
            .err()
            .expect("1");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman generator or value is out of range"
        );
        let small = "-----BEGIN DH PARAMETERS-----\nMAYCAQsCAQI=\n-----END DH PARAMETERS-----\n---BPUB---3---EPUB---";
        let e = DhOffer::parse(small.as_bytes()).err().expect("small");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman group has a 4-bit prime; 2048 to 8192 bits are accepted"
        );

        // Bytes around the parameters are not sent back (they would be
        // signed): the parameters are written anew.
        let mut junk = b"\xff\xff\x00\x30junk".to_vec();
        junk.extend_from_slice(&text);
        let offer = DhOffer::parse(&junk).expect("offer with junk");
        assert_eq!(offer.params_text, DH_PARAMS.as_bytes());
        let e = DhOffer::parse(b"---BPUB---AB---EPUB---")
            .err()
            .expect("no params");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman value has no DH PARAMETERS"
        );
        let e = DhOffer::parse(b"no markers").err().expect("no markers");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman value has no ---BPUB--- part"
        );
        let mut odd = DH_PARAMS.as_bytes().to_vec();
        odd.extend_from_slice(b"---BPUB---12G4---EPUB---");
        let e = DhOffer::parse(&odd).err().expect("not hex");
        assert_eq!(
            e.to_string(),
            "a Diffie-Hellman value that is not hexadecimal"
        );
    }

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

    const SERVER_PUBLIC: &str = "BAE24E141A6000754D2CF2CB90B14EB19BA82B3DAC03344BB65E5B73A2F0FA0CBF59037571DDA88A\
        9F2A32DA823C24D45FA8DA9FB029441102229219450D822EEB091AD9558FBFE1E8D941356ED54979\
        55E6F96AC0C34DB9637FB36B3CFFEDF11CBDB786C1D3EBC8BEEA3CB006D0FF9C7CD381EA43486FE7\
        1E2F9914F977F567D000A8D40CCA0EDDEC62DB929CFE5EF74A1B32C58EB9770D7E2CD4906D9FD28F\
        8C64A704067F98BCB692B0F1E9399347A18F78A134AA7982FCFF9DF92A8F44AC8C27060BCA06BD87\
        C5D5FACF7BB9A7D8EE258DFE59F6A238EFDC9646BC6F3DC2C0425B40F457F2CB4D43A524DB1B20E8\
        709D51D1B0FBB3965A103AE6A55DA348F49CE3457F39A7DDAC0D6A4507AC5EE2FA9B774B280B8983\
        6A330AA3E70DA0031B489EC22A805F61D68E96B6CE193AD4B6C323A0D3428241501E500E8B08FFA0\
        6899EDA9B7B426B91F87EBBF86557ADBF8B4956793BF8526B4E72F45BF86D26B546412540CB2609A\
        3237DBBC8CF6912C7827F1177EE4D26EA5E645C0B48CC5E9";
    const CLIENT_PUBLIC: &str = "63CC1EB76410497053BA8968596AC1F706E9507D649C274077B5189CA8657126E16B82B69E266485\
        7716B3A567CD8EB22067BF889DD71D05D9ADF0EAC99432C36FD8E9D43DFAF485E1D2729178E4AC2C\
        2A56864ECE134EBF30841825844BFF4B68E444C6B95BFCC928A1153380948AEADF1B06BB019DB925\
        A6C43781D690663636F7D9BBCFC0EF5968D52822BAF75A6F01DD2FF0AB194A09DEED3760A9279CEC\
        6C7841386120D586803CDAC52B69DFA02F60D3FFFD02E0AC674C3C4BBAC568D1C11AB4319B05171F\
        F9B25515295C9F0EB520BF44B6577CD1BDC8F04652DA13F30B66B31B270D07AF2EEF52E3C6CC2802\
        73D4B09C8DE312BEC6661D46568EEF0F74064953C4B7551D206A6BEB28F64892CD1272E923B63E5C\
        88EB642F0DB3E4A54412FD4BE02301A992A695CB28016DEA469BF4840641C89850C84B7FD81D16EF\
        2F30B865C4226B5C95B4695EB65B002CA2684FA27C502CD7E227A82CA01D7A66407E56B63212E28D\
        3C1D478D1AC819C3EC865C3E9AE9E5BB8A2DF7DA5EED3913";

    /// `printf 'XRD-GSI-RTAG-v1abcdefgh' | openssl dgst -sha256`.
    const RTAG_DIGEST: &str = "52df717c0c4b2a41dd6f047b8db48cb08677239460bca9d556b34ea7bc6762d0";

    #[test]
    fn aes_matches_openssl() {
        // printf 'hello world! this is my plaintext.' |
        //   openssl enc -aes-128-cbc -K 4242..42 -iv 2424..24 | xxd -p
        let out = encrypt(
            &[0x42; 16],
            &[0x24; 16],
            b"hello world! this is my plaintext.",
        );
        assert_eq!(&out[..16], &[0x24; 16]);
        let hex = to_hex(&out[16..]);
        assert_eq!(
            hex,
            "c7fe247ef97b21f07cbdd26cb5d346bfd27867cb00d9486723e159978fb9\
             a5f914cfb228a710de4171e396e7b6cf859e"
        );
    }
}
