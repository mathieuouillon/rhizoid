//! [`merge`]: the trees and the `RNTuple`s of several files as one of each,
//! without decompressing them. Baskets and pages are copied as they are
//! stored, as [`compact`](super::compact) copies them; what lists them is
//! written again, for all of them.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::compact::{Mover, holds_opaque, like, put, rewrite_anchor, tree_entries};
use super::used::{Pointers, names_a_branch};
use super::{EnvelopeRecord, WritableFile, WriteOptions};
use crate::ObjectIndex;
use crate::columnar::{Column, FieldType};
use crate::compress::Compression;
use crate::core::error::{Context, Error, Result};
use crate::core::key::{KEY_VERSION, KeyHeader, LARGE_KEY};
use crate::core::names;
use crate::file::{Directory, File, ReadOptions, split_cycle};
use crate::ntuple::RNTuple;
use crate::ntuple::RNTupleOptions;
use crate::ntuple::format;
use crate::ntuple::pages::kind;
use crate::ntuple::write::MAX_KEY_SIZE;
use crate::ntuple::write::SetState;
use crate::streamer::Scalar;
use crate::streamer::{Deep, DynObject, Scalars, Value, deeper};
use crate::tree::stored::{
    StoredBasket, basket_tables, cluster_ranges, int, items, stored_baskets, stored_ranges, text,
};
use crate::url_hint::PathUse;

/// What to do about an object, not a tree or an `RNTuple`, that several files
/// have under one name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Repeated {
    /// Refuse (`AlreadyExists`): adding histograms is not done here. The
    /// default.
    #[default]
    Refuse,
    /// Keep the first.
    First,
    /// Keep all of them, as cycles of the name (`h;1`, `h;2`, …), in the
    /// order of the files.
    Cycles,
}

/// Options for merging files: set some, then [`merge`](Self::merge) with
/// them. The function [`merge`] uses the default ones.
#[derive(Clone, Debug, Default)]
pub struct MergeOptions {
    repeated: Repeated,
    read: ReadOptions,
}

impl MergeOptions {
    /// The default options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What to do about an object that several files have under one name.
    /// One that is the same in all of them is kept once, whatever this is.
    #[must_use]
    pub fn repeated(mut self, repeated: Repeated) -> Self {
        self.repeated = repeated;
        self
    }

    /// How the files are read: their limits, the places that the files
    /// their trees' branches keep baskets in may be read from
    /// ([`ReadOptions::other_files`]), and whether objects nested deep are
    /// read, walked and written on threads of rhizoid's own
    /// ([`ReadOptions::deep_threads`]), as many as their
    /// [`ReadLimits::max_deep_threads`](crate::ReadLimits::max_deep_threads)
    /// allows for reading one object, and any number for walking and
    /// writing what was read; the default ones by default. Those
    /// baskets are copied into the merged file.
    #[must_use]
    pub fn read(mut self, options: ReadOptions) -> Self {
        self.read = options;
        self
    }

    /// Merges the files `from` into a new one, `to`, with these options, as
    /// [`merge`] does with the default ones.
    ///
    /// # Errors
    ///
    /// As [`merge`], but for what [`repeated`](Self::repeated) allows.
    pub fn merge<P: AsRef<Path>>(
        mut self,
        from: impl IntoIterator<Item = P>,
        to: impl AsRef<Path>,
    ) -> Result<u64> {
        let from: Vec<PathBuf> = from.into_iter().map(|p| p.as_ref().to_owned()).collect();
        let to = to.as_ref();
        // It would take the place of one of those read.
        if let Ok(to) = to.canonicalize()
            && from.iter().any(|f| f.canonicalize().is_ok_and(|f| f == to))
        {
            return Err(Error::invalid_input(
                "files are merged into another file, not into one of them",
            ));
        }
        if from.is_empty() {
            return Err(Error::invalid_input("no files to merge"));
        }
        let read = (self.read.clone()).with_deep(Deep::merge(self.read.deep().threads()));
        let mut again = sets_written_again(&from, &read)?;
        let (processes, brings) = with_processes(&from, &read)?;
        super::replace(to, |create| {
            let mut merge: Option<Merge> = None;
            for path in &from {
                let in_file = |e: Error| e.with_context(Context::file(path));
                let file = File::open_local(path, PathUse::CopyFrom, read.clone())?;
                let merge = if let Some(merge) = &mut merge {
                    merge
                } else {
                    let options = (core::mem::take(&mut self), core::mem::take(&mut again));
                    let new = Merge::new(&file, options, processes, &mut *create)?;
                    let merge = merge.insert(new);
                    if let Some(brings) = &brings {
                        let mut brings = Mover::new(brings)?.among_others(&merge.out);
                        brings.keep_numbers(&mut merge.out)?;
                    }
                    merge
                };
                merge.add(&file).map_err(in_file)?;
            }
            merge
                .ok_or_else(|| Error::malformed("a merge of no file"))?
                .finish()
        })
    }
}

/// Merges the files `from` into a new one, `to`, with the default options
/// ([`MergeOptions::merge`] does it with others): the trees and the
/// `RNTuple`s of one path become one, the entries of each file after those
/// of the files before it. Other objects are copied; one that several files
/// have is refused, unless it is the same in all of them
/// ([`MergeOptions::repeated`] says otherwise). The title of a tree or of a
/// branch is the first file's. Returns the length of `to`.
///
/// Nothing is decompressed but the objects that list baskets and pages, so
/// this is fast, and what is stored keeps its bytes, except the
/// `_rangeStart` pages of attribute sets and the sets written again (see
/// below). Only the last cycle of a
/// name is merged. A tree's index is left out.
///
/// The merged file holds all its data, as ROOT's `hadd` writes it: baskets
/// that a branch keeps in another file (`TBranch::SetFile`) are copied into
/// it ([`MergeOptions::read`] says where that file may be read from), and
/// those a tree's object keeps, saved before they were written (`AutoSave`),
/// become baskets of their own. Trees of ROOT 3's layout, as Geant4's
/// g4tools writes them, keep it. An `RNTuple`'s blobs are in keys of
/// ROOT's default size (1 GiB), whatever the files' were.
///
/// An `RNTuple`'s attribute sets are merged as ROOT's `RNTupleMerger`
/// (`hadd`) merges them: one set of each name, in the order they come, its
/// entries those of the files in order, each `_rangeStart` moved by the
/// entries of the files before its own. A set whose fields and columns
/// are the same in every file is copied, its pages as they are stored. A
/// set of other fields in some files is written again, as `hadd` writes
/// it: its fields are those of the first file's set, then those each later
/// file adds, and the entries of a file whose set lacks a field take its
/// default value (zeros, empty strings and collections); its entries are
/// read and held in memory until the merged file is written, as `hadd`
/// holds them. Which sets are written again is known before anything is
/// written, from the anchors, headers and footers of every file, read
/// first. A set that a file lacks still counts that file's entries, which
/// ROOT 6.42 does not.
///
/// As `hadd` merges them too: a tree's table of references (`TBranchRef`)
/// is a branch like the others, and the processes of each file
/// (`TProcessID`s, which references name) are written again with each tree,
/// numbered after those before (`ProcessID0`, `ProcessID1`, …), unless they
/// are there, a basket's
/// long key (one past 2 GiB) saying how many those were (`TKey`'s pid
/// offset; a short key has no room for it, and no reader uses it in a
/// basket). An object that refers to others, or is referred to, brings the
/// processes it names, each once, and is written again with their new
/// numbers; a process that nothing brings is not kept. Those of the first
/// file with a tree are the first, whatever comes before it: ROOT takes the
/// numbers in a basket as they are. A tree without a
/// table after one with is merged, its table holding fewer entries than
/// the tree. A branch with fewer entries than its tree (filled alone)
/// keeps them, as the tree's first. An
/// `RNTuple` whose schema was extended (fields added after the first
/// entries) keeps the first file's extension, and the entries of each file
/// before its fields were added read as zeros and empty, whatever entry
/// the other files added them at.
///
/// ```
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-merge-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # std::env::set_current_dir(&dir)?;
/// use rhizoid_io::{File, FileWriter, TreeOptions};
///
/// for run in 1..=3 {
///     let f = FileWriter::create(format!("run{run}.root"))?;
///     f.put_tree("Events", [("run", vec![run; 10].into())], TreeOptions::new())?;
///     f.finish()?;
/// }
/// rhizoid_io::merge(["run1.root", "run2.root", "run3.root"], "all.root")?;
///
/// let tree = File::open("all.root")?.tree("Events")?;
/// assert_eq!(tree.len(), 30);
/// assert_eq!(tree.column::<i32>("run")?.read(9..11)?, [1, 2]);
/// # std::env::set_current_dir(std::env::temp_dir())?;
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// `InvalidInput` for no file, if `to` is one of them, for trees or
/// `RNTuple`s of one name whose branches or fields differ, for
/// `RNTuple`s whose fields one file added after its first entries and
/// another had from the start, and for attribute sets of one name with a
/// field of one name and two types;
/// `AlreadyExists` for an object that several files have; `ClassMismatch`
/// for a name that stands for different things; `Unsupported` for what
/// [`compact`](super::compact) refuses, a tree that holds another tree (in
/// its `fUserInfo`), an object not all decoded that may refer to a process
/// whose number is another in the merged file, one in a tree's user info that
/// names a class or an object by a place in the tree's key that changes, a
/// tree with a branch of `TRef` or `TRefArray` whose process its file has
/// lost, if another has one, a branch with fewer entries than
/// its tree in a file other than the last that adds entries to it (`hadd`
/// writes it so that ROOT reads values past its last basket), a tree with
/// a table of references after one without (`hadd` writes a table ROOT
/// finds for no entry) or after one whose table is short, a tree without
/// one coming before (`hadd` writes it so that ROOT looks references up
/// in the wrong basket), an `RNTuple` with suppressed columns or whose
/// schema extension adds a column representation, a field of a class or
/// a `std::variant` that an attribute set of a file lacks (its default
/// value only C++ knows), a field of an attribute set written again
/// (of other fields in some files) that rhizoid would write otherwise than
/// it is stored (of another column type, type version or checksum, as a
/// float of fewer bits or an enum), an attribute set whose `_rangeStart`
/// is not one column of 64-bit integers, and classes
/// that the files describe differently under one version; `UnsupportedVersion` for
/// an attribute set of a schema version other than 1.x; `Malformed` and `LimitExceeded` as for
/// [`compact`](super::compact); the errors of opening a file that a branch
/// keeps its baskets in ([`OtherFiles`](crate::OtherFiles)). On an error
/// `to` is as it was, unless the error says that the new file is in
/// place (its directory could not be synced). If only the last rename fails,
/// the new file, whole, is kept beside it, and the error says where.
pub fn merge<P: AsRef<Path>>(
    from: impl IntoIterator<Item = P>,
    to: impl AsRef<Path>,
) -> Result<u64> {
    MergeOptions::new().merge(from, to)
}

/// An object, an `RNTuple` or a tree being merged.
enum Item {
    /// What tells it from others: of one that holds a tree, `None`, as its
    /// bytes say where its data is, not what it is.
    Object(Option<Same>),
    /// And what its undecoded parts point to.
    Tree(Box<DynObject>, Pointers),
    RNTuple(Box<Ntuple>),
    Directory(usize),
}

/// What tells an object from others: its bytes, hashed, and the processes that
/// the numbers in them name.
#[derive(Clone)]
struct Same {
    hash: u128,
    pid_offset: u16,
    processes: Arc<BTreeMap<u16, KeyHeader>>,
}

impl Same {
    /// The title (its UUID) of the process that `number` names.
    fn process(&self, number: u16) -> Option<&str> {
        let key = self.processes.get(&number.wrapping_add(self.pid_offset))?;
        Some(&key.title)
    }
}

/// An `RNTuple` being merged: of the first file, its anchor and header;
/// of all of them, the clusters.
struct Ntuple {
    anchor: Vec<u8>,
    seek_header: u64,
    checksum: u64,
    schema: Vec<u8>,
    groups: Vec<format::ClusterGroup>,
    entries: u64,
    /// How many elements each column has in the pages of the files so far:
    /// where those of the next file start, but of a `deferred` column.
    elements: Vec<u64>,
    /// The most bytes a key of the merged one holds: ROOT's default, as
    /// `hadd` writes it, whatever the files' are.
    max_key: u64,
    /// Its attribute sets, in the order they came.
    sets: Vec<MergedSet>,
    /// Its schema extension, of the first file: as stored, and as the
    /// files must all have it (see [`Opened::extension`]).
    extension: (Vec<u8>, format::Schema),
    /// The columns added after the first entries (deferred), and how many
    /// elements an entry has in each: those of the entries before are in
    /// no page, which ROOT reads as zeros. Their elements are counted from
    /// each file's first entry, whatever is in pages.
    deferred: Vec<(usize, u64)>,
}

/// An attribute set being merged: copied, or written again from its
/// entries, as ROOT's `RNTupleMerger` writes it, if its fields or columns
/// are not alike in every file (see [`sets_written_again`]).
struct MergedSet {
    name: String,
    /// Its schema version, of the first file that has it.
    version: (u16, u16),
    how: SetMerge,
}

/// How an attribute set is merged.
enum SetMerge {
    /// Its pages copied, as they are stored.
    Copied(CopiedSet),
    /// Its entries read, to be written again.
    WrittenAgain(SetEntries),
}

/// An attribute set copied: an `RNTuple` of its own.
struct CopiedSet {
    /// Its column of `_rangeStart`, and that column's type.
    range_start: (usize, u16),
    ntuple: Ntuple,
}

/// The entries of an attribute set, read, as ROOT's `RNTupleMerger` holds
/// them to write them again.
#[derive(Default)]
struct SetEntries {
    /// The fields under `_userData`: those of the first file that has the
    /// set, then those each later file adds.
    fields: Vec<(String, FieldType)>,
    /// Of each entry: its range's first entry, moved by the entries of
    /// the files before its own, and its length.
    starts: Vec<u64>,
    lens: Vec<u64>,
    /// A column for each field, of every entry.
    values: Vec<Column>,
}

/// An `RNTuple` of a file being added: its anchor, header and footer.
struct Opened {
    object: Vec<u8>,
    anchor: format::Anchor,
    header: Vec<u8>,
    checksum: u64,
    schema: Vec<u8>,
    footer: format::Footer,
    /// Its schema extension, but where each column added after the first
    /// entries starts: whether it does is kept.
    extension: format::Schema,
}

impl Opened {
    /// Reads what the anchor `object` names, of an `RNTuple` to add to the
    /// same of the files before.
    fn new(mover: &mut Mover, object: Vec<u8>) -> Result<Self> {
        let anchor = format::Anchor::decode(&object)?;
        // Blobs are read in the keys of this file's anchor, and written in
        // keys of ROOT's default size, as `hadd` writes them.
        mover.max_key = anchor.max_key_size;
        let header = mover.envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)?;
        let (_, checksum) = format::envelope(&header, format::HEADER)?;
        let schema = format::schema_bytes(&header)?.to_vec();
        let footer = mover.envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)?;
        let footer = format::Footer::decode(&footer, checksum)?;
        let mut extension = footer.extension.clone();
        for column in &mut extension.columns {
            column.first_element = u64::from(column.first_element > 0);
        }
        Ok(Self {
            object,
            anchor,
            header,
            checksum,
            schema,
            footer,
            extension,
        })
    }

    /// Whether it has the fields and columns of `all`, the same `RNTuple`
    /// of the files before.
    fn is_like(&self, all: &Ntuple) -> bool {
        self.schema == all.schema && self.extension == all.extension.1
    }

    /// The merged `RNTuple` of which it is the first: its header copied.
    fn start(&self, out: &mut WritableFile, mover: &mut Mover, at: usize) -> Result<Ntuple> {
        Ok(Ntuple {
            seek_header: mover.header(out, at, &self.anchor, MAX_KEY_SIZE)?,
            anchor: self.object.clone(),
            checksum: self.checksum,
            schema: self.schema.clone(),
            groups: Vec::new(),
            entries: 0,
            elements: Vec::new(),
            max_key: MAX_KEY_SIZE,
            sets: Vec::new(),
            extension: (self.footer.extension_record.clone(), self.extension.clone()),
            deferred: deferred(&self.header, &self.footer.extension)?,
        })
    }
}

