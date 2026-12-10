//! Branches ROOT writes that rhizoid could not read, one tree of
//! `root_unread.root` for each (`tests/cross/root_unread.C`): every value
//! the macro wrote is read back.

use std::path::Path;

use rhizoid_io::columnar::{Column, Scalars};
use rhizoid_io::tree::Tree;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, UpdateOptions, Value, WriteOptions};

fn file() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread.root");
    File::open(path, ReadOptions::new()).expect("open")
}

/// Every entry of a column, as values.
fn values(tree: &Tree, name: &str) -> Vec<Value> {
    tree.column::<Value>(name)
        .expect(name)
        .read(..)
        .expect(name)
}

fn object(v: &Value) -> &DynObject {
    v.as_object()
        .unwrap_or_else(|| unreachable!("an object: {v:?}"))
}

fn list(v: &Value) -> &[Value] {
    v.as_list().unwrap_or_else(|| unreachable!("a list: {v:?}"))
}

fn num(o: &DynObject, name: &str) -> f64 {
    o.f64(name).expect(name)
}

/// The hit of track `k` of entry `e`: null for odd `k`, of the derived
/// class in odd entries.
fn check_hit(hit: &Value, e: u8, k: u8) {
    if k % 2 == 1 {
        assert!(hit.is_null(), "{e} {k}: {hit:?}");
        return;
    }
    let hit = object(hit);
    let class = if e % 2 == 1 {
        "UnreadSubHit"
    } else {
        "UnreadHit"
    };
    assert_eq!(hit.class(), class, "{e} {k}");
    assert_eq!(
        num(hit, "fId"),
        f64::from(100 * u16::from(e) + u16::from(k))
    );
    assert_eq!(num(hit, "fE"), 0.25 * f64::from(k));
    if e % 2 == 1 {
        assert_eq!(num(hit, "fW"), -f64::from(e));
    }
}

fn check_p4(p4: &Value, e: u8, k: u8) {
    let p4 = object(p4);
    assert_eq!(p4.class(), "TLorentzVector");
    let p = object(p4.get("fP").expect("fP"));
    let xyz = [num(p, "fX"), num(p, "fY"), num(p, "fZ")];
    assert_eq!(xyz, [f64::from(e), f64::from(k), 1.0], "{e} {k}");
    assert_eq!(num(p4, "fE"), 2.0);
}

fn check_sure(sure: &Value, e: u8, k: u8) {
    let sure = object(sure);
    assert_eq!(sure.class(), "UnreadHit");
    assert_eq!(
        (num(sure, "fId"), num(sure, "fE")),
        (-f64::from(k), f64::from(e))
    );
}

/// Objects and pointers in split collections, a `std::vector` and a
/// `TClonesArray`: each member alone, and the elements whole.
#[test]
fn objects_and_pointers_in_split_collections() {
    let file = file();
    let tree = file.tree("objects").expect("tree");
    assert_eq!(tree.len(), 6);
    for name in ["tracks", "clones"] {
        let p4 = values(&tree, &format!("{name}.fP4"));
        let hits = values(&tree, &format!("{name}.fHit"));
        let sure = values(&tree, &format!("{name}.fSure"));
        let whole = values(&tree, name);
        for e in 0..6_u8 {
            let i = usize::from(e);
            let n = usize::from(e % 3);
            let (p4, hits, sure) = (list(&p4[i]), list(&hits[i]), list(&sure[i]));
            let whole = list(&whole[i]);
            assert_eq!(
                [p4.len(), hits.len(), sure.len(), whole.len()],
                [n; 4],
                "{name} {e}"
            );
            for k in 0..e % 3 {
                let j = usize::from(k);
                check_p4(&p4[j], e, k);
                check_hit(&hits[j], e, k);
                check_sure(&sure[j], e, k);
                let track = object(&whole[j]);
                assert_eq!(num(track, "fBase"), f64::from(10 * e + k), "{name} {e} {k}");
                assert_eq!(num(track, "fPt"), f64::from(e) + 0.5 * f64::from(k));
                check_p4(track.get("fP4").expect("fP4"), e, k);
                check_hit(track.get("fHit").expect("fHit"), e, k);
                check_sure(track.get("fSure").expect("fSure"), e, k);
            }
        }
        // Each entry alone reads as it does among the others.
        let one = tree.column::<Value>(&format!("{name}.fHit")).expect("hits");
        assert_eq!(one.read(4..5).expect("entry 4"), hits[4..5]);
    }
}

