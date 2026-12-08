//! Files merged, and objects copied from one file to another, without
//! decompressing what they hold. With `RHIZOID_ROOT`, ROOT reads them.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::objects::{Axis, Hist1, Named};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{ErrorKind, File, MergeOptions, Repeated, Root, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "MgHit", version = 1)]
struct Hit {
    id: i32,
    e: [f32; 2],
    #[root(std_string)]
    name: String,
}

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    #[root(count = "n")]
    pt: Vec<f32>,
    label: String,
    words: Vec<String>,
    hit: Hit,
    hits: Vec<Hit>,
}

#[derive(Root, Default)]
#[root(class = "MgOne", version = 1)]
struct One {
    a: i32,
}

#[derive(Root, Default)]
#[root(class = "MgOne", version = 1)]
struct OtherOne {
    b: f64,
}

fn event(file: usize, i: usize) -> Event {
    let int = |n: usize| i32::try_from(n).expect("small");
    let hit = |k: usize| Hit {
        id: int(k),
        e: [0.5, 1.5],
        name: "h".repeat(k + file),
    };
    Event {
        run: int(file),
        pt: vec![0.25; (i * file) % 5],
        label: "l".repeat(i % 7 + 10 * file),
        words: vec!["w".to_owned(); i % 3],
        hit: hit(i % 4),
        hits: (0..i % 4).map(hit).collect(),
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-merge-{tag}-{}", std::process::id()));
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

fn kind<T>(r: rhizoid_io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

/// What ROOT prints of the file at `path`, if there is a ROOT; it must not
/// complain of more than the dictionaries it has not. The file is closed
/// before ROOT ends.
fn root(path: &Path, body: &str) -> Option<String> {
    let root = std::env::var("RHIZOID_ROOT").ok()?;
    let run = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(format!("{{ TFile f(\"{}\"); {body} }}", path.display()))
        .output()
        .expect("run root");
    let stderr = String::from_utf8_lossy(&run.stderr);
    for line in stderr.lines().filter(|l| !l.contains("no dictionary")) {
        assert!(
            !line.contains("Error") && !line.contains("Warning"),
            "{stderr}"
        );
    }
    Some(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// Files of these many events each; the events of all of them.
fn files(dir: &Dir, sizes: &[usize]) -> (Vec<PathBuf>, Vec<Event>) {
    let mut paths = Vec::new();
    let mut all = Vec::new();
    for (file, &size) in sizes.iter().enumerate() {
        let path = dir.path(&format!("in{file}.root"));
        let events: Vec<Event> = (0..size).map(|i| event(file, i)).collect();
        rhizoid_io::create(&path, |f| {
            let options = TreeOptions::new().cluster_entries(20 + file as u64);
            let mut tree = f.tree_with::<Event>("t", options)?;
            tree.extend(&events)?;
            tree.finish()?;
            let options = RNTupleOptions::new().cluster_bytes(2000);
            let mut ntuple = f.rntuple_with::<Event>("d/nt", options)?;
            ntuple.extend(&events)?;
            ntuple.finish()?;
            f.put("d/same", &Named::new("same", "in all"))
        })
        .expect("write");
        paths.push(path);
        all.extend(events);
    }
    (paths, all)
}

fn rows<H>(rows: rhizoid_io::Result<H>) -> Vec<Event>
where
    H: Iterator<Item = rhizoid_io::Result<Event>>,
{
    let rows = rows.expect("rows");
    rows.map(|r| r.expect("a row")).collect()
}

#[test]
fn trees_and_rntuples_become_one() {
    let dir = Dir::new("one");
    let (paths, all) = files(&dir, &[50, 0, 33, 1]);
    let to = dir.path("out.root");
    let len = rhizoid_io::merge(&paths, &to).expect("merged");
    assert_eq!(len, std::fs::metadata(&to).expect("out").len());
    let file = File::open(&to).expect("open");
    assert!(file.check().expect("check").is_ok());
    let tree = file.tree("t").expect("tree");
    assert_eq!(rows(tree.rows::<Event>()), all);
    let clusters: Vec<u64> = tree.clusters().iter().map(|c| c.end).collect();
    assert_eq!(clusters, [20, 40, 50, 72, 83, 84]);
    let ntuple = file.rntuple("d/nt").expect("rntuple");
    assert_eq!(rows(ntuple.rows::<Event>()), all);
    // Any entry, across the files.
    let some = tree.column::<String>("label").expect("label");
    let wanted: Vec<_> = all[45..60].iter().map(|e| e.label.clone()).collect();
    assert_eq!(some.read(45..60).expect("read"), wanted);
    let ids = ntuple.read("hits._0.id", 48..52).expect("read");
    assert_eq!(ids.len(), 4);
    assert_eq!(file.get::<Named>("d/same").expect("same").title(), "in all");
    assert_eq!(file.keys().count(), 2);

    let body = "auto t = f.Get<TTree>(\"t\"); long n = 0; \
         for (int i = 0; i < t->GetEntries(); ++i) n += t->GetEntry(i); \
         t->Draw(\"run\", \"\", \"goff\"); double s = 0; \
         for (int i = 0; i < t->GetSelectedRows(); ++i) s += t->GetV1()[i]; \
         t->Draw(\"pt\", \"\", \"goff\"); long npt = t->GetSelectedRows(); \
         auto c = t->GetClusterIterator(0); int clusters = 0; \
         while (c() < t->GetEntries()) ++clusters; \
         printf(\"%lld %g %ld %d %g;\", t->GetEntries(), s, npt, clusters, t->GetMaximum(\"n\"));";
    if let Some(out) = root(&to, body) {
        let npt: usize = all.iter().map(|e| e.pt.len()).sum();
        let longest = all.iter().map(|e| e.pt.len()).max().expect("some");
        assert!(out.contains(&format!("84 69 {npt} 6 {longest};")), "{out}");
    }
    // Merged again, and extended.
    let twice = dir.path("twice.root");
    rhizoid_io::merge([&to, &to], &twice).expect("merged");
    rhizoid_io::update(&twice, |f| {
        let extend = rhizoid_io::IfExists::Extend;
        let mut tree = f.tree_with::<Event>("t", TreeOptions::new().if_exists(extend))?;
        tree.fill(event(9, 1))?;
        tree.finish()?;
        let options = RNTupleOptions::new().if_exists(extend);
        let mut ntuple = f.rntuple_with::<Event>("d/nt", options)?;
        ntuple.fill(event(9, 1))?;
        ntuple.finish()
    })
    .expect("extended");
    let file = File::open(&twice).expect("open");
    let wanted = [all.clone(), all, vec![event(9, 1)]].concat();
    assert_eq!(rows(file.tree("t").expect("tree").rows::<Event>()), wanted);
    let ntuple = file.rntuple("d/nt").expect("rntuple");
    assert_eq!(rows(ntuple.rows::<Event>()), wanted);
}

/// Every column of every tree and `RNTuple` of the fixtures, twice.
#[test]
fn what_others_wrote_is_merged() {
    let dir = Dir::new("others");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let (mut merged, mut columns, mut refused) = (0, 0, Vec::new());
    for entry in std::fs::read_dir(data).expect("data") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|e| e != "root") {
            continue;
        }
        let file = File::open(&path).expect("open");
        let to = dir.path("out.root");
        let first = MergeOptions::new().repeated(Repeated::First);
        if let Err(e) = first.merge([&path, &path], &to) {
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{}: {e}", path.display());
            refused.push(format!("{}: {e}", path.display()));
            continue;
        }
        merged += 1;
        let out = File::open(&to).expect("open");
        assert!(out.check().expect("check").is_ok(), "{}", path.display());
        let twice = |read: Column, all: Column, name: &str| {
            let n = read.len();
            assert_eq!(all.len(), 2 * n, "{}: {name}", path.display());
            let text = |c: &Column, i: usize| format!("{:?}", c.get(i));
            for i in 0..n {
                assert_eq!(text(&all, i), text(&read, i), "{name} {i}");
                assert_eq!(text(&all, n + i), text(&read, i), "{name} {i}");
            }
        };
        for key in file.keys() {
            match key.class_name() {
                "TTree" | "TNtuple" => {
                    let a = file.tree(key.name()).expect("tree");
                    let b = out.tree(key.name()).expect("tree");
                    assert_eq!(b.len(), 2 * a.len());
                    for branch in a.readable_branches() {
                        let name = branch.unique_name();
                        let Ok(read) = a.read(name, ..) else { continue };
                        twice(read, b.read(name, ..).expect(name), name);
                        columns += 1;
                    }
                }
                "ROOT::RNTuple" => {
                    let a = file.rntuple(key.name()).expect("rntuple");
                    let b = out.rntuple(key.name()).expect("rntuple");
                    assert_eq!(b.len(), 2 * a.len());
                    for field in a.fields() {
                        let name = field.name();
                        let Ok(read) = a.read(name, ..) else { continue };
                        twice(read, b.read(name, ..).expect(name), name);
                        columns += 1;
                    }
                }
                _ => {}
            }
        }
        let body = "for (auto k : *f.GetListOfKeys()) { auto t = dynamic_cast<TTree*>(f.Get(k->GetName())); \
             if (t) printf(\"%s %lld;\", t->GetName(), t->GetEntries()); }";
        if path.ends_with("root_tree.root") || path.ends_with("uproot_trees.root") {
            assert!(root(&to, body).is_none_or(|out| out.contains(';')));
        }
    }
    assert!(
        merged > 10 && columns > 100,
        "{merged} {columns} {refused:?}"
    );
}

#[test]
fn what_is_repeated_is_as_asked() {
    let dir = Dir::new("repeated");
    let axis = || Axis::uniform(2, 0.0, 1.0).expect("axis");
    let mut paths = Vec::new();
    for i in 1..=3_u8 {
        let path = dir.path(&format!("h{i}.root"));
        let cells = vec![f64::from(i); 4];
        let h = Hist1::<f64>::new("h", "h", axis());
        let h = h.with_values_flow(cells).expect("cells");
        rhizoid_io::create(&path, |f| f.put("h", &h)).expect("write");
        paths.push(path);
    }
    let to = dir.path("out.root");
    assert_eq!(
        kind(rhizoid_io::merge(&paths, &to)),
        ErrorKind::AlreadyExists
    );
    let cells = |name: &str| {
        let h: Hist1<f64> = File::open(&to).expect("open").get(name).expect(name);
        h.values()[0]
    };
    let options = MergeOptions::new().repeated(Repeated::First);
    options.merge(&paths, &to).expect("merged");
    assert_eq!(cells("h").to_bits(), 1.0_f64.to_bits());
    let options = MergeOptions::new().repeated(Repeated::Cycles);
    options.merge(&paths, &to).expect("merged");
    let all = ["h;1", "h;2", "h;3"].map(cells);
    assert!(
        all.iter()
            .zip([1.0, 2.0, 3.0])
            .all(|(a, b)| a.to_bits() == f64::to_bits(b))
    );
    let body = "printf(\"%g;\", f.Get<TH1D>(\"h;2\")->GetBinContent(1));";
    assert!(root(&to, body).is_none_or(|out| out.contains("2;")));
}

#[test]
fn what_does_not_go_together_is_refused() {
    let dir = Dir::new("refused");
    let path = |name: &str| dir.path(name);
    let to = path("out.root");
    let tree = |name: &str, column: Column| {
        rhizoid_io::create(path(name), |f| f.put_tree("t", [("x", column)])).expect("write");
    };
    tree("floats.root", vec![0.5_f32].into());
    tree("doubles.root", vec![0.5_f64].into());
    tree("lists.root", vec![vec![0.5_f32]].into());
    rhizoid_io::create(path("two.root"), |f| {
        f.put_tree("t", [("x", vec![0.5_f32].into()), ("y", vec![1].into())])
    })
    .expect("write");
    rhizoid_io::create(path("note.root"), |f| f.put("t", &Named::new("t", ""))).expect("write");
    for (other, wanted) in [
        ("doubles.root", ErrorKind::InvalidInput),
        ("lists.root", ErrorKind::InvalidInput),
        ("two.root", ErrorKind::InvalidInput),
        ("note.root", ErrorKind::ClassMismatch),
    ] {
        let merged = rhizoid_io::merge([path("floats.root"), path(other)], &to);
        let e = merged.expect_err(other);
        assert_eq!(e.kind(), wanted, "{e}");
        assert!(e.to_string().contains(other), "{e}");
    }
    for (name, column) in [
        ("a.root", Column::from(vec![1_i32])),
        ("b.root", vec![1.5_f64].into()),
    ] {
        rhizoid_io::create(path(name), |f| f.put_rntuple("nt", [("x", column)])).expect("write");
    }
    let merged = rhizoid_io::merge([path("a.root"), path("b.root")], &to);
    assert_eq!(kind(merged), ErrorKind::InvalidInput);
    // One class version, two descriptions.
    rhizoid_io::create(path("one.root"), |f| f.put("one", &One::default())).expect("write");
    rhizoid_io::create(path("other.root"), |f| f.put("other", &OtherOne::default()))
        .expect("write");
    let merged = rhizoid_io::merge([path("one.root"), path("other.root")], &to);
    assert_eq!(kind(merged), ErrorKind::Unsupported);
    let none: [PathBuf; 0] = [];
    assert_eq!(kind(rhizoid_io::merge(none, &to)), ErrorKind::InvalidInput);
    let itself = rhizoid_io::merge([path("a.root")], path("a.root"));
    assert_eq!(kind(itself), ErrorKind::InvalidInput);
    // An `RNTuple` with an attribute set (`tests/cross/root_ntuple_attributes.C`),
    // which a merge would drop.
    let attributes =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_attributes.root");
    let e = rhizoid_io::merge([&attributes], &to).expect_err("attribute sets");
    assert_eq!(
        e.to_string(),
        format!(
            "an RNTuple with attribute sets (in key `nt`, in file `{}`)",
            attributes.display()
        )
    );
}

/// A file of a directory that is in itself, as no writer makes.
#[test]
fn directories_in_themselves_are_refused() {
    let dir = Dir::new("loop");
    let (from, to) = (dir.path("in.root"), dir.path("out.root"));
    rhizoid_io::create(&from, |f| f.mkdir("sub").map(drop)).expect("write");
    let mut bytes = std::fs::read(&from).expect("read");
    // Directory records: a version (5), two dates, the sizes of the keys and
    // of the name, and where the directory, its parent and its keys are.
    let begin = 100_i32.to_be_bytes();
    let records: Vec<usize> = (0..bytes.len() - 30)
        .filter(|&at| {
            let parent = &bytes[at + 22..at + 26];
            bytes[at..at + 2] == [0, 5] && (parent == begin || bytes[at + 18..at + 22] == begin)
        })
        .collect();
    assert_eq!(records.len(), 2, "{records:?}");
    let (root, sub) = (records[0], records[1]);
    for (field, len) in [(10, 4), (26, 4)] {
        bytes.copy_within(root + field..root + field + len, sub + field);
    }
    std::fs::write(&from, &bytes).expect("write");
    let merged = rhizoid_io::merge([&from], &to);
    let e = merged.expect_err("a directory in itself");
    assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
}

#[test]
fn objects_are_copied() {
    let dir = Dir::new("copy");
    let (paths, all) = files(&dir, &[40]);
    let from = File::open(&paths[0]).expect("open");
    let to = dir.path("out.root");
    let zstd = WriteOptions::new().compression(rhizoid_io::Compression::NONE);
    zstd.create(&to)
        .expect("create")
        .scope(|f| {
            f.put("kept", &Named::new("kept", ""))?;
            f.copy_from(&from, "t")?;
            f.mkdir("sub")?.copy_from(&from, "d/nt;1")?;
            f.copy_from(&from, "d")?;
            for (path, wanted) in [
                ("t", ErrorKind::AlreadyExists),
                ("d", ErrorKind::AlreadyExists),
                ("none", ErrorKind::NotFound),
                ("d/nt;7", ErrorKind::NotFound),
                ("none/t", ErrorKind::NotFound),
            ] {
                assert_eq!(kind(f.copy_from(&from, path)), wanted, "{path}");
            }
            Ok::<_, rhizoid_io::Error>(())
        })
        .expect("copied");
    let check = |copied: &[&str]| {
        let file = File::open(&to).expect("open");
        assert!(file.check().expect("check").is_ok());
        assert_eq!(rows(file.tree("t").expect("tree").rows::<Event>()), all);
        for path in copied {
            let ntuple = file.rntuple(path).expect(path);
            assert_eq!(rows(ntuple.rows::<Event>()), all);
        }
        assert_eq!(file.get::<Named>("d/same").expect("same").title(), "in all");
        // As it was compressed, in a file that is not.
        let disk = |f: &File| f.tree("t").expect("tree").branches()[0].compressed_bytes();
        assert_eq!(disk(&file), disk(&from));
    };
    check(&["sub/nt", "d/nt"]);
    // Into a file that is there.
    rhizoid_io::update(&to, |f| f.mkdir("later")?.copy_from(&from, "d/nt")).expect("update");
    check(&["sub/nt", "d/nt", "later/nt"]);
    let body = "auto t = f.Get<TTree>(\"t\"); for (int i = 0; i < t->GetEntries(); ++i) t->GetEntry(i); \
         printf(\"%lld;\", t->GetEntries());";
    assert!(root(&to, body).is_none_or(|out| out.contains("40;")));
}

/// A tree copied from a later cycle of its name is the first of its name
/// where it goes (`tests/data/root_cycles.root` has `t;1` and `t;2`).
#[test]
fn a_copy_is_the_first_cycle() {
    let dir = Dir::new("cycle");
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_cycles.root");
    let from = File::open(from).expect("open");
    let to = dir.path("out.root");
    WriteOptions::new()
        .create(&to)
        .expect("create")
        .scope(|f| f.copy_from(&from, "t;2"))
        .expect("copy");
    let file = File::open(&to).expect("open");
    let keys: Vec<(String, u16)> = file
        .keys()
        .map(|k| (k.name().to_owned(), k.cycle()))
        .collect();
    assert_eq!(keys, [("t".to_owned(), 1)]);
    assert_eq!(
        file.tree("t").expect("tree").len(),
        from.tree("t;2").expect("tree").len()
    );
}
