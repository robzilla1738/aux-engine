#![no_main]
#![forbid(unsafe_code)]

//! Totality target for WebP decoding via `ae_codec::decode_image` (magic-guided).

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()) {
        let _ = ae_codec::decode_image(data);
        return;
    }
    let riff_size = u32::try_from(data.len().saturating_add(4)).unwrap_or(u32::MAX);
    let mut buf = Vec::with_capacity(12 + data.len());
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WEBP");
    buf.extend_from_slice(data);
    let _ = ae_codec::decode_image(&buf);
});
