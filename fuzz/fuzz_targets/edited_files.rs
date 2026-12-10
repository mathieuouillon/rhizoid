//! Files ROOT wrote without compression, with a few numbers of them changed:
//! what objects say of the rest of the file (entries, baskets, clusters,
//! counts, places), which a fuzzer of whole files seldom reaches, as they
//! are compressed there. An input edits one object, or the file's own
//! records, and the object is read, or the file copied and merged with
//! itself, or updated. A column holds as many entries as asked for, and an
//! update keeps the keys there were.
#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rhizoid_fuzz::{Shared, read_everything, untrusted};
use rhizoid_io::objects::Named;
use rhizoid_io::read::BatchSize;
use rhizoid_io::{File, FileWriter, ReadOptions, UpdateOptions, WriteAt};

/// The files edited, and where the objects of their keys are.
struct Base {
    bytes: &'static [u8],
    keys: Vec<Key>,
}

struct Key {
    /// Its name and cycle; empty for the records of the file.
    path: String,
    tree: bool,
    at: usize,
    len: usize,
}

static BASES: LazyLock<Vec<Base>> = LazyLock::new(|| {
    let files: [&'static [u8]; 3] = [
        include_bytes!("../../crates/rhizoid-io/tests/data/root_odd_leaves.root"),
        include_bytes!("../../crates/rhizoid-io/tests/data/root_odd_objects.root"),
        include_bytes!("../../crates/rhizoid-io/tests/data/root_odd_layout.root"),
    ];
    let base = |bytes: &'static [u8]| {
        let file = File::from_source(bytes.to_vec(), ReadOptions::new()).expect("a base");
        // The header and the root directory's record; then what is last, the
        // class descriptions, the key list and the free list.
        let records = |at, len| Key {
            path: String::new(),
            tree: false,
            at,
            len,
        };
        let last = bytes.len().saturating_sub(4000);
        let mut keys = vec![records(0, 300), records(last, 4000)];
        for key in file.keys() {
            keys.push(Key {
                path: format!("{};{}", key.name(), key.cycle()),
                tree: matches!(key.class_name(), "TTree" | "TNtuple" | "TNtupleD"),
                at: usize::try_from(key.offset().get()).expect("small"),
                len: usize::try_from(key.stored_len()).expect("small") + 100,
            });
        }
        Base { bytes, keys }
    };
    files.map(base).into()
});

/// One edit takes this many bytes of the input.
const EDIT: usize = 5;
const MAX_EDITS: usize = 12;
const MAX_ENTRIES: u64 = 4096;

/// Numbers that break what is not checked.
const VALUES: [u64; 14] = [
    0,
    1,
    2,
    0x7F,
    0xFF,
    0x100,
    0x7FFF,
    0xFFFF,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFF,
    1 << 40,
    0x7FFF_FFFF_FFFF_FFFF,
    u64::MAX,
];

fn edit(base: &Base, key: &Key, edits: &[u8]) -> Vec<u8> {
    let mut data = base.bytes.to_vec();
    for e in edits.chunks_exact(EDIT).take(MAX_EDITS) {
        let [a, b, op, value, more] = e else {
            continue;
        };
        let offset = (usize::from(*a) << 8 | usize::from(*b)) % key.len;
        let chosen = VALUES[usize::from(*value) % VALUES.len()].wrapping_add(u64::from(*more));
        let width = [1, 2, 4, 8][usize::from(*op) % 4];
        let Some(spot) = data
            .get_mut(key.at + offset..)
            .and_then(|rest| rest.get_mut(..width))
        else {
            continue;
        };
        if op & 4 == 0 {
            spot.copy_from_slice(&chosen.to_be_bytes()[8 - width..]);
        } else if let Some(byte) = spot.last_mut() {
            // A number a little larger or smaller, or a bit.
            *byte = if op & 8 == 0 {
                byte.wrapping_add(*value)
            } else {
                *byte ^ (1 << (value % 8))
            };
        }
    }
    data
}

/// Every branch of a tree, read in pieces: each as long as what was asked
/// for.
fn read_pieces(file: &File, name: &str) {
    let Ok(tree) = file.tree(name) else { return };
    let _ = (tree.clusters().len(), tree.to_string());
    let n = tree.len().min(MAX_ENTRIES);
    for branch in tree.readable_branches() {
        for range in [0..n, n / 2..n, n / 3..n / 2] {
            if let Ok(column) = tree.read(branch.name(), range.clone()) {
                let len = u64::try_from(column.len()).expect("small");
                assert_eq!(len, range.end - range.start, "{} of {name}", branch.name());
            }
        }
    }
    for size in [BatchSize::Cluster, BatchSize::entries(7)] {
        let Ok(reader) = tree.reader().selection(0..n).batch_size(size).build() else {
            continue;
        };
        for batch in reader.take(16) {
            let Ok(batch) = batch else { break };
            for (name, column) in batch.columns() {
                assert_eq!(column.len(), batch.len(), "{name}");
            }
        }
    }
}

fn keys(file: &File) -> Vec<(String, u16)> {
    let key = |k: rhizoid_io::KeyInfo<'_>| (k.name().to_owned(), k.cycle());
    file.keys().map(key).collect()
}

/// What an update leaves has the keys there were, and the new one.
fn update(data: &[u8]) {
    let Ok(file) = File::from_source(data.to_vec(), ReadOptions::new()) else {
        return;
    };
    let mut sink = Shared::default();
    if sink
        .write_all_at(rhizoid_io::FileOffset::new(0), data)
        .is_err()
    {
        return;
    }
    let options = UpdateOptions::default().reproducible(true);
    let written =
        FileWriter::update_in(data.to_vec(), Box::new(sink.clone()), options).and_then(|f| {
            f.put("a new one", &Named::new("new", ""))?;
            f.finish()
        });
    if written.is_err() {
        return;
    }
    let after =
        File::from_source(sink.bytes(), ReadOptions::new()).expect("the file after an update");
    let found = keys(&after);
    for key in keys(&file) {
        assert!(found.contains(&key), "{key:?} was lost");
    }
    assert!(after.get::<Named>("a new one").is_ok());
}

fuzz_target!(|input: &[u8]| {
    let [which, key, edits @ ..] = input else {
        return;
    };
    let base = &BASES[usize::from(*which) % BASES.len()];
    let key = &base.keys[usize::from(*key) % base.keys.len()];
    let data = edit(base, key, edits);
    match usize::from(*which) / BASES.len() % 8 {
        0 => rhizoid_io::__fuzz::compact(&data),
        1 => update(&data),
        2 => read_everything(&data),
        _ => {
            let Ok(file) = File::from_source(data, untrusted()) else {
                return;
            };
            if key.tree {
                read_pieces(&file, &key.path);
            } else if key.path.is_empty() {
                let _ = file.check();
                let _ = file.streamer_infos();
            } else {
                let _ = file.get_dyn(&key.path);
            }
        }
    }
});
