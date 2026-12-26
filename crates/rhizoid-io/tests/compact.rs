//! Compacting a file: the copy holds what the file held, object for object
//! and value for value, with no free space; ROOT's own files and uproot's
//! compact too, and (with `RHIZOID_ROOT`) ROOT reads the copies as it reads
//! the originals.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::Named;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    #[root(count = "n")]
    pt: Vec<f64>,
}

fn events(n: i32) -> Vec<Event> {
    (0..n)
        .map(|i| Event {
            run: i,
            pt: (0..i % 5).map(f64::from).collect(),
        })
        .collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-compact-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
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

/// The sub-fields of an `RNTuple` field, by path, leaves and groups alike.
fn field_paths(field: &rhizoid_io::ntuple::Field<'_>, prefix: &str, out: &mut Vec<String>) {
    let path = format!("{prefix}{}", field.name());
    for sub in field.fields() {
        field_paths(&sub, &format!("{path}."), out);
    }
    out.push(path);
}

/// The text of an object without where the baskets are of a tree in it,
/// which a copy has elsewhere.
fn without_places(object: &str) -> String {
    let mut parts = object.split("\"fBasketSeek\", Array(");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out += part.split_once(']').expect("the end of the places").1;
    }
    out
}

/// Everything a file holds, as text: its directories, its keys with their
/// cycles, classes and titles, every object decoded, every branch of every
/// tree and every field of every `RNTuple` read whole. What cannot be read
/// is there as its error, which a faithful copy gives too.
fn contents(file: &File) -> String {
    let mut out = String::new();
    for dir in file.root().walk() {
        let dir = dir.expect("directory");
        let _ = writeln!(out, "[{}]", dir.path());
        for key in dir.keys() {
            let path = format!("{};{}", key.name(), key.cycle());
            let _ = writeln!(out, "{path} {} `{}`", key.class_name(), key.title());
            if key.is_directory() {
                continue;
            }
            if let Ok(tree) = dir.tree(&path) {
                let _ = writeln!(out, "  {} entries", tree.len());
                for branch in tree.readable_branches() {
                    let column = tree.read(branch.unique_name(), ..).map_err(|e| e.kind());
                    let _ = writeln!(out, "  {}: {column:?}", branch.unique_name());
                }
            } else if let Ok(ntuple) = dir.rntuple(&path) {
                let _ = writeln!(out, "  {} entries", ntuple.len());
                let mut paths = Vec::new();
                for field in ntuple.fields() {
                    field_paths(&field, "", &mut paths);
                }
                for field in paths {
                    let column = ntuple.read(&field, ..).map_err(|e| e.kind());
                    let _ = writeln!(out, "  {field}: {column:?}");
                }
            } else {
                let object = dir.get_dyn(&path).map_err(|e| e.kind());
                let _ = writeln!(out, "  {}", without_places(&format!("{object:?}")));
            }
        }
    }
    out
}

