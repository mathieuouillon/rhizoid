//! The ranges an HTTP source asks for, sync and async: the URL it reports,
//! reads that end at the end of the file, empty ranges not requested, one
//! range never sent as a multi-range request, a server that answers
//! several ranges with one part covering them, and a connection the
//! server hangs up on, which is retried.

#![cfg(feature = "http")]

mod support;

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rhizoid_io::io::{FileOffset, HttpOptions, HttpPool, HttpPoolOptions, HttpSource, ReadAt};
use support::server::Server;

const LEN: usize = 9000;

fn pattern() -> Vec<u8> {
    (0..LEN)
        .map(|i| u8::try_from(i % 251).expect("small"))
        .collect()
}

fn at(a: u64, b: u64) -> core::ops::Range<FileOffset> {
    FileOffset::new(a)..FileOffset::new(b)
}

fn fast() -> HttpOptions {
    HttpOptions::new()
        .backoff(Duration::from_millis(1))
        .retries(1)
}

fn pool() -> HttpPool {
    HttpPool::new(HttpPoolOptions::new()).expect("pool")
}

fn file_server() -> Server {
    Server::start(vec![("f".to_owned(), pattern())])
}

/// A server of one file that answers a request for several ranges with a
/// single `206` part spanning all of them (no multipart body), and hangs
/// up, after reading the request, on its first `hang_ups` connections.
/// Each connection serves one request.
struct Spanning {
    port: u16,
    requests: Arc<AtomicUsize>,
}

impl Spanning {
    fn start(hang_ups: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&requests);
        std::thread::spawn(move || {
            for (n, stream) in listener.incoming().flatten().enumerate() {
                let count = Arc::clone(&count);
                std::thread::spawn(move || {
                    let _ = serve_spanning(stream, &count, n < hang_ups);
                });
            }
        });
        Self { port, requests }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/f", self.port)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

/// `bytes=a-b,c-d,…` → the first and last byte of the span of them all.
fn span(v: &str) -> Option<(usize, usize)> {
    let spec = v.trim().strip_prefix("bytes=")?;
    let mut lo = usize::MAX;
    let mut hi = 0;
    for r in spec.split(',') {
        let (a, b) = r.trim().split_once('-')?;
        lo = lo.min(a.trim().parse().ok()?);
        hi = hi.max(b.trim().parse().ok()?);
    }
    (lo <= hi && hi < LEN).then_some((lo, hi))
}

fn serve_spanning(stream: TcpStream, count: &AtomicUsize, hang_up: bool) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let method = line
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    let mut range = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range = Some(v.trim().to_owned());
        }
    }
    count.fetch_add(1, Ordering::SeqCst);
    let mut out = stream;
    if hang_up {
        return out.shutdown(Shutdown::Both);
    }
    let data = pattern();
    if method == "HEAD" {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {LEN}\r\nAccept-Ranges: bytes\r\nETag: \"s1\"\r\nConnection: close\r\n\r\n"
        );
        out.write_all(head.as_bytes())?;
    } else if let Some((a, e)) = range.as_deref().and_then(span) {
        let body = &data[a..=e];
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{e}/{LEN}\r\nETag: \"s1\"\r\nConnection: close\r\n\r\n",
            body.len()
        );
        out.write_all(head.as_bytes())?;
        out.write_all(body)?;
    } else {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {LEN}\r\nETag: \"s1\"\r\nConnection: close\r\n\r\n"
        );
        out.write_all(head.as_bytes())?;
        out.write_all(&data)?;
    }
    out.flush()?;
    out.shutdown(Shutdown::Both)
}

#[test]
fn a_source_reports_its_url() {
    let server = file_server();
    let url = server.url("f");
    let src = HttpSource::new(&url, pool(), fast()).expect("open");
    assert_eq!(src.url(), url);
    assert_eq!(src.len().expect("len"), LEN as u64);
}

