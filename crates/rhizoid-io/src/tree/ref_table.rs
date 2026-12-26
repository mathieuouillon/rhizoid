//! A tree's table of references (`TBranchRef`, made by `TTree::BranchRef`):
//! for each entry, which branch holds each object a reference of the entry
//! names. ROOT reads it when a `TRef` is followed (`TBranchRef::Notify`),
//! then the branch it names, at the same entry.
//!
//! An entry of the table (`TRefTable::FillBuffer`) is a run of 4-byte
//! integers: minus the number of process IDs, then for each, a count `n`
//! and `n` integers, the one at a unique ID being the number of the branch
//! holding the object, counted from 1 (0 for none). Before ROOT 5.08 there
//! was one process ID: the count came first, alone. The process IDs are
//! those of the table's `fProcessGUIDs`, in order; the branches those of
//! its `fParents`, every branch filled while the table was on (sub-branches
//! of split objects included).

use std::collections::{HashMap, HashSet};

use crate::ObjectIndex;
use crate::columnar::{Column, Interpretation, Scalar, Scalars};
use crate::compress::Compression;
use crate::core::error::{Context, Error, Result};
use crate::streamer::{Deep, DynObject, Value};
use crate::write::{BasketRecord, WritableFile};

use super::stored::{StoredBasket, basket_tables, int, text};
use super::write::{BASKET_SIZE, Entries, OFFSETS_CAPACITY};
use super::{Branch, Codec, Loc, Tree, basket_refs, stored};

/// What to do about a damaged table.
const DAMAGED: &str = "the file is damaged; the tree's other branches read: read the branch \
                       that holds the objects, and look them up with `References::from_values`";

/// The table, and the branches and processes it names.
pub(super) struct RefTable {
    /// The `TBranchRef`, read as the integers of each entry.
    branch: Branch,
    /// The branches the table names (`fParents` of its `TRefTable`), by
    /// their number there, counted from 0: the top-level branch that
    /// holds each, which reads its objects whole.
    parents: Vec<Parent>,
    /// The process IDs the table names (`fProcessGUIDs`), by their number
    /// there: their GUIDs.
    guids: Vec<String>,
}

/// A branch of the table's list.
enum Parent {
    /// A branch of the tree, in the top-level branch of this name.
    In(String),
    /// Something else: what it is, for messages.
    Not(String),
}

/// An entry of the table: the branches to read, and which process each
/// unique ID of each is of.
pub(crate) struct EntryTable {
    /// The top-level branches that hold the entry's objects references
    /// name, in the table's order, each once.
    pub(crate) branches: Vec<String>,
    /// For a unique ID and the top-level branch the table puts it in (by
    /// its place in `branches`): the numbers of the file's process IDs
    /// (`ProcessID<n>`) of the slots that do.
    owners: HashMap<(u32, usize), Vec<u16>>,
}

impl EntryTable {
    /// The file's process ID (`fPID`) of the object of unique ID `uid` in
    /// branch `branch` (its place in [`branches`](Self::branches)): the
    /// one process whose slot for `uid` names that branch. `None` if no
    /// slot does, or several do.
    pub(crate) fn process_of(&self, branch: usize, uid: u32) -> Option<u16> {
        match self.owners.get(&(uid, branch))?.as_slice() {
            [pid] => Some(*pid),
            _ => None,
        }
    }
}

impl RefTable {
    /// The table of `tree`: none if its `fBranchRef` is absent or null; an
    /// error, kept for when the table is read, if it is damaged (the
    /// tree's other branches read). `branches` are the tree's, named.
    pub(super) fn of(
        tree: &DynObject,
        index: &ObjectIndex<'_>,
        deep: Deep,
        branches: &[Branch],
    ) -> Option<Result<Self>> {
        let bref = tree.get("fBranchRef").filter(|v| !v.is_null())?;
        let Some(bref) = index.resolve(bref) else {
            return Some(Err(Error::malformed(format!(
                "the tree's table of references (`fBranchRef`) is {}, not an object of the \
                 tree's key: {DAMAGED}",
                bref.type_name()
            ))
            .with_context(Context::Column("TRefTable".to_owned()))));
        };
        let name = bref.str("fName").unwrap_or("TRefTable").to_owned();
        Some(
            Self::build(bref, index, deep, branches)
                .map_err(|e| e.with_context(Context::Column(name))),
        )
    }

