//! Writing `TTree`s: [`TreeWriter`].
//!
//! A tree is written as ROOT writes one made with `TTree::Branch` and a
//! leaf list: one `TBranch` per column with one `TLeaf{O,B,S,I,L,F,D,C}`,
//! fixed arrays (`xyz[3]/F`), jagged arrays behind a counter branch
//! (`n_xs/I`, `xs[n_xs]/F`), and strings (`label/C`). Rows are buffered and
//! written a cluster at a time, each branch in baskets of a bounded size; the
//! tree object (`TTree` v20) is written when the writer finishes.

use core::fmt;
use std::borrow::{Borrow, Cow};
use std::sync::{Arc, Mutex, PoisonError};

use super::ref_table::NewRows;
use super::split::{Node, name_checksum};
use super::stored::{
    StoredBasket, basket_tables, check_all_whole, cluster_ranges, int, io_features, items,
    obj_array, objects, stored_baskets, text,
};
use crate::class;
use crate::columnar::{Column, FieldType, decoded};
use crate::compress::Compression;
use crate::core::buffer::push_chunks;
use crate::core::error::{Context, Error, Result};
use crate::core::key::KeyHeader;
use crate::core::names::{self, is_pattern, matches};
use crate::element::{Builder, Row, RowField, field_columns, named_fields};
use crate::streamer::{DynObject, Scalar, Scalars, StreamerSet, Value};
use crate::write::IfExists;
use crate::write::{BasketRecord, PreparedBasket, WritableFile, check_name};

/// `TBranch::fBasketSize` and `TBasket::fBufferSize`, as ROOT and uproot
/// declare them (readers size their buffers from the key, not from this).
pub(crate) const BASKET_SIZE: i32 = 32_000;
/// `TBranch::fEntryOffsetLen` of branches with entry offsets, as ROOT 6.42
/// writes it for leaf-list branches. Not zero, or ROOT reads no offsets.
const ENTRY_OFFSET_LEN: i32 = 80;
/// `TBasket::fNevBufSize` of baskets with entry offsets, as ROOT 6.42
/// writes it (the capacity of its offset array).
pub(crate) const OFFSETS_CAPACITY: i32 = 1000;
/// `TTree::fAutoFlush` when no cluster size was set or reached: ROOT's
/// default (flush every 30 MB of compressed data).
const DEFAULT_AUTO_FLUSH: i64 = -30_000_000;
/// `TObject::fBits` of the tree, its branches and its branch list, as
/// ROOT 6.42 writes them.
const TREE_BITS: u32 = 0x8;
const BRANCH_BITS: u32 = 0x0040_0000;
const OWNER_LIST_BITS: u32 = 0x4000;