/// The attribute sets of the files at `from` to write again, as ROOT's
/// `RNTupleMerger` writes them: those whose fields or columns are not alike
/// in every file that has them, each named by its `RNTuple`'s path then its
/// own name. The others are copied. Only anchors, headers and footers are
/// read; what is damaged is left to the merge, which refuses it, saying why.
///
/// # Errors
///
/// Those of reading the files: the merge may not meet them again, and would
/// copy sets that are not alike.
fn sets_written_again(
    from: &[PathBuf],
    options: &ReadOptions,
) -> Result<HashSet<(String, String)>> {
    let mut first: HashMap<(String, String), (Vec<u8>, format::Schema)> = HashMap::new();
    let mut again = HashSet::new();
    for path in from {
        let Some(file) = undamaged(
            path,
            File::open_local(path, PathUse::CopyFrom, options.clone()),
        )?
        else {
            continue;
        };
        let Some(mut mover) = undamaged(path, Mover::new(&file))? else {
            continue;
        };
        let mut entered = HashSet::new();
        let mut dirs = vec![file.root()];
        while let Some(dir) = dirs.pop() {
            let mut last: HashMap<&str, &KeyHeader> = HashMap::new();
            for key in dir.raw_keys() {
                let kept = last.entry(key.name.as_str()).or_insert(key);
                if key.cycle > kept.cycle {
                    *kept = key;
                }
            }
            for key in last.into_values() {
                if key.is_directory() {
                    // A crafted file may have a directory in itself.
                    if entered.insert(key.seek_key.get())
                        && let Some(sub) = undamaged(path, dir.subdir(&key.name))?
                    {
                        dirs.push(sub);
                    }
                    continue;
                }
                if !matches!(
                    key.class_name.as_str(),
                    "ROOT::RNTuple" | "ROOT::Experimental::RNTuple"
                ) {
                    continue;
                }
                let Some(object) = undamaged(path, file.read_object(key, &key.name))? else {
                    continue;
                };
                let Some(read) = undamaged(path, Opened::new(&mut mover, object))? else {
                    continue;
                };
                let main_key = mover.max_key;
                for set in &read.footer.attribute_sets {
                    mover.max_key = main_key;
                    let id = (dir.full_path(&key.name), set.name.clone());
                    let object = mover.envelope(
                        set.locator.offset,
                        set.locator.nbytes,
                        u64::from(set.anchor_len),
                    );
                    let set = object.and_then(|o| Opened::new(&mut mover, o));
                    let Some(set) = undamaged(path, set)? else {
                        continue;
                    };
                    match first.get(&id) {
                        Some((schema, extension)) => {
                            if *schema != set.schema || *extension != set.extension {
                                again.insert(id);
                            }
                        }
                        None => {
                            first.insert(id, (set.schema, set.extension));
                        }
                    }
                }
            }
        }
    }
    Ok(again)
}

/// Whether one of the files at `from` has processes (`TProcessID`s), and the
/// first that has a tree too, whose baskets have their numbers. What is
/// damaged is left to the merge.
fn with_processes(from: &[PathBuf], options: &ReadOptions) -> Result<(bool, Option<File>)> {
    let mut any = false;
    for path in from {
        let file = File::open_local(path, PathUse::CopyFrom, options.clone());
        let Some(file) = undamaged(path, file)? else {
            continue;
        };
        if processes_of(file.root().raw_keys()).is_empty() {
            continue;
        }
        any = true;
        let Some(mover) = undamaged(path, Mover::new(&file))? else {
            continue;
        };
        for dir in file.root().walk() {
            let Some(dir) = undamaged(path, dir)? else {
                break;
            };
            if dir.raw_keys().iter().any(|k| mover.is_tree(&k.class_name)) {
                return Ok((true, Some(file)));
            }
        }
    }
    Ok((any, None))
}

/// What was read of the file at `path`, or `None` if it is damaged.
fn undamaged<T>(path: &Path, read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.source_failed() => Err(e.with_context(Context::file(path))),
        Err(_) => Ok(None),
    }
}

/// The columns of an `RNTuple` of header `header` and schema extension
/// `extension` that start after its first entries (deferred), and how many
/// elements an entry has in each: those of a field not in a collection, as
/// ROOT counts them (`RClusterDescriptorBuilder::AddExtendedColumnRanges`),
/// the repetitions of the field and of those it is in.
fn deferred(header: &[u8], extension: &format::Schema) -> Result<Vec<(usize, u64)>> {
    let header = format::Header::decode(header)?;
    let fields: Vec<&format::FieldRecord> = header
        .schema
        .fields
        .iter()
        .chain(&extension.fields)
        .collect();
    let columns = header.schema.columns.iter().chain(&extension.columns);
    let mut deferred = Vec::new();
    for (i, column) in columns.enumerate() {
        if column.first_element == 0 {
            continue;
        }
        if column.representation != 0 {
            return Err(Error::unsupported(
                "an RNTuple whose schema extension adds a column representation to a field: \
                 rhizoid merges the columns of fields added after the first entries, not \
                 those of another representation of a field it had",
            ));
        }
        let mut per = 1_u64;
        let mut at = column.field;
        // Up to the top: a field is its own parent there.
        for _ in 0..=fields.len() {
            let field = usize::try_from(at)
                .ok()
                .and_then(|f| fields.get(f))
                .ok_or_else(|| Error::malformed("a column of a field the RNTuple has not"))?;
            per = per
                .checked_mul(field.repetition.max(1))
                .ok_or_else(|| Error::malformed("a field of too many repetitions"))?;
            if field.parent == at {
                break;
            }
            at = field.parent;
        }
        deferred.push((i, per));
    }
    Ok(deferred)
}

struct Merge {
    out: WritableFile,
    options: MergeOptions,
    /// What each directory holds by name, with its class.
    items: HashMap<(usize, String), (String, Item)>,
    /// The order in which trees and `RNTuple`s came.
    order: Vec<(usize, String)>,
    /// The directories of the file being added, by where their keys are.
    entered: HashSet<u64>,
    /// The attribute sets written again, by their `RNTuple`'s path and
    /// their name (see [`sets_written_again`]); the others are copied.
    again: HashSet<(String, String)>,
    /// Whether a file has processes (`TProcessID`s). If none has, no
    /// reference can come to name one, and objects are not looked into.
    processes: bool,
}

impl Merge {
    fn new(
        first: &File,
        (options, again): (MergeOptions, HashSet<(String, String)>),
        processes: bool,
        create: impl FnOnce(WriteOptions) -> Result<WritableFile>,
    ) -> Result<Self> {
        let setting = first.header().compression_setting();
        let write = WriteOptions::new()
            .title(first.title())
            .compression(Compression::try_from(setting).unwrap_or_default())
            .with_deep(Deep::merge(options.read.deep().threads()));
        Ok(Self {
            out: create(write)?,
            options,
            items: HashMap::new(),
            order: Vec::new(),
            entered: HashSet::new(),
            again,
            processes,
        })
    }

    fn add(&mut self, file: &File) -> Result<()> {
        let mut mover = Mover::new(file)?;
        if self.processes {
            mover = mover.among_others(&self.out);
        }
        let set = file.streamer_set()?;
        self.out.add_descriptions(&set)?;
        self.entered.clear();
        self.directory(&mut mover, &file.root(), 0)
    }

    fn directory(&mut self, mover: &mut Mover, dir: &Directory, at: usize) -> Result<()> {
        let mut last: HashMap<&str, &KeyHeader> = HashMap::new();
        for key in dir.raw_keys() {
            let kept = last.entry(key.name.as_str()).or_insert(key);
            if key.cycle > kept.cycle {
                *kept = key;
            }
        }
        for key in dir.raw_keys() {
            if last
                .get(key.name.as_str())
                .is_none_or(|k| k.cycle != key.cycle)
            {
                continue;
            }
            // Cycles of a directory are one directory.
            last.remove(key.name.as_str());
            self.key(mover, dir, key, at)
                .map_err(|e| e.with_context(Context::Key(dir.full_path(&key.name))))?;
        }
        Ok(())
    }

    fn key(
        &mut self,
        mover: &mut Mover,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
    ) -> Result<()> {
        // Copied with each tree, as `hadd` copies them.
        if key.class_name == "TProcessID" {
            return Ok(());
        }
        let place = (at, key.name.clone());
        let found = self.items.remove(&place);
        if let Some((class, _)) = &found
            && *class != key.class_name
        {
            return Err(Error::class_mismatch(format!(
                "a {} here, and a {class} in the files before",
                key.class_name
            )));
        }
        let found = found.map(|(_, item)| item);
        let new = found.is_none();
        let item = if key.is_directory() {
            let sub = match found {
                Some(Item::Directory(sub)) => sub,
                _ => self.out.mkdir_titled(at, &key.name, &key.title)?,
            };
            // A crafted file may have a directory in several places, or in
            // itself.
            if !self.entered.insert(key.seek_key.get()) {
                return Err(Error::malformed(
                    "a directory that is in the file twice, or inside itself",
                ));
            }
            self.directory(mover, &dir.subdir(&key.name)?, sub)?;
            Item::Directory(sub)
        } else if matches!(
            key.class_name.as_str(),
            "ROOT::RNTuple" | "ROOT::Experimental::RNTuple"
        ) {
            let mut ntuple = match found {
                Some(Item::RNTuple(ntuple)) => Some(ntuple),
                _ => None,
            };
            self.ntuple(mover, (dir, key), at, &mut ntuple)?;
            Item::RNTuple(ntuple.ok_or_else(|| Error::malformed("an RNTuple not read"))?)
        } else if mover.is_tree(&key.class_name) {
            let (mut tree, pointers) = self.tree(mover, dir, key, at)?;
            if let Some(Item::Tree(mut all, pointers)) = found {
                let deep = Deep::merge(self.options.read.deep().threads());
                join_trees(&mut all, &tree, deep)?;
                Item::Tree(all, pointers)
            } else {
                // The merged tree is that of the first file.
                mover.renumber(&mut self.out, &mut tree)?;
                Item::Tree(Box::new(tree), pointers)
            }
        } else {
            self.object(mover, dir, key, at, found.as_ref())?
        };
        if new && matches!(item, Item::Tree(..) | Item::RNTuple(_)) {
            self.order.push(place.clone());
        }
        self.items.insert(place, (key.class_name.clone(), item));
        Ok(())
    }

    /// Copies an object, unless it is not to be kept again.
    fn object(
        &mut self,
        mover: &mut Mover,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
        found: Option<&Item>,
    ) -> Result<Item> {
        let bytes = mover.file.read_object(key, &key.name)?;
        let same = (!names_a_branch(&bytes)).then(|| Same {
            hash: xxhash_rust::xxh3::xxh3_128(&bytes),
            pid_offset: key.pid_offset,
            processes: Arc::clone(&mover.processes),
        });
        if let Some(Item::Object(first)) = found {
            let kept = || Ok(Item::Object(first.clone()));
            if self.options.repeated == Repeated::First {
                return kept();
            }
            let mut hidden = false;
            if let (Some(first), Some(same)) = (first, &same)
                && first.hash == same.hash
            {
                // The same bytes are another object if they refer to one of
                // another process.
                let no_process = first.processes.is_empty() && same.processes.is_empty();
                let named = if no_process {
                    Some(Vec::new())
                } else {
                    mover.named(key, &bytes)?
                };
                match named {
                    Some(named) => {
                        let mut numbers = named.iter().map(|&(_, n)| n);
                        if numbers.all(|n| first.process(n) == same.process(n)) {
                            return kept();
                        }
                    }
                    None if titles(&first.processes).eq(titles(&same.processes)) => {
                        return kept();
                    }
                    None => hidden = true,
                }
            }
            if self.options.repeated == Repeated::Refuse {
                let class = &key.class_name;
                let what = if hidden {
                    format!(
                        "a file before has a {class} of this name and the same bytes, but it is \
                         not all decoded, and may refer to an object of its own file"
                    )
                } else {
                    format!("a file before has another {class} of this name")
                };
                return Err(Error::already_exists(format!(
                    "{what}; `MergeOptions::repeated` says which to keep"
                )));
            }
        }
        let cycle = self.out.next_cycle(at, &key.name)?;
        let copied = mover.key(&mut self.out, dir, key, at, cycle)?;
        self.out.list_key(at, copied);
        Ok(Item::Object(same))
    }

    /// A tree whose baskets are copied: its object, listing them where they
    /// went (see [`Mover::tree_baskets`]). The processes of its file
    /// (`TProcessID`s, which references name) are written before, after
    /// those of the trees before, and its baskets' keys say how many those
    /// were, as `hadd` writes them (`TTreeCloner::CopyProcessIds`).
    fn tree(
        &mut self,
        mover: &mut Mover,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
    ) -> Result<(DynObject, Pointers)> {
        let (mut tree, pointers) = mover.tree_alone(dir, key)?;
        if self.processes {
            mover.refuse_lost(&tree)?;
        }
        let entries = tree_entries(&tree)?;
        mover.pid_offset = mover.shift_processes(&mut self.out)?;
        let copied = mover.tree_baskets(&mut self.out, at, &mut tree, entries);
        mover.pid_offset = 0;
        copied?;
        Ok((tree, pointers))
    }

    /// Adds the clusters of an `RNTuple`, whose pages are copied, to those
    /// of the files before, and the entries of its attribute sets to those
    /// of the sets of the same names.
    fn ntuple(
        &mut self,
        mover: &mut Mover,
        (dir, key): (&Directory, &KeyHeader),
        at: usize,
        ntuple: &mut Option<Box<Ntuple>>,
    ) -> Result<()> {
        let object = mover.file.read_object(key, &key.name)?;
        let read = Opened::new(mover, object)?;
        if let Some(why) = &read.footer.attribute_error {
            return Err(Error::unsupported(format!(
                "an RNTuple whose attribute sets cannot be read: {why}"
            )));
        }
        let all = match ntuple {
            Some(all) if !read.is_like(all) => {
                return Err(Error::invalid_input(
                    "the fields or columns of the RNTuple are not those in the files before \
                     (a field added after the first entry, in the schema's extension, is not \
                     one there from the start): merge files of one schema"
                        .to_owned(),
                ));
            }
            Some(all) => all,
            None => ntuple.insert(Box::new(read.start(&mut self.out, mover, at)?)),
        };
        // The entries of the files before: where those of this one start,
        // which its attribute sets' ranges count from.
        let before = all.entries;
        append_clusters(&mut self.out, mover, at, all, &read, None)?;
        let sets = &read.footer.attribute_sets;
        // Read as an `RNTuple` of the reader, for the entries of its sets
        // written again.
        let mut reader = None;
        for (i, set) in sets.iter().enumerate() {
            let in_set =
                |e: Error| e.with_context(Context::Key(format!("{}/{}", key.name, set.name)));
            if sets
                .get(..i)
                .is_some_and(|s| s.iter().any(|s| s.name == set.name))
            {
                return Err(in_set(Error::malformed("two attribute sets of this name")));
            }
            let id = (dir.full_path(&key.name), set.name.clone());
            let from = if self.again.contains(&id) {
                if reader.is_none() {
                    reader = Some(dir.rntuple(&format!("{};{}", key.name, key.cycle))?);
                }
                reader.as_ref()
            } else {
                None
            };
            let to = (&mut self.out, at);
            attribute_set(to, mover, from, all, set, before).map_err(in_set)?;
        }
        Ok(())
    }

