//! What a dCache door and pool send: the `dcap://` client's reading of the
//! door's lines (`hello`, `open`: welcomes, refusals, the pool to connect
//! to) and GSI token lines, and of the pool's replies and data blocks to
//! single and vector reads. The first two bytes (big-endian) say how many
//! of the rest the door sends; the pool sends what is left.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    rhizoid_io::__fuzz::dcap_replies(data);
});
