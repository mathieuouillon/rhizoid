//! Reading `RNTuple`s: [`RNTuple`], [`Field`], [`FieldReader`].
//!
//! An `RNTuple` stored in a ROOT file is found by its anchor key
//! (`ROOT::RNTuple`); the anchor points at the header and footer
//! envelopes, and the footer at the page lists of its clusters.
//!
//! Fields of simple types read into the same [`Column`]s as `TTree`
//! branches (scalars, fixed arrays, `std::vector`/`RVec` of scalars,
//! strings), typed with the same [`ColumnType`]s; every other field
//! (records, nested collections, variants, tuples, …) reads as one
//! [`Value`] per entry.
//!
//! ```
//! use rhizoid_io::columnar::Jagged;
//! # let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_rntuple.root");
//! let file = rhizoid_io::File::open(path)?;
//! let ntuple = file.rntuple("events")?;
//! let x: Vec<f64> = ntuple.field::<f64>("x")?.read(..)?;
//! let jets = ntuple.field::<Jagged<f32>>("jet_pt")?.read(0..10)?;
//! assert_eq!(x.len(), usize::try_from(ntuple.len()).unwrap_or_default());
//! # Ok::<(), rhizoid_io::Error>(())
//! ```

pub(crate) mod format;
mod pages;
pub(crate) mod write;

/// The readers of an `RNTuple`, shared with trees (defined in [`tree`](crate::tree)).
pub use crate::tree::{
    EntrySelection, Projection, RNTupleReader, RNTupleReaderBuilder, RNTupleRows,
};
pub use write::{RNTupleOptions, RNTupleWriter};

use core::cell::Cell;
use core::fmt;
use core::marker::PhantomData;
use core::ops::Range;
use std::sync::Arc;

use rhizoid_source::FileOffset;

use crate::columnar::{Column, ColumnType, Interpretation, extend_array};
use crate::compress;
use crate::core::error::{Context, Error, ErrorKind, Result};
use crate::file::File;
use crate::streamer::{self, Array, DynObject, Scalar, Value};
use crate::tree::{Readable, ReaderBuilder, SyncReadable, sealed};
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
    /// column has `N` for each.
    fn principal_per_element(&self, f: u32, depth: usize) -> Option<(&Alternatives, u64)> {
        let i = usize::try_from(f).ok()?;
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
            Kind::Unsupported(why) => return Err(Error::new(ErrorKind::Unsupported, why.clone())),
        })
    }
}

/// What a path of an `RNTuple` reads: field `id`, as an entry's own value
/// or, inside the collection `via`, as the values of the entry's items.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    id: u32,
    via: Option<u32>,
}

/// An `RNTuple`: its fields and clusters. Cheap to clone; `Send + Sync`.
#[derive(Clone)]
pub struct RNTuple {
    inner: Arc<Inner>,
    file: File,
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

impl sealed::Sealed for RNTuple {}

impl Readable for RNTuple {
    fn num_entries_(&self) -> u64 {
        self.inner.entries
    }
    fn clusters_(&self) -> &[Range<u64>] {
        &self.inner.clusters
    }
    fn every_column(&self) -> Vec<String> {
        self.fields()
            .iter()
            .filter(|f| f.interpretation().is_ok())
            .map(|f| f.name().to_owned())
            .collect()
    }
    fn interpretation_of(&self, name: &str) -> Result<Interpretation> {
        let target = self.target(whole(name))?;
        let interpretation = self.interpretation_at(target)?;
        // A typed row reads such a field as values, whatever columns the
        // field would read as on its own.
        if name.starts_with(crate::tree::OBJECTS) {
            let class = self
                .inner
                .model
                .fields
                .get(usize::try_from(target.id).unwrap_or(usize::MAX))
                .map_or_else(String::new, |field| field.type_name.clone());
            return Ok(Interpretation::Objects { class });
        }
        Ok(interpretation)
    }
    fn expand(&self, name: &str) -> Result<Vec<String>> {
        self.interpretation_at(self.target(whole(name))?)?;
        Ok(vec![name.to_owned()])
    }
}

/// The class of the object a variant's entry is read as, for typed rows:
/// which alternative it holds (`index`) and its `value`.
const TAGGED: &str = "@variant";

/// An entry of a variant field: alternative `index`, holding `value`.
pub(crate) fn tagged(index: u32, value: Value) -> Value {
    Value::Object(Box::new(
        DynObject::new(TAGGED)
            .with("index", index)
            .with("value", value),
    ))
}

/// The alternative an entry of a variant field holds, and its value.
pub(crate) fn untagged(entry: &Value) -> Result<(u32, &Value)> {
    let parts = entry.as_object().and_then(|o| untagged_object(o).ok());
    match (parts, entry) {
        (Some(parts), _) => Ok(parts),
        (None, Value::Null) => Err(Error::new(
            ErrorKind::TypeMismatch,
            "a variant that holds nothing (valueless by exception)",
        )),
        (None, other) => Err(other.mismatch("an entry of a variant")),
    }
}

/// As [`untagged`], of the object an entry is.
pub(crate) fn untagged_object(entry: &DynObject) -> Result<(u32, &Value)> {
    Some(entry)
        .filter(|o| o.class() == TAGGED)
        .and_then(|o| {
            let index = o.get("index")?.as_i64()?;
            Some((u32::try_from(index).ok()?, o.get("value")?))
        })
        .ok_or_else(|| {
            Error::new(
                ErrorKind::TypeMismatch,
                format!("an object of {}, not an entry of a variant", entry.class()),
            )
        })
}

/// The field a column of a typed row names. A row field of a user class
/// asks for its column as objects, which a tree assembles from split
/// branches; here a record field reads as objects as it is.
fn whole(name: &str) -> &str {
    name.strip_prefix(crate::tree::OBJECTS).unwrap_or(name)
}

impl SyncReadable for RNTuple {
    fn read_column(&self, name: &str, runs: &[Range<u64>]) -> Result<Column> {
        let selection = EntrySelection::from_ranges(runs.iter().cloned());
        // A typed row's field of a variant needs to know which alternative
        // each entry holds.
        let typed = name.starts_with(crate::tree::OBJECTS);
        self.read_field_as(self.target(whole(name))?, &selection, typed)
    }
    fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        RNTuple::with_source(self, source)
    }
    fn plan(&self, name: &str, runs: &[Range<u64>]) -> Vec<Range<FileOffset>> {
        self.target(whole(name))
            .map(|t| RNTuple::plan(self, t, runs))
            .unwrap_or_default()
    }
    fn file_len(&self) -> u64 {
        self.file.len()
    }
}

