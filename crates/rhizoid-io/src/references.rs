//! What a `TRef` or a `TRefArray` refers to: an object of the file whose
//! `TObject` has the same unique ID and process ID. ROOT marks an object a
//! reference names (`kIsReferenced`) and writes, after its `fBits`, the
//! index of its process ID among the file's (`fPID` of its `TObject`
//! base). [`File::references`] collects those of the objects in the file's
//! keys; [`Tree::references`] those of a tree's entry, in the branches its
//! table of references (`TBranchRef`) names; [`References::from_values`]
//! those of values read. A tree's split branches keep its objects' unique
//! IDs, not their process IDs: [`Tree::references`] takes the process from
//! the table; among values, such an object is found by its unique ID alone.

use std::collections::HashMap;

use crate::core::error::{Context, ErrorKind, Result};
use crate::file::File;
use crate::streamer::value::{DynObject, Value};
use crate::tree::{EntryTable, Tree};

/// The bits of a unique ID that name the object: ROOT keeps the process
/// in the top byte.
const ID: u32 = 0x00FF_FFFF;
/// `kIsReferenced`: an object a reference names.
const IS_REFERENCED: i64 = 0x10;

/// The objects that references name, by process ID and unique ID: of a
/// file's keys ([`File::references`]), of a tree's entry
/// ([`Tree::references`]), or of values ([`References::from_values`]).
#[derive(Clone, Debug, Default)]
pub struct References {
    by_id: HashMap<(u16, u32), DynObject>,
    /// Objects marked referenced without a process ID (of split branches,
    /// given to `from_values`), by unique ID.
    by_uid: HashMap<u32, DynObject>,
}

/// Where an object marked referenced without a process ID goes.
#[derive(Clone, Copy)]
enum Unattributed<'a> {
    /// Among those found by unique ID alone.
    ByUid,
    /// To the process `of` says, if it says one; nowhere if not. An
    /// object's own process ID is the number of a process in the file it
    /// was read from: `pid` gives its number in the file of the
    /// references, if that file has it (nowhere if not).
    Process {
        of: &'a dyn Fn(u32) -> Option<u16>,
        pid: &'a dyn Fn(u16) -> Option<u16>,
    },
}

impl References {
    /// The objects in `values` that references name. For a tree without a
    /// table of references, pass the values of an entry of the branches
    /// that hold the objects, read as whole objects
    /// (`Tree::column::<Value>`); for a tree with one, use
    /// [`Tree::references`]. An object without a process ID (of a split
    /// branch) is found by its unique ID alone.
    pub fn from_values<'a>(values: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut out = Self::default();
        for value in values {
            out.add_value(value, Unattributed::ByUid);
        }
        out
    }

    /// The object a `TRef` refers to, if it is among them.
    pub fn get(&self, reference: &DynObject) -> Option<&DynObject> {
        let pid = u16::try_from(reference.get("fPID")?.as_i64()?).ok()?;
        let base = reference.base("TObject")?;
        let uid = u32::try_from(base.get("fUniqueID")?.as_i64()?).ok()?;
        self.find(pid, uid)
    }

    /// The objects a `TRefArray` refers to, in order: `None` for an empty
    /// slot, or one not among them.
    pub fn get_all(&self, array: &DynObject) -> Vec<Option<&DynObject>> {
        let Some(pid) = array
            .get("fPID")
            .and_then(Value::as_i64)
            .and_then(|p| u16::try_from(p).ok())
        else {
            return Vec::new();
        };
        let Some(uids) = array.get("fUIDs").and_then(Value::as_array) else {
            return Vec::new();
        };
        (0..uids.len())
            .map(|i| {
                let uid = u32::try_from(uids.get(i)?.as_i64()?).ok()?;
                self.find(pid, uid)
            })
            .collect()
    }

    /// The object of process ID `pid` and unique ID `uid`; or, among
    /// objects without a process ID (a tree's), of unique ID `uid`.
    pub fn find(&self, pid: u16, uid: u32) -> Option<&DynObject> {
        if uid & ID == 0 {
            return None;
        }
        self.by_id
            .get(&(pid, uid & ID))
            .or_else(|| self.by_uid.get(&(uid & ID)))
    }

    /// How many objects references can name.
    pub fn len(&self) -> usize {
        self.by_id.len() + self.by_uid.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty() && self.by_uid.is_empty()
    }

    /// Adds `object`, and the objects in it, that references name.
    fn add(&mut self, object: &DynObject, unattributed: Unattributed<'_>) {
        if let Some(base) = object
            .base("TObject")
            .or_else(|| (object.class() == "TObject").then_some(object))
            && let Some(uid) = base
                .get("fUniqueID")
                .and_then(Value::as_i64)
                .and_then(|u| u32::try_from(u).ok())
        {
            let pid = base.get("fPID").and_then(Value::as_i64);
            let bits = base.get("fBits").and_then(Value::as_i64).unwrap_or(0);
            let referenced = bits & IS_REFERENCED != 0 && uid & ID != 0;
            let pid = match (pid.and_then(|p| u16::try_from(p).ok()), unattributed) {
                (Some(own), Unattributed::Process { pid, .. }) => pid(own),
                (Some(own), Unattributed::ByUid) => Some(own),
                (None, Unattributed::Process { of, .. }) if referenced => of(uid & ID),
                (None, _) => None,
            };
            match pid {
                Some(pid) => {
                    self.by_id
                        .entry((pid, uid & ID))
                        .or_insert_with(|| object.clone());
                }
                None if referenced && matches!(unattributed, Unattributed::ByUid) => {
                    self.by_uid
                        .entry(uid & ID)
                        .or_insert_with(|| object.clone());
                }
                None => {}
            }
        }
        for base in object.bases() {
            if base.class() != "TObject" {
                self.add_in(base, unattributed);
            }
        }
        for (_, value) in object.members() {
            self.add_value(value, unattributed);
        }
    }

    /// Adds what a base holds, as its object's.
    fn add_in(&mut self, base: &DynObject, unattributed: Unattributed<'_>) {
        for b in base.bases() {
            if b.class() != "TObject" {
                self.add_in(b, unattributed);
            }
        }
        for (_, value) in base.members() {
            self.add_value(value, unattributed);
        }
    }

    fn add_value(&mut self, value: &Value, unattributed: Unattributed<'_>) {
        match value {
            Value::Object(o) => self.add(o, unattributed),
            Value::List(items) => {
                for item in items {
                    self.add_value(item, unattributed);
                }
            }
            _ => {}
        }
    }
}

