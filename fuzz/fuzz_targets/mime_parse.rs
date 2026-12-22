#![no_main]
#![forbid(unsafe_code)]

//! Totality target for MIME type parsing and normalization.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Some(mime) = ae_net::MimeType::parse(&text) {
        let _ = mime.essence();
        let _ = mime.serialize();
        let _ = mime.minimized();
        let _ = mime.groups();
        let _ = mime.charset_encoding();
    }
});
