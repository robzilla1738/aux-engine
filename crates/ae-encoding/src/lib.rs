#![forbid(unsafe_code)]

//! Tier 0 WHATWG Encoding implementation for Aux Engine.
//!
//! The crate provides exact label resolution, BOM handling, HTML's 1024-byte
//! `<meta charset>` prescan, the parser-level encoding-change algorithm for
//! declarations the prescan cannot reach, panic-free streaming decoder state
//! machines, and the UTF-8 `TextEncoder` API. All byte-to-scalar conversion is
//! delegated to the approved, audited pure-Rust `encoding_rs` leaf crate while
//! preserving Aux Engine's infallible-on-untrusted-input error discipline.
//!
//! Spec: WHATWG Encoding (<https://encoding.spec.whatwg.org/>) and WHATWG HTML
//! §13.2.3.2 (<https://html.spec.whatwg.org/multipage/parsing.html#determining-the-character-encoding>).

pub mod change;
pub mod labels;
pub mod sniff;
pub mod stream;

pub use change::{EncodingChange, EncodingChangeKind, change_encoding_while_parsing};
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

/// Returns the default character encoding used when nothing is declared.
///
/// The HTML encoding sniffing algorithm leaves the default implementation-defined.
/// Aux Engine uses windows-1252, the default the shipped html5lib fixtures expect.
///
/// Spec: WHATWG HTML §13.2.3.2 (`encoding sniffing algorithm`, final step).
#[must_use]
pub fn default_html_encoding() -> &'static Encoding {
    encoding_rs::WINDOWS_1252
}

/// Confidence attached to an [`EncodingDecision`].
///
/// Spec: WHATWG HTML §13.2.3.2 (the algorithm returns an encoding and a confidence).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingConfidence {
    /// The encoding is known to be correct: BOM, user override, or transport layer.
    Certain,
    /// The encoding came from the prescan or the implementation default.
    Tentative,
}

/// Mechanism that selected a document's character encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingSource {
    /// A byte-order mark at the start of the byte stream.
    Bom,
    /// An explicit user instruction.
    UserOverride,
    /// The transport layer, e.g. an HTTP `Content-Type` charset parameter.
    Transport,
    /// The 1024-byte byte-stream prescan.
    Prescan(PrescanSource),
    /// [`default_html_encoding`].
    Default,
}

/// The outcome of the HTML encoding sniffing algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodingDecision {
    /// Encoding to decode the document with.
    pub encoding: &'static Encoding,
    /// Mechanism that produced the encoding.
    pub source: EncodingSource,
    /// Confidence in the selected encoding.
    pub confidence: EncodingConfidence,
}

/// Determines a document's character encoding, resolving every metadata source
/// in the exact precedence the HTML algorithm specifies.
///
/// Steps, in order: BOM sniff, explicit user override, transport layer, prescan
/// (meta declaration first, then the XML-declaration fallback), and finally
/// [`default_html_encoding`]. A byte-order mark therefore always beats a
/// conflicting `<meta charset>`, and a valid declaration inside the first 1024
/// bytes beats the default. Transport and override encodings are returned
/// unchanged; the prescan already normalizes UTF-16 declarations to UTF-8 and
/// `x-user-defined` to windows-1252.
///
/// Spec: WHATWG HTML §13.2.3.2 (`encoding sniffing algorithm`).
#[must_use]
pub fn determine_character_encoding(
    bytes: &[u8],
    transport: Option<&'static Encoding>,
    user_override: Option<&'static Encoding>,
) -> EncodingDecision {
    if let Some(encoding) = bom_sniff(bytes) {
        return EncodingDecision {
            encoding,
            source: EncodingSource::Bom,
            confidence: EncodingConfidence::Certain,
        };
    }
    if let Some(encoding) = user_override {
        return EncodingDecision {
            encoding,
            source: EncodingSource::UserOverride,
            confidence: EncodingConfidence::Certain,
        };
    }
    if let Some(encoding) = transport {
        return EncodingDecision {
            encoding,
            source: EncodingSource::Transport,
            confidence: EncodingConfidence::Certain,
        };
    }
    if let Some(result) = prescan_byte_stream(bytes) {
        return EncodingDecision {
            encoding: result.encoding,
            source: EncodingSource::Prescan(result.source),
            confidence: EncodingConfidence::Tentative,
        };
    }
    EncodingDecision {
        encoding: default_html_encoding(),
        source: EncodingSource::Default,
        confidence: EncodingConfidence::Tentative,
    }
}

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

#[cfg(test)]
mod encoding_sniffing_tests {
    use encoding_rs::{
        EUC_KR, GBK, ISO_8859_2, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, WINDOWS_1252,
    };

    use super::*;

    fn sniff(bytes: &[u8]) -> EncodingDecision {
        determine_character_encoding(bytes, None, None)
    }

