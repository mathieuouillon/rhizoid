//! `RNTuple`s: [`RNTuple`], [`Field`], and what writing one takes
//! ([`RNTupleOptions`], [`RNTupleWriter`]). What reads them is in
//! [`read`](crate::read).
//!
//! An `RNTuple` stored in a ROOT file is found by its anchor key
//! (`ROOT::RNTuple`); the anchor points at the header and footer
//! envelopes, and the footer at the page lists of its clusters.
//!
//! Fields of simple types read into the same [`Column`]s as `TTree`
//! branches (scalars, fixed arrays, `std::vector`/`RVec` of scalars,
//! strings), typed with the same [`ColumnType`](crate::columnar::ColumnType)s; every other field
//! (records, nested collections, variants, tuples, …) reads as one
//! [`Value`] per entry.
//!
//! ```
//! use rhizoid_io::columnar::Jagged;
//! use rhizoid_io::{File, ReadOptions};
//! # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_rntuple.root");
//! let file = File::open(path, ReadOptions::new())?;
//! let ntuple = file.rntuple("events")?;
//! let x: Vec<f64> = ntuple.column::<f64>("x")?.read(..)?;
//! let jets = ntuple.column::<Jagged<f32>>("jet_pt")?.read(0..10)?;
//! assert_eq!(x.len(), usize::try_from(ntuple.len()).unwrap_or_default());
//! # Ok::<(), rhizoid_io::Error>(())
//! ```

pub(crate) mod format;
pub(crate) mod pages;
pub(crate) mod write;

pub use write::{FloatPrecision, RNTupleOptions, RNTupleWriter};

use core::cell::{Cell, RefCell};
use core::fmt;
use core::ops::Range;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rhizoid_source::FileOffset;

use crate::columnar::{Column, FieldType, Interpretation, Record, Strings, extend_array};
use crate::compress;
use crate::core::error::{Context, Error, Result};
use crate::core::names::instead;
use crate::file::{Allowance, File};
use crate::read::{
    EntrySelection, Readable, ReaderBuilder, SyncReadable, Wanted, inside, sealed, touching,
};
use crate::streamer::{self, Scalar, Scalars, Value};
use crate::tree::{PRINTED_DEPTH, union, write_table};
use rhizoid_source::ReadAt;

use format::{COLLECTION, Cluster, ColumnRecord, FieldRecord, LEAF, RECORD, STREAMER, VARIANT};
use pages::Decoded;

/// The columns of one position of a field, one per representation.
type Alternatives = Vec<u32>;

/// How a field is stored, and so read.
#[derive(Clone, Debug)]
enum Kind {
    /// One value per element.
    Scalar {
        column: Alternatives,
        scalar: Scalar,
    },
    /// `n` values per element in the field's own column (`std::bitset<N>`).
    Fixed {
        column: Alternatives,
        scalar: Scalar,
        n: u64,
    },
    /// `n` elements of the child per element (`std::array<T, N>`).
    Repeated {
        child: u32,
        n: u64,
    },
    /// `std::string`: offsets and characters.
    Text {
        index: Alternatives,
        chars: Alternatives,
    },
    /// An object as ROOT's streamer writes it: offsets and bytes.
    Streamed {
        index: Alternatives,
        bytes: Alternatives,
    },
    /// A collection: offsets into its children's elements.
    Collection {
        index: Alternatives,
        children: Vec<u32>,
    },
    /// Sub-fields sharing the element.
    Record {
        children: Vec<u32>,
    },
    /// One alternative per element (`std::variant`).
    Variant {
        switch: Alternatives,
        alternatives: Vec<u32>,
    },
    /// The size of a collection (`RNTupleCardinality<T>`).
    Cardinality {
        index: Alternatives,
        wide: bool,
    },
    /// A wrapper read as its only child (`std::atomic<T>`).
    Transparent {
        child: u32,
    },
    Unsupported(String),
}

/// How deep fields nest at most: no more than recursion can follow.
const MAX_DEPTH: usize = 256;

#[derive(Debug)]
struct Model {
    fields: Vec<FieldRecord>,
    children: Vec<Vec<u32>>,
    top: Vec<u32>,
    columns: Vec<ColumnRecord>,
    field_columns: Vec<Vec<Alternatives>>,
    kinds: Vec<Kind>,
    clusters: Vec<Cluster>,
}

impl Model {
    fn new(schema: format::Schema, clusters: Vec<Cluster>) -> Self {
        let n = schema.fields.len();
        let mut children = vec![Vec::new(); n];
        let mut top = Vec::new();
        for (i, f) in schema.fields.iter().enumerate() {
            let id = u32::try_from(i).unwrap_or(u32::MAX);
            if f.parent == id {
                top.push(id);
            } else if let Some(c) =
                children.get_mut(usize::try_from(f.parent).unwrap_or(usize::MAX))
            {
                c.push(id);
            }
        }
        // Columns per field, by representation, then by position.
        let mut by_repr: Vec<Vec<Vec<u32>>> = vec![Vec::new(); n];
        for (i, c) in schema.columns.iter().enumerate() {
            let Some(groups) = by_repr.get_mut(usize::try_from(c.field).unwrap_or(usize::MAX))
            else {
                continue;
            };
            let r = usize::from(c.representation);
            if groups.len() <= r {
                groups.resize(r + 1, Vec::new());
            }
            groups[r].push(u32::try_from(i).unwrap_or(u32::MAX));
        }
        let mut field_columns: Vec<Vec<Alternatives>> = by_repr
            .iter()
            .map(|groups| {
                let positions = groups.first().map_or(0, Vec::len);
                (0..positions)
                    .map(|p| groups.iter().filter_map(|g| g.get(p).copied()).collect())
                    .collect()
            })
            .collect();
        for a in &schema.aliases {
            if let Some(cols) =
                field_columns.get_mut(usize::try_from(a.field).unwrap_or(usize::MAX))
            {
                cols.push(vec![a.physical]);
            }
        }
        let mut model = Self {
            fields: schema.fields,
            children,
            top,
            columns: schema.columns,
            field_columns,
            kinds: Vec::new(),
            clusters,
        };
        model.kinds = (0..n).map(|f| model.kind(f)).collect();
        model
    }

    fn kind(&self, f: usize) -> Kind {
        let (Some(rec), Some(cols), Some(kids)) = (
            self.fields.get(f),
            self.field_columns.get(f),
            self.children.get(f),
        ) else {
            return Kind::Unsupported("no such field".to_owned());
        };
        // Reading recurses into sub-fields.
        if self.too_deep(f) {
            return Kind::Unsupported(format!("fields more than {MAX_DEPTH} deep"));
        }
        let scalar_of = |alts: &Alternatives| alts.first().and_then(|&c| self.scalar_of(c));
        if rec.type_name.starts_with("ROOT::RNTupleCardinality")
            && let Some(index) = cols.first()
        {
            return Kind::Cardinality {
                index: index.clone(),
                wide: rec.type_name.contains("64"),
            };
        }
        // Read as no array, it would be its item, or a wrapper of it.
        if rec.has_no_item() {
            return Kind::Unsupported(format!(
                "field `{}` of type `{}` has no items, so there is nothing to read: ROOT before \
                 6.42 wrote such fields, and RNTuple format 1.1.0.2 forbids them; read the \
                 other fields",
                rec.name, rec.type_name
            ));
        }
        match rec.role {
            LEAF => match (cols.as_slice(), rec.repetition, kids.as_slice()) {
                ([c], 0, []) => scalar_of(c).map_or_else(
                    || Kind::Unsupported(format!("column type of `{}`", rec.type_name)),
                    |scalar| Kind::Scalar {
                        column: c.clone(),
                        scalar,
                    },
                ),
                ([c], n, []) => scalar_of(c).map_or_else(
                    || Kind::Unsupported(format!("column type of `{}`", rec.type_name)),
                    |scalar| Kind::Fixed {
                        column: c.clone(),
                        scalar,
                        n,
                    },
                ),
                ([index, chars], 0, []) => Kind::Text {
                    index: index.clone(),
                    chars: chars.clone(),
                },
                ([], n, [child]) if n > 0 => Kind::Repeated { child: *child, n },
                ([], 0, [child]) => Kind::Transparent { child: *child },
                _ => Kind::Unsupported(format!(
                    "leaf field `{}` of type `{}`",
                    rec.name, rec.type_name
                )),
            },
            COLLECTION => match cols.as_slice() {
                [index] => Kind::Collection {
                    index: index.clone(),
                    children: kids.clone(),
                },
                _ => Kind::Unsupported(format!(
                    "collection `{}` without one offset column",
                    rec.name
                )),
            },
            RECORD => Kind::Record {
                children: kids.clone(),
            },
            VARIANT => match cols.as_slice() {
                [switch] => Kind::Variant {
                    switch: switch.clone(),
                    alternatives: kids.clone(),
                },
                _ => Kind::Unsupported(format!("variant `{}` without a switch column", rec.name)),
            },
            STREAMER => match cols.as_slice() {
                [index, bytes] => Kind::Streamed {
                    index: index.clone(),
                    bytes: bytes.clone(),
                },
                _ => Kind::Unsupported(format!(
                    "`{}`, stored by a ROOT streamer, without its two columns",
                    rec.type_name
                )),
            },
            r => Kind::Unsupported(format!("field role {r}")),
        }
    }

    fn kind_of(&self, f: u32) -> &Kind {
        static MISSING: Kind = Kind::Transparent { child: u32::MAX };
        self.kinds
            .get(usize::try_from(f).unwrap_or(usize::MAX))
            .unwrap_or(&MISSING)
    }

    /// The first column of a field, or of the first field under it that has
    /// one, with how many elements that column has for one element of the
    /// field: a `std::array<T, N>` has no column of its own, and its items'
    /// column has `N` for each. An array of no item has no element in any
    /// column, its own or its items', which says nothing: another is taken.
    fn principal_per_element(&self, f: u32, depth: usize) -> Option<(&Alternatives, u64)> {
        let i = usize::try_from(f).ok()?;
        if self.fields.get(i)?.has_no_item() {
            return None;
        }
        if let Some(c) = self.field_columns.get(i)?.first() {
            let per = match self.kind_of(f) {
                Kind::Fixed { n, .. } => (*n).max(1),
                _ => 1,
            };
            return Some((c, per));
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let times = match self.kind_of(f) {
            Kind::Repeated { n, .. } => (*n).max(1),
            _ => 1,
        };
        self.children.get(i)?.iter().find_map(|&c| {
            let (column, per) = self.principal_per_element(c, depth + 1)?;
            Some((column, per.checked_mul(times)?))
        })
    }

    /// The index, among all the elements of field `f`, of its first in
    /// `cluster`: what a collection's offsets and a variant's indices are
    /// counted from.
    fn first_in_cluster(&self, f: u32, cluster: usize) -> Option<u64> {
        let (column, per) = self.principal_per_element(f, 0)?;
        Some(self.first_element(column, cluster)? / per)
    }

    /// The first item in a cluster of a collection whose items are
    /// `children`: that of the first of them that has columns.
    fn first_of(&self, children: &[u32], cluster: usize) -> Option<u64> {
        let mut with_columns = children
            .iter()
            .filter(|&&c| self.principal_per_element(c, 0).is_some());
        self.first_in_cluster(*with_columns.next()?, cluster)
    }

    /// Whether a field lies more than [`MAX_DEPTH`] fields deep.
    fn too_deep(&self, f: usize) -> bool {
        let mut at = f;
        for _ in 0..=MAX_DEPTH {
            let parent = self
                .fields
                .get(at)
                .and_then(|r| usize::try_from(r.parent).ok())
                .unwrap_or(at);
            if parent == at {
                return false;
            }
            at = parent;
        }
        true
    }

    fn column(&self, c: u32) -> Option<&ColumnRecord> {
        self.columns.get(usize::try_from(c).ok()?)
    }

    /// The values of column `c`: of its own type, but doubles for a
    /// `double` field stored in fewer bits (as `Real32`, truncated,
    /// quantized or in half precision), as ROOT reads them.
    fn scalar_of(&self, c: u32) -> Option<Scalar> {
        let column = self.column(c)?;
        let scalar = pages::scalar_of(column.kind)?;
        let field = self.fields.get(usize::try_from(column.field).ok()?)?;
        Some(if scalar == Scalar::F32 && field.type_name == "double" {
            Scalar::F64
        } else {
            scalar
        })
    }

    /// The first element of the first present alternative in a cluster.
    fn first_element(&self, alts: &[u32], cluster: usize) -> Option<u64> {
        let cl = self.clusters.get(cluster)?;
        alts.iter()
            .find_map(|&c| cl.columns.get(usize::try_from(c).ok()?)?.first_element)
    }

    /// The type of a field; `Any` for what cannot be read.
    fn field_type(&self, f: u32) -> FieldType {
        let rec = self.fields.get(usize::try_from(f).unwrap_or(usize::MAX));
        let class = rec.map_or("", |r| r.type_name.as_str());
        let of = |child: u32| Box::new(self.field_type(child));
        let array = |n: u64, item| FieldType::Array {
            len: usize::try_from(n).unwrap_or(usize::MAX),
            item,
        };
        match self.kind_of(f) {
            Kind::Scalar { scalar, .. } => FieldType::Scalar(*scalar),
            Kind::Fixed {
                scalar: Scalar::Bool,
                n,
                ..
            } if class.starts_with("std::bitset<") => {
                FieldType::Bitset(usize::try_from(*n).unwrap_or(usize::MAX))
            }
            Kind::Fixed { scalar, n, .. } => array(*n, Box::new(FieldType::Scalar(*scalar))),
            Kind::Repeated { child, n } => array(*n, of(*child)),
            Kind::Text { .. } => FieldType::String,
            Kind::Collection { children, .. } => {
                let item = match children.as_slice() {
                    [child] => of(*child),
                    children => Box::new(self.record_type("", children)),
                };
                let template = class.split('<').next().unwrap_or_default();
                match (template.trim_start_matches("std::"), *item) {
                    ("optional", item) => FieldType::Optional(Box::new(item)),
                    ("unique_ptr", item) => FieldType::Owned(Box::new(item)),
                    (set @ ("set" | "unordered_set"), item) => FieldType::Set {
                        item: Box::new(item),
                        ordered: set == "set",
                    },
                    (map @ ("map" | "unordered_map"), FieldType::Tuple(pair)) => {
                        match <[FieldType; 2]>::try_from(pair) {
                            Ok([key, value]) => FieldType::Map {
                                key: Box::new(key),
                                value: Box::new(value),
                                ordered: map == "map",
                            },
                            Err(items) => FieldType::Vec(Box::new(FieldType::Tuple(items))),
                        }
                    }
                    (_, item) => FieldType::Vec(Box::new(item)),
                }
            }
            Kind::Record { children } => self.record_type(class, children),
            Kind::Variant { alternatives, .. } => {
                FieldType::Variant(alternatives.iter().map(|&c| self.field_type(c)).collect())
            }
            Kind::Cardinality { wide, .. } => {
                FieldType::Scalar(if *wide { Scalar::U64 } else { Scalar::U32 })
            }
            Kind::Transparent { child } => match self.field_type(*child) {
                FieldType::Scalar(scalar) if class.starts_with("std::atomic<") => {
                    FieldType::Atomic(scalar)
                }
                item => item,
            },
            Kind::Streamed { .. } | Kind::Unsupported(_) => FieldType::Any,
        }
    }

    /// The type of a record of a class: of a pair or a tuple, a tuple.
    fn record_type(&self, class: &str, children: &[u32]) -> FieldType {
        if class.starts_with("std::pair<") || class.starts_with("std::tuple<") {
            return FieldType::Tuple(children.iter().map(|&c| self.field_type(c)).collect());
        }
        let mut record = Record::new(class);
        for &child in children {
            let ty = self.field_type(child);
            let at = usize::try_from(child).unwrap_or(usize::MAX);
            let name = self.fields.get(at).map_or("", |r| r.name.as_str());
            record = match ty {
                ty if name.starts_with(":_") => record.base(ty),
                FieldType::String => record.std_string(name),
                ty => record.member(name, ty),
            };
        }
        FieldType::Record(record)
    }

    fn interpretation(&self, f: u32) -> Result<Interpretation> {
        let rec = self.fields.get(usize::try_from(f).unwrap_or(usize::MAX));
        let class = || rec.map_or_else(String::new, |r| r.type_name.clone());
        Ok(match self.kind_of(f) {
            Kind::Scalar { scalar, .. } => Interpretation::Primitive(*scalar),
            Kind::Fixed { scalar, n, .. } => Interpretation::FixedArray {
                scalar: *scalar,
                len: usize::try_from(*n).unwrap_or(usize::MAX),
            },
            Kind::Repeated { child, n } => match self.kind_of(*child) {
                Kind::Scalar { scalar, .. } => Interpretation::FixedArray {
                    scalar: *scalar,
                    len: usize::try_from(*n).unwrap_or(usize::MAX),
                },
                _ => Interpretation::Objects { class: class() },
            },
            Kind::Text { .. } => Interpretation::Strings,
            Kind::Streamed { .. } => Interpretation::Objects { class: class() },
            Kind::Collection { children, .. } => match children.as_slice() {
                [c] => match self.kind_of(*c) {
                    Kind::Scalar { scalar, .. } => Interpretation::Jagged {
                        scalar: *scalar,
                        inner: 1,
                    },
                    _ => Interpretation::Objects { class: class() },
                },
                _ => Interpretation::Objects { class: class() },
            },
            Kind::Cardinality { wide, .. } => {
                Interpretation::Primitive(if *wide { Scalar::U64 } else { Scalar::U32 })
            }
            Kind::Transparent { child } => return self.interpretation(*child),
            Kind::Record { .. } | Kind::Variant { .. } => {
                Interpretation::Objects { class: class() }
            }
            Kind::Unsupported(why) => return Err(Error::unsupported(why.clone())),
        })
    }
}

/// What a path of an `RNTuple` reads: field `id`, as an entry's own value
/// or, inside the collections `via`, outermost first, as the values of the
/// entry's items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    id: u32,
    via: Vec<Via>,
}

