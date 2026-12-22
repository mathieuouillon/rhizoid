//! Delegating the user's proxy to a GSI server (`kXGS_pxyreq`): the
//! server sends a certificate request for a key of its own, and the client
//! signs it with its proxy's key, making a proxy of its proxy (RFC 3820),
//! as `XrdCryptosslX509SignProxyReq` (XrdCryptosslgsiAux.cc, 6.2.1) does:
//!
//! - the request's subject must be the proxy's with one more `CN`, a
//!   number, which is the new certificate's serial number;
//! - the new certificate is version 3, issued by the proxy, valid from now
//!   to the proxy's end, for the request's key;
//! - it has the proxy's extensions but its `ProxyCertInfo` (a subject
//!   alternative name is refused), then a new critical `ProxyCertInfo`
//!   (policy `id-ppl-inheritAll`, and a path length that XRootD derives
//!   from the proxy's: none if it has none, else two less, at least 0);
//! - it is signed with SHA-256 and RSA.
//!
//! Where XRootD is less strict, this is more: the request's own signature
//! must check with its key (an RSA key of at least 2048 bits), and a proxy
//! whose path length is 0, which RFC 3820 forbids to sign proxies (XRootD
//! signs one without a path length), is refused, as are Globus Toolkit 3
//! proxies (XRootD reads their path length with the wrong layout).

use std::io;
use std::time::Duration;

use rsa::Pkcs1v15Sign;
use rsa::pkcs8::DecodePublicKey as _;
use sha2::{Digest as _, Sha256};
use x509_cert::der::asn1::UintRef;
use x509_cert::der::{DateTime, Decode as _, Encode as _, Header, SliceReader, Tag};
use x509_cert::request::CertReq;
use x509_cert::serial_number::SerialNumber;
use x509_cert::time::Time;

use super::super::x509::{
    COMMON_NAME, Cert, MIN_RSA_BITS, PROXY_CERT_INFO, PROXY_CERT_INFO_GT3, Proxy, Shown, denied,
    invalid, string_value, tlv, unsupported, verify,
};

/// `subjectAltName`, which XRootD refuses in a proxy it signs from.
const SUBJECT_ALT_NAME: x509_cert::der::oid::ObjectIdentifier =
    x509_cert::der::oid::ObjectIdentifier::new_unwrap("2.5.29.17");
/// `keyUsage`, which XRootD requires in the proxy.
const KEY_USAGE: x509_cert::der::oid::ObjectIdentifier =
    x509_cert::der::oid::ObjectIdentifier::new_unwrap("2.5.29.15");

/// `AlgorithmIdentifier` of `sha256WithRSAEncryption`, with its `NULL`
/// parameters, as OpenSSL writes it.
const SHA256_WITH_RSA: [u8; 15] = [
    0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
];
/// The `ProxyPolicy` of `id-ppl-inheritAll` (1.3.6.1.5.5.7.21.1).
const INHERIT_ALL: [u8; 12] = [
    0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x15, 0x01,
];

fn der_error<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> io::Error + '_ {
    move |e| invalid(format!("{what}: {e}"))
}

/// The path length of a `ProxyCertInfo` (RFC 3820): `None` when it has
/// none.
fn path_length(value: &[u8]) -> io::Result<Option<u64>> {
    let read = || -> x509_cert::der::Result<Option<u64>> {
        let mut reader = SliceReader::new(value)?;
        Header::decode(&mut reader)?
            .tag()
            .assert_eq(Tag::Sequence)?;
        if Tag::peek(&reader)? != Tag::Integer {
            return Ok(None);
        }
        let n = UintRef::decode(&mut reader)?;
        let bytes = n.as_bytes();
        let mut be = [0u8; 8];
        let start = be
            .len()
            .checked_sub(bytes.len())
            .ok_or_else(|| x509_cert::der::Error::from(x509_cert::der::ErrorKind::Overlength))?;
        if let Some(slot) = be.get_mut(start..) {
            slot.copy_from_slice(bytes);
        }
        Ok(Some(u64::from_be_bytes(be)))
    };
    read().map_err(der_error("the proxy's ProxyCertInfo cannot be read"))
}

