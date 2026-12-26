//! The Zstandard decoder: any frame gives an error, or the bytes that
//! ruzstd, another decoder, reads from it.
#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Read;

fuzz_target!(|data: &[u8]| {
    let Some((frame, ours)) = rhizoid_io::__fuzz::zstd_frames(data) else {
        return;
    };
    // ruzstd refuses some frames of ours: windows past 128 MiB, Huffman
    // codes of 12 bits.
    let mut theirs = Vec::new();
    if let Ok(decoder) = ruzstd::decoding::StreamingDecoder::new(&frame[..])
        && decoder
            .take(ours.len() as u64 + 1)
            .read_to_end(&mut theirs)
            .is_ok()
    {
        assert!(ours == theirs, "the decoders disagree");
    }
});
