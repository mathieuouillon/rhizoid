//! What ROOT's users write and tests seldom do (`tests/cross/root_odd.C`):
//! counts of every type, truncated numbers, strings at the limits, unsplit
//! objects, baskets kept in the tree object, offsets made from counts. The
//! values are those the macro computes.

#![cfg(feature = "derive")]

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::objects::Named;
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, Tree, UpdateOptions, Value};

fn file(name: &str) -> File {
    File::open(path(name), ReadOptions::new()).expect("open")
}

fn path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/root_odd_{name}.root"))
}

fn numbers(v: &Value, out: &mut Vec<f64>) {
    match v {
        Value::Array(a) => out.extend(a.to_f64_vec()),
        Value::List(items) => items.iter().for_each(|i| numbers(i, out)),
        Value::Bool(b) => out.push(f64::from(u8::from(*b))),
        v => out.extend(v.as_f64()),
    }
}

/// The numbers in each entry of a column.
fn entries(column: &Column) -> Vec<Vec<f64>> {
    let entry = |i| {
        let mut out = Vec::new();
        numbers(&column.get(i).expect("an entry"), &mut out);
        out
    };
    (0..column.len()).map(entry).collect()
}

fn read(tree: &Tree, name: &str) -> Column {
    tree.read(name, ..).unwrap_or_else(|e| panic_with(name, &e))
}

#[expect(clippy::panic, reason = "a test's message")]
fn panic_with(name: &str, e: &rhizoid_io::Error) -> ! {
    panic!("{name}: {e}")
}

/// Checks the numbers of a branch, entry by entry.
fn check(tree: &Tree, name: &str, wanted: impl Fn(usize) -> Vec<f64>) {
    let found = entries(&read(tree, name));
    let len = u64::try_from(found.len()).expect("small");
    assert!(len > 0 && len == tree.len(), "{name}: {len} entries");
    for (e, found) in found.iter().enumerate() {
        let wanted = wanted(e);
        let near = |(a, b): (&f64, &f64)| (a - b).abs() <= 1e-3 * a.abs().max(1.0);
        assert!(
            found.len() == wanted.len() && found.iter().zip(&wanted).all(near),
            "{name} {e}: {found:?}, not {wanted:?}"
        );
    }
}

fn f(i: usize) -> f64 {
    f64::from(u32::try_from(i).expect("small"))
}

/// The length of the entry of a string branch.
fn length(v: &Value) -> usize {
    v.as_str().expect("a string").len()
}

fn object(v: &Value) -> &DynObject {
    v.as_object().expect("an object")
}

/// The numbers of a member, in whichever base it is.
fn member(o: &DynObject, name: &str) -> Vec<f64> {
    let mut out = Vec::new();
    numbers(o.member(name).expect(name), &mut out);
    out
}

#[test]
fn counts_of_every_type() {
    let tree = file("leaves").tree("counted").expect("tree");
    let each = |n: usize, of: &dyn Fn(usize) -> f64| (0..n).map(of).collect::<Vec<f64>>();
    check(&tree, "fb", |e| each(e % 5, &|k| f(e) + f(k) / 4.0));
    check(&tree, "fs", |e| each(e % 3, &|k| f(e) - f(k)));
    check(&tree, "fi", |e| {
        each(3 * (e % 4), &|i| f(100 * e + 10 * (i / 3) + i % 3))
    });
    check(&tree, "fl", |e| each(4 * (e % 2), &|i| f(e + i % 4)));
    check(&tree, "fz", |_| Vec::new());
    check(&tree, "fo", |e| each(e % 5, &|k| f((e + k) % 2)));
}

