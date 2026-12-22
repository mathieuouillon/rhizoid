//! Reading split branches whole: a split object branch is a column of
//! records, and a split collection one of lists of records, put together
//! from the columns of their sub-branches. Typed rows of user classes read
//! through this.

use core::ops::Range;
use std::collections::{HashMap, VecDeque};

use super::{Branch, ElementInfo, Tree};
use crate::columnar::{Column, Interpretation, budget_of};
use crate::core::error::{Diagnostic, DiagnosticKind, Error, Result};
use crate::streamer::{
    DynObject, ElementKind, Fallback, Said, Scalars, StreamerElement, StreamerInfo, StreamerSet,
    Value, read_with,
};

/// `kIsOnHeap | kNotDeleted`: split branches do not store them in `fBits`;
/// ROOT sets them again when it reads, and so do we.
const HEAP_BITS: i64 = 0x0300_0000;

/// A member's column as read, `fBits` (`kBits`, type 15) with the heap bits.
fn restored(type_code: i32, column: Column) -> Column {
    match column {
        Column::Values(a) if type_code == 15 => Column::Values(Scalars::U32(
            (0..a.len())
                .map(|i| {
                    let bits = a.get(i).and_then(|v| v.as_i64()).unwrap_or(0);
                    u32::try_from(bits | HEAP_BITS).unwrap_or(0)
                })
                .collect(),
        )),
        column => column,
    }
}

/// Whether a member's column, entry by entry, has no value in any entry.
fn holds_nothing(column: &Column) -> bool {
    match column {
        Column::Jagged { values, .. } => values.is_empty(),
        Column::List { offsets, .. } => offsets.last().is_none_or(|&n| n == 0),
        Column::Objects(entries) => entries
            .iter()
            .all(|e| matches!(e, Value::Null) || matches!(e, Value::List(l) if l.is_empty())),
        _ => false,
    }
}

/// Whether a member's branch holds none of the entries read (no entries
/// and no basket, in a tree that has some): switched off when the tree was
/// copied (uproot-issue327), or added after it was filled. ROOT reads
/// nothing into such a member, which keeps what the class's constructor
/// gave it: it is left out of the objects.
fn switched_off(tree: &Tree, b: &Branch, runs: &[Range<u64>]) -> bool {
    tree.holds_none_of(b) && !runs.is_empty()
}

/// The most members a diagnostic names.
const NAMED: usize = 8;

impl Tree {
    /// Says which members of an object or collection branch are left out of
    /// its objects, their branches holding none of their entries.
    fn left_out_empty(&self, b: &Branch, members: &[&str]) {
        if let Some(message) = left_out_message(&b.name, self.len(), members) {
            self.file.add_diagnostics(vec![Diagnostic::new(
                DiagnosticKind::Irregular,
                message,
                None,
            )]);
        }
    }
}

/// What a diagnostic says of the members of `branch` left out, holding none
/// of the tree's `entries`: the first [`NAMED`] of them by name.
fn left_out_message(branch: &str, entries: u64, members: &[&str]) -> Option<String> {
    let first = members.first()?;
    let mut names = members
        .iter()
        .take(NAMED)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if members.len() > NAMED {
        names.push_str(", …");
    }
    let what = if members.len() == 1 {
        format!("`{first}` holds")
    } else {
        format!("{} members hold", members.len())
    };
    Some(format!(
        "`{branch}`: {what} none of the tree's {entries} entries (switched off when the tree \
         was copied, or added after it was filled): left out: {names}"
    ))
}

/// Whether a member of a split collection is left out of its items: a
/// `std::bitset` of which no item has a value. ROOT 6.08 writes no byte of
/// one, whatever the items hold; any other member without values is an
/// error. Ranges of no item keep it: no item shows it is not there.
fn left_out(kind: Option<&ElementKind>, column: &Column, items: usize) -> bool {
    matches!(kind, Some(ElementKind::Stl { container, .. }) if container == "bitset")
        && items > 0
        && holds_nothing(column)
}

/// A member's column in a split collection, entry by entry, as the items'
/// column: the items of entry `i` are `offsets[i]..offsets[i + 1]`.
fn per_item(column: Column, offsets: &[usize], kind: Option<&ElementKind>) -> Option<Column> {
    match column {
        Column::Jagged { offsets: o, values } => {
            // How many of its values each item has.
            let each = |width: usize| {
                o.len() == offsets.len()
                    && o.iter()
                        .zip(offsets)
                        .all(|(&at, &item)| item.checked_mul(width) == Some(at))
            };
            match kind {
                Some(ElementKind::Scalar(_)) => each(1).then_some(Column::Values(values)),
                Some(ElementKind::FixedArray { len, .. }) if *len > 0 => {
                    let len = usize::try_from(*len).ok()?;
                    each(len).then_some(Column::Fixed { len, values })
                }
                _ => None,
            }
        }
        // Strings and collections.
        Column::List { offsets: o, items } => (o == offsets).then_some(*items),
        // Objects and collections, decoded entry by entry.
        Column::Objects(entries) => {
            let mut items = Vec::with_capacity(offsets.last().copied().unwrap_or(0).min(1 << 16));
            for (entry, w) in entries.into_iter().zip(offsets.windows(2)) {
                match (entry, w) {
                    (Value::List(own), [a, b]) if own.len() == b - a => items.extend(own),
                    (Value::Null, [a, b]) if a == b => {}
                    _ => return None,
                }
            }
            (items.len() == *offsets.last()?).then_some(Column::Objects(items))
        }
        _ => None,
    }
}

impl Tree {
    /// The branch a typed row's object field reads: `name`, or `name.`.
    pub(crate) fn objects_branch(&self, name: &str) -> Result<&Branch> {
        self.find_branch(name)
            .or_else(|| self.find_branch(&format!("{name}.")))
            .ok_or_else(|| self.no_branch(name))
    }

