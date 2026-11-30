//! Writing flat `TTree`s: [`TreeWriter`].
//!
//! A tree is written as ROOT writes one made with `TTree::Branch` and a
//! leaf list: one `TBranch` per column with one `TLeaf{O,B,S,I,L,F,D,C}`,
//! fixed arrays (`xyz[3]/F`), jagged arrays behind a counter branch
//! (`n_xs/I`, `xs[n_xs]/F`), and strings (`label/C`). Rows are buffered and
//! written a cluster at a time, each branch in baskets of a bounded size; the
//! tree object (`TTree` v20) is written when the writer finishes.

use core::fmt;
use core::marker::PhantomData;
use std::borrow::Cow;
use std::sync::{Mutex, PoisonError};

use super::split::Node;
use crate::columnar::NativeType;
use crate::core::error::{Error, ErrorKind, Result};
use crate::core::key::KeyHeader;
use crate::streamer::{Array, DynObject, Scalar, Value};
use crate::user::ClassSpec;
use crate::user::Row;
use crate::write::{BasketRecord, WritableFile};

/// `TBranch::fBasketSize` and `TBasket::fBufferSize`, as ROOT and uproot
/// declare them (readers size their buffers from the key, not from this).
pub(crate) const BASKET_SIZE: i32 = 32_000;
/// `TBranch::fEntryOffsetLen` of branches with entry offsets, as ROOT 6.42
/// writes it for leaf-list branches. Not zero, or ROOT reads no offsets.
const ENTRY_OFFSET_LEN: i32 = 80;
/// `TBasket::fNevBufSize` of baskets with entry offsets, as ROOT 6.42
/// writes it (the capacity of its offset array).
pub(crate) const OFFSETS_CAPACITY: i32 = 1000;
/// `TBranch::fMaxBaskets` at least; ROOT starts at 10.
const MIN_MAX_BASKETS: usize = 10;
/// `TTree::fAutoFlush` when no cluster size was set or reached: ROOT's
/// default (flush every 30 MB of compressed data).
const DEFAULT_AUTO_FLUSH: i64 = -30_000_000;
/// `TObject::fBits` of the tree, its branches and its branch list, as
/// ROOT 6.42 writes them.
const TREE_BITS: u32 = 0x8;
const BRANCH_BITS: u32 = 0x0040_0000;
const OWNER_LIST_BITS: u32 = 0x4000;

#[cold]
fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

/// How a row field is laid out in a tree. Not part of the API.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafKind {
    /// One value per entry.
    One,
    /// `N` values per entry (`x[N]/F`).
    Fixed(usize),
    /// Any number of values, counted by a counter branch (`x[n]/F`).
    Jagged,
    /// A string (`x/C`).
    String,
    /// Any number of arrays of any number of values
    /// (`std::vector<std::vector<T>>`): a branch of the collection, whole.
    Nested,
    /// An object of a user class: a split branch.
    Object,
    /// A `std::vector` of objects of a user class: a split collection.
    Objects,
    /// One of several types (`std::variant`): an `RNTuple` field; a tree
    /// has no branch for it.
    Variant,
    /// A collection of strings, of collections or of pairs, an optional
    /// value, a map: an `RNTuple` field described by its type; a tree has
    /// no branch written for it.
    Generic,
}

/// A row field's type and layout in a tree. Not part of the API.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeafShape {
    pub(crate) scalar: Scalar,
    pub(crate) kind: LeafKind,
}

impl LeafShape {
    /// A shape.
    #[must_use]
    pub const fn new(scalar: Scalar, kind: LeafKind) -> Self {
        Self { scalar, kind }
    }

    /// The leaf class, type letter, unsignedness and value size.
    fn leaf(self) -> (&'static str, char, bool, usize) {
        if self.kind == LeafKind::String {
            return ("TLeafC", 'C', false, 1);
        }
        match self.scalar {
            Scalar::Bool => ("TLeafO", 'O', false, 1),
            Scalar::I8 => ("TLeafB", 'B', false, 1),
            Scalar::U8 => ("TLeafB", 'b', true, 1),
            Scalar::I16 => ("TLeafS", 'S', false, 2),
            Scalar::U16 => ("TLeafS", 's', true, 2),
            Scalar::I32 => ("TLeafI", 'I', false, 4),
            Scalar::U32 => ("TLeafI", 'i', true, 4),
            Scalar::I64 => ("TLeafL", 'L', false, 8),
            Scalar::U64 => ("TLeafL", 'l', true, 8),
            Scalar::F32 => ("TLeafF", 'F', false, 4),
            _ => ("TLeafD", 'D', false, 8),
        }
    }
}

/// One field's buffered entries. Not part of the API.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct LeafBuffer {
    /// The values, as stored in a basket (big-endian).
    pub(crate) data: Vec<u8>,
    /// Where each entry starts in `data`, for jagged arrays and strings.
    pub(crate) starts: Vec<usize>,
    /// The length of each jagged array or string; for nested arrays, how
    /// many arrays each entry has.
    pub(crate) counts: Vec<usize>,
    /// The length of each array of an entry of nested arrays.
    pub(crate) inner: Vec<usize>,
    /// Objects, for fields of user classes.
    pub(crate) objects: Vec<Value>,
}

impl LeafBuffer {
    /// Appends an object (or a list of objects).
    pub fn put_object(&mut self, v: Value) {
        self.objects.push(v);
    }

    /// Appends one value.
    pub fn put<T: NativeType>(&mut self, v: T) {
        v.put_be(&mut self.data);
    }

    /// Appends a fixed-size array.
    pub fn put_fixed<T: NativeType>(&mut self, v: &[T]) {
        for &x in v {
            x.put_be(&mut self.data);
        }
    }

    /// Appends a jagged entry.
    pub fn put_jagged<T: NativeType>(&mut self, v: &[T]) {
        self.starts.push(self.data.len());
        self.counts.push(v.len());
        self.put_fixed(v);
    }

    /// Appends an entry of nested arrays.
    pub fn put_nested<T: NativeType>(&mut self, v: &[Vec<T>]) {
        self.counts.push(v.len());
        for array in v {
            self.inner.push(array.len());
            self.put_fixed(array);
        }
    }

    /// Appends a string, as `TLeafC` stores it: a length byte (255 and a
    /// 4-byte length for long strings), then the bytes.
    pub fn put_string(&mut self, s: &str) {
        self.starts.push(self.data.len());
        self.counts.push(s.len());
        match u8::try_from(s.len()) {
            Ok(n) if n < 255 => self.data.push(n),
            _ => {
                self.data.push(255);
                // Lengths beyond i32 are refused when the basket is written.
                let n = u32::try_from(s.len()).unwrap_or(u32::MAX);
                self.data.extend_from_slice(&n.to_be_bytes());
            }
        }
        self.data.extend_from_slice(s.as_bytes());
    }

    pub(crate) fn mark(&self) -> (usize, usize, usize) {
        (self.data.len(), self.starts.len(), self.counts.len())
    }

    /// Takes back what was put after `mark`. (Nested arrays are in no
    /// group of fields sharing a counter, which is what is taken back.)
    pub(crate) fn truncate(&mut self, (data, starts, counts): (usize, usize, usize)) {
        self.data.truncate(data);
        self.starts.truncate(starts);
        self.counts.truncate(counts);
    }

    pub(crate) fn clear(&mut self) {
        self.data.clear();
        self.starts.clear();
        self.counts.clear();
        self.inner.clear();
    }

    pub(crate) fn bytes(&self) -> usize {
        self.data.len() + 4 * (self.starts.len() + self.inner.len())
    }
}