/// One segment of decoded column data.
struct Segment {
    cluster: usize,
    start: u64,
    data: Decoded,
}

fn zeros(s: Scalar, n: usize) -> Array {
    match s {
        Scalar::Bool => Array::Bool(vec![false; n]),
        Scalar::I8 => Array::I8(vec![0; n]),
        Scalar::U8 => Array::U8(vec![0; n]),
        Scalar::I16 => Array::I16(vec![0; n]),
        Scalar::U16 => Array::U16(vec![0; n]),
        Scalar::I32 => Array::I32(vec![0; n]),
        Scalar::U32 => Array::U32(vec![0; n]),
        Scalar::I64 => Array::I64(vec![0; n]),
        Scalar::U64 => Array::U64(vec![0; n]),
        Scalar::F32 | Scalar::Float16(_) => Array::F32(vec![0.0; n]),
        _ => Array::F64(vec![0.0; n]),
    }
}

/// `a[r]` as a new array.
pub(crate) fn slice(a: &Array, r: Range<usize>) -> Array {
    macro_rules! s {
        ($($v:ident),*) => {
            match a {
                $(Array::$v(v) => Array::$v(v.get(r).unwrap_or_default().to_vec()),)*
            }
        };
    }
    s!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64)
}

/// A page of an offset column: the offsets wanted of it, counted from the
/// start of its cluster.
struct Offsets {
    /// Where they lie among the elements asked for.
    at: usize,
    cluster: usize,
    values: Vec<u64>,
    wanted: Range<usize>,
}

impl Offsets {
    fn locals(&self) -> &[u64] {
        self.values.get(self.wanted.clone()).unwrap_or_default()
    }
}

/// The elements of the `n` items of each of elements `range`.
fn times(range: &Range<u64>, n: u64) -> Result<Range<u64>> {
    match (range.start.checked_mul(n), range.end.checked_mul(n)) {
        (Some(start), Some(end)) => Ok(start..end),
        _ => Err(Error::malformed("an array past the last element")),
    }
}

fn to_usize(n: u64) -> Result<usize> {
    usize::try_from(n)
        .map_err(|_| Error::new(ErrorKind::LimitExceeded, "more elements than memory holds"))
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
    /// footer, its page lists and its pages.
    pub(crate) fn blob_offsets(&self) -> Vec<u64> {
        let mut out = vec![self.anchor.seek_header, self.anchor.seek_footer];
        out.extend(
            self.footer
                .groups
                .iter()
                .map(|g| g.page_list.locator.offset),
        );
        for cluster in &self.clusters {
            for column in &cluster.columns {
                out.extend(column.pages.iter().map(|p| p.locator.offset));
            }
        }
        out
    }
}

