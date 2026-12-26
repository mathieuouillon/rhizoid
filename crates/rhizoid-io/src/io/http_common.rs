//! What the HTTP sources share: options, response checks, multipart
//! parsing. The transports are in `http` (blocking) and `http_async`.

use std::io;
use std::ops::Range;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use reqwest::StatusCode;
use reqwest::header::{
    CONTENT_RANGE, CONTENT_TYPE, DATE, ETAG, HeaderMap, HeaderName, IF_MATCH, IF_UNMODIFIED_SINCE,
    LAST_MODIFIED, RETRY_AFTER,
};
use rhizoid_source::requests::{MAX_REQUEST, Version};

use crate::core::time::system_time;

/// How an HTTP source retries and splits its requests.
///
/// A read of more than 8 MiB is made of several requests, one after another,
/// whatever the options, so that what is retried is little. A request fails
/// when nothing comes for a time (`HttpPoolOptions::timeout`, 30 s), however
/// long the whole answer takes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HttpOptions {
    pub(super) retries: u32,
    pub(super) backoff: Duration,
    pub(super) max_parallel: usize,
    pub(super) multi_range: bool,
    pub(super) max_ranges_per_request: usize,
}

impl Default for HttpOptions {
    /// 3 retries from 100 ms, 10 requests in parallel, multi-range requests
    /// of up to 64 ranges.
    fn default() -> Self {
        Self {
            retries: 3,
            backoff: Duration::from_millis(100),
            max_parallel: 10,
            multi_range: true,
            max_ranges_per_request: 64,
        }
    }
}

impl HttpOptions {
    /// The default options: 3 retries from 100 ms, 10 requests in
    /// parallel, multi-range requests of up to 64 ranges.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Retries after a transient failure. The default is 3.
    #[must_use]
    pub fn retries(mut self, n: u32) -> Self {
        self.retries = n;
        self
    }

    /// The first wait before a retry, doubled each time. The default is
    /// 100 ms.
    #[must_use]
    pub fn backoff(mut self, first: Duration) -> Self {
        self.backoff = first;
        self
    }

    /// Single-range requests run in parallel, at most this many (at least
    /// 1), for at most 8 MiB together. The default is 10.
    #[must_use]
    pub fn max_parallel(mut self, n: usize) -> Self {
        self.max_parallel = n.max(1);
        self
    }

    /// Whether to try multi-range requests. The default is `true`.
    #[must_use]
    pub fn multi_range(mut self, yes: bool) -> Self {
        self.multi_range = yes;
        self
    }

    /// The most ranges to ask for at a time: in one request (`multi`), or
    /// one in each.
    pub(super) fn ranges_at_once(self, multi: bool) -> usize {
        if multi {
            self.max_ranges_per_request
        } else {
            usize::MAX
        }
    }
}

/// Why an attempt failed.
pub(super) enum Failure {
    /// Worth retrying, after at least this long.
    Retry(io::Error, Option<Duration>),
    Fatal(io::Error),
}

/// Refuses ranges past the end of a file of `len` bytes.
pub(super) fn in_file(ranges: &[Range<u64>], len: u64) -> io::Result<()> {
    match ranges.iter().find(|r| r.end > len) {
        Some(r) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{r:?} is beyond the {len} bytes of the file"),
        )),
        None => Ok(()),
    }
}

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// `bytes a-b/total` → `(a, b + 1, total)`.
pub(super) fn content_range(headers: &HeaderMap) -> Option<(u64, u64, Option<u64>)> {
    let v = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    parse_content_range(v)
}

fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let (a, b) = span.split_once('-')?;
    let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    let total = total.trim().parse().ok();
    // The last byte there can be has no number after it.
    let end = b.checked_add(1)?;
    (a <= b).then_some((a, end, total))
}

pub(super) fn header(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_owned)
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let secs: u64 = header(headers, &RETRY_AFTER)?.trim().parse().ok()?;
    Some(Duration::from_secs(secs.min(30)))
}

