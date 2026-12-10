//! The corpus the tests read beyond `tests/data`: scikit-hep-testdata's
//! files in the folder `RHIZOID_CORPUS` names (`tests/cross/fetch_corpus.py`
//! fetches them), or, for the comparisons with uproot, the remote files of
//! the list `RHIZOID_CORPUS_LIST` names (or the share of it
//! `RHIZOID_CORPUS_SHARD` says).
//!
//! A test skips what is not there, so that `cargo test` runs without the
//! corpus. With `RHIZOID_CORPUS_REQUIRED` set (CI sets it where it fetched
//! the corpus), nothing may be skipped that way: a test fails if the corpus
//! or the oracle is not named, if a file it reads is missing, if it
//! compared no file though some hold what it compares, or if the network
//! failed for more than one file and [`MAX_SKIPPED_PERCENT`] percent of
//! them ([`check_compared`]).
#![allow(dead_code, reason = "each test file uses part of it")]

use std::path::{Path, PathBuf};

#[path = "shares.rs"]
mod shares;
pub(crate) use shares::Part;

/// The most files of a comparison, in percent, that may be left out
/// because the network failed (remote files only), when the corpus is
/// required: a few servers down is the network's doing, more is a broken
/// test or list.
pub(crate) const MAX_SKIPPED_PERCENT: usize = 25;

/// Whether the corpus must be there: `RHIZOID_CORPUS_REQUIRED` is set.
pub(crate) fn required() -> bool {
    std::env::var_os("RHIZOID_CORPUS_REQUIRED").is_some()
}

/// The value of `var`; `None` if unset, which is a failure when the
/// corpus is required.
fn needed(var: &str) -> Option<String> {
    let value = std::env::var(var).ok();
    assert!(
        value.is_some() || !required(),
        "RHIZOID_CORPUS_REQUIRED is set but {var} is not: set it, or unset \
         RHIZOID_CORPUS_REQUIRED to skip this test"
    );
    value
}

/// The corpus folder, `RHIZOID_CORPUS`.
pub(crate) fn dir() -> Option<PathBuf> {
    needed("RHIZOID_CORPUS").map(PathBuf::from)
}

/// The Python with uproot that comparisons run, `RHIZOID_ORACLE_PYTHON`.
pub(crate) fn oracle_python() -> Option<String> {
    needed("RHIZOID_ORACLE_PYTHON")
}

/// `name` in the corpus: in the first of its `folders` that holds it, else
/// at its top. `None` without a corpus, or if it is not there; when the
/// corpus is required, either is a failure.
pub(crate) fn file(name: &str, folders: &[&str]) -> Option<PathBuf> {
    let dir = dir()?;
    let found = folders
        .iter()
        .map(|f| dir.join(f).join(name))
        .chain([dir.join(name)])
        .find(|p| p.exists());
    assert!(
        found.is_some() || !required(),
        "{name} is not in RHIZOID_CORPUS ({}), which RHIZOID_CORPUS_REQUIRED requires: \
         fetch it with tests/cross/fetch_corpus.py",
        dir.display()
    );
    found
}