/// What ROOT reads from each of `files`: every key, every entry of every
/// tree, the first and last entries of every `RNTuple`. `None` without
/// `RHIZOID_ROOT`; `None` for a file ROOT gives up on, as it does on some
/// of the fixtures, whose classes it has no dictionary for.
#[expect(clippy::print_stderr, reason = "says why ROOT gave up on a file")]
fn root_reads(dir: &Path, files: &[PathBuf]) -> Option<Vec<Option<String>>> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let script = dir.join("read_all.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
#include <sstream>
static void readall(TDirectory *d, const std::string &at) {
  for (auto k : *d->GetListOfKeys()) {
    auto key = static_cast<TKey *>(k);
    std::string path = at + "/" + key->GetName();
    printf("KEY %s;%d %s `%s`\n", path.c_str(), key->GetCycle(), key->GetClassName(), key->GetTitle());
    if (std::string(key->GetClassName()) == "ROOT::RNTuple") {
      if (key->GetCycle() != d->GetKey(key->GetName())->GetCycle()) continue;
      auto reader = ROOT::RNTupleReader::Open(*d->Get<ROOT::RNTuple>(key->GetName()));
      printf("  entries %llu\n", (unsigned long long)reader->GetNEntries());
      std::ostringstream shown;
      if (reader->GetNEntries() > 0) { reader->Show(0, shown); reader->Show(reader->GetNEntries() - 1, shown); }
      printf("%s\n", shown.str().c_str());
      continue;
    }
    auto o = key->ReadObj();
    if (!o) { printf("  UNREADABLE\n"); continue; }
    if (auto sub = dynamic_cast<TDirectory *>(o)) { readall(sub, path); continue; }
    if (auto t = dynamic_cast<TTree *>(o)) {
      Long64_t bytes = 0;
      for (Long64_t i = 0; i < t->GetEntries(); ++i) { auto n = t->GetEntry(i); if (n <= 0) { printf("  BAD ENTRY %lld\n", i); break; } bytes += n; }
      printf("  entries %lld bytes %lld\n", t->GetEntries(), bytes);
      for (auto l : *t->GetListOfLeaves()) { auto leaf = static_cast<TLeaf *>(l); if (leaf->GetLen() > 0 && !leaf->IsA()->InheritsFrom("TLeafElement") && !leaf->IsA()->InheritsFrom("TLeafC")) printf("  %s last %.10g\n", leaf->GetName(), leaf->GetValue(0)); }
    } else if (auto h = dynamic_cast<TH1 *>(o)) {
      printf("  entries %g mean %.10g integral %.10g\n", h->GetEntries(), h->GetMean(), h->Integral());
    } else if (auto n = dynamic_cast<TNamed *>(o)) {
      printf("  named `%s`\n", n->GetTitle());
    }
  }
}
void read_all(const char *path) {
  auto f = TFile::Open(path);
  if (!f || f->IsZombie()) { printf("ZOMBIE\n"); return; }
  printf("RECOVERED %d\n", f->TestBit(TFile::kRecovered) ? 1 : 0);
  readall(f, "");
  delete f;
}
"#,
    )
    .expect("macro");
    let mut all = Vec::new();
    for file in files {
        let out = std::process::Command::new(&root)
            .args(["-b", "-q", "-l"])
            .arg(format!("{}(\"{}\")", script.display(), file.display()))
            .output()
            .expect("run root");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() || stderr.contains("Fatal in <") {
            // Shown if the test fails: ROOT is to give up on an original only.
            eprintln!("ROOT, of {}: {}\n{stderr}", file.display(), out.status);
            all.push(None);
            continue;
        }
        assert!(
            stdout.contains("RECOVERED 0"),
            "{}: {stdout}",
            file.display()
        );
        // Without the line that names the file.
        all.push(Some(
            stdout
                .lines()
                .filter(|line| !line.contains("Processing"))
                .chain(stderr.lines().filter(|line| line.contains(" in <")))
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    Some(all)
}

/// A file that many updates left full of holes: objects replaced and
/// removed, a tree and an `RNTuple` removed, a tree extended.
fn worn(path: &Path) {
    let small = TreeOptions::new().cluster_entries(50).basket_bytes(256);
    let f = FileWriter::create(path, WriteOptions::new()).expect("create");
    f.put("a", &Named::new("a", "first")).expect("create");
    f.put("b", &Named::new("b", "one")).expect("create");
    f.put("b", &Named::new("b", "two")).expect("create");
    for name in ["gone", "kept"] {
        let mut t = f.tree::<Event>(name, small.clone()).expect("create");
        t.extend(events(1000)).expect("create");
        t.finish().expect("create");
    }
    for name in ["nt_gone", "nt_kept"] {
        let mut nt = f
            .rntuple::<Event>(name, RNTupleOptions::new())
            .expect("create");
        nt.extend(events(700)).expect("create");
        nt.finish().expect("create");
    }
    let deep = f.mkdir("dir/deep").expect("create");
    deep.put("note", &Named::new("note", "deep down"))
        .expect("create");
    let mut t = deep.tree::<Event>("events", small.clone()).expect("create");
    t.extend(events(400)).expect("create");
    t.finish().expect("create");
    f.finish().expect("create");
    let f = FileWriter::update(path, UpdateOptions::new()).expect("remove");
    f.remove("gone").expect("remove");
    f.remove("nt_gone").expect("remove");
    f.remove("a").expect("remove");
    f.finish().expect("remove");
    for i in 0..30 {
        let f = FileWriter::update(path, UpdateOptions::new()).expect("update");
        if i > 0 {
            f.remove("status").expect("update");
        }
        f.put("status", &Named::new("status", format!("pass {i}")))
            .expect("update");
        f.finish().expect("update");
    }
    let f = FileWriter::update(path, UpdateOptions::new()).expect("extend");
    let mut t = f
        .mkdir("dir/deep")
        .expect("extend")
        .tree::<Event>(
            "events",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("extend");
    t.extend(events(250)).expect("extend");
    t.finish().expect("extend");
    f.finish().expect("extend");
}

#[test]
fn a_worn_file_compacts_to_what_it_holds() {
    let dir = Dir::new("worn");
    let (from, to) = (dir.0.join("worn.root"), dir.0.join("compact.root"));
    worn(&from);
    let before = File::open(&from, ReadOptions::new()).expect("open");
    let report = before.check().expect("check");
    assert!(report.is_ok() && report.gap_bytes > 10_000, "{report:?}");

    let len = rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()).expect("compact");
    assert_eq!(len, std::fs::metadata(&to).expect("metadata").len());
    let old_len = std::fs::metadata(&from).expect("metadata").len();
    assert!(
        len + report.gap_bytes / 2 < old_len,
        "{len} bytes from {old_len}, with {} free",
        report.gap_bytes
    );

    let after = File::open(&to, ReadOptions::new()).expect("open the copy");
    let copied = after.check().expect("check");
    assert!(copied.is_ok(), "{copied:?}");
    assert_eq!((copied.gaps, copied.gap_bytes), (0, 0), "{copied:?}");
    assert_eq!(contents(&after), contents(&before));
    assert_eq!(after.title(), before.title());
    assert_eq!(
        after.header().compression_setting(),
        before.header().compression_setting()
    );
    let rows: Vec<Event> = after
        .tree("dir/deep/events")
        .expect("tree")
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(rows, [events(400), events(250)].concat());
    assert!(!after.contains("gone") && !after.contains("nt_gone"));

    // The copy is a file like another: it is updated, and compacts again
    // to the same size.
    let f = FileWriter::update(&to, UpdateOptions::new()).expect("update the copy");
    f.put("late", &Named::new("late", "after"))
        .expect("update the copy");
    f.finish().expect("update the copy");
    // (A file holds its name, so the name has the same length.)
    let again = dir.0.join("another.root");
    rhizoid_io::compact(&from, &again, rhizoid_io::CompactOptions::new()).expect("compact again");
    assert_eq!(std::fs::metadata(&again).expect("metadata").len(), len);

    if let Some(read) = root_reads(&dir.0, &[from, again]) {
        let original = read[0].as_deref().expect("ROOT reads the original");
        assert_eq!(read[1].as_deref(), Some(original), "and the copy as it");
        assert!(original.contains("KEY /dir/deep/events"), "{original}");
        assert!(!original.contains("BAD") && !original.contains("UNREADABLE"));
    }
}

/// Files of ROOT and of uproot: trees split and not, leaf lists, objects
/// of user classes, `RNTuple`s of every column type, every codec. With ROOT
/// they take minutes, so one test in four each, which run side by side.
#[test]
fn files_of_other_writers_compact_1() {
    files_of_other_writers_compact(0);
}

#[test]
fn files_of_other_writers_compact_2() {
    files_of_other_writers_compact(1);
}

#[test]
fn files_of_other_writers_compact_3() {
    files_of_other_writers_compact(2);
}

#[test]
fn files_of_other_writers_compact_4() {
    files_of_other_writers_compact(3);
}

/// One fixture in four, from the one at `part` in the order of their names.
fn files_of_other_writers_compact(part: usize) {
    let dir = Dir::new(&format!("others_{part}"));
    let mut names: Vec<String> = std::fs::read_dir(data(""))
        .expect("fixtures")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| Path::new(name).extension().is_some_and(|ext| ext == "root"))
        .collect();
    assert!(names.len() >= 80, "{names:?}");
    names.sort();
    // The names of those copied, and where from and to.
    let mut compacted = Vec::new();
    for name in names.iter().skip(part).step_by(4) {
        let (from, to) = (data(name), dir.0.join(name));
        let len = match rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()) {
            Ok(len) => len,
            // A list in it holds a tree whose baskets are in another file.
            Err(e) if name == "root_copied_objects.root" => {
                assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
                assert!(e.to_string().contains("in key `elsewhere`"), "{e}");
                continue;
            }
            // Its references name processes of another file.
            Err(e) if name == "root_branch_ref_away.root" => {
                assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
                assert!(e.to_string().contains("a tree with references"), "{e}");
                continue;
            }
            Err(e) => {
                assert_eq!(e.to_string(), "", "{name} does not compact");
                continue;
            }
        };
        let (before, after) = (
            File::open(&from, ReadOptions::new()).expect("open"),
            File::open(&to, ReadOptions::new()).expect("open the copy"),
        );
        let report = after.check().expect("check");
        assert!(report.is_ok() && report.gaps == 0, "{name}: {report:?}");
        assert_eq!(contents(&after), contents(&before), "{name}");
        // A few bytes of bookkeeping may differ; the data does not grow, but
        // for the baskets a branch kept in another file, which come in.
        let mut old_len = std::fs::metadata(&from).expect("metadata").len();
        let other = match name.as_str() {
            "root_unread_elsewhere.root" => Some("root_unread_elsewhere_baskets.root"),
            "root_shared_baskets.root" => Some("root_shared_baskets_x.root"),
            // One of its trees says that its baskets are in another, itself.
            "root_shared_trees.root" => Some("root_shared_trees.root"),
            _ => None,
        };
        if let Some(other) = other {
            old_len += std::fs::metadata(data(other)).expect("metadata").len();
        }
        assert!(len < old_len + 2048, "{name}: {len} bytes from {old_len}");
        // Every class description is kept.
        let classes = |file: &File| {
            let mut all: Vec<(String, i32)> = file
                .streamer_infos()
                .expect("infos")
                .iter()
                .map(|info| (info.class_name().to_owned(), info.class_version()))
                .collect();
            all.sort();
            all
        };
        let (old, new) = (classes(&before), classes(&after));
        for class in &old {
            assert!(new.contains(class), "{name}: {class:?} was dropped");
        }
        compacted.push((name, from, to));
    }
    let mut compared = 0;
    for (name, from, to) in compacted {
        // Without its classes (tools/root-skip.txt), ROOT 6.42 takes more
        // than 8 GB to give up on this one.
        if name == "root_custom_streamers.root" {
            continue;
        }
        let Some(first) = root_reads(&dir.0, std::slice::from_ref(&from)) else {
            return;
        };
        // ROOT gives up on this original: nothing to compare the copy with.
        let Some(original) = &first[0] else { continue };
        // What ROOT reads of the original, twice (it does not read all it
        // writes the same, without dictionaries), it reads of the copy.
        let again = root_reads(&dir.0, &[from]).expect("ROOT");
        if again[0].as_ref() == Some(original) {
            // Without dictionaries ROOT crashes at random on three of them
            // (root_collection_pointers.root: 35 times in 46, and once in 40
            // on its copy): only a copy it never reads is wrong.
            let copy =
                (0..10).find_map(|_| root_reads(&dir.0, std::slice::from_ref(&to))?.remove(0));
            assert_eq!(copy.as_ref(), Some(original), "{name}");
            assert!(!original.contains("UNREADABLE"), "{name}: {original}");
            compared += 1;
        }
    }
    assert!(compared >= 3, "ROOT read {compared} of the originals");
}

