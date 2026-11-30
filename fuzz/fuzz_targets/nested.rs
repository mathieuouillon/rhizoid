//! Structures that nest, refer and repeat, built rather than found: classes
//! that are their own bases or members, collections of collections, lists
//! that refer to each other, long names; `RNTuple` fields in chains and
//! loops, over columns and pages that overlap. Random bytes rarely make
//! them. Each reads or fails, within its budget.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    match data.split_first() {
        Some((0..128, rest)) => rhizoid_io::__fuzz::nested_objects(rest),
        Some((_, rest)) => rhizoid_io::__fuzz::nested_ntuple(rest),
        None => {}
    }
});
