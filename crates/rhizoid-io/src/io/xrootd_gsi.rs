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
//! What is not done: delegating the proxy to the server (`kXGS_pxyreq`),
//! logging in with a certificate and key that are not a proxy, and servers
//! older than XRootD's protocol version 10400 (XRootD 4.6), whose
//! Diffie-Hellman values are not signed. The server's certificate must have
//! an RSA key, and its authorities must sign with RSA.

use std::fmt::{self, Write as _};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeEncrypt as _, KeyIvInit as _};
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
use x509_cert::ext::pkix::{BasicConstraints, KeyUsage, SubjectAltName};
use x509_cert::name::Name;

/// The version announced: 10700, the first that signs a digest of the
/// random tags rather than the tags.
pub(super) const VERSION: i32 = 10_700;
/// Servers older than this send their Diffie-Hellman value unsigned.
const VERSION_DH_SIGNED: i32 = 10_400;
/// From this version on, a random tag is signed as a digest.
const VERSION_RTAG_HASH: i32 = 10_700;

// Steps (`kXGC_*`, `kXGS_*`).
const CLIENT_CERTREQ: i32 = 1000;
const CLIENT_CERT: i32 = 1001;
const SERVER_CERT: i32 = 2001;
const SERVER_PXYREQ: i32 = 2002;

// Bucket types (`kXRSBucketTypes`).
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
const CIPHER_ALG: u32 = 3025;
const MD_ALG: u32 = 3026;

/// `kOptsCreatePxy`: the client logs in with a proxy (at least two
/// certificates), as XRootD's own client does by default.
const OPTIONS_PROXY: i32 = 128;
/// The only cipher used for the session key.
const CIPHER_NAME: &str = "aes-128-cbc";
/// The only digest.
const DIGEST_NAME: &str = "sha256";
/// The context of a random tag's digest (`kXRSrtagCtx`).
const RTAG_CONTEXT: &[u8] = b"XRD-GSI-RTAG-v1";
/// The length of a random tag (`kXRSrtagLen`).
const RTAG_LEN: usize = 8;
/// The characters of a random tag, as `XrdSutRndm::GetRndmTag` draws them.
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
/// The largest proxy, certificate or revocation list file read.
const MAX_FILE: u64 = 4 << 20;

// Signature algorithms of certificates: RSA with these digests.
const SHA1_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.5");
const SHA256_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
const SHA384_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
const SHA512_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");
/// The common name, in a subject.
const COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");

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

/// Whether `signature` is `key`'s over `data` (RSA, PKCS#1 v1.5).
fn verify(
    key: &PublicKey,
    algorithm: &ObjectIdentifier,
    data: &[u8],
    signature: &[u8],
    what: &str,
) -> io::Result<bool> {
    let ok = match *algorithm {
        SHA1_RSA => key.verify(Pkcs1v15Sign::new::<Sha1>(), &Sha1::digest(data), signature),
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
                "{what} uses the algorithm {other}; RSA with SHA-1 or SHA-2 is supported"
            )));
        }
    };
    Ok(ok.is_ok())
}