/// What a field is inside.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Via {
    /// A collection: the field has a value for each of its items.
    Collection(u32),
    /// An array of this many items.
    Array(u64),
    /// Alternative `alternative` of a variant: the field has a value for
    /// each element that holds it.
    Variant {
        /// The variant field.
        variant: u32,
        /// Which of its alternatives, from 0.
        alternative: usize,
    },
}

/// An `RNTuple`: its fields and clusters. Cheap to clone; `Send + Sync`.
#[derive(Clone)]
pub struct RNTuple {
    inner: Arc<Inner>,
    file: File,
    kept: Option<Arc<Kept>>,
}

/// A page of each column, and what it decodes to, by column. The whole page
/// says which it is: ROOT stores equal bytes once, for pages of other
/// lengths too.
type Pages = HashMap<u32, (format::Page, Arc<Decoded>)>;

/// The pages a reader keeps from one batch of entries to the next.
#[derive(Default)]
struct Kept {
    /// The last page each column was read of: the next batch starts in it.
    last: Arc<Mutex<Pages>>,
    /// For a batch whose bytes are fetched first, those kept when it began:
    /// its plan leaves them out, and several of its fields may read one,
    /// after `last` has moved on.
    before: Pages,
}

impl Kept {
    fn last(&self) -> MutexGuard<'_, Pages> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The same pages, for a batch that begins.
    fn begin(&self) -> Self {
        Self {
            last: Arc::clone(&self.last),
            before: self.last().clone(),
        }
    }
}

/// What `page` of a column decodes to, if it is in `pages`.
fn decoded(pages: &Pages, column: u32, page: &format::Page) -> Option<Arc<Decoded>> {
    let (kept, data) = pages.get(&column)?;
    (kept == page).then(|| Arc::clone(data))
}

struct Inner {
    path: String,
    name: String,
    description: String,
    writer: String,
    version: [u16; 4],
    entries: u64,
    clusters: Vec<Range<u64>>,
    model: Model,
    /// The most bytes a key holds (`fMaxKeySize`): larger blobs are in
    /// several (see [`format::chunks`]).
    max_key_size: u64,
    /// The attribute sets its footer links to, or why they cannot be read.
    attribute_sets: core::result::Result<Vec<format::AttributeSet>, String>,
}

/// The fields and the types to ask for to read them.
impl fmt::Display for RNTuple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn lines(fields: &[Field<'_>], depth: usize, out: &mut Vec<(usize, String, String)>) {
            for field in fields {
                out.push((depth, field.name().to_owned(), field.reads_as()));
                if depth < PRINTED_DEPTH {
                    lines(&field.fields(), depth + 1, out);
                }
            }
        }
        write!(f, "{}: {} entries", self.name(), self.len())?;
        let mut out = Vec::new();
        lines(&self.fields(), 0, &mut out);
        write_table(f, &out)
    }
}

impl fmt::Debug for RNTuple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RNTuple")
            .field("name", &self.inner.name)
            .field("entries", &self.inner.entries)
            .field("fields", &self.inner.model.top.len())
            .finish_non_exhaustive()
    }
}

/// Which elements of a column a read needs.
#[derive(Clone, Debug)]
enum Need {
    /// These elements.
    Elements(Vec<Range<u64>>),
    /// Every element in the clusters the read touches.
    Clusters,
}

impl Need {
    fn times(&self, n: u64) -> Self {
        match self {
            Self::Elements(rs) => Self::Elements(
                rs.iter()
                    .map(|r| r.start.saturating_mul(n)..r.end.saturating_mul(n))
                    .collect(),
            ),
            Self::Clusters => Self::Clusters,
        }
    }

    /// With the element before each range: offsets columns read it.
    fn with_previous(&self) -> Self {
        match self {
            Self::Elements(rs) => Self::Elements(
                rs.iter()
                    .map(|r| r.start.saturating_sub(1)..r.end)
                    .collect(),
            ),
            Self::Clusters => Self::Clusters,
        }
    }
}

/// What a read needs of each column, and how it was found.
struct Needs<'a> {
    columns: Vec<(Alternatives, Need)>,
    /// How many collections deep the offsets are read, to say where the
    /// items are.
    levels: usize,
    /// Whether there was a collection that deep.
    reached: bool,
    /// The error of the source, if it failed while offsets were read.
    failed: Option<Error>,
    /// What reads the offsets, all within the budget of one read.
    reading: Reading<'a>,
}

impl Needs<'_> {
    /// What is needed of the items of the elements `need`, at `level`
    /// collections deep: those `of` reads the place of, if that deep the
    /// offsets are read. Where they cannot be, nothing: reading says why, but
    /// for a source that fails, which is not asked again.
    fn items(&mut self, need: &Need, level: usize, of: &Place<'_>) -> Need {
        let Need::Elements(ranges) = need else {
            return Need::Clusters;
        };
        if level >= self.levels {
            return Need::Clusters;
        }
        self.reached |= level + 1 == self.levels;
        let mut items = of(&self.reading, ranges).unwrap_or_else(|e| {
            if e.source_failed() {
                self.failed.get_or_insert(e);
            }
            Vec::new()
        });
        // No items are read too: of the page they would be in.
        items.retain(|r| r.start <= r.end);
        Need::Elements(union(items))
    }
}

/// Where the items of each of some ranges of elements are, as their offsets
/// say.
type Place<'a> = dyn Fn(&Reading<'_>, &[Range<u64>]) -> Result<Vec<Range<u64>>> + 'a;

/// The entries of a cluster.
fn entries_of(c: &Cluster) -> Range<u64> {
    c.first_entry..c.first_entry.saturating_add(c.entries)
}

/// Whether `r` has anything of `ranges`, which are sorted.
fn meets(ranges: &[Range<u64>], r: &Range<u64>) -> bool {
    touching(ranges, r).next().is_some()
}

impl sealed::Sealed for RNTuple {}

impl Readable for RNTuple {
    fn path_(&self) -> &str {
        &self.inner.path
    }

    fn num_entries_(&self) -> u64 {
        self.inner.entries
    }
    fn clusters_(&self) -> &[Range<u64>] {
        &self.inner.clusters
    }
    fn every_column(&self) -> Vec<String> {
        self.fields()
            .iter()
            .filter(|f| f.field_type().is_ok())
            .map(|f| f.name().to_owned())
            .collect()
    }
    fn field_type_of(&self, name: &str) -> Result<FieldType> {
        let target = self.target(name)?;
        self.interpretation_at(&target)?;
        let own = self.inner.model.field_type(target.id);
        Ok(target.via.iter().rev().fold(own, |item, via| match via {
            Via::Collection(_) => FieldType::Vec(Box::new(item)),
            Via::Variant { .. } => FieldType::Optional(Box::new(item)),
            Via::Array(n) => FieldType::Array {
                len: usize::try_from(*n).unwrap_or(usize::MAX),
                item: Box::new(item),
            },
        }))
    }
    fn interpretation_of(&self, name: &str, _: Wanted) -> Result<Interpretation> {
        self.interpretation_at(&self.target(name)?)
    }
    fn expand(&self, name: &str) -> Result<Vec<String>> {
        self.interpretation_at(&self.target(name)?)?;
        Ok(vec![name.to_owned()])
    }
}

impl SyncReadable for RNTuple {
    fn read_column(&self, name: &str, wanted: Wanted, runs: &[Range<u64>]) -> Result<Column> {
        let selection = EntrySelection::from_ranges(runs.iter().cloned());
        let values = wanted == Wanted::Values;
        self.read_field(name, &self.target(name)?, &selection, values)
    }
    fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        RNTuple::with_source(self, source)
    }
    fn keeping(&self) -> Self {
        RNTuple::keeping(self)
    }
    fn plan(&self, name: &str, _: Wanted, runs: &[Range<u64>]) -> Vec<Range<FileOffset>> {
        self.target(name)
            .map(|t| RNTuple::plan(self, &t, runs))
            .unwrap_or_default()
    }
    fn plan_step(
        &self,
        name: &str,
        _: Wanted,
        runs: &[Range<u64>],
        step: usize,
    ) -> Result<Option<Vec<Range<FileOffset>>>> {
        let Ok(target) = self.target(name) else {
            return Ok(None);
        };
        RNTuple::plan_step(self, &target, runs, step).map_err(|e| self.reading(name, e))
    }
    fn batch_source(&self) -> Option<Arc<dyn ReadAt>> {
        self.file.batch_source()
    }
    fn file_(&self) -> &File {
        &self.file
    }
    fn apart(&self, one_thread: bool) -> Self {
        Self {
            file: self.file.apart(one_thread),
            ..self.clone()
        }
    }
}

/// One segment of decoded column data.
struct Segment {
    cluster: usize,
    start: u64,
    data: Arc<Decoded>,
}

/// `a[r]` as a new array.
pub(crate) fn slice(a: &Scalars, r: Range<usize>) -> Scalars {
    macro_rules! s {
        ($($v:ident),*) => {
            match a {
                $(Scalars::$v(v) => Scalars::$v(v.get(r).unwrap_or_default().to_vec()),)*
            }
        };
    }
    s!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64)
}

/// Makes room for `n` values.
fn reserve(a: &mut Scalars, n: usize) {
    macro_rules! each {
        ($($v:ident),*) => {
            match a {
                $(Scalars::$v(v) => v.reserve_exact(n),)*
            }
        };
    }
    each!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64);
}

/// Adds `src[r]` to `dst`, of the same type.
fn extend_from(dst: &mut Scalars, src: &Scalars, r: Range<usize>) -> Result<()> {
    macro_rules! ext {
        ($($v:ident),*) => {
            match (dst, src) {
                $((Scalars::$v(d), Scalars::$v(s)) => {
                    d.extend_from_slice(s.get(r).unwrap_or_default());
                    Ok(())
                })*
                _ => Err(Error::malformed("baskets of one branch decode to different types")),
            }
        };
    }
    ext!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64)
}

/// A page of an offset column: the offsets wanted of it, counted from the
/// start of its cluster.
struct Offsets {
    /// Where they lie among the elements asked for.
    at: usize,
    cluster: usize,
    /// Offsets, of `u64`.
    data: Arc<Decoded>,
    wanted: Range<usize>,
}

impl Offsets {
    fn locals(&self) -> &[u64] {
        match &*self.data {
            Decoded::Values(Scalars::U64(v)) => v.get(self.wanted.clone()).unwrap_or_default(),
            _ => &[],
        }
    }
}

/// The elements of the `n` items of each of elements `range`.
fn times(range: &Range<u64>, n: u64) -> Result<Range<u64>> {
    match (range.start.checked_mul(n), range.end.checked_mul(n)) {
        (Some(start), Some(end)) => Ok(start..end),
        _ => Err(Error::malformed("an array past the last element")),
    }
}

/// The offsets of items that end at `ends`, in order, the first at `start`.
fn offsets_of(start: u64, ends: &[u64]) -> Result<Vec<usize>> {
    // The last is the most: the others fit if it does.
    to_usize(ends.last().map_or(0, |end| end.saturating_sub(start)))?;
    let offset = |end: &u64| usize::try_from(end.saturating_sub(start)).unwrap_or(usize::MAX);
    Ok(core::iter::once(0).chain(ends.iter().map(offset)).collect())
}

fn to_usize(n: u64) -> Result<usize> {
    usize::try_from(n).map_err(|_| Error::limit_exceeded("more elements than memory holds"))
}

/// An `RNTuple`'s metadata: its anchor, header, footer and every
/// cluster, ordered by first entry.
pub(crate) struct Metadata {
    pub(crate) anchor: format::Anchor,
    pub(crate) header: format::Header,
    pub(crate) footer: format::Footer,
    pub(crate) clusters: Vec<Cluster>,
}

impl Metadata {
    /// Where the data of every blob of the `RNTuple` starts: its header and
    /// footer, its page lists and its pages, and the keys after the first
    /// of a blob in several.
    ///
    /// Those it reads for this are taken from `allowed`.
    pub(crate) fn blob_offsets(&self, file: &File, allowed: &mut Allowance) -> Result<Vec<u64>> {
        let a = &self.anchor;
        let mut blobs = vec![
            (a.seek_header, a.nbytes_header),
            (a.seek_footer, a.nbytes_footer),
        ];
        blobs.extend(
            self.footer
                .groups
                .iter()
                .map(|g| (g.page_list.locator.offset, g.page_list.locator.nbytes)),
        );
        for cluster in &self.clusters {
            for column in &cluster.columns {
                blobs.extend(column.pages.iter().map(|p| {
                    let checksum = if p.checksum { 8 } else { 0 };
                    (p.locator.offset, p.locator.nbytes.saturating_add(checksum))
                }));
            }
        }
        // ROOT writes pages of the same bytes once.
        blobs.sort_unstable();
        blobs.dedup();
        let mut out = Vec::with_capacity(blobs.len());
        for (offset, nbytes) in blobs {
            out.push(offset);
            out.extend(chunk_offsets(
                file,
                (offset, nbytes),
                a.max_key_size,
                allowed,
            )?);
        }
        // Its attribute sets: their anchors, and their own blobs. Of a list
        // that cannot be read, what is whose is not known.
        if let Some(why) = &self.footer.attribute_error {
            return Err(Error::malformed(format!("RNTuple attribute sets: {why}")));
        }
        for set in &self.footer.attribute_sets {
            let (offset, nbytes) = (set.locator.offset, set.locator.nbytes);
            out.push(offset);
            out.extend(chunk_offsets(
                file,
                (offset, nbytes),
                a.max_key_size,
                allowed,
            )?);
            let len = u64::from(set.anchor_len);
            allowed.take(nbytes, len)?;
            let raw = read_blob(file, offset, nbytes, a.max_key_size)?;
            if len > file.max_object_bytes() {
                return Err(Error::limit_exceeded(format!(
                    "an attribute anchor of {len} bytes"
                )));
            }
            let anchor = if raw.len() as u64 == len {
                raw
            } else {
                compress::decompress(&raw, to_usize(len)?)?
            };
            let inner = metadata_within(file, &anchor, allowed)?;
            // An attribute set has none of its own.
            if !inner.footer.attribute_sets.is_empty() {
                return Err(Error::malformed("an attribute set with attribute sets"));
            }
            out.extend(inner.blob_offsets(file, allowed)?);
        }
        Ok(out)
    }
}

/// The bytes of a blob of `nbytes` at `offset`, in one key or in several
/// (see [`format::chunks`]).
pub(crate) fn read_blob(file: &File, offset: u64, nbytes: u64, max_key: u64) -> Result<Vec<u8>> {
    let range = |at: u64, n: u64| -> Result<Range<FileOffset>> {
        let start = FileOffset::new(at);
        let end = start
            .checked_add(n)
            .filter(|end| end.get() <= file.len())
            .ok_or_else(|| Error::unexpected_eof("an RNTuple blob past the end of the file"))?;
        Ok(start..end)
    };
    let Some(n) = format::chunks(nbytes, max_key)? else {
        return Ok(file.source().read_at(range(offset, nbytes)?)?.to_vec());
    };
    if nbytes > file.len() {
        return Err(Error::unexpected_eof(
            "an RNTuple blob larger than its file",
        ));
    }
    let first = file.source().read_at(range(offset, max_key)?)?;
    let tail = to_usize((n - 1) * 8)?;
    let (data, offsets) = first.split_at(first.len() - tail);
    let mut out = Vec::with_capacity(to_usize(nbytes)?);
    out.extend_from_slice(data);
    for at in offsets.as_chunks::<8>().0 {
        let at = u64::from_le_bytes(*at);
        let left = nbytes - out.len() as u64;
        out.extend_from_slice(&file.source().read_at(range(at, left.min(max_key))?)?);
    }
    if out.len() as u64 != nbytes {
        return Err(Error::malformed(
            "an RNTuple blob of fewer chunks than it needs",
        ));
    }
    Ok(out)
}

/// Where the keys of a blob of `nbytes` at `offset` after its first are,
/// if it is in several.
fn chunk_offsets(
    file: &File,
    (offset, nbytes): (u64, u64),
    max_key: u64,
    allowed: &mut Allowance,
) -> Result<Vec<u64>> {
    let Some(n) = format::chunks(nbytes, max_key)? else {
        return Ok(Vec::new());
    };
    let tail = (n - 1) * 8;
    allowed.take(tail, tail)?;
    let start = FileOffset::new(offset)
        .checked_add(max_key - tail)
        .ok_or_else(|| Error::malformed("an RNTuple blob position"))?;
    let end = start
        .checked_add(tail)
        .ok_or_else(|| Error::malformed("an RNTuple blob position"))?;
    let bytes = file.source().read_at(start..end)?;
    Ok(bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| u64::from_le_bytes(*b))
        .collect())
}

