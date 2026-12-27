//! Split branches of user classes (`TBranchElement`), written as
//! ROOT 6.42 writes them (`tests/cross/user_classes.C`, `user_tree_write`).
//!
//! An object field (`event.`) is a container branch (`fType` 0, `fID` −2)
//! whose sub-branches follow the class description: a base class is a
//! container (`fType` 1), an embedded object one too (`fType` 2), every
//! other member a branch of its own (`fType` 0, `fID` its index) holding,
//! per entry, the member as it is streamed in the object. A `std::vector`
//! of objects (`hits`) is a counter branch (`fType` 4) and one branch per
//! member of the class, its bases flattened (`fType` 41), holding the
//! member of every element back to back.

use std::sync::Arc;

use super::stored::{
    StoredBasket, basket_tables, int, io_features, obj_array, objects, stored_baskets, text,
};
use super::write::{
    BASKET_SIZE, Entries, be_bytes, collection_header, is_whole, item_bytes, string_bytes,
    whole_entries,
};
use crate::class;
use crate::columnar::{Column, FieldType};
use crate::compress::Compression;
use crate::core::buffer::WBuffer;
use crate::core::error::{Error, Result};
use crate::streamer::{
    self, Deep, DynObject, ElementKind, Encoder, Scalars, StreamerElement, StreamerInfo,
    StreamerSet, Value,
};
use crate::write::WritableFile;

/// `TObject::fBits` of container branches, member branches, collection
/// counters, and of a variable array's leaf, as ROOT 6.42 writes them.
const NODE_BITS: u32 = 0x0050_1000;
const MEMBER_BITS: u32 = 0x0050_0000;
/// Of a branch whose entries are streamed object by object: without
/// `kDoNotUseBufferMap`, as the objects are put in the buffer's map.
const OBJECTS_BITS: u32 = 0x0012_0000;
const COUNTER_BITS: u32 = 0x0052_0000;
const VAR_LEAF_BITS: u32 = 0x0400_0000;
/// `fEntryOffsetLen` of containers, and of members of variable size.
const NODE_OFFSET_LEN: i32 = 1000;
const MEMBER_OFFSET_LEN: i32 = 20;
/// `TClass::GetClassVersion` of `std::vector`.
const VECTOR_VERSION: i16 = 6;
/// The bits ROOT does not store in a split `fBits` (`kIsOnHeap`,
/// `kNotDeleted`).
const HEAP_BITS: u32 = 0x0300_0000;
/// `kIsReferenced`: ROOT follows `fBits` with the object's process ID when
/// it is set. No process ID is written, so neither is the bit.
const IS_REFERENCED: u32 = 0x10;

/// How to get from an entry's object to the object owning a member.
#[derive(Clone, Debug)]
enum Step {
    /// A base class part.
    Base(String),
    /// An embedded object.
    Member(String),
}

/// What fills a branch.
#[derive(Clone, Debug)]
enum Fill {
    /// Nothing: a container.
    None,
    /// A member of the object, or of every object of the collection.
    Member {
        path: Vec<Step>,
        element: Box<StreamerElement>,
    },
    /// The size of the collection.
    Count,
    /// The field, a collection kept whole.
    Whole(Box<StreamerElement>),
}

#[derive(Clone, Debug)]
struct LeafSpec {
    name: String,
    title: String,
    len: i32,
    len_type: i32,
    unsigned: bool,
    id: i32,
    kind: i32,
    bits: u32,
    /// The branch (a path of child indices from the field's branch) whose
    /// leaf counts this one.
    count: Option<Vec<usize>>,
}

/// One branch of a split field.
#[derive(Debug)]
pub(crate) struct Node {
    name: String,
    title: String,
    kind: i32,
    id: i32,
    streamer_type: i32,
    class_name: String,
    parent_name: String,
    clones_name: String,
    checksum: u32,
    class_version: i16,
    split_level: i32,
    entry_offset_len: i32,
    bits: u32,
    maximum: usize,
    children: Vec<Node>,
    leaf: Option<LeafSpec>,
    branch_count: Option<Vec<usize>>,
    /// A member of a collection: `fBranchCount` refers to its counter, the
    /// collection's branch, by name.
    counted_by: Option<String>,
    fill: Fill,
    /// Entries buffered: bytes, and where each starts (variable sizes).
    data: Vec<u8>,
    starts: Vec<usize>,
    baskets: Vec<StoredBasket>,
    tot_bytes: i64,
    zip_bytes: i64,
}

/// The descriptions a split field is built from: its own, then ROOT's.
struct Infos<'a>(&'a StreamerSet);

impl Infos<'_> {
    /// The description of the class of an object's type.
    fn of(&self, ty: &FieldType) -> Result<Arc<StreamerInfo>> {
        let record = class::record(ty);
        let record = record.ok_or_else(|| Error::unsupported(format!("{ty} is not a class")))?;
        self.get(record.name())
    }

    fn get(&self, class: &str) -> Result<Arc<StreamerInfo>> {
        self.0
            .latest(class)
            .cloned()
            .or_else(|| streamer::builtin().latest(class).cloned())
            .ok_or_else(|| Error::unsupported(format!("no description of class {class}")))
    }
}

/// `TClass::GetCheckSum` of a class without members of its own, such as an
/// STL collection: the hash of its name.
pub(super) fn name_checksum(name: &str) -> u32 {
    name.bytes()
        .fold(0u32, |id, c| id.wrapping_mul(3).wrapping_add(u32::from(c)))
}

