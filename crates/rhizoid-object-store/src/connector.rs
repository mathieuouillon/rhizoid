//! The HTTP client of the stores `from_url` makes: rhizoid-io's reqwest
//! client (graviola's TLS, the operating system's verifier and roots),
//! set up from the store's `ClientOptions` as `object_store`'s own client
//! is, and carrying its requests as `object_store`'s `reqwest` feature
//! does. That feature is not used: its client has reqwest's default TLS
//! provider, which this build does not have (aws-lc-rs, C), and it does
//! not build without one (on processors other than `x86_64` and
//! `aarch64`).
//!
//! Private, and given only to the builders of `from_url`: their options
//! come from the URL and the environment, as strings, and so a connector
//! reads them all back (`ClientOptions::get_config_value`, plus default
//! headers and a DNS resolver, which strings cannot set). Root
//! certificates added in code (`ClientOptions::with_root_certificate`)
//! cannot be read back: a store built by hand with them must keep
//! `object_store`'s own client.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use object_store::ClientConfigKey as Key;
use object_store::ClientOptions;
use object_store::client::{
    DnsResolver, HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse,
    HttpResponseBody, HttpService,
};

/// Whether rhizoid-io's client has TLS here: on the processors graviola
/// builds for (on one without the instructions graviola needs, TLS is an
/// error from rhizoid-io that says so).
const OWN_TLS: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));

/// The connector given to each store's builder.
#[derive(Debug)]
pub(crate) struct Connector;

impl HttpConnector for Connector {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(Service {
            client: client(options)?,
            tls: OWN_TLS,
        }))
    }
}

/// An error of the connector, as `object_store` carries it.
fn error(message: String) -> object_store::Error {
    object_store::Error::Generic {
        store: "rhizoid-object-store",
        source: message.into(),
    }
}

/// What the connector does with each option `object_store` has, by name;
/// what a test checks against `ClientOptions`' fields, so that one added
/// by a new `object_store` is seen.
#[cfg(test)]
pub(crate) const HANDLED: [(&str, &str); 22] = [
    ("user_agent", "applied"),
    (
        "root_certificates",
        "set in code only: not given by from_url",
    ),
    ("no_system_certificates", "refused when set"),
    ("content_type_map", "used by the store, not the client"),
    ("default_content_type", "used by the store, not the client"),
    ("default_headers", "applied"),
    ("proxy_url", "applied"),
    (
        "proxy_ca_certificate",
        "refused with a proxy, ignored without (as object_store)",
    ),
    ("proxy_excludes", "applied"),
    ("allow_http", "applied"),
    ("allow_invalid_certificates", "refused when set"),
    ("timeout", "applied"),
    ("connect_timeout", "applied"),
    ("read_timeout", "applied"),
    ("pool_idle_timeout", "applied"),
    ("pool_max_idle_per_host", "applied"),
    (
        "http2_keep_alive_interval",
        "applied (for HTTP/2, which is not negotiated)",
    ),
    (
        "http2_keep_alive_timeout",
        "applied (for HTTP/2, which is not negotiated)",
    ),
    (
        "http2_keep_alive_while_idle",
        "applied (for HTTP/2, which is not negotiated)",
    ),
    (
        "http2_max_frame_size",
        "applied (for HTTP/2, which is not negotiated)",
    ),
    (
        "http1_only",
        "applied; false gives HTTP/1.1 too: rhizoid's TLS offers no HTTP/2 (ALPN)",
    ),
    ("http2_only", "refused when set"),
];

/// An option's value, as `object_store` parses it.
fn value<T>(
    options: &ClientOptions,
    key: Key,
    parse: fn(&str) -> Option<T>,
    what: &str,
) -> object_store::Result<Option<T>> {
    let Some(text) = options.get_config_value(&key) else {
        return Ok(None);
    };
    parse(&text).map(Some).ok_or_else(|| {
        error(format!(
            "the option `{}` is \"{text}\", which is not {what}",
            key.as_ref()
        ))
    })
}

