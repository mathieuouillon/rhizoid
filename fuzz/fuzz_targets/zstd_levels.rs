//! The Zstandard match finder: what it compresses, at every level, reads
//! back as it was.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    rhizoid_io::__fuzz::zstd_levels(data);
});
