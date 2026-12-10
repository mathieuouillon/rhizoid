//! ROOT's own classes, which rhizoid has no model of, read as objects
//! (`tests/cross/root_classes.C`): from a file with their descriptions,
//! and from one without them, by rhizoid's built-in descriptions. Every
//! value the macro wrote is read back from both.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::{Column, Scalars};
use rhizoid_io::{
    Datime, DynObject, File, FileWriter, ReadOptions, UpdateOptions, Value, WriteOptions,
};

fn open(name: &str) -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.root"));
    File::open(path, ReadOptions::new()).expect("open")
}

/// A directory of files a test writes, removed when it is dropped, even
/// when the test fails.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-classes-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn num(o: &DynObject, name: &str) -> f64 {
    o.f64(name).unwrap_or_else(|e| unreachable!("{name}: {e}"))
}

fn object<'v>(o: &'v DynObject, name: &str) -> &'v DynObject {
    o.get(name)
        .and_then(Value::as_object)
        .unwrap_or_else(|| unreachable!("{name} of {}", o.class()))
}

fn array(o: &DynObject, name: &str) -> Vec<f64> {
    o.get(name)
        .and_then(Value::as_array)
        .unwrap_or_else(|| unreachable!("{name} of {}", o.class()))
        .to_f64_vec()
}

fn xyz(v: &DynObject) -> [f64; 3] {
    [num(v, "fX"), num(v, "fY"), num(v, "fZ")]
}

fn check(file: &File) {
    let get = |name: &str| {
        file.get_dyn(name)
            .unwrap_or_else(|e| unreachable!("{name}: {e}"))
    };

    let p4 = get("p4");
    assert_eq!(xyz(object(&p4, "fP")), [1.5, -2.5, 3.5]);
    assert_eq!(num(&p4, "fE"), 10.0);
    assert_eq!(xyz(&get("v3")), [0.25, 0.5, -0.75]);
    let v2 = get("v2");
    assert_eq!([num(&v2, "fX"), num(&v2, "fY")], [4.0, -8.0]);
    // A rotation of 0.5 about z.
    let rot = get("rot");
    let (c, s) = (0.5_f64.cos(), 0.5_f64.sin());
    let m = [
        "fxx", "fxy", "fxz", "fyx", "fyy", "fyz", "fzx", "fzy", "fzz",
    ]
    .map(|n| num(&rot, n));
    let want = [c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0];
    for (got, want) in m.iter().zip(want) {
        assert!((got - want).abs() < 1e-12, "{m:?}");
    }

    let when = get("when");
    let raw = u32::try_from(
        when.get("fDatime")
            .and_then(Value::as_i64)
            .expect("fDatime"),
    )
    .expect("u32");
    assert_eq!(Datime::from_raw(raw).to_parts(), (2026, 12, 2, 9, 30, 15));
    let stamp = get("stamp");
    assert_eq!(
        [num(&stamp, "fSec"), num(&stamp, "fNanoSec")],
        [1_796_203_815.0, 123_456_789.0]
    );

    // Bits 3 and 17 of 20.
    let bits = get("bits");
    assert_eq!([num(&bits, "fNbits"), num(&bits, "fNbytes")], [20.0, 3.0]);
    assert_eq!(array(&bits, "fAllBits"), [8.0, 0.0, 2.0]);

    assert_eq!(num(&get("pd"), "fVal"), 2.75);
    assert_eq!(num(&get("pi"), "fVal"), -7.0);
    assert_eq!(num(&get("pl"), "fVal"), 2_f64.powi(40));
    assert_eq!(get("pd").str("fName").expect("fName"), "pd");

    assert_eq!(array(&get("vd"), "fElements"), [1.0, 2.0, 3.0]);
    assert_eq!(array(&get("vf"), "fElements"), [0.5, -0.5]);
    let md = get("md");
    assert_eq!([num(&md, "fNrows"), num(&md, "fNcols")], [2.0, 3.0]);
    assert_eq!(array(&md, "fElements"), [0.0, 1.0, 2.0, 10.0, 11.0, 12.0]);
    assert_eq!(array(&get("mf"), "fElements"), [1.0, 0.0, 0.0, -1.0]);
    // Stored as its upper triangle, read whole.
    assert_eq!(array(&get("ms"), "fElements"), [1.0, 0.5, 0.5, 2.0]);

    assert_eq!(array(&get("al"), "fArray"), [-1.0, 0.0, 1.0]);
    let map = get("map");
    let entries = map
        .get("fObjects")
        .and_then(Value::as_list)
        .expect("entries");
    let [Value::Object(pair)] = entries else {
        unreachable!("{entries:?}")
    };
    let pair = [pair.get("first"), pair.get("second")].map(|v| v.cloned().unwrap_or(Value::Null));
    let text = |v: &Value| {
        v.as_object()
            .and_then(|o| o.str("fString").ok())
            .map(str::to_owned)
    };
    assert_eq!(
        pair.iter().map(text).collect::<Vec<_>>(),
        [Some("a".into()), Some("alpha".into())]
    );

    // A tree of objects, not split.
    let tree = file.tree("t").expect("tree");
    let p4s = tree
        .column::<Value>("p4")
        .expect("p4")
        .read(..)
        .expect("p4");
    assert_eq!(p4s.len(), 3);
    for (e, p4) in (0_u8..).zip(&p4s) {
        let p4 = p4.as_object().expect("an object");
        let e = f64::from(e);
        assert_eq!(xyz(object(p4, "fP")), [e, -e, 2.0 * e]);
        assert_eq!(num(p4, "fE"), 10.0 + e);
    }
}