    /// Writes the trees and the `RNTuple`s, and closes the file.
    fn finish(mut self) -> Result<()> {
        for (dir, name) in core::mem::take(&mut self.order) {
            match self.items.remove(&(dir, name.clone())) {
                Some((_, Item::Tree(tree, pointers))) => {
                    self.out.put_encoded(dir, &name, &tree, Some(&pointers))?;
                }
                Some((_, Item::RNTuple(ntuple))) => self.write_ntuple(dir, &name, *ntuple)?,
                _ => {}
            }
        }
        self.out.close()
    }

    fn write_ntuple(&mut self, dir: usize, name: &str, ntuple: Ntuple) -> Result<()> {
        // Its attribute sets first, as ROOT writes them: its footer links
        // to their anchors. Those written again are of the file's setting,
        // in keys of ROOT's default size.
        let mut sets = Vec::with_capacity(ntuple.sets.len());
        let options = RNTupleOptions::new();
        for set in ntuple.sets {
            let key = |e: Error| e.with_context(Context::Key(format!("{name}/{}", set.name)));
            let entries = match set.how {
                SetMerge::WrittenAgain(entries) => entries,
                SetMerge::Copied(copied) => {
                    let copied = copied.ntuple;
                    let footer = crate::ntuple::write::footer(
                        copied.checksum,
                        &copied.groups,
                        &[],
                        &copied.extension.0,
                    )
                    .map_err(key)?;
                    let written = self
                        .out
                        .append_envelope(dir, &footer, copied.max_key)
                        .map_err(key)?;
                    let mut anchor = copied.anchor;
                    rewrite_anchor(&mut anchor, copied.seek_header, written, copied.max_key)
                        .map_err(key)?;
                    let (offset, nbytes) = self
                        .out
                        .append_attribute_anchor(dir, &set.name, &anchor)
                        .map_err(key)?;
                    sets.push(format::AttributeSet {
                        version: set.version,
                        anchor_len: u32::try_from(anchor.len()).map_err(|_| {
                            Error::limit_exceeded("an attribute anchor of 4 GiB or more")
                        })?,
                        locator: format::Locator::new(offset, nbytes),
                        name: set.name,
                    });
                    continue;
                }
            };
            let mut state = SetState::new(&mut self.out, dir, &set.name, entries.fields, &options)
                .map_err(key)?;
            state
                .add(
                    &mut self.out,
                    &entries.starts,
                    &entries.lens,
                    entries.values,
                )
                .map_err(key)?;
            sets.push(state.finish(&mut self.out).map_err(key)?);
        }
        let footer = crate::ntuple::write::footer(
            ntuple.checksum,
            &ntuple.groups,
            &sets,
            &ntuple.extension.0,
        )?;
        let written: EnvelopeRecord = self.out.append_envelope(dir, &footer, ntuple.max_key)?;
        let mut anchor = ntuple.anchor;
        rewrite_anchor(&mut anchor, ntuple.seek_header, written, ntuple.max_key)?;
        // Under a key of its own: that of the first file may be too short
        // for where the file ends now.
        self.out.put_anchor(dir, name, &anchor)
    }
}

/// Adds the clusters of `read` to those of `all`, the same `RNTuple` of
/// the files before: their pages copied, or, of the column `shift` names,
/// written again with each value made larger by the entries it gives.
fn append_clusters(
    out: &mut WritableFile,
    mover: &mut Mover,
    at: usize,
    all: &mut Ntuple,
    read: &Opened,
    shift: Option<(usize, u16, u64)>,
) -> Result<()> {
    let before = (all.entries, all.elements.clone());
    let too_many = || Error::limit_exceeded("too many entries");
    let shift = shift.filter(|&(.., by)| by > 0);
    for group in &read.footer.groups {
        let skip = shift.map(|(column, ..)| column);
        let (mut list, clusters) =
            mover.page_list(out, at, (group.page_list, read.checksum), skip, all.max_key)?;
        if clusters.len() != usize::try_from(group.num_clusters).unwrap_or(usize::MAX) {
            return Err(Error::malformed(
                "an RNTuple cluster group lists a different number of clusters",
            ));
        }
        // A group of no cluster, as rhizoid 2.0.0 and the `hadd` of ROOT
        // before 6.42 wrote for no entry, holds nothing, and format 1.1.0.1
        // forbids it.
        if clusters.is_empty() {
            continue;
        }
        // The header it belongs to, then each cluster's first entry and
        // each column's first element.
        put(&mut list, 8, &all.checksum.to_le_bytes())?;
        for cluster in &clusters {
            let first = before.0.checked_add(cluster.first_entry);
            let first = first.ok_or_else(too_many)?;
            put(&mut list, cluster.at, &first.to_le_bytes())?;
            all.entries = all.entries.max(first.saturating_add(cluster.entries));
            if all.elements.len() < cluster.columns.len() {
                all.elements.resize(cluster.columns.len(), 0);
            }
            for (i, (column, total)) in cluster.columns.iter().zip(&mut all.elements).enumerate() {
                let Some(first) = column.first_element else {
                    return Err(Error::unsupported("an RNTuple with suppressed columns"));
                };
                // A column added after the first entries counts its elements
                // from its file's first entry, those before it in no page.
                let shift = match all.deferred.iter().find(|&&(c, _)| c == i) {
                    Some(&(_, per)) => before.0.checked_mul(per).ok_or_else(too_many)?,
                    None => before.1.get(i).copied().unwrap_or(0),
                };
                let first = shift.checked_add(first).ok_or_else(too_many)?;
                let stored = i64::try_from(first).map_err(|_| too_many())?;
                put(&mut list, column.at, &stored.to_le_bytes())?;
                let own: u64 = column.pages.iter().map(|p| p.elements).sum();
                *total = (*total).max(first.saturating_add(own));
            }
            if let Some((column, kind, by)) = shift {
                let pages = cluster.columns.get(column).map(|c| c.pages.as_slice());
                // A page of no entries is nowhere, as in a copy.
                // Every page the list did not copy, of `nbytes > 0`.
                let stored = |p: &&format::Page| p.locator.nbytes > 0;
                for page in pages.unwrap_or_default().iter().filter(stored) {
                    let (offset, nbytes) = shifted_page(out, mover, at, (page, kind), by)?;
                    page.locator.rewrite(&mut list, offset, nbytes)?;
                }
            }
        }
        format::reseal(&mut list)?;
        let written = out.append_envelope(at, &list, all.max_key)?;
        all.groups.push(format::ClusterGroup {
            first_entry: before
                .0
                .checked_add(group.first_entry)
                .ok_or_else(too_many)?,
            entries: group.entries,
            num_clusters: group.num_clusters,
            page_list: format::EnvLink {
                len: written.len,
                locator: format::Locator::new(written.offset, written.nbytes),
            },
        });
    }
    Ok(())
}

/// Writes again a page of 64-bit entry numbers of column type `kind`, each
/// made larger by `by`, compressed as the file's setting says. Where it
/// went, and its size.
fn shifted_page(
    out: &mut WritableFile,
    mover: &Mover,
    at: usize,
    (page, kind): (&format::Page, u16),
    by: u64,
) -> Result<(u64, u64)> {
    let n = usize::try_from(page.elements).map_err(|_| Error::malformed("a page's elements"))?;
    let len = page
        .elements
        .checked_mul(8)
        .ok_or_else(|| Error::malformed(format!("a page of {} elements", page.elements)))?;
    let raw = mover.page(page, len)?;
    let shifted = crate::ntuple::write::shifted_page(kind, &raw, n, by)?
        .ok_or_else(|| Error::unsupported("entry numbers of another type than 64-bit integers"))?;
    let stored = crate::compress::compress_basket(out.compression_setting_value(), &shifted)?;
    let mut blob = stored.unwrap_or_else(|| shifted.clone());
    let nbytes = blob.len() as u64;
    if page.checksum {
        let sum = xxhash_rust::xxh3::xxh3_64(&blob);
        blob.extend_from_slice(&sum.to_le_bytes());
    }
    let obj_len =
        u32::try_from(shifted.len()).map_err(|_| Error::limit_exceeded("a page of 4 GiB"))?;
    let offset = out.append_chunked(at, &blob, obj_len, MAX_KEY_SIZE)?;
    Ok((offset, nbytes))
}

/// Adds the entries of attribute set `set`, of an `RNTuple` of a file
/// being added, to those of the set of its name in `main`, the `RNTuple`
/// merged so far (a new set if none before had it), as ROOT's
/// `RNTupleMerger` does: its ranges are of the entries of this file, which
/// start after `before` of the files before, so each `_rangeStart` is made
/// larger by that.
///
/// Without `ntuple`, its pages are copied, as they are stored, each
/// `_rangeStart` page written again. With `ntuple`, the `RNTuple` as the
/// reader opened it, its entries are read, to be written again of all the
/// fields of the files' sets (a field the files before had not is added,
/// their entries taking its default value, and one they had that this file
/// has not takes its default value in this file's entries), as `hadd`
/// writes it.
fn attribute_set(
    (out, at): (&mut WritableFile, usize),
    mover: &mut Mover,
    ntuple: Option<&RNTuple>,
    main: &mut Ntuple,
    set: &format::AttributeSet,
    before: u64,
) -> Result<()> {
    if set.version.0 != 1 {
        return Err(Error::new(
            crate::ErrorKind::UnsupportedVersion,
            format!(
                "an attribute set of schema version {}.{}: rhizoid merges 1.x only",
                set.version.0, set.version.1
            ),
        ));
    }
    let main_key = mover.max_key;
    let object = mover.envelope(
        set.locator.offset,
        set.locator.nbytes,
        u64::from(set.anchor_len),
    )?;
    let read = Opened::new(mover, object)?;
    if !read.footer.attribute_sets.is_empty() || read.footer.attribute_error.is_some() {
        return Err(Error::malformed("an attribute set with attribute sets"));
    }
    if !main.sets.iter().any(|s| s.name == set.name) {
        let how = match ntuple {
            Some(_) => SetMerge::WrittenAgain(SetEntries::default()),
            None => SetMerge::Copied(CopiedSet {
                range_start: range_start(&read.header)?,
                ntuple: read.start(out, mover, at)?,
            }),
        };
        main.sets.push(MergedSet {
            name: set.name.clone(),
            version: set.version,
            how,
        });
    }
    let merged = main
        .sets
        .iter_mut()
        .find(|s| s.name == set.name)
        .ok_or_else(|| Error::malformed("an attribute set not kept"))?;
    match (&mut merged.how, ntuple) {
        (SetMerge::Copied(copied), None) if read.is_like(&copied.ntuple) => {
            let (column, kind) = copied.range_start;
            let shift = Some((column, kind, before));
            append_clusters(out, mover, at, &mut copied.ntuple, &read, shift)?;
        }
        (SetMerge::WrittenAgain(entries), Some(ntuple)) => {
            entries.add(ntuple, &read, &set.name, before)?;
        }
        // A file changed between the first read of its headers and the merge.
        _ => {
            return Err(Error::malformed(
                "an attribute set whose fields or columns changed while it was merged",
            ));
        }
    }
    mover.max_key = main_key;
    Ok(())
}

impl SetEntries {
    /// Adds the entries of attribute set `name` of `ntuple`, `read` as
    /// stored, whose ranges are of entries that start after `before`.
    fn add(&mut self, ntuple: &RNTuple, read: &Opened, name: &str, before: u64) -> Result<()> {
        let attributes = ntuple.attributes(name)?;
        let (starts, lens, fields) = attribute_entries(&attributes)?;
        // Written again, its fields must be as they are stored.
        let types: Vec<(String, FieldType)> = fields
            .iter()
            .map(|(n, ty, _)| (n.clone(), ty.clone()))
            .collect();
        let header = format::Header::decode(&read.header)?;
        let ours = format::Header::decode(&crate::ntuple::write::set_header(name, &types)?)?;
        let (stored, written) = (
            user_fields(&header.schema, &read.footer.extension)?,
            user_fields(&ours.schema, &format::Schema::default())?,
        );
        if stored != written {
            let at = stored
                .iter()
                .zip(&written)
                .take_while(|(a, b)| a == b)
                .count();
            let none = String::from("nothing");
            return Err(Error::unsupported(format!(
                "the attribute set's field {} would be written again as {}: the set's fields or \
             columns differ between the files, so it is written again, and rhizoid writes \
             again only fields it writes as they are stored; merge files whose sets have the \
             same fields, stored alike",
                stored.get(at).unwrap_or(&none),
                written.get(at).unwrap_or(&none)
            )));
        }
        let too_many = || Error::limit_exceeded("too many entries");
        let starts = starts
            .iter()
            .map(|s| s.checked_add(before).ok_or_else(too_many))
            .collect::<Result<Vec<u64>>>()?;
        let n = starts.len();
        let had = self.starts.len();
        // The fields of this file the files before had not: their entries
        // take the default value.
        for (field, ty, _) in &fields {
            match self.fields.iter().find(|(f, _)| f == field) {
                Some((_, was)) if was != ty => {
                    return Err(Error::invalid_input(format!(
                        "field `{field}` of the attribute set is {ty} here and {was} in the files \
                     before: rhizoid merges sets whose fields of one name are of one type \
                     (`hadd` converts some types into others)"
                    )));
                }
                Some(_) => {}
                None => {
                    self.values.push(default_column(field, ty, had)?);
                    self.fields.push((field.clone(), ty.clone()));
                }
            }
        }
        for ((field, ty), values) in self.fields.iter().zip(&mut self.values) {
            let more = match fields.iter().find(|(f, ..)| f == field) {
                Some((.., column)) => column.clone(),
                None => default_column(field, ty, n)?,
            };
            values.append(more)?;
        }
        self.starts.extend(starts);
        self.lens.extend(lens);
        Ok(())
    }
}

/// The column of an attribute set's `_rangeStart`, the first entry of the
/// range each of its entries is of, and that column's type.
fn range_start(header: &[u8]) -> Result<(usize, u16)> {
    let header = format::Header::decode(header)?;
    let fields = &header.schema.fields;
    let field = fields
        .iter()
        .enumerate()
        .position(|(i, f)| f.name == "_rangeStart" && usize::try_from(f.parent).ok() == Some(i));
    let field = field.ok_or_else(|| Error::malformed("an attribute set without `_rangeStart`"))?;
    let mut columns = header
        .schema
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| usize::try_from(c.field).ok() == Some(field));
    match (columns.next(), columns.next()) {
        (Some((i, c)), None) if matches!(c.kind, kind::UINT64 | kind::SPLIT_UINT64) => {
            Ok((i, c.kind))
        }
        _ => Err(Error::unsupported(
            "an attribute set whose `_rangeStart` is not one column of 64-bit integers",
        )),
    }
}

