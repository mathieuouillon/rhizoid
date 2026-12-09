//! The store a URL names, made as `object_store::parse_url_opts` makes it,
//! but with rhizoid's signing and HTTP client in place of aws-lc-rs's
//! (which `parse_url_opts` cannot be given).

use std::io;
use std::sync::Arc;

use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreScheme};

/// `builder` with `url`, and each option that is one of its keys.
#[cfg(feature = "_remote")]
macro_rules! configured {
    ($builder:expr, $url:expr, $options:expr) => {
        $options.into_iter().fold(
            $builder.with_url($url.to_string()),
            |builder, (key, value)| match key.as_ref().to_ascii_lowercase().parse() {
                Ok(key) => builder.with_config(key, value),
                Err(_) => builder,
            },
        )
    };
}

/// The store named by `url` and the object's path in it, each store set
/// up from `options` as `parse_url_opts` does: every option whose name,
/// in lower case, is one of the store's keys (`aws_region`,
/// `google_service_account_key`, `allow_http`, …); the others are not
/// the store's and are passed over.
///
/// # Errors
///
/// `InvalidInput` for a URL that is not a store's, or a store that cannot
/// be set up from the URL and options; `Unsupported` for a store whose
/// feature is off.
pub(crate) fn store_for<K: AsRef<str>, V: Into<String>>(
    url: &str,
    options: impl IntoIterator<Item = (K, V)>,
) -> io::Result<(Arc<dyn ObjectStore>, Path)> {
    let invalid = |e: &dyn std::fmt::Display| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: {e}"))
    };
    let parsed = url::Url::parse(url).map_err(|e| invalid(&e))?;
    let (scheme, path) = ObjectStoreScheme::parse(&parsed).map_err(|e| {
        invalid(&format_args!(
            "{e}; a store's URL is file:///path, memory:///path, or s3://, s3a://, gs://, \
             az://, adl://, azure://, abfs://, abfss://, http:// or https:// with a host"
        ))
    })?;
    let path = Path::parse(path.as_ref()).map_err(|e| invalid(&e))?;
    #[cfg(not(feature = "_remote"))]
    drop(options);
    let store: Arc<dyn ObjectStore> = match scheme {
        ObjectStoreScheme::Local => Arc::new(object_store::local::LocalFileSystem::new()),
        ObjectStoreScheme::Memory => Arc::new(object_store::memory::InMemory::new()),
        #[cfg(feature = "aws")]
        ObjectStoreScheme::AmazonS3 => Arc::new(
            configured!(object_store::aws::AmazonS3Builder::new(), url, options)
                .with_crypto_provider(Arc::new(crate::crypto::RustCrypto))
                .with_http_connector(crate::connector::Connector)
                .build()
                .map_err(|e| invalid(&e))?,
        ),
        #[cfg(feature = "gcp")]
        ObjectStoreScheme::GoogleCloudStorage => Arc::new(
            configured!(
                object_store::gcp::GoogleCloudStorageBuilder::new(),
                url,
                options
            )
            .with_crypto_provider(Arc::new(crate::crypto::RustCrypto))
            .with_http_connector(crate::connector::Connector)
            .build()
            .map_err(|e| invalid(&e))?,
        ),
        #[cfg(feature = "azure")]
        ObjectStoreScheme::MicrosoftAzure => Arc::new(
            configured!(
                object_store::azure::MicrosoftAzureBuilder::new(),
                url,
                options
            )
            .with_crypto_provider(Arc::new(crate::crypto::RustCrypto))
            .with_http_connector(crate::connector::Connector)
            .build()
            .map_err(|e| invalid(&e))?,
        ),
        #[cfg(feature = "http")]
        ObjectStoreScheme::Http => Arc::new(
            configured!(
                object_store::http::HttpBuilder::new(),
                &parsed[..url::Position::BeforePath],
                options
            )
            .with_http_connector(crate::connector::Connector)
            .build()
            .map_err(|e| invalid(&e))?,
        ),
        other => return Err(feature_off(url, &other)),
    };
    Ok((store, path))
}

