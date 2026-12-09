//! A folder for `ACLiC` to compile the `tests/cross` macros in, one per
//! test: tests in one run, and runs from other checkouts at the same time,
//! never write the same library, and a test that ends leaves nothing
//! behind.

#![allow(dead_code, reason = "each test file uses part of it")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// An empty build folder under the system's temporary one, removed when
/// the test is done with it.
pub(crate) struct BuildDir(PathBuf);

impl BuildDir {
    /// A new folder, named for `test`, this process and a count, so no
    /// other test or run has it.
    pub(crate) fn new(test: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rhizoid-aclic-{test}-{}-{n}", std::process::id()));
        // In case a killed run of this process id left it.
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("ACLiC build folder");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// The statement that makes `ACLiC` build here, for `root -e`.
    pub(crate) fn set_build_dir(&self) -> String {
        format!("gSystem->SetBuildDir(\"{}\", true);", slashes(&self.0))
    }
}

impl Drop for BuildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A path for a C++ string in a ROOT command: `/` for Windows' `\`, which
/// C++ would read as an escape.
pub(crate) fn slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// What `tests/cross/user_classes.C`'s `user_{action}` prints with the
/// user classes' dictionary (`write`, `dump`, `tree_write`, `tree_dump`),
/// checking ROOT succeeded, did not warn or complain, and (reading) did not recover
/// the file.
pub(crate) fn user_classes(root: &str, build: &BuildDir, action: &str, file: &Path) -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/user_classes.C");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(build.set_build_dir())
        .arg("-e")
        .arg(format!(".L {}+", slashes(&script)))
        .arg("-e")
        .arg(format!("user_{action}(\"{}\");", slashes(file)))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "ROOT failed on {}: {stderr}",
        file.display()
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(
            !(line.contains("Error in <") || line.contains("Warning in <")),
            "ROOT complained reading {}: {line}",
            file.display()
        );
    }
    assert!(
        action.ends_with("write") || stdout.contains("FILE recovered 0"),
        "{stdout}"
    );
    let mut kept = String::new();
    for l in stdout.lines().filter(|l| !l.starts_with("Processing")) {
        kept.push_str(l);
        kept.push('\n');
    }
    kept
}
