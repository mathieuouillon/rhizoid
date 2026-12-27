//! What an update may free: the records it no longer needs, but for those
//! with a byte that something left in the file uses.
//!
//! What it removes, or writes anew elsewhere, gives candidates. Everything
//! left is then read, and marks those it refers to. When something cannot be
//! read, what it may refer to is not freed: space is lost, and no data is.

use std::collections::{HashMap, HashSet};

use rhizoid_source::FileOffset;

use super::WritableFile;
use super::compact::{Part, any_in, holds_pointers};
use super::update::{Records, UpdateState, segment};
use crate::core::buffer::RBuffer;
use crate::core::directory::{DirectoryRecord, FreeSegment};
use crate::core::error::{Context, Diagnostic, DiagnosticKind, Error, Result, ResultExt};
use crate::core::key::KeyHeader;
use crate::file::{Allowance, File};
use crate::streamer::{
    BYTE_COUNT_MASK, CLASS_MASK, DynObject, MAP_OFFSET, Value, named_places, words,
};
use crate::tree::i64_array;

/// The least bytes of a key in a key list.
const MIN_KEY: u64 = 26;

/// The records of the old file that keys refer to, besides their own.
#[derive(Default)]
pub(super) struct Refers {
    /// The keys and key lists in and under directories.
    pub(super) keys: Records,
    /// Baskets and blobs.
    pub(super) data: Records,
}

/// The records of the old file that the keys `doomed` of directory `dir`
/// refer to, besides their own: a tree's baskets, an `RNTuple`'s blobs, and
/// everything in and under a directory. Of a key written by this session,
/// those of the key it goes on from, if any. A record that this session
/// asked about before is passed over.
///
/// Each key is read where it is, not found by its name, which another may
/// have too.
pub(super) fn refers(file: &mut WritableFile, dir: usize, doomed: &[KeyHeader]) -> Result<Refers> {
    let mut out = Refers::default();
    let Some(u) = file.update.as_ref() else {
        return Ok(out);
    };
    let mut left: Vec<KeyHeader> = Vec::new();
    for key in doomed {
        if file.is_old(key.seek_key) {
            left.push(key.clone());
        } else if let Some((_, old)) = u.continued.iter().find(|(at, _)| *at == key.seek_key) {
            left.push(old.clone());
        }
    }
    if let Some(key) = left.iter().find(|key| {
        key.is_directory()
            && (0..file.dirs.len()).any(|d| {
                let state = &file.dirs[d];
                !state.gone
                    && (state.dirty || state.new)
                    && file.is_under(d, dir, core::slice::from_ref(key))
            })
    }) {
        return Err(Error::invalid_input(format!(
            "directory `{}` was written to in this update: it cannot be removed",
            file.path(dir, &key.name)
        )));
    }
    let (mut allowed, mut directories) = u.allowed;
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    while !left.is_empty() {
        left.retain(|k| !u.gathered.contains(&k.seek_key) && seen.insert(k.seek_key));
        let (level, others): (Vec<_>, Vec<_>) = left.drain(..).partition(KeyHeader::is_directory);
        objects.extend(others.into_iter().filter(|k| has_payload(&k.class_name)));
        for (record, keys) in read_directories(&u.reader, &level, &mut directories)? {
            out.keys.push((record.seek_keys, record.nbytes_keys));
            out.keys.extend(keys.iter().map(|k| (k.seek_key, k.nbytes)));
            left.extend(keys);
        }
    }
    for batch in batches(&objects, place) {
        for key in batch {
            allowed.take(u64::from(key.nbytes), u64::from(key.obj_len))?;
        }
        let reader = holding(&u.reader, batch, place)?;
        for key in batch {
            let mut data = payload(&reader, &u.blobs, key, &mut allowed)?;
            data.sort_unstable();
            data.dedup();
            out.data.extend(data);
        }
    }
    for records in [&mut out.keys, &mut out.data] {
        records.retain(|&(at, n)| at.get() != 0 && n > 0);
    }
    if let Some(u) = file.update.as_mut() {
        u.allowed = (allowed, directories);
        u.gathered.extend(seen);
    }
    Ok(out)
}

/// How many bytes of records are read at once, and held: one request for
/// many small ones, where each is a round trip to a server.
const BATCH: u64 = 8 << 20;

fn place(key: &KeyHeader) -> (FileOffset, u32) {
    (key.seek_key, key.nbytes)
}

/// `items` cut where the records at their `place`s are `BATCH` bytes, or one
/// record.
fn batches<T>(
    mut items: &[T],
    place: impl Fn(&T) -> (FileOffset, u32),
) -> impl Iterator<Item = &[T]> {
    core::iter::from_fn(move || {
        let mut bytes = 0;
        let fits = |item: &&T| {
            bytes += u64::from(place(item).1);
            bytes <= BATCH
        };
        let n = items.iter().take_while(fits).count().max(1);
        let (batch, rest) = items.split_at_checked(n)?;
        items = rest;
        Some(batch)
    })
}