#[test]
fn arrays_of_more_dimensions() {
    let tree = file("leaves").tree("fixed").expect("tree");
    check(&tree, "m", |e| (0..6).map(|k| f(e) + f(k) / 8.0).collect());
    check(&tree, "c", |e| (0..8).map(|k| f(10 * e + k)).collect());
    check(&tree, "one", |e| vec![-f(e)]);
    check(&tree, "big", |e| (0..600).map(|k| f(e + k)).collect());
    check(&tree, "o", |e| (0..4).map(|k| f((e >> k) & 1)).collect());
    let u = tree.column::<u64>("u").expect("u").read(..).expect("read");
    assert!((0..40_u64).eq(u.iter().map(|u| u64::MAX - u)));
}

/// Numbers of 8 to 20 bits: within what those hold.
#[test]
fn truncated_numbers() {
    let tree = file("leaves").tree("packed").expect("tree");
    for name in ["d", "db", "h"] {
        check(&tree, name, |e| vec![f(e) / 4.0]);
    }
    for (name, step) in [("dr", 10.0 / 256.0), ("hr", 10.0 / 64.0)] {
        for (e, found) in entries(&read(&tree, name)).iter().enumerate() {
            assert!(
                (found[0] - f(e) / 4.0).abs() <= step,
                "{name} {e} {found:?}"
            );
        }
    }
    check(&tree, "da", |_| vec![-0.5, 0.0, 0.5]);
    check(&tree, "dv", |e| (0..e % 4).map(|k| f(e + k)).collect());
    check(&tree, "ha", |e| (0..3).map(|k| f(e + k)).collect());
}

#[test]
fn lists_of_leaves() {
    let tree = file("leaves").tree("lists").expect("tree");
    let [mixed, arrays, texts] = ["m", "a", "x"].map(|name| read(&tree, name));
    for e in 0..40 {
        let v = mixed.get(e).expect("m");
        let list = object(&v);
        let found: Vec<f64> = ["d", "i", "s", "b", "o", "l"]
            .iter()
            .flat_map(|n| member(list, n))
            .collect();
        let even = f(usize::from(e % 2 == 0));
        let wanted = [
            f(e) / 2.0,
            f(e),
            -f(e),
            f(e),
            even,
            f(e) * 1_099_511_627_776.0,
        ];
        assert_eq!(found, wanted);
        let v = arrays.get(e).expect("a");
        assert_eq!(member(object(&v), "x"), [f(e), f(e + 1), f(e + 2)]);
        assert_eq!(member(object(&v), "k"), [f(e), f(e) - 1.0]);
        let v = texts.get(e).expect("x");
        let name = object(&v).get("name").expect("a name");
        assert_eq!(length(name), [0, 1, 254, 255][e % 4]);
        assert_eq!(member(object(&v), "n"), [-f(e)]);
    }
}

#[test]
fn strings_at_the_limits() {
    const LENGTHS: [usize; 8] = [0, 1, 253, 254, 255, 256, 257, 900];
    let tree = file("leaves").tree("strings").expect("tree");
    let read = |name: &str| {
        tree.column::<String>(name)
            .expect(name)
            .read(..)
            .expect(name)
    };
    let (c, d, s) = (read("c"), read("d"), read("s"));
    for e in 0..40 {
        let letter = char::from(b'a' + u8::try_from(e % 26).expect("small"));
        assert_eq!(c[e], letter.to_string().repeat(LENGTHS[e % 8]));
        assert_eq!((d[e].as_str(), s[e].len()), ("same", LENGTHS[(e + 3) % 8]));
    }
}

#[test]
fn names_of_any_letters() {
    let file = file("leaves");
    let tree = file.tree("names").expect("tree");
    assert_eq!(tree.branches().len(), 12);
    for b in tree.branches() {
        check(&tree, b.name(), |e| vec![f(e)]);
    }
    for (name, columns) in [("nt", 3), ("nd", 2)] {
        assert_eq!(file.tree(name).expect(name).branches().len(), columns);
    }
    check(&file.tree("nt").expect("nt"), "z", |e| vec![f(e) + 2.0]);
    check(&file.tree("nd").expect("nd"), "x", |e| vec![f(e) / 3.0]);
    let none = file.tree("none").expect("none");
    assert_eq!((none.len(), read(&none, "vf").len()), (0, 0));
    assert!(file.tree("bare").expect("bare").is_empty());
    // Entries of no branch.
    assert_eq!(file.tree("counts").expect("counts").len(), 7);
}

