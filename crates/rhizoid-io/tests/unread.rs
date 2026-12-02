//! Branches ROOT writes that rhizoid could not read, one tree of
//! `root_unread.root` for each (`tests/cross/root_unread.C`): every value
//! the macro wrote is read back.

use std::path::Path;

use rhizoid_io::tree::Tree;
use rhizoid_io::{DynObject, File, Value};

fn file() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_unread.root");
    File::open(path).expect("open")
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
