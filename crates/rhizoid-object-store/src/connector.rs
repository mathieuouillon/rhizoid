//! The HTTP client of the stores `from_url` makes: rhizoid-io's reqwest
//! client (graviola's TLS, the operating system's verifier and roots),
//! set up from the store's `ClientOptions` as `object_store`'s own client
//! is, and carrying its requests as `object_store`'s `reqwest` feature
//! does. That feature is not used: its client has reqwest's default TLS
//! provider, which this build does not have (aws-lc-rs, C), and it does
//! not build without one (on processors other than `x86_64` and
//! `aarch64`).
//!
//! Given to a builder by [`WithRhizoid`](crate::WithRhizoid) (which
//! `from_url` uses too). Every client option is read back
//! (`ClientOptions::get_config_value`, the default headers, the DNS
//! resolver) and applied, or refused by name. What cannot be read back
//! (root certificates added in code, a field of a newer `object_store`)
//! is found in the options' `Debug` text by comparing each field with its
//! default, and refused: nothing set is dropped. If that text is not in the
//! form known, every option set is refused.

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

/// The fields of `ClientOptions` that the connector reads back and
/// applies or refuses (or that are the store's own, not the client's).
/// Any other field must be at its default (see [`unreadable`]); a test
/// checks this list against the fields of `object_store`'s `ClientOptions`.
const READ: [&str; 23] = [
    "user_agent",
    "no_system_certificates", // refused when set
    "content_type_map",       // the store's
    "default_content_type",   // the store's
    "default_headers",        // `get_default_headers`
    "proxy_url",
    "proxy_ca_certificate", // refused with a proxy, ignored without (as object_store)
    "proxy_excludes",
    "allow_http",
    "allow_invalid_certificates", // refused when set
    "timeout",
    "connect_timeout",
    "read_timeout",
    "pool_idle_timeout",
    "pool_max_idle_per_host",
    "http2_keep_alive_interval", // HTTP/2 is not negotiated over rhizoid's TLS
    "http2_keep_alive_timeout",
    "http2_keep_alive_while_idle",
    "http2_max_frame_size",
    "http1_only", // false gives HTTP/1.1 too: rhizoid's TLS offers no ALPN
    "http2_only", // refused when set
    "randomize_addresses",
    "dns_resolver", // `dns_resolver`
];

