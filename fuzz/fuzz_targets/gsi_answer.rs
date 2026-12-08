//! What a server answers a GSI login: the client's parsing and checks of
//! the server's certificate, its chain up to the authorities of the
//! recorded exchange, its signatures and its Diffie-Hellman value.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    rhizoid_io::__fuzz::gsi_answer(data);
});