/// `reader` with the records at the `place`s of `batch` in memory.
fn holding<T>(reader: &File, batch: &[T], place: impl Fn(&T) -> (FileOffset, u32)) -> Result<File> {
    reader.holding(&batch.iter().map(place).collect::<Vec<_>>())
}

/// The records and the keys of the directories under `level`, as they were:
/// the records are read at once, then the key lists.
fn read_directories(
    reader: &File,
    level: &[KeyHeader],
    allowed: &mut Allowance,
) -> Result<Vec<(DirectoryRecord, Vec<KeyHeader>)>> {
    let mut out = Vec::with_capacity(level.len());
    for batch in batches(level, place) {
        let mut listed = Vec::with_capacity(batch.len());
        for key in batch {
            allowed.take(u64::from(key.nbytes), u64::from(key.obj_len))?;
        }
        let reader = holding(reader, batch, place)?;
        for key in batch {
            let data = reader.read_object(key, &key.name)?;
            let mut data = RBuffer::new(&data, u32::from(key.key_len)).at(key.seek_key);
            let record = DirectoryRecord::decode(&mut data);
            listed.push((key, record.context(Context::Key(key.name.clone()))?));
        }
        let list = |(_, d): &(&KeyHeader, DirectoryRecord)| (d.seek_keys, d.nbytes_keys);
        for batch in batches(&listed, list) {
            let reader = holding(&reader, batch, list)?;
            for (key, record) in batch {
                let nbytes = u64::from(record.nbytes_keys);
                let read = reader.directory_at(key, &key.name, allowed.decoded())?;
                let listed = (read.1.len() as u64).saturating_mul(MIN_KEY);
                allowed.take(nbytes, listed.max(nbytes))?;
                out.push(read);
            }
        }
    }
    Ok(out)
}

/// Whether an object of `class` refers to baskets or blobs that go with it.
fn has_payload(class: &str) -> bool {
    matches!(class, "TTree" | "TNtuple" | "TNtupleD" | "ROOT::RNTuple")
}

/// The baskets of a tree, or the blobs of an `RNTuple`, under `key` of the
/// file as it was, whose records of blobs are `records`.
fn payload(
    reader: &File,
    records: &Records,
    key: &KeyHeader,
    allowed: &mut Allowance,
) -> Result<Records> {
    if key.class_name != "ROOT::RNTuple" {
        return Ok(reader.tree_at(key)?.basket_records());
    }
    let anchor = reader.read_object(key, &key.name)?;
    let meta = crate::ntuple::metadata_within(reader, &anchor, allowed)?;
    let blobs = meta.blob_offsets(reader, allowed)?.into_iter();
    Ok(blobs.filter_map(|at| record_of(records, at)).collect())
}

/// The one of `records`, in file order, that holds the data at `at`: a blob
/// says where its data is, not its record.
fn record_of(records: &Records, at: u64) -> Option<(FileOffset, u32)> {
    let i = records.partition_point(|&(seek, _)| seek.get() <= at);
    let &(seek, nbytes) = i.checked_sub(1).and_then(|i| records.get(i))?;
    (at < seek.get().saturating_add(u64::from(nbytes))).then_some((seek, nbytes))
}

/// Records that may be freed, those that overlap taken as one: a byte of it
/// in use keeps it all.
struct Candidate {
    place: FreeSegment,
    /// Whether baskets or pages are among them, which any tree or `RNTuple`
    /// may use.
    data: bool,
}

/// The candidates, in file order and apart, and which are in use. What uses
/// them is not kept, however much it is: each use adds one to `changes` at
/// the first candidate it has a byte of, and takes one after the last.
struct Candidates {
    all: Vec<Candidate>,
    changes: Vec<i64>,
}

impl Candidates {
    fn new(keys: &Records, data: &Records) -> Self {
        let of = |records: &Records, data: bool| {
            let candidate = move |&(at, n): &(FileOffset, u32)| Candidate {
                place: segment(at, n),
                data,
            };
            records.iter().map(candidate).collect::<Vec<_>>()
        };
        let mut sorted = of(keys, false);
        sorted.extend(of(data, true));
        sorted.sort_by_key(|c| c.place.first);
        let mut all: Vec<Candidate> = Vec::with_capacity(sorted.len());
        for c in sorted {
            match all.last_mut() {
                Some(m) if c.place.first <= m.place.last => {
                    m.place.last = m.place.last.max(c.place.last);
                    m.data |= c.data;
                }
                _ => all.push(c),
            }
        }
        let changes = vec![0; all.len() + 1];
        Self { all, changes }
    }

