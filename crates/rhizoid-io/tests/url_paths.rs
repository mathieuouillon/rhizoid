//! A URL given to a call that takes a local path: the error says what to
//! call instead, whatever features are on.

#[path = "support/temp_dir.rs"]
mod temp_dir;

use std::path::{Path, PathBuf};

use rhizoid_io::objects::Named;
use rhizoid_io::{
    Chain, CompactOptions, Error, File, FileWriter, MergeOptions, RNTupleChain, ReadOptions,
    UpdateOptions, WriteOptions,
};

use temp_dir::TempDir;

/// The hint of the error of `path`, whose message starts with `starts`.
#[track_caller]
fn hint<T>(result: Result<T, Error>, starts: &str) -> String {
    let message = result
        .map(drop)
        .expect_err("a URL was taken for a path")
        .to_string();
    assert!(message.starts_with(starts), "{message}");
    let (_, hint) = message
        .split_once("; a URL is not a path: ")
        .unwrap_or(("", "no hint"));
    hint.to_owned()
}

#[test]
fn opening_a_url_names_open_url_and_its_feature() {
    for (scheme, feature) in [
        ("http", "http"),
        ("https", "http"),
        ("HTTPS", "http"),
        ("dav", "http"),
        ("davs", "http"),
        ("root", "xrootd"),
        ("xroot", "xrootd"),
        ("roots", "xrootd-tls"),
        ("xroots", "xrootd-tls"),
        ("dcap", "dcap"),
        ("gsidcap", "dcap-gsi"),
    ] {
        let url = format!("{scheme}://host.example/run.root");
        let opened = File::open(&url, ReadOptions::new());
        // As before the hint: what a program matches is still the kind.
        #[cfg(unix)]
        assert_eq!(
            opened.as_ref().expect_err("a URL").kind(),
            rhizoid_io::ErrorKind::NotFound
        );
        assert_eq!(
            hint(opened, &format!("cannot open `{url}`: ")),
            format!("open it with `File::open_url` (rhizoid-io's `{feature}` feature)")
        );
        for chained in [
            Chain::open([&url], "t", ReadOptions::new()).map(drop),
            RNTupleChain::open([&url], "t", ReadOptions::new()).map(drop),
        ] {
            assert_eq!(
                hint(chained, &format!("cannot open `{url}`: ")),
                format!(
                    "chain remote files with `from_fn`, which opens each with `File::open_url` \
                     (rhizoid-io's `{feature}` feature)"
                )
            );
        }
    }
}

#[test]
fn opening_a_url_no_feature_reads_says_what_does() {
    for scheme in ["s3", "s3a", "gs", "az", "adl", "azure", "abfs", "abfss"] {
        let url = format!("{scheme}://bucket/run.root");
        assert_eq!(
            hint(File::open(&url, ReadOptions::new()), "cannot open"),
            "it is read by the `rhizoid-object-store` crate (`ObjectStoreSource::from_url`, then \
             `File::from_source`)"
        );
        assert_eq!(
            hint(Chain::open([&url], "t", ReadOptions::new()), "cannot open"),
            "chain the files of an object store with `from_fn`, which opens each with the \
             `rhizoid-object-store` crate (`ObjectStoreSource::from_url`, then \
             `File::from_source`)"
        );
    }
    let dcap = "`gsidcap://`, `dcap://`, `root://` or `https://`";
    for (scheme, over) in [
        ("krbdcap", dcap),
        ("ssldcap", dcap),
        ("telnetdcap", dcap),
        ("dcaps", dcap),
        ("dcache", "`dcap://`"),
        ("rootd", "`root://`"),
        ("rootk", "`root://`"),
        ("rootug", "`root://`"),
        ("rootup", "`root://`"),
    ] {
        let url = format!("{scheme}://host.example/run.root");
        assert_eq!(
            hint(File::open(&url, ReadOptions::new()), "cannot open"),
            format!(
                "rhizoid does not read `{scheme}://`: open the file over {over} with \
                 `File::open_url`, or copy it here"
            )
        );
        assert_eq!(
            hint(Chain::open([&url], "t", ReadOptions::new()), "cannot open"),
            format!(
                "rhizoid does not read `{scheme}://`: chain the files over {over} with \
                 `from_fn`, which opens each with `File::open_url`, or copy them here"
            )
        );
    }
    let ftp = "rhizoid does not read `svn+ssh://`: copy the file here, and open the copy";
    let url = "svn+ssh://host.example/run.root";
    assert_eq!(
        hint(File::open(url, ReadOptions::new()), "cannot open"),
        ftp
    );
    let chained = Chain::open([url], "t", ReadOptions::new());
    assert_eq!(hint(chained, "cannot open"), ftp);
}

/// A `file:` URL names a path, which any call takes.
#[test]
fn a_file_url_is_told_the_path_it_names() {
    let path = "give the path it names, `/no/my run.root`";
    for url in ["file:///no/my%20run.root", "FILE:///no/my%20run.root"] {
        assert_eq!(
            hint(File::open(url, ReadOptions::new()), "cannot open"),
            path
        );
        let created = FileWriter::create(url, WriteOptions::new());
        assert_eq!(hint(created, "cannot create"), path);
        let updated = FileWriter::update(url, UpdateOptions::new());
        assert_eq!(hint(updated, "cannot update"), path);
    }
    assert_eq!(
        hint(
            File::open("file://host.example/run.root", ReadOptions::new()),
            "cannot open"
        ),
        "it names a file of another host: copy it here first"
    );
}

