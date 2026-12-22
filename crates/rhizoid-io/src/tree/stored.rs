//! What a tree's object, and those of its branches and leaves, hold: their
//! members by name, zero or empty for what is not there, as an older version
//! of ROOT wrote them; and the baskets and clusters they list. For those that
//! rewrite such objects: extension, merging. Reading checks each member
//! (`Branch::from_dyn`).

use crate::ObjectIndex;
use crate::core::error::{Error, Result};
use crate::streamer::{DynObject, Value};
use crate::write::BasketRecord;

/// The fewest slots ROOT gives a branch's table of baskets.
const MIN_MAX_BASKETS: usize = 10;

/// An integer member.
pub(crate) fn int(o: &DynObject, member: &str) -> i64 {
    o.get(member).and_then(whole).unwrap_or(0)
}

/// An integer: or a whole `double`, as counts were (`Stat_t`) in the trees
/// and branches of ROOT 3 and of Geant4's g4tools (`TTree` version 5,
/// `TBranch` version 8: `fEntries`, `fTotBytes`, `fZipBytes`).
pub(crate) fn whole(v: &Value) -> Option<i64> {
    const TWO_63: f64 = 9_223_372_036_854_775_808.0;
    v.as_i64().or_else(|| match *v {
        // Exactly: whole, and within `i64`'s range, [-2^63, 2^63).
        #[expect(
            clippy::cast_possible_truncation,
            reason = "checked whole and in range"
        )]
        Value::F64(x) if x.fract() == 0.0 && (-TWO_63..TWO_63).contains(&x) => Some(x as i64),
        _ => None,
    })
}

/// A string member.
pub(crate) fn text<'o>(o: &'o DynObject, member: &str) -> &'o str {
    o.get(member).and_then(Value::as_str).unwrap_or_default()
}

/// A member that is an array of integers.
pub(crate) fn ints(o: &DynObject, member: &str) -> Vec<i64> {
    let values = o.get(member).and_then(Value::as_array);
    values.map_or_else(Vec::new, |a| {
        (0..a.len())
            .filter_map(|i| a.get(i).and_then(|v| v.as_i64()))
            .collect()
    })
}

/// What a member that is a list, or an array of objects, holds.
pub(crate) fn items<'o>(o: &'o DynObject, member: &str) -> &'o [Value] {
    o.get(member)
        .and_then(Value::as_object)
        .and_then(|list| list.get("fObjects"))
        .and_then(Value::as_list)
        .unwrap_or_default()
}

/// The objects among them, where they are first: a tree's and a branch's
/// `fBranches` hold their branches so (a branch is referred to from inside
/// it only, by `fBranchCount`).
pub(crate) fn objects<'o>(
    o: &'o DynObject,
    member: &str,
) -> impl Iterator<Item = &'o DynObject> + use<'o> {
    items(o, member).iter().filter_map(Value::as_object)
}

/// The objects among them, those referred to included (a leaf counting
/// another's length, read first in that leaf's `fLeafCount`).
pub(crate) fn resolved<'o>(
    o: &'o DynObject,
    member: &str,
    index: &ObjectIndex<'o>,
) -> impl Iterator<Item = &'o DynObject> {
    items(o, member).iter().filter_map(|v| index.resolve(v))
}

/// A `TObjArray`.
pub(crate) fn obj_array(bits: u32, objects: Vec<Value>) -> DynObject {
    DynObject::new("TObjArray")
        .with("fUniqueID", 0u32)
        .with("fBits", bits)
        .with("fName", "")
        .with("fLowerBound", 0i32)
        .with("fObjects", Value::List(objects))
}

/// The I/O features of what is written here: none.
pub(crate) fn io_features() -> DynObject {
    DynObject::new("ROOT::TIOFeatures").with("fIOBits", 0u8)
}

/// A basket on disk, as a branch lists it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StoredBasket {
    pub(crate) nbytes: i32,
    /// Its first entry.
    pub(crate) entry: i64,
    pub(crate) seek: i64,
}

impl StoredBasket {
    /// The basket just written, from entry `entry` on.
    pub(crate) fn new(record: &BasketRecord, entry: i64) -> Result<Self> {
        Ok(Self {
            nbytes: i32::try_from(record.nbytes)
                .map_err(|_| Error::limit_exceeded("basket too large"))?,
            entry,
            seek: i64::try_from(record.seek)
                .map_err(|_| Error::limit_exceeded("file too large"))?,
        })
    }
}

