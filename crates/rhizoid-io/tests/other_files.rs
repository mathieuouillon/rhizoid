//! A branch that keeps its baskets in another file: read next to the tree's
//! file, or, named by an absolute path, a URL or a name with `..`, only
//! from the places `ReadOptions::other_files` allows. The fixture is
//! ROOT's (`tests/cross/root_paths.C`): `data/paths/trees/root_paths.root`,
//! whose `x` is in `data/paths/baskets/root_paths_baskets.root`, named
//! `./././…/../baskets/root_paths_baskets.root`. The tests put other names
//! of the same length in its place, in copies.

#[cfg(feature = "http")]
mod support;

use std::path::{Path, PathBuf};

use rhizoid_io::{CompactOptions, ErrorKind, File, MergeOptions, OtherFiles, ReadOptions};

/// The name ROOT stored: 150 `./`, then the name, 334 bytes.
fn stored() -> String {
    format!("{}../baskets/root_paths_baskets.root", "./".repeat(150))
}

/// The fixture's directory.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/paths")
}

/// The file `x`'s baskets are in.
fn baskets() -> PathBuf {
    fixture().join("baskets/root_paths_baskets.root")
}

/// The values the macro wrote.
fn want_x() -> Vec<i32> {
    (0..1000).map(|e| 5 * e - 11).collect()
}

/// A directory of its own for a test, removed when the test ends, even by
/// a panic.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rbf-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// `name` as long as the stored name: `./` put in before its last part
/// (and a `/` doubled, for an odd difference), which name the same file.
fn padded(name: &str) -> String {
    let want = stored().len();
    let split = name.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let (head, file) = name.split_at(split);
    assert!(
        name.len() <= want,
        "`{name}` is longer than the {want} bytes of the stored name"
    );
    let room = want - name.len();
    // A URL's doubled `/` is another URL (but in a `file:` one's path).
    assert!(
        room.is_multiple_of(2) || !name.contains("://") || name.starts_with("file:"),
        "`{name}`: an odd length"
    );
    let odd = if room.is_multiple_of(2) { "" } else { "/" };
    let out = format!("{head}{odd}{}{file}", "./".repeat(room / 2));
    assert_eq!(out.len(), want, "{out}");
    out
}

/// A name of plain parts, as long as the stored name, ending with `file`:
/// two directories of `s` before it (no part longer than a file system
/// takes). `head` goes first.
fn plain(head: &str, file: &str) -> String {
    let room = stored().len() - head.len() - file.len() - 2;
    let first = room.min(200);
    format!(
        "{head}{}/{}/{file}",
        "s".repeat(first),
        "s".repeat(room - first)
    )
}

/// A copy of the tree's file at `at`, its `x` named `name` as it is (as
/// long as the stored name).
fn tree_named(at: &Path, name: &str) -> PathBuf {
    let bytes = std::fs::read(fixture().join("trees/root_paths.root")).expect("read");
    let old = stored();
    assert_eq!(name.len(), old.len(), "{name}");
    let mut edited = bytes.clone();
    let mut found = 0;
    let mut i = 0;
    while let Some(p) = edited[i..]
        .windows(old.len())
        .position(|w| w == old.as_bytes())
    {
        edited[i + p..i + p + old.len()].copy_from_slice(name.as_bytes());
        i += p + old.len();
        found += 1;
    }
    assert_eq!(found, 1, "the name, stored once as is");
    std::fs::create_dir_all(at.parent().expect("a directory")).expect("dir");
    std::fs::write(at, &edited).expect("write");
    at.to_path_buf()
}

/// A copy of the tree's file at `at`, its `x` named `name` (padded).
fn tree_naming(at: &Path, name: &str) -> PathBuf {
    tree_named(at, &padded(name))
}