/// Whether a status answering a multi-range request says the server does
/// not serve several ranges at once: `501`, `416` or `400`. Only these: a
/// `404`, `412` or `429` means the same as for one range, and other server
/// errors are retried.
pub(super) fn refuses_multi_range(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::NOT_IMPLEMENTED | StatusCode::RANGE_NOT_SATISFIABLE | StatusCode::BAD_REQUEST
    )
}

/// Whether a status answering a `HEAD` may be about `HEAD` alone, so that a
/// `GET` is to be tried: `501`, and any 4xx (a link signed for `GET` gives
/// `403`) but `404` and `410`, which say the file is not there, and `429`,
/// which is retried. If it is not, the `GET` gets the same answer.
pub(super) fn refuses_head(status: StatusCode) -> bool {
    status == StatusCode::NOT_IMPLEMENTED
        || status.is_client_error()
            && !matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::TOO_MANY_REQUESTS
            )
}

/// Classifies a response status: success passes, the rest fail.
pub(super) fn check_status(status: StatusCode, headers: &HeaderMap) -> Result<(), Failure> {
    if status == StatusCode::PRECONDITION_FAILED {
        return Err(Failure::Fatal(invalid(
            "the file changed on the server while it was read",
        )));
    }
    // What the server does not implement, it will not on a second try.
    if status == StatusCode::NOT_IMPLEMENTED {
        return Err(Failure::Fatal(io::Error::new(
            io::ErrorKind::Unsupported,
            "HTTP 501 Not Implemented",
        )));
    }
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(Failure::Retry(
            io::Error::other(format!("HTTP {status}")),
            retry_after(headers),
        ));
    }
    if status == StatusCode::NOT_FOUND {
        return Err(Failure::Fatal(io::Error::new(
            io::ErrorKind::NotFound,
            "HTTP 404 Not Found",
        )));
    }
    if !status.is_success() {
        return Err(Failure::Fatal(io::Error::other(format!("HTTP {status}"))));
    }
    Ok(())
}

/// What hyper's connector says when it has no TLS and is given
/// `https://`.
#[cfg(not(target_arch = "wasm32"))]
const NO_TLS: &str = "invalid URL, scheme is not http";

/// Whether `e`, or what caused it, is the refusal of `https://` by a
/// connector without TLS.
#[cfg(not(target_arch = "wasm32"))]
fn refused_for_no_tls(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(e);
    while let Some(c) = cause {
        if c.to_string() == NO_TLS {
            return true;
        }
        cause = c.source();
    }
    false
}

/// The error of an `https://` request made with a client that has no TLS:
/// what, why, and what to do.
#[cfg(not(target_arch = "wasm32"))]
fn client_without_tls(url: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "{url}: the HTTP client has no TLS: it was built without any of reqwest's TLS \
             features, as rhizoid's own client is on processors other than x86_64 and \
             aarch64; pass a reqwest client built with reqwest's rustls feature to \
             HttpPool::with_client (AsyncHttpSource::new for async), or read the file over \
             http://"
        ),
    )
}

pub(super) fn transport(e: &reqwest::Error) -> Failure {
    // `https://` on a processor without rhizoid's TLS: said plainly, from
    // deep in the error, and not retried.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(e);
        while let Some(c) = cause {
            if super::tls::is_unsupported(&c.to_string()) {
                return Failure::Fatal(super::tls::unsupported());
            }
            cause = c.source();
        }
        // A client without TLS (reqwest built with no TLS feature, as
        // rhizoid's own is off x86_64 and aarch64, given to
        // `AsyncHttpSource::new` or `HttpPool::with_client`): its
        // connector refuses `https://`, which reqwest calls a connection
        // error. Said plainly, and not retried.
        if let Some(url) = e.url().filter(|u| u.scheme() == "https")
            && refused_for_no_tls(e)
        {
            return Failure::Fatal(client_without_tls(url.as_str()));
        }
    }
    let err = io::Error::other(e.to_string());
    // reqwest has no connection errors of its own in the browser.
    #[cfg(not(target_arch = "wasm32"))]
    let connect = e.is_connect();
    #[cfg(target_arch = "wasm32")]
    let connect = false;
    if connect || e.is_timeout() || e.is_request() || e.is_body() || e.is_decode() {
        Failure::Retry(err, None)
    } else {
        Failure::Fatal(err)
    }
}