#[test]
fn a_file_is_not_compacted_into_itself() {
    let dir = Dir::new("itself");
    let path = dir.0.join("f.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("a", &Named::new("a", "kept")).expect("create");
    f.finish().expect("create");
    let err =
        rhizoid_io::compact(&path, &path, rhizoid_io::CompactOptions::new()).expect_err("itself");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let err = rhizoid_io::compact(
        &path,
        dir.0.join("./f.root"),
        rhizoid_io::CompactOptions::new(),
    )
    .expect_err("itself, by another name");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let back: Named = File::open(&path, ReadOptions::new())
        .expect("open")
        .get("a")
        .expect("a");
    assert_eq!(back.title(), "kept");

    let err = rhizoid_io::compact(
        dir.0.join("missing.root"),
        dir.0.join("out.root"),
        rhizoid_io::CompactOptions::new(),
    )
    .expect_err("no such file");
    assert_eq!(err.kind(), ErrorKind::NotFound);
}

/// The file is read as the options say: within their limits, which a
/// tree's object, read to find its baskets, is past.
#[test]
fn a_file_is_read_as_the_options_say() {
    let dir = Dir::new("options");
    let (from, to) = (dir.0.join("f.root"), dir.0.join("out.root"));
    let f = FileWriter::create(&from, WriteOptions::new()).expect("create");
    let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("create");
    t.extend(events(10)).expect("create");
    t.finish().expect("create");
    f.finish().expect("create");
    let limits = rhizoid_io::ReadLimits::new().max_object_bytes(1000);
    let options = rhizoid_io::CompactOptions::new().read(ReadOptions::new().limits(limits));
    let err = rhizoid_io::compact(&from, &to, options).expect_err("past the limit");
    assert_eq!(err.kind(), ErrorKind::LimitExceeded, "{err}");
    assert!(!to.exists());
    rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()).expect("compact");
}

