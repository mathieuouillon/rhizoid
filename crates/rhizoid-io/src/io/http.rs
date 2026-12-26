//! An HTTP(S) source: `Range` requests, checked and retried.
//!
//! - Several ranges go in one multi-range request (`Range: bytes=a-b,c-d`),
//!   answered as `multipart/byteranges`. When a server answers `200` (it
//!   ignores ranges in that form) the body is not read, and the source
//!   switches to single ranges, at most `max_parallel` at a time; so it
//!   does when the server refuses them (`501`, `416`, `400`), for the rest
//!   of the request and every later one.
//! - At most 8 MiB are asked for at a time: more is read in several
//!   requests, one after another, each retried alone.
//! - The timeout is for silence: a request fails when nothing of its answer
//!   comes for that long, not when the whole takes longer.
//! - Every response is checked against the request: status `206`, each
//!   `Content-Range`, the total length, the body length. A truncated or
//!   mislabelled body is never decoded.
//! - Transient failures (5xx but 501, 429, connection or body errors) are
//!   retried with exponential backoff, `Retry-After` honoured.
//! - The file must not change while it is read: requests carry the `ETag`
//!   (`If-Match`) or `Last-Modified` (`If-Unmodified-Since`) seen at open,
//!   and a `412` is an error. A server may ignore that, so those of every
//!   answer are compared with the ones seen at open.

use std::io::{self, Read as _};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, HeaderName, RANGE};
use rhizoid_source::requests::{Pieces, Version, together};
use rhizoid_source::{FileOffset, ReadAt};

use super::http_common::{
    Failure, HttpOptions, check_part, check_status, check_version, content_range, header, in_file,
    invalid, most_of_several, range_spec, refuses_head, refuses_multi_range, several, transport,
    validator, version_at_open, whole,
};

/// An HTTP client shared by many sources, with a cap on requests in flight.
/// Cheap to clone; clones share the client and the cap. There is no global
/// pool: create one and pass it to the sources that should share it.
///
/// A client without TLS (rhizoid's own off `x86_64` and `aarch64`, or one
/// of yours built without any of reqwest's TLS features) is found out by
/// its first `https://` request, which fails with an `Unsupported` error
/// that says so, whichever constructor made the pool.
#[derive(Clone, Debug)]
pub struct HttpPool {
    pub(super) client: Client,
    permits: Arc<Permits>,
}

/// The options of an [`HttpPool`] with a client of rhizoid's: how many
/// requests may be in flight at once, and the silence each one bears.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HttpPoolOptions {
    max_in_flight: usize,
    timeout: Duration,
}

impl Default for HttpPoolOptions {
    fn default() -> Self {
        Self {
            max_in_flight: 64,
            timeout: Duration::from_secs(30),
        }
    }
}

impl HttpPoolOptions {
    /// At most 64 requests in flight, and a timeout after 30 s of silence.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The cap on requests in flight (at least 1).
    #[must_use]
    pub fn max_in_flight(mut self, n: usize) -> Self {
        self.max_in_flight = n.max(1);
        self
    }

    /// How long a request may go without anything of its answer: until the
    /// answer starts (a file an [`HttpSink`](super::HttpSink) sends is to be
    /// sent by then), and between two pieces of it. An answer that keeps
    /// coming may take longer.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Debug)]
struct Permits {
    free: Mutex<usize>,
    freed: Condvar,
}

pub(super) struct Permit<'a>(&'a Permits);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.0.freed.notify_one();
    }
}

impl HttpPool {
    /// A pool over a client of rhizoid's, with `options`
    /// ([`HttpPoolOptions::new`] for the default ones).
    ///
    /// # Errors
    ///
    /// As [`client_builder`](Self::client_builder), and if the client
    /// cannot be built.
    pub fn new(options: HttpPoolOptions) -> io::Result<Self> {
        let client = Self::client_builder()?
            .timeout(options.timeout)
            .build()
            .map_err(io::Error::other)?;
        Ok(Self::with_client(client, options.max_in_flight))
    }

