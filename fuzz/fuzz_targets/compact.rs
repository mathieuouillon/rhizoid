//! A file copied without its free space: the copy follows the offsets the
//! file gives for its baskets, pages and envelopes.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    rhizoid_io::__fuzz::compact(data);
});