#[test]
fn root_classes_read_by_their_descriptions() {
    check(&open("root_classes"));
}

#[test]
fn root_classes_read_without_their_descriptions() {
    let file = open("root_classes_bare");
    let stored = file.streamer_infos().expect("descriptions");
    assert!(!stored.iter().any(|i| i.class_name() == "TLorentzVector"));
    check(&file);
}

/// A fixed array of pointers (`TNamed* fNamed[3]`, as ALICE's
/// `AliESDRun::fPHOSMatrix[5]`), the second null
/// (`tests/cross/root_pointer_arrays.C`): every pointer, then what follows.
#[test]
fn arrays_of_pointers_are_each_pointer() {
    let file = open("root_pointer_arrays");
    let names = |o: &DynObject| -> Vec<Option<String>> {
        o.get("fNamed")
            .and_then(Value::as_list)
            .expect("fNamed")
            .iter()
            .map(|v| {
                v.as_object()
                    .and_then(|n| n.str("fName").ok())
                    .map(str::to_owned)
            })
            .collect()
    };
    let want = [Some("a".to_owned()), None, Some("c".to_owned())];
    let arrays = file.get_dyn("arrays").expect("arrays");
    assert_eq!(names(&arrays), want);
    assert_eq!(arrays.get("fAfter").and_then(Value::as_i64), Some(42));
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    let tree = file.tree("t").expect("tree");
    let rows = tree
        .column::<Value>("arrays")
        .expect("arrays")
        .read(..)
        .expect("read");
    for (row, after) in rows.iter().zip([100, 101]) {
        let row = row.as_object().expect("an object");
        assert_eq!(names(row), want);
        assert_eq!(row.get("fAfter").and_then(Value::as_i64), Some(after));
    }
}

/// An object with an array of pointers, read and written again, in a copy
/// of the file that describes its class: the same object.
#[test]
fn arrays_of_pointers_are_written_back() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_pointer_arrays.root");
    let copy = std::env::temp_dir().join(format!(
        "rhizoid-pointer-arrays-{}.root",
        std::process::id()
    ));
    std::fs::copy(&fixture, &copy).expect("copy");
    let arrays = open("root_pointer_arrays")
        .get_dyn("arrays")
        .expect("arrays");
    let f = FileWriter::update(&copy, UpdateOptions::new()).expect("put");
    f.put("again", &arrays).expect("put");
    f.finish().expect("put");
    let again = File::open(&copy, ReadOptions::new())
        .expect("reopen")
        .get_dyn("again")
        .expect("again");
    std::fs::remove_file(&copy).expect("remove");
    assert_eq!(again, arrays);
}

/// Symmetric matrices of 3 by 3, of doubles and of floats
/// (`tests/cross/root_symmetric.C`): their triangles, unfolded.
#[test]
fn symmetric_matrices_are_whole() {
    let file = open("root_symmetric");
    let elements = |name: &str| array(&file.get_dyn(name).expect(name), "fElements");
    let full = [11.0, 12.0, 13.0, 12.0, 22.0, 23.0, 13.0, 23.0, 33.0];
    assert_eq!(elements("d"), full);
    assert_eq!(elements("f"), full.map(|v| -v - 0.5));
    assert_eq!(file.get_dyn("f").expect("f").class(), "TMatrixTSym<float>");
    // Each of its own type.
    let scalars = |name: &str| {
        let m = file.get_dyn(name).expect(name);
        let a = m
            .get("fElements")
            .and_then(Value::as_array)
            .expect("fElements");
        a.type_name()
    };
    assert_eq!((scalars("d"), scalars("f")), ("f64", "f32"));
}

