//! Deterministic WHATWG Encoding corpus rows driven through `ae-encoding`.
//!
//! The WPT `/encoding` files are browser JavaScript; this runner executes the
//! data-driven subsets that `ae-encoding` owns directly: every label in
//! `resources/encodings.js` (including whitespace normalization and invalid
//! label rejection), the replacement encoding API rejection, every legacy
//! single-byte decoder table from `resources/single-byte-decoder.js`, and the
//! pure `TextDecoder` cases in the fatal, EOF, BOM, streaming, and UTF-16
//! surrogate files. Rows that depend on the JavaScript bindings or streams
//! (`TextEncoder` `USVString` coercion, `ReadableStream` wrappers, iframe
//! `document.characterSet`) are not claimed here.
//!
//! Spec: WHATWG Encoding §4.2 (labels), §7 (Encoding API), and §9–§14 (index
//! tables).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use ae_encoding::{TextDecodeOptions, TextDecoder, TextDecoderOptions};

struct Row {
    source: &'static str,
    label: String,
    passed: bool,
    detail: String,
}

struct EncodingEntry {
    name: String,
    labels: Vec<String>,
}

fn resources_dir() -> PathBuf {
    PathBuf::from(env!("AUX_CORPORA_DIR")).join("wpt/encoding/resources")
}

fn decoder(label: &str, fatal: bool, ignore_bom: bool) -> Result<TextDecoder, String> {
    TextDecoder::new(label, TextDecoderOptions { fatal, ignore_bom }).map_err(|err| err.to_string())
}

fn record(rows: &mut Vec<Row>, source: &'static str, label: String, result: Result<(), String>) {
    let (passed, detail) = match result {
        Ok(()) => (true, String::new()),
        Err(detail) => (false, detail),
    };
    rows.push(Row {
        source,
        label,
        passed,
        detail,
    });
}

fn extract_quoted_strings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '"' {
            continue;
        }
        let mut value = String::new();
        while let Some(inner) = chars.next() {
            match inner {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        value.push(escaped);
                    }
                }
                '"' => break,
                other => value.push(other),
            }
        }
        out.push(value);
    }
    out
}

fn parse_encodings_js() -> Result<Vec<EncodingEntry>, String> {
    let path = resources_dir().join("encodings.js");
    let text = fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let mut entries = Vec::new();
    let mut cursor = 0usize;
    while let Some(relative) = text.get(cursor..).and_then(|rest| rest.find("\"labels\"")) {
        let labels_keyword = cursor + relative;
        let open = text
            .get(labels_keyword..)
            .and_then(|rest| rest.find('['))
            .map(|index| labels_keyword + index)
            .ok_or_else(|| "encodings.js entry has no labels array".to_owned())?;
        let close = text
            .get(open..)
            .and_then(|rest| rest.find(']'))
            .map(|index| open + index)
            .ok_or_else(|| "encodings.js labels array is unterminated".to_owned())?;
        let labels = extract_quoted_strings(text.get(open + 1..close).unwrap_or(""));
        let name_keyword = text
            .get(close..)
            .and_then(|rest| rest.find("\"name\""))
            .map(|index| close + index)
            .ok_or_else(|| "encodings.js entry has no name".to_owned())?;
        let colon = text
            .get(name_keyword..)
            .and_then(|rest| rest.find(':'))
            .map(|index| name_keyword + index)
            .ok_or_else(|| "encodings.js name has no value".to_owned())?;
        let quote = text
            .get(colon..)
            .and_then(|rest| rest.find('"'))
            .map(|index| colon + index)
            .ok_or_else(|| "encodings.js name is not a string".to_owned())?;
        let end = text
            .get(quote + 1..)
            .and_then(|rest| rest.find('"'))
            .map(|index| quote + 1 + index)
            .ok_or_else(|| "encodings.js name is unterminated".to_owned())?;
        entries.push(EncodingEntry {
            name: text.get(quote + 1..end).unwrap_or("").to_owned(),
            labels,
        });
        cursor = end + 1;
    }
    if entries.is_empty() {
        return Err("encodings.js contained no encodings".to_owned());
    }
    Ok(entries)
}