/// The entries of attribute set `set`: the first entry and the length of
/// each range, and each field under `_userData`, with its type and values.
#[expect(clippy::type_complexity, reason = "what one read gives")]
fn attribute_entries(
    set: &RNTuple,
) -> Result<(Vec<u64>, Vec<u64>, Vec<(String, FieldType, Column)>)> {
    let top: Vec<&str> = set
        .fields()
        .iter()
        .map(crate::ntuple::Field::name)
        .collect();
    if top != ["_rangeStart", "_rangeLen", "_userData"] {
        return Err(Error::malformed(format!(
            "an attribute set of the fields {top:?}: ROOT's are `_rangeStart`, `_rangeLen` and \
             `_userData`"
        )));
    }
    let starts = set.column::<u64>("_rangeStart")?.read(..)?;
    let lens = set.column::<u64>("_rangeLen")?.read(..)?;
    let user = set
        .find_field("_userData")
        .ok_or_else(|| Error::malformed("an attribute set without `_userData`"))?;
    let mut fields = Vec::new();
    for field in user.fields() {
        let path = field.path();
        let ty = field.field_type()?;
        let values = set.read(&path, ..)?;
        fields.push((field.name().to_owned(), ty, values));
    }
    Ok((starts, lens, fields))
}

/// What the fields under `_userData` of an attribute set of schema `schema`
/// and schema extension `extension` are, each as text: its path, type,
/// type version, checksum, repetitions and columns, in the order of the
/// fields. What a merge writes again must be the same.
fn user_fields(schema: &format::Schema, extension: &format::Schema) -> Result<Vec<String>> {
    let fields: Vec<&format::FieldRecord> = schema.fields.iter().chain(&extension.fields).collect();
    let columns: Vec<&format::ColumnRecord> =
        schema.columns.iter().chain(&extension.columns).collect();
    let id = |i: usize| u32::try_from(i).map_err(|_| Error::malformed("too many fields"));
    let mut user = None;
    for (i, f) in fields.iter().enumerate() {
        if f.name == "_userData" && f.parent == id(i)? {
            user = Some(id(i)?);
        }
    }
    let user = user.ok_or_else(|| Error::malformed("an attribute set without `_userData`"))?;
    let mut out = Vec::new();
    // Depth first, each field's sub-fields in order; a field is visited
    // once at most, whatever loops a damaged file has.
    let mut stack: Vec<(u32, String)> = vec![(user, String::new())];
    while let Some((parent, path)) = stack.pop() {
        if out.len() > fields.len() {
            return Err(Error::malformed("fields in a loop"));
        }
        let mut children = Vec::new();
        for (i, f) in fields.iter().enumerate() {
            let i = id(i)?;
            if f.parent == parent && i != parent {
                let path = if path.is_empty() {
                    f.name.clone()
                } else {
                    format!("{path}.{}", f.name)
                };
                let kinds: Vec<String> = columns
                    .iter()
                    .filter(|c| c.field == i)
                    .map(|c| {
                        let range = c
                            .range
                            .map_or(String::new(), |(lo, hi)| format!(" {lo}..{hi}"));
                        format!("{:#04x} of {} bits{range}", c.kind, c.bits)
                    })
                    .collect();
                let alias = if f.type_alias.is_empty() {
                    String::new()
                } else {
                    format!(" (alias `{}`)", f.type_alias)
                };
                let checksum = f
                    .checksum
                    .map_or(String::new(), |c| format!(", checksum {c:#x}"));
                out.push(format!(
                    "`{path}` of type `{}`{alias}, version {}{checksum}, {} repetitions, \
                     columns [{}]",
                    f.type_name,
                    f.type_version,
                    f.repetition,
                    kinds.join(", ")
                ));
                children.push((i, path));
            }
        }
        stack.extend(children.into_iter().rev());
    }
    Ok(out)
}

/// `n` entries of field `name`'s default value, of type `ty`, as ROOT
/// makes it for a field a file's attribute set has not: zeros and empty
/// collections. Of a class, or of a `std::variant`, whose default value
/// only C++ knows, none is made.
fn default_column(name: &str, ty: &FieldType, n: usize) -> Result<Column> {
    let unknown = |what: &str| {
        Error::unsupported(format!(
            "field `{name}` of the attribute set is not in every file, and holds {what}, whose \
             default value ROOT takes from C++: merge files whose sets have the same fields"
        ))
    };
    let times = |len: usize| {
        n.checked_mul(len)
            .ok_or_else(|| Error::limit_exceeded("too many entries"))
    };
    Ok(match ty {
        FieldType::Scalar(s) | FieldType::Atomic(s) => Column::Values(Scalars::zeros(*s, n)),
        FieldType::Bitset(len) => Column::Fixed {
            len: *len,
            values: Scalars::zeros(Scalar::Bool, times(*len)?),
        },
        FieldType::String => Column::Strings(core::iter::repeat_n("", n).collect()),
        FieldType::Array { len, item } => match &**item {
            FieldType::Scalar(s) | FieldType::Atomic(s) => Column::Fixed {
                len: *len,
                values: Scalars::zeros(*s, times(*len)?),
            },
            item => Column::Array {
                len: *len,
                items: Box::new(default_column(name, item, times(*len)?)?),
            },
        },
        FieldType::Vec(item)
        | FieldType::Optional(item)
        | FieldType::Owned(item)
        | FieldType::Set { item, .. } => match &**item {
            FieldType::Scalar(s) | FieldType::Atomic(s) => Column::Jagged {
                offsets: vec![0; n + 1],
                values: Scalars::zeros(*s, 0),
            },
            item => Column::List {
                offsets: vec![0; n + 1],
                items: Box::new(default_column(name, item, 0)?),
            },
        },
        FieldType::Map { key, value, .. } => Column::List {
            offsets: vec![0; n + 1],
            items: Box::new(default_column(
                name,
                &FieldType::Tuple(vec![(**key).clone(), (**value).clone()]),
                0,
            )?),
        },
        FieldType::Tuple(items) => Column::Struct {
            name: String::new(),
            len: n,
            fields: items
                .iter()
                .enumerate()
                .map(|(i, item)| Ok((format!("_{i}"), default_column(name, item, n)?)))
                .collect::<Result<_>>()?,
        },
        // None of a class or a variant: what an empty collection holds.
        FieldType::Record(record) if n == 0 => Column::Struct {
            name: record.name().to_owned(),
            len: 0,
            fields: record
                .members()
                .map(|(member, ty)| Ok((member.to_owned(), default_column(name, ty, 0)?)))
                .collect::<Result<_>>()?,
        },
        FieldType::Variant(items) if n == 0 => Column::Union {
            tags: Vec::new(),
            alternatives: items
                .iter()
                .map(|ty| default_column(name, ty, 0))
                .collect::<Result<_>>()?,
        },
        FieldType::Record(record) => return Err(unknown(&format!("class `{}`", record.name()))),
        FieldType::Variant(_) => return Err(unknown("a `std::variant`")),
        FieldType::Any => return Err(Error::unsupported("a `Value` is read, and not written")),
    })
}

/// The number of a process (`TProcessID`), by which references name it: ROOT
/// finds number 3 under the name `ProcessID3`.
fn process_number(key: &KeyHeader) -> Option<u16> {
    let number = key.name.strip_prefix("ProcessID")?;
    (key.class_name == "TProcessID")
        .then(|| number.parse().ok())
        .flatten()
}

fn too_many_processes() -> Error {
    Error::limit_exceeded("more than 65535 processes (`TProcessID`s) in one file")
}

/// The processes (`TProcessID`s) of a file, whose top directory has `keys`,
/// by number: of each, the last cycle.
pub(super) fn processes_of(keys: &[KeyHeader]) -> BTreeMap<u16, KeyHeader> {
    let mut all: BTreeMap<u16, KeyHeader> = BTreeMap::new();
    for key in keys {
        if let Some(number) = process_number(key)
            && all.get(&number).is_none_or(|k| k.cycle < key.cycle)
        {
            all.insert(number, key.clone());
        }
    }
    all
}

/// What the references in an object name: where the number of each one's
/// process is in it, and that number, or `None` if it is not all decoded.
pub(super) type Named = Option<Vec<(usize, u16)>>;

/// The number of no process, for a reference to an object of one that its
/// file has not: it names nothing there, and must name nothing in a file
/// where others have the numbers. ROOT takes a process it does not find for
/// none, without an error.
const NO_PROCESS: u16 = u16::MAX;

/// The titles (UUIDs) of `processes`, by number.
fn titles(processes: &BTreeMap<u16, KeyHeader>) -> impl Iterator<Item = (u16, &str)> {
    processes.iter().map(|(&n, key)| (n, key.title.as_str()))
}

/// The processes (`TProcessID`s) of the file copied into, as long as one
/// [`Mover`] alone writes them.
#[derive(Default)]
pub(super) struct There {
    /// Their titles (UUIDs), by number.
    titles: BTreeMap<u16, String>,
    /// Their numbers, the smallest of each title.
    numbers: HashMap<String, u16>,
    /// The number there of each process of the file copied that was looked
    /// for, by its number here.
    places: HashMap<u16, u16>,
    /// Whether all those of the file have the same numbers there, once
    /// looked into: they do from then on, or never.
    same: Option<bool>,
    /// What is added to their numbers for a tree's baskets: see
    /// [`shift_processes`](Mover::shift_processes).
    shift: Option<u16>,
}

impl There {
    /// Whether there is any.
    pub(super) fn has_any(&self) -> bool {
        !self.titles.is_empty()
    }

    /// The number the next process has: one more than the largest there is.
    fn next(&self) -> Result<u16> {
        let last = self.titles.last_key_value();
        last.map_or(Some(0), |(n, _)| n.checked_add(1))
            .filter(|&n| n != NO_PROCESS)
            .ok_or_else(too_many_processes)
    }

    fn add(&mut self, number: u16, title: &str) {
        self.titles.insert(number, title.to_owned());
        self.numbers.entry(title.to_owned()).or_insert(number);
    }
}

impl Mover {
    /// The same, of what goes into `out`, which may have others' processes:
    /// references are made to name their own there.
    pub(super) fn among_others(mut self, out: &WritableFile) -> Self {
        self.processes = Arc::new(processes_of(self.file.root().raw_keys()));
        let mut there = There::default();
        for (number, key) in processes_of(&out.dirs[0].keys) {
            there.add(number, &key.title);
        }
        self.there = Some(there);
        self
    }

    /// Writes the processes of the file under their numbers here and `shift`,
    /// but those that are there, if `out` has each under that number, or has
    /// it free, after all of its own. Whether it did.
    fn copy_processes(&mut self, out: &mut WritableFile, shift: u16) -> Result<bool> {
        let Some(there) = &self.there else {
            return Ok(true);
        };
        let next = there.next().ok();
        let fits = self.processes.iter().all(|(n, key)| {
            let place = n.checked_add(shift).filter(|&place| place != NO_PROCESS);
            place.is_some_and(|place| match there.titles.get(&place) {
                Some(title) => *title == key.title,
                None => next.is_some_and(|next| place >= next),
            })
        });
        if !fits {
            return Ok(false);
        }
        for (&number, key) in &*Arc::clone(&self.processes) {
            let place = number.checked_add(shift).ok_or_else(too_many_processes)?;
            self.copy_process(out, (number, key), place)?;
        }
        Ok(true)
    }

    /// Whether the processes of the file have the numbers in `out` that they
    /// have here: those that are not there are written so, if they can be.
    pub(super) fn keep_numbers(&mut self, out: &mut WritableFile) -> Result<bool> {
        if let Some(same) = self.there.as_ref().and_then(|there| there.same) {
            return Ok(same);
        }
        let same = self.copy_processes(out, 0)?;
        if let Some(there) = &mut self.there {
            there.same = Some(same);
        }
        Ok(same)
    }

    /// Writes the process `number`, under `key`, in the top directory of
    /// `out`, under the number `place`, unless one is there.
    fn copy_process(
        &mut self,
        out: &mut WritableFile,
        (number, key): (u16, &KeyHeader),
        place: u16,
    ) -> Result<()> {
        let Some(there) = &mut self.there else {
            return Ok(());
        };
        there.places.entry(number).or_insert(place);
        if there.titles.contains_key(&place) {
            return Ok(());
        }
        there.add(place, &key.title);
        let in_key = |e: Error| e.with_context(Context::Key(key.name.clone()));
        let object = self.file.read_object(key, &key.name).map_err(in_key)?;
        let compression = self.compression_of(key, out).map_err(in_key)?;
        let name = format!("ProcessID{place}");
        // A process holds no position, which its key's length would
        // move: its key is made long past 2 GiB.
        let large = key.is_large() || out.end.is_large() || out.dirs[0].record.seek_dir.is_large();
        let key_len = KeyHeader::encoded_len(&key.class_name, &name, &key.title, large);
        let renamed = KeyHeader {
            key_len: u16::try_from(key_len)
                .map_err(|_| Error::malformed("a process's title too long for a key"))?,
            version: if large {
                KEY_VERSION + LARGE_KEY
            } else {
                KEY_VERSION
            },
            cycle: 1,
            name,
            ..key.clone()
        };
        let written = out.copy_object(0, &renamed, &object, compression)?;
        out.list_key(0, written);
        Ok(())
    }

    /// The number in `out` of the process `number` of the file, which is
    /// written if it is not there, once, though the file has it under two
    /// numbers (`hadd` writes a file's again with each tree). That of none,
    /// if the file has it not.
    fn place(&mut self, out: &mut WritableFile, number: u16) -> Result<u16> {
        let Some(there) = &self.there else {
            return Ok(number);
        };
        if let Some(&place) = there.places.get(&number) {
            return Ok(place);
        }
        let Some(key) = self.processes.get(&number).cloned() else {
            return Ok(NO_PROCESS);
        };
        let place = if there.titles.get(&number) == Some(&key.title) {
            number
        } else if let Some(&place) = there.numbers.get(&key.title) {
            place
        } else {
            there.next()?
        };
        self.copy_process(out, (number, &key), place)?;
        Ok(place)
    }

    /// Makes the references `named` in `object`, that of `key`, name the
    /// processes of their objects in `out`, which are written if it has them
    /// not. Whether the object, or what `key` says of it, changed.
    pub(super) fn rename_processes(
        &mut self,
        out: &mut WritableFile,
        key: &mut KeyHeader,
        object: &mut [u8],
        named: Named,
    ) -> Result<bool> {
        let Some(named) = named else {
            // What a file without processes refers to is not known, nor that
            // it does.
            if self.keep_numbers(out)? {
                return Ok(false);
            }
            return Err(Error::unsupported(format!(
                "an object of class {} that is not all decoded, of a file with processes \
                 (`TProcessID`s): references in it may name one, whose number is another in \
                 the file it is copied into. Copy it first, into a file of its own",
                key.class_name
            )));
        };
        let mut places = Vec::with_capacity(named.len());
        let mut changed = false;
        for (at, number) in named {
            let number = number.wrapping_add(key.pid_offset);
            let place = self.place(out, number)?;
            changed |= place != number;
            places.push((at, place));
        }
        if changed {
            for (at, place) in places {
                put(object, at, &place.to_be_bytes())?;
            }
            key.pid_offset = 0;
        }
        Ok(changed)
    }

