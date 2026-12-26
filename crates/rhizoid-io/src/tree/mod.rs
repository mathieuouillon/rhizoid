//! Trees: [`Tree`], [`Branch`], and what writing one takes
//! ([`TreeOptions`], [`TreeWriter`]). What reads them is in
//! [`read`](crate::read).
//!
//! The tree object itself is decoded by the dynamic decoder from the
//! file's class descriptions; this module turns it into branches, basket
//! tables and clusters, and decodes baskets into [`Column`]s.
//!
//! ```
//! use rhizoid_io::{File, ReadOptions};
//! # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
//! let file = File::open(path, ReadOptions::new())?;
//! let tree = file.tree("events")?;
//! assert_eq!(tree.len(), 1001);
//!
//! let f32s: Vec<f32> = tree.column::<f32>("f32")?.read(..)?;
//! let jets = tree.column::<Vec<f32>>("jet_pt")?.read(0..10)?;
//! for (entry, pts) in jets.iter().enumerate() {
//!     assert_eq!(pts.len(), entry % 4);
//! }
//! # Ok::<(), rhizoid_io::Error>(())
//! ```

pub(crate) mod basket;
mod lists;
mod objects;
mod ref_table;
pub(crate) use self::ref_table::{EntryTable, process_ids};
pub(crate) mod stored;
#[cfg(feature = "_fuzz")]
pub(crate) use objects::fuzz_build;
pub(crate) mod split;
pub(crate) mod write;

pub use write::{TreeOptions, TreeWriter};

use core::fmt;
use core::iter::Peekable;
use core::ops::Range;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rhizoid_source::{FileOffset, ReadAt};

use self::lists::Lists;
use crate::ObjectIndex;
use crate::columnar::{Column, FieldType, Interpretation, Strings, extend_array, reserve_array};
use crate::core::buffer::RBuffer;
use crate::core::error::{
    Context, Diagnostic, DiagnosticKind, Error, ErrorKind, Result, ResultExt,
};
use crate::core::names::instead;
use crate::file::{Beside, File, Room};
use crate::read::{EntrySelection, inside};
use crate::streamer::{
    self, Decoder, Deep, DynObject, ElementKind, Fallback, OnMismatch, Packing, Said, Scalar,
    Scalars, StreamerInfo, StreamerSet, Value, deeper,
};

/// A `TTree`: its branches, basket tables and clusters.
///
/// Cheap to clone; `Send + Sync`; every read takes `&self`.
#[derive(Clone)]
pub struct Tree {
    inner: Arc<Inner>,
    file: File,
    /// Of a reader's handle.
    kept: Option<Kept>,
}

/// The baskets a reader keeps, decoded, from one batch of entries to the
/// next: of each branch, the one the batch ended in, if it holds more.
#[derive(Clone, Default)]
struct Kept {
    /// Those the batch before ended in. The same for the plan of a batch and
    /// for all its reads: what the one leaves out, the others find.
    before: Arc<HashMap<Vec<usize>, KeptBasket>>,
    /// Those this batch ends in; `None` for what none follows.
    next: Option<Arc<Mutex<KeptBaskets>>>,
    /// The number of this batch.
    batch: u64,
}

/// A basket of each branch, by the branch's place in the tree.
#[derive(Default)]
struct KeptBaskets {
    baskets: HashMap<Vec<usize>, KeptBasket>,
    /// What they take in memory, with those of the batch before: these are
    /// held until the batch ends.
    bytes: u64,
    /// The number of the batch that began last.
    batch: u64,
}

struct KeptBasket {
    at: BasketRef,
    basket: Arc<basket::Basket>,
    /// What it adds to the bytes held.
    adds: u64,
}

impl Kept {
    /// For the batch that begins, and may be the `last`.
    fn begin(&self, last: bool) -> Self {
        let begun = self.next.as_ref().map(|next| {
            let mut next = next.lock().unwrap_or_else(PoisonError::into_inner);
            let before = core::mem::take(&mut next.baskets);
            next.bytes = before.values().map(|k| k.basket.held_bytes()).sum();
            next.batch = next.batch.saturating_add(1);
            (Arc::new(before), next.batch)
        });
        let (before, batch) = begun.unwrap_or_default();
        Self {
            before,
            next: self.next.clone().filter(|_| !last),
            batch,
        }
    }

    /// To read a counter with, over other entries than the batch's, where
    /// the next one does not begin: what is kept of it is not this.
    fn aside(&self) -> Self {
        Self {
            before: Arc::clone(&self.before),
            next: None,
            batch: self.batch,
        }
    }

    /// Keeps `basket` for the branch at `branch`, in place of the one it
    /// had; unless all take more than `most` bytes with it: it is then read
    /// again when it is needed. Nor does a batch read after a later one
    /// began: that one does not look for it, and it is not counted.
    fn keep(&self, branch: &[usize], at: &BasketRef, basket: Arc<basket::Basket>, most: u64) {
        let Some(next) = &self.next else { return };
        let mut next = next.lock().unwrap_or_else(PoisonError::into_inner);
        if self.batch != next.batch {
            return;
        }
        if let Some(old) = next.baskets.remove(branch) {
            next.bytes = next.bytes.saturating_sub(old.adds);
        }
        let before = self.before.get(branch);
        let adds = match before {
            Some(before) if Arc::ptr_eq(&before.basket, &basket) => 0,
            _ => basket.held_bytes(),
        };
        let bytes = next.bytes.saturating_add(adds);
        if bytes <= most {
            next.bytes = bytes;
            let at = at.clone();
            let kept = KeptBasket { at, basket, adds };
            next.baskets.insert(branch.to_vec(), kept);
        }
    }
}

struct Inner {
    path: String,
    name: String,
    title: String,
    entries: u64,
    branches: Vec<Branch>,
    clusters: Vec<Range<u64>>,
    aliases: Vec<(String, String)>,
    friends: Vec<Friend>,
    index: Option<TreeIndex>,
    /// Its table of references (`TBranchRef`), if it has one.
    refs: Option<Result<ref_table::RefTable>>,
    stats: Stats,
    /// Where each branch is, by name: a path of indices.
    names: OnceLock<Names>,
    /// The other files branches keep their baskets in, opened.
    beside: Mutex<HashMap<String, File>>,
    /// The friend trees, opened, by their place in `friends`.
    friend_trees: Mutex<HashMap<usize, Tree>>,
}

/// A tree read beside another, entry for entry (`TTree::AddFriend`): where
/// the tree says its friend is. [`Tree::references`] opens it, to search
/// its table of references as ROOT does; to read its branches, open it
/// ([`File::tree`]) and read both trees over the same entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Friend {
    name: String,
    tree: String,
    file: Option<String>,
}

impl Friend {
    /// The name the friend goes by in formulas: its alias, or the tree's
    /// own name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The friend tree's name.
    pub fn tree(&self) -> &str {
        &self.tree
    }

    /// The file the friend is in, as the tree recorded it; `None` for the
    /// tree's own file.
    pub fn file(&self) -> Option<&str> {
        self.file.as_deref()
    }
}

/// A tree's index (`TTree::BuildIndex`): the entry that holds each pair of
/// values of two expressions, usually a run and an event number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeIndex {
    major: String,
    minor: String,
    /// The values, sorted, and the entry of each.
    keys: Vec<(i64, i64)>,
    entries: Vec<u64>,
}

impl TreeIndex {
    /// The expression of the first value (`"run"`).
    pub fn major_name(&self) -> &str {
        &self.major
    }

    /// The expression of the second value (`"event"`; `"0"` for none).
    pub fn minor_name(&self) -> &str {
        &self.minor
    }

    /// The number of entries indexed.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether no entry is indexed.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The entry whose values are `major` and `minor` (the first, if
    /// several have them).
    pub fn entry(&self, major: i64, minor: i64) -> Option<u64> {
        let at = self.keys.partition_point(|&k| k < (major, minor));
        (self.keys.get(at) == Some(&(major, minor)))
            .then(|| self.entries.get(at).copied())
            .flatten()
    }

    /// Every pair of values with its entry, in the order of the values.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = ((i64, i64), u64)> + '_ {
        self.keys.iter().copied().zip(self.entries.iter().copied())
    }

    /// Decodes a `TTreeIndex` as its own streamer writes it: the names of
    /// the two expressions, then the sorted values and their entries.
    fn decode(bytes: &[u8]) -> Result<Self> {
        const BYTE_COUNT: u32 = 0x4000_0000;
        let mut r = RBuffer::new(bytes, 0);
        let version = if r.peek_u32()? & BYTE_COUNT != 0 {
            r.skip(4)?;
            r.read_i16()?
        } else {
            r.read_i16()?
        };
        // The base class (`TVirtualIndex`, a `TNamed`), by its length.
        let base = r.read_u32()?;
        if base & BYTE_COUNT == 0 {
            return Err(Error::malformed("a tree index without its base class"));
        }
        r.skip(usize::try_from(base & !BYTE_COUNT).map_err(|_| Error::malformed("length"))?)?;
        let major = r.read_string()?;
        let minor = r.read_string()?;
        let n = usize::try_from(r.read_i64()?)
            .map_err(|_| Error::malformed("a negative number of index values"))?;
        // A count from a file is a claim: the values must be there.
        let arrays = if version > 1 { 3 } else { 2 };
        if n.checked_mul(8 * arrays)
            .is_none_or(|need| need > r.remaining())
        {
            return Err(Error::malformed("a tree index longer than its bytes"));
        }
        let longs =
            |r: &mut RBuffer<'_>| -> Result<Vec<i64>> { (0..n).map(|_| r.read_i64()).collect() };
        let first = longs(&mut r)?;
        let keys: Vec<(i64, i64)> = if version > 1 {
            first.into_iter().zip(longs(&mut r)?).collect()
        } else {
            // Before version 2 the two values share one number.
            first
                .into_iter()
                .map(|v| (v >> 31, v & 0x7FFF_FFFF))
                .collect()
        };
        let entries = longs(&mut r)?
            .into_iter()
            .map(|e| u64::try_from(e).map_err(|_| Error::malformed("a negative entry")))
            .collect::<Result<Vec<u64>>>()?;
        if !keys.is_sorted() {
            return Err(Error::malformed("a tree index out of order"));
        }
        Ok(Self {
            major,
            minor,
            keys,
            entries,
        })
    }
}

#[derive(Default)]
struct Stats {
    requests: AtomicU64,
    baskets: AtomicU64,
    bytes_read: AtomicU64,
    bytes_decompressed: AtomicU64,
}

/// What reading has cost so far (all reads through one [`Tree`] handle and
/// its clones).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadStats {
    /// Calls to the source (`read_ranges`) for baskets: one for a batch of
    /// several branches, and one for each branch when they are read alone or
    /// from a file on a local disk (`File::open`).
    pub requests: u64,
    /// Baskets fetched and decoded.
    pub baskets: u64,
    /// Bytes fetched from the source.
    pub bytes_read: u64,
    /// Bytes after decompression.
    pub bytes_decompressed: u64,
}

impl fmt::Debug for Tree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tree")
            .field("name", &self.inner.name)
            .field("entries", &self.inner.entries)
            .field("branches", &self.inner.branches.len())
            .finish_non_exhaustive()
    }
}

/// Where a basket is, and which entries it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BasketRef {
    pub(crate) loc: Loc,
    pub(crate) entries: Range<u64>,
}

/// Where a basket's bytes are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Loc {
    /// A record of its own.
    Disk { seek: FileOffset, bytes: u32 },
    /// Inside the tree object, already decoded (`fBaskets`).
    Embedded(Arc<basket::Basket>),
}

/// A branch of a tree.
#[derive(Clone, PartialEq)]
pub struct Branch {
    name: String,
    title: String,
    class: String,
    leaves: Vec<Leaf>,
    branches: Vec<Branch>,
    entries: u64,
    baskets: Vec<BasketRef>,
    tot_bytes: u64,
    zip_bytes: u64,
    element: Option<ElementInfo>,
    /// The class of the objects of a `TBranchObject`.
    object_class: Option<String>,
    /// The file its baskets are in, if not the tree's (`TBranch::SetFile`).
    file_name: Option<String>,
    interpretation: core::result::Result<Interpretation, Unread>,
    codec: Codec,
    /// Whether its entries before its first basket hold nothing: of the
    /// branch of a class of a `TBranchSTL`, made at its first object.
    empty_before: bool,
    /// The name that reads it, when its own is an earlier branch's: its
    /// path, or, when an earlier branch has that too, its class-qualified
    /// name (the member `fBits` of a split item, after its `TObject`'s).
    unique: Option<String>,
    /// Its path from the tree: its parents' names and its own, joined by
    /// `/`, as uproot names it (`ChannelSet/BLM1/TObject`).
    path: String,
    /// The indices down to it from the tree.
    index: Vec<usize>,
    /// Its id in the tree's key, and that of the branch its `fBranchCount2`
    /// refers to: the counts of an array of a split collection's items.
    at: Seen,
    count2_at: Seen,
}

impl fmt::Debug for Branch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Branch")
            .field("name", &self.name)
            .field("title", &self.title)
            .field("class", &self.class)
            .field("entries", &self.entries)
            .field("interpretation", &self.interpretation)
            .field("branches", &self.branches)
            .finish_non_exhaustive()
    }
}

/// Its name, and the type to ask for to read it.
impl fmt::Display for Branch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.unique_name(), self.reads_as())
    }
}

impl Branch {
    /// The type to ask [`Tree::column`] for to read it, or why it cannot
    /// be read: `Value` for a split object, which reads whole, and for the
    /// count of a split collection, which reads its items.
    ///
    /// `Vec<f32> (×3)` is a list of arrays (`x[n][3]`): `Vec<f32>` reads it
    /// flat, 3 values for each item, and a row's field is a `Vec<[f32; 3]>`.
    pub fn reads_as(&self) -> String {
        if self.is_group() {
            let n = self.branches.len();
            // The class is the element's for the object itself; a base or a
            // member object is named by its owner's description.
            return match &self.element {
                Some(e) if e.kind == 0 && e.id < 0 => {
                    format!("Value ({}), or its {n} sub-branches", e.class_name)
                }
                _ => format!("Value, or its {n} sub-branches"),
            };
        }
        match (&self.interpretation, &self.element) {
            // The count of a split collection, whose items read whole too.
            (Ok(i), Some(e)) if matches!(e.kind, 3 | 4) && !self.branches.is_empty() => {
                format!("{i} (counts), or Value (its {} items)", e.clones_name)
            }
            (Ok(i), _) => i.to_string(),
            (Err(why), _) => format!("({why})"),
        }
    }
}

/// Lines of names and types, the types in one column.
pub(crate) fn write_table(
    f: &mut fmt::Formatter<'_>,
    lines: &[(usize, String, String)],
) -> fmt::Result {
    const WIDEST: usize = 48;
    let width = lines
        .iter()
        .map(|(depth, name, _)| 2 * depth + name.chars().count());
    let width = width.max().unwrap_or(0).min(WIDEST);
    for (depth, name, reads) in lines {
        let name = format!("{}{name}", "  ".repeat(*depth));
        write!(f, "\n  {name:<width$}  {reads}")?;
    }
    Ok(())
}

/// The deepest branch or field printed.
pub(crate) const PRINTED_DEPTH: usize = 64;

/// How deep branches nest: far deeper than the members of any class ROOT
/// splits, and shallow enough that the walks over a tree's branches
/// (resolving, naming, dropping them) fit in a small thread's stack.
/// Building them takes more (8 KiB a level in a debug build): as deep as
/// objects are read (`ReadOptions::deep_threads`).
pub(crate) const MAX_BRANCH_DEPTH: usize = 64;

/// The tree's branches and the types to ask for to read them.
impl fmt::Display for Tree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn lines(branches: &[Branch], depth: usize, out: &mut Vec<(usize, String, String)>) {
            for b in branches {
                out.push((depth, b.unique_name().to_owned(), b.reads_as()));
                if depth < PRINTED_DEPTH {
                    lines(&b.branches, depth + 1, out);
                }
            }
        }
        write!(f, "{}: {} entries", self.name(), self.len())?;
        let mut out = Vec::new();
        lines(&self.inner.branches, 0, &mut out);
        write_table(f, &out)
    }
}

/// What a `TBranchElement` adds: the member it stores and how.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ElementInfo {
    kind: i32,
    id: i32,
    streamer_type: i32,
    class_name: String,
    class_version: i32,
    /// `fCheckSum`: which layout of its class the branch was written with,
    /// when the class has two at its version.
    checksum: Option<u32>,
    /// The element class of a split collection (`fClonesName`).
    clones_name: String,
}

/// The description of a class a branch was written with, by its name,
/// version and checksum, if it has one ([`StreamerSet::read_with`]).
type Infos<'a> = dyn Fn(&str, i32, Said) -> Result<Option<Arc<StreamerInfo>>> + 'a;

/// Why a branch is not read: in words, or the error that says it.
#[derive(Debug)]
enum Unread {
    Why(String),
    Error(Error),
}

impl Clone for Unread {
    fn clone(&self) -> Self {
        match self {
            Self::Why(why) => Self::Why(why.clone()),
            Self::Error(e) => Self::Error(e.replicate()),
        }
    }
}

impl PartialEq for Unread {
    fn eq(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Why(why) => f.write_str(why),
            Self::Error(e) => write!(f, "{e}"),
        }
    }
}

impl From<String> for Unread {
    fn from(why: String) -> Self {
        Self::Why(why)
    }
}

impl ElementInfo {
    /// What says the layout of its class the branch was written with.
    fn said(&self) -> Said {
        self.checksum.map_or(Said::Nothing, Said::Branch)
    }
}

/// A leaf of a leaf list.
#[derive(Clone, Debug, PartialEq)]
enum LeafField {
    /// `len` numbers.
    Values {
        name: String,
        scalar: Scalar,
        len: usize,
    },
    /// `inner` numbers times the value of the earlier leaf `counter`.
    Counted {
        name: String,
        scalar: Scalar,
        inner: usize,
        counter: usize,
    },
    /// `inner` numbers times the value of `counter`, a leaf of another
    /// branch: as many as the entry's length bears out.
    Outside {
        name: String,
        scalar: Scalar,
        inner: usize,
        counter: String,
    },
    /// A C string (`TLeafC`): a length byte (255, then an `i32`), the bytes.
    Text { name: String },
}

/// How the bytes of one entry are decoded, beyond the interpretation.
#[derive(Clone, Debug, PartialEq)]
enum Codec {
    /// The members of an object without its header (an unsplit top-level
    /// object, `fType` 0 with `fID` −1).
    Members {
        class: String,
        version: i16,
        /// What says the layout of the class (the branch's `fCheckSum`).
        said: Said,
    },
    /// The values the interpretation says, after `header` bytes per entry
    /// (10 for `vector<T>`, 6 for `std::string`, 1 for `//[fN]` arrays).
    Plain { header: usize },
    /// An object with its header, by the class's description: a top-level
    /// branch's, which ROOT maps first, at 1.
    Object(String),
    /// The same, a member of a split object (its own branch, unsplit):
    /// ROOT maps the object holding it first, which the entry does not
    /// hold.
    Embedded(String),
    /// An object with its header, behind the name of its class if it says it
    /// (`TLeafObject::fVirtual`): a length byte, the name and a zero.
    Streamed { class: String, named: bool },
    /// A value of a C++ type (STL collections with their header).
    Typed(String),
    /// A pointer: a class tag, then the object.
    Pointer,
    /// The leaves of a leaf list, back to back.
    LeafList(Vec<LeafField>),
    /// A `char*`: an `i32` length, then the bytes.
    CharStar,
    /// `TObject::fBits` of each element of a split collection: a `u32`,
    /// followed by a 2-byte process ID when `kIsReferenced` (`0x10`) is set.
    Bits,
    /// A `//[fN]` array in each element of a split collection: per element,
    /// a 1-byte flag and the values; the counts are in a sibling branch.
    NestedVar { scalar: Scalar, counts: String },
    /// A `T* a; //[n]` member of each element of a split collection: one
    /// header, then each element's objects; the counts are in a sibling
    /// branch.
    NestedLoop {
        element: Box<streamer::StreamerElement>,
        counts: String,
    },
    /// A base of the elements of a split collection: its members, those of
    /// all the elements of an entry one after the other (member by
    /// member); how many elements, its collection's branch says.
    NestedBase {
        class: String,
        version: i16,
        /// What says the layout of the base (`fBaseCheckSum`).
        said: Said,
        counts: String,
    },
    /// A collection or a string, a member of each element of a split
    /// collection: a header, but for `TString`s, then those of the elements
    /// back to back.
    Elements { item: String },
    /// Which branch, of a `TBranchSTL`'s, holds each pointer of an entry:
    /// a header, the number of pointers, a byte, then one byte each, from 1.
    StlIndices,
    /// A member a split object does not split, as the object holds it (an
    /// array of objects, strings or collections).
    Member(Box<streamer::StreamerElement>),
    /// Such a member of each element of a split collection, one after
    /// another (Delphes's `Jet::TrimmedP4[5]`, `TLorentzVector[5]`).
    MemberOfEach(Box<streamer::StreamerElement>),
}

/// A leaf of a branch: the type of its values.
#[derive(Clone, PartialEq, Eq)]
pub struct Leaf {
    name: String,
    title: String,
    class: String,
    len: u32,
    unsigned: bool,
    is_counter: bool,
    /// Objects behind the names of their classes (`fVirtual`).
    named: bool,
    count: Option<String>,
    refs: LeafRefs,
}

/// Where a leaf and its count leaf were read in the tree's key, what
/// `fLeafCount` refers to, which names may not tell; and the branch of the
/// count leaf so found. Bookkeeping, not part of a leaf's value.
#[derive(Clone, Default)]
struct LeafRefs {
    at: Option<u32>,
    count_at: Option<u32>,
    /// The indices down to the branch of the count leaf.
    count_branch: Option<Vec<usize>>,
}

impl PartialEq for LeafRefs {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for LeafRefs {}

// The derived output, without `refs`, which is not part of the value.
#[allow(
    clippy::missing_fields_in_debug,
    reason = "`refs` is bookkeeping, not part of the leaf"
)]
impl fmt::Debug for Leaf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Leaf")
            .field("name", &self.name)
            .field("title", &self.title)
            .field("class", &self.class)
            .field("len", &self.len)
            .field("unsigned", &self.unsigned)
            .field("is_counter", &self.is_counter)
            .field("named", &self.named)
            .field("count", &self.count)
            .finish()
    }
}

/// An object's id in the tree's key, as a reference names it there;
/// bookkeeping, not part of a leaf's value.
#[derive(Clone, Copy, Debug, Default)]
struct Seen(Option<u32>);

impl PartialEq for Seen {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Seen {}

impl Leaf {
    fn from_dyn(obj: &DynObject, index: &ObjectIndex<'_>) -> Result<Self> {
        // `fLeafCount` is a reference to the counting leaf, read before.
        let (count, count_at) = match obj.get("fLeafCount").and_then(|c| index.resolve(c)) {
            Some(c) => (Some(c.str("fName")?.to_owned()), c.id()),
            None => (None, None),
        };
        Ok(Self {
            name: obj.str("fName")?.to_owned(),
            title: obj.str("fTitle")?.to_owned(),
            class: obj.class().to_owned(),
            len: u32::try_from(obj.member("fLen")?).unwrap_or(1).max(1),
            unsigned: obj
                .get("fIsUnsigned")
                .is_some_and(|v| bool::try_from(v).unwrap_or(false)),
            is_counter: obj
                .get("fIsRange")
                .is_some_and(|v| bool::try_from(v).unwrap_or(false)),
            named: obj
                .get("fVirtual")
                .is_some_and(|v| bool::try_from(v).unwrap_or(false)),
            count,
            refs: LeafRefs {
                at: obj.id(),
                count_at,
                count_branch: None,
            },
        })
    }

    /// The leaf's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The leaf's title (`name[count]/T` style).
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The leaf's class (`TLeafF`, `TLeafI`, …).
    pub fn class_name(&self) -> &str {
        &self.class
    }

    /// The name of the leaf holding this leaf's length, for variable-size
    /// arrays.
    pub fn count_leaf(&self) -> Option<&str> {
        self.count.as_deref()
    }

    /// Whether other leaves use this one as their length.
    pub fn is_counter(&self) -> bool {
        self.is_counter
    }

    fn scalar(&self) -> Option<Scalar> {
        let u = self.unsigned;
        Some(match self.class.as_str() {
            "TLeafO" => Scalar::Bool,
            "TLeafB" if u => Scalar::U8,
            "TLeafB" => Scalar::I8,
            "TLeafS" if u => Scalar::U16,
            "TLeafS" => Scalar::I16,
            "TLeafI" if u => Scalar::U32,
            "TLeafI" => Scalar::I32,
            "TLeafL" | "TLeafG" if u => Scalar::U64,
            "TLeafL" | "TLeafG" => Scalar::I64,
            "TLeafF" => Scalar::F32,
            "TLeafD" => Scalar::F64,
            "TLeafF16" => Scalar::Float16(Packing::from_title(&self.title, true)),
            "TLeafD32" => Scalar::Double32(Packing::from_title(&self.title, false)),
            _ => return None,
        })
    }
}

pub(crate) fn i64_array(obj: &DynObject, name: &str) -> Result<Vec<i64>> {
    match obj.get(name) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => (0..a.len())
            .map(|i| {
                match a {
                    Scalars::I32(v) => v.get(i).map(|&x| i64::from(x)),
                    Scalars::I64(v) => v.get(i).copied(),
                    _ => None,
                }
                .ok_or_else(|| Error::malformed(format!("{name} is not an integer array")))
            })
            .collect(),
        Some(v) => Err(v.mismatch("an array")),
    }
}

/// A count that must be there, and not negative.
fn count(obj: &DynObject, name: &str) -> Result<u64> {
    let v = obj.member(name)?;
    let i = stored::whole(v).ok_or_else(|| v.mismatch("an integer"))?;
    u64::try_from(i).map_err(|_| Error::malformed(format!("negative {name} ({i})")))
}