    /// Notes that something uses the bytes of `used`.
    fn mark(&mut self, used: &FreeSegment) {
        let from = self.all.partition_point(|c| c.place.last < used.first);
        let to = self.all.partition_point(|c| c.place.first <= used.last);
        if from < to {
            if let Some(n) = self.changes.get_mut(from) {
                *n += 1;
            }
            if let Some(n) = self.changes.get_mut(to) {
                *n -= 1;
            }
        }
    }

    /// Notes that something uses a record, or, of one said to have no
    /// bytes, its first.
    fn mark_record(&mut self, (at, nbytes): (FileOffset, u32)) {
        self.mark(&segment(at, nbytes));
    }

    /// The candidates nothing was noted to use.
    fn unused(self) -> impl Iterator<Item = Candidate> {
        let mut uses = 0;
        let uses = self.changes.into_iter().map(move |change| {
            uses += change;
            uses
        });
        self.all
            .into_iter()
            .zip(uses)
            .filter_map(|(c, uses)| (uses == 0).then_some(c))
    }
}

/// What the commit frees, in file order: what this session made garbage or
/// removed, but for what something left in the file uses, or may.
///
/// `places` are the records the new header names. Every directory is read
/// for it; every object too, if baskets or pages may be freed. With it, what
/// is kept because something could not be read, and why.
pub(super) fn garbage(
    file: &WritableFile,
    places: &[(FileOffset, u32)],
) -> Result<(Vec<FreeSegment>, Option<Diagnostic>)> {
    let Some(u) = file.update.as_ref() else {
        return Ok((Vec::new(), None));
    };
    let mut found = Candidates::new(&u.freed, &u.unshared);
    for &place in places {
        found.mark_record(place);
    }
    // The header and the root directory record, and all this session
    // appended: a damaged tree may name a basket there.
    let root = file.dirs[0].record_at()?.get();
    found.mark(&FreeSegment {
        first: FileOffset::new(0),
        last: FileOffset::new(root.saturating_add(DirectoryRecord::LEN as u64 - 1)),
    });
    found.mark(&FreeSegment {
        first: u.old_end,
        last: FileOffset::new(u64::MAX),
    });
    let data = found.all.iter().any(|c| c.data);
    let mut unread = match if_read(mark_used(file, u, &mut found))? {
        Ok(unread) => unread,
        // A directory that cannot be read may hold any of them.
        Err(e) => {
            let kept: Vec<Candidate> = found.unused().collect();
            return Ok((Vec::new(), said_kept(&kept, &e)));
        }
    };
    // Of what was not read, one thing is known: it uses baskets and blobs.
    // What is freed then is a record that is none, by its own key, not only
    // by what a key list says is there.
    let mut unused: Vec<Candidate> = found.unused().collect();
    let mut kept = Vec::new();
    if !data || unread.is_some() {
        kept.extend(unused.extract_if(.., |c| c.data));
        match if_read(are_keys(u, &unused))? {
            Ok(keys) => {
                let mut keys = keys.into_iter();
                kept.extend(unused.extract_if(.., |_| !keys.next().unwrap_or(false)));
            }
            Err(e) => {
                kept.append(&mut unused);
                unread.get_or_insert(e);
            }
        }
    }
    let why = unread.unwrap_or_else(|| Error::malformed("a record is not what its key says"));
    let kept = said_kept(&kept, &why);
    Ok((unused.into_iter().map(|c| c.place).collect(), kept))
}

/// What is said of the records `kept` though nothing is known to use them,
/// if there are any: something was not read, for the reason `why`.
fn said_kept(kept: &[Candidate], why: &Error) -> Option<Diagnostic> {
    let len = |c: &Candidate| c.place.last.get() - c.place.first.get() + 1;
    let bytes: u64 = kept.iter().map(len).sum();
    let message = format!(
        "up to {bytes} bytes this update no longer needs are kept, as what could not be read may \
         use them: {why}"
    );
    (bytes > 0).then(|| Diagnostic::new(DiagnosticKind::SpaceKept, message, None))
}

/// What was read, or why the bytes are damaged. A source that fails is an
/// error: it says nothing of the bytes.
fn if_read<T>(read: Result<T>) -> Result<Result<T>> {
    match read {
        Err(e) if e.source_failed() => Err(e),
        read => Ok(read),
    }
}

