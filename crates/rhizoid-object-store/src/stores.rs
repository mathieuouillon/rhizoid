//! The store a URL names, made as `object_store::parse_url_opts` makes it,
//! but with rhizoid's signing and HTTP client in place of aws-lc-rs's
//! (which `parse_url_opts` cannot be given).

use std::io;
use std::sync::Arc;

use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreScheme};

#[cfg(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http"))]
use crate::WithRhizoid as _;

/// `builder` with `url`, and each option that is one of its keys.
#[cfg(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http"))]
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
    let parsed = url::Url::parse(url)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{}: {e}", shown(url))))?;
    let invalid = |e: &dyn std::fmt::Display| {
        // object_store's errors may hold the URL too.
        let e = e.to_string().replace(parsed.as_str(), &shown(url));
        io::Error::new(io::ErrorKind::InvalidInput, format!("{}: {e}", shown(url)))
    };
    // What rhizoid's client cannot apply is `Unsupported`; the rest of a
    // store that cannot be built, `InvalidInput`.
    #[cfg(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http"))]
    let unbuilt = |e: object_store::Error| {
        let unsupported = matches!(e, object_store::Error::NotSupported { .. });
        let e = invalid(&e);
        if unsupported {
            io::Error::new(io::ErrorKind::Unsupported, e.to_string())
        } else {
            e
        }
    };
    let (scheme, path) = ObjectStoreScheme::parse(&parsed).map_err(|e| {
        invalid(&format_args!(
            "{e}; a store's URL is file:///path, memory:///path, or s3://, s3a://, gs://, \
             az://, adl://, azure://, abfs://, abfss://, http:// or https:// with a host"
        ))
    })?;
    let path = Path::parse(path.as_ref()).map_err(|e| invalid(&e))?;
    #[cfg(not(any(feature = "aws", feature = "gcp", feature = "azure", feature = "http")))]
    drop(options);
    let store: Arc<dyn ObjectStore> = match scheme {
        ObjectStoreScheme::Local => Arc::new(object_store::local::LocalFileSystem::new()),
        ObjectStoreScheme::Memory => Arc::new(object_store::memory::InMemory::new()),
        #[cfg(feature = "aws")]
        ObjectStoreScheme::AmazonS3 => Arc::new(
            configured!(object_store::aws::AmazonS3Builder::new(), url, options)
                .with_rhizoid()
                .build()
                .map_err(unbuilt)?,
        ),
        #[cfg(feature = "gcp")]
        ObjectStoreScheme::GoogleCloudStorage => Arc::new(
            configured!(
                object_store::gcp::GoogleCloudStorageBuilder::new(),
                url,
                options
            )
            .with_rhizoid()
            .build()
            .map_err(unbuilt)?,
        ),
        #[cfg(feature = "azure")]
        ObjectStoreScheme::MicrosoftAzure => Arc::new(
            configured!(
                object_store::azure::MicrosoftAzureBuilder::new(),
                url,
                options
            )
            .with_rhizoid()
            .build()
            .map_err(unbuilt)?,
        ),
        #[cfg(feature = "http")]
        ObjectStoreScheme::Http => Arc::new(
            configured!(
                object_store::http::HttpBuilder::new(),
                &parsed[..url::Position::BeforePath],
                options
            )
            .with_rhizoid()
            .build()
            .map_err(unbuilt)?,
        ),
        other => return Err(feature_off(url, &other)),
    };
    Ok((store, path))
}

/// `url` as errors show it: without its query and fragment, which may
/// hold a signature (Azure's SAS tokens), or a user's name and password.
fn shown(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        // Not a URL: nothing in it is a query or a password.
        return url.to_owned();
    };
    parsed.set_query(None);
    parsed.set_fragment(None);
    // These fail only for URLs without a host, which have neither.
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.into()
}