impl Branch {
    /// The branch `obj`, `depth` branches deep; `index` finds the objects of
    /// its tree it refers to, and `seen` holds the ids of the branches built
    /// so far.
    ///
    /// A list of sub-branches may refer to a branch read before (one that
    /// another branch's `fBranchCount2` points to); a damaged one may refer
    /// to a branch that contains it, or to one already listed, which would
    /// recurse forever, or build a branch many times over. Each branch is
    /// built once, and no deeper than [`MAX_BRANCH_DEPTH`]; past the room
    /// of the caller's thread, on a thread of its own if `deep` says so,
    /// else not at all ([`deeper`]).
    fn from_dyn<'o>(
        obj: &'o DynObject,
        index: &ObjectIndex<'o>,
        deep: Deep,
        seen: &mut HashSet<u32>,
        depth: usize,
        parent: &str,
    ) -> Result<Self> {
        let name = obj.str("fName")?.to_owned();
        // The branch's path, as `Branch::path` gives it: an error names the
        // branch that failed once, with the branches it is in.
        let path = if parent.is_empty() {
            name.clone()
        } else {
            format!("{parent}/{name}")
        };
        if let Some(id) = obj.id()
            && !seen.insert(id)
        {
            return Err(Error::malformed(format!(
                "branch `{name}` is listed twice, or inside itself, among the \
                 tree's branches: the file is damaged"
            ))
            .with_context(Context::Column(path)));
        }
        if depth >= MAX_BRANCH_DEPTH {
            return Err(Error::limit_exceeded(format!(
                "branch `{name}` is more than {MAX_BRANCH_DEPTH} branches deep: the \
                 file is damaged"
            ))
            .with_context(Context::Column(path)));
        }
        let mut build = || -> Result<Self> {
            let leaves = stored::resolved(obj, "fLeaves", index)
                .map(|l| Leaf::from_dyn(l, index))
                .collect::<Result<Vec<_>>>()?;
            let branches = stored::resolved(obj, "fBranches", index)
                .map(|b| {
                    deeper(deep, || {
                        Branch::from_dyn(b, index, deep, seen, depth + 1, &path)
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            // A branch made after its tree was filled starts at its first
            // entry, and ends where the tree does.
            let first = count(obj, "fFirstEntry").unwrap_or(0);
            let entries = count(obj, "fEntries")?
                .checked_add(first)
                .ok_or_else(|| Error::malformed("fFirstEntry"))?;
            let baskets = basket_refs(obj, entries)?;
            let element = if obj.class() == "TBranchElement" {
                let int = |n: &str| -> Result<i32> { i32::try_from(obj.member(n)?) };
                Some(ElementInfo {
                    kind: int("fType")?,
                    id: int("fID")?,
                    streamer_type: int("fStreamerType")?,
                    class_name: obj.str("fClassName")?.to_owned(),
                    class_version: int("fClassVersion")?,
                    // A hint: one that is not a checksum is passed over.
                    checksum: obj
                        .get("fCheckSum")
                        .and_then(|sum| u32::try_from(sum).ok())
                        .filter(|&sum| sum != 0),
                    clones_name: obj.str("fClonesName").unwrap_or_default().to_owned(),
                })
            } else {
                None
            };
            Ok(Self {
                name: name.clone(),
                title: obj.str("fTitle")?.to_owned(),
                class: obj.class().to_owned(),
                leaves,
                branches,
                entries,
                baskets,
                tot_bytes: count(obj, "fTotBytes").unwrap_or(0),
                zip_bytes: count(obj, "fZipBytes").unwrap_or(0),
                element,
                object_class: match obj.class() {
                    "TBranchObject" => Some(obj.str("fClassName")?.to_owned()),
                    "TBranchSTL" => Some(obj.str("fContName")?.to_owned()),
                    _ => None,
                },
                file_name: Some(obj.str("fFileName").unwrap_or_default())
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned),
                interpretation: Err(Unread::Why("not resolved".to_owned())),
                codec: Codec::Plain { header: 0 },
                empty_before: false,
                unique: None,
                path: String::new(),
                index: Vec::new(),
                at: Seen(obj.id()),
                // A reference to the branch, read before.
                count2_at: Seen(
                    obj.get("fBranchCount2")
                        .and_then(|c| index.resolve(c))
                        .and_then(DynObject::id),
                ),
            })
        };
        build().map_err(|e| e.with_context(Context::Column(path.clone())))
    }

    /// Works out how to read this branch and its sub-branches.
    fn resolve(&mut self, infos: &Infos<'_>) {
        if self.class == "TBranchSTL" || self.empty_before {
            for b in &mut self.branches {
                b.empty_before = true;
            }
        }
        for b in &mut self.branches {
            b.resolve(infos);
        }
        let resolved = match self.class.as_str() {
            "TBranch" if self.leaves.len() > 1 => self.interpret_leaf_list(),
            "TBranch" => self
                .interpret_leaves()
                .map(|i| (i, Codec::Plain { header: 0 })),
            "TBranchElement" => Err(String::new()),
            // Pointers of several classes, each class in a branch of its own;
            // the entry says which, pointer by pointer (`read_stl`).
            "TBranchSTL" => Ok((
                Interpretation::Objects {
                    class: self.object_class.clone().unwrap_or_default(),
                },
                Codec::StlIndices,
            )),
            "TBranchObject" => self.interpret_object(),
            c => Err(format!("branches of class {c} are not supported yet")),
        };
        let resolved = match self.class.as_str() {
            "TBranchElement" => self.interpret_element(infos),
            _ => resolved.map_err(Unread::Why),
        };
        match resolved {
            Ok((i, codec)) => {
                self.interpretation = Ok(i);
                self.codec = codec;
            }
            Err(why) => self.interpretation = Err(why),
        }
    }

    /// Signed integers read as unsigned when the leaf says so (ROOT stores
    /// `UInt_t` counters as `kCounter`).
    fn signedness(&self, s: Scalar) -> Scalar {
        if !self.leaves.first().is_some_and(|l| l.unsigned) {
            return s;
        }
        match s {
            Scalar::I8 => Scalar::U8,
            Scalar::I16 => Scalar::U16,
            Scalar::I32 => Scalar::U32,
            Scalar::I64 => Scalar::U64,
            s => s,
        }
    }

    fn interpret_element(
        &self,
        infos: &Infos<'_>,
    ) -> core::result::Result<(Interpretation, Codec), Unread> {
        let Some(e) = &self.element else {
            return Err(Unread::Why("missing element information".to_owned()));
        };
        let plain = |header| Codec::Plain { header };
        // A split object has no values of its own: it is read whole, as
        // its records or a `Value`, or by its sub-branches.
        let group = || {
            Err(Unread::Why(format!(
                "`{}` is a split object: read it whole, or its {} sub-branches",
                self.name,
                self.branches.len()
            )))
        };
        // Counters of split TClonesArrays (3) and STL collections (4).
        if matches!(e.kind, 3 | 4) {
            return Ok((Interpretation::Primitive(Scalar::I32), plain(0)));
        }
        if !self.branches.is_empty() {
            return group();
        }
        if e.kind == -1 || e.id < 0 {
            // A whole object per entry (custom streamer, or not split).
            return Ok(whole(
                &e.class_name,
                e.kind == -1,
                e.class_version,
                e.said(),
            ));
        }
        let info = infos(&e.class_name, e.class_version.abs(), e.said())
            .map_err(Unread::Error)?
            .ok_or_else(|| {
                format!(
                    "no description of class {} version {}",
                    e.class_name, e.class_version
                )
            })?;
        let el = self
            .member_in(e, &info)
            .ok_or_else(|| format!("class {} has no member {}", e.class_name, e.id))?;
        Ok(self.interpret_member(e, el)?)
    }

    /// The member of its owner's description this branch holds.
    fn member_in<'i>(
        &self,
        e: &ElementInfo,
        info: &'i StreamerInfo,
    ) -> Option<&'i streamer::StreamerElement> {
        member_named(&self.name, e.id, info)
    }

    /// An object of a class derived from `TObject`, whole (`TBranchObject`).
    fn interpret_object(&self) -> core::result::Result<(Interpretation, Codec), String> {
        let (Some(class), [leaf]) = (&self.object_class, self.leaves.as_slice()) else {
            return Err("an object branch without its class".to_owned());
        };
        // Split (`TTree::BranchOld`): its members are in its sub-branches.
        if !self.branches.is_empty() && self.baskets.is_empty() {
            return Err(format!(
                "`{}` groups {} sub-branches; read them by name",
                self.name,
                self.branches.len()
            ));
        }
        Ok((
            Interpretation::Objects {
                class: class.clone(),
            },
            Codec::Streamed {
                class: class.clone(),
                named: leaf.named,
            },
        ))
    }

    /// A member branch (`fID` ≥ 0): one member per entry (`fType` 0, 1, 2),
    /// or the member of every element of a split collection (31, 41).
    #[expect(clippy::too_many_lines, reason = "one arm per kind of member")]
    fn interpret_member(
        &self,
        e: &ElementInfo,
        el: &streamer::StreamerElement,
    ) -> core::result::Result<(Interpretation, Codec), String> {
        let plain = |header| Codec::Plain { header };
        let in_collection = matches!(e.kind, 31 | 41);
        if let Some(found) = unsplit_member(el, in_collection) {
            return Ok(found);
        }
        let fix = |s: Scalar| self.signedness(s);
        Ok(match (el.kind(), in_collection) {
            // TObject::fBits: a u32, plus a process ID when the object is
            // referenced, in a split object as in a collection.
            (ElementKind::Scalar(_), false) if el.type_code() == 15 => {
                (Interpretation::Primitive(Scalar::U32), Codec::Bits)
            }
            (ElementKind::Scalar(s), false) => (Interpretation::Primitive(fix(*s)), plain(0)),
            // TObject::fBits in a collection: a u32, plus a process ID when
            // the object is referenced.
            (ElementKind::Scalar(_), true) if el.type_code() == 15 => (
                Interpretation::Jagged {
                    scalar: Scalar::U32,
                    inner: 1,
                },
                Codec::Bits,
            ),
            (ElementKind::Scalar(s), true) => (
                Interpretation::Jagged {
                    scalar: fix(*s),
                    inner: 1,
                },
                plain(0),
            ),
            (ElementKind::FixedArray { scalar, len }, collection) => {
                let len = usize::try_from(*len).unwrap_or(1);
                let scalar = fix(*scalar);
                if collection {
                    (Interpretation::Jagged { scalar, inner: len }, plain(0))
                } else {
                    (Interpretation::FixedArray { scalar, len }, plain(0))
                }
            }
            (ElementKind::VarArray { scalar, .. }, false) => (
                Interpretation::Jagged {
                    scalar: fix(*scalar),
                    inner: 1,
                },
                plain(1),
            ),
            (ElementKind::TString, false) => (Interpretation::Strings, plain(0)),
            // A string of a collection's, or behind a pointer (kSTLp, 71),
            // has a header.
            (ElementKind::StdString, false) => (
                Interpretation::Strings,
                plain(
                    if el.type_code() == 300 || matches!(e.streamer_type, 300 | 71) {
                        6
                    } else {
                        0
                    },
                ),
            ),
            (ElementKind::Stl { .. }, false) => whole(&el.read_type(), false, 0, Said::Nothing),
            (ElementKind::Object | ElementKind::ObjectAny | ElementKind::Base { .. }, false) => {
                let class = if matches!(el.kind(), ElementKind::Base { .. }) {
                    el.name()
                } else {
                    el.type_name().trim_end_matches('*').trim()
                };
                (
                    Interpretation::Objects {
                        class: class.to_owned(),
                    },
                    Codec::Embedded(class.to_owned()),
                )
            }
            (ElementKind::ObjectPointer, false) => {
                let class = el.type_name().trim_end_matches('*').trim().to_owned();
                (Interpretation::Objects { class }, Codec::Pointer)
            }
            (ElementKind::CharStar, false) => (Interpretation::Strings, Codec::CharStar),
            (ElementKind::VarArray { scalar, count }, true) => {
                let counts = match self.name.rsplit_once('.') {
                    Some((parent, _)) => format!("{parent}.{count}"),
                    None => count.clone(),
                };
                (
                    Interpretation::Objects {
                        class: format!("{}[{count}] of each item", el.type_name()),
                    },
                    Codec::NestedVar {
                        scalar: fix(*scalar),
                        counts,
                    },
                )
            }
            (ElementKind::Base { .. } | ElementKind::Loop { .. }, true) => {
                self.nested_objects(el)?
            }
            // A collection of enums reads as one of their numbers.
            (ElementKind::Stl { .. } | ElementKind::StdString | ElementKind::TString, true) => (
                Interpretation::Objects {
                    class: format!("{} of each item", el.read_type()),
                },
                Codec::Elements {
                    item: el.read_type(),
                },
            ),
            (kind, _) => {
                return Err(format!(
                    "members of kind {kind:?} in branches of type {} are not supported yet",
                    e.kind
                ));
            }
        })
    }

    /// A base, or a loop member (`T* a; //[n]`), of the elements of a
    /// split collection: their counts are in their collection's branch, or
    /// in a sibling.
    fn nested_objects(
        &self,
        el: &streamer::StreamerElement,
    ) -> core::result::Result<(Interpretation, Codec), String> {
        let parent = self.name.rsplit_once('.').map(|(parent, _)| parent);
        Ok(match el.kind() {
            ElementKind::Base { version } => (
                Interpretation::Objects {
                    class: format!("{} of each item", el.name()),
                },
                Codec::NestedBase {
                    class: el.name().to_owned(),
                    version: i16::try_from(*version).unwrap_or(0),
                    said: el.base_checksum().map_or(Said::Nothing, Said::Base),
                    counts: parent
                        .ok_or_else(|| format!("a base `{}` of no collection", self.name))?
                        .to_owned(),
                },
            ),
            ElementKind::Loop { count } => (
                Interpretation::Objects {
                    class: format!("{}[{count}] of each item", el.type_name()),
                },
                Codec::NestedLoop {
                    element: Box::new(el.clone()),
                    counts: parent.map_or_else(|| count.clone(), |p| format!("{p}.{count}")),
                },
            ),
            kind => return Err(format!("members of kind {kind:?} of each item")),
        })
    }

    /// A leaf list (`x/D:y/I`): the leaves back to back in every entry,
    /// read as one object per entry with a member per leaf. A leaf may be
    /// an array counted by an earlier integer leaf of the list (`n/I:x[n]/F`),
    /// or a C string (`name/C`). Arrays counted by a leaf of another branch
    /// are read too, when the entry's length says how long they are: when
    /// they share one counter, and only numbers follow them.
    fn interpret_leaf_list(&self) -> core::result::Result<(Interpretation, Codec), String> {
        let mut fields: Vec<LeafField> = Vec::with_capacity(self.leaves.len());
        for l in &self.leaves {
            let len = usize::try_from(l.len).unwrap_or(1).max(1);
            let field = match (l.class.as_str(), l.scalar(), &l.count) {
                ("TLeafC", _, _) => LeafField::Text {
                    name: l.name.clone(),
                },
                (_, Some(scalar), None) => LeafField::Values {
                    name: l.name.clone(),
                    scalar,
                    len,
                },
                (_, Some(scalar), Some(count)) => {
                    let counter = fields.iter().position(|f| {
                        matches!(f, LeafField::Values { name, scalar, len: 1 }
                        if name == count && matches!(
                            scalar,
                            Scalar::I8 | Scalar::U8 | Scalar::I16 | Scalar::U16
                                | Scalar::I32 | Scalar::U32 | Scalar::I64 | Scalar::U64
                        ))
                    });
                    match counter {
                        Some(counter) => LeafField::Counted {
                            name: l.name.clone(),
                            scalar,
                            inner: len,
                            counter,
                        },
                        // Counted by a leaf of another branch.
                        None => LeafField::Outside {
                            name: l.name.clone(),
                            scalar,
                            inner: len,
                            counter: count.clone(),
                        },
                    }
                }
                (_, None, _) => {
                    return Err(format!(
                        "leaf lists with a {} leaf ({}) are not supported yet",
                        l.class, l.name
                    ));
                }
            };
            fields.push(field);
        }
        Ok((
            Interpretation::Objects {
                class: self.title.clone(),
            },
            Codec::LeafList(fields),
        ))
    }

    /// Whether this branch only groups sub-branches (a split object or
    /// member): it has no values of its own; read its sub-branches.
    pub fn is_group(&self) -> bool {
        !self.branches.is_empty()
            && self.baskets.is_empty()
            && self
                .element
                .as_ref()
                .is_some_and(|e| !matches!(e.kind, 3 | 4))
    }

    fn interpret_leaves(&self) -> core::result::Result<Interpretation, String> {
        let [leaf] = self.leaves.as_slice() else {
            return Err(format!(
                "branches with {} leaves (leaf lists) are not supported yet",
                self.leaves.len()
            ));
        };
        let len = usize::try_from(leaf.len).unwrap_or(1);
        if leaf.class == "TLeafC" {
            return Ok(Interpretation::Strings);
        }
        let scalar = leaf
            .scalar()
            .ok_or_else(|| format!("leaves of class {} are not supported yet", leaf.class))?;
        Ok(if leaf.count.is_some() {
            Interpretation::Jagged { scalar, inner: len }
        } else if len > 1 {
            Interpretation::FixedArray { scalar, len }
        } else {
            Interpretation::Primitive(scalar)
        })
    }

    /// The branch's name, as ROOT stored it: two branches may have it (see
    /// [`unique_name`](Branch::unique_name)).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The name that reads it: its own, or, when an earlier branch of the
    /// tree has that name, its [path](Branch::path) (`BLM1/TObject`, after
    /// `BLM0`'s `TObject`), or, when a sibling has that path too, its
    /// parent's, its class and its own (`hits.BitsHit::fBits` after
    /// `TObject`'s `hits.fBits`; `p/C::x` for a member `x` of class `C`
    /// under `p`), numbered (`b/fX#2`) if that is taken too. A name with
    /// `/` that is another branch's path gives way to that one. No
    /// two branches share it; it is what listings, reader columns and
    /// `Tree`'s `Display` show.
    pub fn unique_name(&self) -> &str {
        self.unique.as_deref().unwrap_or(&self.name)
    }

    /// Its path from the tree: its parents' names and its own, joined by
    /// `/`, as uproot names it (`ChannelSet/BLM1/TObject`). A path reads
    /// it too, when no sibling has its name.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The branch's title (its leaf list, `x[n]/F`).
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The branch's class (`TBranch`, `TBranchElement`, …).
    pub fn class_name(&self) -> &str {
        &self.class
    }

    /// The leaves.
    pub fn leaves(&self) -> &[Leaf] {
        &self.leaves
    }

    /// The sub-branches.
    pub fn branches(&self) -> &[Branch] {
        &self.branches
    }

    /// The number of entries.
    pub fn len(&self) -> u64 {
        self.entries
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of baskets on disk.
    pub fn num_baskets(&self) -> usize {
        self.baskets.len()
    }

    /// Bytes of the baskets before compression (`fTotBytes`).
    pub fn uncompressed_bytes(&self) -> u64 {
        self.tot_bytes
    }

    /// Bytes of the baskets on disk (`fZipBytes`).
    pub fn compressed_bytes(&self) -> u64 {
        self.zip_bytes
    }

    /// What an entry holds, as the type of a [row](crate::Row)'s field:
    /// [`FieldType::Any`] for an object, or a collection of objects, that
    /// its class describes (ask for a [`Value`], or a type that derives
    /// [`Root`](trait@crate::Root)).
    ///
    /// # Errors
    ///
    /// `Unsupported` for branches this version cannot read, saying why.
    pub fn field_type(&self) -> Result<FieldType> {
        // A split object: put together, a value.
        if self.is_group() {
            return Ok(FieldType::Any);
        }
        let own = self.interpretation()?;
        Ok(match Lists::of(&self.codec) {
            Some(lists) => lists.field_type(),
            None => own.field_type(),
        })
    }

    /// How the values are laid out.
    pub(crate) fn interpretation(&self) -> Result<&Interpretation> {
        self.interpretation.as_ref().map_err(|why| match why {
            Unread::Why(why) => Error::unsupported(why.clone()),
            Unread::Error(e) => e.replicate(),
        })
    }

    /// Whether it holds no entry and no basket (`fEntries` 0, none listed).
    /// In a tree that has entries, that is a branch switched off
    /// (`kDoNotProcess`) when the tree was copied, or one added after it was
    /// filled: ROOT reads nothing of it.
    pub(crate) fn holds_none(&self) -> bool {
        self.entries == 0 && self.baskets.is_empty()
    }

    /// Whether neither it nor any branch in it holds an entry or a basket
    /// (no entries and no basket, at every level): there is nothing of it
    /// to read. In a tree that has entries, it was switched off when the
    /// tree was copied, or added after the tree was filled.
    pub fn holds_no_entries(&self) -> bool {
        self.holds_none() && self.branches.iter().all(Self::holds_no_entries)
    }

    pub(crate) fn readable(&self) -> Vec<&Branch> {
        let mut out: Vec<&Branch> = if self.interpretation.is_ok() {
            vec![self]
        } else {
            Vec::new()
        };
        for b in &self.branches {
            out.extend(b.readable());
        }
        out
    }

    fn has_leaf(&self, leaf: &str) -> bool {
        self.leaves.iter().any(|l| l.name == leaf)
    }

    /// Whether it is a split collection (a `TClonesArray` or a standard
    /// one), its sub-branches the members of its objects.
    fn is_collection(&self) -> bool {
        let kind = self.element.as_ref().map(|e| e.kind);
        matches!(kind, Some(3 | 4))
    }

    /// Whether a leaf of its leaf list is counted by one of another branch.
    fn is_counted_outside(&self) -> bool {
        matches!(&self.codec, Codec::LeafList(fields)
            if fields.iter().any(|f| matches!(f, LeafField::Outside { .. })))
    }

    /// Its baskets that some of `runs` (sorted, disjoint) touch.
    fn touched<'b>(&'b self, runs: &'b [Range<u64>]) -> impl Iterator<Item = &'b BasketRef> {
        self.baskets.iter().filter(|b| {
            runs.get(runs.partition_point(|r| r.end <= b.entries.start))
                .is_some_and(|r| r.start < b.entries.end)
        })
    }
}

impl Tree {
    pub(crate) fn from_dyn(file: File, path: String, obj: &DynObject) -> Result<Self> {
        let tree = if obj.class() == "TTree" {
            obj
        } else {
            obj.base("TTree").ok_or_else(|| {
                Error::class_mismatch(format!("`{path}` is a {}, not a TTree", obj.class()))
            })?
        };
        let entries = count(tree, "fEntries")?;
        // Branches and leaves refer to one another (a leaf to the one that
        // counts it, a branch to its tree's leaves).
        let index = obj.index();
        let mut seen = HashSet::new();
        // One recursion for all the branches, so that the threads building
        // them start count against one limit, the tree's.
        let deep = file.deep();
        let mut branches = deeper(deep, || {
            stored::resolved(tree, "fBranches", &index)
                .map(|b| Branch::from_dyn(b, &index, deep, &mut seen, 0, ""))
                .collect::<Result<Vec<_>>>()
        })
        .context(Context::Key(path.clone()))?;
        let set = file.streamer_set()?;
        let sets = [&*set, streamer::builtin()];
        let infos = |class: &str, version: i32, said: Said| {
            Ok(streamer::read_with(&sets, class, version, said, Fallback::Newest)?.cloned())
        };
        for b in &mut branches {
            b.resolve(&infos);
        }
        let mut said = Vec::new();
        name_branches(&mut branches, &mut said);
        file.add_diagnostics(said);
        let refs = ref_table::RefTable::of(tree, &index, file.deep(), &branches);
        let clusters = clusters(tree, entries, &branches)?;
        let named = |o: &DynObject| o.base("TNamed").unwrap_or(o).clone();
        let aliases = stored::resolved(tree, "fAliases", &index)
            .filter_map(|o| {
                Some((
                    o.str("fName").ok()?.to_owned(),
                    o.str("fTitle").ok()?.to_owned(),
                ))
            })
            .collect();
        let friends = stored::resolved(tree, "fFriends", &index)
            .filter_map(|o| {
                let base = named(o);
                let file = base.str("fTitle").ok().filter(|f| !f.is_empty());
                Some(Friend {
                    name: base.str("fName").ok()?.to_owned(),
                    tree: o.str("fTreeName").ok()?.to_owned(),
                    file: file.map(str::to_owned),
                })
            })
            .collect();
        // An index this version cannot decode is as none: the tree reads.
        let index = match tree.get("fTreeIndex") {
            Some(Value::Opaque { class, bytes }) if class == "TTreeIndex" => {
                TreeIndex::decode(bytes).ok()
            }
            _ => None,
        };
        Ok(Self {
            file,
            kept: None,
            inner: Arc::new(Inner {
                name: tree.str("fName")?.to_owned(),
                title: tree.str("fTitle")?.to_owned(),
                path,
                entries,
                branches,
                clusters,
                aliases,
                friends,
                index,
                refs,
                stats: Stats::default(),
                names: OnceLock::new(),
                beside: Mutex::default(),
                friend_trees: Mutex::default(),
            }),
        })
    }

    /// The same tree, reading through `source` (see `File::with_source`).
    pub(crate) fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            file: self.file.with_source(source),
            kept: self.kept.clone(),
        }
    }

    /// The same tree, to read one of several branches with
    /// (see `File::apart`).
    pub(crate) fn apart(&self, beside: Option<&Beside>) -> Self {
        Self {
            file: self.file.apart(beside),
            ..self.clone()
        }
    }

    /// The same tree, for a reader: what it reads keeps the baskets that
    /// [`next_batch`](Self::next_batch) begins in.
    pub(crate) fn keeping(&self) -> Self {
        Self {
            kept: Some(Kept {
                next: Some(Arc::default()),
                ..Kept::default()
            }),
            ..self.clone()
        }
    }

    /// The same tree, for a batch that begins: with the baskets kept since
    /// the one before began. The `last` keeps none.
    pub(crate) fn next_batch(&self, last: bool) -> Self {
        Self {
            kept: self.kept.as_ref().map(|kept| kept.begin(last)),
            ..self.clone()
        }
    }

    /// Basket `b` of `branch`, if the batch before ended in it.
    fn kept_basket(&self, branch: &Branch, b: &BasketRef) -> Option<Arc<basket::Basket>> {
        let kept = self.kept.as_ref()?.before.get(&branch.index)?;
        (kept.at == *b).then(|| Arc::clone(&kept.basket))
    }

    /// What keeps basket `b` for the next batch, if there is one, and this
    /// batch ends at entry `end`, inside of it. One in the tree object is
    /// in memory already.
    fn keeper(&self, b: &BasketRef, end: u64) -> Option<&Kept> {
        let more = b.entries.end > end && matches!(b.loc, Loc::Disk { .. });
        self.kept
            .as_ref()
            .filter(|kept| more && kept.next.is_some())
    }

    /// The tree's aliases (`TTree::SetAlias`): names, and the formulas they
    /// stand for, as ROOT's `TTreeFormula` reads them. rhizoid does not
    /// evaluate them.
    pub fn aliases(&self) -> impl ExactSizeIterator<Item = (&str, &str)> {
        self.inner
            .aliases
            .iter()
            .map(|(name, formula)| (name.as_str(), formula.as_str()))
    }

    /// The formula an alias stands for.
    pub fn alias(&self, name: &str) -> Option<&str> {
        self.aliases().find_map(|(n, f)| (n == name).then_some(f))
    }

    /// The trees this one names as its friends.
    pub fn friends(&self) -> &[Friend] {
        &self.inner.friends
    }

    /// The tree's index, if it has one: the entry of a run and an event.
    pub fn index(&self) -> Option<&TreeIndex> {
        self.inner.index.as_ref()
    }

    /// Where the baskets of every branch are that have a record of their
    /// own in the tree's file, and how long each record is. The places of
    /// those a branch keeps in another file are places in that file.
    pub(crate) fn basket_records(&self) -> Vec<(FileOffset, u32)> {
        fn gather(branches: &[Branch], out: &mut Vec<(FileOffset, u32)>) {
            for b in branches {
                if b.file_name.is_none() {
                    out.extend(b.baskets.iter().filter_map(|k| match k.loc {
                        Loc::Disk { seek, bytes } => Some((seek, bytes)),
                        Loc::Embedded(_) => None,
                    }));
                }
                gather(&b.branches, out);
            }
        }
        let mut out = Vec::new();
        gather(&self.inner.branches, &mut out);
        out
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// The byte ranges reading `branch` over `runs` fetches: the baskets
    /// that some run touches, its own and those of the branches its reading
    /// reads, but those kept from the batch before. With `whole`, it is read
    /// as the objects its sub-branches make. None, when that is refused.
    pub(crate) fn plan(
        &self,
        branch: &Branch,
        whole: bool,
        runs: &[Range<u64>],
    ) -> Vec<Range<FileOffset>> {
        let mut out = Vec::new();
        for need in self.reads(branch, whole, runs) {
            let disk = |k: &BasketRef| match k.loc {
                _ if self.kept_basket(need.branch, k).is_some() => None,
                Loc::Disk { seek, bytes } => Some(seek..seek.checked_add(u64::from(bytes))?),
                Loc::Embedded(_) => None,
            };
            // Those in another file are read from it, when they are.
            if need.branch.file_name.is_some() {
                continue;
            }
            if need.more.is_empty() {
                out.extend(need.branch.touched(runs).filter_map(disk));
                continue;
            }
            let mut over = need.more;
            if need.read {
                over.extend_from_slice(runs);
            }
            let over = union(over);
            out.extend(need.branch.touched(&over).filter_map(disk));
        }
        out
    }

    /// The branches reading `branch` over `runs` reads, and over what:
    /// itself, those that count its values, and, of one read `whole`, its
    /// members, as [`read_objects`](Self::read_objects) puts them together.
    /// None, when it is refused before anything is read
    /// ([`check_whole`](Self::check_whole)).
    fn reads<'t>(&'t self, branch: &'t Branch, whole: bool, runs: &[Range<u64>]) -> Vec<Need<'t>> {
        let made = branch.class == "TBranchSTL"
            || (whole && (branch.is_collection() || branch.is_group()));
        if made
            && let Ok(set) = self.file.streamer_set()
            && self.check_whole(branch, runs, &set).is_err()
        {
            return Vec::new();
        }
        // Each once, however many it counts.
        let mut out = HashMap::new();
        let need = |branch| Need {
            branch,
            read: false,
            more: Vec::new(),
        };
        let mut seen = HashSet::new();
        let mut left = vec![(branch, whole)];
        while let Some((branch, whole)) = left.pop() {
            if !seen.insert((core::ptr::from_ref(branch), whole)) {
                continue;
            }
            let at = core::ptr::from_ref(branch);
            out.entry(at).or_insert_with(|| need(branch)).read = true;
            let collection = branch.is_collection();
            if branch.class == "TBranchSTL" {
                left.extend(branch.branches.iter().map(|b| (b, true)));
            } else if whole && (collection || branch.is_group()) {
                // Those of a collection's objects are read as they are.
                left.extend(branch.branches.iter().map(|b| (b, !collection)));
            }
            match &branch.codec {
                Codec::NestedVar { counts, .. } | Codec::NestedLoop { counts, .. } => {
                    left.extend(self.element_counter(counts).ok().map(|b| (b, false)));
                }
                Codec::NestedBase { counts, .. } => {
                    left.extend(self.entry_counter(counts).ok().map(|b| (b, false)));
                }
                // Whether the baskets have offsets, only they say.
                Codec::Plain { .. } => {
                    if let Ok(Some(counter)) = self.offsets_counter(branch) {
                        // One that was kept has them.
                        let new = |k: &&BasketRef| self.kept_basket(branch, k).is_none();
                        let new: Vec<_> = branch
                            .touched(runs)
                            .filter(new)
                            .map(|k| k.entries.clone())
                            .collect();
                        if !new.is_empty() {
                            let at = core::ptr::from_ref(counter);
                            let need = out.entry(at).or_insert_with(|| need(counter));
                            need.more.extend(new);
                        }
                    }
                }
                Codec::LeafList(fields) => {
                    left.extend(fields.iter().filter_map(|f| match f {
                        LeafField::Outside { counter, .. } => {
                            Some((self.counter(branch, counter)?, false))
                        }
                        _ => None,
                    }));
                }
                _ => {}
            }
        }
        out.into_values().collect()
    }

    /// The tree's name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The tree's title.
    pub fn title(&self) -> &str {
        &self.inner.title
    }

    /// The number of entries.
    pub fn len(&self) -> u64 {
        self.inner.entries
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The top-level branches.
    pub fn branches(&self) -> &[Branch] {
        &self.inner.branches
    }

    /// Every branch that can be read, at every level, in tree order. Of a
    /// tree that has entries, those that hold none of them
    /// ([`Tree::holds_none_of`]: switched off when the tree was copied,
    /// or added after it was filled) are left out: read alone, such a
    /// branch reads only an empty selection.
    pub fn readable_branches(&self) -> Vec<&Branch> {
        self.inner
            .branches
            .iter()
            .flat_map(Branch::readable)
            .filter(|b| !self.holds_none_of(b))
            .collect()
    }

    /// A branch by name, searched at every level, or by path, as uproot
    /// finds it.
    ///
    /// - A name without `/` is the first branch of the name found looking
    ///   among a branch's sub-branches before theirs, top level first (as
    ///   uproot does, and ROOT's `TTree::GetBranch` of the top level); or
    ///   the branch whose [`unique_name`](Branch::unique_name) it is
    ///   (`hits.BitsHit::fBits`).
    /// - A name with `/` is first a [path](Branch::path), the names from the
    ///   tree down joined by `/` (`ChannelSet/BLM1/TObject`); then a unique
    ///   name (`p/C::x`, `b/fX#2`); then, as uproot reads it, names each
    ///   found within the one before at any depth (`BLM1/TObject`).
    /// - After a leading `/`, the first name is of the top level alone.
    ///
    /// Each branch's unique name finds it, and so does its path, unless two
    /// siblings share it.
    pub fn find_branch(&self, name: &str) -> Option<&Branch> {
        let top = self.inner.branches.as_slice();
        let names = self.names();
        let (top_only, name) = match name.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, name),
        };
        let at = if name.contains('/') {
            names.paths.get(name).or_else(|| names.unique.get(name))
        } else if top_only {
            return top.iter().find(|b| b.name == name);
        } else {
            names.unique.get(name)
        };
        if let Some(at) = at {
            return branch_at(top, at);
        }
        // As uproot: each name within the one before, at any depth.
        let mut scope = top;
        let mut found = None;
        for (i, piece) in name.split('/').filter(|p| !p.is_empty()).enumerate() {
            let b = if i == 0 && top_only {
                scope.iter().find(|b| b.name == piece)?
            } else {
                lookup_order(scope)
                    .iter()
                    .filter_map(|at| branch_at(scope, at))
                    .find(|b| b.name == piece)?
            };
            scope = &b.branches;
            found = Some(b);
        }
        found
    }

    /// The branch that counts each of these columns, of those that are lists
    /// of numbers behind a counter (`Muon_pt[nMuon]/F`): pairs of the column
    /// and its counter, what [`TreeOptions::counters`] takes to write them
    /// as they are here.
    ///
    /// ```
    /// use rhizoid_io::{File, ReadOptions};
    /// # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
    /// let tree = File::open(path, ReadOptions::new())?.tree("events")?;
    /// let counters = tree.counters(["f32", "jet_pt"])?;
    /// assert_eq!(counters, [("jet_pt".to_owned(), "njet_pt".to_owned())]);
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// A counter that shares its branch with other leaves (`n/I:x/F`) goes
    /// by its leaf's name. The lists of a `std::vector` branch have none.
    ///
    /// # Errors
    ///
    /// `NotFound` for a column the tree does not have.
    pub fn counters<N: AsRef<str>>(
        &self,
        columns: impl IntoIterator<Item = N>,
    ) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for name in columns {
            let name = name.as_ref();
            let branch = self.branch_or_err(name)?;
            let Some(leaf) = branch.leaves.first().and_then(Leaf::count_leaf) else {
                continue;
            };
            // What is not a list of numbers is not written behind a counter.
            if !branch.field_type().is_ok_and(|ty| write::is_counted(&ty)) {
                continue;
            }
            let counter = match self.counter(branch, leaf) {
                Some(b) if b.leaves.len() == 1 => b.unique_name(),
                _ => leaf,
            };
            out.push((name.to_owned(), counter.to_owned()));
        }
        Ok(out)
    }

    /// The entry ranges of the clusters: reading whole clusters reads whole
    /// baskets.
    pub fn clusters(&self) -> &[Range<u64>] {
        &self.inner.clusters
    }

    /// What reading through this handle has cost so far.
    pub fn read_stats(&self) -> ReadStats {
        let s = &self.inner.stats;
        ReadStats {
            requests: s.requests.load(Ordering::Relaxed),
            baskets: s.baskets.load(Ordering::Relaxed),
            bytes_read: s.bytes_read.load(Ordering::Relaxed),
            bytes_decompressed: s.bytes_decompressed.load(Ordering::Relaxed),
        }
    }

    /// Counts `n` calls to the source.
    pub(crate) fn count_requests(&self, n: u64) {
        self.inner.stats.requests.fetch_add(n, Ordering::Relaxed);
    }

    /// Where each name is, found at the first look.
    fn names(&self) -> &Names {
        let top = self.inner.branches.as_slice();
        self.inner.names.get_or_init(|| Names::of(top))
    }

    /// The branch of the leaf `count` that counts `reading`'s leaves (see
    /// [`Names::counter`]).
    fn counter(&self, reading: &Branch, count: &str) -> Option<&Branch> {
        self.names().counter(&self.inner.branches, reading, count)
    }

    pub(crate) fn branch_or_err(&self, name: &str) -> Result<&Branch> {
        self.find_branch(name).ok_or_else(|| self.no_branch(name))
    }

    /// The error for a branch that is not there, with those there are.
    fn no_branch(&self, name: &str) -> Error {
        fn names<'b>(branches: &'b [Branch], out: &mut Vec<&'b str>) {
            for b in branches {
                out.push(b.unique_name());
                names(&b.branches, out);
            }
        }
        let mut there = Vec::new();
        names(&self.inner.branches, &mut there);
        Error::not_found(format!(
            "tree `{}` has no branch `{name}`{}",
            self.inner.path,
            instead(name, there)
        ))
    }

    /// Reads a branch over a selection of entries (`..`, `0..1000`, an
    /// [`EntrySelection`]), without naming its type. `name` is a branch's
    /// name, its [`unique_name`](Branch::unique_name) or its
    /// [`path`](Branch::path) (see [`Tree::find_branch`]).
    ///
    /// # Errors
    ///
    /// As [`Tree::column`], plus `InvalidInput` for a selection outside the
    /// branch, and read, decompression and format errors. A branch that
    /// holds none of its tree's entries ([`Tree::holds_none_of`]:
    /// switched off when the tree was copied, or added after it was filled)
    /// reads only an empty selection; in a split object or collection read
    /// whole, its member is left out of the objects, with a diagnostic.
    pub fn read(&self, name: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        let branch = self.branch_or_err(name)?;
        let runs = self.runs(branch, &selection.into())?;
        if self.reads_whole(name) {
            return self.read_objects(name, false, &runs);
        }
        self.read_runs(branch, &runs)
    }

    /// Whether a name is of a split object, which reads whole by it: its
    /// records, or a `Value` each.
    pub(crate) fn reads_whole(&self, name: &str) -> bool {
        self.find_branch(name).is_some_and(Branch::is_group)
    }

    /// The tree's path in the file.
    pub(crate) fn path(&self) -> &str {
        &self.inner.path
    }

    /// The entries of a branch selected.
    pub(crate) fn runs(
        &self,
        branch: &Branch,
        selection: &EntrySelection,
    ) -> Result<Vec<Range<u64>>> {
        let context = |e: Error| {
            e.with_context(Context::Column(branch.unique_name().to_owned()))
                .with_context(Context::Key(self.inner.path.clone()))
        };
        let resolved = selection.resolve(branch.entries);
        if resolved.is_ok() || !self.holds_none_of(branch) {
            return resolved.map_err(context);
        }
        // Of the tree's entries, which the branch does not have (`..` of it
        // is none): only an empty selection (`5..` of 5) reads, and any
        // other says why not.
        let runs = selection.resolve(self.len()).map_err(context)?;
        if !runs.is_empty() {
            return Err(self.none_held(branch));
        }
        Ok(Vec::new())
    }

    /// Whether a branch holds none of the tree's entries, of which it has
    /// some: no entry and no basket ([`Branch::holds_no_entries`]), as a
    /// branch switched off (`kDoNotProcess`) when the tree was copied, or
    /// one added after the tree was filled. ROOT reads nothing of it.
    /// [`Tree::readable_branches`] and readers leave such branches out;
    /// [`Tree::read`] reads only an empty selection of one, and leaves it
    /// out of the objects it is a member of. Of a tree of no entries, no
    /// branch is such.
    pub fn holds_none_of(&self, branch: &Branch) -> bool {
        branch.holds_none() && !self.is_empty()
    }

    /// The error for entries of a branch that holds none of the tree's: one
    /// for every way of reading it.
    pub(crate) fn none_held(&self, branch: &Branch) -> Error {
        Error::invalid_input(format!(
            "the branch holds none of the tree's {} entries (switched off when the tree \
             was copied, or added after it was filled); only an empty selection can be read",
            self.len()
        ))
        .with_context(Context::Column(branch.unique_name().to_owned()))
        .with_context(Context::Key(self.inner.path.clone()))
    }

    /// Empty entries before a branch's first basket: nothing read bears
    /// them out, so they count against the read budget.
    fn empty_within_budget(&self, before: u64, branch: &Branch) -> Result<()> {
        let bytes = before.saturating_mul(size_of::<Value>() as u64);
        if bytes > self.file.read_budget() {
            return Err(Error::limit_exceeded(format!(
                "{before} entries before the first basket of `{}`",
                branch.name
            )));
        }
        Ok(())
    }

    /// Reads the entries of `runs` (sorted, disjoint, within the branch):
    /// only the baskets some run touches are fetched.
    pub(crate) fn read_runs(&self, branch: &Branch, runs: &[Range<u64>]) -> Result<Column> {
        if self.holds_none_of(branch) && !runs.is_empty() {
            return Err(self.none_held(branch));
        }
        // Nothing to decode: a branch of no entries reads as empty, whether
        // or not its type can be read (as uproot reads KM3NeT's empty
        // `JDAQSuperFrame.buffer`, of a class with a hand-written streamer).
        if branch.holds_no_entries() && runs.is_empty() && branch.interpretation.is_err() {
            return Ok(Column::Objects(Vec::new()));
        }
        if branch.class == "TBranchSTL" {
            return self.read_stl(branch, runs);
        }
        if let Some(first) = branch.baskets.first().map(|b| b.entries.start)
            && branch.empty_before
            && runs.first().is_some_and(|r| r.start < first)
        {
            let before: u64 = runs
                .iter()
                .map(|r| r.end.min(first).saturating_sub(r.start))
                .sum();
            let after: Vec<Range<u64>> = runs
                .iter()
                .filter(|r| r.end > first)
                .map(|r| r.start.max(first)..r.end)
                .collect();
            self.empty_within_budget(before, branch)?;
            let read = self.read_runs(branch, &after)?;
            return empty_first(read, usize::try_from(before).unwrap_or(usize::MAX));
        }
        if let Some(lists) = Lists::of(&branch.codec) {
            match self.read_as(branch, runs, Some(lists)) {
                // What is not as ROOT writes it is decoded value by value,
                // which says what is wrong with it, or keeps it as it is.
                Err(e) if matches!(e.kind(), ErrorKind::Malformed | ErrorKind::UnexpectedEof) => {}
                read => return read,
            }
        }
        self.read_as(branch, runs, None)
    }

    fn read_as(
        &self,
        branch: &Branch,
        runs: &[Range<u64>],
        lists: Option<Lists>,
    ) -> Result<Column> {
        let interp = branch.interpretation()?.clone();
        let read = || -> Result<Column> {
            let wanted = runs.iter().fold(0_usize, |n, r| {
                n.saturating_add(usize::try_from(r.end - r.start).unwrap_or(usize::MAX))
            });
            // The baskets follow one another: what is in none of them is
            // before the first or after the last.
            if let (Some(first), Some(last)) = (runs.first(), runs.last()) {
                let held = branch
                    .baskets
                    .first()
                    .zip(branch.baskets.last())
                    .map_or(0..0, |(a, b)| a.entries.start..b.entries.end);
                let missing = if first.start < held.start {
                    Some(first.start..held.start)
                } else if last.end > held.end {
                    Some(held.end..last.end)
                } else {
                    None
                };
                if let Some(missing) = missing {
                    return Err(Error::malformed(format!(
                        "entries {}..{} are in no basket",
                        missing.start, missing.end
                    )));
                }
            }
            let baskets: Vec<&BasketRef> = branch.touched(runs).collect();
            let baskets = self.fetch(&self.file_of(branch)?, branch, &baskets)?;
            let mut cx = DecodeCx {
                set: if matches!(
                    branch.codec,
                    Codec::Plain { .. } | Codec::CharStar | Codec::Bits
                ) {
                    Arc::new(StreamerSet::default())
                } else {
                    self.file.streamer_set()?
                },
                decoders: self.file.decoders(),
                on_mismatch: self.file.on_mismatch(),
                deep: self.file.deep(),
                diagnostics: Vec::new(),
                counts: VecDeque::new(),
                outside: HashMap::new(),
                left: self.file.read_budget(),
                names: HashSet::new(),
            };
            self.counts_for(branch, runs, &mut cx)?;
            let mut out = Builder::new(&interp, &branch.codec, cx);
            if let Some(lists) = lists {
                out.kind = Kind::Lists(lists);
            }
            let bytes = baskets.iter().map(|(_, stored)| match stored {
                Stored::Kept(basket) => basket.uncompressed,
                Stored::Record(record) => {
                    let len = record.as_ref().map_or(0, bytes::Bytes::len);
                    len.saturating_mul(MAX_EXPANSION)
                }
            });
            out.expected = Some(Expected {
                entries: wanted,
                bytes: bytes.fold(0, usize::saturating_add),
            });
            // Decompressed a window at a time, in parallel with the
            // `rayon` feature; their values taken in order, so that of
            // damaged baskets the first is found.
            let end = runs.last().map_or(0, |r| r.end);
            let mut rest = baskets.into_iter().peekable();
            while rest.peek().is_some() {
                let (window, _room) = self.decode_window(&mut rest)?;
                for (b, decoded) in window {
                    let keeper = self.keeper(b, end);
                    let kept = keeper.is_some();
                    let basket = self.whole_basket(branch, &interp, b, decoded?, kept)?;
                    let pushed = out.push(&basket, &b.entries, runs);
                    match b.loc {
                        Loc::Disk { seek, .. } => pushed.context(Context::Offset(seek))?,
                        Loc::Embedded(_) => pushed?,
                    }
                    if let Some(keeper) = keeper {
                        keeper.keep(&branch.index, b, basket, self.file.max_object_bytes());
                    }
                }
            }
            let (column, diagnostics) = out.finish();
            self.file.add_diagnostics(diagnostics);
            if column.len() != wanted {
                return Err(Error::malformed(format!(
                    "{} entries read of {wanted}",
                    column.len()
                )));
            }
            Ok(column)
        };
        read().map_err(|e| {
            e.with_context(Context::Column(branch.unique_name().to_owned()))
                .with_context(Context::Key(self.inner.path.clone()))
        })
    }

    /// What counts a branch's values that other branches hold, over `runs`.
    fn counts_for(&self, branch: &Branch, runs: &[Range<u64>], cx: &mut DecodeCx) -> Result<()> {
        match &branch.codec {
            Codec::NestedVar { counts, .. } | Codec::NestedLoop { counts, .. } => {
                cx.counts = self.element_counts(counts, runs)?;
            }
            Codec::NestedBase { counts, .. } => cx.counts = self.entry_counts(counts, runs)?,
            Codec::LeafList(fields) => {
                for f in fields {
                    if let LeafField::Outside { counter, .. } = f
                        && !cx.outside.contains_key(counter)
                        && let Some(counts) = self.leaf_counts(branch, counter, runs)?
                    {
                        cx.outside.insert(counter.clone(), counts);
                    }
                }
                // What no branch holds is worked out from the entry's
                // length: only if nothing else in the rest of it varies.
                let unknown = fields.iter().position(|f| {
                    matches!(f, LeafField::Outside { counter, .. } if !cx.outside.contains_key(counter))
                });
                if let Some(first) = unknown
                    && let Some(LeafField::Outside { counter, name, .. }) = fields.get(first)
                {
                    let fits = fields
                        .get(first..)
                        .unwrap_or_default()
                        .iter()
                        .all(|f| match f {
                            LeafField::Values { .. } => true,
                            LeafField::Outside { counter: c, .. } => c == counter,
                            LeafField::Counted { .. } | LeafField::Text { .. } => false,
                        });
                    if !fits {
                        return Err(Error::unsupported(format!(
                            "leaf {name} of a leaf list is counted by {counter}, which no other \
                             branch has a leaf of, and other leaves of variable size follow it"
                        )));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// What leaf `name` holds over `runs`, as counts: those of the branch
    /// [`counter`](Self::counter) finds. `None` if there is none.
    fn leaf_counts(
        &self,
        reading: &Branch,
        name: &str,
        runs: &[Range<u64>],
    ) -> Result<Option<VecDeque<usize>>> {
        let bad = || Error::malformed(format!("bad count in `{name}`"));
        let Some(owner) = self.counter(reading, name) else {
            return Ok(None);
        };
        let count = |v: Option<i64>| v.and_then(|n| usize::try_from(n).ok()).ok_or_else(bad);
        Ok(Some(match self.read_runs(owner, runs)? {
            Column::Values(values) => (0..values.len())
                .map(|i| count(values.get(i).and_then(|v| v.as_i64())))
                .collect::<Result<_>>()?,
            Column::Objects(lists) => lists
                .iter()
                .map(|v| {
                    count(
                        v.as_object()
                            .and_then(|o| o.get(name))
                            .and_then(Value::as_i64),
                    )
                })
                .collect::<Result<_>>()?,
            _ => return Err(bad()),
        }))
    }

    /// The branch `name`, which counts the values of another, if it `is` of
    /// what counts are. Any other may, in a damaged file, be counted by the
    /// branch it counts, or by itself, and be read without end.
    fn counting(&self, name: &str, is: fn(&Interpretation) -> bool, what: &str) -> Result<&Branch> {
        let branch = self
            .find_branch(name)
            .ok_or_else(|| Error::malformed(format!("no count branch `{name}`")))?;
        if !is(branch.interpretation()?) {
            return Err(Error::malformed(format!("count branch `{name}` {what}")));
        }
        Ok(branch)
    }

    /// The branch `name` of how many elements a split collection has.
    fn entry_counter(&self, name: &str) -> Result<&Branch> {
        self.counting(name, is_number, "is not a number an entry")
    }

    /// The branch `name` of a number for each element of a split collection.
    fn element_counter(&self, name: &str) -> Result<&Branch> {
        let jagged = |i: &Interpretation| matches!(i, Interpretation::Jagged { .. });
        self.counting(name, jagged, "is not jagged")
    }

    /// The branch that says the offsets of the entries of `branch`, one of
    /// [`Codec::Plain`], in its baskets without them: that of its count leaf. `None` if its entries
    /// are not arrays counted by a leaf.
    fn offsets_counter(&self, branch: &Branch) -> Result<Option<&Branch>> {
        if !matches!(branch.interpretation, Ok(Interpretation::Jagged { .. })) {
            return Ok(None);
        }
        let Some(count) = branch.leaves.first().and_then(|l| l.count.as_deref()) else {
            return Ok(None);
        };
        let counter = self.counter(branch, count).ok_or_else(|| {
            Error::malformed(format!("no branch holds the counter leaf `{count}`"))
        })?;
        // One that is itself counted would be read without end.
        if !is_number(counter.interpretation()?) {
            return Err(Error::malformed(format!(
                "`{}`, which holds the counter leaf `{count}`, is not a number an entry",
                counter.unique_name()
            )));
        }
        Ok(Some(counter))
    }

    /// How many elements the split collection of branch `name` has in
    /// each entry over `runs`, each alone.
    fn entry_counts(&self, name: &str, runs: &[Range<u64>]) -> Result<VecDeque<Vec<usize>>> {
        let branch = self.entry_counter(name)?;
        let Column::Values(values) = self.read_runs(branch, runs)? else {
            return Err(Error::malformed(format!("`{name}` holds no counts")));
        };
        (0..values.len())
            .map(|i| {
                values
                    .get(i)
                    .and_then(|v| v.as_i64())
                    .and_then(|n| usize::try_from(n).ok())
                    .map(|n| vec![n])
                    .ok_or_else(|| Error::malformed(format!("bad count in `{name}`")))
            })
            .collect()
    }

    /// The per-element counts of a split collection, entry by entry, from
    /// the branch `name` (a jagged column of integers).
    fn element_counts(&self, name: &str, runs: &[Range<u64>]) -> Result<VecDeque<Vec<usize>>> {
        let branch = self.element_counter(name)?;
        let Column::Jagged { offsets, values } = self.read_runs(branch, runs)? else {
            return Err(Error::malformed(format!(
                "count branch `{name}` is not jagged"
            )));
        };
        offsets
            .windows(2)
            .map(|w| {
                (w[0]..w[1])
                    .map(|i| {
                        values
                            .get(i)
                            .and_then(|v| v.as_i64())
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or_else(|| Error::malformed(format!("bad count in `{name}`")))
                    })
                    .collect()
            })
            .collect()
    }
}

/// A branch that a read reads, and over what.
struct Need<'t> {
    branch: &'t Branch,
    /// Over the entries the read is of.
    read: bool,
    /// Over these too: the whole baskets of those whose values it counts.
    more: Vec<Range<u64>>,
}

/// The entries in any of `runs`, sorted and disjoint.
pub(crate) fn union(mut runs: Vec<Range<u64>>) -> Vec<Range<u64>> {
    runs.sort_unstable_by_key(|r| r.start);
    runs.dedup_by(|next, run| {
        let meet = next.start <= run.end;
        if meet {
            run.end = run.end.max(next.end);
        }
        meet
    });
    runs
}

/// Whether a column of it is of a number an entry, which no other counts.
fn is_number(i: &Interpretation) -> bool {
    matches!(
        i,
        Interpretation::Primitive(_) | Interpretation::FixedArray { .. }
    )
}

/// What a basket is decoded from.
enum Stored {
    /// Nothing: the batch before did.
    Kept(Arc<basket::Basket>),
    /// Its record; `None` for one in the tree object, or that the source did
    /// not give.
    Record(Option<bytes::Bytes>),
}

/// A basket decoded.
enum DecodedBasket {
    /// As it is stored: entries without offsets have none yet. And whether
    /// its bytes are a part of what the source gave, not its own.
    New(basket::Basket, bool),
    Kept(Arc<basket::Basket>),
}

type DecodedJob<'b> = (&'b BasketRef, Result<DecodedBasket>);

impl Tree {
    /// The file a branch's baskets are in: the tree's, or another.
    fn file_of(&self, branch: &Branch) -> Result<File> {
        match &branch.file_name {
            Some(name) => self
                .beside(name)
                .context(Context::Column(branch.unique_name().to_owned())),
            None => Ok(self.file.clone()),
        }
    }

    /// The tree's friend at `at` in [`friends`](Self::friends), opened
    /// once: in the tree's file, or in the file it names, opened as the
    /// files of baskets are ([`OtherFiles`](crate::OtherFiles)).
    pub(crate) fn friend_tree(&self, at: usize) -> Result<Tree> {
        let mut opened = self
            .inner
            .friend_trees
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(tree) = opened.get(&at) {
            return Ok(tree.clone());
        }
        let Some(friend) = self.inner.friends.get(at) else {
            return Err(Error::invalid_input(format!(
                "the tree has {} friends, and no friend {at}",
                self.inner.friends.len()
            )));
        };
        let tree = match friend.file() {
            Some(name) => self.beside(name)?,
            None => self.file.clone(),
        }
        .tree(friend.tree())?;
        opened.insert(at, tree.clone());
        Ok(tree)
    }

    /// The file `name` that a branch keeps its baskets in, or a friend is
    /// in, opened once.
    fn beside(&self, name: &str) -> Result<File> {
        let mut opened = self
            .inner
            .beside
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = opened.get(name) {
            return Ok(file.clone());
        }
        let file = self.file.beside(name)?;
        opened.insert(name.to_owned(), file.clone());
        Ok(file)
    }

    /// Fetches the records of the baskets of `branch` that are on disk, and
    /// were not kept, in one vector read. They are decoded a window at a time
    /// ([`decode_window`](Self::decode_window)), so that no more decompressed
    /// bytes are alive at once than the largest basket allowed, those of the
    /// columns read at the same time included.
    fn fetch<'b>(
        &self,
        file: &File,
        branch: &Branch,
        baskets: &[&'b BasketRef],
    ) -> Result<Vec<(&'b BasketRef, Stored)>> {
        let kept: Vec<_> = baskets
            .iter()
            .map(|b| self.kept_basket(branch, b))
            .collect();
        let ranges: Vec<Range<FileOffset>> = baskets
            .iter()
            .zip(&kept)
            .filter_map(|(b, kept)| match b.loc {
                Loc::Disk { seek, bytes } if kept.is_none() => Some(
                    seek.checked_add(u64::from(bytes))
                        .map(|e| seek..e)
                        .ok_or_else(|| Error::malformed("basket position overflows")),
                ),
                _ => None,
            })
            .collect::<Result<_>>()?;
        let records = if ranges.is_empty() {
            Vec::new()
        } else {
            if !file.is_prefetched() {
                self.count_requests(1);
            }
            file.source().read_ranges(&ranges)?
        };
        let mut records = records.into_iter();
        let stored = |(b, kept): (&&'b BasketRef, Option<_>)| {
            let stored = match (kept, &b.loc) {
                (Some(kept), _) => Stored::Kept(kept),
                (None, Loc::Disk { .. }) => Stored::Record(records.next()),
                (None, Loc::Embedded(_)) => Stored::Record(None),
            };
            (*b, stored)
        };
        Ok(baskets.iter().zip(kept).map(stored).collect())
    }

    /// Decodes the next baskets of `rest`: as many as
    /// [`par_window`](File::par_window) says, of no more than the largest
    /// object together (but always one), so that no more is held
    /// decompressed than one basket could be. In parallel with the `rayon`
    /// feature, if any is compressed (those stored as they are only take a
    /// copy, not worth waking threads for). With the room they take beside
    /// the columns read at the same time, to be held while they are.
    fn decode_window<'b>(
        &self,
        rest: &mut Peekable<impl Iterator<Item = (&'b BasketRef, Stored)>>,
    ) -> Result<(Vec<DecodedJob<'b>>, Option<Room>)> {
        let (most, limit) = (self.file.par_window(), self.file.max_object_bytes());
        let mut held = 0_u64;
        let mut jobs = Vec::new();
        while jobs.len() < most {
            // The first always: every window takes one, and the reading ends.
            let next = rest.next_if(|(_, stored)| {
                // What it holds decompressed, by its record's key.
                held = held.saturating_add(match stored {
                    Stored::Record(Some(record)) => basket::declared_len(record),
                    _ => 0,
                });
                jobs.is_empty() || held <= limit
            });
            let Some(next) = next else { break };
            jobs.push(next);
        }
        let room = self.file.room(held)?;
        let compressed = |stored: &Stored| {
            let Stored::Record(Some(record)) = stored else {
                return false;
            };
            basket::is_compressed(record)
        };
        let decode = |(b, stored): &(&BasketRef, Stored)| match stored {
            Stored::Kept(basket) => Ok(DecodedBasket::Kept(Arc::clone(basket))),
            Stored::Record(record) => {
                let basket = self.decode_record(b, record.as_ref())?;
                Ok(DecodedBasket::New(basket, !compressed(stored)))
            }
        };
        let decoded = if jobs.iter().any(|(_, stored)| compressed(stored)) {
            self.file.par_map(&jobs, decode)
        } else {
            jobs.iter().map(decode).collect()
        };
        let window = jobs.into_iter().map(|(b, _)| b).zip(decoded).collect();
        Ok((window, room))
    }

    /// Decodes basket `b`, from `record` when it is on disk.
    fn decode_record(
        &self,
        b: &BasketRef,
        record: Option<&bytes::Bytes>,
    ) -> Result<basket::Basket> {
        let stats = &self.inner.stats;
        let basket = match (&b.loc, record) {
            (Loc::Disk { seek, .. }, Some(record)) => {
                stats.baskets.fetch_add(1, Ordering::Relaxed);
                stats.bytes_read.fetch_add(
                    u64::try_from(record.len()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                let basket = basket::decode(record, self.file.max_object_bytes())
                    .context(Context::Offset(*seek))?;
                stats.bytes_decompressed.fetch_add(
                    u64::try_from(basket.uncompressed).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                basket
            }
            (Loc::Embedded(basket), _) => basket::Basket::clone(basket),
            (Loc::Disk { .. }, None) => {
                return Err(Error::malformed("the source returned too few ranges"));
            }
        };
        let n = usize::try_from(b.entries.end - b.entries.start).unwrap_or(usize::MAX);
        if basket.entries != n {
            return Err(Error::malformed(format!(
                "a basket holds {} entries, the branch says {n}",
                basket.entries
            )));
        }
        Ok(basket)
    }

    /// Basket `b` of `branch`, with the offsets of its entries; and with
    /// bytes of its own, if it is to be `kept`.
    fn whole_basket(
        &self,
        branch: &Branch,
        interp: &Interpretation,
        b: &BasketRef,
        decoded: DecodedBasket,
        kept: bool,
    ) -> Result<Arc<basket::Basket>> {
        let (mut basket, part) = match decoded {
            DecodedBasket::Kept(basket) => return Ok(basket),
            DecodedBasket::New(basket, part) => (basket, part),
        };
        if part && kept {
            // Not all that came with them.
            basket.data = bytes::Bytes::copy_from_slice(&basket.data);
        }
        if basket.offsets.is_none() {
            self.offsets_from_counter(branch, interp, &b.entries, &mut basket)?;
        }
        Ok(Arc::new(basket))
    }

    /// Some writers store jagged leaves without entry offsets; the counter
    /// branch then gives each entry's length (as uproot does).
    fn offsets_from_counter(
        &self,
        branch: &Branch,
        interp: &Interpretation,
        entries: &Range<u64>,
        basket: &mut basket::Basket,
    ) -> Result<()> {
        // The bytes before an array behind a pointer are in its entry.
        let (Interpretation::Jagged { scalar, inner }, &Codec::Plain { header }) =
            (interp, &branch.codec)
        else {
            return Ok(());
        };
        let Some(counter) = self.offsets_counter(branch)? else {
            return Ok(());
        };
        let count = counter.unique_name();
        let aside = Self {
            kept: self.kept.as_ref().map(Kept::aside),
            ..self.clone()
        };
        let Column::Values(counts) = aside.read_runs(counter, core::slice::from_ref(entries))?
        else {
            return Err(Error::malformed(format!(
                "counter {count} is not a column of integers"
            )));
        };
        let element = scalar.size() * (*inner).max(1);
        let limit = basket.data.len();
        let mut offsets = Vec::with_capacity(counts.len() + 1);
        let mut at = 0_usize;
        offsets.push(at);
        let mut ok = true;
        macro_rules! walk {
            ($values:expr) => {
                for &n in $values {
                    let next = usize::try_from(n)
                        .ok()
                        .and_then(|n| n.checked_mul(element)?.checked_add(header))
                        .and_then(|b| at.checked_add(b))
                        .filter(|&a| a <= limit);
                    match next {
                        Some(a) => {
                            at = a;
                            offsets.push(at);
                        }
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
            };
        }
        match &counts {
            Scalars::I8(v) => walk!(v),
            Scalars::U8(v) => walk!(v),
            Scalars::I16(v) => walk!(v),
            Scalars::U16(v) => walk!(v),
            Scalars::I32(v) => walk!(v),
            Scalars::U32(v) => walk!(v),
            Scalars::I64(v) => walk!(v),
            Scalars::U64(v) => walk!(v),
            _ => ok = false,
        }
        if !ok {
            return Err(Error::malformed(format!(
                "counts in {count} are negative or exceed the basket"
            )));
        }
        basket.offsets = Some(offsets);
        Ok(())
    }
}

/// What a branch read needs to decode objects.
struct DecodeCx {
    set: Arc<StreamerSet>,
    /// The decoders the reader registered.
    decoders: Arc<streamer::Decoders>,
    on_mismatch: OnMismatch,
    /// Whether objects nested deep are read on threads of rhizoid's own.
    deep: Deep,
    diagnostics: Vec<Diagnostic>,
    /// Per-element counts for `Codec::NestedVar`, one entry at a time.
    counts: VecDeque<Vec<usize>>,
    /// What the leaves of other branches that count those of a leaf list
    /// hold, by name, one entry at a time.
    outside: HashMap<String, VecDeque<usize>>,
    /// The bytes the read may still decode to.
    left: u64,
    /// The names of classes and members, shared by the objects of all the
    /// entries.
    names: HashSet<Arc<str>>,
}

impl DecodeCx {
    /// Counts `bytes` of what the read decodes to.
    fn spend(&mut self, bytes: usize) -> Result<()> {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        self.left = self.left.checked_sub(bytes).ok_or_else(|| {
            Error::limit_exceeded(
                "the read decodes to more than the limits allow: read fewer entries at a time",
            )
        })?;
        Ok(())
    }
}

/// A whole object or collection per entry, by type name.
fn whole(type_name: &str, custom: bool, version: i32, said: Said) -> (Interpretation, Codec) {
    let t = type_name.trim().trim_start_matches("std::");
    if matches!(t, "string" | "TString") {
        // `std::string` written by the collection machinery has a header.
        let header = if t == "string" && !custom { 6 } else { 0 };
        return (Interpretation::Strings, Codec::Plain { header });
    }
    if let Some((
        "vector" | "list" | "forward_list" | "deque" | "set" | "multiset" | "unordered_set"
        | "unordered_multiset",
        item,
    )) = streamer::split_template(t).map(|(c, args)| streamer::sequence_of(c, args))
        && let Some(scalar) = Scalar::from_type_name(item)
    {
        return (
            Interpretation::Jagged { scalar, inner: 1 },
            Codec::Plain { header: 10 },
        );
    }
    let class = t.to_owned();
    // A class of a template (a pair, `KeyedContainer<…>`) is stored
    // without its header, as other classes are.
    if streamer::names_collection(t) {
        (
            Interpretation::Objects {
                class: class.clone(),
            },
            Codec::Typed(class),
        )
    } else if custom {
        (
            Interpretation::Objects {
                class: class.clone(),
            },
            Codec::Object(class),
        )
    } else {
        let version = i16::try_from(version.unsigned_abs()).unwrap_or(0);
        (
            Interpretation::Objects {
                class: class.clone(),
            },
            Codec::Members {
                class,
                version,
                said,
            },
        )
    }
}

/// The member of `info` the branch `name` holds, at `id`.
///
/// `fID` counts the members of the description the writer had in memory,
/// where I/O rules may add members the file's description lacks (CMSSW's
/// `reco::ParticleState`): the member of the branch's name, at `fID` if it
/// is there.
pub(crate) fn member_named<'i>(
    name: &str,
    id: i32,
    info: &'i StreamerInfo,
) -> Option<&'i streamer::StreamerElement> {
    let member = name.rsplit('.').next().unwrap_or(name);
    let member = member.split('[').next().unwrap_or(member);
    let at_id = usize::try_from(id)
        .ok()
        .and_then(|i| info.elements().get(i));
    at_id
        .filter(|el| el.name() == member)
        .or_else(|| info.elements().iter().find(|el| el.name() == member))
        .or(at_id)
}

/// Accumulates the entries of several baskets into one column.
/// What a column is expected to hold, to make room for it at once.
struct Expected {
    entries: usize,
    /// The most bytes to make room for: entry counts come from the file,
    /// and may promise more than its baskets hold.
    bytes: usize,
}

/// How much larger than its stored baskets a column is made room for; one
/// that compresses better grows as it is read.
const MAX_EXPANSION: usize = 16;

struct Builder {
    /// Taken by the first basket.
    expected: Option<Expected>,
    kind: Kind,
    header: usize,
    /// Values are `TObject` bits with optional process IDs (`Codec::Bits`).
    bits: bool,
    cx: DecodeCx,
}

enum Kind {
    Values {
        scalar: Scalar,
        len: usize,
        values: Option<Scalars>,
    },
    Jagged {
        scalar: Scalar,
        inner: usize,
        offsets: Vec<usize>,
        values: Option<Scalars>,
    },
    Strings {
        bytes: Vec<u8>,
        /// Where each string ends in `bytes`.
        ends: Vec<usize>,
        /// `char*`: an `i32` length instead of ROOT's 1-byte one.
        long: bool,
    },
    Objects {
        codec: Codec,
        out: Vec<Value>,
    },
    /// Collections of collections, or of strings.
    Lists(Lists),
}

impl Builder {
    fn new(i: &Interpretation, codec: &Codec, cx: DecodeCx) -> Self {
        let header = match codec {
            Codec::Plain { header } => *header,
            _ => 0,
        };
        let kind = match (i, codec) {
            (
                _,
                Codec::Object(_)
                | Codec::Embedded(_)
                | Codec::Typed(_)
                | Codec::Pointer
                | Codec::Members { .. }
                | Codec::LeafList(_)
                | Codec::NestedVar { .. }
                | Codec::NestedLoop { .. }
                | Codec::NestedBase { .. }
                | Codec::Elements { .. }
                | Codec::Member(_)
                | Codec::MemberOfEach(_)
                | Codec::StlIndices,
            )
            | (Interpretation::Objects { .. }, _) => Kind::Objects {
                codec: codec.clone(),
                out: Vec::new(),
            },
            (Interpretation::Primitive(scalar), _) => Kind::Values {
                scalar: *scalar,
                len: 1,
                values: None,
            },
            (Interpretation::FixedArray { scalar, len }, _) => Kind::Values {
                scalar: *scalar,
                len: *len,
                values: None,
            },
            (Interpretation::Jagged { scalar, inner }, _) => Kind::Jagged {
                scalar: *scalar,
                inner: (*inner).max(1),
                offsets: vec![0],
                values: None,
            },
            (Interpretation::Strings, codec) => Kind::Strings {
                bytes: Vec::new(),
                ends: Vec::new(),
                long: matches!(codec, Codec::CharStar),
            },
        };
        Self {
            expected: None,
            kind,
            header,
            bits: matches!(codec, Codec::Bits),
            cx,
        }
    }

    fn append(slot: &mut Option<Scalars>, a: Scalars) -> Result<()> {
        if let Some(dst) = slot {
            return extend_array(dst, a);
        }
        *slot = Some(a);
        Ok(())
    }

    /// Makes room for the whole column, judging by its first basket.
    fn reserve(&mut self, e: &Expected, basket: &basket::Basket, lo: usize, hi: usize) {
        match &mut self.kind {
            Kind::Values {
                scalar,
                len,
                values,
            } => {
                let n = e.entries.saturating_mul(*len);
                let a = values.get_or_insert_with(|| streamer::empty_array(*scalar));
                reserve_array(a, n.min(e.bytes / scalar.size().max(1)));
            }
            Kind::Jagged {
                scalar,
                offsets,
                values,
                ..
            } if !self.bits => {
                let _ = offsets.try_reserve_exact(e.entries.min(e.bytes / size_of::<usize>()));
                let here = basket.entries(lo, hi).map_or(0, <[u8]>::len) / scalar.size().max(1);
                let mut n = here.saturating_mul(e.entries) / (hi - lo).max(1);
                if hi - lo < e.entries {
                    // The other baskets' entries may be a little longer.
                    n = n.saturating_add(n / 16);
                }
                let a = values.get_or_insert_with(|| streamer::empty_array(*scalar));
                reserve_array(a, n.min(e.bytes / scalar.size().max(1)));
            }
            _ => {}
        }
    }

    /// Takes the entries of `runs` (sorted, disjoint) that are in `basket`,
    /// which holds `entries`. The basket counts against the read budget
    /// once, however many runs there are: they have no entry in common, so
    /// all of them together take no more than it holds.
    fn push(
        &mut self,
        basket: &basket::Basket,
        entries: &Range<u64>,
        runs: &[Range<u64>],
    ) -> Result<()> {
        self.cx.spend(basket.uncompressed)?;
        for r in inside(runs, entries) {
            let lo = usize::try_from(r.start - entries.start).unwrap_or(0);
            let hi = usize::try_from(r.end - entries.start).unwrap_or(0);
            self.push_run(basket, lo, hi)?;
        }
        Ok(())
    }

    fn push_run(&mut self, basket: &basket::Basket, lo: usize, hi: usize) -> Result<()> {
        if let Some(e) = self.expected.take() {
            self.reserve(&e, basket, lo, hi);
        }
        let header = self.header;
        match &mut self.kind {
            Kind::Jagged {
                offsets, values, ..
            } if self.bits => push_bits(basket, lo..hi, offsets, values),
            Kind::Values { values, .. } if self.bits => push_bit_values(basket, lo..hi, values),
            Kind::Values {
                scalar,
                len,
                values,
            } => push_values(basket, lo..hi, *scalar, *len, values),
            Kind::Jagged {
                scalar,
                inner,
                offsets,
                values,
            } => push_jagged(basket, lo..hi, header, *scalar, *inner, offsets, values),
            Kind::Strings { bytes, ends, long } => {
                for e in lo..hi {
                    let body = entry_body(basket, e, header)?;
                    let mut r = RBuffer::new(body, 0);
                    // ROOT stores nothing for an empty string of characters.
                    if body.is_empty() && header == 0 && !*long {
                        ends.push(bytes.len());
                        continue;
                    }
                    bytes.extend_from_slice(if *long {
                        let n = r.read_count("char* length")?;
                        r.take(n)?
                    } else {
                        r.read_string_bytes()?
                    });
                    ends.push(bytes.len());
                }
                Ok(())
            }
            Kind::Lists(lists) => {
                for e in lo..hi {
                    self.cx.spend(lists.entry(basket.entry(e)?)?)?;
                }
                Ok(())
            }
            Kind::Objects { codec, out } => {
                // Parsed once for all the entries.
                let codec: &Codec = codec;
                let parsed = match codec {
                    Codec::Typed(t) | Codec::Elements { item: t } => {
                        Some(streamer::CppType::parse(t))
                    }
                    _ => None,
                };
                for e in lo..hi {
                    let v = decode_entry(basket, e, codec, parsed.as_ref(), &mut self.cx)?;
                    self.cx.spend(streamer::weight(&v).bytes)?;
                    out.push(v);
                }
                Ok(())
            }
        }
    }

    fn finish(self) -> (Column, Vec<Diagnostic>) {
        let empty = streamer::empty_array;
        let column = match self.kind {
            Kind::Values {
                scalar,
                len: 1,
                values,
            } => Column::Values(values.unwrap_or_else(|| empty(scalar))),
            Kind::Values {
                scalar,
                len,
                values,
            } => Column::Fixed {
                len,
                values: values.unwrap_or_else(|| empty(scalar)),
            },
            Kind::Jagged {
                scalar,
                offsets,
                values,
                ..
            } => Column::Jagged {
                offsets,
                values: values.unwrap_or_else(|| empty(scalar)),
            },
            Kind::Strings { bytes, ends, .. } => Column::Strings(Strings::from_bytes(bytes, ends)),
            Kind::Objects { out, .. } => Column::Objects(out),
            Kind::Lists(lists) => lists.finish(),
        };
        (column, self.cx.diagnostics)
    }
}

/// Entry `e` of a basket without its per-entry header.
fn entry_body(basket: &basket::Basket, e: usize, header: usize) -> Result<&[u8]> {
    let bytes = basket.entry(e)?;
    bytes.get(header..).ok_or_else(|| {
        Error::malformed(format!(
            "entry of {} bytes is shorter than its header",
            bytes.len()
        ))
    })
}

fn push_values(
    basket: &basket::Basket,
    entries: Range<usize>,
    scalar: Scalar,
    len: usize,
    values: &mut Option<Scalars>,
) -> Result<()> {
    let n = entries.len() * len;
    let bytes = if basket.offsets.is_some() {
        basket.entries(entries.start, entries.end)?
    } else {
        let size = scalar.size() * len;
        basket
            .data
            .get(entries.start * size..entries.end * size)
            .ok_or_else(|| Error::malformed("basket too short for its entries"))?
    };
    if bytes.len() != n * scalar.size() {
        return Err(Error::malformed(format!(
            "{} bytes for {n} values of {} bytes",
            bytes.len(),
            scalar.size()
        )));
    }
    let dst = values.get_or_insert_with(|| streamer::empty_array(scalar));
    streamer::read_array_into(&mut RBuffer::new(bytes, 0), scalar, n, dst)
}

fn push_jagged(
    basket: &basket::Basket,
    entries: Range<usize>,
    header: usize,
    scalar: Scalar,
    inner: usize,
    offsets: &mut Vec<usize>,
    values: &mut Option<Scalars>,
) -> Result<()> {
    let size = scalar.size();
    let element = size * inner;
    let mut total = offsets.last().copied().unwrap_or(0);
    // No per-entry headers: the entries are contiguous, their lengths the
    // differences of the basket's offsets.
    if header == 0
        && let Some(o) = &basket.offsets
    {
        let starts = o
            .get(entries.start..=entries.end)
            .ok_or_else(|| Error::malformed("entry outside its basket"))?;
        // The basket's offsets never go backwards (checked when it was
        // decoded); each entry is a whole number of elements when every
        // offset is, counted from the first. Sizes are mostly powers of two:
        // shifts and masks then, no division per entry (a packed
        // `Float16_t` takes 3 bytes).
        let first = starts.first().copied().unwrap_or(0);
        let shift = size.is_power_of_two().then(|| size.trailing_zeros());
        let mask = element.is_power_of_two().then(|| element - 1);
        let mut whole = true;
        offsets.reserve(entries.len());
        let ends = starts.get(1..).unwrap_or_default();
        if let (Some(shift), Some(mask)) = (shift, mask) {
            // Every distance at once, so that the loop is vectorised.
            let mut every = 0;
            offsets.extend(ends.iter().map(|&s| {
                let bytes = s.wrapping_sub(first);
                every |= bytes;
                total + (bytes >> shift)
            }));
            // In order, as a basket's offsets are (checked when they are
            // read, or made from counts that only grow): none is before
            // the first.
            whole = every & mask == 0;
        } else {
            offsets.extend(ends.iter().map(|&s| {
                let bytes = s.wrapping_sub(first);
                whole &= s >= first && bytes % element == 0;
                total
                    + match shift {
                        Some(s) => bytes >> s,
                        None => bytes / size,
                    }
            }));
        }
        if !whole {
            return Err(Error::malformed(format!(
                "an entry is not a whole number of {element}-byte elements"
            )));
        }
        let body = basket.entries(entries.start, entries.end)?;
        let dst = values.get_or_insert_with(|| streamer::empty_array(scalar));
        return streamer::read_array_into(
            &mut RBuffer::new(body, 0),
            scalar,
            body.len() / size,
            dst,
        );
    }
    let mut bodies = Vec::with_capacity(entries.len());
    for e in entries.clone() {
        let body = entry_body(basket, e, header)?;
        if body.len() % element != 0 {
            return Err(Error::malformed(format!(
                "entry of {} bytes is not a whole number of {element}-byte elements",
                body.len()
            )));
        }
        total += body.len() / size;
        offsets.push(total);
        bodies.push(body);
    }
    if header == 0 {
        // No per-entry headers: the entries are contiguous.
        bodies = vec![basket.entries(entries.start, entries.end)?];
    }
    let dst = values.get_or_insert_with(|| streamer::empty_array(scalar));
    for body in bodies {
        let n = body.len() / size;
        streamer::read_array_into(&mut RBuffer::new(body, 0), scalar, n, dst)?;
    }
    Ok(())
}

/// `TObject::fBits` of each element: `u32`, then a `u16` process ID when
/// bit `0x10` (`kIsReferenced`) is set.
fn push_bits(
    basket: &basket::Basket,
    entries: Range<usize>,
    offsets: &mut Vec<usize>,
    values: &mut Option<Scalars>,
) -> Result<()> {
    let mut out = Vec::new();
    let mut total = offsets.last().copied().unwrap_or(0);
    for e in entries {
        let mut r = RBuffer::new(basket.entry(e)?, 0);
        while r.remaining() > 0 {
            let bits = r.read_u32()?;
            if bits & 0x10 != 0 {
                r.skip(2)?;
            }
            out.push(bits);
            total += 1;
        }
        offsets.push(total);
    }
    Builder::append(values, Scalars::U32(out))
}

/// `TObject::fBits` of an object, an entry each: `u32`, then a `u16`
/// process ID when `kIsReferenced` is set. Without entry offsets, entries
/// are 4 or 6 bytes: they are walked from the basket's first.
fn push_bit_values(
    basket: &basket::Basket,
    entries: Range<usize>,
    values: &mut Option<Scalars>,
) -> Result<()> {
    let read = |r: &mut RBuffer<'_>| -> Result<u32> {
        let bits = r.read_u32()?;
        if bits & 0x10 != 0 {
            r.skip(2)?;
        }
        Ok(bits)
    };
    // Each entry takes four bytes at least.
    let mut out = Vec::with_capacity(entries.len().min(basket.data.len() / 4));
    if basket.offsets.is_some() {
        for e in entries {
            let mut r = RBuffer::new(basket.entry(e)?, 0);
            out.push(read(&mut r)?);
            if r.remaining() != 0 {
                return Err(Error::malformed(format!(
                    "{} bytes left after the fBits of entry {e}",
                    r.remaining()
                )));
            }
        }
    } else {
        let mut r = RBuffer::new(&basket.data, 0);
        for e in 0..entries.end {
            let bits = read(&mut r)?;
            if e >= entries.start {
                out.push(bits);
            }
        }
    }
    Builder::append(values, Scalars::U32(out))
}

/// How a member that ROOT does not split reads: in each element of a split
/// collection, an object, each with its header, or a pointer, each behind a
/// class tag (null ones too); in a split object, an array of objects,
/// strings or collections, as the object holds it.
fn unsplit_member(
    el: &streamer::StreamerElement,
    in_collection: bool,
) -> Option<(Interpretation, Codec)> {
    match (el.kind(), in_collection) {
        (ElementKind::Array { .. }, false) => Some((
            Interpretation::Objects {
                class: el.type_name().to_owned(),
            },
            Codec::Member(Box::new(el.clone())),
        )),
        // `TStreamerInfo::ReadBufferClones` streams the member of each
        // element in turn: the array, each object with its header.
        (ElementKind::Array { len, .. }, true) => Some((
            Interpretation::Objects {
                class: format!("{}[{len}] of each item", el.type_name()),
            },
            Codec::MemberOfEach(Box::new(el.clone())),
        )),
        (ElementKind::Object | ElementKind::ObjectAny, true) => Some((
            Interpretation::Objects {
                class: format!("{} of each item", el.class_name()),
            },
            Codec::Elements {
                item: el.class_name().to_owned(),
            },
        )),
        (ElementKind::ObjectPointer, true) => Some((
            Interpretation::Objects {
                class: format!("{} of each item", el.type_name()),
            },
            Codec::Elements {
                item: el.type_name().to_owned(),
            },
        )),
        _ => None,
    }
}

/// The parsed type of a codec that has one.
fn item_type<'a, 't>(
    parsed: Option<&'a streamer::CppType<'t>>,
) -> Result<&'a streamer::CppType<'t>> {
    parsed.ok_or_else(|| Error::malformed("entries of no type"))
}

/// The count a leaf of another branch holds for an entry, from the bytes
/// its leaf list has left (`rest`, from the first leaf it counts): what the
/// numbers of fixed size leave, shared out among the arrays it counts.
fn outside_count(rest: &[LeafField], bytes: usize) -> Option<usize> {
    let (mut fixed, mut per) = (0_usize, 0_usize);
    for f in rest {
        match f {
            LeafField::Values { scalar, len, .. } => {
                fixed = fixed.checked_add(len.checked_mul(scalar.size())?)?;
            }
            LeafField::Outside { scalar, inner, .. } => {
                per = per.checked_add(inner.checked_mul(scalar.size())?)?;
            }
            LeafField::Counted { .. } | LeafField::Text { .. } => return None,
        }
    }
    let varying = bytes.checked_sub(fixed)?;
    (per > 0 && varying % per == 0).then(|| varying / per)
}

/// How many values the array of leaf `name` holds in this entry: its count,
/// worked out from the bytes the entry has left, times its fixed dimensions.
/// Every array of the list has the same counter, so each one asks again and
/// gets the same count.
fn outside_len(rest: &[LeafField], bytes: usize, name: &str, inner: usize) -> Result<usize> {
    outside_count(rest, bytes)
        .ok_or_else(|| {
            Error::malformed(format!(
                "the entry's length gives leaf {name} no whole count"
            ))
        })?
        .checked_mul(inner)
        .ok_or_else(|| Error::malformed(format!("a bad count for leaf {name}")))
}

/// Decodes one entry of a leaf list: an object with a member for each leaf.
/// Leaves counted by those of other branches take the entry's counts from
/// `outside`, or else from the bytes the entry has left.
fn decode_leaf_list(
    reader: &mut RBuffer<'_>,
    fields: &[LeafField],
    outside: &mut HashMap<String, VecDeque<usize>>,
) -> Result<Value> {
    let mut entry: HashMap<&str, usize> = HashMap::new();
    for (counter, counts) in outside.iter_mut() {
        let n = counts.pop_front().ok_or_else(|| {
            Error::malformed(format!("fewer entries of {counter} than of its leaves"))
        })?;
        entry.insert(counter.as_str(), n);
    }
    let mut obj = DynObject::new("leaf list");
    // The values of the leaves read so far, for those they count.
    let mut counts: Vec<Option<i64>> = Vec::with_capacity(fields.len());
    for (i, f) in fields.iter().enumerate() {
        let (name, v, count) = match f {
            LeafField::Values { name, scalar, len } => {
                let a = streamer::read_array(reader, *scalar, *len)?;
                if *len == 1 {
                    let v = a.get(0).unwrap_or(Value::Null);
                    let n = v.as_i64();
                    (name, v, n)
                } else {
                    (name, Value::Array(a), None)
                }
            }
            LeafField::Counted {
                name,
                scalar,
                inner,
                counter,
            } => {
                let n = counts
                    .get(*counter)
                    .copied()
                    .flatten()
                    .and_then(|n| usize::try_from(n).ok())
                    .and_then(|n| n.checked_mul(*inner))
                    .ok_or_else(|| Error::malformed(format!("a bad count for leaf {name}")))?;
                (
                    name,
                    Value::Array(streamer::read_array(reader, *scalar, n)?),
                    None,
                )
            }
            LeafField::Outside {
                name,
                scalar,
                inner,
                counter,
            } => {
                let n = if let Some(&n) = entry.get(counter.as_str()) {
                    n.checked_mul(*inner)
                        .ok_or_else(|| Error::malformed(format!("a bad count for leaf {name}")))?
                } else {
                    let rest = fields.get(i..).unwrap_or_default();
                    outside_len(rest, reader.remaining(), name, *inner)?
                };
                (
                    name,
                    Value::Array(streamer::read_array(reader, *scalar, n)?),
                    None,
                )
            }
            // ROOT stores nothing for an empty one.
            LeafField::Text { name } if reader.remaining() == 0 => {
                (name, Value::String(String::new()), None)
            }
            LeafField::Text { name } => (name, Value::String(reader.read_string()?), None),
        };
        obj.set(name.as_str(), v);
        counts.push(count);
    }
    // Counts from other branches are borne out by the entry's bytes.
    if !entry.is_empty() && reader.remaining() != 0 {
        return Err(Error::malformed(format!(
            "{} bytes left after the leaves of an entry",
            reader.remaining()
        )));
    }
    Ok(Value::Object(Box::new(obj)))
}

impl Codec {
    /// Whether it reads an object, or a value behind its header: what an
    /// empty entry is null of.
    fn of_objects(&self) -> bool {
        matches!(
            self,
            Self::Typed(_)
                | Self::Object(_)
                | Self::Embedded(_)
                | Self::Streamed { .. }
                | Self::Pointer
        )
    }
}

/// Decodes entry `e` as one value, with a fresh class-tag map: class tags
/// count from the start of the basket buffer, and ROOT resets the map for
/// every entry.
fn decode_entry(
    basket: &basket::Basket,
    e: usize,
    codec: &Codec,
    parsed: Option<&streamer::CppType<'_>>,
    cx: &mut DecodeCx,
) -> Result<Value> {
    let bytes = basket.entry(e)?;
    let origin = basket.entry_origin(e)?;
    let mut reader = RBuffer::new(bytes, origin);
    let mut decoder = Decoder::new(&cx.set, streamer::builtin(), cx.on_mismatch)
        .deep(cx.deep)
        .decoders(&cx.decoders)
        .within(cx.left)
        .sharing_names(&mut cx.names);
    // Some writers store nothing for a member (an empty entry).
    if bytes.is_empty() && codec.of_objects() {
        return Ok(Value::Null);
    }
    let value = match codec {
        // The entry's object is mapped first, as a key's is: pointers back
        // to it refer to it.
        Codec::Object(class) => decoder.own_whole(&mut reader, class)?,
        Codec::Embedded(class) => decoder.member_whole(&mut reader, class)?,
        Codec::Streamed { class, named } => {
            let class = if *named {
                let n = usize::from(reader.read_u8()?);
                let name = reader.take(n)?;
                reader.skip(1)?;
                // A null pointer, to a class without objects of its own.
                if name.is_empty() {
                    return Ok(Value::Null);
                }
                String::from_utf8_lossy(name)
            } else {
                Cow::Borrowed(class.as_str())
            };
            decoder.own_whole(&mut reader, &class)?
        }
        Codec::Typed(_) => decoder.value_of(&mut reader, item_type(parsed)?, true)?,
        Codec::Pointer => {
            decoder.own_holder();
            decoder.object_any(&mut reader)?
        }
        // A collection of a class the file does not describe says so in its
        // header; other objects are their members.
        Codec::Members {
            class,
            version,
            said,
        } => members(&mut decoder, &mut reader, class, *version, *said)?,
        Codec::LeafList(fields) => decode_leaf_list(&mut reader, fields, &mut cx.outside)?,
        Codec::NestedVar { scalar, .. } => {
            let counts = cx
                .counts
                .pop_front()
                .ok_or_else(|| Error::malformed("fewer count entries than entries"))?;
            let mut arrays = Vec::with_capacity(counts.len());
            for n in counts {
                let n = if reader.read_u8()? == 0 { 0 } else { n };
                arrays.push(Value::Array(streamer::read_array(&mut reader, *scalar, n)?));
            }
            if reader.remaining() != 0 {
                return Err(Error::malformed(format!(
                    "{} bytes left after the elements of an entry",
                    reader.remaining()
                )));
            }
            Value::List(arrays)
        }
        Codec::NestedBase { .. } | Codec::NestedLoop { .. } => nested_objects(
            codec,
            &mut reader,
            &mut decoder,
            &mut cx.counts,
            cx.on_mismatch,
            &mut cx.diagnostics,
        )?,
        Codec::Elements { .. } => Value::List(decoder.rest(&mut reader, item_type(parsed)?)?),
        Codec::Member(el) => decoder.member(&mut reader, el)?,
        Codec::MemberOfEach(el) => decoder.member_of_each(&mut reader, el)?,
        Codec::StlIndices => {
            let h = streamer::read_header(&mut reader)?;
            let n = reader.read_count("pointers")?;
            let ids = if reader.read_u8()? == 0 {
                Vec::new()
            } else {
                reader.take(n)?.to_vec()
            };
            if ids.len() != n {
                return Err(Error::malformed(format!(
                    "{n} pointers, and {} indices",
                    ids.len()
                )));
            }
            streamer::finish(
                &mut reader,
                h.end,
                "TBranchSTL",
                cx.on_mismatch,
                &mut cx.diagnostics,
            )?;
            Value::Array(Scalars::U8(ids))
        }
        Codec::Plain { .. } | Codec::CharStar | Codec::Bits => {
            return Err(Error::malformed("plain entries as objects"));
        }
    };
    Ok(decoded(value, decoder, &cx.set, &mut cx.diagnostics))
}

/// An entry's value as decoded by `decoder`, of a file of descriptions
/// `set`, its diagnostics added to `diagnostics`. Its objects keep the
/// file's descriptions, to be written with them again
/// ([`keep_source`]); those read with one of two layouts of their class,
/// nested ones too, keep it.
fn decoded(
    mut value: Value,
    decoder: Decoder<'_>,
    set: &Arc<StreamerSet>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Value {
    keep_source(&mut value, set);
    if decoder.kept_layout() {
        each_object(&mut value, &mut |o| {
            if o.layout_checksum().is_some() {
                o.set_source(Arc::clone(set));
            }
        });
    }
    let room = streamer::MAX_DIAGNOSTICS.saturating_sub(diagnostics.len());
    diagnostics.extend(decoder.into_diagnostics().into_iter().take(room));
    value
}

/// Gives the objects of an entry's `value` (it, or the items of its lists)
/// the descriptions of their file, `set`, as an object read from a key has
/// them: they are written with them again, the objects in them included,
/// even to a file that has no description of their classes.
///
/// It runs on every entry read as values, numbers included, so a number or
/// a list of numbers must cost no allocation: only lists inside lists are
/// kept to come back to. An allocation for each entry made reading floats
/// as values 8.6 times slower (Apple M4 Pro, 2026-12-09).
pub(super) fn keep_source(value: &mut Value, set: &Arc<StreamerSet>) {
    let items = match value {
        Value::Object(o) => return o.set_source(Arc::clone(set)),
        Value::List(items) => items,
        _ => return,
    };
    let mut nested: Vec<&mut Vec<Value>> = Vec::new();
    let mut next = Some(items);
    while let Some(items) = next.take().or_else(|| nested.pop()) {
        for item in items {
            match item {
                Value::Object(o) => o.set_source(Arc::clone(set)),
                Value::List(inner) => nested.push(inner),
                _ => {}
            }
        }
    }
}

/// Calls `f` on each object in `value`, its bases and the objects in its
/// members included.
pub(super) fn each_object(value: &mut Value, f: &mut dyn FnMut(&mut DynObject)) {
    let mut values = vec![value];
    let mut objects: Vec<&mut DynObject> = Vec::new();
    loop {
        if let Some(o) = objects.pop() {
            f(o);
            let (bases, members) = o.parts_mut();
            objects.extend(bases.iter_mut());
            values.extend(members.iter_mut().map(|(_, v)| v));
        } else if let Some(v) = values.pop() {
            match v {
                Value::Object(o) => objects.push(o),
                Value::List(items) => values.extend(items.iter_mut()),
                _ => {}
            }
        } else {
            return;
        }
    }
}

/// An object of `class` stored as its members (`Codec::Members`), without
/// a header: the file says its class is streamed as described, so decoders
/// are not asked. The items of a collection its header says it is, or its
/// members.
fn members(
    decoder: &mut Decoder<'_>,
    reader: &mut RBuffer<'_>,
    class: &str,
    version: i16,
    said: Said,
) -> Result<Value> {
    Ok(match decoder.undescribed_collection(reader, class)? {
        Some(items) => items,
        // A class of a template that is not described: kept undecoded,
        // behind its first header, as a collection is.
        None if !decoder.describes(class) && streamer::split_template(class).is_some() => {
            decoder.value_of(reader, &streamer::CppType::parse(class), true)?
        }
        // The entry's object is mapped first.
        None => Value::Object(Box::new(decoder.own_members(reader, class, version, said)?)),
    })
}

/// The bases, or the loop members, of the elements of a split collection in
/// one entry (`Codec::NestedBase`, `Codec::NestedLoop`).
fn nested_objects(
    codec: &Codec,
    reader: &mut RBuffer<'_>,
    decoder: &mut Decoder<'_>,
    counts: &mut VecDeque<Vec<usize>>,
    on_mismatch: OnMismatch,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Value> {
    let counts = counts
        .pop_front()
        .ok_or_else(|| Error::malformed("fewer count entries than entries"))?;
    match codec {
        // All their members, member by member.
        Codec::NestedBase {
            class,
            version,
            said,
            ..
        } => {
            let n = counts.first().copied().unwrap_or(0);
            let objects = decoder.member_wise_objects(reader, class, *version, *said, n)?;
            Ok(Value::List(
                objects
                    .into_iter()
                    .map(|o| Value::Object(Box::new(o)))
                    .collect(),
            ))
        }
        // One header, then each element's objects; of no elements, nothing
        // is written, not even the header.
        Codec::NestedLoop { element, .. } => {
            if reader.remaining() == 0 {
                if counts.iter().any(|&n| n > 0) {
                    return Err(Error::malformed(format!(
                        "no bytes for the objects of {}, which its counts say there are",
                        element.name()
                    )));
                }
                return Ok(Value::List(vec![Value::List(Vec::new()); counts.len()]));
            }
            let h = streamer::read_header(reader)?;
            let mut lists = Vec::with_capacity(counts.len());
            for n in counts {
                lists.push(Value::List(decoder.loop_items(reader, element, n)?));
            }
            streamer::finish(reader, h.end, element.name(), on_mismatch, diagnostics)?;
            Ok(Value::List(lists))
        }
        _ => Err(Error::malformed("objects of each item of another codec")),
    }
}

/// A column with `n` entries of nothing before its own: no values, an
/// empty list, or a count of zero.
fn empty_first(column: Column, n: usize) -> Result<Column> {
    let offsets = |offsets: Vec<usize>| {
        let mut all = vec![0; n];
        all.extend(offsets);
        all
    };
    Ok(match column {
        Column::Values(values) => {
            let mut all = Scalars::zeros(values.scalar(), n);
            extend_array(&mut all, values)?;
            Column::Values(all)
        }
        Column::Jagged { offsets: o, values } => Column::Jagged {
            offsets: offsets(o),
            values,
        },
        Column::List { offsets: o, items } => Column::List {
            offsets: offsets(o),
            items,
        },
        Column::Objects(values) => {
            let mut all = vec![Value::List(Vec::new()); n];
            all.extend(values);
            Column::Objects(all)
        }
        other => {
            return Err(Error::malformed(format!(
                "entries in no basket, of a column of {}",
                other.kind_name()
            )));
        }
    })
}

/// The baskets of a branch of so many entries: those on disk, then those
/// the tree object holds.
pub(crate) fn basket_refs(obj: &DynObject, entries: u64) -> Result<Vec<BasketRef>> {
    let (bytes, starts, seeks) = (
        i64_array(obj, "fBasketBytes")?,
        i64_array(obj, "fBasketEntry")?,
        i64_array(obj, "fBasketSeek")?,
    );
    let start_of = |i: usize| starts.get(i).and_then(|&x| u64::try_from(x).ok());
    // Those on disk are the first `fWriteBasket`, up to the first with no
    // position: a tree kept in memory and saved whole has its baskets, all
    // of them, in the tree object (uproot's `_num_normal_baskets`).
    let written = usize::try_from(count(obj, "fWriteBasket")?)
        .unwrap_or(usize::MAX)
        .min(seeks.iter().position(|&s| s == 0).unwrap_or(usize::MAX));
    // The tree object's baskets, by basket number, empty slots included:
    // `TBranch::GetBasket` takes `fBaskets.UncheckedAt(n)`, the n-th slot
    // whatever the array's lower bound.
    let kept: Vec<(usize, &[u8])> = stored::items(obj, "fBaskets")
        .iter()
        .enumerate()
        .filter_map(|(slot, item)| match item {
            Value::Opaque { class, bytes } if class == "TBasket" => Some((slot, bytes.as_slice())),
            _ => None,
        })
        .collect();
    let mut baskets = Vec::with_capacity(written.min(bytes.len()));
    for i in 0..written {
        let field = |v: &[i64], what: &str| -> Result<u64> {
            v.get(i)
                .and_then(|&x| u64::try_from(x).ok())
                .ok_or_else(|| Error::malformed(format!("basket {i} has no valid {what}")))
        };
        let first = field(&starts, "first entry")?;
        let end = if i + 1 < written {
            start_of(i + 1).ok_or_else(|| Error::malformed("basket entry table is too short"))?
        } else {
            // Where the next one starts, which the tree object holds if the
            // tree was saved before it was written: where this one does, if
            // it holds no entry (a key alone) and the next is there.
            let next_kept = kept.iter().any(|&(slot, _)| slot == written);
            start_of(written)
                .filter(|&next| (next > first || (next == first && next_kept)) && next <= entries)
                .unwrap_or(entries)
        };
        if end < first || end > entries {
            return Err(Error::malformed(format!(
                "basket {i} holds entries {first}..{end} of {entries}"
            )));
        }
        baskets.push(BasketRef {
            loc: Loc::Disk {
                seek: FileOffset::new(field(&seeks, "position")?),
                bytes: u32::try_from(field(&bytes, "size")?)
                    .map_err(|_| Error::malformed("basket size"))?,
            },
            entries: first..end,
        });
    }
    // Those of the tree object after the ones on disk, each from where
    // `fBasketEntry` says it starts (or where the one before ends, if it
    // says nothing of it, or less). One that starts at or past the last
    // entry is not decoded: some writers leave baskets there that do not
    // (uproot-issue413), and it holds none of them. One that starts after
    // the one before ends would leave entries in no basket.
    let mut covered = baskets.last().map_or(0, |b| b.entries.end);
    for &(slot, bytes) in kept.iter().filter(|&&(slot, _)| slot >= written) {
        let first = start_of(slot).filter(|&s| s >= covered).unwrap_or(covered);
        if first >= entries {
            continue;
        }
        if first > covered {
            return Err(Error::malformed(format!(
                "basket {slot}, kept in the tree object, starts at entry {first}: entries \
                 {covered}..{first} are in no basket"
            )));
        }
        let b = basket::decode_embedded(bytes)?;
        let n = u64::try_from(b.entries).unwrap_or(0);
        if n > 0 {
            let end = first.saturating_add(n);
            if end > entries {
                return Err(Error::malformed(format!(
                    "basket {slot} holds entries {first}..{end} of {entries}"
                )));
            }
            baskets.push(BasketRef {
                loc: Loc::Embedded(Arc::new(b)),
                entries: first..end,
            });
            covered = end;
        }
    }
    Ok(baskets)
}

/// The most clusters a tree may have for each of its baskets, and besides:
/// what its header says of them is not more than a hint, and costs memory.
const CLUSTERS_PER_BASKET: usize = 2;
const MORE_CLUSTERS: usize = 1 << 16;

/// How many baskets the branches and those in them have.
fn baskets_in(branches: &[Branch]) -> usize {
    branches.iter().fold(0, |n: usize, b| {
        n.saturating_add(b.baskets.len())
            .saturating_add(baskets_in(&b.branches))
    })
}

/// The clusters, as ROOT's `TClusterIterator` walks them: the explicit
/// ranges (`fClusterRangeEnd` is inclusive), then steps of `fAutoFlush`
/// entries; when `fAutoFlush` counts bytes, the basket boundaries shared by
/// every branch. More of them than its baskets could make are one.
fn clusters(tree: &DynObject, entries: u64, branches: &[Branch]) -> Result<Vec<Range<u64>>> {
    let ends = i64_array(tree, "fClusterRangeEnd")?;
    let sizes = i64_array(tree, "fClusterSize")?;
    let auto_flush = tree.get("fAutoFlush").and_then(Value::as_i64).unwrap_or(0);
    let mut out = Vec::new();
    let mut start = 0_u64;
    let most = baskets_in(branches)
        .saturating_mul(CLUSTERS_PER_BASKET)
        .saturating_add(MORE_CLUSTERS);
    let step = |size: u64, start: &mut u64, end: u64, out: &mut Vec<Range<u64>>| {
        let left = u64::try_from(most.saturating_sub(out.len())).unwrap_or(u64::MAX);
        let mut size = size.max(1);
        if end.saturating_sub(*start).div_ceil(size) > left {
            size = u64::MAX;
        }
        while *start < end {
            let e = start.saturating_add(size).min(end);
            out.push(*start..e);
            *start = e;
        }
    };
    for (i, &e) in ends.iter().enumerate() {
        let end = u64::try_from(e)
            .ok()
            .map_or(entries, |e| e.saturating_add(1))
            .min(entries);
        let size = sizes
            .get(i)
            .and_then(|&s| u64::try_from(s).ok())
            .filter(|&s| s > 0);
        step(
            size.unwrap_or(end.saturating_sub(start)),
            &mut start,
            end,
            &mut out,
        );
    }
    if start < entries {
        if let Some(size) = u64::try_from(auto_flush).ok().filter(|&s| s > 0) {
            step(size, &mut start, entries, &mut out);
        } else {
            let mut cuts: Vec<u64> = Vec::new();
            let mut first = true;
            for b in branches.iter().filter(|b| !b.baskets.is_empty()) {
                let these = b.baskets.iter().map(|k| k.entries.end);
                if first {
                    cuts = these.collect();
                    first = false;
                } else {
                    let these: HashSet<u64> = these.collect();
                    cuts.retain(|c| these.contains(c));
                }
            }
            cuts.retain(|&c| c > start && c < entries);
            cuts.push(entries);
            for c in cuts {
                out.push(start..c);
                start = c;
            }
        }
    }
    Ok(out)
}

/// A basket, for the fuzz targets.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_basket(data: &[u8]) {
    lists::fuzz(data);
    let _ = basket::decode(&bytes::Bytes::copy_from_slice(data), 16 << 20);
    let _ = basket::decode_embedded(data);
}

/// Where each branch is (the indices down to it), in the order a name is
/// looked up in: a branch's sub-branches, then theirs, each in turn, as
/// uproot's `_get_recursive` does; of the top level first, as ROOT's
/// `TTree::GetBranch` does.
fn lookup_order(branches: &[Branch]) -> Vec<Vec<usize>> {
    fn visit(branches: &[Branch], at: &[usize], out: &mut Vec<Vec<usize>>) {
        let here = |i: usize| [at, &[i]].concat();
        out.extend((0..branches.len()).map(here));
        for (i, b) in branches.iter().enumerate() {
            visit(&b.branches, &here(i), out);
        }
    }
    let mut out = Vec::new();
    visit(branches, &[], &mut out);
    out
}

/// The branch at `at`.
fn branch_at<'b>(branches: &'b [Branch], at: &[usize]) -> Option<&'b Branch> {
    let (first, rest) = at.split_first()?;
    rest.iter()
        .try_fold(branches.get(*first)?, |b, &i| b.branches.get(i))
}

/// How many numbered names to try: one of as many as there are names, and
/// two more, is free.
fn numbers(paths: usize, taken: usize) -> usize {
    paths + taken + 2
}

/// Where each branch is, by its unique name and by its path: of a path two
/// siblings share, the first; a branch named as another's path (`b/fX`)
/// gives way to it. And where the leaves that count others are, by name:
/// of a collection of thousands of members each names one.
#[derive(Debug, Default)]
struct Names {
    unique: HashMap<String, Vec<usize>>,
    paths: HashMap<String, Vec<usize>>,
    /// The branches of each, in lookup order.
    counters: HashMap<String, Vec<Vec<usize>>>,
}

impl Names {
    fn of(branches: &[Branch]) -> Self {
        let order = lookup_order(branches);
        let mut out = Self::default();
        for at in &order {
            if let Some(b) = branch_at(branches, at) {
                out.unique
                    .entry(b.unique_name().to_owned())
                    .or_insert_with(|| at.clone());
            }
        }
        let all = order.iter().filter_map(|at| branch_at(branches, at));
        for count in all.flat_map(|b| &b.leaves).filter_map(|l| l.count.as_ref()) {
            if !out.counters.contains_key(count) {
                out.counters.insert(count.clone(), Vec::new());
            }
        }
        for at in &order {
            let leaves = branch_at(branches, at).filter(|b| !b.is_counted_outside());
            for l in leaves.into_iter().flat_map(|b| &b.leaves) {
                if let Some(found) = out.counters.get_mut(&l.name)
                    && found.last() != Some(at)
                {
                    found.push(at.clone());
                }
            }
        }
        // Paths of names with `/` last: those of names without come first.
        for slash in [false, true] {
            for at in &order {
                if let Some(b) = branch_at(branches, at)
                    && slashed(branches, at) == slash
                {
                    out.paths
                        .entry(b.path.clone())
                        .or_insert_with(|| at.clone());
                }
            }
        }
        out
    }

    /// The branch of the leaf `count` that counts `reading`'s leaves, one
    /// other than `reading` whose own leaves are not counted from outside:
    /// the one ROOT refers to (see [`resolve_counts`]), if it is such, else
    /// none; or, without a reference, the [nearest](Self::nearest_leaf).
    fn counter<'b>(
        &self,
        branches: &'b [Branch],
        reading: &Branch,
        count: &str,
    ) -> Option<&'b Branch> {
        let referred = reading
            .leaves
            .iter()
            .filter(|l| l.count.as_deref() == Some(count))
            .find_map(|l| l.refs.count_branch.as_deref());
        match referred {
            Some(at) => branch_at(branches, at)
                .filter(|b| at != reading.index && !b.is_counted_outside() && b.has_leaf(count)),
            None => branch_at(branches, self.nearest_leaf(&reading.index, count)?),
        }
    }

    /// Where the leaf `count` nearest to the branch at `from` is, as
    /// [`nearest`] finds it, but `from` itself.
    fn nearest_leaf(&self, from: &[usize], count: &str) -> Option<&[usize]> {
        let found = self.counters.get(count)?;
        (0..from.len().max(1)).rev().find_map(|depth| {
            // What is under a branch follows itself in lookup order.
            let above = from.get(..depth).unwrap_or_default();
            let first = [above, &[0]].concat();
            let start = found.partition_point(|at| in_lookup_order(at, &first).is_lt());
            found
                .get(start..)?
                .iter()
                .map(Vec::as_slice)
                .take_while(|at| at.starts_with(above))
                .find(|at| *at != from)
        })
    }
}

/// Which of two branches comes first in [`lookup_order`], by where they are.
fn in_lookup_order(a: &[usize], b: &[usize]) -> core::cmp::Ordering {
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let (a, b) = (
        a.get(same..).unwrap_or_default(),
        b.get(same..).unwrap_or_default(),
    );
    // Of what is under one branch, its own sub-branches first, then what is
    // in each.
    (a.len() > 1, a.first()).cmp(&(b.len() > 1, b.first()))
}

/// Whether the branch at `at`, or one above it, has a name with `/`.
fn slashed(branches: &[Branch], at: &[usize]) -> bool {
    (1..=at.len()).any(|n| branch_at(branches, &at[..n]).is_some_and(|b| b.name.contains('/')))
}

/// The branch at `at`, to change.
fn branch_at_mut<'b>(branches: &'b mut [Branch], at: &[usize]) -> Option<&'b mut Branch> {
    let (first, rest) = at.split_first()?;
    rest.iter()
        .try_fold(branches.get_mut(*first)?, |b, &i| b.branches.get_mut(i))
}