/// The multipart boundary of a `multipart/byteranges` response.
fn boundary(headers: &HeaderMap) -> Option<String> {
    let ct = header(headers, &CONTENT_TYPE)?;
    if !ct.to_ascii_lowercase().contains("multipart/byteranges") {
        return None;
    }
    let b = ct
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))?;
    Some(b.trim_matches('"').to_owned())
}

/// The precondition that pins the version read: a strong `ETag`
/// (`If-Match`), else `Last-Modified` (`If-Unmodified-Since`).
pub(super) fn validator(headers: &HeaderMap) -> Option<(HeaderName, String)> {
    match (header(headers, &ETAG), header(headers, &LAST_MODIFIED)) {
        (Some(etag), _) if !etag.starts_with("W/") => Some((IF_MATCH, etag)),
        (_, Some(date)) => Some((IF_UNMODIFIED_SINCE, date)),
        _ => None,
    }
}

/// The most bytes to take of the answer to a request for `ranges`: theirs,
/// the headers of their parts, and room for what a server sends between
/// them when it answers with one part that spans them all.
pub(super) fn most_of_several(ranges: &[Range<u64>]) -> u64 {
    const HEADERS: u64 = 1024;
    ranges.iter().fold(MAX_REQUEST, |sum, r| {
        sum.saturating_add(r.end.saturating_sub(r.start))
            .saturating_add(HEADERS)
    })
}

/// The body of the answer for the range `r`, checked for its length;
/// `None` is one that was longer.
pub(super) fn whole(body: Option<Bytes>, r: &Range<u64>) -> Result<Bytes, Failure> {
    let wanted = r.end - r.start;
    let got = match body {
        Some(body) if u64::try_from(body.len()).ok() == Some(wanted) => return Ok(body),
        Some(body) => body.len().to_string(),
        None => format!("more than {wanted}"),
    };
    Err(Failure::Retry(
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{got} bytes received for {r:?}"),
        ),
        None,
    ))
}

/// The version of the file that an answer says it is of.
pub(super) fn version(headers: &HeaderMap) -> Version {
    Version {
        e_tag: header(headers, &ETAG),
        date: header(headers, &LAST_MODIFIED),
    }
}

/// The version of the file that the answer read at open says it is of. The
/// age of its date is by the server's clock, or by this machine's if the
/// answer has no `Date` (RFC 9110, 6.6.1), which a browser may hide.
pub(super) fn version_at_open(headers: &HeaderMap) -> Version {
    let date = |name| http_date(&header(headers, name)?);
    let now = date(&DATE).or_else(|| system_time()?.duration_since(UNIX_EPOCH).ok());
    let age = now
        .zip(date(&LAST_MODIFIED))
        .and_then(|(now, changed)| now.checked_sub(changed));
    version(headers).at_open(age)
}

/// The time since 1970 of a date as HTTP servers write it, such as `Sun, 06
/// Nov 1994 08:49:37 GMT`; `None` for one in another form, or before 1970.
fn http_date(v: &str) -> Option<Duration> {
    const MONTHS: [&str; 12] = [
        "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec", "Jan", "Feb",
    ];
    let mut words = v.trim().split([' ', ':']).skip(1);
    // In 32 bits, so that nothing below is too large for 64.
    let number = |word: Option<&str>| word?.parse::<u32>().ok().map(u64::from);
    let day = number(words.next())?;
    // Years start in March, so that a leap day is the last.
    let month = words.next()?;
    let month = (0_u64..).zip(MONTHS).find(|(_, m)| *m == month)?.0;
    let year = number(words.next())?.checked_sub(u64::from(month >= 10))?;
    let days = (365 * year + year / 4 + year / 400 + (153 * month + 2) / 5 + day)
        .checked_sub(year / 100 + 719_469)?;
    let (hour, minute) = (number(words.next())?, number(words.next())?);
    let second = number(words.next())?;
    Some(Duration::from_secs(
        days * 86_400 + hour * 3600 + minute * 60 + second,
    ))
}

