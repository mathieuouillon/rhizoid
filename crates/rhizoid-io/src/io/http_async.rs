//! [`AsyncHttpSource`]: the async twin of the blocking HTTP source, for
//! async code on native targets (reqwest on tokio) and in the browser
//! (`fetch`).

use std::future::Future;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{StreamExt as _, TryStreamExt as _};
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, HeaderName, RANGE};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use rhizoid_source::requests::{Pieces, Version, together};
#[cfg(not(target_arch = "wasm32"))]
use rhizoid_source::{AsyncReadAt, BoxFuture};
use rhizoid_source::{FileOffset, LocalAsyncReadAt, LocalBoxFuture};

use super::http_common::{
    Failure, HttpOptions, check_part, check_status, check_version, content_range, header, in_file,
    invalid, most_of_several, range_spec, refuses_head, refuses_multi_range, several, transport,
    validator, version_at_open, whole,
};

/// A file served over HTTP(S), read with `Range` requests from async code:
/// the requests, checks and retries of the blocking `HttpSource` —
/// multi-range requests with a fallback to single ranges, every response
/// checked, transient failures retried with backoff, the version pinned
/// with `If-Match` / `If-Unmodified-Since` and compared in every answer.
///
/// - On native targets it implements [`AsyncReadAt`] and runs on tokio,
///   as reqwest does.
/// - In the browser (`wasm32`) it uses `fetch` and implements
///   [`LocalAsyncReadAt`] (its futures are not `Send`): open it with
///   `File::open_local_async`. The server must allow the origin (CORS) and
///   expose `Content-Range`, `Content-Length` and `ETag` to it.
///
/// Concurrency is per read: single-range requests run at most
/// `max_parallel` at a time, for at most 8 MiB together. Share one [`Client`] between sources to share
/// connections.
#[derive(Debug)]
pub struct AsyncHttpSource {
    url: String,
    client: Client,
    options: HttpOptions,
    len: u64,
    validator: Option<(HeaderName, String)>,
    /// The version seen at open, which every answer is compared with.
    version: Version,
    multi_range: AtomicBool,
}

/// Waits, on any executor.
async fn sleep(d: Duration) {
    futures_timer::Delay::new(d).await;
}

/// The body of an answer, or `None` if it has more than `most` bytes.
async fn body(resp: Response, most: u64) -> Result<Option<Bytes>, Failure> {
    #[cfg(not(target_arch = "wasm32"))]
    let body = pieces(resp, most).await?;
    // The browser gives it whole.
    #[cfg(target_arch = "wasm32")]
    let body = resp.bytes().await.map_err(|e| transport(&e))?;
    let fits = u64::try_from(body.len()).is_ok_and(|n| n <= most);
    Ok(fits.then_some(body))
}

/// The body of an answer, up to the piece that passes `most` bytes.
#[cfg(not(target_arch = "wasm32"))]
async fn pieces(mut resp: Response, most: u64) -> Result<Bytes, Failure> {
    let room = resp.content_length().unwrap_or(0).min(most);
    let mut body = Vec::with_capacity(usize::try_from(room).unwrap_or(0));
    while u64::try_from(body.len()).is_ok_and(|n| n <= most) {
        let Some(piece) = resp.chunk().await.map_err(|e| transport(&e))? else {
            break;
        };
        body.extend_from_slice(&piece);
    }
    Ok(body.into())
}

impl AsyncHttpSource {
    /// Opens `url`, sending its requests through `client` with `options`
    /// (their retries and backoff). [`client_builder`](Self::client_builder)
    /// starts a client with rhizoid's settings.
    ///
    /// Each read is one request: wrap the source in [`Coalesce`](super::Coalesce) to read a
    /// ROOT file the way remote files are best read.
    ///
    /// # Errors
    ///
    /// If the server cannot be reached, the file does not exist, or the
    /// server does not serve byte ranges; `Unsupported`, not retried, for
    /// `https://` with a client that has no TLS (built without any of
    /// reqwest's TLS features, as [`client_builder`](Self::client_builder)'s
    /// is on processors other than `x86_64` and `aarch64`).
    pub async fn new(
        url: impl Into<String>,
        client: Client,
        options: HttpOptions,
    ) -> io::Result<Self> {
        let mut source = Self {
            url: url.into(),
            client,
            options,
            len: 0,
            validator: None,
            version: Version::default(),
            multi_range: AtomicBool::new(options.multi_range),
        };
        source.probe().await?;
        Ok(source)
    }

