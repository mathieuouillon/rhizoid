//! What the other tests left unpinned (found by mutation testing): a walk
//! that does not enter a directory inside itself, and objects read as rows
//! that keep their file's descriptions.

use std::path::{Path, PathBuf};

use rhizoid_io::{File, FileWriter, ReadOptions, Value, WriteOptions};

/// A folder of this test's own, made empty.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhizoid-survivors3-walk-{name}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// The key header at `at` of a file's bytes: its length is at byte 14.
fn key_header(bytes: &[u8], at: usize) -> Vec<u8> {
    let len = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
    bytes[at..at + len].to_vec()
}

/// A directory whose key list names, as its subdirectory, itself is
/// walked once: the walk does not go into it again, nor 256 deep.
#[test]
fn a_directory_inside_itself_is_walked_once() -> rhizoid_io::Result<()> {
    let dir = folder("itself");
    let path = dir.join("itself.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.mkdir("a/a")?;
    f.finish()?;

    let file = File::open(&path, ReadOptions::new())?;
    let outer = file.root().key("a", None).expect("a").offset();
    let inner = file
        .root()
        .subdir("a")?
        .key("a", None)
        .expect("a/a")
        .offset();
    let (outer, record) = (
        usize::try_from(outer.get()).expect("offset"),
        usize::try_from(inner.get()).expect("offset"),
    );
    let mut bytes = std::fs::read(&path)?;
    let outer = key_header(&bytes, outer);
    let inner = key_header(&bytes, record);
    assert_eq!(outer.len(), inner.len());
    // The key list of `a` holds the header of `a/a`: made the header of
    // `a`, it names `a` inside itself.
    let at = bytes
        .windows(inner.len())
        .enumerate()
        .filter(|&(i, w)| i != record && w == inner.as_slice())
        .map(|(i, _)| i)
        .next()
        .expect("the key list of `a`");
    bytes[at..at + outer.len()].copy_from_slice(&outer);
    std::fs::write(&path, &bytes)?;

    let file = File::open(&path, ReadOptions::new())?;
    let paths = file
        .root()
        .walk()
        .map(|d| d.map(|d| d.path().to_owned()))
        .collect::<rhizoid_io::Result<Vec<_>>>()?;
    assert_eq!(paths, ["", "a"]);
    Ok(())
}

/// An object read as a row's `Value` keeps the descriptions of its file:
/// it is written again to a file that has none of its class.
#[test]
fn objects_read_as_row_values_are_written_again() -> rhizoid_io::Result<()> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_user_tree.root");
    let tree = File::open(data, ReadOptions::new())?.tree("t")?;
    let (event,) = tree
        .rows_of::<(Value,)>(["event."])?
        .next()
        .expect("a row")?;
    let event = event.as_object().expect("an object");
    assert_eq!(event.class(), "UserEvent");

    let dir = folder("values");
    let path = dir.join("values.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.put("event", event)?;
    f.finish()?;
    let file = File::open(&path, ReadOptions::new())?;
    assert_eq!(
        file.root().key("event", None).expect("event").class_name(),
        "UserEvent"
    );
    Ok(())
}