/// Gives each branch its path, then a name of its own to each whose name
/// an earlier one has, in lookup order: its path, as uproot names it, or,
/// when another branch has that path too (siblings of one name), its
/// parent's, the class that declares it and its own. Says so, of the
/// latter, in `said`. Points the counts of each array of a split item at
/// its sibling.
fn name_branches(branches: &mut [Branch], said: &mut Vec<Diagnostic>) {
    fn paths(branches: &mut [Branch], parent: &str, out: &mut HashMap<String, usize>) {
        for b in branches {
            b.path = if parent.is_empty() {
                b.name.clone()
            } else {
                format!("{parent}/{}", b.name)
            };
            *out.entry(b.path.clone()).or_default() += 1;
            let path = b.path.clone();
            paths(&mut b.branches, &path, out);
        }
    }
    let mut all = HashMap::new();
    paths(branches, "", &mut all);
    let mut seen = HashSet::new();
    for at in lookup_order(branches) {
        let Some(b) = branch_at_mut(branches, &at) else {
            continue;
        };
        // A name with a `/` that is another branch's path is that one's
        // (`b/fX` under `x`, or at the top level beside `b`'s `fX`).
        let others = all.get(&b.name).copied().unwrap_or(0) - usize::from(b.path == b.name);
        if !(b.name.contains('/') && others > 0) && seen.insert(b.name.clone()) {
            continue;
        }
        // A path is free unless a sibling has it too, or a branch has it as
        // its name.
        let unique = if all.get(&b.path) == Some(&1) && !seen.contains(&b.path) {
            b.path.clone()
        } else {
            let class = b.element.as_ref().map_or("", |e| e.class_name.as_str());
            let parent = b.path.rsplit_once('/').map_or("", |(p, _)| p);
            let base = match b.name.rsplit_once('.') {
                Some((within, member)) if !class.is_empty() => {
                    format!("{within}.{class}::{member}")
                }
                _ if !class.is_empty() && !parent.is_empty() => {
                    format!("{parent}/{class}::{}", b.name)
                }
                _ => b.path.clone(),
            };
            let free = |n: &String| !seen.contains(n) && !all.contains_key(n);
            // Else numbered, `#2` on.
            let unique = core::iter::once(base.clone())
                .chain((2..=numbers(all.len(), seen.len())).map(|i| format!("{base}#{i}")))
                .find(free)
                .unwrap_or(base);
            let of = if parent.is_empty() {
                "the tree".to_owned()
            } else {
                format!("`{parent}`")
            };
            said.push(Diagnostic::new(
                DiagnosticKind::Irregular,
                format!(
                    "branches of {of} share the name `{}`: a later one reads by `{unique}`",
                    b.name
                ),
                None,
            ));
            unique
        };
        seen.insert(unique.clone());
        b.unique = Some(unique);
    }
    resolve_counts(branches);
}