/// The baskets on disk that a branch lists.
pub(crate) fn stored_baskets(branch: &DynObject) -> Result<Vec<StoredBasket>> {
    let n = usize::try_from(int(branch, "fWriteBasket")).unwrap_or(0);
    let malformed = |what: &str| {
        let name = text(branch, "fName");
        Error::malformed(format!("branch `{name}`: {what}"))
    };
    let table = |member: &str| {
        let mut table = ints(branch, member);
        if table.len() < n {
            return Err(malformed("basket tables too short"));
        }
        table.truncate(n);
        Ok(table)
    };
    let (sizes, entries, seeks) = (
        table("fBasketBytes")?,
        table("fBasketEntry")?,
        table("fBasketSeek")?,
    );
    sizes
        .into_iter()
        .zip(entries)
        .zip(seeks)
        .map(|((nbytes, entry), seek)| {
            Ok(StoredBasket {
                nbytes: i32::try_from(nbytes).map_err(|_| malformed("basket size"))?,
                entry,
                seek,
            })
        })
        .collect()
}

/// The tables of a branch's baskets (`fBasketBytes`, `fBasketEntry`,
/// `fBasketSeek`), with the slots ROOT gives them. Where the next basket
/// starts is `end`, for a branch that has entries.
pub(crate) fn basket_tables(
    baskets: &[StoredBasket],
    end: Option<i64>,
) -> (Vec<i32>, Vec<i64>, Vec<i64>) {
    let slots = (baskets.len() + 1).max(MIN_MAX_BASKETS);
    let mut bytes: Vec<i32> = baskets.iter().map(|b| b.nbytes).collect();
    let mut entries: Vec<i64> = baskets.iter().map(|b| b.entry).collect();
    let mut seeks: Vec<i64> = baskets.iter().map(|b| b.seek).collect();
    entries.extend(end);
    bytes.resize(slots, 0);
    entries.resize(slots, 0);
    seeks.resize(slots, 0);
    (bytes, entries, seeks)
}

/// Checks that a branch has as many entries as its tree, all of them in
/// baskets on disk and in this file, so that others can follow them. Returns
/// those.
pub(crate) fn check_whole(branch: &DynObject, entries: i64) -> Result<Vec<StoredBasket>> {
    let name = text(branch, "fName");
    if !text(branch, "fFileName").is_empty() {
        return Err(Error::unsupported(format!(
            "branch `{name}` has its baskets in another file"
        )));
    }
    if items(branch, "fBaskets").iter().any(|b| !b.is_null()) {
        return Err(Error::unsupported(format!(
            "branch `{name}` keeps a basket in the tree's object, which was saved before the \
             basket was written: read the tree and write it as a new one first"
        )));
    }
    let baskets = stored_baskets(branch)?;
    check_entries(branch, !baskets.is_empty(), entries)?;
    Ok(baskets)
}

/// Checks that a branch, which has baskets or none, has no more entries
/// than its tree: fewer are those of the tree's first entries, the rest of
/// them having none (a branch filled alone, `TBranch::Fill`).
pub(crate) fn check_not_more(branch: &DynObject, has_baskets: bool, entries: i64) -> Result<()> {
    let holds = objects(branch, "fBranches").next().is_some();
    let counted = branch.get("fEntries").and_then(whole);
    if (has_baskets || !holds) && counted.is_none_or(|n| n > entries || n < 0) {
        return Err(Error::unsupported(format!(
            "branch `{}` has {} entries of the tree's {entries}",
            text(branch, "fName"),
            int(branch, "fEntries")
        )));
    }
    Ok(())
}

/// Checks that a branch, which has baskets or none, has as many entries as
/// its tree.
pub(crate) fn check_entries(branch: &DynObject, has_baskets: bool, entries: i64) -> Result<()> {
    // A branch that only holds others may say what it will of entries.
    let holds = objects(branch, "fBranches").next().is_some();
    let counted = branch.get("fEntries").and_then(whole);
    if (has_baskets || !holds) && counted != Some(entries) {
        return Err(Error::unsupported(format!(
            "branch `{}` has {} entries of the tree's {entries}",
            text(branch, "fName"),
            int(branch, "fEntries")
        )));
    }
    Ok(())
}

/// The same, of a branch and those in it.
pub(crate) fn check_all_whole(branch: &DynObject, entries: i64) -> Result<()> {
    check_whole(branch, entries)?;
    objects(branch, "fBranches").try_for_each(|inner| check_all_whole(inner, entries))
}

/// The ranges of clusters a tree lists: the last entry of each, and how many
/// a cluster of it has.
///
/// `Malformed` for clusters past its entries.
pub(crate) fn stored_ranges(tree: &DynObject) -> Result<Vec<(i64, i64)>> {
    let n = usize::try_from(int(tree, "fNClusterRange")).unwrap_or(0);
    let ranges: Vec<(i64, i64)> = ints(tree, "fClusterRangeEnd")
        .into_iter()
        .zip(ints(tree, "fClusterSize"))
        .take(n)
        .collect();
    let in_tree = |&(end, size): &(i64, i64)| end < int(tree, "fEntries") && size >= 0;
    if !ranges.iter().all(in_tree) {
        return Err(Error::malformed(format!(
            "tree `{}` has clusters past its entries",
            text(tree, "fName")
        )));
    }
    Ok(ranges)
}