/// The leaf's value size, unsignedness and length of a member.
fn leaf_shape(el: &StreamerElement) -> (i32, bool, i32) {
    let code = el.type_code();
    match el.kind() {
        // kCounter and kBits have no size in their leaf.
        ElementKind::Scalar(s) if !matches!(code, 6 | 15) => {
            (size_of_scalar(*s), is_unsigned(*s), 1)
        }
        ElementKind::FixedArray { scalar, len } => (
            size_of_scalar(*scalar),
            is_unsigned(*scalar),
            i32::try_from(*len).unwrap_or(1),
        ),
        ElementKind::VarArray { scalar, .. } => (size_of_scalar(*scalar), is_unsigned(*scalar), -1),
        _ => (0, false, 1),
    }
}

fn size_of_scalar(s: streamer::Scalar) -> i32 {
    i32::try_from(s.size()).unwrap_or(0)
}

fn is_unsigned(s: streamer::Scalar) -> bool {
    use streamer::Scalar::{U8, U16, U32, U64};
    matches!(s, U8 | U16 | U32 | U64)
}

/// The type code a branch gives a member: STL members (`std::string`,
/// vectors), described as 500 in the class, are 300 (`kSTL`) in branches.
fn branch_type(el: &StreamerElement) -> i32 {
    match (el.kind(), el.type_code()) {
        (ElementKind::Stl { .. } | ElementKind::StdString, 365 | 500) => 300,
        (_, code) => code,
    }
}

/// The bits of a member's branch, by whether it is a collection of other
/// than numbers and strings.
fn member_bits(el: &StreamerElement) -> u32 {
    fn holds(ty: &str) -> bool {
        let ty = ty.trim().trim_start_matches("std::");
        match streamer::split_template(ty).map(|(c, args)| streamer::sequence_of(c, args)) {
            Some(("vector" | "set" | "unordered_set", item)) => holds(item),
            _ => ty != "string" && streamer::Scalar::from_type_name(ty).is_none(),
        }
    }
    if matches!(el.kind(), ElementKind::Stl { .. }) && holds(el.class_name()) {
        OBJECTS_BITS
    } else {
        MEMBER_BITS
    }
}

/// Whether a member's entries have a fixed size (no entry offsets).
fn fixed_size(el: &StreamerElement) -> Option<usize> {
    match el.kind() {
        ElementKind::Scalar(s) if el.type_code() != 15 => Some(s.size()),
        _ => None,
    }
}

impl Node {
    fn container(
        name: String,
        kind: i32,
        id: i32,
        el_code: i32,
        owner: &StreamerInfo,
        split: i32,
    ) -> Self {
        let mut node = Self::blank(name, kind, id, el_code, split);
        owner.class_name().clone_into(&mut node.class_name);
        owner.class_name().clone_into(&mut node.parent_name);
        node.checksum = owner.checksum();
        node.class_version = i16::try_from(owner.class_version()).unwrap_or(0);
        node
    }

    /// A branch of no class yet.
    fn blank(name: String, kind: i32, id: i32, streamer_type: i32, split: i32) -> Self {
        Self {
            title: name.clone(),
            name,
            kind,
            id,
            streamer_type,
            class_name: String::new(),
            parent_name: String::new(),
            clones_name: String::new(),
            checksum: 0,
            class_version: 0,
            split_level: split,
            entry_offset_len: NODE_OFFSET_LEN,
            bits: NODE_BITS,
            maximum: 0,
            children: Vec::new(),
            leaf: None,
            branch_count: None,
            counted_by: None,
            fill: Fill::None,
            data: Vec::new(),
            starts: Vec::new(),
            baskets: Vec::new(),
            tot_bytes: 0,
            zip_bytes: 0,
        }
    }

    /// The branch of an object field: `name` ends with a dot.
    pub(crate) fn object(name: &str, ty: &FieldType, set: &StreamerSet) -> Result<Self> {
        let infos = Infos(set);
        let info = infos.of(ty)?;
        let mut top = Self::container(name.to_owned(), 0, -2, -1, &info, 99);
        top.parent_name = String::new();
        top.leaf = Some(LeafSpec {
            name: name.to_owned(),
            title: name.to_owned(),
            len: 1,
            len_type: 0,
            unsigned: false,
            id: -2,
            kind: -1,
            bits: 0,
            count: None,
        });
        top.children = members(&infos, &info, name, &[], true, &[])?;
        Ok(top)
    }