/// The error of a store whose feature is off.
fn feature_off(url: &str, scheme: &ObjectStoreScheme) -> io::Error {
    let url = shown(url);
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

    /// Errors show the URL without its query or password.
    #[test]
    fn errors_hide_signatures_and_passwords() {
        assert_eq!(
            refused("ftp://user:secret@host/run.root?sig=secret", &[]),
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
                io::ErrorKind::Unsupported,
                "https://example.com/run.root: Operation not supported: the option \
                 `allow_invalid_certificates` is set, but rhizoid's TLS always checks \
                 certificates against the operating system's trusted roots; unset it (its \
                 environment variable, such as ALLOW_INVALID_CERTIFICATES); to trust a \
                 certificate authority of your own, add it to the system's roots"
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
        #[cfg_attr(not(feature = "aws"), allow(dead_code, reason = "S3 uploads only"))]
        body: Vec<u8>,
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
        one_request(
            b"HTTP/1.1 200 OK\r\ncontent-length: 4\r\netag: \"v1\"\r\n\
              last-modified: Wed, 21 Oct 2015 07:28:00 GMT\r\nconnection: close\r\n\r\n",
        )
    }

    /// A server that answers one request with `response`, and gives the
    /// request back, its body read by its `Content-Length`. It waits 10 s
    /// at most for each read, so that a test fails rather than hangs.
    #[cfg(any(feature = "aws", feature = "gcp", feature = "azure"))]
    fn one_request(response: &'static [u8]) -> (String, std::thread::JoinHandle<Request>) {
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .expect("timeout");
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
            let length = headers
                .iter()
                .find(|(n, _)| n == "content-length")
                .map_or(0, |(_, v)| v.parse().expect("length"));
            let mut body = vec![0; length];
            reader.read_exact(&mut body).expect("body");
            reader.get_mut().write_all(response).expect("response");
            Request {
                method,
                target,
                headers,
                body,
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
        payload: &str,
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
            "{method}\n{path}\n{query}\n{canonical_headers}\n{}\n{payload}",
            signed.join(";"),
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

    /// The test's `sigv4` gives the signatures of AWS's examples: the one
    /// `object_store` tests its signer with (from AWS's documented Python
    /// example), and one of AWS's own test suite.
    #[cfg(feature = "aws")]
    #[test]
    fn the_tests_sigv4_matches_aws_examples() {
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
                empty,
            ),
            "a3c787a7ed37f7fdfbfd2d7056a3d7c9d85e6d52a2bfbec73793c0be6e7862d4"
        );
        // AWS's Signature Version 4 test suite, `get-vanilla`.
        assert_eq!(
            sigv4(
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
                "us-east-1",
                "service",
                ("GET", "/"),
                &[
                    ("host", "example.amazonaws.com"),
                    ("x-amz-date", "20150830T123600Z"),
                ],
                empty,
            ),
            "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    /// That `request` is signed by `SigV4` with `secret`, for S3 in `region`.
    #[cfg(feature = "aws")]
    fn assert_sigv4(request: &Request, secret: &str, region: &str) {
        let authorization = request.header("authorization");
        let (credential, rest) = authorization
            .strip_prefix("AWS4-HMAC-SHA256 Credential=")
            .and_then(|s| s.split_once(", SignedHeaders="))
            .expect("SigV4");
        let (signed, signature) = rest.split_once(", Signature=").expect("signature");
        assert_eq!(
            credential,
            format!(
                "AKIAIOSFODNN7EXAMPLE/{}/{region}/s3/aws4_request",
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
                region,
                "s3",
                (&request.method, &request.target),
                &headers,
                request.header("x-amz-content-sha256"),
            )
        );
    }

    /// The S3 store of a URL on a local server.
    #[cfg(feature = "aws")]
    fn s3_store(url: &str, base: &str, secret: &str) -> (Arc<dyn ObjectStore>, Path) {
        store_for(
            url,
            [
                ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
                ("AWS_SECRET_ACCESS_KEY", secret),
                ("AWS_REGION", "eu-west-3"),
                ("AWS_ENDPOINT", base),
                ("AWS_ALLOW_HTTP", "true"),
                ("NOT_A_STORE_OPTION", "ignored"),
            ],
        )
        .expect("store")
    }

    /// An S3 store from a URL signs its requests: the signature the server
    /// receives is the one `sigv4` gives.
    #[cfg(feature = "aws")]
    #[test]
    fn s3_requests_are_signed() {
        let (base, server) = one_head();
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let (store, path) = s3_store("s3://bucket/runs/run 1.root", &base, secret);
        let runtime = crate::Runtime::start().expect("runtime");
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("head");
        assert_eq!(rhizoid_source::ReadAt::len(&source).expect("len"), 4);
        let request = server.join().expect("server");
        assert_eq!(request.method, "HEAD");
        assert_eq!(request.target, "/bucket/runs/run%201.root");
        assert!(
            request.header("user-agent").starts_with("rhizoid/"),
            "{}",
            request.header("user-agent")
        );
        assert_sigv4(&request, secret, "eu-west-3");
    }

    /// A resolver that answers 127.0.0.1 for every name.
    #[cfg(feature = "aws")]
    #[derive(Debug)]
    struct Loopback;

    #[cfg(feature = "aws")]
    impl object_store::client::DnsResolver for Loopback {
        fn resolve(&self, _host: &str) -> object_store::client::DnsFuture {
            Box::pin(async { Ok(vec![std::net::IpAddr::from([127, 0, 0, 1])]) })
        }
    }

    /// An S3 store built by hand through `WithRhizoid`, with options set in
    /// code (credentials, default headers, a DNS resolver), signs its
    /// requests, and its client applies those options.
    #[cfg(feature = "aws")]
    #[test]
    fn s3_stores_built_by_hand_are_signed() {
        use crate::WithRhizoid as _;
        let (base, server) = one_head();
        let port = base.rsplit(':').next().expect("port");
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let mut headers = http::HeaderMap::new();
        headers.insert("x-run", http::HeaderValue::from_static("2026"));
        let options = object_store::ClientOptions::new()
            .with_allow_http(true)
            .with_default_headers(headers)
            .with_dns_resolver(Arc::new(Loopback));
        let store = object_store::aws::AmazonS3Builder::new()
            .with_bucket_name("bucket")
            .with_region("eu-west-3")
            .with_access_key_id("AKIAIOSFODNN7EXAMPLE")
            .with_secret_access_key(secret)
            // A name only the resolver knows.
            .with_endpoint(format!("http://store.test:{port}"))
            .with_client_options(options)
            .with_rhizoid()
            .build()
            .expect("store");
        let runtime = crate::Runtime::start().expect("runtime");
        let source =
            crate::ObjectStoreSource::new(&runtime, Arc::new(store), "run.root").expect("head");
        assert_eq!(rhizoid_source::ReadAt::len(&source).expect("len"), 4);
        let request = server.join().expect("server");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("HEAD", "/bucket/run.root")
        );
        assert_eq!(request.header("host"), format!("store.test:{port}"));
        assert_eq!(request.header("x-run"), "2026");
        assert_sigv4(&request, secret, "eu-west-3");
    }

    /// An upload in several parts reaches the server whole, with its
    /// length, its SHA-256 (by the provider) and a signature over both.
    #[cfg(feature = "aws")]
    #[test]
    fn s3_uploads_are_whole_and_signed() {
        use object_store::ObjectStoreExt as _;
        use sha2::Digest as _;
        let (base, server) = one_request(
            b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\netag: \"v2\"\r\nconnection: close\r\n\r\n",
        );
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let (store, path) = s3_store("s3://bucket/out.root", &base, secret);
        let payload: object_store::PutPayload = [
            bytes::Bytes::from_static(b"root"),
            bytes::Bytes::from_static(b" file "),
            bytes::Bytes::from_static(b"bytes"),
        ]
        .into_iter()
        .collect();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(store.put(&path, payload)).expect("put");
        let request = server.join().expect("server");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("PUT", "/bucket/out.root")
        );
        assert_eq!(request.body, b"root file bytes");
        assert_eq!(request.header("content-length"), "15");
        assert_eq!(
            request.header("x-amz-content-sha256"),
            hex(&sha2::Sha256::digest(b"root file bytes"))
        );
        assert_sigv4(&request, secret, "eu-west-3");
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
        let runtime = crate::Runtime::start().expect("runtime");
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("head");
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
        use base64::Engine as _;
        use hmac::{KeyInit as _, Mac as _};
        use std::fmt::Write as _;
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
        let runtime = crate::Runtime::start().expect("runtime");
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("head");
        assert_eq!(rhizoid_source::ReadAt::len(&source).expect("len"), 4);
        let request = server.join().expect("server");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("HEAD", "/container/run.root")
        );
        // Shared Key, written here from Azure's documentation: the verb,
        // eleven standard headers (`Content-Length` empty when 0), the
        // `x-ms-` headers sorted, and the resource.
        let standard = [
            "content-encoding",
            "content-language",
            "content-length",
            "content-md5",
            "content-type",
            "date",
            "if-modified-since",
            "if-match",
            "if-none-match",
            "if-unmodified-since",
            "range",
        ];
        let mut to_sign = format!("{}\n", request.method);
        for name in standard {
            let value = request.header(name);
            let value = if name == "content-length" && value == "0" {
                ""
            } else {
                value
            };
            to_sign.push_str(value);
            to_sign.push('\n');
        }
        let mut ms: Vec<&(String, String)> = request
            .headers
            .iter()
            .filter(|(n, _)| n.starts_with("x-ms-"))
            .collect();
        ms.sort();
        for (name, value) in ms {
            let _ = writeln!(to_sign, "{name}:{value}");
        }
        to_sign.push_str("/account/container/run.root");
        let mut mac =
            hmac::Hmac::<sha2::Sha256>::new_from_slice(b"test-key-for-rhizoid").expect("key");
        mac.update(to_sign.as_bytes());
        let signature =
            base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        assert_eq!(
            request.header("authorization"),
            format!("SharedKey account:{signature}")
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
        let runtime = crate::Runtime::start().expect("runtime");
        let allow_http = [("allow_http", "true")];
        let all =
            |len: usize| FileOffset::new(0)..FileOffset::new(u64::try_from(len).expect("length"));
        for (name, bytes) in &files {
            let (store, path) = store_for(&server.url(name), allow_http).expect("store");
            let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
            let read = rhizoid_source::ReadAt::read_at(&source, all(bytes.len())).expect("read");
            assert_eq!(&read[..], &bytes[..], "{name}");

            let (store, path) = store_for(&server.url(name), allow_http).expect("store");
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let read = rt.block_on(async {
                let source = crate::AsyncObjectStoreSource::new(store, path)
                    .await
                    .expect("source");
                rhizoid_source::AsyncReadAt::read_at(&source, all(bytes.len()))
                    .await
                    .expect("read")
            });
            assert_eq!(&read[..], &bytes[..], "{name}, async");
        }
        let (store, path) = store_for(&server.url(names[0]), allow_http).expect("store");
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
        let source = rhizoid_io::io::ReadCache::new(rhizoid_io::io::Coalesce::new(
            source,
            rhizoid_io::io::CoalesceOptions::new(),
        ));
        let file =
            rhizoid_io::File::from_source(source, rhizoid_io::ReadOptions::new()).expect("file");
        assert_eq!(file.tree("events").expect("tree").len(), 1001);
    }

    /// A store whose connections were pooled by a runtime since dropped
    /// still reads on another: those connections closed with the runtime,
    /// and the request opens a new one (within a minute, or the test
    /// fails rather than hang).
    #[cfg(feature = "http")]
    #[test]
    fn a_store_outlives_the_runtime_that_pooled_its_connections() {
        use rhizoid_source::FileOffset;
        let name = "uproot_hists.root";
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../rhizoid-io/tests/data")
                .join(name),
        )
        .expect("fixture");
        let server = crate::test_server::Server::start(vec![(name.to_owned(), bytes)]);
        let (store, path) = store_for(&server.url(name), [("allow_http", "true")]).expect("store");
        let first = crate::Runtime::start().expect("runtime");
        let source =
            crate::ObjectStoreSource::new(&first, store.clone(), path.clone()).expect("source");
        let head = FileOffset::new(0)..FileOffset::new(4);
        let read = rhizoid_source::ReadAt::read_at(&source, head.clone()).expect("read");
        assert_eq!(&read[..], b"root");
        drop((source, first));

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let second = crate::Runtime::start().expect("runtime");
            let read = crate::ObjectStoreSource::new(&second, store, path)
                .and_then(|source| rhizoid_source::ReadAt::read_at(&source, head));
            let _ = tx.send(read.map(|b| b.to_vec()).map_err(|e| e.to_string()));
        });
        let read = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the read ended");
        assert_eq!(read, Ok(b"root".to_vec()));
    }

    /// A long range is a `get` for each 8 MiB of it.
    #[cfg(feature = "http")]
    #[test]
    fn long_ranges_are_several_requests() {
        use rhizoid_source::{AsyncReadAt as _, FileOffset, ReadAt as _};
        let data: Vec<u8> = (0..5_u32 << 20).flat_map(u32::to_le_bytes).collect();
        let server = crate::test_server::Server::start(vec![("f".to_owned(), data.clone())]);
        let sizes = || {
            let mut sizes = std::mem::take(&mut *server.behaviour.answers.lock().expect("lock"));
            sizes.sort_unstable();
            sizes
        };
        let open = || store_for(&server.url("f"), [("allow_http", "true")]).expect("store");
        let at = |a: u64, b: u64| FileOffset::new(a)..FileOffset::new(b);
        let runtime = crate::Runtime::start().expect("runtime");
        let (store, path) = open();
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
        let read = source.read_at(at(0, 20 << 20)).expect("read");
        // Not `assert_eq`, which would print megabytes.
        assert!(read[..] == data[..]);
        assert_eq!(sizes(), [4 << 20, 8 << 20, 8 << 20]);
        let read = source.read_ranges(&[at(3, 3), at(1, (8 << 20) + 2), at(5, 9)]);
        let read = read.expect("read");
        assert!(read[0].is_empty() && read[1][..] == data[1..(8 << 20) + 2]);
        assert_eq!(read[2], data[5..9]);
        assert_eq!(sizes(), [1, 4, 8 << 20]);
        let e = source.read_ranges(&[at(0, 1), at(0, u64::MAX)]);
        let e = e.expect_err("past the end");
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(sizes(), [0_u64; 0]);

        let (store, path) = open();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let read = rt.block_on(async {
            let source = crate::AsyncObjectStoreSource::new(store, path).await?;
            source.read_at(at(0, 20 << 20)).await
        });
        assert!(read.expect("read")[..] == data[..]);
        assert_eq!(sizes(), [4 << 20, 8 << 20, 8 << 20]);
    }

    /// An object whose `ETag` is weak is read: `If-Match` never matches
    /// one, so the date pins the version, if there is one.
    #[cfg(feature = "http")]
    #[test]
    fn an_object_with_a_weak_etag_is_read() {
        use rhizoid_source::{AsyncReadAt as _, FileOffset, ReadAt as _};
        let files = vec![("f".to_owned(), b"0123456789".to_vec())];
        let server = crate::test_server::Server::start(files);
        "W/\"v1\"".clone_into(&mut server.behaviour.etag.lock().expect("lock"));
        let open = || store_for(&server.url("f"), [("allow_http", "true")]).expect("store");
        let runtime = crate::Runtime::start().expect("runtime");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let part = FileOffset::new(2)..FileOffset::new(5);
        for date in ["", "Tue, 01 Dec 2026 10:00:00 GMT"] {
            date.clone_into(&mut server.behaviour.modified.lock().expect("lock"));
            let (store, path) = open();
            let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
            assert_eq!(source.read_at(part.clone()).expect("read")[..], b"234"[..]);
            let since = server
                .behaviour
                .unmodified_since
                .lock()
                .expect("lock")
                .take();
            assert_eq!(since.as_deref(), (!date.is_empty()).then_some(date));

            let (store, path) = open();
            let read = rt.block_on(async {
                let source = crate::AsyncObjectStoreSource::new(store, path).await?;
                source.read_at(part.clone()).await
            });
            assert_eq!(read.expect("read")[..], b"234"[..]);
        }
    }

    /// An answer whose `ETag` is another than at open is an error, where no
    /// condition makes the server refuse: a weak one, without a date.
    #[cfg(feature = "http")]
    #[test]
    fn an_answer_of_another_version_is_an_error() {
        use std::sync::atomic::Ordering;

        use rhizoid_source::{FileOffset, ReadAt as _};
        let files = vec![("f".to_owned(), b"0123456789".to_vec())];
        let server = crate::test_server::Server::start(files);
        let tag = |tag: &str| tag.clone_into(&mut server.behaviour.etag.lock().expect("lock"));
        tag("W/\"v1\"");
        let runtime = crate::Runtime::start().expect("runtime");
        let (store, path) = store_for(&server.url("f"), [("allow_http", "true")]).expect("store");
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
        let part = FileOffset::new(2)..FileOffset::new(5);
        assert_eq!(source.read_at(part.clone()).expect("read")[..], b"234"[..]);
        tag("W/\"v2\"");
        let requests = || server.behaviour.requests.load(Ordering::Relaxed);
        let before = requests();
        let e = source.read_at(part).expect_err("replaced");
        assert_eq!(requests() - before, 4);
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            e.to_string(),
            "the object changed in the store while it was read: its ETag is W/\"v2\", it was \
             W/\"v1\""
        );
    }

    /// Mirrors that answer in turn, with an `ETag` of each and no date: the
    /// one seen at open is asked again.
    #[cfg(feature = "http")]
    #[test]
    fn mirrors_in_turn_are_read_from_the_first() {
        use rhizoid_source::{FileOffset, ReadAt as _};
        let files = vec![("f".to_owned(), b"0123456789".to_vec())];
        let server = crate::test_server::Server::start(files);
        // Weak, so that no condition is sent.
        "W/\"a\"".clone_into(&mut server.behaviour.etag.lock().expect("lock"));
        *server.behaviour.etag_in_turn.lock().expect("lock") = Some("W/\"b\"".to_owned());
        let runtime = crate::Runtime::start().expect("runtime");
        let (store, path) = store_for(&server.url("f"), [("allow_http", "true")]).expect("store");
        let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
        for _ in 0..3 {
            let read = source.read_at(FileOffset::new(2)..FileOffset::new(5));
            assert_eq!(read.expect("read")[..], b"234"[..]);
        }
    }

    /// Without an `ETag`, an answer of another date is of another version,
    /// unless the date seen at open may be that of the answer: some servers
    /// give the present one.
    #[cfg(feature = "http")]
    #[test]
    fn a_date_of_the_answer_is_no_version() {
        use rhizoid_source::{FileOffset, ReadAt as _};
        let files = vec![("f".to_owned(), b"0123456789".to_vec())];
        let server = crate::test_server::Server::start(files);
        server.behaviour.etag.lock().expect("lock").clear();
        let runtime = crate::Runtime::start().expect("runtime");
        let read = |ago: u64, then: u64| {
            let give = |ago| {
                let date = std::time::SystemTime::now() - std::time::Duration::from_secs(ago);
                *server.behaviour.modified.lock().expect("lock") = http_date(date);
            };
            give(ago);
            let (store, path) =
                store_for(&server.url("f"), [("allow_http", "true")]).expect("store");
            let source = crate::ObjectStoreSource::new(&runtime, store, path).expect("source");
            give(then);
            source.read_at(FileOffset::new(2)..FileOffset::new(5))
        };
        assert_eq!(read(10, 0).expect("the present")[..], b"234"[..]);
        let e = read(3600, 0).expect_err("replaced");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        let said = "the object changed in the store while it was read: its date is ";
        assert!(e.to_string().starts_with(said), "{e}");
    }

    /// `at` as an HTTP server writes it, by the dates of `object_store`.
    #[cfg(feature = "http")]
    fn http_date(at: std::time::SystemTime) -> String {
        let date = object_store::ObjectMeta {
            location: Path::default(),
            last_modified: at.into(),
            size: 0,
            e_tag: None,
            version: None,
        }
        .last_modified;
        date.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
    }

    /// The options of `from_url` are the environment's variables of
    /// Unicode name and value, all of them, each with its value. Failures
    /// name keys and counts only: values may be secrets.
    #[test]
    fn the_environment_is_every_unicode_variable() {
        let options: Vec<(String, String)> = environment().collect();
        // Cargo runs the tests with the package's name set.
        let name = options
            .iter()
            .find(|(k, _)| k == "CARGO_PKG_NAME")
            .map(|(_, v)| v.as_str());
        assert_eq!(name, Some(env!("CARGO_PKG_NAME")));
        for (k, v) in &options {
            assert!(
                std::env::var_os(k).is_some_and(|value| value == v.as_str()),
                "{k} is not given its value"
            );
        }
        let unicode = std::env::vars_os()
            .filter(|(k, v)| k.to_str().is_some() && v.to_str().is_some())
            .count();
        assert_eq!(options.len(), unicode, "the count of Unicode variables");
    }
}