/// A split item's member `fBits` (a `std::bitset<16>`) and its `TObject`'s
/// `fBits` make two branches `hits.fBits` (`tests/cross/root_split_bitset.C`):
/// the name is the first, as in ROOT, and the member has a name of its own.
#[test]
fn members_named_as_their_objects_bits_read() {
    let tree = open("root_split_bitset").tree("t").expect("t");
    let object = tree.find_branch("hits.fBits").expect("hits.fBits");
    assert_eq!(object.unique_name(), "hits.fBits");
    let member = tree
        .find_branch("hits.BitsHit::fBits")
        .expect("hits.BitsHit::fBits");
    assert_eq!(member.name(), "hits.fBits");
    assert_eq!(member.unique_name(), "hits.BitsHit::fBits");
    assert!(!core::ptr::eq(object, member));
    let keys: Vec<&str> = tree
        .readable_branches()
        .iter()
        .map(|b| b.unique_name())
        .collect();
    assert_eq!(
        keys.iter().filter(|k| k.ends_with("fBits")).count(),
        2,
        "{keys:?}"
    );
    // ROOT stores the member's bits as the object's: what is stored reads.
    let Column::Jagged { offsets, values } = tree.read("hits.fBits", ..).expect("object bits")
    else {
        unreachable!("not jagged")
    };
    assert_eq!(offsets, [0, 0, 1, 3, 6]);
    assert_eq!(values, Scalars::U32(vec![1, 1, 2, 1, 2, 4]));
    // Hit k of each entry has bit k set, of 16.
    let Column::Objects(entries) = tree.read("hits.BitsHit::fBits", ..).expect("member bits")
    else {
        unreachable!("not objects")
    };
    let set: Vec<Vec<usize>> = entries
        .iter()
        .flat_map(|e| e.as_list().expect("a list").to_vec())
        .map(|bits| {
            let Value::Array(Scalars::Bool(bits)) = bits else {
                unreachable!("not bits")
            };
            assert_eq!(bits.len(), 16);
            (0..16).filter(|&i| bits[i]).collect()
        })
        .collect();
    assert_eq!(set, [vec![0], vec![0], vec![1], vec![0], vec![1], vec![2]]);
    // A diagnostic says how the second reads; the tree lists it so.
    let file = open("root_split_bitset");
    let tree = file.tree("t").expect("t");
    let said = file.diagnostics();
    assert!(
        said.iter().any(|d| d
            .to_string()
            .contains("a later one reads by `hits.BitsHit::fBits`")),
        "{said:?}"
    );
    assert!(tree.to_string().contains("hits.BitsHit::fBits"), "{tree}");
    // A reader of the member reads it, not its object's bits.
    let only = tree
        .reader()
        .projection(["hits.BitsHit::fBits"])
        .build()
        .expect("reader");
    assert_eq!(only.columns(), ["hits.BitsHit::fBits"]);
    // The collection reads whole, each item with its member's bits.
    let entries: Vec<Value> = tree
        .column::<Value>("hits")
        .expect("hits")
        .read(..)
        .expect("hits");
    let firsts: Vec<Option<bool>> = entries
        .iter()
        .map(|e| {
            let hit = e.as_list().expect("a list").last()?;
            let Some(Value::Array(Scalars::Bool(bits))) = hit.as_object()?.get("fBits") else {
                unreachable!("no bits in {hit:?}")
            };
            bits.first().copied()
        })
        .collect();
    assert_eq!(firsts, [None, Some(true), Some(false), Some(false)]);
}

