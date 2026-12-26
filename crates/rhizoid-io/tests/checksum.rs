//! `StreamerInfo::compute_checksum` against the checksums ROOT stored, for
//! every class description written by ROOT 6 in the fixtures and, with
//! `RHIZOID_CORPUS`, in the corpus.
//!
//! ROOT stores its dictionary's checksum (`TClass::GetCheckSum`); ours is
//! computed from the description. The two agree but for what a description
//! does not give: members that are a `std::unique_ptr` (described as a
//! pointer) or a `std::array` (as a C array), and classes ROOT reads as
//! collections (one element, `This`). ROOT 5 files used older variants of
//! the checksum.

use std::path::{Path, PathBuf};

use rhizoid_io::ReadOptions;
use rhizoid_io::streamer::StreamerInfo;

#[path = "support/corpus.rs"]
mod corpus;

fn files() -> Vec<PathBuf> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut out: Vec<PathBuf> = [
        "root_hists.root",
        "uproot_trees.root",
        "uproot_hists.root",
        "root_members.root",
        "root_user.root",
        "root_user_tree.root",
    ]
    .iter()
    .map(|n| data.join(n))
    .collect();
    out.extend(corpus::root_files().unwrap_or_default());
    out
}

#[test]
fn checksums_are_root_s() {
    /// The checksums of classes ROOT writes no description of (from
    /// ROOT 6.42's `TClass::GetCheckSum`).
    const KNOWN: [(&str, u32); 7] = [
        ("TArrayC", 0xae87_9936),
        ("TArrayS", 0x035c_9314),
        ("TArrayI", 0xd9d5_71c7),
        ("TArrayL", 0xfcfc_b489),
        ("TArrayL64", 0x18e7_0794),
        ("TArrayF", 0x5a0b_f6f1),
        ("TArrayD", 0x7139_ef34),
    ];
    /// The descriptions whose checksum is not what ROOT stored, by class
    /// and the checksum stored:
    /// - `TF1`: members held by `std::unique_ptr`;
    /// - the others: a member that is a `std::array<T, N>`, which the
    ///   dictionary hashes as `array<T,N>` and the description gives as
    ///   `T[N]`.
    const EXCEPTIONS: [(&str, u32); 4] = [
        ("TF1", 0x7223_ffd8),
        ("mu2e::CrvHitInfoReco", 0x28b4_05fb),
        ("AnalysisTree::EventHeader", 0xbe0f_ff4b),
        ("ExampleFail", 0xa015_597b),
    ];
    /// Classes ROOT reads as collections, described by one element, `This`:
    /// it checksums them by their names (and, for some of ATLAS's
    /// `DataVector`s, bases the description does not give), not from that
    /// element; this crate never writes their descriptions. ROOT stores one
    /// checksum for every `pair` (of a map's entries).
    fn is_collection(info: &StreamerInfo) -> bool {
        info.class_name().starts_with("pair<")
            || matches!(info.elements(), [only] if only.name() == "This")
    }
    let (mut checked, mut differ) = (0, Vec::new());
    let files: Vec<(PathBuf, Vec<StreamerInfo>)> = files()
        .into_iter()
        .filter_map(|path| {
            let file = ReadOptions::new()
                .deep_threads(true)
                .open(&path)
                .expect("open");
            (file.header().version() >= 60000)
                .then(|| (path, file.streamer_infos().expect("descriptions")))
        })
        .collect();
    // A base a file does not describe takes its checksum from another file.
    let anywhere = |name: &str| {
        files
            .iter()
            .flat_map(|(_, infos)| infos)
            .find(|i| i.class_name() == name)
            .map(StreamerInfo::checksum)
    };
    for (path, infos) in &files {
        let base = |name: &str, version: i32| {
            infos
                .iter()
                .find(|i| i.class_name() == name && (version <= 0 || i.class_version() == version))
                .or_else(|| infos.iter().find(|i| i.class_name() == name))
                .map(StreamerInfo::checksum)
                .or_else(|| KNOWN.iter().find(|(n, _)| *n == name).map(|(_, c)| *c))
                .or_else(|| anywhere(name))
        };
        for info in infos {
            // Classes ROOT writes without a computed checksum.
            if info.checksum() == 0 || info.class_version() <= 0 || is_collection(info) {
                continue;
            }
            checked += 1;
            let ours = info.compute_checksum(base);
            let excepted = EXCEPTIONS.contains(&(info.class_name(), info.checksum()));
            if (ours == info.checksum()) == excepted {
                differ.push(format!(
                    "{}: {} v{} stored {:#010x}, computed {ours:#010x} (excepted: {excepted})",
                    path.file_name().expect("name").to_string_lossy(),
                    info.class_name(),
                    info.class_version(),
                    info.checksum()
                ));
            }
        }
    }
    differ.sort();
    differ.dedup();
    assert!(
        differ.is_empty(),
        "{checked} checked, {} are not as expected:\n{}",
        differ.len(),
        differ.join("\n")
    );
    assert!(checked > 20);
}
