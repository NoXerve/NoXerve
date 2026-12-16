//! The frames between workers and clients (protocol section 9): any bytes
//! a peer sends on a link. Decoding must not panic, and a frame that
//! decodes encodes to bytes that decode to the same frame.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_runtime::wire::{decode, encode};

fuzz_target!(|data: &[u8]| {
    let Ok(frame) = decode(data) else {
        return;
    };
    // A frame too large to send is refused, not a bug.
    let Ok(bytes) = encode(&frame) else {
        return;
    };
    let again = decode(&bytes).expect("an encoded frame decodes");
    // Compared as bytes: a NaN is not equal to itself.
    assert_eq!(encode(&again).expect("it encodes again"), bytes);
});
