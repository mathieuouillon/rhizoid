//! Objects copied from one file to another that name other things in their
//! file: a tree in a list names its baskets, a reference the process of its
//! object. Files ROOT wrote; with `RHIZOID_ROOT`, ROOT reads the copies.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Scalars;
use rhizoid_io::streamer::Decoders;
use rhizoid_io::{
    CompactOptions, DynObject, ErrorKind, File, FileWriter, MergeOptions, ReadOptions, Repeated,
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
    // Of the classes of `root_copied_objects.C`, ROOT has no dictionary here.
    let complains = |l: &str| {
        (l.contains("Error") || l.contains("Warning")) && !l.contains("no dictionary for class Co")
    };
    assert!(!stderr.lines().any(complains), "{stderr}");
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
    baskets_as(path, key, ReadOptions::new())
}

/// The same, of an object read with `options`.
fn baskets_as(path: &Path, key: &str, options: ReadOptions) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(path).expect("read");
    let file = File::open(path, options).expect("open");
    let object = file.get_dyn(key).expect(key);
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
    let to = dir.path("compact.root");
    let copied = |damage: ErrorKind| {
        assert_eq!(read(&from).expect_err("damaged"), damage);
        rhizoid_io::compact(&from, &to, CompactOptions::new()).expect("compact");
        assert_eq!(read(&to).expect_err("damaged"), damage);
        assert_eq!(baskets(&to, "info"), baskets(&from, "info"));
    };
    copied(ErrorKind::Decompress);

    // The same of a compression that is none, and of a length past the limit
    // that what is stored has not.
    let whole = std::fs::read(data("root_shared_trees.root")).expect("read");
    let key = whole.windows(name.len()).position(|w| w == name);
    let key = key.expect("the list's key") - 26;
    let data_at = key + usize::from(u16::from_be_bytes([whole[key + 14], whole[key + 15]]));
    let mut bytes = whole.clone();
    bytes[data_at..data_at + 2].copy_from_slice(b"QQ");
    std::fs::write(&from, bytes).expect("write");
    copied(ErrorKind::UnknownCompression);
    // The record's key, and that of the directory's list of keys.
    let mut bytes = whole.clone();
    for at in (0..whole.len()).filter(|&at| whole[at..].starts_with(name)) {
        bytes[at - 20..at - 16].copy_from_slice(&0x7fff_ffff_u32.to_be_bytes());
    }
    std::fs::write(&from, bytes).expect("write");
    copied(ErrorKind::LimitExceeded);
}