/// Reads the metadata of the `RNTuple` whose anchor object is `anchor_bytes`.
pub(crate) fn metadata(file: &File, anchor_bytes: &[u8]) -> Result<Metadata> {
    metadata_within(file, anchor_bytes, &mut Allowance::unbounded())
}

/// [`metadata`], taking what it reads from `allowed`.
pub(crate) fn metadata_within(
    file: &File,
    anchor_bytes: &[u8],
    allowed: &mut Allowance,
) -> Result<Metadata> {
    let anchor = format::Anchor::decode(anchor_bytes)?;
    let mut read = |seek: u64, nbytes: u64, len: u64| -> Result<Vec<u8>> {
        allowed.take(nbytes, len)?;
        if len > file.max_object_bytes() || nbytes > file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "RNTuple metadata of {len} bytes"
            )));
        }
        let raw = read_blob(file, seek, nbytes, anchor.max_key_size)?;
        if nbytes == len {
            Ok(raw)
        } else {
            compress::decompress(&raw, to_usize(len)?)
        }
    };
    let header = format::Header::decode(&read(
        anchor.seek_header,
        anchor.nbytes_header,
        anchor.len_header,
    )?)?;
    let footer = format::Footer::decode(
        &read(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)?,
        header.checksum,
    )?;
    let mut clusters = Vec::new();
    for g in &footer.groups {
        let l = g.page_list;
        let list = format::page_list(
            &read(l.locator.offset, l.locator.nbytes, l.len)?,
            header.checksum,
        )?;
        if list.len() != usize::try_from(g.num_clusters).unwrap_or(usize::MAX) {
            return Err(Error::malformed(
                "an RNTuple cluster group lists a different number of clusters",
            ));
        }
        clusters.extend(list);
    }
    clusters.sort_by_key(|c| (c.first_entry, c.entries));
    let mut end = 0_u64;
    for c in &clusters {
        if c.first_entry != end {
            return Err(Error::malformed(format!(
                "an RNTuple cluster starts at entry {}, not at {end}",
                c.first_entry
            )));
        }
        end = end
            .checked_add(c.entries)
            .ok_or_else(|| Error::malformed("too many entries in an RNTuple"))?;
    }
    Ok(Metadata {
        anchor,
        header,
        footer,
        clusters,
    })
}

impl RNTuple {
    pub(crate) fn open(file: File, path: String, anchor_bytes: &[u8]) -> Result<Self> {
        let Metadata {
            anchor,
            header,
            footer,
            clusters,
        } = metadata(&file, anchor_bytes)?;
        let entries = clusters.last().map_or(0, |c| c.first_entry + c.entries);
        let ranges = clusters
            .iter()
            .map(|c| c.first_entry..c.first_entry + c.entries)
            .collect();
        let schema = footer.full_schema(&header);
        Ok(Self {
            kept: None,
            file,
            inner: Arc::new(Inner {
                path,
                name: header.name.clone(),
                description: header.description.clone(),
                writer: header.writer.clone(),
                version: anchor.version,
                entries,
                clusters: ranges,
                attribute_sets: match &footer.attribute_error {
                    None => Ok(footer.attribute_sets.clone()),
                    Some(why) => Err(why.clone()),
                },
                model: Model::new(schema, clusters),
                max_key_size: anchor.max_key_size,
            }),
        })
    }

    /// The same `RNTuple`, reading through `source` (see
    /// `File::with_source`) and with the pages it kept.
    pub(crate) fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            file: self.file.with_source(source),
            kept: self.kept.as_ref().map(|kept| Arc::new(kept.begin())),
        }
    }

    /// A reader of every readable top-level field over every entry, one
    /// batch per cluster; narrow it with the builder's methods.
    pub fn reader(&self) -> ReaderBuilder<Self> {
        ReaderBuilder::new(self.keeping())
    }

    /// The same `RNTuple`, for a reader: it keeps the pages its batches end
    /// in.
    pub(crate) fn keeping(&self) -> Self {
        Self {
            kept: Some(Arc::default()),
            ..self.clone()
        }
    }

    /// Where a page's bytes are: its locator, and the checksum after it;
    /// of a page in several keys, none: they are read when it is decoded
    /// (see [`format::chunks`]).
    fn page_range(&self, p: &format::Page) -> Range<FileOffset> {
        let extra = if p.checksum { 8 } else { 0 };
        let mut nbytes = p.locator.nbytes.saturating_add(extra);
        if !matches!(format::chunks(nbytes, self.inner.max_key_size), Ok(None)) {
            nbytes = 0;
        }
        let end = p.locator.offset.saturating_add(nbytes).min(self.file.len());
        FileOffset::new(p.locator.offset)..FileOffset::new(end.max(p.locator.offset))
    }

    /// The byte ranges reading field `id` over entries `runs` fetches: the
    /// pages holding its elements where they follow from the entries, and
    /// every page of the touched clusters below a collection or variant,
    /// whose element ranges depend on the data.
    pub(crate) fn plan(&self, target: &Target, runs: &[Range<u64>]) -> Vec<Range<FileOffset>> {
        let needs = self.needs(target, runs, 0);
        self.pages_of(&needs.columns, &|c| meets(runs, &entries_of(c)))
    }

    /// The same, in steps, without the pages of the touched clusters that
    /// are not read. The first step has what follows from the entries, and
    /// all of the clusters read whole. Each one after has the items of
    /// collections (and variants) one level deeper, of clusters read in
    /// part: the offsets the step before fetched say which.
    ///
    /// # Errors
    ///
    /// The source's, if it fails.
    pub(crate) fn plan_step(
        &self,
        target: &Target,
        runs: &[Range<u64>],
        step: usize,
    ) -> Result<Option<Vec<Range<FileOffset>>>> {
        let whole = |c: &Cluster| {
            let entries = entries_of(c);
            let run = runs.get(runs.partition_point(|r| r.end < entries.end));
            run.is_some_and(|r| r.start <= entries.start)
        };
        let in_part = |c: &Cluster| meets(runs, &entries_of(c)) && !whole(c);
        if step > 0 && !self.inner.model.clusters.iter().any(in_part) {
            return Ok(None);
        }
        let needs = self.needs(target, runs, step);
        match needs.failed {
            Some(e) => Err(e),
            None if step > 0 && !needs.reached => Ok(None),
            None => Ok(Some(self.pages_of(&needs.columns, &whole))),
        }
    }

    /// What reading `target` over entries `runs` needs of each column. Where
    /// the items of collections are is read `levels` deep.
    fn needs(&self, target: &Target, runs: &[Range<u64>], levels: usize) -> Needs<'_> {
        let m = &self.inner.model;
        let mut needs = Needs {
            columns: Vec::new(),
            levels,
            reached: false,
            failed: None,
            reading: Reading::new(self, self.file.read_budget()),
        };
        // Of a member of a collection, the collection's offsets, and the
        // member's values in its items.
        let mut need = Need::Elements(runs.to_vec());
        let mut level = 0;
        for via in &target.via {
            need = match via {
                Via::Array(n) => need.times(*n),
                Via::Collection(c) => {
                    let mut items = Need::Clusters;
                    if let Kind::Collection { index, children } = m.kind_of(*c) {
                        items = needs.items(&need, level, &|reading, ranges| {
                            reading.items_of(index, &|c| m.first_of(children, c), ranges)
                        });
                        needs.columns.push((index.clone(), need.with_previous()));
                    }
                    level += 1;
                    items
                }
                Via::Variant {
                    variant,
                    alternative,
                } => {
                    let mut items = Need::Clusters;
                    if let Kind::Variant {
                        switch,
                        alternatives,
                    } = m.kind_of(*variant)
                    {
                        items = needs.items(&need, level, &|reading, ranges| {
                            reading.held_as(switch, alternatives, *alternative, ranges)
                        });
                        needs.columns.push((switch.clone(), need));
                    }
                    level += 1;
                    items
                }
            };
        }
        self.plan_field(target.id, need, &mut needs, level, 0);
        needs
    }

    /// Where the pages are that hold the elements needed of each column, of
    /// [`Need::Clusters`] in the clusters `within`. Pages kept are left out.
    fn pages_of(
        &self,
        needs: &[(Alternatives, Need)],
        within: &dyn Fn(&Cluster) -> bool,
    ) -> Vec<Range<FileOffset>> {
        let kept = |column: u32, page: &format::Page| {
            let kept = self.kept.as_ref();
            kept.is_some_and(|kept| decoded(&kept.before, column, page).is_some())
        };
        let mut out = Vec::new();
        for (alts, need) in needs {
            let ranges = match need {
                Need::Elements(ranges) => ranges,
                Need::Clusters => &self.elements_in(alts, within),
            };
            for cl in &self.inner.model.clusters {
                let Some((col, cp, mut start)) = alts.iter().find_map(|&col| {
                    let cp = cl.columns.get(usize::try_from(col).ok()?)?;
                    Some((col, cp, cp.first_element?))
                }) else {
                    continue;
                };
                for page in &cp.pages {
                    let end = start.saturating_add(page.elements);
                    if meets(ranges, &(start..end)) && page.elements > 0 && !kept(col, page) {
                        out.push(self.page_range(page));
                    }
                    start = end;
                }
            }
        }
        out
    }

    /// The elements of a column in the clusters `within`; of offsets, with
    /// the one before, which may be in another cluster.
    fn elements_in(&self, alts: &[u32], within: &dyn Fn(&Cluster) -> bool) -> Vec<Range<u64>> {
        let m = &self.inner.model;
        let mut out: Vec<Range<u64>> = Vec::new();
        for cl in m.clusters.iter().filter(|cl| within(cl)) {
            let first = alts.iter().find_map(|&col| {
                let cp = cl.columns.get(usize::try_from(col).ok()?)?;
                Some((col, cp, cp.first_element?))
            });
            let Some((col, cp, first)) = first else {
                continue;
            };
            let held = cp.pages.iter().map(|p| p.elements);
            let end = held.fold(first, u64::saturating_add);
            let offsets = m.column(col).is_some_and(|c| pages::is_index(c.kind));
            let start = first.saturating_sub(u64::from(offsets));
            match out.last_mut() {
                Some(last) if last.end >= start && last.start <= start => {
                    last.end = last.end.max(end);
                }
                _ => out.push(start..end),
            }
        }
        out
    }

    fn plan_field(&self, id: u32, need: Need, out: &mut Needs<'_>, level: usize, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let m = &self.inner.model;
        let d = depth + 1;
        match m.kind_of(id) {
            Kind::Scalar { column, .. } => out.columns.push((column.clone(), need)),
            Kind::Fixed { column, n, .. } => out.columns.push((column.clone(), need.times(*n))),
            Kind::Repeated { child, n } => self.plan_field(*child, need.times(*n), out, level, d),
            Kind::Text { index, chars }
            | Kind::Streamed {
                index,
                bytes: chars,
            } => {
                let items = out.items(&need, level, &|reading, ranges| {
                    reading.items_of(index, &|c| m.first_element(chars, c), ranges)
                });
                out.columns.push((index.clone(), need.with_previous()));
                out.columns.push((chars.clone(), items));
            }
            Kind::Collection { index, children } => {
                let items = out.items(&need, level, &|reading, ranges| {
                    reading.items_of(index, &|c| m.first_of(children, c), ranges)
                });
                out.columns.push((index.clone(), need.with_previous()));
                for &c in children {
                    self.plan_field(c, items.clone(), out, level + 1, d);
                }
            }
            Kind::Record { children } => {
                for &c in children {
                    self.plan_field(c, need.clone(), out, level, d);
                }
            }
            Kind::Variant {
                switch,
                alternatives,
            } => {
                for (i, &a) in alternatives.iter().enumerate() {
                    let items = out.items(&need, level, &|reading, ranges| {
                        reading.held_as(switch, alternatives, i, ranges)
                    });
                    self.plan_field(a, items, out, level + 1, d);
                }
                out.columns.push((switch.clone(), need));
            }
            Kind::Cardinality { index, .. } => {
                out.columns.push((index.clone(), need.with_previous()));
            }
            Kind::Transparent { child } => self.plan_field(*child, need, out, level, d),
            Kind::Unsupported(_) => {}
        }
    }

    /// The `RNTuple`'s name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// Its description.
    pub fn description(&self) -> &str {
        &self.inner.description
    }

    /// The names of its attribute sets (format 1.0.1): `RNTuple`s of their
    /// own whose entries each give metadata to a range of its entries.
    /// ROOT 6.42 writes them as an experimental feature, warning that
    /// later versions may not read them.
    /// Those it has that this version cannot read are not named: see
    /// [`attributes`](Self::attributes).
    pub fn attribute_sets(&self) -> impl ExactSizeIterator<Item = &str> {
        self.inner
            .attribute_sets
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|a| a.name.as_str())
    }

    /// Attribute set `name`, as an `RNTuple`. Each entry gives the values
    /// of the fields under `_userData` to `_rangeLen` entries of this one
    /// from `_rangeStart`: `_rangeStart + _rangeLen` is past the last.
    ///
    /// # Errors
    ///
    /// `NotFound` for a set it does not have; `UnsupportedVersion` for one
    /// of a schema this version does not know (major version other than
    /// 1); read and format errors.
    pub fn attributes(&self, name: &str) -> Result<RNTuple> {
        let sets = self.inner.attribute_sets.as_deref().map_err(|why| {
            Error::malformed(format!(
                "the attribute sets of RNTuple `{}`: {why}",
                self.inner.path
            ))
        })?;
        let Some(set) = sets.iter().find(|a| a.name == name) else {
            return Err(Error::not_found(format!(
                "RNTuple `{}` has no attribute set `{name}`{}",
                self.inner.path,
                instead(name, self.attribute_sets())
            )));
        };
        if set.version.0 != 1 {
            return Err(Error::new(
                crate::ErrorKind::UnsupportedVersion,
                format!(
                    "attribute set `{name}` of schema version {}.{}",
                    set.version.0, set.version.1
                ),
            ));
        }
        let len = u64::from(set.anchor_len);
        if len > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "an attribute anchor of {len} bytes"
            )));
        }
        let raw = read_blob(
            &self.file,
            set.locator.offset,
            set.locator.nbytes,
            self.inner.max_key_size,
        )?;
        let anchor = if raw.len() as u64 == len {
            raw
        } else {
            compress::decompress(&raw, to_usize(len)?)?
        };
        RNTuple::open(
            self.file.clone(),
            format!("{}/{name}", self.inner.path),
            &anchor,
        )
    }

    /// The software that wrote it (`ROOT v6.34.00`, `uproot 5.7`, …).
    pub fn written_by(&self) -> &str {
        &self.inner.writer
    }

    /// The format version: epoch, major, minor, patch.
    pub fn format_version(&self) -> [u16; 4] {
        self.inner.version
    }

    /// The number of entries.
    pub fn len(&self) -> u64 {
        self.inner.entries
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The entry ranges of the clusters.
    pub fn clusters(&self) -> &[Range<u64>] {
        &self.inner.clusters
    }

    /// The top-level fields.
    pub fn fields(&self) -> Vec<Field<'_>> {
        self.inner
            .model
            .top
            .iter()
            .map(|&id| Field { ntuple: self, id })
            .collect()
    }

    /// A field by name; sub-fields of records by dotted path
    /// (`"jet.pt"`).
    pub fn find_field(&self, path: &str) -> Option<Field<'_>> {
        let m = &self.inner.model;
        let mut level: &[u32] = &m.top;
        let mut found = None;
        for part in path.split('.') {
            let id = *level.iter().find(|&&f| {
                m.fields
                    .get(usize::try_from(f).unwrap_or(usize::MAX))
                    .is_some_and(|r| r.name == part)
            })?;
            found = Some(id);
            level = m.children.get(usize::try_from(id).ok()?)?;
        }
        found.map(|id| Field { ntuple: self, id })
    }

    fn field_or_err(&self, path: &str) -> Result<Field<'_>> {
        self.find_field(path).ok_or_else(|| {
            // The part of the path that is there, and what it holds.
            let mut parent = String::new();
            let mut fields = self.fields();
            let mut wanted = path;
            for part in path.split('.') {
                wanted = part;
                let Some(field) = fields.iter().find(|f| f.name() == part) else {
                    break;
                };
                let inner = field.fields();
                parent.push_str(part);
                parent.push('.');
                fields = inner;
            }
            let there: Vec<&str> = fields.iter().map(Field::name).collect();
            let hint = instead(wanted, there.iter().copied());
            let inside = match parent.trim_end_matches('.') {
                "" => String::new(),
                parent => format!(" (inside `{parent}`)"),
            };
            Error::not_found(format!(
                "RNTuple `{}` has no field `{path}`{hint}{inside}",
                self.inner.path
            ))
        })
    }

    /// What a path reads: a field whose element is the entry, or one inside
    /// collections (`"muons._0.pt"`), which reads as a list of the values
    /// of each entry's items.
    fn target(&self, path: &str) -> Result<Target> {
        let f = self.field_or_err(path)?;
        let m = &self.inner.model;
        let mut id = f.id;
        let mut via = Vec::new();
        // Up to the field at the top, no further than fields nest.
        for _ in 0..=MAX_DEPTH {
            let parent = m
                .fields
                .get(usize::try_from(id).unwrap_or(usize::MAX))
                .map_or(id, |r| r.parent);
            if parent == id {
                via.reverse();
                return Ok(Target { id: f.id, via });
            }
            match m.kind_of(parent) {
                Kind::Record { .. } | Kind::Transparent { .. } => {}
                Kind::Collection { .. } => via.push(Via::Collection(parent)),
                Kind::Repeated { n, .. } => via.push(Via::Array(*n)),
                Kind::Variant { alternatives, .. } => {
                    let alternative = alternatives
                        .iter()
                        .position(|&a| a == id)
                        .ok_or_else(|| Error::malformed(format!("`{path}`: no alternative")))?;
                    via.push(Via::Variant {
                        variant: parent,
                        alternative,
                    });
                }
                Kind::Unsupported(why) => {
                    return Err(Error::unsupported(format!("`{path}`: {why}")));
                }
                // A field of no sub-fields, that a file says has one.
                _ => {
                    return Err(Error::malformed(format!(
                        "`{path}` is inside a field that holds no others"
                    )));
                }
            }
            id = parent;
        }
        Err(Error::malformed(format!("`{path}` is nested too deep")))
    }

    fn interpretation_at(&self, target: &Target) -> Result<Interpretation> {
        let own = self.inner.model.interpretation(target.id)?;
        Ok(match (target.via.as_slice(), own) {
            ([], own) => own,
            ([Via::Collection(_) | Via::Variant { .. }], Interpretation::Primitive(scalar)) => {
                Interpretation::Jagged { scalar, inner: 1 }
            }
            ([Via::Array(n)], Interpretation::Primitive(scalar)) => Interpretation::FixedArray {
                scalar,
                len: to_usize(*n)?,
            },
            // What an item holds, a class or a type: of each item.
            (_, Interpretation::Objects { class }) => Interpretation::Objects {
                class: format!("{class} of each item"),
            },
            (_, own) => Interpretation::Objects {
                class: format!("{own} of each item"),
            },
        })
    }

    /// Reads a field over a selection of entries, without naming its type.
    ///
    /// # Errors
    ///
    /// As [`RNTuple::column`], plus `InvalidInput` for a selection outside
    /// the `RNTuple`, and read, decompression and format errors.
    pub fn read(&self, path: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        let target = self.target(path)?;
        self.read_field(path, &target, &selection.into(), false)
    }

    /// Reads a field, as a column of its own kind or (`values`) of one
    /// value an entry.
    fn read_field(
        &self,
        path: &str,
        target: &Target,
        selection: &EntrySelection,
        values: bool,
    ) -> Result<Column> {
        self.read_target(target, selection, values)
            .map_err(|e| self.reading(path, e))
    }

    /// `e`, met reading the field `path`.
    fn reading(&self, path: &str, e: Error) -> Error {
        e.with_context(Context::Column(path.to_owned()))
            .with_context(Context::Key(self.inner.path.clone()))
    }

    fn read_target(
        &self,
        target: &Target,
        selection: &EntrySelection,
        values: bool,
    ) -> Result<Column> {
        let runs = selection.resolve(self.inner.entries)?;
        self.interpretation_at(target)?;
        let reading = Reading::new(self, self.file.read_budget());
        let wanted = runs.iter().fold(0_usize, |n, r| {
            n.saturating_add(usize::try_from(r.end - r.start).unwrap_or(usize::MAX))
        });
        let mut out: Option<Column> = None;
        for run in runs {
            let column = reading.at(target, run)?;
            match out.as_mut() {
                None => out = Some(column),
                Some(all) => all.append(column)?,
            }
        }
        let out = match out {
            Some(column) => column,
            None => reading.at(target, 0..0)?,
        };
        if out.len() != wanted {
            return Err(Error::malformed(format!(
                "{} entries read of {wanted}",
                out.len()
            )));
        }
        if !values {
            return Ok(out);
        }
        out.into_values(&|bytes| reading.spend(bytes as u64, 1))
            .map(Column::Objects)
    }

    /// The number of elements one read holds, checked against the read
    /// limits before anything is allocated: element counts and ranges come
    /// from the file. `width` is the bytes per element.
    fn elements(&self, n: u64, width: usize) -> Result<usize> {
        let bytes = n.saturating_mul(u64::try_from(width.max(1)).unwrap_or(u64::MAX));
        if bytes > self.file.max_object_bytes() {
            return Err(Error::limit_exceeded(format!(
                "a read of {n} elements ({bytes} bytes)"
            )));
        }
        to_usize(n)
    }
}