impl File {
    /// The objects of the file's keys that a `TRef` or a `TRefArray` can
    /// refer to, those in containers and STL collections included, in
    /// every directory: of each name, its last cycle. Trees, `RNTuple`s
    /// and objects this version cannot read (of a class it does not know,
    /// or that a decoder of a hand-written streamer fails on) are passed
    /// over; so are objects whose unique ID another object of the same
    /// process ID has already. Every object is read: in a large file, this
    /// takes as long as reading them all. For the objects of a tree's
    /// entry, see [`Tree::references`].
    ///
    /// # Errors
    ///
    /// Read, decompression and format errors.
    pub fn references(&self) -> Result<References> {
        let mut out = References::default();
        for dir in self.root().walk() {
            let dir = dir?;
            // The last cycle of each name.
            let mut keys: HashMap<String, (String, u16)> = HashMap::new();
            for k in dir.keys().filter(|k| !k.is_directory()) {
                let last = keys
                    .entry(k.name().to_owned())
                    .or_insert_with(|| (k.class_name().to_owned(), k.cycle()));
                if k.cycle() > last.1 {
                    *last = (k.class_name().to_owned(), k.cycle());
                }
            }
            for (name, (class, cycle)) in keys {
                if matches!(
                    class.as_str(),
                    "TTree" | "TNtuple" | "TNtupleD" | "ROOT::RNTuple" | "TProcessID" | "RBlob"
                ) {
                    continue;
                }
                // An STL collection may hold objects too; an object of a
                // class this version cannot read is kept as its bytes, and
                // passed over. By name, not by path: a name may be empty.
                match dir.stored(&name, cycle) {
                    Ok(value) => out.add_value(&value, Unattributed::ByUid),
                    Err(e) if e.kind() == ErrorKind::Unsupported => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(out)
    }
}

impl Tree {
    /// The objects that the references of entry `entry` can refer to, as
    /// ROOT's `TBranchRef` finds them: the tree's table of references (made
    /// by `TTree::BranchRef`) says, for each entry, which branches hold the
    /// objects its references name. Each branch it names for `entry` is
    /// read at that entry only, as whole objects (a split branch with all
    /// its sub-branches, as `Tree::column::<Value>` reads it). Look them up
    /// with [`References::get`] and [`References::get_all`], with the
    /// references read from this tree.
    ///
    /// The tables of the tree's [`friends`](Self::friends) are searched
    /// too, as ROOT searches them for an object its table does not place:
    /// each friend's table at the same entry, in the order of the friends,
    /// then the branches it names, in the friend tree. An object the
    /// tree's own table places comes first, then those of the friends in
    /// their order. The friends' own friends are not searched, nor a
    /// friend without a table, or with fewer entries. A friend in another
    /// file is opened where the tree names it, as the files of a branch's
    /// baskets are, with the same options: next to the tree's file, or
    /// where [`OtherFiles`](crate::OtherFiles) allows; once for each
    /// [`Tree`] (and its clones). Its objects are found by the process
    /// IDs of this tree's file, which a reference read from this tree
    /// names: an object of a process this file has none of cannot be named.
    ///
    /// A reference is followed within its entry only. ROOT reads only the
    /// table of the reference's entry too, but then gives whatever object
    /// it has in memory with that ID, which may be one read from another
    /// entry earlier, or one since overwritten by a later entry's; here,
    /// [`References::get`] gives `None`. If the writer reset the object
    /// count each entry (`TProcessID::SetObjectCount`, as ROOT advises for
    /// large trees), unique IDs repeat from entry to entry, and a reference
    /// to an object of another entry finds this entry's object with the
    /// same ID. ROOT searches the table it read last, which a friend's
    /// branch read since makes the friend's: here, it is always this
    /// tree's.
    ///
    /// Each call fetches and decompresses the baskets that hold `entry`, of
    /// the tables and of each branch they name, and decodes that entry's
    /// objects. Nothing is kept between calls but the friends opened: a
    /// loop over all entries decompresses each basket once per entry it
    /// holds.
    ///
    /// # Errors
    ///
    /// `NotFound` if the tree has no table of references; `InvalidInput`
    /// if `entry` is past the tree's entries; `Malformed` if a table is
    /// damaged, or names a branch its tree does not have; the errors of
    /// opening a friend (its file not there, or not allowed; its tree not
    /// in it), which name the friend; and the errors of reading the
    /// branches the tables name, which say so.
    pub fn references(&self, entry: u64) -> Result<References> {
        let pids = crate::tree::process_ids(self.file());
        let table = self.entry_table(entry, &pids)?;
        let mut out = References::default();
        self.add_entry(&table, entry, Some, &mut out)?;
        for (at, friend) in self.friends().iter().enumerate() {
            let tree = self.friend_tree(at).map_err(|e| {
                let file = friend
                    .file()
                    .map_or_else(|| "the tree's own file".to_owned(), |f| format!("`{f}`"));
                e.hinting(format!(
                    "while opening the tree's friend `{}` (tree `{}` in {file}), whose table \
                     of references is searched as ROOT searches it: put the friend where the \
                     tree names it, or read the branches that hold the objects, and look \
                     them up with `References::from_values`",
                    friend.name(),
                    friend.tree()
                ))
                .with_context(Context::Key(self.path().to_owned()))
            })?;
            if !tree.has_ref_table() || entry >= tree.len() {
                continue;
            }
            let table = tree.entry_table(entry, &pids)?;
            // An object's own process ID is a number in the friend's file.
            let theirs: HashMap<u16, String> = crate::tree::process_ids(tree.file())
                .into_iter()
                .map(|(guid, n)| (n, guid))
                .collect();
            let ours = |p: u16| theirs.get(&p).and_then(|g| pids.get(g)).copied();
            tree.add_entry(&table, entry, ours, &mut out)?;
        }
        Ok(out)
    }

    /// Adds the objects of the branches `table` names at `entry`: their
    /// processes from the table, or from their own process ID, its number
    /// in the file of the references given by `pid`.
    fn add_entry(
        &self,
        table: &EntryTable,
        entry: u64,
        pid: impl Fn(u16) -> Option<u16>,
        out: &mut References,
    ) -> Result<()> {
        for (at, branch) in table.branches.iter().enumerate() {
            let values = self
                .column::<Value>(branch)
                .and_then(|c| c.read(entry..=entry))
                .map_err(|e| {
                    e.hinting(format!(
                        "while reading branch `{branch}`, which the table of references names \
                         for entry {entry}: read the other branches, and look their objects up \
                         with `References::from_values`"
                    ))
                    .with_context(Context::Column(branch.clone()))
                    .with_context(Context::Key(self.path().to_owned()))
                })?;
            let process = |uid| table.process_of(at, uid);
            for value in &values {
                out.add_value(
                    value,
                    Unattributed::Process {
                        of: &process,
                        pid: &pid,
                    },
                );
            }
        }
        Ok(())
    }
}
