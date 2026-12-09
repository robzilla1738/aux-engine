//! html5lib encoding corpus: labels, initial sniffing, parser-level change, and decode.
//!
//! The vendored corpus at `html5lib-tests/encoding` holds 83 fixture cases: 59 in
//! `tests1.dat`, 22 in `tests2.dat`, one in `test-yahoo-jp.dat`, and one in
//! `scripted/tests1.dat`. Every one is exercised here end to end:
//!
//! 1. the `#encoding` label resolves through the WHATWG label table;
//! 2. the first-pass encoding (BOM, prescan, or the windows-1252 default) is
//!    compared with the fixture;
//! 3. a tentative disagreement is resolved through the parser-level change
//!    algorithm (WHATWG HTML §13.2.3.4), which is the mechanism a real parser uses
//!    when the `<meta>` declaration sits past the 1024-byte prescan window;
//! 4. the final encoding decodes the fixture's bytes, the decoded text round-trips
//!    through the HTML encoder when the decode was lossless, and the
//!    decode-sensitive rows assert their exact characters.
//!
//! One row cannot match through the static pipeline: `scripted/tests1.dat`
//! assembles its declaration with `document.write`, so the engine stays on the
//! windows-1252 default and the fixture is pinned with its reason. A second row,
//! `test-yahoo-jp.dat`, resolves its encoding exactly but is pinned at the decode
//! step because the vendored `#data` is UTF-8 rather than the EUC-JP bytes its
//! declaration describes.
//!
//! Spec: WHATWG HTML §13.2.3.2 (encoding sniffing algorithm), §13.2.3.4 (changing
//! the encoding while parsing), and WHATWG Encoding §6.1 (`decode`).

use std::fs;
use std::path::{Path, PathBuf};

use ae_encoding::{
    EncodingChangeKind, EncodingConfidence, META_PRESCAN_BYTE_LIMIT, TextDecodeOptions,
    TextDecoder, TextDecoderOptions, bom_sniff, change_encoding_while_parsing,
    decode_with_bom_sniffing, determine_character_encoding, encode_html, encoding_for_label_bytes,
    extract_meta_charset, prescan_meta_charset,
};
use encoding_rs::{BIG5, EUC_JP, Encoding, ISO_8859_2, WINDOWS_1252};

/// One corpus row that the first pass cannot resolve.
#[derive(Clone, Copy)]
struct Row {
    /// Path relative to `html5lib-tests/encoding`.
    file: &'static str,
    /// Prefix of the `#data` payload. This is the fixture's identity.
    identity: &'static str,
    /// html5lib `#encoding` line.
    fixture: &'static str,
}

const LATE_DECLARATION: [Row; 7] = [
    Row {
        file: "tests1.dat",
        identity: "<!-- 2048 characters",
        fixture: "iso-8859-2",
    },
    Row {
        file: "tests1.dat",
        identity: "<!-- 2049 characters",
        fixture: "iso-8859-2",
    },
    Row {
        file: "tests1.dat",
        identity: "<!-- 4096 characters",
        fixture: "iso-8859-2",
    },
    Row {
        file: "tests1.dat",
        identity: "<!-- 4097 characters",
        fixture: "iso-8859-2",
    },
    Row {
        file: "tests1.dat",
        identity: "<!-- 8192 characters",
        fixture: "iso-8859-2",
    },
    Row {
        file: "tests1.dat",
        identity: "<!-- 8193 characters",
        fixture: "iso-8859-2",
    },
    Row {
        file: "tests1.dat",
        identity: "<!-- multi-script test -->",
        fixture: "iso-8859-2",
    },
];

/// The one declaration a static engine cannot reach: script assembles the label.
const SCRIPT_WRITES_DECLARATION: Row = Row {
    file: "scripted/tests1.dat",
    identity: "<!DOCTYPE HTML>\n<script>document.write('<meta charset=\"ISO-8859-' + '2\">')",
    fixture: "iso-8859-2",
};

/// `#data` stored as UTF-8 although the declaration describes EUC-JP bytes.
const YAHOO_JAPAN: Row = Row {
    file: "test-yahoo-jp.dat",
    identity: "<html>\n<head>\n<meta http-equiv=\"Content-Type\"",
    fixture: "euc-jp",
};

