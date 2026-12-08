//! What a `TRef` or a `TRefArray` refers to: an object of the file whose
//! `TObject` has the same unique ID and process ID. ROOT marks an object a
//! reference names (`kIsReferenced`) and writes, after its `fBits`, the
//! index of its process ID among the file's (`fPID` of its `TObject`
//! base). [`File::references`] collects those of the objects in the file's
//! keys; [`Tree::references`] those of a tree's entry, in the branches its
//! table of references (`TBranchRef`) names; [`References::from_values`]
//! those of values read. A tree's split branches keep its objects' unique
//! IDs, not their process IDs: there, an object a reference names is found
//! by its unique ID alone, among those marked referenced.

use std::collections::HashMap;

use crate::core::error::{ErrorKind, Result};
use crate::file::File;
use crate::streamer::value::{DynObject, Value};
use crate::tree::Tree;

/// The bits of a unique ID that name the object: ROOT keeps the process
/// in the top byte.
const ID: u32 = 0x00FF_FFFF;
/// `kIsReferenced`: an object a reference names.
const IS_REFERENCED: i64 = 0x10;

/// The objects of a file that references name, by process ID and unique
/// ID. From [`File::references`].
#[derive(Clone, Debug, Default)]
pub struct References {
    by_id: HashMap<(u16, u32), DynObject>,
    /// Objects marked referenced without a process ID (a tree's), by
    /// unique ID.
    by_uid: HashMap<u32, DynObject>,
}

impl References {
    /// The objects in `values` that references name: of an entry of a tree
    /// without a table of references, the values of the branch that holds
    /// them, read whole.
    pub fn from_values<'a>(values: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut out = Self::default();
        for value in values {
            out.add_value(value);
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
    fn add(&mut self, object: &DynObject) {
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
            match pid.and_then(|p| u16::try_from(p).ok()) {
                Some(pid) => {
                    self.by_id
                        .entry((pid, uid & ID))
                        .or_insert_with(|| object.clone());
                }
                None if bits & IS_REFERENCED != 0 && uid & ID != 0 => {
                    self.by_uid
                        .entry(uid & ID)
                        .or_insert_with(|| object.clone());
                }
                None => {}
            }
        }
        for base in object.bases() {
            if base.class() != "TObject" {
                self.add_in(base);
            }
        }
        for (_, value) in object.members() {
            self.add_value(value);
        }
    }

    /// Adds what a base holds, as its object's.
    fn add_in(&mut self, base: &DynObject) {
        for b in base.bases() {
            if b.class() != "TObject" {
                self.add_in(b);
            }
        }
        for (_, value) in base.members() {
            self.add_value(value);
        }
    }

    fn add_value(&mut self, value: &Value) {
        match value {
            Value::Object(o) => self.add(o),
            Value::List(items) => {
                for item in items {
                    self.add_value(item);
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
    /// takes as long as reading them all.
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
                    Ok(value) => out.add_value(&value),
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
    /// ROOT finds them: the tree's table of references (`TBranchRef`, made
    /// by `TTree::BranchRef`) names, for each entry, the branches that hold
    /// the objects its references name, and those branches are read at
    /// that entry, whole. As in ROOT, a reference to an object of another
    /// entry is not followed: [`References::get`] finds no object for it.
    /// Each call reads the table's entry and those branches' entries.
    ///
    /// # Errors
    ///
    /// `NotFound` if the tree has no table of references; `InvalidInput`
    /// if `entry` is past the tree's entries; `Malformed` if the table is
    /// damaged, or names a branch the tree does not have; and the errors of
    /// reading the branches it names.
    pub fn references(&self, entry: u64) -> Result<References> {
        let mut out = References::default();
        for branch in self.referenced_branches(entry)? {
            let values = self.column::<Value>(&branch)?.read(entry..=entry)?;
            for value in &values {
                out.add_value(value);
            }
        }
        Ok(out)
    }
}