/// The fields of the `Debug` text of a `ClientOptions`, as name and value
/// text; `None` if the text is not in that form.
fn debug_fields(debug: &str) -> Option<Vec<(&str, &str)>> {
    let body = debug.strip_prefix("ClientOptions { ")?.strip_suffix(" }")?;
    let mut fields = Vec::new();
    let (mut depth, mut start) = (0_usize, 0);
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in body.char_indices() {
        if quoted {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '{' | '(' | '[' => depth = depth.checked_add(1)?,
            '}' | ')' | ']' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                fields.push(body.get(start..i)?);
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth != 0 || quoted {
        return None;
    }
    fields.push(body.get(start..)?);
    fields
        .into_iter()
        .map(|f| f.trim().split_once(": "))
        .collect()
}

/// Refuses options the connector cannot read back, set in code: root
/// certificates, a field of a newer `object_store`, a user agent that is
/// not text.
fn unreadable(options: &ClientOptions) -> object_store::Result<()> {
    check(
        &format!("{options:?}"),
        &format!("{:?}", ClientOptions::default()),
        options.get_config_value(&Key::UserAgent).is_some(),
    )
}

/// [`unreadable`], on the `Debug` text of the options and of the default
/// ones, and whether the user agent, if set, reads back.
fn check(set: &str, default: &str, agent_reads: bool) -> object_store::Result<()> {
    // The DNS resolver, last, is read back by `dns_resolver`; its `Debug`
    // text is the user's, and could hold anything.
    let cut = |s: &str| {
        s.rfind(", dns_resolver: ")
            .and_then(|i| s.get(..i))
            .map_or_else(|| s.to_owned(), |head| format!("{head} }}"))
    };
    let (set, default) = (cut(set), cut(default));
    let (Some(set), Some(default)) = (debug_fields(&set), debug_fields(&default)) else {
        return Err(unsupported(
            "the store's client options cannot be checked: object_store prints them in a form \
             rhizoid-object-store does not know, so it refuses them rather than drop one it \
             cannot read; please report it to rhizoid"
                .to_owned(),
        ));
    };
    for (name, value) in &set {
        if READ.contains(name) || default.contains(&(*name, *value)) {
            continue;
        }
        if *name == "root_certificates" {
            return Err(unsupported(
                "root certificates were added to the store's client options \
                 (`ClientOptions::with_root_certificate`), which rhizoid's TLS cannot take: it \
                 trusts the operating system's roots only. Add the certificate to the system's \
                 roots, and remove it from the options (on Unix systems but macOS, iOS and \
                 Android, SSL_CERT_FILE or SSL_CERT_DIR, if set, replace the system's roots for \
                 all of rhizoid's TLS: name a bundle that holds the system's roots and yours)"
                    .to_owned(),
            ));
        }
        return Err(unsupported(format!(
            "the store's client option `{name}` is set, which rhizoid-object-store cannot read \
             (it is newer than this release knows); unset it, or report it to rhizoid"
        )));
    }
    let agent_set = set.iter().any(|(n, v)| *n == "user_agent" && *v != "None");
    if agent_set && !agent_reads {
        return Err(unsupported(
            "the client option `user_agent` (set in code, or by USER_AGENT) is not text of \
             visible ASCII characters, which rhizoid's client takes only; correct it"
                .to_owned(),
        ));
    }
    Ok(())
}

/// An error of an option the connector cannot apply.
fn unsupported(message: String) -> object_store::Error {
    object_store::Error::NotSupported {
        source: message.into(),
    }
}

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

/// A year of silence. Not `Duration::MAX`, which added to the present
/// overflows, a panic in tokio.
const NO_TIMEOUT: Duration = Duration::from_hours(365 * 24);

/// The reqwest client for `options`, made as `object_store`'s
/// `ClientOptions::client` makes its own, from rhizoid-io's builder.
fn client(options: &ClientOptions) -> object_store::Result<reqwest::Client> {
    unreadable(options)?;
    let mut builder = rhizoid_io::io::AsyncHttpSource::client_builder()
        .map_err(|e| error(format!("rhizoid's HTTP client cannot be made: {e}")))?;

    // TLS is rhizoid-io's, set up already: its options cannot be applied.
    for key in [Key::AllowInvalidCertificates, Key::NoSystemCertificates] {
        if flag(options, key)? {
            return Err(unsupported(format!(
                "the option `{}` is set, but rhizoid's TLS always checks certificates against \
                 the operating system's trusted roots; unset it (its environment variable, such \
                 as {}); to trust a certificate authority of your own, add it to the system's \
                 roots",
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
            return Err(unsupported(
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

    // The timeouts of the options only. rhizoid-io's builder has one of 30 s
    // of silence, which cannot be unset: made as good as none.
    if let Some(t) = duration(options, Key::Timeout)? {
        builder = builder.timeout(t);
    }
    builder = builder.read_timeout(duration(options, Key::ReadTimeout)?.unwrap_or(NO_TIMEOUT));
    if let Some(t) = duration(options, Key::ConnectTimeout)? {
        builder = builder.connect_timeout(t);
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
        return Err(unsupported(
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
    let kind = not_retried_if_tls_refused(&e, kind);
    // Without the URL, whose query may hold a signature; object_store adds
    // it to its own error where it is not one.
    HttpError::new(kind, e.without_url())
}

/// `kind`, but `Unknown` (not retried) if `e` is rhizoid-io's refusal of
/// TLS on this processor (see [`TLS_REFUSED`]): retrying cannot help.
fn not_retried_if_tls_refused(
    e: &(dyn std::error::Error + 'static),
    kind: HttpErrorKind,
) -> HttpErrorKind {
    if refuses_tls(e) {
        HttpErrorKind::Unknown
    } else {
        kind
    }
}

/// How rhizoid-io's error starts when TLS cannot run on this processor
/// (graviola needs instructions it lacks): every handshake fails with it.
const TLS_REFUSED: &str = "TLS cannot be used on this computer: rhizoid's TLS is graviola's";

/// Whether `e`, or what caused it, is rhizoid-io's refusal of TLS.
fn refuses_tls(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(e);
    while let Some(e) = cause {
        if e.to_string().contains(TLS_REFUSED) {
            return true;
        }
        cause = e.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field of `ClientOptions` is read, or is `root_certificates`
    /// (a field with `object_store`'s `reqwest` feature only, refused when
    /// set), and every name in [`READ`] is a field: a field
    /// added or removed by a new `object_store`, or a change of its
    /// `Debug` form, fails this test.
    #[test]
    fn every_client_option_is_read_or_refused() {
        let debug = format!("{:?}", ClientOptions::new());
        let names: Vec<&str> = debug_fields(&debug)
            .expect("ClientOptions' Debug form")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        let unknown: Vec<&&str> = names
            .iter()
            .filter(|n| !READ.contains(n) && **n != "root_certificates")
            .collect();
        assert!(
            unknown.is_empty(),
            "fields the connector does not read: {unknown:?}"
        );
        let stale: Vec<&&str> = READ.iter().filter(|n| !names.contains(n)).collect();
        assert!(stale.is_empty(), "fields that are no longer: {stale:?}");
    }

    #[test]
    fn debug_forms_not_known_are_refused() {
        assert_eq!(
            debug_fields("ClientOptions { a: 1, b: Some(\"x, }\\\"\") }"),
            Some(vec![("a", "1"), ("b", "Some(\"x, }\\\"\")")])
        );
        assert_eq!(debug_fields("ClientOptions { a: (1 }"), None);
        assert_eq!(debug_fields("ClientOptions { a: \"1 }"), None);
        assert_eq!(debug_fields("Options { a: 1 }"), None);
        assert_eq!(debug_fields("ClientOptions { a }"), None);
    }

    /// The `Debug` text of default options, with `field: value` put after
    /// `user_agent`.
    fn with_field(field: &str) -> String {
        format!("{:?}", ClientOptions::default()).replacen(
            "user_agent: None",
            &format!("user_agent: None, {field}"),
            1,
        )
    }

    fn checked(set: &str) -> String {
        check(set, &format!("{:?}", ClientOptions::default()), true)
            .expect_err("refused")
            .to_string()
    }

    /// Root certificates set in code (`ClientOptions::with_root_certificate`,
    /// with `object_store`'s `reqwest` feature, as they print) are refused,
    /// not dropped.
    #[test]
    fn root_certificates_are_refused() {
        assert_eq!(
            checked(&with_field(
                "root_certificates: [Certificate(Certificate { original: Der([48]) })]"
            )),
            "Operation not supported: root certificates were added to the store's client \
             options (`ClientOptions::with_root_certificate`), which rhizoid's TLS cannot take: \
             it trusts the operating system's roots only. Add the certificate to the system's \
             roots, and remove it from the options (on Unix systems but macOS, iOS and Android, \
             SSL_CERT_FILE or SSL_CERT_DIR, if set, replace the system's roots for all of \
             rhizoid's TLS: name a bundle that holds the system's roots and yours)"
        );
        // None, as by default: nothing to refuse.
        let none = with_field("root_certificates: []");
        assert!(check(&none, &with_field("root_certificates: []"), true).is_ok());
    }

    /// A field of a newer `object_store` that is set is refused; options
    /// printed in a form not known are all refused (fail closed).
    #[test]
    fn options_that_cannot_be_read_are_refused() {
        assert_eq!(
            checked(&with_field("tls_version: Some(\"1.3\")")),
            "Operation not supported: the store's client option `tls_version` is set, which \
             rhizoid-object-store cannot read (it is newer than this release knows); unset it, \
             or report it to rhizoid"
        );
        let unknown = "Operation not supported: the store's client options cannot be checked: \
             object_store prints them in a form rhizoid-object-store does not know, so it \
             refuses them rather than drop one it cannot read; please report it to rhizoid";
        assert_eq!(checked("Options { user_agent: None }"), unknown);
        assert_eq!(checked(&with_field("root_certificates: [(")), unknown);
        // A resolver's own text, whatever it is, is not parsed.
        let resolver = format!("{:?}", ClientOptions::default())
            .replace("dns_resolver: None", "dns_resolver: Some(Odd(\"(]\"))");
        assert!(resolver.contains("Odd"), "{resolver}");
        assert!(check(&resolver, &format!("{:?}", ClientOptions::default()), true).is_ok());
    }

    #[test]
    fn a_user_agent_that_is_no_text_is_refused() {
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::UserAgent, "a\u{7}b")),
            "Operation not supported: the client option `user_agent` (set in code, or by \
             USER_AGENT) is not text of visible ASCII characters, which rhizoid's client takes \
             only; correct it"
        );
    }

    /// The timeouts of the options are the client's: a server that never
    /// answers is given up after either.
    #[test]
    fn the_timeouts_of_the_options_are_applied() {
        // Connections are made by the system, and nothing answers them.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/", silent.local_addr().expect("address"));
        let short = Duration::from_millis(200);
        let options = ClientOptions::new().with_allow_http(true);
        for (name, options) in [
            ("timeout", options.clone().with_timeout(short)),
            (
                "read_timeout",
                options.with_timeout_disabled().with_read_timeout(short),
            ),
        ] {
            let client = client(&options).expect("client");
            let url = url.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            // In a thread, as without its timeout it would not end.
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                let _ = tx.send(rt.block_on(async { client.get(url).send().await }));
            });
            let answer = rx.recv_timeout(Duration::from_secs(20)).expect(name);
            let e = answer.expect_err("silence");
            assert!(e.is_timeout(), "{name}: {e}");
        }
    }

    /// Without a timeout in the options (`with_timeout_disabled`), the
    /// client has none either: rhizoid-io's 30 s is lifted, and requests
    /// run.
    #[test]
    fn a_disabled_timeout_is_applied() {
        let options = ClientOptions::new()
            .with_allow_http(true)
            .with_timeout_disabled();
        assert_eq!(options.get_config_value(&Key::Timeout), None);
        let client = client(&options).expect("client");
        // reqwest shows the timeouts that are set.
        let shown = format!("{client:?}");
        assert!(shown.contains(" read_timeout: 31536000s"), "{shown}");
        assert!(!shown.contains("TotalTimeout"), "{shown}");
        // So it shows a timeout of the whole answer, when there is one.
        let whole = super::client(&ClientOptions::new().with_timeout(NO_TIMEOUT));
        let shown = format!("{:?}", whole.expect("client"));
        assert!(shown.contains("TotalTimeout"), "{shown}");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("a free port")
            .port();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let e = rt
            .block_on(async { client.get(format!("http://127.0.0.1:{port}/")).send().await })
            .expect_err("nothing listens");
        assert!(e.is_connect(), "{e}");
    }

    /// rhizoid-io's refusal of TLS on a processor graviola cannot run on is
    /// found in a chain of errors; and [`TLS_REFUSED`] is how rhizoid-io's
    /// message starts.
    #[test]
    fn tls_refused_by_the_processor_is_found() {
        let tls = include_str!("../../rhizoid-io/src/io/tls.rs");
        assert!(
            tls.contains(&format!("\"{TLS_REFUSED}")),
            "rhizoid-io's message changed"
        );
        let inner = std::io::Error::other(format!("{TLS_REFUSED}, which needs …"));
        let outer = std::io::Error::other(inner);
        assert!(refuses_tls(&outer));
        assert!(!refuses_tls(&std::io::Error::other("connection refused")));
        assert_eq!(
            not_retried_if_tls_refused(&outer, HttpErrorKind::Connect),
            HttpErrorKind::Unknown
        );
        let refused = std::io::Error::other("connection refused");
        assert_eq!(
            not_retried_if_tls_refused(&refused, HttpErrorKind::Connect),
            HttpErrorKind::Connect
        );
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
            "Operation not supported: the option `allow_invalid_certificates` is \
             set, but rhizoid's TLS always checks certificates against the operating system's \
             trusted roots; unset it (its environment variable, such as \
             ALLOW_INVALID_CERTIFICATES); to trust a certificate authority of your own, add it to \
             the system's roots"
        );
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::NoSystemCertificates, "yes")),
            "Operation not supported: the option `disable_system_certificates` is \
             set, but rhizoid's TLS always checks certificates against the operating system's \
             trusted roots; unset it (its environment variable, such as \
             DISABLE_SYSTEM_CERTIFICATES); to trust a certificate authority of your own, add it to \
             the system's roots"
        );
        assert_eq!(
            refused(
                &ClientOptions::new()
                    .with_proxy_url("http://proxy.example:3128")
                    .with_proxy_ca_certificate("-----BEGIN CERTIFICATE-----")
            ),
            "Operation not supported: the option `proxy_ca_certificate` is set, but \
             rhizoid's TLS trusts the operating system's roots only; add the proxy's \
             certificate authority to the system's, and unset the option"
        );
    }

    #[test]
    fn http2_only_is_refused() {
        assert_eq!(
            refused(&ClientOptions::new().with_http2_only()),
            "Operation not supported: the option `http2_only` is set, but rhizoid's \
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

    /// Commas inside brackets or parentheses do not end a field.
    #[test]
    fn commas_in_brackets_do_not_split_fields() {
        assert_eq!(
            debug_fields("ClientOptions { a: (1, 2), b: [3, 4], c: 5 }"),
            Some(vec![("a", "(1, 2)"), ("b", "[3, 4]"), ("c", "5")])
        );
    }

    /// `randomize_addresses` is read, and refused when it is no flag.
    #[test]
    fn randomize_addresses_that_does_not_parse_is_refused() {
        assert_eq!(
            refused(&ClientOptions::new().with_config(Key::RandomizeAddresses, "maybe")),
            "Generic rhizoid-object-store error: the option `randomize_addresses` is \"maybe\", \
             which is not true or false"
        );
    }

    /// The source of the shuffle gives other numbers each time.
    #[test]
    fn random_numbers_differ() {
        let numbers: Vec<u64> = (0..4).map(|_| random()).collect();
        assert!(
            numbers.iter().any(|n| *n != numbers[0]),
            "the same number each time: {numbers:?}"
        );
    }

    /// Each item may stay where it is: the last of two is swapped with
    /// itself when the source picks its own index.
    #[test]
    fn shuffle_may_leave_an_item_in_place() {
        let mut two = [0, 1];
        shuffle(&mut two, || 1);
        assert_eq!(two, [0, 1]);
        let mut two = [0, 1];
        shuffle(&mut two, || 0);
        assert_eq!(two, [1, 0]);
    }

    /// The error of a request to a server that accepts one connection and
    /// answers it with `answer`.
    fn error_of_server(answer: fn(std::net::TcpStream)) -> HttpError {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("a free port").port();
        let server = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                answer(stream);
            }
        });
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
            .expect_err("no answer");
        server.join().expect("server");
        http_error(e)
    }

    /// A connection closed before the answer is a `Request` error, which
    /// `object_store` retries, as with its own client.
    #[test]
    fn a_connection_closed_before_the_answer_is_a_request_error() {
        let e = error_of_server(|mut stream| {
            use std::io::Read as _;
            // The whole request is read, so the close is an orderly one.
            let mut seen = Vec::new();
            let mut buf = [0_u8; 1024];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => seen.extend_from_slice(&buf[..n]),
                }
            }
        });
        assert_eq!(e.kind(), HttpErrorKind::Request, "{e}");
    }

    /// A connection reset (closed with the request unread) is an
    /// `Interrupted` error, which `object_store` retries.
    #[test]
    fn a_connection_reset_is_interrupted() {
        let e = error_of_server(|stream| {
            // Wait for the request, then close without reading it: the
            // system resets the connection.
            let _ = stream.peek(&mut [0_u8; 1]);
        });
        assert_eq!(e.kind(), HttpErrorKind::Interrupted, "{e}");
    }
}