/// What places a tree of ROOT 3's layout has: in 32 bits.
#[derive(Root, Default)]
#[root(class = "TNtuple", version = 99)]
struct OldTree {
    n: i32,
    #[root(rename = "fBasketSeek", count = "n")]
    places: Vec<i32>,
}

/// A tree whose basket places are in 32 bits (ROOT 3's layout) names them
/// where they went, and no basket still as none; one that names a basket
/// where no record starts is refused, saying where.
#[test]
fn basket_places_of_32_bits_are_rewritten() {
    let dir = Dir::new("places");
    let (from, to) = (dir.0.join("f.root"), dir.0.join("out.root"));
    // The records "gone" had leave a gap before "a", so that it moves.
    let write = |past: i32| {
        let f = FileWriter::create(&from, WriteOptions::new()).expect("create");
        f.put("gone", &Named::new("gone", "g")).expect("create");
        f.put("a", &Named::new("a", "kept")).expect("create");
        f.finish().expect("create");
        let f = FileWriter::update(&from, UpdateOptions::new()).expect("update");
        f.remove("gone").expect("update");
        f.finish().expect("update");
        let at = place(&from);
        let f = FileWriter::update(&from, UpdateOptions::new()).expect("update");
        let places = vec![at + past, 0];
        f.put("t", &OldTree { n: 2, places }).expect("update");
        f.finish().expect("update");
        assert_eq!(place(&from), at);
        at
    };
    let before = write(0);
    rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()).expect("compact");
    let after = place(&to);
    assert_ne!(before, after);
    let tree = File::open(&to, ReadOptions::new())
        .expect("open")
        .get_dyn("t")
        .expect("t");
    assert_eq!(
        tree.get("fBasketSeek"),
        Some(&rhizoid_io::Value::from(vec![after, 0]))
    );

    let at = write(1) + 1;
    let err = rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new())
        .expect_err("inside a record");
    assert_eq!(err.kind(), ErrorKind::Malformed);
    let want = format!("a tree with a basket at {at}, where this file has no record");
    assert!(err.to_string().starts_with(&want), "{err}");
}

