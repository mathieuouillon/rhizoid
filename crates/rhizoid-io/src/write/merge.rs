//! [`merge`]: the trees and the `RNTuple`s of several files as one of each,
//! without decompressing them. Baskets and pages are copied as they are
//! stored, as [`compact`](super::compact) copies them; what lists them is
//! written again, for all of them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::compact::{Mover, rewrite_anchor, unsupported};
use super::{EnvelopeRecord, WritableFile, WriteOptions};
use crate::compress::Compression;
use crate::core::error::{Context, Error, ErrorKind, Result};
use crate::core::key::KeyHeader;
use crate::file::{Directory, File, split_cycle};
use crate::ntuple::format;
use crate::streamer::{DynObject, Scalars, Value};

/// The fewest slots ROOT gives a branch's table of baskets.
const MIN_MAX_BASKETS: usize = 10;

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

/// Options for [`merge`].
#[derive(Clone, Debug, Default)]
pub struct MergeOptions {
    repeated: Repeated,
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

    /// Merges the files `from` into `to`; see [`merge`].
    ///
    /// # Errors
    ///
    /// As [`merge`].
    pub fn merge<P: AsRef<Path>>(
        self,
        from: impl IntoIterator<Item = P>,
        to: impl AsRef<Path>,
    ) -> Result<u64> {
        let from: Vec<PathBuf> = from.into_iter().map(|p| p.as_ref().to_owned()).collect();
        let to = to.as_ref();
        // It would take the place of one of those read.
        if let Ok(to) = to.canonicalize()
            && from.iter().any(|f| f.canonicalize().is_ok_and(|f| f == to))
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "files are merged into another file, not into one of them",
            ));
        }
        if from.is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput, "no files to merge"));
        }
        super::replace(to, |create| {
            let mut merge: Option<Merge> = None;
            for path in &from {
                let in_file = |e: Error| e.with_context(Context::Key(path.display().to_string()));
                let file = File::open(path)?;
                let merge = match &mut merge {
                    Some(merge) => merge,
                    None => merge.insert(Merge::new(&file, self.clone(), &mut *create)?),
                };
                merge.add(&file).map_err(in_file)?;
            }
            merge
                .ok_or_else(|| Error::malformed("a merge of no file"))?
                .finish()
        })
    }
}

/// Merges the files `from` into a new one, `to`: the trees and the
/// `RNTuple`s of one path become one, the entries of each file after those
/// of the files before it. Other objects are copied; one that several files
/// have is refused, unless it is the same in all of them
/// ([`MergeOptions::repeated`] says otherwise). Returns the length of `to`.
///
/// Nothing is decompressed but the objects that list baskets and pages, so
/// this is fast, and what is stored keeps its bytes. Only the last cycle of a
/// name is merged. A tree's index is left out.
///
/// ```
/// # let dir = std::env::temp_dir().join(format!("rhizoid-doc-merge-{}", std::process::id()));
/// # std::fs::create_dir_all(&dir)?;
/// # std::env::set_current_dir(&dir)?;
/// for run in 1..=3 {
///     rhizoid_io::create(format!("run{run}.root"), |f| {
///         f.put_tree("Events", [("run", vec![run; 10].into())])
///     })?;
/// }
/// rhizoid_io::merge(["run1.root", "run2.root", "run3.root"], "all.root")?;
///
/// let tree = rhizoid_io::File::open("all.root")?.tree("Events")?;
/// assert_eq!(tree.len(), 30);
/// assert_eq!(tree.column::<i32>("run")?.read(9..11)?, [1, 2]);
/// # std::env::set_current_dir(std::env::temp_dir())?;
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// `InvalidInput` for no file, if `to` is one of them, and for trees or
/// `RNTuple`s whose branches or fields differ; `AlreadyExists` for an object
/// that several files have; `ClassMismatch` for a name that stands for
/// different things; `Unsupported` for what [`compact`](super::compact)
/// refuses, a tree that keeps baskets in itself, an `RNTuple` whose schema
/// was extended, and classes that the files describe differently under one
/// version. On an error `to` is as it was.
pub fn merge<P: AsRef<Path>>(
    from: impl IntoIterator<Item = P>,
    to: impl AsRef<Path>,
) -> Result<u64> {
    MergeOptions::new().merge(from, to)
}