/// Refuses an answer of another version than the one `opened`: a server may
/// ignore the precondition. Asked again, as mirrors that answer in turn may
/// give the first one's next.
pub(super) fn check_version(opened: &Version, headers: &HeaderMap) -> Result<(), Failure> {
    match opened.differs(&version(headers)) {
        Some(how) => Err(Failure::Retry(
            invalid(format!(
                "the file changed on the server while it was read: {how}"
            )),
            None,
        )),
        None => Ok(()),
    }
}

/// Refuses a part of a file that is not of `len` bytes, the length seen at
/// open.
fn check_total(len: u64, (a, b, total): (u64, u64, Option<u64>)) -> Result<(), Failure> {
    match total {
        Some(t) if t != len => Err(Failure::Fatal(invalid(format!(
            "the file is now {t} bytes, it was {len} (Content-Range {a}-{b})"
        )))),
        _ => Ok(()),
    }
}

/// Checks a part's `Content-Range` against the range asked, and the total
/// against the length seen at open.
pub(super) fn check_part(
    len: u64,
    got: Option<(u64, u64, Option<u64>)>,
    want: &Range<u64>,
) -> Result<(), Failure> {
    if let Some(got) = got {
        check_total(len, got)?;
    }
    match got {
        Some((a, b, _)) if a == want.start && b == want.end => Ok(()),
        other => Err(Failure::Fatal(invalid(format!(
            "Content-Range {other:?} does not match the requested {want:?}"
        )))),
    }
}

/// The bytes of each of `ranges` from a `206` answer to a request for them
/// all, of a file of `len` bytes: one part for each, or one that spans them.
/// `None` if the answer does not hold them.
pub(super) fn several(
    len: u64,
    headers: &HeaderMap,
    body: Bytes,
    ranges: &[Range<u64>],
) -> Result<Option<Vec<Bytes>>, Failure> {
    let parts = if let Some(b) = boundary(headers) {
        parse_multipart(&body, &b).map_err(|e| Failure::Retry(e, None))?
    } else {
        let Some((a, e, total)) = content_range(headers) else {
            return Ok(None);
        };
        if u64::try_from(body.len()).ok() != Some(e - a) {
            return Err(Failure::Retry(
                io::Error::new(io::ErrorKind::UnexpectedEof, "short body"),
                None,
            ));
        }
        vec![(a, e, body, total)]
    };
    for (a, e, _, total) in &parts {
        check_total(len, (*a, *e, *total))?;
    }
    assemble(&parts, ranges)
}

/// A part of an answer: its start and end in the file, its bytes, and the
/// length of the file, if given.
type Part = (u64, u64, Bytes, Option<u64>);

/// Picks out the ranges asked from the parts received; `None` if one is
/// missing.
fn assemble(parts: &[Part], ranges: &[Range<u64>]) -> Result<Option<Vec<Bytes>>, Failure> {
    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        let Some((a, _, bytes, _)) = parts.iter().find(|(a, e, ..)| *a <= r.start && r.end <= *e)
        else {
            return Ok(None);
        };
        let (lo, hi) = (
            usize::try_from(r.start - a).map_err(|e| Failure::Fatal(io::Error::other(e)))?,
            usize::try_from(r.end - a).map_err(|e| Failure::Fatal(io::Error::other(e)))?,
        );
        out.push(bytes.slice(lo..hi));
    }
    Ok(Some(out))
}