    /// The branch of a field that is a collection kept whole.
    pub(crate) fn whole(name: &str, ty: &FieldType) -> Result<Self> {
        let element = class::collection(name, ty)
            .filter(|_| is_streamed(ty))
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "a tree has no branch written for {ty}; write it to an RNTuple"
                ))
            })?;
        let mut top = Self::blank(name.to_owned(), 0, -1, -1, 99);
        element.class_name().clone_into(&mut top.class_name);
        top.checksum = name_checksum(element.class_name());
        top.class_version = VECTOR_VERSION;
        top.entry_offset_len = MEMBER_OFFSET_LEN;
        top.bits = OBJECTS_BITS;
        top.fill = Fill::Whole(Box::new(element));
        top.leaf = Some(LeafSpec {
            name: name.to_owned(),
            title: name.to_owned(),
            len: 1,
            len_type: 0,
            unsigned: false,
            id: -1,
            kind: -1,
            bits: 0,
            count: None,
        });
        Ok(top)
    }

    /// The branch of a field that is a collection of objects (a map is one
    /// of pairs), and one for each of their members; `None` if a member
    /// has none.
    pub(crate) fn collection(
        name: &str,
        ty: &FieldType,
        set: &StreamerSet,
    ) -> Result<Option<Self>> {
        let infos = Infos(set);
        let info = match ty {
            FieldType::Map { key, value, .. } => match class::pair(key, value) {
                Some(pair) => infos.get(pair.name())?,
                None => return Ok(None),
            },
            FieldType::Vec(item) if class::record(item).is_some() => infos.of(item)?,
            _ => return Ok(None),
        };
        let Some(class) = class::type_name(ty) else {
            return Ok(None);
        };
        let count = format!("{name}_");
        let mut top = Self::container(name.to_owned(), 4, -1, -1, &info, 99);
        top.title.clone_from(&count);
        top.class_name.clone_from(&class);
        top.parent_name = String::new();
        info.class_name().clone_into(&mut top.clones_name);
        top.checksum = name_checksum(&class);
        top.class_version = VECTOR_VERSION;
        top.entry_offset_len = MEMBER_OFFSET_LEN;
        top.bits = COUNTER_BITS;
        top.fill = Fill::Count;
        top.leaf = Some(LeafSpec {
            name: count.clone(),
            title: count.clone(),
            len: 1,
            len_type: 0,
            unsigned: false,
            id: -1,
            kind: -1,
            bits: 0,
            count: None,
        });
        let place = Place {
            item: info.class_name(),
            collection: name,
            count: &count,
        };
        let Some(children) = items(&infos, &info, &place, name, &[])? else {
            return Ok(None);
        };
        top.children = children;
        Ok(Some(top))
    }

    /// The branch's name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Appends the entries of a column: records, or lists of them.
    /// Objects nested deep are written as `deep` says.
    pub(crate) fn fill(
        &mut self,
        column: &Column,
        set: &Arc<StreamerSet>,
        deep: Deep,
    ) -> Result<()> {
        if let Fill::Whole(element) = &self.fill {
            let before = self.data.len();
            let (bytes, starts) = streamed(element, column, column, (set, deep))?;
            self.data.extend_from_slice(&bytes);
            if let Starts::At(starts) = starts {
                self.starts.extend(starts.iter().map(|at| before + at));
            }
            return Ok(());
        }
        match column {
            Column::List { offsets, items } => self.fill_from(items, Some(offsets), (set, deep)),
            records => self.fill_from(records, None, (set, deep)),
        }
    }

    /// The same, of records: each an entry, or those `offsets` gives one.
    fn fill_from(
        &mut self,
        records: &Column,
        offsets: Option<&[usize]>,
        set: (&Arc<StreamerSet>, Deep),
    ) -> Result<()> {
        match (&self.fill, offsets) {
            // Filled whole.
            (Fill::None | Fill::Whole(_), _) => {}
            (Fill::Count, Some(offsets)) => {
                for w in offsets.windows(2) {
                    let n = w[1].saturating_sub(w[0]);
                    self.maximum = self.maximum.max(n);
                    let n =
                        i32::try_from(n).map_err(|_| Error::limit_exceeded("too many items"))?;
                    self.starts.push(self.data.len());
                    self.data.extend_from_slice(&n.to_be_bytes());
                }
            }
            (Fill::Member { path, element }, _) => {
                let (owner, member) = member_of(records, path, element.name())?;
                if element.type_code() == 6
                    && let Column::Values(Scalars::I32(counts)) = member
                {
                    let most = counts.iter().copied().max().unwrap_or(0);
                    self.maximum = self.maximum.max(usize::try_from(most).unwrap_or(0));
                }
                let before = self.data.len();
                let (bytes, starts) = match offsets {
                    Some(offsets) if !is_simple(element) => {
                        streamed_items(element, member, offsets, set)?
                    }
                    _ => streamed(element, owner, member, set)?,
                };
                self.data.extend_from_slice(&bytes);
                if self.entry_offset_len > 0 {
                    match (starts, offsets) {
                        (Starts::At(starts), _) => {
                            self.starts.extend(starts.iter().map(|at| before + at));
                        }
                        (Starts::Every(size), None) => {
                            self.starts
                                .extend((0..member.len()).map(|i| before + i * size));
                        }
                        (Starts::Every(size), Some(offsets)) => {
                            let entries = offsets.len().saturating_sub(1);
                            self.starts
                                .extend(offsets.iter().take(entries).map(|o| before + o * size));
                        }
                    }
                }
            }
            (Fill::Count, None) => return Err(Error::unsupported("a collection of no lists")),
        }
        self.children
            .iter_mut()
            .try_for_each(|c| c.fill_from(records, offsets, set))
    }

    /// Writes the buffered entries of every branch that holds data, in
    /// baskets of a size at most and compressed so; whether one took
    /// several.
    pub(crate) fn flush(
        &mut self,
        file: &mut WritableFile,
        (dir, tree): (usize, &str),
        first: i64,
        count: usize,
        how: (usize, Compression),
    ) -> Result<bool> {
        let mut cut = false;
        if !matches!(self.fill, Fill::None) {
            let starts = (self.entry_offset_len > 0).then_some(self.starts.as_slice());
            let size = match &self.fill {
                Fill::Member { element, .. } if self.counted_by.is_none() => {
                    i32::try_from(fixed_size(element).unwrap_or(1)).unwrap_or(1)
                }
                _ => 4,
            };
            let entries = Entries {
                data: &self.data,
                starts,
                first,
                count,
                size,
            };
            let before = self.baskets.len();
            let (baskets, tot, zip) = (&mut self.baskets, &mut self.tot_bytes, &mut self.zip_bytes);
            entries.write(file, (dir, &self.name, tree), how, |w, entry| {
                *tot = tot.saturating_add(i64::from(w.key_len) + i64::from(w.obj_len));
                *zip = zip.saturating_add(i64::from(w.nbytes));
                baskets.push(StoredBasket::new(w, entry)?);
                Ok(())
            })?;
            cut = self.baskets.len() > before + 1;
            self.data.clear();
            self.starts.clear();
        }
        for c in &mut self.children {
            cut |= c.flush(file, (dir, tree), first, count, how)?;
        }
        Ok(cut)
    }

    /// Bytes written, before and after compression.
    pub(crate) fn bytes(&self) -> (i64, i64) {
        self.children
            .iter()
            .fold((self.tot_bytes, self.zip_bytes), |(t, z), c| {
                let (ct, cz) = c.bytes();
                (t + ct, z + cz)
            })
    }

    fn at(&self, path: &[usize]) -> Option<&Node> {
        match path.split_first() {
            None => Some(self),
            Some((&i, rest)) => self.children.get(i)?.at(rest),
        }
    }

    fn leaf_object(&self, root: &Node) -> Option<DynObject> {
        let l = self.leaf.as_ref()?;
        let count = l
            .count
            .as_ref()
            .and_then(|p| root.at(p))
            .and_then(|n| n.leaf_object(root));
        Some(
            DynObject::new("TLeafElement")
                .with("fUniqueID", 0u32)
                .with("fBits", l.bits)
                .with("fName", l.name.as_str())
                .with("fTitle", l.title.as_str())
                .with("fLen", l.len)
                .with("fLenType", l.len_type)
                .with("fOffset", 0i32)
                .with("fIsRange", false)
                .with("fIsUnsigned", l.unsigned)
                .with(
                    "fLeafCount",
                    count.map_or(Value::Null, |c| Value::Object(Box::new(c))),
                )
                .with("fID", l.id)
                .with("fType", l.kind),
        )
    }

    /// The leaves, as `TTree::fLeaves` lists them: this branch's, then its
    /// branches'.
    pub(crate) fn leaves(&self, root: &Node, out: &mut Vec<Value>) {
        if let Some(l) = self.leaf_object(root) {
            out.push(Value::Object(Box::new(l)));
        }
        for c in &self.children {
            c.leaves(root, out);
        }
    }

    /// Continues this branch from `old`, its object in a tree being extended
    /// (update mode): the same branch (name, class and version, type,
    /// member) with the same sub-branches; its baskets, byte totals and
    /// longest collection are kept, the new entries' baskets follow.
    pub(crate) fn restore(&mut self, old: &DynObject) -> Result<()> {
        let mismatch = |what: String| {
            Error::invalid_input(format!(
                "branch `{}` cannot be continued: {what}",
                self.name
            ))
        };
        let found = (
            text(old, "fName"),
            text(old, "fClassName"),
            int(old, "fClassVersion"),
            int(old, "fType"),
            int(old, "fID"),
        );
        let ours = (
            self.name.as_str(),
            self.class_name.as_str(),
            i64::from(self.class_version),
            i64::from(self.kind),
            i64::from(self.id),
        );
        if found != ours {
            let (what, theirs, ours) = if found.0 != ours.0 {
                ("is", found.0.to_owned(), ours.0.to_owned())
            } else if (found.1, found.2) != (ours.1, ours.2) {
                let class = |name: &str, version: i64| format!("{name} version {version}");
                ("holds", class(found.1, found.2), class(ours.1, ours.2))
            } else {
                let kind = |kind: i64, id: i64| format!("member {id} of type {kind}");
                ("holds", kind(found.3, found.4), kind(ours.3, ours.4))
            };
            return Err(mismatch(format!(
                "in the file it {what} {theirs}, in the rows {ours}; write a new tree"
            )));
        }
        let children: Vec<&DynObject> = objects(old, "fBranches").collect();
        if children.len() != self.children.len() {
            return Err(mismatch(format!(
                "it has {} sub-branches, the rows {}",
                children.len(),
                self.children.len()
            )));
        }
        self.baskets = stored_baskets(old)?;
        self.tot_bytes = int(old, "fTotBytes");
        self.zip_bytes = int(old, "fZipBytes");
        self.maximum = usize::try_from(int(old, "fMaximum")).unwrap_or(0);
        self.children
            .iter_mut()
            .zip(children)
            .try_for_each(|(c, o)| c.restore(o))
    }

    /// The `TBranchElement` object.
    pub(crate) fn branch_object(&self, root: &Node, entries: i64, compress: i32) -> DynObject {
        let holds = !matches!(self.fill, Fill::None);
        let nbaskets = self.baskets.len();
        let (bytes, first, seeks) = basket_tables(&self.baskets, holds.then_some(entries));
        let max_baskets = bytes.len();
        let children: Vec<Value> = self
            .children
            .iter()
            .map(|c| Value::Object(Box::new(c.branch_object(root, entries, compress))))
            .collect();
        let leaves: Vec<Value> = self
            .leaf_object(root)
            .map(|l| vec![Value::Object(Box::new(l))])
            .unwrap_or_default();
        let count = match (&self.counted_by, &self.branch_count) {
            (Some(parent), _) => Value::Opaque {
                class: format!("{}TBranchElement", streamer::REFERENCE),
                bytes: parent.as_bytes().to_vec().into(),
            },
            (None, Some(p)) => root.at(p).map_or(Value::Null, |n| {
                Value::Object(Box::new(n.branch_object(root, entries, compress)))
            }),
            (None, None) => Value::Null,
        };
        let n = |x: usize| i32::try_from(x).unwrap_or(i32::MAX);
        DynObject::new("TBranchElement")
            .with("fUniqueID", 0u32)
            .with("fBits", self.bits)
            .with("fName", self.name.as_str())
            .with("fTitle", self.title.as_str())
            .with("fFillColor", 0i16)
            .with("fFillStyle", 1001i16)
            .with("fCompress", compress)
            .with("fBasketSize", BASKET_SIZE)
            .with("fEntryOffsetLen", self.entry_offset_len)
            .with("fWriteBasket", n(nbaskets))
            .with("fEntryNumber", if holds { entries } else { 0 })
            .with("fIOFeatures", io_features())
            .with("fOffset", 0i32)
            .with("fMaxBaskets", n(max_baskets))
            .with("fSplitLevel", self.split_level)
            .with("fEntries", entries)
            .with("fFirstEntry", 0i64)
            .with("fTotBytes", self.tot_bytes)
            .with("fZipBytes", self.zip_bytes)
            .with("fBranches", obj_array(0, children))
            .with("fLeaves", obj_array(0, leaves))
            // ROOT keeps a slot per basket written, and one for the next.
            .with(
                "fBaskets",
                obj_array(
                    0,
                    if holds {
                        vec![Value::Null; nbaskets + 1]
                    } else {
                        Vec::new()
                    },
                ),
            )
            .with("fBasketBytes", Scalars::I32(bytes))
            .with("fBasketEntry", Scalars::I64(first))
            .with("fBasketSeek", Scalars::I64(seeks))
            .with("fFileName", "")
            .with("fClassName", self.class_name.as_str())
            .with("fParentName", self.parent_name.as_str())
            .with("fClonesName", self.clones_name.as_str())
            .with("fCheckSum", self.checksum)
            .with("fClassVersion", self.class_version)
            .with("fID", self.id)
            .with("fType", self.kind)
            .with("fStreamerType", self.streamer_type)
            .with("fMaximum", n(self.maximum))
            .with("fBranchCount", count)
            .with("fBranchCount2", Value::Null)
    }
}