/// A value as text, compact: numbers as `f64`s, objects as their class and
/// members (those of their bases first, but `TObject`'s).
fn show(v: &Value) -> String {
    let all = |items: &mut dyn Iterator<Item = String>| items.collect::<Vec<_>>().join(",");
    match v {
        Value::Null => "null".to_owned(),
        Value::String(s) => format!("{s:?}"),
        Value::Array(a) => format!("[{}]", all(&mut a.to_f64_vec().iter().map(f64::to_string))),
        Value::List(l) => format!("[{}]", all(&mut l.iter().map(show))),
        Value::Object(o) => {
            let bases = o.bases().iter().filter(|b| b.class() != "TObject");
            let members = bases.flat_map(DynObject::members).chain(o.members());
            let members = all(&mut members.map(|(n, v)| format!("{n}:{}", show(v))));
            format!("{}{{{members}}}", o.class())
        }
        other => other
            .as_f64()
            .map_or_else(|| format!("{other:?}"), |x| x.to_string()),
    }
}

/// What `fill(box, e)` of the macro puts in each member, as [`show`]
/// writes it: an entry of a map is a pair, of `first` and `second`, split
/// or not.
fn expected_box(e: i32) -> Vec<(&'static str, String)> {
    let pair = |class: &str, first: String, second: String| {
        format!("{class}{{first:{first},second:{second}}}")
    };
    let forward: Vec<String> = (0..e % 3).rev().map(|k| (10 * e + k).to_string()).collect();
    let hit = |id: f64, energy: f64| format!("UnreadHit{{fId:{id},fE:{energy}}}");
    let owned = if e % 2 == 1 {
        hit(f64::from(e), 0.5 * f64::from(e))
    } else {
        "null".to_owned()
    };
    let inner = "[pair<int,float>{first:1,second:0.25},pair<int,float>{first:2,second:0.5}]";
    let nested_class = "pair<int,vector<pair<int,float> > >";
    vec![
        ("fForward", format!("[{}]", forward.join(","))),
        (
            "fArray",
            format!("[{e},{},{}]", f64::from(e) + 0.5, -f64::from(e)),
        ),
        ("fNames", format!("[\"first{e}\",\"second{e}\"]")),
        ("fOwned", owned),
        ("fMulti", format!("[{e},{e},{}]", e + 1)),
        (
            "fMultiMap",
            format!(
                "[{},{}]",
                pair("pair<int,float>", e.to_string(), "1.5".into()),
                pair("pair<int,float>", e.to_string(), "2.5".into())
            ),
        ),
        ("fUnorderedMulti", "[7,7]".to_owned()),
        ("fListOfVectors", format!("[[{e}],[],[1,2]]")),
        ("fVectorOfLists", format!("[[\"a\",\"b{e}\"],[]]")),
        (
            "fNested",
            format!(
                "[{},{}]",
                pair(nested_class, e.to_string(), inner.into()),
                pair(nested_class, (e + 1).to_string(), "[]".into())
            ),
        ),
        ("fDeque", format!("[\"d{e}\",\"e\"]")),
        (
            "fPair",
            format!("pair<string,vector<double> >{{first:\"p{e}\",second:[{e},0.5]}}"),
        ),
        ("fVectorOfSets", "[[1,2,3],[]]".to_owned()),
        ("fTexts", format!("[\"t{e}\",\"u\"]")),
        (
            "fNamedPair",
            format!(
                "[TNamed{{fName:\"n{e}\",fTitle:\"first\"}},TNamed{{fName:\"m\",fTitle:\"second\"}}]"
            ),
        ),
        ("fVectors", format!("[[{e}],[1,2,3]]")),
        ("fArrayOfVectors", format!("[[{e},{e}],[]]")),
        (
            "fHits",
            format!(
                "[{},{}]",
                hit(f64::from(e), 0.0),
                hit(0.0, 0.5 * f64::from(e))
            ),
        ),
    ]
}