/// Every vendored fixture, by file, with the count the corpus currently has.
const CORPUS_COUNTS: [(&str, usize); 4] = [
    ("scripted/tests1.dat", 1),
    ("test-yahoo-jp.dat", 1),
    ("tests1.dat", 59),
    ("tests2.dat", 22),
];

/// The corpus total those per-file counts add up to.
const CORPUS_TOTAL: usize = 83;

/// Fixtures the first pass resolves exactly.
const FIRST_PASS_MATCHES: usize = 75;

/// Fixtures the parser-level change resolves exactly.
const CHANGE_ENGINE_MATCHES: usize = 7;

/// The single fixture that needs script execution.
const SCRIPT_PINNED_MATCHES: usize = 1;

/// How one fixture reached its final encoding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseOutcome {
    /// The first-pass decision already matched the fixture.
    FirstPass,
    /// The parser-level change algorithm resolved the fixture.
    Changed,
    /// The fixture is pinned because script writes its declaration.
    ScriptPinned,
}

fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../html5lib-tests/encoding")
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Splits a `.dat` fixture into its raw `#data` bytes and `#encoding` label.
fn cases(path: &Path) -> Result<Vec<(Vec<u8>, String)>, String> {
    let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let mut rest = bytes.as_slice();
    let mut out = Vec::new();
    while let Some(start) = find(rest, b"#data\n") {
        rest = rest.get(start + 6..).unwrap_or(&[]);
        let Some(end) = find(rest, b"#encoding\n") else {
            return Err(format!(
                "{} has a #data section without #encoding",
                path.display()
            ));
        };
        let mut data = rest.get(..end).unwrap_or(&[]).to_vec();
        if data.last() == Some(&b'\n') {
            data.pop();
        }
        rest = rest.get(end + 10..).unwrap_or(&[]);
        let line_end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(rest.len());
        let label = std::str::from_utf8(rest.get(..line_end).unwrap_or(&[]))
            .map_err(|err| format!("{} encoding name is not ASCII: {err}", path.display()))?
            .trim()
            .to_owned();
        rest = rest.get(line_end..).unwrap_or(&[]);
        out.push((data, label));
    }
    Ok(out)
}

fn row_index(relative: &Path, data: &[u8], row: &Row) -> bool {
    relative == Path::new(row.file) && data.starts_with(row.identity.as_bytes())
}

fn meta_tag_offset(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(5)
        .position(|window| window.eq_ignore_ascii_case(b"<meta"))
}

fn decode(bytes: &[u8], encoding: &'static Encoding) -> String {
    decode_with_bom_sniffing(bytes, encoding).text
}

/// Checks the decode half of the pipeline for one fixture.
fn check_decode(
    relative: &Path,
    data: &[u8],
    label: &str,
    final_encoding: &'static Encoding,
    failures: &mut Vec<String>,
) {
    let prefix = format!("{} ({label})", relative.display());
    let decoded = decode_with_bom_sniffing(data, final_encoding);
    if decoded.encoding != final_encoding {
        failures.push(format!(
            "{prefix}: decode with {} reported {}",
            final_encoding.name(),
            decoded.encoding.name()
        ));
        return;
    }
    if bom_sniff(data).is_some() && decoded.text.starts_with('\u{FEFF}') {
        failures.push(format!("{prefix}: the BOM survived decoding"));
    }

    let yahoo = row_index(relative, data, &YAHOO_JAPAN);
    if decoded.had_errors && !yahoo {
        failures.push(format!(
            "{prefix}: lossless decode expected, errors reported"
        ));
    }
    if yahoo && !decoded.had_errors {
        failures.push(format!(
            "{prefix}: the vendored UTF-8 payload should not decode cleanly as EUC-JP"
        ));
    }

    // The label constructor must agree with the encoding-driven decode.
    match TextDecoder::new(label, TextDecoderOptions::default()) {
        Ok(mut label_decoder) => match label_decoder.decode(data, TextDecodeOptions::default()) {
            Ok(text) if text == decoded.text => {}
            Ok(_) => failures.push(format!("{prefix}: TextDecoder text diverges from decode")),
            Err(error) => failures.push(format!("{prefix}: TextDecoder failed: {error}")),
        },
        Err(error) => failures.push(format!("{prefix}: TextDecoder::new failed: {error}")),
    }

    if !decoded.had_errors {
        let encoded = encode_html(&decoded.text, final_encoding);
        if decode(&encoded, final_encoding) != decoded.text {
            failures.push(format!(
                "{prefix}: HTML encode/decode round trip changed text"
            ));
        }
    }
}