/// Where the record of "a" is in the file at `path`.
fn place(path: &Path) -> i32 {
    let file = File::open(path, ReadOptions::new()).expect("open");
    let key = file.keys().find(|k| k.name() == "a").expect("a");
    i32::try_from(key.offset().get()).expect("small")
}

/// A tree's object is compressed as it was: not at all, or with the
/// algorithm it was.
#[test]
fn trees_are_compressed_as_they_were() {
    use rhizoid_io::Compression;
    let dir = Dir::new("compression");
    let (from, to) = (dir.0.join("f.root"), dir.0.join("out.root"));
    for (compression, tag) in [
        (Compression::NONE, None),
        (Compression::lz4::<4>(), Some(*b"L4")),
        (Compression::zstd::<5>(), Some(*b"ZS")),
    ] {
        let options = WriteOptions::new().compression(compression);
        let f = FileWriter::create(&from, options).expect("create");
        let mut t = f.tree::<Event>("t", TreeOptions::new()).expect("create");
        t.extend(events(10)).expect("create");
        t.finish().expect("create");
        f.finish().expect("create");
        rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()).expect("compact");
        for path in [&from, &to] {
            let file = File::open(path, ReadOptions::new()).expect("open");
            let key = file.keys().find(|k| k.name() == "t").expect("t");
            let bytes = std::fs::read(path).expect("read");
            let at = usize::try_from(key.offset().get()).expect("small");
            // The length of the key, after its other lengths and its time.
            let key_len = usize::from(u16::from_be_bytes([bytes[at + 14], bytes[at + 15]]));
            let data = &bytes[at + key_len..];
            match tag {
                Some(tag) => assert_eq!(data[..2], tag, "{compression:?}"),
                None => assert_eq!(
                    key.stored_len() - u32::try_from(key_len).expect("small"),
                    key.object_len()
                ),
            }
        }
    }
}