    /// How a column read as objects reads.
    pub(crate) fn objects_interpretation(&self, name: &str) -> Result<Interpretation> {
        let b = self.objects_branch(name)?;
        match &b.element {
            Some(e) if matches!(e.kind, 3 | 4) => Ok(Interpretation::Objects {
                class: e.class_name.clone(),
            }),
            // Named as its records are: a base or a member by its owner's
            // description.
            Some(_) if b.is_group() => Ok(Interpretation::Objects {
                class: Self::node_class(b, &*self.file.streamer_set()?)?,
            }),
            _ => b.interpretation().cloned(),
        }
    }

    /// Reads a column as records: a split object or collection put
    /// together, any other branch as it reads. With `values`, a value an
    /// entry.
    pub(crate) fn read_objects(
        &self,
        name: &str,
        values: bool,
        runs: &[Range<u64>],
    ) -> Result<Column> {
        let b = self.objects_branch(name)?;
        let column = self.file.streamer_set().and_then(|set| match &b.element {
            Some(_) if b.is_collection() || b.is_group() => {
                self.check_whole(b, runs, &set)?;
                if b.is_collection() {
                    self.collection(b, runs, &set)
                } else {
                    self.assemble(b, runs, &set)
                }
            }
            // Any other branch as it reads (as values, within the file's
            // limits as the others).
            _ => self.read_runs(b, runs),
        });
        // Nothing to decode, of an object none of whose branches has an
        // entry: whatever its classes, or their descriptions, it reads as
        // empty.
        let column = match column {
            Err(_) if b.holds_no_entries() && runs.is_empty() => Column::Objects(Vec::new()),
            column => column?,
        };
        if values {
            let budget = budget_of(self.file.read_budget());
            // Columns of numbers and strings hold no object, so their values
            // are not gone over again: that pass took 40% of the time of
            // reading floats as values (Apple M4 Pro, 2026-12-09).
            let plain = matches!(
                column,
                Column::Values(_)
                    | Column::Fixed { .. }
                    | Column::Jagged { .. }
                    | Column::Strings(_)
            );
            let mut values = column.into_values(&budget)?;
            // Objects keep the file's descriptions, and those of a class
            // with two layouts the one they were read with, to be written
            // with them again.
            if !plain && let Ok(set) = self.file.streamer_set() {
                for value in &mut values {
                    super::keep_source(value, &set);
                }
                if set.has_two_layouts() {
                    let layouts = Layouts::of_branches(&set, core::slice::from_ref(b));
                    for value in &mut values {
                        layouts.keep(value, &set);
                    }
                }
            }
            return Ok(Column::Objects(values));
        }
        Ok(column)
    }

    /// The class a node of a split object stands for.
    fn node_class(b: &Branch, set: &StreamerSet) -> Result<String> {
        let e = b
            .element
            .as_ref()
            .ok_or_else(|| Error::unsupported("not a split branch"))?;
        Ok(match e.kind {
            // A base part or an embedded object: named by the owner's element.
            1 | 2 => {
                let owner = info(set, e)?;
                let el = b.member_in(e, &owner).ok_or_else(|| {
                    Error::unsupported(format!("no member {} in {}", e.id, e.class_name))
                })?;
                if e.kind == 1 {
                    el.name().to_owned()
                } else {
                    el.class_name().to_owned()
                }
            }
            _ => e.class_name.clone(),
        })
    }

    /// The member a sub-branch holds: its name and type code.
    fn member(b: &Branch, set: &StreamerSet) -> Result<(String, i32)> {
        let e = b
            .element
            .as_ref()
            .ok_or_else(|| Error::unsupported("not a split branch"))?;
        let owner = info(set, e)?;
        b.member_in(e, &owner)
            .map(|el| (el.name().to_owned(), el.type_code()))
            .ok_or_else(|| Error::unsupported(format!("no member {} in {}", e.id, e.class_name)))
    }

    /// Refuses what cannot be read whole of a split object, a split
    /// collection or a `TBranchSTL`, as its description says: before any of
    /// its members is read, or planned to be.
    pub(super) fn check_whole(
        &self,
        b: &Branch,
        runs: &[Range<u64>],
        set: &StreamerSet,
    ) -> Result<()> {
        // Those left out are not read, whatever they are.
        for c in b.branches.iter().filter(|c| !switched_off(self, c, runs)) {
            if b.class == "TBranchSTL" {
                self.check_whole(c, runs, set)?;
                continue;
            }
            if b.is_collection() && !c.branches.is_empty() {
                return Err(Error::unsupported(format!(
                    "`{}`: collections of objects with split members cannot be read whole yet",
                    b.name
                )));
            }
            Self::member(c, set)?;
            if c.is_collection() || c.is_group() {
                self.check_whole(c, runs, set)?;
            } else if !c.holds_no_entries() {
                c.interpretation()?;
            }
        }
        Ok(())
    }

    /// The records of a split object branch (or of a node of one).
    fn assemble(&self, b: &Branch, runs: &[Range<u64>], set: &StreamerSet) -> Result<Column> {
        let n = usize::try_from(runs.iter().map(|r| r.end - r.start).sum::<u64>())
            .map_err(|_| Error::malformed("too many entries"))?;
        let mut fields = Vec::with_capacity(b.branches.len());
        let mut bases = 0;
        let mut off = Vec::new();
        for c in &b.branches {
            let base = c.element.as_ref().is_some_and(|e| e.kind == 1);
            if switched_off(self, c, runs) {
                off.push(c.name.as_str());
                // The bases after it keep their places.
                bases += usize::from(base && c.is_group());
                continue;
            }
            let (name, code) = Self::member(c, set)?;
            // A split collection in the object: its elements, not their count.
            if c.is_collection() {
                fields.push((name, self.collection(c, runs, set)?));
                continue;
            }
            if !c.is_group() {
                fields.push((name, restored(code, self.read_runs(c, runs)?)));
                continue;
            }
            let part = self.assemble(c, runs, set)?;
            if base {
                fields.push((format!(":_{bases}"), part));
                bases += 1;
            } else {
                fields.push((name, part));
            }
        }
        self.left_out_empty(b, &off);
        if fields.is_empty() {
            self.bound(n)?;
        }
        Ok(Column::Struct {
            name: Self::node_class(b, set)?,
            len: n,
            fields,
        })
    }