/// Ranges that end at the end of the file are in it; one past it is not.
#[test]
fn ranges_ending_at_the_end_of_the_file_are_read() {
    let data = pattern();
    let server = file_server();
    let src = HttpSource::new(server.url("f"), pool(), fast()).expect("open");
    let got = src.read_ranges(&[at(8990, 9000)]).expect("one range");
    assert_eq!(&got[0][..], &data[8990..9000]);
    let got = src
        .read_ranges(&[at(0, 10), at(8990, 9000)])
        .expect("two ranges");
    assert_eq!(&got[0][..], &data[0..10]);
    assert_eq!(&got[1][..], &data[8990..9000]);
    let e = src
        .read_ranges(&[at(8990, 9001)])
        .expect_err("past the end");
    assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof);
}

/// An empty range is not asked for: one range and an empty one make one
/// single-range request, and multi-range requests stay on.
#[test]
fn empty_ranges_are_not_requested() {
    let data = pattern();
    let server = file_server();
    let requests = || server.behaviour.requests.load(Ordering::Relaxed);
    let src = HttpSource::new(server.url("f"), pool(), fast()).expect("open");
    let before = requests();
    let got = src.read_ranges(&[at(10, 20), at(30, 30)]).expect("read");
    assert_eq!(requests() - before, 1);
    assert_eq!(&got[0][..], &data[10..20]);
    assert!(got[1].is_empty());
    // Still one request for two ranges.
    let before = requests();
    src.read_ranges(&[at(10, 20), at(40, 50)]).expect("read");
    assert_eq!(requests() - before, 1);
}

/// One range goes as a single-range request: a `501` to it is an error,
/// not a refusal of multi-range requests to fall back from.
#[test]
fn one_range_is_a_single_range_request() {
    let server = file_server();
    let src = HttpSource::new(server.url("f"), pool(), fast()).expect("open");
    server
        .behaviour
        .not_implemented_next
        .store(1, Ordering::Relaxed);
    let e = src.read_ranges(&[at(10, 20)]).expect_err("501");
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
}

/// Several ranges answered with one part that spans them all are cut
/// from it, in one request, also where most of it was not asked for.
#[test]
fn one_part_spanning_several_ranges_is_cut() {
    let data = pattern();
    let server = Spanning::start(0);
    let src = HttpSource::new(server.url(), pool(), fast()).expect("open");
    let before = server.requests();
    let got = src
        .read_ranges(&[at(100, 110), at(8120, 8130)])
        .expect("read");
    assert_eq!(server.requests() - before, 1);
    assert_eq!(&got[0][..], &data[100..110]);
    assert_eq!(&got[1][..], &data[8120..8130]);
}

/// A connection the server hangs up on before answering is retried.
#[test]
fn a_hang_up_is_retried() {
    let data = pattern();
    let server = Spanning::start(1);
    let src = HttpSource::new(server.url(), pool(), fast()).expect("retried");
    assert_eq!(server.requests(), 2);
    assert_eq!(src.len().expect("len"), LEN as u64);
    let got = src.read_at(at(5, 15)).expect("read");
    assert_eq!(&got[..], &data[5..15]);
}

const MIB: u64 = 1 << 20;

/// 30 MiB, no two of which are the same, so that a piece out of place shows.
fn big() -> Vec<u8> {
    (0..30 * MIB / 4)
        .flat_map(|i| u32::try_from(i).expect("small").to_le_bytes())
        .collect()
}

/// Reads of more than 8 MiB, with one that a request serves beside them, and
/// what a server that takes several ranges in a request answers.
fn big_ranges() -> ([core::ops::Range<FileOffset>; 5], [u64; 5]) {
    let ranges = [
        at(5 * MIB + 1, 25 * MIB + 1), // 20 MiB: 8, 8 and 4
        at(3, 3),
        at(MIB, 3 * MIB),       // 2 more: 6
        at(20 * MIB, 23 * MIB), // 3 more would be 9
        at(0, 10),
    ];
    (ranges, [8 * MIB, 8 * MIB, 6 * MIB, 3 * MIB + 10, 0])
}