/// An object past the limit of the options is not copied unseen: it may
/// hold a tree.
#[test]
fn objects_past_the_limit_are_refused() {
    let dir = Dir::new("limit");
    let path = dir.path("long.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let long = DynObject::new("TObjString").with("fString", "a".repeat(200_000));
    f.put("long", &long).expect("put");
    f.finish().expect("finish");
    let limits = rhizoid_io::ReadLimits::new().max_object_bytes(100_000);
    let from = File::open(&path, ReadOptions::new().limits(limits)).expect("open");
    let f = FileWriter::create(dir.path("out.root"), WriteOptions::new()).expect("create");
    let e = f.copy_from(&from, "long").expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    assert!(
        e.to_string()
            .contains("byte limit (`ReadLimits::max_object_bytes`)"),
        "{e}"
    );
    assert!(e.to_string().contains("in key `long`"), "{e}");
}

const FILES: [&str; 2] = [
    "root_process_references_1.root",
    "root_process_references_2.root",
];

/// What the references of the files `FILES` name in the file at `path`,
/// where the objects of the first are in `dirs[0]`, and those of the
/// second in `dirs[1]`, as ROOT follows them, and as rhizoid does.
fn follows(path: &Path, dirs: [&str; 2]) {
    let file = open(path);
    assert!(file.check().expect("check").is_ok());
    let all = file.references().expect("references");
    let name = |object: Option<&DynObject>| {
        let name = object.and_then(|o| o.get("fName")?.as_str());
        name.unwrap_or("none").to_owned()
    };
    let mut body = "auto name = [](TObject *o) { return o ? o->GetName() : \"none\"; };".to_owned();
    let mut want = Vec::new();
    for (dir, tag) in dirs.iter().zip(1..) {
        let get = |what: &str| file.get_dyn(&format!("{dir}{what}{tag}")).expect(what);
        assert_eq!(name(all.get(&get("ref"))), format!("obj{tag}"));
        let refs: Vec<String> = all.get_all(&get("refs")).into_iter().map(name).collect();
        assert_eq!(refs, [format!("obj{tag}"), format!("other{tag}")]);
        let list = get("list");
        let Some(Value::List(items)) = list.get("fObjects") else {
            unreachable!("a list");
        };
        let to_in = items[1].as_object().expect("a reference");
        assert_eq!(name(all.get(to_in)), format!("in{tag}"));
        let says = format!(
            "f.Get(\"{dir}obj{tag}\"); f.Get(\"{dir}other{tag}\"); \
             auto l{tag} = (TList *)f.Get(\"{dir}list{tag}\"); \
             auto a{tag} = (TRefArray *)f.Get(\"{dir}refs{tag}\"); \
             printf(\"\\nSAYS %s %s %s %s\\n\", \
             name(((TRef *)f.Get(\"{dir}ref{tag}\"))->GetObject()), name(a{tag}->At(0)), \
             name(a{tag}->At(1)), name(((TRef *)l{tag}->At(1))->GetObject()));"
        );
        body += &says;
        want.push(format!("obj{tag} obj{tag} other{tag} in{tag}"));
    }
    if let Some(found) = root_says(path, &body) {
        assert_eq!(found, want, "{}", path.display());
    }
}

/// How many processes the file at `path` has.
fn processes(path: &Path) -> usize {
    let file = open(path);
    let keys = file.keys().filter(|k| k.class_name() == "TProcessID");
    keys.count()
}

/// The references of merged files name their own file's objects, though
/// each file's process is its first (`hadd` writes them so).
#[test]
fn references_of_merged_files_name_their_objects() {
    let dir = Dir::new("merged-references");
    let to = dir.path("out.root");
    rhizoid_io::merge(FILES.map(data), &to, MergeOptions::new()).expect("merge");
    follows(&to, ["", ""]);
    assert_eq!(processes(&to), 2);
    // Of one process, as those of one file are, there is one.
    let options = MergeOptions::new().repeated(Repeated::Cycles);
    rhizoid_io::merge([FILES[1], FILES[0], FILES[1]].map(data), &to, options).expect("merge");
    follows(&to, ["", ""]);
    assert_eq!(processes(&to), 2);
}

/// Writes at `to` the file at `from` as if another ROOT process had: the
/// title of its `ProcessID0`, a UUID, is that of the second of `FILES`.
fn of_another_process(from: &Path, to: &Path) {
    let title = |path: &Path| {
        let file = open(path);
        let mut keys = file.keys().filter(|k| k.name() == "ProcessID0");
        keys.next().expect("a process").title().to_owned()
    };
    let mut bytes = std::fs::read(from).expect("read");
    let (old, new) = (title(from), title(&data(FILES[1])));
    let found = bytes.windows(old.len()).enumerate();
    let places: Vec<usize> =
        (found.filter(|(_, w)| *w == old.as_bytes()).map(|(i, _)| i)).collect();
    for at in places {
        bytes[at..at + new.len()].copy_from_slice(new.as_bytes());
    }
    std::fs::write(to, bytes).expect("write");
    assert_eq!(title(to), new);
}

/// Two objects of the same bytes that refer to objects of two processes are
/// two; one that refers to nothing is one.
#[test]
fn the_same_bytes_of_two_processes_are_two_objects() {
    let dir = Dir::new("same-bytes");
    let (from, other, to) = (data(FILES[0]), dir.path("other.root"), dir.path("out.root"));
    of_another_process(&from, &other);

    let refused = rhizoid_io::merge([&from, &other], &to, MergeOptions::new());
    let e = refused.expect_err("two objects");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{e}");
    let options = MergeOptions::new().repeated(Repeated::Cycles);
    rhizoid_io::merge([&from, &other], &to, options).expect("merge");
    let file = open(&to);
    let all = file.references().expect("references");
    let number = |cycle: u16| {
        let r#ref = file.get_dyn(&format!("ref1;{cycle}")).expect("ref1");
        assert!(cycle == 1 || all.get(&r#ref).is_some());
        r#ref.get("fPID").and_then(Value::as_i64)
    };
    assert_eq!((number(1), number(2)), (Some(0), Some(1)));
    let cycles = |name: &str| file.keys().filter(|k| k.name() == name).count();
    assert_eq!((cycles("obj1"), cycles("plain1")), (2, 1));
}

/// So do those of objects copied into one file, one by one or by directory,
/// new or there before.
#[test]
fn references_of_copied_objects_name_their_objects() {
    let dir = Dir::new("copied-references");
    let to = dir.path("out.root");
    let names = |file: &File| -> Vec<String> { file.keys().map(|k| k.name().to_owned()).collect() };
    let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
    let first = open(&data(FILES[0]));
    // Every key, that of the process included.
    for key in names(&first) {
        f.copy_from(&first, &key).expect("copy");
    }
    f.finish().expect("finish");
    assert_eq!(processes(&to), 1);
    let f = FileWriter::update(&to, UpdateOptions::new()).expect("update");
    let second = open(&data(FILES[1]));
    let sub = f.mkdir("second").expect("mkdir");
    // `plain2` is not referred to: it brings no process.
    sub.copy_from(&second, "plain2").expect("copy");
    f.finish().expect("finish");
    assert_eq!(processes(&to), 1);
    let f = FileWriter::update(&to, UpdateOptions::new()).expect("update");
    let sub = f.mkdir("more").expect("mkdir");
    for key in names(&second) {
        if key != "ProcessID0" {
            sub.copy_from(&second, &key).expect("copy");
        }
    }
    f.finish().expect("finish");
    follows(&to, ["", "more/"]);
    assert_eq!(processes(&to), 2);

    // A directory.
    let all = dir.path("all.root");
    let f = FileWriter::create(&all, WriteOptions::new()).expect("create");
    for key in names(&second) {
        f.copy_from(&second, &key).expect("copy");
    }
    f.copy_from(&open(&to), "more").expect("copy");
    f.finish().expect("finish");
    let twice = dir.path("twice.root");
    let f = FileWriter::create(&twice, WriteOptions::new()).expect("create");
    for key in names(&first) {
        f.copy_from(&first, &key).expect("copy");
    }
    f.copy_from(&open(&all), "more").expect("copy");
    f.finish().expect("finish");
    follows(&twice, ["", "more/"]);
}

/// The names of the objects that the references of the tree `t` name, as
/// ROOT follows them (a tree of `root_branch_ref.C`), the last entry first:
/// each entry is read by `of`, the branch alone or the tree.
fn followed_in(path: &Path, of: &str) -> Option<Vec<String>> {
    let body = format!(
        "auto t = f.Get<TTree>(\"t\"); TRef *r = nullptr; \
         t->SetBranchAddress(\"to_named\", &r); \
         for (int e = t->GetEntries() - 1; e >= 0; --e) {{ {of}->GetEntry(e); \
         auto o = r->GetObject(); printf(\"\\nSAYS %s\\n\", o ? o->GetName() : \"none\"); }}"
    );
    root_says(path, &body)
}

/// The same, by the tree's table of references.
fn followed(path: &Path) -> Option<Vec<String>> {
    followed_in(path, "t->GetBranch(\"to_named\")")
}

/// ROOT takes the numbers of processes in a tree's baskets as they are: a
/// tree with references is copied where its file's processes have the same,
/// and refused elsewhere. One without is copied anywhere.
#[test]
fn trees_with_references_are_copied_where_their_processes_keep_their_numbers() {
    let dir = Dir::new("copied-trees");
    let trees = ["root_branch_ref.root", "root_branch_ref_other.root"].map(data);
    let named = |tag: u32| (0..3).rev().map(move |e| format!("named {tag}:{e}"));
    let to = dir.path("out.root");
    let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
    f.copy_from(&open(&trees[0]), "t").expect("copy");
    f.copy_from(&open(&data(FILES[0])), "ref1").expect("copy");
    f.copy_from(&open(&data(FILES[0])), "obj1").expect("copy");
    let sub = f.mkdir("other").expect("mkdir");
    // The first file's again.
    sub.copy_from(&open(&trees[0]), "t").expect("copy");
    let sub = f.mkdir("refused").expect("mkdir");
    let e = sub.copy_from(&open(&trees[1]), "t").expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(
        e.to_string()
            .contains("a TTree whose baskets may hold references"),
        "{e}"
    );
    // A tree of numbers, of a file with another process.
    let mixed = dir.path("mixed.root");
    std::fs::copy(data(FILES[1]), &mixed).expect("copy");
    let up = FileWriter::update(&mixed, UpdateOptions::new()).expect("update");
    up.copy_from(&open(&data("root_shared_trees.root")), "l")
        .expect("copy");
    up.finish().expect("finish");
    f.copy_from(&open(&mixed), "l").expect("numbers");
    f.finish().expect("finish");
    assert!(open(&to).check().expect("check").is_ok());
    assert_eq!(processes(&to), 2);
    if let Some(found) = followed(&to) {
        assert_eq!(found, named(1).collect::<Vec<_>>());
    }

    // Merged after objects that refer to others, whose process is another.
    let merged = dir.path("merged.root");
    let from = [&data(FILES[0]), &trees[0], &trees[1], &data(FILES[1])];
    rhizoid_io::merge(from, &merged, MergeOptions::new()).expect("merge");
    assert_eq!(processes(&merged), 4);
    follows(&merged, ["", ""]);
    if let Some(found) = followed(&merged) {
        assert_eq!(found, named(4).chain(named(1)).collect::<Vec<_>>());
    }
}

/// Of `root_copied_objects.C`.
const NAMING: &str = "root_copied_objects.root";

/// A new file at `path` of the objects `keys` of `NAMING`, after `first`
/// ones of the first of `FILES`.
fn copied(path: &Path, first: &[&str], keys: &[&str]) -> rhizoid_io::Result<()> {
    let f = FileWriter::create(path, WriteOptions::new()).expect("create");
    for key in first {
        f.copy_from(&open(&data(FILES[0])), key).expect("copy");
    }
    for key in keys {
        f.copy_from(&open(&data(NAMING)), key)?;
    }
    f.finish()
}

/// Trees whose baskets hold the numbers of processes, those of an object
/// split into its members and of one in a list, are refused where these are
/// others.
#[test]
fn trees_whose_baskets_name_processes_are_refused_among_others() {
    let dir = Dir::new("baskets-name");
    let to = dir.path("out.root");
    for (keys, class) in [
        (["hits", "to_hit"].as_slice(), "TTree"),
        (&["referring"], "TList"),
    ] {
        copied(&to, &[], keys).expect("copy");
        assert_eq!(processes(&to), 1, "{keys:?}");
        assert_eq!(baskets(&to, keys[0]), baskets(&data(NAMING), keys[0]));
        let e = copied(&to, &["obj1"], keys).expect_err(class);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let why = format!("a {class} whose baskets may hold references");
        assert!(e.to_string().contains(&why), "{e}");
    }
}

/// A tree of a split object whose members are numbers and strings, none of
/// which names a process, is copied among others.
#[test]
fn trees_of_numbers_and_strings_are_copied_among_others() {
    let dir = Dir::new("values");
    let to = dir.path("out.root");
    copied(&to, &["obj1"], &["values"]).expect("copy");
    assert_eq!(processes(&to), 1, "that of `obj1`");
    assert_eq!(baskets(&to, "values"), baskets(&data(NAMING), "values"));
}

/// A tree in a list, or in another tree, whose baskets are in another file is
/// refused: they would stay there.
#[test]
fn trees_inside_objects_with_baskets_elsewhere_are_refused() {
    let dir = Dir::new("elsewhere");
    for (key, class) in [("elsewhere", "TList"), ("outer", "TTree")] {
        let e = copied(&dir.path("out.root"), &[], &[key]).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let why = format!(
            "a {class} that holds a tree whose branch `x` keeps its baskets in `beside.root`"
        );
        assert!(e.to_string().contains(&why), "{e}");
    }
}

/// A tree with an object that is not decoded in its user info is copied, as
/// that names no branch.
#[test]
fn trees_with_undecoded_objects_are_copied() {
    let dir = Dir::new("undecoded");
    let [one, whole, merged] = ["one.root", "compact.root", "merged.root"].map(|n| dir.path(n));
    copied(&one, &[], &["hidden"]).expect("copy");
    rhizoid_io::compact(&one, &whole, CompactOptions::new()).expect("compact");
    rhizoid_io::merge([&one], &merged, MergeOptions::new()).expect("merge");
    for path in [&one, &whole, &merged] {
        assert_eq!(baskets(path, "hidden"), baskets(&data(NAMING), "hidden"));
        let tree = open(path).get_dyn("hidden").expect("hidden");
        let info = tree.get("fUserInfo").and_then(Value::as_object);
        let Some(Value::List(items)) = info.and_then(|i| i.get("fObjects")) else {
            unreachable!("a list");
        };
        assert!(matches!(&items[0], Value::Opaque { class, .. } if class == "CoHidden"));
    }
}

/// References to a tree, and to what its user info holds, name them once the
/// tree is written again: copied with baskets it had in a file it named, and
/// merged.
#[test]
fn references_to_trees_written_again_name_them() {
    let dir = Dir::new("noted");
    let [one, merged] = ["one.root", "merged.root"].map(|n| dir.path(n));
    let keys = ["noted", "to_note", "to_noted"];
    copied(&one, &["obj1"], &keys).expect("copy");
    // The first tree's process has the first number there.
    let trees = data("root_branch_ref.root");
    rhizoid_io::merge([&trees, &one], &merged, MergeOptions::new()).expect("merge");
    for (path, number) in [(&one, 1), (&merged, 2)] {
        let file = open(path);
        assert!(file.check().expect("check").is_ok());
        let tree = file.get_dyn("noted").expect("noted");
        let info = tree.get("fUserInfo").and_then(Value::as_object);
        let Some(Value::List(items)) = info.and_then(|i| i.get("fObjects")) else {
            unreachable!("a list");
        };
        let id = |o: &DynObject| {
            let base = o.base("TObject").expect("a TObject");
            (base.get("fUniqueID").cloned(), o.get("fPID").cloned())
        };
        for (to, object) in [("to_note", items[0].as_object()), ("to_noted", Some(&tree))] {
            let r#ref = file.get_dyn(to).expect(to);
            assert_eq!(id(object.expect("an object")), id(&r#ref), "{to}");
            assert_eq!(r#ref.get("fPID").and_then(Value::as_i64), Some(number));
        }
        let said = root_says(
            path,
            "f.Get(\"noted\"); for (auto n : {\"to_note\", \"to_noted\"}) { \
             auto o = ((TRef *)f.Get(n))->GetObject(); \
             printf(\"\\nSAYS %s\\n\", o ? o->GetName() : \"none\"); }",
        );
        assert!(said.is_none_or(|s| s == ["note", "noted"]), "{number}");
    }
}

/// References to objects of a process that their file has not name nothing,
/// there and in a copy, whatever others the copy has.
#[test]
fn references_of_lost_processes_name_nothing() {
    let dir = Dir::new("lost");
    let [none, one, to] = ["none.root", "one.root", "out.root"].map(|n| dir.path(n));
    // No process, and one of the two that its references name.
    std::fs::copy(data(FILES[1]), &none).expect("copy");
    rhizoid_io::merge(FILES.map(data), &one, MergeOptions::new()).expect("merge");
    for (path, lost) in [(&none, "ProcessID0"), (&one, "ProcessID1")] {
        let f = FileWriter::update(path, UpdateOptions::new()).expect("update");
        f.remove(lost).expect("remove");
        f.finish().expect("finish");
    }
    let first = data(FILES[0]);
    let lost = |path: &Path| {
        let file = open(path);
        assert!(file.check().expect("check").is_ok());
        let number = |name: &str| file.get_dyn(name).expect(name).get("fPID").cloned();
        for name in ["obj2", "ref2", "refs2"] {
            assert_eq!(number(name), Some(Value::U16(u16::MAX)), "{name}");
        }
        let said = root_says(
            path,
            "for (auto n : {\"obj1\", \"other1\", \"obj2\", \"other2\"}) f.Get(n); \
             for (auto n : {\"ref1\", \"ref2\"}) { \
             auto o = ((TRef *)f.Get(n))->GetObject(); \
             printf(\"\\nSAYS %s\\n\", o ? o->GetName() : \"none\"); }",
        );
        assert!(said.is_none_or(|s| s == ["obj1", "none"]));
    };
    for from in [[&first, &none], [&none, &first]] {
        rhizoid_io::merge(from, &to, MergeOptions::new()).expect("merge");
        lost(&to);
        assert_eq!(processes(&to), 1);
    }
    rhizoid_io::merge([&one], &to, MergeOptions::new()).expect("merge");
    lost(&to);
    // Copied first, into a file that has no process yet.
    let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
    for key in ["obj2", "other2", "ref2", "refs2"] {
        f.copy_from(&open(&none), key).expect("copy");
    }
    for key in ["obj1", "other1", "ref1"] {
        f.copy_from(&open(&first), key).expect("copy");
    }
    f.finish().expect("finish");
    lost(&to);
}

/// Two objects of the same bytes that are not decoded, of files of two
/// processes, may refer to two objects: which to keep is asked, with why.
#[test]
fn undecoded_objects_of_two_processes_are_asked_about() {
    let dir = Dir::new("undecoded-twice");
    let [one, other, to] = ["one.root", "other.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["config"]).expect("copy");
    assert_eq!(processes(&one), 1);
    of_another_process(&one, &other);
    let e = rhizoid_io::merge([&one, &other], &to, MergeOptions::new()).expect_err("asked");
    assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{e}");
    assert!(
        e.to_string().contains(
            "a file before has a CoHidden of this name and the same bytes, but it is not all \
             decoded, and may refer to an object of its own file; `MergeOptions::repeated` \
             says which to keep"
        ),
        "{e}"
    );
    let first = MergeOptions::new().repeated(Repeated::First);
    for (from, options) in [([&one, &other], first), ([&one, &one], MergeOptions::new())] {
        rhizoid_io::merge(from, &to, options).expect("merge");
        let cycles = open(&to).keys().filter(|k| k.name() == "config").count();
        assert_eq!(cycles, 1);
    }
}

/// So may one in a tree's user info: the tree is merged where the processes
/// of its file keep their numbers, and refused where they have others.
#[test]
fn trees_with_undecoded_objects_are_refused_among_others() {
    let dir = Dir::new("undecoded-among");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["hidden"]).expect("copy");
    assert_eq!(processes(&one), 1);
    let trees = data("root_branch_ref.root");
    rhizoid_io::merge([&one, &trees], &to, MergeOptions::new()).expect("its numbers");
    assert_eq!(processes(&to), 2);
    let e = rhizoid_io::merge([&trees, &one], &to, MergeOptions::new()).expect_err("refused");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let why = "a TTree that is not all decoded, of a file whose processes";
    assert!(e.to_string().contains(why), "{e}");
    assert!(e.to_string().contains("in key `hidden`"), "{e}");
}

/// A decoder sees the items of the lists it reads when a file is merged
/// too: the references in what it reads, all of it, name their objects.
#[test]
fn decoders_that_read_lists_see_their_items() {
    let dir = Dir::new("decoders");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["keeper"]).expect("copy");
    // After the list, a number for each item.
    let decoders = Decoders::new().register("CoKeeper", |r| {
        let header = r.read_header()?;
        let list = r.read_object("TList")?;
        let Some(Value::List(items)) = list.get("fObjects") else {
            unreachable!("a list");
        };
        assert_eq!(items.len(), 2);
        for at in 0..2 {
            assert_eq!(r.read_i32()?, at);
        }
        r.finish(header)?;
        Ok(Value::Object(Box::new(
            DynObject::new("CoKeeper").with("fList", Value::Object(Box::new(list))),
        )))
    });
    let read = ReadOptions::new().decoders(decoders);
    let options = MergeOptions::new().read(read.clone());
    rhizoid_io::merge([&data(FILES[0]), &one], &to, options).expect("merge");
    let file = File::open(&to, read).expect("open");
    let keeper = file.get_dyn("keeper").expect("keeper");
    let list = keeper.get("fList").and_then(Value::as_object);
    let Some(Value::List(items)) = list.and_then(|l| l.get("fObjects")) else {
        unreachable!("a list");
    };
    for item in items {
        let number = item.as_object().and_then(|o| o.get("fPID"));
        assert_eq!(number.and_then(Value::as_i64), Some(1));
    }
}

/// An object that is not decoded and holds a tree, whose classes the one
/// before it names, or that names those of the one after, is refused: the
/// baskets would stay behind. With a decoder, they are copied.
#[test]
fn undecoded_objects_that_hold_a_tree_are_refused() {
    let dir = Dir::new("holding");
    let to = dir.path("out.root");
    let decoders = Decoders::new().register("CoHolder", |r| {
        let header = r.read_header()?;
        let tree = r.read_pointer()?;
        r.finish(header)?;
        Ok(Value::Object(Box::new(
            DynObject::new("CoHolder").with("fTree", tree),
        )))
    });
    for key in ["holding", "held"] {
        let list = open(&data(NAMING)).get_dyn(key).expect(key);
        let Some(Value::List(items)) = list.get("fObjects") else {
            unreachable!("a list");
        };
        let undecoded = items.iter().filter(|i| matches!(i, Value::Opaque { .. }));
        assert_eq!((items.len(), undecoded.count()), (2, 1), "{key}");
        let e = copied(&to, &[], &[key]).expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let why = "an object of class CoHolder that is not decoded may hold a tree: give a \
                   decoder of its class (`ReadOptions::decoders`)";
        assert!(e.to_string().contains(why), "{e}");

        let read = ReadOptions::new().decoders(decoders.clone());
        let from = File::open(data(NAMING), read.clone()).expect("open");
        let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
        f.copy_from(&from, key).expect("copy");
        f.finish().expect("finish");
        let there = baskets_as(&data(NAMING), key, read.clone());
        assert_eq!(baskets_as(&to, key, read), there, "{key}");
        // Those of one tree, and of the other.
        let (one, other) = there.split_at(there.len() / 2);
        assert!(!one.is_empty() && one == other, "{key}");
    }
}

/// References in baskets that are in another file name processes of that
/// file: the tree is refused, unless its own file has the same.
#[test]
fn trees_with_references_in_another_file_are_refused() {
    let dir = Dir::new("away");
    let names = ["root_branch_ref_away.root", "root_branch_ref_away_e.root"];
    let [from, beside] = names.map(|n| dir.path(n));
    for (name, path) in names.iter().zip([&from, &beside]) {
        std::fs::copy(data(name), path).expect("copy");
    }
    let to = dir.path("out.root");
    let want: Vec<String> = (0..3).rev().map(|e| format!("named 5:{e}")).collect();
    let follows = |path: &Path| {
        let found = followed_in(path, "t");
        assert!(found.is_none_or(|found| found == want));
    };
    follows(&from);
    let copy = |first: &str| {
        let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
        f.copy_from(&open(&data(FILES[0])), first).expect("copy");
        f.copy_from(&open(&from), "t")?;
        f.finish()
    };
    for refused in [
        rhizoid_io::compact(&from, &to, CompactOptions::new()).map(drop),
        rhizoid_io::merge([&from], &to, MergeOptions::new()).map(drop),
        copy("obj1"),
    ] {
        let e = refused.expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let why = "a tree with references whose branch `named` keeps baskets in \
                   `root_branch_ref_away_e.root`";
        assert!(e.to_string().contains(why), "{e}");
    }

    let f = FileWriter::update(&from, UpdateOptions::new()).expect("update");
    f.copy_from(&open(&beside), "ProcessID0").expect("copy");
    f.finish().expect("finish");
    copy("plain1").expect("no process there");
    follows(&to);
    copy("obj1").expect_err("another there");
    rhizoid_io::merge([&from], &to, MergeOptions::new()).expect("merge");
    follows(&to);
    rhizoid_io::compact(&from, &to, CompactOptions::new()).expect("compact");
    std::fs::remove_file(&beside).expect("alone");
    follows(&to);
}

/// The items of the user info of the tree `key`.
fn user_info(path: &Path, key: &str) -> Vec<Value> {
    let tree = open(path).get_dyn(key).expect(key);
    let info = tree.get("fUserInfo").and_then(Value::as_object);
    match info.and_then(|i| i.get("fObjects")) {
        Some(Value::List(items)) => items.clone(),
        _ => unreachable!("a list"),
    }
}

/// An object that is not decoded and says a class again by its place in the
/// key is kept where a tree is written again and nothing moves, and refused
/// where it would: ROOT would read its second pointer as null.
#[test]
fn undecoded_objects_that_name_places_are_refused_where_they_move() {
    let dir = Dir::new("pairs");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["pairs"]).expect("copy");
    rhizoid_io::merge([&one], &to, MergeOptions::new()).expect("nothing moves");
    let is_pair = |v: &Value| matches!(v, Value::Opaque { class, .. } if class == "CoPair");
    let items = user_info(&to, "pairs");
    assert!(is_pair(&items[0]) && items.len() == 2);
    assert_eq!(items[0], user_info(&one, "pairs")[0]);
    let e = rhizoid_io::merge([&one, &one], &to, MergeOptions::new()).expect_err("it moves");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    let why = "a tree with an object of class CoPair that is not decoded (in its `fUserInfo`) \
               and names a TObjString by its place in the tree's key";
    assert!(e.to_string().contains(why), "{e}");
    assert!(e.to_string().contains("in key `pairs`"), "{e}");
}

/// The same where an object of the same class is at the old place of the one
/// pointed to, as it is with three files.
#[test]
fn undecoded_objects_that_would_name_another_are_refused() {
    let dir = Dir::new("strings");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["strings"]).expect("copy");
    let e = rhizoid_io::merge([&one; 3], &to, MergeOptions::new()).expect_err("it moves");
    assert!(
        e.to_string().contains("names a TObjString by its place"),
        "{e}"
    );
}

/// The same of an object that holds a pointer to its owner.
#[test]
fn undecoded_objects_that_point_to_their_owner_are_refused_where_they_move() {
    let dir = Dir::new("owner");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["owner"]).expect("copy");
    rhizoid_io::merge([&one], &to, MergeOptions::new()).expect("nothing moves");
    let e = rhizoid_io::merge([&one, &one], &to, MergeOptions::new()).expect_err("it moves");
    assert!(
        e.to_string().contains("names a CoKeeper by its place"),
        "{e}"
    );
}

/// Integers in an object that is not decoded are not taken for pointers.
#[test]
fn undecoded_tables_of_integers_are_merged() {
    let dir = Dir::new("table");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["table"]).expect("copy");
    rhizoid_io::merge([&one, &one], &to, MergeOptions::new()).expect("merge");
    let items = user_info(&to, "table");
    assert!(matches!(&items[0], Value::Opaque { class, .. } if class == "CoTable"));
    assert_eq!(items, user_info(&one, "table"));
}

/// Branches that could hold references and hold none, of a file that never
/// had a process, are copied among others.
#[test]
fn collections_without_references_are_copied_among_others() {
    let dir = Dir::new("no-references");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["no_references"]).expect("copy");
    let f = FileWriter::update(&one, UpdateOptions::new()).expect("update");
    f.remove("ProcessID0").expect("remove");
    f.finish().expect("finish");
    let says = |path: &Path| {
        root_says(
            path,
            "auto t = f.Get<TTree>(\"no_references\"); \
             for (auto n : {\"refs\", \"in_class.fNone\", \"items\"}) \
             printf(\"\\nSAYS %lld %d\\n\", t->GetEntries(), t->GetBranch(n)->GetEntry(2));",
        )
    };
    let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
    f.copy_from(&open(&data(FILES[0])), "obj1").expect("copy");
    f.copy_from(&open(&one), "no_references").expect("copy");
    f.finish().expect("finish");
    assert_eq!(says(&to), says(&one));
    let files = [data(FILES[0]), one.clone()];
    rhizoid_io::merge(&files, &to, MergeOptions::new()).expect("merge");
    assert_eq!(says(&to), says(&one));
}

