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
fn server(respond: impl Fn(&Asked, &mut TcpStream) -> io::Result<()> + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/f", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            let mut lines = BufReader::new(clone).lines().map_while(Result::ok);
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
            let _ = respond(&asked, &mut stream);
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

fn sync(url: &str) -> Opened {
    let pool = HttpPool::new(HttpPoolOptions::new())?;
    Ok(Box::new(HttpSource::new(url, pool, options())?))
}

#[cfg(feature = "async")]
fn asynchronous(url: &str) -> Opened {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = rhizoid_io::io::AsyncHttpSource::client_builder()?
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
