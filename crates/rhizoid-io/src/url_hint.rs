//! What to call instead, when a call that takes a local path is given a URL.

use std::path::Path;

use crate::core::error::Error;
use crate::other_files::file_url_path;

/// What the path was given for: each has its own call for a URL.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PathUse {
    /// `File::open`.
    Open,
    /// `Chain::open` and `Chain::glob`.
    Chain,
    /// `FileWriter::create`.
    Create,
    /// `FileWriter::update`.
    Update,
    /// The files `merge` and `compact` read.
    CopyFrom,
    /// The file `merge` and `compact` write.
    CopyTo,
}

/// `e`, the error of a call given `path`: if that is a URL, it says so and
/// what to call instead.
#[cold]
pub(crate) fn hint_url(path: &Path, given_for: PathUse, e: Error) -> Error {
    // The remote sources of the browser are other ones, and it has no
    // local files to have meant.
    if cfg!(target_arch = "wasm32") {
        return e;
    }
    match url_scheme(path) {
        Some((url, scheme)) => e.hinting(format!(
            "a URL is not a path: {}",
            instead(url, &scheme, given_for)
        )),
        None => e,
    }
}

/// Whether [`hint_url`] has something to say of `path`.
pub(crate) fn is_url(path: &Path) -> bool {
    !cfg!(target_arch = "wasm32") && url_scheme(path).is_some()
}

/// `path` and its scheme, in lower case, if it is a URL: letters, digits and
/// `+`, more than the one of a Windows drive, then `://`. Where there is a
/// directory of that name (`data:`), it is a path in it.
fn url_scheme(path: &Path) -> Option<(&str, String)> {
    let url = path.to_str()?;
    let (scheme, _) = url.split_once("://")?;
    let is_scheme = scheme.len() > 1
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+');
    let is_url = is_scheme && !Path::new(&format!("{scheme}:")).is_dir();
    is_url.then(|| (url, scheme.to_ascii_lowercase()))
}

/// What does with `url` what the call does with a path.
fn instead(url: &str, scheme: &str, given_for: PathUse) -> String {
    if let ("file", Some((_, rest))) = (scheme, url.split_once(':')) {
        return match file_url_path(url, rest) {
            Ok(path) => format!("give the path it names, `{path}`"),
            Err(_) => "it names a file of another host: copy it here first".to_owned(),
        };
    }
    let feature = match scheme {
        "http" | "https" | "dav" | "davs" => "http",
        "root" | "xroot" => "xrootd",
        "roots" | "xroots" => "xrootd-tls",
        "dcap" => "dcap",
        "gsidcap" => "dcap-gsi",
        _ => "",
    };
    let object_store = matches!(
        scheme,
        "s3" | "s3a" | "gs" | "az" | "adl" | "azure" | "abfs" | "abfss"
    );
    // For a scheme that `File::open_url` refuses but knows, the ones it names
    // instead: the same file may be served over them.
    let other_ways = match scheme {
        "krbdcap" | "ssldcap" | "telnetdcap" | "dcaps" => {
            "`gsidcap://`, `dcap://`, `root://` or `https://`"
        }
        "dcache" => "`dcap://`",
        "rootd" | "rootk" | "rootug" | "rootup" => "`root://`",
        _ => "",
    };
    match given_for {
        PathUse::Open if object_store => {
            "it is read by the `rhizoid-object-store` crate (`ObjectStoreSource::from_url`, then \
             `File::from_source`)"
                .to_owned()
        }
        PathUse::Open if !feature.is_empty() => {
            format!("open it with `File::open_url` (rhizoid-io's `{feature}` feature)")
        }
        PathUse::Chain if object_store => {
            "chain the files of an object store with `from_fn`, which opens each with the \
             `rhizoid-object-store` crate (`ObjectStoreSource::from_url`, then \
             `File::from_source`)"
                .to_owned()
        }
        PathUse::Chain if !feature.is_empty() => format!(
            "chain remote files with `from_fn`, which opens each with `File::open_url` \
             (rhizoid-io's `{feature}` feature)"
        ),
        PathUse::Open if !other_ways.is_empty() => format!(
            "rhizoid does not read `{scheme}://`: open the file over {other_ways} with \
             `File::open_url`, or copy it here"
        ),
        PathUse::Chain if !other_ways.is_empty() => format!(
            "rhizoid does not read `{scheme}://`: chain the files over {other_ways} with \
             `from_fn`, which opens each with `File::open_url`, or copy them here"
        ),
        PathUse::Open | PathUse::Chain => {
            format!("rhizoid does not read `{scheme}://`: copy the file here, and open the copy")
        }
        PathUse::Create if object_store => {
            "write it with `FileWriter::create_in` and the `ObjectStoreSink` of the \
             `rhizoid-object-store` crate"
                .to_owned()
        }
        // `File::open_url` reads WebDAV's schemes as HTTP; the sink takes
        // HTTP's alone.
        PathUse::Create if matches!(scheme, "dav" | "davs") => format!(
            "write it with `FileWriter::create_in` and an `io::HttpSink` (rhizoid-io's `http` \
             feature), given the URL with `{}://` in place of `{scheme}://`",
            if scheme == "davs" { "https" } else { "http" }
        ),
        PathUse::Create if feature == "http" => {
            "write it with `FileWriter::create_in` and an `io::HttpSink` (rhizoid-io's `http` \
             feature)"
                .to_owned()
        }
        PathUse::Create if feature.starts_with("xrootd") => format!(
            "write it with `FileWriter::create_in` and an `io::XrootdSink` (rhizoid-io's \
             `{feature}` feature)"
        ),
        PathUse::Create => format!(
            "rhizoid does not write to `{scheme}://`: write the file here, then copy it there"
        ),
        PathUse::Update if feature == "http" || feature.starts_with("xrootd") => {
            "a file on an XRootD server (`root://`) is updated with \
             `FileWriter::update_xrootd`; one on an HTTP server cannot be, as HTTP has no standard \
             way to write part of a file (copy it here, update it, and send it back)"
                .to_owned()
        }
        PathUse::Update => format!(
            "rhizoid does not update a file at `{scheme}://`: copy it here, update it, and send \
             it back"
        ),
        PathUse::CopyFrom => {
            "`merge` and `compact` read local files: copy it here first".to_owned()
        }
        PathUse::CopyTo => {
            "`merge` and `compact` write a local file: write it here, then copy it there".to_owned()
        }
    }
}
