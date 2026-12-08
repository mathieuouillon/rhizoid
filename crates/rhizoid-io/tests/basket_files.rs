//! A branch that keeps its baskets in another file named by an absolute
//! path, a URL or a name with `..`: read only from the places
//! `ReadOptions::basket_files` allows. The fixture is ROOT's
//! (`tests/cross/root_paths.C`): `data/paths/trees/root_paths.root`, whose
//! `x` is in `data/paths/baskets/root_paths_baskets.root`, named
//! `./././…/../baskets/root_paths_baskets.root`. The tests put other names
//! of the same length in its place, in copies.

#[cfg(feature = "http")]
mod support;

use std::path::{Path, PathBuf};

use rhizoid_io::{BasketFiles, ErrorKind, ReadOptions};

/// The name ROOT stored, 134 bytes.
fn stored() -> String {
    format!("{}../baskets/root_paths_baskets.root", "./".repeat(50))
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/paths")
}

fn baskets() -> PathBuf {
    fixture().join("baskets/root_paths_baskets.root")
}

/// The values the macro wrote.
fn want_x() -> Vec<i32> {
    (0..1000).map(|e| 5 * e - 11).collect()
}

/// A directory of its own for test `name`, empty.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhizoid-basket-files-{name}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("dir");
    dir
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
    // A URL's doubled `/` is another URL.
    assert!(
        room.is_multiple_of(2) || !name.contains("://"),
        "`{name}`: an odd length"
    );
    let odd = if room.is_multiple_of(2) { "" } else { "/" };
    let out = format!("{head}{odd}{}{file}", "./".repeat(room / 2));
    assert_eq!(out.len(), want, "{out}");
    out
}

/// A copy of the tree's file at `at`, its `x` named `name` (padded).
fn tree_naming(at: &Path, name: &str) -> PathBuf {
    let bytes = std::fs::read(fixture().join("trees/root_paths.root")).expect("read");
    let (old, new) = (stored(), padded(name));
    let mut edited = bytes.clone();
    let mut found = 0;
    let mut i = 0;
    while let Some(p) = edited[i..]
        .windows(old.len())
        .position(|w| w == old.as_bytes())
    {
        edited[i + p..i + p + old.len()].copy_from_slice(new.as_bytes());
        i += p + old.len();
        found += 1;
    }
    assert_eq!(found, 1, "the name, stored once as is");
    std::fs::create_dir_all(at.parent().expect("a directory")).expect("dir");
    std::fs::write(at, &edited).expect("write");
    at.to_path_buf()
}

fn read_x(options: ReadOptions, tree: &Path) -> rhizoid_io::Result<Vec<i32>> {
    let file = options.open(tree)?;
    let tree = file.tree("paths")?;
    // `y` is in the tree's file, whatever `x`'s says.
    assert_eq!(
        tree.column::<f64>("y")?.read(..)?,
        (0..1000).map(|e| 0.25 * f64::from(e)).collect::<Vec<_>>()
    );
    tree.column::<i32>("x")?.read(..)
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
            "`{}` is not a name next to this file: rhizoid opens only those, \
             unless `ReadOptions::basket_files` allows the place it names (in column `x`, in key `paths`)",
            stored()
        )
    );
}

/// The directory the option names is read from, with `..` and absolute
/// paths, and the values are ROOT's.
#[test]
fn allowed_directories_are_read() {
    let tree = fixture().join("trees/root_paths.root");
    let allowed =
        ReadOptions::new().basket_files(BasketFiles::new().directory(fixture().join("baskets")));
    assert_eq!(read_x(allowed.clone(), &tree).expect("x"), want_x());
    // A directory above holds it too.
    let above = ReadOptions::new().basket_files(BasketFiles::new().directory(fixture()));
    assert_eq!(read_x(above, &tree).expect("x"), want_x());
    root_reads(&tree, &want_x());

    // An absolute path, in a temporary directory.
    let dir = scratch("absolute");
    let other = dir.join("abs").join("root_paths_baskets.root");
    std::fs::create_dir_all(other.parent().expect("dir")).expect("dir");
    std::fs::copy(baskets(), &other).expect("copy");
    let name = other.to_str().expect("utf-8").to_owned();
    let tree = tree_naming(&dir.join("trees/t.root"), &name);
    let options = ReadOptions::new().basket_files(BasketFiles::new().directory(dir.join("abs")));
    assert_eq!(read_x(options, &tree).expect("x"), want_x());
    root_reads(&tree, &want_x());
    std::fs::remove_dir_all(&dir).ok();
}