    /// A builder of the client the sources make their own: rhizoid's user
    /// agent and, on native targets, a timeout after 30 s of silence
    /// (reqwest's `read_timeout`; its `timeout`, for a whole answer, is not
    /// set) and rhizoid's TLS (rustls with graviola, the operating system's
    /// verifier and roots), as `HttpPool::client_builder` says. Add what every
    /// request must carry (`default_headers`), build it, and give it to [`new`](Self::new).
    ///
    /// # Errors
    ///
    /// As `HttpPool::client_builder`; none in the browser.
    pub fn client_builder() -> io::Result<reqwest::ClientBuilder> {
        let builder = Client::builder().user_agent(concat!("rhizoid/", env!("CARGO_PKG_VERSION")));
        #[cfg(not(target_arch = "wasm32"))]
        let builder = builder.read_timeout(Duration::from_secs(30));
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let builder = builder.tls_backend_preconfigured(super::tls::http_config()?);
        Ok(builder)
    }

    /// The URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Runs `attempt` with retries.
    async fn retrying<T, F: Future<Output = Result<T, Failure>>>(
        &self,
        mut attempt: impl FnMut() -> F,
    ) -> io::Result<T> {
        let mut wait = self.options.backoff;
        for n in 0..=self.options.retries {
            match attempt().await {
                Ok(v) => return Ok(v),
                Err(Failure::Fatal(e)) => return Err(e),
                Err(Failure::Retry(e, after)) => {
                    if n == self.options.retries {
                        return Err(io::Error::new(
                            e.kind(),
                            format!(
                                "{} (after {} retries) for {}",
                                e, self.options.retries, self.url
                            ),
                        ));
                    }
                    sleep(after.unwrap_or(wait).max(wait)).await;
                    wait = wait.saturating_mul(2);
                }
            }
        }
        Err(io::Error::other("no attempt was made"))
    }

    fn request(&self, method: Method) -> RequestBuilder {
        let mut req = self.client.request(method, &self.url);
        if let Some((name, value)) = &self.validator {
            req = req.header(name, value);
        }
        req
    }

