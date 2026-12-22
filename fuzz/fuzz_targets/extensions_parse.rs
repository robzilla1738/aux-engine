#![no_main]
#![forbid(unsafe_code)]

//! Totality target for WebExtension manifests, match patterns, redirect URLs, and native messaging frames.

use ae_extensions::{MatchPattern, RedirectUrl, decode_frame, decode_json_message, parse_manifest};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = decode_frame(data);
    let _ = decode_json_message(data);

    let text = String::from_utf8_lossy(data);
    let _ = parse_manifest(&text);
    if let Ok(pattern) = MatchPattern::parse(&text) {
        let _ = pattern.matches("https://example.com/path");
    }
    let _ = RedirectUrl::parse(&text);
});