/// A member's column in a column of records, and the record owning it.
fn member_of<'c>(
    records: &'c Column,
    path: &[Step],
    name: &str,
) -> Result<(&'c Column, &'c Column)> {
    // The members of a pair are named as a tuple's in a column.
    let alias = |wanted: &str| match wanted {
        "first" => "_0",
        "second" => "_1",
        _ => "",
    };
    let field = |column: &'c Column, wanted: &dyn Fn(&str, &Column) -> bool| match column {
        Column::Struct { fields, .. } => {
            let found = fields.iter().find(|(name, c)| wanted(name, c));
            found.map(|(_, c)| c)
        }
        _ => None,
    };
    let named = |owner: &'c Column, wanted: &str| {
        field(owner, &|name, _| name == wanted)
            .or_else(|| field(owner, &|name, _| name == alias(wanted)))
    };
    let mut owner = Some(records);
    for step in path {
        owner = owner.and_then(|owner| match step {
            Step::Base(class) => field(owner, &|name, c| {
                name.starts_with(":_") && matches!(c, Column::Struct { name, .. } if name == class)
            }),
            Step::Member(member) => named(owner, member),
        });
    }
    owner
        .and_then(|owner| Some((owner, named(owner, name)?)))
        .ok_or_else(|| Error::invalid_input(format!("the records have no member {name}")))
}