/// Runs the pipeline for one fixture and returns how it reached its encoding.
fn check_case(
    relative: &Path,
    number: usize,
    data: &[u8],
    label: &str,
    late_seen: &mut [usize; LATE_DECLARATION.len()],
    script_seen: &mut usize,
    failures: &mut Vec<String>,
) -> Option<CaseOutcome> {
    let prefix = format!("{} case {number}", relative.display());
    let Some(expected) = encoding_for_label_bytes(label.as_bytes()) else {
        failures.push(format!("{prefix}: #encoding {label} does not resolve"));
        return None;
    };
    let decision = determine_character_encoding(data, None, None);

    let (final_encoding, outcome) = if decision.encoding == expected {
        (decision.encoding, CaseOutcome::FirstPass)
    } else if let Some((late, row)) = LATE_DECLARATION
        .iter()
        .enumerate()
        .find(|(_, row)| row_index(relative, data, row))
    {
        late_seen[late] += 1;
        match resolve_late_declaration(&prefix, data, label, *row, decision) {
            Ok(encoding) => (encoding, CaseOutcome::Changed),
            Err(reason) => {
                failures.push(reason);
                (decision.encoding, CaseOutcome::Changed)
            }
        }
    } else if row_index(relative, data, &SCRIPT_WRITES_DECLARATION) {
        *script_seen += 1;
        match check_script_written_declaration(&prefix, data, label, decision) {
            Ok(encoding) => (encoding, CaseOutcome::ScriptPinned),
            Err(reason) => {
                failures.push(reason);
                (decision.encoding, CaseOutcome::ScriptPinned)
            }
        }
    } else {
        failures.push(format!(
            "{prefix}: first pass returned {}, fixture is {label}, and no parser-level \
             declaration explains the difference",
            decision.encoding.name()
        ));
        return None;
    };

    check_decode(relative, data, label, final_encoding, failures);
    Some(outcome)
}

#[test]
fn html5lib_encoding_corpus_runs_the_full_pipeline() -> Result<(), String> {
    let root = corpus_root();
    let mut files = Vec::new();
    collect(&root, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err(format!("no encoding fixtures under {}", root.display()));
    }

    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut late_seen = [0usize; LATE_DECLARATION.len()];
    let mut script_seen = 0usize;
    let mut observed = [0usize; 3];
    let mut failures = Vec::new();

    for file in &files {
        if file.extension().and_then(|ext| ext.to_str()) != Some("dat") {
            continue;
        }
        let relative = file.strip_prefix(&root).map_err(|err| err.to_string())?;
        let fixture_cases = cases(file)?;
        counts.push((relative.to_str().unwrap_or_default(), fixture_cases.len()));
        for (index, (data, label)) in fixture_cases.iter().enumerate() {
            let outcome = check_case(
                relative,
                index + 1,
                data,
                label,
                &mut late_seen,
                &mut script_seen,
                &mut failures,
            );
            match outcome {
                Some(CaseOutcome::FirstPass) => observed[0] += 1,
                Some(CaseOutcome::Changed) => observed[1] += 1,
                Some(CaseOutcome::ScriptPinned) => observed[2] += 1,
                None => {}
            }
        }
    }

    check_ratchet(&counts, &late_seen, script_seen, observed, &mut failures);
    into_result(&failures)
}

