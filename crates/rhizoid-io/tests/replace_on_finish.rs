//! `WriteOptions::replace_on_finish`: the file already at a path is as it was
//! until `finish` puts the new one in its place, and whenever that does not
//! happen (an error, an abort, a drop, a panic, another writer).

use std::path::{Path, PathBuf};

use rhizoid_io::io::MemorySink;
use rhizoid_io::objects::Named;
use rhizoid_io::{
    CompactOptions, ErrorKind, File, FileWriter, MergeOptions, ReadOptions, UpdateOptions,
    WriteOptions,
};

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-rof-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        // Errors name files by their full path without links.
        Self(dir.canonicalize().expect("dir"))
    }
    /// A path, and that of the new file written beside it.
    fn paths(&self, name: &str) -> (PathBuf, PathBuf) {
        (
            self.0.join(name),
            self.0.join(format!(".{name}.rhizoid-new")),
        )
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn options() -> WriteOptions {
    WriteOptions::new().replace_on_finish(true)
}

/// A file that holds one key, `key`.
fn write(path: &Path, key: &str, options: WriteOptions) -> rhizoid_io::Result<()> {
    let f = FileWriter::create(path, options)?;
    f.put(key, &Named::new(key, "t"))?;
    f.finish()
}

fn keys(path: &Path) -> Vec<String> {
    let file = File::open(path, ReadOptions::new()).expect("a file");
    assert_eq!(file.diagnostics(), []);
    file.keys().map(|k| k.name().to_owned()).collect()
}

/// The file there is untouched until `finish`, and then replaced; one that is
/// not there appears at `finish`, under its own name.
#[test]
fn a_file_is_replaced_by_finish_and_not_before() {
    let dir = Dir::new("finish");
    let (path, new) = dir.paths("f.root");
    for key in ["first", "second"] {
        let before = std::fs::read(&path).ok();
        let f = FileWriter::create(&path, options()).expect("create");
        f.put(key, &Named::new(key, "t")).expect("put");
        assert!(new.exists());
        // Windows' lock keeps readers out.
        if cfg!(unix) {
            assert_eq!(std::fs::read(&path).ok(), before);
        }
        f.finish().expect("finish");
        assert!(!new.exists());
        assert_eq!(keys(&path), [key]);
        let file = File::open(&path, ReadOptions::new()).expect("open");
        assert_eq!(file.name(), "f.root");
    }
    // Without the option, it is emptied at once.
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    assert!(!new.exists());
    f.abort().expect("abort");
    let file = File::open(&path, ReadOptions::new()).expect("recovered");
    assert_eq!(file.keys().count(), 0);
    // The option can be taken back.
    let f = FileWriter::create(&path, options().replace_on_finish(false)).expect("create");
    assert!(!new.exists());
    f.finish().expect("finish");
}

/// `abort` removes the new file, and says when it cannot.
#[test]
fn abort_leaves_the_file_as_it_was() {
    let dir = Dir::new("abort");
    let (path, new) = dir.paths("f.root");
    // Nothing there: nothing afterwards.
    let f = FileWriter::create(&path, options()).expect("create");
    f.abort().expect("abort");
    assert!(!new.exists() && !path.exists());

    write(&path, "good", options()).expect("write");
    let good = std::fs::read(&path).expect("read");
    let f = FileWriter::create(&path, options()).expect("create");
    f.put("bad", &Named::new("bad", "t")).expect("put");
    f.abort().expect("abort");
    assert!(!new.exists());
    assert_eq!(std::fs::read(&path).expect("read"), good);

    let f = FileWriter::create(&path, options()).expect("create");
    std::fs::remove_file(&new).expect("remove");
    let gone = std::fs::remove_file(&new).expect_err("not there");
    let e = f.abort().expect_err("nothing to remove");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert_eq!(
        e.to_string(),
        format!("cannot remove the new file `{}`: {gone}", new.display())
    );
    assert_eq!(std::fs::read(&path).expect("read"), good);
}

#[cfg(feature = "derive")]
#[derive(rhizoid_io::Root)]
struct X {
    x: i32,
}

/// What an error says of a new file that is whole and not in place.
fn kept(new: &Path) -> String {
    format!(
        "the new file is whole, and is kept as `{}`: move it, as the next one written for this \
         path takes its place",
        new.display()
    )
}

/// A `finish` that fails before the rename removes the new file, and says
/// that the old one is as it was.
#[cfg(feature = "derive")]
#[test]
fn a_finish_that_fails_leaves_the_file_as_it_was() {
    let dir = Dir::new("unfinished");
    let (path, new) = dir.paths("f.root");
    write(&path, "good", options()).expect("write");
    let good = std::fs::read(&path).expect("read");
    let f = FileWriter::create(&path, options()).expect("create");
    let mut t = f
        .tree::<X>("t", rhizoid_io::TreeOptions::new())
        .expect("tree");
    t.fill(X { x: 1 }).expect("fill");
    drop(t);
    let e = f.finish().expect_err("a dropped writer");
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        format!(
            "the writer of `t` was dropped before `finish`, so it is not in the file, and the new \
             file was not finished; call `finish` on every writer before finishing the file; `{}` \
             is as it was",
            path.display()
        )
    );
    assert!(!new.exists());
    assert_eq!(std::fs::read(&path).expect("read"), good);
}