/// Whether each of `candidates` is, by what is there, a record with a key
/// that is not of a basket, a blob or an anchor.
fn are_keys(u: &UpdateState, candidates: &[Candidate]) -> Result<Vec<bool>> {
    let reused: HashSet<FileOffset> = u.reused.iter().copied().collect();
    // As much of each as most keys take: more is read of one whose title is
    // a text.
    let head = |c: &Candidate| {
        let len = c.place.last.get() - c.place.first.get();
        (c.place.first, u32::try_from(len.min(4095)).unwrap_or(0) + 1)
    };
    let mut out = Vec::with_capacity(candidates.len());
    for batch in batches(candidates, head) {
        let reader = holding(&u.reader, batch, head)?;
        for c in batch {
            let (at, n) = head(c);
            let mut bytes = reader.stored_record(at, n)?;
            let key_len = key_len(&bytes);
            if key_len > n {
                let len = c.place.last.get().saturating_sub(at.get());
                let len = u32::try_from(len).unwrap_or(u32::MAX).saturating_add(1);
                bytes = reader.stored_record(at, key_len.min(len))?;
            }
            let key = KeyHeader::decode(&mut RBuffer::new(&bytes, 0).at(at));
            let is_key = key.is_ok_and(|key| {
                !matches!(
                    key.class_name.as_str(),
                    "TBasket" | "RBlob" | "ROOT::RNTuple"
                ) && key.seek_key == at
                    && segment(at, key.nbytes).last >= c.place.last
            });
            out.push(is_key || reused.contains(&at));
        }
    }
    Ok(out)
}

/// The length a key says it has, after `Nbytes`, the version, `ObjLen` and
/// the date; 0 if it is not there.
fn key_len(key: &[u8]) -> u32 {
    let len = key.get(14..16).and_then(|b| <[u8; 2]>::try_from(b).ok());
    len.map_or(0, |b| u32::from(u16::from_be_bytes(b)))
}

/// What a key says of its record, but for names: keys on one record are read
/// once if they say the same.
type Said = (u32, u16, u32, String);

fn said(key: &KeyHeader) -> Said {
    (key.nbytes, key.key_len, key.obj_len, key.class_name.clone())
}

/// Marks what the keys left in the file refer to: keys, key lists and, if
/// some may be freed, baskets and blobs. Why something that may use a basket
/// or a blob was not read, if so.
///
/// # Errors
///
/// Those of reading a directory that stays, and of the source.
fn mark_used(
    file: &WritableFile,
    u: &UpdateState,
    found: &mut Candidates,
) -> Result<Option<Error>> {
    let data = found.all.iter().any(|c| c.data);
    let mut unread = None;
    let continued: HashMap<FileOffset, &KeyHeader> =
        u.continued.iter().map(|(at, old)| (*at, old)).collect();
    let put: HashMap<FileOffset, _> = (u.put_as_objects.iter())
        .map(|(at, baskets)| (*at, baskets))
        .collect();
    let reused: HashSet<FileOffset> = u.reused.iter().copied().collect();
    let mut directories = Allowance::of_directories(u.reader.len());
    // The records read, by where they are. The directories this session
    // loaded are as it leaves them, the others as they were.
    let mut read: HashMap<FileOffset, Said> = HashMap::new();
    let mut left: Vec<KeyHeader> = Vec::new();
    for dir in file.dirs.iter().filter(|d| !d.gone) {
        read.extend(dir.key.as_ref().map(|k| (k.seek_key, said(k))));
        found.mark_record((dir.record.seek_keys, dir.record.nbytes_keys));
        left.extend(dir.keys.iter().cloned());
    }
    // The directories of the next level, and the objects to read.
    let mut level: Vec<KeyHeader> = Vec::new();
    let mut objects: Vec<KeyHeader> = Vec::new();
    loop {
        if left.is_empty() {
            for (record, keys) in read_directories(&u.reader, &level, &mut directories)? {
                found.mark_record((record.seek_keys, record.nbytes_keys));
                left.extend(keys);
            }
            level.clear();
        }
        let Some(key) = left.pop() else { break };
        found.mark_record((key.seek_key, key.nbytes));
        if !key.is_directory() && (!data || unread.is_some()) {
            continue;
        }
        if let Some(before) = read.get(&key.seek_key) {
            if *before == said(&key) {
                continue;
            }
            return Err(Error::malformed("keys that differ on one record"));
        }
        read.insert(key.seek_key, said(&key));
        if key.is_directory() {
            level.push(key);
            continue;
        }
        if let Some(baskets) = put.get(&key.seek_key) {
            match baskets {
                Some(baskets) => baskets.iter().for_each(|&b| found.mark_record(b)),
                None => unread = Some(hidden(&key.class_name)),
            }
            continue;
        }
        // The rest of what this session wrote has its data past the old
        // end, but for what a tree or an `RNTuple` has of the old one it
        // goes on from.
        if let Some(&from) = continued.get(&key.seek_key) {
            objects.push(from.clone());
        } else if key.seek_key < u.old_end && !reused.contains(&key.seek_key) {
            objects.push(key);
        }
    }
    if data && unread.is_none() {
        unread = if_read(mark_objects(u, &objects, found))?.err();
    }
    Ok(unread)
}