/// One read of a field, and the bytes it may still decode to: pages, and
/// the values of nested fields, take what the file claims, over and over.
struct Reading<'a> {
    ntuple: &'a RNTuple,
    left: Cell<u64>,
    /// The sub-fields of records whose columns are counted.
    named: RefCell<HashSet<u32>>,
    /// The page of each column that the last run of entries ended in, for
    /// the next run (`kept` is of a reader only, and its threads share it).
    last: RefCell<HashMap<u32, LastPage>>,
}

/// Which page of an `RNTuple`: its cluster, its column and its first element.
type PageAt = (usize, u32, u64);

/// A page decoded and counted, for the runs of entries that follow.
struct LastPage {
    at: PageAt,
    data: Arc<Decoded>,
    /// How many more elements runs may take before they are counted.
    left: u64,
}

impl core::ops::Deref for Reading<'_> {
    type Target = RNTuple;
    fn deref(&self) -> &RNTuple {
        self.ntuple
    }
}

impl<'a> Reading<'a> {
    /// A read that may decode to `left` bytes.
    fn new(ntuple: &'a RNTuple, left: u64) -> Self {
        Self {
            ntuple,
            left: Cell::new(left),
            named: RefCell::default(),
            last: RefCell::default(),
        }
    }
}

impl Reading<'_> {
    /// Counts `n` elements of `width` bytes of what the read decodes to.
    fn spend(&self, n: u64, width: usize) -> Result<()> {
        let bytes = n.saturating_mul(u64::try_from(width).unwrap_or(u64::MAX));
        let left = self.left.get().checked_sub(bytes).ok_or_else(|| {
            Error::limit_exceeded(
                "the read decodes to more than the limits allow: read fewer entries at a time",
            )
        })?;
        self.left.set(left);
        Ok(())
    }

    /// Counts what `ranges` (sorted) take of a page of `elements`, and gives how many
    /// more of them the next runs may take before they are counted. The page
    /// counts whole when it is decoded, not again for each run: runs have no
    /// element in common, so all of them together take no more than it has.
    /// Those of a damaged file, whose offsets go back to elements already
    /// taken, do, and that counts.
    fn spend_page(
        &self,
        at: PageAt,
        elements: u64,
        ranges: &[Range<u64>],
        width: usize,
    ) -> Result<u64> {
        let (_, column, start) = at;
        let last = self.last.borrow().get(&column).map(|p| (p.at, p.left));
        let left = match last {
            Some((last, left)) if last == at => left,
            _ => {
                self.spend(elements, width)?;
                elements
            }
        };
        let page = start..start.saturating_add(elements);
        let taken = inside(ranges, &page).fold(0_u64, |taken, r| {
            taken.saturating_add(r.end.saturating_sub(r.start))
        });
        self.spend(taken.saturating_sub(left), width)?;
        Ok(left.saturating_sub(taken))
    }

    /// A page that was kept, decoded.
    fn kept_page(&self, at: PageAt, page: &format::Page) -> Option<Arc<Decoded>> {
        let (_, column, _) = at;
        if let Some(last) = self.last.borrow().get(&column)
            && last.at == at
        {
            return Some(Arc::clone(&last.data));
        }
        let kept = self.kept.as_ref()?;
        decoded(&kept.before, column, page).or_else(|| decoded(&kept.last(), column, page))
    }

    /// Keeps the last page read of a column if there is `more` in it to read.
    /// One read to its end is not: read again, it is counted again.
    fn keep(&self, page: format::Page, last: LastPage, more: bool) {
        let (_, column, _) = last.at;
        if !more {
            self.last.borrow_mut().remove(&column);
            return;
        }
        if let Some(kept) = &self.kept {
            kept.last().insert(column, (page, Arc::clone(&last.data)));
        }
        self.last.borrow_mut().insert(column, last);
    }

    /// The pages of a column that hold any of `wanted`, sorted ranges of its
    /// elements, and where each is.
    fn pages_holding(&self, alts: &[u32], wanted: &[Range<u64>]) -> Vec<(PageAt, format::Page)> {
        let mut plan = Vec::new();
        for (c, cl) in self.inner.model.clusters.iter().enumerate() {
            let pick = alts.iter().find_map(|&col| {
                let cp = cl.columns.get(usize::try_from(col).ok()?)?;
                Some((col, cp, cp.first_element?))
            });
            let Some((col, cp, mut start)) = pick else {
                continue;
            };
            for page in &cp.pages {
                let end = start + page.elements;
                if meets(wanted, &(start..end)) && page.elements > 0 {
                    plan.push(((c, col, start), *page));
                }
                start = end;
            }
        }
        plan
    }

    /// Fetches and decodes the pages of a column that hold `range`.
    fn segments(&self, alts: &[u32], range: &Range<u64>) -> Result<Vec<Segment>> {
        self.segments_of(alts, core::slice::from_ref(range))
    }

    /// The same of several ranges, sorted: each page once.
    fn segments_of(&self, alts: &[u32], wanted: &[Range<u64>]) -> Result<Vec<Segment>> {
        let (Some(first), Some(last)) = (wanted.first(), wanted.last()) else {
            return Ok(Vec::new());
        };
        let range = first.start..last.end;
        // Offsets are read from the one before the first, which may be the
        // last of the run before.
        let after_first: Vec<_> = wanted
            .iter()
            .map(|r| r.start.saturating_add(1)..r.end)
            .collect();
        let m = &self.inner.model;
        let plan: Vec<_> = self
            .pages_holding(alts, wanted)
            .into_iter()
            .map(|(at, page)| (at, page, self.kept_page(at, &page)))
            .collect();
        let ranges: Vec<Range<FileOffset>> = plan
            .iter()
            .filter(|(.., kept)| kept.is_none())
            .map(|(_, p, _)| self.page_range(p))
            .collect();
        let fetched = if ranges.is_empty() {
            Vec::new()
        } else {
            self.file.source().read_ranges(&ranges)?
        };
        let mut fetched = fetched.into_iter();
        // What each page needs, in order; the pages to decode are decoded
        // after, in parallel with the `rayon` feature. So a page over the
        // limits is found before one that is damaged; of damaged pages,
        // the first is.
        let mut jobs = Vec::with_capacity(plan.len());
        for (at, page, kept) in plan {
            let rec = m
                .column(at.1)
                .ok_or_else(|| Error::malformed("page of an unknown column"))?;
            // Bits and packed numbers take more once decoded.
            let width = pages::scalar_of(rec.kind).map_or(16, Scalar::size);
            let own = if pages::is_index(rec.kind) {
                &after_first
            } else {
                wanted
            };
            let spend = || {
                self.elements(page.elements, width)?;
                self.spend_page(at, page.elements, own, width)
            };
            let (left, work) = if let Some(data) = kept {
                (spend()?, PageWork::Kept(data))
            } else {
                let Some(bytes) = fetched.next() else { break };
                // A page in several keys: its first was fetched; all of it.
                let extra = if page.checksum { 8 } else { 0 };
                let nbytes = page.locator.nbytes.saturating_add(extra);
                let bytes = if format::chunks(nbytes, self.inner.max_key_size)?.is_some() {
                    if nbytes > self.file.max_object_bytes() {
                        return Err(Error::limit_exceeded(format!("a page of {nbytes} bytes")));
                    }
                    // Held until every page is decoded: counted as well.
                    self.spend(nbytes, 1)?;
                    bytes::Bytes::from(read_blob(
                        &self.file,
                        page.locator.offset,
                        nbytes,
                        self.inner.max_key_size,
                    )?)
                } else {
                    bytes
                };
                let expected = pages::page_bytes(rec.kind, rec.bits, page.elements);
                if expected > self.file.max_object_bytes() {
                    return Err(Error::limit_exceeded(format!("a page of {expected} bytes")));
                }
                let work = PageWork::Decode {
                    bytes,
                    rec: rec.clone(),
                    expected,
                };
                (spend()?, work)
            };
            jobs.push((at, page, rec.kind, left, work));
        }
        let decoded = self
            .file
            .par_map(&jobs, |(_, page, .., work)| decode_page(page, work));
        let mut out = Vec::with_capacity(jobs.len());
        let mut last = None;
        for ((at, page, kind, left, _), data) in jobs.into_iter().zip(decoded) {
            let data = data?;
            let (cluster, _, start) = at;
            // The next batch needs the rest of it, or the last of its offsets.
            let more = start + page.elements > range.end || pages::is_index(kind);
            let kept = LastPage {
                at,
                data: Arc::clone(&data),
                left,
            };
            last = Some((page, kept, more));
            out.push(Segment {
                cluster,
                start,
                data,
            });
        }
        if let Some((page, last, more)) = last {
            self.keep(page, last, more);
        }
        Ok(out)
    }

    /// The number of elements in no page, read as zeros.
    fn missing(&self, n: u64, scalar: Scalar) -> Result<usize> {
        self.spend(n, scalar.size())?;
        self.elements(n, scalar.size())
    }

    /// The values of a column over `range`; elements in no page (a column
    /// added after them) read as zero.
    fn values_of(&self, alts: &[u32], range: &Range<u64>) -> Result<Scalars> {
        let m = &self.inner.model;
        let scalar = alts
            .first()
            .and_then(|&c| m.scalar_of(c))
            .ok_or_else(|| Error::malformed("a column without values"))?;
        let mut out = Scalars::zeros(scalar, 0);
        // Elements no page holds read as zeros; those that some do, are
        // counted as their pages are decoded.
        let mut at = range.start;
        let segments = self.segments(alts, range)?;
        let single = segments.len() == 1;
        if !single {
            // What the pages hold is in memory already: as much again, once.
            let held = segments.iter().map(|seg| match &*seg.data {
                Decoded::Values(a) => a.len(),
                Decoded::Switch(_) => 0,
            });
            let wanted =
                usize::try_from(range.end.saturating_sub(range.start)).unwrap_or(usize::MAX);
            reserve(&mut out, held.fold(0, usize::saturating_add).min(wanted));
        }
        for seg in segments {
            let Decoded::Values(a) = &*seg.data else {
                return Err(Error::malformed("a switch column read as values"));
            };
            let end = seg.start + u64::try_from(a.len()).unwrap_or(0);
            let (lo, hi) = (seg.start.max(range.start), end.min(range.end));
            if lo >= hi {
                continue;
            }
            if lo > at {
                extend_array(
                    &mut out,
                    Scalars::zeros(scalar, self.missing(lo - at, scalar)?),
                )?;
            }
            // A page wanted whole is the values, if it is the first of them.
            let whole = (lo, hi) == (seg.start, end);
            match (&mut out, a) {
                (Scalars::F64(out), Scalars::F32(v)) => {
                    let part = to_usize(lo - seg.start)?..to_usize(hi - seg.start)?;
                    let part = v.get(part).unwrap_or_default();
                    out.extend(part.iter().copied().map(f64::from));
                }
                (out, a) if single && whole && out.is_empty() && out.scalar() == a.scalar() => {
                    *out = match Arc::unwrap_or_clone(seg.data) {
                        Decoded::Values(a) => a,
                        Decoded::Switch(_) => Scalars::zeros(scalar, 0),
                    };
                }
                (out, a) => {
                    let part = to_usize(lo - seg.start)?..to_usize(hi - seg.start)?;
                    extend_from(out, a, part)?;
                }
            }
            at = hi;
        }
        if at < range.end {
            extend_array(
                &mut out,
                Scalars::zeros(scalar, self.missing(range.end - at, scalar)?),
            )?;
        }
        Ok(out)
    }

    /// `(start, ends)` of elements `range` of a collection whose items are
    /// `children`.
    fn spans(
        &self,
        index: &[u32],
        children: &[u32],
        range: &Range<u64>,
    ) -> Result<(u64, Vec<u64>)> {
        let m = &self.inner.model;
        if children
            .iter()
            .any(|&c| m.principal_per_element(c, 0).is_some())
        {
            return self.spans_of(index, &|cluster| m.first_of(children, cluster), range);
        }
        // Items without columns: nothing says where a cluster's start, and
        // nothing needs it.
        let mut end = 0_u64;
        let ends = self
            .counts(index, range)?
            .into_iter()
            .map(|n| {
                end = end
                    .checked_add(n)
                    .ok_or_else(|| Error::malformed("an offset past the last element"))?;
                Ok(end)
            })
            .collect::<Result<_>>()?;
        Ok((0, ends))
    }

    /// `(start, ends)` of elements `range`: global offsets, those stored
    /// counted from the first of the items in each cluster, which `first`
    /// gives. Elements in no page (a deferred column) are empty.
    fn spans_of(
        &self,
        index: &[u32],
        first: &dyn Fn(usize) -> Option<u64>,
        range: &Range<u64>,
    ) -> Result<(u64, Vec<u64>)> {
        let from = range.start.saturating_sub(1);
        let n = self.elements(range.end - from, size_of::<u64>())?;
        let mut ends = Vec::with_capacity(n);
        let mut last = 0;
        for part in self.offsets(index, &(from..range.end))? {
            ends.resize(part.at, last);
            let base = first(part.cluster).unwrap_or(0);
            // Checked together: there are as many as entries.
            let locals = part.locals();
            let (Some(&low), Some(&high)) = (locals.first(), locals.last()) else {
                continue;
            };
            if !locals.is_sorted() || base.saturating_add(low) < last {
                return Err(Error::malformed("offsets go backwards"));
            }
            last = base
                .checked_add(high)
                .ok_or_else(|| Error::malformed("an offset past the last element"))?;
            ends.extend(locals.iter().map(|local| base.wrapping_add(*local)));
        }
        ends.resize(n, last);
        let start = if range.start == 0 { 0 } else { ends.remove(0) };
        Ok((start, ends))
    }

    /// Where the items of each of `ranges` of elements are, sorted: what
    /// [`spans_of`](Self::spans_of) gives, from each page once, and without
    /// its checks.
    fn items_of(
        &self,
        index: &[u32],
        first: &dyn Fn(usize) -> Option<u64>,
        ranges: &[Range<u64>],
    ) -> Result<Vec<Range<u64>>> {
        // With the element before each: its items end where theirs start.
        let pages = ranges.iter().map(|r| r.start.saturating_sub(1)..r.end);
        let pages = self.segments_of(index, &pages.collect::<Vec<_>>())?;
        let end_of = |element: u64| {
            let at = pages.partition_point(|page| page.start <= element);
            let page = pages.get(at.checked_sub(1)?)?;
            let Decoded::Values(Scalars::U64(ends)) = &*page.data else {
                return None;
            };
            let at = usize::try_from(element - page.start).ok()?;
            let end = ends.get(at).or(ends.last())?;
            first(page.cluster).unwrap_or(0).checked_add(*end)
        };
        let items = |r: &Range<u64>| {
            let before = r.start.checked_sub(1).and_then(end_of);
            Some(before.unwrap_or(0)..end_of(r.end.checked_sub(1)?)?)
        };
        Ok(ranges.iter().filter_map(items).collect())
    }

    /// Of each of `ranges` of elements, sorted, where those are that hold
    /// `alternative`, among all that do: what [`picks`](Self::picks) gives,
    /// from each page once, and without its checks.
    fn held_as(
        &self,
        switch: &[u32],
        alternatives: &[u32],
        alternative: usize,
        ranges: &[Range<u64>],
    ) -> Result<Vec<Range<u64>>> {
        let m = &self.inner.model;
        let pages = self.segments_of(switch, ranges)?;
        let held = |r: &Range<u64>| {
            let mut found: Option<Range<u64>> = None;
            let from = pages.partition_point(|page| page.start <= r.start);
            let pages = pages.get(from.saturating_sub(1)..).unwrap_or_default();
            for page in pages.iter().take_while(|page| page.start < r.end) {
                let Decoded::Switch(held) = &*page.data else {
                    continue;
                };
                let field = alternatives.get(alternative)?;
                let base = m.first_in_cluster(*field, page.cluster).unwrap_or(0);
                let at = |g: u64| usize::try_from(g.saturating_sub(page.start)).ok();
                let end = at(r.end)?.min(held.len());
                for &(index, tag) in held.get(at(r.start)?..end).unwrap_or_default() {
                    if usize::try_from(tag).ok() == alternative.checked_add(1) {
                        let g = base.saturating_add(index);
                        let all = found.get_or_insert(g..g);
                        all.start = all.start.min(g);
                        all.end = all.end.max(g.saturating_add(1));
                    }
                }
            }
            found
        };
        Ok(ranges.iter().filter_map(held).collect())
    }

    /// How many items elements `range` of a collection hold. Offsets are
    /// counted from the start of the cluster.
    fn counts(&self, index: &[u32], range: &Range<u64>) -> Result<Vec<u64>> {
        let from = range.start.saturating_sub(1);
        let n = self.elements(range.end - from, size_of::<u64>())?;
        let mut counts = Vec::with_capacity(n);
        let (mut cluster, mut last) = (usize::MAX, 0);
        for part in self.offsets(index, &(from..range.end))? {
            counts.resize(part.at, 0);
            if part.cluster != cluster {
                (cluster, last) = (part.cluster, 0);
            }
            for &local in part.locals() {
                let count = u64::checked_sub(local, last)
                    .ok_or_else(|| Error::malformed("offsets go backwards"))?;
                last = local;
                counts.push(count);
            }
        }
        counts.resize(n, 0);
        if range.start > 0 {
            counts.remove(0);
        }
        Ok(counts)
    }

    /// What `target` reads over entries `range`.
    fn at(&self, target: &Target, range: Range<u64>) -> Result<Column> {
        self.inside(target.id, &target.via, range)
    }

    /// The column of field `id` over elements `range` of the outermost of
    /// `via`, what it is inside.
    fn inside(&self, id: u32, via: &[Via], range: Range<u64>) -> Result<Column> {
        let Some((outer, inner)) = via.split_first() else {
            return self.column(id, range);
        };
        match outer {
            Via::Array(n) => {
                let len = to_usize(*n)?;
                Ok(match self.inside(id, inner, times(&range, *n)?)? {
                    Column::Values(values) => Column::Fixed { len, values },
                    items => Column::Array {
                        len,
                        items: Box::new(items),
                    },
                })
            }
            Via::Variant {
                variant,
                alternative,
            } => {
                let Kind::Variant {
                    switch,
                    alternatives,
                } = self.inner.model.kind_of(*variant)
                else {
                    return Err(Error::malformed("an alternative of no variant"));
                };
                // The elements that hold it, and its value in each.
                let picks = self.picks(switch, alternatives, &range)?;
                let mut offsets = Vec::with_capacity(picks.len() + 1);
                offsets.push(0);
                let mut wanted = Vec::new();
                for pick in &picks {
                    if let Some((alt, g)) = pick
                        && alt == alternative
                    {
                        wanted.push(*g);
                    }
                    offsets.push(wanted.len());
                }
                let items = self.picked(&wanted, &|r| self.inside(id, inner, r))?;
                Ok(match items {
                    Column::Values(values) => Column::Jagged { offsets, values },
                    items => Column::List {
                        offsets,
                        items: Box::new(items),
                    },
                })
            }
            Via::Collection(collection) => {
                let Kind::Collection { index, children } = self.inner.model.kind_of(*collection)
                else {
                    return Err(Error::malformed("a member of no collection"));
                };
                // The items of each entry, and the member's value in each.
                let (start, ends) = self.spans(index, children, &range)?;
                self.spend(range.end - range.start, size_of::<usize>())?;
                let end = ends.last().copied().unwrap_or(start);
                let items = self.inside(id, inner, start..end)?;
                let offsets = offsets_of(start, &ends)?;
                Ok(match items {
                    Column::Values(values) => Column::Jagged { offsets, values },
                    items => Column::List {
                        offsets,
                        items: Box::new(items),
                    },
                })
            }
        }
    }

    /// The column of field `id` over elements `range` of its element space.
    fn column(&self, id: u32, range: Range<u64>) -> Result<Column> {
        let m = &self.inner.model;
        Ok(match m.kind_of(id) {
            Kind::Scalar { column, .. } => Column::Values(self.values_of(column, &range)?),
            Kind::Fixed { column, n, .. } => Column::Fixed {
                len: to_usize(*n)?,
                values: self.values_of(column, &times(&range, *n)?)?,
            },
            Kind::Repeated { child, n } if matches!(m.kind_of(*child), Kind::Scalar { .. }) => {
                let Column::Values(values) = self.column(*child, times(&range, *n)?)? else {
                    return Err(Error::malformed("a scalar field read as another column"));
                };
                Column::Fixed {
                    len: to_usize(*n)?,
                    values,
                }
            }
            Kind::Text { index, chars } => Column::Strings(self.strings(index, chars, &range)?),
            Kind::Collection { index, children }
                if children.len() == 1 && matches!(m.kind_of(children[0]), Kind::Scalar { .. }) =>
            {
                let (start, ends) = self.spans(index, children, &range)?;
                let end = ends.last().copied().unwrap_or(start);
                let Column::Values(values) = self.column(children[0], start..end)? else {
                    return Err(Error::malformed("a scalar field read as another column"));
                };
                let offsets = offsets_of(start, &ends)?;
                Column::Jagged { offsets, values }
            }
            Kind::Cardinality { index, wide } => {
                let counts = self.counts(index, &range)?;
                Column::Values(if *wide {
                    Scalars::U64(counts)
                } else {
                    Scalars::U32(
                        counts
                            .into_iter()
                            .map(|c| u32::try_from(c).unwrap_or(u32::MAX))
                            .collect(),
                    )
                })
            }
            Kind::Transparent { child } => self.column(*child, range)?,
            Kind::Unsupported(why) => return Err(Error::unsupported(why.clone())),
            Kind::Streamed { index, bytes } => {
                Column::Objects(self.streamed(self.type_name(id), index, bytes, &range)?)
            }
            Kind::Repeated { child, n } => Column::Array {
                len: to_usize(*n)?,
                items: Box::new(self.column(*child, times(&range, *n)?)?),
            },
            Kind::Collection { index, children } => {
                let (start, ends) = self.spans(index, children, &range)?;
                self.spend(range.end - range.start, size_of::<usize>())?;
                let end = ends.last().copied().unwrap_or(start);
                let offsets = offsets_of(start, &ends)?;
                let items = match children.as_slice() {
                    [c] => self.column(*c, start..end)?,
                    cs => self.record("", cs, start..end)?,
                };
                Column::List {
                    offsets,
                    items: Box::new(items),
                }
            }
            Kind::Record { children } => self.record(self.type_name(id), children, range)?,
            Kind::Variant {
                switch,
                alternatives,
            } => self.variants(switch, alternatives, &range)?,
        })
    }

    /// The type of a field, as the file names it.
    fn type_name(&self, id: u32) -> &str {
        self.inner
            .model
            .fields
            .get(usize::try_from(id).unwrap_or(usize::MAX))
            .map_or("", |field| field.type_name.as_str())
    }

    /// Records: a column for each sub-field; those named `:_N` are base
    /// classes.
    fn record(&self, name: &str, children: &[u32], range: Range<u64>) -> Result<Column> {
        let mut fields = Vec::with_capacity(children.len());
        for &child in children {
            let field = self
                .inner
                .model
                .fields
                .get(usize::try_from(child).unwrap_or(usize::MAX))
                .ok_or_else(|| Error::malformed("unknown field"))?;
            // Once: the columns of all the runs of entries become one.
            if self.named.borrow_mut().insert(child) {
                self.spend(1, size_of::<(String, Column)>() + field.name.len())?;
            }
            fields.push((field.name.clone(), self.column(child, range.clone())?));
        }
        if children.is_empty() {
            // Nothing read says how many there are: each counts.
            self.spend(range.end - range.start, size_of::<Value>())?;
        }
        Ok(Column::Struct {
            name: name.to_owned(),
            len: self.elements(range.end - range.start, 1)?,
            fields,
        })
    }

    /// Objects of `class` as ROOT's streamer wrote them, one for each
    /// element: decoded from the class descriptions of the file, as an
    /// object under a key is.
    fn streamed(
        &self,
        class: &str,
        index: &[u32],
        bytes: &[u32],
        range: &Range<u64>,
    ) -> Result<Vec<Value>> {
        let (start, ends) = self.spans_of(
            index,
            &|cluster| self.inner.model.first_element(bytes, cluster),
            range,
        )?;
        let end = ends.last().copied().unwrap_or(start);
        let Scalars::U8(data) = self.values_of(bytes, &(start..end))? else {
            return Err(Error::malformed("streamed bytes of another type"));
        };
        // The values first, then what the objects decode to: the decoder
        // has what is left of the read's budget, and what it took is
        // counted once it is done.
        self.spend(
            u64::try_from(ends.len()).unwrap_or(u64::MAX),
            size_of::<Value>(),
        )?;
        let set = self.file.streamer_set()?;
        let decoders = self.file.decoders();
        let mut decoder =
            streamer::Decoder::new(&set, streamer::builtin(), self.file.on_mismatch())
                .deep(self.file.deep())
                .decoders(&decoders)
                .within(self.left.get());
        let mut out = Vec::with_capacity(ends.len().min(1 << 16));
        let mut prev = start;
        for e in ends {
            let (a, b) = (to_usize(prev - start)?, to_usize(e.saturating_sub(start))?);
            let object = data.get(a..b).unwrap_or_default();
            // Each element is a buffer of its own, with its own map. No
            // object is taken as mapped at 1 in it (`RStreamerField`
            // streams the element with its class's streamer, no key's
            // `MapObject` before it): a tag 1 reads as null, said so.
            decoder.reset_map();
            let mut value =
                decoder.object(&mut crate::core::buffer::RBuffer::new(object, 0), class)?;
            value.set_source(Arc::clone(&set));
            out.push(Value::Object(Box::new(value)));
            prev = e;
        }
        self.spend(decoder.spent(), 1)?;
        self.file.add_diagnostics(decoder.into_diagnostics());
        Ok(out)
    }

    fn strings(&self, index: &[u32], chars: &[u32], range: &Range<u64>) -> Result<Strings> {
        self.spend(range.end - range.start, size_of::<String>())?;
        // The offsets point into the string's own characters column.
        let (start, ends) = self.spans_of(
            index,
            &|cluster| self.inner.model.first_element(chars, cluster),
            range,
        )?;
        let end = ends.last().copied().unwrap_or(start);
        let Scalars::U8(bytes) = self.values_of(chars, &(start..end))? else {
            return Err(Error::malformed("string characters of another type"));
        };
        let ends = ends
            .into_iter()
            .map(|e| to_usize(e.saturating_sub(start)))
            .collect::<Result<_>>()?;
        Ok(Strings::from_bytes(bytes, ends))
    }

    /// The offsets stored for elements `range` of an offset column, page by
    /// page, in order; those of elements in no page are missing.
    fn offsets(&self, index: &[u32], range: &Range<u64>) -> Result<Vec<Offsets>> {
        let mut out: Vec<Offsets> = Vec::new();
        let mut next = 0;
        for seg in self.segments(index, range)? {
            let Decoded::Values(Scalars::U64(values)) = &*seg.data else {
                return Err(Error::malformed("an offset column of another type"));
            };
            let end = seg.start + u64::try_from(values.len()).unwrap_or(0);
            let (lo, hi) = (seg.start.max(range.start), end.min(range.end));
            if lo >= hi {
                continue;
            }
            let at = to_usize(lo - range.start)?;
            if at < next {
                return Err(Error::malformed("offset pages out of order"));
            }
            next = to_usize(hi - range.start)?;
            out.push(Offsets {
                at,
                cluster: seg.cluster,
                wanted: to_usize(lo - seg.start)?..to_usize(hi - seg.start)?,
                data: seg.data,
            });
        }
        Ok(out)
    }

    /// Variants: which alternative each element holds, and each alternative's
    /// elements, in the order they are picked.
    fn variants(&self, switch: &[u32], alternatives: &[u32], range: &Range<u64>) -> Result<Column> {
        let picks = self.picks(switch, alternatives, range)?;
        let tags = picks
            .iter()
            .map(|pick| pick.map_or(0, |(alt, _)| u32::try_from(alt + 1).unwrap_or(0)))
            .collect();
        let mut columns = Vec::with_capacity(alternatives.len());
        for (alt, &field) in alternatives.iter().enumerate() {
            let wanted: Vec<u64> = picks
                .iter()
                .filter_map(|p| p.filter(|(a, _)| *a == alt).map(|(_, g)| g))
                .collect();
            columns.push(self.picked(&wanted, &|r| self.column(field, r))?);
        }
        Ok(Column::Union {
            tags,
            alternatives: columns,
        })
    }

    /// The elements `wanted` of a column `read` gives over a range of
    /// them: those of a range, or picked from one.
    fn picked(
        &self,
        wanted: &[u64],
        read: &dyn Fn(Range<u64>) -> Result<Column>,
    ) -> Result<Column> {
        let (Some(&lo), Some(&hi)) = (wanted.iter().min(), wanted.iter().max()) else {
            return read(0..0);
        };
        let column = read(lo..hi + 1)?;
        // What a writer gives: each element picked once, in order.
        if wanted.iter().copied().eq(lo..=hi) {
            return Ok(column);
        }
        let picked = wanted
            .iter()
            .map(|g| to_usize(g - lo))
            .collect::<Result<Vec<_>>>()?;
        column.gather(&picked, &|bytes| self.spend(bytes as u64, 1))
    }

    /// Which alternative each element of `range` holds, and where its value
    /// is among that alternative's elements; none for an empty variant.
    fn picks(
        &self,
        switch: &[u32],
        alternatives: &[u32],
        range: &Range<u64>,
    ) -> Result<Vec<Option<(usize, u64)>>> {
        let m = &self.inner.model;
        let n = self.elements(range.end - range.start, size_of::<Option<(usize, u64)>>())?;
        self.spend(range.end - range.start, size_of::<Option<(usize, u64)>>())?;
        // (element, alternative, global index)
        let mut picks: Vec<Option<(usize, u64)>> = vec![None; n];
        for seg in self.segments(switch, range)? {
            let Decoded::Switch(v) = &*seg.data else {
                return Err(Error::malformed("a variant without a switch column"));
            };
            for (k, &(index, tag)) in v.iter().enumerate() {
                let g = seg.start + u64::try_from(k).unwrap_or(0);
                if g < range.start || g >= range.end || tag == 0 {
                    continue;
                }
                let alt = usize::try_from(tag - 1).unwrap_or(usize::MAX);
                let Some(&field) = alternatives.get(alt) else {
                    return Err(Error::malformed(format!(
                        "variant tag {tag} of {} alternatives",
                        alternatives.len()
                    )));
                };
                let base = m.first_in_cluster(field, seg.cluster).unwrap_or(0);
                if let Some(slot) = picks.get_mut(to_usize(g - range.start)?) {
                    let g = base
                        .checked_add(index)
                        .filter(|&g| g < u64::MAX)
                        .ok_or_else(|| Error::malformed("a variant index past the last element"))?;
                    *slot = Some((alt, g));
                }
            }
        }
        Ok(picks)
    }
}