fn check_box(found: &Value, e: i32) {
    let found = object(found);
    assert_eq!(found.class(), "UnreadBox");
    let expected = expected_box(e);
    assert_eq!(found.members().count(), expected.len());
    for (member, want) in expected {
        let got = found.get(member).map(show);
        assert_eq!(got.as_deref(), Some(want.as_str()), "{member} of box {e}");
    }
}

/// C++ containers in an object: alone, in a tree whole, and in a split
/// tree, member by member and put together.
#[test]
fn containers_in_objects() {
    let file = file();
    check_box(
        &Value::Object(Box::new(file.get_dyn("box").expect("box"))),
        1,
    );
    let whole = file.tree("boxes").expect("boxes");
    let split = file.tree("boxes_split").expect("boxes_split");
    let together = values(&split, "box");
    for (e, (box_, together)) in values(&whole, "box").iter().zip(&together).enumerate() {
        let e = i32::try_from(e).expect("few");
        check_box(box_, e);
        check_box(together, e);
    }
    // The members ROOT does not split, each a branch of its own.
    for (branch, member) in [
        ("fNames[2]", "fNames"),
        ("fTexts[2]", "fTexts"),
        ("fNamedPair[2]", "fNamedPair"),
        ("fVectors[2]", "fVectors"),
        ("fArrayOfVectors[2]", "fArrayOfVectors"),
        ("fHits[2]", "fHits"),
        ("fOwned", "fOwned"),
    ] {
        for (e, v) in values(&split, branch).iter().enumerate() {
            let e = i32::try_from(e).expect("few");
            let want = expected_box(e);
            let want = want.iter().find(|(m, _)| *m == member).expect("expected");
            assert_eq!(show(v), want.1, "{branch} {e}");
        }
    }
    let forward = split.read("fForward", ..).expect("fForward");
    let want = Column::Jagged {
        offsets: vec![0, 0, 1, 3, 3],
        values: Scalars::I32(vec![10, 21, 20]),
    };
    assert_eq!(forward, want);
}

/// What is read is written back as it was: the objects of a box, in the
/// file it came from.
#[test]
fn containers_are_written_as_read() {
    let path = std::env::temp_dir().join(format!(
        "rhizoid-unread-pointers-{}.root",
        std::process::id()
    ));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread.root");
    std::fs::copy(&source, &path).expect("copy");
    let read = file().get_dyn("box").expect("box");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    f.put("again", &read).expect("update");
    f.finish().expect("update");
    let again = File::open(&path, ReadOptions::new())
        .expect("open")
        .get_dyn("again")
        .expect("again");
    assert_eq!(again, read);
    std::fs::remove_file(&path).ok();
}

/// Maps of objects, collections of maps, and maps of collections of
/// objects, each a branch, read whole: entry `e` has `e` of each.
#[test]
fn maps_in_branches() {
    let file = file();
    let tree = file.tree("maps").expect("maps");
    let hit = |e: i32, k: i32| format!("UnreadHit{{fId:{},fE:{}}}", 10 * e + k, 0.5 * f64::from(k));
    for (name, item) in [
        (
            "hits",
            &(|e, k| format!("pair<int,UnreadHit>{{first:{k},second:{}}}", hit(e, k)))
                as &dyn Fn(i32, i32) -> String,
        ),
        ("vmaps", &|_, k| {
            let pair = |a: i32, b: f64| format!("pair<int,float>{{first:{a},second:{b}}}");
            format!("[{},{}]", pair(k, 0.25 * f64::from(k)), pair(k + 10, 1.0))
        }),
        ("named", &|e, k| {
            let h = hit(e, k);
            format!("pair<string,vector<UnreadHit> >{{first:\"n{k}\",second:[{h},{h}]}}")
        }),
        ("vhits", &|e, k| {
            format!("[pair<int,UnreadHit>{{first:{k},second:{}}}]", hit(e, k))
        }),
    ] {
        for (e, v) in values(&tree, name).iter().enumerate() {
            let e = i32::try_from(e).expect("few");
            let want: Vec<String> = (0..e).map(|k| item(e, k)).collect();
            assert_eq!(show(v), format!("[{}]", want.join(",")), "{name} {e}");
        }
    }
}