/// Where the entries of a member start.
enum Starts {
    /// As many bytes apart.
    Every(usize),
    At(Vec<usize>),
}

/// The header of an STL member: a byte count and a version.
const HEADER: usize = 6;

/// The bytes of an entry `w` wrote, refused if they hold a tag that names a
/// place in the entry: it would count from the entry's start, where ROOT
/// counts it from the basket's key. No type the tree writer takes makes
/// one (a pointer to another object of the entry, or a second object of a
/// class behind a class tag).
fn entry_bytes(el: &StreamerElement, w: WBuffer) -> Result<Vec<u8>> {
    if !w.map_refs().is_empty() {
        return Err(Error::unsupported(format!(
            "member {}: an entry refers to an object written earlier in it (a pointer, or \
             a second object of a class), which a tree's basket does not keep; write the \
             objects under keys of their own",
            el.name()
        )));
    }
    Ok(w.into_inner())
}

/// The entries of a member, each as it is streamed in its object; `fBits`
/// without the bits ROOT does not store, nor `kIsReferenced`. Each entry is
/// a buffer of its own, as ROOT writes it: of its own classes and objects.
fn streamed(
    el: &StreamerElement,
    owner: &Column,
    column: &Column,
    (set, deep): (&Arc<StreamerSet>, Deep),
) -> Result<(Vec<u8>, Starts)> {
    let too_long = || Error::limit_exceeded(format!("member {}: too long an entry", el.name()));
    match (el.kind(), column) {
        (_, Column::Values(Scalars::U32(bits))) if el.type_code() == 15 => {
            let stored = bits
                .iter()
                .map(|b| b & !(HEAP_BITS | IS_REFERENCED))
                .collect();
            Ok((be_bytes(&Scalars::U32(stored)), Starts::Every(4)))
        }
        (ElementKind::Scalar(scalar), Column::Values(values)) if values.scalar() == *scalar => {
            Ok((be_bytes(values), Starts::Every(scalar.size())))
        }
        (ElementKind::FixedArray { scalar, len }, Column::Fixed { len: n, values })
            if values.scalar() == *scalar && usize::try_from(*len) == Ok(*n) =>
        {
            Ok((be_bytes(values), Starts::Every(n * scalar.size())))
        }
        (ElementKind::VarArray { scalar, count }, Column::Jagged { offsets, values })
            if values.scalar() == *scalar =>
        {
            let (_, counter) = member_of(owner, &[], count)?;
            let Column::Values(Scalars::I32(counts)) = counter else {
                return Err(Error::unsupported(format!(
                    "{count} of another type than `i32`"
                )));
            };
            let all = be_bytes(values);
            let mut data = Vec::with_capacity(all.len() + counts.len());
            let mut starts = Vec::with_capacity(counts.len());
            for (w, &declared) in offsets.windows(2).zip(counts) {
                let (from, to) = (w[0], w[1]);
                if usize::try_from(declared) != Ok(to - from) {
                    return Err(Error::invalid_input(format!(
                        "{} has {} values but {count} is {declared}",
                        el.name(),
                        to - from
                    )));
                }
                starts.push(data.len());
                // Whether there are values, then those there are.
                data.push(u8::from(to > from));
                let size = scalar.size();
                data.extend_from_slice(all.get(from * size..to * size).unwrap_or_default());
            }
            Ok((data, Starts::At(starts)))
        }
        (ElementKind::TString | ElementKind::StdString, Column::Strings(strings)) => {
            // A `std::string` streamed as a collection has a header.
            let headed =
                *el.kind() == ElementKind::StdString && matches!(el.type_code(), 300 | 365 | 500);
            let mut data = Vec::with_capacity(strings.text().len() + strings.len());
            let mut starts = Vec::with_capacity(strings.len());
            for s in strings.iter() {
                starts.push(data.len());
                let start = data.len();
                if headed {
                    data.extend_from_slice(&[0; HEADER]);
                }
                string_bytes(s, &mut data).ok_or_else(too_long)?;
                if headed {
                    collection_header(&mut data, start).ok_or_else(too_long)?;
                }
            }
            Ok((data, Starts::At(starts)))
        }
        (ElementKind::Stl { .. }, Column::Jagged { .. } | Column::List { .. })
            if is_whole(column) =>
        {
            let (data, starts) = whole_entries(column)?;
            Ok((data, Starts::At(starts)))
        }
        // Others, such as collections of objects, value by value.
        _ => {
            let mut data = Vec::new();
            let mut starts = Vec::with_capacity(column.len());
            for start in (0..column.len()).step_by(VALUES_AT_A_TIME) {
                let end = column.len().min(start + VALUES_AT_A_TIME);
                for value in column.slice(start..end).values() {
                    let mut encoder = Encoder::new(streamer::builtin())
                        .described_by(set)
                        .deep(deep);
                    let object = DynObject::new("").with(el.name(), value);
                    let mut w = WBuffer::new();
                    encoder.member(&mut w, el, &[&object])?;
                    starts.push(data.len());
                    data.extend_from_slice(&entry_bytes(el, w)?);
                }
            }
            Ok((data, Starts::At(starts)))
        }
    }
}