/// A `file:` URL of `path`.
fn file_url(path: &Path) -> String {
    let path = path.to_str().expect("utf-8");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// `x` of the tree of `tree`, read with `options`; `y`, in the tree's file,
/// reads whatever `x`'s says.
fn read_x(options: ReadOptions, tree: &Path) -> rhizoid_io::Result<Vec<i32>> {
    let file = options.open(tree)?;
    let tree = file.tree("paths")?;
    assert_eq!(
        tree.column::<f64>("y")?.read(..)?,
        (0..1000).map(|e| 0.25 * f64::from(e)).collect::<Vec<_>>()
    );
    tree.column::<i32>("x")?.read(..)
}

/// The error of a file outside the allowed directories (`allowed`, listed
/// as the error lists them).
fn outside_error(resolved: &str, name: &str, which: Option<&Path>, allowed: &str) -> String {
    let which = which.map_or_else(String::new, |r| format!(", which is `{}`,", r.display()));
    format!(
        "`{resolved}` (named `{name}`){which} is not in a directory that \
         `ReadOptions::other_files` allows ({allowed}): add its directory with \
         `OtherFiles::directory` (in column `x`, in key `paths`)"
    )
}

/// By default, a name with `..` is refused, and the error says how to
/// allow it.
#[test]
fn names_with_dot_dot_are_refused_by_default() {
    let tree = fixture().join("trees/root_paths.root");
    let e = read_x(ReadOptions::new(), &tree).expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "`{}` is not next to this file: rhizoid reads the files a tree names from elsewhere only where \
             `ReadOptions::other_files` allows; allow its directory or URL prefix there \
             (in column `x`, in key `paths`)",
            stored()
        )
    );
}

/// The directories the option names are read from, by `..`, absolute
/// paths and `file:` URLs, and the values are ROOT's. A name next to the
/// tree's file reads still.
#[test]
fn allowed_directories_are_read() {
    let tree = fixture().join("trees/root_paths.root");
    let allowed =
        ReadOptions::new().other_files(OtherFiles::new().directory(fixture().join("baskets")));
    assert_eq!(read_x(allowed, &tree).expect("x"), want_x());
    // A directory above holds it too.
    let above = ReadOptions::new().other_files(OtherFiles::new().directory(fixture()));
    assert_eq!(read_x(above, &tree).expect("x"), want_x());
    root_reads(&tree, &want_x());

    // An absolute path, and a `file:` URL, in a temporary directory.
    let dir = Scratch::new("absolute");
    let other = dir.0.join("abs").join("root_paths_baskets.root");
    std::fs::create_dir_all(other.parent().expect("dir")).expect("dir");
    std::fs::copy(baskets(), &other).expect("copy");
    let options = || ReadOptions::new().other_files(OtherFiles::new().directory(dir.0.join("abs")));
    let tree = tree_naming(&dir.0.join("trees/t.root"), other.to_str().expect("utf-8"));
    assert_eq!(read_x(options(), &tree).expect("x"), want_x());
    root_reads(&tree, &want_x());
    let tree = tree_naming(&dir.0.join("trees/u.root"), &file_url(&other));
    assert_eq!(read_x(options(), &tree).expect("x"), want_x());

    // A name next to the tree's file, with a directory allowed elsewhere.
    let next_to =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread_elsewhere.root");
    let file = options().open(next_to).expect("open");
    let x = file
        .tree("elsewhere")
        .expect("tree")
        .column::<i32>("x")
        .expect("x")
        .read(..)
        .expect("x");
    assert_eq!(x, (0..1000).map(|e| 3 * e - 7).collect::<Vec<_>>());
}