/// A rename that fails names both files, and leaves the new one, whole.
#[test]
fn a_rename_that_fails_says_so() {
    let dir = Dir::new("rename");
    let (path, new) = dir.paths("f.root");
    let f = FileWriter::create(&path, options()).expect("create");
    f.put("hours", &Named::new("hours", "t")).expect("put");
    // Made meanwhile, where the file was to go.
    std::fs::create_dir(&path).expect("directory");
    let e = f.finish().expect_err("a directory in the way");
    let message = e.to_string();
    let start = format!("cannot rename the new file `{}`: ", new.display());
    let end = format!("; `{}` is as it was; {}", path.display(), kept(&new));
    assert!(
        message.starts_with(&start) && message.ends_with(&end),
        "{message}"
    );
    assert!(path.is_dir());
    assert_eq!(keys(&new), ["hours"]);
    // Nothing keeps it locked: it can be moved.
    std::fs::remove_dir(&path).expect("remove");
    std::fs::rename(&new, &path).expect("move");
    FileWriter::update(&path, UpdateOptions::new())
        .and_then(FileWriter::abort)
        .expect("unlocked");
}

/// A directory that cannot be synced after the rename is an error, which says
/// that the new file is in place.
#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_synced_is_said() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Dir::new("sync");
    let (path, new) = dir.paths("f.root");
    let f = FileWriter::create(&path, options()).expect("create");
    f.put("a", &Named::new("a", "t")).expect("put");
    // Files can be renamed in it, and it cannot be opened.
    let mode = |m| std::fs::set_permissions(&dir.0, PermissionsExt::from_mode(m)).expect("mode");
    mode(0o300);
    let denied = std::fs::File::open(&dir.0).err();
    let finished = f.finish();
    mode(0o700);
    // Root opens it all the same.
    if let Some(denied) = denied {
        let e = finished.expect_err("not synced");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!(
                "cannot sync the directory of `{}`: {denied}; the new file is in place and whole, \
                 but a power cut may bring back what was there before",
                path.display()
            )
        );
    }
    assert!(!new.exists());
    assert_eq!(keys(&path), ["a"]);
}

