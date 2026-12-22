//! A folder of a test's own, removed when the test ends, failed or not.

use std::path::PathBuf;

/// A folder in the system's temporary one, named by a tag and the process
/// (each test binary is a process of its own, so tags need only differ
/// within a file). Removed on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    /// The folder of `tag`, made empty: a run that crashed may have left
    /// one of the same process number.
    pub(crate) fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }

    /// The path of `name` in the folder.
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}