/// Fails when the corpus composition or the conformance counts move.
fn check_ratchet(
    counts: &[(&str, usize)],
    late_seen: &[usize; LATE_DECLARATION.len()],
    script_seen: usize,
    observed: [usize; 3],
    failures: &mut Vec<String>,
) {
    let mut sorted = counts.to_vec();
    sorted.sort_unstable();
    if sorted != CORPUS_COUNTS {
        failures.push(format!(
            "corpus composition changed: {sorted:?}, expected {CORPUS_COUNTS:?}"
        ));
    }
    let total: usize = counts.iter().map(|(_, count)| *count).sum();
    if total != CORPUS_TOTAL {
        failures.push(format!(
            "ran {total} fixture cases, expected {CORPUS_TOTAL}"
        ));
    }

    let [first_pass, changed, pinned] = observed;
    let expectations = [
        ("first pass", first_pass, FIRST_PASS_MATCHES),
        ("parser-level change", changed, CHANGE_ENGINE_MATCHES),
        ("script-pinned", pinned, SCRIPT_PINNED_MATCHES),
    ];
    for (name, actual, expected) in expectations {
        if actual != expected {
            failures.push(format!(
                "{name} classified {actual} fixtures, expected {expected}"
            ));
        }
    }
    if first_pass + changed + pinned != CORPUS_TOTAL {
        failures.push(format!(
            "{first_pass} first-pass + {changed} changed + {pinned} pinned does not add up to \
             {CORPUS_TOTAL}"
        ));
    }

    for (late, count) in LATE_DECLARATION.iter().zip(late_seen) {
        if *count != 1 {
            failures.push(format!(
                "{} {} matched {count} fixtures; expected exactly one",
                late.file, late.identity
            ));
        }
    }
    if script_seen != SCRIPT_PINNED_MATCHES {
        failures.push(format!(
            "{} matched {script_seen} fixtures; expected exactly one",
            SCRIPT_WRITES_DECLARATION.file
        ));
    }
}

fn into_result(failures: &[String]) -> Result<(), String> {
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!("{} encoding corpus checks failed\n", failures.len());
    for failure in failures.iter().take(30) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}

/// Resolves a `<meta>` declaration that sits beyond the 1024-byte prescan.
fn resolve_late_declaration(
    prefix: &str,
    data: &[u8],
    label: &str,
    row: Row,
    decision: ae_encoding::EncodingDecision,
) -> Result<&'static Encoding, String> {
    if decision.confidence != EncodingConfidence::Tentative {
        return Err(format!(
            "{prefix}: a certain first pass cannot change encoding"
        ));
    }
    let Some(expected) = encoding_for_label_bytes(row.fixture.as_bytes()) else {
        return Err(format!(
            "{prefix}: the pinned fixture label {} does not resolve",
            row.fixture
        ));
    };
    if !label.eq_ignore_ascii_case(row.fixture) {
        return Err(format!(
            "{prefix}: #encoding {label} is not the pinned {}",
            row.fixture
        ));
    }
    if data.len() <= META_PRESCAN_BYTE_LIMIT {
        return Err(format!(
            "{prefix}: not longer than the {META_PRESCAN_BYTE_LIMIT}-byte prescan"
        ));
    }
    if bom_sniff(data).is_some() {
        return Err(format!(
            "{prefix}: a BOM would have made the decision certain"
        ));
    }
    if let Some(prescan) = prescan_meta_charset(data) {
        return Err(format!(
            "{prefix}: the prescan found {} and the late declaration is no longer needed",
            prescan.name()
        ));
    }
    if decision.encoding != WINDOWS_1252 {
        return Err(format!(
            "{prefix}: the failed prescan should fall back to windows-1252, got {}",
            decision.encoding.name()
        ));
    }
    apply_late_declaration(prefix, data, expected, decision)
}

fn apply_late_declaration(
    prefix: &str,
    data: &[u8],
    expected: &'static Encoding,
    decision: ae_encoding::EncodingDecision,
) -> Result<&'static Encoding, String> {
    let Some(offset) = meta_tag_offset(data) else {
        return Err(format!("{prefix}: no <meta> tag after the prescan window"));
    };
    if offset < META_PRESCAN_BYTE_LIMIT {
        return Err(format!(
            "{prefix}: the <meta> tag is at byte {offset}, inside the prescan window"
        ));
    }
    let Some(declared) = extract_meta_charset(data.get(offset..).unwrap_or(&[])) else {
        return Err(format!(
            "{prefix}: the late <meta> tag does not declare an encoding"
        ));
    };
    if declared != expected {
        return Err(format!(
            "{prefix}: the late <meta> tag declares {}, fixture is {}",
            declared.name(),
            expected.name()
        ));
    }
    let Some(change) = change_encoding_while_parsing(
        decision.encoding,
        decision.confidence,
        declared,
        data.get(..offset).unwrap_or(&[]),
    ) else {
        return Err(format!(
            "{prefix}: the parser-level change refused a tentative declaration"
        ));
    };
    if change.encoding != expected {
        return Err(format!(
            "{prefix}: the parser-level change kept {}, fixture is {}",
            change.encoding.name(),
            expected.name()
        ));
    }

    // The multi-script fixture carries a 0xFE inside the converted prefix, which is
    // 'þ' in windows-1252 and 'ţ' in iso-8859-2, so the prefix must be re-decoded
    // rather than reinterpreted on the fly.
    let prefix_bytes = data.get(..offset).unwrap_or(&[]);
    let expectation = if prefix_bytes.is_ascii() {
        EncodingChangeKind::OnTheFly
    } else {
        EncodingChangeKind::Restart
    };
    if change.kind != expectation {
        return Err(format!(
            "{prefix}: expected {expectation:?} for the converted prefix, got {:?}",
            change.kind
        ));
    }
    Ok(change.encoding)
}