/// Marks the baskets and blobs that `objects` of the old file refer to.
///
/// # Errors
///
/// Those of reading one: what the rest refer to is not marked.
fn mark_objects(u: &UpdateState, objects: &[KeyHeader], found: &mut Candidates) -> Result<()> {
    let mut allowed = Allowance::of_file(&u.reader);
    for batch in batches(objects, place) {
        for key in batch {
            allowed.take(u64::from(key.nbytes), u64::from(key.obj_len))?;
        }
        let reader = holding(&u.reader, batch, place)?;
        for key in batch {
            for record in uses(&reader, &u.blobs, key, &mut allowed)? {
                found.mark_record(record);
            }
        }
    }
    Ok(())
}

/// The baskets and blobs the object under `key` refers to, whatever its
/// class: a tree may be in a list, or in another tree's. Of a blob, all of
/// its record, one of `records`.
pub(super) fn uses(
    reader: &File,
    records: &Records,
    key: &KeyHeader,
    allowed: &mut Allowance,
) -> Result<Records> {
    let bytes = reader.read_object(key, &key.name)?;
    if matches!(
        key.class_name.as_str(),
        "ROOT::RNTuple" | "ROOT::Experimental::RNTuple"
    ) {
        let meta = crate::ntuple::metadata_within(reader, &bytes, allowed)?;
        let blobs = meta.blob_offsets(reader, allowed)?.into_iter();
        // Of a blob in no record found, only where it starts is known.
        let rest = |at| (FileOffset::new(at), u32::MAX);
        return Ok(blobs
            .map(|at| record_of(records, at).unwrap_or(rest(at)))
            .collect());
    }
    if !names_a_branch(&bytes) {
        return Ok(Vec::new());
    }
    let tags = branch_tags(&bytes, key.key_len);
    drop(bytes);
    match reader.object_at(key, key.name.clone(), true)? {
        (Value::Object(object), _) => baskets_in(&object, Some(&tags)),
        _ => Err(hidden(&key.class_name)),
    }
}

/// Whether the bytes of an object have one of a branch's or a leaf's class
/// in them. Each tree with baskets has: ROOT writes an object that a pointer
/// or a list holds after its class, and the first of a class after a tag
/// and the class's name.
pub(super) fn names_a_branch(bytes: &[u8]) -> bool {
    bytes.windows(9).any(is_branch_tag)
}

fn is_branch_tag(bytes: &[u8]) -> bool {
    bytes == b"\xff\xff\xff\xffTBran" || bytes == b"\xff\xff\xff\xffTLeaf"
}

/// The tags by which the object of a key says again a class of branches or
/// leaves that it named: where it did, counted from the start of the key,
/// which has `key_len` bytes, and 2 (`kMapOffset`), with the top bit set.
pub(super) fn branch_tags(object: &[u8], key_len: u16) -> HashSet<[u8; 4]> {
    let named = object.windows(9).enumerate();
    named
        .filter(|(_, w)| is_branch_tag(w))
        .filter_map(|(at, _)| {
            let at = u32::try_from(at)
                .ok()?
                .checked_add(u32::from(key_len) + 2)?;
            Some((at | 0x8000_0000).to_be_bytes())
        })
        .collect()
}

/// What the parts of a tree that are not decoded name by its place in the
/// tree's key, by the number that does: a class or an object (see
/// [`named_places`]), and the class of the part. Where the tree is written
/// again, their bytes are written as they are, and must find the same there.
#[derive(Default)]
pub(crate) struct Pointers(HashMap<u32, (String, usize, String)>);

impl Pointers {
    /// Those of `tree`, read from `object`, whose key has `key_len` bytes.
    ///
    /// Numbers in the parts that are not pointers may look like them. So a
    /// class counts only after the byte count of an object, and an object only
    /// if its number is after it in the key, and not if it is a branch, a leaf
    /// or the list of the user info: a pointer to one of these is missed.
    pub(super) fn of(tree: &DynObject, object: &[u8], key_len: u16) -> Self {
        let mut places = named_places(object, u32::from(key_len));
        // Of the lists of a tree, that of its user info is written last.
        let lists = ["fAliases", "fFriends"].iter();
        let lists = lists.filter(|name| tree.get(name).is_some_and(|list| !list.is_null()));
        let user_info = ("TList", lists.count());
        places.retain(|number, place| {
            let class = place.0;
            let own = class.starts_with("TBranch") || class.starts_with("TLeaf");
            let own = own || *place == user_info;
            number & CLASS_MASK != 0 || !own
        });
        let start = usize::from(key_len) + MAP_OFFSET as usize;
        let after: HashSet<u32> = words(object)
            .enumerate()
            .filter(|&(at, to)| (to as usize) < start + at && places.contains_key(&to))
            .map(|(_, to)| to)
            .collect();
        let mut found = HashMap::new();
        any_in(tree, |part| {
            if let Part::Opaque(class, bytes) = part
                && holds_pointers(class)
            {
                for (at, number) in words(bytes).enumerate() {
                    if let Some(&(to, which)) = places.get(&number)
                        && (after.contains(&number) || is_counted(bytes, at))
                    {
                        found.insert(number, (to.to_owned(), which, class.to_owned()));
                    }
                }
            }
            false
        });
        Self(found)
    }