/// A leaf list whose arrays are counted by leaves of two other branches,
/// with a number after them: entry `e` has `e % 4` of x and `(e + 2) % 3`
/// of y, each from `100 e`, then `id` = `100 e` (as `TTree::Scan` shows).
#[test]
fn leaf_lists_counted_by_other_branches() {
    let file = file();
    let tree = file.tree("outside").expect("outside");
    let hits = values(&tree, "hit");
    assert_eq!(hits.len(), 7);
    for (e, hit) in (0_i32..).zip(&hits) {
        let from = |n: i32| {
            format!(
                "[{}]",
                (0..n)
                    .map(|k| (100 * e + k).to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let hit = object(hit);
        let got = ["x", "y", "id"].map(|m| hit.get(m).map(show).unwrap_or_default());
        assert_eq!(
            got,
            [from(e % 4), from((e + 2) % 3), (100 * e).to_string()],
            "{e}"
        );
    }
    // A part of the entries reads as the same entries of the whole.
    let part = tree
        .column::<Value>("hit")
        .expect("hit")
        .read(2..5)
        .expect("part");
    assert_eq!(part, hits[2..5]);

    // Counters found by their leaves' names, unlike their branches': entry
    // `e` has `1 + e % 2` of x and `3 - e % 2` of y, each from `100 e`.
    let from = |start: i32, n: i32| {
        let all: Vec<String> = (start..start + n).map(|v| v.to_string()).collect();
        format!("[{}]", all.join(","))
    };
    let tree = file.tree("outside_named").expect("outside_named");
    for (e, d) in (0_i32..).zip(&values(&tree, "d")) {
        let got = ["x", "y"].map(|m| object(d).get(m).map(show).unwrap_or_default());
        assert_eq!(
            got,
            [from(100 * e, 1 + e % 2), from(100 * e, 3 - e % 2)],
            "{e}"
        );
    }
    // A leaf of the list has its counter's name: the other branch's counts.
    let tree = file.tree("outside_same_name").expect("outside_same_name");
    for (e, a) in (0_i32..).zip(&values(&tree, "A")) {
        let got = ["xxxx", "kkkk"].map(|m| object(a).get(m).map(show).unwrap_or_default());
        assert_eq!(got, [from(10 * e, e % 3), (10 * e).to_string()], "{e}");
    }
}

/// A collection of pointers to objects of two classes, split by class
/// (`TBranchSTL`), and the same not split: entry `e` has `e % 3`, of the
/// derived class in odd entries, then a null one in odd entries; the
/// classes' branches start at the entry of their first object.
#[test]
fn collections_of_pointers() {
    let file = file();
    let tree = file.tree("old_styles").expect("old_styles");
    let split = values(&tree, "pointers");
    let whole = values(&tree, "pointers_whole");
    assert_eq!(split.len(), 5);
    for (e, (split, whole)) in (0_i32..).zip(split.iter().zip(&whole)) {
        let mut want: Vec<String> = (0..e % 3)
            .map(|k| {
                let (id, energy) = (-(10 * e + k), 0.25 * f64::from(k));
                if e % 2 == 1 {
                    format!("UnreadSubHit{{fId:{id},fE:{energy},fW:0}}")
                } else {
                    format!("UnreadHit{{fId:{id},fE:{energy}}}")
                }
            })
            .collect();
        if e % 2 == 1 {
            want.push("null".to_owned());
        }
        let want = format!("[{}]", want.join(","));
        assert_eq!(show(split), want, "split {e}");
        assert_eq!(show(whole), want, "whole {e}");
    }
    // Entries before a class's first object, and after.
    let part = tree
        .column::<Value>("pointers")
        .expect("pointers")
        .read(1..3)
        .expect("part");
    assert_eq!(
        part.iter().map(show).collect::<Vec<_>>(),
        split[1..3].iter().map(show).collect::<Vec<_>>()
    );
    let late = tree
        .column::<Value>("pointers")
        .expect("pointers")
        .read(0..1)
        .expect("first");
    assert_eq!(show(&late[0]), "[]");
    // A class's branch alone: empty before its first object.
    let hits = values(&tree, "pointers.UnreadHit");
    assert_eq!(hits.len(), 5);
    assert_eq!(show(&hits[0]), "[]");
    // And a member of it: entry `e` has the energies of its hits.
    let energies: Vec<String> = values(&tree, "pointers.UnreadHit.fE")
        .iter()
        .map(show)
        .collect();
    assert_eq!(energies, ["[]", "[]", "[0,0.25]", "[]", "[0]"]);
    // The objects, of classes the file describes once, are written to keys
    // with its descriptions.
    let Column::Objects(read) = tree.read("pointers", ..).expect("read") else {
        unreachable!("objects")
    };
    let path = std::env::temp_dir().join(format!(
        "rhizoid-unread-stl-written-{}.root",
        std::process::id()
    ));
    let written: Vec<&Value> = [&read[1], &read[2]]
        .into_iter()
        .flat_map(|v| v.as_list().expect("a list"))
        .filter(|v| v.as_object().is_some())
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for (k, v) in written.iter().enumerate() {
        f.put(&format!("o{k}"), object(v)).expect("write");
    }
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let shown: Vec<String> = (0..written.len())
        .map(|k| show(&back.get_dyn(&format!("o{k}")).expect("back").into()))
        .collect();
    std::fs::remove_file(&path).ok();
    assert_eq!(shown, written.iter().map(|v| show(v)).collect::<Vec<_>>());
    assert_eq!(shown.len(), 3);
}

/// A branch whose baskets ROOT wrote to another file, next to the tree's
/// (`TBranch::SetFile`): read from it, wholly, in part and in batches.
#[test]
fn baskets_in_another_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread_elsewhere.root");
    let file = File::open(path, ReadOptions::new()).expect("open");
    let tree = file.tree("elsewhere").expect("elsewhere");
    let x = tree.column::<i32>("x").expect("x");
    let want: Vec<i32> = (0..1000).map(|e| 3 * e - 7).collect();
    assert_eq!(x.read(..).expect("x"), want);
    assert_eq!(x.read(500..600).expect("part"), want[500..600]);
    let y = tree.column::<f64>("y").expect("y").read(..).expect("y");
    assert_eq!(y, (0..1000).map(|e| 0.5 * f64::from(e)).collect::<Vec<_>>());
    let mut n = 0;
    for batch in tree
        .reader()
        .batch_size(rhizoid_io::read::BatchSize::Entries(
            std::num::NonZeroU64::new(77).expect("some"),
        ))
        .build()
        .expect("reader")
    {
        let batch = batch.expect("batch");
        let start = n;
        n += batch.len();
        let x = batch.column("x").expect("x");
        assert_eq!(x, &Column::Values(Scalars::I32(want[start..n].to_vec())));
    }
    assert_eq!(n, 1000);
}

/// A file opened from its bytes is nowhere: what is next to it is not
/// found. Nor is a file that is not there.
#[test]
fn baskets_in_another_file_that_is_not_found() {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread_elsewhere.root");
    let bytes = std::fs::read(&source).expect("read");
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    let tree = file.tree("elsewhere").expect("elsewhere");
    let e = tree.read("x", ..).expect_err("nowhere");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
    assert!(
        e.to_string().contains("root_unread_elsewhere_baskets.root"),
        "{e}"
    );
    assert!(tree.read("y", ..).is_ok());

    let dir = std::env::temp_dir().join(format!("rhizoid-alone-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let alone = dir.join("root_unread_elsewhere.root");
    std::fs::copy(&source, &alone).expect("copy");
    let file = File::open(&alone, ReadOptions::new()).expect("open");
    let e = file
        .tree("elsewhere")
        .expect("tree")
        .read("x", ..)
        .expect_err("not there");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::NotFound, "{e}");
    assert!(
        e.to_string().contains("root_unread_elsewhere_baskets.root"),
        "{e}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A file names the other file its baskets are in, so by default it may
/// not name a place other than next to it: an absolute path or `..` is
/// refused (`tests/other_files.rs` allows them).
#[test]
fn baskets_only_next_to_the_file() {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread_elsewhere.root");
    let bytes = std::fs::read(&source).expect("read");
    let named = b"root_unread_elsewhere_baskets.root";
    let at = bytes
        .windows(named.len())
        .position(|w| w == named)
        .expect("the name, stored as is");
    let dir = std::env::temp_dir().join(format!("rhizoid-beside-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    for other in [
        &b"/tmp/unread_elsewhere_baskets.root"[..],
        &b"../t_unread_elsewhere_baskets.root"[..],
    ] {
        assert_eq!(other.len(), named.len());
        let mut edited = bytes.clone();
        edited[at..at + named.len()].copy_from_slice(other);
        let path = dir.join("root_unread_elsewhere.root");
        std::fs::write(&path, &edited).expect("write");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let tree = file.tree("elsewhere").expect("tree");
        let e = tree.read("x", ..).expect_err("elsewhere");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "`{}` is not next to this file: rhizoid reads the files a tree names from elsewhere only \
                 where `ReadOptions::other_files` allows; allow its directory or URL prefix \
                 there (in column `x`, in key `elsewhere`)",
                String::from_utf8_lossy(other)
            )
        );
        assert!(tree.read("y", ..).is_ok());
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A split object of the old style, which holds nothing of its own, says
/// so: its sub-branches read, and a tree of it is read as theirs.
#[test]
fn old_style_split_objects_are_their_members() {
    let file = file();
    let tree = file.tree("old_styles").expect("old_styles");
    let e = tree.read("hits", ..).expect_err("a group");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("read them by name"), "{e}");
    let readable: Vec<&str> = tree.readable_branches().iter().map(|b| b.name()).collect();
    assert!(
        !readable.contains(&"hits") && readable.contains(&"fLast"),
        "{readable:?}"
    );
    assert_eq!(tree.read("fLast", ..).expect("fLast").len(), 5);
}

/// What a tree lists of a branch is how it reads: a split object reads
/// whole by its name, as a value; any branch reads as values.
#[test]
fn branches_read_as_they_are_listed() {
    let file = file();
    let split = file.tree("boxes_split").expect("boxes_split");
    let box_ = split.find_branch("box").expect("box");
    assert_eq!(
        box_.to_string(),
        "box: Value (UnreadBox), or its 18 sub-branches"
    );
    assert_eq!(
        box_.field_type().expect("a type"),
        rhizoid_io::columnar::FieldType::Any
    );
    // By its name: its records, one for each entry, of its members.
    let Column::Struct { name, len, fields } = split.read("box", ..).expect("whole") else {
        unreachable!("records")
    };
    assert_eq!((name.as_str(), len, fields.len()), ("UnreadBox", 4, 18));
    // Numbers, as values.
    let forward: Vec<String> = values(&split, "fForward").iter().map(show).collect();
    assert_eq!(forward, ["[]", "[10]", "[21,20]", "[]"]);

    let objects = file.tree("objects").expect("objects");
    let tracks = objects.find_branch("tracks").expect("tracks");
    assert_eq!(
        tracks.to_string(),
        "tracks: i32 (counts), or Value (its UnreadTrack items)"
    );
    let fpt: Vec<String> = values(&objects, "tracks.fPt").iter().map(show).collect();
    assert_eq!(fpt[2], "[2,2.5]");
}

/// `UnreadColored` of the macro, its enum member as the `int` it is.
#[derive(rhizoid_io::Root, Clone)]
#[root(class = "UnreadColored", version = 1)]
struct Colored {
    #[root(rename = "fId")]
    id: i32,
    #[root(rename = "fColor")]
    color: i32,
}

/// The same class, with a class where the file has an enum.
#[derive(rhizoid_io::Root, Clone)]
#[root(class = "UnreadColored", version = 1)]
struct ColoredOtherwise {
    #[root(rename = "fId")]
    id: i32,
    #[root(rename = "fColor")]
    color: Shade,
}

#[derive(rhizoid_io::Root, Clone)]
#[root(class = "UnreadShade", version = 1)]
struct Shade {
    level: i32,
}

#[derive(rhizoid_io::Root, Clone)]
struct ColoredRow {
    c: Colored,
}

#[derive(rhizoid_io::Root, Clone)]
struct OtherwiseRow {
    c: ColoredOtherwise,
}

/// A member of an enum is an `int` in a split tree, which is extended by
/// rows of an `i32`, and not of a class.
#[test]
fn members_of_enums_are_ints_where_split() {
    let dir = std::env::temp_dir().join(format!("rhizoid-enums-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("enums.root");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread.root");
    std::fs::copy(&source, &path).expect("copy");
    let extend = || TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend);
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extended");
    let mut t = f.tree::<ColoredRow>("enums", extend()).expect("extended");
    t.fill(ColoredRow {
        c: Colored { id: 3, color: 2 },
    })
    .expect("extended");
    t.finish().expect("extended");
    f.finish().expect("extended");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("enums")
        .expect("tree");
    assert_eq!(
        tree.column::<i32>("c.fColor")
            .expect("fColor")
            .read(..)
            .expect("read"),
        [1, 2, 1, 2]
    );

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f
        .tree::<OtherwiseRow>("enums", extend())
        .and_then(|mut t| {
            t.fill(OtherwiseRow {
                c: ColoredOtherwise {
                    id: 4,
                    color: Shade { level: 1 },
                },
            })?;
            t.finish()
        })
        .expect_err("a class for an enum");
    f.abort().expect("abort");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");

    std::fs::remove_dir_all(&dir).ok();
}

#[derive(rhizoid_io::Root, Clone)]
#[root(class = "UnreadHue", version = 1)]
struct Hue {
    #[root(rename = "fLevel")]
    level: i32,
}

/// `UnreadHolder` of the macro: collections of an enum, as ints, and of a
/// class.
#[derive(rhizoid_io::Root, Clone)]
#[root(class = "UnreadHolder", version = 1)]
struct Holder {
    #[root(rename = "fColors")]
    colors: Vec<i32>,
    #[root(rename = "fHues")]
    hues: Vec<Hue>,
}

/// The same class, with ints where the file has a class.
#[derive(rhizoid_io::Root, Clone)]
#[root(class = "UnreadHolder", version = 1)]
struct HolderOtherwise {
    #[root(rename = "fColors")]
    colors: Vec<i32>,
    #[root(rename = "fHues")]
    hues: Vec<i32>,
}

#[derive(rhizoid_io::Root, Clone)]
struct HolderRow {
    h: Holder,
}

#[derive(rhizoid_io::Root, Clone)]
struct HolderOtherwiseRow {
    h: HolderOtherwise,
}

/// In a split tree, a collection of an enum is one of ints; a collection
/// of a class the file describes is not one of ints. New trees of the
/// file's class, in the file, are compared with its layout.
#[test]
fn collections_of_enums_are_of_ints_where_split() {
    let dir = std::env::temp_dir().join(format!("rhizoid-holders-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("holders.root");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread.root");
    std::fs::copy(&source, &path).expect("copy");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("the file's layout");
    let mut t = f
        .tree::<HolderRow>("same", TreeOptions::new())
        .expect("the file's layout");
    t.fill(HolderRow {
        h: Holder {
            colors: vec![1, 2],
            hues: vec![Hue { level: 3 }],
        },
    })
    .expect("the file's layout");
    t.finish().expect("the file's layout");
    f.finish().expect("the file's layout");
    let tree = File::open(&path, ReadOptions::new())
        .expect("open")
        .tree("same")
        .expect("tree");
    assert_eq!(tree.len(), 1);

    let f = FileWriter::update(&path, UpdateOptions::new()).expect("open");
    let e = f
        .tree::<HolderOtherwiseRow>("otherwise", TreeOptions::new())
        .and_then(|mut t| {
            t.fill(HolderOtherwiseRow {
                h: HolderOtherwise {
                    colors: vec![1],
                    hues: vec![2],
                },
            })?;
            t.finish()
        })
        .expect_err("ints for a class");
    f.abort().expect("abort");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::Unsupported, "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A collection of an enum in a split object reads as the numbers it
/// holds: entry `e` has `e` of `kUnreadBlue` (2).
#[test]
fn collections_of_enums_read_as_numbers() {
    let file = file();
    let tree = file.tree("holders").expect("holders");
    let colors: Vec<String> = values(&tree, "h.fColors").iter().map(show).collect();
    assert_eq!(colors, ["[]", "[2]", "[2,2]"]);
    let holders = values(&tree, "h.");
    let colors = object(&holders[2]).get("fColors").map(show);
    assert_eq!(colors.as_deref(), Some("[2,2]"));
}

/// The pair of a map that names a comparator is of its key and value.
#[test]
fn pairs_of_maps_with_comparators_are_named_by_key_and_value() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_hists.root");
    let line = File::open(path, ReadOptions::new())
        .expect("open")
        .get_dyn("line")
        .expect("line");
    let formula = object(line.get("fFormula").expect("fFormula"));
    let params = formula
        .get("fParams")
        .and_then(Value::as_list)
        .expect("fParams");
    assert_eq!(params.len(), 2);
    for pair in params {
        assert_eq!(object(pair).class(), "pair<TString,int>");
    }
}

/// What each branch says it reads as: a split object whole or by its
/// sub-branches, the count of a split collection or its items, a
/// collection of pointers whole.
#[test]
fn branches_say_how_they_read() {
    let file = file();
    let reads = |tree: &str, branch: &str| {
        file.tree(tree)
            .expect(tree)
            .find_branch(branch)
            .expect(branch)
            .reads_as()
    };
    assert_eq!(
        reads("boxes_split", "box"),
        "Value (UnreadBox), or its 18 sub-branches"
    );
    assert_eq!(
        reads("boxes_split", "fPair"),
        "Value, or its 2 sub-branches"
    );
    assert_eq!(
        reads("objects", "tracks"),
        "i32 (counts), or Value (its UnreadTrack items)"
    );
    assert_eq!(
        reads("old_styles", "pointers"),
        "Value (vector<UnreadHit*>)"
    );
    assert_eq!(reads("old_styles", "fSize"), "i32");
    let user = File::open(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_user_tree.root"),
        ReadOptions::new(),
    )
    .expect("open");
    let tree = user.tree("t").expect("t");
    let reads = |b: &str| tree.find_branch(b).expect(b).reads_as();
    assert_eq!(reads("event."), "Value (UserEvent), or its 16 sub-branches");
    assert_eq!(reads("event.fHit"), "Value, or its 3 sub-branches");
    assert_eq!(reads("event.TNamed"), "Value, or its 3 sub-branches");
    // A member of a split object reads as itself.
    assert_eq!(reads("event.fRun"), "i32");
    assert_eq!(reads("event.fP[4]"), "[f64; 4]");
}