/// `tree` with the baskets of each of its branches in the file `name`.
fn in_file(mut tree: rhizoid_io::DynObject, name: &str) -> rhizoid_io::DynObject {
    use rhizoid_io::Value;
    let mut list = tree
        .get("fBranches")
        .and_then(Value::as_object)
        .expect("branches")
        .clone();
    let branches = list.get("fObjects").and_then(Value::as_list);
    let moved = branches
        .expect("branches")
        .iter()
        .map(|b| {
            let mut branch = b.as_object().expect("a branch").clone();
            branch.set("fFileName", name);
            Value::from(branch)
        })
        .collect();
    list.set("fObjects", Value::List(moved));
    tree.set("fBranches", list);
    tree
}

/// Branches that keep their baskets in one other file are all copied from
/// it, each its own.
#[test]
fn branches_in_one_other_file_are_copied() {
    let dir = Dir::new("beside");
    let (other, from, to) = (
        dir.0.join("other.root"),
        dir.0.join("f.root"),
        dir.0.join("out.root"),
    );
    let (x, y) = (vec![1_i32, 2, 3], vec![0.5_f64, 1.5, 2.5]);
    let f = FileWriter::create(&other, WriteOptions::new()).expect("create");
    f.put_tree(
        "t",
        [("x", x.clone().into()), ("y", y.clone().into())],
        TreeOptions::new(),
    )
    .expect("create");
    f.finish().expect("create");
    let tree = File::open(&other, ReadOptions::new())
        .expect("open")
        .get_dyn("t")
        .expect("t");
    let f = FileWriter::create(&from, WriteOptions::new()).expect("create");
    f.put("t", &in_file(tree, "other.root")).expect("create");
    f.finish().expect("create");
    rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new()).expect("compact");
    std::fs::remove_file(&other).expect("alone");
    let file = File::open(&to, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("t").expect("t");
    let read = tree.column::<i32>("x").expect("x").read(..).expect("x");
    assert_eq!(read, x);
    let read = tree.column::<f64>("y").expect("y").read(..).expect("y");
    assert_eq!(read, y);
}

/// The processes (`TProcessID`) of a file that holds baskets only matter to
/// a tree with references, which is refused then, as one with a table of
/// them is; what else that file has does not.
#[test]
fn processes_beside_a_tree_matter_to_its_references_only() {
    let dir = Dir::new("processes");
    let to = dir.0.join("out.root");
    let refs = File::open(data("root_branch_ref.root"), ReadOptions::new()).expect("open");
    for (tree, beside, table) in [
        (
            "root_branch_ref_elsewhere.root",
            "root_branch_ref_elsewhere_e.root",
            true,
        ),
        (
            "root_unread_elsewhere.root",
            "root_unread_elsewhere_baskets.root",
            false,
        ),
    ] {
        let (from, other) = (dir.0.join(tree), dir.0.join(beside));
        std::fs::copy(data(tree), &from).expect("copy");
        std::fs::copy(data(beside), &other).expect("copy");
        let compact = || rhizoid_io::compact(&from, &to, rhizoid_io::CompactOptions::new());
        let f = FileWriter::update(&other, UpdateOptions::new()).expect("update");
        f.put("note", &Named::new("note", "")).expect("update");
        f.finish().expect("update");
        compact().expect("no process");
        let f = FileWriter::update(&other, UpdateOptions::new()).expect("update");
        f.copy_from(&refs, "ProcessID0").expect("update");
        f.finish().expect("update");
        if table {
            let err = compact().expect_err("a process");
            assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
            assert!(err.to_string().contains("`TProcessID`"), "{err}");
        } else {
            compact().expect("no table");
        }
    }
}
