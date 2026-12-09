//! The corpus the tests read beyond `tests/data`: scikit-hep-testdata's
//! files in the folder `RHIZOID_CORPUS` names (`tests/cross/fetch_corpus.py`
//! fetches them), or, for the comparisons with uproot, the remote files of
//! the list `RHIZOID_CORPUS_LIST` names.
//!
//! A test skips what is not there, so that `cargo test` runs without the
//! corpus. With `RHIZOID_CORPUS_REQUIRED` set (CI sets it where it fetched
//! the corpus), nothing may be skipped that way: a test fails if the corpus
//! or the oracle is not named, if a file it reads is missing, if it
//! compared no file, or if the network failed for more than
//! [`MAX_SKIPPED_PERCENT`] percent of the files it compares.
#![allow(dead_code, reason = "each test file uses part of it")]

use std::path::PathBuf;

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
/// starting a comment. `None` if it is not set.
pub(crate) fn list() -> Option<Vec<String>> {
    let list = std::env::var("RHIZOID_CORPUS_LIST").ok()?;
    let text = std::fs::read_to_string(&list)
        .unwrap_or_else(|e| unreachable!("RHIZOID_CORPUS_LIST {list}: {e}"));
    Some(
        text.lines()
            .map(|l| l.split('#').next().unwrap_or_default().trim())
            .filter_map(|l| l.split_whitespace().last())
            .map(str::to_owned)
            .collect(),
    )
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