    /// Checks that they find the same in `object`, the tree written again
    /// under a key of `key_len` bytes.
    ///
    /// # Errors
    ///
    /// `Unsupported` if one does not.
    pub(super) fn check(&self, object: &[u8], key_len: u32) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let places = named_places(object, key_len);
        let moved = (self.0.iter())
            .find(|(number, (to, which, _))| places.get(number) != Some(&(to.as_str(), *which)));
        match moved {
            Some((_, (to, _, class))) => Err(Error::unsupported(format!(
                "a tree with an object of class {class} that is not decoded (in its \
                 `fUserInfo`) and names a {to} by its place in the tree's key, which is \
                 another once the tree is written again: ROOT would not find it. Take the \
                 object out of the tree with ROOT"
            ))),
            None => Ok(()),
        }
    }
}

/// Whether the tag of a class at `at` in `bytes` is after the byte count of an
/// object that ends in them.
fn is_counted(bytes: &[u8], at: usize) -> bool {
    let before = bytes.get(..at).and_then(<[u8]>::last_chunk);
    before.is_some_and(|&count| {
        let count = u32::from_be_bytes(count);
        let len = (count & !BYTE_COUNT_MASK) as usize;
        count & BYTE_COUNT_MASK != 0 && (4..=bytes.len() - at).contains(&len)
    })
}

pub(super) fn hidden(class: &str) -> Error {
    Error::unsupported(format!(
        "an object of class {class} that is not decoded may hold a tree: give a decoder of \
         its class (`ReadOptions::decoders`)"
    ))
}

/// Where the baskets are of every branch in `object`, at any depth: those of
/// a tree, of its table of references, of a tree in a list. The places of
/// baskets in another file are among them, as that file may be this one:
/// `TBranch::SetFile` with the tree's own file leaves its name in the branch.
///
/// # Errors
///
/// `Unsupported` if a part of the object that is not decoded may hold a
/// branch.
pub(super) fn baskets_in(object: &DynObject, tags: Option<&HashSet<[u8; 4]>>) -> Result<Records> {
    let mut out = Vec::new();
    for branch in branches_in(object, tags)? {
        let bytes = i64_array(branch, "fBasketBytes")?;
        branch.member("fBasketSeek")?;
        for (i, seek) in i64_array(branch, "fBasketSeek")?.into_iter().enumerate() {
            let nbytes = bytes.get(i).and_then(|&n| u32::try_from(n).ok());
            if let Ok(at @ 1..) = u64::try_from(seek) {
                out.push((FileOffset::new(at), nbytes.unwrap_or(0)));
            }
        }
    }
    Ok(out)
}