/// Confirms that the script-written declaration stays out of reach of the pipeline.
fn check_script_written_declaration(
    prefix: &str,
    data: &[u8],
    label: &str,
    decision: ae_encoding::EncodingDecision,
) -> Result<&'static Encoding, String> {
    if decision.encoding != WINDOWS_1252 || decision.confidence != EncodingConfidence::Tentative {
        return Err(format!(
            "{prefix}: the script-only fixture should stay on the windows-1252 default"
        ));
    }
    if !label.eq_ignore_ascii_case(SCRIPT_WRITES_DECLARATION.fixture) {
        return Err(format!(
            "{prefix}: expected the known script-written {} fixture, got {label}",
            SCRIPT_WRITES_DECLARATION.fixture
        ));
    }
    // The label exists only after script concatenation, so the static declaration
    // resolver must reject it.
    let Some(offset) = meta_tag_offset(data) else {
        return Err(format!(
            "{prefix}: the fixture lost its script-written <meta>"
        ));
    };
    if extract_meta_charset(data.get(offset..).unwrap_or(&[])).is_some() {
        return Err(format!(
            "{prefix}: the script-written declaration became statically resolvable"
        ));
    }
    let written = b"<script>document.write('<meta charset=\"ISO-8859-' + '2\">')";
    if find(data, written).is_none() {
        return Err(format!(
            "{prefix}: the fixture no longer assembles its label in script"
        ));
    }
    Ok(WINDOWS_1252)
}

#[test]
fn multi_script_fixture_decodes_differently_before_and_after_the_change() -> Result<(), String> {
    let root = corpus_root();
    let cases = cases(&root.join("tests1.dat"))?;
    let (data, label) = cases
        .into_iter()
        .find(|(data, _)| data.starts_with(b"<!-- multi-script test -->"))
        .ok_or_else(|| "the multi-script fixture disappeared from tests1.dat".to_owned())?;
    if !label.eq_ignore_ascii_case(ISO_8859_2.name()) {
        return Err(format!(
            "the multi-script fixture is {label}, not iso-8859-2"
        ));
    }

    let decision = determine_character_encoding(&data, None, None);
    if decision.encoding != WINDOWS_1252 {
        return Err(format!(
            "the first pass should guess windows-1252, got {}",
            decision.encoding.name()
        ));
    }
    let Some(offset) = meta_tag_offset(&data) else {
        return Err("the multi-script fixture lost its <meta> tag".to_owned());
    };

    // Before the change: 0xFE is 'þ' (U+00FE).
    let before = decode(&data, WINDOWS_1252);
    // After the change: the same byte is 'ţ' (U+0163).
    let Some(change) = change_encoding_while_parsing(
        decision.encoding,
        decision.confidence,
        ISO_8859_2,
        &data[..offset],
    ) else {
        return Err("the multi-script change was refused".to_owned());
    };
    if change.encoding != ISO_8859_2 || change.kind != EncodingChangeKind::Restart {
        return Err(format!(
            "the multi-script fixture should restart into iso-8859-2, got {:?} {}",
            change.kind,
            change.encoding.name()
        ));
    }
    let after = decode(&data, change.encoding);

    let thorn = before.chars().filter(|ch| *ch == '\u{00FE}').count();
    let tshe = after.chars().filter(|ch| *ch == '\u{0163}').count();
    let wrong_before = before.chars().filter(|ch| *ch == '\u{0163}').count();
    let wrong_after = after.chars().filter(|ch| *ch == '\u{00FE}').count();
    if (thorn, tshe, wrong_before, wrong_after) != (3, 3, 0, 0) {
        return Err(format!(
            "decode gap not exercised: windows-1252 'þ'={thorn} 'ţ'={wrong_before}, \
             iso-8859-2 'ţ'={tshe} 'þ'={wrong_after}"
        ));
    }
    Ok(())
}