/// An object, an `RNTuple` or a tree being merged.
enum Item {
    /// Its object's bytes, hashed.
    Object(u128),
    Tree(Box<DynObject>),
    RNTuple(Box<Ntuple>),
    Directory(usize),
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
    /// How many elements each column has.
    elements: Vec<u64>,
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
}

fn differ(message: String) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

impl Merge {
    fn new(
        first: &File,
        options: MergeOptions,
        create: impl FnOnce(WriteOptions) -> Result<WritableFile>,
    ) -> Result<Self> {
        let setting = first.header().compression_setting();
        let write = WriteOptions::new()
            .title(first.title())
            .compression(Compression::try_from(setting).unwrap_or_default());
        Ok(Self {
            out: create(write)?,
            options,
            items: HashMap::new(),
            order: Vec::new(),
            entered: HashSet::new(),
        })
    }

    fn add(&mut self, file: &File) -> Result<()> {
        let set = file.streamer_set()?;
        self.out.add_descriptions(&set)?;
        let mut mover = Mover::new(file)?;
        self.entered.clear();
        self.directory(&mut mover, &file.root(), 0)
    }

    fn directory(&mut self, mover: &mut Mover<'_>, dir: &Directory, at: usize) -> Result<()> {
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
        mover: &mut Mover<'_>,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
    ) -> Result<()> {
        let place = (at, key.name.clone());
        let found = self.items.remove(&place);
        if let Some((class, _)) = &found
            && *class != key.class_name
        {
            return Err(Error::new(
                ErrorKind::ClassMismatch,
                format!("a {} here, and a {class} in a file before", key.class_name),
            ));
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
            self.ntuple(mover, key, at, &mut ntuple)?;
            Item::RNTuple(ntuple.ok_or_else(|| Error::malformed("an RNTuple not read"))?)
        } else if mover.is_tree(&key.class_name) {
            let tree = self.tree(mover, dir, key, at)?;
            match found {
                Some(Item::Tree(mut all)) => {
                    join_trees(&mut all, &tree)?;
                    Item::Tree(all)
                }
                _ => Item::Tree(Box::new(tree)),
            }
        } else {
            self.object(mover, key, at, found.as_ref())?
        };
        if new && matches!(item, Item::Tree(_) | Item::RNTuple(_)) {
            self.order.push(place.clone());
        }
        self.items.insert(place, (key.class_name.clone(), item));
        Ok(())
    }

    /// Copies an object, unless it is not to be kept again.
    fn object(
        &mut self,
        mover: &mut Mover<'_>,
        key: &KeyHeader,
        at: usize,
        found: Option<&Item>,
    ) -> Result<Item> {
        let bytes = mover.file.read_object(key, &key.name)?;
        let hash = xxhash_rust::xxh3::xxh3_128(&bytes);
        if let Some(&Item::Object(first)) = found {
            match self.options.repeated {
                _ if first == hash => return Ok(Item::Object(first)),
                Repeated::First => return Ok(Item::Object(first)),
                Repeated::Cycles => {}
                Repeated::Refuse => {
                    return Err(Error::new(
                        ErrorKind::AlreadyExists,
                        format!(
                            "another {} of this name is in a file before; \
                             `MergeOptions::repeated` says which to keep",
                            key.class_name
                        ),
                    ));
                }
            }
        }
        let cycle = self.out.next_cycle(at, &key.name)?;
        let copied = mover.key(&mut self.out, key, at, cycle)?;
        self.out.list_key(at, copied);
        Ok(Item::Object(hash))
    }

