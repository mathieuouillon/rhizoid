//! The XRootD half of the test GSI server: its messages and checks.

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt as _, BlockModeEncrypt as _, KeyIvInit as _};
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use rsa::pkcs8::{DecodePublicKey as _, EncodePublicKey as _};
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Sign, PrivateKey, PublicKey};
use sha2::{Digest as _, Sha256};
use x509_cert::Certificate;
use x509_cert::der::asn1::BitString;
use x509_cert::der::{Decode as _, Encode as _, EncodePem as _};
use x509_cert::name::{Name, RdnSequence, RelativeDistinguishedName};
use x509_cert::request::{CertReq, CertReqInfo};
use x509_cert::spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};

use super::{CA_HASH, DH_PARAMS, Delegation, Fault, GsiServer, rsa_key};

impl GsiServer {
    fn record(&self, buffer: &Buffer) {
        let kinds = buffer.buckets.iter().map(|(k, _)| *k).collect();
        if let Ok(mut received) = self.received.lock() {
            received.push((buffer.step, kinds));
        }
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

/// dCache's Diffie-Hellman group (xrootd4j's `DHSession`, the same since
/// its first version): a 512-bit prime, generator 2.
const DCACHE_DH_PARAMS: &str = "-----BEGIN DH PARAMETERS-----
MEYCQQCoN51v/+hjoLFHDCbdGkUL4gOa8IOxulv6HS9bKokIAtjE1GaNFI01uySx
rxrTdcfAO2GqhT9Waa7yZ9ogh12TAgEC
-----END DH PARAMETERS-----
";

/// The server's Diffie-Hellman group: its text, its parameters, its
/// generator and the prime's bytes. XRootD's (3072 bits), or dCache's.
fn dh_group(server: &GsiServer) -> (&'static str, BoxedMontyParams, BoxedUint, usize) {
    let dcache = server
        .like_dcache
        .load(std::sync::atomic::Ordering::Relaxed);
    // SEQUENCE { INTEGER p (a 0 then its bytes), INTEGER g }: the headers
    // are 4 and 4 bytes long for XRootD's, 2 and 2 for dCache's.
    let (text, start, len, g) = if dcache {
        (DCACHE_DH_PARAMS, 5, 64, 2)
    } else {
        (DH_PARAMS, 9, 384, 5)
    };
    let (_, der) = x509_cert::der::pem::decode_vec(text.as_bytes()).expect("DH PEM");
    let p = BoxedUint::from_be_slice(&der[start..start + len], 3072).expect("p");
    let g = BoxedUint::from_be_slice(&[g], 3072).expect("g");
    (
        text,
        BoxedMontyParams::new_vartime(Odd::new(p).expect("odd")),
        g,
        len,
    )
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

    let (dh_text, params, g, _) = dh_group(server);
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
        "{dh_text}---BPUB---{}---EPUB---",
        hex.trim_start_matches('0')
    );

    let answer = Buffer {
        step: 2001,
        buckets: vec![
            (3000, b"ssl".to_vec()),
            (3001, main_out.serialize()),
            (3005, sign(&signer, dh.as_bytes())),
            (3025, b"aes-128-cbc:bf-cbc:des-ede3-cbc".to_vec()),
            (3026, server.digests().0.to_vec()),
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
    if request.get(3025)? != b"aes-128-cbc#16" || request.get(3026)? != server.digests().1 {
        return Err("cipher or digest".to_owned());
    }
    if server
        .refuse_client
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Err("no ca identity is recognized.".to_owned());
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
    let (_, params, _, len) = dh_group(server);
    let y = BoxedUint::from_be_slice(&bytes, 3072).map_err(|e| e.to_string())?;
    let secret = BoxedMontyForm::new(y, &params)
        .pow_bounded_exp(&state.exponent, 256)
        .retrieve();
    let secret = secret.to_be_bytes();
    // The prime's length; `sslnopad` drops the leading zeros.
    let secret = secret
        .get(secret.len().saturating_sub(len)..)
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
