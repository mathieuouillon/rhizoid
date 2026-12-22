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
//! Diffie-Hellman values are not signed. A Diffie-Hellman group of fewer
//! than 2048 bits is refused, except over TLS, which then protects the
//! login if it checks the server: from 512 bits, dCache's (xrootd4j's GSI, in Java, uses a fixed
//! 512-bit group). The server's certificate must have an RSA key, and its
//! authorities must sign with RSA and SHA-2. GSI
//! authenticates the login, not the data: without TLS or signed requests,
//! the stream can be changed, or `gsi` stripped from the server's offer.
//!
//! Tested against `tests/support/gsi_server.rs` (written from
//! `XrdSecProtocolgsi.cc`), against an exchange recorded between
//! XRootD 6.2.1's `xrdfs` and `xrootd` (`tests/data/gsi/xrootd-6.2.1`),
//! weekly in CI against a real `xrootd`
//! (`tests/data/gsi/xrootd-6.2.1/signed.sh`), and in the CI job `dcache`
//! against dCache 12.1.1's xrootd door (`tests/dcache/README.md`).

use std::fmt::{self, Write as _};
use std::io;
use std::time::{Duration, SystemTime};

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt as _, BlockModeEncrypt as _, KeyIvInit as _};
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use rsa::hazmat::rsa_encrypt;
use rsa::pkcs8::EncodePublicKey as _;
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Sign, PublicKey};
use sha2::{Digest as _, Sha256};
use x509_cert::der::asn1::UintRef;
use x509_cert::der::pem::LineEnding;
use x509_cert::der::{Decode as _, Reader as _, SliceReader};
use zeroize::{Zeroize as _, Zeroizing};

use super::x509::{
    Authorities, Cert, Proxy, check_server, denied, invalid, name_hash, pem_blocks, tlv,
    unsupported,
};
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
/// The digests the client names, as XRootD's client does: the first of
/// the server's list that it knows (`ClientDoInit`), here SHA-256 or
/// SHA-1 (dCache's GSI lists `sha1:md5`). Nothing is computed with it:
/// XRootD uses the session's digest only in `Sign` and `Verify`, which the
/// login and signed requests (`XrdSecProtect`, SHA-256 always) do not
/// call; it is named because the server expects a choice.
const DIGESTS: [&str; 2] = ["sha256", "sha1"];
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
/// The smallest over TLS, which then protects the login as long as it
/// checks the server's certificate (rhizoid's configurations do; one given
/// to `XrootdOptions::tls` must too): dCache's GSI (xrootd4j's
/// `DHSession`) uses a fixed 512-bit group to this day.
const MIN_DH_BITS_TLS: u32 = 512;
/// The largest, which bounds the work a server can ask for.
const MAX_DH_BITS: u32 = 8192;
/// The bits of the client's Diffie-Hellman exponent.
const DH_EXPONENT_BITS: u32 = 512;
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

impl Cert {
    fn pem(&self) -> io::Result<String> {
        x509_cert::der::pem::encode_string("CERTIFICATE", LineEnding::LF, &self.der)
            .map_err(|e| invalid(e.to_string()))
    }
}