/// References written by ROOT (`tests/cross/root_references.C`): in keys,
/// a `TRef` and a `TRefArray` name objects of other keys; in a tree, a
/// `TRef` and a `TRefArray` name objects of the same entry's collection.
#[test]
fn references_name_their_objects() {
    let file = open("root_references");
    let refs = file.references().expect("references");
    let name = |o: Option<&DynObject>| o.and_then(|o| o.str("fName").ok()).map(str::to_owned);
    let r#ref = file.get_dyn("ref").expect("ref");
    assert_eq!(name(refs.get(&r#ref)), Some("a".to_owned()));
    let both = file.get_dyn("refs").expect("refs");
    let named: Vec<Option<String>> = refs.get_all(&both).into_iter().map(name).collect();
    assert_eq!(named, [Some("a".to_owned()), Some("b".to_owned())]);
    // Objects a reference names carry the index of their process ID.
    let a = file.get_dyn("a").expect("a");
    assert_eq!(
        a.base("TObject").and_then(|b| b.get("fPID")),
        Some(&Value::U16(0))
    );
    // In the tree, by entry, through its table of references.
    let tree = file.tree("t").expect("t");
    let column = |name: &str| {
        tree.column::<Value>(name)
            .expect(name)
            .read(..)
            .expect(name)
    };
    let (last, even) = (column("last"), column("even"));
    let text = |o: Option<&DynObject>| o.and_then(|o| o.str("fString").ok()).map(str::to_owned);
    for e in 0..3_usize {
        let entry = tree.references(e as u64).expect("references");
        let last = last[e].as_object().expect("a TRef");
        assert_eq!(text(entry.get(last)), Some(format!("{e}:{e}")));
        let even = even[e].as_object().expect("a TRefArray");
        let found: Vec<Option<String>> = entry.get_all(even).into_iter().map(text).collect();
        let want: Vec<Option<String>> = (0..=e)
            .step_by(2)
            .map(|k| Some(format!("{e}:{k}")))
            .collect();
        assert_eq!(found, want, "entry {e}");
    }
}

/// What the references of each entry of a tree with a table of references
/// name (`tests/cross/root_tree_references.C`), a line per entry of
/// `entries`: the names of the objects of `all`'s, then of `to_hit`,
/// `to_named`, `to_split` and `to_previous`; `-` for none, `?` for an
/// object of no name.
fn tree_references(tree: &rhizoid_io::Tree, entries: &[u64]) -> Vec<String> {
    fn name(o: Option<&DynObject>) -> &str {
        o.map_or("-", |o| o.str("fName").unwrap_or("?"))
    }
    let column = |name: &str| {
        tree.column::<Value>(name)
            .expect(name)
            .read(..)
            .expect(name)
    };
    let refs: Vec<Vec<Value>> = ["to_hit", "to_named", "to_split", "to_previous"]
        .into_iter()
        .map(column)
        .collect();
    let all = column("all");
    entries
        .iter()
        .map(|&e| {
            let entry = tree.references(e).expect("references");
            let at = usize::try_from(e).expect("entry");
            // The objects of the entry's branches marked referenced: the
            // hits, `named` and `split`; not the previous entry's `named`.
            assert_eq!(entry.len(), at + 3, "entry {e}");
            let mut line = e.to_string();
            for o in entry.get_all(all[at].as_object().expect("a TRefArray")) {
                line.push('|');
                line.push_str(name(o));
            }
            for column in &refs {
                line.push('|');
                line.push_str(name(entry.get(column[at].as_object().expect("a TRef"))));
            }
            line
        })
        .collect()
}

/// References in a tree with a table of references
/// (`tests/cross/root_tree_references.C`) name the objects of other
/// branches of their entry: of a split `TClonesArray`, of an unsplit
/// `TNamed`, of a split `TNamed`, whose `fBits` sub-branch the table
/// names. A reference to an object of another entry names none. With
/// `RHIZOID_ROOT`, ROOT finds the same objects through its table. It reads
/// the entries last first: ROOT keeps the objects of an entry read before
/// in memory, and a reference to one of them would find in its place the
/// object read there since. ROOT's table reads only the `fBits`
/// sub-branch of `split`, which leaves the object unread: ROOT reads that
/// branch whole before following `to_split`.
#[test]
fn references_of_a_tree_entry_name_objects_of_other_branches() {
    let file = open("root_tree_references");
    let tree = file.tree("t").expect("t");
    let lines = tree_references(&tree, &[2, 1, 0]);
    assert_eq!(
        lines,
        [
            "2|hit 2:0|hit 2:2|named 2|-|hit 2:2|named 2|split 2|-",
            "1|hit 1:0|named 1|-|hit 1:1|named 1|split 1|-",
            "0|hit 0:0|named 0|hit 0:0|named 0|split 0|-",
        ]
    );
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = TempDir::new("tree-refs");
    let script = dir.path("read_refs.C");
    std::fs::write(
        &script,
        r#"const char *name(TObject *o) { return o ? o->GetName() : "-"; }
void read_refs(const char *path) {
   TFile *f = TFile::Open(path);
   TTree *t = (TTree *)f->Get("t");
   TRef *to_hit = 0, *to_named = 0, *to_split = 0, *to_previous = 0;
   TRefArray *all = 0;
   TNamed *split = 0;
   t->SetBranchAddress("to_hit", &to_hit);
   t->SetBranchAddress("to_named", &to_named);
   t->SetBranchAddress("to_split", &to_split);
   t->SetBranchAddress("to_previous", &to_previous);
   t->SetBranchAddress("all", &all);
   t->SetBranchAddress("split", &split);
   for (Long64_t e = t->GetEntries() - 1; e >= 0; --e) {
      // Only the references: ROOT reads the branches they name, the
      // array's first, one reference at a time.
      t->GetBranch("to_hit")->GetEntry(e);
      t->GetBranch("to_named")->GetEntry(e);
      t->GetBranch("to_split")->GetEntry(e);
      t->GetBranch("to_previous")->GetEntry(e);
      t->GetBranch("all")->GetEntry(e);
      TString line = TString::Format("LINE %lld", e);
      for (int i = 0; i < all->GetEntriesFast(); ++i) {
         TObject *o = all->At(i);
         line += TString::Format("|%s", name(o));
      }
      TObject *hit = to_hit->GetObject();
      line += TString::Format("|%s", name(hit));
      TObject *named = to_named->GetObject();
      line += TString::Format("|%s", name(named));
      t->GetBranch("split")->GetEntry(e);
      TObject *in_split = to_split->GetObject();
      line += TString::Format("|%s", name(in_split));
      TObject *previous = to_previous->GetObject();
      line += TString::Format("|%s", name(previous));
      printf("%s\n", line.Data());
   }
}
"#,
    )
    .expect("script");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_tree_references.root");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), data.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let theirs: Vec<&str> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("LINE "))
        .collect();
    assert_eq!(theirs, lines, "{stdout}");
}

/// A tree without a table of references, an entry past the tree's, and a
/// damaged table are errors that say so; the other entries read.
#[test]
fn references_of_a_tree_entry_report_what_is_wrong() {
    let none = open("uproot_trees").tree("events").expect("events");
    assert!(!none.has_reference_table());
    let e = none.references(u64::MAX).expect_err("no table");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::NotFound);
    assert_eq!(
        e.to_string(),
        "the tree has no table of references (a `TBranchRef`, made by `TTree::BranchRef`), \
         so which branch holds the object a reference names is not recorded: read the branch \
         that holds the objects, and look them up with `References::from_values` (in key \
         `events`)"
    );
    let tree = open("root_tree_references").tree("t").expect("t");
    assert!(tree.has_reference_table());
    let e = tree.references(3).expect_err("past");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        "entry 3 is past the tree's 3 entries: ask for one below 3 (in key `t`)"
    );
    // Entry 0 of the table: one process ID, four unique IDs, the first of
    // no object, then those of `hits`, `named` and `split` (branches 1, 2
    // and 6 of the table's list, counted from 1, which holds every branch
    // filled, sub-branches included: 6 is `split`'s `fBits`). Found by its
    // bytes: the fixture is written uncompressed.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_tree_references.root");
    let bytes = std::fs::read(path).expect("read");
    let entry: Vec<u8> = [-1_i32, 4, 0, 1, 2, 6]
        .iter()
        .flat_map(|i| i.to_be_bytes())
        .collect();
    let at = bytes
        .windows(entry.len())
        .position(|w| w == entry.as_slice())
        .expect("entry 0 of the table, uncompressed");
    let patched = |int: usize, value: i32| {
        let mut out = bytes.clone();
        out[at + 4 * int..at + 4 * int + 4].copy_from_slice(&value.to_be_bytes());
        File::from_source(out, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("t")
    };
    let damaged = |int: usize, value: i32| {
        let e = patched(int, value).references(0).expect_err("damaged");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::Malformed);
        e.to_string()
    };
    let says = |why: &str| {
        format!(
            "entry 0 of the table of references is damaged: {why}: the file is damaged; the \
             tree's other branches read: read the branch that holds the objects, and look them \
             up with `References::from_values` (in column `TRefTable`, in key `t`)"
        )
    };
    assert_eq!(
        damaged(5, 127),
        says(
            "it puts unique ID 3 in branch number 127 (counted from 1), and its list holds 13 branches"
        )
    );
    assert_eq!(
        damaged(5, -5),
        says("it puts unique ID 3 in branch number -5, which no branch has")
    );
    assert_eq!(
        damaged(1, 9),
        says("its process ID 0 holds 9 unique IDs, and it ends after 4")
    );
    assert_eq!(damaged(1, 3), says("1 integer follows its end"));
    assert_eq!(
        damaged(0, -3),
        says("it holds 3 process IDs, and ends after 1")
    );
    // The other entries read as before.
    assert_eq!(
        tree_references(&patched(5, 127), &[2, 1]),
        tree_references(&tree, &[2, 1])
    );
}

/// The fixtures of references through friend trees
/// (`tests/cross/root_friend_references.C`): `root_friend_references.root`,
/// whose tree `t` has the friends `hits` (aliased `h`) in
/// `root_friend_references_friend.root`, then `same`, `plain` and `short`
/// in its own file.
fn friend_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.root"))
}