/// A file outside every allowed directory is refused, `..` and symbolic
/// links included, and the error names the path, the branch and the
/// option; a URL is refused when only directories are allowed.
#[test]
fn what_the_option_does_not_name_is_refused() {
    let dir = scratch("outside");
    let allowed = dir.join("allowed");
    let outside = dir.join("outside").join("root_paths_baskets.root");
    std::fs::create_dir_all(allowed.join("trees")).expect("dir");
    std::fs::create_dir_all(outside.parent().expect("dir")).expect("dir");
    std::fs::copy(baskets(), &outside).expect("copy");
    let options = || ReadOptions::new().basket_files(BasketFiles::new().directory(&allowed));
    let outside_text = outside.to_str().expect("utf-8");
    let refused = |name: &str, resolved: &str| {
        let tree = tree_naming(&allowed.join("trees/t.root"), name);
        let e = read_x(options(), &tree).expect_err("outside");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "`{resolved}` (named `{}`) is not in a directory that \
                 `ReadOptions::basket_files` allows (`{}`): add its directory with \
                 `BasketFiles::directory` (in column `x`, in key `paths`)",
                padded(name),
                allowed.display()
            )
        );
    };
    // `..` out of the allowed directory, relative to the tree's file and
    // in an absolute path.
    refused("../../outside/root_paths_baskets.root", outside_text);
    refused(
        &format!("{}/../outside/root_paths_baskets.root", allowed.display()),
        outside_text,
    );
    // Absolute, elsewhere.
    refused(outside_text, outside_text);
    // A link in the allowed directory to a file outside.
    #[cfg(unix)]
    {
        let link = allowed.join("link.root");
        std::os::unix::fs::symlink(&outside, &link).expect("link");
        let tree = tree_naming(&allowed.join("trees/t.root"), link.to_str().expect("utf-8"));
        let e = read_x(options(), &tree).expect_err("a link outside");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let real = std::fs::canonicalize(&outside).expect("real");
        assert_eq!(
            e.to_string(),
            format!(
                "`{}` (named `{}`), which is `{}`, is not in a directory that \
                 `ReadOptions::basket_files` allows (`{}`): add its directory with \
                 `BasketFiles::directory` (in column `x`, in key `paths`)",
                link.display(),
                padded(link.to_str().expect("utf-8")),
                real.display(),
                allowed.display()
            )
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
             `ReadOptions::basket_files` allows (none): add one with \
             `BasketFiles::url_prefix` (in column `x`, in key `paths`)",
            padded(url)
        )
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A URL is read only under a prefix the option names, ending at a `/`,
/// once its `..` are resolved; escaped dots and slashes are refused.
#[test]
fn urls_outside_the_prefixes_are_refused() {
    let dir = scratch("urls");
    let options = ReadOptions::new()
        .basket_files(BasketFiles::new().url_prefix("https://example.invalid/data"));
    let not_under = |resolved: &str, name: &str| {
        format!(
            "`{resolved}` (named `{name}`) does not start with a URL prefix that \
             `ReadOptions::basket_files` allows (`https://example.invalid/data`): add one \
             with `BasketFiles::url_prefix`"
        )
    };
    let escaped = |name: &str| {
        format!(
            "`{name}` holds an escaped `.`, `/` or `\\`, or a `..` above its root: \
             rhizoid does not read baskets from it"
        )
    };
    for (name, resolved) in [
        // Not at a `/`.
        (
            "https://example.invalid/database/root_paths_baskets.root",
            None,
        ),
        // Out of it by `..`.
        (
            "https://example.invalid/data/../xy/root_paths_baskets.root",
            Some("https://example.invalid/xy/root_paths_baskets.root"),
        ),
        // Escaped dots, and `..` above the root.
        (
            "https://example.invalid/data/%2E%2e/xy/root_paths_baskets.root",
            None,
        ),
        (
            "https://example.invalid/../../xy/root_paths_baskets.root",
            None,
        ),
    ] {
        let tree = tree_naming(&dir.join("trees/t.root"), name);
        let e = read_x(options.clone(), &tree).expect_err(name);
        let name = padded(name);
        let error = if name.contains("%2E") || name.contains("/../../") {
            escaped(&name)
        } else {
            // The `./` put in are resolved.
            let mut plain = name.clone();
            while plain.contains("/./") {
                plain = plain.replace("/./", "/");
            }
            not_under(resolved.unwrap_or(&plain), &name)
        };
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!("{error} (in column `x`, in key `paths`)")
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A tree read by URL names its baskets' file with `..`, and a local tree
/// names it by URL: read over HTTP when a prefix allows it, as a top-level
/// URL is, and refused when none does.
#[cfg(feature = "http")]
#[test]
fn urls_under_an_allowed_prefix_are_read() {
    use rhizoid_io::File;

    let other = std::fs::read(baskets()).expect("read");
    // Two names of the baskets' file, so that a URL of one of them has the
    // parity of the stored name, whatever the port.
    let server = support::server::Server::start(vec![
        (
            "trees/root_paths.root".to_owned(),
            std::fs::read(fixture().join("trees/root_paths.root")).expect("read"),
        ),
        ("baskets/root_paths_baskets.root".to_owned(), other.clone()),
        ("baskets/root_paths_baskets_.root".to_owned(), other),
    ]);
    let tree_url = server.url("trees/root_paths.root");
    let prefix = server.url("baskets");
    let read = |options: ReadOptions| -> rhizoid_io::Result<Vec<i32>> {
        options
            .open_url(&tree_url)?
            .tree("paths")?
            .column::<i32>("x")?
            .read(..)
    };
    let allowed = ReadOptions::new().basket_files(BasketFiles::new().url_prefix(&prefix));
    assert_eq!(read(allowed).expect("x"), want_x());
    let e =
        read(ReadOptions::new().basket_files(BasketFiles::new().url_prefix(server.url("trees"))))
            .expect_err("not under the prefix");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "`{prefix}/root_paths_baskets.root` (named `{}`) does not start with a URL \
             prefix that `ReadOptions::basket_files` allows (`{}`): add one with \
             `BasketFiles::url_prefix` (in column `x`, in key `paths`)",
            stored(),
            server.url("trees")
        )
    );
    // The same file, as a top-level URL, is read the same.
    assert!(File::open_url(&tree_url).is_ok());

    let dir = scratch("http");
    let url = ["root_paths_baskets.root", "root_paths_baskets_.root"]
        .into_iter()
        .map(|n| format!("{prefix}/{n}"))
        .find(|u| (stored().len() - u.len()).is_multiple_of(2))
        .expect("one of even length");
    let tree = tree_naming(&dir.join("t.root"), &url);
    let allowed = ReadOptions::new().basket_files(BasketFiles::new().url_prefix(&prefix));
    assert_eq!(read_x(allowed, &tree).expect("x"), want_x());
    let e = read_x(ReadOptions::new(), &tree).expect_err("refused by default");
    assert_eq!(
        e.to_string(),
        format!(
            "`{}` is not a name next to this file: rhizoid opens only those, unless \
             `ReadOptions::basket_files` allows the place it names (in column `x`, in key `paths`)",
            padded(&url)
        )
    );
    std::fs::remove_dir_all(&dir).ok();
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
    assert!(!stderr.contains("Error"), "{stderr}");
    let read: Vec<i32> = String::from_utf8_lossy(&run.stdout)
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    assert_eq!(read, want, "ROOT reads other values");
}