/// The `.root` files at the top of the corpus, sorted; `None` without a
/// corpus. When the corpus is required, it must hold some.
pub(crate) fn root_files() -> Option<Vec<PathBuf>> {
    let dir = dir()?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| unreachable!("RHIZOID_CORPUS {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "root"))
        .collect();
    files.sort();
    assert!(
        !files.is_empty() || !required(),
        "RHIZOID_CORPUS ({}) holds no .root file, and RHIZOID_CORPUS_REQUIRED is set: \
         fetch the corpus with tests/cross/fetch_corpus.py",
        dir.display()
    );
    Some(files)
}

/// The URLs of the list `RHIZOID_CORPUS_LIST` names, as
/// `tools/real-files.txt` lists them, with the part of each to compare.
/// `None` if it is not set. With `RHIZOID_CORPUS_SHARD=I/N`, only the I-th
/// of N shares of them, balanced by the comparison's seconds, as the
/// survey's `--shard` takes them by its own (shares.rs).
pub(crate) fn list() -> Option<Vec<(String, Part)>> {
    let list = std::env::var("RHIZOID_CORPUS_LIST").ok()?;
    let text = std::fs::read_to_string(&list)
        .unwrap_or_else(|e| unreachable!("RHIZOID_CORPUS_LIST {list}: {e}"));
    let files = shares::parse(&list, &text).unwrap_or_else(|e| unreachable!("{e}"));
    let share = std::env::var("RHIZOID_CORPUS_SHARD").map_or(Ok((1, 1)), |s| shares::share(&s));
    let share = share.unwrap_or_else(|e| unreachable!("RHIZOID_CORPUS_SHARD: {e}"));
    let mine = shares::assign(&files, |f| f.uproot, share)
        .unwrap_or_else(|e| unreachable!("RHIZOID_CORPUS_SHARD: {e}"));
    Some(mine.into_iter().map(|(f, part)| (f.url, part)).collect())
}

/// What the oracle script `script` (in `tests/cross`) prints, run by
/// `python` with `args`, the file first: its output, or, if it failed,
/// what it printed on failing.
///
/// With `RHIZOID_ORACLE_CACHE` naming a folder, the output for a remote
/// file is kept there, and given again without running uproot: it depends
/// only on the script (and `uproot_leaves_parts.py`, which it imports),
/// its arguments (the URL, how many entries, what is read) and
/// `RHIZOID_ORACLE_MEMORY_MB`, which name it, and on uproot's version,
/// which the folder is for (the nightly keys its cache by
/// `hashFiles('tests/cross/requirements*.txt', 'tests/cross/uproot_leaves*.py')`).
/// An output that holds an error that may not come again is not kept
/// ([`lasting`]): a branch past the memory limit, the network's, or one of
/// a kind not known to come again from the same bytes.
#[expect(clippy::print_stderr, reason = "says an answer could not be kept")]
pub(crate) fn oracle(python: &str, script: &str, args: &[String]) -> Result<String, String> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/cross")
        .join(script);
    let remote = args.first().is_some_and(|f| f.contains("://"));
    let kept = std::env::var_os("RHIZOID_ORACLE_CACHE")
        .filter(|_| remote)
        .map(|dir| PathBuf::from(dir).join(format!("{:016x}.tsv", oracle_key(&script, args))));
    if let Some(out) = kept.as_ref().and_then(|k| std::fs::read_to_string(k).ok()) {
        return Ok(out);
    }
    let run = std::process::Command::new(python)
        .arg(&script)
        .args(args)
        .output()
        .unwrap_or_else(|e| unreachable!("run {python} {}: {e}", script.display()));
    let out = String::from_utf8_lossy(&run.stdout).into_owned();
    if !run.status.success() {
        return Err(String::from_utf8_lossy(&run.stderr).into_owned());
    }
    if let Some(kept) = kept.filter(|_| lasting(&out)) {
        // Whole or not at all: a job cancelled while writing keeps nothing.
        let part = kept.with_extension("part");
        let keep = kept
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&part, &out))
            .and_then(|()| std::fs::rename(&part, &kept));
        if let Err(e) = keep {
            eprintln!(
                "warning: cannot keep uproot's answer in {}: {e}",
                kept.display()
            );
        }
    }
    Ok(out)
}

/// Whether the oracle's output `out` would be the same run again: each
/// branch uproot could not read (`TREE  BRANCH  error  MESSAGE`) failed
/// with an error of uproot's reading of the bytes, not of the network,
/// nor of the memory limit (`MemoryLimit`, given for a branch whose
/// process the system killed too).
pub(crate) fn lasting(out: &str) -> bool {
    /// The errors that the same bytes give again.
    const LASTING: &[&str] = &[
        // uproot's own checks of what it reads (CMS AOD of 2010).
        "AssertionError",
        "DeserializationError",
        "KeyError",
        "NotImplementedError",
        "UnknownInterpretation",
        "ValueError",
        "TypeError",
    ];
    out.lines().all(|line| {
        let mut columns = line.split('\t').skip(2);
        if columns.next() != Some("error") {
            return true;
        }
        let why = columns.next().unwrap_or_default();
        let kind = why.split(':').next().unwrap_or_default();
        LASTING.contains(&kind) && !uproot_network(why)
    })
}

