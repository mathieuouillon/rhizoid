//! Branches that hold none of their tree's entries: switched off
//! (`kDoNotProcess`) when the tree was copied. Of `uproot-issue327.root`, in
//! `RHIZOID_CORPUS` (else skipped): ALICE's `DstTree`, 98 entries, of which
//! 110 sub-branches of split collections hold none.

use std::path::PathBuf;

use rhizoid_io::{File, Value};

fn file() -> Option<File> {
    let path = PathBuf::from(std::env::var("RHIZOID_CORPUS").ok()?).join("uproot-issue327.root");
    path.exists().then(|| File::open(path).expect("open"))
}

/// The members of every item of every entry, by name, bases flattened.
fn members(entries: &[Value], name: &str) -> Vec<Option<Value>> {
    fn find(v: &Value, name: &str) -> Option<Value> {
        let o = v.as_object()?;
        if let Some(x) = o.get(name) {
            return Some(x.clone());
        }
        o.members()
            .filter(|(k, _)| k.starts_with(':'))
            .find_map(|(_, part)| find(part, name))
    }
    entries
        .iter()
        .flat_map(|e| e.as_list().unwrap_or_default().iter())
        .map(|item| find(item, name))
        .collect()
}

/// A collection read whole leaves out the members whose branches hold
/// nothing, and says so; the others are the values of their branches.
#[test]
fn members_of_no_entries_are_left_out() {
    let Some(file) = file() else { return };
    let tree = file.tree("DstTree").expect("tree");
    assert_eq!(tree.len(), 98);
    let tracks = tree
        .column::<Value>("fTracks")
        .expect("fTracks")
        .read(..)
        .expect("read");
    assert_eq!(tracks.len(), 98);
    assert!(members(&tracks, "fMCFlags").iter().all(Option::is_none));
    let ids = members(&tracks, "fTrackId");
    let leaf = tree.read("fTracks.fTrackId", ..).expect("leaf");
    let leaf: Vec<f64> = (0..leaf.len())
        .filter_map(|i| leaf.get(i))
        .flat_map(|v| match v {
            Value::Array(a) => a.to_f64_vec(),
            _ => Vec::new(),
        })
        .collect();
    assert_ne!(leaf.len(), 0);
    let ids: Vec<f64> = ids
        .iter()
        .map(|v| v.as_ref().and_then(Value::as_f64).expect("an id"))
        .collect();
    assert_eq!(ids, leaf);
    let said = file.diagnostics();
    assert!(
        said.iter()
            .any(|d| d.message().contains("fTracks.fMCFlags") && d.message().contains("left out")),
        "{said:?}"
    );
    // The whole event reads too.
    assert_eq!(tree.read("Event", ..).expect("Event").len(), 98);
    // A switched-off branch alone reads only as empty.
    assert!(tree.read("fTracks.fMCFlags", ..).expect("empty").is_empty());
    assert!(tree.read("fTracks.fMCFlags", 0..1).is_err());
}