    fn build(
        bref: &DynObject,
        index: &ObjectIndex<'_>,
        deep: Deep,
        branches: &[Branch],
    ) -> Result<Self> {
        let mut branch = Branch::from_dyn(bref, index, deep, &mut HashSet::new(), 0, "")?;
        branch.path.clone_from(&branch.name);
        branch.interpretation = Ok(Interpretation::Jagged {
            scalar: Scalar::I32,
            inner: 1,
        });
        branch.codec = Codec::Plain { header: 0 };
        let table = bref
            .get("fRefTable")
            .and_then(|t| index.resolve(t))
            .ok_or_else(|| {
                Error::malformed(format!(
                    "the table of references (`TBranchRef`) has no `TRefTable`: {DAMAGED}"
                ))
            })?;
        let parents = stored::items(table, "fParents")
            .iter()
            .map(|p| parent(p, index, branches))
            .collect();
        let guids = table
            .get("fProcessGUIDs")
            .and_then(Value::as_list)
            .unwrap_or_default()
            .iter()
            .map(|g| g.as_str().unwrap_or_default().to_owned())
            .collect();
        Ok(Self {
            branch,
            parents,
            guids,
        })
    }
}

/// The table of a tree that is extended, to be given a row for each new
/// entry: ROOT finds a row by its entry, and puts the next one after the
/// last.
#[derive(Debug)]
pub(super) struct NewRows {
    /// The table's baskets.
    baskets: Vec<(Loc, i64)>,
    /// The row of an entry whose references name no branch.
    row: Vec<u8>,
}

impl NewRows {
    /// For the table of `tree`. `None` if it has none, or one that takes no
    /// more rows: of fewer rows than the tree has entries (merged with a
    /// tree without a table), with baskets in another file, or damaged.
    pub(super) fn of(tree: &DynObject) -> Option<Self> {
        let table = tree.get("fBranchRef")?.as_object()?;
        let entries = int(tree, "fEntries");
        if int(table, "fEntries") != entries || !text(table, "fFileName").is_empty() {
            return None;
        }
        let refs = basket_refs(table, u64::try_from(entries).ok()?).ok()?;
        let end = refs.last().map_or(0, |b| b.entries.end);
        if i64::try_from(end) != Ok(entries) {
            return None;
        }
        let mut baskets = Vec::with_capacity(refs.len());
        for b in refs {
            if let Loc::Embedded(kept) = &b.loc {
                kept.offsets.as_ref()?.get(..kept.entries)?;
            }
            baskets.push((b.loc, i64::try_from(b.entries.start).ok()?));
        }
        // As ROOT writes it: minus the number of process IDs, and no unique
        // ID of each.
        let guids = table.get("fRefTable")?.as_object()?.get("fProcessGUIDs")?;
        let processes = guids.as_list()?.len();
        let mut row = i32::try_from(processes)
            .ok()?
            .wrapping_neg()
            .to_be_bytes()
            .to_vec();
        row.resize(4 * (processes + 1), 0);
        Some(Self { baskets, row })
    }

