#![no_main]
#![forbid(unsafe_code)]

//! Totality target for `ae-js-bytecode` binary program decoding.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(program) = ae_js_bytecode::Program::from_bytes(data) {
        let _ = program.to_bytes();
    }
});