    fn meta_with_charset(label: &str) -> Vec<u8> {
        format!(r#"<meta charset="{label}">"#).into_bytes()
    }

    #[test]
    fn bom_beats_a_conflicting_meta_declaration() {
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(br#"<meta charset="shift_jis">"#);
        assert_eq!(
            sniff(&utf8_bom),
            EncodingDecision {
                encoding: UTF_8,
                source: EncodingSource::Bom,
                confidence: EncodingConfidence::Certain,
            }
        );

        let mut big_endian = vec![0xFE, 0xFF];
        big_endian.extend_from_slice(br#"<meta charset="utf-8">"#);
        assert_eq!(sniff(&big_endian).encoding, UTF_16BE);

        let mut little_endian = vec![0xFF, 0xFE];
        little_endian.extend_from_slice(br#"<meta charset="utf-8">"#);
        assert_eq!(sniff(&little_endian).encoding, UTF_16LE);
    }

    #[test]
    fn bom_beats_user_override_and_transport() {
        let bytes = [0xFF, 0xFE, b'a', 0x00];
        assert_eq!(
            determine_character_encoding(&bytes, Some(UTF_8), Some(SHIFT_JIS)),
            EncodingDecision {
                encoding: UTF_16LE,
                source: EncodingSource::Bom,
                confidence: EncodingConfidence::Certain,
            }
        );
    }

    #[test]
    fn user_override_beats_transport_and_the_prescan() {
        let bytes = br#"<meta charset="windows-1251">"#;
        assert_eq!(
            determine_character_encoding(bytes, Some(SHIFT_JIS), Some(UTF_8)),
            EncodingDecision {
                encoding: UTF_8,
                source: EncodingSource::UserOverride,
                confidence: EncodingConfidence::Certain,
            }
        );
    }

    #[test]
    fn transport_beats_the_prescan_and_is_returned_unchanged() {
        let bytes = br#"<meta charset="shift_jis">"#;
        assert_eq!(
            determine_character_encoding(bytes, Some(UTF_16LE), None),
            EncodingDecision {
                encoding: UTF_16LE,
                source: EncodingSource::Transport,
                confidence: EncodingConfidence::Certain,
            }
        );
    }

    #[test]
    fn meta_declaration_beats_the_xml_declaration_fallback() {
        let bytes = br#"<?xml version="1.0" encoding="shift_jis"?><meta charset="windows-1251">"#;
        assert_eq!(
            sniff(bytes),
            EncodingDecision {
                encoding: WINDOWS_1251,
                source: EncodingSource::Prescan(PrescanSource::Meta),
                confidence: EncodingConfidence::Tentative,
            }
        );
    }

    #[test]
    fn xml_declaration_is_used_when_the_prescan_finds_no_meta() {
        let bytes = br#"<?xml version="1.0" encoding="shift_jis"?><html/>"#;
        assert_eq!(
            sniff(bytes),
            EncodingDecision {
                encoding: SHIFT_JIS,
                source: EncodingSource::Prescan(PrescanSource::XmlDeclaration),
                confidence: EncodingConfidence::Tentative,
            }
        );

        // A UTF-16 XML declaration cannot describe an HTML document, so the
        // prescan normalizes it to UTF-8.
        assert_eq!(
            sniff(br#"<?xml version="1.0" encoding="utf-16le"?>"#).encoding,
            UTF_8
        );
    }

    #[test]
    fn utf16_xml_prefix_is_a_tentative_prescan_hit() {
        assert_eq!(
            sniff(&[0x3C, 0x00, 0x3F, 0x00, 0x78, 0x00]),
            EncodingDecision {
                encoding: UTF_16LE,
                source: EncodingSource::Prescan(PrescanSource::Utf16XmlDeclaration),
                confidence: EncodingConfidence::Tentative,
            }
        );
        assert_eq!(
            sniff(&[0x00, 0x3C, 0x00, 0x3F, 0x00, 0x78]).encoding,
            UTF_16BE
        );
    }

    #[test]
    fn default_is_windows_1252_when_nothing_is_declared() {
        let decision = sniff(b"<html><body>plain text");
        assert_eq!(decision.encoding, WINDOWS_1252);
        assert_eq!(decision.encoding, default_html_encoding());
        assert_eq!(decision.source, EncodingSource::Default);
        assert_eq!(decision.confidence, EncodingConfidence::Tentative);
    }

    #[test]
    fn charset_aliases_resolve_to_canonical_encodings() {
        let cases: &[(&str, &'static Encoding)] = &[
            ("latin1", WINDOWS_1252),
            ("us-ascii", WINDOWS_1252),
            ("iso-8859-1", WINDOWS_1252),
            ("cp1252", WINDOWS_1252),
            ("iso-8859-2", ISO_8859_2),
            ("latin2", ISO_8859_2),
            ("gb2312", GBK),
            ("chinese", GBK),
            ("ks_c_5601-1987", EUC_KR),
            ("utf8", UTF_8),
            ("unicode-1-1-utf-8", UTF_8),
            ("Shift_JIS", SHIFT_JIS),
            ("sjis", SHIFT_JIS),
            ("cp1251", WINDOWS_1251),
            ("windows-1251", WINDOWS_1251),
        ];
        for (label, expected) in cases {
            let input = meta_with_charset(label);
            assert_eq!(
                sniff(&input),
                EncodingDecision {
                    encoding: expected,
                    source: EncodingSource::Prescan(PrescanSource::Meta),
                    confidence: EncodingConfidence::Tentative,
                },
                "label {label}"
            );
        }
    }

    #[test]
    fn aliases_are_case_insensitive_and_whitespace_trimmed() {
        assert_eq!(sniff(br#"<meta charset="  UTF-8  ">"#).encoding, UTF_8);
        assert_eq!(
            sniff(br"<meta charset=SHIFT_JIS>"),
            EncodingDecision {
                encoding: SHIFT_JIS,
                source: EncodingSource::Prescan(PrescanSource::Meta),
                confidence: EncodingConfidence::Tentative,
            }
        );
    }

    #[test]
    fn utf16_and_x_user_defined_aliases_are_normalized() {
        assert_eq!(sniff(br#"<meta charset="utf-16">"#).encoding, UTF_8);
        assert_eq!(sniff(br#"<meta charset="utf-16le">"#).encoding, UTF_8);
        assert_eq!(sniff(br#"<meta charset="unicodefffe">"#).encoding, UTF_8);
        assert_eq!(
            sniff(br#"<meta charset="x-user-defined">"#).encoding,
            WINDOWS_1252
        );
    }

    #[test]
    fn unknown_labels_do_not_stop_the_scan() {
        assert_eq!(
            sniff(br#"<meta charset="utf-32"><meta charset="shift_jis">"#).encoding,
            SHIFT_JIS
        );
        assert_eq!(
            sniff(br#"<meta charset="utf-32">"#).source,
            EncodingSource::Default
        );
    }

    #[test]
    fn meta_ending_exactly_at_the_prescan_limit_is_found() {
        let tag = br"<meta charset=utf-8>";
        assert_eq!(tag.len(), 20);

        let mut input = vec![b' '; META_PRESCAN_BYTE_LIMIT - tag.len()];
        input.extend_from_slice(tag);
        assert_eq!(
            sniff(&input),
            EncodingDecision {
                encoding: UTF_8,
                source: EncodingSource::Prescan(PrescanSource::Meta),
                confidence: EncodingConfidence::Tentative,
            }
        );
    }

    #[test]
    fn meta_crossing_the_prescan_limit_is_ignored() {
        let tag = br#"<meta charset="shift_jis">"#;

        let mut one_byte_over = vec![b' '; META_PRESCAN_BYTE_LIMIT - tag.len() + 1];
        one_byte_over.extend_from_slice(tag);
        assert_eq!(sniff(&one_byte_over).source, EncodingSource::Default);

        // The full declaration is present in the stream, but its terminating `>`
        // sits one byte past the prescan window.
        let mut full = one_byte_over.clone();
        full.extend_from_slice(b"<html>");
        assert_eq!(sniff(&full).source, EncodingSource::Default);
    }

    #[test]
    fn unterminated_comment_consumes_the_whole_prescan_window() {
        let mut input = b"<!--".to_vec();
        input.extend(std::iter::repeat_n(b'x', META_PRESCAN_BYTE_LIMIT));
        input.extend_from_slice(br#"<meta charset="shift_jis">"#);
        // The comment is opened inside the window and closes after it, so the
        // prescan cannot see the declaration.
        assert_eq!(sniff(&input).source, EncodingSource::Default);

        let mut closed = b"<!--comment--><meta charset=shift_jis>".to_vec();
        closed.truncate(META_PRESCAN_BYTE_LIMIT);
        assert_eq!(sniff(&closed).encoding, SHIFT_JIS);
    }

    #[test]
    fn xml_declaration_crossing_the_prescan_limit_is_ignored() {
        let mut input = br#"<?xml version="1.0" encoding="shift_jis" "#.to_vec();
        input.extend(std::iter::repeat_n(b' ', META_PRESCAN_BYTE_LIMIT));
        input.extend_from_slice(b"?>");
        assert_eq!(sniff(&input).source, EncodingSource::Default);
    }

    #[test]
    fn incomplete_or_misplaced_bom_bytes_are_not_a_bom() {
        assert_eq!(sniff(&[0xEF, 0xBB]).source, EncodingSource::Default);
        assert_eq!(sniff(&[0xFF]).source, EncodingSource::Default);

        // A BOM pattern after the first byte is ordinary content.
        let mut misplaced = b"<!--x-->\xEF\xBB\xBF".to_vec();
        misplaced.extend_from_slice(br#"<meta charset="shift_jis">"#);
        assert_eq!(sniff(&misplaced).encoding, SHIFT_JIS);
    }
}