    /// Gives the table of `tree`, at `(directory, name)`, rows up to entry
    /// `end`. A basket the tree's object keeps, as ROOT leaves the last one
    /// there, becomes a basket of its own.
    pub(super) fn add(
        self,
        file: &mut WritableFile,
        (dir, name): (usize, &str),
        tree: &mut DynObject,
        end: i64,
        compression: Compression,
    ) -> Result<()> {
        let own = int(tree, "fEntries");
        let Some(Value::Object(table)) = tree.get_mut("fBranchRef") else {
            return Ok(());
        };
        let branch = text(table, "fName").to_owned();
        let place = (dir, branch.as_str(), name);
        let limit = usize::try_from(BASKET_SIZE).unwrap_or(usize::MAX);
        let mut listed: Vec<StoredBasket> = Vec::with_capacity(self.baskets.len() + 1);
        let (mut tot, mut zip) = (int(table, "fTotBytes"), int(table, "fZipBytes"));
        let mut written = |listed: &mut Vec<StoredBasket>, w: &BasketRecord, first| {
            tot = tot.saturating_add(i64::from(w.key_len) + i64::from(w.obj_len));
            zip = zip.saturating_add(i64::from(w.nbytes));
            listed.push(StoredBasket::new(w, first)?);
            Ok(())
        };
        for (loc, entry) in self.baskets {
            match loc {
                Loc::Disk { seek, bytes } => listed.push(StoredBasket {
                    nbytes: i32::try_from(bytes)
                        .map_err(|_| Error::limit_exceeded("basket too large"))?,
                    entry,
                    seek: i64::try_from(seek.get())
                        .map_err(|_| Error::limit_exceeded("file too large"))?,
                }),
                Loc::Embedded(kept) => {
                    let starts = kept.offsets.as_ref().and_then(|o| o.get(..kept.entries));
                    let rows = Entries {
                        data: &kept.data,
                        starts,
                        first: entry,
                        count: kept.entries,
                        size: OFFSETS_CAPACITY,
                    };
                    rows.write(file, place, (usize::MAX, compression), |w, first| {
                        written(&mut listed, w, first)
                    })?;
                }
            }
        }
        // A basket at a time: with its offset, a row takes 4 bytes more.
        let most = (limit / (self.row.len() + 4)).max(1);
        for first in (own..end).step_by(most) {
            let left = usize::try_from(end - first).unwrap_or(usize::MAX);
            let count = left.min(most);
            let starts: Vec<usize> = (0..count).map(|e| e * self.row.len()).collect();
            let rows = Entries {
                data: &self.row.repeat(count),
                starts: Some(&starts),
                first,
                count,
                size: OFFSETS_CAPACITY,
            };
            rows.write(file, place, (usize::MAX, compression), |w, first| {
                written(&mut listed, w, first)
            })?;
        }
        let number =
            |n: usize| i32::try_from(n).map_err(|_| Error::limit_exceeded("too many baskets"));
        let (bytes, entries, seeks) = basket_tables(&listed, Some(end));
        table
            .set("fCompress", compression.setting())
            .set("fWriteBasket", number(listed.len())?)
            .set("fMaxBaskets", number(bytes.len())?)
            .set("fEntries", end)
            .set("fEntryNumber", end)
            .set("fTotBytes", tot)
            .set("fZipBytes", zip)
            .set("fBaskets", stored::obj_array(0, Vec::new()))
            .set("fBasketBytes", Scalars::I32(bytes))
            .set("fBasketEntry", Scalars::I64(entries))
            .set("fBasketSeek", Scalars::I64(seeks));
        Ok(())
    }
}

/// An item of the table's list of branches: the top-level branch that
/// holds it, or what it is.
fn parent(item: &Value, index: &ObjectIndex<'_>, branches: &[Branch]) -> Parent {
    let Some(object) = index.resolve(item) else {
        return Parent::Not(format!("a {}", item.type_name()));
    };
    let name = object.str("fName").unwrap_or_default();
    let found = object
        .id()
        .and_then(|id| branches.iter().find(|top| holds(top, id)));
    match found {
        Some(top) => Parent::In(top.unique_name().to_owned()),
        None if name.is_empty() => Parent::Not(format!("a {}", object.class())),
        None => Parent::Not(format!("`{name}`")),
    }
}

/// Whether `b`, or a branch in it, is the branch of id `id` in the tree's
/// key. ROOT lists sub-branches of split objects (their `fBits`, where it
/// records a referenced object): they are read with their top-level
/// branch, as whole objects.
fn holds(b: &Branch, id: u32) -> bool {
    b.at.0 == Some(id) || b.branches.iter().any(|c| holds(c, id))
}

/// A slot of an entry of the table that names a branch.
#[derive(Debug, PartialEq, Eq)]
struct Slot {
    /// The process ID's number in the table.
    process: usize,
    uid: u32,
    /// The branch's number in the table's list, counted from 1.
    branch: usize,
}

