#![no_main]
#![forbid(unsafe_code)]

//! Totality target for WOFF 1.0 and WOFF 2.0 font decoders paired with `ae-codec`.

use libfuzzer_sys::fuzz_target;

const MAX_SFNT_BYTES: usize = 16 * 1024 * 1024;

fn decode_and_parse(data: &[u8]) {
    if let Ok(sfnt) =
        ae_text::decode_woff1_with(data, |src| ae_codec::inflate_zlib(src, MAX_SFNT_BYTES))
    {
        let _ = ae_text::Face::from_bytes(&sfnt, 0);
    }
    if let Ok(sfnt) =
        ae_text::decode_woff2_with(data, |src| ae_codec::decompress_brotli(src, MAX_SFNT_BYTES))
    {
        let _ = ae_text::Face::from_bytes(&sfnt, 0);
    }
}

fuzz_target!(|data: &[u8]| {
    decode_and_parse(data);

    let Some((&tag, rest)) = data.split_first() else {
        return;
    };
    let mut guided = Vec::with_capacity(4 + rest.len());
    guided.extend_from_slice(if tag & 1 == 0 { b"wOFF" } else { b"wOF2" });
    guided.extend_from_slice(rest);
    decode_and_parse(&guided);
});