/// The error of a store whose feature is off.
fn feature_off(url: &str, scheme: &ObjectStoreScheme) -> io::Error {
    let (store, feature) = match scheme {
        ObjectStoreScheme::AmazonS3 => ("Amazon S3", "aws"),
        ObjectStoreScheme::GoogleCloudStorage => ("Google Cloud Storage", "gcp"),
        ObjectStoreScheme::MicrosoftAzure => ("Azure Blob Storage", "azure"),
        ObjectStoreScheme::Http => ("an HTTP server", "http"),
        other => {
            return io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{url}: object_store names this URL's store {other:?}, which \
                     rhizoid-object-store does not open; please report it"
                ),
            );
        }
    };
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "{url}: reading from {store} needs rhizoid-object-store's `{feature}` feature; turn \
             it on in your Cargo.toml"
        ),
    )
}

/// The options of `from_url`: the environment's variables, those whose
/// name and value are Unicode (no store's key or value is otherwise).
pub(crate) fn environment() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(url: &str, options: &[(&str, &str)]) -> (io::ErrorKind, String) {
        let e = store_for(url, options.iter().copied())
            .map(|_| ())
            .expect_err("refused");
        (e.kind(), e.to_string())
    }

    #[test]
    fn urls_that_name_no_store_are_refused() {
        assert_eq!(
            refused("not a url", &[]),
            (
                io::ErrorKind::InvalidInput,
                "not a url: relative URL without a base".to_owned()
            )
        );
        assert_eq!(
            refused("ftp://host/run.root", &[]),
            (
                io::ErrorKind::InvalidInput,
                "ftp://host/run.root: Unable to recognise URL \"ftp://host/run.root\"; a store's \
                 URL is file:///path, memory:///path, or s3://, s3a://, gs://, az://, adl://, \
                 azure://, abfs://, abfss://, http:// or https:// with a host"
                    .to_owned()
            )
        );
    }

    #[test]
    fn local_and_memory_urls_need_no_feature() {
        let (_, path) = store_for("file:///data/run.root", std::iter::empty::<(&str, &str)>())
            .expect("file://");
        assert_eq!(path.as_ref(), "data/run.root");
        let (_, path) =
            store_for("memory:///run.root", std::iter::empty::<(&str, &str)>()).expect("memory://");
        assert_eq!(path.as_ref(), "run.root");
    }

    #[cfg(not(feature = "aws"))]
    #[test]
    fn s3_needs_its_feature() {
        assert_eq!(
            refused("s3://bucket/run.root", &[]),
            (
                io::ErrorKind::Unsupported,
                "s3://bucket/run.root: reading from Amazon S3 needs rhizoid-object-store's `aws` \
                 feature; turn it on in your Cargo.toml"
                    .to_owned()
            )
        );
    }

    #[cfg(not(feature = "gcp"))]
    #[test]
    fn gcs_needs_its_feature() {
        assert_eq!(
            refused("gs://bucket/run.root", &[]),
            (
                io::ErrorKind::Unsupported,
                "gs://bucket/run.root: reading from Google Cloud Storage needs \
                 rhizoid-object-store's `gcp` feature; turn it on in your Cargo.toml"
                    .to_owned()
            )
        );
    }

    #[cfg(not(feature = "azure"))]
    #[test]
    fn azure_needs_its_feature() {
        assert_eq!(
            refused("az://container/run.root", &[]),
            (
                io::ErrorKind::Unsupported,
                "az://container/run.root: reading from Azure Blob Storage needs \
                 rhizoid-object-store's `azure` feature; turn it on in your Cargo.toml"
                    .to_owned()
            )
        );
    }

    #[cfg(not(feature = "http"))]
    #[test]
    fn http_needs_its_feature() {
        assert_eq!(
            refused("https://example.com/run.root", &[]),
            (
                io::ErrorKind::Unsupported,
                "https://example.com/run.root: reading from an HTTP server needs \
                 rhizoid-object-store's `http` feature; turn it on in your Cargo.toml"
                    .to_owned()
            )
        );
    }

    /// A store that cannot be set up says so, after the URL.
    #[cfg(feature = "azure")]
    #[test]
    fn a_store_that_cannot_be_set_up_is_refused() {
        assert_eq!(
            refused("az://container/run.root", &[]),
            (
                io::ErrorKind::InvalidInput,
                "az://container/run.root: Generic MicrosoftAzure error: Account must be specified"
                    .to_owned()
            )
        );
    }

    /// The connector's errors reach the caller of `from_url`.
    #[cfg(feature = "http")]
    #[test]
    fn options_the_client_cannot_apply_are_refused() {
        assert_eq!(
            refused(
                "https://example.com/run.root",
                &[("ALLOW_INVALID_CERTIFICATES", "true")]
            ),
            (
                io::ErrorKind::InvalidInput,
                "https://example.com/run.root: Generic rhizoid-object-store error: the option \
                 `allow_invalid_certificates` is set, but rhizoid's TLS always checks \
                 certificates against the operating system's trusted roots; unset it (its \
                 environment variable, such as ALLOW_INVALID_CERTIFICATES), or build the store \
                 with object_store's own TLS (see the crate's documentation)"
                    .to_owned()
            )
        );
    }

    /// One request, as a test server received it: what it can check.
    #[cfg(any(feature = "aws", feature = "gcp", feature = "azure"))]
    struct Request {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
    }

    #[cfg(any(feature = "aws", feature = "gcp", feature = "azure"))]
    impl Request {
        fn header(&self, name: &str) -> &str {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map_or("", |(_, v)| v.as_str())
        }
    }

    /// A server that answers one `HEAD` for a 4-byte object, and gives the
    /// request back.
    #[cfg(any(feature = "aws", feature = "gcp", feature = "azure"))]
    fn one_head() -> (String, std::thread::JoinHandle<Request>) {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).expect("request line");
            let mut parts = line.split_whitespace();
            let method = parts.next().expect("method").to_owned();
            let target = parts.next().expect("target").to_owned();
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("header");
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').expect("header");
                headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
            }
            reader
                .get_mut()
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 4\r\netag: \"v1\"\r\n\
                      last-modified: Wed, 21 Oct 2015 07:28:00 GMT\r\nconnection: close\r\n\r\n",
                )
                .expect("response");
            Request {
                method,
                target,
                headers,
            }
        });
        (base, server)
    }

    #[cfg(feature = "aws")]
    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    /// AWS's Signature Version 4 (`SigV4`), written here from AWS's documentation:
    /// the signature of a request with these `headers` (the signed ones,
    /// in order).
    #[cfg(feature = "aws")]
    fn sigv4(
        secret: &str,
        region: &str,
        service: &str,
        (method, target): (&str, &str),
        headers: &[(&str, &str)],
    ) -> String {
        use hmac::{KeyInit as _, Mac as _};
        use sha2::{Digest as _, Sha256};
        let mac = |key: &[u8], data: &str| {
            let mut m = hmac::Hmac::<Sha256>::new_from_slice(key).expect("key");
            m.update(data.as_bytes());
            m.finalize().into_bytes().to_vec()
        };
        let value = |name: &str| {
            headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| *v)
                .expect("header")
        };
        let amz_date = value("x-amz-date");
        let date = &amz_date[..8];
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let canonical_headers = headers.iter().fold(String::new(), |mut s, (n, v)| {
            use std::fmt::Write as _;
            let _ = writeln!(s, "{n}:{v}");
            s
        });
        let signed: Vec<&str> = headers.iter().map(|(n, _)| *n).collect();
        let canonical_request = format!(
            "{method}\n{path}\n{query}\n{canonical_headers}\n{}\n{}",
            signed.join(";"),
            value("x-amz-content-sha256")
        );
        let scope = format!("{date}/{region}/{service}/aws4_request");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical_request.as_bytes()))
        );
        let key = [date, region, service, "aws4_request"]
            .iter()
            .fold(format!("AWS4{secret}").into_bytes(), |key, part| {
                mac(&key, part)
            });
        hex(&mac(&key, &to_sign))
    }

    /// The test's `sigv4` gives the signature of AWS's documented example
    /// (the one `object_store` tests its signer with).
    #[cfg(feature = "aws")]
    #[test]
    fn the_tests_sigv4_matches_aws_documented_example() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(
            sigv4(
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "us-east-1",
                "ec2",
                ("GET", "/"),
                &[
                    ("host", "ec2.amazon.com"),
                    ("x-amz-content-sha256", empty),
                    ("x-amz-date", "20220806T180134Z"),
                ],
            ),
            "a3c787a7ed37f7fdfbfd2d7056a3d7c9d85e6d52a2bfbec73793c0be6e7862d4"
        );
    }

    /// An S3 store from a URL signs its requests: the signature the server
    /// receives is the one `sigv4` gives.
    #[cfg(feature = "aws")]
    #[test]
    fn s3_requests_are_signed() {
        let (base, server) = one_head();
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let (store, path) = store_for(
            "s3://bucket/runs/run 1.root",
            [
                ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
                ("AWS_SECRET_ACCESS_KEY", secret),
                ("AWS_REGION", "eu-west-3"),
                ("AWS_ENDPOINT", base.as_str()),
                ("AWS_ALLOW_HTTP", "true"),
                ("NOT_A_STORE_OPTION", "ignored"),
            ],
        )
        .expect("store");
        let source = crate::ObjectStoreSource::new(store, path).expect("head");
        assert_eq!(rhizoid_source::ReadAt::len(&source).expect("len"), 4);
        let request = server.join().expect("server");
        assert_eq!(request.method, "HEAD");
        assert_eq!(request.target, "/bucket/runs/run%201.root");
        let authorization = request.header("authorization");
        let (credential, rest) = authorization
            .strip_prefix("AWS4-HMAC-SHA256 Credential=")
            .and_then(|s| s.split_once(", SignedHeaders="))
            .expect("SigV4");
        let (signed, signature) = rest.split_once(", Signature=").expect("signature");
        assert_eq!(
            credential,
            format!(
                "AKIAIOSFODNN7EXAMPLE/{}/eu-west-3/s3/aws4_request",
                &request.header("x-amz-date")[..8]
            )
        );
        let headers: Vec<(&str, &str)> = signed
            .split(';')
            .map(|name| (name, request.header(name)))
            .collect();
        assert!(signed.starts_with("host;"), "{signed}");
        assert_eq!(
            signature,
            sigv4(
                secret,
                "eu-west-3",
                "s3",
                (&request.method, &request.target),
                &headers
            )
        );
    }

    /// A GCS store from a URL, with a service account's key, sends a token
    /// signed by RS256 with it: the server checks it with the public key.
    #[cfg(feature = "gcp")]
    #[test]
    fn gcs_tokens_are_signed() {
        use base64::Engine as _;
        use rsa::pkcs8::DecodePublicKey as _;
        use rsa::signature::Verifier as _;

        let (base, server) = one_head();
        let pem = include_str!("../tests/data/rs256-pkcs8.pem");
        let key = format!(
            "{{\"private_key\": \"{}\", \"private_key_id\": \"test-key\", \"client_email\": \
             \"reader@example.iam.gserviceaccount.com\", \"gcs_base_url\": \"{base}\"}}",
            pem.replace('\n', "\\n")
        );
        let (store, path) = store_for(
            "gs://bucket/run.root",
            [
                ("GOOGLE_SERVICE_ACCOUNT_KEY", key.as_str()),
                ("ALLOW_HTTP", "true"),
            ],
        )
        .expect("store");
        let source = crate::ObjectStoreSource::new(store, path).expect("head");
        assert_eq!(rhizoid_source::ReadAt::len(&source).expect("len"), 4);
        let request = server.join().expect("server");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("HEAD", "/bucket/run%2Eroot")
        );
        let token = request
            .header("authorization")
            .strip_prefix("Bearer ")
            .expect("bearer");
        let (message, signature) = token.rsplit_once('.').expect("JWT");
        let decode = |s: &str| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(s)
                .expect("base64")
        };
        let claims =
            String::from_utf8(decode(message.split('.').nth(1).expect("claims"))).expect("UTF-8");
        assert!(
            claims.contains("\"iss\":\"reader@example.iam.gserviceaccount.com\""),
            "{claims}"
        );
        let public =
            rsa::PublicKey::from_public_key_pem(include_str!("../tests/data/rs256-public.pem"))
                .expect("public key");
        let signature =
            rsa::pkcs1v15::Signature::try_from(decode(signature).as_slice()).expect("signature");
        rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(public)
            .verify(message.as_bytes(), &signature)
            .expect("signed by the service account's key");
    }

    /// An Azure store from a URL, with an account key, signs its requests
    /// by Shared Key (HMAC-SHA256).
    #[cfg(feature = "azure")]
    #[test]
    fn azure_requests_are_signed() {
        let (base, server) = one_head();
        let (store, path) = store_for(
            "az://container/run.root",
            [
                ("AZURE_STORAGE_ACCOUNT_NAME", "account"),
                // "test-key-for-rhizoid", in base64.
                ("AZURE_STORAGE_ACCOUNT_KEY", "dGVzdC1rZXktZm9yLXJoaXpvaWQ="),
                ("AZURE_STORAGE_ENDPOINT", base.as_str()),
                ("AZURE_ALLOW_HTTP", "true"),
            ],
        )
        .expect("store");
        let source = crate::ObjectStoreSource::new(store, path).expect("head");
        assert_eq!(rhizoid_source::ReadAt::len(&source).expect("len"), 4);
        let request = server.join().expect("server");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("HEAD", "/container/run.root")
        );
        assert!(
            request
                .header("authorization")
                .starts_with("SharedKey account:"),
            "{}",
            request.header("authorization")
        );
    }

    /// An HTTP store from a URL reads files as they are, from sync and
    /// async code (with another store: see the crate's documentation).
    #[cfg(feature = "http")]
    #[test]
    fn http_stores_read_files_as_they_are() {
        use rhizoid_source::FileOffset;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data");
        let names = ["uproot_trees.root", "uproot_hists.root"];
        let files: Vec<(String, Vec<u8>)> = names
            .iter()
            .map(|n| {
                (
                    (*n).to_owned(),
                    std::fs::read(dir.join(n)).expect("fixture"),
                )
            })
            .collect();
        let server = crate::test_server::Server::start(files.clone());
        let allow_http = [("allow_http", "true")];
        let all =
            |len: usize| FileOffset::new(0)..FileOffset::new(u64::try_from(len).expect("length"));
        for (name, bytes) in &files {
            let (store, path) = store_for(&server.url(name), allow_http).expect("store");
            let source = crate::ObjectStoreSource::new(store, path).expect("source");
            let read = rhizoid_source::ReadAt::read_at(&source, all(bytes.len())).expect("read");
            assert_eq!(&read[..], &bytes[..], "{name}");

            let (store, path) = store_for(&server.url(name), allow_http).expect("store");
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let read = rt.block_on(async {
                let source = crate::ObjectStoreSource::new_async(store, path)
                    .await
                    .expect("source");
                rhizoid_source::AsyncReadAt::read_at(&source, all(bytes.len()))
                    .await
                    .expect("read")
            });
            assert_eq!(&read[..], &bytes[..], "{name}, async");
        }
        let (store, path) = store_for(&server.url(names[0]), allow_http).expect("store");
        let source = crate::ObjectStoreSource::open(store, path).expect("source");
        let file = rhizoid_io::File::from_source(source).expect("file");
        assert_eq!(file.tree("events").expect("tree").len(), 1001);
    }
}