#[test]
fn chardet_big5_decode_sample_matches_exactly() -> Result<(), String> {
    let path = corpus_root().join("chardet/test_big5.txt");
    let bytes = fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;

    let mut decoder = TextDecoder::new("big5", TextDecoderOptions::default())
        .map_err(|err| format!("big5 label rejected: {err}"))?;
    let text = decoder
        .decode(&bytes, TextDecodeOptions::default())
        .map_err(|err| format!("big5 decode failed: {err}"))?;

    if let Some(index) = text.find('\u{FFFD}') {
        return Err(format!(
            "the Big5 sample decoded with a replacement character at char {index}"
        ));
    }
    if bytes.len() != 1303 || text.chars().count() != 678 {
        return Err(format!(
            "expected the 678-character sample from 1303 bytes, got {} chars from {} bytes",
            text.chars().count(),
            bytes.len()
        ));
    }
    let expected_first = "老子《道德經》 第一~四十章";
    let expected_chapter = "第六章";
    let expected_line = "谷神不死，是謂玄牝。玄牝之門，是謂天地根。綿綿若存，用之不勤。";
    let expected_last = "而驕，自遺其咎。功遂身退，天之道。";
    let lines: Vec<&str> = text.lines().collect();
    if lines.first() != Some(&expected_first) {
        return Err(format!("first line is {:?}", lines.first()));
    }
    if !lines.contains(&expected_chapter) || !lines.contains(&expected_line) {
        return Err("the sixth chapter is missing from the decoded corpus".to_owned());
    }
    if lines.last() != Some(&expected_last) {
        return Err(format!("last line is {:?}", lines.last()));
    }

    match TextDecoder::from_encoding(
        BIG5,
        TextDecoderOptions {
            fatal: true,
            ignore_bom: false,
        },
    )
    .and_then(|mut decoder| decoder.decode(&bytes, TextDecodeOptions::default()))
    {
        Ok(strict) if strict == text => {}
        Ok(_) => return Err("fatal Big5 decode disagrees with the replacement decode".to_owned()),
        Err(err) => return Err(format!("the Big5 sample is not valid Big5: {err}")),
    }

    let encoded = encode_html(&text, BIG5);
    if decode(&encoded, BIG5) != text {
        return Err("Big5 encode/decode round trip changed the sample text".to_owned());
    }
    Ok(())
}

#[test]
fn euc_jp_yahoo_fixture_pins_the_vendored_byte_caveat() -> Result<(), String> {
    let root = corpus_root();
    let cases = cases(&root.join("test-yahoo-jp.dat"))?;
    let (data, label) = cases
        .into_iter()
        .next()
        .ok_or_else(|| "test-yahoo-jp.dat has no case".to_owned())?;
    if !row_index(Path::new(YAHOO_JAPAN.file), &data, &YAHOO_JAPAN)
        || !label.eq_ignore_ascii_case(YAHOO_JAPAN.fixture)
    {
        return Err("the yahoo.jp fixture identity or label changed".to_owned());
    }

    let decision = determine_character_encoding(&data, None, None);
    if decision.encoding != EUC_JP {
        return Err(format!(
            "the yahoo.jp prescan should find euc-jp, got {}",
            decision.encoding.name()
        ));
    }
    let decoded = decode_with_bom_sniffing(&data, decision.encoding);
    if !decoded.had_errors {
        return Err(
            "the vendored UTF-8 #data unexpectedly decodes cleanly as EUC-JP; the pin is stale"
                .to_owned(),
        );
    }

    // The fixture's *declared* meaning is still pinned by the ASCII preamble.
    let preamble =
        "<html>\n<head>\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=euc-jp\">";
    if !decoded.text.starts_with(preamble) {
        return Err("the yahoo.jp preamble decoded differently".to_owned());
    }
    Ok(())
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|err| err.to_string())? {
        let path = entry.map_err(|err| err.to_string())?.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dat"))
        {
            files.push(path);
        }
    }
    Ok(())
}
