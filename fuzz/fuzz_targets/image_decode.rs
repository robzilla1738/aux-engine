#![no_main]
#![forbid(unsafe_code)]

//! Totality target for container-sniffed image decoding and ICC profile extraction.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ae_codec::decode_image(data);
    let _ = ae_codec::decode_png(data);
    if let Ok(Some(icc)) = ae_codec::extract_icc_profile(data) {
        let _ = ae_codec::parse_icc_profile(&icc);
    }
    let _ = ae_codec::parse_icc_profile(data);
});