/// Where a branch is, where the count leaf of each of its leaves is, and
/// the counts of its array: what [`resolve_counts`] finds.
type Counts = (Vec<usize>, Vec<Option<Vec<usize>>>, Option<String>);

/// Points each counted leaf of a `TBranch` at the branch of its count
/// leaf, and the counts of each array of a split item at their branch, by
/// what ROOT refers to (`TLeaf::fLeafCount`, `TBranchElement::fBranchCount2`):
/// names repeat. ROOT reads a `TBranch`'s leaves by `fLeafCount`, and a
/// split collection's arrays by `fBranchCount2`; a split object's member
/// it reads by the object's own count, and the `fLeafCount` of its leaf is
/// the first leaf of the name in the tree, as `TTree::GetLeaf` finds it
/// (a second object's `Float_t* fV //[fN]` refers to the first's `fN`),
/// so is not used. Without a reference, an array's counts are its
/// sibling's of the name, or the nearest's. Notes where each branch is.
fn resolve_counts(branches: &mut [Branch]) {
    fn index(branches: &mut [Branch], above: &[usize]) {
        for (i, b) in branches.iter_mut().enumerate() {
            b.index = [above, &[i]].concat();
            let here = b.index.clone();
            index(&mut b.branches, &here);
        }
    }
    index(branches, &[]);
    let order = lookup_order(branches);
    let mut leaves: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut places: HashMap<u32, &Branch> = HashMap::new();
    for b in order.iter().filter_map(|at| branch_at(branches, at)) {
        for p in b.leaves.iter().filter_map(|l| l.refs.at) {
            leaves.entry(p).or_insert_with(|| b.index.clone());
        }
        if let Some(p) = b.at.0 {
            places.entry(p).or_insert(b);
        }
    }
    // What each branch's counts are, found while nothing changes.
    let mut found: Vec<Counts> = Vec::new();
    for b in order.iter().filter_map(|at| branch_at(branches, at)) {
        let counted = b
            .leaves
            .iter()
            .map(|l| {
                let at = l.refs.count_at.filter(|_| b.element.is_none())?;
                leaves.get(&at).cloned()
            })
            .collect();
        let array = match &b.codec {
            Codec::NestedVar { counts, .. } => {
                let parent = &b.index[..b.index.len() - 1];
                let siblings = match parent {
                    [] => &branches[..],
                    above => branch_at(branches, above).map_or(&[][..], |p| &p.branches),
                };
                b.count2_at
                    .0
                    .and_then(|p| places.get(&p).copied())
                    .or_else(|| siblings.iter().find(|s| s.name == *counts))
                    .or_else(|| nearest(branches, &b.index, &|c| c.name == *counts))
                    .map(|c| c.unique_name().to_owned())
            }
            _ => None,
        };
        found.push((b.index.clone(), counted, array));
    }
    for (at, counted, array) in found {
        let Some(b) = branch_at_mut(branches, &at) else {
            continue;
        };
        for (l, c) in b.leaves.iter_mut().zip(counted) {
            l.refs.count_branch = c;
        }
        if let (Some(c), Codec::NestedVar { counts, .. }) = (array, &mut b.codec) {
            *counts = c;
        }
    }
}

