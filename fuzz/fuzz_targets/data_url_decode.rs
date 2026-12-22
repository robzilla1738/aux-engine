#![no_main]
#![forbid(unsafe_code)]

//! Totality target for `data:` URL parsing, decoding, and replaced-element attribute helpers.

use ae_runtime::dom::replaced::{
    decode_data_url, decode_image, parse_data_url_bytes, parse_dimension_attribute, sniff_format,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = sniff_format(data);
    let _ = decode_image(data);

    let text = String::from_utf8_lossy(data);
    let _ = parse_data_url_bytes(&text);
    let _ = decode_data_url(&text);
    let _ = parse_dimension_attribute(&text);
});