const FRIEND: &str = "root_friend_references_friend";

/// What the references of each entry of `t` name, a line per entry of
/// `entries`: the names of the objects of `all`'s, then of `to_hit`,
/// `to_extra`, `to_same`, `to_short` and `to_own`; `-` for none. Each
/// entry's references come from `refs`.
fn friend_reference_lines(
    tree: &rhizoid_io::Tree,
    entries: &[u64],
    mut refs: impl FnMut(u64) -> rhizoid_io::References,
) -> Vec<String> {
    fn name(o: Option<&DynObject>) -> &str {
        o.map_or("-", |o| o.str("fName").unwrap_or("?"))
    }
    let column = |name: &str| {
        tree.column::<Value>(name)
            .expect(name)
            .read(..)
            .expect(name)
    };
    let singles: Vec<Vec<Value>> = ["to_hit", "to_extra", "to_same", "to_short", "to_own"]
        .into_iter()
        .map(column)
        .collect();
    let all = column("all");
    entries
        .iter()
        .map(|&e| {
            let entry = refs(e);
            let at = usize::try_from(e).expect("entry");
            let mut line = e.to_string();
            for o in entry.get_all(all[at].as_object().expect("a TRefArray")) {
                line.push('|');
                line.push_str(name(o));
            }
            for column in &singles {
                line.push('|');
                line.push_str(name(entry.get(column[at].as_object().expect("a TRef"))));
            }
            line
        })
        .collect()
}

/// The references of entry `e` of `tree`, every friend searched.
fn searched(tree: &rhizoid_io::Tree, e: u64) -> rhizoid_io::References {
    let refs = tree.references(e).expect("references");
    let errors: Vec<String> = refs
        .not_searched()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(errors, Vec::<String>::new(), "entry {e}");
    refs
}

/// What `t`'s references name, every friend found.
const FRIEND_LINES: [&str; 3] = [
    "2|hit 2:0|hit 2:2|same 2|own 2|hit 2:2|extra 2|same 2|-|own 2",
    "1|hit 1:0|same 1|own 1|hit 1:1|extra 1|same 1|short 1|own 1",
    "0|hit 0:0|same 0|own 0|hit 0:0|extra 0|same 0|short 0|own 0",
];