#[test]
fn standard_collections() {
    let tree = file("objects").tree("stl").expect("tree");
    let n = |e: usize, x: f64| vec![x; e % 4];
    check(&tree, "vf", |e| n(e, f(e)));
    check(&tree, "vb", |e| n(e, f(e % 2)));
    check(&tree, "vc", |e| n(e, 97.0 + f(e % 4)));
    check(&tree, "vv", |e| vec![f(e); (e % 4) * (e % 3)]);
    check(&tree, "v3", |e| vec![-f(e); (e % 4) * 2 * (e % 2)]);
    check(&tree, "ld", |e| n(e, f(e) / 2.0));
    check(&tree, "dq", |e| n(e, -f(e)));
    check(&tree, "mi", |e| (0..e % 4).map(|k| f(k / 2)).collect());
    check(&tree, "vd", |e| n(e, f(e) / 8.0));
    check(&tree, "vl", |e| n(e, f(e) * 8_589_934_592.0));
    check(&tree, "vset", |e| [f(e), f(e + 1)].repeat(e % 4));
    for name in ["msd.second", "vp.second", "mm.second"] {
        check(&tree, name, |e| n(e, f(e)));
    }
    check(&tree, "miv.second", |e| vec![f(e); (0..e % 4).sum()]);
    for name in ["vs", "vt"] {
        let column = read(&tree, name);
        for e in 0..40 {
            let v = column.get(e).expect("an entry");
            let lens: Vec<usize> = v.as_list().expect("a list").iter().map(length).collect();
            assert_eq!(lens, vec![e; e % 4], "{name}");
        }
    }
    for name in ["v3v", "v3w"] {
        let column = read(&tree, name);
        for e in 0..40 {
            let v = column.get(e).expect("an entry");
            let items = v.as_list().expect("a list");
            assert_eq!(items.len(), e % 4, "{name}");
            for item in items {
                assert_eq!(member(object(item), "fX"), [f(e)], "{name}");
                assert_eq!(member(object(item), "fZ"), [2.0], "{name}");
            }
        }
    }
}

#[derive(rhizoid_io::Root)]
#[root(class = "TVector3", version = 3)]
struct Vector {
    #[root(rename = "fX")]
    x: f64,
}

