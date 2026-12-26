//! Every file reads the same through every source —
//! local, coalesced, cached, and HTTP against servers that answer
//! multi-range requests, only single ranges, or refuse `HEAD`; faults are
//! retried or reported; the over-read bound holds.

#![cfg(feature = "http")]

#[path = "support/corpus.rs"]
mod corpus;
mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use rhizoid_io::io::{
    Coalesce, CoalesceOptions, Counted, FileOffset, HttpOptions, HttpPool, HttpPoolOptions,
    HttpSource, ReadAt, ReadCache,
};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use support::server::Server;

const FIXTURES: [&str; 3] = [
    "uproot_trees.root",
    "uproot_hists.root",
    "uproot_rntuple.root",
];

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// Everything readable in a file, as text: keys, objects, and the first
/// `entries` entries of every readable branch of every tree.
fn fingerprint(file: &File, entries: u64) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        match k.class_name() {
            "TTree" | "TNtuple" | "TNtupleD" => {
                let tree = file.tree(&name).expect("tree");
                for b in tree.readable_branches() {
                    let col = tree.read(b.name(), 0..b.len().min(entries));
                    out.push(format!(
                        "{}: {:?}",
                        b.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "ROOT::RNTuple" => {
                let nt = file.rntuple(&name).expect("rntuple");
                for f in nt.fields() {
                    let col = nt.read(f.name(), 0..nt.len().min(entries));
                    out.push(format!(
                        "{}: {:?}",
                        f.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "TDirectory" | "TDirectoryFile" => {}
            _ => out.push(format!(
                "{:?}",
                file.get_dyn(&name).map_err(|e| e.to_string())
            )),
        }
    }
    out
}

fn at(a: u64, b: u64) -> core::ops::Range<FileOffset> {
    FileOffset::new(a)..FileOffset::new(b)
}

fn open(source: impl ReadAt + 'static) -> File {
    ReadOptions::new()
        .deep_threads(true)
        .open_source(source)
        .expect("open")
}

fn fast() -> HttpOptions {
    HttpOptions::new().backoff(Duration::from_millis(1))
}

fn server() -> Server {
    Server::start(
        FIXTURES
            .iter()
            .map(|n| ((*n).to_owned(), std::fs::read(data(n)).expect("fixture")))
            .collect(),
    )
}

#[test]
fn every_source_reads_like_a_local_file() {
    let server = server();
    let pool = HttpPool::new(HttpPoolOptions::new()).expect("pool");
    let mut refused = 0;
    for name in FIXTURES {
        let local = fingerprint(
            &File::open(data(name), ReadOptions::new()).expect("local"),
            u64::MAX,
        );
        let bytes = std::fs::read(data(name)).expect("read");
        let url = server.url(name);
        let check = |label: &str, file: File| {
            assert_eq!(
                fingerprint(&file, u64::MAX),
                local,
                "{name} through {label}"
            );
        };
        check(
            "Coalesce<Vec<u8>>",
            open(Coalesce::new(bytes.clone(), CoalesceOptions::new())),
        );
        check(
            "ReadCache<Coalesce<std::fs::File>>",
            open(ReadCache::new(Coalesce::new(
                std::fs::File::open(data(name)).expect("file"),
                CoalesceOptions::new(),
            ))),
        );
        check(
            "HttpSource",
            open(HttpSource::new(&url, pool.clone(), fast()).expect("http")),
        );
        check(
            "ReadCache<Coalesce<HttpSource>>",
            open(ReadCache::new(Coalesce::new(
                HttpSource::new(
                    &url,
                    HttpPool::new(HttpPoolOptions::new()).expect("http"),
                    HttpOptions::new(),
                )
                .expect("http"),
                CoalesceOptions::new(),
            ))),
        );

        server.behaviour.multipart.store(false, Ordering::Relaxed);
        check(
            "HttpSource, single ranges only",
            open(Coalesce::new(
                HttpSource::new(&url, pool.clone(), fast()).expect("http"),
                CoalesceOptions::new(),
            )),
        );
        server.behaviour.multipart.store(true, Ordering::Relaxed);

        // Refused several ranges at once: single ranges, refused once.
        for status in [501, 416, 400] {
            let b = &server.behaviour;
            b.refuse_multi_range.store(status, Ordering::Relaxed);
            b.multi_range_refused.store(0, Ordering::Relaxed);
            check(
                &format!("HttpSource, several ranges answered {status}"),
                open(Coalesce::new(
                    HttpSource::new(&url, pool.clone(), fast().retries(0)).expect("http"),
                    CoalesceOptions::new(),
                )),
            );
            let n = b.multi_range_refused.load(Ordering::Relaxed);
            assert!(n <= 1, "{name}: {status} asked again");
            refused += n;
            b.refuse_multi_range.store(0, Ordering::Relaxed);
        }

        server.behaviour.no_head.store(true, Ordering::Relaxed);
        check(
            "HttpSource, HEAD refused",
            open(HttpSource::new(&url, pool.clone(), fast()).expect("http")),
        );
        server.behaviour.no_head.store(false, Ordering::Relaxed);
    }
    assert!(refused > 0, "no multi-range request was refused");
}

/// A pool over a client of the caller's (for credentials, a proxy) reads
/// like the default one.
#[test]
fn a_pool_takes_a_client_of_yours() {
    let server = server();
    let name = "uproot_hists.root";
    let client = HttpPool::client_builder()
        .expect("builder")
        .timeout(Duration::from_secs(20))
        .build()
        .expect("client");
    let pool = HttpPool::with_client(client, 4);
    let file = open(HttpSource::new(server.url(name), pool, fast()).expect("http"));
    assert_eq!(
        fingerprint(&file, u64::MAX),
        fingerprint(
            &File::open(data(name), ReadOptions::new()).expect("local"),
            u64::MAX
        )
    );
}

#[test]
fn faults_are_retried_or_reported() {
    let server = server();
    let url = server.url("uproot_hists.root");
    let b = &server.behaviour;
    let pool = HttpPool::new(HttpPoolOptions::new()).expect("pool");

    // Two 503s, then success.
    b.fail_next.store(2, Ordering::Relaxed);
    let file = open(HttpSource::new(&url, pool.clone(), fast()).expect("retried"));
    assert!(file.check().expect("check").is_ok());

    // More failures than retries: an error naming the retries.
    b.fail_next.store(10, Ordering::Relaxed);
    let e = HttpSource::new(&url, pool.clone(), fast().retries(2)).expect_err("gives up");
    assert!(e.to_string().contains("after 2 retries"), "{e}");
    b.fail_next.store(0, Ordering::Relaxed);

    // A truncated body is retried; a wrong Content-Range is refused.
    let src = HttpSource::new(&url, pool.clone(), fast()).expect("open");
    b.truncate_next.store(1, Ordering::Relaxed);
    assert_eq!(src.read_at(at(100, 200)).expect("retried").len(), 100);
    b.wrong_range_next.store(1, Ordering::Relaxed);
    let e = src.read_at(at(100, 200)).expect_err("mislabelled");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");

    // The file changes on the server: refused, not mixed.
    *b.etag.lock().expect("etag") = "\"v2\"".to_owned();
    let e = src.read_at(at(100, 200)).expect_err("changed");
    assert!(e.to_string().contains("changed"), "{e}");
    *b.etag.lock().expect("etag") = "\"v1\"".to_owned();

    // A 501 to one range is not retried: what is not implemented stays so.
    let before = b.requests.load(Ordering::Relaxed);
    b.not_implemented_next.store(1, Ordering::Relaxed);
    let e = HttpSource::new(&url, pool.clone(), fast().retries(3))
        .expect("open")
        .read_at(at(100, 200))
        .expect_err("501");
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
    // The open's HEAD, and the one 501.
    assert_eq!(b.requests.load(Ordering::Relaxed) - before, 2);
    b.not_implemented_next.store(0, Ordering::Relaxed);

    // A server that ignores ranges: refused, the body is not downloaded.
    b.ignore_ranges.store(true, Ordering::Relaxed);
    let e = src.read_at(at(100, 200)).expect_err("no ranges");
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
    b.ignore_ranges.store(false, Ordering::Relaxed);

    let e = HttpSource::new(server.url("missing.root"), pool, fast()).expect_err("404");
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn coalescing_stays_within_the_over_read_bound() {
    let server = server();
    let url = server.url("uproot_trees.root");
    let inner = Counted::new(
        HttpSource::new(
            &url,
            HttpPool::new(HttpPoolOptions::new()).expect("pool"),
            fast(),
        )
        .expect("http"),
    );
    let fetched = inner.stats_handle();
    let outer = Counted::new(Coalesce::new(inner, CoalesceOptions::new()));
    let needed = outer.stats_handle();
    let file = open(outer);
    let tree = file.tree("events").expect("tree");
    for name in ["f32", "jet_pt", "u64", "xyz"] {
        tree.read(name, ..).expect("read");
    }
    let (n, f) = (needed(), fetched());
    assert!(
        f.bytes * 4 <= n.bytes * 5,
        "fetched {} bytes for {} needed",
        f.bytes,
        n.bytes
    );
    assert!(f.ranges <= n.ranges, "coalescing never adds requests");
    let sent_bytes = server.behaviour.range_bytes.load(Ordering::Relaxed);
    assert_eq!(
        sent_bytes, f.bytes,
        "the server sent exactly what was fetched"
    );
}

/// The corpus, read over HTTP, matches the local files.
#[test]
fn corpus_over_http() {
    let Some(paths) = corpus::root_files() else {
        return;
    };
    let files: Vec<(String, Vec<u8>)> = paths
        .iter()
        .map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            (name, std::fs::read(p).expect("read"))
        })
        .collect();
    let names: Vec<String> = files.iter().map(|(n, _)| n.clone()).collect();
    let server = Server::start(files);
    for (name, path) in names.into_iter().zip(&paths) {
        let local = fingerprint(
            &ReadOptions::new()
                .deep_threads(true)
                .open(path)
                .expect("local"),
            50,
        );
        let remote = fingerprint(
            &open(ReadCache::new(Coalesce::new(
                HttpSource::new(
                    server.url(&name),
                    HttpPool::new(HttpPoolOptions::new()).expect("http"),
                    HttpOptions::new(),
                )
                .expect("http"),
                CoalesceOptions::new(),
            ))),
            50,
        );
        assert_eq!(remote, local, "{name}");
    }
}

/// A file sent with `PUT`: nothing reaches the server before the writer is
/// finished, then the whole file does, in one request.
#[test]
fn a_file_is_put_whole_when_it_is_finished() {
    use rhizoid_io::WriteOptions;
    use rhizoid_io::io::{HttpSink, MemorySink};
    use rhizoid_io::objects::Named;

    let write = |file: &FileWriter| -> rhizoid_io::Result<()> {
        file.put("note", &Named::new("note", "sent whole"))?;
        let options = rhizoid_io::tree::TreeOptions::new().column_names(["run"]);
        let mut tree = file.mkdir("data")?.tree::<(i32,)>("events", options)?;
        tree.extend((0..5000).map(|i| (i,)).collect::<Vec<_>>())?;
        tree.finish()
    };
    let server = server();
    let b = &server.behaviour;
    let stored = |path: &str| {
        b.put
            .lock()
            .expect("put")
            .get(path)
            .cloned()
            .expect("the file was put")
    };

    let url = server.url("out/new.root");
    let sink = HttpSink::new(
        &url,
        HttpPool::new(HttpPoolOptions::new()).expect("pool"),
        fast(),
    );
    assert_eq!(sink.url(), url);
    let file = WriteOptions::new()
        .reproducible(true)
        .create_in(sink, "new.root")
        .expect("writer");
    write(&file).expect("write");
    assert_eq!(b.puts.load(Ordering::Relaxed), 0, "nothing before the end");
    // A server that is busy once is asked again, with the same bytes.
    b.fail_next.store(1, Ordering::Relaxed);
    file.finish().expect("finish");
    assert_eq!(b.puts.load(Ordering::Relaxed), 2);

    let local = MemorySink::new();
    let file = WriteOptions::new()
        .reproducible(true)
        .create_in(local.clone(), "new.root")
        .expect("writer");
    write(&file).expect("write");
    file.finish().expect("finish");
    let (remote, auth) = stored("/out/new.root");
    assert_eq!(remote, local.take());
    assert_eq!(auth, None);
    let back = open(remote);
    assert!(back.check().expect("check").is_ok());
    assert_eq!(back.tree("data/events").expect("tree").len(), 5000);

    // The file is named as `create_in` is told, and a client of yours
    // carries what the server asks of every request.
    let file = FileWriter::create_in(
        Box::new(HttpSink::new(
            format!("{}?version=2", server.url("runs/run7.root")),
            HttpPool::new(HttpPoolOptions::new()).expect("create"),
            HttpOptions::new(),
        )),
        "run7.root",
        WriteOptions::new(),
    )
    .expect("create");
    assert_eq!(file.name(), "run7.root");
    file.finish().expect("finish");
    assert!(
        b.put
            .lock()
            .expect("put")
            .contains_key("/runs/run7.root?version=2")
    );

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        reqwest::header::HeaderValue::from_static("Bearer s3cret"),
    );
    let client = HttpPool::client_builder()
        .expect("builder")
        .default_headers(headers)
        .build()
        .expect("client");
    let sink = HttpSink::new(
        server.url("auth.root"),
        HttpPool::with_client(client, 2),
        fast(),
    );
    let file = FileWriter::create_in(sink, "auth.root", WriteOptions::new()).expect("writer");
    file.finish().expect("finish");
    assert_eq!(stored("/auth.root").1.as_deref(), Some("Bearer s3cret"));
}

/// What a server refuses is an error of the writer's `finish`, and a file
/// not finished is never sent.
#[test]
fn a_put_that_is_refused_is_an_error() {
    use rhizoid_io::io::HttpSink;
    use rhizoid_io::objects::Named;

    let server = server();
    let b = &server.behaviour;
    let pool = || HttpPool::new(HttpPoolOptions::new()).expect("pool");
    let writer = |name: &str| {
        let sink = HttpSink::new(server.url(name), pool(), fast().retries(2));
        FileWriter::create_in(sink, "f.root", WriteOptions::new()).expect("writer")
    };

    let err = writer("readonly/f.root").finish().expect_err("forbidden");
    assert_eq!(err.kind(), rhizoid_io::ErrorKind::PermissionDenied, "{err}");
    assert!(err.to_string().contains("403"), "{err}");
    let err = writer("nowhere/f.root").finish().expect_err("conflict");
    assert!(err.to_string().contains("409"), "{err}");
    assert_eq!(b.puts.load(Ordering::Relaxed), 2, "neither is sent again");

    // A server that stays busy: every retry, then the error.
    b.fail_next.store(10, Ordering::Relaxed);
    let err = writer("busy.root").finish().expect_err("unavailable");
    assert!(err.to_string().contains("after 2 retries"), "{err}");
    assert_eq!(b.puts.load(Ordering::Relaxed), 5);
    b.fail_next.store(0, Ordering::Relaxed);

    let file = writer("dropped.root");
    file.put("note", &Named::new("note", "never sent"))
        .expect("put");
    drop(file);
    assert_eq!(b.puts.load(Ordering::Relaxed), 5);
    assert!(b.put.lock().expect("put").is_empty());
}

/// URLs of other schemes: `file://` is a local path and `dav://` HTTP, as
/// ROOT takes them; object stores and ROOT's old file daemon are refused,
/// saying what to use instead (dCache's schemes: `tests/dcap.rs`).
#[test]
fn other_schemes_open_or_say_what_to_use() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_references.root");
    // `file:///C:/…` on Windows, `file:///…` elsewhere.
    let slashed = path.display().to_string().replace('\\', "/");
    let url = format!("file:///{}", slashed.trim_start_matches('/'));
    let local = File::open_url(&url, ReadOptions::new()).expect("file://");
    assert!(local.get_dyn("a").is_ok());
    let host = File::open_url("file://elsewhere.example.org/run.root", ReadOptions::new())
        .expect_err("a host");
    assert_eq!(host.kind(), rhizoid_io::ErrorKind::Unsupported);
    // A drive letter is a path, not a host: `C:/…`, as on Windows.
    for url in ["file://C:/no/run.root", "file:///C:/no/run.root"] {
        let e = File::open_url(url, ReadOptions::new()).expect_err("no such file");
        let said = e.to_string();
        assert!(
            said.starts_with("cannot open `C:/no/run.root`: "),
            "{url}: {said}"
        );
    }
    let server = Server::start(vec![(
        "refs.root".to_owned(),
        std::fs::read(&path).expect("read"),
    )]);
    let http = server.url("refs.root");
    let dav = http.replacen("http://", "dav://", 1);
    let remote = File::open_url(&dav, ReadOptions::new()).expect("dav://");
    assert!(remote.get_dyn("a").is_ok());
    for (url, says) in [
        ("gs://bucket/run.root", "rhizoid-object-store"),
        ("s3://bucket/run.root", "rhizoid-object-store"),
        ("rootd://host.example.org/run.root", "root://"),
        ("gopher://host.example.org/run.root", "not a URL"),
    ] {
        let e = File::open_url(url, ReadOptions::new()).expect_err(url);
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{url}");
        assert!(e.to_string().contains(says), "{url}: {e}");
    }
}