/// What a page needs before its values are had: nothing, kept from the
/// last read; or decoding, from its bytes.
enum PageWork {
    Kept(Arc<Decoded>),
    Decode {
        bytes: bytes::Bytes,
        rec: ColumnRecord,
        expected: u64,
    },
}

/// A page's values: kept from the last read, or decoded from its bytes;
/// what is wrong with it, at its offset.
fn decode_page(page: &format::Page, work: &PageWork) -> Result<Arc<Decoded>> {
    decode_page_at(page, work)
        .map_err(|e| e.with_context(Context::Offset(FileOffset::new(page.locator.offset))))
}

fn decode_page_at(page: &format::Page, work: &PageWork) -> Result<Arc<Decoded>> {
    match work {
        PageWork::Kept(data) => Ok(Arc::clone(data)),
        PageWork::Decode {
            bytes,
            rec,
            expected,
        } => {
            let n = to_usize(page.elements)?;
            let payload = page_payload(bytes, page.locator.nbytes, page.checksum)?;
            let raw = unpacked(payload, *expected, page.checksum)?;
            Ok(Arc::new(pages::decode(
                rec.kind, rec.bits, rec.range, &raw, n,
            )?))
        }
    }
}

/// A page's bytes, decompressed if they are fewer than `expected`. A page
/// whose checksum was checked skips zlib's Adler-32.
fn unpacked(payload: &[u8], expected: u64, checksum: bool) -> Result<std::borrow::Cow<'_, [u8]>> {
    if u64::try_from(payload.len()).unwrap_or(u64::MAX) >= expected {
        return Ok(std::borrow::Cow::Borrowed(payload));
    }
    let n = to_usize(expected)?;
    Ok(std::borrow::Cow::Owned(if checksum && crate::CHECKSUMS {
        compress::decompress_verified(payload, n)?
    } else {
        compress::decompress(payload, n)?
    }))
}

