#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the clean-room PNG decoder (signature-guided).

use libfuzzer_sys::fuzz_target;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fuzz_target!(|data: &[u8]| {
    let mut buf = Vec::with_capacity(PNG_SIGNATURE.len() + data.len());
    if !data.starts_with(PNG_SIGNATURE) {
        buf.extend_from_slice(PNG_SIGNATURE);
    }
    buf.extend_from_slice(data);
    let _ = ae_codec::decode_png(&buf);
});