/// A file outside every allowed directory is refused, `..`, `file:` URLs
/// and symbolic links included, whether it is there or not, and the error
/// names the path, the branch and the option; a URL is refused when only
/// directories are allowed.
#[test]
fn what_the_option_does_not_name_is_refused() {
    let dir = Scratch::new("outside");
    let allowed = dir.0.join("allowed");
    let outside = dir.0.join("outside").join("root_paths_baskets.root");
    std::fs::create_dir_all(allowed.join("trees")).expect("dir");
    std::fs::create_dir_all(outside.parent().expect("dir")).expect("dir");
    std::fs::copy(baskets(), &outside).expect("copy");
    // A directory whose name starts with the allowed one's.
    let sibling = dir.0.join("allowed-x").join("root_paths_baskets.root");
    std::fs::create_dir_all(sibling.parent().expect("dir")).expect("dir");
    std::fs::copy(baskets(), &sibling).expect("copy");
    let options = || ReadOptions::new().other_files(OtherFiles::new().directory(&allowed));
    let listed = format!("`{}`", allowed.display());
    let outside_text = outside.to_str().expect("utf-8");
    let refused = |name: &str, resolved: &str| {
        let tree = tree_naming(&allowed.join("trees/t.root"), name);
        let e = read_x(options(), &tree).expect_err(name);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            outside_error(resolved, &padded(name), None, &listed)
        );
    };
    // `..` out of the allowed directory, relative to the tree's file and
    // in an absolute path.
    refused("../../outside/root_paths_baskets.root", outside_text);
    refused(
        &format!("{}/../outside/root_paths_baskets.root", allowed.display()),
        outside_text,
    );
    // Absolute, elsewhere, and in a directory named like the allowed one.
    refused(outside_text, outside_text);
    let sibling = sibling.to_str().expect("utf-8");
    refused(sibling, sibling);
    // A file that is not there is refused the same: the reader says
    // nothing of what is outside.
    let missing = dir.0.join("outside").join("missing.root");
    let missing = missing.to_str().expect("utf-8");
    refused(missing, missing);
    // `file:` URLs, escaped dots decoded before they are resolved.
    refused(&file_url(&outside), outside_text);
    refused(
        &file_url(&allowed.join("%2e%2e/outside/root_paths_baskets.root")),
        outside_text,
    );
    let host = "file://elsewhere.example/xy.root";
    let tree = tree_naming(&allowed.join("trees/t.root"), host);
    let e = read_x(options(), &tree).expect_err("another host");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "\"{}\": a file of another host (in column `x`, in key `paths`)",
            padded(host)
        )
    );
    // A link in the allowed directory to a file outside.
    #[cfg(unix)]
    {
        let link = allowed.join("link.root");
        std::os::unix::fs::symlink(&outside, &link).expect("link");
        let name = link.to_str().expect("utf-8");
        let tree = tree_naming(&allowed.join("trees/t.root"), name);
        let e = read_x(options(), &tree).expect_err("a link outside");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let real = std::fs::canonicalize(&outside).expect("real");
        assert_eq!(
            e.to_string(),
            outside_error(name, &padded(name), Some(&real), &listed)
        );
    }
    // A URL, when only directories are allowed.
    let url = "https://example.invalid/data/root_paths_baskets.root";
    let tree = tree_naming(&allowed.join("trees/t.root"), url);
    let e = read_x(options(), &tree).expect_err("a URL");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "`{url}` (named `{}`) does not start with a URL prefix that \
             `ReadOptions::other_files` allows (none): add one with \
             `OtherFiles::url_prefix` (in column `x`, in key `paths`)",
            padded(url)
        )
    );
}

/// An allowed directory that is not there allows nothing, and the error
/// says so; a file in it that is not there is not found.
#[test]
fn directories_that_are_not_there_say_so() {
    let dir = Scratch::new("absent");
    let absent = dir.0.join("absent");
    let options = || ReadOptions::new().other_files(OtherFiles::new().directory(&absent));
    let other = dir.0.join("other").join("root_paths_baskets.root");
    std::fs::create_dir_all(other.parent().expect("dir")).expect("dir");
    std::fs::copy(baskets(), &other).expect("copy");
    let name = other.to_str().expect("utf-8");
    let tree = tree_naming(&dir.0.join("trees/t.root"), name);
    let e = read_x(options(), &tree).expect_err("not allowed");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        outside_error(
            name,
            &padded(name),
            None,
            &format!("`{}`, which is not there", absent.display())
        )
    );
    let inside = absent.join("root_paths_baskets.root");
    let tree = tree_naming(&dir.0.join("trees/t.root"), inside.to_str().expect("utf-8"));
    let e = read_x(options(), &tree).expect_err("not there");
    assert_eq!(e.kind(), ErrorKind::NotFound, "{e}");
    assert!(
        e.to_string()
            .starts_with(&format!("cannot open `{}`: ", inside.display())),
        "{e}"
    );
}

