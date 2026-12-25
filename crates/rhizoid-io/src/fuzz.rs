//! Entry points for the fuzz targets (`fuzz/`): the decoders of untrusted
//! bytes, reached directly rather than through a whole file. Feature
//! `_fuzz`; not part of the API.

use crate::core::buffer::RBuffer;
use crate::core::directory::{DirectoryRecord, decode_free_list, decode_key_list};
use crate::core::header::FileHeader;
use crate::core::key::KeyHeader;
use crate::core::time::Uuid;

/// Choices made by the bytes of a fuzz input, zeros once they run out: what
/// the targets of nested structures build them with.
#[derive(Debug)]
pub(crate) struct Choices<'a>(pub(crate) &'a [u8]);

impl Choices<'_> {
    pub(crate) fn byte(&mut self) -> u8 {
        match self.0.split_first() {
            Some((b, rest)) => {
                self.0 = rest;
                *b
            }
            None => 0,
        }
    }

    /// A number below `n`.
    pub(crate) fn below(&mut self, n: usize) -> usize {
        usize::from(self.byte()) % n.max(1)
    }

    pub(crate) fn one_of<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())]
    }

    pub(crate) fn is_done(&self) -> bool {
        self.0.is_empty()
    }
}

/// Objects of generated classes: their own bases and members, collections
/// of collections, long names; lists that refer to each other.
pub fn nested_objects(data: &[u8]) {
    // Errors are fine: the target looks for panics, aborts and hangs.
    let _ = crate::streamer::fuzz_nested(data);
}

/// An `RNTuple` of generated fields, columns and pages, read in full.
pub fn nested_ntuple(data: &[u8]) {
    crate::ntuple::fuzz_nested(data);
}

/// ROOT's compressed-block framing and codecs. The first four bytes are the
/// claimed uncompressed size (capped at 16 MiB), the rest the blocks.
pub fn decompress(data: &[u8]) {
    let Some((len, blocks)) = data.split_first_chunk::<4>() else {
        return;
    };
    let obj_len = usize::try_from(u32::from_le_bytes(*len) % (16 << 20)).unwrap_or(0);
    let _ = crate::compress::decompress(blocks, obj_len);
}

/// The fixed records, each decoded from the start of `data`.
pub fn records(data: &[u8]) {
    let _ = FileHeader::decode(data);
    let _ = KeyHeader::decode(&mut RBuffer::new(data, 0));
    let _ = DirectoryRecord::decode(&mut RBuffer::new(data, 0));
    let _ = decode_key_list(&mut RBuffer::new(data, 0), u64::MAX);
    let _ = decode_free_list(&mut RBuffer::new(data, 0));
    let _ = Uuid::decode(&mut RBuffer::new(data, 0));
}

/// The `StreamerInfo` list, then objects decoded with the descriptions.
pub fn streamer_infos(data: &[u8]) {
    crate::streamer::fuzz_decode(data);
}

/// The `RNTuple` anchor, header, footer and page list.
pub fn rntuple_envelopes(data: &[u8]) {
    crate::ntuple::fuzz_envelopes(data);
}

/// One `RNTuple` page.
pub fn rntuple_page(column: u16, bits: u16, range: Option<(f64, f64)>, raw: &[u8], n: usize) {
    crate::ntuple::fuzz_page(column, bits, range, raw, n);
}

/// A `TBasket` record, alone and embedded.
pub fn basket(data: &[u8]) {
    crate::tree::fuzz_basket(data);
}

/// The XRootD client's response parsers, and a server's byte stream
/// through its demultiplexer.
#[cfg(all(feature = "xrootd", not(target_arch = "wasm32")))]
pub fn xrootd_responses(data: &[u8]) {
    crate::io::xrootd_proto::fuzz_parsers(data);
    crate::io::xrootd::fuzz_stream(data);
}

/// The GSI client's checks of a server's answers: certificates, chains,
/// signatures, Diffie-Hellman values, buffers.
#[cfg(all(feature = "xrootd-gsi", not(target_arch = "wasm32")))]
pub fn gsi_answer(data: &[u8]) {
    crate::io::xrootd_gsi::fuzz_answer(data);
}

/// The dcap client's reading of what a door and a pool send: the door's
/// lines (and GSI token lines, with `dcap-gsi`), the pool's replies and
/// blocks. The first two bytes say how many of the rest are the door's.
#[cfg(all(feature = "dcap", not(target_arch = "wasm32")))]
pub fn dcap_replies(data: &[u8]) {
    crate::io::dcap::fuzz_replies(data);
}