/// A leaf's class, type letter, signedness and value size, as ROOT declares
/// the type.
fn scalar_leaf(scalar: Scalar) -> (&'static str, char, bool, usize) {
    match decoded(scalar) {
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

/// Options for a tree.
#[derive(Clone, Debug)]
pub struct TreeOptions {
    title: String,
    names: Option<Vec<String>>,
    /// Columns, by name or pattern, and what counts them.
    counters: Vec<(String, String)>,
    cluster_entries: Option<u64>,
    cluster_bytes: usize,
    basket_bytes: usize,
    compression: Option<Compression>,
    branch_compression: Vec<(String, Compression)>,
    if_exists: IfExists,
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            title: String::new(),
            names: None,
            counters: Vec::new(),
            cluster_entries: None,
            cluster_bytes: 30_000_000,
            basket_bytes: 128_000,
            compression: None,
            branch_compression: Vec::new(),
            if_exists: IfExists::Refuse,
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
    /// use rhizoid_io::{FileWriter, TreeOptions, WriteOptions};
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-names-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("t.root");
    /// let f = FileWriter::create(&path, WriteOptions::new())?;
    /// let options = TreeOptions::new().column_names(["run", "pt"]);
    /// let mut t = f.tree::<(i32, Vec<f32>)>("t", options)?;
    /// t.fill(&(1, vec![41.5, 20.25]))?;
    /// t.finish()?;
    /// f.finish()?;
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    #[must_use]
    pub fn column_names<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.names = Some(names.into_iter().map(Into::into).collect());
        self
    }

    /// The branch names given, taken out.
    pub(crate) fn take_names(&mut self) -> Option<Vec<String>> {
        self.names.take()
    }

    /// Counts columns of lists by the branch named with each, as ROOT's
    /// trees do (`Muon_pt[nMuon]/F`), where each would have a counter of its
    /// own, `n_Muon_pt`. A column is named as in a
    /// [`Projection`](crate::read::Projection): `"Muon_*"` is every column
    /// whose name starts with `Muon_`. Calls add up.
    ///
    /// Columns of one counter have as many values in each entry: a batch
    /// where they do not is refused. The counter may be a column too, of
    /// integers, which must then be those numbers of values; its branch
    /// keeps its type. Else it is made from the lists, a 32-bit integer.
    /// Either way, its branch comes before those it counts. An unsigned one
    /// goes no further than a signed one of its size, as ROOT keeps its
    /// largest value in one (`TLeaf::fMaximum`): a batch past it is refused,
    /// `LimitExceeded`.
    ///
    /// [`Tree::counters`](crate::Tree::counters) gives those of a tree that
    /// is read. This is for a tree written from columns: the lists of a row
    /// say theirs, `#[root(count = "nMuon")]`.
    ///
    /// ```
    /// use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-counters-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("t.root");
    /// let pt = vec![vec![41.5_f32, 20.25], vec![7.0]];
    /// let charge = vec![vec![1, -1], vec![1]];
    /// let f = FileWriter::create(&path, WriteOptions::new())?;
    /// f.put_tree(
    ///     "Events",
    ///     [("Muon_pt", pt.into()), ("Muon_charge", charge.into())],
    ///     TreeOptions::new().counters([("Muon_*", "nMuon")]),
    /// )?;
    /// f.finish()?;
    /// let tree = File::open(&path, ReadOptions::new())?.tree("Events")?;
    /// let names: Vec<&str> = tree.branches().iter().map(|b| b.name()).collect();
    /// assert_eq!(names, ["nMuon", "Muon_pt", "Muon_charge"]);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    ///
    /// Reported when the tree is started: `NotFound` for a name or a pattern
    /// of no column; `InvalidInput` for a column that is not a list of
    /// numbers, one given two counters, or a counter that is a column of
    /// other than integers.
    #[must_use]
    pub fn counters<C: Into<String>, N: Into<String>>(
        mut self,
        counters: impl IntoIterator<Item = (C, N)>,
    ) -> Self {
        let counters = counters.into_iter().map(|(c, n)| (c.into(), n.into()));
        self.counters.extend(counters);
        self
    }

    /// What to do about a tree of the same name, in an update. The default
    /// is to refuse.
    ///
    /// ```
    /// use rhizoid_io::{File, FileWriter, IfExists, ReadOptions, TreeOptions, UpdateOptions, WriteOptions};
    /// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-exists-{}", std::process::id()));
    /// # std::fs::create_dir_all(&dir)?;
    /// # let path = dir.join("t.root");
    /// # #[derive(rhizoid_io::Root)]
    /// # struct Event { run: i32 }
    /// let f = FileWriter::create(&path, WriteOptions::new())?;
    /// let mut t = f.tree::<Event>("t", TreeOptions::new())?;
    /// t.fill(Event { run: 1 })?;
    /// t.finish()?;
    /// f.finish()?;
    /// let f = FileWriter::update(&path, UpdateOptions::new())?;
    /// let options = TreeOptions::new().if_exists(IfExists::Extend);
    /// let mut t = f.tree::<Event>("t", options)?;
    /// t.fill(Event { run: 2 })?;
    /// t.finish()?;
    /// f.finish()?;
    /// assert_eq!(File::open(&path, ReadOptions::new())?.tree("t")?.len(), 2);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), rhizoid_io::Error>(())
    /// ```
    #[must_use]
    pub fn if_exists(mut self, what: IfExists) -> Self {
        self.if_exists = what;
        self
    }

    /// Gives the columns `fields` the counters named for them.
    pub(crate) fn count(&self, fields: &mut [RowField]) -> Result<()> {
        count_columns(fields, &self.counters)
    }

    pub(crate) fn adds_branches(&self) -> bool {
        self.if_exists == IfExists::AddBranches
    }

    /// Compresses the tree's baskets this way. The default is the file's
    /// compression.
    #[must_use]
    pub fn compression(mut self, c: Compression) -> Self {
        self.compression = Some(c);
        self
    }

    /// Compresses the baskets of one branch this way, and those of its
    /// sub-branches: the branch of a field, or a counter, by its name.
    #[must_use]
    pub fn branch_compression(mut self, branch: impl Into<String>, c: Compression) -> Self {
        self.branch_compression.push((branch.into(), c));
        self
    }

    /// Sets the tree's title. The default is empty; a tree that is extended
    /// ([`IfExists::Extend`]) then keeps its own.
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

/// The checksum ROOT's collection proxy gives a `std::vector` of vectors
/// of `scalar` (`TClass::GetCheckSum`, read from ROOT 6.40: it is of no
/// formula of the name alone).
fn nested_checksum(scalar: Scalar) -> u32 {
    match scalar {
        Scalar::Bool => 723_642_738,
        Scalar::I8 => 723_640_794,
        Scalar::U8 => 1_634_559_415,
        Scalar::I16 => 2_170_962_476,
        Scalar::U16 => 608_751_043,
        Scalar::I32 => 302_296_425,
        Scalar::U32 => 4_220_325_614,
        Scalar::I64 => 2_589_173_317,
        Scalar::U64 => 4_042_251_808,
        Scalar::F32 => 2_219_069_760,
        _ => 3_084_746_367,
    }
}

/// The values of an array as a basket stores them.
pub(crate) fn be_bytes(values: &Scalars) -> Vec<u8> {
    let mut out = Vec::new();
    push_be(values, 0..values.len(), &mut out);
    out
}

/// Appends `values[range]`, big-endian.
fn push_be(values: &Scalars, range: core::ops::Range<usize>, out: &mut Vec<u8>) {
    macro_rules! each {
        ($($v:ident: $t:ty),*) => {
            match values {
                Scalars::Bool(v) => {
                    out.extend(v.get(range).unwrap_or_default().iter().map(|&b| u8::from(b)));
                }
                $(Scalars::$v(v) => {
                    let v = v.get(range).unwrap_or_default();
                    push_chunks(v, out, <$t>::to_be_bytes);
                })*
            }
        };
    }
    each!(I8: i8, U8: u8, I16: i16, U16: u16, I32: i32, U32: u32, I64: i64, U64: u64, F32: f32, F64: f64);
}

/// A string's length as ROOT stores it: a byte, or 255 and four.
pub(crate) fn string_bytes(s: &str, data: &mut Vec<u8>) -> Option<()> {
    if let Some(n) = u8::try_from(s.len()).ok().filter(|&n| n < 255) {
        data.push(n);
    } else {
        data.push(255);
        data.extend_from_slice(&i32::try_from(s.len()).ok()?.to_be_bytes());
    }
    data.extend_from_slice(s.as_bytes());
    Some(())
}

/// Item `i` of a collection kept whole, as ROOT streams it: how many items
/// a list has and the items, a string's length and characters.
pub(crate) fn item_bytes(column: &Column, i: usize, data: &mut Vec<u8>) -> Option<()> {
    let span = |offsets: &[usize]| Some(*offsets.get(i)?..*offsets.get(i + 1)?);
    match column {
        Column::Strings(s) => string_bytes(s.get(i)?, data),
        Column::Jagged { offsets, values } => {
            let items = span(offsets)?;
            data.extend_from_slice(&i32::try_from(items.len()).ok()?.to_be_bytes());
            push_be(values, items, data);
            Some(())
        }
        Column::List { offsets, items } => {
            let own = span(offsets)?;
            data.extend_from_slice(&i32::try_from(own.len()).ok()?.to_be_bytes());
            own.into_iter()
                .try_for_each(|item| item_bytes(items, item, data))
        }
        _ => None,
    }
}

/// Whether a collection is written by [`whole_entries`].
pub(crate) fn is_whole(column: &Column) -> bool {
    match column {
        Column::Strings(_) | Column::Jagged { .. } => true,
        Column::List { items, .. } => is_whole(items),
        _ => false,
    }
}

/// Fills the header of a collection that starts at `start` and is all that
/// follows it: the count of the bytes after it, and a version.
pub(crate) fn collection_header(data: &mut [u8], start: usize) -> Option<()> {
    const BYTE_COUNT: u32 = 0x4000_0000;
    let count = data.len().checked_sub(start + 4)?;
    let count = u32::try_from(count).ok().filter(|c| c & BYTE_COUNT == 0)?;
    let (counted, version) = data.get_mut(start..start + 6)?.split_at_mut(4);
    counted.copy_from_slice(&(count | BYTE_COUNT).to_be_bytes());
    version.copy_from_slice(&NESTED_STREAMED_VERSION.to_be_bytes());
    Some(())
}

/// The entries of a branch of collections kept whole, and where each
/// starts: a byte count and a version, then the collection.
pub(crate) fn whole_entries(column: &Column) -> Result<(Vec<u8>, Vec<usize>)> {
    let bad = || Error::invalid_input("a collection that does not fit an entry");
    let (mut data, mut starts) = (Vec::new(), Vec::with_capacity(column.len()));
    for entry in 0..column.len() {
        let start = data.len();
        starts.push(start);
        data.extend_from_slice(&[0; 6]);
        item_bytes(column, entry, &mut data).ok_or_else(bad)?;
        collection_header(&mut data, start).ok_or_else(bad)?;
    }
    Ok((data, starts))
}

/// The class of a collection kept whole in a branch, and its checksum:
/// vectors and sets, to any depth, of numbers and strings.
fn whole_class(ty: &FieldType) -> Option<(String, u32)> {
    fn whole(item: &FieldType) -> bool {
        match item {
            FieldType::Scalar(_) | FieldType::String => true,
            FieldType::Vec(item) | FieldType::Set { item, .. } => whole(item),
            _ => false,
        }
    }
    let class = class::type_name(ty).filter(|_| whole(ty))?;
    let known = match ty {
        FieldType::Vec(item) => match &**item {
            FieldType::String => Some(2_038_122_176),
            FieldType::Vec(inner) => match &**inner {
                FieldType::Scalar(scalar) => Some(nested_checksum(*scalar)),
                FieldType::String => Some(2_984_708_039),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    let checksum = known.unwrap_or_else(|| name_checksum(&class));
    Some((class, checksum))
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

/// A basket's part of the entries: their bytes, their offsets (when of
/// variable size: in the whole entries', with the first of them, which
/// they are counted from in the basket), its `fNevBuf` and `fNevBufSize`,
/// and its first entry.
#[derive(Clone)]
struct Cut<'a> {
    data: &'a [u8],
    starts: Option<(&'a [usize], usize)>,
    nev: (i32, i32),
    first: i64,
}

impl<'a> Entries<'a> {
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
        (limit, compression): (usize, Compression),
        mut written: impl FnMut(&BasketRecord, i64) -> Result<()>,
    ) -> Result<()> {
        // Each basket's entries, then their objects made a window at a
        // time (compressed in parallel with the `rayon` feature), written
        // in order.
        let mut cuts = Vec::new();
        let mut lo = 0;
        for hi in self.basket_ends(limit) {
            let nev = i32::try_from(hi - lo)
                .map_err(|_| Error::limit_exceeded("too many entries in a basket"))?;
            let first = i64::try_from(lo)
                .ok()
                .and_then(|lo| self.first.checked_add(lo))
                .ok_or_else(|| Error::limit_exceeded("too many entries"))?;
            let (data, starts) = if hi - lo == self.count {
                (self.data, self.starts.map(|s| (s, 0)))
            } else if let Some(starts) = self.starts {
                let begin = starts[lo];
                let end = starts.get(hi).copied().unwrap_or(self.data.len());
                (&self.data[begin..end], Some((&starts[lo..hi], begin)))
            } else {
                let size = usize::try_from(self.size).unwrap_or(0);
                (&self.data[lo * size..hi * size], None)
            };
            let size = match &starts {
                Some((s, _)) => {
                    OFFSETS_CAPACITY.max(i32::try_from(s.len() + 1).unwrap_or(i32::MAX))
                }
                None => self.size,
            };
            cuts.push(Cut {
                data,
                starts,
                nev: (nev, size),
                first,
            });
            lo = hi;
        }
        let prepare = |cut: &Cut<'a>| {
            PreparedBasket::new(
                (branch, tree, true, None),
                cut.data,
                cut.starts,
                compression,
            )
        };
        // Uncompressed, an object is a copy: one at a time.
        let window = if compression.algorithm().is_some() {
            crate::par_window()
        } else {
            1
        };
        for window in cuts.chunks(window) {
            let prepared = if compression.algorithm().is_some() {
                crate::par_map(window, prepare)
            } else {
                window.iter().map(prepare).collect()
            };
            for (cut, prepared) in window.iter().zip(prepared) {
                let record = file.place_basket((dir, branch, tree), &prepared?, cut.nev)?;
                written(&record, cut.first)?;
            }
        }
        Ok(())
    }
}

/// What a branch holds, and how its entries are laid out.
#[derive(Debug)]
enum Layout {
    /// One number an entry (`x/F`).
    One(Scalar),
    /// So many numbers an entry (`x[3]/F`).
    Fixed(Scalar, usize),
    /// Any number of numbers, or of so many together, counted by that
    /// branch (`x[n]/F`, `x[n][3]/F`).
    Jagged {
        scalar: Scalar,
        counter: usize,
        inner: usize,
    },
    /// A string (`x/C`).
    Text,
    /// How many items the entries of lists have.
    Count(Count),
    /// A collection kept whole: its class and the checksum ROOT gives it.
    Whole(String, u32),
    /// An object, or a `std::vector` of objects, split into branches: their
    /// tree, and the descriptions objects are written with.
    Split(Box<Node>, Arc<StreamerSet>),
}

/// What a counter counts, and how.
#[derive(Clone, Copy, Debug)]
struct Count {
    /// The first field it counts, and how many values its items have.
    first: usize,
    inner: usize,
    /// The integer it is written as.
    scalar: Scalar,
    /// The field that holds it, if one does.
    own: Option<usize>,
}

impl Count {
    /// The counter `name`, whose first list is field `first`.
    fn new(name: &str, first: usize, fields: &[RowField]) -> Self {
        let own = fields.iter().position(|f| f.counter && f.name == name);
        let scalar = match own.and_then(|i| fields.get(i)).map(|f| &f.ty) {
            Some(FieldType::Scalar(scalar)) => *scalar,
            _ => Scalar::I32,
        };
        Self {
            first,
            inner: fields.get(first).map_or(1, |f| inner_of(&f.ty)),
            scalar,
            own,
        }
    }

    /// The bits of the integer it is written as.
    fn bits(self) -> usize {
        8 * scalar_leaf(self.scalar).3
    }

    /// The most values it counts in an entry. ROOT keeps the largest of a
    /// counter's values in a signed integer of its size (`fMaximum`), and
    /// reads no more values than that: an unsigned one goes no further.
    fn most(self) -> u64 {
        u64::MAX >> (65 - self.bits())
    }

    /// Appends `n` as it is written, if it is no more than [`Self::most`].
    fn push(self, n: usize, out: &mut Vec<u8>) -> Result<()> {
        let bytes = match self.scalar {
            Scalar::I8 | Scalar::U8 => i8::try_from(n).map(|n| n.to_be_bytes().to_vec()),
            Scalar::I16 | Scalar::U16 => i16::try_from(n).map(|n| n.to_be_bytes().to_vec()),
            Scalar::I64 | Scalar::U64 => i64::try_from(n).map(|n| n.to_be_bytes().to_vec()),
            _ => i32::try_from(n).map(|n| n.to_be_bytes().to_vec()),
        };
        let bytes = bytes.map_err(|_| {
            Error::limit_exceeded(format!(
                "{n} values in an entry are too many for a counter of {} bits",
                self.bits()
            ))
        })?;
        out.extend_from_slice(&bytes);
        Ok(())
    }
}

#[derive(Debug)]
struct BranchState {
    name: String,
    /// The field its values are; of a counter, the first it counts.
    field: usize,
    layout: Layout,
    baskets: Vec<StoredBasket>,
    tot_bytes: i64,
    zip_bytes: i64,
    /// The longest string, or the largest count of a counter.
    longest: usize,
    /// How its baskets are compressed, if not as the tree's.
    compression: Option<Compression>,
}

impl BranchState {
    fn new(name: String, field: usize, layout: Layout) -> Self {
        Self {
            name,
            field,
            layout,
            baskets: Vec::new(),
            tot_bytes: 0,
            zip_bytes: 0,
            longest: 0,
            compression: None,
        }
    }

    /// Its leaf's class, type letter, signedness and value size.
    fn leaf(&self) -> (&'static str, char, bool, usize) {
        match self.layout {
            Layout::One(s) | Layout::Fixed(s, _) | Layout::Jagged { scalar: s, .. } => {
                scalar_leaf(s)
            }
            Layout::Count(count) => scalar_leaf(count.scalar),
            Layout::Text => ("TLeafC", 'C', false, 1),
            Layout::Whole(..) | Layout::Split(..) => ("TLeafElement", ' ', false, 0),
        }
    }
}

/// How a leaf's title says that its values are so many together.
fn inner_title(inner: usize) -> String {
    match inner {
        1 => String::new(),
        n => format!("[{n}]"),
    }
}

/// The offsets and the values of a column of lists of numbers, or of so
/// many numbers together: the offsets count these.
fn jagged(column: &Column, inner: usize) -> Option<(Cow<'_, [usize]>, &Scalars)> {
    match column {
        Column::Jagged { offsets, values } if inner == 1 => Some((offsets.into(), values)),
        Column::Jagged { offsets, values } => {
            let groups = offsets.iter().map(|o| o.checked_div(inner));
            Some((groups.collect::<Option<Vec<_>>>()?.into(), values))
        }
        Column::List { offsets, items } => match &**items {
            Column::Fixed { len, values } if *len == inner => Some((offsets.into(), values)),
            _ => None,
        },
        _ => None,
    }
}

/// How many values the items of a list have together.
fn inner_of(ty: &FieldType) -> usize {
    match ty {
        FieldType::Vec(item) => match &**item {
            FieldType::Array { len, .. } => *len,
            _ => 1,
        },
        _ => 1,
    }
}

/// Whether a counter counts it: a list of numbers, or of arrays of them.
pub(crate) fn is_counted(ty: &FieldType) -> bool {
    match ty {
        FieldType::Vec(item) => match &**item {
            FieldType::Array { item, .. } => matches!(**item, FieldType::Scalar(_)),
            item => matches!(item, FieldType::Scalar(_)),
        },
        _ => false,
    }
}

/// Gives the columns `fields` the counters named for them, by name or
/// pattern ([`TreeOptions::counters`]).
fn count_columns(fields: &mut [RowField], counters: &[(String, String)]) -> Result<()> {
    for (columns, counter) in counters {
        // A pattern, unless it is a name that is there.
        let named = fields.iter().any(|f| f.name == *columns);
        if !named && !is_pattern(columns) {
            let there = fields.iter().map(|f| f.name.as_str());
            return Err(Error::not_found(format!(
                "no column `{columns}` for `{counter}` to count{}",
                names::instead(columns, there)
            )));
        }
        let mut found = false;
        for field in fields.iter_mut() {
            let name = &field.name;
            if !(name == columns || !named && matches(columns, name)) {
                continue;
            }
            found = true;
            if !is_counted(&field.ty) {
                return Err(Error::invalid_input(format!(
                    "column `{name}` is {}, not a list of numbers: `{counter}` cannot count it",
                    field.ty
                )));
            }
            if let Some(other) = field.count.as_ref().filter(|other| *other != counter) {
                return Err(Error::invalid_input(format!(
                    "column `{name}` is given two counters, `{other}` and `{counter}`"
                )));
            }
            field.count = Some(counter.clone());
        }
        if !found {
            return Err(Error::not_found(format!(
                "no column matches `{columns}`, for `{counter}` to count"
            )));
        }
        if let Some(field) = fields.iter_mut().find(|f| f.name == *counter) {
            field.counter = matches!(
                field.ty,
                FieldType::Scalar(
                    Scalar::I8
                        | Scalar::U8
                        | Scalar::I16
                        | Scalar::U16
                        | Scalar::I32
                        | Scalar::U32
                        | Scalar::I64
                        | Scalar::U64
                )
            );
            if !field.counter {
                return Err(Error::invalid_input(format!(
                    "column `{counter}` is {}, not integers: it cannot count `{columns}`",
                    field.ty
                )));
            }
        }
    }
    Ok(())
}

/// The branch of a collection of other than numbers: of objects split into
/// branches if they can be, else kept whole.
fn of_collection(name: &str, ty: &FieldType) -> Result<Layout> {
    if let Some((class, checksum)) = whole_class(ty) {
        return Ok(Layout::Whole(class, checksum));
    }
    let set = class::descriptions(ty)?;
    let node = match Node::collection(name, ty, &set)? {
        Some(node) => node,
        None => Node::whole(name, ty)?,
    };
    Ok(Layout::Split(Box::new(node), set))
}

/// The branch of field `i` of a row, of the type `ty`.
fn layout(name: &str, ty: &FieldType) -> Result<Layout> {
    let unsupported = |what: &str| {
        Err(Error::unsupported(format!(
            "{what}; write it to an RNTuple"
        )))
    };
    // What is split of the field: the objects of a collection, or it.
    let split = match ty {
        FieldType::Vec(item) => class::splits_tuples(item),
        FieldType::Map { key, value, .. } => {
            class::splits_tuples(key) && class::splits_tuples(value)
        }
        ty => class::splits_tuples(ty),
    };
    if !split {
        return Err(Error::unsupported(format!(
            "a std::tuple in a collection or an object that is not split is not written in a \
             tree: {}; write it to an RNTuple, or as a field or a `Vec` of its own, which are \
             split",
            class::TUPLES
        )));
    }
    Ok(match ty {
        FieldType::Scalar(scalar) => Layout::One(*scalar),
        FieldType::String => Layout::Text,
        FieldType::Array { len, item } => match **item {
            FieldType::Scalar(scalar) => Layout::Fixed(scalar, *len),
            _ => return unsupported("a tree has no branch for an array of this type"),
        },
        FieldType::Vec(item) => match &**item {
            // Its counter is found by the caller.
            FieldType::Scalar(scalar) => Layout::Jagged {
                scalar: *scalar,
                counter: usize::MAX,
                inner: 1,
            },
            FieldType::Array { len, item } if *len > 0 => match **item {
                FieldType::Scalar(scalar) => Layout::Jagged {
                    scalar,
                    counter: usize::MAX,
                    inner: *len,
                },
                _ => return unsupported("a tree has no branch for a vector of this type"),
            },
            _ => of_collection(name, ty)?,
        },
        FieldType::Set { .. } | FieldType::Map { .. } => of_collection(name, ty)?,
        FieldType::Tuple(_) if class::record(ty).is_none() => {
            return unsupported("a tree has no branch written for this type");
        }
        FieldType::Record(_) | FieldType::Tuple(_) => {
            // An object's sub-branches are named after it: `name.`.
            let dotted = format!("{}.", name.trim_end_matches('.'));
            let set = class::descriptions(ty)?;
            Layout::Split(Box::new(Node::object(&dotted, ty, &set)?), set)
        }
        FieldType::Variant(_) => {
            return unsupported("a tree has no branch for a std::variant");
        }
        FieldType::Atomic(_) => return unsupported("a tree has no branch for a std::atomic"),
        FieldType::Bitset(_) => return unsupported("a tree has no branch for a std::bitset"),
        FieldType::Owned(_) => {
            return unsupported("a tree has no branch for a std::unique_ptr");
        }
        FieldType::Any => {
            return Err(Error::unsupported("a `Value` is read, and not written"));
        }
        _ => return unsupported("a tree has no branch written for this type"),
    })
}

/// A tree being written, independent of its row type.
#[derive(Debug)]
pub(crate) struct TreeState {
    name: String,
    options: TreeOptions,
    /// The names of the fields.
    fields: Vec<String>,
    branches: Vec<BranchState>,
    /// Fields whose counter is shared; their lengths must agree.
    groups: Vec<Vec<usize>>,
    /// A last cluster handed over by the writer's `finish`, written with
    /// the tree.
    kept: Option<Vec<Column>>,
    entries: u64,
    /// The cluster size, once set or reached.
    cluster_entries: Option<u64>,
    /// Whether a cluster was written before the last.
    flushed: bool,
    /// Whether a branch took several baskets in a cluster.
    cut: bool,
    flushed_bytes: i64,
    /// The directory it is written in.
    dir: usize,
    /// Whether a cluster was not written: what is there is not whole.
    failed: bool,
    /// Cluster ranges before the clusters of this session
    /// (`fClusterRangeEnd`, inclusive, and `fClusterSize`).
    ranges: Vec<(i64, i64)>,
    /// The tree this one extends (update mode): its key, replaced at finish.
    extends: Option<KeyHeader>,
    /// The entries before this session.
    first_new: u64,
    /// That tree: at finish, what the new entries or branches change is
    /// changed in it, and the rest is written as it was.
    old: Option<Box<DynObject>>,
    /// Its table of references, if the new entries get rows in it.
    table: Option<NewRows>,
}

impl TreeState {
    /// A tree named `name`, of these fields, in directory `dir`.
    pub(crate) fn new(
        name: &str,
        options: TreeOptions,
        fields: &[RowField],
        dir: usize,
    ) -> Result<Self> {
        check_name(name)?;
        let mut branches: Vec<BranchState> = Vec::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (i, field) in fields.iter().enumerate() {
            let name = &field.name;
            check_branch(name)?;
            // A column that counts, made before the first list it counts.
            let made = |b: &BranchState| matches!(b.layout, Layout::Count(c) if c.own == Some(i));
            if branches.iter().any(made) {
                continue;
            }
            if branches.iter().any(|b| b.name == *name) {
                return Err(Error::invalid_input(format!(
                    "two branches are named `{name}`"
                )));
            }
            if fields[i + 1..].iter().any(|f| f.name == *name) {
                return Err(Error::invalid_input(format!(
                    "two fields are named `{name}`"
                )));
            }
            if field.counter {
                // Its branch holds the lengths of what it counts.
                let first = fields
                    .iter()
                    .position(|f| f.count.as_ref() == Some(name))
                    .ok_or_else(|| Error::invalid_input(format!("`{name}` counts no field")))?;
                branches.push(BranchState::new(
                    name.clone(),
                    first,
                    Layout::Count(Count::new(name, first, fields)),
                ));
                continue;
            }
            let mut own = layout(name, &field.ty)
                .map_err(|e| e.with_context(Context::Column(name.clone())))?;
            if let Layout::Jagged { counter, .. } = &mut own {
                let count = field.count.clone().unwrap_or_else(|| format!("n_{name}"));
                check_branch(&count)?;
                *counter = Self::counter(i, &count, fields, &mut branches, &mut groups)?;
            }
            let name = match &own {
                Layout::Split(node, _) => node.name().to_owned(),
                _ => name.clone(),
            };
            branches.push(BranchState::new(name, i, own));
        }
        for (name, compression) in &options.branch_compression {
            let branch = branches
                .iter_mut()
                .find(|b| b.name == *name || b.name.strip_suffix('.') == Some(name));
            let branch = branch.ok_or_else(|| {
                Error::invalid_input(format!(
                    "no branch `{name}` to compress in a way of its own"
                ))
            })?;
            branch.compression = Some(*compression);
        }
        Ok(Self {
            name: name.to_owned(),
            cluster_entries: options.cluster_entries,
            options,
            fields: fields.iter().map(|f| f.name.clone()).collect(),
            branches,
            groups,
            kept: None,
            entries: 0,
            flushed: false,
            cut: false,
            failed: false,
            flushed_bytes: 0,
            dir,
            ranges: Vec::new(),
            extends: None,
            first_new: 0,
            old: None,
            table: None,
        })
    }

    /// The branch counting field `i` under the name `count`: one there
    /// already, shared with the field it was made for, or a new one.
    fn counter(
        i: usize,
        count: &str,
        fields: &[RowField],
        branches: &mut Vec<BranchState>,
        groups: &mut Vec<Vec<usize>>,
    ) -> Result<usize> {
        if fields.iter().any(|f| f.name == count && !f.counter) {
            return Err(Error::invalid_input(format!(
                "the counter of `{}`, `{count}`, is also a field: name it as the counter, with \
                 `TreeOptions::counters` for columns, or `#[root(count = \"…\")]` for a struct, \
                 which names an earlier `i32` field",
                fields[i].name
            )));
        }
        let Some(at) = branches.iter().position(|b| b.name == count) else {
            branches.push(BranchState::new(
                count.to_owned(),
                i,
                Layout::Count(Count::new(count, i, fields)),
            ));
            return Ok(branches.len() - 1);
        };
        let Layout::Count(Count { first, .. }) = branches[at].layout else {
            return Err(Error::invalid_input(format!("`{count}` is not a counter")));
        };
        if first != i {
            match groups.iter_mut().find(|g| g.first() == Some(&first)) {
                Some(g) => g.push(i),
                None => groups.push(vec![first, i]),
            }
        }
        Ok(at)
    }

    /// Continues the tree `old` (update mode): same branches, its baskets
    /// kept, its entries as the first ones; its clusters become an explicit
    /// range, and its key is replaced by the new cycle at finish.
    fn extend(mut self, old: DynObject, key: KeyHeader) -> Result<Self> {
        let name = self.name.clone();
        let mismatch = |what: String| {
            Error::invalid_input(format!(
                "tree `{name}` cannot be extended with these rows: {what}"
            ))
        };
        // A leaf may be read first in another's `fLeafCount`, and be a
        // reference in its branch's `fLeaves`.
        let index = old.index();
        let branches: Vec<&DynObject> = objects(&old, "fBranches").collect();
        for branch in &branches {
            check_all_whole(branch, int(&old, "fEntries"))?;
        }
        if branches.len() != self.branches.len() {
            return Err(mismatch(format!(
                "it has {} branches, the rows {}",
                branches.len(),
                self.branches.len()
            )));
        }
        for (i, o) in branches.iter().enumerate() {
            // A split field: its branches continue theirs, one by one.
            if let Layout::Split(node, _) = &mut self.branches[i].layout {
                node.restore(o)?;
                continue;
            }
            let (title, class) = {
                let b = &self.branches[i];
                if let Layout::Whole(wanted, _) = &b.layout {
                    // The collection's class says what it holds.
                    let found = text(o, "fClassName");
                    if found != wanted {
                        return Err(mismatch(format!(
                            "branch `{}` holds {found}, the rows write {wanted}",
                            b.name
                        )));
                    }
                    (self.branch_title(b), "TLeafElement")
                } else {
                    (self.branch_title(b), b.leaf().0)
                }
            };
            let leaf = crate::tree::stored::resolved(o, "fLeaves", &index).next();
            let found = (
                text(o, "fName"),
                text(o, "fTitle"),
                leaf.map_or("", DynObject::class),
            );
            let b = &mut self.branches[i];
            if found != (b.name.as_str(), title.as_str(), class) {
                return Err(mismatch(format!(
                    "branch {} is `{}` ({}, {}), the rows write `{}` ({title}, {class})",
                    i, found.0, found.1, found.2, b.name
                )));
            }
            b.baskets = stored_baskets(o)?;
            b.tot_bytes = int(o, "fTotBytes");
            b.zip_bytes = int(o, "fZipBytes");
            if let Some(leaf) = leaf {
                let longest = if leaf.class() == "TLeafC" {
                    int(leaf, "fLen").saturating_sub(1)
                } else {
                    int(leaf, "fMaximum")
                };
                b.longest = usize::try_from(longest).unwrap_or(0);
            }
        }
        let entries = u64::try_from(int(&old, "fEntries")).unwrap_or(0);
        // The old clusters: its ranges, then its tail as one more range.
        self.ranges = cluster_ranges(&old)?;
        self.entries = entries;
        self.first_new = entries;
        self.flushed_bytes = int(&old, "fFlushedBytes");
        self.extends = Some(key);
        self.table = NewRows::of(&old);
        self.old = Some(Box::new(old));
        Ok(self)
    }

    /// Adds its branches to the tree `old` (update mode), for the entries it
    /// has: what else it holds stays as it is.
    fn add_to(mut self, old: DynObject, key: KeyHeader) -> Result<Self> {
        for name in self.branches.iter().map(|b| b.name.as_str()) {
            let there = objects(&old, "fBranches").any(|b| text(b, "fName") == name);
            if there {
                return Err(Error::already_exists(format!(
                    "tree `{}` has a branch `{name}`",
                    self.name
                )));
            }
        }
        self.extends = Some(key);
        self.old = Some(Box::new(old));
        Ok(self)
    }

    /// Refuses a tree that cannot be written again with all that it holds,
    /// before any row is taken.
    fn check_old(&mut self, file: &WritableFile, name: &str) -> Result<()> {
        let Some(old) = self.old.take() else {
            return Ok(());
        };
        // Extended, it loses its index: what that is does not matter.
        let old = if self.options.adds_branches() {
            *old
        } else {
            self.with_entries(*old, &self.object(file.compression_setting_value())?)
        };
        file.check_dyn(self.dir, name, &old).map_err(|e| {
            e.hinting(
                "a tree that is extended, or given branches, is written again with all that it \
                 holds: write these to a new tree",
            )
        })?;
        self.old = Some(Box::new(old));
        Ok(())
    }

    /// The tree `old` with the entries `new` has after its own: its
    /// branches list the baskets of both. What says nothing of the entries
    /// stays (weight, aliases, friends, user information, ...). An index
    /// would say that the new entries are not there: it is left out.
    fn with_entries(&self, mut old: DynObject, new: &DynObject) -> DynObject {
        if !self.options.title.is_empty() {
            old.set("fTitle", self.options.title.as_str());
        }
        let table = old.get("fBranchRef").and_then(Value::as_object);
        let bytes = |member: &str| {
            let table = table.map_or(0, |table| int(table, member));
            int(new, member).saturating_add(table)
        };
        let (tot, zip) = (bytes("fTotBytes"), bytes("fZipBytes"));
        // A tree of an early ROOT 5 has no ranges to say where clusters of
        // another size begin: they are then found from the baskets.
        if old.get("fClusterRangeEnd").is_some() {
            take(&mut old, new, "fAutoFlush");
        } else if old.get("fAutoFlush").is_some() {
            old.set("fAutoFlush", DEFAULT_AUTO_FLUSH);
        }
        for member in [
            "fEntries",
            "fFlushedBytes",
            "fNClusterRange",
            "fClusterRangeEnd",
            "fClusterSize",
            "fTreeIndex",
            "fIndexValues",
            "fIndex",
        ] {
            take(&mut old, new, member);
        }
        old.set("fTotBytes", tot).set("fZipBytes", zip);
        continue_branches(&mut old, new);
        old
    }

    /// The tree `old` with the branches and leaves of `new` after its own.
    fn with_branches(&self, mut old: DynObject, new: &DynObject) -> Result<DynObject> {
        let entries = int(&old, "fEntries");
        if u64::try_from(entries) != Ok(self.entries) {
            return Err(Error::invalid_input(format!(
                "{} entries of branches added to tree `{}`, which has {entries}",
                self.entries, self.name
            )));
        }
        for member in ["fBranches", "fLeaves"] {
            let list = old.get(member).and_then(Value::as_object).cloned();
            let mut list = list.ok_or_else(|| Error::malformed("a tree without branches"))?;
            let all = [items(&old, member), items(new, member)].concat();
            list.set("fObjects", Value::List(all));
            old.set(member, Value::Object(Box::new(list)));
        }
        for member in ["fTotBytes", "fZipBytes"] {
            old.set(member, int(&old, member).saturating_add(int(new, member)));
        }
        Ok(old)
    }

    /// Checks that fields sharing a counter have as many values in an
    /// entry: `count` of each field.
    fn check_counts(&self, count: impl Fn(usize) -> usize) -> Result<()> {
        for g in &self.groups {
            let first = count(g[0]);
            if let Some(&other) = g.iter().find(|&&f| count(f) != first) {
                return Err(Error::invalid_input(format!(
                    "{} has {first} values but {} has {}, and they share a counter",
                    self.fields[g[0]],
                    self.fields[other],
                    count(other)
                )));
            }
        }
        Ok(())
    }

    /// Whether an entry's lists are to be checked before it is buffered.
    fn shares_counters(&self) -> bool {
        !self.groups.is_empty()
    }

    /// The number of entries written so far.
    pub(crate) fn entries(&self) -> u64 {
        self.entries
    }

    /// How many entries, of `n` buffered that take `bytes(k)` up to the
    /// `k`th, make a cluster; `None` while they do not.
    pub(crate) fn cluster(&self, n: usize, bytes: impl Fn(usize) -> usize) -> Option<usize> {
        if let Some(c) = self.cluster_entries {
            return usize::try_from(c).ok().filter(|&c| n >= c);
        }
        first_reaching(n, self.options.cluster_bytes, bytes)
    }

    /// Keeps a last cluster to write when the tree is finished: what its
    /// writer has buffered.
    pub(crate) fn keep(&mut self, columns: Vec<Column>) {
        // A column writer that was given nothing has no columns at all.
        self.kept = (!columns.is_empty()).then_some(columns);
    }

    /// Checks that lists of one counter have as many values in each entry,
    /// no more than it can say, and that a counter that is a column too says
    /// how many: `columns` has one for each field, whose first entry is the
    /// tree's `start`th.
    pub(crate) fn check_columns(&self, columns: &[&Column], start: u64) -> Result<()> {
        let lengths = |field: usize, inner: usize| -> Vec<Option<usize>> {
            let lists = columns.get(field).and_then(|c| jagged(c, inner));
            let lengths = |w: &[usize]| Some(w[1].saturating_sub(w[0]));
            lists.map_or_else(Vec::new, |(o, _)| o.windows(2).map(lengths).collect())
        };
        for b in &self.branches {
            let Layout::Jagged { inner, .. } = b.layout else {
                continue;
            };
            let Some((counter, Layout::Count(count))) =
                self.counter_of(b).map(|c| (&c.name, &c.layout))
            else {
                continue;
            };
            let own = lengths(b.field, inner);
            let given = match count.own.and_then(|i| columns.get(i)) {
                Some(Column::Values(values)) => Some(values),
                _ => None,
            };
            let wanted = match given {
                Some(values) => (0..values.len())
                    .map(|e| usize::try_from(values.get(e)?.as_i64()?).ok())
                    .collect(),
                None => lengths(count.first, count.inner),
            };
            let most = count.most();
            let over = |n: &Option<usize>| n.is_some_and(|n| n as u64 > most);
            if let Some((entry, n)) = own.iter().enumerate().find(|(_, n)| over(n)) {
                return Err(Error::limit_exceeded(format!(
                    "column `{}` has {} values in entry {}, but its counter `{counter}`, of {} \
                     bits, counts up to {most}: give it a larger integer type",
                    b.name,
                    n.unwrap_or(0),
                    start.saturating_add(entry as u64),
                    count.bits()
                )));
            }
            let Some(entry) = own.iter().zip(&wanted).position(|(a, b)| a != b) else {
                continue;
            };
            let of = |lengths: &[Option<usize>]| lengths.get(entry).copied().flatten().unwrap_or(0);
            let but = match given {
                Some(values) => format!(
                    "its counter `{counter}` is {}",
                    values.get_f64(entry).unwrap_or(0.0)
                ),
                None => format!(
                    "`{}` has {}, and `{counter}` counts both",
                    self.fields.get(count.first).map_or("", String::as_str),
                    of(&wanted)
                ),
            };
            return Err(Error::invalid_input(format!(
                "column `{}` has {} values in entry {}, but {but}",
                b.name,
                of(&own),
                start.saturating_add(entry as u64)
            )));
        }
        Ok(())
    }

    /// Writes one cluster, each branch in one basket or more: a column for
    /// each field, all of as many entries.
    pub(crate) fn write(&mut self, file: &mut WritableFile, columns: &[Column]) -> Result<()> {
        self.check_written()?;
        let written = self.write_cluster(file, columns, false);
        self.failed = written.is_err();
        file.of_key(self.dir, &self.name, written)
    }

    /// Its directory and its name.
    pub(crate) fn place(&self) -> (usize, &str) {
        (self.dir, &self.name)
    }

    /// Refuses to go on after a cluster that was not written.
    fn check_written(&self) -> Result<()> {
        if self.failed {
            return Err(crate::write::incomplete("tree", &self.name));
        }
        Ok(())
    }

    fn write_cluster(
        &mut self,
        file: &mut WritableFile,
        columns: &[Column],
        last: bool,
    ) -> Result<()> {
        let count = columns.first().map_or(0, Column::len);
        if count == 0 {
            return Ok(());
        }
        if columns.len() != self.fields.len() {
            return Err(Error::invalid_input(format!(
                "{} columns for a tree of {} fields",
                columns.len(),
                self.fields.len()
            )));
        }
        for (column, name) in columns.iter().zip(&self.fields) {
            if column.len() != count {
                return Err(Error::invalid_input(format!(
                    "field {name} has {} entries, the first has {count}",
                    column.len()
                )));
            }
        }
        let first =
            i64::try_from(self.entries).map_err(|_| Error::limit_exceeded("too many entries"))?;
        let limit = self.options.basket_bytes;
        for branch in &mut self.branches {
            let Some(column) = columns.get(branch.field) else {
                continue;
            };
            if let Layout::Split(node, set) = &mut branch.layout {
                node.fill(column, set, file.deep())
                    .map_err(|e| e.with_context(Context::Column(branch.name.clone())))?;
                let compression = branch.compression.or(self.options.compression);
                let how = (
                    limit,
                    compression.unwrap_or(file.compression_setting_value()),
                );
                self.cut |= node.flush(file, (self.dir, &self.name), first, count, how)?;
                continue;
            }
            let (data, starts, size) = branch
                .bytes(column)
                .map_err(|e| e.with_context(Context::Column(branch.name.clone())))?;
            let entries = Entries {
                data: &data,
                starts: starts.as_deref(),
                first,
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
            let compression = branch.compression.or(self.options.compression);
            let how = (
                limit,
                compression.unwrap_or(file.compression_setting_value()),
            );
            entries.write(file, place, how, |w, first| {
                *tot = tot.saturating_add(i64::from(w.key_len) + i64::from(w.obj_len));
                *zip = zip.saturating_add(i64::from(w.nbytes));
                baskets.push(StoredBasket::new(w, first)?);
                Ok(())
            })?;
            self.cut |= branch.baskets.len() > before + 1;
        }
        self.entries += count as u64;
        if !last {
            self.flushed = true;
            self.flushed_bytes = self.branches.iter().map(|b| b.zip_bytes).sum();
            if self.cluster_entries.is_none() {
                self.cluster_entries = Some(count as u64);
            }
        }
        Ok(())
    }

    /// Writes the last cluster and the tree object.
    pub(crate) fn finish(mut self, file: &mut WritableFile) -> Result<()> {
        file.close_name(self.dir, &self.name);
        self.check_written()?;
        let kept = self.kept.take().unwrap_or_default();
        let written = self.write_cluster(file, &kept, true);
        file.of_key(self.dir, &self.name, written)?;
        let adds = self.options.adds_branches();
        if self.extends.is_some() && self.entries == self.first_new && !adds {
            return Ok(()); // nothing added: the tree stays as it is
        }
        let mut tree = self.object(file.compression_setting_value())?;
        if let Some(mut old) = self.old.take() {
            tree = if adds {
                self.with_branches(*old, &tree)?
            } else {
                if let Some(table) = self.table.take() {
                    let own = self.options.compression;
                    let compression = own.unwrap_or(file.compression_setting_value());
                    let (at, end) = ((self.dir, &*self.name), int(&tree, "fEntries"));
                    let added = table.add(file, at, &mut old, end, compression);
                    file.of_key(self.dir, &self.name, added)?;
                }
                self.with_entries(*old, &tree)
            };
        }
        file.put_dyn(self.dir, &self.name, &tree)?;
        if let Some(old) = self.extends.take() {
            file.continue_key(self.dir, &old);
        }
        Ok(())
    }

    /// The name of the branch counting a jagged one.
    fn counter_of(&self, b: &BranchState) -> Option<&BranchState> {
        match b.layout {
            Layout::Jagged { counter, .. } => self.branches.get(counter),
            _ => None,
        }
    }

    fn branch_title(&self, b: &BranchState) -> String {
        let (_, letter, _, _) = b.leaf();
        match b.layout {
            Layout::Whole(..) | Layout::Split(..) => b.name.clone(),
            Layout::One(_) | Layout::Text | Layout::Count(..) => format!("{}/{letter}", b.name),
            Layout::Fixed(_, n) => format!("{}[{n}]/{letter}", b.name),
            Layout::Jagged { inner, .. } => {
                let count = self.counter_of(b).map_or("", |c| c.name.as_str());
                format!("{}[{count}]{}/{letter}", b.name, inner_title(inner))
            }
        }
    }

    fn leaf(&self, b: &BranchState) -> Result<DynObject> {
        if matches!(b.layout, Layout::Whole(..)) {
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
        let (class, _, unsigned, size) = b.leaf();
        let (title, len) = match b.layout {
            Layout::Fixed(_, n) => (format!("{}[{n}]", b.name), n),
            Layout::Jagged { inner, .. } => {
                let count = self.counter_of(b).map_or("", |c| c.name.as_str());
                (format!("{}[{count}]{}", b.name, inner_title(inner)), inner)
            }
            Layout::Text => (b.name.clone(), b.longest + 1),
            _ => (b.name.clone(), 1),
        };
        let is_range = matches!(b.layout, Layout::Count(..));
        let leaf_count = match self.counter_of(b) {
            Some(c) => Value::Object(Box::new(self.leaf(c)?)),
            None => Value::Null,
        };
        let int = |x: usize| i32::try_from(x).map_err(|_| Error::limit_exceeded("leaf too long"));
        let (min, max) = match class {
            "TLeafO" => (Value::Bool(false), Value::Bool(false)),
            "TLeafC" => (Value::I32(0), Value::I32(int(len)?)),
            _ if is_range => (Value::I32(0), Value::I32(int(b.longest)?)),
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

    fn branch(&self, b: &BranchState, compress: Compression) -> Result<DynObject> {
        let title = self.branch_title(b);
        let whole = match &b.layout {
            Layout::Whole(class, checksum) => Some((class.as_str(), *checksum)),
            _ => None,
        };
        let offsets = whole.is_some() || matches!(b.layout, Layout::Jagged { .. } | Layout::Text);
        let entries =
            i64::try_from(self.entries).map_err(|_| Error::limit_exceeded("too many entries"))?;
        let nbaskets = b.baskets.len();
        // fBasketEntry[fWriteBasket] holds the entry count.
        let (bytes, first, seeks) = basket_tables(&b.baskets, Some(entries));
        let max_baskets = bytes.len();
        let n = |x: usize| i32::try_from(x).map_err(|_| Error::limit_exceeded("too many baskets"));
        let object = DynObject::new(if whole.is_some() {
            "TBranchElement"
        } else {
            "TBranch"
        })
        .with("fUniqueID", 0u32)
        .with("fBits", BRANCH_BITS)
        .with("fName", b.name.as_str())
        .with("fTitle", title)
        .with("fFillColor", 0i16)
        .with("fFillStyle", 1001i16)
        .with("fCompress", self.setting(b, compress))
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
        .with("fBasketBytes", Scalars::I32(bytes))
        .with("fBasketEntry", Scalars::I64(first))
        .with("fBasketSeek", Scalars::I64(seeks))
        .with("fFileName", "");
        let Some((class, checksum)) = whole else {
            return Ok(object);
        };
        // A collection kept whole, as ROOT makes its branch: of the
        // collection's class, with no member of a class to point at.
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

    /// The compression setting of a branch, where the file's is `compress`.
    fn setting(&self, b: &BranchState, compress: Compression) -> i32 {
        let own = b.compression.or(self.options.compression);
        own.unwrap_or(compress).setting()
    }

    /// The `TTree` object, with ROOT 6.42's values for what we do not set.
    fn object(&self, compress: Compression) -> Result<DynObject> {
        let mut branches = Vec::with_capacity(self.branches.len());
        let mut leaves = Vec::with_capacity(self.branches.len());
        let entries =
            i64::try_from(self.entries).map_err(|_| Error::limit_exceeded("too many entries"))?;
        let (mut tot, mut zip) = (0i64, 0i64);
        for b in &self.branches {
            if let Layout::Split(node, _) = &b.layout {
                branches.push(Value::Object(Box::new(node.branch_object(
                    node,
                    entries,
                    self.setting(b, compress),
                ))));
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
        let n_ranges = i32::try_from(self.ranges.len())
            .map_err(|_| Error::limit_exceeded("too many ranges"))?;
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
            .with("fClusterRangeEnd", Scalars::I64(range_ends))
            .with("fClusterSize", Scalars::I64(range_sizes))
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

/// Gives a member that `old` has the value it has in `new`.
fn take(old: &mut DynObject, new: &DynObject, member: &str) {
    if let (Some(slot), Some(value)) = (old.get_mut(member), new.get(member)) {
        slot.clone_from(value);
    }
}

/// The same, if the value is a larger integer.
fn take_larger(old: &mut DynObject, new: &DynObject, member: &str) {
    if int(new, member) > int(old, member) {
        take(old, new, member);
    }
}

/// The objects a list of `o` holds, to change, where they are first (see
/// [`objects`]).
fn objects_mut<'o>(
    o: &'o mut DynObject,
    member: &str,
) -> impl Iterator<Item = &'o mut DynObject> + use<'o> {
    let list = match o.get_mut(member) {
        Some(Value::Object(list)) => list.get_mut("fObjects"),
        _ => None,
    };
    let items = match list {
        Some(Value::List(items)) => items.as_mut_slice(),
        _ => &mut [],
    };
    items.iter_mut().filter_map(|item| match item {
        Value::Object(o) => Some(&mut **o),
        _ => None,
    })
}

/// Gives the branches of `old` the baskets and the counts of those of `new`,
/// the same ones ([`TreeState::extend`] compared them).
fn continue_branches(old: &mut DynObject, new: &DynObject) {
    for (old, new) in objects_mut(old, "fBranches").zip(objects(new, "fBranches")) {
        for member in [
            "fCompress",
            "fWriteBasket",
            "fEntryNumber",
            "fMaxBaskets",
            "fEntries",
            "fTotBytes",
            "fZipBytes",
            "fBaskets",
            "fBasketBytes",
            "fBasketEntry",
            "fBasketSeek",
        ] {
            take(old, new, member);
        }
        // ROOT reads no entry offsets of a branch where this is zero.
        take_larger(old, new, "fEntryOffsetLen");
        // The longest collection, of a branch that counts one.
        take_larger(old, new, "fMaximum");
        for (old, new) in objects_mut(old, "fLeaves").zip(objects(new, "fLeaves")) {
            continue_leaf(old, new);
        }
        continue_branches(old, new);
    }
}

/// Gives a leaf, and the one that counts it if it is read first there, the
/// longest string or the largest count of `new`: ROOT reads no more.
fn continue_leaf(old: &mut DynObject, new: &DynObject) {
    if matches!(new.get("fIsRange"), Some(Value::Bool(true))) || new.class() == "TLeafC" {
        take_larger(old, new, "fMaximum");
        take(old, new, "fMinimum");
    }
    if new.class() == "TLeafC" {
        take_larger(old, new, "fLen");
    }
    let count = new.get("fLeafCount").and_then(Value::as_object);
    if let (Some(Value::Object(old)), Some(new)) = (old.get_mut("fLeafCount"), count) {
        continue_leaf(old, new);
    }
}

/// Refuses a name that no branch can have.
fn check_branch(name: &str) -> Result<()> {
    if name.is_empty() || name.contains(['/', '[', ']', ':', ';']) {
        return Err(Error::invalid_input(format!(
            "invalid branch name `{name}`"
        )));
    }
    Ok(())
}

/// Entries as a branch stores them: their bytes, where each starts if they
/// vary in size, and their size if not.
type Stored<'c> = (Cow<'c, [u8]>, Option<Vec<usize>>, i32);

impl BranchState {
    /// The entries of a column as the branch stores them.
    fn bytes<'c>(&mut self, column: &'c Column) -> Result<Stored<'c>> {
        let wrong = |expected: &str| {
            Error::invalid_input(format!(
                "a column of {} where {expected} are expected",
                column.kind_name()
            ))
        };
        let numbers = |values: &Scalars, scalar: Scalar| {
            if values.scalar() == decoded(scalar) {
                Ok(be_bytes(values))
            } else {
                Err(wrong(scalar_leaf(scalar).0))
            }
        };
        let size = |n: usize| i32::try_from(n).map_err(|_| Error::limit_exceeded("array too long"));
        match (&self.layout, column) {
            (Layout::One(scalar), Column::Values(values)) => {
                let data = numbers(values, *scalar)?;
                Ok((data.into(), None, size(scalar_leaf(*scalar).3)?))
            }
            (Layout::Fixed(scalar, n), Column::Fixed { len, values }) if n == len => {
                let data = numbers(values, *scalar)?;
                Ok((data.into(), None, size(scalar_leaf(*scalar).3 * n)?))
            }
            (Layout::Jagged { scalar, inner, .. }, column) => {
                let (offsets, values) = jagged(column, *inner).ok_or_else(|| wrong("lists"))?;
                let data = numbers(values, *scalar)?;
                let width = scalar_leaf(*scalar).3 * inner;
                let entries = offsets.len().saturating_sub(1);
                let starts = offsets.iter().take(entries).map(|o| o * width).collect();
                Ok((data.into(), Some(starts), OFFSETS_CAPACITY))
            }
            (Layout::Count(count), column) => {
                let (offsets, _) = jagged(column, count.inner).ok_or_else(|| wrong("lists"))?;
                let mut data = Vec::new();
                for w in offsets.windows(2) {
                    let n = w[1].saturating_sub(w[0]);
                    self.longest = self.longest.max(n);
                    count.push(n, &mut data)?;
                }
                Ok((data.into(), None, size(scalar_leaf(count.scalar).3)?))
            }
            (Layout::Text, Column::Strings(strings)) => {
                let mut data = Vec::with_capacity(strings.text().len() + strings.len());
                let mut starts = Vec::with_capacity(strings.len());
                for s in strings.iter() {
                    starts.push(data.len());
                    self.longest = self.longest.max(s.len());
                    string_bytes(s, &mut data)
                        .ok_or_else(|| Error::limit_exceeded("a string is too long"))?;
                }
                Ok((data.into(), Some(starts), OFFSETS_CAPACITY))
            }
            (Layout::Whole(..), column) => {
                let (data, starts) = whole_entries(column)?;
                Ok((data.into(), Some(starts), OFFSETS_CAPACITY))
            }
            (Layout::Text, _) => Err(wrong("strings")),
            (Layout::One(_), _) => Err(wrong("numbers")),
            (Layout::Fixed(..), _) => Err(wrong("arrays of a fixed length")),
            _ => Err(wrong("lists")),
        }
    }
}

/// The fewest entries, of `n`, that take `limit` bytes; `None` if all of
/// them do not. `bytes` grows with the entries it counts.
pub(crate) fn first_reaching(
    n: usize,
    limit: usize,
    bytes: impl Fn(usize) -> usize,
) -> Option<usize> {
    if n == 0 || bytes(n) < limit {
        return None;
    }
    let (mut short, mut enough) = (0, n);
    while enough - short > 1 {
        let middle = short + (enough - short) / 2;
        if bytes(middle) < limit {
            short = middle;
        } else {
            enough = middle;
        }
    }
    Some(enough)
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
                .ok_or_else(|| Error::invalid_input("the file is closed"))?),
        }
    }
}

/// In update mode, the tree under `key`, if the file had it: its key and
/// object.
fn existing_tree(
    file: &WritableFile,
    dir: usize,
    key: &KeyHeader,
) -> Result<Option<(KeyHeader, DynObject)>> {
    let Some(reader) = file.reader() else {
        return Ok(None);
    };
    if key.class_name != "TTree" || !file.is_old(key.seek_key) {
        return Ok(None);
    }
    let path = file.path(dir, &format!("{};{}", key.name, key.cycle));
    let tree = reader.get_dyn_undecoded(&path)?;
    // ROOT 3's layout (and g4tools'): counts in doubles, and branches of
    // another version. As `merge` does, it is read, not continued.
    if tree.get("fEntries").and_then(Value::as_i64).is_none() {
        return Err(Error::unsupported(format!(
            "tree `{path}` is of an old version of ROOT (its counts are doubles): \
             it can be read, not extended or added to"
        )));
    }
    Ok(Some((key.clone(), tree)))
}

/// Writes rows of `R` to a `TTree`, from
/// [`FileWriter::tree`](crate::FileWriter::tree) or
/// [`DirWriter::tree`](crate::DirWriter::tree).
///
/// Rows are buffered and written a cluster at a time. The tree is complete
/// once [`finish`](Self::finish) returns. A writer dropped before `finish`
/// writes nothing more: the tree is not in the file, its name stays taken,
/// and finishing the file fails with an error naming it.
///
/// A `String` field is written whole, as a `TLeafC`. ROOT reads a `TLeafC`
/// as a C string, so it stops at a string's first NUL byte; rhizoid and
/// uproot read all of it. (An `RNTuple`'s `std::string` has no such limit.)
///
/// ```
/// use rhizoid_io::{File, FileWriter, ReadOptions, TreeOptions, WriteOptions};
///
/// #[derive(rhizoid_io::Root)]
/// struct Hit {
///     run: i32,      // run/I
///     xyz: [f32; 3], // xyz[3]/F
///     e: Vec<f64>,   // n_e/I, e[n_e]/D
///     label: String, // label/C
/// }
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # let path = dir.join("hits.root");
/// let f = FileWriter::create(&path, WriteOptions::new())?;
/// let mut t = f.tree::<Hit>("hits", TreeOptions::new())?;
/// for run in 0..3 {
///     t.fill(&Hit { run, xyz: [1.0, 2.0, 3.0], e: vec![0.5; run as usize], label: "hit".into() })?;
/// }
/// t.finish()?;
/// f.finish()?;
/// let tree = File::open(&path, ReadOptions::new())?.tree("hits")?;
/// assert_eq!(tree.len(), 3);
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[must_use = "a writer writes nothing unless `finish()` is called, and the file's `finish` then fails"]
pub struct TreeWriter<'a, R: Row> {
    state: Option<TreeState>,
    target: Target<'a>,
    /// The rows of the cluster being filled.
    rows: R::Builder,
    counts: Vec<usize>,
}

impl<R: Row> fmt::Debug for TreeWriter<'_, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("TreeWriter");
        if let Some(s) = &self.state {
            d.field("name", &s.name).field("entries", &self.len());
        }
        d.finish_non_exhaustive()
    }
}

impl TreeState {
    /// The state of a tree of these fields: a new one or, in update mode,
    /// one the file has, to be continued.
    pub(crate) fn start(
        target: &mut Target<'_>,
        name: &str,
        fields: &[RowField],
        options: TreeOptions,
    ) -> Result<Self> {
        let dir = target.dir;
        // The descriptions of the classes split go into the StreamerInfo.
        let types: Vec<&FieldType> = fields.iter().map(|f| &f.ty).collect();
        let infos = class::known_infos(&types, class::Holder::Streamer);
        target.with(|f| {
            let state = Self::new(name, options, fields, dir)
                .and_then(|state| state.placed(f, name, &infos));
            let state = f.of_key(dir, name, state)?;
            f.open_name(dir, name);
            f.register_infos(&infos);
            Ok(state)
        })
    }

    /// The same, if the file can have it: what it continues, if it does.
    fn placed(
        self,
        f: &WritableFile,
        name: &str,
        infos: &[Arc<crate::streamer::StreamerInfo>],
    ) -> Result<Self> {
        let (dir, how) = (self.dir, self.options.if_exists);
        f.check_dir(dir)?;
        f.check_open(dir, name)?;
        let state = match (how, f.find_key(dir, name)) {
            (IfExists::AddBranches, None) => {
                let trees = f.keys(dir).filter(|k| k.class_name == "TTree");
                Err(Error::not_found(format!(
                    "no tree `{}` to add branches to{}",
                    f.path(dir, name),
                    names::instead(name, trees.map(|k| k.name.as_str()))
                ))
                .naming(Context::Key(f.path(dir, name))))
            }
            (_, None) => Ok(self),
            (IfExists::Refuse, Some(key)) => Err(f.taken(dir, key, "TTree", how)),
            (_, Some(key)) => match existing_tree(f, dir, key)? {
                Some((key, old)) => {
                    let mut state = if how == IfExists::Extend {
                        self.extend(old, key)?
                    } else {
                        one_version_each(infos, Some(&old))?;
                        self.add_to(old, key)?
                    };
                    state.check_old(f, name)?;
                    Ok(state)
                }
                None => Err(f.taken(dir, key, "TTree", how)),
            },
        }?;
        one_version_each(infos, None)?;
        f.check_infos(infos, true, None)?;
        Ok(state)
    }
}

/// Refuses two versions of a class in one tree: its branches are read by
/// one description of it.
fn one_version_each(
    infos: &[Arc<crate::streamer::StreamerInfo>],
    existing: Option<&DynObject>,
) -> Result<()> {
    fn version_in(branches: &DynObject, class: &str) -> Option<i64> {
        objects(branches, "fBranches").find_map(|b| {
            let here = || (text(b, "fClassName") == class).then(|| int(b, "fClassVersion"));
            here().or_else(|| version_in(b, class))
        })
    }
    let two = |class: &str, first: i64, other: i32| {
        Error::unsupported(format!(
            "class {class} is in versions {first} and {other} in one tree, which has branches \
             for one: write two trees, or an RNTuple"
        ))
    };
    class::check_layouts(infos)?;
    for (n, info) in infos.iter().enumerate() {
        let mut others = infos.iter().take(n);
        if let Some(other) = others.find(|i| i.class_name() == info.class_name()) {
            let first = i64::from(other.class_version());
            return Err(two(info.class_name(), first, info.class_version()));
        }
        let there = existing.and_then(|tree| version_in(tree, info.class_name()));
        if let Some(there) = there.filter(|v| *v != i64::from(info.class_version())) {
            return Err(two(info.class_name(), there, info.class_version()));
        }
    }
    Ok(())
}

impl<'a, R: Row> TreeWriter<'a, R> {
    pub(crate) fn new(
        mut target: Target<'a>,
        name: &str,
        mut options: TreeOptions,
    ) -> Result<Self> {
        if !options.counters.is_empty() {
            return Err(Error::invalid_input(
                "`TreeOptions::counters` is for a tree written from columns: a struct says \
                 what counts its lists, `#[root(count = \"…\")]`; for a tuple, write one, or columns",
            ));
        }
        let fields = named_fields::<R>(options.take_names())?;
        let state = TreeState::start(&mut target, name, &fields, options)?;
        Ok(Self {
            state: Some(state),
            target,
            rows: R::Builder::default(),
            counts: Vec::new(),
        })
    }

    /// Appends a row: `&row`, or `row` itself.
    ///
    /// # Errors
    ///
    /// `InvalidInput` if fields sharing a counter have different lengths
    /// (the row is not written); I/O errors writing a cluster.
    pub fn fill(&mut self, row: impl Borrow<R>) -> Result<()> {
        let row = row.borrow();
        let Some(state) = self.state.as_mut() else {
            return Err(Error::invalid_input("the writer is finished"));
        };
        if state.shares_counters() {
            self.counts.clear();
            row.counts(&mut self.counts);
            state.check_counts(|f| self.counts.get(f).copied().unwrap_or(0))?;
        }
        self.rows.push(row);
        let (n, bytes) = (self.rows.len(), self.rows.bytes());
        if state.cluster(n, |_| bytes).is_some() {
            let columns = field_columns(self.rows.take());
            self.target.with(|f| state.write(f, &columns))?;
        }
        Ok(())
    }

    /// Appends rows.
    ///
    /// # Errors
    ///
    /// As [`fill`](Self::fill); the rows before the failing one are written.
    pub fn extend<B: Borrow<R>>(&mut self, rows: impl IntoIterator<Item = B>) -> Result<()> {
        rows.into_iter().try_for_each(|r| self.fill(r))
    }

    /// The number of rows appended.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.state.as_ref().map_or(0, TreeState::entries) + self.rows.len() as u64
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
    /// I/O errors; `LimitExceeded` if a count or size exceeds ROOT's limits.
    pub fn finish(mut self) -> Result<()> {
        match self.state.take() {
            Some(mut state) => {
                state.keep(field_columns(self.rows.take()));
                self.target.with(|f| state.finish(f))
            }
            None => Ok(()),
        }
    }
}

impl<R: Row> Drop for TreeWriter<'_, R> {
    fn drop(&mut self) {
        // No I/O, and nothing it buffered is written: the file only notes
        // the name, so that it refuses to close. A writer cannot outlive
        // its file, so `with` finds it open.
        if let Some(state) = self.state.take() {
            let (dir, name) = state.place();
            let _ = self.target.with(|f| {
                f.writer_dropped(dir, name);
                Ok(())
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A basket of entries of many sizes stores, as `fNevBufSize`, how many
    /// offsets ROOT is to make room for: one past the entries, past the
    /// 1000 it starts with.
    #[test]
    fn baskets_of_many_strings_make_room_for_their_offsets() {
        let dir = std::env::temp_dir().join(format!("rhizoid-nevbufsize-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("strings.root");
        let n = 1500;
        let strings: Vec<String> = (0..n).map(|i| "s".repeat(i % 7)).collect();
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("write");
        f.put_tree("t", [("s", Column::from(strings))], TreeOptions::new())
            .expect("write");
        f.finish().expect("write");
        let tree = crate::File::open(&path, crate::ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("tree");
        let bytes = std::fs::read(&path).expect("read");
        let records = tree.basket_records();
        assert_eq!(records.len(), 1, "one basket");
        let (seek, len) = records[0];
        let at = usize::try_from(seek.get()).expect("small");
        let end = at + usize::try_from(len).expect("small");
        let record = bytes::Bytes::copy_from_slice(&bytes[at..end]);
        let basket = super::super::basket::decode(&record, 1 << 20).expect("basket");
        assert_eq!((basket.entries, basket.entry_size), (n, n + 1));
        std::fs::remove_dir_all(&dir).expect("clean");
    }

    /// A tree of an early ROOT 5, without ranges of clusters, says after it is
    /// extended that its clusters are to be found from its baskets, and
    /// what later versions added is not added to it.
    #[test]
    fn extended_trees_without_ranges_claim_no_cluster_size() {
        let state = TreeState::new("t", TreeOptions::new(), &[], 0).expect("state");
        let new = state.object(Compression::default()).expect("object");
        let old = DynObject::new("TTree")
            .with("fTitle", "theirs")
            .with("fEntries", 0i64)
            .with("fAutoFlush", 10i64);
        let tree = state.with_entries(old, &new);
        assert_eq!(int(&tree, "fAutoFlush"), DEFAULT_AUTO_FLUSH);
        assert_eq!(text(&tree, "fTitle"), "theirs");
        let has = |member: &str| tree.get(member).is_some();
        assert!(!has("fClusterRangeEnd") && !has("fNClusterRange") && !has("fTreeIndex"));
        // One without `fAutoFlush` either is given none.
        let tree = state.with_entries(DynObject::new("TTree"), &new);
        assert!(tree.get("fAutoFlush").is_none());
    }

    /// The largest count reaches a leaf read first in the leaf it counts,
    /// and the longest string its leaf; neither gets smaller, and the range
    /// of another leaf is its user's.
    #[test]
    fn leaves_keep_the_largest_of_old_and_new() {
        let leaf = |class: &str, range: bool, max: i32, count: Value| {
            DynObject::new(class)
                .with("fIsRange", range)
                .with("fLen", max)
                .with("fMinimum", 0i32)
                .with("fMaximum", max)
                .with("fLeafCount", count)
        };
        let counted = |max: i32| {
            let count = leaf("TLeafI", true, max, Value::Null);
            leaf("TLeafF", false, max, Value::Object(Box::new(count)))
        };
        for (old, new, most) in [(2, 5, 5), (5, 2, 5)] {
            let mut x = counted(old);
            continue_leaf(&mut x, &counted(new));
            let count = x.get("fLeafCount").and_then(Value::as_object);
            let count = count.expect("a leaf");
            assert_eq!(int(count, "fMaximum"), most);
            assert_eq!([int(&x, "fMaximum"), int(&x, "fLen")], [i64::from(old); 2]);
            let mut s = leaf("TLeafC", false, old, Value::Null);
            continue_leaf(&mut s, &leaf("TLeafC", false, new, Value::Null));
            assert_eq!([int(&s, "fMaximum"), int(&s, "fLen")], [most; 2]);
        }
    }

    /// Types a tree has no branch for say which they are.
    #[test]
    fn trees_say_what_they_do_not_hold() {
        let why = |ty: &FieldType| {
            layout("x", ty)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        };
        let variant = FieldType::Variant(vec![FieldType::Scalar(Scalar::I32)]);
        assert!(why(&variant).contains("std::variant"), "{}", why(&variant));
        assert_eq!(
            why(&FieldType::Bitset(3)),
            "a tree has no branch for a std::bitset; write it to an RNTuple"
        );
        assert_eq!(
            why(&FieldType::Atomic(Scalar::I32)),
            "a tree has no branch for a std::atomic; write it to an RNTuple"
        );
        let pointer = FieldType::Owned(Box::new(FieldType::Scalar(Scalar::I32)));
        assert_eq!(
            why(&pointer),
            "a tree has no branch for a std::unique_ptr; write it to an RNTuple"
        );
        assert!(
            why(&FieldType::Any).contains("is read, and not written"),
            "{}",
            why(&FieldType::Any)
        );
    }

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
            assert_eq!(
                scalar_leaf(scalar),
                (class, letter, unsigned, size),
                "{scalar:?}"
            );
        }
    }

    #[test]
    fn clusters_end_with_the_first_entry_that_fills_them() {
        let bytes = |n: usize| 10 * n;
        assert_eq!(first_reaching(0, 10, bytes), None);
        assert_eq!(first_reaching(5, 51, bytes), None);
        assert_eq!(first_reaching(5, 50, bytes), Some(5));
        assert_eq!(first_reaching(9, 41, bytes), Some(5));
        assert_eq!(first_reaching(9, 40, bytes), Some(4));
        assert_eq!(first_reaching(9, 1, bytes), Some(1));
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

    /// A jagged column of numbers counts its values; a branch of arrays of
    /// 3 counts the arrays, a third as many.
    #[test]
    fn jagged_offsets_count_groups_of_the_inner_length() {
        let column = Column::Jagged {
            offsets: vec![0, 3, 9, 9],
            values: Scalars::F32(vec![0.5; 9]),
        };
        let (offsets, values) = jagged(&column, 3).expect("groups of 3");
        assert_eq!(offsets.to_vec(), vec![0, 1, 3, 3]);
        assert_eq!(values.len(), 9);
        let (offsets, _) = jagged(&column, 1).expect("single values");
        assert_eq!(offsets.to_vec(), vec![0, 3, 9, 9]);
    }

    /// A map whose value holds a tuple not split is refused for that, though
    /// its key is split.
    #[test]
    fn maps_of_tuples_not_split_are_refused() {
        let ty = FieldType::of::<std::collections::BTreeMap<i32, Vec<(i32, f32, i32)>>>();
        let e = layout("x", &ty)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            e.contains("a std::tuple in a collection or an object that is not split"),
            "{e}"
        );
    }

    /// A vector of arrays of no values has no jagged branch, and no other.
    #[test]
    fn vectors_of_empty_arrays_are_refused() {
        let ty = FieldType::Vec(Box::new(FieldType::Array {
            len: 0,
            item: Box::new(FieldType::Scalar(Scalar::F32)),
        }));
        assert!(layout("x", &ty).is_err());
    }

    /// A pair that holds what no object streams is not an object: it has no
    /// branch.
    #[test]
    fn pairs_of_atomics_have_no_branch() {
        let ty = FieldType::Tuple(vec![
            FieldType::Scalar(Scalar::I32),
            FieldType::Atomic(Scalar::I32),
        ]);
        let e = layout("x", &ty)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert_eq!(
            e,
            "a tree has no branch written for this type; write it to an RNTuple"
        );
    }
}