/// A name next to the tree's file is read from its directory only: a
/// symbolic link out of it is refused unless its target's directory is
/// allowed, and a pipe is refused without waiting for a writer.
#[cfg(unix)]
#[test]
fn names_next_to_the_tree_stay_in_its_directory() {
    let dir = Scratch::new("next-to");
    let trees = dir.0.join("trees");
    let elsewhere = dir.0.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("dir");
    let target = elsewhere.join("root_paths_baskets.root");
    std::fs::copy(baskets(), &target).expect("copy");

    let name = plain("", "link.root");
    let link = trees.join(&name);
    std::fs::create_dir_all(link.parent().expect("dir")).expect("dir");
    std::os::unix::fs::symlink(&target, &link).expect("link");
    let tree = tree_named(&trees.join("t.root"), &name);
    let e = read_x(ReadOptions::new(), &tree).expect_err("a link out");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let real = std::fs::canonicalize(&target).expect("real");
    assert_eq!(
        e.to_string(),
        format!(
            "`{}` (named `{name}`), which is `{}`, is not in the tree's directory or in a \
             directory that `ReadOptions::other_files` allows (none): add its directory \
             with `OtherFiles::directory` (in column `x`, in key `paths`)",
            link.display(),
            real.display()
        )
    );
    let allowed = ReadOptions::new().other_files(OtherFiles::new().directory(&elsewhere));
    assert_eq!(read_x(allowed, &tree).expect("x"), want_x());

    // A pipe: opened without waiting, then refused.
    let name = plain("", "fifo.root");
    let fifo = trees.join(&name);
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(made.success());
    let tree = tree_named(&trees.join("t.root"), &name);
    let e = read_x(ReadOptions::new(), &tree).expect_err("a pipe");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "`{}` is not a regular file: rhizoid reads only regular files \
             (in column `x`, in key `paths`)",
            std::fs::canonicalize(&fifo).expect("real").display()
        )
    );
}

/// The error of a URL a server may read as another path.
fn escaped_error(url: &str, name: &str) -> String {
    format!(
        "`{url}` (named `{name}`) has a `%`, `;`, `#` or `\\`, a space, a control or \
         non-ASCII character, or a `..` above its root, which a server may read as another \
         path: rhizoid does not read it (in column `x`, in key `paths`)"
    )
}

/// A URL is read only under a prefix the option names, ending at a `/`,
/// once its `..` are resolved; a byte a server may read as another path
/// is refused.
#[test]
fn urls_outside_the_prefixes_are_refused() {
    let dir = Scratch::new("urls");
    let options = ReadOptions::new()
        .other_files(OtherFiles::new().url_prefix("https://example.invalid/data"));
    for (name, resolved) in [
        // Not at a `/`.
        (
            "https://example.invalid/database/root_paths_baskets.root",
            Some("https://example.invalid/database/root_paths_baskets.root"),
        ),
        // Out of it by `..`.
        (
            "https://example.invalid/data/../xy/root_paths_baskets.root",
            Some("https://example.invalid/xy/root_paths_baskets.root"),
        ),
        // Escaped dots, escaped twice, and `..` above the root.
        (
            "https://example.invalid/data/%2E%2e/xy/root_paths_baskets.root",
            None,
        ),
        (
            "https://example.invalid/data/%252e%252e/xy/root_paths_baskets.root",
            None,
        ),
        (
            "https://example.invalid/../../xy/root_paths_baskets.root",
            None,
        ),
        // Tabs, which HTTP clients drop, leaving `..`.
        (
            "https://example.invalid/data/.\t./.\t./etc/root_paths_baskets.root",
            None,
        ),
        // A `#`, which XRootD sends as part of the path, and a `;`.
        (
            "root://example.invalid//data/x.root#/../../../etc/passwd",
            None,
        ),
        (
            "https://example.invalid/data/..;/xyz/root_paths_baskets.root",
            None,
        ),
    ] {
        let tree = tree_naming(&dir.0.join("trees/t.root"), name);
        let e = read_x(options.clone(), &tree).expect_err(name);
        let name = padded(name);
        let error = match resolved {
            Some(resolved) => format!(
                "`{resolved}` (named `{name}`) does not start with a URL prefix that \
                 `ReadOptions::other_files` allows (`https://example.invalid/data`): add \
                 one with `OtherFiles::url_prefix` (in column `x`, in key `paths`)"
            ),
            None => escaped_error(&name, &name),
        };
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(e.to_string(), error);
    }
}