    /// A tree whose baskets are copied: its object, with their new places.
    fn tree(
        &mut self,
        mover: &mut Mover<'_>,
        dir: &Directory,
        key: &KeyHeader,
        at: usize,
    ) -> Result<DynObject> {
        let mut tree = dir.get_dyn(&format!("{};{}", key.name, key.cycle))?;
        let entries = tree.get("fEntries").and_then(Value::as_i64);
        let entries = entries.ok_or_else(|| unsupported("a tree of an old version of ROOT"))?;
        if tree.get("fBranchRef").is_some_and(|b| !b.is_null()) {
            return Err(unsupported("a tree with a branch of references"));
        }
        let mut seeks = Vec::new();
        each_branch(&mut tree, &mut |branch| {
            let n = baskets_of(branch, entries)?;
            let places = ints(branch, "fBasketSeek");
            for &seek in places.iter().take(n) {
                let seek = u64::try_from(seek).ok().filter(|&s| mover.is_record(s));
                seeks.push(seek.ok_or_else(|| {
                    unsupported("a tree with a basket where this file has no record")
                })?);
            }
            Ok(())
        })?;
        let places = mover.records(&mut self.out, at, &seeks)?;
        each_branch(&mut tree, &mut |branch| {
            let n = baskets_of(branch, entries)?;
            let mut table = ints(branch, "fBasketSeek");
            for place in table.iter_mut().take(n) {
                let to = u64::try_from(*place).ok().and_then(|s| places.get(&s));
                let to = to.and_then(|&to| i64::try_from(to).ok());
                *place = to.ok_or_else(|| Error::malformed("a basket that was not copied"))?;
            }
            branch.set("fBasketSeek", Scalars::I64(table));
            Ok(())
        })?;
        Ok(tree)
    }

