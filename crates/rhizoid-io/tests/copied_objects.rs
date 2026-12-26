//! Objects copied from one file to another that name other things in their
//! file: a tree in a list names its baskets. Files ROOT wrote; with `RHIZOID_ROOT`, ROOT reads the copies.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Scalars;
use rhizoid_io::{
    CompactOptions, DynObject, ErrorKind, File, FileWriter, MergeOptions, ReadOptions,
    UpdateOptions, Value, WriteOptions,
};

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-copied-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn open(path: &Path) -> File {
    File::open(path, ReadOptions::new()).expect("open")
}

/// What ROOT prints after `SAYS ` with the file at `path` open as `f`, if
/// there is a ROOT; it must not complain.
fn root_says(path: &Path, body: &str) -> Option<Vec<String>> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!("{{ TFile f(\"{}\"); {body} }}", path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        !stderr.contains("Error") && !stderr.contains("Warning"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    let lines = stdout.lines().filter_map(|l| l.strip_prefix("SAYS "));
    Some(lines.map(str::to_owned).collect())
}

/// Every place of a basket in `value`, at any depth.
fn seeks(value: &Value, out: &mut Vec<u64>) {
    fn of(object: &DynObject, out: &mut Vec<u64>) {
        for base in object.bases() {
            of(base, out);
        }
        for (name, value) in object.members() {
            if let ("fBasketSeek", Value::Array(Scalars::I64(places))) = (name, value) {
                out.extend(places.iter().filter_map(|&p| u64::try_from(p).ok()));
            } else {
                seeks(value, out);
            }
        }
    }
    match value {
        Value::Object(object) => of(object, out),
        Value::List(items) => items.iter().for_each(|item| seeks(item, out)),
        _ => {}
    }
}

/// What the baskets that the object under `key` names hold, as stored: of
/// each, what follows its key, which must be a basket's, there.
fn baskets(path: &Path, key: &str) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(path).expect("read");
    let object = open(path).get_dyn(key).expect(key);
    let mut places = Vec::new();
    seeks(&Value::Object(Box::new(object)), &mut places);
    places.retain(|&at| at != 0);
    let basket = |at: u64| {
        let record = &bytes[usize::try_from(at).expect("in memory")..];
        // Of a long key, the two places after its first 18 bytes have 8.
        let long = u16::from_be_bytes([record[4], record[5]]) > 1000;
        let (place, class) = if long {
            (&record[18..26], &record[34..42])
        } else {
            (&record[18..22], &record[26..34])
        };
        assert_eq!(class, b"\x07TBasket", "{key}: no basket at {at}");
        let place = place.iter().fold(0, |all, &b| all << 8 | u64::from(b));
        assert_eq!(place, at, "{key}: not its place");
        let nbytes = u32::from_be_bytes([record[0], record[1], record[2], record[3]]);
        let key_len = u16::from_be_bytes([record[14], record[15]]);
        record[usize::from(key_len)..usize::try_from(nbytes).expect("small")].to_vec()
    };
    places.into_iter().map(basket).collect()
}

/// Reads with ROOT every entry of the tree `l`, in the list `list`.
const IN_LIST: &str = "auto l = (TTree *)((TList *)f.Get(\"list\"))->At(0); \
    l->SetDirectory(&f); long long s = 0; int x; l->SetBranchAddress(\"x\", &x); \
    for (int i = 0; i < l->GetEntries(); ++i) { l->GetEntry(i); s += x == 7 * i; } \
    printf(\"\\nSAYS %lld\\n\", s);";
/// The same of the one in the user's list of the tree `info`.
const IN_INFO: &str = "auto l = (TTree *)((TTree *)f.Get(\"info\"))->GetUserInfo()->At(0); \
    l->SetDirectory(&f); long long s = 0; int x; l->SetBranchAddress(\"x\", &x); \
    for (int i = 0; i < l->GetEntries(); ++i) { l->GetEntry(i); s += x == 7 * i; } \
    printf(\"\\nSAYS %lld\\n\", s);";

