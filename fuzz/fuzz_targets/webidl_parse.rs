#![no_main]
#![forbid(unsafe_code)]

//! Totality target for `ae-specgen` WebIDL and strict RFC 8259 JSON parsers.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = ae_specgen::parse_webidl(&text);
    let _ = ae_specgen::parse_json(&text);
});