type SingleByteIndex = (String, Vec<Option<u32>>);

fn parse_single_byte_indexes() -> Result<Vec<SingleByteIndex>, String> {
    let path = resources_dir().join("single-byte-decoder.js");
    let text = fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let marker = "singleByteIndexes = {";
    let start = text
        .find(marker)
        .map(|index| index + marker.len())
        .ok_or_else(|| "single-byte-decoder.js has no singleByteIndexes object".to_owned())?;
    let block = text
        .get(start..)
        .ok_or_else(|| "single-byte-decoder.js index block is truncated".to_owned())?;
    let end = block
        .find("\n}")
        .ok_or_else(|| "single-byte-decoder.js index object is unterminated".to_owned())?;
    let mut indexes = Vec::new();
    for line in block.get(..end).unwrap_or("").lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches('"').to_owned();
        let rest = rest.trim().trim_end_matches(',');
        let Some(inner) = rest
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        else {
            return Err(format!("singleByteIndexes entry {key} is not an array"));
        };
        let mut values = Vec::new();
        for part in inner.split(',') {
            let part = part.trim();
            if part == "null" {
                values.push(None);
            } else {
                let value = part
                    .parse::<u32>()
                    .map_err(|err| format!("singleByteIndexes {key} value {part:?}: {err}"))?;
                values.push(Some(value));
            }
        }
        if values.len() != 128 {
            return Err(format!(
                "singleByteIndexes entry {key} has {} values, expected 128",
                values.len()
            ));
        }
        indexes.push((key, values));
    }
    if indexes.is_empty() {
        return Err("single-byte-decoder.js contained no indexes".to_owned());
    }
    Ok(indexes)
}

fn label_rows(entries: &[EncodingEntry], rows: &mut Vec<Row>) {
    const SOURCE: &str = "textdecoder-labels.any.js";
    const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\u{000C}', '\r'];
    for entry in entries {
        if entry.name.eq_ignore_ascii_case("replacement") {
            continue;
        }
        let expected = entry.name.to_ascii_lowercase();
        for label in &entry.labels {
            let result = (|| -> Result<(), String> {
                let check = |input: &str| -> Result<(), String> {
                    let decoder = decoder(input, false, false)?;
                    let actual = decoder.encoding_name();
                    if actual != expected {
                        return Err(format!(
                            "{input:?}: expected encoding {expected:?}, got {actual:?}"
                        ));
                    }
                    Ok(())
                };
                check(label)?;
                check(&label.to_ascii_uppercase())?;
                for ws in WHITESPACE {
                    check(&format!("{ws}{label}"))?;
                    check(&format!("{label}{ws}"))?;
                    check(&format!("{ws}{label}{ws}"))?;
                }
                Ok(())
            })();
            record(rows, SOURCE, format!("{label} => {}", entry.name), result);
        }
    }
}

fn replacement_rows(entries: &[EncodingEntry], rows: &mut Vec<Row>) {
    const SOURCE: &str = "api-replacement-encodings.any.js";
    for entry in entries {
        if !entry.name.eq_ignore_ascii_case("replacement") {
            continue;
        }
        for label in &entry.labels {
            let result = match TextDecoder::new(label, TextDecoderOptions::default()) {
                Ok(_) => Err(format!("replacement label {label:?} was accepted")),
                Err(_) => Ok(()),
            };
            record(
                rows,
                SOURCE,
                format!("Label for \"replacement\" should be rejected: {label}"),
                result,
            );
        }
    }
}