/// Whether a member has as many bytes in every object.
fn is_simple(el: &StreamerElement) -> bool {
    matches!(
        el.kind(),
        ElementKind::Scalar(_) | ElementKind::FixedArray { .. }
    )
}

/// The entries of a member of the objects of a split collection that is a
/// string or a collection: those of the objects of an entry back to back,
/// after one header for all but a `TString`.
fn streamed_items(
    el: &StreamerElement,
    column: &Column,
    offsets: &[usize],
    (set, deep): (&Arc<StreamerSet>, Deep),
) -> Result<(Vec<u8>, Starts)> {
    let too_long = || Error::limit_exceeded(format!("member {}: too long an entry", el.name()));
    let headed = *el.kind() != ElementKind::TString;
    let mut data = Vec::new();
    let mut starts = Vec::with_capacity(offsets.len());
    for entry in offsets.windows(2) {
        let own = entry[0]..entry[1];
        let start = data.len();
        starts.push(start);
        if !is_whole(column) {
            // A buffer of its own, of its own classes and objects.
            let mut encoder = Encoder::new(streamer::builtin())
                .described_by(set)
                .deep(deep);
            let mut w = WBuffer::new();
            encoder.member_of_items(&mut w, el, &column.slice(own).values())?;
            data.extend_from_slice(&entry_bytes(el, w)?);
            continue;
        }
        if headed {
            data.extend_from_slice(&[0; HEADER]);
        }
        for item in own {
            item_bytes(column, item, &mut data).ok_or_else(too_long)?;
        }
        if headed {
            collection_header(&mut data, start).ok_or_else(too_long)?;
        }
    }
    Ok((data, Starts::At(starts)))
}

/// Whether the encoder streams a collection of this type as ROOT does one
/// in another: of numbers, strings, objects, and collections of them.
fn is_streamed(ty: &FieldType) -> bool {
    if class::holds_tuple(ty) {
        return false;
    }
    match ty {
        FieldType::Scalar(_) | FieldType::String | FieldType::Record(_) => true,
        FieldType::Vec(item) | FieldType::Set { item, .. } => is_streamed(item),
        FieldType::Map { key, value, .. } => is_streamed(key) && is_streamed(value),
        FieldType::Tuple(items) => items.iter().all(is_streamed),
        _ => false,
    }
}

/// How many values are made of a column at once.
const VALUES_AT_A_TIME: usize = 1024;