/// Objects of ROOT's own classes, split or not: `TBranchObject` too.
#[test]
fn objects_of_roots_classes() {
    let file = file("objects");
    let tree = file.tree("root").expect("tree");
    check(&tree, "ca.fX", |e| vec![f(e); e % 4]);
    let objects = |name: &str| {
        let column = read(&tree, name);
        (0..40)
            .map(|e| column.get(e).expect("an entry"))
            .collect::<Vec<_>>()
    };
    for (e, v) in objects("cu").iter().enumerate() {
        assert_eq!(object(v).class(), "TClonesArray");
        let items = object(v).get("fObjects").and_then(Value::as_list);
        let items = items.expect("objects");
        assert_eq!(items.len(), e % 4);
        for (k, item) in items.iter().enumerate() {
            assert_eq!(member(object(item), "fX"), [f(k)]);
            assert_eq!(member(object(item), "fY"), [f(e)]);
            assert_eq!(member(object(item), "fZ"), [2.0]);
        }
    }
    // As a list, in rows.
    let rows = tree.rows_of::<(Vec<Vector>,)>(["cu"]).expect("rows");
    for (e, row) in rows.enumerate() {
        let xs: Vec<f64> = row.expect("a row").0.iter().map(|v| v.x).collect();
        assert_eq!(xs, (0..e % 4).map(f).collect::<Vec<_>>());
    }
    // An array has a length of its own.
    let mut rows = tree.rows_of::<([Vector; 2],)>(["cu"]).expect("rows");
    assert!(rows.next().expect("a row").is_err());
    for name in ["lv", "lu"] {
        for (e, v) in objects(name).iter().enumerate() {
            assert_eq!(member(object(v), "fE"), [f(e + 3)], "{name}");
            let p = object(v).get("fP").expect("fP");
            assert_eq!(member(object(p), "fX"), [f(e)], "{name}");
        }
    }
    for (e, v) in objects("vec").iter().enumerate() {
        assert_eq!(member(object(v), "fElements"), [f(e), f(e + 1), f(e + 2)]);
    }
    for (e, v) in objects("os").iter().enumerate() {
        assert_eq!(length(object(v).get("fString").expect("fString")), e);
    }
    for (e, v) in objects("bits").iter().enumerate() {
        let bits = member(object(v), "fAllBits");
        assert_eq!(bits.len(), e / 8 + 1);
        let byte = bits[e / 8];
        assert!((byte - f(1 << (e % 8))).abs() < 0.5, "{e} {bits:?}");
    }
    let title = objects("fTitle");
    assert!((0..40).all(|e| length(&title[e]) == 300 * (e % 2)));
    let text = objects("str");
    assert!((0..40).all(|e| length(&text[e]) == e % 3 * 200));
    for (e, v) in objects("ref").iter().enumerate() {
        let id = object(v).get("fUniqueID").and_then(Value::as_i64);
        assert_eq!(id.is_some_and(|id| id > 0), e % 2 == 1);
    }
}