impl Proxy {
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
    /// Over TLS (`tls`), groups from [`MIN_DH_BITS_TLS`] bits are taken.
    fn parse(text: &[u8], tls: bool) -> io::Result<Self> {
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
        let min = if tls { MIN_DH_BITS_TLS } else { MIN_DH_BITS };
        if !(min..=MAX_DH_BITS).contains(&bits) {
            let tls = if tls || !(MIN_DH_BITS_TLS..=MAX_DH_BITS).contains(&bits) {
                String::new()
            } else {
                format!(
                    ", or from {MIN_DH_BITS_TLS} over TLS, which then protects the login: open \
                     the file with roots://"
                )
            };
            return Err(unsupported(format!(
                "the server's Diffie-Hellman group has a {bits}-bit prime; \
                 {min} to {MAX_DH_BITS} bits are accepted{tls}"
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
    /// Whether the connection is TLS (smaller Diffie-Hellman groups).
    tls: bool,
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
    /// Whether the connection is TLS, which then protects the login.
    pub(super) tls: bool,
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
            tls: login.tls,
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
        // Without a list, XRootD's client takes SHA-256.
        let digest = match global.get(MD_ALG) {
            None => DIGESTS[0],
            Some(digests) => {
                let digests = String::from_utf8_lossy(digests);
                digests
                    .split(':')
                    .find_map(|d| DIGESTS.into_iter().find(|&ours| ours == d))
                    .ok_or_else(|| {
                        unsupported(format!(
                            "the server's GSI digests are {digests:?}; only {} are supported",
                            DIGESTS.join(" and ")
                        ))
                    })?
            }
        };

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
        let server_key = check_server(server_cert, &self.host, &self.authorities, self.now)?;

        let dh = recover(
            &server_key,
            global.need(CIPHER, "Diffie-Hellman value")?,
            "the server's Diffie-Hellman value",
        )?;
        let agreement = agree(&DhOffer::parse(&dh, self.tls)?, self.offer.padded, exponent)?;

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
        global.set(MD_ALG, digest.as_bytes().to_vec());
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

/// What reads a server's bytes, and a proxy file's, for the fuzz target
/// `xrootd_responses`.
#[cfg(feature = "_fuzz")]
pub(super) fn fuzz_parsers(data: &[u8]) {
    let _ = Buffer::parse(data);
    let _ = Offer::parse(&String::from_utf8_lossy(data));
    let _ = DhOffer::parse(data, false);
    let _ = Proxy::parse(std::path::Path::new("fuzz"), data, Duration::ZERO);
    let _ = Cert::from_der(data.to_vec()).map(|c| super::x509::check_host(&c, "h"));
}

/// The fuzz target `gsi_answer`: what the client makes of a server's
/// answer to its first message, with the proxy and the authorities of the
/// recorded exchange (`tests/data/gsi/xrootd-6.2.1`), then of its answer
/// to the second (a request for a delegated proxy).
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_answer(data: &[u8]) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/xrootd-6.2.1");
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
        options: "XrootdOptions",
    };
    let tag = b"L1fFd7Nq".to_vec();
    let login = Login {
        host: "localhost",
        user: None,
        delegate: true,
        tls: false,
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
    use std::path::{Path, PathBuf};

    use rsa::PrivateKey;
    use rsa::pkcs1::DecodeRsaPrivateKey as _;
    use rsa::pkcs8::DecodePrivateKey as _;
    use x509_cert::der::Tag;

    use super::super::x509::*;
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
                options: "XrootdOptions",
            };
            let login = Login {
                host,
                user: None,
                delegate: false,
                tls: false,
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
            options: "XrootdOptions",
        };
        let login = Login {
            host: "localhost",
            user: None,
            delegate: false,
            tls: false,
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
        // Taken: "ok", and the digest named if it is not SHA-256.
        match handshake.answer_with(&answer.serialize(), &[7; 16], &[9; 64]) {
            Ok(ours) => match Buffer::parse(&ours).expect("ours").get(MD_ALG) {
                Some(b"sha256") => "ok".to_owned(),
                md => format!("ok, {:?}", md.map(String::from_utf8_lossy)),
            },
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
                "neither SHA-256 nor SHA-1",
                answer_changed(|a, _| a.set(MD_ALG, b"md5:sha512".to_vec())),
            ),
            (
                "SHA-1 and MD5, as dCache",
                answer_changed(|a, _| a.set(MD_ALG, b"sha1:md5".to_vec())),
            ),
            (
                "SHA-1 first",
                answer_changed(|a, _| a.set(MD_ALG, b"md5:sha1:sha256".to_vec())),
            ),
            ("no digests", answer_changed(|a, _| a.remove(MD_ALG))),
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
                "neither SHA-256 nor SHA-1",
                "the server's GSI digests are \"md5:sha512\"; only sha256 and sha1 are \
                 supported"
                    .to_owned(),
            ),
            ("SHA-1 and MD5, as dCache", "ok, Some(\"sha1\")".to_owned()),
            ("SHA-1 first", "ok, Some(\"sha1\")".to_owned()),
            ("no digests", "ok".to_owned()),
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
             is not a proxy: make a proxy of it with voms-proxy-init or grid-proxy-init (over \
             XRootD, a user's certificate and key are also given with \
             XrootdOptions::x509_cert_and_key)"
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
        let authorities = Authorities {
            dir: dir.0.clone(),
            options: "XrootdOptions",
        };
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
        let authorities = Authorities {
            dir: dir.0.clone(),
            options: "XrootdOptions",
        };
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
        let offer = DhOffer::parse(&text, false).expect("offer");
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
        let e = agree(
            &DhOffer::parse(&one, false).expect("offer"),
            true,
            &exponent,
        )
        .err()
        .expect("1");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman generator or value is out of range"
        );
        let small = "-----BEGIN DH PARAMETERS-----\nMAYCAQsCAQI=\n-----END DH PARAMETERS-----\n---BPUB---3---EPUB---";
        let e = DhOffer::parse(small.as_bytes(), false)
            .err()
            .expect("small");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman group has a 4-bit prime; 2048 to 8192 bits are accepted"
        );
        // dCache's group (xrootd4j's `DHSession`): 512 bits, taken over TLS
        // only.
        let dcache = "-----BEGIN DH PARAMETERS-----\n\
                      MEYCQQCoN51v/+hjoLFHDCbdGkUL4gOa8IOxulv6HS9bKokIAtjE1GaNFI01uySx\n\
                      rxrTdcfAO2GqhT9Waa7yZ9ogh12TAgEC\n\
                      -----END DH PARAMETERS-----\n---BPUB---3---EPUB---";
        let e = DhOffer::parse(dcache.as_bytes(), false)
            .err()
            .expect("512 bits");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman group has a 512-bit prime; 2048 to 8192 bits are \
             accepted, or from 512 over TLS, which then protects the login: open the file with \
             roots://"
        );
        let offer = DhOffer::parse(dcache.as_bytes(), true).expect("512 bits over TLS");
        agree(&offer, true, &exponent).expect("agreed");
        let e = DhOffer::parse(small.as_bytes(), true).err().expect("small");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman group has a 4-bit prime; 512 to 8192 bits are accepted"
        );

        // Bytes around the parameters are not sent back (they would be
        // signed): the parameters are written anew.
        let mut junk = b"\xff\xff\x00\x30junk".to_vec();
        junk.extend_from_slice(&text);
        let offer = DhOffer::parse(&junk, false).expect("offer with junk");
        assert_eq!(offer.params_text, DH_PARAMS.as_bytes());
        let e = DhOffer::parse(b"---BPUB---AB---EPUB---", false)
            .err()
            .expect("no params");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman value has no DH PARAMETERS"
        );
        let e = DhOffer::parse(b"no markers", false)
            .err()
            .expect("no markers");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman value has no ---BPUB--- part"
        );
        let mut odd = DH_PARAMS.as_bytes().to_vec();
        odd.extend_from_slice(b"---BPUB---12G4---EPUB---");
        let e = DhOffer::parse(&odd, false).err().expect("not hex");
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

    /// The chain sent stops at its first authority, which also names the
    /// issuer: an intermediate one, though it is not self-issued.
    #[test]
    fn chains_stop_at_their_first_authority() {
        let (leaf, sub, root) = (checked("leaf.pem"), checked("sub.pem"), checked("root.pem"));
        let leaf_pem = leaf.pem().expect("pem");
        let sub_hash = format!("{}.0", name_hash(sub.subject()).expect("hash"));
        let root_hash = format!("{}.0", name_hash(root.subject()).expect("hash"));
        assert_ne!(sub_hash, root_hash);
        let mut proxy = holder();
        proxy.chain = vec![leaf, sub, root];
        assert_eq!(proxy.chain_pem().expect("chain"), leaf_pem.into_bytes());
        assert_eq!(proxy.issuer_hash().expect("hash"), sub_hash);
    }

    /// An empty signed value is refused, not read as nothing.
    #[test]
    fn empty_signatures_are_refused() {
        let public = holder().key.to_public_key();
        let e = recover(&public, &[], "a value").expect_err("empty");
        assert_eq!(
            e.to_string(),
            "a value: 0 bytes, not a whole number of 128-byte signatures"
        );
    }

    /// In a group of 15 (not a prime): p - 1 is refused as a generator,
    /// and a secret of 1 as degenerate, though the client's value is not.
    #[test]
    fn diffie_hellman_values_at_the_edges_are_refused() {
        let number = |n: u8| BoxedUint::from_be_slice(&[n], 512).expect("number");
        let offer = |g: u8, public: u8| DhOffer {
            params_text: Vec::new(),
            p: number(15),
            g: number(g),
            public: number(public),
        };
        let e = agree(&offer(14, 4), true, &[1]).err().expect("p - 1");
        assert_eq!(
            e.to_string(),
            "the server's Diffie-Hellman generator or value is out of range"
        );
        // Ours is 2^2 = 4, the secret 4^2 = 16 = 1.
        let e = agree(&offer(2, 4), true, &[2])
            .err()
            .expect("a secret of 1");
        assert_eq!(
            e.to_string(),
            "the Diffie-Hellman values are degenerate: the server's group is not a good one"
        );
    }

    /// A user's certificate logs in from the version that takes them.
    #[test]
    fn certificates_log_in_from_their_version() {
        let login = Login {
            host: "localhost",
            user: None,
            delegate: false,
            tls: false,
        };
        let start = |version| {
            let authorities = Authorities {
                dir: PathBuf::from("none"),
                options: "XrootdOptions",
            };
            let offer = Offer {
                version,
                padded: true,
            };
            Handshake::start_with(
                &login,
                offer,
                holder(),
                authorities,
                b"abcdefgh".to_vec(),
                now(),
            )
        };
        assert!(start(VERSION_CERT_KEY).is_ok());
        let e = start(VERSION_CERT_KEY - 1).err().expect("too old");
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
    }
}