/// The branches of the members of `info` (a split object): `prefix` names
/// them; `top` for the members of the field's own class; `at` is the path
/// of child indices to the branch they go under, for counters.
#[expect(clippy::too_many_lines, reason = "one arm per kind of member")]
fn members(
    infos: &Infos<'_>,
    info: &StreamerInfo,
    prefix: &str,
    path: &[Step],
    top: bool,
    at: &[usize],
) -> Result<Vec<Node>> {
    let mut out: Vec<Node> = Vec::new();
    for (id, el) in info.elements().iter().enumerate() {
        let id = i32::try_from(id).unwrap_or(i32::MAX);
        let here: Vec<usize> = at.iter().copied().chain([out.len()]).collect();
        let node = match el.kind() {
            ElementKind::Base { .. } => {
                let base = infos.get(el.name())?;
                let name = format!("{prefix}{}", el.name());
                let mut node = Node::container(name.clone(), 1, id, el.type_code(), info, 98);
                // The bases of the field's class prefix their members with
                // their own name; deeper bases keep their parent's prefix.
                let inner = if top {
                    format!("{name}.")
                } else {
                    prefix.to_owned()
                };
                let mut p = path.to_vec();
                p.push(Step::Base(el.name().to_owned()));
                node.children = members(infos, &base, &inner, &p, false, &here)?;
                node
            }
            ElementKind::Object | ElementKind::ObjectAny => {
                let class = infos.get(el.class_name())?;
                let name = format!("{prefix}{}", el.name());
                let mut node = Node::container(name.clone(), 2, id, el.type_code(), info, 98);
                let mut p = path.to_vec();
                p.push(Step::Member(el.name().to_owned()));
                node.children = members(infos, &class, &format!("{name}."), &p, false, &here)?;
                node
            }
            ElementKind::Scalar(_)
            | ElementKind::FixedArray { .. }
            | ElementKind::VarArray { .. }
            | ElementKind::TString
            | ElementKind::StdString
            | ElementKind::Stl { .. } => {
                let base = format!("{prefix}{}", el.name());
                let (len_type, unsigned, len) = leaf_shape(el);
                let (name, title, leaf_name) = match el.kind() {
                    ElementKind::FixedArray { len, .. } => (
                        format!("{base}[{len}]"),
                        format!("{base}[{len}]"),
                        base.clone(),
                    ),
                    ElementKind::VarArray { count, .. } => (
                        base.clone(),
                        format!("{base}[{count}]"),
                        format!("{base}[{count}]"),
                    ),
                    _ => (base.clone(), base.clone(), base.clone()),
                };
                let counter = match el.kind() {
                    ElementKind::VarArray { count, .. } => {
                        let i = out
                            .iter()
                            .position(|n| n.name == format!("{prefix}{count}"))
                            .ok_or_else(|| {
                                Error::unsupported(format!("no counter {count} for {base}"))
                            })?;
                        Some(at.iter().copied().chain([i]).collect::<Vec<usize>>())
                    }
                    _ => None,
                };
                let simple = matches!(
                    el.kind(),
                    ElementKind::Scalar(_)
                        | ElementKind::FixedArray { .. }
                        | ElementKind::VarArray { .. }
                );
                let mut node = Node::container(
                    name,
                    0,
                    id,
                    branch_type(el),
                    info,
                    if top && simple { 98 } else { 0 },
                );
                node.title.clone_from(&title);
                node.entry_offset_len = if fixed_size(el).is_some() {
                    0
                } else {
                    MEMBER_OFFSET_LEN
                };
                node.bits = member_bits(el);
                node.branch_count.clone_from(&counter);
                node.fill = Fill::Member {
                    path: path.to_vec(),
                    element: Box::new(el.clone()),
                };
                node.leaf = Some(LeafSpec {
                    name: leaf_name,
                    title,
                    len,
                    len_type,
                    unsigned,
                    id,
                    kind: branch_type(el),
                    bits: if counter.is_some() { VAR_LEAF_BITS } else { 0 },
                    count: counter,
                });
                node
            }
            _ => {
                return Err(Error::unsupported(format!(
                    "member {} of {} ({}) cannot be written in a split branch yet",
                    el.name(),
                    info.class_name(),
                    el.type_name()
                )));
            }
        };
        out.push(node);
    }
    Ok(out)
}

/// Where a member of the objects of a collection is.
struct Place<'a> {
    /// The class of the objects.
    item: &'a str,
    /// The collection's branch.
    collection: &'a str,
    /// The title of its size.
    count: &'a str,
}