#[test]
fn objects_under_keys() {
    let file = file("objects");
    let list = file.get_dyn("list").expect("list");
    let items = list
        .get("fObjects")
        .and_then(Value::as_list)
        .expect("items");
    // The same object twice: the second, a reference to the first.
    let index = list.index();
    let names: Vec<&str> = items
        .iter()
        .map(|i| {
            index
                .resolve(i)
                .expect("an object")
                .str("fName")
                .expect("name")
        })
        .collect();
    assert_eq!(names, ["a", "b", "a"]);
    let first = object(&items[0]).id();
    assert!(first.is_some());
    assert_eq!(
        items[2].as_object_ref().map(rhizoid_io::ObjectRef::id),
        first
    );
    let options = list
        .get("fOptions")
        .and_then(Value::as_list)
        .expect("options");
    assert_eq!(options[0].as_str(), Some("option of a"));
    let array = file.get_dyn("arr").expect("arr");
    let items = array
        .get("fObjects")
        .and_then(Value::as_list)
        .expect("items");
    assert_eq!(
        items.iter().filter(|i| i.is_null()).count(),
        items.len() - 1
    );
    assert_eq!(
        file.get_dyn("pl").expect("pl").f64("fVal").expect("value"),
        1_099_511_627_776.0
    );
    let matrix = file.get_dyn("mat").expect("mat");
    assert_eq!(member(&matrix, "fElements"), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    // Member by member, or one by one.
    for (name, holes) in [("together", false), ("apart", false), ("holed", true)] {
        let array = file.get_dyn(name).expect(name);
        let items = array
            .get("fObjects")
            .and_then(Value::as_list)
            .expect("items");
        let items: Vec<Option<[f64; 2]>> = items
            .iter()
            .map(|v| {
                let item = v.as_object()?;
                Some([member(item, "fX")[0], member(item, "fY")[0]])
            })
            .collect();
        let wanted = (0..if holes { 4 } else { 5 })
            .map(|k| (!holes || k % 2 == 1).then(|| [f(k), f(10 * k)]));
        assert_eq!(items, wanted.collect::<Vec<_>>(), "{name}");
    }
    assert_eq!(file.get::<Vec<i32>>("vi").expect("vi"), [1, 2, 3]);
    assert_eq!(file.get::<String>("text").expect("text").len(), 400);
    let process = file.get_dyn("ProcessID0").expect("a process ID");
    assert_eq!(process.str("fTitle").expect("a title").len(), 36);
    assert_eq!(file.diagnostics(), []);
}

/// The trees of the layout file are of the same three branches.
fn check_tree(file: &File, name: &str, xs: &[usize]) {
    let tree = file.tree(name).expect(name);
    assert_eq!(
        tree.len(),
        u64::try_from(xs.len()).expect("small"),
        "{name}"
    );
    check(&tree, "x", |e| vec![f(xs[e])]);
    check(&tree, "n", |e| vec![f(xs[e] % 4)]);
    check(&tree, "y", |e| (0..xs[e] % 4).map(|k| f(k) + 0.5).collect());
    // From the middle of a basket, too.
    for e in [1, xs.len() / 2, xs.len() - 1] {
        let at = u64::try_from(e).expect("small");
        let one = tree.read("x", at..at + 1).expect("x");
        assert_eq!(entries(&one), [[f(xs[e])]], "{name} {e}");
    }
}

#[test]
fn trees_saved_in_any_state() {
    let file = file("layout");
    let all: Vec<usize> = (0..100).collect();
    // Baskets in the tree object, after some on disk.
    check_tree(&file, "kept", &all);
    check_tree(&file, "saved;1", &all[..60]);
    for name in ["saved", "clusters", "friends"] {
        check_tree(&file, name, &all);
    }
    check_tree(&file, "fast", &[all.clone(), all.clone()].concat());
    let part: Vec<usize> = all.iter().copied().filter(|x| x % 3 == 1).collect();
    check_tree(&file, "part", &part);
    let left = file.tree("circular").expect("tree").len();
    check_tree(
        &file,
        "circular",
        &all[100 - usize::try_from(left).expect("small")..],
    );
    let ends = |name: &str| -> Vec<u64> {
        let tree = file.tree(name).expect(name);
        tree.clusters().iter().map(|c| c.end).collect()
    };
    assert_eq!(ends("clusters"), [10, 20, 25, 32, 39, 46, 53, 60, 100]);
    assert_eq!(file.tree("dropped").expect("dropped").branches().len(), 2);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// Entry offsets made from counts, and what has none to be made from.
#[test]
fn offsets_from_counts() {
    let file = file("layout");
    for (name, len) in [("features", 100), ("features_kept", 102)] {
        let tree = file.tree(name).expect(name);
        let n = |e: usize| match e {
            100 => 3,
            101 => 1,
            e => e % 4,
        };
        check(&tree, "y", |e| (0..n(e)).map(|k| f(k) + 0.5).collect());
        check(&tree, "vf", |e| vec![f(e); n(e)]);
        let c = tree.column::<String>("c").expect("c").read(..).expect("c");
        let lens: Vec<usize> = c.iter().map(String::len).collect();
        let mut wanted: Vec<usize> = (0..100).map(|e| e % 30).collect();
        wanted.extend([1, 0]);
        assert_eq!(lens, wanted[..len], "{name}");
    }
}

/// Arrays behind pointers: a byte before them.
#[test]
fn offsets_of_arrays_behind_pointers() {
    let tree = file("objects").tree("pointers").expect("tree");
    check(&tree, "cc.fA", |e| {
        (0..e % 4).map(|k| f(e) + f(k)).collect()
    });
    check(&tree, "cc.fD", |e| {
        (0..e % 4).map(|k| f(e) - f(k)).collect()
    });
}

/// An entry as long as a basket's offsets are many: they are still there.
#[test]
fn an_entry_as_long_as_the_offsets() {
    let tree = file("layout").tree("exact").expect("tree");
    let c = tree.column::<String>("c").expect("c").read(..).expect("c");
    assert_eq!(c, ["e".repeat(995)]);
}

#[test]
fn pointers_to_nothing() {
    let tree = file("objects").tree("null").expect("tree");
    let column = read(&tree, "a");
    for e in 0..40 {
        let v = column.get(e).expect("an entry");
        if e % 2 == 1 {
            assert!(v.is_null(), "{e} {v:?}");
        } else {
            assert_eq!(object(&v).class(), "Concrete");
            assert_eq!(member(object(&v), "fX"), [f(e)]);
        }
    }
}

#[test]
fn a_codec_to_each_branch() {
    let tree = file("layout").tree("codecs").expect("tree");
    for name in ["zlib", "lzma", "lz4", "zstd"] {
        check(&tree, name, |e| vec![f(e)]);
    }
    let raw = tree
        .column::<i32>("raw")
        .expect("raw")
        .read(..)
        .expect("raw");
    let mut r = 12345_u32;
    for found in raw {
        r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        assert_eq!(found, r.cast_signed());
    }
}

#[test]
fn keys_of_any_name() {
    let file = file("layout");
    let title = |name: &str| file.get::<Named>(name).expect(name).title().to_owned();
    assert_eq!(title("cycled"), "4");
    assert_eq!(
        (title("cycled;1"), title("cycled;3")),
        ("1".into(), "3".into())
    );
    assert!(file.get::<Named>("cycled;2").is_err());
    assert!(file.get::<Named>("gone").is_err());
    assert_eq!(title("dir/cycled"), "in dir");
    assert_eq!(title(&"n".repeat(300)), "a long name");
    assert_eq!(title("été \t name"), "letters");
    assert_eq!(title("title").len(), 20_000);
    assert!(file.get_dyn("dir/a/b/c/h").is_ok());
    assert!(file.check().expect("check").is_ok());
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("rhizoid-odd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Copied, updated and merged: baskets a tree's object keeps are written
/// as baskets of their own in the merged file, as ROOT's `hadd` does.
#[test]
fn files_like_these_are_rewritten() {
    let dir = Dir::new();
    let all: Vec<usize> = (0..100).collect();
    let check_all = |path: &Path| {
        let file = File::open(path, ReadOptions::new()).expect("open");
        assert!(file.check().expect("check").is_ok());
        for name in ["kept", "saved", "clusters", "friends"] {
            check_tree(&file, name, &all);
        }
        check_tree(&file, "fast", &[all.clone(), all.clone()].concat());
    };
    let copy = dir.0.join("copy.root");
    rhizoid_io::compact(path("layout"), &copy, rhizoid_io::CompactOptions::new())
        .expect("compacted");
    check_all(&copy);
    let f = FileWriter::update(&copy, UpdateOptions::new()).expect("updated");
    f.remove("saved;1").expect("updated");
    f.put("more", &Named::new("more", "")).expect("updated");
    f.finish().expect("updated");
    check_all(&copy);
    let merged = dir.0.join("merged.root");
    rhizoid_io::merge(
        [path("layout"), path("layout")],
        &merged,
        rhizoid_io::MergeOptions::new(),
    )
    .expect("merged");
    let file = File::open(&merged, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let twice = [all.clone(), all.clone()].concat();
    for name in ["kept", "saved", "clusters", "friends"] {
        check_tree(&file, name, &twice);
    }
    check_tree(&file, "fast", &[twice.clone(), twice].concat());
    let leaves = [path("leaves"), path("leaves")];
    rhizoid_io::merge(&leaves, &merged, rhizoid_io::MergeOptions::new()).expect("merged");
    let file = File::open(&merged, ReadOptions::new()).expect("open");
    for name in ["counted", "fixed", "packed", "strings", "nt"] {
        let alone = self::file("leaves").tree(name).expect(name);
        let tree = file.tree(name).expect(name);
        for b in alone.readable_branches() {
            let part = entries(&read(&alone, b.name()));
            let whole = entries(&read(&tree, b.name()));
            assert_eq!(whole, [part.clone(), part].concat(), "{name} {}", b.name());
        }
    }
}