    /// Makes the objects in `tree`, read to be written again, that references
    /// name say the number of their process in the new file, where
    /// [`keep_references`](Self::keep_references) or
    /// [`shift_processes`](Self::shift_processes) wrote it.
    ///
    /// # Errors
    ///
    /// `Unsupported` if a part of it that is not decoded may hold such a
    /// number, and the processes of the file have others in `out`.
    pub(super) fn renumber(&mut self, out: &mut WritableFile, tree: &mut DynObject) -> Result<()> {
        if self.there.is_some() && holds_opaque(tree) && !self.keep_numbers(out)? {
            return Err(Error::unsupported(format!(
                "a {} that is not all decoded, of a file whose processes (`TProcessID`s) have \
                 other numbers in the new file: references in what it holds (its `fUserInfo`) \
                 may name one. Merge its file, or copy it, before the others, or take the object \
                 out of the tree with ROOT",
                tree.class()
            )));
        }
        let Some(there) = &self.there else {
            return Ok(());
        };
        each_process(tree, self.file.deep().unlimited(), &|number| {
            there.places.get(&number).copied().unwrap_or(NO_PROCESS)
        })
    }

    /// What is added to the numbers of the processes of the file, in `out`,
    /// for what a tree's baskets refer to, where a key alone can say it.
    /// Those that are not there are written; all of them, after those there,
    /// if one number does not do, as `hadd` writes them for each tree.
    pub(super) fn shift_processes(&mut self, out: &mut WritableFile) -> Result<u16> {
        let (Some(there), Some((&first, key))) = (&self.there, self.processes.first_key_value())
        else {
            return Ok(0);
        };
        if let Some(shift) = there.shift {
            return Ok(shift);
        }
        let place = there.numbers.get(&key.title);
        let found = place.and_then(|place| place.checked_sub(first));
        let shift = if self.keep_numbers(out)? {
            0
        } else if let Some(shift) = found
            && self.copy_processes(out, shift)?
        {
            shift
        } else {
            let next = self.there.as_ref().map_or(Ok(0), There::next)?;
            if !self.copy_processes(out, next)? {
                return Err(too_many_processes());
            }
            next
        };
        if let Some(there) = &mut self.there {
            there.shift = Some(shift);
        }
        Ok(shift)
    }
}

/// Changes the number of its process in every object in `o`, at any depth,
/// that references name, and in every reference.
fn each_process(o: &mut DynObject, deep: Deep, to: &(dyn Fn(u16) -> u16 + Sync)) -> Result<()> {
    let names = matches!(o.class(), "TObject" | "TRef" | "TRefArray");
    for base in o.bases_mut() {
        deeper(deep, || each_process(base, deep, to))?;
    }
    for (name, value) in o.members_mut() {
        if names
            && &**name == "fPID"
            && let Ok(number) = u16::try_from(&*value)
        {
            *value = Value::U16(to(number));
        }
        let items = match value {
            Value::List(items) => items.as_mut_slice(),
            value => core::slice::from_mut(value),
        };
        for item in items {
            if let Value::Object(o) = item {
                deeper(deep, || each_process(o, deep, to))?;
            }
        }
    }
    Ok(())
}

impl WritableFile {
    /// Copies what `from` has under `path` into directory `at`.
    pub(super) fn copy_from(&mut self, at: usize, from: &File, path: &str) -> Result<()> {
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (from.root().subdir(dir)?, name),
            None => (from.root(), path),
        };
        let (base, cycle) = split_cycle(name)?;
        let mut keys = dir.raw_keys().iter().filter(|k| k.name == base);
        let key = match cycle {
            Some(cycle) => keys.find(|k| u16::try_from(k.cycle) == Ok(cycle)),
            None => keys.max_by_key(|k| k.cycle),
        };
        let key = key.ok_or_else(|| {
            let there = dir.raw_keys().iter().map(|k| k.name.as_str());
            let message = format!("no key `{path}` to copy{}", names::instead(base, there));
            Error::not_found(message)
        })?;
        self.check_dir(at)?;
        // A process has the number that is free, unless it is there: what
        // refers to its objects may have brought it.
        if key.class_name == "TProcessID" && at == 0 {
            let mut mover = Mover::new(from)?.among_others(self);
            let there = mover.there.take().unwrap_or_default();
            if !there.numbers.contains_key(&key.title) {
                let next = there.next()?;
                mover.there = Some(there);
                self.add_descriptions(&from.streamer_set()?)
                    .and_then(|()| mover.copy_process(self, (next, key), next))
                    .map_err(|e| e.with_context(Context::Key(path.to_owned())))?;
            }
            return Ok(());
        }
        self.check_open(at, base)?;
        if let Some(there) = self.find_key(at, base) {
            return Err(Error::already_exists(format!(
                "`{}` is there already, a {}",
                self.path(at, base),
                there.class_name
            )));
        }
        let mut mover = Mover::new(from)?.among_others(self);
        self.add_descriptions(&from.streamer_set()?)
            .map_err(|e| e.with_context(Context::Key(path.to_owned())))?;
        let copied = if key.is_directory() {
            let sub = self.mkdir_titled(at, &key.name, &key.title)?;
            mover.directory(self, &dir.subdir(&key.name)?, sub)
        } else {
            let copy = mover.key(self, &dir, key, at, 1);
            copy.map(|copy| self.list_key(at, copy))
        };
        copied.map_err(|e| e.with_context(Context::Key(path.to_owned())))
    }

    /// Takes the class descriptions of a file whose records are copied.
    /// One of a class this file has at the same version must be the same,
    /// but that of the `RNTuple` anchor (see [`is_same_anchor`]), which is
    /// then not taken.
    pub(super) fn add_descriptions(
        &mut self,
        set: &Arc<crate::streamer::StreamerSet>,
    ) -> Result<()> {
        self.check_copied(set)?;
        let old = self.old_infos()?;
        let ours = old.iter().flat_map(|set| set.iter()).chain(&self.infos);
        let anchors: Vec<_> = ours.filter(|i| i.class_name() == "ROOT::RNTuple").collect();
        let infos: Vec<_> = set
            .iter()
            .filter(|i| !anchors.iter().any(|ours| super::is_same_anchor(ours, i)))
            .cloned()
            .collect();
        self.sources.push(Arc::clone(set));
        self.register_infos(&infos);
        Ok(())
    }
}

pub(super) fn has(o: &DynObject, member: &str) -> bool {
    o.own_members().iter().any(|(name, _)| &**name == member)
}

/// The members of a tree, a branch or a leaf that hold branches and leaves:
/// a tree's table of references (`fBranchRef`) is a branch too.
const HOLDERS: [&str; 7] = [
    "fBranches",
    "fBranchRef",
    "fLeaves",
    "fLeafCount",
    "fBranchCount",
    "fBranchCount2",
    "fObjects",
];