    /// A builder of the client the pool makes its own: rhizoid's user
    /// agent, a timeout after 30 s of silence, as
    /// [`HttpPoolOptions::timeout`] says, and its TLS (rustls with graviola,
    /// the operating system's verifier and roots). Add what every request must
    /// carry (an `Authorization` header, with `default_headers`), a proxy,
    /// other timeouts, and give the client to
    /// [`with_client`](Self::with_client).
    ///
    /// Its TLS is set: reqwest's own certificate settings
    /// (`tls_certs_merge`, `tls_certs_only`) do not apply to it. reqwest is
    /// built here without a provider of its own, so a client made with
    /// `Client::builder()` instead needs one given
    /// (`tls_backend_preconfigured`), or reqwest stops the program.
    ///
    /// On a processor graviola does not run on, the client reads
    /// `http://`, and refuses `https://` with an `Unsupported` error that
    /// says why.
    ///
    /// On an architecture other than `x86_64` and `aarch64`, where graviola
    /// does not build, reqwest is built without TLS and so is this client:
    /// it reads `http://`, and an `https://` request fails, not retried,
    /// saying to pass a client of yours (built with reqwest's `rustls`
    /// feature) to [`with_client`](Self::with_client).
    ///
    /// # Errors
    ///
    /// If the platform's verifier cannot be set up.
    pub fn client_builder() -> io::Result<reqwest::blocking::ClientBuilder> {
        let builder = Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("rhizoid/", env!("CARGO_PKG_VERSION")));
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let builder = builder.tls_backend_preconfigured(super::tls::http_config()?);
        Ok(builder)
    }

    /// A pool over a client of yours, with the given cap on requests in
    /// flight (at least 1): for what every request must carry (an
    /// `Authorization` header, set with the client's default headers), a
    /// proxy, or other timeouts. Start it from
    /// [`client_builder`](Self::client_builder); for other trusted
    /// certificates, give it a `rustls::ClientConfig` of yours, built with
    /// `rustls_graviola::default_provider()`, with
    /// `tls_backend_preconfigured`.
    pub fn with_client(client: Client, max_in_flight: usize) -> Self {
        Self {
            client,
            permits: Arc::new(Permits {
                free: Mutex::new(max_in_flight.max(1)),
                freed: Condvar::new(),
            }),
        }
    }

    pub(super) fn acquire(&self) -> Permit<'_> {
        let p = &*self.permits;
        let mut free = p.free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free == 0 {
            free = p.freed.wait(free).unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
        Permit(p)
    }
}

/// Runs `attempt` until it succeeds, fails for good, or the retries of
/// `options` run out.
pub(super) fn retrying<T>(
    options: &HttpOptions,
    url: &str,
    mut attempt: impl FnMut() -> Result<T, Failure>,
) -> io::Result<T> {
    let mut wait = options.backoff;
    for n in 0..=options.retries {
        match attempt() {
            Ok(v) => return Ok(v),
            Err(Failure::Fatal(e)) => return Err(e),
            Err(Failure::Retry(e, after)) => {
                if n == options.retries {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{e} (after {} retries) for {url}", options.retries),
                    ));
                }
                std::thread::sleep(after.unwrap_or(wait).max(wait));
                wait = wait.saturating_mul(2);
            }
        }
    }
    Err(io::Error::other("no attempt was made"))
}

/// The body of an answer, or `None` if it has more than `most` bytes. Read
/// this way, each piece has the client's timeout; with `Response::bytes`,
/// the whole has one.
fn body(resp: Response, most: u64) -> Result<Option<Bytes>, Failure> {
    let room = resp.content_length().unwrap_or(0).min(most);
    let mut body = Vec::with_capacity(usize::try_from(room).unwrap_or(0));
    // One more byte than `most` tells that there are too many.
    resp.take(most.saturating_add(1))
        .read_to_end(&mut body)
        .map_err(|e| Failure::Retry(io::Error::other(e.to_string()), None))?;
    let fits = u64::try_from(body.len()).is_ok_and(|n| n <= most);
    Ok(fits.then(|| body.into()))
}

/// A file served over HTTP(S), read with `Range` requests.
#[derive(Debug)]
pub struct HttpSource {
    url: String,
    pool: HttpPool,
    options: HttpOptions,
    len: u64,
    /// The precondition that pins the version read at open.
    validator: Option<(HeaderName, String)>,
    /// The version seen at open, which every answer is compared with.
    version: Version,
    multi_range: AtomicBool,
}