/// The slots of an entry of the table that name a branch: from its
/// integers, or why they are not a table.
fn slots(ints: &[i32]) -> core::result::Result<Vec<Slot>, String> {
    let mut rest = ints.iter().copied();
    let Some(first) = rest.next() else {
        return Err("it holds no integer".to_owned());
    };
    // Since ROOT 5.08, minus the number of process IDs; before, one
    // process ID's count.
    let (pids, mut count) = match usize::try_from(first) {
        Ok(n) => (1, Some(n)),
        Err(_) => (
            usize::try_from(first.unsigned_abs()).unwrap_or(usize::MAX),
            None,
        ),
    };
    let mut out = Vec::new();
    for process in 0..pids {
        let n = if let Some(n) = count.take() {
            n
        } else {
            let Some(n) = rest.next() else {
                return Err(format!(
                    "it holds {pids} process IDs, and ends after {process}"
                ));
            };
            usize::try_from(n)
                .map_err(|_| format!("its process ID {process} holds {n} unique IDs"))?
        };
        for uid in 0..n {
            let Some(branch) = rest.next() else {
                return Err(format!(
                    "its process ID {process} holds {n} unique IDs, and it ends after {uid}"
                ));
            };
            // The branch's number, counted from 1; 0 for none.
            match usize::try_from(branch) {
                Ok(0) => {}
                Ok(branch) => out.push(Slot {
                    process,
                    uid: u32::try_from(uid).map_err(|_| "it holds too many unique IDs")?,
                    branch,
                }),
                Err(_) => {
                    return Err(format!(
                        "it puts unique ID {uid} in branch number {branch}, which no branch has"
                    ));
                }
            }
        }
    }
    match rest.count() {
        0 => Ok(out),
        1 => Err("1 integer follows its end".to_owned()),
        left => Err(format!("{left} integers follow its end")),
    }
}

/// The process IDs of `file`, by GUID: what the `fPID` of a reference
/// (or of an object a reference names) written in it is the number of
/// (`ProcessID<n>`).
pub(crate) fn process_ids(file: &crate::File) -> HashMap<String, u16> {
    file.keys()
        .filter(|k| k.class_name() == "TProcessID")
        .filter_map(|k| {
            let n = k.name().strip_prefix("ProcessID")?.parse().ok()?;
            Some((k.title().to_owned(), n))
        })
        .collect()
}

impl Tree {
    /// Whether the tree has a table of references (a `TBranchRef`, made by
    /// `TTree::BranchRef`), damaged or not. Without one,
    /// [`references`](Self::references) fails with `NotFound`; a damaged
    /// one is reported by `references`. Ask this rather than matching the
    /// error of `references`: the errors of the branches it reads may be
    /// `NotFound` too.
    pub fn has_reference_table(&self) -> bool {
        self.inner.refs.is_some()
    }

