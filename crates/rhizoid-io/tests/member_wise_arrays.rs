//! Fixed arrays of collections of a class in an object, which ROOT streams
//! member by member (`tests/cross/root_member_wise_arrays.C`): every value
//! the macro wrote is read back.

use std::path::Path;

use rhizoid_io::{DynObject, File, ReadOptions, Value};

fn file() -> File {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_member_wise_arrays.root");
    File::open(path, ReadOptions::new()).expect("open")
}

fn object(v: &Value) -> &DynObject {
    v.as_object()
        .unwrap_or_else(|| unreachable!("an object: {v:?}"))
}

fn list(v: &Value) -> &[Value] {
    v.as_list().unwrap_or_else(|| unreachable!("a list: {v:?}"))
}

/// `(id, e, label)` of each hit.
fn hits(v: &Value) -> Vec<(i64, f64, String)> {
    list(v)
        .iter()
        .map(|h| {
            let h = object(h);
            assert_eq!(h.class(), "ArrHit");
            (
                h.get("id").and_then(Value::as_i64).expect("id"),
                h.f64("e").expect("e"),
                h.str("label").expect("label").to_owned(),
            )
        })
        .collect()
}

#[test]
fn arrays_of_member_wise_collections_in_objects_read() {
    let event = file().get_dyn("event").expect("event");
    assert_eq!(event.class(), "ArrEvent");
    let arrays = list(event.get("hits").expect("hits"));
    assert_eq!(arrays.len(), 3);
    assert_eq!(hits(&arrays[0]), []);
    assert_eq!(hits(&arrays[1]), [(10, 1.0, "1.0".to_owned())]);
    assert_eq!(
        hits(&arrays[2]),
        [(20, 2.0, "2.0".to_owned()), (21, 2.25, "2.1".to_owned())]
    );
    assert_eq!(
        hits(event.get("one").expect("one")),
        [(99, 9.5, "one".to_owned())]
    );
}