/// A writer dropped, or ended by a panic, leaves the new file, not closed,
/// and the old one as it was; the next run writes over the new file.
#[test]
fn a_dropped_writer_leaves_the_new_file_for_the_next_run() {
    let dir = Dir::new("drop");
    let (path, new) = dir.paths("f.root");
    write(&path, "good", options()).expect("write");
    let good = std::fs::read(&path).expect("read");
    for panics in [false, true] {
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let f = FileWriter::create(&path, options()).expect("create");
            for _ in 0..500 {
                f.put("left", &Named::new("left", "t")).expect("put");
            }
            assert!(!panics, "the panic, before the file is finished");
        }));
        assert_eq!(ended.is_err(), panics);
        assert_eq!(std::fs::read(&path).expect("read"), good);
        let left = File::open(&new, ReadOptions::new()).expect("recovered");
        assert!(left.contains("left") && !left.diagnostics().is_empty());
    }
    write(&path, "next", options()).expect("the next run");
    assert!(!new.exists());
    assert_eq!(keys(&path), ["next"]);
    let len = std::fs::metadata(&path).expect("file").len();
    assert!(len < 10_000, "nothing of what was left: {len} bytes");
    let report = File::open(&path, ReadOptions::new())
        .and_then(|f| f.check())
        .expect("check");
    assert!(report.is_ok());
}

/// Two writers of one path: the second is refused, whether the file is there
/// or not, and does not harm what the first writes.
#[test]
fn a_second_writer_is_refused() {
    let dir = Dir::new("two");
    let (path, new) = dir.paths("f.root");
    let other = dir.0.join("other.root");
    write(&other, "other", WriteOptions::new()).expect("write");
    let locked = format!(
        "`{}` is being written by another writer (it is locked)",
        path.display()
    );
    for key in ["first", "again"] {
        let f = FileWriter::create(&path, options()).expect("create");
        f.put(key, &Named::new(key, "t")).expect("put");
        let e = FileWriter::create(&path, options()).expect_err("locked");
        assert_eq!((e.kind(), e.to_string()), (ErrorKind::Io, locked.clone()));
        // `merge` and `compact` write the same new file.
        let e = rhizoid_io::compact(&other, &path, CompactOptions::new()).expect_err("locked");
        assert_eq!(e.to_string(), locked);
        let e = rhizoid_io::merge([&other], &path, MergeOptions::new()).expect_err("locked");
        assert_eq!(e.to_string(), locked);
        if path.exists() {
            let e = FileWriter::create(&path, WriteOptions::new()).expect_err("locked");
            assert_eq!(e.to_string(), locked);
            let e = FileWriter::update(&path, UpdateOptions::new()).expect_err("locked");
            assert_eq!(e.to_string(), locked);
        }
        assert!(new.exists());
        f.finish().expect("finish");
        assert_eq!(keys(&path), [key]);
        // Both locks are released.
        FileWriter::update(&path, UpdateOptions::new())
            .and_then(FileWriter::abort)
            .expect("unlocked");
    }
}

/// A file that another writer makes where there was none is not taken from it
/// while it writes; once it is finished, it is replaced as any other.
#[test]
fn a_file_made_meanwhile_is_not_taken_from_its_writer() {
    let dir = Dir::new("meanwhile");
    let (path, new) = dir.paths("f.root");
    let f = FileWriter::create(&path, options()).expect("create");
    f.put("new", &Named::new("new", "t")).expect("put");
    let other = FileWriter::create(&path, WriteOptions::new()).expect("nothing there");
    other
        .put("other", &Named::new("other", "t"))
        .expect("other");
    let e = f.finish().expect_err("locked");
    assert_eq!(e.kind(), ErrorKind::Io);
    assert_eq!(
        e.to_string(),
        format!(
            "`{}` is being written by another writer (it is locked); it was not there when this \
             writer started; {}",
            path.display(),
            kept(&new)
        )
    );
    assert_eq!(keys(&new), ["new"]);
    other.finish().expect("finish");
    assert_eq!(keys(&path), ["other"]);

    std::fs::remove_file(&path).expect("remove");
    let f = FileWriter::create(&path, options()).expect("create");
    f.put("new", &Named::new("new", "t")).expect("put");
    write(&path, "other", WriteOptions::new()).expect("write");
    f.finish().expect("finish");
    assert_eq!(keys(&path), ["new"]);
}

