//! ROOT's own classes, which rhizoid has no model of, read as objects
//! (`tests/cross/root_classes.C`): from a file with their descriptions,
//! and from one without them, by rhizoid's built-in descriptions. Every
//! value the macro wrote is read back from both.

use std::path::Path;

use rhizoid_io::columnar::{Column, Scalars};
use rhizoid_io::{Datime, DynObject, File, Value};

fn open(name: &str) -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.root"));
    File::open(path).expect("open")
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
    rhizoid_io::update(&copy, |f| f.put("again", &arrays)).expect("put");
    let again = File::open(&copy)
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
    // In the tree, by entry.
    let tree = file.tree("t").expect("t");
    let column = |name: &str| {
        tree.column::<Value>(name)
            .expect(name)
            .read(..)
            .expect(name)
    };
    let (strings, last, even) = (column("strings"), column("last"), column("even"));
    let text = |o: Option<&DynObject>| o.and_then(|o| o.str("fString").ok()).map(str::to_owned);
    for e in 0..3_usize {
        let entry = rhizoid_io::References::from_values([&strings[e]]);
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
    let file = File::from_source(bytes).expect("open");
    assert_eq!(file.schema_rules().expect("rules"), Vec::<String>::new());
    assert_eq!(file.streamer_infos().expect("infos").len(), 0);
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