/// The first branch that `holds` under the parent of the branch at `from`,
/// in lookup order (children before grandchildren), then under its
/// grandparent, and so on to the whole tree (the whole tree alone when
/// `from` is empty): a count named by a leaf without a reference to it, of
/// which two parents may have one (each split object's `fN`); the nearest
/// is its own.
fn nearest<'b>(
    branches: &'b [Branch],
    from: &[usize],
    holds: &dyn Fn(&Branch) -> bool,
) -> Option<&'b Branch> {
    (0..from.len().max(1)).rev().find_map(|depth| {
        let scope = match from.get(..depth).unwrap_or_default() {
            [] => branches,
            above => &branch_at(branches, above)?.branches,
        };
        lookup_order(scope)
            .iter()
            .filter_map(|at| branch_at(scope, at))
            .find(|b| holds(b))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReadOptions;

    /// A basket of 8 entries from `start`, of `data` bytes and offsets.
    fn held(start: u64, data: usize) -> (BasketRef, Arc<basket::Basket>) {
        let basket = basket::Basket {
            data: vec![0; data].into(),
            offsets: Some(vec![0; 9]),
            entries: 8,
            entry_size: 0,
            uncompressed: data,
            key_len: 0,
            displacements: None,
            key: None,
            io_bits: None,
        };
        let at = BasketRef {
            entries: start..start + 8,
            loc: Loc::Disk {
                seek: FileOffset::new(start),
                bytes: 1,
            },
        };
        (at, Arc::new(basket))
    }

    fn kept(kept: &Kept) -> (Vec<u64>, u64) {
        let next = kept.next.as_ref().expect("a batch follows");
        let next = next.lock().expect("lock");
        let starts = next.baskets.values().map(|k| k.at.entries.start);
        let mut starts: Vec<u64> = starts.collect();
        starts.sort_unstable();
        (starts, next.bytes)
    }

    /// What is kept is counted, offsets included, with what the batch before
    /// kept and is still held; one in both, once.
    #[test]
    fn baskets_kept_are_counted_with_those_of_the_batch_before() {
        // With its offsets, 8 bytes each.
        const ONE: u64 = 100 + 9 * 8;
        let reader = Kept {
            next: Some(Arc::default()),
            ..Kept::default()
        };
        let first = reader.begin(false);
        let [a, b, c] = [0, 8, 16].map(|start| held(start, 100));
        let most = 2 * ONE;
        let keep = |kept: &Kept, branch: usize, (at, basket): &(BasketRef, Arc<_>)| {
            kept.keep(&[branch], at, Arc::clone(basket), most);
        };
        keep(&first, 0, &a);
        keep(&first, 0, &a);
        assert_eq!(kept(&first), (vec![0], ONE));
        keep(&first, 1, &b);
        // No room for a third.
        keep(&first, 2, &c);
        assert_eq!(kept(&first), (vec![0, 8], most));

        // What is read aside is not kept.
        let aside = first.aside();
        keep(&aside, 0, &c);
        assert_eq!(aside.before.len(), 0);
        assert_eq!(kept(&first), (vec![0, 8], most));

        // The same again, and none beside them while they are held.
        let second = first.begin(false);
        assert_eq!(kept(&second), (vec![], most));
        assert_eq!(second.before.len(), 2);
        keep(&second, 0, &a);
        keep(&second, 0, &a);
        keep(&second, 1, &c);
        assert_eq!(kept(&second), (vec![0], most));

        // What no batch ends in any more is not held.
        let third = second.begin(false);
        assert_eq!(third.before.len(), 1);
        keep(&third, 1, &c);
        assert_eq!(kept(&third), (vec![16], most));
        // Nothing is kept by the last, which has what was.
        let last = third.begin(true);
        assert_eq!(last.before.len(), 1);
        assert!(last.next.is_none());
        keep(&last, 0, &a);
        assert_eq!(kept(&third), (vec![], ONE));
    }

    /// A batch read after a later one began keeps nothing: what it kept would
    /// not be counted right, nor let go of after the last batch.
    #[test]
    fn a_batch_read_late_keeps_nothing() {
        let reader = Kept {
            next: Some(Arc::default()),
            ..Kept::default()
        };
        let [a, b] = [0, 8].map(|start| held(start, 100));
        let keep = |kept: &Kept, (at, basket): &(BasketRef, Arc<_>)| {
            kept.keep(&[0], at, Arc::clone(basket), 1000);
        };
        let first = reader.begin(false);
        keep(&first, &a);
        let second = reader.begin(false);
        let third = reader.begin(false);
        // The basket it had is not counted for the third.
        keep(&second, &a);
        keep(&first, &b);
        assert_eq!(kept(&third), (vec![], 0));
        keep(&third, &b);
        keep(&second, &a);
        assert_eq!(kept(&third).0, [8]);
        // Nor after the last began.
        let last = reader.begin(true);
        keep(&third, &b);
        assert_eq!(last.before.len(), 1);
        assert_eq!(kept(&third).0, [0; 0]);
    }

    /// Only a basket on disk that holds more than the batch is kept, and
    /// only for a batch that follows.
    #[test]
    fn a_basket_is_kept_if_the_next_batch_may_need_it() {
        let data =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_trees.root");
        let file = File::open(data, ReadOptions::new()).expect("open");
        let tree = file.tree("events").expect("tree");
        let (at, one) = held(0, 1);
        let embedded = BasketRef {
            entries: 0..8,
            loc: Loc::Embedded(one),
        };
        assert!(tree.keeper(&at, 7).is_none());
        let reader = tree.keeping();
        let batch = reader.next_batch(false);
        assert!(batch.keeper(&at, 7).is_some());
        assert!(batch.keeper(&at, 8).is_none());
        assert!(batch.keeper(&embedded, 7).is_none());
        assert!(reader.next_batch(true).keeper(&at, 7).is_none());
    }

    /// A branch of nothing: no leaves, sub-branches, baskets or element.
    pub(crate) fn bare(name: &str, class: &str) -> Branch {
        Branch {
            name: name.to_owned(),
            title: String::new(),
            class: class.to_owned(),
            leaves: Vec::new(),
            branches: Vec::new(),
            entries: 1,
            baskets: Vec::new(),
            tot_bytes: 0,
            zip_bytes: 0,
            element: None,
            object_class: None,
            file_name: None,
            interpretation: Err(Unread::Why("not resolved".to_owned())),
            codec: Codec::Plain { header: 0 },
            empty_before: false,
            unique: None,
            path: name.to_owned(),
            index: Vec::new(),
            at: Seen::default(),
            count2_at: Seen::default(),
        }
    }

    pub(crate) fn element(kind: i32, id: i32) -> ElementInfo {
        ElementInfo {
            kind,
            id,
            streamer_type: -1,
            class_name: "Event".to_owned(),
            class_version: 1,
            checksum: None,
            clones_name: "Hit".to_owned(),
        }
    }

    fn basket() -> BasketRef {
        BasketRef {
            loc: Loc::Disk {
                seek: FileOffset::new(100),
                bytes: 10,
            },
            entries: 0..1,
        }
    }

    /// The tree `name` of the fixture `fixture`, its branches changed by
    /// `change` before any is looked up.
    pub(crate) fn reshaped(fixture: &str, name: &str, change: impl FnOnce(&mut [Branch])) -> Tree {
        let path = format!("{}/tests/data/{fixture}.root", env!("CARGO_MANIFEST_DIR"));
        let mut tree = File::open(path, ReadOptions::new())
            .expect("open")
            .tree(name)
            .expect("tree");
        let inner = Arc::get_mut(&mut tree.inner).expect("the only handle");
        change(&mut inner.branches);
        tree
    }

    /// Changes `b` and every branch in it.
    pub(crate) fn every(b: &mut Branch, change: &mut impl FnMut(&mut Branch)) {
        change(b);
        for c in &mut b.branches {
            every(c, change);
        }
    }

    /// The top-level branch `name`.
    pub(crate) fn top<'b>(branches: &'b mut [Branch], name: &str) -> &'b mut Branch {
        branches
            .iter_mut()
            .find(|b| b.name == name)
            .unwrap_or_else(|| unreachable!("no branch {name}"))
    }

    /// A group none of whose members reads stands for no column; it is not
    /// refused as one whose members hold none of the entries.
    #[test]
    fn groups_of_no_readable_member_stand_for_no_column() {
        let tree = reshaped("root_user_tree", "t", |branches| {
            every(top(branches, "event."), &mut |b| {
                b.interpretation = Err(Unread::Why("not read".to_owned()));
            });
        });
        let columns = crate::read::Readable::expand(&tree, "event.").expect("a group");
        assert!(columns.is_empty(), "{columns:?}");
    }

    /// A branch holds nothing when neither it nor any in it has an entry
    /// or a basket: its type need not be read.
    #[test]
    fn branches_of_no_entries_hold_nothing() {
        let empty = |name: &str| {
            let mut b = bare(name, "TBranchElement");
            b.entries = 0;
            b
        };
        let mut parent = empty("p");
        parent.branches.push(empty("p.a"));
        assert!(parent.holds_no_entries());
        parent.branches.push(bare("p.b", "TBranchElement"));
        assert!(!parent.holds_no_entries());
        assert!(parent.holds_none());
        let mut kept = empty("k");
        kept.baskets.push(basket());
        assert!(!kept.holds_no_entries());
    }

    /// Branches and leaves compare by what they hold: where the tree's key
    /// had them, and the branch counting them, are bookkeeping.
    #[test]
    fn branches_compare_by_what_they_hold() {
        let leaf = |at: u8| Leaf {
            name: "x".to_owned(),
            title: "x[n]/F".to_owned(),
            class: "TLeafF".to_owned(),
            len: 1,
            unsigned: false,
            is_counter: false,
            named: false,
            count: Some("n".to_owned()),
            refs: LeafRefs {
                at: Some(u32::from(at)),
                count_at: Some(u32::from(at) + 1),
                count_branch: Some(vec![usize::from(at)]),
            },
        };
        let branch = |at: u8| {
            let mut b = bare("x", "TBranch");
            b.leaves.push(leaf(at));
            b.at = Seen(Some(u32::from(at)));
            b.count2_at = Seen(Some(u32::from(at) + 2));
            b
        };
        assert_eq!(leaf(10), leaf(20));
        assert_eq!(branch(10), branch(20));
        let mut other = branch(10);
        other.entries = 2;
        assert_ne!(other, branch(10));
    }

    /// A `TBranchObject` reads its objects whole, but split it is a group
    /// of its members: one without sub-branches, or with baskets of its
    /// own, is not split.
    #[test]
    fn object_branches_are_split_by_their_sub_branches_alone() {
        let object = |subs: bool, baskets: bool| {
            let mut b = bare("o", "TBranchObject");
            b.object_class = Some("TNamed".to_owned());
            b.leaves.push(Leaf {
                name: "o".to_owned(),
                title: "o".to_owned(),
                class: "TLeafObject".to_owned(),
                len: 1,
                unsigned: false,
                is_counter: false,
                named: true,
                count: None,
                refs: LeafRefs::default(),
            });
            if subs {
                b.branches.push(bare("o.fName", "TBranch"));
            }
            if baskets {
                b.baskets.push(basket());
            }
            b.interpret_object().map(|(i, _)| i)
        };
        let whole = Ok(Interpretation::Objects {
            class: "TNamed".to_owned(),
        });
        assert_eq!(object(false, false), whole);
        assert_eq!(object(false, true), whole);
        assert_eq!(object(true, true), whole);
        assert!(object(true, false).is_err());
    }

    /// What a branch reads as: a split object names its class, at `fID` -1
    /// of `fType` 0 only; a count of a split collection says it counts
    /// only when it has members.
    #[test]
    fn groups_and_counts_say_what_they_read_as() {
        let group = |kind: i32, id: i32| {
            let mut b = bare("event", "TBranchElement");
            b.element = Some(element(kind, id));
            b.branches.push(bare("event.fX", "TBranchElement"));
            b.reads_as()
        };
        assert_eq!(group(0, -1), "Value (Event), or its 1 sub-branches");
        assert_eq!(group(0, 0), "Value, or its 1 sub-branches");
        assert_eq!(group(1, -1), "Value, or its 1 sub-branches");
        let count = |members: bool| {
            let mut b = bare("hits", "TBranchElement");
            b.element = Some(element(3, -1));
            b.interpretation = Ok(Interpretation::Primitive(Scalar::I32));
            if members {
                b.branches.push(bare("hits.fE", "TBranchElement"));
            }
            b.reads_as()
        };
        assert_eq!(count(true), "i32 (counts), or Value (its Hit items)");
        assert_eq!(count(false), "i32");
    }

    /// A member found by its branch's name where `fID` counts members the
    /// file's description lacks, and by `fID` where the name is not one.
    #[test]
    fn members_are_found_by_name_then_by_id() {
        let elements = vec![
            streamer::StreamerElement::new_scalar("fA", Scalar::I32),
            streamer::StreamerElement::new_scalar("fB", Scalar::F64),
        ];
        let info = StreamerInfo::new_class(9, "State", 1, elements, |_, _| None);
        let name =
            |branch: &str, id| member_named(branch, id, &info).map(|el| el.name().to_owned());
        // `fID` 3: the writer had two members more.
        assert_eq!(name("obj.data_.m_state.fB", 3).as_deref(), Some("fB"));
        assert_eq!(name("obj.data_.m_state.fA[2]", 1).as_deref(), Some("fA"));
        assert_eq!(name("obj.renamed", 1).as_deref(), Some("fB"));
        assert_eq!(name("obj.renamed", 3), None);
    }

    /// A whole object of a class of a template is its members, as one of
    /// any class is; a collection has its own header.
    #[test]
    fn whole_objects_of_templates_are_their_members() {
        for class in [
            "pair<edm::Hash<1>,edm::ParameterSetBlob>",
            "KeyedContainer<A,B<C> >",
        ] {
            let (_, codec) = whole(class, false, 11, Said::Nothing);
            assert!(
                matches!(codec, Codec::Members { version: 11, .. }),
                "{class}"
            );
        }
        let (_, codec) = whole("map<int,Thing>", false, 6, Said::Nothing);
        assert!(matches!(codec, Codec::Typed(_)));
    }

    /// Counts from another branch that the entry's bytes do not bear out.
    #[test]
    fn outside_counts_are_borne_out_by_the_entry() {
        let fields = [LeafField::Outside {
            name: "x".to_owned(),
            scalar: Scalar::I32,
            inner: 1,
            counter: "n".to_owned(),
        }];
        let bytes = [0, 0, 0, 1, 0, 0, 0, 2];
        let read = |n: usize| {
            let mut outside = HashMap::from([("n".to_owned(), VecDeque::from([n]))]);
            decode_leaf_list(&mut RBuffer::new(&bytes, 0), &fields, &mut outside)
        };
        let x = read(2).expect("two");
        let x = x.as_object().and_then(|o| o.get("x")).cloned();
        assert_eq!(x, Some(Value::Array(Scalars::I32(vec![1, 2]))));
        assert_eq!(
            read(1).expect_err("bytes left").kind(),
            ErrorKind::Malformed
        );
        assert!(read(3).is_err());
        // No more counts than entries.
        let mut none = HashMap::from([("n".to_owned(), VecDeque::new())]);
        assert!(decode_leaf_list(&mut RBuffer::new(&bytes, 0), &fields, &mut none).is_err());
    }

    /// The `fBits` of a referenced object take six bytes: entries read in
    /// a basket without entry offsets are walked to from its first.
    #[test]
    fn bits_of_referenced_objects_are_walked_to() {
        let mut data = Vec::new();
        for bits in [0x18_u32, 0, 0x18, 0x10] {
            data.extend_from_slice(&bits.to_be_bytes());
            if bits & 0x10 != 0 {
                data.extend_from_slice(&1_u16.to_be_bytes());
            }
        }
        let offsets = vec![0, 6, 10, 16, 22];
        let mut basket = basket::Basket {
            data: data.clone().into(),
            offsets: None,
            entries: 4,
            entry_size: 4,
            uncompressed: data.len(),
            key_len: 0,
            displacements: None,
            key: None,
            io_bits: None,
        };
        for with_offsets in [false, true] {
            if with_offsets {
                basket.offsets = Some(offsets.clone());
            }
            let mut values = None;
            push_bit_values(&basket, 1..4, &mut values).expect("bits");
            assert_eq!(
                values,
                Some(Scalars::U32(vec![0, 0x18, 0x10])),
                "{with_offsets}"
            );
            let mut values = None;
            push_bit_values(&basket, 3..4, &mut values).expect("bits");
            assert_eq!(values, Some(Scalars::U32(vec![0x10])), "{with_offsets}");
        }
        // Past the end: an error, not a panic.
        basket.offsets = None;
        assert!(push_bit_values(&basket, 4..5, &mut None).is_err());
    }

    /// The entries of the baskets a branch lists, `kept` of them in the
    /// tree object after those written, as ROOT keeps them.
    fn refs(entries: u64, starts: &[i64], written: i32, kept: usize) -> Result<Vec<Range<u64>>> {
        let embedded = basket::tests::embedded(4, &[0; 12], None);
        let from = usize::try_from(written).unwrap_or(0);
        let slots: Vec<usize> = (from..from + kept).collect();
        let seeks = vec![1000; starts.len()];
        refs_at(entries, starts, &seeks, written, &slots, &embedded)
    }

    /// As [`refs`], with the baskets' positions, and the slots of the tree
    /// object's baskets (by basket number, the others empty), each `embedded`.
    fn refs_at(
        entries: u64,
        starts: &[i64],
        seeks: &[i64],
        written: i32,
        slots: &[usize],
        embedded: &[u8],
    ) -> Result<Vec<Range<u64>>> {
        refs_kept_as("TBasket", entries, starts, seeks, written, slots, embedded)
    }

    /// As [`refs_at`], the tree object's baskets kept as objects of `class`.
    fn refs_kept_as(
        class: &str,
        entries: u64,
        starts: &[i64],
        seeks: &[i64],
        written: i32,
        slots: &[usize],
        embedded: &[u8],
    ) -> Result<Vec<Range<u64>>> {
        let n = starts.len();
        let last = slots.iter().max().map_or(0, |&s| s + 1);
        let kept = (0..last)
            .map(|slot| {
                if slots.contains(&slot) {
                    Value::Opaque {
                        class: class.to_owned(),
                        bytes: embedded.to_vec(),
                    }
                } else {
                    Value::Null
                }
            })
            .collect();
        let branch = DynObject::new("TBranch")
            .with("fWriteBasket", written)
            .with("fBasketBytes", Scalars::I32(vec![100; n]))
            .with("fBasketEntry", Scalars::I64(starts.to_vec()))
            .with("fBasketSeek", Scalars::I64(seeks.to_vec()))
            .with(
                "fBaskets",
                Value::Object(Box::new(stored::obj_array(0, kept))),
            );
        let refs = basket_refs(&branch, entries)?;
        Ok(refs.into_iter().map(|b| b.entries).collect())
    }

    /// Those on disk end where the next one starts, if the table says so;
    /// those in the tree's object, of three entries each here, follow.
    #[test]
    fn baskets_follow_one_another() {
        let ok = |entries, starts: &[i64], written, kept| {
            refs(entries, starts, written, kept).expect("baskets")
        };
        assert_eq!(ok(9, &[0, 4, 9, 0], 2, 0), [0..4, 4..9]);
        assert_eq!(ok(10, &[0, 4, 7, 0], 2, 1), [0..4, 4..7, 7..10]);
        assert_eq!(ok(10, &[0, 4], 1, 2), [0..4, 4..7, 7..10]);
        assert_eq!(ok(6, &[0, 0], 0, 2), [0..3, 3..6]);
        // No such thing as a next one: the last holds the rest.
        for next in [0, 4, 10, -1] {
            assert_eq!(ok(9, &[0, 4, next], 2, 0), [0..4, 4..9], "{next}");
        }
        assert_eq!(ok(9, &[0, 4], 2, 0), [0..4, 4..9]);
        // An empty one, and those that cannot be.
        assert_eq!(ok(9, &[0, 4, 4, 9], 3, 0), [0..4, 4..4, 4..9]);
        for starts in [&[0, 4, 3, 9][..], &[0, 10, 11, 12], &[0, -1, 4, 9]] {
            let e = refs(9, starts, 3, 0).expect_err("baskets");
            assert_eq!(e.kind(), ErrorKind::Malformed, "{starts:?}: {e}");
        }
    }

    /// A tree kept in memory, then saved: `fWriteBasket` counts baskets
    /// that have no position, all in the tree object (uproot-issue187,
    /// issue232, issue60).
    #[test]
    fn baskets_of_no_position_are_in_the_tree_object() {
        let embedded = basket::tests::embedded(4, &[0; 12], None);
        let ok = |seeks: &[i64], written, slots: &[usize]| {
            refs_at(9, &[0, 3, 6], seeks, written, slots, &embedded).expect("baskets")
        };
        assert_eq!(ok(&[0, 0, 0], 2, &[0, 1, 2]), [0..3, 3..6, 6..9]);
        assert_eq!(ok(&[1000, 0, 0], 2, &[1, 2]), [0..3, 3..6, 6..9]);
        assert_eq!(ok(&[1000, 2000, 0], 2, &[2]), [0..3, 3..6, 6..9]);
    }

    /// The tree object's baskets are by basket number: one in the slot of a
    /// basket on disk is not read again, an empty slot is skipped, and each
    /// starts where `fBasketEntry` says.
    #[test]
    fn baskets_kept_are_by_basket_number() {
        let bad = [0xff; 7];
        let got = refs_at(9, &[0, 4, 9], &[1000, 1000, 0], 2, &[0, 1], &bad).expect("baskets");
        assert_eq!(got, [0..4, 4..9]);
        let embedded = basket::tests::embedded(4, &[0; 12], None);
        let starts = [0, 3, 6, 6];
        let got = refs_at(9, &starts, &[1000, 0, 0, 0], 1, &[1, 3], &embedded).expect("baskets");
        assert_eq!(got, [0..3, 3..6, 6..9]);
        // One that starts past the entries is not read, not put after the
        // one before.
        let seeks = [1000, 0, 0];
        let got = refs_at(9, &[0, 3, 12], &seeks, 1, &[1, 2], &embedded).expect("baskets");
        assert_eq!(got, [0..3, 3..6]);
        // One that starts after the one before ends leaves a gap.
        let e = refs_at(9, &[0, 3, 7], &seeks, 1, &[1, 2], &embedded).expect_err("a gap");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert!(
            e.to_string().contains("entries 6..7 are in no basket"),
            "{e}"
        );
    }

    /// The last basket on disk, a key alone, holds no entry when the next,
    /// in the tree object, starts where it does; else it holds the rest.
    #[test]
    fn an_empty_last_basket_on_disk_is_followed_by_those_kept() {
        let embedded = basket::tests::embedded(4, &[0; 12], None);
        let seeks = [1000, 1000, 0];
        let got = refs_at(7, &[0, 4, 4], &seeks, 2, &[2], &embedded).expect("baskets");
        assert_eq!(got, [0..4, 4..4, 4..7]);
        let got = refs_at(7, &[0, 4, 4], &seeks, 2, &[], &embedded).expect("baskets");
        assert_eq!(got, [0..4, 4..7]);
    }

    /// Only `TBasket`s of the tree object are baskets: an object of another
    /// class kept there is not read as one.
    #[test]
    fn only_tbaskets_in_the_tree_object_are_baskets() {
        let embedded = basket::tests::embedded(4, &[0; 12], None);
        let got = refs_kept_as("TBasket", 7, &[0, 4], &[1000, 0], 1, &[1], &embedded);
        assert_eq!(got.expect("baskets"), [0..4, 4..7]);
        let got = refs_kept_as("TObjString", 7, &[0, 4], &[1000, 0], 1, &[1], &embedded);
        assert_eq!(got.expect("baskets"), [Range { start: 0, end: 4 }]);
    }

    /// Baskets on disk that hold every entry: what the tree object holds
    /// after them starts past the last entry and is not decoded
    /// (uproot-issue413 has baskets there that do not).
    #[test]
    fn baskets_kept_besides_all_entries_are_not_read() {
        let bad = [0xff; 7];
        let got = refs_at(9, &[0, 9], &[1000, 0], 1, &[1], &bad).expect("baskets");
        assert_eq!(got, [Range { start: 0, end: 9 }]);
        assert!(refs_at(12, &[0, 9], &[1000, 0], 1, &[1], &bad).is_err());
    }

    /// A collection stored element by element: none in an empty entry, which
    /// has no header either.
    #[test]
    fn elements_read_to_the_end_of_their_entry() {
        let mut data = vec![0; 6]; // a byte count and a version
        data.extend_from_slice(&[2, b'a', b'b', 0]); // two strings
        let basket = basket::Basket {
            entries: 2,
            offsets: Some(vec![0, 0, data.len()]),
            data: data.into(),
            entry_size: 0,
            uncompressed: 10,
            key_len: 0,
            displacements: None,
            key: None,
            io_bits: None,
        };
        let mut cx = bare_cx();
        let codec = Codec::Elements {
            item: "string".to_owned(),
        };
        let parsed = streamer::CppType::parse("string");
        let mut entry =
            |e| decode_entry(&basket, e, &codec, Some(&parsed), &mut cx).expect("entry");
        assert_eq!(entry(0), Value::List(Vec::new()));
        let text = |s: &str| Value::String(s.to_owned());
        assert_eq!(entry(1), Value::List(vec![text("ab"), text("")]));
    }

    /// A context for decoding entries, of no class descriptions but the
    /// built-in ones.
    fn bare_cx() -> DecodeCx {
        DecodeCx {
            set: Arc::default(),
            decoders: Arc::default(),
            on_mismatch: OnMismatch::Fail,
            deep: Deep::read(false),
            diagnostics: Vec::new(),
            counts: VecDeque::new(),
            outside: HashMap::new(),
            left: 1000,
            names: HashSet::new(),
        }
    }

    /// A basket of one empty entry.
    fn one_empty_entry() -> basket::Basket {
        basket::Basket {
            entries: 1,
            offsets: Some(vec![0, 0]),
            data: bytes::Bytes::new(),
            entry_size: 0,
            uncompressed: 0,
            key_len: 0,
            displacements: None,
            key: None,
            io_bits: None,
        }
    }

    /// An empty entry of an object, or of a value behind its header, is
    /// null: some writers store nothing for a member.
    #[test]
    fn empty_entries_of_objects_are_null() {
        let basket = one_empty_entry();
        let named = || "TNamed".to_owned();
        for codec in [
            Codec::Object(named()),
            Codec::Embedded(named()),
            Codec::Streamed {
                class: named(),
                named: false,
            },
            Codec::Pointer,
        ] {
            let v = decode_entry(&basket, 0, &codec, None, &mut bare_cx());
            assert_eq!(v.expect("null"), Value::Null, "{codec:?}");
        }
        let parsed = streamer::CppType::parse("vector<int>");
        let typed = Codec::Typed("vector<int>".to_owned());
        let v = decode_entry(&basket, 0, &typed, Some(&parsed), &mut bare_cx());
        assert_eq!(v.expect("null"), Value::Null);
    }

    /// The objects of a `T* a; //[n]` member of each element of a split
    /// collection: an entry of no bytes holds none, as its counts say;
    /// counts of some are refused.
    #[test]
    fn nested_loops_of_no_bytes_hold_no_objects() {
        let basket = one_empty_entry();
        let codec = Codec::NestedLoop {
            element: Box::new(streamer::StreamerElement::new_scalar("fHits", Scalar::I32)),
            counts: "fN".to_owned(),
        };
        let entry = |counts: Vec<usize>| {
            let mut cx = bare_cx();
            cx.counts.push_back(counts);
            decode_entry(&basket, 0, &codec, None, &mut cx)
        };
        let none = Value::List(Vec::new());
        assert_eq!(
            entry(vec![0, 0]).expect("none"),
            Value::List(vec![none.clone(), none])
        );
        let e = entry(vec![0, 2]).expect_err("some");
        assert_eq!(
            e.to_string(),
            "no bytes for the objects of fHits, which its counts say there are"
        );
    }

    /// Jagged values of every on-disk size, a packed `Float16_t`'s 3 bytes
    /// included: entries of 1, 0 and 2 values.
    #[test]
    fn jagged_entries_count_values_of_any_size() {
        for scalar in [
            Scalar::U8,
            Scalar::I16,
            Scalar::F32,
            Scalar::F64,
            Scalar::Float16(Packing::Bits(12)),
        ] {
            let size = scalar.size();
            let basket = basket::Basket {
                data: vec![0_u8; 3 * size].into(),
                offsets: Some(vec![0, size, size, 3 * size]),
                entries: 3,
                entry_size: 0,
                uncompressed: 3 * size,
                key_len: 0,
                displacements: None,
                key: None,
                io_bits: None,
            };
            let (mut offsets, mut values) = (vec![0], None);
            push_jagged(&basket, 0..3, 0, scalar, 1, &mut offsets, &mut values).expect("decode");
            assert_eq!(offsets, [0, 1, 1, 3], "{scalar:?}");
            assert_eq!(values.map(|v| v.len()), Some(3), "{scalar:?}");
            // An entry that is not a whole number of values (any byte count
            // is, for 1-byte values).
            if size == 1 {
                continue;
            }
            let ragged = basket::Basket {
                offsets: Some(vec![0, size + 1, size + 1, 3 * size]),
                ..basket
            };
            let (mut offsets, mut values) = (vec![0], None);
            assert!(
                push_jagged(&ragged, 0..3, 0, scalar, 1, &mut offsets, &mut values).is_err(),
                "{scalar:?}"
            );
        }
    }

    /// A whole object of a class of a template the file does not describe
    /// is kept undecoded; one it describes is its members, and one of a
    /// class of no template, undescribed, is refused.
    #[test]
    fn undescribed_classes_of_templates_are_kept_undecoded() {
        let pair = StreamerInfo::new_class(
            9,
            "pair<int,int>",
            1,
            vec![
                streamer::StreamerElement::new_scalar("first", Scalar::I32),
                streamer::StreamerElement::new_scalar("second", Scalar::I32),
            ],
            |_, _| None,
        );
        let mut cx = DecodeCx {
            set: Arc::new(StreamerSet::new(vec![pair])),
            ..bare_cx()
        };
        let mut entry = |class: &str, data: &[u8]| {
            let basket = basket::Basket {
                entries: 1,
                offsets: Some(vec![0, data.len()]),
                data: data.to_vec().into(),
                entry_size: 0,
                uncompressed: data.len(),
                key_len: 0,
                displacements: None,
                key: None,
                io_bits: None,
            };
            let codec = Codec::Members {
                class: class.to_owned(),
                version: 1,
                said: Said::Nothing,
            };
            decode_entry(&basket, 0, &codec, None, &mut cx)
        };
        // A byte count and a version, then what is kept.
        let v = entry("KeyedContainer<A,B>", &[0x40, 0, 0, 6, 0, 1, 0, 0, 0, 7]);
        assert!(matches!(v, Ok(Value::Opaque { .. })), "{v:?}");
        // Two ints, with no header.
        let v = entry("pair<int,int>", &[0, 0, 0, 1, 0, 0, 0, 2]).expect("pair");
        let second = v
            .as_object()
            .and_then(|p| p.get("second"))
            .and_then(Value::as_i64);
        assert_eq!(second, Some(2));
        assert!(entry("Thing", &[0x40, 0, 0, 6, 0, 1, 0, 0, 0, 7]).is_err());
    }

    /// The branch of a `std::string` member: behind a header as an STL
    /// member (300) or behind a pointer (kSTLp, 71), the string alone as
    /// `kSTLstring` (365).
    #[test]
    fn strings_of_members_have_a_header_as_written() {
        let header = |el: &streamer::StreamerElement, streamer_type| {
            let e = ElementInfo {
                streamer_type,
                ..element(0, 0)
            };
            let (interpretation, codec) = bare("s", "TBranchElement")
                .interpret_member(&e, el)
                .expect("a string");
            assert!(matches!(interpretation, Interpretation::Strings));
            codec
        };
        let at = |header| Codec::Plain { header };
        let stl = streamer::StreamerElement::new_std_string("fS");
        assert_eq!(header(&stl, 300), at(6));
        let pointer = streamer::StreamerElement::new_string_pointer("fS");
        assert_eq!(header(&pointer, 71), at(6));
        let alone = streamer::StreamerElement::new_pair_string("fS");
        assert_eq!(header(&alone, 365), at(0));
    }

    /// Twins read by their paths; siblings of one name, whose paths are
    /// alike, by their class; the counts of an array are its sibling's.
    #[test]
    fn twins_have_names_of_their_own() {
        let member = |name: &str, class: &str| {
            let mut b = bare(name, "TBranchElement");
            b.element = Some(ElementInfo {
                kind: 0,
                id: 0,
                streamer_type: 0,
                class_name: class.to_owned(),
                class_version: 1,
                checksum: None,
                clones_name: String::new(),
            });
            b
        };
        let parent = |name: &str| {
            let mut p = bare(name, "TBranchElement");
            p.branches.push(member("fN", "Inner"));
            let mut v = member("fV", "Inner");
            v.codec = Codec::NestedVar {
                scalar: Scalar::F32,
                counts: "fN".to_owned(),
            };
            p.branches.push(v);
            p
        };
        let mut hits = bare("hits", "TBranchElement");
        hits.branches.push(member("hits.fBits", "TObject"));
        hits.branches.push(member("hits.fBits", "BitsHit"));
        let mut branches = vec![parent("a"), parent("b"), hits];
        let mut said = Vec::new();
        name_branches(&mut branches, &mut said);
        let names = |b: &Branch| -> Vec<String> {
            b.branches
                .iter()
                .map(|b| b.unique_name().to_owned())
                .collect()
        };
        assert_eq!(names(&branches[0]), ["fN", "fV"]);
        assert_eq!(names(&branches[1]), ["b/fN", "b/fV"]);
        assert_eq!(names(&branches[2]), ["hits.fBits", "hits.BitsHit::fBits"]);
        assert_eq!(branches[1].branches[1].path(), "b/fV");
        let Codec::NestedVar { counts, .. } = &branches[1].branches[1].codec else {
            unreachable!("not an array")
        };
        assert_eq!(counts, "b/fN");
        // Only the siblings' is said: a path is as uproot names it.
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(branches[1].branches[1].index, [1, 1]);
    }

    /// The counts of an array of each item are its sibling's, though a
    /// branch in it has the name too.
    #[test]
    fn counts_of_arrays_are_their_siblings() {
        let mut v = bare("fV", "TBranchElement");
        v.codec = Codec::NestedVar {
            scalar: Scalar::F32,
            counts: "fN".to_owned(),
        };
        v.branches.push(bare("fN", "TBranchElement"));
        let mut p = bare("p", "TBranchElement");
        p.branches = vec![bare("fN", "TBranchElement"), v];
        let mut branches = vec![p];
        name_branches(&mut branches, &mut Vec::new());
        assert_eq!(branches[0].branches[1].branches[0].unique_name(), "p/fV/fN");
        let Codec::NestedVar { counts, .. } = &branches[0].branches[1].codec else {
            unreachable!("not an array")
        };
        assert_eq!(counts, "fN");
    }

    /// A branch of `name` holding `subs`.
    fn holding(name: &str, subs: Vec<Branch>) -> Branch {
        let mut b = bare(name, "TBranchElement");
        b.branches = subs;
        b
    }

    /// Every branch's unique name, in lookup order, after naming them.
    fn unique_names(branches: &mut [Branch]) -> Vec<String> {
        name_branches(branches, &mut Vec::new());
        lookup_order(branches)
            .iter()
            .filter_map(|at| branch_at(branches, at))
            .map(|b| b.unique_name().to_owned())
            .collect()
    }

    /// A branch named as another's path gives the name way to it: no two
    /// share one, and the path finds the branch it is the path of.
    #[test]
    fn a_name_that_is_a_path_gives_way() {
        let mut branches = vec![
            holding("a", vec![bare("fX", "TBranch"), bare("b", "TBranch")]),
            holding("x", vec![bare("b/fX", "TBranch")]),
            holding("b", vec![bare("fX", "TBranch")]),
            bare("a/b", "TBranch"),
        ];
        let names = unique_names(&mut branches);
        let distinct: HashSet<&String> = names.iter().collect();
        assert_eq!(distinct.len(), names.len(), "{names:?}");
        assert_eq!(branches[1].branches[0].unique_name(), "x/b/fX");
        assert_eq!(branches[2].branches[0].unique_name(), "b/fX");
        // `a/b` and `a`'s `b`, whose name the top level's `b` has, share a
        // path: each is numbered, and the path finds `a`'s.
        assert_eq!(branches[3].unique_name(), "a/b#2");
        assert_eq!(branches[0].branches[1].unique_name(), "a/b#3");
        let names = Names::of(&branches);
        assert_eq!(names.paths["b/fX"], [2, 0]);
        assert_eq!(names.paths["a/b"], [0, 1]);
        assert_eq!(names.unique["a/b#2"], [3]);
    }

    /// A name is the first among a branch's sub-branches before theirs, as
    /// uproot finds it: `p/n`, not `p/q/n`, though `q` comes first.
    #[test]
    fn names_are_looked_up_level_by_level() {
        let mut branches = vec![holding(
            "p",
            vec![
                holding("q", vec![bare("n", "TBranch")]),
                bare("n", "TBranch"),
            ],
        )];
        unique_names(&mut branches);
        assert_eq!(branches[0].branches[1].unique_name(), "n");
        assert_eq!(branches[0].branches[0].branches[0].unique_name(), "p/q/n");
    }

    /// Siblings of one name: by their class, or numbered.
    #[test]
    fn siblings_of_one_name_have_names_of_their_own() {
        let member = |name: &str| {
            let mut b = bare(name, "TBranchElement");
            b.element = Some(ElementInfo {
                kind: 0,
                id: 0,
                streamer_type: 0,
                class_name: "C".to_owned(),
                class_version: 1,
                checksum: None,
                clones_name: String::new(),
            });
            b
        };
        let mut branches = vec![
            holding("p", vec![member("x"), member("x")]),
            holding("p2", vec![bare("y", "TBranch"), bare("y", "TBranch")]),
            bare("z", "TBranch"),
            bare("z", "TBranch"),
            holding("p3", vec![bare("v.w", "TBranch"), bare("v.w", "TBranch")]),
        ];
        let mut said = Vec::new();
        name_branches(&mut branches, &mut said);
        assert_eq!(branches[0].branches[1].unique_name(), "p/C::x");
        assert_eq!(branches[1].branches[1].unique_name(), "p2/y#2");
        assert_eq!(branches[3].unique_name(), "z#2");
        // A member's name, of no class: numbered too.
        assert_eq!(branches[4].branches[1].unique_name(), "p3/v.w#2");
        assert_eq!(said.len(), 4, "{said:?}");
        assert!(
            said.iter().any(|d| d
                .to_string()
                .contains("branches of `p` share the name `x`: a later one reads by `p/C::x`")),
            "{said:?}"
        );
    }

    /// A count found by name is the nearest: a sibling before a nephew, a
    /// twin's own before its twin's, a grandparent's when its parent has
    /// none.
    #[test]
    fn counts_by_name_are_the_nearest() {
        let leaf = |name: &str| {
            let mut b = bare(name, "TBranch");
            b.leaves.push(Leaf {
                name: name.to_owned(),
                title: name.to_owned(),
                class: "TLeafI".to_owned(),
                len: 1,
                unsigned: false,
                is_counter: true,
                named: false,
                count: None,
                refs: LeafRefs::default(),
            });
            b
        };
        let mut branches = vec![
            holding("a", vec![leaf("n"), bare("x", "TBranch")]),
            holding("b", vec![leaf("n"), bare("x", "TBranch")]),
            holding(
                "g",
                vec![holding("p", vec![bare("x", "TBranch")]), leaf("n")],
            ),
            holding(
                "s",
                vec![
                    holding("q", vec![leaf("n")]),
                    bare("x", "TBranch"),
                    leaf("n"),
                ],
            ),
        ];
        name_branches(&mut branches, &mut Vec::new());
        let holds = |b: &Branch| b.has_leaf("n");
        let count =
            |from: &Branch| nearest(&branches, &from.index, &holds).map(|b| b.path().to_owned());
        assert_eq!(count(&branches[1].branches[1]).as_deref(), Some("b/n"));
        assert_eq!(count(&branches[0].branches[1]).as_deref(), Some("a/n"));
        assert_eq!(
            count(&branches[2].branches[0].branches[0]).as_deref(),
            Some("g/n")
        );
        assert_eq!(count(&branches[3].branches[1]).as_deref(), Some("s/n"));
        // Of a top-level branch, the first in lookup order.
        assert_eq!(count(&branches[0]).as_deref(), Some("a/n"));
    }

    /// The index of count leaves finds what a walk of the branches does,
    /// from every branch: but the branch asked for itself, and those whose
    /// own leaves are counted from outside.
    #[test]
    fn indexed_counters_are_the_nearest() {
        fn tree(depth: usize, next: &mut usize) -> Vec<Branch> {
            (0..3)
                .map(|i| {
                    *next += 1;
                    let subs = if depth > 0 && i != 1 {
                        tree(depth - 1, next)
                    } else {
                        Vec::new()
                    };
                    let mut b = holding(&format!("b{next}"), subs);
                    if *next % 4 == 2 {
                        b.leaves = with_leaf("n", 0, None).leaves;
                        b.leaves.extend(with_leaf("n", 0, None).leaves);
                    }
                    if *next % 8 == 2 {
                        b.codec = Codec::LeafList(vec![LeafField::Outside {
                            name: "y".to_owned(),
                            scalar: Scalar::F32,
                            inner: 1,
                            counter: "m".to_owned(),
                        }]);
                    }
                    b
                })
                .collect()
        }
        let mut branches = tree(3, &mut 0);
        branches.push(with_leaf("x", 1, Some(99)));
        name_branches(&mut branches, &mut Vec::new());
        let names = Names::of(&branches);
        let order = lookup_order(&branches);
        assert!(order.is_sorted_by(|a, b| in_lookup_order(a, b).is_lt()));
        assert!(names.counters["n"].len() > 5);
        let mut own = 0;
        for at in &order {
            let from = branch_at(&branches, at).expect("there");
            let holds =
                |b: &Branch| !core::ptr::eq(b, from) && !b.is_counted_outside() && b.has_leaf("n");
            let walked = nearest(&branches, at, &holds).map(|b| b.index.as_slice());
            assert_eq!(names.nearest_leaf(at, "n"), walked, "{}", from.path);
            own += usize::from(walked.is_some_and(|w| w.len() == at.len() && w.len() > 1));
        }
        assert!(own > 5, "{own} of a sibling");
        assert_eq!(names.nearest_leaf(&[0], "no such leaf"), None);
    }

    /// A branch with one leaf `name`, read at `at`, counted by the leaf
    /// read at `count_at` if any.
    fn with_leaf(name: &str, at: u32, count_at: Option<u32>) -> Branch {
        let mut b = bare(name, "TBranch");
        b.leaves.push(Leaf {
            name: name.to_owned(),
            title: name.to_owned(),
            class: "TLeafI".to_owned(),
            len: 1,
            unsigned: false,
            is_counter: count_at.is_none(),
            named: false,
            count: count_at.map(|_| "n".to_owned()),
            refs: LeafRefs {
                at: Some(at),
                count_at,
                count_branch: None,
            },
        });
        b
    }

    /// A leaf's count is the leaf ROOT refers to, though another of its
    /// name is nearer; one the reader refuses is none, not a guess by name.
    #[test]
    fn counted_leaves_follow_their_references() {
        let mut branches = vec![
            holding(
                "a",
                vec![with_leaf("n", 1, None), with_leaf("x", 2, Some(7))],
            ),
            holding("b", vec![with_leaf("n", 7, None)]),
        ];
        name_branches(&mut branches, &mut Vec::new());
        let found = |branches: &[Branch]| {
            let x = &branches[0].branches[1];
            let found = Names::of(branches).counter(branches, x, "n");
            found.map(|b| b.path().to_owned())
        };
        assert_eq!(found(&branches).as_deref(), Some("b/n"));
        let mut refused = branches.clone();
        refused[1].branches[0].codec = Codec::LeafList(vec![LeafField::Outside {
            name: "n".to_owned(),
            scalar: Scalar::I32,
            inner: 1,
            counter: "m".to_owned(),
        }]);
        assert_eq!(found(&refused), None);
        // A split object's leaf refers to the first of the name (as
        // `TTree::GetLeaf` finds it): not followed, the nearest is.
        let mut x = with_leaf("x", 2, Some(7));
        x.element = Some(ElementInfo {
            kind: 0,
            id: 0,
            streamer_type: 0,
            class_name: "C".to_owned(),
            class_version: 1,
            checksum: None,
            clones_name: String::new(),
        });
        branches[0].branches[1] = x;
        name_branches(&mut branches, &mut Vec::new());
        assert_eq!(found(&branches).as_deref(), Some("a/n"));
        // Without where it is, the whole tree.
        let any = |c: &Branch| c.has_leaf("n");
        let found = nearest(&branches, &[], &any).map(Branch::path);
        assert_eq!(found, Some("a/n"));
    }

    /// How many branches reading the first entry of the branch `name` reads.
    fn reads_of(tree: &Tree, name: &str) -> usize {
        let first = core::slice::from_ref(&(0..1));
        let branch = tree.find_branch(name).expect(name);
        tree.reads(branch, false, first).len()
    }

    /// A counter that is itself counted, by itself or in a ring, is an
    /// error that names it: it was read for its own counts without end.
    #[test]
    fn counters_counted_are_refused() {
        let error = |tree: &Tree, name: &str| {
            let error = tree.read(name, 0..1).expect_err("no end of counts");
            assert_eq!(error.kind(), ErrorKind::Malformed, "{error}");
            error.to_string()
        };
        // Baskets without offsets, `y[n]/F`, counted by its own leaf.
        let names_y = |l: &mut Leaf| l.refs.count_branch = Some(vec![2]);
        let own = reshaped("root_odd_layout", "features", |branches| {
            let y = top(branches, "y");
            assert_eq!(y.index, [2]);
            y.leaves[0].count = Some("y".to_owned());
            names_y(&mut y.leaves[0]);
        });
        let said = error(&own, "y");
        assert!(
            said.contains("no branch holds the counter leaf `y`"),
            "{said}"
        );
        // By `n`, counted by `y`.
        let ring = reshaped("root_odd_layout", "features", |branches| {
            let like = top(branches, "y").clone();
            let n = top(branches, "n");
            n.interpretation = like.interpretation;
            n.leaves[0].count = Some("y".to_owned());
            names_y(&mut n.leaves[0]);
        });
        let said = error(&ring, "y");
        assert!(
            said.contains("`n`, which holds the counter leaf `n`, is not a number an entry"),
            "{said}"
        );
        // An array of a split item, counted by itself, and each kind of
        // member counted by the branch of another kind.
        for kind in 0..3 {
            let tree = reshaped("root_twin_names", "t", |branches| {
                for b in branches {
                    every(b, &mut |b| {
                        if b.name == "fHits.fW"
                            && let Codec::NestedVar { counts, .. } = &mut b.codec
                        {
                            "fHits.fW".clone_into(counts);
                            let counts = counts.clone();
                            match kind {
                                0 => {}
                                1 => {
                                    b.codec = Codec::NestedLoop {
                                        element: Box::new(streamer::StreamerElement::new_scalar(
                                            "x",
                                            Scalar::I32,
                                        )),
                                        counts,
                                    }
                                }
                                _ => {
                                    b.codec = Codec::NestedBase {
                                        class: "Hit".to_owned(),
                                        version: 1,
                                        said: Said::Nothing,
                                        counts,
                                    }
                                }
                            }
                        }
                    });
                }
            });
            let said = error(&tree, "fHits.fW");
            assert!(said.contains("count branch `fHits.fW` is not"), "{said}");
            assert_eq!(reads_of(&tree, "fHits.fW"), 1);
        }
    }

    /// A base of each item of a split collection is read with the
    /// collection's branch, which says how many there are.
    #[test]
    fn bases_of_items_are_planned_with_their_collection() {
        let tree = reshaped("root_user_tree", "t", |branches| {
            let hits = top(branches, "hits");
            let counts = hits.name.clone();
            hits.branches[0].codec = Codec::NestedBase {
                class: "Hit".to_owned(),
                version: 1,
                said: Said::Nothing,
                counts,
            };
        });
        let hits = tree.find_branch("hits").expect("hits");
        let base = &hits.branches[0];
        let all = 0..tree.len();
        let reads = tree.reads(base, false, core::slice::from_ref(&all));
        let mut names: Vec<_> = reads.iter().map(|n| n.branch.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["hits", base.name.as_str()]);
    }

    /// What a read plans: the baskets touched, those of what counts them,
    /// over the whole baskets it counts, and each once.
    #[test]
    fn counters_are_planned_over_whole_baskets() {
        assert_eq!(union(vec![5..7, 0..2, 2..3, 6..9, 1..2]), [0..3, 5..9]);
        assert_eq!(union(vec![]), []);
        let tree = reshaped("root_odd_layout", "features", |_| ());
        let (y, n) = (
            tree.find_branch("y").expect("y"),
            tree.find_branch("n").expect("n"),
        );
        let mut cut = 0;
        for e in 0..tree.len() {
            let one = e..e + 1;
            let one = core::slice::from_ref(&one);
            let of_y = y.touched(one).next().expect("a basket");
            let over = core::slice::from_ref(&of_y.entries);
            let wanted = 1 + n.touched(over).count();
            cut += usize::from(wanted > 1 + n.touched(one).count());
            assert_eq!(tree.plan(y, false, one).len(), wanted, "{e}");
        }
        assert!(cut > 0, "the baskets of both have the same entries");
        // Each side of a run.
        assert_eq!(y.touched(&[]).count(), 0);
        let first = y.baskets[0].entries.clone();
        let touched = |run: Range<u64>| y.touched(core::slice::from_ref(&run)).count();
        assert_eq!(touched(first.clone()), 1);
        assert_eq!(touched(first.end..first.end + 1), 1);
        assert_eq!(touched(first.end - 1..first.end + 1), 2);
        assert_eq!(y.touched(&[0..1, tree.len() - 1..tree.len()]).count(), 2);
    }

    /// An array behind a pointer of a split object (`//[fN]`, a byte before
    /// its values) is read with what counts it, and a `vector` alone.
    #[test]
    fn arrays_behind_pointers_are_planned_with_their_counts() {
        let tree = reshaped("root_odd_objects", "pointers", |_| ());
        assert_eq!((reads_of(&tree, "cc.fA"), reads_of(&tree, "cc.fN")), (2, 1));
        let tree = reshaped("root_odd_layout", "features", |_| ());
        assert_eq!((reads_of(&tree, "y"), reads_of(&tree, "vf")), (2, 1));
    }

    /// An array's counts are the branch `fBranchCount2` refers to, though a
    /// sibling has its name; without one, the sibling's, or the nearest's.
    #[test]
    fn array_counts_follow_their_references() {
        let array = |count2_at: Option<u32>| {
            let mut v = bare("fV", "TBranchElement");
            v.codec = Codec::NestedVar {
                scalar: Scalar::F32,
                counts: "fN".to_owned(),
            };
            v.count2_at = Seen(count2_at);
            v
        };
        let at = |mut b: Branch, p: u32| {
            b.at = Seen(Some(p));
            b
        };
        let mut branches = vec![
            holding("z", vec![bare("fN", "TBranch")]),
            holding("p", vec![at(bare("fN", "TBranch"), 8), array(Some(9))]),
            holding("q", vec![at(bare("fN", "TBranch"), 9), array(None)]),
            holding(
                "r",
                vec![holding("s", vec![array(None)]), bare("fN", "TBranch")],
            ),
        ];
        name_branches(&mut branches, &mut Vec::new());
        let counts = |b: &Branch| match &b.codec {
            Codec::NestedVar { counts, .. } => counts.clone(),
            _ => unreachable!("not an array"),
        };
        assert_eq!(counts(&branches[1].branches[1]), "q/fN");
        assert_eq!(counts(&branches[2].branches[1]), "q/fN");
        assert_eq!(counts(&branches[3].branches[0].branches[0]), "r/fN");
    }

    /// A `TBranch` named `b`, of no entries, holding `subs`.
    fn stored_branch(subs: Vec<Value>) -> DynObject {
        DynObject::new("TBranch")
            .with("fName", "b")
            .with("fTitle", "")
            .with("fEntries", 0i64)
            .with("fWriteBasket", 0i32)
            .with("fBranches", stored::obj_array(0, subs))
    }

    /// Branches `levels` deep, each inside the one before; with an id each
    /// (as objects read behind a pointer have), or none.
    fn nested_branches(levels: u32, ids: bool) -> DynObject {
        let mut branch = None;
        for level in 1..=levels {
            let next = stored_branch(branch.map(Value::from).into_iter().collect());
            branch = Some(if ids { next.with_id(level) } else { next });
        }
        branch.expect("a level at least")
    }

    fn build(obj: &DynObject) -> Result<Branch> {
        Branch::from_dyn(
            obj,
            &obj.index(),
            Deep::read(true),
            &mut HashSet::new(),
            0,
            "",
        )
    }

    /// Branches as deep as the limit are built (past a small stack, on a
    /// thread of their own), resolved, named and dropped on a small thread's
    /// stack; one level deeper is refused, whether the branches have ids or
    /// not.
    #[test]
    fn branches_nest_as_deep_as_the_limit() {
        let limit = u32::try_from(MAX_BRANCH_DEPTH).expect("small");
        let names = streamer::on_small_stack(move || {
            let deep = nested_branches(limit, true);
            let mut branches = vec![build(&deep).expect("as deep as the limit")];
            for b in &mut branches {
                b.resolve(&|_, _, _| Ok(None));
            }
            name_branches(&mut branches, &mut Vec::new());
            let mut deepest = &branches[0];
            let mut levels = 1;
            while let Some(b) = deepest.branches.first() {
                deepest = b;
                levels += 1;
            }
            (levels, deepest.path.len())
        });
        assert_eq!(names, (MAX_BRANCH_DEPTH, 2 * MAX_BRANCH_DEPTH - 1));
        for ids in [true, false] {
            let e = build(&nested_branches(limit + 1, ids)).expect_err("too deep");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
            // Named once, by its path: the branches it is in, then itself.
            let path = vec!["b"; MAX_BRANCH_DEPTH + 1].join("/");
            assert_eq!(
                e.to_string(),
                format!(
                    "branch `b` is more than 64 branches deep: the file is damaged \
                     (in column `{path}`)"
                )
            );
        }
    }

    /// A list of branches that holds one twice is refused, naming it by its
    /// path, once.
    #[test]
    fn a_branch_listed_twice_is_an_error() {
        let twice = stored_branch(Vec::new()).with("fName", "inner").with_id(7);
        let tree = stored_branch(vec![twice.clone().into(), twice.into()]).with("fName", "outer");
        let e = build(&tree).expect_err("listed twice");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
        assert_eq!(
            e.to_string(),
            "branch `inner` is listed twice, or inside itself, among the tree's branches: \
             the file is damaged (in column `outer/inner`)"
        );
    }

    /// Two layouts of `Track` at version 1, and their checksums.
    pub(crate) fn two_tracks() -> (StreamerSet, u32, u32) {
        let track = |members: &[(&str, Scalar)]| {
            let members = members
                .iter()
                .map(|&(name, s)| streamer::StreamerElement::new_scalar(name, s))
                .collect();
            StreamerInfo::new_class(9, "Track", 1, members, |_, _| None)
        };
        let one = track(&[("fId", Scalar::I32), ("fPt", Scalar::F32)]);
        let two = track(&[("fPt", Scalar::F64), ("fId", Scalar::I32)]);
        let (a, b) = (one.checksum(), two.checksum());
        (StreamerSet::new(vec![one, two]), a, b)
    }

    /// A member branch of a class with two layouts reads with the one its
    /// branch says (`fCheckSum`); without one, or of neither, it is not
    /// read, and says why.
    #[test]
    fn member_branches_read_with_the_layout_their_branch_says() {
        let (set, a, b) = two_tracks();
        let infos = |class: &str, version, said| {
            streamer::read_with(&[&set], class, version, said, Fallback::Newest)
                .map(Option::<&Arc<StreamerInfo>>::cloned)
        };
        let branch = |checksum| {
            let mut b = bare("split.fPt", "TBranchElement");
            b.element = Some(ElementInfo {
                kind: 0,
                id: 0,
                class_name: "Track".to_owned(),
                checksum,
                ..element(0, 0)
            });
            b.resolve(&infos);
            b
        };
        assert_eq!(
            branch(Some(b)).interpretation().expect("layout two"),
            &Interpretation::Primitive(Scalar::F64)
        );
        assert_eq!(
            branch(Some(a)).interpretation().expect("layout one"),
            &Interpretation::Primitive(Scalar::F32)
        );
        let refused = |says: &str| {
            format!(
                "class Track version 1 is described with two layouts (checksums {a:#010x} and \
                 {b:#010x}), with `fId: int` in one and `fPt: double` in the other, and {says}, \
                 so rhizoid cannot tell which this object was written with: it is not read, as \
                 with the wrong layout its values would be wrong; ROOT reads it right only with \
                 the dictionary of the class as it was written"
            )
        };
        for (checksum, says) in [
            (None, "nothing says which"),
            (
                Some(7),
                "its branch says checksum 0x00000007, which is neither",
            ),
        ] {
            let e = branch(checksum).interpretation().expect_err("two layouts");
            assert_eq!(e.kind(), ErrorKind::Unsupported);
            assert_eq!(e.to_string(), refused(says));
        }
    }

    /// The objects of an entry read as values keep their file's
    /// descriptions wherever they are: the entry itself, an item of its
    /// list, or of a list in it; numbers beside them are left as they are.
    #[test]
    fn objects_keep_their_source_at_every_depth() {
        let set = Arc::new(StreamerSet::default());
        let held = |v: &Value| match v {
            Value::Object(o) => o.source().is_some_and(|s| Arc::ptr_eq(s, &set)),
            _ => false,
        };
        let mut alone = DynObject::new("A").into();
        keep_source(&mut alone, &set);
        assert!(held(&alone));
        let mut lists = Value::List(vec![
            Value::F32(1.5),
            DynObject::new("B").into(),
            Value::List(vec![
                Value::List(vec![DynObject::new("C").into()]),
                DynObject::new("D").into(),
            ]),
        ]);
        keep_source(&mut lists, &set);
        let Value::List(items) = &lists else {
            unreachable!("a list")
        };
        assert_eq!(items[0], Value::F32(1.5));
        assert!(held(&items[1]));
        let Value::List(inner) = &items[2] else {
            unreachable!("a list")
        };
        let Value::List(innermost) = &inner[0] else {
            unreachable!("a list")
        };
        assert!(held(&innermost[0]) && held(&inner[1]));
        let mut number = Value::F32(2.5);
        keep_source(&mut number, &set);
        assert_eq!(number, Value::F32(2.5));
    }

    /// A `TTreeIndex` as its streamer writes it, with a byte count before
    /// it or not: the version, the base class (`TVirtualIndex`) by its word
    /// and its bytes, the two names, the number of values, and `longs`.
    fn index_bytes(counted: bool, version: i16, base: u32, n: i64, longs: &[i64]) -> Vec<u8> {
        let mut body = version.to_be_bytes().to_vec();
        body.extend_from_slice(&base.to_be_bytes());
        let skipped = usize::try_from(base & 0x3FFF_FFFF).expect("small");
        body.resize(body.len() + skipped, 0);
        body.extend_from_slice(b"\x03run\x05event");
        body.extend_from_slice(&n.to_be_bytes());
        for l in longs {
            body.extend_from_slice(&l.to_be_bytes());
        }
        if !counted {
            return body;
        }
        let count = u32::try_from(body.len()).expect("small") | 0x4000_0000;
        [&count.to_be_bytes()[..], &body].concat()
    }

    /// A tree index reads with a byte count before it or none, in version
    /// 2 (the two values apart) and in version 1 (in one number); what is
    /// not one is refused as malformed.
    #[test]
    fn tree_indexes_are_read_as_streamed() {
        let pairs = |index: &TreeIndex| index.iter().collect::<Vec<_>>();
        // Version 2, no byte count, a base of two bytes.
        let two = TreeIndex::decode(&index_bytes(false, 2, 0x4000_0002, 2, &[1, 1, 5, 7, 0, 1]))
            .expect("version 2");
        assert_eq!((two.major_name(), two.minor_name()), ("run", "event"));
        assert_eq!((two.len(), two.is_empty()), (2, false));
        assert_eq!(pairs(&two), [((1, 5), 0), ((1, 7), 1)]);
        // With a byte count, a base of no bytes, and no value.
        let none = TreeIndex::decode(&index_bytes(true, 2, 0x4000_0000, 0, &[])).expect("empty");
        assert_eq!((none.len(), none.is_empty()), (0, true));
        assert_eq!(none.entry(0, 0), None);
        // Version 1: the major value above bit 31, the minor below it.
        let packed = |major: i64, minor: i64| (major << 31) | minor;
        let one = TreeIndex::decode(&index_bytes(
            false,
            1,
            0x4000_0000,
            2,
            &[packed(3, 5), packed(4, 6), 7, 8],
        ))
        .expect("version 1");
        assert_eq!(pairs(&one), [((3, 5), 7), ((4, 6), 8)]);
        assert_eq!(one.entry(4, 6), Some(8));
        // A base without its byte count.
        let e = TreeIndex::decode(&index_bytes(false, 2, 2, 1, &[1, 5, 0])).expect_err("no count");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
        // Fewer values than counted: refused before they are read.
        let e = TreeIndex::decode(&index_bytes(false, 2, 0x4000_0000, 2, &[1, 1, 5, 7, 0]))
            .expect_err("short");
        assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
        assert!(e.to_string().contains("longer than its bytes"), "{e}");
    }

    /// A branch is empty when it has no entry.
    #[test]
    fn branches_of_no_entries_are_empty() {
        let mut b = bare("b", "TBranch");
        assert_eq!((b.len(), b.is_empty()), (1, false));
        b.entries = 0;
        assert_eq!((b.len(), b.is_empty()), (0, true));
    }

    /// Counts from another branch, of numbers of fixed size and arrays: what
    /// the fixed ones leave, shared out, or nothing when it does not divide.
    #[test]
    fn outside_counts_divide_what_is_left() {
        let rest = [
            LeafField::Values {
                name: "a".to_owned(),
                scalar: Scalar::I16,
                len: 1,
            },
            LeafField::Outside {
                name: "x".to_owned(),
                scalar: Scalar::I32,
                inner: 1,
                counter: "n".to_owned(),
            },
        ];
        assert_eq!(outside_count(&rest, 2 + 12), Some(3));
        assert_eq!(outside_count(&rest, 2 + 13), None);
        assert_eq!(outside_count(&rest, 1), None);
        assert_eq!(outside_count(&rest[..1], 2), None);
    }

    /// The clusters of `fAutoFlush` entries, as many as there are when not
    /// more than the room left for them, one when more.
    #[test]
    fn clusters_of_auto_flush_have_room() {
        let tree = DynObject::new("TTree").with("fAutoFlush", 10_i64);
        let ten = clusters(&tree, 100, &[]).expect("clusters");
        assert_eq!(ten.len(), 10);
        assert_eq!((ten[0].clone(), ten[9].clone()), (0..10, 90..100));
        // As many as there is room for, exactly.
        let one = DynObject::new("TTree").with("fAutoFlush", 1_i64);
        let room = u64::try_from(MORE_CLUSTERS).expect("small");
        let each = clusters(&one, room, &[]).expect("clusters");
        assert_eq!(each.len(), MORE_CLUSTERS);
        assert_eq!(each.last().cloned(), Some(room - 1..room));
        // One more: one cluster of them all.
        let all = clusters(&one, room + 1, &[]).expect("clusters");
        assert_eq!(all, core::slice::from_ref(&(0..room + 1)));
    }

    /// A tree's branches print one under the other, two spaces deeper for
    /// each level.
    #[test]
    fn trees_print_their_branches_by_depth() {
        let tree = reshaped("root_user_tree", "t", |_| ());
        let printed = tree.to_string();
        // `event.`, its base `TNamed` and the members of that base.
        assert!(printed.contains("\n    "), "{printed}");
        assert!(printed.contains("\n      "), "{printed}");
    }

    /// Baskets without entry offsets are cut by what counts their entries,
    /// whatever integer type it is read as: `n` of `root_odd_layout` (an
    /// `int`) read as any other integer type gives counts the array reads
    /// by (as `u32`, the same).
    #[test]
    fn counters_of_every_integer_type_cut_baskets() {
        let whole = reshaped("root_odd_layout", "features", |_| ());
        let wanted = whole.read("y", ..).expect("y");
        for scalar in [Scalar::I8, Scalar::U8, Scalar::I16, Scalar::U32] {
            let tree = reshaped("root_odd_layout", "features", |branches| {
                top(branches, "n").interpretation = Ok(Interpretation::Primitive(scalar));
            });
            let read = tree.read("y", ..);
            let read = read.unwrap_or_else(|e| unreachable!("{scalar:?}: {e}"));
            assert!(matches!(read, Column::Jagged { .. }), "{scalar:?}");
            if scalar == Scalar::U32 {
                assert_eq!(read, wanted);
            }
        }
    }

    /// Clusters cut at the basket ends every branch shares start where the
    /// stored ranges end, and none of them is empty: a basket that ends
    /// where the ranges end cuts nothing.
    #[test]
    fn clusters_at_shared_basket_ends_are_never_empty() {
        let mut b = bare("x", "TBranch");
        b.entries = 20;
        let holding = |entries: Range<u64>| BasketRef {
            loc: basket().loc,
            entries,
        };
        b.baskets = vec![holding(0..10), holding(10..20)];
        let tree = DynObject::new("TTree")
            .with("fClusterRangeEnd", Value::Array(Scalars::I64(vec![9])))
            .with("fClusterSize", Value::Array(Scalars::I64(vec![10])));
        let found = clusters(&tree, 20, core::slice::from_ref(&b)).expect("clusters");
        assert_eq!(found, [0..10, 10..20]);
    }

    /// A `std::string` kept whole by the collection machinery has a header
    /// of 6 bytes; a `TString`, or a string a custom streamer wrote, has
    /// none.
    #[test]
    fn only_strings_of_the_collection_machinery_have_a_header() {
        let header = |name: &str, custom: bool| match whole(name, custom, 0, Said::Nothing) {
            (Interpretation::Strings, Codec::Plain { header }) => header,
            other => unreachable!("{name}: {other:?}"),
        };
        assert_eq!(header("string", false), 6);
        assert_eq!(header("std::string", false), 6);
        assert_eq!(header("string", true), 0);
        assert_eq!(header("TString", false), 0);
        assert_eq!(header("TString", true), 0);
    }

    /// A member branch of `fType` -1 is a whole object, whatever its `fID`;
    /// one of `fType` 1 (a base) is found in its owner's description, which
    /// here there is none of.
    #[test]
    fn whole_objects_are_by_type_minus_one_and_bases_by_their_owner() {
        let none = |_: &str, _: i32, _: Said| -> Result<Option<Arc<StreamerInfo>>> { Ok(None) };
        let mut whole_one = bare("b", "TBranchElement");
        whole_one.element = Some(element(-1, 0));
        let Ok((interp, codec)) = whole_one.interpret_element(&none) else {
            unreachable!("an object of fType -1 is read whole");
        };
        assert_eq!(
            interp,
            Interpretation::Objects {
                class: "Event".to_owned()
            }
        );
        assert_eq!(codec, Codec::Object("Event".to_owned()));
        let mut base = bare("b", "TBranchElement");
        base.element = Some(element(1, 0));
        assert!(
            base.interpret_element(&none).is_err(),
            "a base needs its owner's description"
        );
    }

    /// Entry offsets made from a counter step over whole rows: `v[n_v][3]`
    /// of floats takes 12 bytes an element.
    #[test]
    fn offsets_made_from_a_counter_step_over_whole_rows() {
        let dir = std::env::temp_dir().join(format!("rhizoid-counted-rows-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("rows.root");
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("write");
        let options = TreeOptions::new().column_names(["v"]);
        let mut t = f.tree::<(Vec<[f32; 3]>,)>("t", options).expect("write");
        t.extend([
            (vec![[1.0_f32, 2.0, 3.0]],),
            (vec![[4.0_f32, 5.0, 6.0], [7.0, 8.0, 9.0]],),
        ])
        .expect("write");
        t.finish().expect("write");
        f.finish().expect("write");
        let tree = File::open(&path, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("tree");
        let branch = tree.find_branch("v").expect("v");
        let interp = branch.interpretation().expect("interpretation").clone();
        assert_eq!(
            interp,
            Interpretation::Jagged {
                scalar: Scalar::F32,
                inner: 3
            }
        );
        let mut basket = basket::Basket {
            data: bytes::Bytes::from(vec![0_u8; 36]),
            offsets: None,
            entries: 2,
            entry_size: 0,
            uncompressed: 36,
            key_len: 0,
            displacements: None,
            key: None,
            io_bits: None,
        };
        tree.offsets_from_counter(branch, &interp, &(0..2), &mut basket)
            .expect("offsets");
        assert_eq!(basket.offsets, Some(vec![0, 12, 36]));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Entry offsets are made from counters of 64 bits too, signed (`/L`)
    /// and unsigned (`/l`), as ROOT writes them.
    #[test]
    fn offsets_are_made_from_64_bit_counters() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_counter_64.root"
        );
        let tree = File::open(path, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("tree");
        // `a` counts 1 then 2 floats (by `nl/L`); `b` 2 then 1 (by `nu/l`).
        for (name, want) in [("a", vec![0, 4, 12]), ("b", vec![0, 8, 12])] {
            let branch = tree.find_branch(name).expect("branch");
            let interp = branch.interpretation().expect("interpretation").clone();
            let mut basket = basket::Basket {
                data: bytes::Bytes::from(vec![0_u8; 12]),
                offsets: None,
                entries: 2,
                entry_size: 0,
                uncompressed: 12,
                key_len: 0,
                displacements: None,
                key: None,
                io_bits: None,
            };
            tree.offsets_from_counter(branch, &interp, &(0..2), &mut basket)
                .expect("offsets");
            assert_eq!(basket.offsets, Some(want), "{name}");
        }
    }
}
