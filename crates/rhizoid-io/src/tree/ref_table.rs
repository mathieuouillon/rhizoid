//! A tree's table of references (`TBranchRef`, made by `TTree::BranchRef`):
//! for each entry, which branch holds each object a reference of the entry
//! names. ROOT reads it when a `TRef` is followed (`TBranchRef::Notify`),
//! then the branch it names, at the same entry.
//!
//! An entry of the table (`TRefTable::FillBuffer`) is a run of 4-byte
//! integers: minus the number of process IDs, then for each, a count `n`
//! and `n` integers, the one at a unique ID being the index of the branch
//! holding the object, plus one (0 for none). Before ROOT 5.08 there was
//! one process ID: the count came first, alone.

use std::collections::{BTreeSet, HashSet};

use crate::ObjectIndex;
use crate::columnar::{Column, Interpretation, Scalar, Scalars};
use crate::core::error::{Context, Error, Result};
use crate::streamer::DynObject;

use super::{Branch, Codec, Tree, stored};

/// The table, and the branches it names.
pub(super) struct RefTable {
    /// The `TBranchRef`, read as the integers of each entry.
    branch: Branch,
    /// The branches the table names (`fParents` of its `TRefTable`), by
    /// their index there: the name that reads each, or `None` for one that
    /// is not among the tree's branches.
    parents: Vec<Option<String>>,
}

impl RefTable {
    /// The table of `tree`, if it has one; `branches` are its branches,
    /// named. A damaged one is an error, kept for when it is read: the
    /// tree's other branches read.
    pub(super) fn of(
        tree: &DynObject,
        index: &ObjectIndex<'_>,
        branches: &[Branch],
    ) -> Option<Result<Self>> {
        let bref = index.resolve(tree.get("fBranchRef")?)?;
        Some(Self::build(bref, index, branches))
    }

    fn build(bref: &DynObject, index: &ObjectIndex<'_>, branches: &[Branch]) -> Result<Self> {
        let mut branch = Branch::from_dyn(bref, index, &mut HashSet::new(), 0, "")?;
        branch.path.clone_from(&branch.name);
        branch.interpretation = Ok(Interpretation::Jagged {
            scalar: Scalar::I32,
            inner: 1,
        });
        branch.codec = Codec::Plain { header: 0 };
        let table = bref
            .get("fRefTable")
            .and_then(|t| index.resolve(t))
            .ok_or_else(|| Error::malformed("the `TBranchRef` has no `TRefTable`"))?;
        let parents = stored::items(table, "fParents");
        let parents = parents
            .iter()
            .map(|p| {
                let id = index.resolve(p)?.id()?;
                find(branches, id).map(|b| b.unique_name().to_owned())
            })
            .collect();
        Ok(Self { branch, parents })
    }
}

/// The branch of id `id` in the tree's key, among `branches` and theirs.
fn find(branches: &[Branch], id: u32) -> Option<&Branch> {
    branches.iter().find_map(|b| {
        if b.at.0 == Some(id) {
            Some(b)
        } else {
            find(&b.branches, id)
        }
    })
}

/// The indices, in the table's list of branches, that an entry of the
/// table names: from its integers, or why they are not a table.
fn named(ints: &[i32]) -> core::result::Result<BTreeSet<usize>, String> {
    let mut rest = ints.iter().copied();
    let Some(first) = rest.next() else {
        return Err("it is empty".to_owned());
    };
    // Since ROOT 5.08, minus the number of process IDs; before, one
    // process ID's count.
    let (pids, mut count) = if first < 0 {
        (first.unsigned_abs(), None)
    } else {
        (1, Some(first))
    };
    let mut out = BTreeSet::new();
    for pid in 0..pids {
        let Some(n) = count.take().or_else(|| rest.next()) else {
            return Err(format!("it lists {pids} process IDs, and ends after {pid}"));
        };
        let n = usize::try_from(n).map_err(|_| format!("it counts {n} unique IDs"))?;
        for at in 0..n {
            let Some(parent) = rest.next() else {
                return Err(format!("it counts {n} unique IDs, and ends after {at}"));
            };
            // The branch's index, plus one; 0 for none.
            match usize::try_from(parent) {
                Ok(0) => {}
                Ok(p) => {
                    out.insert(p - 1);
                }
                Err(_) => return Err(format!("it names branch {parent}")),
            }
        }
    }
    match rest.count() {
        0 => {}
        1 => return Err("an integer follows its end".to_owned()),
        left => return Err(format!("{left} integers follow its end")),
    }
    Ok(out)
}

