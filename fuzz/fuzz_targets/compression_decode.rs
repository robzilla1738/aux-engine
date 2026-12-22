#![no_main]
#![forbid(unsafe_code)]

//! Totality target for bounded zlib, raw deflate, HTTP deflate, gzip, and Brotli decoders.

use libfuzzer_sys::fuzz_target;

const MAX_OUT_BYTES: usize = 1024 * 1024;

fuzz_target!(|data: &[u8]| {
    let _ = ae_codec::inflate_zlib(data, MAX_OUT_BYTES);
    let _ = ae_codec::inflate_raw(data, MAX_OUT_BYTES);
    let _ = ae_codec::inflate_http_deflate(data, MAX_OUT_BYTES);
    let _ = ae_codec::inflate_gzip(data, MAX_OUT_BYTES);
    let _ = ae_codec::decompress_brotli(data, MAX_OUT_BYTES);
});