/// Reads the metadata of the `RNTuple` whose anchor object is `anchor_bytes`.
pub(crate) fn metadata(file: &File, anchor_bytes: &[u8]) -> Result<Metadata> {
    let anchor = format::Anchor::decode(anchor_bytes)?;
    let read = |seek: u64, nbytes: u64, len: u64| -> Result<Vec<u8>> {
        if len > file.max_object_bytes() {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!("RNTuple metadata of {len} bytes"),
            ));
        }
        let at = FileOffset::new(seek);
        let end = at
            .checked_add(nbytes)
            .ok_or_else(|| Error::malformed("RNTuple envelope position"))?;
        let raw = file.source().read_at(at..end)?;
        if nbytes == len {
            Ok(raw.to_vec())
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
    clusters.sort_by_key(|c| c.first_entry);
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
            file,
            inner: Arc::new(Inner {
                path,
                name: header.name.clone(),
                description: header.description.clone(),
                writer: header.writer.clone(),
                version: anchor.version,
                entries,
                clusters: ranges,
                model: Model::new(schema, clusters),
            }),
        })
    }

    /// The same `RNTuple`, reading through `source` (see
    /// `File::with_source`).
    pub(crate) fn with_source(&self, source: Arc<dyn ReadAt>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            file: self.file.with_source(source),
        }
    }

    /// A reader of every readable top-level field over every entry, one
    /// batch per cluster; narrow it with the builder's methods.
    pub fn reader(&self) -> RNTupleReaderBuilder {
        ReaderBuilder::new(self.clone())
    }

    /// Where a page's bytes are: its locator, and the checksum after it.
    fn page_range(&self, p: &format::Page) -> Range<FileOffset> {
        let extra = if p.checksum { 8 } else { 0 };
        let end = p
            .locator
            .offset
            .saturating_add(p.locator.nbytes)
            .saturating_add(extra)
            .min(self.file.len());
        FileOffset::new(p.locator.offset)..FileOffset::new(end.max(p.locator.offset))
    }

    /// The byte ranges reading field `id` over entries `runs` fetches: the
    /// pages holding its elements where they follow from the entries, and
    /// every page of the touched clusters below a collection or variant,
    /// whose element ranges depend on the data.
    pub(crate) fn plan(&self, target: Target, runs: &[Range<u64>]) -> Vec<Range<FileOffset>> {
        let m = &self.inner.model;
        let mut needs = Vec::new();
        match target.via.map(|c| m.kind_of(c)) {
            // A member of a collection: the collection's offsets, and the
            // member's pages in the clusters touched.
            Some(Kind::Collection { index, .. }) => {
                needs.push((index.clone(), Need::Elements(runs.to_vec()).with_previous()));
                self.plan_field(target.id, Need::Clusters, &mut needs, 0);
            }
            _ => self.plan_field(target.id, Need::Elements(runs.to_vec()), &mut needs, 0),
        }
        let touched = |c: &Cluster| {
            runs.iter()
                .any(|r| r.start < c.first_entry.saturating_add(c.entries) && r.end > c.first_entry)
        };
        let mut out = Vec::new();
        for (alts, need) in &needs {
            for cl in &m.clusters {
                if matches!(need, Need::Clusters) && !touched(cl) {
                    continue;
                }
                let Some((cp, mut start)) = alts.iter().find_map(|&col| {
                    let cp = cl.columns.get(usize::try_from(col).ok()?)?;
                    Some((cp, cp.first_element?))
                }) else {
                    continue;
                };
                for page in &cp.pages {
                    let end = start.saturating_add(page.elements);
                    let wanted = match need {
                        Need::Clusters => true,
                        Need::Elements(rs) => rs.iter().any(|r| start < r.end && end > r.start),
                    };
                    if wanted && page.elements > 0 {
                        out.push(self.page_range(page));
                    }
                    start = end;
                }
            }
        }
        out
    }

    fn plan_field(&self, id: u32, need: Need, out: &mut Vec<(Alternatives, Need)>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let d = depth + 1;
        match self.inner.model.kind_of(id) {
            Kind::Scalar { column, .. } => out.push((column.clone(), need)),
            Kind::Fixed { column, n, .. } => out.push((column.clone(), need.times(*n))),
            Kind::Repeated { child, n } => self.plan_field(*child, need.times(*n), out, d),
            Kind::Text { index, chars }
            | Kind::Streamed {
                index,
                bytes: chars,
            } => {
                out.push((index.clone(), need.with_previous()));
                out.push((chars.clone(), Need::Clusters));
            }
            Kind::Collection { index, children } => {
                out.push((index.clone(), need.with_previous()));
                for &c in children {
                    self.plan_field(c, Need::Clusters, out, d);
                }
            }
            Kind::Record { children } => {
                for &c in children {
                    self.plan_field(c, need.clone(), out, d);
                }
            }
            Kind::Variant {
                switch,
                alternatives,
            } => {
                out.push((switch.clone(), need));
                for &a in alternatives {
                    self.plan_field(a, Need::Clusters, out, d);
                }
            }
            Kind::Cardinality { index, .. } => out.push((index.clone(), need.with_previous())),
            Kind::Transparent { child } => self.plan_field(*child, need, out, d),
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
        let f = self.find_field(path).ok_or_else(|| {
            Error::new(
                ErrorKind::NotFound,
                format!("RNTuple `{}` has no field `{path}`", self.inner.path),
            )
        })?;
        Ok(f)
    }

    /// What a path reads: a field whose element is the entry, or a number
    /// inside one collection of records (`"muons._0.pt"`), which reads as
    /// the numbers of each entry's items.
    fn target(&self, path: &str) -> Result<Target> {
        let f = self.field_or_err(path)?;
        let m = &self.inner.model;
        let inside = |why: &str| {
            Error::new(
                ErrorKind::Unsupported,
                format!("`{path}` is inside {why}; read the collection instead"),
            )
        };
        let (mut id, mut via) = (f.id, None);
        loop {
            let parent = m
                .fields
                .get(usize::try_from(id).unwrap_or(usize::MAX))
                .map_or(id, |r| r.parent);
            if parent == id {
                break;
            }
            match m.kind_of(parent) {
                Kind::Record { .. } | Kind::Transparent { .. } => {}
                Kind::Collection { .. } if via.is_none() => via = Some(parent),
                Kind::Collection { .. } => return Err(inside("a collection of collections")),
                _ => return Err(inside("a collection")),
            }
            id = parent;
        }
        if via.is_some() && !matches!(m.kind_of(f.id), Kind::Scalar { .. }) {
            return Err(inside("a collection, and is not a number"));
        }
        Ok(Target { id: f.id, via })
    }

    fn interpretation_at(&self, target: Target) -> Result<Interpretation> {
        match (target.via, self.inner.model.interpretation(target.id)?) {
            (Some(_), Interpretation::Primitive(scalar)) => {
                Ok(Interpretation::Jagged { scalar, inner: 1 })
            }
            (_, i) => Ok(i),
        }
    }

    /// Opens a field for typed reading; the type is checked here, once.
    ///
    /// # Errors
    ///
    /// `NotFound`; `Unsupported` for fields this version cannot read;
    /// `TypeMismatch` if `T` does not match the field.
    pub fn field<T: ColumnType>(&self, path: &str) -> Result<FieldReader<'_, T>> {
        let target = self.target(path)?;
        let i = self.interpretation_at(target)?;
        if !T::accepts(&i) {
            return Err(Error::new(
                ErrorKind::TypeMismatch,
                format!("field `{path}` holds {i}, not {}", T::describe()),
            ));
        }
        Ok(FieldReader {
            ntuple: self,
            target,
            _type: PhantomData,
        })
    }

    /// Reads a field over a selection of entries, without naming its type.
    ///
    /// # Errors
    ///
    /// As [`RNTuple::field`], plus `InvalidInput` for a selection outside
    /// the `RNTuple`, and read, decompression and format errors.
    pub fn read(&self, path: &str, selection: impl Into<EntrySelection>) -> Result<Column> {
        let target = self.target(path)?;
        self.read_field(target, &selection.into())
    }

    fn read_field(&self, target: Target, selection: &EntrySelection) -> Result<Column> {
        self.read_field_as(target, selection, false)
    }

    /// Reads a field; `tagged` as [`Reading::tagged`].
    fn read_field_as(
        &self,
        target: Target,
        selection: &EntrySelection,
        tagged: bool,
    ) -> Result<Column> {
        let id = target.id;
        let runs = selection.resolve(self.inner.entries)?;
        self.interpretation_at(target)?;
        let label = || {
            let name = self
                .inner
                .model
                .fields
                .get(usize::try_from(id).unwrap_or(usize::MAX))
                .map_or("", |r| r.name.as_str());
            Context::Key(format!("{}:{name}", self.inner.path))
        };
        let reading = Reading {
            ntuple: self,
            left: Cell::new(self.file.read_budget()),
            tagged,
        };
        let mut out: Option<Column> = None;
        for run in runs {
            let col = reading
                .at(target, run)
                .map_err(|e| e.with_context(label()))?;
            out = Some(match out {
                None => col,
                Some(prev) => concat(prev, col)?,
            });
        }
        match out {
            Some(c) => Ok(c),
            None => reading
                .at(target, 0..0)
                .map_err(|e| e.with_context(label())),
        }
    }

    /// The number of elements one read holds, checked against the read
    /// limits before anything is allocated: element counts and ranges come
    /// from the file. `width` is the bytes per element.
    fn elements(&self, n: u64, width: usize) -> Result<usize> {
        let bytes = n.saturating_mul(u64::try_from(width.max(1)).unwrap_or(u64::MAX));
        if bytes > self.file.max_object_bytes() {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!("a read of {n} elements ({bytes} bytes)"),
            ));
        }
        to_usize(n)
    }
}

