//! What signs the requests of the S3, GCS and Azure stores `from_url`
//! makes: SHA-256, HMAC-SHA256 and, for Google's service accounts, RS256,
//! by `RustCrypto` (Rust only). `object_store`'s own provider is aws-lc-rs's
//! (C), which its `aws`, `gcp` and `azure` features bring and this crate's
//! leave out.

use hmac::{KeyInit as _, Mac as _};
use object_store::client::{
    CryptoProvider, DigestAlgorithm, DigestContext, HmacContext, Signer, SigningAlgorithm,
};
use sha2::{Digest as _, Sha256};

/// The provider given to each store's builder.
#[derive(Debug)]
pub(crate) struct RustCrypto;

/// An error of the provider, as `object_store` carries it.
fn error(message: String) -> object_store::Error {
    object_store::Error::Generic {
        store: "rhizoid-object-store",
        source: message.into(),
    }
}

impl CryptoProvider for RustCrypto {
    fn digest(&self, algorithm: DigestAlgorithm) -> object_store::Result<Box<dyn DigestContext>> {
        match algorithm {
            DigestAlgorithm::Sha256 => Ok(Box::new(Sha256Context {
                state: Sha256::new(),
                out: Vec::new(),
            })),
            other => Err(error(format!(
                "rhizoid-object-store cannot compute a digest by {other:?}: it has SHA-256 only, \
                 and object_store asked for another; please report it"
            ))),
        }
    }

    fn hmac(
        &self,
        algorithm: DigestAlgorithm,
        secret: &[u8],
    ) -> object_store::Result<Box<dyn HmacContext>> {
        match algorithm {
            DigestAlgorithm::Sha256 => {
                // HMAC takes a key of any length: this cannot fail.
                let mac = hmac::Hmac::<Sha256>::new_from_slice(secret)
                    .map_err(|e| error(format!("HMAC-SHA256 key refused: {e}")))?;
                Ok(Box::new(HmacSha256Context {
                    state: Some(mac),
                    out: Vec::new(),
                }))
            }
            other => Err(error(format!(
                "rhizoid-object-store cannot compute an HMAC by {other:?}: it has HMAC-SHA256 \
                 only, and object_store asked for another; please report it"
            ))),
        }
    }

    fn sign(
        &self,
        algorithm: SigningAlgorithm,
        pem: &[u8],
    ) -> object_store::Result<Box<dyn Signer>> {
        match algorithm {
            SigningAlgorithm::RS256 => rs256(pem),
            other => Err(error(format!(
                "rhizoid-object-store cannot sign by {other:?}: it signs by RS256 only, and \
                 object_store asked for another; please report it"
            ))),
        }
    }
}

/// SHA-256, as `object_store` calls it: `update`s, then one `finish`.
struct Sha256Context {
    state: Sha256,
    out: Vec<u8>,
}

impl DigestContext for Sha256Context {
    fn update(&mut self, data: &[u8]) {
        self.state.update(data);
    }

    fn finish(&mut self) -> object_store::Result<&[u8]> {
        // The trait leaves a second `finish` to the implementation: this
        // one gives the digest of what came since the first.
        self.out = std::mem::take(&mut self.state).finalize().to_vec();
        Ok(&self.out)
    }
}

/// HMAC-SHA256, as `object_store` calls it: `update`s, then one `finish`.
struct HmacSha256Context {
    state: Option<hmac::Hmac<Sha256>>,
    out: Vec<u8>,
}

impl HmacContext for HmacSha256Context {
    fn update(&mut self, data: &[u8]) {
        // After `finish`, nothing is left to update: the trait leaves that
        // case to the implementation, and `finish` then refuses.
        if let Some(state) = &mut self.state {
            state.update(data);
        }
    }

    fn finish(&mut self) -> object_store::Result<&[u8]> {
        let state = self.state.take().ok_or_else(|| {
            error("an HMAC was finished twice; please report it to rhizoid".to_owned())
        })?;
        self.out = state.finalize().into_bytes().to_vec();
        Ok(&self.out)
    }
}

