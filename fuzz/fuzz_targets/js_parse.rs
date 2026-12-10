#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the ECMAScript parser.
//!
//! Covers the three shipped entry points: classic script, module, and direct
//! UTF-16 source units. The units path is the interesting one — it is the input
//! model of the spec (ECMA-262 §11) and lets unpaired surrogates and non-UTF-8
//! byte patterns reach the lexer exactly as a `TextDecoder` would deliver them.
//!
//! Invalid syntax must produce `SyntaxError`. The contract is totality: no
//! panic, hang, or unbounded allocation on arbitrary input.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);

    let _ = ae_js_syntax::parse_script(&text);
    let _ = ae_js_syntax::parse_module(&text);

    let (pairs, _) = data.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let _ = ae_js_syntax::parse_script_units(&units, false);
    let _ = ae_js_syntax::parse_script_units(&units, true);
});
