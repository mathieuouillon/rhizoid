//! The grid's X.509, for GSI logins (features `xrootd-gsi` and
//! `dcap-gsi`), in pure Rust (`RustCrypto`): the user's proxy, the
//! authorities a server's certificate is checked against (a directory of
//! `<hash>.0` certificates and `<hash>.r0` revocation lists, as grid sites
//! install them), and the checks of a host's certificate.
//!
//! The server's certificate must have an RSA key of at least 2048 bits,
//! and its authorities must sign with RSA and SHA-2. Only the server's own
//! certificate is taken from the server: its authorities come from the
//! directory, found by the hash of their names, as OpenSSL finds them.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rsa::pkcs1::DecodeRsaPrivateKey as _;
use rsa::pkcs8::{DecodePrivateKey as _, DecodePublicKey as _};
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Sign, PrivateKey, PublicKey};
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha384, Sha512};
use x509_cert::Certificate;
use x509_cert::crl::CertificateList;
use x509_cert::der::oid::ObjectIdentifier;
use x509_cert::der::{Decode as _, Encode as _, Header, Reader as _, SliceReader, Tag};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAltName};
use x509_cert::name::Name;
use zeroize::Zeroizing;

/// The most authorities between a certificate and its root.
pub(super) const MAX_DEPTH: usize = 8;
/// The most certificates read from a proxy file, or files tried for one
/// authority hash (`<hash>.0`, `<hash>.1`, ...).
pub(super) const MAX_CERTIFICATES: usize = 16;
/// The largest proxy or certificate file read.
pub(super) const MAX_FILE: u64 = 4 << 20;
/// The largest revocation list read: some national authorities' are
/// tens of MiB.
pub(super) const MAX_CRL: u64 = 256 << 20;
/// The smallest RSA key trusted in the server's chain.
pub(super) const MIN_RSA_BITS: u32 = 2048;

// Signature algorithms: RSA with these digests (SHA-1, no longer trusted,
// to name it).
pub(super) const SHA1_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.5");
pub(super) const SHA256_RSA: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
pub(super) const SHA384_RSA: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
pub(super) const SHA512_RSA: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");
/// The common name, in a subject.
pub(super) const COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
/// RFC 3820's `ProxyCertInfo`, and the one of the Globus proxies before it.
pub(super) const PROXY_CERT_INFO: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.1.14");
pub(super) const PROXY_CERT_INFO_GT3: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.4.1.3536.1.222");
/// `serverAuth` and `anyExtendedKeyUsage`, of the extended key usage.
pub(super) const SERVER_AUTH: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1");
pub(super) const ANY_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37.0");
/// The extensions of a certificate understood here: basic constraints, key
/// usage, extended key usage, alternative names, policies, key ids. A
/// critical extension of another kind (name constraints, policy
/// constraints) makes a certificate untrusted, as RFC 5280 says.
pub(super) const KNOWN_EXTENSIONS: [ObjectIdentifier; 7] = [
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
pub(super) const KNOWN_CRL_EXTENSIONS: [ObjectIdentifier; 2] = [
    ObjectIdentifier::new_unwrap("2.5.29.20"),
    ObjectIdentifier::new_unwrap("2.5.29.35"),
];
pub(super) const DELTA_CRL: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.27");

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(super) fn unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}