/// The `Range` header value of several ranges.
pub(super) fn range_spec(ranges: &[Range<u64>]) -> String {
    let spec: Vec<String> = ranges
        .iter()
        .map(|r| format!("{}-{}", r.start, r.end - 1))
        .collect();
    format!("bytes={}", spec.join(","))
}

/// The parts of a `multipart/byteranges` body.
fn parse_multipart(body: &Bytes, boundary: &str) -> io::Result<Vec<Part>> {
    let delim = format!("--{boundary}");
    let find = |from: usize, needle: &[u8]| -> Option<usize> {
        body.get(from..)?
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|p| p + from)
    };
    let mut parts = Vec::new();
    let mut pos = find(0, delim.as_bytes()).ok_or_else(|| invalid("no multipart boundary"))?;
    loop {
        pos += delim.len();
        if body.get(pos..pos + 2) == Some(b"--") {
            break;
        }
        let headers_end =
            find(pos, b"\r\n\r\n").ok_or_else(|| invalid("truncated multipart headers"))?;
        let headers = String::from_utf8_lossy(body.get(pos..headers_end).unwrap_or_default());
        let range = headers
            .lines()
            .find_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-range")
                    .then(|| parse_content_range(value))?
            })
            .ok_or_else(|| invalid("a multipart part has no valid Content-Range"))?;
        let start = headers_end + 4;
        let len = usize::try_from(range.1 - range.0).map_err(io::Error::other)?;
        let end = start
            .checked_add(len)
            .filter(|end| *end <= body.len())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "truncated multipart body")
            })?;
        parts.push((range.0, range.1, body.slice(start..end), range.2));
        pos = find(end, delim.as_bytes()).ok_or_else(|| invalid("unterminated multipart body"))?;
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client without TLS given `https://` (through
    /// `AsyncHttpSource::new` or `HttpPool::with_client`): hyper's refusal
    /// is found however deep reqwest wraps it, and said plainly.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_client_without_tls_is_named() {
        let deep = io::Error::other(io::Error::other(io::Error::other(NO_TLS)));
        assert!(refused_for_no_tls(&deep));
        assert!(!refused_for_no_tls(&io::Error::other("connection refused")));
        let e = client_without_tls("https://h/f.root");
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "https://h/f.root: the HTTP client has no TLS: it was built without any of \
             reqwest's TLS features, as rhizoid's own client is on processors other than \
             x86_64 and aarch64; pass a reqwest client built with reqwest's rustls feature to \
             HttpPool::with_client (AsyncHttpSource::new for async), or read the file over \
             http://"
        );
    }
    /// A weak `ETag` does not pin the version: `Last-Modified` does; a
    /// strong one does.
    #[test]
    fn only_a_strong_etag_pins_the_version() {
        let date = "Tue, 01 Dec 2026 10:00:00 GMT";
        let mut h = HeaderMap::new();
        h.insert(ETAG, reqwest::header::HeaderValue::from_static("W/\"v1\""));
        h.insert(
            LAST_MODIFIED,
            reqwest::header::HeaderValue::from_static(date),
        );
        assert_eq!(validator(&h), Some((IF_UNMODIFIED_SINCE, date.to_owned())));
        h.insert(ETAG, reqwest::header::HeaderValue::from_static("\"v1\""));
        assert_eq!(validator(&h), Some((IF_MATCH, "\"v1\"".to_owned())));
    }

    /// A `HEAD` that says the file is not there, or to ask later, is not
    /// followed by a `GET`; nor is one that failed for a passing reason.
    #[test]
    fn a_head_refused_for_the_file_is_not_a_refusal_of_head() {
        for (status, refuses) in [
            (200, false),
            (400, true),
            (403, true),
            (404, false),
            (405, true),
            (410, false),
            (429, false),
            (500, false),
            (501, true),
            (503, false),
        ] {
            let code = StatusCode::from_u16(status).expect("a status");
            assert_eq!(refuses_head(code), refuses, "{status}");
        }
    }

    /// Dates against those of `date -u -d @SECONDS`.
    #[test]
    fn dates_of_servers_are_read() {
        for (date, secs) in [
            ("Thu, 01 Jan 1970 00:00:00 GMT", Some(0)),
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(784_111_777)),
            ("Tue, 29 Feb 2000 23:59:59 GMT", Some(951_868_799)),
            ("Wed, 01 Mar 2000 00:00:00 GMT", Some(951_868_800)),
            ("Thu, 31 Dec 2026 12:00:00 GMT", Some(1_798_718_400)),
            ("Mon, 01 Mar 2100 00:00:00 GMT", Some(4_107_542_400)),
            ("Wed, 31 Dec 1969 23:59:59 GMT", None),
            ("Sunday, 06-Nov-94 08:49:37 GMT", None),
            ("Sun Nov  6 08:49:37 1994", None),
            ("Sun, 06 Nov 0 08:49:37 GMT", None),
            ("Sun, 06 Jan 0 08:49:37 GMT", None),
            ("Sun, 06 Nov 1994", None),
            ("", None),
        ] {
            assert_eq!(http_date(date).map(|d| d.as_secs()), secs, "{date}");
        }
        let most = u32::MAX;
        assert!(http_date(&format!("x, {most} Feb {most} {most}:{most}:{most} GMT")).is_some());
    }

    fn outcome(r: Result<(), Failure>) -> Option<String> {
        match r {
            Ok(()) => None,
            Err(Failure::Fatal(e)) => Some(format!("fatal: {e}")),
            Err(Failure::Retry(e, _)) => Some(format!("retry: {e}")),
        }
    }

    /// A part must match the range asked at both ends; a new total says
    /// the file changed.
    #[test]
    fn a_part_is_checked_at_both_ends_and_its_total() {
        assert_eq!(
            outcome(check_part(100, Some((0, 10, Some(100))), &(0..10))),
            None
        );
        assert_eq!(
            outcome(check_part(100, Some((0, 10, None)), &(0..10))),
            None
        );
        assert_eq!(
            outcome(check_part(100, Some((0, 5, Some(100))), &(0..10))),
            Some(
                "fatal: Content-Range Some((0, 5, Some(100))) does not match the requested 0..10"
                    .to_owned()
            )
        );
        assert_eq!(
            outcome(check_part(100, Some((2, 10, None)), &(0..10))),
            Some(
                "fatal: Content-Range Some((2, 10, None)) does not match the requested 0..10"
                    .to_owned()
            )
        );
        assert_eq!(
            outcome(check_part(100, Some((0, 10, Some(200))), &(0..10))),
            Some("fatal: the file is now 200 bytes, it was 100 (Content-Range 0-10)".to_owned())
        );
    }

    /// A part cut short by the end of the body is an `UnexpectedEof`, not
    /// a crash.
    #[test]
    fn a_part_past_the_end_of_the_body_is_an_error() {
        let body = Bytes::from_static(b"--B\r\nContent-Range: bytes 0-9/100\r\n\r\n01234");
        let e = parse_multipart(&body, "B").expect_err("truncated");
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(e.to_string(), "truncated multipart body");
    }

    /// A part that ends exactly where the body ends is whole; only the
    /// closing boundary is missing.
    #[test]
    fn a_part_ending_with_the_body_is_whole() {
        let body = Bytes::from_static(b"--B\r\nContent-Range: bytes 0-4/100\r\n\r\n01234");
        let e = parse_multipart(&body, "B").expect_err("no closing boundary");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(e.to_string(), "unterminated multipart body");
        let body =
            Bytes::from_static(b"--B\r\nContent-Range: bytes 0-4/100\r\n\r\n01234\r\n--B--\r\n");
        let parts = parse_multipart(&body, "B").expect("parts");
        assert_eq!(parts.len(), 1);
        assert_eq!(
            (parts[0].0, parts[0].1, &parts[0].2[..]),
            (0, 5, &b"01234"[..])
        );
    }
}
