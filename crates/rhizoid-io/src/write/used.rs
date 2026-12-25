//! What an update may free: the records it no longer needs, but for those
//! with a byte that something left in the file uses.
//!
//! What it removes, or writes anew elsewhere, gives candidates. Everything
//! left is then read, and marks those it refers to. When something cannot be
//! read, what it may refer to is not freed: space is lost, and no data is.

use std::collections::{HashMap, HashSet};

use rhizoid_source::FileOffset;

use super::WritableFile;
use super::compact::is_tree;
use super::update::{Records, UpdateState, segment};
use crate::core::directory::{DirectoryRecord, FreeSegment};
use crate::core::error::{Error, Result};
use crate::core::key::KeyHeader;
use crate::core::walk::Window;
use crate::file::Allowance;
use crate::streamer::{DynObject, Value};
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
    while let Some(key) = left.pop() {
        if u.gathered.contains(&key.seek_key) || !seen.insert(key.seek_key) {
            continue;
        }
        if key.is_directory() {
            let (record, keys) = directory(u, &key, &mut directories)?;
            out.keys.push((record.seek_keys, record.nbytes_keys));
            out.keys.extend(keys.iter().map(|k| (k.seek_key, k.nbytes)));
            left.extend(keys);
        } else {
            let mut data = payload(u, &key, &mut allowed)?;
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

/// The record and the keys of the directory under `key`, as it was.
fn directory(
    u: &UpdateState,
    key: &KeyHeader,
    allowed: &mut Allowance,
) -> Result<(DirectoryRecord, Vec<KeyHeader>)> {
    allowed.take(u64::from(key.nbytes), u64::from(key.obj_len))?;
    let (record, keys) = u.reader.directory_at(key, &key.name, allowed.decoded())?;
    let listed = (keys.len() as u64).saturating_mul(MIN_KEY);
    let nbytes = u64::from(record.nbytes_keys);
    allowed.take(nbytes, listed.max(nbytes))?;
    Ok((record, keys))
}

/// The baskets of a tree, or the blobs of an `RNTuple`, under `key` of the
/// file as it was.
fn payload(u: &UpdateState, key: &KeyHeader, allowed: &mut Allowance) -> Result<Records> {
    let mut take = || allowed.take(u64::from(key.nbytes), u64::from(key.obj_len));
    match key.class_name.as_str() {
        "TTree" | "TNtuple" | "TNtupleD" => {
            take()?;
            Ok(u.reader.tree_at(key)?.basket_records())
        }
        "ROOT::RNTuple" => {
            take()?;
            let anchor = u.reader.read_object(key, &key.name)?;
            let meta = crate::ntuple::metadata_within(&u.reader, &anchor, allowed)?;
            // A blob's data is in a record: found among the records, by
            // where each starts.
            let mut out = Vec::new();
            for at in meta.blob_offsets(&u.reader, allowed)? {
                let i = u.blobs.partition_point(|&(seek, _)| seek.get() <= at);
                if let Some(&(seek, nbytes)) = i.checked_sub(1).and_then(|i| u.blobs.get(i))
                    && at < seek.get().saturating_add(u64::from(nbytes))
                {
                    out.push((seek, nbytes));
                }
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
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
/// for it; every object too, if baskets or pages may be freed.
pub(super) fn garbage(
    file: &WritableFile,
    places: &[(FileOffset, u32)],
) -> Result<Vec<FreeSegment>> {
    let Some(u) = file.update.as_ref() else {
        return Ok(Vec::new());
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
    // A directory that cannot be read may hold any of them.
    let Ok(all_read) = mark_used(file, u, &mut found) else {
        return Ok(Vec::new());
    };
    // Of what was not read, one thing is known: it uses baskets and blobs.
    // What is freed then is a record that is none, by its own key, not only
    // by what a key list says is there.
    let reused: HashSet<FileOffset> = u.reused.iter().copied().collect();
    let mut window = Window::new();
    let mut is_key = |place: &FreeSegment| {
        let at = place.first;
        reused.contains(&at)
            || (window.key(u.reader.source(), at, u.old_end)).is_some_and(|key| {
                !matches!(
                    key.class_name.as_str(),
                    "TBasket" | "RBlob" | "ROOT::RNTuple"
                ) && segment(at, key.nbytes).last >= place.last
            })
    };
    Ok(found
        .unused()
        .filter(|c| all_read || (!c.data && is_key(&c.place)))
        .map(|c| c.place)
        .collect())
}

/// What a key says of its record, but for names: keys on one record are read
/// once if they say the same.
type Said = (u32, u16, u32, String);

fn said(key: &KeyHeader) -> Said {
    (key.nbytes, key.key_len, key.obj_len, key.class_name.clone())
}

/// Marks what the keys left in the file refer to: keys, key lists and, if
/// some may be freed, baskets, and the first byte of each blob of an
/// `RNTuple`, which tells its record. Whether everything that may use a
/// basket or a blob was read.
///
/// # Errors
///
/// Those of reading a directory that stays.
fn mark_used(file: &WritableFile, u: &UpdateState, found: &mut Candidates) -> Result<bool> {
    let data = found.all.iter().any(|c| c.data);
    let mut all_read = data;
    let continued: HashMap<FileOffset, &KeyHeader> =
        u.continued.iter().map(|(at, old)| (*at, old)).collect();
    let put: HashMap<FileOffset, _> = (u.put_as_objects.iter())
        .map(|(at, baskets)| (*at, baskets))
        .collect();
    let reused: HashSet<FileOffset> = u.reused.iter().copied().collect();
    let copied: HashMap<FileOffset, _> = (u.copied.iter())
        .map(|(at, from, key)| (*at, (from, key)))
        .collect();
    let len = u.reader.len();
    let mut directories = Allowance::of_directories(len);
    let mut objects = Allowance::of_file(len);
    // The records read, by where they are. The directories this session
    // loaded are as it leaves them, the others as they were.
    let mut read: HashMap<FileOffset, Said> = HashMap::new();
    let mut left: Vec<KeyHeader> = Vec::new();
    for dir in file.dirs.iter().filter(|d| !d.gone) {
        read.extend(dir.key.as_ref().map(|k| (k.seek_key, said(k))));
        found.mark_record((dir.record.seek_keys, dir.record.nbytes_keys));
        left.extend(dir.keys.iter().cloned());
    }
    while let Some(key) = left.pop() {
        found.mark_record((key.seek_key, key.nbytes));
        if !key.is_directory() && !all_read {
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
            let (record, keys) = directory(u, &key, &mut directories)?;
            found.mark_record((record.seek_keys, record.nbytes_keys));
            left.extend(keys);
            continue;
        }
        if let Some(baskets) = put.get(&key.seek_key) {
            match baskets {
                Some(baskets) => baskets.iter().for_each(|&b| found.mark_record(b)),
                None => all_read = false,
            }
            continue;
        }
        if let Some((from, key)) = copied.get(&key.seek_key) {
            let bytes = from.read_object(key, &key.name);
            all_read = bytes.is_ok_and(|bytes| !names_a_branch(&bytes));
            continue;
        }
        // The rest of what this session wrote has its data past the old
        // end, but for what a tree or an `RNTuple` has of the old one it
        // goes on from.
        let old = key.seek_key < u.old_end && !reused.contains(&key.seek_key);
        let key = match continued.get(&key.seek_key) {
            Some(&from) => from,
            None if old => &key,
            None => continue,
        };
        match uses(u, key, &mut objects) {
            Ok(records) => records.into_iter().for_each(|r| found.mark_record(r)),
            Err(_) => all_read = false,
        }
    }
    Ok(all_read)
}

/// The baskets and blobs the object under `key` refers to, whatever its
/// class: a tree may be in a list, or in another tree's.
fn uses(u: &UpdateState, key: &KeyHeader, allowed: &mut Allowance) -> Result<Records> {
    allowed.take(u64::from(key.nbytes), u64::from(key.obj_len))?;
    let bytes = u.reader.read_object(key, &key.name)?;
    if matches!(
        key.class_name.as_str(),
        "ROOT::RNTuple" | "ROOT::Experimental::RNTuple"
    ) {
        let meta = crate::ntuple::metadata_within(&u.reader, &bytes, allowed)?;
        let blobs = meta.blob_offsets(&u.reader, allowed)?;
        return Ok(blobs
            .into_iter()
            .map(|at| (FileOffset::new(at), 1))
            .collect());
    }
    if !names_a_branch(&bytes) && !is_tree(&u.reader, &key.class_name) {
        return Ok(Vec::new());
    }
    drop(bytes);
    match u.reader.object_at(key, key.name.clone(), true)? {
        (Value::Object(object), _) => baskets_in(&object),
        _ => Err(hidden(&key.class_name)),
    }
}

/// Whether the bytes of an object have one of a branch's or a leaf's class
/// in them. Each tree with baskets has: ROOT writes an object that a pointer
/// or a list holds after its class, and the first of a class after a tag
/// and the class's name.
fn names_a_branch(bytes: &[u8]) -> bool {
    let tags = [b"\xff\xff\xff\xffTBran", b"\xff\xff\xff\xffTLeaf"];
    bytes.windows(9).any(|w| tags.iter().any(|tag| w == *tag))
}

fn hidden(class: &str) -> Error {
    Error::unsupported(format!(
        "an object of class {class} that is not decoded may hold a tree"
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
pub(super) fn baskets_in(object: &DynObject) -> Result<Records> {
    let mut out = Vec::new();
    let mut objects = vec![object];
    let mut values: Vec<&Value> = Vec::new();
    let mut branches = false;
    let mut undecoded: Option<&str> = None;
    while let Some(o) = objects.pop() {
        objects.extend(o.bases());
        if o.class() == "TBranch" {
            branches = true;
            let bytes = i64_array(o, "fBasketBytes")?;
            o.member("fBasketSeek")?;
            for (i, seek) in i64_array(o, "fBasketSeek")?.into_iter().enumerate() {
                let nbytes = bytes.get(i).and_then(|&n| u32::try_from(n).ok());
                if let Ok(at @ 1..) = u64::try_from(seek) {
                    out.push((FileOffset::new(at), nbytes.unwrap_or(0)));
                }
            }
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
                    undecoded = Some(class);
                }
                _ => {}
            }
        }
    }
    match undecoded {
        // A class named before is not named again, but referred to.
        Some(class) if branches => Err(hidden(class)),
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
        let mut found = baskets_in(&tree(Value::Null)).expect("read");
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
            assert!(baskets_in(&tree(opaque(known, b"x"))).is_ok(), "{known}");
        }
        let e = baskets_in(&tree(opaque("Mine", b"x"))).expect_err("may be a tree");
        assert_eq!(
            e.to_string(),
            "an object of class Mine that is not decoded may hold a tree"
        );
        // With no branch before it, one would be named.
        let alone = |bytes: &[u8]| {
            baskets_in(&DynObject::new("TList").with("a", opaque("Mine", bytes))).is_ok()
        };
        assert!(alone(b"TBranch, \xff\xff\xff\xffTBox"));
        assert!(!alone(b"..\xff\xff\xff\xffTBranch\0"));
        assert!(!alone(b"..\xff\xff\xff\xffTLeafI\0"));
        let one = DynObject::new("TList").with("a", opaque("TBranchObject", b""));
        assert!(baskets_in(&one).is_err());
        assert!(baskets_in(&DynObject::new("TBranch")).is_err(), "no places");
    }
}