    /// Learns the length and a validator: `HEAD`, or a one-byte `GET` when
    /// `HEAD` is refused.
    async fn probe(&mut self) -> io::Result<()> {
        let head = self
            .retrying(|| async {
                let resp = self
                    .client
                    .head(&self.url)
                    .send()
                    .await
                    .map_err(|e| transport(&e))?;
                if refuses_head(resp.status()) {
                    return Ok(None);
                }
                check_status(resp.status(), resp.headers())?;
                Ok(Some(resp.headers().clone()))
            })
            .await?;
        let (len, headers) = if let Some(h) = head {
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
        } else {
            let h = self
                .retrying(|| async {
                    let resp = self
                        .client
                        .get(&self.url)
                        .header(RANGE, "bytes=0-0")
                        .send()
                        .await
                        .map_err(|e| transport(&e))?;
                    check_status(resp.status(), resp.headers())?;
                    if resp.status() != StatusCode::PARTIAL_CONTENT {
                        return Err(Failure::Fatal(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "the server does not serve byte ranges",
                        )));
                    }
                    Ok(resp.headers().clone())
                })
                .await?;
            let total = content_range(&h)
                .and_then(|(_, _, t)| t)
                .ok_or_else(|| invalid("the server gave no total length"))?;
            (total, h)
        };
        self.len = len;
        self.validator = validator(&headers);
        self.version = version_at_open(&headers);
        Ok(())
    }

    /// One range, as one `206` response.
    async fn get_range(&self, r: Range<u64>) -> io::Result<Bytes> {
        if r.start >= r.end {
            return Ok(Bytes::new());
        }
        self.retrying(|| async {
            let resp = self
                .request(Method::GET)
                .header(RANGE, format!("bytes={}-{}", r.start, r.end - 1))
                .send()
                .await
                .map_err(|e| transport(&e))?;
            check_status(resp.status(), resp.headers())?;
            if resp.status() != StatusCode::PARTIAL_CONTENT {
                // Not read: it would be the whole file.
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("the server ignored the byte range (HTTP {})", resp.status()),
                )));
            }
            check_part(self.len, content_range(resp.headers()), &r)?;
            check_version(&self.version, resp.headers())?;
            whole(body(resp, r.end - r.start).await?, &r)
        })
        .await
    }

    /// Several ranges in one request. `Ok(None)` when the server does not
    /// answer multi-range requests with the ranges asked.
    async fn get_multi(&self, ranges: &[Range<u64>]) -> io::Result<Option<Vec<Bytes>>> {
        let spec = range_spec(ranges);
        self.retrying(|| async {
            let resp = self
                .request(Method::GET)
                .header(RANGE, spec.as_str())
                .send()
                .await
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
            let Some(body) = body(resp, most_of_several(ranges)).await? else {
                return Ok(None);
            };
            several(self.len, &headers, body, ranges)
        })
        .await
    }

    /// The bytes of `ranges`, at most `MAX_REQUEST` of them asked for at a
    /// time, as the blocking source does.
    async fn read(&self, ranges: &[Range<u64>]) -> io::Result<Vec<Bytes>> {
        in_file(ranges, self.len)?;
        let pieces = Pieces::new(ranges);
        let mut got = Vec::with_capacity(pieces.as_slice().len());
        let mut left = pieces.as_slice();
        while !left.is_empty() {
            let multi = self.multi_range.load(Ordering::Relaxed);
            let (now, rest) = together(left, self.options.ranges_at_once(multi));
            if multi && now.len() > 1 {
                let Some(parts) = self.get_multi(now).await? else {
                    // Refused: these too go as single ranges, and all later.
                    self.multi_range.store(false, Ordering::Relaxed);
                    continue;
                };
                got.extend(parts);
            } else {
                let requests: Vec<_> = now.iter().cloned().map(|r| self.get_range(r)).collect();
                let singles: Vec<Bytes> = futures_util::stream::iter(requests)
                    .buffered(self.options.max_parallel)
                    .try_collect()
                    .await?;
                got.extend(singles);
            }
            left = rest;
        }
        pieces.join(got)
    }

    async fn read_ranges_impl(&self, ranges: Vec<Range<FileOffset>>) -> io::Result<Vec<Bytes>> {
        let ranges: Vec<Range<u64>> = ranges
            .iter()
            .map(|r| r.start.get()..r.end.get().max(r.start.get()))
            .collect();
        self.read(&ranges).await
    }

    async fn read_at_impl(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let range = range.start.get()..range.end.get();
        let read = self.read(std::slice::from_ref(&range)).await?;
        Ok(read.into_iter().next().unwrap_or_default())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl AsyncReadAt for AsyncHttpSource {
    fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
        Box::pin(core::future::ready(Ok(self.len)))
    }

    fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
        Box::pin(self.read_at_impl(range))
    }

    fn read_ranges(&self, ranges: Vec<Range<FileOffset>>) -> BoxFuture<'_, io::Result<Vec<Bytes>>> {
        Box::pin(self.read_ranges_impl(ranges))
    }
}

impl LocalAsyncReadAt for AsyncHttpSource {
    fn len(&self) -> LocalBoxFuture<'_, io::Result<u64>> {
        Box::pin(core::future::ready(Ok(self.len)))
    }

    fn read_at(&self, range: Range<FileOffset>) -> LocalBoxFuture<'_, io::Result<Bytes>> {
        Box::pin(self.read_at_impl(range))
    }

    fn read_ranges(
        &self,
        ranges: Vec<Range<FileOffset>>,
    ) -> LocalBoxFuture<'_, io::Result<Vec<Bytes>>> {
        Box::pin(self.read_ranges_impl(ranges))
    }
}