fn check_big(data: &[u8], got: &[bytes::Bytes]) {
    let (ranges, _) = big_ranges();
    assert_eq!(got.len(), ranges.len());
    for (r, got) in ranges.iter().zip(got) {
        let of = |o: FileOffset| usize::try_from(o.get()).expect("small");
        // Not `assert_eq`, which would print megabytes.
        assert!(got[..] == data[of(r.start)..of(r.end)], "{r:?}");
    }
}

fn answers(server: &Server) -> Vec<u64> {
    std::mem::take(&mut *server.behaviour.answers.lock().expect("lock"))
}

/// No request asks for more than 8 MiB, of one range or of several: a slow
/// link would not carry the answer within the timeout.
#[test]
fn long_reads_are_several_requests() {
    let data = big();
    let server = Server::start(vec![("f".to_owned(), data.clone())]);
    let src = HttpSource::new(server.url("f"), pool(), fast()).expect("open");
    let (ranges, wanted) = big_ranges();
    check_big(&data, &src.read_ranges(&ranges).expect("read"));
    assert_eq!(answers(&server), wanted[..4]);
    let whole = src.read_at(at(0, 30 * MIB)).expect("read");
    assert!(whole[..] == data[..]);
    assert_eq!(answers(&server), [8 * MIB, 8 * MIB, 8 * MIB, 6 * MIB]);

    // One that fails is made again, and that one only.
    server.behaviour.truncate_next.store(1, Ordering::Relaxed);
    let before = server.behaviour.requests.load(Ordering::Relaxed);
    check_big(&data, &src.read_ranges(&ranges).expect("read"));
    assert_eq!(answers(&server), wanted[..4]);
    assert_eq!(
        server.behaviour.requests.load(Ordering::Relaxed) - before,
        5
    );

    // A file that changes between two of them is an error.
    *server.behaviour.etag.lock().expect("lock") = "\"v2\"".to_owned();
    let e = src.read_at(at(0, 30 * MIB)).expect_err("changed");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
}

/// A server that takes one range in each request is asked for as much, in
/// requests made together.
#[test]
fn long_reads_of_single_ranges_are_several_requests() {
    let data = big();
    let server = Server::start(vec![("f".to_owned(), data.clone())]);
    let refuse = &server.behaviour.refuse_multi_range;
    refuse.store(501, Ordering::Relaxed);
    let src = HttpSource::new(server.url("f"), pool(), fast()).expect("open");
    check_big(&data, &src.read_ranges(&big_ranges().0).expect("read"));
    let mut sizes = answers(&server);
    sizes.sort_unstable();
    let wanted = [10, 2 * MIB, 3 * MIB, 4 * MIB, 8 * MIB, 8 * MIB];
    assert_eq!(sizes, wanted);
    assert_eq!(
        server.behaviour.multi_range_refused.load(Ordering::Relaxed),
        1
    );
}

