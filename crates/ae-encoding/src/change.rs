//! WHATWG HTML §13.2.3.4: changing the encoding while parsing.
//!
//! The HTML prescan only examines the first 1024 bytes, so a `<meta>`
//! character-encoding declaration that appears later is invisible to it. When the
//! parser reaches such an element while the confidence in the first-pass encoding
//! is still tentative, HTML requires the document to be reinterpreted with the
//! declared encoding. The algorithm resolves to one of four outcomes: ignore the
//! declaration (the stream is already UTF-16), confirm the encoding in use,
//! switch decoders on the fly, or restart the parse with the new encoding.
//!
//! The parser calls this only for a `<meta>` element whose `charset` attribute, or
//! whose `http-equiv="content-type"` plus `content` attributes, produced an
//! encoding (WHATWG HTML §13.2.4.4, "in head"), so an unresolvable label never
//! reaches it.
//!
//! Spec: WHATWG HTML §13.2.3.4
//! (<https://html.spec.whatwg.org/multipage/parsing.html#changing-the-encoding-while-parsing>).

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252, X_USER_DEFINED};

use crate::{EncodingConfidence, TextDecodeOptions, TextDecoder, TextDecoderOptions};

/// How a parser-level character-encoding declaration takes effect.
///
/// Spec: WHATWG HTML §13.2.3.4 (the four `return` branches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingChangeKind {
    /// The declaration is ignored because the document is already UTF-16BE/LE.
    ///
    /// A UTF-16 stream that is reinterpreted in another encoding would be
    /// unambiguously incorrect, so the declared encoding loses.
    Ignored,
    /// The declaration names the encoding already in use, confirming it.
    Confirmed,
    /// Decoding continues with the new encoding on the fly because every byte
    /// converted so far has the same Unicode interpretation in both encodings.
    OnTheFly,
    /// The document must be re-decoded from the start with the new encoding.
    Restart,
}

/// The encoding in force after a parser-level declaration and how it was applied.
///
/// Confidence is `certain` after every outcome, so it is not carried separately.
///
/// Spec: WHATWG HTML §13.2.3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodingChange {
    /// Encoding the parser must use for the remainder of the document.
    pub encoding: &'static Encoding,
    /// How the change is applied.
    pub kind: EncodingChangeKind,
}

/// Applies the parser-level encoding change triggered by a `<meta>` declaration.
///
/// Returns `None` when there is nothing to change: HTML only runs this algorithm
/// while the confidence in the first-pass encoding is tentative, and it runs it
/// only for declarations that resolved to an encoding.
///
/// `converted_prefix` is the already-decoded prefix of the byte stream: the bytes
/// up to and including the last byte the current decoder has converted. It decides
/// between [`EncodingChangeKind::OnTheFly`] and [`EncodingChangeKind::Restart`].
/// Both outcomes leave the document text identical once the bytes are re-decoded;
/// only the amount of work differs.
///
/// Spec: WHATWG HTML §13.2.3.4 (`changing the encoding while parsing`).
#[must_use]
pub fn change_encoding_while_parsing(
    current: &'static Encoding,
    confidence: EncodingConfidence,
    declared: &'static Encoding,
    converted_prefix: &[u8],
) -> Option<EncodingChange> {
    if confidence != EncodingConfidence::Tentative {
        return None;
    }

    // A UTF-16 stream cannot be reinterpreted in another encoding.
    if current == UTF_16BE || current == UTF_16LE {
        return Some(EncodingChange {
            encoding: current,
            kind: EncodingChangeKind::Ignored,
        });
    }

    let declared = normalize_declaration(declared);
    if declared == current {
        return Some(EncodingChange {
            encoding: current,
            kind: EncodingChangeKind::Confirmed,
        });
    }

    let kind = if prefix_reinterprets_identically(current, declared, converted_prefix) {
        EncodingChangeKind::OnTheFly
    } else {
        EncodingChangeKind::Restart
    };
    Some(EncodingChange {
        encoding: declared,
        kind,
    })
}