/// A boolean option, as `object_store` reads them.
fn flag(options: &ClientOptions, key: Key) -> object_store::Result<bool> {
    let parse = |v: &str| match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" | "y" => Some(true),
        "0" | "false" | "off" | "no" | "n" => Some(false),
        _ => None,
    };
    Ok(value(options, key, parse, "true or false")?.unwrap_or(false))
}

/// A duration option (`30 seconds`, `5s`), as `object_store` reads them.
fn duration(options: &ClientOptions, key: Key) -> object_store::Result<Option<Duration>> {
    value(
        options,
        key,
        |v| humantime::parse_duration(v).ok(),
        "a duration (such as `30s`)",
    )
}

/// The reqwest client for `options`, made as `object_store`'s
/// `ClientOptions::client` makes its own, from rhizoid-io's builder.
fn client(options: &ClientOptions) -> object_store::Result<reqwest::Client> {
    let mut builder = rhizoid_io::io::AsyncHttpSource::client_builder()
        .map_err(|e| error(format!("rhizoid's HTTP client cannot be made: {e}")))?;

    // TLS is rhizoid-io's, set up already: its options cannot be applied.
    for key in [Key::AllowInvalidCertificates, Key::NoSystemCertificates] {
        if flag(options, key)? {
            return Err(error(format!(
                "the option `{}` is set, but rhizoid's TLS always checks certificates against \
                 the operating system's trusted roots; unset it (its environment variable, such \
                 as {}), or build the store with object_store's own TLS (see the crate's \
                 documentation)",
                key.as_ref(),
                key.as_ref().to_ascii_uppercase()
            )));
        }
    }

    // When it is not given, rhizoid-io's user agent stays (object_store's
    // is `object_store/<version>`).
    if let Some(agent) = options.get_config_value(&Key::UserAgent) {
        builder = builder.user_agent(agent);
    }
    if let Some(headers) = options.get_default_headers() {
        builder = builder.default_headers(headers.clone());
    }

    if let Some(url) = options.get_config_value(&Key::ProxyUrl) {
        let mut proxy = reqwest::Proxy::all(&url)
            // Not the URL, which may hold a password.
            .map_err(|e| error(format!("the option `proxy_url` cannot be used: {e}")))?;
        if options.get_config_value(&Key::ProxyCaCertificate).is_some() {
            return Err(error(
                "the option `proxy_ca_certificate` is set, but rhizoid's TLS trusts the operating \
                 system's roots only; add the proxy's certificate authority to the system's, and \
                 unset the option"
                    .to_owned(),
            ));
        }
        if let Some(excludes) = options.get_config_value(&Key::ProxyExcludes) {
            proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&excludes));
        }
        builder = builder.proxy(proxy);
    }

    // rhizoid-io's builder has a 30 s timeout; object_store's options
    // have one too unless removed in code.
    if let Some(t) = duration(options, Key::Timeout)? {
        builder = builder.timeout(t);
    }
    if let Some(t) = duration(options, Key::ConnectTimeout)? {
        builder = builder.connect_timeout(t);
    }
    if let Some(t) = duration(options, Key::ReadTimeout)? {
        builder = builder.read_timeout(t);
    }
    if let Some(t) = duration(options, Key::PoolIdleTimeout)? {
        builder = builder.pool_idle_timeout(t);
    }
    if let Some(n) = value(
        options,
        Key::PoolMaxIdlePerHost,
        |v| v.parse().ok(),
        "a number of connections",
    )? {
        builder = builder.pool_max_idle_per_host(n);
    }
    if let Some(t) = duration(options, Key::Http2KeepAliveInterval)? {
        builder = builder.http2_keep_alive_interval(t);
    }
    if let Some(t) = duration(options, Key::Http2KeepAliveTimeout)? {
        builder = builder.http2_keep_alive_timeout(t);
    }
    if flag(options, Key::Http2KeepAliveWhileIdle)? {
        builder = builder.http2_keep_alive_while_idle(true);
    }
    if let Some(n) = value(
        options,
        Key::Http2MaxFrameSize,
        |v| v.parse::<u32>().ok(),
        "a frame size in bytes",
    )? {
        builder = builder.http2_max_frame_size(Some(n));
    }
    // rhizoid-io's TLS offers no HTTP/2 in its handshake (ALPN), so with
    // `http1_only` false, as without it, requests go over HTTP/1.1.
    if flag(options, Key::Http1Only)? {
        builder = builder.http1_only();
    }
    if flag(options, Key::Http2Only)? {
        return Err(error(
            "the option `http2_only` is set, but rhizoid's TLS does not offer HTTP/2 in its \
             handshake (ALPN), which servers need to speak it over TLS; unset it (its \
             environment variable, such as HTTP2_ONLY)"
                .to_owned(),
        ));
    }

    // As object_store: no compression, which would change `Content-Length`.
    builder = builder.no_gzip().no_brotli().no_zstd().no_deflate();

    let resolver: Option<Arc<dyn DnsResolver>> = match options.dns_resolver() {
        Some(resolver) => Some(Arc::clone(resolver)),
        None if flag(options, Key::RandomizeAddresses)? => Some(Arc::new(Shuffle)),
        None => None,
    };
    if let Some(resolver) = resolver {
        builder = builder.dns_resolver(Arc::new(Resolver(resolver)));
    }

    builder
        .https_only(!flag(options, Key::AllowHttp)?)
        .build()
        .map_err(|e| error(format!("the HTTP client cannot be made: {e}")))
}

