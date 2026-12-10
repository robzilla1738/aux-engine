#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the WHATWG HTML parser.
//!
//! The production pipeline decodes bytes to a text stream before parsing, so the
//! target models that boundary explicitly: UTF-8 is decoded lossily (the decoder
//! never fails and never preserves invalid sequences) and the raw bytes are also
//! fed as UTF-16 code units, which is the input model html5lib-tests uses and the
//! only way an unpaired surrogate can reach the tokenizer.
//!
//! Malformed markup is expected. The contract is that parsing is total: every
//! input either produces a document or a typed parse failure, and never a panic,
//! hang, out-of-bounds read, or unbounded allocation.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);

    // Full document parse with the shipped default options.
    if let Ok(result) = ae_html::parse_document(&text) {
        // Serializer is part of the same round trip: reparse its output.
        let serialized = ae_html::serialize_document(&result.document);
        let _ = ae_html::parse_document(&serialized);
    }

    // Speculative preload scanner shares the tokenizer and runs before tree
    // construction in the real pipeline.
    let _ = ae_html::scan_preloads(&text);

    // Fragment parsing, one context per namespace the tree builder supports.
    let _ = ae_html::parse_fragment(ae_html::Namespace::Html, "div", &text);
    let _ = ae_html::parse_fragment(ae_html::Namespace::Svg, "svg", &text);
    let _ = ae_html::parse_fragment(ae_html::Namespace::MathMl, "math", &text);

    // Exact UTF-16 input stream, including unpaired surrogates.
    let (pairs, _) = data.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let _ = ae_html::Tokenizer::from_units(&units).tokenize_all_units();
});