/// The new proxy's `ProxyCertInfo` extension, critical.
fn proxy_cert_info(path_length: Option<u64>) -> io::Result<Vec<u8>> {
    let mut info = Vec::new();
    if let Some(n) = path_length {
        let be = n.to_be_bytes();
        let n = UintRef::new(&be).map_err(der_error("a path length"))?;
        info.extend(n.to_der().map_err(der_error("a path length"))?);
    }
    info.extend_from_slice(&INHERIT_ALL);
    let oid = PROXY_CERT_INFO
        .to_der()
        .map_err(der_error("an identifier"))?;
    let mut extension = oid;
    // critical: BOOLEAN TRUE.
    extension.extend_from_slice(&[0x01, 0x01, 0xff]);
    extension.extend(tlv(0x04, &tlv(0x30, &info)));
    Ok(tlv(0x30, &extension))
}

/// The serial number the request names: its last common name, a decimal
/// number of 32 bits (`XrdCryptosslX509CreateProxyReq` writes an unsigned
/// number with `%d`, so it may be negative).
fn serial(cn: &str) -> Option<u32> {
    let n: i64 = cn.trim().parse().ok()?;
    i32::try_from(n)
        .map(i32::cast_unsigned)
        .ok()
        .or_else(|| u32::try_from(n).ok())
}