pub(super) fn denied(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

/// A certificate, and the bytes it was read from.
#[derive(Clone, Debug)]
pub(super) struct Cert {
    pub(super) der: Vec<u8>,
    pub(super) cert: Certificate,
}

impl Cert {
    pub(super) fn from_der(der: Vec<u8>) -> io::Result<Self> {
        let cert = Certificate::from_der(&der)
            .map_err(|e| invalid(format!("a certificate that cannot be read: {e}")))?;
        Ok(Self { der, cert })
    }

    pub(super) fn subject(&self) -> &Name {
        self.cert.tbs_certificate().subject()
    }

    pub(super) fn issuer(&self) -> &Name {
        self.cert.tbs_certificate().issuer()
    }

    pub(super) fn self_issued(&self) -> bool {
        self.subject() == self.issuer()
    }

    pub(super) fn is_ca(&self) -> bool {
        matches!(
            self.cert
                .tbs_certificate()
                .get_extension::<BasicConstraints>(),
            Ok(Some((_, BasicConstraints { ca: true, .. })))
        )
    }

    /// How many authorities may come between this one and a host's or a
    /// user's certificate (`pathLenConstraint`), when it says.
    pub(super) fn path_len(&self) -> Option<u8> {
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
    pub(super) fn signs_certificates(&self) -> bool {
        match self.cert.tbs_certificate().get_extension::<KeyUsage>() {
            Ok(Some((_, usage))) => usage.key_cert_sign(),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Whether the certificate's key may sign revocation lists.
    pub(super) fn signs_revocation_lists(&self) -> bool {
        match self.cert.tbs_certificate().get_extension::<KeyUsage>() {
            Ok(Some((_, usage))) => usage.crl_sign(),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Checks that every critical extension is one understood here.
    pub(super) fn check_critical(&self, whose: &str) -> io::Result<()> {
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
    pub(super) fn is_proxy(&self) -> bool {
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

    pub(super) fn public_key(&self) -> io::Result<PublicKey> {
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
    pub(super) fn strong_key(&self, whose: &str) -> io::Result<PublicKey> {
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
    pub(super) fn check_time(&self, now: Duration, whose: &str) -> io::Result<()> {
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

    /// Whether `issuer` signed this certificate.
    pub(super) fn signed_by(&self, issuer: &PublicKey) -> io::Result<bool> {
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
pub(super) fn signed_part(der: &[u8]) -> io::Result<&[u8]> {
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
pub(super) fn decode_crl(der: &[u8]) -> x509_cert::der::Result<CertificateList> {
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
pub(super) fn verify(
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
pub(super) fn read_small(path: &Path, what: &str, limit: u64) -> io::Result<Option<Vec<u8>>> {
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
pub(super) fn pem_blocks(text: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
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
pub(super) fn canonical_name(name: &Name) -> io::Result<Vec<u8>> {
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
pub(super) fn canonical_string(tag: Tag, bytes: &[u8]) -> Option<String> {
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
pub(super) fn string_value(tag: Tag, bytes: &[u8]) -> Option<String> {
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
pub(super) struct Shown<'a>(pub(super) &'a Name);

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
pub(super) fn short_name(oid: &ObjectIdentifier) -> Option<&'static str> {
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
pub(super) fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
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
    pub(super) path: PathBuf,
    pub(super) chain: Vec<Cert>,
    pub(super) key: PrivateKey,
    /// The user's own certificate, not a proxy: it is never delegated.
    pub(super) user_certificate: bool,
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
    /// must be the user's own, readable by no one else. `options` names the
    /// options' type that gave the path, for messages.
    pub(super) fn load(path: &Path, now: Duration, options: &str) -> io::Result<Self> {
        let at =
            |e: io::Error| io::Error::new(e.kind(), format!("the proxy {}: {e}", path.display()));
        let uid = super::xrootd_env::effective_uid();
        let bytes = super::xrootd_env::read_private(path, "the proxy", MAX_FILE, uid)?
            .map(Zeroizing::new)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "the proxy {} ({options}::x509_proxy) does not exist: make one with \
                         voms-proxy-init or grid-proxy-init",
                        path.display()
                    ),
                )
            })?;
        Self::parse(path, &bytes, now).map_err(at)
    }

    /// Reads a user's certificate (`usercert.pem`: the certificate, and
    /// maybe its authorities) and key (`userkey.pem`, not encrypted, the
    /// user's own and readable by no one else), in PEM. Only XRootD's GSI
    /// login takes them; dcap's needs a proxy.
    #[cfg(feature = "xrootd-gsi")]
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

    pub(super) fn parse(path: &Path, bytes: &[u8], now: Duration) -> io::Result<Self> {
        Self::parse_as(path, bytes, now, true)
    }

    /// Reads a proxy (`proxy`), or a user's certificate and key.
    #[expect(
        clippy::too_many_lines,
        reason = "the checks of a proxy file, in order"
    )]
    pub(super) fn parse_as(
        path: &Path,
        bytes: &[u8],
        now: Duration,
        proxy: bool,
    ) -> io::Result<Self> {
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
                        "the key's certificate ({lead}) is not a proxy: make a proxy of it with \
                         voms-proxy-init or grid-proxy-init (over XRootD, a user's certificate \
                         and key are also given with XrootdOptions::x509_cert_and_key)"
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
}

/// The trusted authorities: a directory of certificates named by the hash
/// of their subject (`<hash>.0`), and revocation lists (`<hash>.r0`).
#[derive(Debug)]
pub(super) struct Authorities {
    pub(super) dir: PathBuf,
    /// The options' type that names the directory (`XrootdOptions`,
    /// `DcapOptions`), for messages.
    pub(super) options: &'static str,
}

impl Authorities {
    /// What to do when the directory lacks an authority, or has an old one.
    pub(super) fn update(&self) -> String {
        format!(
            "install the grid's authorities (IGTF) in {}, or name another directory with \
             {}::x509_cert_dir",
            self.dir.display(),
            self.options
        )
    }

    /// The authorities whose subject is `name`.
    pub(super) fn named(&self, name: &Name) -> io::Result<(String, Vec<Cert>)> {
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
    pub(super) fn check_revoked(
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
    pub(super) fn verify(&self, cert: &Cert, now: Duration) -> io::Result<PublicKey> {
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
pub(super) fn read_crl(path: &Path) -> io::Result<Option<Vec<u8>>> {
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
pub(super) fn host_matches(pattern: &str, host: &str) -> bool {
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
pub(super) fn check_host(cert: &Cert, host: &str) -> io::Result<()> {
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

/// Checks the certificate a server shows, before anything it signed: a
/// host's (not an authority's), valid now, without a critical extension
/// not understood here, for `host`, and issued through `authorities`;
/// its key.
pub(super) fn check_server(
    cert: &Cert,
    host: &str,
    authorities: &Authorities,
    now: Duration,
) -> io::Result<PublicKey> {
    if cert.is_ca() || cert.self_issued() {
        return Err(denied(format!(
            "the server's certificate ({}) is an authority's, not a host's",
            Shown(cert.subject())
        )));
    }
    cert.check_time(now, "the server's certificate")
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("{e}: check this computer's clock, or tell the server's administrators"),
            )
        })?;
    cert.check_critical("the server's certificate")?;
    check_host(cert, host)?;
    authorities.verify(cert, now)
}

/// The directory of trusted authorities given, which must be one;
/// `options` names the options' type that gives it, for messages.
pub(super) fn authorities(given: Option<&Path>, options: &'static str) -> io::Result<Authorities> {
    let Some(dir) = given else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "no directory of trusted authorities was given: name it with \
                 {options}::x509_cert_dir, or install the grid's (IGTF) in {} and start \
                 from {options}::from_env()",
                super::xrootd_env::GRID_CERTIFICATES
            ),
        ));
    };
    super::xrootd_env::check_dir(
        dir,
        &format!("{options}::x509_cert_dir"),
        "name one that is there",
    )?;
    Ok(Authorities {
        dir: dir.to_owned(),
        options,
    })
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv6Addr};

    use rcgen::{
        BasicConstraints, CertificateParams, CertificateRevocationListParams, CertifiedIssuer,
        CustomExtension, DistinguishedName, DnType, IsCa, Issuer, KeyIdMethod, KeyPair,
        PKCS_RSA_SHA256, SanType, SerialNumber, SigningKey as _,
    };
    use x509_cert::der::asn1::{BitString, OctetString};
    use x509_cert::ext::Extension;

    use super::*;

    const ROOT: [(DnType, &str); 3] = [
        (DnType::CountryName, "CH"),
        (DnType::OrganizationName, "rhizoid tests"),
        (DnType::CommonName, "rhizoid test CA"),
    ];
    const USER: [(DnType, &str); 3] = [
        (DnType::CountryName, "CH"),
        (DnType::OrganizationName, "rhizoid tests"),
        (DnType::CommonName, "Test User"),
    ];
    const HOST: [(DnType, &str); 3] = [
        (DnType::CountryName, "CH"),
        (DnType::OrganizationName, "rhizoid tests"),
        (DnType::CommonName, "localhost"),
    ];

    /// A time within every certificate made here (rcgen's are valid from
    /// 1975 to 4096): 2027-01-15.
    fn now() -> Duration {
        Duration::from_hours(500_000)
    }

    /// A directory removed when the test ends, passed or not.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("rhizoid-x509-unit-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }

        fn authorities(&self) -> Authorities {
            Authorities {
                dir: self.0.clone(),
                options: "XrootdOptions",
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A 2048-bit RSA key of `tests/data/gsi`, in PEM.
    fn key_pem(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/gsi")
                .join(format!("{name}.pem")),
        )
        .expect("a test key")
    }

    fn key(name: &str) -> KeyPair {
        KeyPair::from_pem_and_sign_algo(&key_pem(name), &PKCS_RSA_SHA256).expect("an RSA key")
    }

    fn params(name: &[(DnType, &str)]) -> CertificateParams {
        let mut p = CertificateParams::new(Vec::<String>::new()).expect("params");
        let mut dn = DistinguishedName::new();
        for (t, v) in name {
            dn.push(t.clone(), *v);
        }
        p.distinguished_name = dn;
        p
    }

    fn cert(c: &rcgen::Certificate) -> Cert {
        Cert::from_der(c.der().to_vec()).expect("cert")
    }

    fn root(constraint: BasicConstraints) -> CertifiedIssuer<'static, KeyPair> {
        let mut p = params(&ROOT);
        p.is_ca = IsCa::Ca(constraint);
        CertifiedIssuer::self_signed(p, key("ca")).expect("root")
    }

    /// A proxy file of a user (`user`, of the key `user`): the proxy (RFC
    /// 3820), its key, the user's certificate.
    fn proxy_file(user: &rcgen::Certificate, user_params: CertificateParams) -> String {
        let mut name = USER.to_vec();
        name.push((DnType::CustomDnType(vec![2, 5, 4, 3]), "1234567890"));
        let mut p = params(&name);
        let mut info = CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 14],
            vec![
                0x30, 0x0c, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x15, 0x01,
            ],
        );
        info.set_criticality(true);
        p.custom_extensions = vec![info];
        let issuer = Issuer::new(user_params, key("user"));
        let proxy = p.signed_by(&key("proxy"), &issuer).expect("proxy");
        format!("{}{}{}", proxy.pem(), key_pem("proxy"), user.pem())
    }

    #[test]
    fn legacy_proxies_are_named_as_their_issuer_and_one_more_common_name() {
        let user = Issuer::new(params(&USER), key("user"));
        let is_proxy = |name: &[(DnType, &str)]| {
            cert(&params(name).signed_by(&key("proxy"), &user).expect("cert")).is_proxy()
        };
        let cn = DnType::CustomDnType(vec![2, 5, 4, 3]);
        let with = |last: (DnType, &'static str)| {
            let mut name = USER.to_vec();
            name.push(last);
            name
        };
        assert!(is_proxy(&with((cn.clone(), "proxy"))));
        assert!(is_proxy(&with((cn.clone(), "limited proxy"))));
        assert!(!is_proxy(&with((cn.clone(), "1234567890"))));
        assert!(!is_proxy(&with((DnType::OrganizationalUnitName, "proxy"))));
        // Under another name than its issuer's.
        let mut elsewhere = with((cn, "proxy"));
        elsewhere[1].1 = "elsewhere";
        assert!(!is_proxy(&elsewhere));
    }

    #[test]
    fn certificates_are_valid_from_their_first_second_to_their_last() {
        let mut p = params(&USER);
        p.not_before = rcgen::date_time_ymd(2026, 1, 1);
        p.not_after = rcgen::date_time_ymd(2027, 1, 1);
        let c = cert(&p.self_signed(&key("user")).expect("cert"));
        let validity = c.cert.tbs_certificate().validity();
        let from = validity.not_before.to_unix_duration();
        let to = validity.not_after.to_unix_duration();
        let second = Duration::from_secs(1);
        assert!(c.check_time(from, "it").is_ok());
        assert!(c.check_time(to, "it").is_ok());
        let said = |now| c.check_time(now, "it").expect_err("outside").to_string();
        assert_eq!(
            said(from.saturating_sub(second)),
            "it (C=CH, O=rhizoid tests, CN=Test User) is valid from 2026-01-01T00:00:00Z only"
        );
        assert_eq!(
            said(to + second),
            "it (C=CH, O=rhizoid tests, CN=Test User) expired on 2027-01-01T00:00:00Z"
        );
    }

    /// The dashes that end a block are not those that begin the next one,
    /// as where two files were joined without a line end.
    #[test]
    fn pem_blocks_start_after_the_one_before() {
        let joined = "-----BEGIN X-----\nAAAA\n-----END X-----BEGIN Y-----\n";
        let x = || ("X".to_owned(), vec![0; 3]);
        assert_eq!(pem_blocks(joined.as_bytes()).expect("joined"), [x()]);
        let apart = joined.replace("X-----BEGIN", "X-----\n-----BEGIN") + "AAEC\n-----END Y-----";
        assert_eq!(
            pem_blocks(apart.as_bytes()).expect("apart"),
            [x(), ("Y".to_owned(), vec![0, 1, 2])]
        );
    }

    #[test]
    fn small_files_are_read_up_to_their_limit() {
        let dir = TempDir::new("small");
        let path = dir.0.join("four");
        std::fs::write(&path, b"abcd").expect("write");
        assert_eq!(
            read_small(&path, "the file", 4).expect("read"),
            Some(b"abcd".to_vec())
        );
        let e = read_small(&path, "the file", 3).expect_err("too large");
        assert_eq!(
            e.to_string(),
            format!(
                "the file {} is larger than 3 bytes: is it the right file?",
                path.display()
            )
        );
        assert_eq!(
            read_small(&dir.0.join("none"), "the file", 4).expect("missing"),
            None
        );
    }

    #[test]
    fn der_lengths_are_short_below_128_bytes() {
        for len in [0, 0x7F, 0x80, 0xFF, 0x100, 0x1_0000] {
            let content = vec![7; len];
            let der = OctetString::new(content.clone())
                .expect("octets")
                .to_der()
                .expect("der");
            assert_eq!(tlv(0x04, &content), der, "{len} bytes");
        }
    }

    #[test]
    fn proxy_files_hold_at_most_16_certificates() {
        let user = params(&USER)
            .signed_by(&key("user"), &root(BasicConstraints::Unconstrained))
            .expect("user");
        let file = proxy_file(&user, params(&USER));
        let other = params(&[(DnType::CommonName, "unrelated")])
            .self_signed(&key("server"))
            .expect("other")
            .pem();
        let with = |n: usize| format!("{file}{}", other.repeat(n));
        let proxy = Proxy::parse(Path::new("p"), with(14).as_bytes(), now()).expect("16");
        assert_eq!(proxy.chain.len(), 2);
        let e = Proxy::parse(Path::new("p"), with(15).as_bytes(), now()).expect_err("17");
        assert_eq!(
            e.to_string(),
            "more than 16 certificates: is it the right file?"
        );
    }

    #[test]
    fn users_certificates_are_not_authorities() {
        let ca = root(BasicConstraints::Unconstrained);
        // The user's certificate an authority's, issued by another, or its
        // own issuer.
        let authority_params = || {
            let mut p = params(&USER);
            p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            p
        };
        let authority = authority_params()
            .signed_by(&key("user"), &ca)
            .expect("authority");
        let own = params(&USER).self_signed(&key("user")).expect("own");
        for (user, user_params) in [(&authority, authority_params()), (&own, params(&USER))] {
            let e = Proxy::parse(
                Path::new("p"),
                proxy_file(user, user_params).as_bytes(),
                now(),
            )
            .expect_err("a proxy of an authority");
            assert_eq!(
                e.to_string(),
                "the file holds the proxy without the user's certificate, which issued it: \
                 make a new proxy with voms-proxy-init or grid-proxy-init"
            );
            let e = Proxy::parse_as(
                Path::new("c"),
                format!("{}{}", key_pem("user"), user.pem()).as_bytes(),
                now(),
                false,
            )
            .expect_err("an authority as a user");
            assert_eq!(
                e.to_string(),
                "the key's certificate (C=CH, O=rhizoid tests, CN=Test User) is not a user's: \
                 it is an authority's"
            );
        }
        // Issued by an authority, it is one.
        let user = params(&USER).signed_by(&key("user"), &ca).expect("user");
        let proxy = Proxy::parse(
            Path::new("p"),
            proxy_file(&user, params(&USER)).as_bytes(),
            now(),
        )
        .expect("a proxy");
        assert_eq!(proxy.chain.len(), 2);
        let certificate = Proxy::parse_as(
            Path::new("c"),
            format!("{}{}", key_pem("user"), user.pem()).as_bytes(),
            now(),
            false,
        )
        .expect("a user's certificate");
        assert_eq!(certificate.chain.len(), 1);
    }

    #[test]
    fn authorities_allowing_no_authority_below_issue_hosts() {
        let dir = TempDir::new("path-len");
        let ca = root(BasicConstraints::Constrained(0));
        let ca_cert = cert(ca.as_ref());
        let hash = name_hash(ca_cert.subject()).expect("hash");
        std::fs::write(dir.0.join(format!("{hash}.0")), ca.pem()).expect("write");
        let host = cert(&params(&HOST).signed_by(&key("server"), &ca).expect("host"));
        let key = dir.authorities().verify(&host, now()).expect("a host");
        assert_eq!(key, host.public_key().expect("key"));
    }

    #[test]
    fn hosts_are_named_by_their_ipv6_address() {
        let mut p = params(&[(DnType::CommonName, "server")]);
        p.subject_alt_names = vec![SanType::IpAddress(IpAddr::V6(Ipv6Addr::LOCALHOST))];
        let host = cert(&p.self_signed(&key("server")).expect("host"));
        check_host(&host, "[::1]").expect("::1");
        assert_eq!(
            check_host(&host, "::2").expect_err("::2").to_string(),
            "the server's certificate (CN=server) is not for ::2: it names ::1; open the file \
             by a name the certificate holds"
        );
    }

    #[test]
    fn servers_showing_their_own_issuer_are_refused() {
        let dir = TempDir::new("self-issued");
        let mut p = params(&HOST);
        p.subject_alt_names = vec![SanType::DnsName("localhost".try_into().expect("dns"))];
        let host = cert(&p.self_signed(&key("server")).expect("host"));
        let e = check_server(&host, "localhost", &dir.authorities(), now()).expect_err("own");
        assert_eq!(
            e.to_string(),
            "the server's certificate (C=CH, O=rhizoid tests, CN=localhost) is an \
             authority's, not a host's"
        );
    }

    /// What checking a host's certificate against a revocation list of
    /// its authority says at `now`, the list given extensions and dates.
    fn revocation(extension: Option<(bool, &str)>, now: Duration) -> String {
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = TempDir::new(&format!("crl-{n}"));
        let ca = root(BasicConstraints::Unconstrained);
        let ca_cert = cert(ca.as_ref());
        let host = cert(&params(&HOST).signed_by(&key("server"), &ca).expect("host"));
        let list = CertificateRevocationListParams {
            this_update: rcgen::date_time_ymd(2026, 1, 1),
            next_update: rcgen::date_time_ymd(2027, 1, 1),
            crl_number: SerialNumber::from_slice(&[1]),
            issuing_distribution_point: None,
            revoked_certs: Vec::new(),
            key_identifier_method: KeyIdMethod::Sha256,
        }
        .signed_by(&ca)
        .expect("list");
        let mut list = decode_crl(list.der()).expect("decode");
        if let Some((critical, oid)) = extension {
            list.tbs_cert_list
                .crl_extensions
                .get_or_insert_default()
                .push(Extension {
                    extn_id: ObjectIdentifier::new_unwrap(oid),
                    critical,
                    extn_value: OctetString::new(vec![5, 0]).expect("value"),
                });
            let tbs = list.tbs_cert_list.to_der().expect("tbs");
            let signature = key("ca").sign(&tbs).expect("sign");
            list.signature = BitString::from_bytes(&signature).expect("signature");
        }
        let hash = name_hash(ca_cert.subject()).expect("hash");
        std::fs::write(
            dir.0.join(format!("{hash}.r0")),
            list.to_der().expect("der"),
        )
        .expect("write");
        let ca_key = ca_cert.public_key().expect("key");
        match dir
            .authorities()
            .check_revoked(&ca_cert, &ca_key, &host, now)
        {
            Ok(()) => "ok".to_owned(),
            Err(e) => e
                .to_string()
                .replace(&dir.0.display().to_string(), "DIR")
                .replace("DIR\\", "DIR/"),
        }
    }

    #[test]
    fn revocation_lists_hold_from_their_update_to_their_next() {
        // 2026-01-01 and 2027-01-01, the list's dates.
        let from = Duration::from_hours(490_896);
        let to = Duration::from_hours(499_656);
        let second = Duration::from_secs(1);
        let hash = name_hash(cert(root(BasicConstraints::Unconstrained).as_ref()).subject())
            .expect("hash");
        assert_eq!(revocation(None, from), "ok");
        assert_eq!(revocation(None, to), "ok");
        assert_eq!(
            revocation(None, from.saturating_sub(second)),
            format!(
                "the revocation list DIR/{hash}.r0 is valid from 2026-01-01T00:00:00Z only: \
                 check the clock, or update it (fetch-crl)"
            )
        );
        assert_eq!(
            revocation(None, to + second),
            format!(
                "the revocation list DIR/{hash}.r0 is out of date (its next update was due on \
                 2027-01-01T00:00:00Z): refresh it (fetch-crl)"
            )
        );
    }

    #[test]
    fn revocation_lists_with_critical_extensions_not_understood_are_refused() {
        let hash = name_hash(cert(root(BasicConstraints::Unconstrained).as_ref()).subject())
            .expect("hash");
        // 2026-06-01, within the list's dates.
        let at = Duration::from_hours(494_520);
        assert_eq!(revocation(Some((false, "1.2.3.4")), at), "ok");
        assert_eq!(
            revocation(Some((true, "1.2.3.4")), at),
            format!(
                "the revocation list DIR/{hash}.r0 has a critical extension that is not \
                 understood here (1.2.3.4): update it (fetch-crl), or remove it"
            )
        );
    }
}