/// The Zstandard encoder: the first byte picks the level, and the rest
/// is compressed and read back.
pub fn zstd_levels(data: &[u8]) {
    if let Some((level, block)) = data.split_first() {
        crate::compress::fuzz_zstd(level % 9 + 1, block);
    }
}

/// The Zstandard decoder: the first three bytes are the size a block claims
/// (capped at 1 MiB), and the rest a frame without its magic number, put
/// back here. Gives the frame and what it decodes to, if it does to that
/// size: for the target to compare with another decoder.
pub fn zstd_frames(data: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let ([a, b, c], rest) = data.split_first_chunk::<3>()?;
    let size = usize::try_from(u32::from_le_bytes([*a, *b, *c, 0]) % (1 << 20)).ok()?;
    let frame = [&[0x28, 0xB5, 0x2F, 0xFD], rest].concat();
    let decoded = crate::compress::fuzz_zstd_frame(&frame, size)?;
    Some((frame, decoded))
}

/// A file copied without its free space, and merged with itself, into
/// memory: every offset the copy follows is the file's claim.
#[cfg(not(target_arch = "wasm32"))]
pub fn compact(data: &[u8]) {
    let limits = crate::ReadLimits::untrusted().max_object_bytes(8 << 20);
    let options = crate::ReadOptions::default().limits(limits);
    let Ok(file) = crate::File::from_source(data.to_vec(), options) else {
        return;
    };
    let create = |options| {
        let sink = Box::new(crate::io::MemorySink::new());
        crate::write::WritableFile::to_sink(sink, "copy.root", options)
    };
    let _ = crate::write::copy(&file, create);
    let _ = crate::write::twice(&file, create);
}