/// A [`DnsResolver`] as reqwest takes one.
struct Resolver(Arc<dyn DnsResolver>);

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolving = self.0.resolve(name.as_str());
        Box::pin(async move {
            let ips = resolving.await?;
            // Port 0: reqwest puts the URL's in its place.
            let addrs: reqwest::dns::Addrs =
                Box::new(ips.into_iter().map(|ip| std::net::SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

/// The addresses of a host in a random order, to spread requests over a
/// store's servers: `object_store`'s `randomize_addresses`, on by default.
#[derive(Debug)]
struct Shuffle;

impl DnsResolver for Shuffle {
    fn resolve(&self, host: &str) -> object_store::client::DnsFuture {
        let host = host.to_owned();
        Box::pin(async move {
            let mut ips = tokio::task::spawn_blocking(move || {
                use std::net::ToSocketAddrs as _;
                (host.as_str(), 0)
                    .to_socket_addrs()
                    .map(|addrs| addrs.map(|a| a.ip()).collect::<Vec<_>>())
            })
            .await??;
            shuffle(&mut ips, random);
            Ok(ips)
        })
    }
}

/// A random number: what a hasher seeded at random gives (std's, enough
/// for an order of addresses).
fn random() -> u64 {
    use std::hash::{BuildHasher as _, Hasher as _};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

/// Fisher-Yates, with `random` as the source.
fn shuffle<T>(items: &mut [T], mut random: impl FnMut() -> u64) {
    for i in (1..items.len()).rev() {
        let bound = u64::try_from(i + 1).unwrap_or(u64::MAX);
        let j = usize::try_from(random() % bound).unwrap_or(0);
        items.swap(i, j);
    }
}

/// rhizoid-io's client, refusing `https://` with an error that says why
/// where it has no TLS (on processors other than `x86_64` and `aarch64`),
/// where reqwest would say only that the scheme is not `http`.
#[derive(Debug)]
struct Service {
    client: reqwest::Client,
    tls: bool,
}

/// What `https://` is refused with where rhizoid has no TLS.
fn no_tls(request: &HttpRequest) -> Option<HttpError> {
    let uri = request.uri();
    if !uri
        .scheme_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("https"))
    {
        return None;
    }
    // The host and port only: a query may hold a signature (Azure's SAS
    // tokens), and the authority a password.
    let host = match (uri.host(), uri.port_u16()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (host, None) => host.unwrap_or_default().to_owned(),
        (None, Some(_)) => String::new(),
    };
    Some(HttpError::new(
        HttpErrorKind::Unknown,
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "https://{host}: rhizoid's HTTP client has no TLS on this computer: its TLS is \
                 graviola's, which runs on x86_64 and aarch64 processors only, and this one is \
                 neither; use an http:// endpoint (with allow_http), or build the store with \
                 object_store's own TLS feature and give it to ObjectStoreSource::new"
            ),
        ),
    ))
}

impl HttpService for Service {
    fn call<'s, 'f>(
        &'s self,
        request: HttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'f>>
    where
        's: 'f,
        Self: 'f,
    {
        if !self.tls
            && let Some(e) = no_tls(&request)
        {
            return Box::pin(async move { Err(e) });
        }
        let client = self.client.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let url = reqwest::Url::parse(&parts.uri.to_string())
                .map_err(|e| HttpError::new(HttpErrorKind::Unknown, e))?;
            let mut request = reqwest::Request::new(parts.method, url);
            *request.headers_mut() = parts.headers;
            *request.body_mut() = Some(match body.as_bytes() {
                Some(bytes) => bytes.clone().into(),
                None => reqwest::Body::wrap(body),
            });
            let response: http::Response<reqwest::Body> =
                client.execute(request).await.map_err(http_error)?.into();
            let (parts, body) = response.into_parts();
            let body = http_body_util::BodyExt::map_err(body, http_error);
            Ok(HttpResponse::from_parts(parts, HttpResponseBody::new(body)))
        })
    }
}

/// A reqwest error as `object_store` classes it, which says whether the
/// request is retried: as its own client does.
fn http_error(e: reqwest::Error) -> HttpError {
    use std::error::Error as _;
    let mut kind = if e.is_timeout() {
        HttpErrorKind::Timeout
    } else if e.is_connect() {
        HttpErrorKind::Connect
    } else if e.is_decode() {
        HttpErrorKind::Decode
    } else {
        HttpErrorKind::Unknown
    };
    let mut source = e.source();
    while kind == HttpErrorKind::Unknown
        && let Some(cause) = source
    {
        if let Some(cause) = cause.downcast_ref::<hyper::Error>() {
            if cause.is_closed() || cause.is_incomplete_message() || cause.is_body_write_aborted() {
                kind = HttpErrorKind::Request;
            } else if cause.is_timeout() {
                kind = HttpErrorKind::Timeout;
            }
        }
        if let Some(cause) = cause.downcast_ref::<std::io::Error>() {
            match cause.kind() {
                std::io::ErrorKind::TimedOut => kind = HttpErrorKind::Timeout,
                std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof => kind = HttpErrorKind::Interrupted,
                _ => {}
            }
        }
        source = cause.source();
    }
    // Without the URL, whose query may hold a signature; object_store adds
    // it to its own error where it is not one.
    HttpError::new(kind, e.without_url())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field of `ClientOptions` is one the connector knows what to
    /// do with: a field added by a new `object_store` fails this test.
    #[test]
    fn every_client_option_is_handled() {
        let debug = format!("{:?}", ClientOptions::new());
        let body = debug
            .strip_prefix("ClientOptions { ")
            .and_then(|s| s.strip_suffix(" }"))
            .expect("ClientOptions { … }");
        // `name: value` at depth 0.
        let mut fields = Vec::new();
        let (mut depth, mut start) = (0_i32, 0);
        for (i, c) in body.char_indices() {
            match c {
                '{' | '(' | '[' => depth += 1,
                '}' | ')' | ']' => depth -= 1,
                ',' if depth == 0 => {
                    fields.push(body[start..i].trim().to_owned());
                    start = i + 1;
                }
                _ => {}
            }
        }
        fields.push(body[start..].trim().to_owned());
        let names: Vec<&str> = fields
            .iter()
            .map(|f| f.split(':').next().expect("name").trim())
            .collect();
        let handled: Vec<&str> = HANDLED.iter().map(|(n, _)| *n).collect();
        let mut missing: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| !handled.contains(n) && *n != "randomize_addresses" && *n != "dns_resolver")
            .collect();
        missing.sort_unstable();
        assert!(
            missing.is_empty(),
            "options the connector does not handle: {missing:?}"
        );
        // And none it names is gone (root certificates are a field only
        // with object_store's `reqwest` feature, which is off).
        let stale: Vec<&str> = handled
            .iter()
            .copied()
            .filter(|n| !names.contains(n) && *n != "root_certificates")
            .collect();
        assert!(stale.is_empty(), "options that are no longer: {stale:?}");
    }

    fn refused(options: &ClientOptions) -> String {
        Connector
            .connect(options)
            .map(|_| ())
            .expect_err("refused")
            .to_string()
    }

    #[test]
    fn tls_options_that_cannot_apply_are_refused() {
        assert_eq!(
            refused(&ClientOptions::new().with_allow_invalid_certificates(true)),
            "Generic rhizoid-object-store error: the option `allow_invalid_certificates` is \
             set, but rhizoid's TLS always checks certificates against the operating system's \
             trusted roots; unset it (its environment variable, such as \
             ALLOW_INVALID_CERTIFICATES), or build the store with object_store's own TLS (see \
             the crate's documentation)"
        );
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::NoSystemCertificates, "yes")),
            "Generic rhizoid-object-store error: the option `disable_system_certificates` is \
             set, but rhizoid's TLS always checks certificates against the operating system's \
             trusted roots; unset it (its environment variable, such as \
             DISABLE_SYSTEM_CERTIFICATES), or build the store with object_store's own TLS (see \
             the crate's documentation)"
        );
        assert_eq!(
            refused(
                &ClientOptions::new()
                    .with_proxy_url("http://proxy.example:3128")
                    .with_proxy_ca_certificate("-----BEGIN CERTIFICATE-----")
            ),
            "Generic rhizoid-object-store error: the option `proxy_ca_certificate` is set, but \
             rhizoid's TLS trusts the operating system's roots only; add the proxy's \
             certificate authority to the system's, and unset the option"
        );
    }

    #[test]
    fn http2_only_is_refused() {
        assert_eq!(
            refused(&ClientOptions::new().with_http2_only()),
            "Generic rhizoid-object-store error: the option `http2_only` is set, but rhizoid's \
             TLS does not offer HTTP/2 in its handshake (ALPN), which servers need to speak it \
             over TLS; unset it (its environment variable, such as HTTP2_ONLY)"
        );
    }

    #[test]
    fn options_that_do_not_parse_are_refused() {
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::Timeout, "soon")),
            "Generic rhizoid-object-store error: the option `timeout` is \"soon\", which is not \
             a duration (such as `30s`)"
        );
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::AllowHttp, "maybe")),
            "Generic rhizoid-object-store error: the option `allow_http` is \"maybe\", which is \
             not true or false"
        );
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::PoolMaxIdlePerHost, "-1")),
            "Generic rhizoid-object-store error: the option `pool_max_idle_per_host` is \"-1\", \
             which is not a number of connections"
        );
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::Http2MaxFrameSize, "big")),
            "Generic rhizoid-object-store error: the option `http2_max_frame_size` is \"big\", \
             which is not a frame size in bytes"
        );
        assert_eq!(
            refused(&ClientOptions::new().with_proxy_url("not a url")),
            "Generic rhizoid-object-store error: the option `proxy_url` cannot be used: builder \
             error"
        );
    }

    /// Every option that can be applied is, without error.
    #[test]
    fn every_option_applies() {
        let options = ClientOptions::new()
            .with_user_agent(reqwest::header::HeaderValue::from_static("test/1"))
            .with_proxy_url("http://proxy.example:3128")
            .with_proxy_excludes("localhost,.internal")
            .with_allow_http(true)
            .with_timeout(Duration::from_secs(9))
            .with_connect_timeout(Duration::from_secs(2))
            .with_config(Key::ReadTimeout, "3s")
            .with_pool_idle_timeout(Duration::from_secs(4))
            .with_pool_max_idle_per_host(2)
            .with_http2_keep_alive_interval(Duration::from_secs(5))
            .with_http2_keep_alive_timeout(Duration::from_secs(6))
            .with_http2_keep_alive_while_idle()
            .with_config(Key::Http2MaxFrameSize, "65536")
            .with_config(Key::RandomizeAddresses, "false")
            .with_default_content_type("application/octet-stream");
        Connector.connect(&options).expect("client");
    }

    #[test]
    fn shuffle_permutes() {
        let mut items: Vec<u32> = (0..8).collect();
        let mut n = 0_u64;
        shuffle(&mut items, || {
            n += 7;
            n
        });
        let mut sorted = items.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..8).collect::<Vec<_>>());
        assert_ne!(items, sorted);
        let mut one = [1];
        shuffle(&mut one, random);
        assert_eq!(one, [1]);
    }

    /// Where rhizoid has no TLS, `https://` is refused, naming the host
    /// but not the query (which may hold a signature), and not retried;
    /// `http://` goes through.
    #[test]
    fn https_is_refused_without_tls() {
        use futures_util::FutureExt as _;
        let request = |uri: &str| {
            let mut request = HttpRequest::new(object_store::client::HttpRequestBody::empty());
            *request.uri_mut() = uri.parse().expect("uri");
            request
        };
        let service = Service {
            client: rhizoid_io::io::AsyncHttpSource::client_builder()
                .expect("builder")
                .build()
                .expect("client"),
            tls: false,
        };
        let e = service
            .call(request(
                "https://account.blob.core.windows.net/c/run.root?sig=secret",
            ))
            .now_or_never()
            .expect("refused at once")
            .map(|_| ())
            .expect_err("refused");
        assert_eq!(e.kind(), HttpErrorKind::Unknown, "not retried");
        assert_eq!(
            std::error::Error::source(&e)
                .map(ToString::to_string)
                .expect("source"),
            "https://account.blob.core.windows.net: rhizoid's HTTP client has no TLS on this \
             computer: its TLS is graviola's, which runs on x86_64 and aarch64 processors only, \
             and this one is neither; use an http:// endpoint (with allow_http), or build the \
             store with object_store's own TLS feature and give it to ObjectStoreSource::new"
        );
        let e =
            no_tls(&request("https://user:secret@store.example:8443/run.root")).expect("refused");
        let message = std::error::Error::source(&e)
            .map(ToString::to_string)
            .expect("source");
        assert!(
            message.starts_with("https://store.example:8443: rhizoid's HTTP client has no TLS"),
            "{message}"
        );
        assert!(no_tls(&request("http://127.0.0.1:1/run.root")).is_none());
    }

    /// A server that cannot be reached is a `Connect` error, which
    /// `object_store` retries, as with its own client.
    #[test]
    fn errors_are_classed_as_object_store_classes_them() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a free port")
            .port();
        let client = rhizoid_io::io::AsyncHttpSource::client_builder()
            .expect("builder")
            .no_proxy()
            .build()
            .expect("client");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let e = rt
            .block_on(async { client.get(format!("http://127.0.0.1:{port}/")).send().await })
            .expect_err("nothing listens");
        assert_eq!(http_error(e).kind(), HttpErrorKind::Connect);
    }
}