/// Options for a tree.
#[derive(Clone, Debug)]
pub struct TreeOptions {
    title: String,
    names: Option<Vec<String>>,
    cluster_entries: Option<u64>,
    cluster_bytes: usize,
    basket_bytes: usize,
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            title: String::new(),
            names: None,
            cluster_entries: None,
            cluster_bytes: 30_000_000,
            basket_bytes: 128_000,
        }
    }
}

impl TreeOptions {
    /// The default options: no title, clusters of 30 MB, baskets of
    /// 128000 bytes, the branches named after the row's fields.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Names the branches, one for each field of the row, in order: what a
    /// tuple row needs, having no field names.
    ///
    /// ```
    /// use rhizoid_io::tree::TreeOptions;
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-names-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("t.root");
    /// rhizoid_io::create(&path, |f| {
    ///     let options = TreeOptions::new().branch_names(["run", "pt"]);
    ///     let mut t = f.tree_with::<(i32, Vec<f32>)>("t", options)?;
    ///     t.fill(&(1, vec![41.5, 20.25]))?;
    ///     t.finish()
    /// })?;
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    #[must_use]
    pub fn branch_names<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.names = Some(names.into_iter().map(Into::into).collect());
        self
    }

    /// The branch names given, taken out.
    pub(crate) fn take_names(&mut self) -> Option<Vec<String>> {
        self.names.take()
    }

    /// Sets the tree's title. The default is empty.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Writes a cluster every `n` entries (`TTree::fAutoFlush`). By default the first cluster ends once the
    /// buffered rows reach [`cluster_bytes`](Self::cluster_bytes), and every
    /// later one holds as many entries, as ROOT does.
    #[must_use]
    pub fn cluster_entries(mut self, n: u64) -> Self {
        self.cluster_entries = Some(n.max(1));
        self
    }

    /// The uncompressed size of the rows buffered before the first cluster
    /// is written. The default is 30 MB. Memory use is about this much per
    /// tree being written.
    #[must_use]
    pub fn cluster_bytes(mut self, bytes: usize) -> Self {
        self.cluster_bytes = bytes.max(1);
        self
    }

    /// The largest uncompressed size of a basket, entry offsets included:
    /// what reading one entry of a branch decompresses. A branch's part of a
    /// cluster is cut into as many baskets as it takes; an entry larger than
    /// this has its own. The default is 128000 bytes. Smaller baskets make
    /// reading single entries cheaper and compress less well: LZMA most of
    /// all, for which larger ones (up to a whole cluster) are worth it when
    /// branches are read whole.
    #[must_use]
    pub fn basket_bytes(mut self, bytes: usize) -> Self {
        self.basket_bytes = bytes.max(1);
        self
    }
}

/// The version `std::vector<std::vector<T>>` has as a class, and the one
/// ROOT writes before each object of it in a basket.
const NESTED_CLASS_VERSION: i32 = 6;
const NESTED_STREAMED_VERSION: u16 = 10;

/// The class of a branch of nested arrays of `scalar`, as ROOT names it,
/// and the checksum ROOT's collection proxy gives it (`TClass::GetCheckSum`,
/// read from ROOT 6.40: it is of no formula of the name alone).
fn nested_class(scalar: Scalar) -> (&'static str, u32) {
    match scalar {
        Scalar::Bool => ("vector<vector<bool> >", 723_642_738),
        Scalar::I8 => ("vector<vector<char> >", 723_640_794),
        Scalar::U8 => ("vector<vector<unsigned char> >", 1_634_559_415),
        Scalar::I16 => ("vector<vector<short> >", 2_170_962_476),
        Scalar::U16 => ("vector<vector<unsigned short> >", 608_751_043),
        Scalar::I32 => ("vector<vector<int> >", 302_296_425),
        Scalar::U32 => ("vector<vector<unsigned int> >", 4_220_325_614),
        Scalar::I64 => ("vector<vector<Long64_t> >", 2_589_173_317),
        Scalar::U64 => ("vector<vector<ULong64_t> >", 4_042_251_808),
        Scalar::F32 => ("vector<vector<float> >", 2_219_069_760),
        _ => ("vector<vector<double> >", 3_084_746_367),
    }
}

/// The entries of a branch of nested arrays as ROOT streams them, and where
/// each starts: a byte count and a version, the number of arrays, and each
/// array's length and values.
fn nested_entries(buf: &LeafBuffer, size: usize, name: &str) -> Result<(Vec<u8>, Vec<usize>)> {
    const BYTE_COUNT: u32 = 0x4000_0000;
    let too_long = || invalid(format!("{name}: too many values in an entry"));
    let mut data = Vec::with_capacity(buf.data.len() + 4 * buf.inner.len() + 10 * buf.counts.len());
    let mut starts = Vec::with_capacity(buf.counts.len());
    let mut lengths = buf.inner.iter();
    let mut values = buf.data.as_slice();
    for &arrays in &buf.counts {
        let start = data.len();
        starts.push(start);
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&NESTED_STREAMED_VERSION.to_be_bytes());
        data.extend_from_slice(&i32::try_from(arrays).map_err(|_| too_long())?.to_be_bytes());
        for _ in 0..arrays {
            let n = lengths.next().copied().unwrap_or(0);
            data.extend_from_slice(&i32::try_from(n).map_err(|_| too_long())?.to_be_bytes());
            let (head, tail) = values
                .split_at_checked(n * size)
                .ok_or_else(|| Error::malformed("nested arrays out of step"))?;
            data.extend_from_slice(head);
            values = tail;
        }
        // The count is of what follows it.
        let count = u32::try_from(data.len() - start - 4)
            .ok()
            .filter(|c| c & BYTE_COUNT == 0)
            .ok_or_else(too_long)?;
        if let Some(slot) = data.get_mut(start..start + 4) {
            slot.copy_from_slice(&(count | BYTE_COUNT).to_be_bytes());
        }
    }
    Ok((data, starts))
}

/// Where a branch's values come from.
#[derive(Clone, Copy, Debug)]
enum Source {
    /// A row field.
    Field(usize),
    /// The lengths of a field's jagged arrays.
    Counts(usize),
}

/// The entries of one branch in a cluster, to be written in baskets.
pub(crate) struct Entries<'a> {
    pub(crate) data: &'a [u8],
    /// Where each entry starts in `data`, when entries vary in size.
    pub(crate) starts: Option<&'a [usize]>,
    /// The first entry's number in the tree.
    pub(crate) first: i64,
    pub(crate) count: usize,
    /// The size of an entry, when all have the same.
    pub(crate) size: i32,
}