/// The branches of the members of the elements of a collection: one per
/// member of `info`, of its bases and of the objects in it (flattened).
/// `None` if a member has no such branch.
fn items(
    infos: &Infos<'_>,
    info: &StreamerInfo,
    place: &Place<'_>,
    prefix: &str,
    path: &[Step],
) -> Result<Option<Vec<Node>>> {
    let mut out = Vec::new();
    for (id, el) in info.elements().iter().enumerate() {
        let id = i32::try_from(id).unwrap_or(i32::MAX);
        let base = format!("{prefix}.{}", el.name());
        let inner = match el.kind() {
            ElementKind::Base { .. } => Some((el.name(), prefix, Step::Base(el.name().to_owned()))),
            ElementKind::Object | ElementKind::ObjectAny => Some((
                el.class_name(),
                base.as_str(),
                Step::Member(el.name().to_owned()),
            )),
            _ => None,
        };
        if let Some((class, prefix, step)) = inner {
            let class = infos.get(class)?;
            let path: Vec<Step> = path.iter().cloned().chain([step]).collect();
            let Some(inner) = items(infos, &class, place, prefix, &path)? else {
                return Ok(None);
            };
            out.extend(inner);
            continue;
        }
        if !matches!(
            el.kind(),
            ElementKind::Scalar(_)
                | ElementKind::FixedArray { .. }
                | ElementKind::TString
                | ElementKind::StdString
                | ElementKind::Stl { .. }
        ) {
            return Ok(None);
        }
        let (len_type, unsigned, len) = leaf_shape(el);
        let name = match el.kind() {
            ElementKind::FixedArray { len, .. } => format!("{base}[{len}]"),
            _ => base.clone(),
        };
        let title = format!("{}[{}]", el.name(), place.count);
        let mut node = Node::container(name, 41, id, branch_type(el), info, 0);
        node.title.clone_from(&title);
        place.item.clone_into(&mut node.parent_name);
        node.counted_by = Some(place.collection.to_owned());
        node.entry_offset_len = MEMBER_OFFSET_LEN;
        node.bits = member_bits(el);
        node.fill = Fill::Member {
            path: path.to_vec(),
            element: Box::new(el.clone()),
        };
        node.leaf = Some(LeafSpec {
            name: base,
            title,
            len,
            len_type,
            unsigned,
            id,
            kind: branch_type(el),
            bits: 0,
            count: Some(Vec::new()),
        });
        out.push(node);
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{Node, Starts, streamed};
    use crate::ErrorKind;
    use crate::columnar::Column;
    use crate::streamer::{self, DynObject, Scalar, Scalars, StreamerElement, Value};

    /// An entry whose objects refer to others in it is refused: its tags
    /// would count from the entry's start, not the basket's key.
    #[test]
    fn entries_whose_objects_refer_to_others_are_refused() {
        let named = |name: &str| {
            DynObject::new("TNamed")
                .with("fName", name)
                .with("fTitle", "")
        };
        let list = DynObject::new("TList").with(
            "fObjects",
            Value::List(vec![named("a").into(), named("b").into()]),
        );
        let column = Column::Objects(vec![Value::from(list)]);
        let el = StreamerElement::new_object("list", "TList", 8, true);
        let set = Arc::new(streamer::StreamerSet::default());
        let e = streamed(&el, &column, &column, (&set, streamer::Deep::write(false)))
            .map(|_| ())
            .expect_err("a second TNamed");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "member list: an entry refers to an object written earlier in it (a pointer, or a \
             second object of a class), which a tree's basket does not keep; write the objects \
             under keys of their own"
        );
    }

    /// Numbers, eight bytes each, big-endian.
    fn longs(values: &[i64]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// Numbers of another type than the member's are converted value by
    /// value, not copied as they are: a scalar, and a fixed array.
    #[test]
    fn numbers_of_another_type_are_converted() {
        let set = Arc::new(streamer::StreamerSet::default());
        let ints = Scalars::I32(vec![1, -2, 3, -4]);
        let el = StreamerElement::new_scalar("x", Scalar::I64);
        let column = Column::Values(ints.clone());
        let (data, starts) = streamed(&el, &column, &column, (&set, streamer::Deep::write(false)))
            .expect("converted");
        assert_eq!(data, longs(&[1, -2, 3, -4]));
        assert!(matches!(starts, Starts::At(ref at) if *at == [0, 8, 16, 24]));
        let el = StreamerElement::new_fixed_array("a", Scalar::I64, 2);
        let column = Column::Fixed {
            len: 2,
            values: ints,
        };
        let (data, starts) = streamed(&el, &column, &column, (&set, streamer::Deep::write(false)))
            .expect("converted");
        assert_eq!(data, longs(&[1, -2, 3, -4]));
        assert!(matches!(starts, Starts::At(ref at) if *at == [0, 16]));
    }

    /// A counted array of numbers of another type than the member's goes
    /// value by value, where its count is not in the entry's object: it is
    /// refused, not copied.
    #[test]
    fn counted_numbers_of_another_type_are_not_copied() {
        let set = Arc::new(streamer::StreamerSet::default());
        let el = StreamerElement::new_var_array("a", Scalar::I64, "n", "Sv", 1);
        let values = Column::Jagged {
            offsets: vec![0, 1],
            values: Scalars::I32(vec![5]),
        };
        let owner = Column::Struct {
            name: "Sv".to_owned(),
            len: 1,
            fields: vec![
                ("n".to_owned(), Column::Values(Scalars::I32(vec![1]))),
                ("a".to_owned(), values.clone()),
            ],
        };
        let e = streamed(&el, &owner, &values, (&set, streamer::Deep::write(false)))
            .map(|_| ())
            .expect_err("the count is not in the entry's object");
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    }

    /// A counted array is written as a byte that says whether it has values,
    /// then its values.
    #[test]
    fn counted_arrays_say_whether_they_have_values() {
        let set = Arc::new(streamer::StreamerSet::default());
        let el = StreamerElement::new_var_array("a", Scalar::I32, "n", "Sv", 1);
        let values = Column::Jagged {
            offsets: vec![0, 2, 2],
            values: Scalars::I32(vec![7, 8]),
        };
        let owner = Column::Struct {
            name: "Sv".to_owned(),
            len: 2,
            fields: vec![
                ("n".to_owned(), Column::Values(Scalars::I32(vec![2, 0]))),
                ("a".to_owned(), values.clone()),
            ],
        };
        let (data, starts) =
            streamed(&el, &owner, &values, (&set, streamer::Deep::write(false))).expect("streamed");
        assert_eq!(data, [1, 0, 0, 0, 7, 0, 0, 0, 8, 0]);
        assert!(matches!(starts, Starts::At(ref at) if *at == [0, 9]));
    }

    /// What the file holds of a branch.
    fn old(name: &str, class: &str, version: i32, kind: i32, id: i32) -> DynObject {
        DynObject::new("TBranchElement")
            .with("fName", name)
            .with("fClassName", class)
            .with("fClassVersion", version)
            .with("fType", kind)
            .with("fID", id)
    }

    /// A branch continued from the file says what differs.
    #[test]
    fn branches_continue_only_as_they_are() {
        let why = |o: &DynObject| {
            let mut node = Node::blank("b".to_owned(), 0, 1, -1, 99);
            node.class_name = "C".to_owned();
            node.class_version = 2;
            node.restore(o).expect_err("differs").to_string()
        };
        let e = why(&old("a", "C", 2, 0, 1));
        assert!(e.contains("it is a, in the rows b"), "{e}");
        let e = why(&old("b", "C", 1, 0, 1));
        assert!(
            e.contains("it holds C version 1, in the rows C version 2"),
            "{e}"
        );
        let e = why(&old("b", "C", 2, 0, 3));
        assert!(
            e.contains("it holds member 3 of type 0, in the rows member 1 of type 0"),
            "{e}"
        );
    }
}
