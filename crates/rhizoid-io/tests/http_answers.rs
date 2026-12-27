//! What the HTTP sources, sync and async, make of the answers of servers
//! that are wrong, odd or slow: each test gives its own server.

#![cfg(feature = "http")]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::time::Duration;

use rhizoid_io::io::{FileOffset, HttpOptions, HttpPool, HttpPoolOptions, HttpSource, ReadAt};

const LEN: usize = 1000;

fn pattern() -> Vec<u8> {
    (0..LEN)
        .map(|i| u8::try_from(i % 251).expect("small"))
        .collect()
}

fn at(a: u64, b: u64) -> Range<FileOffset> {
    FileOffset::new(a)..FileOffset::new(b)
}

/// One request: its method and its headers, by lower-case name.
struct Asked {
    method: String,
    headers: HashMap<String, String>,
}

impl Asked {
    /// The ranges asked for: first and last byte.
    fn ranges(&self) -> Vec<(usize, usize)> {
        let spec = self.headers.get("range").map_or("", String::as_str);
        spec.trim_start_matches("bytes=")
            .split(',')
            .filter_map(|r| {
                let (a, b) = r.trim().split_once('-')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            })
            .collect()
    }
}

/// An answer: its status, headers and body, with its length.
fn answer(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in headers {
        let _ = write!(head, "{k}: {v}\r\n");
    }
    let _ = write!(head, "Content-Length: {}\r\n\r\n", body.len());
    [head.as_bytes(), body].concat()
}

/// The right answer to `asked` for a file of `data`, with `headers`.
fn serve(asked: &Asked, data: &[u8], headers: &[(&str, &str)]) -> Vec<u8> {
    let len = data.len();
    if asked.method == "HEAD" {
        let mut whole = answer("200 OK", headers, data);
        whole.truncate(whole.len() - len);
        return whole;
    }
    let mut headers = headers.to_vec();
    if let [(a, b)] = asked.ranges()[..] {
        let range = format!("bytes {a}-{b}/{len}");
        headers.push(("Content-Range", &range));
        return answer("206 Partial Content", &headers, &data[a..=b]);
    }
    let mut body = Vec::new();
    for (a, b) in asked.ranges() {
        let part = format!("--B\r\nContent-Range: bytes {a}-{b}/{len}\r\n\r\n");
        body.extend_from_slice(part.as_bytes());
        body.extend_from_slice(&data[a..=b]);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--B--\r\n");
    headers.push(("Content-Type", "multipart/byteranges; boundary=B"));
    answer("206 Partial Content", &headers, &body)
}

/// A server that has `respond` answer the request of each connection; its
/// URL.
fn server(
    respond: impl Fn(&Asked, &mut TcpStream) -> io::Result<()> + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/f", listener.local_addr().expect("addr"));
    let respond = std::sync::Arc::new(respond);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let respond = std::sync::Arc::clone(&respond);
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone()?)
                    .lines()
                    .map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                let asked = Asked {
                    method: first.split(' ').next().unwrap_or_default().to_owned(),
                    headers: lines
                        .take_while(|l| !l.is_empty())
                        .filter_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            Some((k.to_ascii_lowercase(), v.trim().to_owned()))
                        })
                        .collect(),
                };
                // The client may hang up on an answer it does not want.
                respond(&asked, &mut stream)
            });
        }
    });
    url
}

/// The async source, read from sync code.
#[cfg(feature = "async")]
struct Blocking(tokio::runtime::Runtime, rhizoid_io::io::AsyncHttpSource);