#[cfg(test)]
mod tests {
    /// Inputs from a fixed sequence, some short and some long.
    fn inputs() -> impl Iterator<Item = Vec<u8>> {
        let mut x = 0x9E37_79B9_7F4A_7C15_u64;
        (0..200_usize).map(move |i| {
            let mut byte = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[3]
            };
            (0..8 + 3 * i).map(|_| byte()).collect()
        })
    }

    /// The nested structures of the fuzz target, a few on every run: they
    /// read or fail, within their budget.
    #[test]
    fn nested_structures_read_or_fail() {
        for input in inputs() {
            super::nested_objects(&input);
            super::nested_ntuple(&input);
        }
        super::nested_objects(&[]);
        super::nested_ntuple(&[]);
    }

    /// What the fuzzer found slow (seconds where milliseconds will do): a
    /// vector of empty maps whose type has a name of 60 000 characters,
    /// named again for each of them. The bound leaves room for slow
    /// runners: it took more than 10 s.
    #[test]
    fn a_slow_nested_input_is_quick() {
        let empty_maps: &[u8] = &[
            0xd5, 0x00, 0xc7, 0x7d, 0x94, 0xca, 0xca, 0xca, 0x27, 0xca, 0x27, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x36, 0xbd, 0x55, 0x6b, 0x97, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x37, 0xbd, 0x55, 0x6b, 0x97, 0xd5, 0x41, 0xf5, 0x71, 0xc7,
        ];
        let start = std::time::Instant::now();
        super::nested_objects(empty_maps);
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    /// What the fuzzer found slow (6.3 s under `AddressSanitizer`, past
    /// 10 s on a slower runner): 14 bytes that make a collection of 60 000
    /// values nested where threads start, under `AddressSanitizer`, whose
    /// steps are counted; each value starts one. With threads on, the read
    /// stops at the limit of an untrusted file's object. The time is not
    /// checked, as it is the system's: Windows starts 4096 threads, one
    /// after the other, in 0.3 s, and in minutes when every core is busy.
    #[test]
    fn a_thread_for_each_value_stops_at_the_limit() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/fuzz/nested-a-thread-per-value-of-a-deep-collection.bin"
        );
        let data = std::fs::read(path).expect("read");
        let Some((0..128, rest)) = data.split_first() else {
            unreachable!("an input of `nested_objects`")
        };
        let read = crate::streamer::counting_steps(|| crate::streamer::fuzz_nested(rest));
        let e = read.expect_err("past the limit");
        assert_eq!(e.kind(), crate::ErrorKind::LimitExceeded, "{e}");
        assert!(
            e.to_string()
                .contains("would start more than 4096 `rhizoid-deep` threads"),
            "{e}"
        );
    }

    /// The input that timed out on the nightly's runner, its last byte now
    /// asking for no threads: under `AddressSanitizer`, its steps counted,
    /// the read stops where the caller's thread would, and starts none.
    #[test]
    fn a_deep_collection_without_threads_stops_on_the_callers_thread() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/fuzz/nested-a-deep-collection-without-threads.bin"
        );
        let data = std::fs::read(path).expect("read");
        let Some((0..128, rest)) = data.split_first() else {
            unreachable!("an input of `nested_objects`")
        };
        let read = crate::streamer::counting_steps(|| crate::streamer::fuzz_nested(rest));
        let e = read.expect_err("too deep");
        assert_eq!(e.kind(), crate::ErrorKind::LimitExceeded, "{e}");
        assert!(
            e.to_string().contains("`ReadOptions::deep_threads(true)`"),
            "{e}"
        );
    }

    /// The two inputs that timed out on the nightly's runner (10 s, on
    /// 2026-12-13 and 14): about fifty bytes that make a class its own base
    /// with a collection whose type nests thousands deep, a name of 48 KB
    /// and of 16 KB parsed for each object. They stop at a limit, and
    /// soon: a release build took 3.1 s and 1.5 s, and takes 15 ms at most
    /// (Apple M4 Pro, 2026-12-14). The bound is for debug builds, as CI
    /// runs; `nested_types_are_parsed_in_one_pass` is of the time in both.
    #[test]
    fn long_nested_types_for_each_object_stop_at_a_limit() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/fuzz/");
        for (name, limit) in [
            (
                "nested-a-long-nested-type-for-each-object.bin",
                "objects expand too far",
            ),
            (
                "nested-a-long-nested-map-for-each-object.bin",
                "nested more than 256 deep",
            ),
        ] {
            let data = std::fs::read(format!("{folder}{name}")).expect("read");
            let Some((0..128, rest)) = data.split_first() else {
                unreachable!("an input of `nested_objects`")
            };
            let start = std::time::Instant::now();
            let read = crate::streamer::counting_steps(|| crate::streamer::fuzz_nested(rest));
            let took = start.elapsed();
            let e = read.expect_err("past a limit");
            assert_eq!(e.kind(), crate::ErrorKind::LimitExceeded, "{name}: {e}");
            assert!(e.to_string().contains(limit), "{name}: {e}");
            assert!(took < std::time::Duration::from_secs(5), "{name}: {took:?}");
        }
    }

    /// The Zstandard encoder's target, on every run: bytes of little and of
    /// much repetition, at the level their first byte picks.
    #[test]
    fn what_zstandard_compresses_reads_back() {
        for (i, mut input) in inputs().enumerate() {
            if i % 2 == 0 {
                // Repeats, which noise has none of.
                let half = input.len() / 2;
                input.copy_within(..half, half);
            }
            super::zstd_levels(&input);
        }
        super::zstd_levels(&[]);
        super::zstd_levels(&[4]);
    }

    /// The Zstandard decoder's target, on every run: a frame reads to the
    /// size claimed, and to no other.
    #[test]
    fn zstandard_frames_read_or_fail() {
        // One block, the last: 1000 times 7; a window of 1 MiB.
        let input = [0xE8, 3, 0, 0, 0x50, 0x43, 0x1F, 0, 7];
        let (frame, decoded) = super::zstd_frames(&input).expect("reads");
        assert_eq!(frame, [&[0x28, 0xB5, 0x2F, 0xFD], &input[3..]].concat());
        assert_eq!(decoded, [7; 1000]);
        for size in [0xE7, 0xE9] {
            let mut other = input;
            other[0] = size;
            assert_eq!(super::zstd_frames(&other), None);
        }
        for input in inputs() {
            super::zstd_frames(&input);
        }
    }

    /// The compaction target, on every run: bytes that are no file, and
    /// files cut short or damaged, are copied or refused.
    #[test]
    fn damaged_files_compact_or_fail() {
        for input in inputs().take(20) {
            super::compact(&input);
        }
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        for name in ["root_tree.root", "root_ntuple.root", "uproot_trees.root"] {
            let whole = std::fs::read(fixtures.join(name)).expect("fixture");
            super::compact(&whole);
            super::compact(&whole[..whole.len() / 2]);
            // One byte changed at a time, across the file.
            for at in (0..whole.len()).step_by(whole.len() / 97 + 1) {
                let mut damaged = whole.clone();
                damaged[at] ^= 0x5A;
                super::compact(&damaged);
            }
        }
    }
}