/// What names an oracle's output: a hash of its script, the module of
/// parts it imports, `RHIZOID_ORACLE_MEMORY_MB` and its arguments, the
/// same from build to build.
fn oracle_key(script: &Path, args: &[String]) -> u64 {
    let read = |path: &Path| {
        std::fs::read(path)
            .unwrap_or_else(|e| unreachable!("oracle script {}: {e}", path.display()))
    };
    let code = read(script);
    let parts_code = read(&script.with_file_name("uproot_leaves_parts.py"));
    let limit = std::env::var("RHIZOID_ORACLE_MEMORY_MB").unwrap_or_default();
    key([code.as_slice(), parts_code.as_slice(), limit.as_bytes()]
        .into_iter()
        .chain(args.iter().map(String::as_bytes)))
}

/// A 64-bit FNV-1a hash of `parts`, each after its length: `ab`,`c` is
/// not `a`,`bc`.
fn key<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> u64 {
    let mut bytes = Vec::new();
    for part in parts {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part);
    }
    shares::fnv1a(&[&bytes])
}

/// Whether what uproot printed on failing is the network's doing.
pub(crate) fn uproot_network(why: &str) -> bool {
    [
        "OSError",
        "XRootD",
        "timed out",
        "Timeout",
        "Connection",
        "ServerError",
        "HTTP",
    ]
    .iter()
    .any(|w| why.contains(w))
}

/// Fails when the corpus is required and a comparison that went through
/// `files` files compared none of them, though some hold what it compares
/// (`holding`, of those it reached) or the network failed for some
/// (`skipped`, with why: they may hold it); or when the network failed
/// for more than one file and more than [`MAX_SKIPPED_PERCENT`] percent
/// of them. A share of the list that holds none of what a test compares
/// passes it with none compared.
pub(crate) fn check_compared(files: usize, holding: usize, compared: usize, skipped: &[String]) {
    if !required() {
        return;
    }
    assert!(
        !compared_too_little(files, holding, compared, skipped.len()),
        "compared {compared} of the {files} files ({holding} reached hold what it compares), \
         and RHIZOID_CORPUS_REQUIRED is set: the network failed for {}, more than the \
         {MAX_SKIPPED_PERCENT}% allowed, or for all it could compare: {skipped:#?}",
        skipped.len()
    );
}

/// [`check_compared`]'s rule.
fn compared_too_little(files: usize, holding: usize, compared: usize, skipped: usize) -> bool {
    let none = compared == 0 && (holding > 0 || skipped > 0);
    let too_many = skipped > 1 && skipped * 100 > files * MAX_SKIPPED_PERCENT;
    none || too_many
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_tell_parts_apart() {
        let k = |parts: [&str; 2]| key(parts.map(str::as_bytes));
        assert_ne!(k(["ab", "c"]), k(["a", "bc"]));
        assert_eq!(k(["ab", "c"]), k(["ab", "c"]));
    }

    /// An answer is kept only if every error in it comes again.
    #[test]
    fn answers_with_passing_errors_are_not_kept() {
        let ok = "t\ta\tcounts\t1\nt\ta\tleaves\t5\n";
        assert!(lasting(ok));
        let lasting_error = "t\tb\terror\tNotImplementedError: memberwise serialization\n";
        assert!(lasting(&format!("{ok}{lasting_error}")));
        for passing in [
            "MemoryLimit: more than 3000 MB",
            "OSError: XRootD error: [ERROR] Operation expired",
            "ValueError: Connection reset by peer",
            "RuntimeError: something new",
        ] {
            assert!(
                !lasting(&format!("{ok}t\tc\terror\t{passing}\n")),
                "{passing}"
            );
        }
    }

    #[test]
    fn comparisons_that_compared_too_little_fail() {
        // A share of no RNTuple, for the RNTuples' test: nothing to compare.
        assert!(!compared_too_little(3, 0, 0, 0));
        // The network failed for the only file, or all those that hold
        // what is compared.
        assert!(compared_too_little(1, 0, 0, 1));
        assert!(compared_too_little(3, 2, 0, 1));
        // One file left out of three is the network's doing.
        assert!(!compared_too_little(3, 2, 2, 1));
        // Two of four is too many.
        assert!(compared_too_little(4, 2, 2, 2));
        assert!(!compared_too_little(8, 6, 6, 2));
    }
}
