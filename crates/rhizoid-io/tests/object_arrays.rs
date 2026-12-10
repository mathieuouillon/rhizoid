//! Fixed arrays of objects in the elements of a split `TClonesArray`, as
//! Delphes writes `Jet::TrimmedP4[5]` (`tests/cross/root_object_arrays.C`):
//! every value the macro wrote is read back.

use std::path::Path;

use rhizoid_io::{DynObject, File, ReadOptions, Value};

fn file() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_object_arrays.root");
    File::open(path, ReadOptions::new()).expect("open")
}

fn object(v: &Value) -> &DynObject {
    v.as_object()
        .unwrap_or_else(|| unreachable!("an object: {v:?}"))
}

fn list(v: &Value) -> &[Value] {
    v.as_list().unwrap_or_else(|| unreachable!("a list: {v:?}"))
}

/// Entry `e` has `e % 4` jets.
fn jets(e: usize) -> usize {
    e % 4
}

#[test]
fn arrays_of_objects_in_split_collections_read() {
    let tree = file().tree("t").expect("tree");
    let p4 = tree
        .column::<Value>("jets.fP4[3]")
        .expect("fP4")
        .read(..)
        .expect("fP4");
    assert_eq!(p4.len(), 6);
    for (e, entry) in p4.iter().enumerate() {
        let entry = list(entry);
        assert_eq!(entry.len(), jets(e), "entry {e}");
        for (j, jet) in entry.iter().enumerate() {
            let jet = list(jet);
            assert_eq!(jet.len(), 3, "{e} {j}");
            for (k, v) in jet.iter().enumerate() {
                let v = object(v);
                assert_eq!(v.class(), "TLorentzVector");
                let p = object(v.get("fP").expect("fP"));
                let xyz = ["fX", "fY", "fZ"].map(|m| p.f64(m).expect(m));
                #[expect(clippy::cast_precision_loss, reason = "small numbers")]
                let want = [e as f64, j as f64, k as f64];
                assert_eq!(xyz, want, "{e} {j} {k}");
                #[expect(clippy::cast_precision_loss, reason = "small numbers")]
                let energy = (100 * e + 10 * j + k) as f64;
                assert_eq!(v.f64("fE").expect("fE"), energy, "{e} {j} {k}");
            }
        }
    }

    let tags = tree
        .column::<Value>("jets.fTags[2]")
        .expect("fTags")
        .read(..)
        .expect("fTags");
    for (e, entry) in tags.iter().enumerate() {
        let entry = list(entry);
        assert_eq!(entry.len(), jets(e), "entry {e}");
        for (j, jet) in entry.iter().enumerate() {
            let names: Vec<&str> = list(jet)
                .iter()
                .map(|t| object(t).str("fName").expect("fName"))
                .collect();
            assert_eq!(names, [format!("{e}.{j}.0"), format!("{e}.{j}.1")]);
            let titles: Vec<&str> = list(jet)
                .iter()
                .map(|t| object(t).str("fTitle").expect("fTitle"))
                .collect();
            assert_eq!(titles, ["t0", "t1"]);
        }
    }

    // Strings: one header around those of all the jets, as for `TNamed`s.
    let labels = tree
        .column::<Value>("jets.fLabels[2]")
        .expect("fLabels")
        .read(..)
        .expect("fLabels");
    for (e, entry) in labels.iter().enumerate() {
        let entry = list(entry);
        assert_eq!(entry.len(), jets(e), "entry {e}");
        for (j, jet) in entry.iter().enumerate() {
            let got: Vec<&str> = list(jet).iter().filter_map(Value::as_str).collect();
            assert_eq!(got, [format!("L{e}.{j}.0"), format!("L{e}.{j}.1")]);
        }
    }
}

/// Arrays of collections of a class, member by member: one header and one
/// version of the class for all the jets of an entry, then each
/// collection's size and members.
#[test]
fn arrays_of_member_wise_collections_in_split_collections_read() {
    let tree = file().tree("t").expect("tree");
    let hits = tree
        .column::<Value>("jets.fHits[2]")
        .expect("fHits")
        .read(..)
        .expect("fHits");
    for (e, entry) in hits.iter().enumerate() {
        let entry = list(entry);
        assert_eq!(entry.len(), jets(e), "entry {e}");
        for (j, jet) in entry.iter().enumerate() {
            let slots = list(jet);
            assert_eq!(slots.len(), 2, "{e} {j}");
            for (k, slot) in slots.iter().enumerate() {
                let got: Vec<(i64, f64)> = list(slot)
                    .iter()
                    .map(|h| {
                        let h = object(h);
                        let id = h.get("fId").and_then(Value::as_i64).expect("fId");
                        (id, h.f64("fE").expect("fE"))
                    })
                    .collect();
                let want: Vec<(i64, f64)> = (0..k)
                    .map(|h| {
                        let id = i64::try_from(100 * e + 10 * j + h).expect("small");
                        #[expect(clippy::cast_precision_loss, reason = "small numbers")]
                        let energy = k as f64 + h as f64 / 2.0;
                        (id, energy)
                    })
                    .collect();
                assert_eq!(got, want, "{e} {j} {k}");
            }
        }
    }
}

/// The jets read whole, the arrays among their members.
#[test]
fn split_collections_with_arrays_of_objects_read_whole() {
    let tree = file().tree("t").expect("tree");
    let jets_column = tree
        .column::<Value>("jets")
        .expect("jets")
        .read(..)
        .expect("jets");
    let entry = list(&jets_column[3]);
    assert_eq!(entry.len(), jets(3));
    let jet = object(&entry[2]);
    assert_eq!(jet.f64("fPT").expect("fPT"), 32.0);
    let p4 = list(jet.get("fP4").expect("fP4"));
    assert_eq!(object(&p4[1]).f64("fE").expect("fE"), 321.0);
    let tags = list(jet.get("fTags").expect("fTags"));
    assert_eq!(object(&tags[1]).str("fName").expect("fName"), "3.2.1");
}