#[cfg(feature = "async")]
mod asynchronous {
    use rhizoid_io::io::{AsyncHttpSource, AsyncReadAt};

    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt")
    }

    async fn source(url: &str) -> AsyncHttpSource {
        AsyncHttpSource::new(
            url,
            AsyncHttpSource::client_builder()
                .expect("builder")
                .build()
                .expect("client"),
            fast(),
        )
        .await
        .expect("source")
    }

    #[test]
    fn a_source_reports_its_url() {
        let server = file_server();
        let url = server.url("f");
        runtime().block_on(async {
            let src = source(&url).await;
            assert_eq!(src.url(), url);
        });
    }

    /// Reads that end at the end of the file are in it; one past it is
    /// not.
    #[test]
    fn reads_ending_at_the_end_of_the_file_are_served() {
        let data = pattern();
        let server = file_server();
        let url = server.url("f");
        runtime().block_on(async {
            let src = source(&url).await;
            let got = src.read_at(at(8990, 9000)).await.expect("read");
            assert_eq!(&got[..], &data[8990..9000]);
            let e = src.read_at(at(8990, 9001)).await.expect_err("past the end");
            assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof);
            let got = src
                .read_ranges(vec![at(8990, 9000)])
                .await
                .expect("one range");
            assert_eq!(&got[0][..], &data[8990..9000]);
            let got = src
                .read_ranges(vec![at(0, 10), at(8990, 9000)])
                .await
                .expect("two ranges");
            assert_eq!(&got[0][..], &data[0..10]);
            assert_eq!(&got[1][..], &data[8990..9000]);
            let e = src
                .read_ranges(vec![at(8990, 9001)])
                .await
                .expect_err("past the end");
            assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof);
        });
    }

    /// An empty range is not asked for, and multi-range requests stay on.
    #[test]
    fn empty_ranges_are_not_requested() {
        let data = pattern();
        let server = file_server();
        let url = server.url("f");
        let requests = || server.behaviour.requests.load(Ordering::Relaxed);
        runtime().block_on(async {
            let src = source(&url).await;
            let before = requests();
            let got = src
                .read_ranges(vec![at(10, 20), at(30, 30)])
                .await
                .expect("read");
            assert_eq!(requests() - before, 1);
            assert_eq!(&got[0][..], &data[10..20]);
            assert!(got[1].is_empty());
            let before = requests();
            src.read_ranges(vec![at(10, 20), at(40, 50)])
                .await
                .expect("read");
            assert_eq!(requests() - before, 1);
        });
    }

    /// One range goes as a single-range request: a `501` to it is an
    /// error.
    #[test]
    fn one_range_is_a_single_range_request() {
        let server = file_server();
        let url = server.url("f");
        runtime().block_on(async {
            let src = source(&url).await;
            server
                .behaviour
                .not_implemented_next
                .store(1, Ordering::Relaxed);
            let e = src.read_ranges(vec![at(10, 20)]).await.expect_err("501");
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
        });
    }

    /// Several ranges answered with one part that spans them all are cut
    /// from it, in one request, also where most of it was not asked for.
    #[test]
    fn one_part_spanning_several_ranges_is_cut() {
        let data = pattern();
        let server = Spanning::start(0);
        let url = server.url();
        runtime().block_on(async {
            let src = source(&url).await;
            let before = server.requests();
            let got = src
                .read_ranges(vec![at(100, 110), at(8120, 8130)])
                .await
                .expect("read");
            assert_eq!(server.requests() - before, 1);
            assert_eq!(&got[0][..], &data[100..110]);
            assert_eq!(&got[1][..], &data[8120..8130]);
        });
    }

    /// As the blocking source: no request asks for more than 8 MiB.
    #[test]
    fn long_reads_are_several_requests() {
        let data = big();
        let server = Server::start(vec![("f".to_owned(), data.clone())]);
        let url = server.url("f");
        runtime().block_on(async {
            let src = source(&url).await;
            let (ranges, wanted) = big_ranges();
            let got = src.read_ranges(ranges.to_vec()).await.expect("read");
            check_big(&data, &got);
            assert_eq!(answers(&server), wanted[..4]);
            let whole = src.read_at(at(0, 30 * MIB)).await.expect("read");
            assert!(whole[..] == data[..]);
            assert_eq!(answers(&server), [8 * MIB, 8 * MIB, 8 * MIB, 6 * MIB]);

            let refuse = &server.behaviour.refuse_multi_range;
            refuse.store(501, Ordering::Relaxed);
            let got = src.read_ranges(ranges.to_vec()).await.expect("read");
            check_big(&data, &got);
            let mut sizes = answers(&server);
            sizes.sort_unstable();
            // The first two went before a request had two ranges.
            let wanted = [10, 2 * MIB, 3 * MIB, 4 * MIB, 8 * MIB, 8 * MIB];
            assert_eq!(sizes, wanted);
        });
    }
}
