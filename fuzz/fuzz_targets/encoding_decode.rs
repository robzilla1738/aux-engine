#![no_main]
#![forbid(unsafe_code)]

//! Totality target for WHATWG Encoding label lookup, BOM sniffing, HTML meta prescan, and streaming decoding.

use ae_encoding::{
    TextDecodeOptions, TextDecoder, TextDecoderOptions, bom_sniff, decode_with_bom_sniffing,
    determine_character_encoding, encoding_for_label, encoding_for_label_bytes,
    prescan_byte_stream, prescan_meta_charset, xml_encoding,
};
use libfuzzer_sys::fuzz_target;

const LABELS: &[&str] = &["utf-8", "windows-1252", "shift_jis", "gbk", "utf-16le"];

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = encoding_for_label(&text);
    let _ = encoding_for_label_bytes(data);
    let _ = bom_sniff(data);
    let _ = decode_with_bom_sniffing(data, ae_encoding::encoding_rs::WINDOWS_1252);
    let _ = prescan_byte_stream(data);
    let _ = prescan_meta_charset(data);
    let _ = xml_encoding(data);
    let _ = determine_character_encoding(data, None, None);

    if let Some((&selector, payload)) = data.split_first() {
        let label = LABELS[usize::from(selector) % LABELS.len()];
        let opts = TextDecoderOptions {
            fatal: selector & 0x10 != 0,
            ignore_bom: selector & 0x20 != 0,
        };
        if let Ok(mut decoder) = TextDecoder::new(label, opts) {
            let _ = decoder.decode(payload, TextDecodeOptions::default());
        }
        if let Ok(mut stream_decoder) = TextDecoder::new(label, TextDecoderOptions::default()) {
            for chunk in payload.chunks(3) {
                let _ = stream_decoder.decode(chunk, TextDecodeOptions { stream: true });
            }
            let _ = stream_decoder.decode(&[], TextDecodeOptions { stream: false });
        }
    }
});