/// References in a tree name objects of its friends, through the friends'
/// tables of references: of a split `TClonesArray` and an unsplit
/// `TNamed` in a friend in another file (aliased `h`), whose process ID
/// has another number there (1, where it is 0 in the tree's file); of
/// unsplit `TNamed`s in friends in the same file, one of fewer entries; and
/// of the tree itself. A friend without a table is passed over. With
/// `RHIZOID_ROOT`, ROOT finds the same objects. ROOT searches the table it
/// read last, which reading a friend's branch makes the friend's: the
/// macro reads the reference's branch again before following each, which
/// makes it the tree's again, as rhizoid always searches. ROOT takes the
/// friend's file name from the current directory: the macro runs in the
/// fixture's.
#[test]
fn references_of_a_tree_entry_name_objects_of_its_friends() {
    let file =
        File::open(friend_fixture("root_friend_references"), ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("t");
    let friends: Vec<(&str, &str, Option<&str>)> = tree
        .friends()
        .iter()
        .map(|f| (f.name(), f.tree(), f.file()))
        .collect();
    let other = format!("{FRIEND}.root");
    assert_eq!(
        friends,
        [
            ("h", "hits", Some(other.as_str())),
            ("same", "same", None),
            ("plain", "plain", None),
            ("short", "short", None),
        ]
    );
    // The hits, `extra`, `same`, `short` (in entries 0 and 1) and `own`.
    for e in 0..3 {
        let want = (e + 1) + 3 + usize::from(e < 2);
        assert_eq!(searched(&tree, e as u64).len(), want, "entry {e}");
    }
    let lines = friend_reference_lines(&tree, &[2, 1, 0], |e| searched(&tree, e));
    assert_eq!(lines, FRIEND_LINES);
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = TempDir::new("friend-refs");
    let script = dir.path("read_friend_refs.C");
    std::fs::write(
        &script,
        r#"const char *name(TObject *o) { return o ? o->GetName() : "-"; }
void read_friend_refs(const char *path) {
   TFile *f = TFile::Open(path);
   TTree *t = (TTree *)f->Get("t");
   TRef *to_hit = 0, *to_extra = 0, *to_same = 0, *to_short = 0, *to_own = 0;
   TRefArray *all = 0;
   t->SetBranchAddress("to_hit", &to_hit);
   t->SetBranchAddress("to_extra", &to_extra);
   t->SetBranchAddress("to_same", &to_same);
   t->SetBranchAddress("to_short", &to_short);
   t->SetBranchAddress("to_own", &to_own);
   t->SetBranchAddress("all", &all);
   for (Long64_t e = t->GetEntries() - 1; e >= 0; --e) {
      t->GetBranch("all")->GetEntry(e);
      TString line = TString::Format("LINE %lld", e);
      for (int i = 0; i < all->GetEntriesFast(); ++i) {
         // Reading the reference's branch makes the tree's table current.
         t->GetBranch("all")->GetEntry(e);
         TObject *o = all->At(i);
         line += TString::Format("|%s", name(o));
      }
      t->GetBranch("to_hit")->GetEntry(e);
      TObject *hit = to_hit->GetObject();
      line += TString::Format("|%s", name(hit));
      t->GetBranch("to_extra")->GetEntry(e);
      TObject *extra = to_extra->GetObject();
      line += TString::Format("|%s", name(extra));
      t->GetBranch("to_same")->GetEntry(e);
      TObject *same = to_same->GetObject();
      line += TString::Format("|%s", name(same));
      t->GetBranch("to_short")->GetEntry(e);
      TObject *in_short = to_short->GetObject();
      line += TString::Format("|%s", name(in_short));
      t->GetBranch("to_own")->GetEntry(e);
      TObject *own = to_own->GetObject();
      line += TString::Format("|%s", name(own));
      printf("%s\n", line.Data());
   }
}
"#,
    )
    .expect("script");
    let data = friend_fixture("root_friend_references");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), data.display()))
        .current_dir(data.parent().expect("a directory"))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let theirs: Vec<&str> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("LINE "))
        .collect();
    assert_eq!(theirs, lines, "{stdout}\n{stderr}");
}

/// The hint of a friend in another file that is not searched.
fn not_searched_hint(file: &str) -> String {
    format!(
        "the tree's friend `h` (tree `hits` in `{file}`) is not searched for the objects \
         references name: put its file where the tree names it, or allow its place with \
         `ReadOptions::other_files`; or read the branches that hold the objects, and look \
         them up with `References::from_values` (in key `t`)"
    )
}

/// The lines of `tree` without the objects of `h`: the hits and `extra`.
const WITHOUT_H: [&str; 3] = [
    "2|-|-|same 2|own 2|-|-|same 2|-|own 2",
    "1|-|same 1|own 1|-|-|same 1|short 1|own 1",
    "0|-|same 0|own 0|-|-|same 0|short 0|own 0",
];

/// The references of `tree`, and why `h` was not searched, the same at
/// every entry.
fn without_h(tree: &rhizoid_io::Tree) -> String {
    let mut said = Vec::new();
    let lines = friend_reference_lines(tree, &[2, 1, 0], |e| {
        let refs = tree.references(e).expect("references");
        let errors: Vec<String> = refs
            .not_searched()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        said.extend(errors);
        refs
    });
    assert_eq!(lines, WITHOUT_H);
    said.dedup();
    assert_eq!(said.len(), 1, "{said:?}");
    said.remove(0)
}