/// Objects of ROOT's own classes in a merged tree's user info are kept.
#[test]
fn user_info_of_known_classes_is_merged() {
    let dir = Dir::new("known");
    let [one, to] = ["one.root", "out.root"].map(|n| dir.path(n));
    copied(&one, &[], &["known"]).expect("copy");
    rhizoid_io::merge([&one, &one], &to, MergeOptions::new()).expect("merge");
    let classes = |path: &Path| -> Vec<String> {
        let items = user_info(path, "known");
        let class = |v: &Value| v.as_object().expect("decoded").class().to_owned();
        items.iter().map(class).collect()
    };
    assert_eq!(classes(&to), classes(&one));
    let body = "for (auto o : *f.Get<TTree>(\"known\")->GetUserInfo()) \
         printf(\"\\nSAYS %s %s\\n\", o->ClassName(), o->GetName()); \
         auto u = f.Get<TTree>(\"known\")->GetUserInfo(); \
         printf(\"\\nSAYS %g %d\\n\", ((TF1 *)u->FindObject(\"function\"))->Eval(2), \
         ((TMacro *)u->FindObject(\"macro\"))->GetListOfLines()->GetSize());";
    assert_eq!(root_says(&to, body), root_says(&one, body));
}

/// References in baskets whose process is lost name nothing: the tree is
/// refused where there are others, whose objects they would name.
#[test]
fn trees_with_references_of_lost_processes_are_refused_among_others() {
    let dir = Dir::new("lost-baskets");
    let [lost, to] = ["lost.root", "out.root"].map(|n| dir.path(n));
    copied(&lost, &[], &["referring_alone"]).expect("copy");
    let f = FileWriter::update(&lost, UpdateOptions::new()).expect("update");
    f.remove("ProcessID0").expect("remove");
    f.finish().expect("finish");
    let copy = |first: &str| {
        let f = FileWriter::create(&to, WriteOptions::new()).expect("create");
        f.copy_from(&open(&data(FILES[0])), first).expect("copy");
        f.copy_from(&open(&lost), "referring_alone")?;
        f.finish()
    };
    copy("plain1").expect("no process there");
    rhizoid_io::merge([&lost], &to, MergeOptions::new()).expect("alone");
    let other = data(FILES[0]);
    for refused in [
        copy("obj1"),
        rhizoid_io::merge([&other, &lost], &to, MergeOptions::new()).map(drop),
        rhizoid_io::merge([&lost, &other], &to, MergeOptions::new()).map(drop),
    ] {
        let e = refused.expect_err("refused");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        let why = "a TTree whose baskets hold references, of a file without the processes";
        assert!(e.to_string().contains(why), "{e}");
    }

    // The same of baskets in another file, which has lost it.
    let [away, beside] = ["root_branch_ref_away.root", "root_branch_ref_away_e.root"];
    std::fs::copy(data(away), dir.path(away)).expect("copy");
    std::fs::copy(data(beside), dir.path(beside)).expect("copy");
    let f = FileWriter::update(dir.path(beside), UpdateOptions::new()).expect("update");
    f.remove("ProcessID0").expect("remove");
    f.finish().expect("finish");
    let from = [other, dir.path(away)];
    let e = rhizoid_io::merge(&from, &to, MergeOptions::new()).expect_err("refused");
    assert!(
        e.to_string().contains("whose baskets hold references"),
        "{e}"
    );
}
