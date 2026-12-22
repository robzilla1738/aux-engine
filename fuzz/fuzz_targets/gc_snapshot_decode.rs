#![no_main]
#![forbid(unsafe_code)]

//! Totality target for `ae-gc` heap snapshot deserialization.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(snapshot) = ae_gc::HeapSnapshot::from_bytes(data) {
        let _ = snapshot.to_bytes();
    }
});