/// Calls `f` with every branch (the part of it that has baskets) in an
/// object, where it is read first: references to it are left as they are.
/// Objects nest as deep as the decoder reads them (a damaged tree's
/// branches, hundreds deep): past the room of the caller's thread, the
/// walk goes on on a thread of its own if `deep` says so, else stops.
pub(super) fn each_branch(
    o: &mut DynObject,
    deep: Deep,
    f: &mut (dyn FnMut(&mut DynObject) -> Result<()> + Send),
) -> Result<()> {
    if has(o, "fBasketSeek") {
        f(o)?;
    }
    for base in o.bases_mut() {
        deeper(deep, || each_branch(base, deep, f))?;
    }
    for (name, value) in o.members_mut() {
        if !HOLDERS.contains(&&**name) {
            continue;
        }
        match value {
            Value::Object(o) => deeper(deep, || each_branch(o, deep, f))?,
            Value::List(items) => {
                for item in items {
                    if let Value::Object(o) = item {
                        deeper(deep, || each_branch(o, deep, f))?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Adds the entries of the tree `b` after those of `a`.
fn join_trees(a: &mut DynObject, b: &DynObject, deep: Deep) -> Result<()> {
    let entries = int(a, "fEntries");
    let table = |t: &DynObject| t.get("fBranchRef").is_some_and(|v| !v.is_null());
    // A tree without a table after one with is merged: its references, as
    // in its file, name no branch. Not the other way round.
    if table(b) && !table(a) {
        return Err(Error::unsupported(
            "the tree has a table of references (`TBranchRef`, made by `TTree::BranchRef`) \
             here and none in the files before: ROOT's `hadd` starts the table at this \
             file's first entry, and ROOT then finds it for no entry, of this file or of \
             the others. Merge the files whose trees have one first",
        ));
    }
    // The table of a tree that had one, then none in a file after: short,
    // and taking no more entries from a file without one.
    let adds = int(b, "fEntries") > 0;
    if adds
        && table(b)
        && let Some(own) = a
            .get("fBranchRef")
            .and_then(Value::as_object)
            .map(|t| int(t, "fEntries"))
            .filter(|&own| own < entries)
    {
        return Err(Error::unsupported(format!(
            "the tree's table of references (`TBranchRef`) holds {own} entries of the \
             {entries} in the files before, some of whose trees have none, and this file's \
             tree has one: ROOT would look up the references of this file's entries from \
             the table's basket that starts before them (ROOT's `hadd` merges them so). \
             Merge the files whose trees have no table last"
        )));
    }
    if adds && let Some((name, own)) = short_branch(a, entries, deep)? {
        return Err(Error::unsupported(format!(
            "branch `{name}` has {own} entries of the tree's {entries} in the files before, \
             and this file adds more: ROOT reads an entry from the basket that starts \
             before it, so entries {own} to {} would read values past that basket's end \
             (ROOT's `hadd` merges them so). Give the file whose branch is short last",
            entries - 1
        )));
    }
    // A branch or a leaf of `b` may be read first elsewhere than in `a`: a
    // reference here, the object there.
    let index = b.index();
    join(a, b, (entries, &index, deep))
}

/// The first branch of `o` (the part of it that has baskets) with fewer
/// entries than its tree's `entries`, and how many it has. A branch that
/// only holds others, and has no baskets, may say what it will. The table
/// of references (`fBranchRef`) is not one: [`join_trees`] checks it.
fn short_branch(o: &DynObject, entries: i64, deep: Deep) -> Result<Option<(String, i64)>> {
    if has(o, "fBasketSeek") {
        let holds = items(o, "fBranches").iter().any(|b| !b.is_null());
        let baskets =
            int(o, "fWriteBasket") > 0 || items(o, "fBaskets").iter().any(|b| !b.is_null());
        let own = int(o, "fEntries");
        if (baskets || !holds) && own < entries {
            return Ok(Some((text(o, "fName").to_owned(), own)));
        }
    }
    for base in o.bases() {
        if let Some(short) = deeper(deep, || short_branch(base, entries, deep))? {
            return Ok(Some(short));
        }
    }
    for (name, value) in o.own_members() {
        if !HOLDERS.contains(&&**name) || &**name == "fBranchRef" {
            continue;
        }
        let inside: &[Value] = match value {
            Value::List(items) => items,
            one => core::slice::from_ref(one),
        };
        for item in inside {
            if let Value::Object(o) = item
                && let Some(short) = deeper(deep, || short_branch(o, entries, deep))?
            {
                return Ok(Some(short));
            }
        }
    }
    Ok(None)
}

/// Adds, in every branch and leaf of `b`, what it has to that of `a`, whose
/// entries are so many. The walk follows `a`, as deep as its objects nest
/// (past the room of the caller's thread, as [`each_branch`]).
fn join(
    a: &mut DynObject,
    b: &DynObject,
    (entries, index, deep): (i64, &ObjectIndex<'_>, Deep),
) -> Result<()> {
    let named = |o: &DynObject| format!("`{}` ({})", text(o, "fName"), o.class());
    let (kind, other) = (a.class().to_owned(), b.class().to_owned());
    let is_branch = kind.starts_with("TBranch");
    if kind != other {
        return Err(Error::invalid_input(format!(
            "{} here is {} in the files before",
            named(b),
            named(a)
        )));
    }
    if is_branch || kind.starts_with("TLeaf") {
        let differs = |member: &str, here: &dyn Display, before: &dyn Display| {
            Error::invalid_input(format!(
                "{} has the `{member}` `{here}` here, and `{before}` in the files before",
                named(b)
            ))
        };
        // A leaf's title says its dimensions (`x[3]`). A branch's is its
        // user's to set (`TBranch::SetTitle`): the first is kept, as by
        // `hadd`.
        let alike: &[&str] = if is_branch {
            &["fName", "fClassName"]
        } else {
            &["fName", "fTitle"]
        };
        for member in alike {
            let (before, here) = (text(a, member), text(b, member));
            if before != here {
                return Err(differs(member, &here, &before));
            }
        }
        let mut numbers = vec!["fType", "fID", "fStreamerType", "fClassVersion", "fLenType"];
        // `x/I` and `x/i` are leaves of one class. Of a class's member, its
        // branch's `fStreamerType` says it: not every ROOT marks its leaf.
        if kind != "TLeafElement" {
            numbers.push("fIsUnsigned");
        }
        for member in numbers {
            let (before, here) = (int(a, member), int(b, member));
            if before != here {
                return Err(differs(member, &here, &before));
            }
        }
    }
    join_parts(a, b, (entries, index, deep), &kind)
}

/// The same, of a part of an object of a class.
fn join_parts(
    a: &mut DynObject,
    b: &DynObject,
    (entries, index, deep): (i64, &ObjectIndex<'_>, Deep),
    class: &str,
) -> Result<()> {
    if has(a, "fBasketSeek") {
        join_baskets(a, b, entries)?;
    }
    if has(a, "fBranches") && !has(a, "fBasketSeek") {
        join_clusters(a, b, entries)?;
    }
    // The longest array, string or collection.
    let is_leaf = class.starts_with("TLeaf");
    for (member, largest) in [("fMaximum", true), ("fMinimum", false), ("fLen", true)] {
        let wanted = match member {
            "fLen" => class == "TLeafC",
            "fMaximum" => is_leaf || class == "TBranchElement",
            _ => is_leaf,
        };
        if !wanted || !has(a, member) {
            continue;
        }
        let (Some(x), Some(value)) = (a.get(member), b.get(member)) else {
            continue;
        };
        // Integers as they are: past 2^53, some are one `f64`.
        let order = match (value.as_i64(), x.as_i64()) {
            (Some(here), Some(before)) => Some(here.cmp(&before)),
            _ => (value.as_f64().zip(x.as_f64()))
                .and_then(|(here, before)| here.partial_cmp(&before)),
        };
        let wider = if largest {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        if order == Some(wider) {
            let value = value.clone();
            a.set(member, value);
        }
    }
    let mut bases = b.bases().iter();
    for base in a.bases_mut() {
        if let Some(other) = bases.next() {
            deeper(deep, || {
                join_parts(base, other, (entries, index, deep), class)
            })?;
        }
    }
    let mismatch = |a: usize, b: usize| {
        Error::invalid_input(format!(
            "{b} branches or leaves here, and {a} in the files before"
        ))
    };
    for (name, value) in a.members_mut() {
        if !HOLDERS.contains(&&**name) {
            continue;
        }
        let other = b.own_members().iter().find(|(n, _)| n == name);
        // An object of `a` is joined where it is; a reference of `a`, where
        // its object is.
        let both = |a: &mut Value, b: &Value| match (a, index.resolve(b)) {
            (Value::Object(a), Some(b)) => deeper(deep, || join(a, b, (entries, index, deep))),
            _ => Ok(()),
        };
        match (value, other.map(|(_, v)| v)) {
            (Value::List(a), Some(Value::List(b))) => {
                if a.len() != b.len() {
                    return Err(mismatch(a.len(), b.len()));
                }
                for (a, b) in a.iter_mut().zip(b) {
                    both(a, b)?;
                }
            }
            (a, Some(b)) => both(a, b)?,
            _ => {}
        }
    }
    Ok(())
}

/// Joins the basket tables of a branch.
fn join_baskets(a: &mut DynObject, b: &DynObject, entries: i64) -> Result<()> {
    let mut all = stored_baskets(a)?;
    all.extend(stored_baskets(b)?.into_iter().map(|basket| StoredBasket {
        entry: basket.entry.saturating_add(entries),
        ..basket
    }));
    let n = all.len();
    let total = int(a, "fEntries").saturating_add(int(b, "fEntries"));
    let (bytes, starts, seeks) = basket_tables(&all, (n > 0).then_some(total));
    let number = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    let starts = like(a, "fBasketEntry", starts)?;
    let seeks = like(a, "fBasketSeek", seeks)?;
    a.set("fMaxBaskets", number(bytes.len()))
        .set("fBasketBytes", Scalars::I32(bytes))
        .set("fBasketEntry", starts)
        .set("fBasketSeek", seeks)
        .set("fWriteBasket", number(n));
    for member in ["fEntries", "fEntryNumber", "fTotBytes", "fZipBytes"] {
        let sum = int(a, member).saturating_add(int(b, member));
        a.set(member, sum);
    }
    for member in ["fBasketSize", "fEntryOffsetLen"] {
        let largest = int(a, member).max(int(b, member));
        a.set(member, i32::try_from(largest).unwrap_or(i32::MAX));
    }
    if let Some(Value::Object(list)) = a.get("fBaskets").cloned() {
        let mut list = *list;
        let empty = if n > 0 { n + 1 } else { 0 };
        list.set("fObjects", Value::List(vec![Value::Null; empty]));
        a.set("fBaskets", Value::Object(Box::new(list)));
    }
    Ok(())
}

/// Joins what a tree says of its entries and clusters.
fn join_clusters(a: &mut DynObject, b: &DynObject, entries: i64) -> Result<()> {
    let mut all = cluster_ranges(a)?;
    all.extend(
        stored_ranges(b)?
            .into_iter()
            .map(|(end, size)| (end.saturating_add(entries), size)),
    );
    // Where the second's clusters after its ranges have no size of their
    // own, they are one.
    let total = entries.saturating_add(int(b, "fEntries"));
    let start = all.last().map_or(0, |&(end, _)| end.saturating_add(1));
    let auto = int(b, "fAutoFlush");
    if auto <= 0 && start < total {
        all.push((total.saturating_sub(1), total.saturating_sub(start)));
    }
    if !has(a, "fClusterRangeEnd") {
        all.clear();
    }
    let n = i32::try_from(all.len()).unwrap_or(i32::MAX);
    let (ends, sizes): (Vec<i64>, Vec<i64>) = all.into_iter().unzip();
    replace(a, "fNClusterRange", n);
    replace(a, "fClusterRangeEnd", Scalars::I64(ends));
    replace(a, "fClusterSize", Scalars::I64(sizes));
    replace(a, "fAutoFlush", auto);
    for member in [
        "fEntries",
        "fTotBytes",
        "fZipBytes",
        "fSavedBytes",
        "fFlushedBytes",
    ] {
        let sum = int(a, member).saturating_add(int(b, member));
        replace(a, member, sum);
    }
    // An index is of the entries of one file.
    replace(a, "fTreeIndex", Value::Null);
    replace(a, "fIndexValues", empty_like(a, "fIndexValues"));
    replace(a, "fIndex", empty_like(a, "fIndex"));
    Ok(())
}

/// Sets a member an object has.
fn replace(o: &mut DynObject, member: &str, value: impl Into<Value>) {
    if has(o, member) {
        o.set(member, value);
    }
}

/// An empty array of the kind a member is.
fn empty_like(o: &DynObject, member: &str) -> Value {
    match o.get(member) {
        Some(Value::Object(array)) => {
            let mut array = (**array).clone();
            let empty = match array.get("fArray") {
                Some(Value::Array(Scalars::F64(_))) => Scalars::F64(Vec::new()),
                _ => Scalars::I32(Vec::new()),
            };
            if array.get("fArray").is_some() {
                array.set("fArray", empty);
            }
            Value::Object(Box::new(array))
        }
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

/// A file merged with itself into one that `create` makes, for the fuzz
/// targets.
#[cfg(feature = "_fuzz")]
pub(crate) fn twice(
    file: &File,
    create: impl FnOnce(WriteOptions) -> Result<WritableFile>,
) -> Result<()> {
    let options = MergeOptions::new().repeated(Repeated::Cycles);
    let mut merge = Merge::new(file, (options, HashSet::new()), true, create)?;
    merge.add(file)?;
    merge.add(file)?;
    merge.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorKind;
    use crate::tree::stored::{ints, items};

    /// The fixture of an `RNTuple` with an attribute set, "runs".
    fn attributes_fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_attributes.root")
    }

    /// The fixture's bytes with the footer of `nt` linking to the attribute
    /// sets `edit` makes of its own (and of where `nt`'s anchor object is,
    /// and its size), then `then` done to that footer: the new footer at
    /// the end of the file, uncompressed. Written to `to`.
    fn with_sets(
        to: &Path,
        edit: impl Fn(&[format::AttributeSet], (u64, u64)) -> Vec<format::AttributeSet>,
        then: impl Fn(&mut Vec<u8>, u64),
    ) {
        let path = attributes_fixture();
        let file = File::open(&path).expect("open");
        let root = file.root();
        let key = root.raw_keys().iter().find(|k| k.name == "nt").expect("nt");
        let mut object = file.read_object(key, "nt").expect("anchor");
        assert_eq!(
            key.nbytes - u32::from(key.key_len),
            key.obj_len,
            "stored as it is"
        );
        let at = key.seek_key.get() + u64::from(key.key_len);
        let anchor = format::Anchor::decode(&object).expect("anchor");
        let mover = Mover::new(&file).expect("mover");
        let header = mover
            .envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)
            .expect("header");
        let (_, checksum) = format::envelope(&header, format::HEADER).expect("header");
        let footer = mover
            .envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)
            .expect("footer");
        let footer = format::Footer::decode(&footer, checksum).expect("footer");
        let sets = edit(&footer.attribute_sets, (at, object.len() as u64));
        let mut new =
            crate::ntuple::write::footer(checksum, &footer.groups, &sets, &[]).expect("footer");
        then(&mut new, checksum);
        let mut bytes = std::fs::read(&path).expect("read");
        let len = new.len() as u64;
        let written = EnvelopeRecord {
            offset: bytes.len() as u64,
            nbytes: len,
            len,
        };
        bytes.extend_from_slice(&new);
        rewrite_anchor(
            &mut object,
            anchor.seek_header,
            written,
            anchor.max_key_size,
        )
        .expect("anchor");
        let at = usize::try_from(at).expect("small");
        bytes[at..at + object.len()].copy_from_slice(&object);
        std::fs::write(to, bytes).expect("write");
    }

    /// A file that is damaged is left to the merge; a read that fails is an
    /// error, as the merge may not meet it again. A directory is a path whose
    /// reads fail (on Windows, it does not open).
    #[test]
    fn the_first_pass_returns_failed_reads() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let damaged =
            std::env::temp_dir().join(format!("rhizoid-merge-damaged-{}.root", std::process::id()));
        std::fs::write(&damaged, b"root, but no more").expect("write");
        let from = [damaged.clone()];
        let sets = sets_written_again(&from, &ReadOptions::new());
        std::fs::remove_file(&damaged).ok();
        assert_eq!(sets.expect("left to the merge"), HashSet::new());
        let e = sets_written_again(std::slice::from_ref(&data), &ReadOptions::new())
            .expect_err("a directory");
        assert!(e.source_failed(), "{e:?}");
        assert!(e.to_string().contains(&*data.to_string_lossy()), "{e}");
    }

    /// The header of `nt` in the file at `path`.
    fn header_of(path: &Path) -> Vec<u8> {
        let file = File::open(path).expect("open");
        let root = file.root();
        let key = root.raw_keys().iter().find(|k| k.name == "nt").expect("nt");
        let object = file.read_object(key, "nt").expect("anchor");
        let mut mover = Mover::new(&file).expect("mover");
        Opened::new(&mut mover, object).expect("nt").header
    }

    /// The columns of fields added after the first entries take as many
    /// elements an entry as their field and those it is in repeat; one
    /// that adds a representation to a field is refused.
    #[test]
    fn deferred_columns_count_their_repetitions() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_extended.root");
        let file = File::open(&path).expect("open");
        let root = file.root();
        let key = root.raw_keys().iter().find(|k| k.name == "nt").expect("nt");
        let object = file.read_object(key, "nt").expect("anchor");
        let mut mover = Mover::new(&file).expect("mover");
        let read = Opened::new(&mut mover, object).expect("nt");
        let mut extension = read.footer.extension.clone();
        // `late` (1), `late_v`'s offsets (1), `late_a`'s ints (2): the
        // columns after `x`'s.
        let found = deferred(&read.header, &extension).expect("deferred");
        assert_eq!(found, [(1, 1), (2, 1), (4, 2)]);
        let column = extension
            .columns
            .iter_mut()
            .find(|c| c.first_element > 0)
            .expect("a deferred column");
        column.representation = 1;
        let e = deferred(&read.header, &extension).expect_err("representation");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            e.to_string(),
            "an RNTuple whose schema extension adds a column representation to a field: \
             rhizoid merges the columns of fields added after the first entries, not those \
             of another representation of a field it had"
        );
    }

    /// An attribute set's top fields are ROOT's three, those of `nt`
    /// are refused, saying so; a field missing from a file whose default
    /// value only C++ knows is refused too.
    #[test]
    fn attribute_sets_are_of_roots_fields() {
        let file = File::open(attributes_fixture()).expect("open");
        let nt = file.rntuple("nt").expect("nt");
        let e = attribute_entries(&nt).expect_err("not a set");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::Malformed,
                "an attribute set of the fields [\"x\"]: ROOT's are `_rangeStart`, \
                 `_rangeLen` and `_userData`"
                    .to_owned()
            )
        );
        let (starts, lens, fields) =
            attribute_entries(&nt.attributes("runs").expect("runs")).expect("runs");
        assert_eq!((starts, lens), (vec![0, 3], vec![3, 3]));
        let names: Vec<&str> = fields.iter().map(|(n, ..)| n.as_str()).collect();
        assert_eq!(names, ["tag", "run"]);
        let class = FieldType::Record(crate::columnar::Record::new("Calib"));
        let e = default_column("calib", &class, 2).expect_err("class");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::Unsupported,
                "field `calib` of the attribute set is not in every file, and holds class \
                 `Calib`, whose default value ROOT takes from C++: merge files whose sets have \
                 the same fields"
                    .to_owned()
            )
        );
        let variant = FieldType::Variant(vec![FieldType::of::<i32>()]);
        let e = default_column("v", &variant, 2).expect_err("variant");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::Unsupported,
                "field `v` of the attribute set is not in every file, and holds a \
                 `std::variant`, whose default value ROOT takes from C++: merge files whose \
                 sets have the same fields"
                    .to_owned()
            )
        );
    }

    /// The default value of each kind of field, of two entries, is what
    /// the writer takes for that kind: zeros, empty strings and empty
    /// collections, of classes and variants too.
    #[test]
    fn default_values_are_zeros_and_empty() {
        use crate::columnar::{Bitset, Owned, Record};
        use crate::ntuple::write::SetState;
        let class = FieldType::Record(Record::new("Hit").member("e", FieldType::of::<f32>()));
        let fields: Vec<(String, FieldType)> = vec![
            (
                "atomic".into(),
                FieldType::of::<core::sync::atomic::AtomicI32>(),
            ),
            ("bits".into(), FieldType::of::<Bitset<3>>()),
            ("owned".into(), FieldType::of::<Owned<i16>>()),
            ("text".into(), FieldType::of::<Option<String>>()),
            ("arrays".into(), FieldType::of::<[Vec<i32>; 2]>()),
            ("hits".into(), FieldType::Vec(Box::new(class))),
            ("pick".into(), FieldType::of::<Vec<BTreeMap<i8, u8>>>()),
        ];
        let path =
            std::env::temp_dir().join(format!("rhizoid-defaults-{}.root", std::process::id()));
        let mut file = WritableFile::create(&path, WriteOptions::new()).expect("create");
        let mut set =
            SetState::new(&mut file, 0, "s", fields.clone(), &RNTupleOptions::new()).expect("set");
        let values = fields
            .iter()
            .map(|(name, ty)| default_column(name, ty, 2).expect(name))
            .collect();
        set.add(&mut file, &[0, 0], &[0, 0], values)
            .expect("the writer takes the defaults");
        set.finish(&mut file).expect("finish");
        file.close().expect("written");
        std::fs::remove_file(&path).ok();
        assert_eq!(
            default_column("x", &FieldType::of::<[i8; 2]>(), 2).expect("array"),
            Column::Fixed {
                len: 2,
                values: Scalars::I8(vec![0; 4])
            }
        );
    }

    /// An attribute set's `_rangeStart` is a field of one column of 64-bit
    /// unsigned integers; another is refused, saying so.
    #[test]
    fn range_starts_are_columns_of_64_bit_integers() {
        let e = range_start(&header_of(&attributes_fixture())).expect_err("none");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::Malformed,
                "an attribute set without `_rangeStart`".to_owned()
            )
        );
        let path =
            std::env::temp_dir().join(format!("rhizoid-range-start-{}.root", std::process::id()));
        let f = crate::FileWriter::create(&path).expect("write");
        f.put_rntuple(
            "nt",
            [("_rangeStart", Column::from(vec![1_i64]))],
            RNTupleOptions::new(),
        )
        .expect("write");
        f.finish().expect("write");
        let e = range_start(&header_of(&path)).expect_err("signed");
        assert_eq!(
            (e.kind(), e.to_string()),
            (
                ErrorKind::Unsupported,
                "an attribute set whose `_rangeStart` is not one column of 64-bit integers"
                    .to_owned()
            )
        );
        let f = crate::FileWriter::create(&path).expect("write");
        f.put_rntuple(
            "nt",
            [("_rangeStart", Column::from(vec![1_u64]))],
            RNTupleOptions::new(),
        )
        .expect("write");
        f.finish().expect("write");
        assert_eq!(
            range_start(&header_of(&path)).expect("u64"),
            (0, kind::SPLIT_UINT64)
        );
        std::fs::remove_file(&path).ok();
    }

    /// The fixture's attribute set "runs", as its footer links to it.
    fn with_runs() -> format::AttributeSet {
        let file = File::open(attributes_fixture()).expect("open");
        let root = file.root();
        let key = root.raw_keys().iter().find(|k| k.name == "nt").expect("nt");
        let object = file.read_object(key, "nt").expect("anchor");
        let anchor = format::Anchor::decode(&object).expect("anchor");
        let mover = Mover::new(&file).expect("mover");
        let header = mover
            .envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)
            .expect("header");
        let (_, checksum) = format::envelope(&header, format::HEADER).expect("header");
        let footer = mover
            .envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)
            .expect("footer");
        let footer = format::Footer::decode(&footer, checksum).expect("footer");
        footer.attribute_sets.into_iter().next().expect("runs")
    }

    /// The message of the error `merge` and `compact` give for the file
    /// at `from`, if `kind`.
    fn refusals(from: &Path, kind: ErrorKind) -> (String, String) {
        let to = from.with_extension("out.root");
        let merged = merge([from], &to).expect_err("merge");
        let compacted = crate::compact(from, &to).expect_err("compact");
        assert_eq!(
            (merged.kind(), compacted.kind()),
            (kind, kind),
            "{merged} / {compacted}"
        );
        (merged.to_string(), compacted.to_string())
    }

    /// Attribute sets that cannot be merged or copied are refused, each
    /// saying why: two of one name, of a schema version not known, one
    /// with sets of its own (here, `nt` itself), one whose anchor is not a
    /// key's object, and a list that cannot be read.
    #[test]
    fn attribute_sets_that_cannot_be_carried_are_refused() {
        let dir = std::env::temp_dir().join(format!("rhizoid-merge-sets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let from = dir.join("sets.root");
        let in_file = format!("in file `{}`", from.display());
        let none = |_: &mut Vec<u8>, _| {};

        with_sets(&from, |sets, _| [sets, sets].concat(), none);
        let e = merge([&from], dir.join("out.root")).expect_err("two");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            format!("two attribute sets of this name (in key `nt/runs`, {in_file})")
        );

        with_sets(
            &from,
            |sets, _| {
                sets.iter()
                    .map(|s| format::AttributeSet {
                        version: (2, 0),
                        ..s.clone()
                    })
                    .collect()
            },
            none,
        );
        let e = merge([&from], dir.join("out.root")).expect_err("version");
        assert_eq!(e.kind(), ErrorKind::UnsupportedVersion);
        assert_eq!(
            e.to_string(),
            format!(
                "an attribute set of schema version 2.0: rhizoid merges 1.x only \
                 (in key `nt/runs`, {in_file})"
            )
        );

        let itself = |sets: &[format::AttributeSet], (at, len): (u64, u64)| {
            let set = sets.first().expect("runs");
            vec![format::AttributeSet {
                anchor_len: u32::try_from(len).expect("small"),
                locator: format::Locator::new(at, len),
                ..set.clone()
            }]
        };
        with_sets(&from, itself, none);
        let (merged, compacted) = refusals(&from, ErrorKind::Malformed);
        let want = format!("an attribute set with attribute sets (in key `nt/runs`, {in_file})");
        assert_eq!(
            (merged.as_str(), compacted.as_str()),
            (want.as_str(), want.as_str())
        );

        let shifted = |sets: &[format::AttributeSet], _| {
            let set = sets.first().expect("runs");
            let locator = format::Locator::new(set.locator.offset + 1, set.locator.nbytes - 1);
            vec![format::AttributeSet {
                locator,
                ..set.clone()
            }]
        };
        with_sets(&from, shifted, none);
        let e = crate::compact(&from, dir.join("out.root")).expect_err("not a key");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        let runs = with_runs();
        assert_eq!(
            e.to_string(),
            format!(
                "an attribute anchor of {} bytes at {} that is not the object of a key \
                 (in key `nt/runs`, {in_file})",
                runs.locator.nbytes - 1,
                runs.locator.offset + 1
            )
        );

        // At the object of a key, but not all of it.
        let cut = |sets: &[format::AttributeSet], _| {
            let set = sets.first().expect("runs");
            vec![format::AttributeSet {
                locator: format::Locator::new(set.locator.offset, set.locator.nbytes - 1),
                ..set.clone()
            }]
        };
        with_sets(&from, cut, none);
        let e = crate::compact(&from, dir.join("out.root")).expect_err("not all of a key's object");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");

        // A locator of a type of ROOT's object stores, which a file does
        // not have.
        let unknown = |footer: &mut Vec<u8>, checksum| {
            let read = format::Footer::decode(footer, checksum).expect("footer");
            let at = read.attribute_sets.first().expect("runs").locator.at;
            let kind_2 = -((2_i32 << 24) | 0xC);
            footer[at..at + 4].copy_from_slice(&kind_2.to_le_bytes());
            format::reseal(footer).expect("reseal");
        };
        with_sets(&from, |sets, _| sets.to_vec(), unknown);
        let (merged, compacted) = refusals(&from, ErrorKind::Unsupported);
        let want = format!(
            "an RNTuple whose attribute sets cannot be read: \
             RNTuple locator type 2 (object stores, …) (in key `nt`, {in_file})"
        );
        assert_eq!(
            (merged.as_str(), compacted.as_str()),
            (want.as_str(), want.as_str())
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Lists `levels` deep, each inside the one before, the innermost,
    /// with `baskets`, a branch's part with baskets (of none).
    fn nested_lists(levels: usize, baskets: bool) -> DynObject {
        let mut o = DynObject::new("TObjArray");
        if baskets {
            o = o.with("fBasketSeek", Scalars::I64(Vec::new()));
        }
        for _ in 1..levels {
            o = DynObject::new("TObjArray").with("fObjects", Value::List(vec![o.into()]));
        }
        o
    }

    /// Objects nested far deeper than a small thread's stack holds walked
    /// as it is (a damaged tree's, as deep as the decoder reads) are walked
    /// and joined there: past it, on threads of their own, asked for.
    #[test]
    fn deep_objects_are_walked_and_joined_on_a_small_stack() {
        let found = crate::streamer::on_small_stack(|| {
            let mut found = 0;
            each_branch(&mut nested_lists(4000, true), Deep::read(true), &mut |_| {
                found += 1;
                Ok(())
            })
            .expect("walked");
            let (mut a, b) = (nested_lists(4000, false), nested_lists(4000, false));
            let index = b.index();
            join(&mut a, &b, (0, &index, Deep::read(true))).expect("joined");
            found
        });
        assert_eq!(found, 1);
    }

    /// A branch joined with another holds the baskets of both, the second
    /// ones' entries after the first's, and their table ends at all the
    /// entries.
    #[test]
    fn basket_tables_end_at_all_the_entries() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let tree = File::open(path).expect("open").get_dyn("t").expect("tree");
        let branch = items(&tree, "fBranches")
            .iter()
            .find_map(Value::as_object)
            .expect("a branch");
        let entries = int(branch, "fEntries");
        let n = stored_baskets(branch).expect("baskets").len();
        let mut joined = branch.clone();
        join_baskets(&mut joined, branch, entries).expect("join");
        assert_eq!(
            int(&joined, "fWriteBasket"),
            i64::try_from(2 * n).expect("small")
        );
        let starts = ints(&joined, "fBasketEntry");
        assert_eq!(starts.get(2 * n), Some(&(2 * entries)));
        assert_eq!(starts.get(n), Some(&entries));
        // A slot for each basket, and one more, none of them in memory.
        assert_eq!(items(&joined, "fBaskets").len(), 2 * n + 1);
    }

    /// Branches of no baskets joined have none, and no end to their table,
    /// whatever entries they say they have.
    #[test]
    fn branches_of_no_baskets_join_to_none() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_tree.root");
        let tree = File::open(path).expect("open").get_dyn("t").expect("tree");
        let mut empty = items(&tree, "fBranches")
            .iter()
            .find_map(Value::as_object)
            .expect("a branch")
            .clone();
        empty
            .set("fWriteBasket", 0_i32)
            .set("fEntries", 3_i64)
            .set("fBasketBytes", Scalars::I32(Vec::new()))
            .set("fBasketEntry", Scalars::I64(Vec::new()))
            .set("fBasketSeek", Scalars::I64(Vec::new()));
        let mut joined = empty.clone();
        join_baskets(&mut joined, &empty, 3).expect("join");
        assert_eq!(int(&joined, "fWriteBasket"), 0);
        assert!(ints(&joined, "fBasketEntry").iter().all(|&e| e == 0));
        assert_eq!(items(&joined, "fBaskets").len(), 0);
    }

    /// The attribute set "runs" of the fixture, opened, and what copies it;
    /// its first page of `_rangeStart` of no bytes if `empty`.
    fn opened_runs(tag: &str, empty: bool) -> (Opened, Mover) {
        let runs = with_runs();
        let open = |path: &Path| {
            let file = File::open(path).expect("open");
            let mut mover = Mover::new(&file).expect("mover");
            mover.max_key = MAX_KEY_SIZE;
            let len = u64::from(runs.anchor_len);
            let object = mover
                .envelope(runs.locator.offset, runs.locator.nbytes, len)
                .expect("anchor");
            (Opened::new(&mut mover, object).expect("runs"), mover)
        };
        let (mut read, mover) = open(&attributes_fixture());
        if !empty {
            return (read, mover);
        }
        let link = read.footer.groups.first().expect("a group").page_list;
        let mut list = mover
            .envelope(link.locator.offset, link.locator.nbytes, link.len)
            .expect("list");
        let (column, _) = range_start(&read.header).expect("_rangeStart");
        let clusters = format::page_list(&list, read.checksum).expect("list");
        let page = &clusters[0].columns[column].pages[0];
        page.locator.rewrite(&mut list, 0, 0).expect("rewrite");
        format::reseal(&mut list).expect("reseal");
        let mut bytes = std::fs::read(attributes_fixture()).expect("read");
        let (at, len) = (bytes.len() as u64, list.len() as u64);
        bytes.extend_from_slice(&list);
        let path =
            std::env::temp_dir().join(format!("rhizoid-runs-{tag}-{}.root", std::process::id()));
        std::fs::write(&path, bytes).expect("write");
        let (_, mover) = open(&path);
        read.footer.groups[0].page_list = format::EnvLink {
            len,
            locator: format::Locator::new(at, len),
        };
        (read, mover)
    }

    /// Adds the clusters of `read` to those of none, `shift` applied.
    fn appended(
        (read, mut mover): (Opened, Mover),
        shift: Option<(usize, u16, u64)>,
    ) -> Result<u64> {
        let mut out = WritableFile::to_sink(
            Box::new(crate::io::MemorySink::new()),
            "out.root",
            WriteOptions::default(),
        )?;
        let mut all = read.start(&mut out, &mut mover, 0)?;
        append_clusters(&mut out, &mut mover, 0, &mut all, &read, shift)?;
        Ok(all.entries)
    }

    /// An attribute set whose fields are not those of the same set before
    /// is not copied after it. Which sets are of other fields is known
    /// before anything is merged: here none is said to be, as when a file
    /// changes after that.
    #[test]
    fn attribute_sets_that_changed_are_refused() {
        let open = |name: &str| {
            let path = attributes_fixture().with_file_name(name);
            File::open(path).expect("open")
        };
        let first = open("root_ntuple_attributes.root");
        let sink = |options| {
            let sink = Box::new(crate::io::MemorySink::new());
            WritableFile::to_sink(sink, "out.root", options)
        };
        let none = (MergeOptions::new(), HashSet::new());
        let mut merge = Merge::new(&first, none, false, sink).expect("merge");
        merge.add(&first).expect("the first");
        merge.add(&first).expect("of the same fields");
        let e = merge
            .add(&open("root_ntuple_attributes_other.root"))
            .expect_err("of others");
        assert_eq!(e.kind(), ErrorKind::Malformed);
        assert_eq!(
            e.to_string(),
            "an attribute set whose fields or columns changed while it was merged \
             (in key `nt/runs`)"
        );
    }

    /// Entry numbers made no larger are copied as they are stored, without
    /// a look at them: only those made larger are written again, which a
    /// column of another type cannot be.
    #[test]
    fn entry_numbers_made_no_larger_are_copied() {
        let runs = || opened_runs("same", false);
        let (column, kind) = range_start(&runs().0.header).expect("_rangeStart");
        assert_eq!(appended(runs(), Some((column, 0, 0))).expect("copied"), 2);
        let e = appended(runs(), Some((column, 0, 1))).expect_err("another type");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert_eq!(
            appended(runs(), Some((column, kind, 1))).expect("larger"),
            2
        );
    }

    /// A page of no bytes is nowhere, and has no entry numbers to write
    /// again.
    #[test]
    fn pages_of_no_bytes_are_not_written_again() {
        let runs = opened_runs("empty", true);
        let (column, kind) = range_start(&runs.0.header).expect("_rangeStart");
        assert_eq!(appended(runs, Some((column, kind, 5))).expect("skipped"), 2);
        let name = format!("rhizoid-runs-empty-{}.root", std::process::id());
        std::fs::remove_file(std::env::temp_dir().join(name)).ok();
    }

    /// What an attribute set's fields are is told from its `_userData` at
    /// the top, not from a field of that name in it.
    #[test]
    fn user_fields_may_be_named_as_the_one_that_holds_them() {
        let fields = [
            ("_userData".to_owned(), FieldType::of::<i32>()),
            ("run".to_owned(), FieldType::of::<i32>()),
        ];
        let header = crate::ntuple::write::set_header("s", &fields).expect("header");
        let header = format::Header::decode(&header).expect("header");
        let said = user_fields(&header.schema, &format::Schema::default()).expect("fields");
        let names: Vec<&str> = said
            .iter()
            .map(|s| s.split(' ').next().unwrap_or_default())
            .collect();
        assert_eq!(names, ["`_userData`", "`run`"]);
    }

    /// An empty collection of variants is the default value of one, though
    /// a variant has none that rhizoid knows.
    #[test]
    fn empty_collections_of_variants_are_default_values() {
        let variant = FieldType::Variant(vec![FieldType::of::<i32>(), FieldType::of::<f64>()]);
        let many = FieldType::Vec(Box::new(variant));
        let column = default_column("v", &many, 2).expect("empty");
        let empty = |items: &Column| {
            matches!(items, Column::Union { tags, alternatives }
                if tags.is_empty() && alternatives.len() == 2)
        };
        assert!(
            matches!(&column, Column::List { offsets, items }
                if *offsets == [0, 0, 0] && empty(items)),
            "{column:?}"
        );
    }

    /// A sink that keeps nothing: what would be written past 2 GiB.
    struct Nowhere;

    impl crate::io::WriteAt for Nowhere {
        fn write_all_at(&mut self, _: rhizoid_source::FileOffset, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A file to write to that has `processes`.
    fn having(processes: &[&KeyHeader]) -> WritableFile {
        let mut out =
            WritableFile::to_sink(Box::new(Nowhere), "out.root", WriteOptions::new()).expect("out");
        for process in processes {
            out.list_key(0, (*process).clone());
        }
        out
    }

    /// The largest number of a process in `out`.
    fn last_process(out: &WritableFile) -> Option<u16> {
        let last = processes_of(&out.dirs[0].keys).pop_last();
        last.map(|(number, _)| number)
    }

    /// The file of `root_process_references.C` of tag 1, copied into `out`,
    /// as if it had the processes `all`, or its own.
    fn with_references(out: &WritableFile, all: Option<&[(u16, &KeyHeader)]>) -> Mover {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_process_references_1.root");
        let file = File::open(path).expect("open");
        let mut mover = Mover::new(&file).expect("mover").among_others(out);
        if let Some(all) = all {
            let all = all.iter().map(|&(n, key)| (n, key.clone()));
            mover.processes = Arc::new(all.collect());
        }
        mover
    }

    /// The process of that file, and the same of the title `title`.
    fn process(title: &str) -> (KeyHeader, KeyHeader) {
        let own = with_references(&having(&[]), None).processes[&0].clone();
        let other = KeyHeader {
            title: title.to_owned(),
            ..own.clone()
        };
        (own, other)
    }

    /// A process there before, of another title, takes the number: an object
    /// is then given the next, and refused if it is not known what it
    /// names. A number that no process has becomes that of none.
    #[test]
    fn references_take_the_numbers_there() {
        let (_, mut other) = process("another");
        let mut alone = having(&[]);
        let mut mover = with_references(&alone, None);
        let mut key = mover.file.root().raw_keys()[0].clone();
        // Of a key that adds 1 to the numbers, the one stored is 65535.
        key.pid_offset = 1;
        let named = || Some(vec![(1, u16::MAX)]);
        let mut object = [9; 4];
        let changed = mover.rename_processes(&mut alone, &mut key, &mut object, named());
        assert!(!changed.expect("the same number"));
        assert_eq!((object, key.pid_offset), ([9; 4], 1));
        assert_eq!(last_process(&alone), Some(0));
        let changed = mover.rename_processes(&mut alone, &mut key, &mut object, None);
        assert!(!changed.expect("whatever it names"));

        let mut among = having(&[&other]);
        let mut mover = with_references(&among, None);
        let e = mover.rename_processes(&mut among, &mut key, &mut object, None);
        let e = e.expect_err("not known");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.to_string().contains("not all decoded"), "{e}");
        assert_eq!(last_process(&among), Some(0), "nothing is written");
        let changed = mover.rename_processes(&mut among, &mut key, &mut object, named());
        assert!(changed.expect("another number"));
        assert_eq!((object, key.pid_offset), ([9, 0, 1, 9], 0));
        assert_eq!(last_process(&among), Some(1));
        assert_eq!(mover.shift_processes(&mut among).expect("there"), 1);
        assert_eq!(last_process(&among), Some(1));

        let lost = Some(vec![(0, 3), (2, 0)]);
        let changed = mover.rename_processes(&mut among, &mut key, &mut object, lost);
        assert!(changed.expect("no such process"));
        assert_eq!(object, [0xff, 0xff, 0, 1]);
        assert_eq!(last_process(&among), Some(1), "nothing is written");

        // The largest number is that of no process, and the one before it is
        // taken: no room for one more.
        other.name = "ProcessID65534".to_owned();
        let mut full = having(&[&other]);
        let mut mover = with_references(&full, None);
        let e = mover.rename_processes(&mut full, &mut key, &mut object, Some(vec![(0, 0)]));
        assert_eq!(e.expect_err("full").kind(), ErrorKind::LimitExceeded);
        let e = mover.shift_processes(&mut full).expect_err("full");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
    }

    /// Of the cycles of a process the last is its, in any order.
    #[test]
    fn the_last_cycle_of_a_process_is_taken() {
        let (first, _) = process("");
        let mut last = first.clone();
        last.cycle += 1;
        for keys in [[first.clone(), last.clone()], [last.clone(), first]] {
            assert_eq!(processes_of(&keys)[&0].cycle, last.cycle);
        }
    }

    /// A file of `hadd` has a process again with each tree: under each
    /// number, or, of what an object names, once.
    #[test]
    fn a_process_of_two_numbers_is_found_by_both() {
        let (own, other) = process("other");
        let twice = [(0, &own), (1, &own)];
        let named = || Some(vec![(0, 0), (2, 1)]);
        let mut out = having(&[]);
        let mut mover = with_references(&out, Some(&twice));
        let mut key = mover.file.root().raw_keys()[0].clone();
        let mut object = [0, 0, 0, 1];
        let changed = mover.rename_processes(&mut out, &mut key, &mut object, named());
        assert!(changed.expect("one process"));
        assert_eq!(object, [0; 4]);
        assert_eq!(last_process(&out), Some(0));

        let mut out = having(&[]);
        let mut mover = with_references(&out, Some(&twice));
        assert_eq!(mover.shift_processes(&mut out).expect("written"), 0);
        assert_eq!(last_process(&out), Some(1));
        let mut object = [0, 0, 0, 1];
        let changed = mover.rename_processes(&mut out, &mut key, &mut object, named());
        assert!(!changed.expect("both are there"));

        // Another process first: both after it, and found there again.
        let mut out = having(&[&other]);
        for _ in 0..2 {
            let mut mover = with_references(&out, Some(&twice));
            for _ in 0..2 {
                assert_eq!(mover.shift_processes(&mut out).expect("written"), 1);
                assert_eq!(last_process(&out), Some(2));
            }
        }
    }

    /// Where the processes of a tree's file are by no one difference in
    /// number, all are written after those there.
    #[test]
    fn processes_apart_are_written_again_together() {
        let (own, second) = process("second");
        let mut out = having(&[&second]);
        let mut mover = with_references(&out, Some(&[(0, &own), (1, &second)]));
        assert_eq!(mover.shift_processes(&mut out).expect("written"), 1);
        assert_eq!(last_process(&out), Some(2));

        // The first is there, and the number after it is another's.
        let mut third = own.clone();
        (third.name, third.title) = ("ProcessID3".to_owned(), "third".to_owned());
        out.list_key(0, third.clone());
        let mut mover = with_references(&out, Some(&[(0, &own), (1, &second), (2, &own)]));
        assert_eq!(mover.shift_processes(&mut out).expect("written"), 4);
        assert_eq!(last_process(&out), Some(6));

        // One of number 7 alone keeps it where that is free.
        third.title = "fourth".to_owned();
        let mut mover = with_references(&out, Some(&[(7, &third)]));
        assert_eq!(mover.shift_processes(&mut out).expect("written"), 0);
        assert_eq!(last_process(&out), Some(7));
    }

    /// The processes (`TProcessID`s) written past 2 GiB have long keys.
    #[test]
    fn processes_past_2_gib_have_long_keys() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_branch_ref.root");
        let file = File::open(path).expect("open");
        for (end, version) in [
            (1_u64 << 20, KEY_VERSION),
            (3 << 30, KEY_VERSION + LARGE_KEY),
        ] {
            let mut merge = Merge::new(
                &file,
                (MergeOptions::new(), HashSet::new()),
                true,
                |options| WritableFile::to_sink(Box::new(Nowhere), "out.root", options),
            )
            .expect("merge");
            merge.out.end = rhizoid_source::FileOffset::new(end);
            let mover = Mover::new(&file).expect("mover");
            let mut mover = mover.among_others(&merge.out);
            assert!(mover.keep_numbers(&mut merge.out).expect("written"));
            let keys = &merge.out.dirs[0].keys;
            assert_eq!(keys.len(), 1, "{keys:?}");
            let key = &keys[0];
            assert_eq!((key.name.as_str(), key.version), ("ProcessID0", version));
            assert_eq!(key.seek_key.get(), end);
            let len = KeyHeader::encoded_len(&key.class_name, &key.name, &key.title, end > 1 << 30);
            assert_eq!(usize::from(key.key_len), len);
        }
    }

    /// The branch `own` of 2 entries, as [`short_branch`] takes it.
    fn short_of(holds: Value, written: i32, kept: Value) -> Option<(String, i64)> {
        use crate::tree::stored::obj_array;
        let branch = DynObject::new("TBranch")
            .with("fName", "b")
            .with("fEntries", 2_i64)
            .with("fWriteBasket", written)
            .with("fBasketSeek", Scalars::I64(Vec::new()))
            .with("fBaskets", obj_array(0, vec![kept]))
            .with("fBranches", obj_array(0, vec![holds]));
        short_branch(&branch, 5, Deep::read(true)).expect("walked")
    }

    /// A branch with fewer entries than its tree is short, unless it only
    /// holds others: it has no basket, on disk or in the tree's object.
    #[test]
    fn branches_that_only_hold_others_are_not_short() {
        let inner = || Value::from(DynObject::new("TBranch"));
        let basket = || Value::from(DynObject::new("TBasket"));
        let short = Some(("b".to_owned(), 2));
        assert_eq!(short_of(Value::Null, 0, Value::Null), short);
        assert_eq!(short_of(inner(), 0, Value::Null), None);
        assert_eq!(short_of(inner(), 1, Value::Null), short);
        assert_eq!(short_of(inner(), 2, Value::Null), short);
        assert_eq!(short_of(inner(), 0, basket()), short);
    }

    /// A tree of no entries adds none: it follows one with a short branch,
    /// which a tree of one entry does not.
    #[test]
    fn trees_of_no_entries_follow_short_branches() {
        use crate::tree::stored::obj_array;
        let tree = |entries: i64, own: i64| {
            let branch = DynObject::new("TBranch")
                .with("fName", "b")
                .with("fEntries", own)
                .with("fWriteBasket", 0_i32)
                .with("fBasketSeek", Scalars::I64(Vec::new()));
            DynObject::new("TTree")
                .with("fName", "t")
                .with("fEntries", entries)
                .with("fBranches", obj_array(0, vec![branch.into()]))
        };
        let mut all = tree(5, 2);
        join_trees(&mut all, &tree(0, 0), Deep::read(true)).expect("nothing added");
        assert_eq!(int(&all, "fEntries"), 5);
        let e = join_trees(&mut all, &tree(1, 1), Deep::read(true)).expect_err("short");
        assert_eq!(e.kind(), ErrorKind::Unsupported);
    }

    /// Joins `b` to `a`.
    fn joined(a: &DynObject, b: &DynObject) -> Result<DynObject> {
        let mut a = a.clone();
        join(&mut a, b, (0, &b.index(), Deep::read(true)))?;
        Ok(a)
    }

    /// Branches and leaves that differ in a number that says their type
    /// alone are not joined, nor leaves that differ in their title alone
    /// (their dimensions). A branch's title is its user's: the first is
    /// kept, as ROOT's `hadd` keeps it.
    #[test]
    fn branches_and_leaves_of_other_types_are_refused() {
        for class in ["TBranchElement", "TLeafI"] {
            let one = |title: &str, id: i32| {
                DynObject::new(class)
                    .with("fName", "x")
                    .with("fTitle", title)
                    .with("fID", id)
            };
            joined(&one("x/I", 1), &one("x/I", 1)).expect("alike");
            let e = joined(&one("x/I", 1), &one("x/I", 2)).expect_err("unlike");
            assert_eq!(e.kind(), ErrorKind::InvalidInput);
            assert_eq!(
                e.to_string(),
                format!("`x` ({class}) has the `fID` `2` here, and `1` in the files before")
            );
        }
        let titled = |class: &str, title: &str| {
            DynObject::new(class)
                .with("fName", "x")
                .with("fTitle", title)
        };
        let e = joined(&titled("TLeafI", "x[2]"), &titled("TLeafI", "x[3]")).expect_err("unlike");
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            e.to_string(),
            "`x` (TLeafI) has the `fTitle` `x[3]` here, and `x[2]` in the files before"
        );
        for class in ["TBranch", "TBranchElement"] {
            let all = joined(&titled(class, "energy"), &titled(class, "energy in MeV"));
            assert_eq!(text(&all.expect("joined"), "fTitle"), "energy");
        }
        // Leaves of one class are of a sign; ROOT marks not every member's.
        let signed = |class: &str, unsigned: bool| {
            DynObject::new(class)
                .with("fName", "x")
                .with("fIsUnsigned", unsigned)
        };
        joined(&signed("TLeafI", true), &signed("TLeafI", false)).expect_err("unlike");
        let member = "TLeafElement";
        joined(&signed(member, true), &signed(member, false)).expect("a member");
        // What is neither may say what it will.
        let list = |title: &str| DynObject::new("TObjArray").with("fTitle", title);
        joined(&list("a"), &list("b")).expect("not a branch");
    }

    /// The largest and the smallest value of a leaf, the longest string of
    /// a leaf of strings and the longest collection of a branch are those
    /// of both files; the length of another leaf is its own.
    #[test]
    fn leaves_keep_the_largest_and_the_smallest() {
        let one = |class: &str, (max, min, len): (i32, i32, i32)| {
            DynObject::new(class)
                .with("fMaximum", max)
                .with("fMinimum", min)
                .with("fLen", len)
        };
        let of = |class: &str, a, b| {
            let all = joined(&one(class, a), &one(class, b)).expect("joined");
            ["fMaximum", "fMinimum", "fLen"].map(|m| int(&all, m))
        };
        let (wide, narrow) = ((9, -9, 7), (5, -5, 3));
        assert_eq!(of("TLeafC", narrow, wide), [9, -9, 7]);
        assert_eq!(of("TLeafC", wide, narrow), [9, -9, 7]);
        assert_eq!(of("TLeafI", narrow, wide), [9, -9, 3]);
        assert_eq!(of("TLeafI", wide, narrow), [9, -9, 7]);
        assert_eq!(of("TBranchElement", narrow, wide), [9, -5, 3]);
        assert_eq!(of("TBranch", narrow, wide), [5, -5, 3]);
        // Integers past 2^53 that are one `f64` are told apart, and floats
        // are compared as they are.
        let values = |class: &str, max: Value, min: Value| {
            DynObject::new(class)
                .with("fMaximum", max)
                .with("fMinimum", min)
        };
        let big = 1_i64 << 53;
        let widest = values("TLeafL", Value::I64(big + 1), Value::I64(-big - 1));
        let narrowest = values("TLeafL", Value::I64(big), Value::I64(-big));
        let floats = [
            values("TLeafF", Value::F32(0.5), Value::F32(0.25)),
            values("TLeafF", Value::F32(0.75), Value::F32(0.125)),
        ];
        for (narrow, wide) in [(&narrowest, &widest), (&floats[0], &floats[1])] {
            for (a, b) in [(narrow, wide), (wide, narrow)] {
                let all = joined(a, b).expect("joined");
                for member in ["fMaximum", "fMinimum"] {
                    assert_eq!(all.get(member), wide.get(member), "{member}");
                }
            }
        }
        // One that has no such member is given none.
        let all = joined(&DynObject::new("TLeafI"), &one("TLeafI", wide)).expect("joined");
        assert_eq!(all.get("fMaximum"), None);
    }

    /// The clusters of a tree after its ranges, of no size of their own,
    /// are one more range; ranges that end at its entries have none after.
    #[test]
    fn clusters_after_the_ranges_are_one_more() {
        let tree = |ends: Vec<i64>, sizes: Vec<i64>| {
            DynObject::new("TTree")
                .with("fEntries", 10_i64)
                .with("fAutoFlush", 0_i64)
                .with("fNClusterRange", i32::try_from(ends.len()).expect("small"))
                .with("fClusterRangeEnd", Scalars::I64(ends))
                .with("fClusterSize", Scalars::I64(sizes))
        };
        let ranges = |b: &DynObject| {
            let mut all = tree(vec![9], vec![5]);
            join_clusters(&mut all, b, 10).expect("joined");
            (
                int(&all, "fNClusterRange"),
                ints(&all, "fClusterRangeEnd"),
                ints(&all, "fClusterSize"),
            )
        };
        let same = ranges(&tree(vec![9], vec![2]));
        assert_eq!(same, (2, vec![9, 19], vec![5, 2]));
        let after = ranges(&tree(Vec::new(), Vec::new()));
        assert_eq!(after, (2, vec![9, 19], vec![5, 10]));
    }

    /// A tree's index, emptied, is of the types it was.
    #[test]
    fn emptied_arrays_keep_their_type() {
        let tree = |values: Scalars| {
            let array = DynObject::new("TArray").with("fArray", values);
            DynObject::new("TTree").with("fIndexValues", array)
        };
        for (values, empty) in [
            (Scalars::F64(vec![1.0]), Scalars::F64(Vec::new())),
            (Scalars::I32(vec![1]), Scalars::I32(Vec::new())),
        ] {
            let array = empty_like(&tree(values), "fIndexValues");
            let array = array.as_object().expect("an array");
            assert_eq!(array.get("fArray"), Some(&Value::Array(empty)));
        }
    }
}