/// RS256 (RSASSA-PKCS1-v1_5 with SHA-256) by the RSA private key of `pem`:
/// the first private key in it, PKCS#8 (`BEGIN PRIVATE KEY`, as Google's
/// service-account keys are) or PKCS#1 (`BEGIN RSA PRIVATE KEY`), as
/// `object_store`'s own providers accept.
#[cfg(feature = "gcp")]
fn rs256(pem: &[u8]) -> object_store::Result<Box<dyn Signer>> {
    use rsa::pkcs1::DecodeRsaPrivateKey as _;
    use rsa::pkcs8::DecodePrivateKey as _;
    use rustls_pki_types::PrivateKeyDer;
    use rustls_pki_types::pem::PemObject as _;

    let key = match PrivateKeyDer::from_pem_slice(pem) {
        Ok(PrivateKeyDer::Pkcs8(key)) => rsa::PrivateKey::from_pkcs8_der(key.secret_pkcs8_der())
            .map_err(|e| {
                error(format!(
                    "the PKCS#8 private key is not an RSA key one can sign with: {e}"
                ))
            })?,
        Ok(PrivateKeyDer::Pkcs1(key)) => rsa::PrivateKey::from_pkcs1_der(key.secret_pkcs1_der())
            .map_err(|e| error(format!("the PKCS#1 RSA private key cannot be read: {e}")))?,
        Ok(_) => {
            return Err(error(
                "the private key is not an RSA key (`BEGIN PRIVATE KEY` or `BEGIN RSA PRIVATE \
                 KEY`); a Google service account's is"
                    .to_owned(),
            ));
        }
        Err(e) => {
            return Err(error(format!(
                "no RSA private key could be read from the PEM text: {e}; a Google service \
                 account's key has a `BEGIN PRIVATE KEY` block"
            )));
        }
    };
    Ok(Box::new(Rs256(rsa::pkcs1v15::SigningKey::<Sha256>::new(
        key,
    ))))
}

/// RS256 needs the `gcp` feature: only Google's stores sign that way.
#[cfg(not(feature = "gcp"))]
fn rs256(_pem: &[u8]) -> object_store::Result<Box<dyn Signer>> {
    Err(error(
        "RS256 signing (Google's service accounts) needs rhizoid-object-store's `gcp` feature"
            .to_owned(),
    ))
}

/// An RSA key that signs by RS256.
#[cfg(feature = "gcp")]
struct Rs256(rsa::pkcs1v15::SigningKey<Sha256>);

