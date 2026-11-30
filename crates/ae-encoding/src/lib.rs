#![forbid(unsafe_code)]

//! Tier 0 WHATWG Encoding implementation for Aux Engine.
//!
//! The crate provides exact label resolution, BOM handling, HTML's 1024-byte
//! `<meta charset>` prescan, panic-free streaming decoder state machines, and the
//! UTF-8 `TextEncoder` API. All byte-to-scalar conversion is delegated to the
//! approved, audited pure-Rust `encoding_rs` leaf crate while preserving Aux
//! Engine's infallible-on-untrusted-input error discipline.
//!
//! Spec: WHATWG Encoding (<https://encoding.spec.whatwg.org/>) and WHATWG HTML
//! §13.2.3.2 (<https://html.spec.whatwg.org/multipage/parsing.html#determining-the-character-encoding>).

pub mod labels;
pub mod sniff;
pub mod stream;

pub use encoding_rs;
pub use encoding_rs::Encoding;
pub use labels::{
    LegacyDecodeOutput, bom_sniff, decode_with_bom_sniffing, encode_html, encoding_for_label,
    encoding_for_label_bytes, output_encoding, utf8_decode, utf8_decode_without_bom,
    utf8_decode_without_bom_or_fail, utf8_encode,
};
pub use sniff::{
    META_PRESCAN_BYTE_LIMIT, PrescanResult, PrescanSource, extract_meta_charset,
    prescan_byte_stream, prescan_meta_charset, xml_encoding,
};
pub use stream::{
    DecodeError, EncodeIntoResult, TextDecodeOptions, TextDecoder, TextDecoderOptions, TextEncoder,
};

#[cfg(test)]
mod integration_tests {
    use encoding_rs::{SHIFT_JIS, UTF_8, UTF_16LE, WINDOWS_1252};

    use super::*;

    #[test]
    fn labels_normalize_ascii_whitespace_and_case() {
        assert_eq!(encoding_for_label(" \tUTF-8\r\n"), Some(UTF_8));
        assert_eq!(encoding_for_label("LATIN1"), Some(WINDOWS_1252));
        assert_eq!(encoding_for_label("shift-jis"), Some(SHIFT_JIS));
        assert_eq!(encoding_for_label("utf-32"), None);
    }

    #[test]
    fn output_encoding_never_returns_utf16_or_replacement() {
        assert_eq!(output_encoding(UTF_16LE), UTF_8);
        assert_eq!(output_encoding(encoding_rs::REPLACEMENT), UTF_8);
        assert_eq!(output_encoding(SHIFT_JIS), SHIFT_JIS);
    }

    #[test]
    fn bom_sniffing_overrides_fallback() {
        assert_eq!(bom_sniff(&[0xEF, 0xBB, 0xBF]), Some(UTF_8));
        assert_eq!(bom_sniff(&[0xFF, 0xFE]), Some(UTF_16LE));

        let decoded = decode_with_bom_sniffing(&[0xFF, 0xFE, b'a', 0], SHIFT_JIS);
        assert_eq!(decoded.encoding, UTF_16LE);
        assert_eq!(decoded.text, "a");
        assert!(!decoded.had_errors);
    }

    #[test]
    fn utf8_hooks_match_spec_error_modes() {
        assert_eq!(utf8_decode(&[0xEF, 0xBB, 0xBF, b'a']), "a");
        assert_eq!(utf8_decode_without_bom(&[0xEF, 0xBB, 0xBF]), "\u{FEFF}");
        assert_eq!(
            utf8_decode_without_bom_or_fail(b"ok").as_deref(),
            Some("ok")
        );
        assert_eq!(utf8_decode_without_bom_or_fail(&[0xFF]), None);
    }

    #[test]
    fn html_output_encoding_uses_numeric_character_references() {
        assert_eq!(encode_html("a💩", WINDOWS_1252), b"a&#128169;");
        assert_eq!(encode_html("a💩", UTF_8), "a💩".as_bytes());
    }

    #[test]
    fn meta_prescan_and_streaming_decoder_compose() -> Result<(), DecodeError> {
        let bytes = br#"<html><head><meta charset="shift_jis"></head><body>"#;
        let encoding = prescan_meta_charset(bytes);
        assert_eq!(encoding, Some(SHIFT_JIS));

        let mut decoder = TextDecoder::new("shift_jis", TextDecoderOptions::default())?;
        assert_eq!(
            decoder.decode(&[0x83, 0x65], TextDecodeOptions::default())?,
            "テ"
        );
        Ok(())
    }
}
