//! The `rhizoid` command and the grid's credentials of XRootD: an XRootD
//! file, or prefix of other files, takes them from the environment, where
//! XRootD's own client finds them.

use std::path::PathBuf;
use std::process::Command;

fn data(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rhizoid-io/tests/data")
        .join(name)
        .to_string_lossy()
        .into_owned()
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