    /// Adds the clusters of an `RNTuple`, whose pages are copied, to those
    /// of the files before.
    fn ntuple(
        &mut self,
        mover: &mut Mover<'_>,
        key: &KeyHeader,
        at: usize,
        ntuple: &mut Option<Box<Ntuple>>,
    ) -> Result<()> {
        let object = mover.file.read_object(key, &key.name)?;
        let anchor = format::Anchor::decode(&object)?;
        let header = mover.envelope(anchor.seek_header, anchor.nbytes_header, anchor.len_header)?;
        let (_, checksum) = format::envelope(&header, format::HEADER)?;
        let schema = format::schema_bytes(&header)?.to_vec();
        let footer = mover.envelope(anchor.seek_footer, anchor.nbytes_footer, anchor.len_footer)?;
        let footer = format::Footer::decode(&footer, checksum)?;
        if footer.attribute_sets > 0 {
            return Err(unsupported("an RNTuple with attribute sets"));
        }
        if footer.extension != format::Schema::default() {
            return Err(unsupported("an RNTuple whose schema was extended"));
        }
        let all = match ntuple {
            Some(all) if all.schema != schema => {
                return Err(differ(
                    "the fields or columns of the RNTuple differ from those in a file before"
                        .to_owned(),
                ));
            }
            Some(all) => all,
            None => ntuple.insert(Box::new(Ntuple {
                seek_header: mover.header(&mut self.out, at, &anchor)?,
                anchor: object,
                checksum,
                schema,
                groups: Vec::new(),
                entries: 0,
                elements: Vec::new(),
            })),
        };
        let before = (all.entries, all.elements.clone());
        let too_many = || Error::new(ErrorKind::LimitExceeded, "too many entries");
        for group in &footer.groups {
            let (mut list, clusters) =
                mover.page_list(&mut self.out, at, group.page_list, checksum)?;
            // The header it belongs to, then each cluster's first entry and
            // each column's first element.
            super::compact::put(&mut list, 8, &all.checksum.to_le_bytes())?;
            for cluster in &clusters {
                let first = before.0.checked_add(cluster.first_entry);
                let first = first.ok_or_else(too_many)?;
                super::compact::put(&mut list, cluster.at, &first.to_le_bytes())?;
                all.entries = all.entries.max(first.saturating_add(cluster.entries));
                if all.elements.len() < cluster.columns.len() {
                    all.elements.resize(cluster.columns.len(), 0);
                }
                for (i, (column, total)) in
                    cluster.columns.iter().zip(&mut all.elements).enumerate()
                {
                    let Some(first) = column.first_element else {
                        return Err(unsupported("an RNTuple with suppressed columns"));
                    };
                    let shift = before.1.get(i).copied().unwrap_or(0);
                    let first = shift.checked_add(first).ok_or_else(too_many)?;
                    let stored = i64::try_from(first).map_err(|_| too_many())?;
                    super::compact::put(&mut list, column.at, &stored.to_le_bytes())?;
                    let own: u64 = column.pages.iter().map(|p| p.elements).sum();
                    *total = (*total).max(first.saturating_add(own));
                }
            }
            format::reseal(&mut list)?;
            let written = self.out.append_envelope(at, &list)?;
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

    /// Writes the trees and the `RNTuple`s, and closes the file.
    fn finish(mut self) -> Result<()> {
        for (dir, name) in core::mem::take(&mut self.order) {
            match self.items.remove(&(dir, name.clone())) {
                Some((_, Item::Tree(tree))) => self.out.put_dyn(dir, &name, &tree)?,
                Some((_, Item::RNTuple(ntuple))) => self.write_ntuple(dir, &name, *ntuple)?,
                _ => {}
            }
        }
        self.out.close()
    }

    fn write_ntuple(&mut self, dir: usize, name: &str, ntuple: Ntuple) -> Result<()> {
        let footer = crate::ntuple::write::footer(ntuple.checksum, &ntuple.groups)?;
        let written: EnvelopeRecord = self.out.append_envelope(dir, &footer)?;
        let mut anchor = ntuple.anchor;
        rewrite_anchor(&mut anchor, ntuple.seek_header, written)?;
        // Under a key of its own: that of the first file may be too short
        // for where the file ends now.
        self.out.put_anchor(dir, name, &anchor)
    }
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
        let key =
            key.ok_or_else(|| Error::new(ErrorKind::NotFound, format!("no key `{path}` to copy")))?;
        if let Some(there) = self.find_key(at, base) {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("`{base}` is there already, a {}", there.class_name),
            ));
        }
        self.add_descriptions(&from.streamer_set()?)?;
        let mut mover = Mover::new(from)?;
        let copied = if key.is_directory() {
            let sub = self.mkdir_titled(at, &key.name, &key.title)?;
            mover.directory(self, &dir.subdir(&key.name)?, sub)
        } else {
            let copy = mover.key(self, key, at, 1);
            copy.map(|copy| self.list_key(at, copy))
        };
        copied.map_err(|e| e.with_context(Context::Key(path.to_owned())))
    }

    /// Takes the class descriptions of a file whose records are copied.
    /// One of a class this file has at the same version must be the same.
    pub(super) fn add_descriptions(
        &mut self,
        set: &Arc<crate::streamer::StreamerSet>,
    ) -> Result<()> {
        let there = match self.reader() {
            Some(reader) => reader.streamer_set()?.iter().cloned().collect(),
            None => Vec::new(),
        };
        for info in set.iter() {
            let same = |i: &&Arc<crate::streamer::StreamerInfo>| {
                i.class_name() == info.class_name() && i.class_version() == info.class_version()
            };
            let other = self.infos.iter().chain(&there).find(same);
            if other.is_some_and(|other| other.checksum() != info.checksum()) {
                return Err(unsupported(format!(
                    "class {} version {} is described otherwise by what is here already",
                    info.class_name(),
                    info.class_version()
                )));
            }
        }
        self.sources.push(Arc::clone(set));
        self.register_infos(&set.iter().cloned().collect::<Vec<_>>());
        Ok(())
    }
}

fn int(o: &DynObject, member: &str) -> i64 {
    o.get(member).and_then(Value::as_i64).unwrap_or(0)
}

fn text<'o>(o: &'o DynObject, member: &str) -> &'o str {
    o.get(member).and_then(Value::as_str).unwrap_or_default()
}

fn ints(o: &DynObject, member: &str) -> Vec<i64> {
    let values = o.get(member).and_then(Value::as_array);
    values.map_or_else(Vec::new, |a| {
        (0..a.len())
            .filter_map(|i| a.get(i).and_then(|v| v.as_i64()))
            .collect()
    })
}

fn has(o: &DynObject, member: &str) -> bool {
    o.own_members().iter().any(|(name, _)| name == member)
}