impl Tree {
    /// The branches that hold the objects references of entry `entry` name,
    /// as the tree's table of references (`TBranchRef`) lists them for that
    /// entry: their names, in the table's order.
    pub(crate) fn referenced_branches(&self, entry: u64) -> Result<Vec<String>> {
        let context = |e: Error| {
            e.with_context(Context::Column(format!("TRefTable, entry {entry}")))
                .with_context(Context::Key(self.inner.path.clone()))
        };
        let table = match &self.inner.refs {
            None => {
                return Err(Error::not_found(
                    "the tree has no table of references (a `TBranchRef`, made by \
                     `TTree::BranchRef`), so which branch holds the object a reference names \
                     is not recorded: read the branch that holds the objects, and look them \
                     up with `References::from_values`",
                )
                .with_context(Context::Key(self.inner.path.clone())));
            }
            Some(Err(e)) => return Err(context(e.replicate())),
            Some(Ok(table)) => table,
        };
        if entry >= self.len() {
            return Err(Error::invalid_input(format!(
                "entry {entry} is past the tree's {} entries",
                self.len()
            ))
            .with_context(Context::Key(self.inner.path.clone())));
        }
        let entries = entry..entry + 1;
        let read = self
            .read_runs(&table.branch, core::slice::from_ref(&entries))
            .map_err(context)?;
        let Column::Jagged {
            values: Scalars::I32(ints),
            ..
        } = read
        else {
            return Err(context(Error::malformed(
                "the table of references does not read as integers",
            )));
        };
        let damaged = |why: String| {
            context(Error::malformed(format!(
                "the table of references is damaged: {why}"
            )))
        };
        let named = named(&ints).map_err(damaged)?;
        named
            .into_iter()
            .map(|at| match table.parents.get(at) {
                Some(Some(name)) => Ok(name.clone()),
                Some(None) => Err(damaged(format!(
                    "its branch {at} is not one of the tree's branches"
                ))),
                None => Err(damaged(format!(
                    "it names branch {at} of the {} it lists",
                    table.parents.len()
                ))),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::named;

    #[test]
    fn entries_name_branches() {
        let set = |v: &[usize]| v.iter().copied().collect();
        assert_eq!(named(&[-1, 3, 0, 2, 1]), Ok(set(&[0, 1])));
        assert_eq!(named(&[-2, 1, 3, 2, 0, 1]), Ok(set(&[0, 2])));
        assert_eq!(named(&[2, 0, 4]), Ok(set(&[3])));
        assert_eq!(named(&[0]), Ok(set(&[])));
        assert_eq!(named(&[]), Err("it is empty".to_owned()));
        assert_eq!(
            named(&[-2, 1, 1]),
            Err("it lists 2 process IDs, and ends after 1".to_owned())
        );
        assert_eq!(
            named(&[-1, 3, 1]),
            Err("it counts 3 unique IDs, and ends after 1".to_owned())
        );
        assert_eq!(named(&[-1, -3]), Err("it counts -3 unique IDs".to_owned()));
        assert_eq!(named(&[-1, 1, -4]), Err("it names branch -4".to_owned()));
        assert_eq!(
            named(&[-1, 1, 1, 7]),
            Err("an integer follows its end".to_owned())
        );
    }
}