/// A tree read by URL names its baskets' file with `..`, and a local tree
/// names it by URL: read over HTTP when a prefix allows it, as a top-level
/// URL is, and refused when none does.
#[cfg(feature = "http")]
#[test]
fn urls_under_an_allowed_prefix_are_read() {
    let tree = std::fs::read(fixture().join("trees/root_paths.root")).expect("read");
    let other = std::fs::read(baskets()).expect("read");
    let dir = Scratch::new("http");
    let files = vec![
        ("trees/root_paths.root".to_owned(), tree),
        ("baskets/root_paths_baskets.root".to_owned(), other.clone()),
        // A second name, so that a URL of one of them has the parity of
        // the stored name, whatever the port.
        ("baskets/root_paths_baskets_.root".to_owned(), other),
    ];
    let server = support::server::Server::start(files);
    let tree_url = server.url("trees/root_paths.root");
    let prefix = server.url("baskets");
    let read = read_url;
    let allowed = || ReadOptions::new().other_files(OtherFiles::new().url_prefix(&prefix));
    assert_eq!(read(allowed(), &tree_url).expect("x"), want_x());
    let e = read(
        ReadOptions::new().other_files(OtherFiles::new().url_prefix(server.url("trees"))),
        &tree_url,
    )
    .expect_err("not under the prefix");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "`{prefix}/root_paths_baskets.root` (named `{}`) does not start with a URL \
             prefix that `ReadOptions::other_files` allows (`{}`): add one with \
             `OtherFiles::url_prefix` (in column `x`, in key `paths`)",
            stored(),
            server.url("trees")
        )
    );
    // A local tree naming its baskets' file by URL.
    let url = ["root_paths_baskets.root", "root_paths_baskets_.root"]
        .into_iter()
        .map(|n| format!("{prefix}/{n}"))
        .find(|u| (stored().len() - u.len()).is_multiple_of(2))
        .expect("one of even length");
    let tree = tree_naming(&dir.0.join("t.root"), &url);
    assert_eq!(read_x(allowed(), &tree).expect("x"), want_x());
    let e = read_x(ReadOptions::new(), &tree).expect_err("refused by default");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "`{}` is not next to this file: rhizoid reads the files a tree names from elsewhere only where \
             `ReadOptions::other_files` allows; allow its directory or URL prefix there \
             (in column `x`, in key `paths`)",
            padded(&url)
        )
    );
}

/// The file a tree names by URL is opened with the options of the tree's:
/// one that was not closed is recovered, or refused by a strict reader.
#[cfg(feature = "http")]
#[test]
fn a_file_named_by_url_is_opened_with_the_same_options() {
    let tree = std::fs::read(fixture().join("trees/root_paths.root")).expect("read");
    let mut cut = std::fs::read(baskets()).expect("read");
    cut.truncate(cut.len() - 1);
    let server = support::server::Server::start(vec![
        ("trees/root_paths.root".to_owned(), tree),
        ("baskets/root_paths_baskets.root".to_owned(), cut),
    ]);
    let url = server.url("trees/root_paths.root");
    let allowed =
        || ReadOptions::new().other_files(OtherFiles::new().url_prefix(server.url("baskets")));
    assert_eq!(read_url(allowed(), &url).expect("recovered"), want_x());
    let strict = allowed().strictness(rhizoid_io::Strictness::Strict);
    let e = read_url(strict, &url).expect_err("strict");
    assert_eq!(e.kind(), ErrorKind::Strict, "{e}");
}

/// `x` of the tree at `url`, read with `options`.
#[cfg(feature = "http")]
fn read_url(options: ReadOptions, url: &str) -> rhizoid_io::Result<Vec<i32>> {
    options
        .open_url(url)?
        .tree("paths")?
        .column::<i32>("x")?
        .read(..)
}