/// The payload of a page, with its checksum (when it has one) checked:
/// an XXH3-64 of the stored bytes, right after the bytes the locator counts
/// (as ROOT writes it).
fn page_payload(bytes: &[u8], nbytes: u64, checksum: bool) -> Result<&[u8]> {
    let n = to_usize(nbytes)?;
    let payload = bytes
        .get(..n)
        .ok_or_else(|| Error::unexpected_eof("a page is cut short"))?;
    if checksum {
        let stored = bytes
            .get(n..n + 8)
            .and_then(|s| <[u8; 8]>::try_from(s).ok())
            .ok_or_else(|| Error::unexpected_eof("a page checksum is cut short"))?;
        if crate::CHECKSUMS && u64::from_le_bytes(stored) != xxhash_rust::xxh3::xxh3_64(payload) {
            return Err(Error::malformed("RNTuple page checksum mismatch"));
        }
    }
    Ok(payload)
}

/// A field of an `RNTuple`.
#[derive(Copy, Clone)]
pub struct Field<'a> {
    ntuple: &'a RNTuple,
    id: u32,
}

/// Its name, and the type to ask for to read it.
impl fmt::Display for Field<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path(), self.reads_as())
    }
}

impl Field<'_> {
    /// The type to ask [`RNTuple::column`] for to read it by its
    /// [path](Self::path) (`Jagged<f32>` for a number inside a collection
    /// or a variant), or why it cannot be read.
    pub fn reads_as(&self) -> String {
        let path = self.path();
        match self
            .ntuple
            .target(&path)
            .and_then(|t| self.ntuple.interpretation_at(&t))
        {
            Ok(i) => i.to_string(),
            Err(why) => format!("({why})"),
        }
    }

    /// Its path from the top of the `RNTuple`, as reads take it
    /// (`"muons._0.pt"`).
    pub fn path(&self) -> String {
        let fields = &self.ntuple.inner.model.fields;
        let mut names = Vec::new();
        let mut id = self.id;
        while let Some(record) = fields.get(usize::try_from(id).unwrap_or(usize::MAX)) {
            names.push(record.name.as_str());
            // Fields nest to a depth that is checked when it is opened.
            if record.parent == id || names.len() > MAX_DEPTH {
                break;
            }
            id = record.parent;
        }
        names.reverse();
        names.join(".")
    }
}

impl fmt::Debug for Field<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Field")
            .field("name", &self.name())
            .field("type", &self.type_name())
            .finish()
    }
}

impl<'a> Field<'a> {
    fn record(&self) -> Option<&'a FieldRecord> {
        self.ntuple
            .inner
            .model
            .fields
            .get(usize::try_from(self.id).ok()?)
    }

    /// The field's name.
    pub fn name(&self) -> &'a str {
        self.record().map_or("", |r| r.name.as_str())
    }

    /// The C++ type name (`std::vector<float>`, …).
    pub fn type_name(&self) -> &'a str {
        self.record().map_or("", |r| r.type_name.as_str())
    }

    /// The field's description.
    pub fn description(&self) -> &'a str {
        self.record().map_or("", |r| r.description.as_str())
    }

    /// The sub-fields.
    pub fn fields(&self) -> Vec<Field<'a>> {
        self.ntuple
            .inner
            .model
            .children
            .get(usize::try_from(self.id).unwrap_or(usize::MAX))
            .map(|c| {
                c.iter()
                    .map(|&id| Field {
                        ntuple: self.ntuple,
                        id,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What an element of the field holds, as the type of a
    /// [row](crate::Row)'s field, to any depth.
    ///
    /// # Errors
    ///
    /// `Unsupported` for fields this version cannot read, saying why.
    pub fn field_type(&self) -> Result<FieldType> {
        let model = &self.ntuple.inner.model;
        model.interpretation(self.id)?;
        Ok(model.field_type(self.id))
    }
}

/// The envelopes, for the fuzz targets.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_envelopes(data: &[u8]) {
    let _ = format::Anchor::decode(data);
    let checksum = format::Header::decode(data).map_or(0, |h| h.checksum);
    let _ = format::Footer::decode(data, checksum);
    let _ = format::page_list(data, checksum);
}

/// A record of many members, each with a column.
#[cfg(feature = "_fuzz")]
fn fuzz_record(c: &mut crate::__fuzz::Choices<'_>) -> (Vec<FieldRecord>, Vec<ColumnRecord>) {
    let members = c.one_of(&[2_u32, 40, 200]);
    let fields = (0..=members).map(|i| FieldRecord {
        parent: 0,
        role: if i == 0 { RECORD } else { LEAF },
        name: format!("f{i}"),
        type_name: "T".to_owned(),
        type_alias: String::new(),
        description: String::new(),
        repetitive: false,
        repetition: 0,
        source: None,
        type_version: 0,
        checksum: None,
    });
    let columns = (1..=members).map(|field| ColumnRecord {
        kind: 0x0C,
        bits: 32,
        field,
        representation: 0,
        first_element: 0,
        range: None,
    });
    (fields.collect(), columns.collect())
}

/// Generated fields and columns.
#[cfg(feature = "_fuzz")]
fn fuzz_schema(c: &mut crate::__fuzz::Choices<'_>) -> (Vec<FieldRecord>, Vec<ColumnRecord>) {
    if c.below(8) == 0 {
        return fuzz_record(c);
    }
    let chain = c.below(16) == 0;
    let n = if chain {
        c.one_of(&[200, 300, 20_000])
    } else {
        1 + c.below(16)
    };
    let fields: Vec<FieldRecord> = (0..n)
        .map(|i| {
            let parent = match (chain, c.below(8)) {
                (true, _) => i.saturating_sub(1),
                (_, 0) => c.below(n + 1), // anywhere, itself and loops included
                (_, 1..4) => i,
                _ => c.below(i + 1),
            };
            let mut field = FieldRecord {
                parent: u32::try_from(parent).unwrap_or(0),
                role: c.one_of(&[LEAF, LEAF, COLLECTION, COLLECTION, RECORD, VARIANT, 9]),
                name: format!("f{i}{}", "n".repeat(c.one_of(&[0, 0, 0, 5000]))),
                type_name: c
                    .one_of(&[
                        "float",
                        "double",
                        "T",
                        "ROOT::RNTupleCardinality<std::uint64_t>",
                    ])
                    .to_owned(),
                type_alias: String::new(),
                description: String::new(),
                repetitive: false,
                repetition: c.one_of(&[0, 0, 0, 0, 1, 3, 1000, 1 << 33]),
                source: None,
                type_version: 0,
                checksum: None,
            };
            field.repetitive = field.repetition != 0;
            field
        })
        .collect();
    let columns: Vec<ColumnRecord> = (0..c.below(24))
        .map(|i| {
            let kind = match c.below(3) {
                0 => c.one_of(&[0x00, 0x0F, 0x0F, 0x0C, 0x10]), // bits, offsets, floats, switch
                _ => u16::from(c.byte()) % 31,
            };
            let bits = match pages::scalar_of(kind) {
                Some(Scalar::Bool) => 1,
                Some(s) if c.below(8) != 0 => u16::try_from(8 * s.size()).unwrap_or(0),
                _ => c.one_of(&[1, 8, 16, 32, 64, 96, 12]),
            };
            ColumnRecord {
                kind,
                bits,
                field: u32::try_from(if c.below(4) == 0 { c.below(n) } else { i % n }).unwrap_or(0),
                representation: c.one_of(&[0, 0, 0, 0, 1]),
                first_element: c.one_of(&[0, 0, 0, 5]),
                range: (c.below(4) == 0).then_some((0.0, 1.0)),
            }
        })
        .collect();
    (fields, columns)
}

/// A generated schema, clusters and pages, for the fuzz targets: every field
/// read, a few entries and all of them.
#[cfg(feature = "_fuzz")]
#[expect(
    clippy::too_many_lines,
    reason = "a whole RNTuple, built field by field"
)]
pub(crate) fn fuzz_nested(data: &[u8]) {
    const FILE: &[u8] = include_bytes!("../../tests/data/root_dirs.root");
    const COUNTS: [u64; 10] = [
        0,
        1,
        2,
        8,
        100,
        4096,
        1 << 17,
        1 << 20,
        1 << 40,
        u64::MAX >> 8,
    ];
    let mut c = crate::__fuzz::Choices(data);
    let (fields, columns) = fuzz_schema(&mut c);
    // Pages anywhere in the file and what follows it, as often as they like.
    let mut bytes = FILE.to_vec();
    let start = bytes.len();
    let patterns: [&[u8]; 4] = [&[0], &[1, 0, 0, 0, 0, 0, 0, 0], &[0xFF], &[2, 0, 0, 0]];
    for p in patterns {
        bytes.extend(p.iter().cycle().take(1 << 14));
    }
    // Offsets, each a thousand items after the one before.
    bytes.extend((0..1_u64 << 11).flat_map(|k| (1000 * k).to_le_bytes()));
    let mut first = 0_u64;
    let clusters: Vec<Cluster> = (0..=c.below(3))
        .map(|_| {
            let entries = c.one_of(&COUNTS);
            let cluster = Cluster {
                at: 0,
                first_entry: first,
                entries,
                columns: columns
                    .iter()
                    .map(|column| format::ColumnPages {
                        at: 0,
                        pages: (0..c.one_of(&[0, 1, 1, 2, 40]))
                            .map(|_| {
                                let nbytes = c.one_of(&[0, 1, 64, 1 << 10, 1 << 14, 1 << 14]);
                                // As many elements as fit, or any number.
                                let fit = 8 * nbytes / u64::from(column.bits.max(1));
                                let elements = match c.below(4) {
                                    0 => c.one_of(&COUNTS),
                                    _ => fit,
                                };
                                let at = u64::try_from(start + (c.below(5) << 14)).unwrap_or(0);
                                format::Page {
                                    elements,
                                    checksum: false,
                                    locator: format::Locator::new(at, nbytes),
                                }
                            })
                            .collect(),
                        first_element: (c.below(8) != 0).then(|| c.one_of(&COUNTS)),
                    })
                    .collect(),
            };
            first = first.saturating_add(entries);
            cluster
        })
        .collect();
    let limits = crate::ReadLimits::untrusted().max_object_bytes(1 << 20);
    let options = crate::ReadOptions::default().limits(limits);
    let Ok(file) = File::from_source(bytes, options) else {
        return;
    };
    let schema = format::Schema {
        fields,
        columns,
        aliases: Vec::new(),
    };
    let ntuple = RNTuple {
        kept: None,
        file,
        inner: Arc::new(Inner {
            path: "nt".to_owned(),
            name: "nt".to_owned(),
            description: String::new(),
            writer: String::new(),
            version: [1, 0, 0, 0],
            entries: first,
            clusters: clusters
                .iter()
                .map(|c| c.first_entry..c.first_entry + c.entries)
                .collect(),
            model: Model::new(schema, clusters),
            max_key_size: 0,
            attribute_sets: Ok(Vec::new()),
        }),
    };
    let names: Vec<String> = ntuple
        .fields()
        .iter()
        .map(|f| f.name().to_owned())
        .collect();
    for name in names {
        let some = ntuple.len().min(64);
        for read in [ntuple.read(&name, 0..some), ntuple.read(&name, ..)] {
            if let Ok(Column::Objects(values)) = read {
                let takes: usize = values.iter().map(|v| streamer::weight(v).bytes).sum();
                let most = usize::try_from(ntuple.file.read_budget()).unwrap_or(0);
                assert!(takes <= most + (1 << 16), "{name} took {takes} bytes");
            }
        }
    }
}

/// One page, for the fuzz targets.
#[cfg(feature = "_fuzz")]
pub(crate) fn fuzz_page(column: u16, bits: u16, range: Option<(f64, f64)>, raw: &[u8], n: usize) {
    let _ = pages::decode(column, bits, range, raw, n);
}

#[cfg(test)]
mod tests {
    use super::format::{COLLECTION, ColumnRecord, LEAF, RECORD, Schema, VARIANT};
    use super::*;
    use crate::ReadOptions;
    use crate::core::error::ErrorKind;

    /// Only a page with its own checksum skips zlib's.
    #[test]
    fn pages_without_checksums_keep_zlib_s() {
        let data = vec![7u8; 1000];
        let mut c = compress::compress(crate::Compression::zlib::<1>(), &data)
            .expect("ok")
            .expect("compressible");
        *c.last_mut().expect("trailer") ^= 0xFF;
        assert!(unpacked(&c, 1000, false).is_err());
        assert_eq!(*unpacked(&c, 1000, true).expect("its XXH3"), data[..]);
    }

    #[test]
    fn offsets_start_at_the_first_item() {
        assert_eq!(offsets_of(0, &[]).expect("none"), [0]);
        assert_eq!(
            offsets_of(5, &[5, 7, 7, 12]).expect("some"),
            [0, 0, 2, 2, 7]
        );
    }

    fn field(parent: u32, role: u16, repetition: u64) -> FieldRecord {
        FieldRecord {
            parent,
            role,
            name: "f".to_owned(),
            type_name: "T".to_owned(),
            type_alias: String::new(),
            description: String::new(),
            repetitive: repetition > 0,
            repetition,
            source: None,
            type_version: 0,
            checksum: None,
        }
    }

    fn column(field: u32, kind: u16) -> ColumnRecord {
        ColumnRecord {
            kind,
            bits: 32,
            field,
            representation: 0,
            first_element: 0,
            range: None,
        }
    }

    fn model(fields: Vec<FieldRecord>, columns: Vec<ColumnRecord>) -> Model {
        let schema = Schema {
            fields,
            columns,
            aliases: Vec::new(),
        };
        Model::new(schema, Vec::new())
    }