/// The members of a tree, a branch or a leaf that hold branches and leaves.
const HOLDERS: [&str; 6] = [
    "fBranches",
    "fLeaves",
    "fLeafCount",
    "fBranchCount",
    "fBranchCount2",
    "fObjects",
];

/// Calls `f` with every branch (the part of it that has baskets) in an
/// object, however often it is in it.
fn each_branch(o: &mut DynObject, f: &mut dyn FnMut(&mut DynObject) -> Result<()>) -> Result<()> {
    if has(o, "fBasketSeek") {
        f(o)?;
    }
    for base in o.bases_mut() {
        each_branch(base, f)?;
    }
    for (name, value) in o.members_mut() {
        if !HOLDERS.contains(&name.as_str()) {
            continue;
        }
        match value {
            Value::Object(o) => each_branch(o, f)?,
            Value::List(items) => {
                for item in items {
                    if let Value::Object(o) = item {
                        each_branch(o, f)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// How many baskets a branch has, all of them on disk and in this file, for
/// as many entries as the tree has.
pub(crate) fn baskets_of(branch: &DynObject, entries: i64) -> Result<usize> {
    let n = usize::try_from(int(branch, "fWriteBasket")).unwrap_or(0);
    let name = text(branch, "fName");
    if !text(branch, "fFileName").is_empty() {
        return Err(unsupported(format!(
            "branch `{name}` has its baskets in another file"
        )));
    }
    let kept = branch.get("fBaskets").and_then(Value::as_object);
    let kept = kept
        .and_then(|b| b.get("fObjects"))
        .and_then(Value::as_list);
    if kept.is_some_and(|kept| kept.iter().any(|b| !b.is_null())) {
        return Err(unsupported(format!(
            "branch `{name}` keeps a basket in the tree itself"
        )));
    }
    for table in ["fBasketBytes", "fBasketEntry", "fBasketSeek"] {
        if ints(branch, table).len() < n {
            return Err(Error::malformed(format!(
                "branch `{name}`: basket tables too short"
            )));
        }
    }
    // A branch that only holds others may say what it will of entries.
    let holds = branch
        .get("fBranches")
        .and_then(Value::as_object)
        .and_then(|b| b.get("fObjects"))
        .and_then(Value::as_list)
        .is_some_and(|b| b.iter().any(|b| !b.is_null()));
    let counted = branch.get("fEntries").and_then(Value::as_i64);
    if (n > 0 || !holds) && counted != Some(entries) {
        return Err(unsupported(format!(
            "branch `{name}` has {} entries of the tree's {entries}",
            int(branch, "fEntries")
        )));
    }
    Ok(n)
}

/// Adds the entries of the tree `b` after those of `a`.
fn join_trees(a: &mut DynObject, b: &DynObject) -> Result<()> {
    let entries = int(a, "fEntries");
    join(a, b, entries)
}

/// Adds, in every branch and leaf of `b`, what it has to that of `a`, whose
/// entries are so many.
fn join(a: &mut DynObject, b: &DynObject, entries: i64) -> Result<()> {
    let named = |o: &DynObject| format!("`{}` ({})", text(o, "fName"), o.class());
    let (kind, other) = (a.class().to_owned(), b.class().to_owned());
    let is_branch = kind.starts_with("TBranch");
    if kind != other {
        return Err(differ(format!(
            "{} here is {} in a file before",
            named(b),
            named(a)
        )));
    }
    if is_branch || kind.starts_with("TLeaf") {
        let alike = ["fName", "fTitle", "fClassName"];
        let equal = ["fType", "fID", "fStreamerType", "fClassVersion", "fLenType"];
        if alike.iter().any(|m| text(a, m) != text(b, m))
            || equal.iter().any(|m| int(a, m) != int(b, m))
        {
            return Err(differ(format!(
                "{} `{}` is not as in a file before, `{}`",
                named(b),
                text(b, "fTitle"),
                text(a, "fTitle")
            )));
        }
    }
    join_parts(a, b, entries, &kind)
}

/// The same, of a part of an object of a class.
fn join_parts(a: &mut DynObject, b: &DynObject, entries: i64, class: &str) -> Result<()> {
    if has(a, "fBasketSeek") {
        join_baskets(a, b, entries);
    }
    if has(a, "fBranches") && !has(a, "fBasketSeek") {
        join_clusters(a, b, entries);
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
        let (Some(x), Some(y)) = (x.as_f64(), value.as_f64()) else {
            continue;
        };
        if (largest && y > x) || (!largest && y < x) {
            let value = value.clone();
            a.set(member, value);
        }
    }
    let mut bases = b.bases().iter();
    for base in a.bases_mut() {
        if let Some(other) = bases.next() {
            join_parts(base, other, entries, class)?;
        }
    }
    let mismatch = |a: usize, b: usize| {
        differ(format!(
            "{b} branches or leaves of a {class} here, and {a} in a file before"
        ))
    };
    for (name, value) in a.members_mut() {
        if !HOLDERS.contains(&name.as_str()) {
            continue;
        }
        let other = b.own_members().iter().find(|(n, _)| n == name);
        match (value, other.map(|(_, v)| v)) {
            (Value::Object(a), Some(Value::Object(b))) => join(a, b, entries)?,
            (Value::List(a), Some(Value::List(b))) => {
                if a.len() != b.len() {
                    return Err(mismatch(a.len(), b.len()));
                }
                for (a, b) in a.iter_mut().zip(b) {
                    if let (Value::Object(a), Value::Object(b)) = (a, b) {
                        join(a, b, entries)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Joins the basket tables of a branch.
fn join_baskets(a: &mut DynObject, b: &DynObject, entries: i64) {
    let baskets = |o: &DynObject| usize::try_from(int(o, "fWriteBasket")).unwrap_or(0);
    let (first, second) = (baskets(a), baskets(b));
    let n = first + second;
    let slots = (n + 1).max(MIN_MAX_BASKETS);
    let table = |a: &DynObject, member: &str, shift: i64| {
        let mut all = ints(a, member);
        all.truncate(first);
        let more = ints(b, member);
        all.extend(more.iter().take(second).map(|x| x.saturating_add(shift)));
        all
    };
    let mut bytes = table(a, "fBasketBytes", 0);
    let mut starts = table(a, "fBasketEntry", entries);
    let mut seeks = table(a, "fBasketSeek", 0);
    let total = int(a, "fEntries").saturating_add(int(b, "fEntries"));
    if n > 0 {
        starts.push(total);
    }
    for table in [&mut bytes, &mut starts, &mut seeks] {
        table.resize(slots, 0);
    }
    let number = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    let bytes: Vec<i32> = bytes
        .into_iter()
        .map(|b| i32::try_from(b).unwrap_or(i32::MAX))
        .collect();
    a.set("fBasketBytes", Scalars::I32(bytes))
        .set("fBasketEntry", Scalars::I64(starts))
        .set("fBasketSeek", Scalars::I64(seeks))
        .set("fWriteBasket", number(n))
        .set("fMaxBaskets", number(slots));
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
}

/// Joins what a tree says of its entries and clusters.
fn join_clusters(a: &mut DynObject, b: &DynObject, entries: i64) {
    let ranges = |o: &DynObject| -> Vec<(i64, i64)> {
        let n = usize::try_from(int(o, "fNClusterRange")).unwrap_or(0);
        let ends = ints(o, "fClusterRangeEnd");
        ends.into_iter()
            .zip(ints(o, "fClusterSize"))
            .take(n)
            .collect()
    };
    let mut all = ranges(a);
    let start = all.last().map_or(0, |&(end, _)| end.saturating_add(1));
    // The clusters after its ranges become one.
    if start < entries {
        let auto = int(a, "fAutoFlush");
        let size = if auto > 0 {
            auto
        } else {
            entries.saturating_sub(start)
        };
        all.push((entries.saturating_sub(1), size));
    }
    all.extend(
        ranges(b)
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
    let mut merge = Merge::new(file, options, create)?;
    merge.add(file)?;
    merge.add(file)?;
    merge.finish()
}