#[cfg(feature = "async")]
impl ReadAt for Blocking {
    fn len(&self) -> io::Result<u64> {
        self.0.block_on(rhizoid_io::io::AsyncReadAt::len(&self.1))
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<bytes::Bytes> {
        let read = rhizoid_io::io::AsyncReadAt::read_at(&self.1, range);
        self.0.block_on(read)
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<bytes::Bytes>> {
        let read = rhizoid_io::io::AsyncReadAt::read_ranges(&self.1, ranges.to_vec());
        self.0.block_on(read)
    }
}

type Opened = io::Result<Box<dyn ReadAt>>;

fn options() -> HttpOptions {
    HttpOptions::new()
        .backoff(Duration::from_millis(1))
        .retries(1)
}

/// The silence a source bears: long beside `GAP`, so that a machine that is
/// slow does not make one.
const TIMEOUT: Duration = Duration::from_secs(2);
const GAP: Duration = Duration::from_millis(300);

fn sync(url: &str) -> Opened {
    let pool = HttpPool::new(HttpPoolOptions::new().timeout(TIMEOUT))?;
    Ok(Box::new(HttpSource::new(url, pool, options())?))
}

#[cfg(feature = "async")]
fn asynchronous(url: &str) -> Opened {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = rhizoid_io::io::AsyncHttpSource::client_builder()?
        .read_timeout(TIMEOUT)
        .build()
        .map_err(io::Error::other)?;
    let source = rt.block_on(rhizoid_io::io::AsyncHttpSource::new(url, client, options()))?;
    Ok(Box::new(Blocking(rt, source)))
}

/// A source's name, and how it is opened.
type Source = (&'static str, fn(&str) -> Opened);

const SOURCES: &[Source] = &[
    ("sync", sync),
    #[cfg(feature = "async")]
    ("async", asynchronous),
];

/// A part of an answer of several ranges whose `Content-Range` ends at the
/// last number there is, or past what a body can hold, is an error.
#[test]
fn a_content_range_past_every_number_is_an_error() {
    for (range, why) in [
        (
            "0-18446744073709551615",
            "a multipart part has no valid Content-Range",
        ),
        (
            "7-18446744073709551615",
            "a multipart part has no valid Content-Range",
        ),
        ("7-18446744073709551614", "truncated multipart body"),
    ] {
        let url = server(move |asked, out| {
            if asked.ranges().len() < 2 {
                return out.write_all(&serve(asked, &pattern(), &[]));
            }
            let body = format!("--B\r\nContent-Range: bytes {range}/*\r\n\r\nabc\r\n--B--\r\n");
            let kind = ("Content-Type", "multipart/byteranges; boundary=B");
            out.write_all(&answer("206 Partial Content", &[kind], body.as_bytes()))
        });
        for (name, open) in SOURCES {
            let source = open(&url).expect("open");
            let e = source.read_ranges(&[at(0, 10), at(20, 30)]);
            let e = e.expect_err("malformed").to_string();
            assert!(e.starts_with(why), "{name}, {range}: {e}");
        }
    }
}

/// A server that refuses `HEAD`, as one does whose link is signed for
/// `GET`, is asked with a `GET`, whose refusal is the error.
#[test]
fn a_refused_head_is_asked_with_a_get() {
    for status in [
        "400 Bad Request",
        "401 Unauthorized",
        "403 Forbidden",
        "405 Method Not Allowed",
        "501 Not Implemented",
    ] {
        let url = server(move |asked, out| {
            out.write_all(&if asked.method == "HEAD" {
                answer(status, &[], b"")
            } else {
                serve(asked, &pattern(), &[])
            })
        });
        for (name, open) in SOURCES {
            let opened = open(&url).map_err(|e| format!("{name}, {status}: {e}"));
            let source = opened.expect("open");
            assert_eq!(source.len().expect("length"), 1000);
            let read = source.read_at(at(5, 15)).expect("read");
            assert_eq!(read[..], pattern()[5..15], "{name}, {status}");
        }
    }
    // A file that is not there is not asked for again.
    let url = server(|asked, out| {
        out.write_all(&if asked.method == "HEAD" {
            answer("404 Not Found", &[], b"")
        } else {
            serve(asked, &pattern(), &[])
        })
    });
    let refused = server(|_, out| out.write_all(&answer("403 Forbidden", &[], b"")));
    for (name, open) in SOURCES {
        let e = open(&url).err().expect("absent");
        assert_eq!(e.kind(), io::ErrorKind::NotFound, "{name}");
        let e = open(&refused).err().expect("refused");
        assert_eq!(e.to_string(), "HTTP 403 Forbidden", "{name}");
    }
}

/// What the `ETag` and the date of an answer say of the version, on a
/// server that ignores the conditions of requests: those seen at open, by a
/// `HEAD` or, where it is refused, by the `GET` of a byte, those of the reads,
/// and whether the file may be the same.
#[test]
fn an_answer_of_another_version_is_an_error() {
    const DAY_1: (&str, &str) = ("Last-Modified", "Tue, 01 Dec 2026 10:00:00 GMT");
    const DAY_2: (&str, &str) = ("Last-Modified", "Wed, 02 Dec 2026 10:00:00 GMT");
    const V1: (&str, &str) = ("ETag", "\"v1\"");
    const V2: (&str, &str) = ("ETag", "\"v2\"");
    const WEAK_1: (&str, &str) = ("ETag", "W/\"v1\"");
    const WEAK_2: (&str, &str) = ("ETag", "W/\"v2\"");
    type Headers = &'static [(&'static str, &'static str)];
    // The server's clock, and dates a minute and 59 s before it.
    const NOW: (&str, &str) = ("Date", "Tue, 01 Dec 2026 00:00:30 GMT");
    const MINUTE: (&str, &str) = ("Last-Modified", "Mon, 30 Nov 2026 23:59:30 GMT");
    const RECENT: (&str, &str) = ("Last-Modified", "Mon, 30 Nov 2026 23:59:31 GMT");
    const FUTURE: (&str, &str) = ("Last-Modified", "Tue, 01 Dec 2999 10:00:00 GMT");
    let cases: [(Headers, Headers, bool); 20] = [
        (&[], &[], true),
        (&[V1], &[V1], true),
        (&[V1], &[V2], false),
        (&[WEAK_1], &[WEAK_1], true),
        (&[WEAK_1], &[WEAK_2], false),
        // A proxy that compresses makes a strong one weak.
        (&[V1], &[WEAK_1], true),
        // Nothing to compare.
        (&[V1], &[], true),
        (&[V1], &[DAY_1], true),
        (&[DAY_1], &[DAY_1], true),
        (&[DAY_1], &[DAY_2], false),
        (&[V1, DAY_1], &[DAY_2], false),
        // Mirrors: of one file, with an `ETag` or a date of each.
        (&[V1, DAY_1], &[V2, DAY_1], true),
        (&[V1, DAY_1], &[V1, DAY_2], true),
        (&[V1, DAY_1], &[V2, DAY_2], false),
        // A date of less than a minute may be made for each answer; without
        // the server's clock, it is ours that tells.
        (&[NOW, MINUTE], &[DAY_1], false),
        (&[NOW, RECENT], &[DAY_1], true),
        (&[NOW, DAY_1], &[DAY_2], true),
        (&[FUTURE], &[DAY_1], true),
        (&[NOW, RECENT, V1], &[DAY_1, V2], false),
        // One in no form known.
        (&[("Last-Modified", "today")], &[DAY_1], true),
    ];
    for ((opened, read, same), head) in cases.iter().flat_map(|c| [(*c, true), (*c, false)]) {
        let url = server(move |asked, out| {
            let is_head = asked.method == "HEAD";
            if is_head && !head {
                return out.write_all(&answer("403 Forbidden", &[], b""));
            }
            let first = is_head || asked.ranges() == [(0, 0)];
            let headers = if first { opened } else { read };
            out.write_all(&serve(asked, &pattern(), headers))
        });
        for (name, open) in SOURCES {
            let source = open(&url).expect("open");
            let case = format!("{name}, HEAD {head}: {opened:?}, then {read:?}");
            for ranges in [&[at(5, 15)][..], &[at(5, 15), at(20, 30)]] {
                match source.read_ranges(ranges) {
                    Ok(got) => {
                        assert!(same, "{case}");
                        assert_eq!(got[0][..], pattern()[5..15]);
                    }
                    Err(e) => {
                        assert!(!same, "{case}: {e}");
                        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
                        let said = "the file changed on the server while it was read: ";
                        assert!(e.to_string().starts_with(said), "{e}");
                    }
                }
            }
        }
    }
}

/// A file of another size is another version, for several ranges as for one.
#[test]
fn an_answer_of_another_size_is_an_error() {
    let url = server(|asked, out| {
        let mut data = pattern();
        if asked.method != "HEAD" {
            data.push(0);
        }
        out.write_all(&serve(asked, &data, &[]))
    });
    for (name, open) in SOURCES {
        let source = open(&url).expect("open");
        for ranges in [&[at(5, 15)][..], &[at(5, 15), at(20, 30)]] {
            let e = source.read_ranges(ranges).expect_err("grown");
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{name}");
            let said = "the file is now 1001 bytes, it was 1000 (Content-Range 5-15)";
            assert_eq!(e.to_string(), said, "{name}");
        }
    }
}

/// Mirrors that answer in turn, with an `ETag` of each and no date: the one
/// seen at open is asked again.
#[test]
fn mirrors_in_turn_are_read_from_the_first() {
    let turn = std::sync::atomic::AtomicUsize::new(0);
    let url = server(move |asked, out| {
        let turn = turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tag = if turn.is_multiple_of(2) {
            "\"a\""
        } else {
            "\"b\""
        };
        out.write_all(&serve(asked, &pattern(), &[("ETag", tag)]))
    });
    for (name, open) in SOURCES {
        let source = open(&url).expect("open");
        for ranges in [&[at(5, 15)][..], &[at(5, 15), at(20, 30)]] {
            let got = source.read_ranges(ranges);
            let got = got.map_err(|e| format!("{name}: {e}")).expect("read");
            assert_eq!(got[0][..], pattern()[5..15], "{name}");
            // The next request is for the other mirror again.
        }
    }
}

/// An answer that comes slowly, over more time than the timeout, is read:
/// the timeout is for silence, not for the whole answer.
#[test]
fn a_slow_answer_is_read() {
    let url = server(|asked, out| {
        let whole = serve(asked, &pattern(), &[]);
        if asked.method == "HEAD" {
            return out.write_all(&whole);
        }
        for part in whole.chunks(whole.len().div_ceil(10)) {
            std::thread::sleep(GAP);
            out.write_all(part)?;
        }
        Ok(())
    });
    // Each in its own time, all together.
    let read = |name: &str, open: fn(&str) -> Opened, ranges: &[Range<FileOffset>], len| {
        let source = open(&url).expect("open");
        let start = std::time::Instant::now();
        let got = source.read_ranges(ranges);
        let got = got.map_err(|e| format!("{name}: {e}")).expect("read");
        assert_eq!(got.concat().len(), len, "{name}");
        assert!(start.elapsed() > TIMEOUT, "{name}: the answer is not slow");
    };
    let read = &read;
    std::thread::scope(|s| {
        for &(name, open) in SOURCES {
            s.spawn(move || read(name, open, &[at(0, 1000)], 1000));
            s.spawn(move || read(name, open, &[at(0, 500), at(600, 1000)], 900));
        }
    });
}

/// An answer that stops in the middle is an error after the timeout, asked
/// for again as the options say.
#[test]
fn an_answer_that_stops_is_an_error() {
    let url = server(|asked, out| {
        let whole = serve(asked, &pattern(), &[]);
        if asked.method == "HEAD" {
            return out.write_all(&whole);
        }
        out.write_all(&whole[..whole.len() - 100])?;
        // Kept open by its clone until the client hangs up.
        let mut silent = out.try_clone()?;
        std::thread::spawn(move || io::copy(&mut silent, &mut io::sink()));
        Ok(())
    });
    // Each in its own time, all together.
    let read = |name: &str, open: fn(&str) -> Opened| {
        let source = open(&url).expect("open");
        let start = std::time::Instant::now();
        let e = source.read_ranges(&[at(0, 1000)]).expect_err("silence");
        assert!(e.to_string().contains("(after 1 retries)"), "{name}: {e}");
        let took = start.elapsed();
        assert!(took >= TIMEOUT * 2, "{name}: {took:?}");
        assert!(took < TIMEOUT * 10, "{name}: {took:?}");
    };
    let read = &read;
    std::thread::scope(|s| {
        for &(name, open) in SOURCES {
            s.spawn(move || read(name, open));
        }
    });
}

/// Of an answer longer than was asked for, one byte more is enough to tell.
#[test]
fn a_longer_answer_is_an_error() {
    let url = server(|asked, out| {
        let mut whole = serve(asked, &pattern(), &[]);
        if asked.method != "HEAD" {
            // Its length is not said, and three bytes follow.
            let said = b"Content-Length";
            let at = whole.windows(said.len()).position(|w| w == said);
            whole[at.expect("a length")] = b'X';
            whole.extend_from_slice(b"abc");
        }
        out.write_all(&whole)
    });
    for (name, open) in SOURCES {
        let source = open(&url).expect("open");
        let e = source.read_ranges(&[at(5, 15)]).expect_err("longer");
        let said = "more than 10 bytes received for 5..15 (after 1 retries)";
        assert!(e.to_string().starts_with(said), "{name}: {e}");
    }
}

/// An answer that is whole, and shorter than was asked for, is an error, not
/// the bytes.
#[test]
fn a_shorter_answer_is_an_error() {
    let url = server(|asked, out| {
        let data = pattern();
        let [(a, b)] = asked.ranges()[..] else {
            return out.write_all(&serve(asked, &data, &[]));
        };
        let range = format!("bytes {a}-{b}/{LEN}");
        let headers = [("Content-Range", range.as_str())];
        out.write_all(&answer("206 Partial Content", &headers, &data[a..b]))
    });
    for (name, open) in SOURCES {
        let source = open(&url).expect("open");
        let e = source.read_ranges(&[at(5, 15)]).expect_err("shorter");
        let said = "9 bytes received for 5..15 (after 1 retries)";
        assert!(e.to_string().starts_with(said), "{name}: {e}");
    }
}

/// An answer of more bytes than were asked for is not kept whole: one range
/// is an error, several are asked for one by one.
#[test]
fn an_answer_without_an_end_is_not_kept() {
    let url = server(|asked, out| {
        if asked.method == "HEAD" || (asked.ranges().len() == 1 && asked.ranges()[0].0 != 0) {
            return out.write_all(&serve(asked, &pattern(), &[]));
        }
        out.write_all(b"HTTP/1.1 206 Partial Content\r\nConnection: close\r\n")?;
        out.write_all(b"Content-Range: bytes 0-9/1000\r\n\r\n")?;
        // Until the client hangs up.
        loop {
            out.write_all(&[0; 4096])?;
        }
    });
    for (name, open) in SOURCES {
        let source = open(&url).expect("open");
        let e = source.read_ranges(&[at(0, 10)]).expect_err("endless");
        let said = "more than 10 bytes received for 0..10 (after 1 retries)";
        assert!(e.to_string().starts_with(said), "{name}: {e}");
        let got = source.read_ranges(&[at(1, 10), at(20, 30)]).expect("read");
        assert_eq!(got[1][..], pattern()[20..30], "{name}");
    }
}

/// The length an answer says it has is not believed: no more room is made
/// than for what was asked, and a body cut short is an error.
#[test]
fn an_answer_that_says_a_huge_length_is_an_error() {
    let url = server(|asked, out| {
        if asked.method == "HEAD" {
            return out.write_all(&serve(asked, &pattern(), &[]));
        }
        let head = "HTTP/1.1 206 Partial Content\r\nConnection: close\r\n\
                    Content-Range: bytes 0-9/1000\r\nContent-Length: 9223372036854775808\r\n\r\n";
        out.write_all(head.as_bytes())?;
        out.write_all(&pattern()[..3])
    });
    for (name, open) in SOURCES {
        let source = open(&url).expect("open");
        for ranges in [&[at(0, 10)][..], &[at(0, 3), at(5, 10)]] {
            let e = source.read_ranges(ranges).expect_err("cut short");
            assert!(e.to_string().contains("(after 1 retries)"), "{name}: {e}");
        }
    }
}

/// The async client's own timeout is one of silence.
#[cfg(feature = "async")]
#[test]
fn the_async_timeout_is_of_silence() {
    let builder = || rhizoid_io::io::AsyncHttpSource::client_builder().expect("builder");
    let shown = format!("{:?}", builder().build().expect("client"));
    assert!(shown.contains(" read_timeout: 30s"), "{shown}");
    assert!(!shown.contains("TotalTimeout"), "{shown}");
    // So reqwest shows a timeout of the whole answer, when there is one.
    let whole = builder().timeout(TIMEOUT).build().expect("client");
    let shown = format!("{whole:?}");
    assert!(shown.contains("TotalTimeout"), "{shown}");
}