fn invalid_label_rows(entries: &[EncodingEntry], rows: &mut Vec<Row>) {
    const SOURCE: &str = "api-invalid-label.any.js";
    const BAD_WRAPPERS: [&str; 5] = ["\u{0000}", "\u{000B}", "\u{00A0}", "\u{2028}", "\u{2029}"];
    for entry in entries {
        for label in &entry.labels {
            for wrapper in BAD_WRAPPERS {
                for (kind, input) in [
                    ("leading", format!("{wrapper}{label}")),
                    ("trailing", format!("{label}{wrapper}")),
                    ("surrounding", format!("{wrapper}{label}{wrapper}")),
                ] {
                    let result = match TextDecoder::new(&input, TextDecoderOptions::default()) {
                        Ok(_) => Err(format!(
                            "{kind} non-ASCII whitespace label {input:?} was accepted"
                        )),
                        Err(_) => Ok(()),
                    };
                    record(
                        rows,
                        SOURCE,
                        format!(
                            "{kind} U+{:04X} around {label}",
                            u32::from(wrapper.chars().next().unwrap_or('\0'))
                        ),
                        result,
                    );
                }
            }
        }
    }
}

fn single_byte_rows(entries: &[EncodingEntry], indexes: &[SingleByteIndex], rows: &mut Vec<Row>) {
    const SOURCE: &str = "single-byte-decoder.any.js";
    for (index_name, table) in indexes {
        for entry in entries {
            let uses_table = entry.name == index_name.as_str()
                || (index_name == "ISO-8859-8" && entry.name == "ISO-8859-8-I");
            if !uses_table {
                continue;
            }
            for label in &entry.labels {
                let result = (|| -> Result<(), String> {
                    let mut decoder = decoder(label, false, false)?;
                    let expected_name = entry.name.to_ascii_lowercase();
                    if decoder.encoding_name() != expected_name {
                        return Err(format!(
                            "encoding name expected {expected_name:?}, got {:?}",
                            decoder.encoding_name()
                        ));
                    }
                    let bytes: Vec<u8> = (0..=254u8).collect();
                    let actual = decoder
                        .decode(&bytes, TextDecodeOptions::default())
                        .map_err(|err| err.to_string())?;
                    let expected: String = (0..=254u8)
                        .map(|byte| {
                            if byte < 0x80 {
                                char::from(byte)
                            } else {
                                table
                                    .get(usize::from(byte - 0x80))
                                    .copied()
                                    .flatten()
                                    .and_then(char::from_u32)
                                    .unwrap_or('\u{FFFD}')
                            }
                        })
                        .collect();
                    if actual != expected {
                        return Err(format!("decode differs from {index_name} index table"));
                    }
                    Ok(())
                })();
                record(
                    rows,
                    SOURCE,
                    format!("{}: {label} (TextDecoder)", entry.name),
                    result,
                );
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn fatal_rows(rows: &mut Vec<Row>) {
    const SOURCE: &str = "textdecoder-fatal.any.js";
    let bad: [(&str, &[u8], &str); 36] = [
        ("utf-8", &[0xFF], "invalid code"),
        ("utf-8", &[0xC0], "ends early"),
        ("utf-8", &[0xE0], "ends early 2"),
        ("utf-8", &[0xC0, 0x00], "invalid trail"),
        ("utf-8", &[0xC0, 0xC0], "invalid trail 2"),
        ("utf-8", &[0xE0, 0x00], "invalid trail 3"),
        ("utf-8", &[0xE0, 0xC0], "invalid trail 4"),
        ("utf-8", &[0xE0, 0x80, 0x00], "invalid trail 5"),
        ("utf-8", &[0xE0, 0x80, 0xC0], "invalid trail 6"),
        ("utf-8", &[0xFC, 0x80, 0x80, 0x80, 0x80, 0x80], "> 0x10FFFF"),
        (
            "utf-8",
            &[0xFE, 0x80, 0x80, 0x80, 0x80, 0x80],
            "obsolete lead byte",
        ),
        ("utf-8", &[0xC0, 0x80], "overlong U+0000 - 2 bytes"),
        ("utf-8", &[0xE0, 0x80, 0x80], "overlong U+0000 - 3 bytes"),
        (
            "utf-8",
            &[0xF0, 0x80, 0x80, 0x80],
            "overlong U+0000 - 4 bytes",
        ),
        (
            "utf-8",
            &[0xF8, 0x80, 0x80, 0x80, 0x80],
            "overlong U+0000 - 5 bytes",
        ),
        (
            "utf-8",
            &[0xFC, 0x80, 0x80, 0x80, 0x80, 0x80],
            "overlong U+0000 - 6 bytes",
        ),
        ("utf-8", &[0xC1, 0xBF], "overlong U+007F - 2 bytes"),
        ("utf-8", &[0xE0, 0x81, 0xBF], "overlong U+007F - 3 bytes"),
        (
            "utf-8",
            &[0xF0, 0x80, 0x81, 0xBF],
            "overlong U+007F - 4 bytes",
        ),
        (
            "utf-8",
            &[0xF8, 0x80, 0x80, 0x81, 0xBF],
            "overlong U+007F - 5 bytes",
        ),
        (
            "utf-8",
            &[0xFC, 0x80, 0x80, 0x80, 0x81, 0xBF],
            "overlong U+007F - 6 bytes",
        ),
        ("utf-8", &[0xE0, 0x9F, 0xBF], "overlong U+07FF - 3 bytes"),
        (
            "utf-8",
            &[0xF0, 0x80, 0x9F, 0xBF],
            "overlong U+07FF - 4 bytes",
        ),
        (
            "utf-8",
            &[0xF8, 0x80, 0x80, 0x9F, 0xBF],
            "overlong U+07FF - 5 bytes",
        ),
        (
            "utf-8",
            &[0xFC, 0x80, 0x80, 0x80, 0x9F, 0xBF],
            "overlong U+07FF - 6 bytes",
        ),
        (
            "utf-8",
            &[0xF0, 0x8F, 0xBF, 0xBF],
            "overlong U+FFFF - 4 bytes",
        ),
        (
            "utf-8",
            &[0xF8, 0x80, 0x8F, 0xBF, 0xBF],
            "overlong U+FFFF - 5 bytes",
        ),
        (
            "utf-8",
            &[0xFC, 0x80, 0x80, 0x8F, 0xBF, 0xBF],
            "overlong U+FFFF - 6 bytes",
        ),
        (
            "utf-8",
            &[0xF8, 0x84, 0x8F, 0xBF, 0xBF],
            "overlong U+10FFFF - 5 bytes",
        ),
        (
            "utf-8",
            &[0xFC, 0x80, 0x84, 0x8F, 0xBF, 0xBF],
            "overlong U+10FFFF - 6 bytes",
        ),
        ("utf-8", &[0xED, 0xA0, 0x80], "lead surrogate"),
        ("utf-8", &[0xED, 0xB0, 0x80], "trail surrogate"),
        (
            "utf-8",
            &[0xED, 0xA0, 0x80, 0xED, 0xB0, 0x80],
            "surrogate pair",
        ),
        ("utf-16le", &[0x00], "truncated code unit"),
        ("utf-8", &[0xC1], "invalid singleton"),
        ("utf-8", &[0xF5], "invalid above range"),
    ];
    for (encoding, input, name) in bad {
        let result = match decoder(encoding, true, false) {
            Ok(mut decoder) => match decoder.decode(input, TextDecodeOptions::default()) {
                Ok(text) => Err(format!("expected fatal error, text {text:?}")),
                Err(_) => Ok(()),
            },
            Err(err) => Err(format!("decoder construction failed: {err}")),
        };
        record(
            rows,
            SOURCE,
            format!("Fatal flag: {encoding} - {name}"),
            result,
        );
    }
    let result = (|| -> Result<(), String> {
        let mut fatal = decoder("utf-8", true, false)?;
        let decode_twice = |decoder: &mut TextDecoder, bytes: &[u8]| -> Result<(), String> {
            decoder
                .decode(bytes, TextDecodeOptions::default())
                .map_err(|err| err.to_string())?;
            Ok(())
        };
        decode_twice(&mut fatal, &[226, 153, 165])?;
        if fatal
            .decode(&[226, 153], TextDecodeOptions::default())
            .is_ok()
        {
            return Err("truncated sequence did not throw in fatal mode".to_owned());
        }
        let text = fatal
            .decode(&[226, 153, 165], TextDecodeOptions::default())
            .map_err(|err| err.to_string())?;
        if text != "♥" {
            return Err(format!("expected ♥ after error, got {text:?}"));
        }
        Ok(())
    })();
    record(
        rows,
        SOURCE,
        "Error seen with fatal does not prevent future decodes".to_owned(),
        result,
    );
}

fn api_basics_rows(rows: &mut Vec<Row>) {
    const SOURCE: &str = "api-basics.any.js";
    let sample = "z\u{00A2}\u{6C34}\u{1D11E}\u{F8FF}\u{10FFFD}\u{FFFE}";
    let cases: [(&str, &[u8]); 3] = [
        (
            "utf-8",
            &[
                0x7A, 0xC2, 0xA2, 0xE6, 0xB0, 0xB4, 0xF0, 0x9D, 0x84, 0x9E, 0xEF, 0xA3, 0xBF, 0xF4,
                0x8F, 0xBF, 0xBD, 0xEF, 0xBF, 0xBE,
            ],
        ),
        (
            "utf-16le",
            &[
                0x7A, 0x00, 0xA2, 0x00, 0x34, 0x6C, 0x34, 0xD8, 0x1E, 0xDD, 0xFF, 0xF8, 0xFF, 0xDB,
                0xFD, 0xDF, 0xFE, 0xFF,
            ],
        ),
        (
            "utf-16be",
            &[
                0x00, 0x7A, 0x00, 0xA2, 0x6C, 0x34, 0xD8, 0x34, 0xDD, 0x1E, 0xF8, 0xFF, 0xDB, 0xFF,
                0xDF, 0xFD, 0xFF, 0xFE,
            ],
        ),
    ];
    for (encoding, bytes) in cases {
        let result = (|| -> Result<(), String> {
            let mut decoder = decoder(encoding, false, false)?;
            let text = decoder
                .decode(bytes, TextDecodeOptions::default())
                .map_err(|err| err.to_string())?;
            if text != sample {
                return Err(format!("expected {sample:?}, got {text:?}"));
            }
            Ok(())
        })();
        record(rows, SOURCE, format!("Decode sample: {encoding}"), result);
    }
    let result = (|| -> Result<(), String> {
        let mut decoder = decoder("utf-16", false, false)?;
        let text = decoder
            .decode(cases[1].1, TextDecodeOptions::default())
            .map_err(|err| err.to_string())?;
        if text != sample {
            return Err(format!("utf-16 alias expected {sample:?}, got {text:?}"));
        }
        Ok(())
    })();
    record(rows, SOURCE, "Decode sample: utf-16".to_owned(), result);
}

fn bom_rows(rows: &mut Vec<Row>) {
    const SOURCE: &str = "textdecoder-byte-order-marks.any.js";
    let expected = "z\u{00A2}\u{6C34}\u{1D11E}\u{10FFFD}";
    let cases: [(&str, &[u8], &[u8]); 3] = [
        (
            "utf-8",
            &[0xEF, 0xBB, 0xBF],
            &[
                0x7A, 0xC2, 0xA2, 0xE6, 0xB0, 0xB4, 0xF0, 0x9D, 0x84, 0x9E, 0xF4, 0x8F, 0xBF, 0xBD,
            ],
        ),
        (
            "utf-16le",
            &[0xFF, 0xFE],
            &[
                0x7A, 0x00, 0xA2, 0x00, 0x34, 0x6C, 0x34, 0xD8, 0x1E, 0xDD, 0xFF, 0xDB, 0xFD, 0xDF,
            ],
        ),
        (
            "utf-16be",
            &[0xFE, 0xFF],
            &[
                0x00, 0x7A, 0x00, 0xA2, 0x6C, 0x34, 0xD8, 0x34, 0xDD, 0x1E, 0xDB, 0xFF, 0xDF, 0xFD,
            ],
        ),
    ];
    for (encoding, bom, bytes) in cases {
        let result = (|| -> Result<(), String> {
            let mut decoder = decoder(encoding, false, false)?;
            if decoder
                .decode(bytes, TextDecodeOptions::default())
                .map_err(|err| err.to_string())?
                != expected
            {
                return Err("decode without BOM differed".to_owned());
            }
            let mut with_bom = Vec::from(bom);
            with_bom.extend_from_slice(bytes);
            if decoder
                .decode(&with_bom, TextDecodeOptions::default())
                .map_err(|err| err.to_string())?
                != expected
            {
                return Err("decode with BOM differed".to_owned());
            }
            for (other_encoding, other_bom, _) in cases {
                if other_encoding == encoding {
                    continue;
                }
                let mut mismatched = Vec::from(other_bom);
                mismatched.extend_from_slice(bytes);
                let text = decoder
                    .decode(&mismatched, TextDecodeOptions::default())
                    .map_err(|err| err.to_string())?;
                if text == expected {
                    return Err(format!(
                        "mismatching {other_encoding} BOM was treated as a {encoding} BOM"
                    ));
                }
            }
            Ok(())
        })();
        record(
            rows,
            SOURCE,
            format!("Byte-order marks: {encoding}"),
            result,
        );
    }
}

fn ignore_bom_rows(rows: &mut Vec<Row>) {
    const IGNORE_SOURCE: &str = "textdecoder-ignorebom.any.js";
    let ignore_cases: [(&str, &[u8]); 3] = [
        ("utf-8", &[0xEF, 0xBB, 0xBF, 0x61, 0x62, 0x63]),
        (
            "utf-16le",
            &[0xFF, 0xFE, 0x61, 0x00, 0x62, 0x00, 0x63, 0x00],
        ),
        (
            "utf-16be",
            &[0xFE, 0xFF, 0x00, 0x61, 0x00, 0x62, 0x00, 0x63],
        ),
    ];
    for (encoding, bytes) in ignore_cases {
        let result = (|| -> Result<(), String> {
            let mut ignore = decoder(encoding, false, true)?;
            for _ in 0..2 {
                let text = ignore
                    .decode(bytes, TextDecodeOptions::default())
                    .map_err(|err| err.to_string())?;
                if text != "\u{FEFF}abc" {
                    return Err(format!("ignoreBOM=true expected U+FEFF+abc, got {text:?}"));
                }
            }
            let mut strip = decoder(encoding, false, false)?;
            for _ in 0..2 {
                let text = strip
                    .decode(bytes, TextDecodeOptions::default())
                    .map_err(|err| err.to_string())?;
                if text != "abc" {
                    return Err(format!("ignoreBOM=false expected abc, got {text:?}"));
                }
            }
            let mut default_decoder = decoder(encoding, false, false)?;
            for _ in 0..2 {
                let text = default_decoder
                    .decode(bytes, TextDecodeOptions::default())
                    .map_err(|err| err.to_string())?;
                if text != "abc" {
                    return Err(format!("default expected abc, got {text:?}"));
                }
            }
            Ok(())
        })();
        record(
            rows,
            IGNORE_SOURCE,
            format!("BOM is ignored if ignoreBOM option is specified: {encoding}"),
            result,
        );
    }
}

fn streaming_rows(rows: &mut Vec<Row>) {
    const SOURCE: &str = "textdecoder-streaming.any.js";
    let expected = "\u{0000}123ABCabc\u{0080}\u{00FF}\u{0100}\u{1000}\u{FFFD}\u{10000}\u{10FFFF}";
    let octets: [(&str, &[u8]); 3] = [
        (
            "utf-8",
            &[
                0x00, 0x31, 0x32, 0x33, 0x41, 0x42, 0x43, 0x61, 0x62, 0x63, 0xC2, 0x80, 0xC3, 0xBF,
                0xC4, 0x80, 0xE1, 0x80, 0x80, 0xEF, 0xBF, 0xBD, 0xF0, 0x90, 0x80, 0x80, 0xF4, 0x8F,
                0xBF, 0xBF,
            ],
        ),
        (
            "utf-16le",
            &[
                0x00, 0x00, 0x31, 0x00, 0x32, 0x00, 0x33, 0x00, 0x41, 0x00, 0x42, 0x00, 0x43, 0x00,
                0x61, 0x00, 0x62, 0x00, 0x63, 0x00, 0x80, 0x00, 0xFF, 0x00, 0x00, 0x01, 0x00, 0x10,
                0xFD, 0xFF, 0x00, 0xD8, 0x00, 0xDC, 0xFF, 0xDB, 0xFF, 0xDF,
            ],
        ),
        (
            "utf-16be",
            &[
                0x00, 0x00, 0x00, 0x31, 0x00, 0x32, 0x00, 0x33, 0x00, 0x41, 0x00, 0x42, 0x00, 0x43,
                0x00, 0x61, 0x00, 0x62, 0x00, 0x63, 0x00, 0x80, 0x00, 0xFF, 0x01, 0x00, 0x10, 0x00,
                0xFF, 0xFD, 0xD8, 0x00, 0xDC, 0x00, 0xDB, 0xFF, 0xDF, 0xFF,
            ],
        ),
    ];
    for (encoding, bytes) in octets {
        for chunk_len in 1..=5usize {
            let result = (|| -> Result<(), String> {
                let mut decoder = decoder(encoding, false, false)?;
                let mut out = String::new();
                for chunk in bytes.chunks(chunk_len) {
                    out.push_str(
                        &decoder
                            .decode(chunk, TextDecodeOptions { stream: true })
                            .map_err(|err| err.to_string())?,
                    );
                }
                out.push_str(
                    &decoder
                        .decode(&[], TextDecodeOptions::default())
                        .map_err(|err| err.to_string())?,
                );
                if out != expected {
                    return Err(format!("expected {expected:?}, got {out:?}"));
                }
                Ok(())
            })();
            record(
                rows,
                SOURCE,
                format!("Streaming decode: {encoding}, {chunk_len} byte window"),
                result,
            );
        }
    }
}

fn eof_rows(rows: &mut Vec<Row>) {
    const SOURCE: &str = "textdecoder-eof.any.js";
    let checks: [(&str, &[u8], &str); 8] = [
        ("utf-8", &[0xF0], "\u{FFFD}"),
        ("utf-8", &[0xF0, 0x9F], "\u{FFFD}"),
        ("utf-8", &[0xF0, 0x9F, 0x92], "\u{FFFD}"),
        ("utf-8", &[0xF0, 0x9F, 0x41], "\u{FFFD}A"),
        ("utf-8", &[0xF0, 0x41, 0x42], "\u{FFFD}AB"),
        ("utf-8", &[0xF0, 0x41, 0xF0], "\u{FFFD}A\u{FFFD}"),
        ("utf-8", &[0xF0, 0x8F, 0x92], "\u{FFFD}\u{FFFD}\u{FFFD}"),
        ("big5", &[0x81, 0x40], "\u{FFFD}@"),
    ];
    let result = (|| -> Result<(), String> {
        for (encoding, bytes, expected) in checks {
            let mut decoder = decoder(encoding, false, false)?;
            let actual = decoder
                .decode(bytes, TextDecodeOptions::default())
                .map_err(|err| err.to_string())?;
            if actual != expected {
                return Err(format!(
                    "{encoding} {bytes:?}: expected {expected:?}, got {actual:?}"
                ));
            }
        }
        let mut decoder = decoder("utf-8", false, false)?;
        if !decoder
            .decode(&[0xF0], TextDecodeOptions { stream: true })
            .map_err(|err| err.to_string())?
            .is_empty()
        {
            return Err("partial UTF-8 emitted output early".to_owned());
        }
        if decoder
            .decode(&[], TextDecodeOptions::default())
            .map_err(|err| err.to_string())?
            != "\u{FFFD}"
        {
            return Err("EOF flush did not replace truncated UTF-8".to_owned());
        }
        Ok(())
    })();
    record(
        rows,
        SOURCE,
        "TextDecoder end-of-queue handling".to_owned(),
        result,
    );
}

fn utf16_surrogate_rows(rows: &mut Vec<Row>) {
    const SOURCE: &str = "textdecoder-utf16-surrogates.any.js";
    let cases: [(&[u8], &str, &str); 5] = [
        (&[0x00, 0xD8], "\u{FFFD}", "lone surrogate lead"),
        (&[0x00, 0xDC], "\u{FFFD}", "lone surrogate trail"),
        (
            &[0x00, 0xD8, 0x00, 0x00],
            "\u{FFFD}\u{0000}",
            "unmatched surrogate lead",
        ),
        (
            &[0x00, 0xDC, 0x00, 0x00],
            "\u{FFFD}\u{0000}",
            "unmatched surrogate trail",
        ),
        (
            &[0x00, 0xDC, 0x00, 0xD8],
            "\u{FFFD}\u{FFFD}",
            "swapped surrogate pair",
        ),
    ];
    for (bytes, expected, name) in cases {
        let result = (|| -> Result<(), String> {
            let mut decoder = decoder("utf-16le", false, false)?;
            let actual = decoder
                .decode(bytes, TextDecodeOptions::default())
                .map_err(|err| err.to_string())?;
            if actual != expected {
                return Err(format!("expected {expected:?}, got {actual:?}"));
            }
            Ok(())
        })();
        record(rows, SOURCE, format!("utf-16le - {name}"), result);
        let fatal_result = match decoder("utf-16le", true, false) {
            Ok(mut decoder) => match decoder.decode(bytes, TextDecodeOptions::default()) {
                Ok(text) => Err(format!("expected fatal TypeError, text {text:?}")),
                Err(_) => Ok(()),
            },
            Err(err) => Err(err),
        };
        record(
            rows,
            SOURCE,
            format!("utf-16le - {name} (fatal flag set)"),
            fatal_result,
        );
    }
}

fn write_report(rows: &[Row]) -> Result<(), String> {
    let Some(path) = std::env::var_os("AUX_WPT_ENCODING_REPORT") else {
        return Ok(());
    };
    let pass = rows.iter().filter(|row| row.passed).count();
    let fail = rows.len().saturating_sub(pass);
    let mut by_source: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    for row in rows {
        let entry = by_source.entry(row.source).or_insert((0, 0));
        if row.passed {
            entry.0 += 1;
        } else {
            entry.1 += 1;
        }
    }
    let mut report = String::new();
    writeln!(
        report,
        "{{\n  \"suite\": \"wpt/encoding\",\n  \"crate\": \"ae-encoding\",\n  \"totals\": {{\"pass\": {pass}, \"fail\": {fail}, \"measured\": {}}},\n  \"rows\": {{",
        rows.len()
    )
    .map_err(|err| err.to_string())?;
    for (index, (source, (source_pass, source_fail))) in by_source.iter().enumerate() {
        writeln!(
            report,
            "    \"{source}\": {{\"pass\": {source_pass}, \"fail\": {source_fail}, \"measured\": {}}}{}",
            source_pass + source_fail,
            if index + 1 < by_source.len() { "," } else { "" }
        )
        .map_err(|err| err.to_string())?;
    }
    report.push_str("  }\n}\n");
    fs::write(&path, report)
        .map_err(|err| format!("write {}: {err}", PathBuf::from(path).display()))
}

#[test]
fn wpt_encoding_rows_are_measured_and_green() -> Result<(), String> {
    let entries = parse_encodings_js()?;
    let indexes = parse_single_byte_indexes()?;
    let mut rows = Vec::new();
    label_rows(&entries, &mut rows);
    replacement_rows(&entries, &mut rows);
    invalid_label_rows(&entries, &mut rows);
    single_byte_rows(&entries, &indexes, &mut rows);
    fatal_rows(&mut rows);
    api_basics_rows(&mut rows);
    bom_rows(&mut rows);
    ignore_bom_rows(&mut rows);
    streaming_rows(&mut rows);
    eof_rows(&mut rows);
    utf16_surrogate_rows(&mut rows);
    write_report(&rows)?;

    let failures: Vec<&Row> = rows.iter().filter(|row| !row.passed).collect();
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!(
        "{} of {} WPT encoding rows failed\n",
        failures.len(),
        rows.len()
    );
    for failure in failures.iter().take(40) {
        writeln!(
            report,
            "{}: {}: {}",
            failure.source, failure.label, failure.detail
        )
        .map_err(|err| err.to_string())?;
    }
    Err(report)
}