    /// Entry `entry` of the tree's table of references (`TBranchRef`):
    /// the top-level branches that hold the objects the entry's references
    /// name, and which process each object is of, by its number in the
    /// file of the references (`pids`, of [`process_ids`]).
    pub(crate) fn entry_table(
        &self,
        entry: u64,
        pids: &HashMap<String, u16>,
    ) -> Result<EntryTable> {
        let key = || Context::Key(self.inner.path.clone());
        let Some(table) = &self.inner.refs else {
            return Err(Error::not_found(
                "the tree has no table of references (a `TBranchRef`, made by \
                 `TTree::BranchRef`), so which branch holds the object a reference names \
                 is not recorded: read the branch that holds the objects, and look them \
                 up with `References::from_values`",
            )
            .with_context(key()));
        };
        // The caller's mistake first: it does not depend on the table.
        if entry >= self.len() {
            return Err(Error::invalid_input(format!(
                "entry {entry} is past the tree's {n} entries: ask for one below {n}",
                n = self.len()
            ))
            .with_context(key()));
        }
        let table = table
            .as_ref()
            .map_err(|e| e.replicate().with_context(key()))?;
        let context = |e: Error| {
            e.with_context(Context::Column(table.branch.name.clone()))
                .with_context(key())
        };
        let damaged = |why: String| {
            context(Error::malformed(format!(
                "entry {entry} of the table of references is damaged: {why}: {DAMAGED}"
            )))
        };
        let entries = entry..entry + 1;
        let read = self
            .read_runs(&table.branch, core::slice::from_ref(&entries))
            .map_err(context)?;
        let Column::Jagged {
            values: Scalars::I32(ints),
            ..
        } = read
        else {
            return Err(damaged(format!(
                "it reads as {}, not as 4-byte integers",
                read.kind_name()
            )));
        };
        let mut out = EntryTable {
            branches: Vec::new(),
            owners: HashMap::new(),
        };
        for slot in slots(&ints).map_err(damaged)? {
            let name = match table.parents.get(slot.branch - 1) {
                Some(Parent::In(name)) => name,
                Some(Parent::Not(what)) => {
                    return Err(damaged(format!(
                        "it puts unique ID {} in {what}, which is not one of the tree's branches",
                        slot.uid
                    )));
                }
                None => {
                    return Err(damaged(format!(
                        "it puts unique ID {} in branch number {} (counted from 1), and its \
                         list holds {} branches",
                        slot.uid,
                        slot.branch,
                        table.parents.len()
                    )));
                }
            };
            let at = if let Some(at) = out.branches.iter().position(|b| b == name) {
                at
            } else {
                out.branches.push(name.clone());
                out.branches.len() - 1
            };
            // A process the file has no `ProcessID` of: no reference can
            // name its objects.
            let pid = table.guids.get(slot.process).and_then(|g| pids.get(g));
            if let Some(&pid) = pid {
                let owners = out.owners.entry((slot.uid, at)).or_default();
                if !owners.contains(&pid) {
                    owners.push(pid);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::basket::tests::embedded;
    use super::super::stored::obj_array;
    use super::{DAMAGED, NewRows, Slot, slots};
    use crate::ReadOptions;
    use crate::streamer::{DynObject, Value};
    use crate::{ErrorKind, File, Tree};

    fn slot(process: usize, uid: u32, branch: usize) -> Slot {
        Slot {
            process,
            uid,
            branch,
        }
    }

    /// A table with baskets in another file, or whose basket does not say
    /// where its rows start, takes no more of them.
    #[test]
    fn tables_that_take_no_rows() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_described_tree.root"
        );
        let file = File::open(path, ReadOptions::new()).expect("open");
        let tree = file.get_dyn("events").expect("events");
        assert!(NewRows::of(&tree).is_some());
        let changed = |member: &str, value: Value| {
            let mut tree = tree.clone();
            let Some(Value::Object(table)) = tree.get_mut("fBranchRef") else {
                unreachable!("a table");
            };
            table.set(member, value);
            NewRows::of(&tree)
        };
        assert!(changed("fFileName", Value::from("other.root".to_owned())).is_none());
        assert!(changed("fEntries", Value::I64(2)).is_none());
        // Three rows of one size.
        let basket = Value::Opaque {
            class: "TBasket".to_owned(),
            bytes: embedded(4, &[0; 12], None),
        };
        let baskets = obj_array(0, vec![basket]);
        assert!(changed("fBaskets", Value::Object(Box::new(baskets))).is_none());
    }

    #[test]
    fn entries_name_branches() {
        assert_eq!(
            slots(&[-1, 3, 0, 2, 1]),
            Ok(vec![slot(0, 1, 2), slot(0, 2, 1)])
        );
        assert_eq!(
            slots(&[-2, 1, 3, 2, 0, 1]),
            Ok(vec![slot(0, 0, 3), slot(1, 1, 1)])
        );
        assert_eq!(slots(&[-1, 0]), Ok(vec![]));
        // Before ROOT 5.08: one process ID, its count first.
        assert_eq!(slots(&[2, 0, 4]), Ok(vec![slot(0, 1, 4)]));
        assert_eq!(slots(&[1, 1]), Ok(vec![slot(0, 0, 1)]));
        assert_eq!(slots(&[0]), Ok(vec![]));
        assert_eq!(
            slots(&[2, 0]),
            Err("its process ID 0 holds 2 unique IDs, and it ends after 1".to_owned())
        );
        assert_eq!(
            slots(&[1, 0, 9]),
            Err("1 integer follows its end".to_owned())
        );
        assert_eq!(slots(&[]), Err("it holds no integer".to_owned()));
        assert_eq!(
            slots(&[-2, 1, 1]),
            Err("it holds 2 process IDs, and ends after 1".to_owned())
        );
        assert_eq!(
            slots(&[-1, 3, 1]),
            Err("its process ID 0 holds 3 unique IDs, and it ends after 1".to_owned())
        );
        assert_eq!(
            slots(&[-1, -3]),
            Err("its process ID 0 holds -3 unique IDs".to_owned())
        );
        assert_eq!(
            slots(&[-1, 1, -4]),
            Err("it puts unique ID 0 in branch number -4, which no branch has".to_owned())
        );
        assert_eq!(
            slots(&[-1, 1, 1, 7]),
            Err("1 integer follows its end".to_owned())
        );
        assert_eq!(
            slots(&[-1, 0, 1, 2]),
            Err("2 integers follow its end".to_owned())
        );
    }

    fn fixture() -> (File, DynObject) {
        let path = format!(
            "{}/tests/data/root_tree_references.root",
            env!("CARGO_MANIFEST_DIR")
        );
        let file = File::open(path, ReadOptions::new()).expect("open");
        let tree = file.get_dyn("t").expect("t");
        (file, tree)
    }

    /// The fixture's tree `t`, its `TBranchRef` changed by `change`.
    fn changed(change: impl FnOnce(&mut DynObject)) -> Tree {
        let (file, mut tree) = fixture();
        let mut bref = tree
            .get("fBranchRef")
            .and_then(Value::as_object)
            .expect("a TBranchRef")
            .clone();
        change(&mut bref);
        tree.set("fBranchRef", bref);
        Tree::from_dyn(file, "t".to_owned(), &tree).expect("the tree")
    }

    /// The names of the objects of branch `named`: what the tree reads
    /// beside a damaged table.
    fn named(tree: &Tree) -> Vec<String> {
        let values = tree
            .column::<Value>("named")
            .expect("named")
            .read(..)
            .expect("named");
        values
            .iter()
            .map(|v| {
                v.as_object()
                    .and_then(|o| o.str("fName").ok())
                    .unwrap_or("?")
                    .to_owned()
            })
            .collect()
    }

    const NAMED: [&str; 3] = ["named 0", "named 1", "named 2"];

    /// A damaged table is reported when it is read; the tree's other
    /// branches read.
    #[test]
    fn a_damaged_table_leaves_the_branches_read() {
        let (file, mut tree) = fixture();
        tree.set("fBranchRef", 7_i32);
        let unresolved = Tree::from_dyn(file, "t".to_owned(), &tree).expect("the tree");
        let e = unresolved.references(0).expect_err("damaged");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            format!(
                "the tree's table of references (`fBranchRef`) is {}, not an object of the \
                 tree's key: {DAMAGED} (in column `TRefTable`, in key `t`)",
                Value::from(7_i32).type_name()
            )
        );
        assert_eq!(named(&unresolved), NAMED);
        let no_table = changed(|b| {
            b.set("fRefTable", Value::Null);
        });
        let e = no_table.references(1).expect_err("damaged");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            format!(
                "the table of references (`TBranchRef`) has no `TRefTable`: {DAMAGED} (in \
                 column `TRefTable`, in key `t`)"
            )
        );
        assert_eq!(named(&no_table), NAMED);
        // The caller's mistake first.
        let e = no_table.references(3).expect_err("past");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
    }