/// Reads a file of at most [`MAX_FILE`] bytes; `None` when it does not
/// exist.
fn read_small(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    };
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(file, MAX_FILE + 1), &mut bytes)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_FILE {
        return Err(invalid(format!(
            "{} is larger than {MAX_FILE} bytes: not a certificate",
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

/// The user's proxy: its certificate chain (the proxy first, then who
/// issued it up to the user's certificate) and the proxy's key.
pub(super) struct Proxy {
    path: PathBuf,
    chain: Vec<Cert>,
    key: PrivateKey,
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
            .finish_non_exhaustive()
    }
}

impl Proxy {
    /// Reads a proxy file (as `voms-proxy-init` and `grid-proxy-init` write
    /// them): certificates and an unencrypted RSA key, in PEM.
    pub(super) fn load(path: &Path, now: Duration) -> io::Result<Self> {
        let at =
            |e: io::Error| io::Error::new(e.kind(), format!("the proxy {}: {e}", path.display()));
        let bytes = read_small(path)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("the proxy {} does not exist", path.display()),
            )
        })?;
        if !super::xrootd::private(path) {
            return Err(denied(format!(
                "the proxy {} can be read by others: it is not used (chmod 600 it)",
                path.display()
            )));
        }
        Self::parse(path, &bytes, now).map_err(at)
    }

    fn parse(path: &Path, bytes: &[u8], now: Duration) -> io::Result<Self> {
        let mut certs = Vec::new();
        let mut key = None;
        for (label, der) in pem_blocks(bytes)? {
            match label.as_str() {
                "CERTIFICATE" if certs.len() < MAX_CERTIFICATES => certs.push(Cert::from_der(der)?),
                "CERTIFICATE" => {
                    return Err(invalid(format!(
                        "more than {MAX_CERTIFICATES} certificates"
                    )));
                }
                "RSA PRIVATE KEY" => {
                    key = Some(
                        PrivateKey::from_pkcs1_der(&der)
                            .map_err(|e| invalid(format!("the RSA key cannot be read: {e}")))?,
                    );
                }
                "PRIVATE KEY" => {
                    key = Some(PrivateKey::from_pkcs8_der(&der).map_err(|e| {
                        invalid(format!("the key is not an RSA key that can be read: {e}"))
                    })?);
                }
                "ENCRYPTED PRIVATE KEY" => {
                    return Err(invalid(
                        "the key is encrypted: a proxy's is not (is this the user's key? \
                         make a proxy with voms-proxy-init or grid-proxy-init)",
                    ));
                }
                _ => {}
            }
        }
        let key = key.ok_or_else(|| invalid("no private key in the file"))?;
        let public = key.to_public_key();
        // The proxy is the certificate of the key; then each issuer, by
        // name, among the other certificates of the file.
        let first = certs
            .iter()
            .position(|c| c.public_key().is_ok_and(|k| k == public))
            .ok_or_else(|| invalid("no certificate of the file is the key's"))?;
        let mut chain = vec![certs.swap_remove(first)];
        while let Some(last) = chain.last() {
            if last.self_issued() {
                break;
            }
            let Some(next) = certs.iter().position(|c| c.subject() == last.issuer()) else {
                break;
            };
            chain.push(certs.swap_remove(next));
        }
        if chain.len() < 2 {
            return Err(invalid(
                "the file holds one certificate, the key's: a proxy comes with the \
                 certificate that issued it (make one with voms-proxy-init or grid-proxy-init)",
            ));
        }
        for (i, cert) in chain.iter().enumerate() {
            let whose = if i == 0 {
                "the proxy"
            } else {
                "a certificate of the proxy's chain"
            };
            cert.check_time(now, whose).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("{e}: renew it with voms-proxy-init or grid-proxy-init"),
                )
            })?;
        }
        Ok(Self {
            path: path.to_owned(),
            chain,
            key,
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
        // last certificate.
        if let Some(authority) = self.chain.iter().find(|c| c.is_ca() || c.self_issued()) {
            return name_hash(authority.subject());
        }
        let top = self
            .chain
            .last()
            .ok_or_else(|| invalid("an empty proxy chain"))?;
        name_hash(top.issuer())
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
    /// The authorities whose subject is `name`.
    fn named(&self, name: &Name) -> io::Result<(String, Vec<Cert>)> {
        let hash = name_hash(name)?;
        let mut found = Vec::new();
        for i in 0..MAX_CERTIFICATES {
            let path = self.dir.join(format!("{hash}.{i}"));
            let Some(bytes) = read_small(&path)? else {
                break;
            };
            for (label, der) in
                pem_blocks(&bytes).map_err(|e| invalid(format!("{}: {e}", path.display())))?
            {
                if label == "CERTIFICATE" {
                    let cert = Cert::from_der(der)
                        .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
                    if cert.subject() == name {
                        found.push(cert);
                    }
                }
            }
        }
        Ok((hash, found))
    }

    /// Checks the revocation list of `authority`, when there is one, for
    /// `cert`. A list that does not check is an error; one out of date is
    /// still read (what it revokes stays revoked).
    fn check_revoked(&self, authority: &Cert, key: &PublicKey, cert: &Cert) -> io::Result<()> {
        let hash = name_hash(authority.subject())?;
        let path = self.dir.join(format!("{hash}.r0"));
        let Some(bytes) = read_small(&path)? else {
            return Ok(());
        };
        let der = if bytes.starts_with(b"-----") {
            pem_blocks(&bytes)
                .map_err(|e| invalid(format!("{}: {e}", path.display())))?
                .into_iter()
                .find(|(label, _)| label == "X509 CRL")
                .map(|(_, der)| der)
                .ok_or_else(|| invalid(format!("{}: no X509 CRL in it", path.display())))?
        } else {
            bytes
        };
        let crl = CertificateList::from_der(&der)
            .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        let signature = crl.signature.as_bytes().ok_or_else(|| {
            invalid(format!(
                "{}: a signature that is not whole bytes",
                path.display()
            ))
        })?;
        let what = format!("the revocation list {}", path.display());
        if crl.tbs_cert_list.issuer != *authority.subject()
            || !verify(
                key,
                &crl.signature_algorithm.oid,
                signed_part(&der)?,
                signature,
                &what,
            )?
        {
            return Err(denied(format!(
                "{what} is not signed by {}",
                Shown(authority.subject())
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
                "the certificate of {} is revoked ({what})",
                Shown(cert.subject())
            )));
        }
        Ok(())
    }

    /// Checks that `cert` is issued, through authorities of the directory,
    /// by a root of it, that each is valid now and not revoked; the key of
    /// `cert`.
    fn verify(&self, cert: &Cert, now: Duration) -> io::Result<PublicKey> {
        let key = cert.public_key()?;
        let mut current = cert.clone();
        for below in 0..MAX_DEPTH {
            let (hash, candidates) = self.named(current.issuer())?;
            if candidates.is_empty() {
                return Err(denied(format!(
                    "{} is issued by {}, which is not a trusted authority: {} has no {hash}.0",
                    Shown(current.subject()),
                    Shown(current.issuer()),
                    self.dir.display()
                )));
            }
            let mut issuer = None;
            for candidate in candidates {
                let candidate_key = candidate.public_key()?;
                if current.signed_by(&candidate_key)? {
                    issuer = Some((candidate, candidate_key));
                    break;
                }
            }
            let (issuer, issuer_key) = issuer.ok_or_else(|| {
                denied(format!(
                    "the signature of {} does not check with the key of {} in {}",
                    Shown(current.subject()),
                    Shown(current.issuer()),
                    self.dir.display()
                ))
            })?;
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
            issuer.check_time(now, "the authority")?;
            self.check_revoked(&issuer, &issuer_key, &current)?;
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

/// Whether a certificate's name (`*.cern.ch`, `eos.cern.ch`) is `host`'s.
fn host_matches(pattern: &str, host: &str) -> bool {
    let (pattern, host) = (pattern.to_ascii_lowercase(), host.to_ascii_lowercase());
    match pattern.strip_prefix("*.") {
        Some(domain) => host
            .split_once('.')
            .is_some_and(|(label, rest)| !label.is_empty() && rest == domain),
        None => pattern == host,
    }
}

/// Checks that the server's certificate names `host`: in its alternative
/// names when it has some, else in its (first) common name, which XRootD
/// writes `[*/]host` (as `XrdSecProtocolgsi` without `TrustDNS`).
fn check_host(cert: &Cert, host: &str) -> io::Result<()> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let mut names = Vec::new();
    if let Ok(Some((_, SubjectAltName(general)))) = cert
        .cert
        .tbs_certificate()
        .get_extension::<SubjectAltName>()
    {
        for name in general {
            if let GeneralName::DnsName(dns) = name {
                names.push(dns.to_string());
            }
        }
    }
    if names.is_empty() {
        let cn = cert.subject().iter().find(|a| a.oid == COMMON_NAME);
        if let Some(cn) = cn.and_then(|a| canonical_string(a.value.header().tag(), a.value.value()))
        {
            // `host/eos.cern.ch`: the part after the service.
            names.push(
                cn.split_once('/')
                    .map_or(cn.as_str(), |(_, h)| h)
                    .to_owned(),
            );
        }
    }
    if names.iter().any(|n| host_matches(n, host)) {
        return Ok(());
    }
    Err(denied(format!(
        "the server's certificate ({}) is not for {host}: it names {}",
        Shown(cert.subject()),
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
        let bits = u32::try_from(p.len().saturating_mul(8)).unwrap_or(u32::MAX);
        if !(MIN_DH_BITS..=MAX_DH_BITS).contains(&bits) {
            return Err(unsupported(format!(
                "the server's Diffie-Hellman group has a {bits}-bit prime; \
                 {MIN_DH_BITS} to {MAX_DH_BITS} bits are accepted"
            )));
        }
        let precision = bits.next_multiple_of(64);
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
    key: [u8; 16],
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
    let x = BoxedUint::from_be_slice(exponent, offer.p.bits_precision())
        .map_err(|_| invalid("a Diffie-Hellman exponent too long"))?;
    let ours = BoxedMontyForm::new(offer.g.clone(), &params)
        .pow_bounded_exp(&x, DH_EXPONENT_BITS)
        .retrieve();
    let secret = BoxedMontyForm::new(offer.public.clone(), &params)
        .pow_bounded_exp(&x, DH_EXPONENT_BITS)
        .retrieve();
    if !in_range(&secret) {
        return Err(invalid("the Diffie-Hellman secret is degenerate"));
    }
    let size = offer.p.bit_width().div_ceil(8);
    let size = usize::try_from(size).map_err(|_| invalid("a prime too long"))?;
    let full = secret.to_be_bytes();
    let full = full
        .get(full.len().saturating_sub(size)..)
        .unwrap_or_default();
    let secret = if padded {
        full
    } else {
        let zeros = full.iter().take_while(|&&b| b == 0).count();
        full.get(zeros..).unwrap_or_default()
    };
    let key: [u8; 16] = secret
        .first_chunk::<16>()
        .copied()
        .ok_or_else(|| invalid("a Diffie-Hellman secret shorter than a key"))?;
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
    Ok(bytes
        .iter()
        .map(|&b| RTAG_CHARS.get(usize::from(b % 64)).copied().unwrap_or(b'.'))
        .collect())
}

/// The client's state between the two messages it sends.
pub(super) struct Handshake {
    host: String,
    user: Option<String>,
    offer: Offer,
    proxy: Proxy,
    authorities: Authorities,
    now: Duration,
    /// The random tag sent, which the server must sign.
    rtag: Vec<u8>,
}

impl fmt::Debug for Handshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handshake")
            .field("host", &self.host)
            .field("offer", &self.offer)
            .field("proxy", &self.proxy)
            .finish_non_exhaustive()
    }
}

impl Handshake {
    /// The first message (`kXGC_certreq`), for a server at `host` that
    /// offers `offer`.
    pub(super) fn start(
        host: &str,
        user: Option<&str>,
        offer: Offer,
        proxy: Proxy,
        authorities: Authorities,
    ) -> io::Result<(Self, Vec<u8>)> {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let rtag = new_rtag()?;
        let mut main = Buffer::new(CLIENT_CERTREQ);
        main.set(RTAG, rtag.clone());
        let mut out = Buffer::new(CLIENT_CERTREQ);
        let module = if offer.padded { "ssl" } else { "sslnopad" };
        out.set(CRYPTOMOD, module.as_bytes().to_vec());
        out.set(VERSION_BUCKET, VERSION.to_be_bytes().to_vec());
        out.set(ISSUER_HASH, proxy.issuer_hash()?.into_bytes());
        out.set(CLIENT_OPTIONS, OPTIONS_PROXY.to_be_bytes().to_vec());
        out.set(MAIN, main.serialize());
        let handshake = Self {
            host: host.to_owned(),
            user: user.map(str::to_owned),
            offer,
            proxy,
            authorities,
            now,
            rtag,
        };
        Ok((handshake, out.serialize()))
    }

    /// The second message (`kXGC_cert`), in answer to the server's
    /// `kXGS_cert`; the server's certificate and signatures are checked
    /// first.
    pub(super) fn answer(&self, server: &[u8]) -> io::Result<Vec<u8>> {
        let mut iv = [0u8; 16];
        random(&mut iv)?;
        let mut exponent = [0u8; 64];
        random(&mut exponent)?;
        self.answer_with(server, &iv, &exponent)
    }

    fn answer_with(&self, server: &[u8], iv: &[u8; 16], exponent: &[u8]) -> io::Result<Vec<u8>> {
        let mut global = Buffer::parse(server)?;
        if global.protocol != "gsi" {
            return Err(invalid(format!(
                "the server answers the GSI login with protocol {:?}",
                global.protocol
            )));
        }
        match global.step {
            SERVER_CERT => {}
            SERVER_PXYREQ => {
                return Err(unsupported(
                    "the server asks for a delegated proxy, which is not supported",
                ));
            }
            other => {
                return Err(invalid(format!(
                    "the server's GSI answer is step {other}, where {SERVER_CERT} (kXGS_cert) \
                     was expected"
                )));
            }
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
        server_cert.check_time(self.now, "the server's certificate")?;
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
        let signed = main
            .get(SIGNED_RTAG)
            .ok_or_else(|| invalid("the server's GSI answer does not sign the client's tag"))?;
        let recovered = recover(&server_key, signed, "the client's random tag")?;
        if recovered != rtag_signed_value(&self.rtag, self.offer.version) {
            return Err(denied(
                "the server signs another random tag than the client's: not the server's key",
            ));
        }
        main.remove(SIGNED_RTAG);
        if let Some(tag) = main.get(RTAG) {
            // Only a tag can be signed: a value of the server's choosing,
            // signed without a digest, could be a signature of anything.
            if tag.len() != RTAG_LEN || tag.iter().any(|&b| b > 0x7F) {
                return Err(invalid("the server's random tag is not 8 ASCII characters"));
            }
            let signed = self
                .proxy
                .sign(&rtag_signed_value(tag, self.offer.version))?;
            main.remove(RTAG);
            main.set(SIGNED_RTAG, signed);
        }
        main.remove(MESSAGE);
        main.set(X509, self.proxy.chain_pem()?);
        if let Some(user) = &self.user {
            main.set(USER, user.as_bytes().to_vec());
        }
        main.set(RTAG, new_rtag()?);
        main.step = CLIENT_CERT;

        global.remove(X509);
        global.remove(CIPHER);
        global.set(CIPHER_ALG, format!("{CIPHER_NAME}#16").into_bytes());
        global.set(MD_ALG, DIGEST_NAME.as_bytes().to_vec());
        global.set(MAIN, encrypt(&agreement.key, iv, &main.serialize()));
        global.set(CIPHER, self.proxy.sign(&agreement.text)?);
        global.set(PUBLIC_KEY, self.proxy.public_pem()?);
        global.step = CLIENT_CERT;
        Ok(global.serialize())
    }
}

/// Why a server goes on after the client's certificate, where the login
/// ends: a delegated proxy is asked for (not supported), or a step that
/// is not XRootD's.
pub(super) fn after_certificate(answer: &[u8]) -> io::Error {
    match Buffer::parse(answer) {
        Ok(buffer) if buffer.step == SERVER_PXYREQ => {
            unsupported("the server asks for a delegated proxy, which is not supported")
        }
        Ok(buffer) => invalid(format!(
            "the server's GSI answer to the client's certificate is step {}, where the login \
             was to end",
            buffer.step
        )),
        Err(e) => e,
    }
}

/// Where the proxy is: the path given, else where XRootD's client looks
/// (`XrdSecGSIUSERPROXY`, `X509_USER_PROXY`, `/tmp/x509up_u<uid>`). A
/// path named that is not there is an error; `Ok(Err)` with the places
/// looked at when none is named and the default is not there.
pub(super) fn find_proxy(given: Option<&Path>) -> io::Result<Result<PathBuf, Vec<String>>> {
    // A proxy named, by the options or a variable, must be there.
    let named = given
        .map(|path| ("XrootdOptions::x509_proxy", path.to_owned()))
        .or_else(|| {
            ["XrdSecGSIUSERPROXY", "X509_USER_PROXY"]
                .into_iter()
                .find_map(|name| {
                    std::env::var_os(name)
                        .filter(|v| !v.is_empty())
                        .map(|v| (name, PathBuf::from(v)))
                })
        });
    if let Some((label, path)) = named {
        if !path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "the proxy {} ({label}) does not exist: make one with voms-proxy-init or \
                     grid-proxy-init",
                    path.display()
                ),
            ));
        }
        return Ok(Ok(path));
    }
    let Some(uid) = super::xrootd::user_id() else {
        return Ok(Err(Vec::new()));
    };
    let path = PathBuf::from(format!("/tmp/x509up_u{uid}"));
    if path.exists() {
        return Ok(Ok(path));
    }
    Ok(Err(vec![path.display().to_string()]))
}

/// The directory of trusted authorities: the one given, else
/// `XrdSecGSICADIR`, `X509_CERT_DIR`, `/etc/grid-security/certificates`.
pub(super) fn find_authorities(given: Option<&Path>) -> io::Result<Authorities> {
    let (label, dir) = match given {
        Some(dir) => ("XrootdOptions::x509_cert_dir".to_owned(), dir.to_owned()),
        None => ["XrdSecGSICADIR", "X509_CERT_DIR"]
            .iter()
            .find_map(|name| {
                std::env::var_os(name)
                    .filter(|v| !v.is_empty())
                    .map(|v| ((*name).to_owned(), PathBuf::from(v)))
            })
            .unwrap_or_else(|| {
                (
                    "the default".to_owned(),
                    PathBuf::from("/etc/grid-security/certificates"),
                )
            }),
    };
    if !dir.is_dir() {
        let what_to_do = if given.is_some() {
            "name one that is there".to_owned()
        } else if label == "the default" {
            "install the grid's (IGTF) there, or name another with X509_CERT_DIR or \
             XrootdOptions::x509_cert_dir"
                .to_owned()
        } else {
            format!("correct {label}, or name another with XrootdOptions::x509_cert_dir")
        };
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "the directory of trusted authorities {} ({label}) does not exist: {what_to_do}",
                dir.display()
            ),
        ));
    }
    Ok(Authorities { dir })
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

    #[test]
    fn hosts_match_names_and_wildcards() {
        assert!(host_matches("eos.cern.ch", "EOS.cern.ch"));
        assert!(host_matches("*.cern.ch", "eos.cern.ch"));
        assert!(!host_matches("*.cern.ch", "a.eos.cern.ch"));
        assert!(!host_matches("*.cern.ch", "cern.ch"));
        assert!(!host_matches("eos.cern.ch", "eos.cern.ch.evil"));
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

    fn now() -> Duration {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("now")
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
        let text = format!("{CERT}{KEY}");
        let e = Proxy::parse(Path::new("p"), text.as_bytes(), now()).expect_err("alone");
        assert_eq!(
            e.to_string(),
            "the file holds one certificate, the key's: a proxy comes with the certificate that \
             issued it (make one with voms-proxy-init or grid-proxy-init)"
        );
        let e = Proxy::parse(Path::new("p"), CERT.as_bytes(), now()).expect_err("no key");
        assert_eq!(e.to_string(), "no private key in the file");
        let encrypted =
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
        let e = Proxy::parse(
            Path::new("p"),
            format!("{CERT}{encrypted}").as_bytes(),
            now(),
        )
        .expect_err("encrypted");
        assert!(e.to_string().starts_with("the key is encrypted"), "{e}");
        let e = pem_blocks(b"-----BEGIN CERTIFICATE-----\nAAAA\n").expect_err("no end");
        assert_eq!(
            e.to_string(),
            "a PEM block \"CERTIFICATE\" without its END line"
        );
    }

    #[test]
    fn authorities_are_found_by_hash() {
        let dir = std::env::temp_dir().join(format!("rhizoid-gsi-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let authorities = Authorities { dir: dir.clone() };
        // Not there, then there as `<hash>.0`: a root is its own issuer.
        let e = authorities.verify(&cert(), now()).expect_err("missing");
        assert_eq!(
            e.to_string(),
            format!(
                "C=CH, O=Test  Grid, OU=Some Unit, CN=  Mixed Case   Name  is issued by \
                 C=CH, O=Test  Grid, OU=Some Unit, CN=  Mixed Case   Name , which is not a \
                 trusted authority: {} has no deafc2fd.0",
                dir.display()
            )
        );
        std::fs::write(dir.join("deafc2fd.0"), CERT).expect("write");
        let key = authorities.verify(&cert(), now()).expect("verify");
        assert_eq!(key, holder().key.to_public_key());
        // After it expires.
        let later = Duration::from_secs(5_000_000_000);
        let e = authorities.verify(&cert(), later).expect_err("expired");
        assert!(
            e.to_string().ends_with("expired on 2126-11-14T08:38:45Z"),
            "{e}"
        );
        std::fs::remove_dir_all(&dir).ok();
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
        let key = to_hex(&agreement.key);
        assert_eq!(key, "827c6e858d13d236803ddfc8988f36ae");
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
            "the server's Diffie-Hellman group has a 8-bit prime; 2048 to 8192 bits are accepted"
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