impl HttpSource {
    /// Opens `url`, sending its requests through `pool` with `options`
    /// (their retries and backoff). A pool is shared by the sources of a
    /// process; [`HttpPool::new`] makes one.
    ///
    /// Each read is one request: wrap the source in
    /// [`Coalesce`](super::Coalesce) and [`ReadCache`](super::ReadCache) (as [`File::open_url`](crate::File::open_url) does) to
    /// read a ROOT file the way remote files are best read.
    ///
    /// # Errors
    ///
    /// If the server cannot be reached, the file does not exist, or the
    /// server does not serve byte ranges; `Unsupported` for `https://` on a
    /// processor rhizoid's TLS does not run on.
    pub fn new(url: impl Into<String>, pool: HttpPool, options: HttpOptions) -> io::Result<Self> {
        let url = url.into();
        let mut source = Self {
            url,
            pool,
            options,
            len: 0,
            validator: None,
            version: Version::default(),
            multi_range: AtomicBool::new(options.multi_range),
        };
        source.probe()?;
        Ok(source)
    }

    /// The URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Runs `attempt` with retries.
    fn retrying<T>(&self, attempt: impl FnMut() -> Result<T, Failure>) -> io::Result<T> {
        retrying(&self.options, &self.url, attempt)
    }

    fn request(&self, method: reqwest::Method) -> RequestBuilder {
        let mut req = self.pool.client.request(method, &self.url);
        if let Some((name, value)) = &self.validator {
            req = req.header(name, value);
        }
        req
    }