    /// A read counts what it decodes to: pages, values, members and the
    /// values variants share.
    #[test]
    fn reads_stay_within_their_budget() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_types.root"
        );
        let nt = File::open(path, ReadOptions::new())
            .expect("open")
            .rntuple("nt")
            .expect("nt");
        let mut read = 0;
        for field in nt.fields() {
            if field.field_type().is_err() {
                continue;
            }
            let within = |left: u64| {
                let reading = Reading::new(&nt, left);
                let out = reading.column(field.id, 0..nt.len());
                out.map(|_| left - reading.left.get())
            };
            let takes = within(u64::MAX).expect("read");
            assert!(takes > 0, "{}", field.name());
            assert_eq!(within(takes).expect("enough"), takes);
            let e = within(takes - 1).expect_err("one byte short");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{}: {e}", field.name());
            read += 1;
        }
        assert!(read > 10, "{read} fields");
    }

    /// Entries read one by one, in the runs of one read, count for no more
    /// than all of them together: the offset where a list of one ends and
    /// that of the next starts is read for both, and counted once.
    #[test]
    fn entries_apart_count_as_together() {
        let mut nested = 0;
        for name in ["root_ntuple_types", "root_ntuple_soa", "root_ntuple_std"] {
            let path = format!("{}/tests/data/{name}.root", env!("CARGO_MANIFEST_DIR"));
            let file = File::open(path, ReadOptions::new()).expect("open");
            let root = file.root();
            let mut keys = root.keys().map(|k| k.name().to_owned());
            let nt = keys.find_map(|k| file.rntuple(&k).ok());
            let nt = nt.expect("an RNTuple");
            for field in nt.fields() {
                if field.field_type().is_err() {
                    continue;
                }
                let takes = |runs: Vec<Range<u64>>| {
                    let reading = Reading::new(&nt, u64::MAX);
                    for run in runs {
                        reading.column(field.id, run).expect("read");
                    }
                    u64::MAX - reading.left.get()
                };
                let whole = takes(core::iter::once(0..nt.len()).collect());
                let apart = takes((0..nt.len()).map(|i| i..i + 1).collect());
                assert!(apart <= whole, "{name} {}: {apart}, {whole}", field.name());
                nested += usize::from(field.type_name().starts_with("std::vector<std::vector"));
            }
        }
        assert!(nested > 0, "no list of lists");
    }

    /// The offsets read to say what to fetch, of every level of collections,
    /// take from the budget of one read; past it nothing more is planned.
    #[test]
    fn plans_are_within_the_budget_of_one_read() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_types.root"
        );
        let file = File::open(path, ReadOptions::new()).expect("open");
        let nt = file.root().keys().find_map(|k| file.rntuple(k.name()).ok());
        let nt = nt.expect("an RNTuple");
        let fields = nt.fields();
        let nested = |f: &&Field<'_>| f.type_name().starts_with("std::vector<std::vector");
        let field = fields.iter().find(nested).expect("a list of lists");
        let target = nt.target(field.name()).expect("target");
        let left = |levels| {
            let needs = nt.needs(&target, core::slice::from_ref(&(0..nt.len())), levels);
            assert_eq!(needs.reached, levels > 0);
            needs.reading.left.get()
        };
        assert_eq!(left(0), file.read_budget());
        assert!(left(1) < left(0));
        assert!(left(2) < left(1));
    }

    /// What a read counts, to the byte: columns and their names, strings,
    /// variants, records of nothing, elements in no page, and pages whole.
    #[test]
    fn what_is_read_is_counted() {
        let named = |name: &str, type_name: &str, parent: u32, role: u16| FieldRecord {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            ..field(parent, role, 0)
        };
        let fields = vec![
            named("record", "Rec", 0, RECORD),
            named("a", "float", 0, LEAF),
            named("bcd", "float", 0, LEAF),
            named("text", "std::string", 3, LEAF),
            named("variant", "V", 4, VARIANT),
            named("x", "float", 4, LEAF),
            named("late", "float", 6, LEAF),
            named("empty", "Nothing", 7, RECORD),
        ];
        // Columns: the members, the text's offsets and characters, the
        // variant's switch and its alternative, one whose only page holds
        // elements 4 to 6.
        let columns = vec![
            column(1, 0x0C),
            column(2, 0x0C),
            column(3, 0x0F),
            column(3, 0x02),
            column(4, 0x10),
            column(5, 0x0C),
            column(6, 0x0C),
        ];
        let no_pages = format::ColumnPages {
            at: 0,
            pages: Vec::new(),
            first_element: None,
        };
        let mut pages = vec![no_pages; 6];
        pages.push(format::ColumnPages {
            at: 0,
            pages: vec![format::Page {
                elements: 3,
                checksum: false,
                locator: format::Locator::new(0, 12),
            }],
            first_element: Some(4),
        });
        let cluster = Cluster {
            at: 0,
            first_entry: 0,
            entries: 10,
            columns: pages,
        };
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root");
        let schema = Schema {
            fields,
            columns,
            aliases: Vec::new(),
        };
        let ntuple = RNTuple {
            kept: None,
            file: File::open(path, ReadOptions::new()).expect("open"),
            inner: Arc::new(Inner {
                path: "nt".to_owned(),
                name: "nt".to_owned(),
                description: String::new(),
                writer: String::new(),
                version: [1, 0, 0, 0],
                entries: 10,
                clusters: core::iter::once(0..10).collect(),
                model: Model::new(schema, vec![cluster]),
                max_key_size: 0,
                attribute_sets: Ok(Vec::new()),
            }),
        };
        let counted = |name: &str, range: Range<u64>| {
            let reading = Reading::new(&ntuple, u64::MAX);
            let id = ntuple.find_field(name).expect(name).id;
            reading.column(id, range).expect(name);
            usize::try_from(u64::MAX - reading.left.get()).expect("small")
        };
        let member = size_of::<(String, Column)>();
        // Three of ten elements: their number counts, not where they are.
        let record = (member + 1) + (member + 3) + 3 * (4 + 4);
        assert_eq!(counted("record", 2..5), record);
        // In two runs too: the sub-fields' columns count once a read.
        let reading = Reading::new(&ntuple, u64::MAX);
        let id = ntuple.find_field("record").expect("record").id;
        for run in [2..3, 4..6] {
            reading.column(id, run).expect("record");
        }
        assert_eq!(
            u64::MAX - reading.left.get(),
            u64::try_from(record).expect("small")
        );
        assert_eq!(counted("empty", 2..5), 3 * size_of::<Value>());
        assert_eq!(counted("text", 2..5), 3 * size_of::<String>());
        let pick = size_of::<Option<(usize, u64)>>();
        assert_eq!(counted("variant", 2..5), 3 * pick);
        assert_eq!(counted("record.a", 2..5), 3 * 4);
        // Three before the page, the page whole, two after it.
        assert_eq!(counted("late", 1..9), 4 * 3 + 4 * 3 + 4 * 2);
        assert_eq!(counted("late", 5..6), 4 * 3);
        assert_eq!(counted("late", 8..9), 4);
    }

    /// Offsets of collections of fixed arrays count arrays, where the items'
    /// column counts numbers: a bitset's own, or a nested array's.
    #[test]
    fn first_items_are_counted_in_items() {
        let fields = vec![
            field(0, COLLECTION, 0),
            field(0, LEAF, 4),
            field(2, COLLECTION, 0),
            field(2, LEAF, 3),
            field(3, LEAF, 4),
        ];
        // A vector of bitsets, and one of arrays of three bitsets.
        let columns = vec![
            column(0, 0x0F),
            column(1, 0x00),
            column(2, 0x0F),
            column(4, 0x00),
        ];
        let m = model(fields, columns);
        assert_eq!(m.principal_per_element(1, 0), Some((&vec![1], 4)));
        assert_eq!(m.principal_per_element(3, 0), Some((&vec![3], 12)));
        // A collection's own column has an element for each collection.
        assert_eq!(m.principal_per_element(0, 0), Some((&vec![0], 1)));
    }

    /// The fields read recursively: ones nested too deep are refused before
    /// the recursion runs out of stack.
    #[test]
    fn fields_nested_too_deep_are_unsupported() {
        let chain = |n: u32, role: u16| {
            let fields = (0..n).map(|i| field(i.saturating_sub(1), role, 0));
            model(fields.collect(), vec![column(n - 1, 0x14)])
        };
        for role in [LEAF, RECORD, COLLECTION] {
            let m = chain(50_000, role);
            let deep = MAX_DEPTH + 1;
            assert!(matches!(m.kinds[deep], Kind::Unsupported(_)), "{role}");
            assert!(!matches!(m.kinds[0], Kind::Unsupported(ref w) if w.contains("deep")));
            assert!(m.principal_per_element(0, 0).is_none(), "{role}");
        }
        let e = chain(50_000, LEAF).interpretation(0).expect_err("too deep");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        // As deep as allowed.
        let depth = u32::try_from(MAX_DEPTH).expect("small") + 1;
        let m = chain(depth, LEAF);
        assert!(m.interpretation(0).is_ok(), "{:?}", m.interpretation(0));
        assert_eq!(m.principal_per_element(0, 0), Some((&vec![0], 1)));
        let e = chain(depth + 1, LEAF).interpretation(0);
        assert_eq!(e.expect_err("one deeper").kind(), ErrorKind::Unsupported);
    }

    /// The footer of an `RNTuple` ROOT 6.42 merged from parts whose items took
    /// other column representations (`tests/cross/root_ntuple_flagged.C`)
    /// sets feature flag 0, which reads.
    #[test]
    fn merged_parts_set_feature_flag_zero() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_flagged.root"
        );
        let file = File::open(path, ReadOptions::new()).expect("open");
        let anchor = file.root().read_raw("nt").expect("anchor");
        let meta = metadata(&file, &anchor).expect("metadata");
        assert_eq!(meta.footer.flags, 1);
    }

    /// An attribute set's anchor as large as the read limit is read (here
    /// found malformed, its length made up); one byte larger is refused, by
    /// the set and when the blobs of the `RNTuple` are listed.
    #[test]
    fn attribute_anchors_larger_than_the_limit_are_refused() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/root_ntuple_attributes.root"
        );
        let limit = 1 << 20;
        let file = File::open(
            path,
            ReadOptions::default().limits(crate::ReadLimits::new().max_object_bytes(limit)),
        )
        .expect("open");
        let anchor = file.root().read_raw("nt").expect("anchor");
        let len = |n: u64| u32::try_from(n).expect("small");
        for (n, said) in [
            (limit, "truncated compression block"),
            (limit + 1, "an attribute anchor of 1048577 bytes"),
        ] {
            let mut meta = metadata(&file, &anchor).expect("metadata");
            meta.footer.attribute_sets[0].anchor_len = len(n);
            let e = meta
                .blob_offsets(&file, &mut Allowance::unbounded())
                .expect_err("made up");
            assert_eq!(e.to_string(), said, "{n}");
            let mut nt = file.rntuple("nt").expect("nt");
            let inner = Arc::get_mut(&mut nt.inner).expect("one");
            inner.attribute_sets.as_mut().expect("sets")[0].anchor_len = len(n);
            let e = nt.attributes("runs").expect_err("made up");
            assert_eq!(e.to_string(), said, "{n}");
        }
    }

    /// The blobs of an `RNTuple` whose pages are in several keys start at
    /// the data of every `RBlob` key of the file, each once: the keys after
    /// the first of a page are found through the offsets it ends with.
    #[test]
    fn blob_offsets_are_the_data_of_every_blob_key() {
        use crate::core::walk::{Step, walk};
        let dir = std::env::temp_dir().join(format!("rhizoid-nt-blobs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("blobs.root");
        let f = crate::FileWriter::create(&path, crate::WriteOptions::new()).expect("create");
        let options = RNTupleOptions::new()
            .column_names(["x"])
            .compression(crate::Compression::NONE)
            .page_bytes(4096)
            .max_key_size(1024);
        let mut w = f.rntuple::<(Vec<f32>,)>("nt", options).expect("rntuple");
        w.fill(&(vec![0.5; 1024],)).expect("fill");
        w.finish().expect("finish");
        f.finish().expect("close");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        let anchor = file.root().read_raw("nt").expect("anchor");
        let mut offsets = metadata(&file, &anchor)
            .expect("metadata")
            .blob_offsets(&file, &mut Allowance::unbounded())
            .expect("offsets");
        offsets.sort_unstable();
        let h = file.header();
        let mut keys = Vec::new();
        walk(file.source(), h.begin(), h.end(), &[], &mut |step| {
            if let Step::Record(k) = step
                && k.class_name == "RBlob"
            {
                keys.push(k.seek_key.get() + u64::from(k.key_len));
            }
            Ok(())
        })
        .expect("walk");
        std::fs::remove_dir_all(&dir).ok();
        // A page of 4104 bytes is in five keys of 1024.
        assert!(keys.len() > 5, "{keys:?}");
        assert_eq!(offsets, keys);
    }

    /// A blob in several keys larger than its file is refused before any
    /// of it is read.
    #[test]
    fn blobs_larger_than_their_file_are_refused() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_ntuple.root");
        let file = File::open(path, ReadOptions::new()).expect("open");
        let e = read_blob(&file, 0, file.len() + 1, 1024).expect_err("too large");
        assert_eq!(e.to_string(), "an RNTuple blob larger than its file");
    }

    /// A field's path names at most one more field than may nest: past
    /// that depth fields are listed, not read.
    #[test]
    fn paths_of_fields_nested_too_deep_stop() {
        let n = u32::try_from(MAX_DEPTH).expect("small") + 5;
        let fields = (0..n).map(|i| field(i.saturating_sub(1), LEAF, 0));
        let ntuple = RNTuple {
            kept: None,
            file: File::open(
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root"),
                ReadOptions::new(),
            )
            .expect("open"),
            inner: Arc::new(Inner {
                path: "nt".to_owned(),
                name: "nt".to_owned(),
                description: String::new(),
                writer: String::new(),
                version: [1, 0, 0, 0],
                entries: 0,
                clusters: Vec::new(),
                model: model(fields.collect(), Vec::new()),
                max_key_size: 0,
                attribute_sets: Ok(Vec::new()),
            }),
        };
        let path = |id: u32| {
            Field {
                ntuple: &ntuple,
                id,
            }
            .path()
        };
        assert_eq!(path(2), "f.f.f");
        let deep = u32::try_from(MAX_DEPTH).expect("small");
        assert_eq!(path(deep - 1).split('.').count(), MAX_DEPTH);
        assert_eq!(path(deep).split('.').count(), MAX_DEPTH + 1);
        assert_eq!(path(n - 1).split('.').count(), MAX_DEPTH + 1);
    }

    /// Fields without the columns or sub-fields their role needs are named
    /// in the error, and do not stop the others from reading.
    #[test]
    fn incomplete_fields_are_unsupported() {
        let m = model(
            vec![
                field(0, LEAF, 0),
                field(1, LEAF, 3),
                field(2, COLLECTION, 0),
                field(3, VARIANT, 0),
                field(4, 99, 0),
                field(5, LEAF, 0),
                field(6, LEAF, 2),
                field(7, LEAF, 0),
            ],
            vec![
                column(5, 0x7777),
                column(6, 0x7777),
                column(7, 0x14),
                column(1_000, 0x14),
            ],
        );
        for (f, why) in [
            (0, "leaf field"),
            (1, "leaf field"),
            (2, "offset column"),
            (3, "switch column"),
            (4, "field role 99"),
            (5, "column type"),
            (6, "column type"),
            (8, ""),
        ] {
            match m.kind(f) {
                Kind::Unsupported(w) => assert!(w.contains(why), "{f}: {w}"),
                k => unreachable!("{f}: {k:?}"),
            }
        }
        assert!(matches!(m.kinds[7], Kind::Scalar { .. }));
        let e = m.interpretation(3).expect_err("no switch");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }

    /// An array or a bitset of no item reads neither as its item nor as a
    /// wrapper of it, whether it is flagged repetitive or, as ROOT before
    /// 6.42 stored it, only its type's name says what it is.
    #[test]
    fn arrays_of_no_item_are_refused() {
        let empty = |parent, repetitive, class: &str| FieldRecord {
            repetitive,
            name: "a".to_owned(),
            type_name: class.to_owned(),
            ..field(parent, LEAF, 0)
        };
        for (repetitive, class) in [
            (true, "std::array<float,0>"),
            (false, "std::array<float,0>"),
            (true, "std::bitset<0>"),
            (false, "std::bitset<0>"),
            (true, "T"),
        ] {
            // With a column of its own, and with a sub-field that has one.
            let m = model(
                vec![
                    empty(0, repetitive, class),
                    empty(1, repetitive, class),
                    field(1, LEAF, 0),
                ],
                vec![column(0, 0x18), column(2, 0x18)],
            );
            for f in [0, 1] {
                let e = m.interpretation(f).expect_err("an array of none");
                assert_eq!(e.kind(), ErrorKind::Unsupported);
                assert_eq!(
                    e.to_string(),
                    format!(
                        "field `a` of type `{class}` has no items, so there is nothing to read: \
                         ROOT before 6.42 wrote such fields, and RNTuple format 1.1.0.2 forbids \
                         them; read the other fields"
                    )
                );
                assert!(m.principal_per_element(f, 0).is_none(), "{class} {f}");
            }
            assert!(matches!(m.kinds[2], Kind::Scalar { .. }));
        }
        // Those that have items, and a wrapper of a number.
        for (repetition, class) in [(3, "std::array<float,3>"), (0, "std::atomic<float>")] {
            let m = model(
                vec![
                    FieldRecord {
                        type_name: class.to_owned(),
                        ..field(0, LEAF, repetition)
                    },
                    field(0, LEAF, 0),
                ],
                vec![column(1, 0x18)],
            );
            assert!(m.interpretation(0).is_ok(), "{class}");
            assert!(m.principal_per_element(0, 0).is_some(), "{class}");
        }
    }

    #[test]
    fn array_items_past_the_last_element_are_malformed() {
        assert_eq!(times(&(2..5), 3).expect("in range"), 6..15);
        assert_eq!(times(&(0..u64::MAX), 1).expect("all"), 0..u64::MAX);
        for (range, n) in [(0..u64::MAX, 2), (1 << 63..(1 << 63) + 1, 2)] {
            let e = times(&range, n).expect_err("too far");
            assert_eq!(e.kind(), ErrorKind::Malformed);
        }
    }

    fn named(name: &str, type_name: &str, parent: u32, role: u16, repetition: u64) -> FieldRecord {
        FieldRecord {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            ..field(parent, role, repetition)
        }
    }

    fn model_in(
        fields: Vec<FieldRecord>,
        columns: Vec<ColumnRecord>,
        clusters: Vec<Cluster>,
    ) -> Model {
        let schema = Schema {
            fields,
            columns,
            aliases: Vec::new(),
        };
        Model::new(schema, clusters)
    }

    /// A column's pages in a cluster: none, from element `first` if any.
    fn no_pages(first: Option<u64>) -> format::ColumnPages {
        format::ColumnPages {
            at: 0,
            pages: Vec::new(),
            first_element: first,
        }
    }

    /// A column's one page in a cluster, of `elements` elements from the
    /// first, its `nbytes` bytes at `offset` of the file.
    fn one_page(offset: u64, nbytes: u64, elements: u64) -> format::ColumnPages {
        format::ColumnPages {
            at: 0,
            pages: vec![format::Page {
                elements,
                checksum: false,
                locator: format::Locator::new(offset, nbytes),
            }],
            first_element: Some(0),
        }
    }

    fn cluster_of(entries: u64, columns: Vec<format::ColumnPages>) -> Cluster {
        Cluster {
            at: 0,
            first_entry: 0,
            entries,
            columns,
        }
    }

    /// An `RNTuple` of this model and so many entries, in one cluster,
    /// whose pages are bytes of `root_dirs.root`.
    fn ntuple_of(model: Model, entries: u64) -> RNTuple {
        RNTuple {
            kept: None,
            file: File::open(dirs_path(), ReadOptions::new()).expect("open"),
            inner: Arc::new(Inner {
                path: "nt".to_owned(),
                name: "nt".to_owned(),
                description: String::new(),
                writer: String::new(),
                version: [1, 0, 0, 0],
                entries,
                clusters: core::iter::once(0..entries)
                    .filter(|r| !r.is_empty())
                    .collect(),
                model,
                max_key_size: 0,
                attribute_sets: Ok(Vec::new()),
            }),
        }
    }

    fn dirs_path() -> &'static str {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root")
    }

    /// A page counts whole once, however many runs of entries it is read
    /// for; past as many elements as it has, those of runs that take them
    /// again count, as those of a page decoded again do.
    #[test]
    fn pages_count_once_for_all_the_runs() {
        let ntuple = ntuple_of(model(Vec::new(), Vec::new()), 0);
        let reading = Reading::new(&ntuple, 1000);
        let page = format::Page {
            elements: 10,
            checksum: false,
            locator: format::Locator::new(0, 0),
        };
        // Takes `range` of the page of ten 8-byte elements at `at`, kept
        // when there is `more`: what is left of the budget.
        let take = |at: PageAt, range: Range<u64>, more: bool| {
            let left = reading
                .spend_page(at, 10, core::slice::from_ref(&range), 8)
                .expect("within");
            let data = Arc::new(Decoded::Values(Scalars::U64(Vec::new())));
            reading.keep(page, LastPage { at, data, left }, more);
            reading.left.get()
        };
        let at = (0, 0, 20);
        assert_eq!(take(at, 0..24, true), 920);
        assert_eq!(take(at, 25..27, true), 920);
        assert_eq!(take(at, 26..30, true), 920);
        // Ten are taken: a damaged file's offsets go back to five of them.
        assert_eq!(take(at, 25..40, true), 880);
        // Another cluster's, another column's; that of the first is kept.
        assert_eq!(take((1, 0, 20), 20..21, true), 800);
        assert_eq!(take((1, 1, 20), 20..21, true), 720);
        assert_eq!(take((1, 0, 20), 21..22, true), 720);
        // Read to its end: decoded again, it counts again.
        assert_eq!(take((1, 0, 20), 22..30, false), 720);
        assert_eq!(take((1, 0, 20), 22..30, true), 640);
        assert_eq!(take((1, 0, 30), 30..31, true), 560);
        // More than is left is refused.
        reading.left.set(79);
        let e = reading.spend_page(at, 10, core::slice::from_ref(&(20..21)), 8);
        let e = e.expect_err("over");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
    }

    /// A cluster of no entry gives no batch, inside a run of entries too.
    #[test]
    fn clusters_of_no_entry_give_no_batch() {
        let mut ntuple = ntuple_of(model(Vec::new(), Vec::new()), 10);
        let inner = Arc::get_mut(&mut ntuple.inner).expect("the only one");
        inner.clusters = vec![0..5, 5..5, 5..10];
        let reader = ntuple.reader().build().expect("reader");
        assert_eq!(reader.size_hint(), (2, Some(2)));
    }

    /// A page is read for a range that has any of its elements, or an empty
    /// one inside it; not for ranges that only touch it.
    #[test]
    fn pages_meet_the_ranges_they_hold_part_of() {
        let ranges = [2..5, 5..7, 20..20, 30..40];
        for page in [0..3, 6..8, 0..100, 10..25, 39..50, 32..33] {
            assert!(meets(&ranges, &page), "{page:?}");
        }
        for page in [0..2, 7..20, 20..30, 40..50] {
            assert!(!meets(&ranges, &page), "{page:?}");
        }
        assert!(!meets(&[], &(0..9)));
    }

    /// An `RNTuple` is empty when it has no entry.
    #[test]
    fn ntuples_of_no_entry_are_empty() {
        let none = ntuple_of(model(Vec::new(), Vec::new()), 0);
        assert!(none.is_empty());
        let some = ntuple_of(model(Vec::new(), Vec::new()), 3);
        assert!(!some.is_empty());
    }

    /// A `double` field stored as 32-bit floats reads as doubles; a `float`
    /// field, and a `double` stored as doubles, as they are stored.
    #[test]
    fn doubles_stored_as_floats_read_as_doubles() {
        let m = model(
            vec![
                named("a", "double", 0, LEAF, 0),
                named("b", "float", 1, LEAF, 0),
                named("c", "double", 2, LEAF, 0),
            ],
            vec![column(0, 0x0C), column(1, 0x0C), column(2, 0x0D)],
        );
        assert_eq!(m.scalar_of(0), Some(Scalar::F64));
        assert_eq!(m.scalar_of(1), Some(Scalar::F32));
        assert_eq!(m.scalar_of(2), Some(Scalar::F64));
    }

    /// Fixed arrays of `bool` are bitsets only when their class is one; a
    /// wrapper of a number is atomic only when its class is
    /// `std::atomic`; a member named `:_N` is a base class.
    #[test]
    fn field_types_follow_their_class_names() {
        let bool_array = FieldType::Array {
            len: 3,
            item: Box::new(FieldType::Scalar(Scalar::Bool)),
        };
        let m = model(
            vec![
                named("a", "std::array<bool,3>", 0, LEAF, 3),
                named("b", "std::bitset<3>", 1, LEAF, 3),
            ],
            vec![column(0, 0x00), column(1, 0x00)],
        );
        assert_eq!(m.field_type(0), bool_array);
        assert_eq!(m.field_type(1), FieldType::Bitset(3));

        for (class, ty) in [
            ("Wrapper", FieldType::Scalar(Scalar::F32)),
            ("std::atomic<float>", FieldType::Atomic(Scalar::F32)),
        ] {
            let m = model(
                vec![
                    named("w", class, 0, LEAF, 0),
                    named("_0", "float", 0, LEAF, 0),
                ],
                vec![column(1, 0x0C)],
            );
            assert_eq!(m.field_type(0), ty, "{class}");
        }

        let m = model(
            vec![
                named("d", "Derived", 0, RECORD, 0),
                named(":_0", "Base", 0, RECORD, 0),
                named("x", "float", 1, LEAF, 0),
            ],
            vec![column(2, 0x0C)],
        );
        let base =
            FieldType::Record(Record::new("Base").member("x", FieldType::Scalar(Scalar::F32)));
        assert_eq!(
            m.field_type(0),
            FieldType::Record(Record::new("Derived").base(base))
        );
    }

    /// The column that counts a field's elements is looked for one field
    /// deeper than fields are read, and no deeper.
    #[test]
    fn principal_columns_are_looked_for_one_field_past_the_depth() {
        let chain = |n: u32| {
            let fields = (0..n).map(|i| field(i.saturating_sub(1), LEAF, 0));
            model(fields.collect(), vec![column(n - 1, 0x14)])
        };
        let deepest = u32::try_from(MAX_DEPTH).expect("small") + 2;
        assert_eq!(
            chain(deepest).principal_per_element(0, 0),
            Some((&vec![0], 1))
        );
        assert!(chain(deepest + 1).principal_per_element(0, 0).is_none());
    }

    /// The pages of a number as deep as fields are read are fetched.
    #[test]
    fn pages_of_the_deepest_fields_read_are_planned() {
        let n = u32::try_from(MAX_DEPTH).expect("small") + 1;
        let fields = (0..n)
            .map(|i| field(i.saturating_sub(1), LEAF, 0))
            .collect();
        let m = model_in(
            fields,
            vec![column(n - 1, 0x14)],
            vec![cluster_of(3, vec![one_page(0, 12, 3)])],
        );
        let last = usize::try_from(n - 1).expect("small");
        assert!(matches!(m.kinds[last], Kind::Scalar { .. }));
        let ntuple = ntuple_of(m, 3);
        let target = Target {
            id: 0,
            via: Vec::new(),
        };
        assert_eq!(
            ntuple.plan(&target, core::slice::from_ref(&(0..3))).len(),
            1
        );
    }

    /// Fields are listed as deep as [`PRINTED_DEPTH`], and no deeper.
    #[test]
    fn fields_are_printed_to_a_depth() {
        let n = u32::try_from(PRINTED_DEPTH).expect("small") + 6;
        let fields = (0..n)
            .map(|i| field(i.saturating_sub(1), LEAF, 0))
            .collect();
        let ntuple = ntuple_of(model(fields, vec![column(n - 1, 0x14)]), 0);
        let text = ntuple.to_string();
        assert!(text.starts_with("nt: 0 entries\n"), "{text}");
        // The first line, and a line for each field from depth 0.
        assert_eq!(text.lines().count(), 1 + PRINTED_DEPTH + 1, "{text}");
    }

    /// The offsets of a collection read over entries 5 to 8 count three
    /// entries, by itself and for a member read inside it.
    #[test]
    fn collections_count_the_entries_read() {
        let fields = vec![
            named("list", "std::vector<P>", 0, COLLECTION, 0),
            named("x", "float", 0, LEAF, 0),
            named("y", "float", 0, LEAF, 0),
        ];
        let columns = vec![column(0, 0x0F), column(1, 0x0C), column(2, 0x0C)];
        let pages = vec![no_pages(None), no_pages(None), no_pages(None)];
        let ntuple = ntuple_of(model_in(fields, columns, vec![cluster_of(10, pages)]), 10);
        let reading = || Reading::new(&ntuple, u64::MAX);
        let spent = |r: &Reading<'_>| usize::try_from(u64::MAX - r.left.get()).expect("small");
        let member = size_of::<(String, Column)>();
        for range in [0..3, 5..8] {
            let r = reading();
            r.column(0, range.clone()).expect("list");
            // The entries' offsets, then the names of the two members.
            assert_eq!(spent(&r), 3 * 8 + 2 * (member + 1), "{range:?}");
            let r = reading();
            r.inside(1, &[Via::Collection(0)], range.clone())
                .expect("list.x");
            assert_eq!(spent(&r), 3 * 8, "{range:?}");
        }
    }

    /// A variant's index that, added to where its alternative starts in
    /// the cluster, reaches the last number is malformed.
    #[test]
    fn variant_indices_at_the_last_number_are_malformed() {
        // A switch element of tag 1: its index is the eight bytes before.
        let bytes = std::fs::read(dirs_path()).expect("read");
        let at = bytes
            .windows(12)
            .position(|w| w[8..] == [1, 0, 0, 0])
            .expect("a tag 1");
        let index = u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight"));
        let fields = vec![
            named("v", "std::variant<float>", 0, VARIANT, 0),
            named("_0", "float", 0, LEAF, 0),
        ];
        let columns = vec![column(0, 0x10), column(1, 0x0C)];
        let pages = vec![
            one_page(u64::try_from(at).expect("small"), 12, 1),
            no_pages(Some(u64::MAX - index)),
        ];
        let ntuple = ntuple_of(model_in(fields, columns, vec![cluster_of(1, pages)]), 1);
        let reading = Reading::new(&ntuple, u64::MAX);
        let e = reading.column(0, 0..1).expect_err("past the last");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::Malformed,
                "a variant index past the last element".to_owned()
            )
        );
    }

    /// A page of `elements` elements, its `nbytes` bytes at `offset`.
    fn page_at(offset: u64, nbytes: u64, elements: u64) -> format::Page {
        format::Page {
            elements,
            checksum: false,
            locator: format::Locator::new(offset, nbytes),
        }
    }

    /// A number read over some entries fetches the pages holding them, and
    /// no page that ends where they start or starts where they end.
    #[test]
    fn the_pages_of_the_entries_read_are_planned() {
        let cluster = Cluster {
            at: 0,
            first_entry: 0,
            entries: 6,
            columns: vec![format::ColumnPages {
                at: 0,
                pages: vec![
                    page_at(100, 10, 2),
                    page_at(200, 10, 2),
                    page_at(300, 10, 2),
                ],
                first_element: Some(0),
            }],
        };
        let m = model_in(
            vec![field(0, LEAF, 0)],
            vec![column(0, 0x14)],
            vec![cluster],
        );
        let ntuple = ntuple_of(m, 6);
        let target = Target {
            id: 0,
            via: Vec::new(),
        };
        assert_eq!(
            ntuple.plan(&target, core::slice::from_ref(&(2..4))),
            vec![FileOffset::new(200)..FileOffset::new(210)]
        );
    }

    /// Inside a collection, every page of the clusters the entries touch is
    /// fetched, and none of the clusters that end where they start or start
    /// where they end.
    #[test]
    fn the_clusters_of_the_entries_read_are_planned() {
        let clusters = (0..3_u64)
            .map(|k| Cluster {
                at: 0,
                first_entry: 3 * k,
                entries: 3,
                columns: vec![format::ColumnPages {
                    at: 0,
                    pages: vec![page_at(100 * (k + 1), 10, 3)],
                    first_element: Some(3 * k),
                }],
            })
            .collect();
        let m = model_in(vec![field(0, LEAF, 0)], vec![column(0, 0x14)], clusters);
        let ntuple = ntuple_of(m, 9);
        // Read as if inside a collection: whole clusters.
        let target = Target {
            id: 0,
            via: vec![Via::Collection(0)],
        };
        assert_eq!(
            ntuple.plan(&target, core::slice::from_ref(&(3..6))),
            vec![FileOffset::new(200)..FileOffset::new(210)]
        );
    }

    /// A field's description is the one its record has.
    #[test]
    fn fields_have_their_descriptions() {
        let m = model(
            vec![FieldRecord {
                description: "the energy".to_owned(),
                ..named("e", "float", 0, LEAF, 0)
            }],
            vec![column(0, 0x0C)],
        );
        let ntuple = ntuple_of(m, 0);
        let fields = ntuple.fields();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].description(), "the energy");
    }

    /// The clusters a reader cuts batches by are the `RNTuple`'s.
    #[test]
    fn readers_see_the_clusters() {
        let ntuple = ntuple_of(model(Vec::new(), Vec::new()), 3);
        assert_eq!(Readable::clusters_(&ntuple).to_vec(), vec![0..3]);
    }

    /// An element of a variant that holds no alternative (tag 0) reads as
    /// none.
    #[test]
    fn empty_variants_hold_no_alternative() {
        let bytes = std::fs::read(dirs_path()).expect("read");
        let at = bytes
            .windows(12)
            .position(|w| w[8..] == [0, 0, 0, 0])
            .expect("a tag 0");
        let fields = vec![
            named("v", "std::variant<float>", 0, VARIANT, 0),
            named("_0", "float", 0, LEAF, 0),
        ];
        let columns = vec![column(0, 0x10), column(1, 0x0C)];
        let pages = vec![
            one_page(u64::try_from(at).expect("small"), 12, 1),
            no_pages(Some(0)),
        ];
        let ntuple = ntuple_of(model_in(fields, columns, vec![cluster_of(1, pages)]), 1);
        let reading = Reading::new(&ntuple, u64::MAX);
        let read = reading.column(0, 0..1).expect("read");
        let Column::Union { tags, .. } = &read else {
            unreachable!("not a variant: {read:?}");
        };
        assert_eq!(*tags, vec![0]);
    }
}