    /// Refuses more objects than the read limits allow, where nothing read
    /// bears their number out.
    fn bound(&self, objects: usize) -> Result<()> {
        let bytes = u64::try_from(objects.saturating_mul(size_of::<DynObject>()));
        if bytes.unwrap_or(u64::MAX) > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "{objects} objects without members"
            )));
        }
        Ok(())
    }

    /// The lists of records of a split collection, one that
    /// [`check_whole`](Self::check_whole) lets be read.
    fn collection(&self, b: &Branch, runs: &[Range<u64>], set: &StreamerSet) -> Result<Column> {
        let e = b
            .element
            .as_ref()
            .ok_or_else(|| Error::unsupported("not a split branch"))?;
        let layouts = Layouts::of_branches(set, &b.branches);
        let item = layouts
            .get(&e.clones_name, e.said())?
            .ok_or_else(|| Error::unsupported(format!("no description of {}", e.clones_name)))?;
        let mut offsets = vec![0];
        let mut total = 0_usize;
        if let Column::Values(counts) = self.read_runs(b, runs)? {
            for i in 0..counts.len() {
                let n = counts.get(i).and_then(|n| n.as_i64()).unwrap_or(0);
                total = usize::try_from(n)
                    .ok()
                    .and_then(|n| total.checked_add(n))
                    .ok_or_else(|| Error::malformed("bad counts of objects"))?;
                offsets.push(total);
            }
        }
        let mut members = HashMap::new();
        let mut off = Vec::new();
        for c in &b.branches {
            // Left out first: whatever it is, nothing of it is read.
            if switched_off(self, c, runs) {
                off.push(c.name.as_str());
                continue;
            }
            let ce = c
                .element
                .as_ref()
                .ok_or_else(|| Error::unsupported("not a split branch"))?;
            let (name, code) = Self::member(c, set)?;
            let owner = info(set, ce)?;
            let kind = owner
                .elements()
                .iter()
                .find(|el| el.name() == name)
                .map(StreamerElement::kind);
            let column = self.read_runs(c, runs)?;
            if left_out(kind, &column, total) {
                self.file.add_diagnostics(vec![Diagnostic::new(
                    DiagnosticKind::Irregular,
                    format!(
                        "`{}`: no value in {total} objects; left out of them",
                        c.name
                    ),
                    None,
                )]);
                continue;
            }
            // References are within an entry: its items, apart, hold
            // copies of what they refer to.
            let column = match column {
                Column::Objects(entries) => Column::Objects(
                    entries
                        .into_iter()
                        .map(crate::streamer::refs::into_typed)
                        .collect::<Result<_>>()?,
                ),
                column => column,
            };
            let column = per_item(column, &offsets, kind).ok_or_else(|| {
                Error::malformed(format!("`{}`: not a value for each object", c.name))
            })?;
            let within = within(&c.name, &b.name, &name);
            members.insert(
                (within, ce.class_name.clone(), name),
                restored(code, column),
            );
        }
        self.left_out_empty(b, &off);
        // The counts are the file's claim: the members' values bear it out,
        // if any was read.
        if members.is_empty() {
            self.bound(total)?;
        }
        let items = build(&item, &layouts, &mut members, "", total, 0, &mut {
            MAX_PARTS
        })?;
        Ok(Column::List {
            offsets,
            items: Box::new(items),
        })
    }

    /// A `TBranchSTL`'s entries: lists of pointers of several classes. Each
    /// class has a split collection of its own, from the entry its first
    /// object is in (before which it reads as empty); the branch's own
    /// entries say which holds each pointer, from 1, or 0 for a null one.
    pub(super) fn read_stl(&self, b: &Branch, runs: &[Range<u64>]) -> Result<Column> {
        let set = self.file.streamer_set()?;
        self.check_whole(b, runs, &set)?;
        let Column::Objects(indices) = self.read_as(b, runs, None)? else {
            return Err(Error::malformed(format!("`{}`: no indices", b.name)));
        };
        let budget = budget_of(self.file.read_budget());
        let malformed = |what: &str| Error::malformed(format!("`{}`: {what}", b.name));
        // Each class's objects, entry by entry.
        let mut classes = Vec::with_capacity(b.branches.len());
        let mut off = Vec::new();
        for c in &b.branches {
            // A class whose collection holds none of the entries has no
            // objects: a pointer to one is refused below.
            if switched_off(self, c, runs) {
                off.push(c.name.as_str());
                classes.push(VecDeque::new());
                continue;
            }
            let Column::List { offsets, items } = self.collection(c, runs, &set)? else {
                return Err(malformed("a class of no collection"));
            };
            let objects = items.into_values(&budget)?;
            let mut lists = VecDeque::with_capacity(offsets.len());
            for w in offsets.windows(2) {
                let items = objects
                    .get(w[0]..w[1])
                    .ok_or_else(|| malformed("objects past the collection's"))?;
                lists.push_back(items.iter().cloned().collect::<VecDeque<_>>());
            }
            classes.push(lists);
        }
        self.left_out_empty(b, &off);
        let mut out = Vec::with_capacity(indices.len());
        for ids in &indices {
            let Value::Array(Scalars::U8(ids)) = ids else {
                return Err(malformed("indices that are not bytes"));
            };
            let mut entry: Vec<VecDeque<Value>> = classes
                .iter_mut()
                .map(|c| c.pop_front().unwrap_or_default())
                .collect();
            let mut list = Vec::with_capacity(ids.len());
            for &id in ids {
                let object = match usize::from(id).checked_sub(1) {
                    None => Value::Null,
                    Some(at) => entry
                        .get_mut(at)
                        .and_then(VecDeque::pop_front)
                        .ok_or_else(|| malformed(&format!("a pointer of no branch {id}")))?,
                };
                list.push(object);
            }
            if entry.iter().any(|left| !left.is_empty()) {
                return Err(malformed("objects no index points to"));
            }
            let mut value = Value::List(list);
            super::keep_source(&mut value, &set);
            out.push(value);
        }
        Ok(Column::Objects(out))
    }
}