/// The same, with the clusters after them as one more range.
pub(crate) fn cluster_ranges(tree: &DynObject) -> Result<Vec<(i64, i64)>> {
    let entries = int(tree, "fEntries");
    let mut ranges = stored_ranges(tree)?;
    let start = ranges.last().map_or(0, |&(end, _)| end.saturating_add(1));
    if start < entries {
        let auto = int(tree, "fAutoFlush");
        let size = if auto > 0 {
            auto
        } else {
            entries.saturating_sub(start)
        };
        ranges.push((entries.saturating_sub(1), size));
    }
    Ok(ranges)
}

#[cfg(test)]
mod tests {
    use super::{check_not_more, check_whole, cluster_ranges, obj_array, stored_ranges, whole};
    use crate::streamer::{DynObject, Scalars, Value};

    /// Counts stored as doubles (ROOT 3, g4tools) are integers when whole.
    #[test]
    fn whole_doubles_are_counts() {
        assert_eq!(whole(&Value::I32(7)), Some(7));
        assert_eq!(whole(&Value::F64(4808.0)), Some(4808));
        assert_eq!(whole(&Value::F64(-2.0)), Some(-2));
        for v in [0.5, f64::NAN, f64::INFINITY, 1e19] {
            assert_eq!(whole(&Value::F64(v)), None, "{v}");
        }
    }

    /// A branch of `entries`, with one basket or none, and a branch in it
    /// or none.
    fn branch(entries: i64, basket: bool, holds: bool) -> DynObject {
        let inner = if holds {
            vec![Value::Object(Box::new(DynObject::new("TBranch")))]
        } else {
            Vec::new()
        };
        DynObject::new("TBranch")
            .with("fName", "b")
            .with("fEntries", entries)
            .with("fWriteBasket", i32::from(basket))
            .with("fBasketBytes", Value::Array(Scalars::I32(vec![100])))
            .with("fBasketEntry", Value::Array(Scalars::I64(vec![0])))
            .with("fBasketSeek", Value::Array(Scalars::I64(vec![1000])))
            .with("fBranches", obj_array(0, inner))
    }

    #[test]
    fn branches_with_entries_have_the_trees() {
        assert!(check_whole(&branch(10, true, false), 10).is_ok());
        assert!(check_whole(&branch(9, true, false), 10).is_err());
        assert!(check_whole(&branch(9, false, false), 10).is_err());
        // Baskets of its own, and branches in it.
        assert!(check_whole(&branch(9, true, true), 10).is_err());
        // Only branches in it: what it says of entries is not looked at.
        assert!(check_whole(&branch(0, false, true), 10).is_ok());
    }

    /// A tree of 10 entries, with clusters ending at `ends`, of `sizes`.
    fn tree(ends: &[i64], sizes: &[i64], auto_flush: i64) -> DynObject {
        DynObject::new("TTree")
            .with("fName", "t")
            .with("fEntries", 10_i64)
            .with("fAutoFlush", auto_flush)
            .with("fNClusterRange", i32::try_from(ends.len()).expect("few"))
            .with(
                "fClusterRangeEnd",
                Value::Array(Scalars::I64(ends.to_vec())),
            )
            .with("fClusterSize", Value::Array(Scalars::I64(sizes.to_vec())))
    }

    #[test]
    fn clusters_are_inside_the_tree() {
        assert_eq!(stored_ranges(&tree(&[9], &[5], 5)).ok(), Some(vec![(9, 5)]));
        assert!(stored_ranges(&tree(&[10], &[5], 5)).is_err());
        // The last range listed ends the tree: nothing is added.
        assert_eq!(
            cluster_ranges(&tree(&[9], &[5], 5)).ok(),
            Some(vec![(9, 5)])
        );
        // The rest is in clusters of fAutoFlush, or in one.
        let rest = cluster_ranges(&tree(&[3], &[2], 4)).ok();
        assert_eq!(rest, Some(vec![(3, 2), (9, 4)]));
        let rest = cluster_ranges(&tree(&[3], &[2], 0)).ok();
        assert_eq!(rest, Some(vec![(3, 2), (9, 6)]));
    }

    /// A branch may have fewer entries than its tree, not more; one that
    /// only holds others is not looked at.
    #[test]
    fn branches_have_no_more_entries_than_the_tree() {
        let check = |entries: i64, baskets: bool, holds: bool| {
            check_not_more(&branch(entries, baskets, holds), baskets, 10)
        };
        assert!(check(9, true, false).is_ok());
        assert!(check(11, true, false).is_err());
        // No basket and no branch in it: its entries still count.
        assert!(check(9, false, false).is_ok());
        assert!(check(11, false, false).is_err());
        assert!(check(-1, false, false).is_err());
        // Only branches in it: what it says of entries is not looked at.
        assert!(check(11, false, true).is_ok());
    }
}
