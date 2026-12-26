//! The `rhizoid` command, run as a user runs it: every subcommand on the
//! fixtures, its output, its exit status, and its errors.

use rhizoid_io::{FileWriter, UpdateOptions, WriteOptions};
use std::path::PathBuf;
use std::process::Command;

fn data(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rhizoid-io/tests/data")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Runs `rhizoid` with `args`: (success, stdout, stderr).
fn rhizoid(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rhizoid"))
        .args(args)
        .output()
        .expect("run rhizoid");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Runs a command that must succeed; its stdout.
fn ok(args: &[&str]) -> String {
    let (success, stdout, stderr) = rhizoid(args);
    assert!(success, "rhizoid {args:?} failed: {stderr}");
    stdout
}

/// Runs a command that must fail; its stderr.
fn fails(args: &[&str]) -> String {
    let (success, stdout, stderr) = rhizoid(args);
    assert!(!success, "rhizoid {args:?} succeeded: {stdout}");
    stderr
}

#[test]
fn ls_lists_keys_directories_and_details() {
    let dirs = data("root_dirs.root");
    let top = ok(&["ls", &dirs]);
    assert!(top.contains("n;1") && top.contains("TNamed"), "{top}");
    assert!(top.contains("a;1") && top.contains("TDirectory"), "{top}");
    assert!(!top.contains("in a/b"), "not recursive: {top}");
    let all = ok(&["ls", "-r", &dirs]);
    assert!(all.contains("in a/b"), "{all}");
    let sub = ok(&["ls", "-l", &format!("{dirs}:a/b")]);
    assert!(
        sub.contains("n;1") && sub.contains("0x"),
        "offsets in long form: {sub}"
    );
    assert!(!sub.contains("TDirectory"), "{sub}");
}

#[test]
fn check_and_header_describe_a_file() {
    let tree = data("root_tree.root");
    let check = ok(&["check", &tree]);
    assert!(
        check.contains("records") && check.trim_end().ends_with("OK"),
        "{check}"
    );
    let header = ok(&["header", &tree]);
    assert!(
        header.contains("version") && header.contains("64200"),
        "{header}"
    );
    assert!(header.contains("compression"), "{header}");
}

#[test]
fn dump_prints_members() {
    let n = ok(&["dump", &format!("{}:a/b/n", data("root_dirs.root"))]);
    assert!(n.starts_with("TNamed"), "{n}");
    assert!(n.contains("fTitle: \"in a/b\""), "{n}");
    let full = ok(&[
        "dump",
        "--full",
        &format!("{}:h1d", data("root_hists.root")),
    ]);
    assert!(full.contains("fEntries"), "{full}");
}

#[test]
fn tree_rntuple_and_scan_show_columns() {
    let tree = data("root_tree.root");
    let t = ok(&["tree", &format!("{tree}:t")]);
    assert!(t.contains("20 entries"), "{t}");
    for b in ["i32", "f64", "jag", "str"] {
        assert!(t.lines().any(|l| l.starts_with(b)), "branch {b}: {t}");
    }
    // Of two branches of one name, the second is listed as it reads.
    let twins = ok(&["tree", &format!("{}:t", data("root_split_bitset.root"))]);
    assert!(twins.contains("hits.BitsHit::fBits"), "{twins}");
    let nt = ok(&["rntuple", &format!("{}:t", data("root_ntuple.root"))]);
    assert!(
        nt.contains("format 1.1.0.2") && nt.contains("std::int32_t"),
        "{nt}"
    );
    let scan = ok(&["scan", &format!("{tree}:t"), "-b", "i32,jag,str", "-n", "2"]);
    assert!(
        scan.contains("-100000") && scan.contains("\"entry 1\""),
        "{scan}"
    );
    assert_eq!(scan.lines().count(), 3, "a header and two entries: {scan}");
    let window = ok(&[
        "scan",
        &format!("{}:t", data("root_ntuple.root")),
        "-b",
        "f64",
        "-s",
        "3",
        "-n",
        "2",
    ]);
    assert!(window.contains("0.75"), "entry 3 is 0.75: {window}");
    // Nested fields: records, lists, variants.
    let nested = ok(&[
        "scan",
        &format!("{}:nt", data("root_ntuple_types.root")),
        "-b",
        "point,vs,var",
        "-s",
        "1",
        "-n",
        "1",
    ]);
    assert!(
        nested.contains("0.5") && nested.contains("s1") && nested.contains("v1"),
        "{nested}"
    );
}

#[test]
fn streamers_lists_class_descriptions() {
    let all = ok(&["streamers", &data("root_hists.root")]);
    assert!(all.contains("TH1D") && all.contains("TAxis"), "{all}");
    let one = ok(&["streamers", &data("root_hists.root"), "-c", "TNamed"]);
    assert!(one.contains("fName") && !one.contains("TH1D"), "{one}");
}

#[test]
fn new_writes_a_valid_empty_file() {
    let dir = std::env::temp_dir().join(format!("rhizoid-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let path = dir.join("empty.root").to_string_lossy().into_owned();
    ok(&["new", &path]);
    assert!(ok(&["check", &path]).trim_end().ends_with("OK"));
    assert_eq!(ok(&["ls", &path]).trim(), "");
    std::fs::remove_dir_all(&dir).ok();
}

/// A file that was not closed fails its check, which says why and not "OK",
/// though no record in it is damaged.
#[test]
fn check_fails_on_a_file_that_was_not_closed() {
    let path =
        std::env::temp_dir().join(format!("rhizoid-cli-unclosed-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("n", &rhizoid_io::objects::Named::new("n", "kept"))
        .expect("put");
    drop(f);
    let (success, said, _) = rhizoid(&["check", &path.to_string_lossy()]);
    std::fs::remove_file(&path).ok();
    assert!(!success, "{said}");
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 2, "{said}");
    assert!(lines[0].contains(" records ("), "{said}");
    assert_eq!(
        lines[1],
        "error: file was not closed or is truncated (the directory has no key list); \
         recovered 1 keys by walking the records"
    );
}

#[test]
fn compact_copies_a_file_without_its_gaps() {
    let dir = std::env::temp_dir().join(format!("rhizoid-cli-compact-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let from = dir.join("worn.root");
    let f = FileWriter::create(&from, WriteOptions::new()).expect("create");
    f.put("a", &rhizoid_io::objects::Named::new("a", "kept"))
        .expect("create");
    f.finish().expect("create");
    for i in 0..10 {
        let f = FileWriter::update(&from, UpdateOptions::new()).expect("update");
        f.put(
            "b",
            &rhizoid_io::objects::Named::new("b", format!("draft {i}")),
        )
        .expect("update");
        f.finish().expect("update");
    }
    let (from, to) = (
        from.to_string_lossy().into_owned(),
        dir.join("small.root").to_string_lossy().into_owned(),
    );
    let said = ok(&["compact", &from, &to]);
    assert!(
        said.starts_with("wrote ") && said.contains(" bytes, from "),
        "{said}"
    );
    let check = ok(&["check", &to]);
    assert!(
        check.contains("0 gaps") && check.trim_end().ends_with("OK"),
        "{check}"
    );
    assert_eq!(ok(&["ls", &to]), ok(&["ls", &from]));

    let itself = fails(&["compact", &from, &from]);
    assert!(itself.contains("not into itself"), "{itself}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn errors_name_what_went_wrong_once() {
    let missing = fails(&["ls", &data("nothing.root")]);
    assert!(missing.starts_with("rhizoid: cannot open"), "{missing}");
    // The cause is told once, not repeated by the error chain.
    let os = missing
        .trim_end()
        .rsplit(": ")
        .next()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(missing.matches(&os).count(), 1, "{missing}");

    let not_root = fails(&["check", &data("root_hists.txt")]);
    assert!(not_root.contains("not a ROOT file"), "{not_root}");

    let key = fails(&["dump", &format!("{}:nothing", data("root_dirs.root"))]);
    assert!(
        key.contains("no key `nothing` in the top directory"),
        "{key}"
    );
    let nested = fails(&["dump", &format!("{}:a/b/nothing", data("root_dirs.root"))]);
    assert!(nested.contains("in directory `a/b`"), "{nested}");

    let (success, _, usage) = rhizoid(&["frobnicate"]);
    assert!(!success && usage.contains("Usage"), "{usage}");
}

/// A target of a scheme of letters, digits and `+` before `://` is a URL;
/// one of no scheme, or of other characters, a local path.
#[test]
fn urls_are_told_from_paths_by_their_scheme() {
    assert_eq!(
        fails(&["ls", "gs://bucket/run.root"]),
        "rhizoid: \"gs://bucket/run.root\": object stores are read by the \
         `rhizoid-object-store` crate (`Runtime::start`, `ObjectStoreSource::from_url`, \
         then `File::from_source`)\n"
    );
    assert_eq!(
        fails(&["ls", "svn+ssh://host/run.root"]),
        "rhizoid: not a URL rhizoid can open (file, http, https, dav, davs, root, roots, dcap, \
         gsidcap): \"svn+ssh://host/run.root\"\n"
    );
    for path in ["://run.root", "my dir://run.root"] {
        let said = fails(&["ls", path]);
        assert!(
            said.starts_with(&format!("rhizoid: cannot open `{path}`: ")),
            "{said}"
        );
    }
}

/// The commands that take local paths alone say so of a URL, and what to do.
#[test]
fn a_url_where_a_path_is_taken_says_what_to_do() {
    let url = "https://host.example/run.root";
    let here = data("root_dirs.root");
    let to = std::env::temp_dir().join(format!("rhizoid-cli-url-{}.root", std::process::id()));
    let to = to.to_string_lossy();
    let new = fails(&["new", url]);
    assert!(new.contains("a URL is not a path"), "{new}");
    assert!(
        new.ends_with("rhizoid: from the command line, write a local file, then copy it there\n"),
        "{new}"
    );
    for args in [["compact", url, &to], ["merge", &to, url]] {
        let said = fails(&args);
        assert!(
            said.ends_with(
                "a URL is not a path: `merge` and `compact` read local files: copy it here first\n"
            ),
            "{said}"
        );
    }
    for args in [["compact", &here, url], ["merge", url, &here]] {
        let said = fails(&args);
        assert!(said.contains("write it here, then copy it there"), "{said}");
    }
    assert!(!std::path::Path::new(&*to).exists());
}

/// A directory that lists itself ends the listing with an error.
#[test]
fn directories_inside_themselves_end_the_listing() {
    let path = std::env::temp_dir().join(format!("rhizoid-cli-self-{}.root", std::process::id()));
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.mkdir("d")
        .expect("write")
        .put("x", &rhizoid_io::objects::StringObject::new("in d"))
        .expect("write");
    f.finish().expect("write");
    let offset = {
        let file = rhizoid_io::File::open(&path, rhizoid_io::ReadOptions::new()).expect("open");
        let key = file.keys().next().expect("d");
        usize::try_from(key.offset().get()).expect("small")
    };
    let mut bytes = std::fs::read(&path).expect("read");
    let be = |b: &[u8], at: usize, n: usize| {
        b[at..at + n]
            .iter()
            .fold(0, |v, &x| v << 8 | usize::from(x))
    };
    // A directory record's key list: its size, then, past fNbytesName,
    // fSeekDir and fSeekParent, where it is.
    let keys = |b: &[u8], record: usize| {
        let wide = be(b, record, 2) > 1000;
        let at = record + 18 + if wide { 16 } else { 8 };
        (record + 10, at, if wide { 8 } else { 4 })
    };
    let root = be(&bytes, 8, 4) + be(&bytes, 28, 4);
    let sub = offset + be(&bytes, offset + 14, 2);
    let ((size, at, n), (to_size, to, m)) = (keys(&bytes, root), keys(&bytes, sub));
    assert_eq!(n, m);
    bytes.copy_within(size..size + 4, to_size);
    bytes.copy_within(at..at + n, to);
    std::fs::write(&path, bytes).expect("write");
    let shown = path.display().to_string();
    let error = fails(&["ls", "-r", &shown]);
    // Nor does copying the file follow the directory for ever.
    let copy = format!("{shown}.compact");
    let compact = fails(&["compact", &shown, &copy]);
    std::fs::remove_file(&path).expect("remove");
    std::fs::remove_file(&copy).ok();
    assert!(error.contains("contains itself"), "{error}");
    assert!(compact.contains("itself"), "{compact}");
}

#[test]
fn merge_makes_one_tree_of_several() {
    let dir = std::env::temp_dir().join(format!("rhizoid-cli-merge-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = |name: &str| dir.join(name).display().to_string();
    for (name, title) in [("a.root", "one"), ("b.root", "two")] {
        let f = FileWriter::create(path(name), WriteOptions::new()).expect("write");
        f.put_tree(
            "t",
            [("x", vec![1, 2, 3].into())],
            rhizoid_io::TreeOptions::new(),
        )
        .expect("write");
        f.put("n", &rhizoid_io::objects::Named::new("n", title))
            .expect("write");
        f.finish().expect("write");
    }
    let (a, b, to) = (path("a.root"), path("b.root"), path("out.root"));
    let said = fails(&["merge", &to, &a, &b]);
    assert!(said.contains("there") || said.contains("before"), "{said}");
    let said = ok(&["merge", "--repeated", "cycles", &to, &a, &b]);
    assert!(said.contains("from 2 files"), "{said}");
    let file = rhizoid_io::File::open(&to, rhizoid_io::ReadOptions::new()).expect("open");
    assert_eq!(file.tree("t").expect("tree").len(), 6);
    assert!(file.contains("n;1") && file.contains("n;2"));
    std::fs::remove_dir_all(&dir).ok();
}

/// What a listing says to ask for is what reads; objects show their class,
/// with the members of their bases.
#[test]
fn listings_say_how_columns_read() {
    let unread = data("root_unread.root");
    let tree = ok(&["tree", &format!("{unread}:objects")]);
    assert!(
        tree.contains("i32 (counts), or Value (its UnreadTrack items)"),
        "{tree}"
    );
    assert!(
        tree.contains("Value (TLorentzVector of each item)"),
        "{tree}"
    );
    let split = ok(&["tree", &format!("{unread}:boxes_split")]);
    assert!(
        split.contains("Value (UnreadBox), or its 18 sub-branches"),
        "{split}"
    );
    let scan = ok(&["scan", &format!("{unread}:objects"), "-b", "tracks.fHit"]);
    assert!(
        scan.contains("[UnreadSubHit{fId: 100, fE: 0, fW: -1}]"),
        "{scan}"
    );
    assert!(
        scan.contains("[UnreadHit{fId: 200, fE: 0}, null]"),
        "{scan}"
    );

    let types = data("root_ntuple_types.root");
    let fields = ok(&["rntuple", &format!("{types}:nt")]);
    let line = |path: &str| {
        fields
            .lines()
            .find(|l| l.starts_with(&format!("{path} ")))
            .map(str::to_owned)
    };
    let var = line("var._0").expect("var._0");
    assert!(var.ends_with("Vec<i32>"), "{var}");
    let x = line("var._2.x").expect("var._2.x");
    assert!(x.ends_with("Vec<f32>"), "{x}");
}

/// `scan` of every top-level branch leaves out those that hold none of the
/// tree's entries (switched off when it was copied); named, one is refused.
#[test]
fn scan_leaves_out_branches_switched_off() {
    let copy = data("root_switched_off.root");
    let scan = ok(&["scan", &format!("{copy}:copy"), "-n", "2"]);
    assert!(scan.contains("both"), "{scan}");
    let off = fails(&["scan", &format!("{copy}:copy"), "-b", "v.fZ"]);
    assert!(off.contains("none of the tree's 5 entries"), "{off}");
}

/// `--other-files` says where else the files a tree names may be read
/// from: without it, a branch whose baskets are named with `..` is refused;
/// with the directory, it reads, and `compact` copies those baskets in.
#[test]
fn other_files_allow_baskets_named_elsewhere() {
    let tree = data("paths/trees/root_paths.root");
    let baskets = data("paths/baskets");
    let target = format!("{tree}:paths");
    let scan = ["scan", target.as_str(), "-b", "x", "-n", "2"];
    // The name the tree gives, from its directory.
    let named = format!("{}../baskets/root_paths_baskets.root", "./".repeat(150));
    let refused = |context: &str| {
        format!(
            "`{named}` is not next to this file: rhizoid reads the files a tree names from \
             elsewhere only where `ReadOptions::other_files` allows; allow its directory or \
             URL prefix there (in column `x`, in key `paths`{context})\n\
             rhizoid: from the command line, allow a directory or a URL prefix with \
             `--other-files DIR_OR_URL`\n"
        )
    };
    assert_eq!(fails(&scan), format!("rhizoid: {}", refused("")));
    // A `file:` URL is a directory, given as a path.
    assert_eq!(
        fails(&["--other-files", "file:///data", "ls", tree.as_str()]),
        "rhizoid: `--other-files file:///data`: give a directory as a path (`/data`), \
         not as a URL\n"
    );
    let mut allowed = vec!["--other-files", baskets.as_str()];
    allowed.extend(scan);
    let out = ok(&allowed);
    assert!(out.contains("-11") && out.contains("-6"), "{out}");
    // The flag is the command's, after it too.
    let after = ok(&[
        "scan",
        target.as_str(),
        "-b",
        "x",
        "-n",
        "2",
        "--other-files",
        baskets.as_str(),
    ]);
    assert_eq!(after, out);

    let dir = std::env::temp_dir().join(format!("rhizoid-cli-other-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let to = dir.join("compacted.root");
    let to = to.to_string_lossy();
    let in_file = format!(", in file `{tree}`");
    assert_eq!(
        fails(&["compact", tree.as_str(), &to]),
        format!("rhizoid: {}", refused(&in_file))
    );
    ok(&[
        "compact",
        "--other-files",
        baskets.as_str(),
        tree.as_str(),
        &to,
    ]);
    // The copy holds those baskets: it reads with no place allowed.
    let copied = format!("{to}:paths");
    assert_eq!(ok(&["scan", &copied, "-b", "x", "-n", "2"]), out);
    let merged = dir.join("merged.root");
    let merged = merged.to_string_lossy();
    assert_eq!(
        fails(&["merge", &merged, tree.as_str()]),
        format!("rhizoid: cannot merge into {merged}: {}", refused(&in_file))
    );
    ok(&[
        "merge",
        "--other-files",
        baskets.as_str(),
        &merged,
        tree.as_str(),
    ]);
    let merged = format!("{merged}:paths");
    assert_eq!(ok(&["scan", &merged, "-b", "x", "-n", "2"]), out);
    std::fs::remove_dir_all(&dir).ok();
}

/// A `gsidcap://` file, or prefix of other files, takes the grid's
/// credentials from the environment, where libdcap finds them: a proxy a
/// variable names must be there.
#[test]
fn gsidcap_takes_the_grids_credentials() {
    let missing = std::env::temp_dir().join("rhizoid-cli-no-proxy");
    let expected = format!(
        "rhizoid: the grid's credentials in the environment: the proxy {} (X509_USER_PROXY) \
         does not exist: make one with voms-proxy-init or grid-proxy-init, or correct the \
         variable\n",
        missing.display()
    );
    let dirs = data("root_dirs.root");
    for args in [
        vec!["ls", "gsidcap://door.invalid/pnfs/run.root"],
        vec!["--other-files", "gsidcap://door.invalid/pnfs/", "ls", &dirs],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rhizoid"))
            .args(&args)
            .env("X509_USER_PROXY", &missing)
            .env_remove("X509_CERT_DIR")
            .output()
            .expect("run rhizoid");
        assert!(!out.status.success(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), expected, "{args:?}");
    }
}

/// A token file that a variable names must be there: an XRootD file, or
/// an XRootD prefix of other files given more than once, says so before
/// anything is read.
#[test]
fn xrootd_takes_the_grids_credentials() {
    let missing = std::env::temp_dir().join("rhizoid-cli-no-token");
    let expected = format!(
        "rhizoid: the grid's credentials in the environment: the token file {} \
         (BEARER_TOKEN_FILE) does not exist: correct BEARER_TOKEN_FILE, or unset it\n",
        missing.display()
    );
    let dirs = data("root_dirs.root");
    for args in [
        vec!["ls", "root://host.invalid//data/run.root"],
        vec!["--other-files", "root://host.invalid//data/", "ls", &dirs],
        // A directory, then an XRootD prefix: the prefix still counts.
        vec![
            "--other-files",
            "/nowhere",
            "--other-files",
            "root://host.invalid//data/",
            "ls",
            &dirs,
        ],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rhizoid"))
            .args(&args)
            .env("BEARER_TOKEN_FILE", &missing)
            .env_remove("BEARER_TOKEN")
            .output()
            .expect("run rhizoid");
        assert!(!out.status.success(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), expected, "{args:?}");
    }
}

/// An object past the limit on what is read is refused, saying how to allow
/// it, and copied when it is allowed.
#[test]
fn large_objects_are_read_when_allowed() {
    let from = data("root_shared_trees.root");
    let to = std::env::temp_dir().join(format!("rhizoid-cli-large-{}.root", std::process::id()));
    let to = to.to_string_lossy().into_owned();
    let said = fails(&["--max-object-bytes", "100", "compact", &from, &to]);
    assert!(said.contains("exceeds the 100-byte limit"), "{said}");
    assert!(
        said.contains("allow more with `--max-object-bytes BYTES`"),
        "{said}"
    );
    ok(&["compact", "--max-object-bytes", "100000000", &from, &to]);
    std::fs::remove_file(&to).ok();
}
