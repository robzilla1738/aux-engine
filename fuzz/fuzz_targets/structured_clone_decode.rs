#![no_main]
#![forbid(unsafe_code)]

//! Totality target for HTML structured clone deserialization and round-trip serialization.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok((graph, root)) = ae_storage::deserialize(data) {
        let _ = ae_storage::serialize(&graph, root);
    }
});