/// One read of a field, and the bytes it may still decode to: pages, and
/// the values of nested fields, take what the file claims, over and over.
struct Reading<'a> {
    ntuple: &'a RNTuple,
    left: Cell<u64>,
    /// Whether a variant's entry says which alternative it holds (typed
    /// rows), or is only its value.
    tagged: bool,
}

impl core::ops::Deref for Reading<'_> {
    type Target = RNTuple;
    fn deref(&self) -> &RNTuple {
        self.ntuple
    }
}

impl Reading<'_> {
    /// Counts `n` elements of `width` bytes of what the read decodes to.
    fn spend(&self, n: u64, width: usize) -> Result<()> {
        let bytes = n.saturating_mul(u64::try_from(width).unwrap_or(u64::MAX));
        let left = self.left.get().checked_sub(bytes).ok_or_else(|| {
            Error::new(
                ErrorKind::LimitExceeded,
                "the read decodes to more than the limits allow: read fewer entries at a time",
            )
        })?;
        self.left.set(left);
        Ok(())
    }

    /// Fetches and decodes the pages of a column that hold `range`.
    fn segments(&self, alts: &[u32], range: &Range<u64>) -> Result<Vec<Segment>> {
        let m = &self.inner.model;
        let mut plan = Vec::new();
        for (c, cl) in m.clusters.iter().enumerate() {
            let pick = alts.iter().find_map(|&col| {
                let cp = cl.columns.get(usize::try_from(col).ok()?)?;
                Some((col, cp, cp.first_element?))
            });
            let Some((col, cp, mut start)) = pick else {
                continue;
            };
            for page in &cp.pages {
                let end = start + page.elements;
                if start < range.end && end > range.start && page.elements > 0 {
                    plan.push((c, col, start, *page));
                }
                start = end;
            }
        }
        let ranges: Vec<Range<FileOffset>> =
            plan.iter().map(|(_, _, _, p)| self.page_range(p)).collect();
        let fetched = if ranges.is_empty() {
            Vec::new()
        } else {
            self.file.source().read_ranges(&ranges)?
        };
        let mut out = Vec::with_capacity(plan.len());
        for ((c, col, start, page), bytes) in plan.into_iter().zip(fetched) {
            let rec = m
                .column(col)
                .ok_or_else(|| Error::malformed("page of an unknown column"))?;
            let n = to_usize(page.elements)?;
            let payload = page_payload(&bytes, page.locator.nbytes, page.checksum)?;
            let expected = pages::page_bytes(rec.kind, rec.bits, page.elements);
            if expected > self.file.max_object_bytes() {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    format!("a page of {expected} bytes"),
                ));
            }
            // Bits and packed numbers take more once decoded.
            let width = pages::scalar_of(rec.kind).map_or(16, Scalar::size);
            self.elements(page.elements, width)?;
            self.spend(page.elements, width)?;
            let raw = if u64::try_from(payload.len()).unwrap_or(u64::MAX) < expected {
                std::borrow::Cow::Owned(compress::decompress(payload, to_usize(expected)?)?)
            } else {
                std::borrow::Cow::Borrowed(payload)
            };
            let data = pages::decode(rec.kind, rec.bits, rec.range, &raw, n).map_err(|e| {
                e.with_context(Context::Offset(FileOffset::new(page.locator.offset)))
            })?;
            out.push(Segment {
                cluster: c,
                start,
                data,
            });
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
    fn values_of(&self, alts: &[u32], range: &Range<u64>) -> Result<Array> {
        let m = &self.inner.model;
        let scalar = alts
            .first()
            .and_then(|&c| m.scalar_of(c))
            .ok_or_else(|| Error::malformed("a column without values"))?;
        let mut out = zeros(scalar, 0);
        // Elements no page holds read as zeros; those that some do, are
        // counted as their pages are decoded.
        let mut at = range.start;
        for seg in self.segments(alts, range)? {
            let Decoded::Values(a) = seg.data else {
                return Err(Error::malformed("a switch column read as values"));
            };
            let end = seg.start + u64::try_from(a.len()).unwrap_or(0);
            let (lo, hi) = (seg.start.max(range.start), end.min(range.end));
            if lo >= hi {
                continue;
            }
            if lo > at {
                extend_array(&mut out, zeros(scalar, self.missing(lo - at, scalar)?))?;
            }
            let part = slice(&a, to_usize(lo - seg.start)?..to_usize(hi - seg.start)?);
            extend_array(
                &mut out,
                match (scalar, part) {
                    (Scalar::F64, Array::F32(v)) => {
                        Array::F64(v.into_iter().map(f64::from).collect())
                    }
                    (_, part) => part,
                },
            )?;
            at = hi;
        }
        if at < range.end {
            extend_array(
                &mut out,
                zeros(scalar, self.missing(range.end - at, scalar)?),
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
        if let Some(&item) = children
            .iter()
            .find(|&&c| m.principal_per_element(c, 0).is_some())
        {
            return self.spans_of(index, &|cluster| m.first_in_cluster(item, cluster), range);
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
            for &local in part.locals() {
                let end = base
                    .checked_add(local)
                    .ok_or_else(|| Error::malformed("an offset past the last element"))?;
                if end < last {
                    return Err(Error::malformed("offsets go backwards"));
                }
                last = end;
                ends.push(end);
            }
        }
        ends.resize(n, last);
        let start = if range.start == 0 { 0 } else { ends.remove(0) };
        Ok((start, ends))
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
    fn at(&self, target: Target, range: Range<u64>) -> Result<Column> {
        let Some(collection) = target.via else {
            if self.tagged {
                return Ok(Column::Objects(self.values(target.id, &range)?));
            }
            return self.column(target.id, range);
        };
        let Kind::Collection { index, children } = self.inner.model.kind_of(collection) else {
            return Err(Error::malformed("a member of no collection"));
        };
        // The items of each entry, and the member's value in each item.
        let (start, ends) = self.spans(index, children, &range)?;
        let end = ends.last().copied().unwrap_or(start);
        let Column::Values(values) = self.column(target.id, start..end)? else {
            return Err(Error::malformed("a scalar field read as another column"));
        };
        let mut offsets = Vec::with_capacity(ends.len() + 1);
        offsets.push(0);
        for e in ends {
            offsets.push(to_usize(e.saturating_sub(start))?);
        }
        Ok(Column::Jagged { offsets, values })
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
                let mut offsets = Vec::with_capacity(ends.len() + 1);
                offsets.push(0);
                for e in ends {
                    offsets.push(to_usize(e.saturating_sub(start))?);
                }
                Column::Jagged { offsets, values }
            }
            Kind::Cardinality { index, wide } => {
                let counts = self.counts(index, &range)?;
                Column::Values(if *wide {
                    Array::U64(counts)
                } else {
                    Array::U32(
                        counts
                            .into_iter()
                            .map(|c| u32::try_from(c).unwrap_or(u32::MAX))
                            .collect(),
                    )
                })
            }
            Kind::Transparent { child } => self.column(*child, range)?,
            Kind::Unsupported(why) => return Err(Error::new(ErrorKind::Unsupported, why.clone())),
            _ => Column::Objects(self.values(id, &range)?),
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
        let Array::U8(data) = self.values_of(bytes, &(start..end))? else {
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
        let mut decoder =
            streamer::Decoder::new(&set, streamer::builtin(), self.file.on_mismatch())
                .within(self.left.get());
        let mut out = Vec::with_capacity(ends.len().min(1 << 16));
        let mut prev = start;
        for e in ends {
            let (a, b) = (to_usize(prev - start)?, to_usize(e.saturating_sub(start))?);
            let object = data.get(a..b).unwrap_or_default();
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

    fn strings(&self, index: &[u32], chars: &[u32], range: &Range<u64>) -> Result<Vec<String>> {
        self.spend(range.end - range.start, size_of::<String>())?;
        let mut out = Vec::with_capacity(to_usize(range.end - range.start)?.min(1 << 16));
        // The offsets point into the string's own characters column.
        let (start, ends) = self.spans_of(
            index,
            &|cluster| self.inner.model.first_element(chars, cluster),
            range,
        )?;
        let end = ends.last().copied().unwrap_or(start);
        let Array::U8(bytes) = self.values_of(chars, &(start..end))? else {
            return Err(Error::malformed("string characters of another type"));
        };
        let mut prev = start;
        for e in ends {
            let (a, b) = (to_usize(prev - start)?, to_usize(e.saturating_sub(start))?);
            out.push(String::from_utf8_lossy(bytes.get(a..b).unwrap_or_default()).into_owned());
            prev = e;
        }
        Ok(out)
    }

    /// The offsets stored for elements `range` of an offset column, page by
    /// page, in order; those of elements in no page are missing.
    fn offsets(&self, index: &[u32], range: &Range<u64>) -> Result<Vec<Offsets>> {
        let mut out: Vec<Offsets> = Vec::new();
        let mut next = 0;
        for seg in self.segments(index, range)? {
            let Decoded::Values(Array::U64(values)) = seg.data else {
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
                values,
                wanted: to_usize(lo - seg.start)?..to_usize(hi - seg.start)?,
            });
        }
        Ok(out)
    }

    /// The values of field `id` over elements `range`, one per element.
    fn values(&self, id: u32, range: &Range<u64>) -> Result<Vec<Value>> {
        let m = &self.inner.model;
        self.spend(range.end - range.start, size_of::<Value>())?;
        let n = to_usize(range.end - range.start)?;
        let rec = m
            .fields
            .get(usize::try_from(id).unwrap_or(usize::MAX))
            .ok_or_else(|| Error::malformed("unknown field"))?;
        Ok(match m.kind_of(id) {
            Kind::Scalar { column, .. } => {
                let a = self.values_of(column, range)?;
                (0..n).map(|i| a.get(i).unwrap_or(Value::Null)).collect()
            }
            Kind::Fixed { column, n: len, .. } => {
                let a = self.values_of(column, &times(range, *len)?)?;
                let len = to_usize(*len)?;
                (0..n)
                    .map(|i| Value::Array(slice(&a, i * len..(i + 1) * len)))
                    .collect()
            }
            Kind::Repeated { child, n: len } => {
                let items = self.values(*child, &times(range, *len)?)?;
                let len = to_usize(*len)?;
                group(items, &(0..=n).map(|i| i * len).collect::<Vec<_>>())
            }
            Kind::Text { index, chars } => self
                .strings(index, chars, range)?
                .into_iter()
                .map(Value::String)
                .collect(),
            Kind::Streamed { index, bytes } => {
                self.streamed(&rec.type_name, index, bytes, range)?
            }
            Kind::Collection { index, children } => {
                let (start, ends) = self.spans(index, children, range)?;
                let end = ends.last().copied().unwrap_or(start);
                let items = match children.as_slice() {
                    [c] => self.values(*c, &(start..end))?,
                    cs => self.record_values("", cs, &(start..end))?,
                };
                let mut bounds = vec![0];
                for e in ends {
                    bounds.push(to_usize(e.saturating_sub(start))?);
                }
                group(items, &bounds)
            }
            Kind::Record { children } => self.record_values(&rec.type_name, children, range)?,
            Kind::Variant {
                switch,
                alternatives,
            } => self.variant_values(switch, alternatives, range)?,
            Kind::Transparent { child } => self.values(*child, range)?,
            Kind::Cardinality { .. } => {
                let Column::Values(a) = self.column(id, range.clone())? else {
                    return Err(Error::malformed("a cardinality of another type"));
                };
                (0..n).map(|i| a.get(i).unwrap_or(Value::Null)).collect()
            }
            Kind::Unsupported(why) => return Err(Error::new(ErrorKind::Unsupported, why.clone())),
        })
    }

    /// Records: one object per element, a member per sub-field; sub-fields
    /// named `:_N` are base classes.
    fn record_values(
        &self,
        class: &str,
        children: &[u32],
        range: &Range<u64>,
    ) -> Result<Vec<Value>> {
        let m = &self.inner.model;
        let wanted = range.end - range.start;
        let n = self.elements(wanted, size_of::<DynObject>())?;
        self.spend(wanted, size_of::<DynObject>() + class.len())?;
        let mut objects: Vec<DynObject> = (0..n).map(|_| DynObject::new(class)).collect();
        for &c in children {
            let rec = m
                .fields
                .get(usize::try_from(c).unwrap_or(usize::MAX))
                .ok_or_else(|| Error::malformed("unknown field"))?;
            self.spend(wanted, size_of::<(String, Value)>() + rec.name.len())?;
            let values = self.values(c, range)?;
            for (o, v) in objects.iter_mut().zip(values) {
                match (rec.name.starts_with(":_"), v) {
                    (true, Value::Object(base)) => o.push_base(*base),
                    (_, v) => o.push_member(rec.name.clone(), v),
                }
            }
        }
        Ok(objects
            .into_iter()
            .map(|o| Value::Object(Box::new(o)))
            .collect())
    }

    fn variant_values(
        &self,
        switch: &[u32],
        alternatives: &[u32],
        range: &Range<u64>,
    ) -> Result<Vec<Value>> {
        let m = &self.inner.model;
        let n = self.elements(range.end - range.start, size_of::<Value>())?;
        self.spend(range.end - range.start, 2 * size_of::<Value>())?;
        // (element, alternative, global index)
        let mut picks: Vec<Option<(usize, u64)>> = vec![None; n];
        for seg in self.segments(switch, range)? {
            let Decoded::Switch(v) = seg.data else {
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
        let mut out = vec![Value::Null; n];
        for (alt, &field) in alternatives.iter().enumerate() {
            let wanted: Vec<(usize, u64)> = picks
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.filter(|(a, _)| *a == alt).map(|(_, g)| (i, g)))
                .collect();
            let (Some(lo), Some(hi)) = (
                wanted.iter().map(|(_, g)| *g).min(),
                wanted.iter().map(|(_, g)| *g).max(),
            ) else {
                continue;
            };
            let values = self.values(field, &(lo..hi + 1))?;
            for (i, g) in wanted {
                if let (Some(slot), Some(v)) = (out.get_mut(i), values.get(to_usize(g - lo)?)) {
                    // Many elements may pick the same value.
                    self.spend(1, streamer::weight(v).bytes)?;
                    *slot = if self.tagged {
                        tagged(u32::try_from(alt).unwrap_or(u32::MAX), v.clone())
                    } else {
                        v.clone()
                    };
                }
            }
        }
        Ok(out)
    }
}

/// Splits `items` at `bounds` (`[0, …, len]`) into lists; lists of scalars
/// become arrays.
fn group(items: Vec<Value>, bounds: &[usize]) -> Vec<Value> {
    let mut items = items.into_iter();
    bounds
        .windows(2)
        .map(|w| {
            let chunk: Vec<Value> = items.by_ref().take(w[1].saturating_sub(w[0])).collect();
            scalars_to_array(chunk)
        })
        .collect()
}

/// A list whose items are all one scalar type, as an array.
fn scalars_to_array(chunk: Vec<Value>) -> Value {
    macro_rules! try_array {
        ($($v:ident),*) => {
            match chunk.first() {
                $(Some(Value::$v(_)) => {
                    let v: Option<Vec<_>> = chunk.iter().map(|x| if let Value::$v(y) = x { Some(*y) } else { None }).collect();
                    if let Some(v) = v { return Value::Array(Array::$v(v)); }
                })*
                _ => {}
            }
        };
    }
    try_array!(Bool, I8, U8, I16, U16, I32, U32, I64, U64, F32, F64);
    Value::List(chunk)
}

/// Appends one column to another of the same shape.
fn concat(first: Column, more: Column) -> Result<Column> {
    Ok(match (first, more) {
        (Column::Values(mut acc), Column::Values(next)) => {
            extend_array(&mut acc, next)?;
            Column::Values(acc)
        }
        (
            Column::Fixed {
                len,
                values: mut acc,
            },
            Column::Fixed { values: next, .. },
        ) => {
            extend_array(&mut acc, next)?;
            Column::Fixed { len, values: acc }
        }
        (
            Column::Jagged {
                mut offsets,
                values: mut acc,
            },
            Column::Jagged {
                offsets: next_offsets,
                values: next,
            },
        ) => {
            let base = offsets.last().copied().unwrap_or(0);
            offsets.extend(next_offsets.iter().skip(1).map(|v| v + base));
            extend_array(&mut acc, next)?;
            Column::Jagged {
                offsets,
                values: acc,
            }
        }
        (Column::Strings(mut acc), Column::Strings(next)) => {
            acc.extend(next);
            Column::Strings(acc)
        }
        (Column::Objects(mut acc), Column::Objects(next)) => {
            acc.extend(next);
            Column::Objects(acc)
        }
        _ => return Err(Error::malformed("columns of different shapes")),
    })
}

/// The payload of a page, with its checksum (when it has one) checked:
/// an XXH3-64 of the stored bytes, right after the bytes the locator counts
/// (as ROOT writes it).
fn page_payload(bytes: &[u8], nbytes: u64, checksum: bool) -> Result<&[u8]> {
    let n = to_usize(nbytes)?;
    let payload = bytes
        .get(..n)
        .ok_or_else(|| Error::new(ErrorKind::UnexpectedEof, "a page is cut short"))?;
    if checksum {
        let stored = bytes
            .get(n..n + 8)
            .and_then(|s| <[u8; 8]>::try_from(s).ok())
            .ok_or_else(|| Error::new(ErrorKind::UnexpectedEof, "a page checksum is cut short"))?;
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

    /// How the values are laid out.
    ///
    /// # Errors
    ///
    /// `Unsupported` for fields this version cannot read, saying why.
    pub fn interpretation(&self) -> Result<Interpretation> {
        self.ntuple.inner.model.interpretation(self.id)
    }
}

/// Reads one field as `T`; made by [`RNTuple::field`].
pub struct FieldReader<'a, T> {
    ntuple: &'a RNTuple,
    target: Target,
    _type: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for FieldReader<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldReader")
            .field("field", &self.target.id)
            .finish_non_exhaustive()
    }
}

impl<T: ColumnType> FieldReader<'_, T> {
    /// Reads a selection of entries: `..`, a range, or an
    /// [`EntrySelection`].
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a selection outside the `RNTuple`; read,
    /// decompression and format errors.
    pub fn read(&self, selection: impl Into<EntrySelection>) -> Result<T::Output> {
        T::from_column(self.ntuple.read_field(self.target, &selection.into())?)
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
        repetition: 0,
        source: None,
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
            FieldRecord {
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
                repetition: c.one_of(&[0, 0, 0, 0, 1, 3, 1000, 1 << 33]),
                source: None,
            }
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
                first_entry: first,
                entries,
                columns: columns
                    .iter()
                    .map(|column| format::ColumnPages {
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
    let Ok(file) = options.open_source(bytes) else {
        return;
    };
    let schema = format::Schema {
        fields,
        columns,
        aliases: Vec::new(),
    };
    let ntuple = RNTuple {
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

    fn field(parent: u32, role: u16, repetition: u64) -> FieldRecord {
        FieldRecord {
            parent,
            role,
            name: "f".to_owned(),
            type_name: "T".to_owned(),
            type_alias: String::new(),
            description: String::new(),
            repetition,
            source: None,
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
        let nt = File::open(path).expect("open").rntuple("nt").expect("nt");
        let mut read = 0;
        for field in nt.fields() {
            if field.interpretation().is_err() {
                continue;
            }
            let within = |left: u64| {
                let reading = Reading {
                    ntuple: &nt,
                    left: Cell::new(left),
                    tagged: false,
                };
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

    /// What a read counts, to the byte: values, objects and their names,
    /// strings, elements in no page, and pages whole.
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
            pages: Vec::new(),
            first_element: None,
        };
        let mut pages = vec![no_pages; 6];
        pages.push(format::ColumnPages {
            pages: vec![format::Page {
                elements: 3,
                checksum: false,
                locator: format::Locator::new(0, 12),
            }],
            first_element: Some(4),
        });
        let cluster = Cluster {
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
            file: File::open(path).expect("open"),
            inner: Arc::new(Inner {
                path: "nt".to_owned(),
                name: "nt".to_owned(),
                description: String::new(),
                writer: String::new(),
                version: [1, 0, 0, 0],
                entries: 10,
                clusters: core::iter::once(0..10).collect(),
                model: Model::new(schema, vec![cluster]),
            }),
        };
        let counted = |name: &str, range: Range<u64>| {
            let reading = Reading {
                ntuple: &ntuple,
                left: Cell::new(u64::MAX),
                tagged: false,
            };
            let id = ntuple.find_field(name).expect(name).id;
            reading.column(id, range).expect(name);
            usize::try_from(u64::MAX - reading.left.get()).expect("small")
        };
        let (value, object) = (size_of::<Value>(), size_of::<DynObject>());
        let member = size_of::<(String, Value)>();
        // Three of ten elements: their number counts, not where they are.
        let record = value + (object + 3) + (member + 1) + (member + 3) + 2 * (value + 4);
        assert_eq!(counted("record", 2..5), 3 * record);
        assert_eq!(counted("text", 2..5), 3 * size_of::<String>());
        assert_eq!(counted("variant", 2..5), 3 * (value + 2 * value));
        assert_eq!(counted("record.a", 2..5), 3 * 4);
        // Three before the page, the page whole, two after it.
        assert_eq!(counted("late", 1..9), 4 * 3 + 4 * 3 + 4 * 2);
        assert_eq!(counted("late", 5..6), 4 * 3);
        assert_eq!(counted("late", 8..9), 4);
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

    #[test]
    fn array_items_past_the_last_element_are_malformed() {
        assert_eq!(times(&(2..5), 3).expect("in range"), 6..15);
        assert_eq!(times(&(0..u64::MAX), 1).expect("all"), 0..u64::MAX);
        for (range, n) in [(0..u64::MAX, 2), (1 << 63..(1 << 63) + 1, 2)] {
            let e = times(&range, n).expect_err("too far");
            assert_eq!(e.kind(), ErrorKind::Malformed);
        }
    }
}