#[cfg(feature = "gcp")]
impl Signer for Rs256 {
    fn sign(&self, string_to_sign: &[u8]) -> object_store::Result<Vec<u8>> {
        use rsa::signature::{SignatureEncoding as _, Signer as _};
        let signature = self
            .0
            .try_sign(string_to_sign)
            .map_err(|e| error(format!("signing by RS256 failed: {e}")))?;
        Ok(signature.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    fn digest(parts: &[&[u8]]) -> String {
        let mut ctx = RustCrypto.digest(DigestAlgorithm::Sha256).expect("digest");
        for p in parts {
            ctx.update(p);
        }
        hex(ctx.finish().expect("finish"))
    }

    fn hmac(key: &[u8], data: &[u8]) -> String {
        let mut ctx = RustCrypto.hmac(DigestAlgorithm::Sha256, key).expect("hmac");
        ctx.update(data);
        hex(ctx.finish().expect("finish"))
    }

    /// The empty message, and FIPS 180-2's two examples (the second given
    /// in two parts).
    #[test]
    fn sha256_matches_fips_180_2() {
        assert_eq!(
            digest(&[]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            digest(&[b"abc"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest(&[
                b"abcdbcdecdefdefgefghfghighijhijkijkl",
                b"jklmklmnlmnomnopnopq"
            ]),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    /// RFC 4231's test cases 1, 2, 4, 6 and 7 (5 truncates the output,
    /// which `object_store` does not do).
    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        assert_eq!(
            hmac(&[0x0b; 20], b"Hi There"),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hmac(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let key: Vec<u8> = (0x01..=0x19).collect();
        assert_eq!(
            hmac(&key, &[0xcd; 50]),
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
        );
        assert_eq!(
            hmac(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        assert_eq!(
            hmac(
                &[0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than \
                  block-size data. The key needs to be hashed before being used by the HMAC \
                  algorithm."
            ),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
        );
    }

    #[test]
    fn an_hmac_finished_twice_is_an_error() {
        let mut ctx = RustCrypto
            .hmac(DigestAlgorithm::Sha256, b"key")
            .expect("hmac");
        ctx.finish().expect("first");
        let e = ctx.finish().map(<[u8]>::to_vec).expect_err("second");
        assert_eq!(
            e.to_string(),
            "Generic rhizoid-object-store error: an HMAC was finished twice; please report it to \
             rhizoid"
        );
    }

    /// The test key's signature of `header.claims`, made by OpenSSL 3.4
    /// (`openssl dgst -sha256 -sign rs256-pkcs8.pem`): RS256 is
    /// deterministic, so every correct implementation gives these bytes.
    #[cfg(feature = "gcp")]
    const RS256_BY_OPENSSL: &str = "a05450d9a6ec8617b3e06f7179f4302c72a73d40b5cd5af63bb6e892e6de79feda53bc8d2f0801e72349442da51d920bec64086747020ae5c6eae2c45391ca0f3edc22bc3a5080b34b8fa2b629918285eae050002c89355a5adce175f08509964b97c0fcba172e4a5009cc83781467f735214a47e9238b4d15823a9829d161086d8d54770d7aeb4fe23661e7016f86013c453e1a47f5f7833e6f899d16fc9cd852014b87f1547d035c3960da12319b1b843921113587ce3bcaf9dc79ed093ed969f2c01199f7466aa89b65dd3b9414be06d77b7b134b3688d459e283b0e246416622bca6b550323dd0e27d2e39387654cf2aa39a47f351db59188cb13e70321c";

    #[cfg(feature = "gcp")]
    fn sign(pem: &str) -> object_store::Result<String> {
        let signer = RustCrypto.sign(SigningAlgorithm::RS256, pem.as_bytes())?;
        Ok(hex(&signer.sign(b"header.claims")?))
    }

    /// A key in PKCS#8 (Google's service accounts) and in PKCS#1, with
    /// text before it, sign as OpenSSL does.
    #[cfg(feature = "gcp")]
    #[test]
    fn rs256_matches_openssl() {
        let pkcs8 = include_str!("../tests/data/rs256-pkcs8.pem");
        assert_eq!(sign(pkcs8).expect("PKCS#8"), RS256_BY_OPENSSL);
        let pkcs1 = include_str!("../tests/data/rs256-pkcs1.pem");
        assert_eq!(
            sign(&format!("a key, for the tests only:\n{pkcs1}")).expect("PKCS#1"),
            RS256_BY_OPENSSL
        );
    }

    #[cfg(feature = "gcp")]
    #[test]
    fn keys_rs256_cannot_use_are_refused() {
        let message = |pem: &str| sign(pem).expect_err("refused").to_string();
        assert_eq!(
            message(include_str!("../tests/data/ec-sec1.pem")),
            "Generic rhizoid-object-store error: the private key is not an RSA key (`BEGIN \
             PRIVATE KEY` or `BEGIN RSA PRIVATE KEY`); a Google service account's is"
        );
        assert_eq!(
            message(include_str!("../tests/data/ec-pkcs8.pem")),
            "Generic rhizoid-object-store error: the PKCS#8 private key is not an RSA key one \
             can sign with: public key error: unknown/unsupported algorithm OID: \
             1.2.840.10045.2.1"
        );
        assert_eq!(
            message(include_str!("../tests/data/rs256-public.pem")),
            "Generic rhizoid-object-store error: no RSA private key could be read from the PEM \
             text: no items found; a Google service account's key has a `BEGIN PRIVATE KEY` \
             block"
        );
    }
}