impl Entries<'_> {
    /// Where each basket ends, counted in entries: as many entries as fit
    /// in `limit` bytes, and one at least.
    fn basket_ends(&self, limit: usize) -> Vec<usize> {
        let mut ends = Vec::new();
        match self.starts {
            Some(starts) if starts.len() == self.count => {
                let (mut first, mut begin) = (0, 0);
                for (e, &from) in starts.iter().enumerate() {
                    let end = starts.get(e + 1).copied().unwrap_or(self.data.len());
                    if e > first && end - begin + 4 * (e + 1 - first) > limit {
                        ends.push(e);
                        (first, begin) = (e, from);
                    }
                }
            }
            None => {
                let size = usize::try_from(self.size).unwrap_or(0);
                if size > 0 && size.checked_mul(self.count) == Some(self.data.len()) {
                    let per = (limit / size).max(1);
                    ends.extend((per..self.count).step_by(per));
                }
            }
            Some(_) => {}
        }
        ends.push(self.count);
        ends
    }

    /// Writes them, in baskets of at most `limit` bytes (or of one entry);
    /// `written` is given each basket's record and first entry.
    pub(crate) fn write(
        &self,
        file: &mut WritableFile,
        (dir, branch, tree): (usize, &str, &str),
        limit: usize,
        mut written: impl FnMut(&BasketRecord, i64) -> Result<()>,
    ) -> Result<()> {
        let mut lo = 0;
        for hi in self.basket_ends(limit) {
            let nev =
                i32::try_from(hi - lo).map_err(|_| invalid("too many entries in a basket"))?;
            let first = i64::try_from(lo)
                .ok()
                .and_then(|lo| self.first.checked_add(lo))
                .ok_or_else(|| invalid("too many entries"))?;
            let (data, starts) = if hi - lo == self.count {
                (self.data, self.starts.map(Cow::Borrowed))
            } else if let Some(starts) = self.starts {
                let begin = starts[lo];
                let end = starts.get(hi).copied().unwrap_or(self.data.len());
                let own: Vec<usize> = starts[lo..hi].iter().map(|s| s - begin).collect();
                (&self.data[begin..end], Some(Cow::Owned(own)))
            } else {
                let size = usize::try_from(self.size).unwrap_or(0);
                (&self.data[lo * size..hi * size], None)
            };
            let size = match &starts {
                Some(s) => OFFSETS_CAPACITY.max(i32::try_from(s.len() + 1).unwrap_or(i32::MAX)),
                None => self.size,
            };
            let record =
                file.append_basket(dir, branch, tree, data, starts.as_deref(), nev, size)?;
            written(&record, first)?;
            lo = hi;
        }
        Ok(())
    }
}

/// A basket written.
#[derive(Clone, Copy, Debug)]
struct Basket {
    nbytes: i32,
    entry: i64,
    seek: i64,
}