/// A `create` that fails once the new file is made removes it.
#[test]
fn a_create_that_fails_leaves_the_file_as_it_was() {
    let dir = Dir::new("create");
    let (path, new) = dir.paths("f.root");
    write(&path, "good", WriteOptions::new()).expect("write");
    let good = std::fs::read(&path).expect("read");
    let e = FileWriter::create(&path, options().title("x".repeat(70_000))).expect_err("too long");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded);
    assert_eq!(
        e.to_string(),
        "a name, a title and a class too long for a key"
    );
    assert!(!new.exists());
    assert_eq!(std::fs::read(&path).expect("read"), good);
}

/// Without the option, `create` writes into what is at the path, a device
/// too.
#[cfg(unix)]
#[test]
fn a_device_is_written_into_without_the_option() {
    let f = FileWriter::create("/dev/null", WriteOptions::new()).expect("a device");
    f.abort().expect("abort");
}

/// Jobs that start and end together on one path: each that succeeds left a
/// whole file, and one of theirs is there at the end of each round. (Windows
/// refuses a rename over a file another job is opening.)
#[cfg(unix)]
#[test]
fn writers_that_race_leave_a_whole_file() {
    let dir = Dir::new("race");
    let (path, new) = dir.paths("f.root");
    for round in 0..200 {
        std::fs::remove_file(&path).ok();
        let start = std::sync::Barrier::new(4);
        let done: Vec<String> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..4)
                .map(|job| {
                    let (path, start) = (&path, &start);
                    s.spawn(move || {
                        let key = format!("job{job}");
                        start.wait();
                        match write(path, &key, options()) {
                            Ok(()) => Some(key),
                            Err(e) => {
                                assert!(e.to_string().ends_with("(it is locked)"), "{e}");
                                None
                            }
                        }
                    })
                })
                .collect();
            let ended = jobs.into_iter().map(|j| j.join().expect("no panic"));
            ended.flatten().collect()
        });
        let there = keys(&path);
        assert_eq!(there.len(), 1, "round {round}");
        assert!(done.contains(&there[0]), "round {round}: {there:?}");
        assert!(!new.exists());
    }
}

/// What a new file cannot take the place of is refused, before anything is
/// written.
#[test]
fn what_is_not_a_file_is_refused() {
    let dir = Dir::new("special");
    let good = dir.0.join("good.root");
    write(&good, "good", WriteOptions::new()).expect("write");
    let refused = |path: &Path, why: &str| {
        for e in [
            FileWriter::create(path, options()).err(),
            // `merge` and `compact` replace as it does.
            rhizoid_io::merge([&good], path, MergeOptions::new()).err(),
            rhizoid_io::compact(&good, path, CompactOptions::new()).err(),
        ] {
            let e = e.expect("refused");
            assert_eq!(e.kind(), ErrorKind::InvalidInput);
            assert_eq!(
                e.to_string(),
                format!("cannot replace `{}`: {why}", path.display())
            );
        }
    };
    let special = "it is not a regular file, so no new file can take its place";
    refused(&dir.0, special);
    refused(Path::new(""), "the path names no file");
    #[cfg(unix)]
    {
        refused(Path::new("/dev/null"), special);
        let (link, _) = dir.paths("link.root");
        std::os::unix::fs::symlink(dir.0.join("none.root"), &link).expect("link");
        refused(
            &link,
            "it is a link to a file that is not there; make that file, or remove the link",
        );
        assert!(link.is_symlink());
    }
    assert!(std::fs::read_dir(&dir.0).expect("dir").all(|e| {
        let name = e.expect("entry").file_name();
        !name.to_string_lossy().contains("rhizoid-new")
    }));

    // Its directory is not there.
    let path = dir.0.join("none/f.root");
    let e = FileWriter::create(&path, options()).expect_err("no directory");
    assert_eq!(e.kind(), ErrorKind::NotFound);
    let message = e.to_string();
    let start = format!("cannot create `{}`: ", path.display());
    assert!(
        message.starts_with(&start) && message.ends_with("; its directory must be there first"),
        "{message}"
    );
}