/// What says the layout of a base: the description of the class it is a
/// base of.
fn base_said(el: &StreamerElement) -> Said {
    el.base_checksum().map_or(Said::Nothing, Said::Base)
}

/// How deep bases nest, and how many an object has, at most.
const MAX_BASES: usize = 64;
const MAX_PARTS: usize = 4096;

/// The description of the class a branch's element is of: of its version
/// and checksum, else the newest.
fn info(set: &StreamerSet, e: &ElementInfo) -> Result<std::sync::Arc<StreamerInfo>> {
    let class = &e.class_name;
    read_with(&[set], class, e.class_version, e.said(), Fallback::Newest)?
        .cloned()
        .ok_or_else(|| Error::unsupported(format!("no description of class {class}")))
}

/// The columns of the members of the objects of a collection, by the object
/// in them they are in (`part.inner`, or nothing), its class and their name.
type Members = HashMap<(String, String, String), Column>;

/// The object in those of a collection that the member of a branch is in:
/// `part` of `items.part.x[3]`, the member `x`.
fn within(branch: &str, collection: &str, member: &str) -> String {
    let name = branch.split('[').next().unwrap_or_default();
    let name = name.strip_suffix(member).unwrap_or_default();
    let collection = collection.trim_end_matches('.');
    let within = name
        .strip_prefix(collection)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or_default();
    within.trim_end_matches('.').to_owned()
}

/// The descriptions the records of a split collection are built with: of
/// each class, the layout its branches say they were written with, else
/// the newest.
struct Layouts<'s> {
    set: &'s StreamerSet,
    /// The version of the class of each member's branch and what says its
    /// layout, of the first branch of the class (in order, a branch before
    /// those in it).
    said: HashMap<String, (i32, Said)>,
}

impl<'s> Layouts<'s> {
    /// What `branches`, and theirs, say.
    fn of_branches(set: &'s StreamerSet, branches: &[Branch]) -> Self {
        let mut said = HashMap::new();
        let mut stack: Vec<&Branch> = branches.iter().rev().collect();
        while let Some(b) = stack.pop() {
            if let Some(e) = &b.element {
                said.entry(e.class_name.clone())
                    .or_insert((e.class_version, e.said()));
            }
            stack.extend(b.branches.iter().rev());
        }
        Self { set, said }
    }

    /// The description of `class`, when no branch of it says one, of the
    /// layout `said` (a base's, by the class it is a base of).
    fn get(&self, class: &str, said: Said) -> Result<Option<std::sync::Arc<StreamerInfo>>> {
        let (version, said) = self.said.get(class).copied().unwrap_or((0, said));
        let found = read_with(&[self.set], class, version, said, Fallback::Newest)?;
        Ok(found.cloned())
    }

    /// Gives the objects in `value` of a class described with two layouts
    /// the checksum of the one they were built with, and the descriptions
    /// of their file, `set`, so that they are written with it again.
    fn keep(&self, value: &mut Value, set: &std::sync::Arc<StreamerSet>) {
        super::each_object(value, &mut |o| {
            if o.layout_checksum().is_none()
                && let Ok(Some(info)) = self.get(o.class(), Said::Nothing)
                && set.has_other_layout(&info)
            {
                o.set_layout_checksum(info.checksum());
                o.set_source(std::sync::Arc::clone(set));
            }
        });
    }
}