/// Signs the server's certificate request `request` (PEM) with the proxy:
/// the new proxy, in PEM, as `XrdCryptosslX509::Export` writes it.
#[expect(
    clippy::too_many_lines,
    reason = "the checks, then the certificate, in XrdCryptosslX509SignProxyReq's order"
)]
pub(super) fn sign_request(proxy: &Proxy, request: &[u8], now: Duration) -> io::Result<Vec<u8>> {
    let issuer = proxy
        .chain
        .first()
        .ok_or_else(|| invalid("an empty proxy chain"))?;
    let not_after = issuer.cert.tbs_certificate().validity().not_after;
    if now > not_after.to_unix_duration() {
        return Err(denied(format!(
            "the proxy ({}) expired on {}: renew it with voms-proxy-init or grid-proxy-init",
            Shown(issuer.subject()),
            not_after.to_date_time()
        )));
    }

    // The request, its signature checked.
    let (label, der) = x509_cert::der::pem::decode_vec(request)
        .map_err(der_error("the server's certificate request cannot be read"))?;
    if label != "CERTIFICATE REQUEST" {
        return Err(invalid(format!(
            "the server sends a {label} where a CERTIFICATE REQUEST was expected"
        )));
    }
    let request = CertReq::from_der(&der)
        .map_err(der_error("the server's certificate request cannot be read"))?;
    let info = request
        .info
        .to_der()
        .map_err(der_error("the server's certificate request"))?;
    let spki = request
        .info
        .public_key
        .to_der()
        .map_err(der_error("the server's certificate request"))?;
    let key = rsa::PublicKey::from_public_key_der(&spki).map_err(|e| {
        unsupported(format!(
            "the server's certificate request is for a key that is not RSA ({e})"
        ))
    })?;
    let bits = rsa::traits::PublicKeyParts::n(&key).as_ref().bit_width();
    if bits < MIN_RSA_BITS {
        return Err(denied(format!(
            "the server's certificate request is for a {bits}-bit RSA key, and a proxy is \
             delegated only to keys of at least {MIN_RSA_BITS} bits: tell the server's \
             administrators"
        )));
    }
    let signature = request
        .signature
        .as_bytes()
        .ok_or_else(|| invalid("a request signature that is not whole bytes"))?;
    if !verify(
        &key,
        &request.algorithm.oid,
        &info,
        signature,
        "the server's certificate request",
    )? {
        return Err(denied(
            "the server's certificate request is not signed by its key",
        ));
    }

    // Its subject: the proxy's, and a common name that is a number.
    let subject: Vec<_> = request.info.subject.iter_rdn().collect();
    let ours: Vec<_> = issuer.subject().iter_rdn().collect();
    let number = match subject.split_last() {
        Some((last, head)) if head == ours.as_slice() && last.iter().count() == 1 => last
            .iter()
            .find(|ava| ava.oid == COMMON_NAME)
            .and_then(|ava| string_value(ava.value.header().tag(), ava.value.value()))
            .and_then(|cn| serial(&cn)),
        _ => None,
    };
    let Some(number) = number else {
        return Err(denied(format!(
            "the server asks to sign a proxy for {}, which is not the proxy's subject ({}) \
             with a number as one more common name",
            Shown(&request.info.subject),
            Shown(issuer.subject())
        )));
    };

    // The proxy's extensions, but its ProxyCertInfo; then the new one.
    let mut extensions = Vec::new();
    let mut path = None;
    let mut key_usage = false;
    for extension in issuer
        .cert
        .tbs_certificate()
        .extensions()
        .into_iter()
        .flatten()
    {
        if extension.extn_id == SUBJECT_ALT_NAME {
            return Err(unsupported(format!(
                "the proxy ({}) has a subject alternative name, which XRootD does not \
                 delegate",
                Shown(issuer.subject())
            )));
        }
        if extension.extn_id == PROXY_CERT_INFO_GT3 {
            return Err(unsupported(format!(
                "the proxy ({}) is a Globus Toolkit 3 proxy, which is not delegated: make an \
                 RFC 3820 proxy with voms-proxy-init or grid-proxy-init",
                Shown(issuer.subject())
            )));
        }
        if extension.extn_id == PROXY_CERT_INFO {
            path = Some(path_length(extension.extn_value.as_bytes())?);
            continue;
        }
        key_usage |= extension.extn_id == KEY_USAGE;
        extensions.extend(
            extension
                .to_der()
                .map_err(der_error("an extension of the proxy"))?,
        );
    }
    if !key_usage {
        return Err(unsupported(format!(
            "the proxy ({}) has no key usage, without which XRootD does not delegate it: make \
             a new one with voms-proxy-init or grid-proxy-init",
            Shown(issuer.subject())
        )));
    }
    let new_path = match path.flatten() {
        None => None,
        Some(0) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the proxy ({}) may not sign proxies (its path length is 0, RFC 3820), so it \
                 cannot be delegated: make one that may, with voms-proxy-init, or \
                 xrdgsiproxy init -path-length 1, or log in without \
                 XrootdOptions::delegate_proxy",
                    Shown(issuer.subject())
                ),
            ));
        }
        // `outdepthlen = indepthlen - 1`, then `outdepthlen - 1`, at
        // least 0 (XrdCryptosslX509SignProxyReq).
        Some(n) => Some(n.saturating_sub(2)),
    };
    extensions.extend(proxy_cert_info(new_path)?);

    // From now to the proxy's end, in whole seconds.
    let time = |d: Duration| -> io::Result<Vec<u8>> {
        let t = DateTime::from_unix_duration(Duration::from_secs(d.as_secs()))
            .map_err(der_error("a time"))?;
        Time::from(t).to_der().map_err(der_error("a time"))
    };
    let mut validity = time(now)?;
    validity.extend(time(not_after.to_unix_duration())?);

    let mut tbs = vec![0xa0, 0x03, 0x02, 0x01, 0x02];
    tbs.extend(
        SerialNumber::from(number)
            .to_der()
            .map_err(der_error("a serial number"))?,
    );
    tbs.extend_from_slice(&SHA256_WITH_RSA);
    tbs.extend(
        issuer
            .subject()
            .to_der()
            .map_err(der_error("the proxy's subject"))?,
    );
    tbs.extend(tlv(0x30, &validity));
    tbs.extend(
        request
            .info
            .subject
            .to_der()
            .map_err(der_error("the request's subject"))?,
    );
    tbs.extend_from_slice(&spki);
    tbs.extend(tlv(0xa3, &tlv(0x30, &extensions)));
    let tbs = tlv(0x30, &tbs);

    let signature = proxy
        .key
        .sign_with_rng(
            &mut getrandom::SysRng,
            Pkcs1v15Sign::new::<Sha256>(),
            &Sha256::digest(&tbs),
        )
        .map_err(|e| io::Error::other(format!("signing the delegated proxy: {e}")))?;
    let mut bits = vec![0u8];
    bits.extend(signature);
    let mut cert = tbs;
    cert.extend_from_slice(&SHA256_WITH_RSA);
    cert.extend(tlv(0x03, &bits));
    let cert = tlv(0x30, &cert);
    // Read back, as the server will.
    Cert::from_der(cert)?.pem().map(String::into_bytes)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, CustomExtension, DistinguishedName,
        DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_RSA_SHA256,
    };
    use rsa::PrivateKey;
    use rsa::pkcs8::{DecodePrivateKey as _, EncodePublicKey as _};
    use x509_cert::der::EncodePem as _;
    use x509_cert::der::asn1::{BitString, SetOfVec};
    use x509_cert::name::{Name, RdnSequence, RelativeDistinguishedName};
    use x509_cert::request::CertReqInfo;
    use x509_cert::spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};

    use super::*;

    fn key_pem(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/gsi")
                .join(format!("{name}.pem")),
        )
        .expect("a test key")
    }

    fn rcgen_key(name: &str) -> KeyPair {
        KeyPair::from_pem_and_sign_algo(&key_pem(name), &PKCS_RSA_SHA256).expect("an RSA key")
    }

    fn dn(names: &[(DnType, &str)]) -> DistinguishedName {
        let mut dn = DistinguishedName::new();
        for (t, v) in names {
            dn.push(t.clone(), *v);
        }
        dn
    }

    /// A proxy file (the proxy, its key, the user's certificate) whose
    /// `ProxyCertInfo` has path length `path_length`, valid until 2100.
    fn proxy_file(path_length: Option<u8>) -> Vec<u8> {
        let mut ca = CertificateParams::new(Vec::<String>::new()).expect("params");
        ca.distinguished_name = dn(&[(DnType::CommonName, "test CA")]);
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca, rcgen_key("ca")).expect("CA");
        let user_dn = [
            (DnType::OrganizationName, "rhizoid tests"),
            (DnType::CommonName, "Test User"),
        ];
        let mut user = CertificateParams::new(Vec::<String>::new()).expect("params");
        user.distinguished_name = dn(&user_dn);
        let user_cert = user.signed_by(&rcgen_key("user"), &ca).expect("user");
        let user = Issuer::new(user, rcgen_key("user"));
        let mut proxy = CertificateParams::new(Vec::<String>::new()).expect("params");
        let mut proxy_dn = user_dn.to_vec();
        proxy_dn.push((DnType::CustomDnType(vec![2, 5, 4, 3]), "1234567890"));
        proxy.distinguished_name = dn(&proxy_dn);
        proxy.not_after = rcgen::date_time_ymd(2100, 1, 1);
        proxy.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        let mut info = path_length.map_or_else(Vec::new, |n| vec![0x02, 0x01, n]);
        info.extend_from_slice(&INHERIT_ALL);
        let mut info =
            CustomExtension::from_oid_content(&[1, 3, 6, 1, 5, 5, 7, 1, 14], tlv(0x30, &info));
        info.set_criticality(true);
        proxy.custom_extensions = vec![info];
        let proxy = proxy.signed_by(&rcgen_key("proxy"), &user).expect("proxy");
        format!("{}{}{}", proxy.pem(), key_pem("proxy"), user_cert.pem()).into_bytes()
    }

    fn now() -> Duration {
        Duration::from_hours(500_000)
    }

    fn proxy(path_length: Option<u8>) -> Proxy {
        Proxy::parse(Path::new("x509up"), &proxy_file(path_length), now()).expect("proxy")
    }

    /// A certificate request, as XRootD's server makes it: `subject`
    /// (`CN=<number>` added to the proxy's when `None`), for the server's
    /// key, signed by `signer`.
    fn request(proxy: &Proxy, subject: Option<&str>, signer: &str) -> Vec<u8> {
        let subject = if let Some(s) = subject {
            s.parse::<Name>().expect("name")
        } else {
            let mut rdns = RdnSequence::from(proxy.chain[0].subject().clone());
            rdns.push(
                "CN=1610329101"
                    .parse::<RelativeDistinguishedName>()
                    .expect("rdn"),
            );
            Name::from_der(&rdns.to_der().expect("der")).expect("name")
        };
        let public = PrivateKey::from_pkcs8_pem(&key_pem("server"))
            .expect("key")
            .to_public_key()
            .to_public_key_der()
            .expect("der");
        let info = CertReqInfo {
            version: x509_cert::request::Version::V1,
            subject,
            public_key: SubjectPublicKeyInfoOwned::from_der(public.as_bytes()).expect("spki"),
            attributes: SetOfVec::default(),
        };
        let tbs = info.to_der().expect("der");
        let signature = PrivateKey::from_pkcs8_pem(&key_pem(signer))
            .expect("key")
            .sign(Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(&tbs))
            .expect("sign");
        CertReq {
            info,
            algorithm: AlgorithmIdentifierOwned {
                oid: x509_cert::der::oid::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11"),
                parameters: Some(x509_cert::der::asn1::Null.into()),
            },
            signature: BitString::from_bytes(&signature).expect("bits"),
        }
        .to_pem(x509_cert::der::pem::LineEnding::LF)
        .expect("pem")
        .into_bytes()
    }

    /// The `ProxyCertInfo` of `cert`: whether critical, and its value.
    fn info(cert: &Cert) -> (bool, Vec<u8>) {
        let e = cert
            .cert
            .tbs_certificate()
            .extensions()
            .into_iter()
            .flatten()
            .find(|e| e.extn_id == PROXY_CERT_INFO)
            .expect("ProxyCertInfo");
        (e.critical, e.extn_value.as_bytes().to_vec())
    }

    #[test]
    fn requests_are_signed_as_xrootd_signs_them() {
        for (path_length, expected) in [(None, None), (Some(5), Some(3)), (Some(1), Some(0))] {
            let proxy = proxy(path_length);
            let pem = sign_request(&proxy, &request(&proxy, None, "server"), now()).expect("sign");
            let (_, der) = x509_cert::der::pem::decode_vec(&pem).expect("pem");
            let new = Cert::from_der(der).expect("cert");
            let tbs = new.cert.tbs_certificate();
            let issuer = &proxy.chain[0];
            assert_eq!(tbs.serial_number(), &SerialNumber::from(1_610_329_101_u32));
            assert_eq!(tbs.issuer(), issuer.subject());
            assert_eq!(
                tbs.subject().to_string(),
                "CN=1610329101,CN=1234567890,CN=Test User,O=rhizoid tests"
            );
            assert_eq!(tbs.validity().not_before.to_unix_duration(), now());
            assert_eq!(
                tbs.validity().not_after,
                issuer.cert.tbs_certificate().validity().not_after
            );
            // The proxy's key usage kept; a new ProxyCertInfo, critical.
            let (critical, value) = info(&new);
            assert!(critical);
            assert_eq!(path_length_of(&value), expected, "{path_length:?}");
            assert!(
                tbs.extensions()
                    .into_iter()
                    .flatten()
                    .any(|e| e.extn_id == KEY_USAGE)
            );
            // Signed by the proxy's key.
            let signature = new.cert.signature().as_bytes().expect("bytes");
            let digest = Sha256::digest(tbs.to_der().expect("der"));
            proxy
                .key
                .to_public_key()
                .verify(Pkcs1v15Sign::new::<Sha256>(), &digest, signature)
                .expect("signed by the proxy");

            // A proxy of the proxy, as the server holds it: it reads as one.
            let mut file = pem;
            file.extend(key_pem("server").into_bytes());
            file.extend(proxy_file(path_length));
            let file = String::from_utf8(file).expect("text");
            // The proxy's own key out: the server does not have it.
            let file = file.replacen(&key_pem("proxy"), "", 1);
            let delegated =
                Proxy::parse(Path::new("delegated"), file.as_bytes(), now()).expect("delegated");
            assert!(!delegated.user_certificate);
            assert_eq!(delegated.chain.len(), 3);
        }
    }

    fn path_length_of(value: &[u8]) -> Option<u64> {
        path_length(value).expect("path length")
    }

    #[test]
    fn requests_that_cannot_be_signed_are_refused() {
        let subject = "O=rhizoid tests, CN=Test User, CN=1234567890";
        // RFC 3820: a path length of 0 signs no proxy (xrdgsiproxy's
        // default, which XRootD signs from all the same).
        let proxy = proxy(Some(0));
        let e = sign_request(&proxy, &request(&proxy, None, "server"), now()).expect_err("0");
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy ({subject}) may not sign proxies (its path length is 0, RFC 3820), so \
                 it cannot be delegated: make one that may, with voms-proxy-init, or \
                 xrdgsiproxy init -path-length 1, or log in without \
                 XrootdOptions::delegate_proxy"
            )
        );

        let proxy = self::proxy(None);
        // A subject that is not the proxy's and a number.
        let e = sign_request(
            &proxy,
            &request(&proxy, Some("CN=1,CN=Someone Else"), "server"),
            now(),
        )
        .expect_err("subject");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "the server asks to sign a proxy for CN=Someone Else, CN=1, which is not the \
                 proxy's subject ({subject}) with a number as one more common name"
            )
        );
        // A request not signed by its key.
        let e = sign_request(&proxy, &request(&proxy, None, "user"), now()).expect_err("forged");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            "the server's certificate request is not signed by its key"
        );
        // Not a request.
        let e = sign_request(&proxy, key_pem("server").as_bytes(), now()).expect_err("label");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            "the server sends a PRIVATE KEY where a CERTIFICATE REQUEST was expected"
        );
        // After the proxy's end.
        let later = Duration::from_mins(70_000_000);
        let e = sign_request(&proxy, &request(&proxy, None, "server"), later).expect_err("late");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "the proxy ({subject}) expired on 2100-01-01T00:00:00Z: renew it with \
                     voms-proxy-init or grid-proxy-init"
            )
        );
    }

    #[test]
    fn serials_are_read_as_xrootd_writes_them() {
        assert_eq!(serial("1610329101"), Some(1_610_329_101));
        assert_eq!(serial("-1"), Some(u32::MAX));
        assert_eq!(serial("4294967295"), Some(u32::MAX));
        assert_eq!(serial("4294967296"), None);
        assert_eq!(serial("proxy"), None);
    }

    #[test]
    fn path_lengths_are_read() {
        assert_eq!(path_length(&INHERIT_ALL_INFO).expect("none"), None);
        let with = [
            0x30, 0x0f, 0x02, 0x01, 0x05, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05,
            0x07, 0x15, 0x01,
        ];
        assert_eq!(path_length(&with).expect("some"), Some(5));
        let info = proxy_cert_info(Some(5)).expect("info");
        // SEQUENCE { OID, TRUE, OCTET STRING { the info } }.
        assert!(info.ends_with(&with));
    }

    /// `SEQUENCE { ProxyPolicy }`: no path length.
    const INHERIT_ALL_INFO: [u8; 14] = [
        0x30, 0x0c, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x15, 0x01,
    ];

    /// A proxy signs up to its last second; a request for a key smaller
    /// than delegation takes is refused before its signature is looked at.
    #[test]
    fn the_last_second_signs_and_small_keys_do_not() {
        let proxy = proxy(None);
        let end = proxy.chain[0]
            .cert
            .tbs_certificate()
            .validity()
            .not_after
            .to_unix_duration();
        sign_request(&proxy, &request(&proxy, None, "server"), end).expect("its last second");

        let pem = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gsi/checks/weak-root.pem"),
        )
        .expect("a 1024-bit certificate");
        let (_, der) = x509_cert::der::pem::decode_vec(&pem).expect("pem");
        let weak = Cert::from_der(der).expect("cert");
        let mut rdns = RdnSequence::from(proxy.chain[0].subject().clone());
        rdns.push(
            "CN=1610329101"
                .parse::<RelativeDistinguishedName>()
                .expect("rdn"),
        );
        let info = CertReqInfo {
            version: x509_cert::request::Version::V1,
            subject: Name::from_der(&rdns.to_der().expect("der")).expect("name"),
            public_key: weak
                .cert
                .tbs_certificate()
                .subject_public_key_info()
                .clone(),
            attributes: SetOfVec::default(),
        };
        let small = CertReq {
            info,
            algorithm: AlgorithmIdentifierOwned {
                oid: x509_cert::der::oid::ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11"),
                parameters: Some(x509_cert::der::asn1::Null.into()),
            },
            signature: BitString::from_bytes(&[0; 128]).expect("bits"),
        }
        .to_pem(x509_cert::der::pem::LineEnding::LF)
        .expect("pem")
        .into_bytes();
        let e = sign_request(&proxy, &small, now()).expect_err("1024 bits");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            "the server's certificate request is for a 1024-bit RSA key, and a proxy is \
             delegated only to keys of at least 2048 bits: tell the server's administrators"
        );
    }
}