    /// The fixture's tree, the first item of its table's list of branches
    /// replaced by `item`.
    fn first_parent(item: Value) -> Tree {
        changed(|b| {
            let mut table = b
                .get("fRefTable")
                .and_then(Value::as_object)
                .expect("a TRefTable")
                .clone();
            let mut list = table
                .get("fParents")
                .and_then(Value::as_object)
                .expect("fParents")
                .clone();
            let mut items = list
                .get("fObjects")
                .and_then(Value::as_list)
                .expect("items")
                .to_vec();
            items[0] = item;
            list.set("fObjects", Value::List(items));
            table.set("fParents", list);
            b.set("fRefTable", table);
        })
    }

    /// A table that puts an object in a branch the tree does not have: by
    /// the branch's name, or what it is.
    #[test]
    fn a_parent_not_in_the_tree_is_named() {
        let says = |what: &str| {
            format!(
                "entry 0 of the table of references is damaged: it puts unique ID 1 in \
                 {what}, which is not one of the tree's branches: {DAMAGED} (in column \
                 `TRefTable`, in key `t`)"
            )
        };
        for (item, what) in [
            (
                DynObject::new("TBranch").with("fName", "ghost").into(),
                "`ghost`",
            ),
            (DynObject::new("TObject").into(), "a TObject"),
            (Value::I32(4), "a i32"),
        ] {
            let tree = first_parent(item);
            let e = tree.references(0).expect_err("not a branch");
            assert_eq!(e.to_string(), says(what));
            assert_eq!(named(&tree), NAMED);
        }
    }

    /// A branch the table names that cannot be read: its error, saying
    /// why it was read.
    #[test]
    fn a_branch_that_cannot_be_read_says_why_it_was() {
        let tree = crate::tree::tests::reshaped("root_tree_references", "t", |branches| {
            crate::tree::tests::top(branches, "named").interpretation =
                Err(crate::tree::Unread::Why("made unreadable".to_owned()));
        });
        let e = tree.references(0).expect_err("unreadable");
        assert_eq!(
            e.to_string(),
            "made unreadable; while reading branch `named`, which the table of references \
             names for entry 0: read the other branches, and look their objects up with \
             `References::from_values` (in column `named`, in key `t`)"
        );
    }
}