/// Normalizes a declared encoding the way the parser-level algorithm requires.
///
/// Spec: WHATWG HTML §13.2.3.4 (steps 2 and 3).
fn normalize_declaration(declared: &'static Encoding) -> &'static Encoding {
    if declared == UTF_16BE || declared == UTF_16LE {
        UTF_8
    } else if declared == X_USER_DEFINED {
        WINDOWS_1252
    } else {
        declared
    }
}

/// Returns whether every byte of `prefix` decodes identically in both encodings.
///
/// This is the "same Unicode interpretations" test that permits an on-the-fly
/// decoder swap. A decode failure counts as "not identical" so the caller falls
/// back to a restart.
///
/// Spec: WHATWG HTML §13.2.3.4 (step 5).
fn prefix_reinterprets_identically(
    current: &'static Encoding,
    declared: &'static Encoding,
    prefix: &[u8],
) -> bool {
    match (
        decode_prefix(current, prefix),
        decode_prefix(declared, prefix),
    ) {
        (Some(current_text), Some(declared_text)) => current_text == declared_text,
        _ => false,
    }
}

fn decode_prefix(encoding: &'static Encoding, prefix: &[u8]) -> Option<String> {
    let mut decoder = TextDecoder::from_encoding(encoding, TextDecoderOptions::default()).ok()?;
    decoder.decode(prefix, TextDecodeOptions::default()).ok()
}

#[cfg(test)]
mod tests {
    use encoding_rs::{
        EUC_JP, ISO_8859_2, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252, X_USER_DEFINED,
    };

    use super::*;

    fn change(
        current: &'static Encoding,
        declared: &'static Encoding,
        prefix: &[u8],
    ) -> Option<EncodingChange> {
        change_encoding_while_parsing(current, EncodingConfidence::Tentative, declared, prefix)
    }

    #[test]
    fn certain_confidence_ignores_the_declaration() {
        assert_eq!(
            change_encoding_while_parsing(
                WINDOWS_1252,
                EncodingConfidence::Certain,
                ISO_8859_2,
                b"<meta",
            ),
            None
        );
    }

    #[test]
    fn utf16_streams_ignore_the_declaration() {
        for current in [UTF_16BE, UTF_16LE] {
            assert_eq!(
                change(current, ISO_8859_2, &[]),
                Some(EncodingChange {
                    encoding: current,
                    kind: EncodingChangeKind::Ignored,
                })
            );
        }
    }

    #[test]
    fn utf16_declarations_normalize_to_utf8() {
        assert_eq!(
            change(WINDOWS_1252, UTF_16LE, b"<html><body>"),
            Some(EncodingChange {
                encoding: UTF_8,
                kind: EncodingChangeKind::OnTheFly,
            })
        );
        assert_eq!(
            change(WINDOWS_1252, UTF_16BE, b"<html><body>").map(|change| change.encoding),
            Some(UTF_8)
        );
    }

    #[test]
    fn x_user_defined_declarations_normalize_to_windows_1252() {
        assert_eq!(
            change(WINDOWS_1252, X_USER_DEFINED, b"<html>"),
            Some(EncodingChange {
                encoding: WINDOWS_1252,
                kind: EncodingChangeKind::Confirmed,
            })
        );
        assert_eq!(
            change(ISO_8859_2, X_USER_DEFINED, b"<html>").map(|change| change.encoding),
            Some(WINDOWS_1252)
        );
    }

    #[test]
    fn matching_declarations_confirm_the_encoding() {
        assert_eq!(
            change(ISO_8859_2, ISO_8859_2, &[]),
            Some(EncodingChange {
                encoding: ISO_8859_2,
                kind: EncodingChangeKind::Confirmed,
            })
        );
    }

    #[test]
    fn ascii_prefixes_switch_on_the_fly() {
        assert_eq!(
            change(WINDOWS_1252, ISO_8859_2, b"<!DOCTYPE html><html><head>"),
            Some(EncodingChange {
                encoding: ISO_8859_2,
                kind: EncodingChangeKind::OnTheFly,
            })
        );
        assert_eq!(
            change(WINDOWS_1252, EUC_JP, &[]).map(|change| change.kind),
            Some(EncodingChangeKind::OnTheFly)
        );
    }

    #[test]
    fn prefixes_that_decode_differently_force_a_restart() {
        // U+00E9 is 0xE9 in ISO-8859-2 and 0xC3 0xA9 in UTF-8.
        assert_eq!(
            change(ISO_8859_2, UTF_8, b"caf\xE9"),
            Some(EncodingChange {
                encoding: UTF_8,
                kind: EncodingChangeKind::Restart,
            })
        );
        assert_eq!(
            change(UTF_8, ISO_8859_2, b"caf\xC3\xA9").map(|change| change.kind),
            Some(EncodingChangeKind::Restart)
        );
        // A byte that is malformed UTF-8 but valid windows-1252 cannot be
        // reinterpreted without changing the text.
        assert_eq!(
            change(WINDOWS_1252, UTF_8, b"\x81").map(|change| change.kind),
            Some(EncodingChangeKind::Restart)
        );
    }
}