/// A tree in a list, and one in another tree's user info, are copied with
/// their baskets.
#[test]
fn trees_inside_objects_keep_their_baskets() {
    let dir = Dir::new("inside");
    // Where it is, no other file has its name: a tree of it says that its
    // baskets are in `root_shared_trees.root`.
    let from = dir.path("root_shared_trees.root");
    std::fs::copy(data("root_shared_trees.root"), &from).expect("copy");
    // What was before moves in a compacted file.
    let f = FileWriter::update(&from, UpdateOptions::new()).expect("update");
    f.remove("n").expect("remove");
    f.remove("n2").expect("remove");
    f.finish().expect("finish");
    let (list, info) = (baskets(&from, "list"), baskets(&from, "info"));
    assert!(!list.is_empty() && info.len() == 2 * list.len());

    let whole = dir.path("compact.root");
    rhizoid_io::compact(&from, &whole, CompactOptions::new()).expect("compact");
    let copied = dir.path("copied.root");
    let f = FileWriter::create(&copied, WriteOptions::new()).expect("create");
    f.copy_from(&open(&from), "list").expect("copy");
    f.copy_from(&open(&from), "info").expect("copy");
    f.finish().expect("finish");
    for path in [&whole, &copied] {
        assert!(open(path).check().expect("check").is_ok());
        assert_eq!(baskets(path, "list"), list, "{}", path.display());
        assert_eq!(baskets(path, "info"), info, "{}", path.display());
        for body in [IN_LIST, IN_INFO] {
            let said = root_says(path, body);
            assert!(said.is_none_or(|s| s == ["1000"]), "{}", path.display());
        }
    }

    // Merged, a list's tree too; that in a merged tree's user info is
    // refused, as its baskets would stay behind.
    let only = |key: &str| {
        let path = dir.path(&format!("{key}.root"));
        let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
        f.copy_from(&open(&from), key).expect("copy");
        f.finish().expect("finish");
        path
    };
    let merged = dir.path("merged.root");
    rhizoid_io::merge([only("before"), only("list")], &merged, MergeOptions::new()).expect("merge");
    assert_eq!(baskets(&merged, "list"), list);
    assert!(root_says(&merged, IN_LIST).is_none_or(|s| s == ["1000"]));
    // The bytes of two lists may be one, and the data of their trees not.
    let twice = [only("list"), only("list")];
    let e = rhizoid_io::merge(&twice, &merged, MergeOptions::new()).expect_err("two lists");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{e}");
    let e = rhizoid_io::merge([only("info")], &merged, MergeOptions::new()).expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("holds another tree"), "{e}");
}

/// An object that cannot be unpacked is copied as it is stored: it is read
/// from neither file.
#[test]
fn damaged_objects_are_copied_as_they_are() {
    let dir = Dir::new("damaged");
    let from = dir.path("root_shared_trees.root");
    let mut bytes = std::fs::read(data("root_shared_trees.root")).expect("read");
    let name = b"\x05TList\x04list";
    let at = bytes.windows(name.len()).position(|w| w == name);
    let at = at.expect("the list's key") + 60;
    bytes[at..at + 40].fill(0xff);
    std::fs::write(&from, bytes).expect("write");
    let read = |path: &Path| open(path).get_dyn("list").map_err(|e| e.kind());
    let damage = read(&from).expect_err("damaged");
    let to = dir.path("compact.root");
    rhizoid_io::compact(&from, &to, CompactOptions::new()).expect("compact");
    assert_eq!(read(&to).expect_err("damaged"), damage);
    assert_eq!(baskets(&to, "info"), baskets(&from, "info"));
}

/// An object past the limit of the options is not copied unseen: it may
/// hold a tree.
#[test]
fn objects_past_the_limit_are_refused() {
    let dir = Dir::new("limit");
    let options = ReadOptions::new().limits(rhizoid_io::ReadLimits::new().max_object_bytes(100));
    let from = File::open(data("root_shared_trees.root"), options).expect("open");
    let f = FileWriter::create(dir.path("out.root"), WriteOptions::new()).expect("create");
    let e = f.copy_from(&from, "list").expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
}