/// Other errors name the file, and the new one where it is what cannot be
/// made.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_made_is_named() {
    let dir = Dir::new("named");
    let (path, _) = dir.paths("f.root");
    write(&path, "good", WriteOptions::new()).expect("write");
    let under = path.join("g.root");
    let io = under.canonicalize().expect_err("not a directory");
    let e = FileWriter::create(&under, options()).expect_err("not a directory");
    assert_eq!(
        e.to_string(),
        format!("cannot replace `{}`: {io}", under.display())
    );

    // A name that a file can have, and the new file's cannot.
    let (long, new) = dir.paths(&"n".repeat(250));
    let io = std::fs::File::open(&new).expect_err("too long");
    let e = FileWriter::create(&long, options()).expect_err("too long");
    assert_eq!(
        e.to_string(),
        format!(
            "cannot create `{}`: {io}; the new file would replace `{}`",
            new.display(),
            long.display()
        )
    );

    // One that may not be written to is not replaced.
    let mode = |m| {
        let m = std::os::unix::fs::PermissionsExt::from_mode(m);
        std::fs::set_permissions(&path, m).expect("mode");
    };
    mode(0o400);
    // Root opens it all the same.
    if let Err(io) = std::fs::File::options().write(true).open(&path) {
        let e = FileWriter::create(&path, options()).expect_err("read-only");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            e.to_string(),
            format!("cannot replace `{}`: {io}", path.display())
        );
    }
    assert_eq!(keys(&path), ["good"]);
}

/// What is at the new file's name and is not a file is not written through,
/// nor removed.
#[test]
fn what_is_in_the_way_of_the_new_file_is_refused() {
    let dir = Dir::new("way");
    let (path, new) = dir.paths("f.root");
    write(&path, "good", WriteOptions::new()).expect("write");
    let refused = || {
        let e = FileWriter::create(&path, options()).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            format!(
                "cannot create `{}`: what is there is not a file rhizoid left, and must be \
                 removed first; the new file would replace `{}`",
                new.display(),
                path.display()
            )
        );
    };
    std::fs::create_dir(&new).expect("directory");
    refused();
    std::fs::remove_dir(&new).expect("remove");
    #[cfg(unix)]
    {
        let other = dir.0.join("other");
        std::fs::write(&other, b"not to be written").expect("write");
        std::os::unix::fs::symlink(&other, &new).expect("link");
        refused();
        assert_eq!(std::fs::read(&other).expect("read"), b"not to be written");
    }
    assert_eq!(keys(&path), ["good"]);
}

/// Through a link, the file it names is replaced, and keeps its permissions;
/// the link stays.
#[cfg(unix)]
#[test]
fn a_link_stays_and_permissions_are_kept() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Dir::new("link");
    let (path, new) = dir.paths("f.root");
    write(&path, "old", WriteOptions::new()).expect("write");
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o640)).expect("mode");
    let (link, beside_link) = dir.paths("link.root");
    std::os::unix::fs::symlink("f.root", &link).expect("link");

    let f = FileWriter::create(&link, options()).expect("create");
    assert!(new.exists() && !beside_link.exists());
    let mode = |p: &Path| std::fs::metadata(p).expect("file").permissions().mode() & 0o777;
    assert_eq!(mode(&new), 0o640, "private from the start");
    f.put("new", &Named::new("new", "t")).expect("put");
    f.finish().expect("finish");
    assert!(link.is_symlink());
    assert_eq!(keys(&path), ["new"]);
    assert_eq!(mode(&path), 0o640);
}

/// A sink has no file to replace: the option is refused, not ignored.
#[test]
fn a_sink_refuses_the_option() {
    let sink = MemorySink::new();
    let e = FileWriter::create_in(sink.clone(), "f.root", options()).expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "`replace_on_finish` writes a local file, then renames it over the one it replaces, which \
         a sink cannot do: leave the option out (a sink that sends the file whole at `finish` \
         replaces nothing before), or write the file here with `FileWriter::create`, and send it \
         once it is finished"
    );
    assert!(sink.to_vec().is_empty(), "nothing is written");
}