#[derive(Debug)]
struct BranchState {
    name: String,
    shape: LeafShape,
    source: Source,
    /// The counter branch of a jagged one.
    counter: Option<usize>,
    baskets: Vec<Basket>,
    tot_bytes: i64,
    zip_bytes: i64,
    /// The longest string, or the largest count of a counter.
    longest: usize,
    /// A field of a user class: its split branch.
    split: Option<Box<Node>>,
    /// A collection kept whole in one branch: its class and the checksum
    /// ROOT gives it.
    whole: Option<(&'static str, u32)>,
    /// For a collection of strings: how deep its collections nest.
    strings: usize,
}

/// The class of a collection of strings kept whole, and its checksum
/// (`TClass::GetCheckSum`, read from ROOT 6.40), by how deep the
/// collections nest: `Vec<String>` is 1.
fn strings_class(shape: &crate::user::AlternativeSpec) -> Option<(usize, &'static str, u32)> {
    use crate::user::AlternativeSpec as Spec;
    match shape {
        Spec::Vec(item) => match item.as_ref() {
            Spec::String => Some((1, "vector<string>", 2_038_122_176)),
            Spec::Vec(inner) if **inner == Spec::String => {
                Some((2, "vector<vector<string> >", 2_984_708_039))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Appends an entry of a collection of strings as ROOT streams it: a byte
/// count and a version, then, at each of `depth` levels, how many items
/// and the items; a string is its length (one byte, or 255 and four) and
/// its characters.
fn strings_entry(value: &Value, depth: usize, data: &mut Vec<u8>, name: &str) -> Result<()> {
    const BYTE_COUNT: u32 = 0x4000_0000;
    fn level(value: &Value, depth: usize, data: &mut Vec<u8>) -> Option<()> {
        if depth == 0 {
            let Value::String(s) = value else {
                return None;
            };
            if let Some(n) = u8::try_from(s.len()).ok().filter(|&n| n < 255) {
                data.push(n);
            } else {
                data.push(255);
                data.extend_from_slice(&i32::try_from(s.len()).ok()?.to_be_bytes());
            }
            data.extend_from_slice(s.as_bytes());
            return Some(());
        }
        let Value::List(items) = value else {
            return None;
        };
        data.extend_from_slice(&i32::try_from(items.len()).ok()?.to_be_bytes());
        items
            .iter()
            .try_for_each(|item| level(item, depth - 1, data))
    }
    let bad = || {
        invalid(format!(
            "{name}: not a collection of strings that fits an entry"
        ))
    };
    let start = data.len();
    data.extend_from_slice(&[0; 4]);
    data.extend_from_slice(&NESTED_STREAMED_VERSION.to_be_bytes());
    level(value, depth, data).ok_or_else(bad)?;
    // The count is of what follows it.
    let count = u32::try_from(data.len() - start - 4)
        .ok()
        .filter(|c| c & BYTE_COUNT == 0)
        .ok_or_else(bad)?;
    if let Some(slot) = data.get_mut(start..start + 4) {
        slot.copy_from_slice(&(count | BYTE_COUNT).to_be_bytes());
    }
    Ok(())
}

/// A tree being written, independent of its row type.
#[derive(Debug)]
pub(crate) struct TreeState {
    name: String,
    options: TreeOptions,
    bufs: Vec<LeafBuffer>,
    branches: Vec<BranchState>,
    /// Fields whose counter is shared; their lengths must agree.
    groups: Vec<Vec<usize>>,
    entries: u64,
    /// The first entry of the cluster being buffered.
    cluster_start: u64,
    /// The cluster size, once set or reached.
    cluster_entries: Option<u64>,
    /// Whether a cluster was written before the last.
    flushed: bool,
    /// Whether a branch took several baskets in a cluster.
    cut: bool,
    flushed_bytes: i64,
    /// The directory it is written in.
    dir: usize,
    /// Cluster ranges before the clusters of this session
    /// (`fClusterRangeEnd`, inclusive, and `fClusterSize`).
    ranges: Vec<(i64, i64)>,
    /// The tree this one extends (update mode): its key, replaced at finish.
    extends: Option<KeyHeader>,
    /// The entries before this session.
    first_new: u64,
}

impl TreeState {
    #[expect(clippy::too_many_lines, reason = "one arm per kind of field")]
    pub(crate) fn new(
        name: &str,
        options: TreeOptions,
        names: &[String],
        shapes: &[Option<LeafShape>],
        counts: &[Option<&str>],
        classes: &[Option<ClassSpec>],
        dir: usize,
    ) -> Result<Self> {
        if name.is_empty() || name.contains(['/', ';']) {
            return Err(Error::new(
                ErrorKind::InvalidPath,
                format!("invalid tree name `{name}`"),
            ));
        }
        if names.len() != shapes.len() {
            return Err(invalid(format!(
                "a row of {} fields needs {} names, not {}",
                shapes.len(),
                shapes.len(),
                names.len()
            )));
        }
        let mut branches: Vec<BranchState> = Vec::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let new_branch = |name: String, shape: LeafShape, source: Source| BranchState {
            name,
            shape,
            source,
            counter: None,
            baskets: Vec::new(),
            tot_bytes: 0,
            zip_bytes: 0,
            longest: 0,
            split: None,
            whole: (shape.kind == LeafKind::Nested).then(|| nested_class(shape.scalar)),
            strings: 0,
        };
        for (i, (name, shape)) in names.iter().zip(shapes).enumerate() {
            let shape = shape.ok_or_else(|| {
                Error::new(
                    ErrorKind::Unsupported,
                    format!("field {name}: objects cannot be written to a tree yet"),
                )
            })?;
            check_name(name)?;
            if branches.iter().any(|b| b.name == *name) {
                return Err(invalid(format!("two branches are named `{name}`")));
            }
            if names[i + 1..].contains(name) {
                return Err(invalid(format!("two fields are named `{name}`")));
            }
            // Collections of strings are kept whole in a branch, as ROOT
            // writes them.
            let strings = classes
                .get(i)
                .and_then(Option::as_ref)
                .and_then(|spec| spec.shape.as_ref())
                .filter(|_| shape.kind == LeafKind::Generic)
                .and_then(strings_class);
            if let Some((depth, class, checksum)) = strings {
                let mut branch = new_branch(name.clone(), shape, Source::Field(i));
                branch.whole = Some((class, checksum));
                branch.strings = depth;
                branches.push(branch);
                continue;
            }
            if matches!(shape.kind, LeafKind::Variant | LeafKind::Generic) {
                let what = if shape.kind == LeafKind::Variant {
                    "a tree has no branch for a std::variant"
                } else {
                    "this type is not written to a tree"
                };
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("field {name}: {what}; write it to an RNTuple"),
                ));
            }
            if matches!(shape.kind, LeafKind::Object | LeafKind::Objects) {
                let spec = classes.get(i).cloned().flatten().ok_or_else(|| {
                    invalid(format!("field {name}: a class without its description"))
                })?;
                // An object's sub-branches are named after it: `name.`.
                let node = if shape.kind == LeafKind::Object {
                    let dotted = if name.ends_with('.') {
                        name.clone()
                    } else {
                        format!("{name}.")
                    };
                    Node::object(&dotted, &spec)?
                } else {
                    Node::collection(name, &spec)?
                };
                let mut branch = new_branch(node.name().to_owned(), shape, Source::Field(i));
                branch.split = Some(Box::new(node));
                branches.push(branch);
                continue;
            }
            let mut branch = new_branch(name.clone(), shape, Source::Field(i));
            if shape.kind == LeafKind::Jagged {
                let count = counts
                    .get(i)
                    .copied()
                    .flatten()
                    .map_or_else(|| format!("n_{name}"), str::to_owned);
                check_name(&count)?;
                if names.contains(&count) {
                    return Err(invalid(format!(
                        "the counter of {name}, `{count}`, is also a field"
                    )));
                }
                let at = if let Some(at) = branches.iter().position(|b| b.name == count) {
                    // A counter shared with an earlier field.
                    let Source::Counts(first) = branches[at].source else {
                        return Err(invalid(format!("`{count}` is not a counter")));
                    };
                    match groups.iter_mut().find(|g| g.first() == Some(&first)) {
                        Some(g) => g.push(i),
                        None => groups.push(vec![first, i]),
                    }
                    at
                } else {
                    let shape = LeafShape::new(Scalar::I32, LeafKind::One);
                    branches.push(new_branch(count, shape, Source::Counts(i)));
                    branches.len() - 1
                };
                branch.counter = Some(at);
            }
            branches.push(branch);
        }
        Ok(Self {
            name: name.to_owned(),
            cluster_entries: options.cluster_entries,
            options,
            bufs: names.iter().map(|_| LeafBuffer::default()).collect(),
            branches,
            groups,
            entries: 0,
            cluster_start: 0,
            flushed: false,
            cut: false,
            flushed_bytes: 0,
            dir,
            ranges: Vec::new(),
            extends: None,
            first_new: 0,
        })
    }

    /// Continues the tree `old` (update mode): same branches, its baskets
    /// kept, its entries as the first ones; its clusters become an explicit
    /// range, and its key is replaced by the new cycle at finish.
    #[expect(clippy::too_many_lines, reason = "checks, then the old tree's state")]
    fn extend(mut self, old: &DynObject, key: KeyHeader) -> Result<Self> {
        let name = self.name.clone();
        let mismatch = |what: String| {
            invalid(format!(
                "tree `{name}` cannot be extended with these rows: {what}"
            ))
        };
        let list = |o: &DynObject, member: &str| -> Vec<DynObject> {
            o.get(member)
                .and_then(Value::as_object)
                .and_then(|a| a.get("fObjects"))
                .and_then(Value::as_list)
                .map(|l| l.iter().filter_map(Value::as_object).cloned().collect())
                .unwrap_or_default()
        };
        let branches = list(old, "fBranches");
        if branches.len() != self.branches.len() {
            return Err(mismatch(format!(
                "it has {} branches, the rows {}",
                branches.len(),
                self.branches.len()
            )));
        }
        let int = |o: &DynObject, m: &str| o.get(m).and_then(Value::as_i64).unwrap_or(0);
        let ints = |o: &DynObject, m: &str| -> Vec<i64> {
            match o.get(m).and_then(Value::as_array) {
                Some(a) => (0..a.len())
                    .filter_map(|i| a.get(i).and_then(|v| v.as_i64()))
                    .collect(),
                None => Vec::new(),
            }
        };
        for (i, o) in branches.iter().enumerate() {
            // A split field: its branches continue theirs, one by one.
            if let Some(node) = self.branches[i].split.as_mut() {
                node.restore(o)?;
                continue;
            }
            let (title, class) = {
                let b = &self.branches[i];
                if let Some((wanted, _)) = b.whole {
                    // The collection's class says what it holds.
                    let found = o
                        .get("fClassName")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if found != wanted {
                        return Err(mismatch(format!(
                            "branch `{}` holds {found}, the rows write {wanted}",
                            b.name
                        )));
                    }
                    (self.branch_title(b), "TLeafElement")
                } else {
                    (self.branch_title(b), b.shape.leaf().0)
                }
            };
            let leaves = list(o, "fLeaves");
            let leaf = leaves.first();
            let found = (
                o.get("fName").and_then(Value::as_str).unwrap_or_default(),
                o.get("fTitle").and_then(Value::as_str).unwrap_or_default(),
                leaf.map_or("", DynObject::class),
            );
            let b = &mut self.branches[i];
            if found != (b.name.as_str(), title.as_str(), class) {
                return Err(mismatch(format!(
                    "branch {} is `{}` ({}, {}), the rows write `{}` ({title}, {class})",
                    i, found.0, found.1, found.2, b.name
                )));
            }
            let n = usize::try_from(int(o, "fWriteBasket")).unwrap_or(0);
            let (bytes, first, seeks) = (
                ints(o, "fBasketBytes"),
                ints(o, "fBasketEntry"),
                ints(o, "fBasketSeek"),
            );
            if bytes.len() < n || first.len() < n || seeks.len() < n {
                return Err(Error::malformed(format!(
                    "branch {}: basket tables too short",
                    b.name
                )));
            }
            b.baskets = (0..n)
                .map(|k| Basket {
                    nbytes: i32::try_from(bytes[k]).unwrap_or(0),
                    entry: first[k],
                    seek: seeks[k],
                })
                .collect();
            b.tot_bytes = int(o, "fTotBytes");
            b.zip_bytes = int(o, "fZipBytes");
            if let Some(leaf) = leaf {
                let longest = if leaf.class() == "TLeafC" {
                    int(leaf, "fLen") - 1
                } else {
                    int(leaf, "fMaximum")
                };
                b.longest = usize::try_from(longest).unwrap_or(0);
            }
        }
        let entries = u64::try_from(int(old, "fEntries")).unwrap_or(0);
        // The old clusters: its ranges, then its tail as one more range.
        let ends = ints(old, "fClusterRangeEnd");
        let sizes = ints(old, "fClusterSize");
        let n = usize::try_from(int(old, "fNClusterRange"))
            .unwrap_or(0)
            .min(ends.len())
            .min(sizes.len());
        self.ranges = ends[..n]
            .iter()
            .copied()
            .zip(sizes[..n].iter().copied())
            .collect();
        let start = self.ranges.last().map_or(0, |&(e, _)| e + 1);
        let end = i64::try_from(entries).map_err(|_| invalid("too many entries"))?;
        if start < end {
            let auto = int(old, "fAutoFlush");
            let size = if auto > 0 { auto } else { end - start };
            self.ranges.push((end - 1, size));
        }
        self.entries = entries;
        self.cluster_start = entries;
        self.first_new = entries;
        self.flushed_bytes = int(old, "fFlushedBytes");
        self.extends = Some(key);
        Ok(self)
    }

    /// Checks the row just appended: fields sharing a counter must have as
    /// many values. On error the row is removed.
    fn check_row(&mut self, marks: &[(usize, usize, usize)]) -> Result<()> {
        for g in &self.groups {
            let len = |f: usize| self.bufs.get(f).and_then(|b| b.counts.last()).copied();
            let first = len(g[0]);
            if let Some(&other) = g.iter().find(|&&f| len(f) != first) {
                let name = |f: usize| {
                    self.branches
                        .iter()
                        .find(|b| matches!(b.source, Source::Field(x) if x == f))
                        .map_or("?", |b| b.name.as_str())
                };
                let e = invalid(format!(
                    "{} has {} values but {} has {}, and they share a counter",
                    name(g[0]),
                    first.unwrap_or(0),
                    name(other),
                    len(other).unwrap_or(0)
                ));
                for (b, &m) in self.bufs.iter_mut().zip(marks) {
                    b.truncate(m);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// Encodes the objects of the row just appended into their split
    /// branches; on error the row is removed.
    fn encode_objects(&mut self, marks: &[(usize, usize, usize)]) -> Result<()> {
        let mut node_marks = Vec::new();
        for b in &self.branches {
            if let Some(n) = &b.split {
                n.mark(&mut node_marks);
            }
        }
        let mut encoder = crate::streamer::Encoder::new(crate::streamer::builtin());
        let mut result = Ok(());
        for b in &mut self.branches {
            // A collection of strings: the entry as it is streamed.
            if let (true, Source::Field(f)) = (b.strings > 0, b.source) {
                let buf = &mut self.bufs[f];
                let Some(value) = buf.objects.pop() else {
                    continue;
                };
                buf.starts.push(buf.data.len());
                if let Err(e) = strings_entry(&value, b.strings, &mut buf.data, &b.name) {
                    result = Err(e);
                    break;
                }
                continue;
            }
            if let (Some(node), Source::Field(f)) = (b.split.as_mut(), b.source) {
                let Some(value) = self.bufs[f].objects.pop() else {
                    continue;
                };
                if let Err(e) = node.fill(&value, &mut encoder) {
                    result = Err(e.with_context(crate::Context::Key(b.name.clone())));
                    break;
                }
            }
        }
        if result.is_err() {
            for (b, &m) in self.bufs.iter_mut().zip(marks) {
                b.truncate(m);
                b.objects.clear();
            }
            let mut it = node_marks.into_iter();
            for b in &mut self.branches {
                if let Some(n) = b.split.as_mut() {
                    n.truncate(&mut it);
                }
            }
        }
        result
    }

    /// The buffers of the fields, for an entry put there by hand.
    pub(crate) fn buffers(&mut self) -> &mut [LeafBuffer] {
        &mut self.bufs
    }

    /// The number of entries so far.
    pub(crate) fn entries(&self) -> u64 {
        self.entries
    }

    /// Counts an entry put in the buffers, and writes the cluster if it
    /// is full.
    pub(crate) fn appended(&mut self, file: &mut WritableFile) -> Result<()> {
        self.entries += 1;
        if self.should_flush() {
            self.flush(file, false)?;
        }
        Ok(())
    }

    fn should_flush(&self) -> bool {
        let n = self.entries - self.cluster_start;
        if let Some(c) = self.cluster_entries {
            n >= c
        } else {
            let split: usize = self
                .branches
                .iter()
                .filter_map(|b| b.split.as_ref())
                .map(|n| n.buffered())
                .sum();
            self.bufs.iter().map(LeafBuffer::bytes).sum::<usize>() + split
                >= self.options.cluster_bytes
        }
    }

    /// Writes the buffered entries, each branch in one basket or more.
    #[expect(clippy::too_many_lines, reason = "one arm for each kind of branch")]
    fn flush(&mut self, file: &mut WritableFile, last: bool) -> Result<()> {
        let n = self.entries - self.cluster_start;
        if n == 0 {
            return Ok(());
        }
        let entry = i64::try_from(self.cluster_start).map_err(|_| invalid("too many entries"))?;
        let count = usize::try_from(n).map_err(|_| invalid("too many entries in a cluster"))?;
        let limit = self.options.basket_bytes;
        for branch in &mut self.branches {
            if let Some(node) = branch.split.as_mut() {
                self.cut |= node.flush(file, self.dir, &self.name, entry, count, limit)?;
                continue;
            }
            let nested: (Vec<u8>, Vec<usize>);
            let (data, starts, size): (Cow<'_, [u8]>, Option<&[usize]>, i32) = match branch.source {
                Source::Counts(f) => {
                    let buf = &self.bufs[f];
                    let mut data = Vec::with_capacity(4 * buf.counts.len());
                    for &c in &buf.counts {
                        let n = i32::try_from(c)
                            .map_err(|_| invalid(format!("{}: too many values", branch.name)))?;
                        data.extend_from_slice(&n.to_be_bytes());
                        branch.longest = branch.longest.max(c);
                    }
                    (data.into(), None, 4)
                }
                Source::Field(f) => {
                    let buf = &self.bufs[f];
                    let (_, _, _, size) = branch.shape.leaf();
                    match branch.shape.kind {
                        // Split fields are flushed by their nodes.
                        LeafKind::One
                        | LeafKind::Object
                        | LeafKind::Objects
                        | LeafKind::Variant => (
                            buf.data.as_slice().into(),
                            None,
                            i32::try_from(size).unwrap_or(1),
                        ),
                        LeafKind::Fixed(len) => {
                            let size =
                                i32::try_from(size * len).map_err(|_| invalid("array too long"))?;
                            (buf.data.as_slice().into(), None, size)
                        }
                        // Collections of strings were streamed as they
                        // came: entries of any size, as jagged arrays are.
                        LeafKind::Jagged | LeafKind::Generic => (
                            buf.data.as_slice().into(),
                            Some(buf.starts.as_slice()),
                            OFFSETS_CAPACITY,
                        ),
                        LeafKind::Nested => {
                            nested = nested_entries(buf, size, &branch.name)?;
                            (
                                Cow::Borrowed(nested.0.as_slice()),
                                Some(nested.1.as_slice()),
                                OFFSETS_CAPACITY,
                            )
                        }
                        LeafKind::String => {
                            if let Some(&m) = buf.counts.iter().max() {
                                if i32::try_from(m).is_err() {
                                    return Err(invalid(format!(
                                        "{}: a string is too long",
                                        branch.name
                                    )));
                                }
                                branch.longest = branch.longest.max(m);
                            }
                            (
                                buf.data.as_slice().into(),
                                Some(buf.starts.as_slice()),
                                OFFSETS_CAPACITY,
                            )
                        }
                    }
                }
            };
            let entries = Entries {
                data: &data,
                starts,
                first: entry,
                count,
                size,
            };
            let before = branch.baskets.len();
            let (baskets, tot, zip) = (
                &mut branch.baskets,
                &mut branch.tot_bytes,
                &mut branch.zip_bytes,
            );
            let place = (self.dir, branch.name.as_str(), self.name.as_str());
            entries.write(file, place, limit, |w, first| {
                *tot += i64::from(w.key_len) + i64::from(w.obj_len);
                *zip += i64::from(w.nbytes);
                baskets.push(Basket {
                    nbytes: i32::try_from(w.nbytes).map_err(|_| invalid("basket too large"))?,
                    entry: first,
                    seek: i64::try_from(w.seek).map_err(|_| invalid("file too large"))?,
                });
                Ok(())
            })?;
            self.cut |= branch.baskets.len() > before + 1;
        }
        for b in &mut self.bufs {
            b.clear();
        }
        self.cluster_start = self.entries;
        if !last {
            self.flushed = true;
            self.flushed_bytes = self.branches.iter().map(|b| b.zip_bytes).sum();
            if self.cluster_entries.is_none() {
                self.cluster_entries = Some(n);
            }
        }
        Ok(())
    }

    /// Writes the last cluster and the tree object.
    pub(crate) fn finish(mut self, file: &mut WritableFile) -> Result<()> {
        if self.extends.is_some() && self.entries == self.first_new {
            return Ok(()); // nothing added: the tree stays as it is
        }
        self.flush(file, true)?;
        let tree = self.object(file.compression_setting())?;
        file.put_dyn(self.dir, &self.name, &tree)?;
        if let Some(old) = self.extends.take() {
            file.drop_key(self.dir, &old);
        }
        Ok(())
    }

    fn branch_title(&self, b: &BranchState) -> String {
        if b.whole.is_some() {
            return b.name.clone();
        }
        let (_, letter, _, _) = b.shape.leaf();
        match b.shape.kind {
            LeafKind::One
            | LeafKind::String
            | LeafKind::Object
            | LeafKind::Objects
            | LeafKind::Variant
            | LeafKind::Generic => {
                format!("{}/{letter}", b.name)
            }
            LeafKind::Nested => b.name.clone(),
            LeafKind::Fixed(n) => format!("{}[{n}]/{letter}", b.name),
            LeafKind::Jagged => {
                let count = b
                    .counter
                    .and_then(|c| self.branches.get(c))
                    .map_or("", |c| c.name.as_str());
                format!("{}[{count}]/{letter}", b.name)
            }
        }
    }

    fn leaf(&self, b: &BranchState) -> Result<DynObject> {
        if b.whole.is_some() {
            // The leaf of a collection kept whole: it has no type of its
            // own (`fID` and `fType` -1).
            return Ok(DynObject::new("TLeafElement")
                .with("fUniqueID", 0u32)
                .with("fBits", 0u32)
                .with("fName", b.name.as_str())
                .with("fTitle", b.name.as_str())
                .with("fLen", 1i32)
                .with("fLenType", 0i32)
                .with("fOffset", 0i32)
                .with("fIsRange", false)
                .with("fIsUnsigned", false)
                .with("fLeafCount", Value::Null)
                .with("fID", -1i32)
                .with("fType", -1i32));
        }
        let (class, _, unsigned, size) = b.shape.leaf();
        let (title, len) = match b.shape.kind {
            LeafKind::One
            | LeafKind::Object
            | LeafKind::Objects
            | LeafKind::Variant
            | LeafKind::Generic => (b.name.clone(), 1),
            LeafKind::Fixed(n) => (format!("{}[{n}]", b.name), n),
            LeafKind::Jagged => {
                let counter = b.counter.and_then(|c| self.branches.get(c));
                let count = counter.map_or("", |c| c.name.as_str());
                (format!("{}[{count}]", b.name), 1)
            }
            LeafKind::String | LeafKind::Nested => (b.name.clone(), b.longest + 1),
        };
        let is_range = matches!(b.source, Source::Counts(_));
        let leaf_count = match b.counter.and_then(|c| self.branches.get(c)) {
            Some(c) => Value::Object(Box::new(self.leaf(c)?)),
            None => Value::Null,
        };
        let int = |x: usize| i32::try_from(x).map_err(|_| invalid("leaf too long"));
        let (min, max) = match (class, b.shape.kind) {
            ("TLeafO", _) => (Value::Bool(false), Value::Bool(false)),
            ("TLeafC", _) => (Value::I32(0), Value::I32(int(len)?)),
            (_, _) if is_range => (Value::I32(0), Value::I32(int(b.longest)?)),
            _ => (Value::I32(0), Value::I32(0)),
        };
        Ok(DynObject::new(class)
            .with("fUniqueID", 0u32)
            .with("fBits", 0u32)
            .with("fName", b.name.as_str())
            .with("fTitle", title)
            .with("fLen", int(len)?)
            .with("fLenType", int(size)?)
            .with("fOffset", 0i32)
            .with("fIsRange", is_range)
            .with("fIsUnsigned", unsigned)
            .with("fLeafCount", leaf_count)
            .with("fMinimum", min)
            .with("fMaximum", max))
    }

    fn branch(&self, b: &BranchState, compress: i32) -> Result<DynObject> {
        let title = self.branch_title(b);
        let nested = b.whole.is_some();
        let offsets = (nested || matches!(b.shape.kind, LeafKind::Jagged | LeafKind::String))
            && matches!(b.source, Source::Field(_));
        let entries = i64::try_from(self.entries).map_err(|_| invalid("too many entries"))?;
        let nbaskets = b.baskets.len();
        let max_baskets = (nbaskets + 1).max(MIN_MAX_BASKETS);
        let mut bytes = vec![0i32; max_baskets];
        let mut first = vec![0i64; max_baskets];
        let mut seeks = vec![0i64; max_baskets];
        for (i, basket) in b.baskets.iter().enumerate() {
            bytes[i] = basket.nbytes;
            first[i] = basket.entry;
            seeks[i] = basket.seek;
        }
        // fBasketEntry[fWriteBasket] holds the entry count.
        first[nbaskets] = entries;
        let n = |x: usize| i32::try_from(x).map_err(|_| invalid("too many baskets"));
        let object = DynObject::new(if nested { "TBranchElement" } else { "TBranch" })
            .with("fUniqueID", 0u32)
            .with("fBits", BRANCH_BITS)
            .with("fName", b.name.as_str())
            .with("fTitle", title)
            .with("fFillColor", 0i16)
            .with("fFillStyle", 1001i16)
            .with("fCompress", compress)
            .with("fBasketSize", BASKET_SIZE)
            .with(
                "fEntryOffsetLen",
                if offsets { ENTRY_OFFSET_LEN } else { 0 },
            )
            .with("fWriteBasket", n(nbaskets)?)
            .with("fEntryNumber", entries)
            .with("fIOFeatures", io_features())
            .with("fOffset", 0i32)
            .with("fMaxBaskets", n(max_baskets)?)
            .with("fSplitLevel", 0i32)
            .with("fEntries", entries)
            .with("fFirstEntry", 0i64)
            .with("fTotBytes", b.tot_bytes)
            .with("fZipBytes", b.zip_bytes)
            .with("fBranches", obj_array(0, Vec::new()))
            .with(
                "fLeaves",
                obj_array(0, vec![Value::Object(Box::new(self.leaf(b)?))]),
            )
            .with("fBaskets", obj_array(0, Vec::new()))
            .with("fBasketBytes", Array::I32(bytes))
            .with("fBasketEntry", Array::I64(first))
            .with("fBasketSeek", Array::I64(seeks))
            .with("fFileName", "");
        if !nested {
            return Ok(object);
        }
        // A collection kept whole, as ROOT makes its branch: of the
        // collection's class, with no member of a class to point at.
        let (class, checksum) = b.whole.unwrap_or_else(|| nested_class(b.shape.scalar));
        Ok(object
            .with("fClassName", class)
            .with("fParentName", "")
            .with("fClonesName", "")
            .with("fCheckSum", checksum)
            .with("fClassVersion", NESTED_CLASS_VERSION)
            .with("fID", -1i32)
            .with("fType", 0i32)
            .with("fStreamerType", -1i32)
            .with("fMaximum", 0i32)
            .with("fBranchCount", Value::Null)
            .with("fBranchCount2", Value::Null))
    }

    /// The `TTree` object, with ROOT 6.42's values for what we do not set.
    fn object(&self, compress: i32) -> Result<DynObject> {
        let mut branches = Vec::with_capacity(self.branches.len());
        let mut leaves = Vec::with_capacity(self.branches.len());
        let entries = i64::try_from(self.entries).map_err(|_| invalid("too many entries"))?;
        let (mut tot, mut zip) = (0i64, 0i64);
        for b in &self.branches {
            if let Some(node) = &b.split {
                branches.push(Value::Object(Box::new(
                    node.branch_object(node, entries, compress),
                )));
                node.leaves(node, &mut leaves);
                let (t, z) = node.bytes();
                tot += t;
                zip += z;
                continue;
            }
            branches.push(Value::Object(Box::new(self.branch(b, compress)?)));
            leaves.push(Value::Object(Box::new(self.leaf(b)?)));
            tot += b.tot_bytes;
            zip += b.zip_bytes;
        }
        let auto_flush = match (self.flushed, self.options.cluster_entries) {
            // After explicit ranges, fAutoFlush is the size of what follows.
            _ if !self.ranges.is_empty() => self
                .cluster_entries
                .or(Some(self.entries - self.first_new))
                .and_then(|c| i64::try_from(c.max(1)).ok())
                .unwrap_or(1),
            // One cluster of several baskets: its size is recorded, or readers
            // would take the baskets' common boundaries for clusters.
            (false, None) if self.cut => entries,
            (false, None) => DEFAULT_AUTO_FLUSH,
            _ => self
                .cluster_entries
                .and_then(|c| i64::try_from(c).ok())
                .unwrap_or(DEFAULT_AUTO_FLUSH),
        };
        let n_ranges = i32::try_from(self.ranges.len()).map_err(|_| invalid("too many ranges"))?;
        let range_ends: Vec<i64> = self.ranges.iter().map(|r| r.0).collect();
        let range_sizes: Vec<i64> = self.ranges.iter().map(|r| r.1).collect();
        Ok(DynObject::new("TTree")
            .with("fUniqueID", 0u32)
            .with("fBits", TREE_BITS)
            .with("fName", self.name.as_str())
            .with("fTitle", self.options.title.as_str())
            .with("fLineColor", 602i16)
            .with("fLineStyle", 1i16)
            .with("fLineWidth", 1i16)
            .with("fFillColor", 0i16)
            .with("fFillStyle", 1001i16)
            .with("fMarkerColor", 1i16)
            .with("fMarkerStyle", 1i16)
            .with("fMarkerSize", 1.0f32)
            .with("fEntries", entries)
            .with("fTotBytes", tot)
            .with("fZipBytes", zip)
            .with("fSavedBytes", 0i64)
            .with("fFlushedBytes", self.flushed_bytes)
            .with("fWeight", 1.0f64)
            .with("fTimerInterval", 0i32)
            .with("fScanField", 25i32)
            .with("fUpdate", 0i32)
            .with("fDefaultEntryOffsetLen", OFFSETS_CAPACITY)
            .with("fNClusterRange", n_ranges)
            .with("fMaxEntries", 1_000_000_000_000i64)
            .with("fMaxEntryLoop", 1_000_000_000_000i64)
            .with("fMaxVirtualSize", 0i64)
            .with("fAutoSave", -300_000_000i64)
            .with("fAutoFlush", auto_flush)
            .with("fEstimate", 1_000_000i64)
            .with("fClusterRangeEnd", Array::I64(range_ends))
            .with("fClusterSize", Array::I64(range_sizes))
            .with("fIOFeatures", io_features())
            .with("fBranches", obj_array(OWNER_LIST_BITS, branches))
            .with("fLeaves", obj_array(0, leaves))
            .with("fAliases", Value::Null)
            .with("fIndexValues", DynObject::new("TArrayD"))
            .with("fIndex", DynObject::new("TArrayI"))
            .with("fTreeIndex", Value::Null)
            .with("fFriends", Value::Null)
            .with("fUserInfo", Value::Null)
            .with("fBranchRef", Value::Null))
    }
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains(['/', '[', ']', ':', ';']) {
        return Err(invalid(format!("invalid branch name `{name}`")));
    }
    Ok(())
}

fn io_features() -> DynObject {
    DynObject::new("ROOT::TIOFeatures").with("fIOBits", 0u8)
}

fn obj_array(bits: u32, objects: Vec<Value>) -> DynObject {
    DynObject::new("TObjArray")
        .with("fUniqueID", 0u32)
        .with("fBits", bits)
        .with("fName", "")
        .with("fLowerBound", 0i32)
        .with("fObjects", Value::List(objects))
}

/// Where a writer's file is, and the directory it writes in.
pub(crate) struct Target<'a> {
    access: Access<'a>,
    pub(crate) dir: usize,
}

enum Access<'a> {
    Scope(&'a Mutex<Option<WritableFile>>),
}

impl<'a> Target<'a> {
    pub(crate) fn scope(file: &'a Mutex<Option<WritableFile>>, dir: usize) -> Self {
        Self {
            access: Access::Scope(file),
            dir,
        }
    }

    pub(crate) fn with<T>(&mut self, f: impl FnOnce(&mut WritableFile) -> Result<T>) -> Result<T> {
        match &mut self.access {
            Access::Scope(m) => f(m
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .ok_or_else(|| Error::malformed("file already closed"))?),
        }
    }
}

/// In update mode, the tree of that name the file had: its key and object.
fn existing_tree(
    file: &WritableFile,
    dir: usize,
    name: &str,
) -> Result<Option<(KeyHeader, DynObject)>> {
    let Some(reader) = file.reader() else {
        return Ok(None);
    };
    let Some(key) = file
        .find_key(dir, name)
        .filter(|k| k.class_name == "TTree")
        .cloned()
    else {
        return Ok(None);
    };
    if !file.is_old(key.seek_key) {
        return Ok(None); // written by this session: a new cycle
    }
    let path = match file.dir_path(dir) {
        p if p.is_empty() => format!("{name};{}", key.cycle),
        p => format!("{p}/{name};{}", key.cycle),
    };
    let tree = reader.get_dyn(&path)?;
    Ok(Some((key, tree)))
}

/// Writes rows of `R` to a flat `TTree`, from
/// [`FileWriter::tree`](crate::FileWriter::tree) or
/// [`DirWriter::tree`](crate::DirWriter::tree).
///
/// Rows are buffered and written a cluster at a time. The tree is complete
/// once [`finish`](Self::finish) returns; a writer dropped unfinished is
/// finished when its file closes (where errors are reported).
///
/// A `String` field is written whole, as a `TLeafC`. ROOT reads a `TLeafC`
/// as a C string, so it stops at a string's first NUL byte; rhizoid and
/// uproot read all of it. (An `RNTuple`'s `std::string` has no such limit.)
///
/// ```
/// #[derive(rhizoid_io::Row)]
/// struct Hit {
///     run: i32,      // run/I
///     xyz: [f32; 3], // xyz[3]/F
///     e: Vec<f64>,   // n_e/I, e[n_e]/D
///     label: String, // label/C
/// }
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("hits.root");
/// rhizoid_io::create(&path, |f| {
///     let mut t = f.tree::<Hit>("hits")?;
///     for run in 0..3 {
///         t.fill(&Hit { run, xyz: [1.0, 2.0, 3.0], e: vec![0.5; run as usize], label: "hit".into() })?;
///     }
///     t.finish()
/// })?;
/// let tree = rhizoid_io::File::open(&path)?.tree("hits")?;
/// assert_eq!(tree.len(), 3);
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
pub struct TreeWriter<'a, R> {
    state: Option<TreeState>,
    target: Target<'a>,
    marks: Vec<(usize, usize, usize)>,
    _row: PhantomData<fn(&R)>,
}

impl<R> fmt::Debug for TreeWriter<'_, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("TreeWriter");
        if let Some(s) = &self.state {
            d.field("name", &s.name).field("entries", &s.entries);
        }
        d.finish_non_exhaustive()
    }
}

impl<'a, R: Row> TreeWriter<'a, R> {
    pub(crate) fn new(
        target: Target<'a>,
        name: &str,
        names: &[String],
        options: TreeOptions,
    ) -> Result<Self> {
        let shapes = R::__shapes();
        let counts = R::__counts();
        let classes = R::__classes();
        let mut target = target;
        let mut state =
            TreeState::new(name, options, names, &shapes, &counts, &classes, target.dir)?;
        // The descriptions of the classes split go into the StreamerInfo.
        let infos: Vec<_> = classes
            .iter()
            .flatten()
            .flat_map(|c| c.infos.clone())
            .collect();
        if !infos.is_empty() {
            target.with(|f| {
                f.register_infos(&infos);
                Ok(())
            })?;
        }
        let dir = target.dir;
        if let Some((key, old)) = target.with(|f| existing_tree(f, dir, name))? {
            state = state.extend(&old, key)?;
        }
        Ok(Self {
            state: Some(state),
            target,
            marks: Vec::new(),
            _row: PhantomData,
        })
    }

    /// Appends a row.
    ///
    /// # Errors
    ///
    /// `InvalidInput` if fields sharing a counter have different lengths
    /// (the row is not written); I/O errors writing a cluster.
    pub fn fill(&mut self, row: &R) -> Result<()> {
        let Some(state) = self.state.as_mut() else {
            return Err(Error::malformed("tree already finished"));
        };
        let split = state
            .branches
            .iter()
            .any(|b| b.split.is_some() || b.strings > 0);
        if state.groups.is_empty() && !split {
            row.__put(&mut state.bufs);
        } else {
            self.marks.clear();
            self.marks.extend(state.bufs.iter().map(LeafBuffer::mark));
            row.__put(&mut state.bufs);
            state.check_row(&self.marks)?;
            if split {
                state.encode_objects(&self.marks)?;
            }
        }
        state.entries += 1;
        if state.should_flush() {
            self.target.with(|f| state.flush(f, false))?;
        }
        Ok(())
    }

    /// Appends rows.
    ///
    /// # Errors
    ///
    /// As [`fill`](Self::fill); the rows before the failing one are written.
    pub fn extend<'r>(&mut self, rows: impl IntoIterator<Item = &'r R>) -> Result<()>
    where
        R: 'r,
    {
        rows.into_iter().try_for_each(|r| self.fill(r))
    }

    /// The number of rows appended.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.state.as_ref().map_or(0, |s| s.entries)
    }

    /// Whether no rows were appended.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Writes the last cluster and the tree object.
    ///
    /// # Errors
    ///
    /// I/O errors; `InvalidInput` if a count or size exceeds ROOT's limits.
    pub fn finish(mut self) -> Result<()> {
        match self.state.take() {
            Some(state) => self.target.with(|f| state.finish(f)),
            None => Ok(()),
        }
    }
}

impl<R> Drop for TreeWriter<'_, R> {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            // No I/O here: the file finishes it when it closes.
            let _ = self.target.with(|f| {
                f.defer_tree(state);
                Ok(())
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_use_roots_classes_and_type_letters() {
        let cases = [
            (Scalar::Bool, "TLeafO", 'O', false, 1),
            (Scalar::I8, "TLeafB", 'B', false, 1),
            (Scalar::U8, "TLeafB", 'b', true, 1),
            (Scalar::I16, "TLeafS", 'S', false, 2),
            (Scalar::U16, "TLeafS", 's', true, 2),
            (Scalar::I32, "TLeafI", 'I', false, 4),
            (Scalar::U32, "TLeafI", 'i', true, 4),
            (Scalar::I64, "TLeafL", 'L', false, 8),
            (Scalar::U64, "TLeafL", 'l', true, 8),
            (Scalar::F32, "TLeafF", 'F', false, 4),
            (Scalar::F64, "TLeafD", 'D', false, 8),
        ];
        for (scalar, class, letter, unsigned, size) in cases {
            for kind in [LeafKind::One, LeafKind::Fixed(4), LeafKind::Jagged] {
                assert_eq!(
                    LeafShape::new(scalar, kind).leaf(),
                    (class, letter, unsigned, size),
                    "{scalar:?} {kind:?}"
                );
            }
        }
        // A string is a TLeafC whatever its scalar.
        assert_eq!(
            LeafShape::new(Scalar::I8, LeafKind::String).leaf(),
            ("TLeafC", 'C', false, 1)
        );
    }

    /// As many entries as fit, offsets included; one at least.
    #[test]
    fn baskets_end_where_the_next_entry_does_not_fit() {
        let ends = |data: usize, starts: Option<&[usize]>, count, size, limit| {
            Entries {
                data: &vec![0; data],
                starts,
                first: 0,
                count,
                size,
            }
            .basket_ends(limit)
        };
        // Ten entries of 4 bytes.
        assert_eq!(ends(40, None, 10, 4, 40), [10]);
        assert_eq!(ends(40, None, 10, 4, 39), [9, 10]);
        assert_eq!(ends(40, None, 10, 4, 12), [3, 6, 9, 10]);
        assert_eq!(ends(40, None, 10, 4, 20), [5, 10]);
        assert_eq!(ends(8, None, 2, 4, 1), [1, 2]);
        // Not the size said: one basket.
        assert_eq!(ends(39, None, 10, 4, 12), [10]);
        assert_eq!(ends(0, None, 3, 0, 12), [3]);
        // Entries of 2, 0, 6 and 1 bytes, and 4 for each one's offset.
        let starts = [0, 2, 2, 8];
        assert_eq!(ends(9, Some(&starts), 4, 1000, 25), [4]);
        assert_eq!(ends(9, Some(&starts), 4, 1000, 24), [3, 4]);
        assert_eq!(ends(9, Some(&starts), 4, 1000, 10), [2, 3, 4]);
        assert_eq!(ends(9, Some(&starts), 4, 1000, 9), [1, 2, 3, 4]);
        assert_eq!(ends(9, Some(&starts), 4, 1000, 15), [2, 4]);
        assert_eq!(ends(9, Some(&starts), 4, 1000, 1), [1, 2, 3, 4]);
        // Not a start an entry: one basket.
        assert_eq!(ends(9, Some(&starts), 5, 1000, 1), [5]);
    }
}
