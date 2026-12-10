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
//! compared no file, or if the network failed for more than
//! [`MAX_SKIPPED_PERCENT`] percent of the files it compares.
#![allow(dead_code, reason = "each test file uses part of it")]

use std::path::{Path, PathBuf};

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
/// `tools/real-files.txt` lists them: the URL last on each line, `#`
/// starting a comment. `None` if it is not set. With
/// `RHIZOID_CORPUS_SHARD=I/N`, only the I-th of N shares of them: the URLs
/// number 0, 1, 2… in the order listed, and URL `k` is in share
/// `k % N + 1`, as the survey's `--shard` takes them (examples/survey.rs).
pub(crate) fn list() -> Option<Vec<String>> {
    let list = std::env::var("RHIZOID_CORPUS_LIST").ok()?;
    let text = std::fs::read_to_string(&list)
        .unwrap_or_else(|e| unreachable!("RHIZOID_CORPUS_LIST {list}: {e}"));
    let (i, n) = shard();
    Some(
        text.lines()
            .map(|l| l.split('#').next().unwrap_or_default().trim())
            .filter_map(|l| l.split_whitespace().last())
            .enumerate()
            .filter(|(k, _)| k % n + 1 == i)
            .map(|(_, url)| url.to_owned())
            .collect(),
    )
}

/// The share `RHIZOID_CORPUS_SHARD` names, `I/N` (1 ≤ I ≤ N), as `(I, N)`;
/// `(1, 1)`, all of the list, if it is not set.
fn shard() -> (usize, usize) {
    let Ok(text) = std::env::var("RHIZOID_CORPUS_SHARD") else {
        return (1, 1);
    };
    let parsed = text
        .split_once('/')
        .and_then(|(i, n)| Some((i.parse::<usize>().ok()?, n.parse::<usize>().ok()?)));
    match parsed {
        Some((i, n)) if (1..=n).contains(&i) => (i, n),
        _ => unreachable!("RHIZOID_CORPUS_SHARD={text}: not `I/N` with 1 ≤ I ≤ N, as `1/8`"),
    }
}

/// What the oracle script `script` (in `tests/cross`) prints, run by
/// `python` with `args`, the file first: its output, or, if it failed,
/// what it printed on failing.
///
/// With `RHIZOID_ORACLE_CACHE` naming a folder, the output for a remote
/// file is kept there, and given again without running uproot: it depends
/// only on the script, its arguments (the URL, how many entries, what is
/// read) and `RHIZOID_ORACLE_MEMORY_MB`, which name it, and on uproot's
/// version, which the folder is for (the nightly keys its cache by
/// tests/cross/requirements.txt). An output that holds an error of the
/// network's is not kept.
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
    // `TREE  BRANCH  error  MESSAGE`: a branch uproot could not read.
    let network = out.lines().any(|line| {
        let mut columns = line.split('\t').skip(2);
        columns.next() == Some("error") && columns.next().is_some_and(uproot_network)
    });
    if let Some(kept) = kept.filter(|_| !network) {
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

/// What names an oracle's output: a 64-bit FNV-1a hash of its script, its
/// arguments and `RHIZOID_ORACLE_MEMORY_MB`, the same from build to build.
fn oracle_key(script: &Path, args: &[String]) -> u64 {
    let code = std::fs::read(script)
        .unwrap_or_else(|e| unreachable!("oracle script {}: {e}", script.display()));
    let limit = std::env::var("RHIZOID_ORACLE_MEMORY_MB").unwrap_or_default();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let parts = [code.as_slice(), limit.as_bytes()]
        .into_iter()
        .chain(args.iter().map(String::as_bytes));
    for part in parts {
        // Each part's length first: `ab`,`c` is not `a`,`bc`.
        for &byte in part.len().to_le_bytes().iter().chain(part) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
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

/// Fails when the corpus is required and a comparison of `files` files
/// compared none, or left out more than [`MAX_SKIPPED_PERCENT`] percent of
/// them because the network failed (`skipped`, with why).
pub(crate) fn check_compared(files: usize, compared: usize, skipped: &[String]) {
    if !required() {
        return;
    }
    assert!(
        compared > 0,
        "compared none of the {files} files, and RHIZOID_CORPUS_REQUIRED is set; left out \
         because the network failed: {skipped:#?}"
    );
    assert!(
        skipped.len() * 100 <= files * MAX_SKIPPED_PERCENT,
        "the network failed for {} of the {files} files, more than the \
         {MAX_SKIPPED_PERCENT}% RHIZOID_CORPUS_REQUIRED allows: {skipped:#?}",
        skipped.len()
    );
}