/// A name next to a tree read by URL that a server may read as another
/// path is refused, by default too; a space or a non-ASCII character in
/// one is sent escaped, and read.
#[cfg(feature = "http")]
#[test]
fn names_next_to_a_tree_read_by_url_are_checked() {
    let dir = Scratch::new("http-next-to");
    let mut files = Vec::new();
    // Trees whose name next to them a server may read as another path.
    let escapes = [
        plain("%2e%2e/%2e%2e/", "x.root"),
        plain("..\\..\\", "x.root"),
        plain(".\t./.\t./", "x.root"),
        plain("", "x.root?a"),
        plain("", "x.root#a"),
    ];
    for (i, name) in escapes.iter().enumerate() {
        let path = tree_named(&dir.0.join(format!("e{i}.root")), name);
        files.push((
            format!("trees/e{i}.root"),
            std::fs::read(path).expect("read"),
        ));
    }
    // Trees whose name next to them has a space, or a non-ASCII character:
    // asked for escaped, which is where the server has them.
    let spaced = [
        (plain("", "my baskets.root"), "my%20baskets.root"),
        (plain("", "bask\u{e9}ts.root"), "bask%C3%A9ts.root"),
    ];
    for (i, (name, encoded)) in spaced.iter().enumerate() {
        let path = tree_named(&dir.0.join(format!("s{i}.root")), name);
        files.push((
            format!("trees/s{i}.root"),
            std::fs::read(path).expect("read"),
        ));
        let (dirs, _) = name.rsplit_once('/').expect("directories");
        files.push((
            format!("trees/{dirs}/{encoded}"),
            std::fs::read(baskets()).expect("read"),
        ));
    }
    let server = support::server::Server::start(files);
    let read = read_url;
    let allowed =
        || ReadOptions::new().other_files(OtherFiles::new().url_prefix(server.url("baskets")));
    for (i, name) in escapes.iter().enumerate() {
        let url = server.url(&format!("trees/e{i}.root"));
        for options in [ReadOptions::new(), allowed()] {
            let e = read(options, &url).expect_err(name);
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
            assert_eq!(
                e.to_string(),
                format!(
                    "`{}/{name}` (named `{name}`) has a `%`, `;`, `#`, `\\`, `?` or control \
                     character, which a server may read as another path: rhizoid does not read it (in column `x`, in key `paths`)",
                    server.url("trees")
                )
            );
        }
    }
    for i in 0..spaced.len() {
        let url = server.url(&format!("trees/s{i}.root"));
        assert_eq!(read(ReadOptions::new(), &url).expect("x"), want_x());
    }
}

/// With `RHIZOID_ROOT`, ROOT reads `x` of `tree` as `want`.
fn root_reads(tree: &Path, want: &[i32]) {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!(
            "TFile f(\"{}\"); auto t = f.Get<TTree>(\"paths\"); Int_t x; \
             t->SetBranchAddress(\"x\", &x); \
             for (Long64_t i = 0; i < t->GetEntries(); ++i) {{ t->GetEntry(i); printf(\"%d \", x); }}",
            tree.display()
        ))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stderr}");
    assert!(!stderr.contains("Error"), "{stderr}");
    let read: Vec<i32> = String::from_utf8_lossy(&run.stdout)
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    assert_eq!(read, want, "ROOT reads other values");
}

/// A merge and a compaction read a branch's other file as their
/// `ReadOptions` allow, and no other: a name with `..` is refused by
/// default, as reading refuses it. Allowed, its baskets are copied in: the
/// new file, alone in another directory, holds every value, and its branch
/// names no other file.
#[test]
fn merges_and_compactions_read_other_files_as_allowed() {
    let tree = fixture().join("trees/root_paths.root");
    let dir = Scratch::new("merged");
    let to = dir.0.join("out.root");
    let refused = format!(
        "`{}` is not next to this file: rhizoid reads the files a tree names from elsewhere only where \
         `ReadOptions::other_files` allows; allow its directory or URL prefix there \
         (in column `x`, in key `paths`, in file `{}`)",
        stored(),
        tree.display()
    );
    for e in [
        rhizoid_io::merge([&tree], &to).expect_err("refused"),
        rhizoid_io::compact(&tree, &to).expect_err("refused"),
    ] {
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(e.to_string(), refused);
    }
    assert!(!to.exists());
    let allowed =
        || ReadOptions::new().other_files(OtherFiles::new().directory(fixture().join("baskets")));
    let merged = dir.0.join("merged.root");
    MergeOptions::new()
        .read(allowed())
        .merge([&tree, &tree], &merged)
        .expect("merged");
    let compacted = dir.0.join("compacted.root");
    CompactOptions::new()
        .read(allowed())
        .compact(&tree, &compacted)
        .expect("compacted");
    for (path, times) in [(&merged, 2), (&compacted, 1)] {
        let file = File::open(path).expect("open");
        assert!(file.check().expect("check").is_ok());
        let object = format!("{:?}", file.get_dyn("paths").expect("tree"));
        assert!(!object.contains("root_paths_baskets"), "{object}");
        let tree = file.tree("paths").expect("tree");
        let x = tree.column::<i32>("x").expect("x");
        assert_eq!(x.read(..).expect("x"), want_x().repeat(times));
    }
    root_reads(&compacted, &want_x());
    root_reads(&merged, &want_x().repeat(2));
}