/// A pattern lists local folders: one of a URL, in its path or its host, or
/// a URL without one, says how remote files are chained.
#[test]
fn a_pattern_of_urls_says_how_remote_files_are_chained() {
    for (pattern, starts) in [
        ("https://host.example/run*.root", "cannot list"),
        ("https://*/run.root", "cannot list"),
        ("https://host.example/run.root", "no file matches"),
    ] {
        assert_eq!(
            hint(Chain::glob(pattern, "t", ReadOptions::new()), starts),
            "chain remote files with `from_fn`, which opens each with `File::open_url` \
             (rhizoid-io's `http` feature)",
            "{pattern}"
        );
    }
}

#[test]
fn writing_to_a_url_names_what_writes_there() {
    for (scheme, says) in [
        (
            "https",
            "write it with `FileWriter::create_in` and an `io::HttpSink` (rhizoid-io's `http` \
             feature)",
        ),
        (
            "dav",
            "write it with `FileWriter::create_in` and an `io::HttpSink` (rhizoid-io's `http` \
             feature), given the URL with `http://` in place of `dav://`",
        ),
        (
            "davs",
            "write it with `FileWriter::create_in` and an `io::HttpSink` (rhizoid-io's `http` \
             feature), given the URL with `https://` in place of `davs://`",
        ),
        (
            "root",
            "write it with `FileWriter::create_in` and an `io::XrootdSink` (rhizoid-io's \
             `xrootd` feature)",
        ),
        (
            "roots",
            "write it with `FileWriter::create_in` and an `io::XrootdSink` (rhizoid-io's \
             `xrootd-tls` feature)",
        ),
        (
            "s3",
            "write it with `FileWriter::create_in` and the `ObjectStoreSink` of the \
             `rhizoid-object-store` crate",
        ),
        (
            "dcap",
            "rhizoid does not write to `dcap://`: write the file here, then copy it there",
        ),
    ] {
        let url = format!("{scheme}://host.example/run.root");
        let created = FileWriter::create(&url, WriteOptions::new());
        assert_eq!(hint(created, &format!("cannot create `{url}`: ")), says);
        let replaced = FileWriter::create(&url, WriteOptions::new().replace_on_finish(true));
        let message = replaced.as_ref().map(drop).expect_err("a URL").to_string();
        assert!(!message.contains("its directory"), "{message}");
        assert_eq!(hint(replaced, &format!("cannot create `{url}`: ")), says);
    }
    let in_place = "a file on an XRootD server (`root://`) is updated with \
                    `FileWriter::update_xrootd`; one on an HTTP server cannot be, as HTTP has no \
                    standard way to write part of a file (copy it here, update it, and send it \
                    back)";
    for (scheme, says) in [
        ("https", in_place),
        ("root", in_place),
        (
            "s3",
            "rhizoid does not update a file at `s3://`: copy it here, update it, and send it back",
        ),
    ] {
        let url = format!("{scheme}://host.example/run.root");
        let updated = FileWriter::update(&url, UpdateOptions::new());
        assert_eq!(hint(updated, &format!("cannot update `{url}`: ")), says);
    }
}

fn note(path: &Path) {
    let f = FileWriter::create(path, WriteOptions::new()).expect("create");
    f.put("note", &Named::new("note", "")).expect("put");
    f.finish().expect("finish");
}

#[test]
fn merge_and_compact_take_local_files() {
    let dir = TempDir::new("url-merge");
    let (here, to) = (dir.path("here.root"), dir.path("to.root"));
    note(&here);
    let url = PathBuf::from("https://host.example/run.root");
    let from = "`merge` and `compact` read local files: copy it here first";
    let (merging, compacting) = (MergeOptions::new, CompactOptions::new);
    let merged = rhizoid_io::merge([&here, &url], &to, merging());
    assert_eq!(hint(merged, "cannot open"), from);
    let compacted = rhizoid_io::compact(&url, &to, compacting());
    assert_eq!(hint(compacted, "cannot open"), from);
    let into = "`merge` and `compact` write a local file: write it here, then copy it there";
    let merged = rhizoid_io::merge([&here], &url, merging());
    assert_eq!(hint(merged, "cannot create"), into);
    let compacted = rhizoid_io::compact(&here, &url, compacting());
    assert_eq!(hint(compacted, "cannot create"), into);
}

/// What is no URL gets no advice about them: no scheme, a scheme of other
/// characters, a drive's letter.
#[test]
fn a_path_that_is_no_url_gets_no_hint() {
    for path in [
        "no/run.root",
        "://run.root",
        "my dir://run.root",
        "C://no/run.root",
        "/no/https://run.root",
    ] {
        let e = File::open(path, ReadOptions::new()).expect_err("no such file");
        assert!(!e.to_string().contains("URL"), "{path}: {e}");
    }
}

/// A path with `://` in it, whose folder is there, is a local one. In the
/// current folder, which this process's other tests do not depend on.
#[cfg(unix)]
#[test]
fn a_local_path_that_looks_like_a_url_still_opens() {
    let dir = TempDir::new("url-local");
    std::fs::create_dir(dir.path("data:")).expect("folder");
    std::env::set_current_dir(dir.path("")).expect("enter");
    let path = Path::new("data://run.root");
    note(path);
    assert!(
        File::open(path, ReadOptions::new())
            .expect("open")
            .contains("note")
    );
    rhizoid_io::merge([path], "data://all.root", MergeOptions::new()).expect("merge");
    // One that is not there is a missing file, not a URL.
    let e = File::open("data://no.root", ReadOptions::new()).expect_err("no such file");
    assert!(!e.to_string().contains("URL"), "{e}");
    std::env::set_current_dir(std::env::temp_dir()).expect("leave");
}