/// Every branch in `object` (the part of it that has baskets), at any depth.
/// `tags` are the [`branch_tags`] of its bytes, if they are known: a part
/// that is not decoded holds no branch if it has none of them.
///
/// # Errors
///
/// `Unsupported` if a part of the object that is not decoded may hold a
/// branch.
pub(super) fn branches_in<'o>(
    object: &'o DynObject,
    tags: Option<&HashSet<[u8; 4]>>,
) -> Result<Vec<&'o DynObject>> {
    let mut out = Vec::new();
    let mut objects = vec![object];
    let mut values: Vec<&Value> = Vec::new();
    let mut undecoded: Option<&str> = None;
    while let Some(o) = objects.pop() {
        objects.extend(o.bases());
        if o.class() == "TBranch" {
            out.push(o);
        }
        values.extend(o.members().map(|(_, value)| value));
        while let Some(value) = values.pop() {
            match value {
                Value::Object(o) => objects.push(o),
                Value::List(items) => values.extend(items),
                // A basket the tree keeps, and numbers.
                Value::Opaque { class, .. } if class == "TBasket" || class == "TTreeIndex" => {}
                Value::Opaque { class, bytes } => {
                    if class.starts_with("TBranch") || names_a_branch(bytes) {
                        return Err(hidden(class));
                    }
                    // A class named before is not named again, but referred to.
                    if tags.is_none_or(|tags| bytes.windows(4).any(|w| tags.contains(w))) {
                        undecoded = Some(class);
                    }
                }
                _ => {}
            }
        }
    }
    match undecoded {
        Some(class) if !out.is_empty() => Err(hidden(class)),
        _ => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(first: u64) -> FileOffset {
        FileOffset::new(first)
    }

    /// The candidates left of `keys` and `data`, by first and last byte,
    /// when `used` are in use.
    fn left(keys: &[(u64, u32)], data: &[(u64, u32)], used: &[(u64, u32)]) -> Vec<(u64, u64)> {
        let records = |r: &[(u64, u32)]| r.iter().map(|&(a, n)| (at(a), n)).collect::<Records>();
        let mut found = Candidates::new(&records(keys), &records(data));
        for record in records(used) {
            found.mark_record(record);
        }
        let ends = |c: Candidate| (c.place.first.get(), c.place.last.get());
        found.unused().map(ends).collect()
    }

    /// Of the numbers in what is not decoded, a class's tag is one only after
    /// the count of an object that ends there, and an object's only if it is
    /// before, and no branch or leaf.
    #[test]
    fn pointers_are_told_from_numbers() {
        const COUNT: u32 = BYTE_COUNT_MASK;
        let found = |part: [u32; 3]| {
            let bytes: Vec<u8> = part.iter().flat_map(|w| w.to_be_bytes()).collect();
            // A leaf at 0, a TFoo at 14, the part at 27, a TFoo at 39.
            let object = [
                &b"\x40\0\0\x0a\xff\xff\xff\xffTLeaf\0"[..],
                b"\x40\0\0\x09\xff\xff\xff\xffTFoo\0",
                &bytes,
                b"\x40\0\0\x04\x80\0\0\x78",
            ]
            .concat();
            let class = "CoTable".to_owned();
            let tree = DynObject::new("TTree").with("fUserInfo", Value::Opaque { class, bytes });
            let mut numbers: Vec<u32> = Pointers::of(&tree, &object, 100).0.into_keys().collect();
            numbers.sort_unstable();
            numbers
        };
        let [leaf, before, after] = [102, 116, 141];
        let [leaf_tag, tag] = [106, 120].map(|place| CLASS_MASK | place);
        assert_eq!(found([before, 0, 0]), [before]);
        assert_eq!(found([0, 0, before]), [before]);
        for number in [leaf, after, 7] {
            assert!(found([number, 0, 0]).is_empty(), "{number}");
        }
        for (count, to) in [(8, tag), (4, tag), (8, leaf_tag)] {
            assert_eq!(found([COUNT | count, to, 0]), [to], "{count}");
        }
        for count in [0, 8, COUNT | 3, COUNT | 9, COUNT | CLASS_MASK | 8] {
            assert!(found([count, tag, 0]).is_empty(), "{count}");
        }
        assert_eq!(found([tag, 0, 0]), [0; 0]);
    }

    /// The list of the user info, after those of the aliases and the friends
    /// if the tree has them, is not taken for what a number points to; another
    /// list is, and the object the number is in.
    #[test]
    fn numbers_do_not_point_to_the_user_info() {
        // Lists at 0 and 14; an object at 22, whose part not decoded is at 38.
        let bytes: Vec<u8> = [102_u32, 116, 124]
            .iter()
            .flat_map(|w| w.to_be_bytes())
            .collect();
        let object = [
            &b"\x40\0\0\x0a\xff\xff\xff\xffTList\0"[..],
            b"\x40\0\0\x18\x80\0\0\x6a",
            b"\x40\0\0\x18\xff\xff\xff\xffCoTable\0",
            &bytes,
        ]
        .concat();
        let class = "CoTable".to_owned();
        let part = Value::Opaque { class, bytes };
        let list = || Value::Object(Box::new(DynObject::new("TList")));
        for (aliases, friends, expected) in [
            (Value::Null, Value::Null, [116, 124]),
            (list(), Value::Null, [102, 124]),
            (Value::Null, list(), [102, 124]),
        ] {
            let tree = DynObject::new("TTree")
                .with("fAliases", aliases)
                .with("fFriends", friends)
                .with("fUserInfo", part.clone());
            let mut numbers: Vec<u32> = Pointers::of(&tree, &object, 100).0.into_keys().collect();
            numbers.sort_unstable();
            assert_eq!(numbers, expected);
        }
    }

    /// A record is in use if a byte of it is, and records that overlap are
    /// one; those that touch are not.
    #[test]
    fn a_byte_in_use_keeps_a_record() {
        let (keys, data) = (
            [(10, 10), (30, 1)],
            [(20, 10), (50, 10), (50, 10), (55, 15)],
        );
        let all = [(10, 19), (20, 29), (30, 30), (50, 69)];
        assert_eq!(left(&keys, &data, &[]), all);
        let beside = [(0, 10), (31, 19), (70, u32::MAX), (31, 0)];
        assert_eq!(left(&keys, &data, &beside), all);
        for (used, kept) in [
            ((0, 11), 0..1),
            ((19, 1), 0..1),
            ((19, 0), 0..1),
            ((12, 2), 0..1),
            ((19, 2), 0..2),
            ((29, 2), 1..3),
            ((0, 99), 0..4),
            ((69, 9), 3..4),
        ] {
            let mut expected = all.to_vec();
            expected.drain(kept);
            assert_eq!(left(&keys, &data, &[used]), expected, "{used:?}");
        }
        let twice = [(12, 1), (12, 9), (52, 1), (12, 1)];
        assert_eq!(left(&keys, &data, &twice), [(30, 30)]);
    }

    /// A batch is what fits in `BATCH`, and at least one record.
    #[test]
    fn batches_hold_so_many_bytes() {
        let half = u32::try_from(BATCH / 2).expect("a size");
        let sizes = [half, half, 1, half, half, 3 * half, 0, 1];
        let place = |&n: &u32| (at(0), n);
        let cut: Vec<_> = batches(&sizes, place).map(<[u32]>::len).collect();
        assert_eq!(cut, [2, 2, 1, 1, 2]);
        assert_eq!(batches(&[], place).count(), 0);
    }

    /// Of a tree in a list, of one in a tree's own list, and of a table of
    /// references, the baskets are found; what is not decoded may hold more.
    #[test]
    fn baskets_are_found_at_any_depth() {
        let branch = |seek: i64| {
            DynObject::new("TBranch")
                .with("fBasketBytes", Value::Array(vec![7_i32, 0].into()))
                .with("fBasketSeek", Value::Array(vec![seek, seek + 1, 0].into()))
        };
        let object = |o: DynObject| Value::Object(Box::new(o));
        let element = DynObject::new("TBranchElement").with_base(branch(300));
        let inner = DynObject::new("TTree").with("fBranches", Value::List(vec![object(element)]));
        let tree = |extra: Value| {
            DynObject::new("TNtuple").with_base(
                DynObject::new("TTree")
                    .with("fBranches", Value::List(vec![object(branch(100))]))
                    .with("fBranchRef", object(branch(200)))
                    .with("fUserInfo", Value::List(vec![object(inner.clone()), extra])),
            )
        };
        let mut found = baskets_in(&tree(Value::Null), None).expect("read");
        found.sort_unstable();
        let places = [100, 101, 200, 201, 300, 301];
        assert_eq!(
            found,
            places.map(|p| (at(p), if p % 2 == 0 { 7 } else { 0 }))
        );
        let opaque = |class: &str, bytes: &[u8]| Value::Opaque {
            class: class.to_owned(),
            bytes: bytes.to_vec(),
        };
        for known in ["TBasket", "TTreeIndex"] {
            assert!(
                baskets_in(&tree(opaque(known, b"x")), None).is_ok(),
                "{known}"
            );
        }
        let e = baskets_in(&tree(opaque("Mine", b"x")), None).expect_err("may be a tree");
        assert_eq!(
            e.to_string(),
            "an object of class Mine that is not decoded may hold a tree: give a decoder of its \
             class (`ReadOptions::decoders`)"
        );
        // It has none that refers to no class of the branches there.
        let tags = HashSet::from([[0x80, 0, 1, 2]]);
        let refers = |bytes: &[u8]| baskets_in(&tree(opaque("Mine", bytes)), Some(&tags)).is_err();
        assert!(refers(b"a\x80\x00\x01\x02b"));
        assert!(!refers(b"a\x80\x00\x01\x03b"));
        assert!(refers(b"\xff\xff\xff\xffTBranch\0"));
        // With no branch before it, one would be named.
        let alone = |bytes: &[u8]| {
            baskets_in(
                &DynObject::new("TList").with("a", opaque("Mine", bytes)),
                None,
            )
            .is_ok()
        };
        assert!(alone(b"TBranch, \xff\xff\xff\xffTBox"));
        assert!(!alone(b"..\xff\xff\xff\xffTBranch\0"));
        assert!(!alone(b"..\xff\xff\xff\xffTLeafI\0"));
        let one = DynObject::new("TList").with("a", opaque("TBranchObject", b""));
        assert!(baskets_in(&one, None).is_err());
        assert!(
            baskets_in(&DynObject::new("TBranch"), None).is_err(),
            "no places"
        );
    }
}