/// A friend that cannot be opened is not searched; the references of the
/// tree and of its other friends are found, and the error, which names
/// the friend and says what to do, is kept with them: its file not next
/// to the tree's, a tree opened from its bytes (which is nowhere), and a
/// friend's tree not in its file. ROOT crashes on the first, when a
/// reference is followed to the friends.
#[test]
fn references_of_a_tree_entry_report_a_friend_that_cannot_be_opened() {
    let dir = TempDir::new("friend-missing");
    let alone = dir.path("root_friend_references.root");
    std::fs::copy(friend_fixture("root_friend_references"), &alone).expect("copy");
    let tree = File::open(&alone, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("t");
    let missing = dir.path(&format!("{FRIEND}.root"));
    let os = std::fs::File::open(&missing).expect_err("not there");
    let hint = not_searched_hint(&format!("{FRIEND}.root"));
    assert_eq!(
        without_h(&tree),
        format!("cannot open `{}`: {os}; {hint}", missing.display())
    );
    let refs = tree.references(0).expect("references");
    assert_eq!(
        refs.not_searched()[0].kind(),
        rhizoid_io::ErrorKind::NotFound
    );
    // A clone keeps them.
    assert_eq!(
        refs.clone().not_searched()[0].to_string(),
        refs.not_searched()[0].to_string()
    );

    let bytes = std::fs::read(friend_fixture("root_friend_references")).expect("read");
    let nowhere = File::from_source(bytes, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("t");
    assert_eq!(
        without_h(&nowhere),
        format!(
            "`{FRIEND}.root` is next to this file, which was not opened by a path or a URL; \
             {hint}"
        )
    );

    // The friend's file without its tree: `hits` renamed `hats` in a copy.
    let other = std::fs::read(friend_fixture(FRIEND)).expect("read");
    std::fs::write(&missing, replaced(&other, b"hits", b"hats")).expect("write");
    let tree = File::open(&alone, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("t");
    assert_eq!(
        without_h(&tree),
        format!("no key `hits` in the top directory; did you mean `hats`?; {hint}")
    );
}

/// A friend named with `..` is not next to the tree's file: it is read
/// only where `ReadOptions::other_files` allows. A friend opened once
/// serves every entry, and the tree's clones, even once its file is gone.
#[test]
fn references_of_a_tree_entry_open_friends_where_allowed() {
    let dir = TempDir::new("friend-elsewhere");
    let (trees, others) = (dir.path("t"), dir.path("o"));
    std::fs::create_dir_all(&trees).expect("dir");
    std::fs::create_dir_all(&others).expect("dir");
    // The same length as the stored name, which the file keeps uncompressed.
    let stored = format!("{FRIEND}.root");
    let name = "../o/friend_references_friend.root";
    assert_eq!(name.len(), stored.len());
    let bytes = std::fs::read(friend_fixture("root_friend_references")).expect("read");
    assert_eq!(
        bytes
            .windows(stored.len())
            .filter(|w| *w == stored.as_bytes())
            .count(),
        1,
        "the friend's name, stored once"
    );
    let at = trees.join("root_friend_references.root");
    std::fs::write(&at, replaced(&bytes, stored.as_bytes(), name.as_bytes())).expect("write");
    let friend = others.join("friend_references_friend.root");
    std::fs::copy(friend_fixture(FRIEND), &friend).expect("copy");

    let refused = File::open(&at, ReadOptions::new())
        .expect("open")
        .tree("t")
        .expect("t");
    assert_eq!(
        without_h(&refused),
        format!(
            "`{name}` is not next to this file: rhizoid reads the files a tree names from \
             elsewhere only where `ReadOptions::other_files` allows; allow its directory or \
             URL prefix there; {}",
            not_searched_hint(name)
        )
    );
    assert_eq!(
        refused.references(0).expect("references").not_searched()[0].kind(),
        rhizoid_io::ErrorKind::Unsupported
    );

    let allowed = File::open(
        &at,
        ReadOptions::new().other_files(rhizoid_io::OtherFiles::new().directory(&others)),
    )
    .expect("open")
    .tree("t")
    .expect("t");
    let lines = friend_reference_lines(&allowed, &[2], |e| searched(&allowed, e));
    assert_eq!(lines, FRIEND_LINES[..1]);
    // Opened once: the file can go (where the system lets an open file go).
    #[cfg(unix)]
    {
        std::fs::remove_file(&friend).expect("remove");
        let clone = allowed.clone();
        let lines = friend_reference_lines(&clone, &[1, 0], |e| searched(&clone, e));
        assert_eq!(lines, FRIEND_LINES[1..]);
    }
}

/// `bytes` with every `from` replaced by `to`, of the same length.
fn replaced(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_ne!(from, [0_u8; 0]);
    assert_eq!(from.len(), to.len());
    let mut out = bytes.to_vec();
    let mut i = 0;
    while let Some(p) = out[i..].windows(from.len()).position(|w| w == from) {
        out[i + p..i + p + to.len()].copy_from_slice(to);
        i += p + from.len();
    }
    out
}

/// A file whose header gives its `StreamerInfo` record no bytes has no
/// schema rules and no class descriptions: the record is not read.
#[test]
fn a_streamer_info_record_of_no_bytes_is_not_read() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_rules.root");
    let mut bytes = std::fs::read(path).expect("read");
    // `fNbytesInfo`, after `fSeekInfo` of 4 or 8 bytes.
    let large = i32::from_be_bytes(bytes[4..8].try_into().expect("4")) >= 1_000_000;
    let at = if large { 53 } else { 41 };
    assert_ne!(bytes[at - 4..at], [0; 4], "fSeekInfo");
    bytes[at..at + 4].fill(0);
    let file = File::from_source(bytes, ReadOptions::new()).expect("open");
    assert_eq!(file.schema_rules().expect("rules"), Vec::<String>::new());
    assert_eq!(file.streamer_infos().expect("infos").len(), 0);
}

/// The objects references name, of values built by hand: by process ID
/// and unique ID; marked referenced, without a process ID, by unique ID
/// alone; inside bases and members too. Unique IDs of no object (0, but
/// for the process's top byte) name none.
#[test]
fn references_find_objects_by_their_ids() {
    let tobject = |uid: u32, bits: u32, pid: Option<u16>| {
        let mut o = DynObject::new("TObject")
            .with("fUniqueID", uid)
            .with("fBits", bits);
        if let Some(pid) = pid {
            o.set("fPID", pid);
        }
        o
    };
    let named = |name: &str, base: DynObject| {
        Value::from(DynObject::new("TNamed").with_base(base).with("fName", name))
    };
    let held = DynObject::new("Holder")
        .with_base(DynObject::new("Base").with("fInner", named("held", tobject(13, 0, Some(2)))));
    let values = [
        named("a", tobject(5, 0, Some(2))),
        named("zero", tobject(0x0100_0000, 0, Some(2))),
        Value::from(tobject(7, 0, Some(2))),
        named("b", tobject(0x0100_0009, 0x10, None)),
        named("unmarked", tobject(11, 0, None)),
        named("no id", tobject(0x0100_0000, 0x10, None)),
        Value::from(held),
    ];
    let refs = rhizoid_io::References::from_values(&values);
    let name = |o: Option<&DynObject>| o.map(|o| o.str("fName").unwrap_or(o.class()).to_owned());
    assert_eq!(name(refs.find(2, 5)), Some("a".to_owned()));
    assert_eq!(name(refs.find(2, 0x0300_0005)), Some("a".to_owned()));
    assert_eq!(name(refs.find(2, 7)), Some("TObject".to_owned()));
    assert_eq!(name(refs.find(4, 0x0300_0009)), Some("b".to_owned()));
    assert_eq!(name(refs.find(2, 13)), Some("held".to_owned()));
    assert_eq!(name(refs.find(2, 0)), None);
    assert_eq!(name(refs.find(2, 0x0100_0000)), None);
    assert_eq!(name(refs.find(0, 11)), None);
    assert_eq!(refs.len(), 5);
    assert!(!refs.is_empty());
    let one = rhizoid_io::References::from_values(&values[..1]);
    assert_eq!((one.len(), one.is_empty()), (1, false));
    let none = rhizoid_io::References::from_values(&values[4..6]);
    assert_eq!((none.len(), none.is_empty()), (0, true));
}

/// A file's references are those of the last cycle of each name: of a
/// referenced `a` written again as an object no reference names, none.
#[test]
fn references_are_of_the_last_cycle() {
    let file = open("root_references");
    let dir = TempDir::new("ref-cycles");
    let path = dir.path("cycles.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.copy_from(&file, "a").expect("write");
    f.put("a", &DynObject::new("TNamed").with("fName", "plain"))
        .expect("write");
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    let cycles: Vec<u16> = back.keys().map(|k| k.cycle()).collect();
    let first = back.get::<Value>("a;1").expect("a;1");
    assert_eq!(rhizoid_io::References::from_values([&first]).len(), 1);
    let refs = back.references().expect("references");
    assert!(refs.is_empty(), "{cycles:?}: {refs:?}");
}

/// Keys of STL collections and strings take nothing from a file's
/// references, and do not stop them.
#[test]
fn references_pass_over_collection_keys() {
    for name in ["root_odd_objects", "root_member_wise"] {
        let refs = open(name).references();
        assert!(refs.is_ok_and(|r| r.is_empty()), "{name}");
    }
}

/// A reference to an object in an STL collection
/// (`tests/cross/root_stl_references.C`): a `TRef` to the second of a
/// `std::vector<TNamed*>`, another key, names it.
#[test]
fn references_find_objects_in_stl_collections() {
    let file = open("root_stl_references");
    let refs = file.references().expect("references");
    assert_eq!(refs.len(), 1);
    let r#ref = file.get_dyn("ref").expect("ref");
    let found = refs.get(&r#ref).and_then(|o| o.str("fName").ok());
    assert_eq!(found, Some("b"));
}

/// A key of no name (`root_odd_layout.root` has one) is read for
/// references as any other: it has no path, but a name and a cycle.
#[test]
fn references_read_keys_of_no_name() {
    let file = open("root_odd_layout");
    assert!(file.keys().any(|k| k.name().is_empty()));
    assert!(file.references().is_ok_and(|r| r.is_empty()));
}

/// An object of a class the file does not describe is passed over; a
/// damaged one is an error.
#[test]
fn references_pass_over_unknown_classes_and_report_damage() {
    let dir = TempDir::new("ref-unknown");
    let path = dir.path("unknown.root");
    let named = DynObject::new("TNamed").with("fName", "a name to damage");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("u", &named).expect("write");
    f.finish().expect("write");
    let bytes = std::fs::read(&path).expect("read");
    let patched = |from: &[u8], to: &[u8]| {
        let mut out = bytes.clone();
        let mut found = Vec::new();
        for at in 0..=out.len() - from.len() {
            if &out[at..at + from.len()] == from {
                out[at..at + to.len()].copy_from_slice(to);
                found.push(at);
            }
        }
        assert!(!found.is_empty(), "{from:?} not found");
        (
            File::from_source(out, ReadOptions::new()).expect("open"),
            found[0],
        )
    };
    // The key's class, in its header and in the list of keys.
    let (unknown, _) = patched(b"\x06TNamed\x01u", b"\x06TNamex\x01u");
    assert!(unknown.references().expect("passed over").is_empty());
    // The name's length, past the object's end. The offset is in the
    // object, after the length's byte: the file's name, before it, varies.
    let (damaged, at) = patched(b"\x10a name to damage", b"\x7f");
    let e = damaged.references().expect_err("damaged");
    assert_eq!(
        e.to_string(),
        format!(
            "unexpected end of buffer (needed 127, had 17) (at offset {:#x}, in class \
             TNamed, in key `u;1`)",
            at + 1
        )
    );
}

/// A class with a schema rule (`tests/cross/root_rules.C`): ROOT embeds the
/// rule in the file, and it reads as its text. A file of a tree holds
/// `TTree`'s two.
#[test]
fn schema_rules_are_read() {
    let rules = open("root_rules").schema_rules().expect("rules");
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert!(
        rules[0].contains(r#"sourceClass="Ruled""#)
            && rules[0].contains(r#"code="{ fX = 2 * onfile.fY; }""#),
        "{rules:?}"
    );
    let tree = open("root_references").schema_rules().expect("tree");
    assert_eq!(tree.len(), 2, "{tree:?}");
    assert!(
        tree.iter().all(|r| r.contains(r#"sourceClass="TTree""#)),
        "{tree:?}"
    );
}