    /// Learns the length and a validator: `HEAD`, or a one-byte `GET` when
    /// `HEAD` is refused.
    fn probe(&mut self) -> io::Result<()> {
        let head = self.retrying(|| {
            let _permit = self.pool.acquire();
            let resp = self
                .pool
                .client
                .head(&self.url)
                .send()
                .map_err(|e| transport(&e))?;
            if refuses_head(resp.status()) {
                return Ok(None);
            }
            check_status(resp.status(), resp.headers())?;
            Ok(Some(resp.headers().clone()))
        })?;
        let (len, headers) = if let Some(h) = head {
            {
                let len = header(&h, &CONTENT_LENGTH)
                    .and_then(|v| v.trim().parse().ok())
                    .ok_or_else(|| invalid("the server gave no Content-Length"))?;
                if header(&h, &ACCEPT_RANGES).is_some_and(|v| v.trim() == "none") {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "the server does not serve byte ranges",
                    ));
                }
                (len, h)
            }
        } else {
            {
                let h = self.retrying(|| {
                    let _permit = self.pool.acquire();
                    let resp = self
                        .pool
                        .client
                        .get(&self.url)
                        .header(RANGE, "bytes=0-0")
                        .send()
                        .map_err(|e| transport(&e))?;
                    check_status(resp.status(), resp.headers())?;
                    if resp.status() != StatusCode::PARTIAL_CONTENT {
                        return Err(Failure::Fatal(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "the server does not serve byte ranges",
                        )));
                    }
                    Ok(resp.headers().clone())
                })?;
                let total = content_range(&h)
                    .and_then(|(_, _, t)| t)
                    .ok_or_else(|| invalid("the server gave no total length"))?;
                (total, h)
            }
        };
        self.len = len;
        self.validator = validator(&headers);
        self.version = version_at_open(&headers);
        Ok(())
    }

    /// One range, as one `206` response.
    fn get_range(&self, r: &Range<u64>) -> io::Result<Bytes> {
        if r.start >= r.end {
            return Ok(Bytes::new());
        }
        self.retrying(|| {
            let _permit = self.pool.acquire();
            let resp = self
                .request(reqwest::Method::GET)
                .header(RANGE, format!("bytes={}-{}", r.start, r.end - 1))
                .send()
                .map_err(|e| transport(&e))?;
            check_status(resp.status(), resp.headers())?;
            if resp.status() != StatusCode::PARTIAL_CONTENT {
                // Not read: it would be the whole file.
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("the server ignored the byte range (HTTP {})", resp.status()),
                )));
            }
            let got = content_range(resp.headers());
            check_part(self.len, got, r)?;
            check_version(&self.version, resp.headers())?;
            whole(body(resp, r.end - r.start)?, r)
        })
    }

    /// Several ranges in one request. `Ok(None)` when the server does not
    /// answer multi-range requests with the ranges asked.
    fn get_multi(&self, ranges: &[Range<u64>]) -> io::Result<Option<Vec<Bytes>>> {
        let spec = range_spec(ranges);
        self.retrying(|| {
            let _permit = self.pool.acquire();
            let resp = self
                .request(reqwest::Method::GET)
                .header(RANGE, spec.as_str())
                .send()
                .map_err(|e| transport(&e))?;
            // A server that does not serve several ranges at once may say
            // so: a 501 (raw.githubusercontent.com), a 416 or a 400 (every
            // range is in the file: checked before sending). Single ranges,
            // as for a 200.
            if refuses_multi_range(resp.status()) {
                return Ok(None);
            }
            check_status(resp.status(), resp.headers())?;
            if resp.status() != StatusCode::PARTIAL_CONTENT {
                return Ok(None); // a 200: dropped unread
            }
            check_version(&self.version, resp.headers())?;
            let headers = resp.headers().clone();
            // Far more than was asked for: single ranges, as for a 200.
            let Some(body) = body(resp, most_of_several(ranges))? else {
                return Ok(None);
            };
            several(self.len, &headers, body, ranges)
        })
    }

    /// Single ranges, at most `max_parallel` at a time.
    fn get_parallel(&self, ranges: &[Range<u64>]) -> io::Result<Vec<Bytes>> {
        if let [r] = ranges {
            return Ok(vec![self.get_range(r)?]);
        }
        let next = AtomicUsize::new(0);
        let out: Mutex<Vec<Option<io::Result<Bytes>>>> =
            Mutex::new((0..ranges.len()).map(|_| None).collect());
        let workers = self.options.max_parallel.min(ranges.len());
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(r) = ranges.get(i) else { break };
                        let got = self.get_range(r);
                        let failed = got.is_err();
                        if let Some(slot) = out
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get_mut(i)
                        {
                            *slot = Some(got);
                        }
                        if failed {
                            // Stop handing out work; the error is reported.
                            next.store(ranges.len(), Ordering::Relaxed);
                            break;
                        }
                    }
                });
            }
        });
        let results = out.into_inner().unwrap_or_else(PoisonError::into_inner);
        if let Some(Some(Err(e))) = results.iter().find(|r| matches!(r, Some(Err(_)))) {
            return Err(io::Error::new(e.kind(), e.to_string()));
        }
        results
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err(io::Error::other("a range was not read"))))
            .collect()
    }
}

impl HttpSource {
    /// The bytes of `ranges`, at most `MAX_REQUEST` of them asked for at a
    /// time: in one request, or, of a server that takes one range in each,
    /// in several made together.
    fn read(&self, ranges: &[Range<u64>]) -> io::Result<Vec<Bytes>> {
        in_file(ranges, self.len)?;
        let pieces = Pieces::new(ranges);
        let mut got = Vec::with_capacity(pieces.as_slice().len());
        let mut left = pieces.as_slice();
        while !left.is_empty() {
            let multi = self.multi_range.load(Ordering::Relaxed);
            let (now, rest) = together(left, self.options.ranges_at_once(multi));
            if multi && now.len() > 1 {
                let Some(parts) = self.get_multi(now)? else {
                    // Refused: these too go as single ranges, and all later.
                    self.multi_range.store(false, Ordering::Relaxed);
                    continue;
                };
                got.extend(parts);
            } else {
                got.extend(self.get_parallel(now)?);
            }
            left = rest;
        }
        pieces.join(got)
    }
}

impl ReadAt for HttpSource {
    fn len(&self) -> io::Result<u64> {
        Ok(self.len)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let range = range.start.get()..range.end.get();
        let read = self.read(std::slice::from_ref(&range))?;
        Ok(read.into_iter().next().unwrap_or_default())
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        let ranges: Vec<Range<u64>> = ranges
            .iter()
            .map(|r| r.start.get()..r.end.get().max(r.start.get()))
            .collect();
        self.read(&ranges)
    }
}