/// `len` records of `info`'s class from the columns of its members, its
/// bases and the objects in it built the same way; `within` is the object
/// it is in those of the collection.
fn build(
    info: &StreamerInfo,
    layouts: &Layouts<'_>,
    members: &mut Members,
    within: &str,
    len: usize,
    depth: usize,
    parts: &mut usize,
) -> Result<Column> {
    // The class descriptions are the file's: a class may be its own base.
    if depth > MAX_BASES || *parts == 0 {
        return Err(Error::limit_exceeded(format!(
            "too many bases of class {}",
            info.class_name()
        )));
    }
    *parts -= 1;
    let mut fields = Vec::new();
    let mut bases = 0;
    for el in info.elements() {
        if let ElementKind::Base { .. } = el.kind() {
            // A base not split (of a streamer of its own): a branch of its
            // own, its objects whole.
            let key = (
                within.to_owned(),
                info.class_name().to_owned(),
                el.name().to_owned(),
            );
            if let Some(column) = members.remove(&key) {
                fields.push((format!(":_{bases}"), column));
                bases += 1;
            } else if let Some(base) = layouts.get(el.name(), base_said(el))? {
                let part = build(&base, layouts, members, within, len, depth + 1, parts)?;
                fields.push((format!(":_{bases}"), part));
                bases += 1;
            }
            continue;
        }
        let key = |within: &str| {
            let (class, name) = (info.class_name().to_owned(), el.name().to_owned());
            (within.to_owned(), class, name)
        };
        if let Some(column) = members.remove(&key(within)) {
            fields.push((el.name().to_owned(), column));
            continue;
        }
        // An object split into branches of its own members.
        let inner = match within {
            "" => el.name().to_owned(),
            within => format!("{within}.{}", el.name()),
        };
        let is_in = |path: &str| {
            path.strip_prefix(inner.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        if matches!(el.kind(), ElementKind::Object | ElementKind::ObjectAny)
            && members.keys().any(|(path, _, _)| is_in(path))
            && let Some(class) = layouts.get(el.class_name(), Said::Nothing)?
        {
            let part = build(&class, layouts, members, &inner, len, depth + 1, parts)?;
            fields.push((el.name().to_owned(), part));
        }
    }
    Ok(Column::Struct {
        name: info.class_name().to_owned(),
        len,
        fields,
    })
}

/// Records of a generated class, for the fuzz targets.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_build(set: &StreamerSet, class: &str, budget: u64) {
    let Some(info) = set.latest(class) else {
        return;
    };
    let mut members = set
        .iter()
        .flat_map(|i| i.elements().iter().map(|e| (i.class_name(), e.name())))
        .map(|(c, n)| {
            let column = Column::Values(Scalars::I32(vec![1]));
            ((String::new(), c.to_owned(), n.to_owned()), column)
        })
        .collect();
    let layouts = Layouts::of_branches(set, &[]);
    if let Ok(column) = build(info, &layouts, &mut members, "", 1, 0, &mut { MAX_PARTS })
        && let Ok(values) = column.into_values(&budget_of(budget))
    {
        let takes: usize = values
            .iter()
            .map(|v| crate::streamer::weight(v).bytes)
            .sum();
        let most = usize::try_from(budget).unwrap_or(0) + (1 << 16);
        assert!(takes <= most, "an object of {takes} bytes");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;
    use crate::streamer::{Scalar, StreamerElement};
    use crate::tree::tests::{every, reshaped, top};

    /// The diagnostic of members left out: one by its name, more by their
    /// number, the first eight named.
    #[test]
    fn members_left_out_are_named() {
        assert_eq!(left_out_message("v", 5, &[]), None);
        let one = left_out_message("v", 5, &["v.fZ"]).expect("one");
        assert!(
            one.starts_with("`v`: `v.fZ` holds none of the tree's 5 entries"),
            "{one}"
        );
        assert!(one.ends_with("left out: v.fZ"), "{one}");
        let names: Vec<String> = (0..9).map(|i| format!("m{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let eight = left_out_message("o", 98, &names[..8]).expect("eight");
        assert!(
            eight.starts_with("`o`: 8 members hold none of the tree's 98"),
            "{eight}"
        );
        assert!(
            eight.ends_with("left out: m0, m1, m2, m3, m4, m5, m6, m7"),
            "{eight}"
        );
        let nine = left_out_message("o", 98, &names).expect("nine");
        assert!(nine.starts_with("`o`: 9 members hold"), "{nine}");
        assert!(nine.ends_with("m6, m7, …"), "{nine}");
    }

    /// What cannot be read whole is refused before anything is read, and
    /// its plan is of nothing; a member left out refuses nothing.
    #[test]
    fn refused_objects_are_not_planned() {
        let first = core::slice::from_ref(&(0..1));
        let plan = |tree: &Tree, name: &str| {
            let b = tree.find_branch(name).expect(name);
            let error = tree.read_objects(name, false, first).err();
            (tree.plan(b, true, first).len(), error)
        };
        let whole = reshaped("root_user_tree", "t", |_| ());
        for name in ["hits", "event."] {
            let (planned, error) = plan(&whole, name);
            assert!(planned > 1 && error.is_none(), "{name}: {error:?}");
            // Not whole, none of its members.
            let b = whole.find_branch(name).expect(name);
            assert!(whole.plan(b, false, first).len() <= 1, "{name}");
        }
        let change = |name: &str, change: &dyn Fn(&mut Branch)| {
            reshaped("root_user_tree", "t", |branches| {
                change(top(branches, name));
            })
        };
        let split = |b: &mut Branch| {
            let sub = b.branches[0].clone();
            b.branches[1].branches.push(sub);
        };
        let of_none = |b: &mut Branch| b.branches[1].element = None;
        let unread = |b: &mut Branch| {
            let c = b.branches.last_mut().expect("a member");
            let mut c: &mut Branch = c;
            while !c.branches.is_empty() {
                c = c.branches.last_mut().expect("a member");
            }
            c.interpretation = Err(super::super::Unread::Why("of no kind".to_owned()));
        };
        for (tree, name, why) in [
            (
                change("hits", &split),
                "hits",
                "split members cannot be read whole",
            ),
            (change("hits", &of_none), "hits", "not a split branch"),
            (change("event.", &of_none), "event.", "not a split branch"),
            (change("hits", &unread), "hits", "of no kind"),
            (change("event.", &unread), "event.", "of no kind"),
        ] {
            let before = tree.read_stats().requests;
            let (planned, error) = plan(&tree, name);
            let error = error.expect("refused").to_string();
            assert!(error.contains(why), "{name}: {error}");
            assert_eq!(planned, 0, "{name}: {why}");
            assert_eq!(tree.read_stats().requests, before, "{name}: {why}");
            // Its own values alone, how many items there are, still read.
            let b = tree.find_branch(name).expect(name);
            if b.is_collection() {
                assert!(!tree.plan(b, false, first).is_empty(), "{name}: {why}");
                assert!(tree.read(name, 0..1).is_ok(), "{name}: {why}");
            }
        }
        let left_out = change("hits", &|b| {
            split(b);
            b.branches[1].entries = 0;
            b.branches[1].baskets.clear();
        });
        let (planned, error) = plan(&left_out, "hits");
        assert!(planned > 1 && error.is_none(), "{error:?}");
        // Through the collections of pointers, each of a class.
        let of_pointers = |change: &dyn Fn(&mut Branch)| {
            reshaped("root_unread", "old_styles", |branches| {
                change(top(branches, "pointers"));
            })
        };
        let read = |tree: &Tree| {
            let b = tree.find_branch("pointers").expect("pointers");
            let all = 0..tree.len();
            (
                tree.plan(b, false, core::slice::from_ref(&all)).len(),
                tree.read("pointers", ..),
            )
        };
        let (planned, column) = read(&of_pointers(&|_| ()));
        assert!(planned > 1 && column.is_ok(), "{column:?}");
        let (planned, column) = read(&of_pointers(&|b| split(&mut b.branches[0])));
        assert_eq!(planned, 0);
        let error = column.expect_err("split members").to_string();
        assert!(
            error.contains("split members cannot be read whole"),
            "{error}"
        );
    }

    /// A member's column holds nothing only when no entry has a value of it.
    #[test]
    fn columns_of_no_value_hold_nothing() {
        let jagged = |offsets: Vec<usize>, values: Vec<f32>| Column::Jagged {
            offsets,
            values: Scalars::F32(values),
        };
        assert!(holds_nothing(&jagged(vec![0, 0, 0], vec![])));
        assert!(!holds_nothing(&jagged(vec![0, 0, 1], vec![1.0])));
        let list = |offsets: Vec<usize>| Column::List {
            offsets,
            items: Box::new(Column::Values(Scalars::F32(vec![]))),
        };
        assert!(holds_nothing(&list(vec![0, 0])));
        assert!(!holds_nothing(&list(vec![0, 2])));
        let empty = Value::List(vec![]);
        assert!(holds_nothing(&Column::Objects(vec![
            empty.clone(),
            Value::Null
        ])));
        assert!(!holds_nothing(&Column::Objects(vec![
            empty,
            Value::List(vec![Value::Bool(true)]),
        ])));
        assert!(!holds_nothing(&Column::Values(Scalars::F32(vec![]))));
        assert!(holds_nothing(&list(vec![])));
        assert!(holds_nothing(&Column::Objects(vec![])));
    }

    /// Only a `std::bitset` member with no value in any item is left out:
    /// any other member without values stays an error.
    #[test]
    fn bitsets_without_values_are_left_out() {
        let none = Column::Objects(vec![Value::List(vec![]), Value::List(vec![])]);
        let bitset = ElementKind::Stl {
            container: "bitset".to_owned(),
            value_type: "256".to_owned(),
        };
        assert!(left_out(Some(&bitset), &none, 3));
        assert!(!left_out(Some(&bitset), &none, 0));
        let some = Column::Objects(vec![Value::List(vec![Value::Bool(true)])]);
        assert!(!left_out(Some(&bitset), &some, 1));
        let vector = ElementKind::Stl {
            container: "vector".to_owned(),
            value_type: "int".to_owned(),
        };
        assert!(!left_out(Some(&vector), &none, 3));
        assert!(!left_out(None, &none, 3));
        // What it would have been read as: an error.
        assert!(per_item(none, &[0, 1, 3], Some(&bitset)).is_none());
    }

    /// Classes that are their own bases, at once or through others, are
    /// refused.
    #[test]
    fn classes_that_are_their_own_bases_end() {
        let class = |name: &str, base: &str| {
            let elements = vec![StreamerElement::new_base(base, 1, "")];
            StreamerInfo::new_class(9, name, 1, elements, |_, _| None)
        };
        let set = StreamerSet::new(vec![
            class("A", "B"),
            class("B", "A"),
            class("C", "C"),
            class("D", "E"),
            class("E", "missing"),
        ]);
        let read = |name: &str| {
            let info = set.latest(name).expect("described").clone();
            build(
                &info,
                &Layouts::of_branches(&set, &[]),
                &mut HashMap::new(),
                "",
                3,
                0,
                &mut { MAX_PARTS },
            )
        };
        for name in ["A", "C"] {
            let e = read(name).expect_err("no end");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{name}: {e}");
        }
        let part = |name: &str, fields| Column::Struct {
            name: name.to_owned(),
            len: 3,
            fields,
        };
        let base = (":_0".to_owned(), part("E", Vec::new()));
        assert_eq!(read("D").expect("a base"), part("D", vec![base]));
        // As many bases, one of the other, as allowed, and one more.
        let chain = |n: usize| {
            let classes = (0..n).map(|i| class(&format!("N{i}"), &format!("N{}", i + 1)));
            let last = StreamerInfo::new_class(9, &format!("N{n}"), 1, Vec::new(), |_, _| None);
            let set = StreamerSet::new(classes.chain([last]).collect());
            let info = set.latest("N0").expect("described").clone();
            build(
                &info,
                &Layouts::of_branches(&set, &[]),
                &mut HashMap::new(),
                "",
                3,
                0,
                &mut { MAX_PARTS },
            )
        };
        assert!(chain(MAX_BASES).is_ok());
        assert!(chain(MAX_BASES + 1).is_err());
        // Two bases each, 40 deep: more parts than any class has.
        let wide = (0..40).map(|i| {
            let base = StreamerElement::new_base(&format!("W{}", i + 1), 1, "");
            StreamerInfo::new_class(9, &format!("W{i}"), 1, vec![base.clone(), base], |_, _| {
                None
            })
        });
        let set = StreamerSet::new(wide.collect());
        let info = set.latest("W0").expect("described").clone();
        let e = build(
            &info,
            &Layouts::of_branches(&set, &[]),
            &mut HashMap::new(),
            "",
            3,
            0,
            &mut { MAX_PARTS },
        );
        assert_eq!(e.expect_err("too many").kind(), ErrorKind::LimitExceeded);
    }

    /// An object none of whose branches holds an entry reads as empty, of
    /// classes the file does not describe too; one of entries needs them,
    /// even to read none.
    #[test]
    fn objects_of_no_entries_need_no_description() {
        let undescribed = |b: &mut Branch| {
            if let Some(e) = &mut b.element {
                e.class_name = "Undescribed".to_owned();
            }
        };
        let empty = reshaped("root_user_tree", "t", |branches| {
            every(top(branches, "event."), &mut |b| {
                undescribed(b);
                b.entries = 0;
                b.baskets.clear();
            });
        });
        let read = empty.read_objects("event.", false, &[]);
        assert_eq!(read.expect("empty"), Column::Objects(Vec::new()));
        let full = reshaped("root_user_tree", "t", |branches| {
            every(top(branches, "event."), &mut |b| undescribed(b));
        });
        let e = full
            .read_objects("event.", false, &[])
            .expect_err("undescribed");
        assert_eq!(e.to_string(), "no description of class Undescribed");
    }

    /// A base of a branch of its own, not split into its members, is left
    /// out when it holds none of the entries: those after it are numbered as
    /// if it were not there. No fixture has one, so a tree is reshaped.
    #[test]
    fn unsplit_bases_of_no_entries_are_left_out() {
        let tree = reshaped("root_switched_off", "copy", |branches| {
            let both = top(branches, "both");
            both.branches[0].branches.clear();
        });
        let names: Vec<String> = match tree.read("both", ..).expect("both") {
            Column::Struct { fields, .. } => fields.into_iter().map(|(n, _)| n).collect(),
            other => unreachable!("not records: {other:?}"),
        };
        assert_eq!(names, [":_0", "fB"]);
    }

    /// A base of a branch of its own keeps its place among the bases: the
    /// next is `:_1`.
    #[test]
    fn unsplit_bases_keep_their_numbers() {
        let class =
            |name: &str, elements| StreamerInfo::new_class(9, name, 1, elements, |_, _| None);
        let bases = vec![
            StreamerElement::new_base("B1", 1, ""),
            StreamerElement::new_base("B2", 1, ""),
        ];
        let set = StreamerSet::new(vec![
            class("D", bases),
            class("B1", Vec::new()),
            class("B2", Vec::new()),
        ]);
        let own = Column::Values(Scalars::I32(vec![1, 2, 3]));
        let key = (String::new(), "D".to_owned(), "B1".to_owned());
        let mut members = HashMap::from([(key, own.clone())]);
        let info = set.latest("D").expect("described").clone();
        let layouts = Layouts::of_branches(&set, &[]);
        let got = build(&info, &layouts, &mut members, "", 3, 0, &mut { MAX_PARTS });
        let b2 = Column::Struct {
            name: "B2".to_owned(),
            len: 3,
            fields: Vec::new(),
        };
        let want = Column::Struct {
            name: "D".to_owned(),
            len: 3,
            fields: vec![(":_0".to_owned(), own), (":_1".to_owned(), b2)],
        };
        assert_eq!(got.expect("records"), want);
    }

    /// Objects nothing bears out are as many as the limits allow; a branch
    /// that is not a split object reads as it is.
    #[test]
    fn objects_without_members_are_bounded() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_user_tree.root"
        );
        let most = 1000 * size_of::<DynObject>();
        let limits = crate::ReadLimits::new();
        let limits = limits.max_object_bytes(u64::try_from(most).expect("small"));
        let options = crate::ReadOptions::default().limits(limits);
        let tree = crate::File::open(path, options).expect("open").tree("t");
        let tree = tree.expect("tree");
        assert!(tree.bound(1000).is_ok());
        let e = tree.bound(1001).expect_err("one more");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        let runs = std::slice::from_ref(&(1..3));
        let read = tree
            .read_objects("event.fRun", false, runs)
            .expect("a member");
        assert_eq!(read, tree.read("event.fRun", 1..3).expect("read"));
        // It reads as it does alone, as records too.
        let branch = tree.find_branch("event.fRun").expect("branch");
        let own = branch.interpretation().expect("own").clone();
        assert_eq!(
            tree.objects_interpretation("event.fRun").expect("records"),
            own
        );
        let values = tree.read_objects("event.fRun", true, runs).expect("values");
        assert_eq!(values.len(), 2);
        assert!(matches!(values, Column::Objects(_)));
    }

    /// Members of a collection have values for each item, as many as their
    /// type says, or they are refused.
    #[test]
    fn members_have_values_for_each_item() {
        let jagged = |offsets: &[usize]| Column::Jagged {
            offsets: offsets.to_vec(),
            values: Scalars::U8((0..6).collect()),
        };
        let scalar = ElementKind::Scalar(Scalar::U8);
        let pair = ElementKind::FixedArray {
            scalar: Scalar::U8,
            len: 2,
        };
        assert_eq!(
            per_item(jagged(&[0, 2, 6]), &[0, 2, 6], Some(&scalar)),
            Some(Column::Values(Scalars::U8((0..6).collect())))
        );
        assert_eq!(
            per_item(jagged(&[0, 2, 6]), &[0, 1, 3], Some(&pair)),
            Some(Column::Fixed {
                len: 2,
                values: Scalars::U8((0..6).collect()),
            })
        );
        // Other counts, another type, or an unknown one.
        assert_eq!(
            per_item(jagged(&[0, 3, 6]), &[0, 2, 6], Some(&scalar)),
            None
        );
        assert_eq!(per_item(jagged(&[0, 6]), &[0, 2, 6], Some(&scalar)), None);
        assert_eq!(per_item(jagged(&[0, 2, 6]), &[0, 2, 6], Some(&pair)), None);
        assert_eq!(per_item(jagged(&[0, 2, 6]), &[0, 2, 6], None), None);
        // Values decoded entry by entry.
        let one = |v: i32| Value::I32(v);
        let objects = |entries: Vec<Value>| Column::Objects(entries);
        assert_eq!(
            per_item(
                objects(vec![Value::List(vec![one(1), one(2)]), Value::Null]),
                &[0, 2, 2],
                None
            ),
            Some(Column::Objects(vec![one(1), one(2)]))
        );
        for entries in [
            vec![Value::List(vec![one(1)]), Value::Null],
            vec![Value::List(vec![one(1), one(2)]), one(3)],
            vec![Value::List(vec![one(1), one(2)])],
        ] {
            let short = entries.len() == 1;
            let offsets: &[usize] = if short { &[0, 2, 3] } else { &[0, 2, 2] };
            assert_eq!(per_item(objects(entries), offsets, None), None);
        }
    }

    /// The layout of each class is the one its first branch says (a
    /// branch before those in it), else the one asked for.
    #[test]
    fn layouts_are_those_branches_say() {
        use crate::tree::tests::{bare, element, two_tracks};
        let (set, a, b) = two_tracks();
        let said = |name: &str, class: &str, checksum| {
            let mut br = bare(name, "TBranchElement");
            br.element = Some(ElementInfo {
                class_name: class.to_owned(),
                checksum,
                ..element(0, 0)
            });
            br
        };
        let mut outer = said("tracks", "Event", None);
        outer.branches.push(said("tracks.fPt", "Track", Some(b)));
        let layouts = Layouts::of_branches(&set, &[outer, said("more.fPt", "Track", Some(a))]);
        let sum = |class: &str, asked| layouts.get(class, asked).map(|i| i.map(|i| i.checksum()));
        assert_eq!(sum("Track", Said::Nothing).expect("said"), Some(b));
        let layouts = Layouts::of_branches(&set, &[]);
        let sum = |asked| layouts.get("Track", asked).map(|i| i.map(|i| i.checksum()));
        assert_eq!(sum(Said::Base(a)).expect("asked"), Some(a));
        assert_eq!(sum(Said::Base(b)).expect("asked"), Some(b));
        assert_eq!(
            sum(Said::Nothing).expect_err("two").kind(),
            ErrorKind::Unsupported
        );
    }

    /// The heap bits are set in `fBits`, whether they were or not; other
    /// columns are as read.
    #[test]
    fn bits_have_the_heap_bits() {
        let bits = Column::Values(Scalars::U32(vec![0, 0x0100_0008, 0x0300_0000]));
        assert_eq!(
            restored(15, bits.clone()),
            Column::Values(Scalars::U32(vec![0x0300_0000, 0x0300_0008, 0x0300_0000]))
        );
        assert_eq!(restored(3, bits.clone()), bits);
    }

    /// An array of no value an item is no column of items; lists of
    /// objects are taken whole, each as long as its item says, and an
    /// entry of no list has no item.
    #[test]
    fn items_are_as_long_as_their_entries_say() {
        let none = ElementKind::FixedArray {
            scalar: Scalar::F32,
            len: 0,
        };
        let empty = Column::Jagged {
            offsets: vec![0, 0, 0],
            values: Scalars::F32(Vec::new()),
        };
        assert_eq!(per_item(empty, &[0, 1, 2], Some(&none)), None);
        let one = |v: i32| Value::I32(v);
        let objects = |entries: Vec<Value>| Column::Objects(entries);
        // Three items in all, but two in an entry of one.
        let entries = vec![Value::List(vec![one(1), one(2)]), Value::List(vec![one(3)])];
        assert_eq!(per_item(objects(entries), &[0, 1, 3], None), None);
        // An entry of no list where there is an item, which the next
        // makes up for.
        let entries = vec![Value::Null, Value::List(vec![one(1), one(2)])];
        assert_eq!(per_item(objects(entries), &[1, 0, 2], None), None);
        let entries = vec![
            Value::List(vec![one(1)]),
            Value::Null,
            Value::List(vec![one(2), one(3)]),
        ];
        assert_eq!(
            per_item(objects(entries), &[0, 1, 1, 3], None),
            Some(Column::Objects(vec![one(1), one(2), one(3)]))
        );
    }

    /// Bases each have their number, in order.
    #[test]
    fn bases_are_numbered_in_order() {
        let class =
            |name: &str, elements| StreamerInfo::new_class(9, name, 1, elements, |_, _| None);
        let bases = vec![
            StreamerElement::new_base("B1", 1, ""),
            StreamerElement::new_base("B2", 1, ""),
            StreamerElement::new_base("B3", 1, ""),
        ];
        let set = StreamerSet::new(vec![
            class("D", bases),
            class("B1", Vec::new()),
            class("B2", Vec::new()),
            class("B3", Vec::new()),
        ]);
        let info = set.latest("D").expect("described").clone();
        let layouts = Layouts::of_branches(&set, &[]);
        let got = build(&info, &layouts, &mut HashMap::new(), "", 3, 0, &mut {
            MAX_PARTS
        });
        let names: Vec<String> = match got.expect("records") {
            Column::Struct { fields, .. } => fields.into_iter().map(|(n, _)| n).collect(),
            other => unreachable!("not records: {other:?}"),
        };
        assert_eq!(names, [":_0", ":_1", ":_2"]);
    }

    /// Objects in objects, each split into its members, as deep as bases
    /// may be and no deeper.
    #[test]
    fn objects_in_objects_end() {
        let chain = |n: usize| {
            let inner = |i: usize| {
                let el = StreamerElement::new_object("o", &format!("O{}", i + 1), 4, false);
                StreamerInfo::new_class(9, &format!("O{i}"), 1, vec![el], |_, _| None)
            };
            let x = StreamerElement::new_scalar("x", Scalar::I32);
            let last = StreamerInfo::new_class(9, &format!("O{n}"), 1, vec![x], |_, _| None);
            let set = StreamerSet::new((0..n).map(inner).chain([last]).collect());
            let path = vec!["o"; n].join(".");
            let key = (path, format!("O{n}"), "x".to_owned());
            let column = Column::Values(Scalars::I32(vec![1, 2, 3]));
            let mut members = HashMap::from([(key, column)]);
            let info = set.latest("O0").expect("described").clone();
            let layouts = Layouts::of_branches(&set, &[]);
            build(&info, &layouts, &mut members, "", 3, 0, &mut { MAX_PARTS })
        };
        let two = chain(2).expect("two deep");
        let Column::Struct { fields, .. } = &two else {
            unreachable!("not records: {two:?}");
        };
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].0, "o");
        assert!(chain(MAX_BASES).is_ok());
        let e = chain(MAX_BASES + 1).expect_err("too deep");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
    }
}
