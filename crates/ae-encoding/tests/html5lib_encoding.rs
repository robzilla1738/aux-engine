//! html5lib encoding fixtures through the shipped prescan and BOM sniff.
//!
//! Eight fixtures are pinned. Each must still come back as the windows-1252
//! default, for the reason recorded on that fixture. Every other `.dat` case
//! must match its `#encoding` line (ASCII case-insensitive).

use std::fs;
use std::path::Path;

use ae_encoding::{META_PRESCAN_BYTE_LIMIT, bom_sniff, prescan_meta_charset};
use encoding_rs::WINDOWS_1252;

/// Why the shipped prescan does not reproduce this fixture's `#encoding` line.
#[derive(Clone, Copy, Debug)]
enum PrescanGap {
    /// `<meta charset>` begins after the 1024-byte end condition WHATWG HTML
    /// encourages. Authoring conformance also limits declarations to those bytes.
    ///
    /// Spec: WHATWG HTML §13.2.3.2.
    MetaAfterPrescanLimit,
    /// The meta charset is assembled by `document.write`. The prescan does not
    /// execute script.
    ///
    /// Spec: WHATWG HTML §13.2.3.2.
    ScriptWritesMeta,
}

struct PinnedDisagreement {
    /// Path relative to `html5lib-tests/encoding`.
    file: &'static str,
    /// Prefix of the `#data` payload. This is the fixture's identity.
    identity: &'static str,
    /// html5lib `#encoding` line.
    fixture: &'static str,
    gap: PrescanGap,
}

/// The only html5lib encoding rows the 1024-byte prescan is specified to miss.
const PINNED: [PinnedDisagreement; 8] = [
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- 2048 characters",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- 2049 characters",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- 4096 characters",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- 4097 characters",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- 8192 characters",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- 8193 characters",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "tests1.dat",
        identity: "<!-- multi-script test -->",
        fixture: "iso-8859-2",
        gap: PrescanGap::MetaAfterPrescanLimit,
    },
    PinnedDisagreement {
        file: "scripted/tests1.dat",
        identity: "<!DOCTYPE HTML>\n<script>document.write('<meta charset=\"ISO-8859-' + '2\">')",
        fixture: "iso-8859-2",
        gap: PrescanGap::ScriptWritesMeta,
    },
];

fn corpus_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../html5lib-tests/encoding")
}

fn encoding_name(bytes: &[u8]) -> &'static str {
    if let Some(encoding) = bom_sniff(bytes) {
        return encoding.name();
    }
    prescan_meta_charset(bytes).unwrap_or(WINDOWS_1252).name()
}

fn cases(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let text = String::from_utf8_lossy(&text);
    let mut out = Vec::new();
    for part in text.split("#data\n").skip(1) {
        let Some((data, rest)) = part.split_once("#encoding\n") else {
            return Err(format!(
                "{} has a #data section without #encoding",
                path.display()
            ));
        };
        let expected = rest
            .lines()
            .next()
            .ok_or_else(|| format!("{} encoding name missing", path.display()))?
            .trim()
            .to_owned();
        let mut data = data.to_owned();
        if data.ends_with('\n') {
            data.pop();
        }
        out.push((data, expected));
    }
    Ok(out)
}

fn pinned_index(relative: &Path, data: &str) -> Option<usize> {
    PINNED
        .iter()
        .position(|pinned| relative == Path::new(pinned.file) && data.starts_with(pinned.identity))
}

fn meta_tag_offset(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(5)
        .position(|window| window.eq_ignore_ascii_case(b"<meta"))
}

fn gap_still_holds(pinned: &PinnedDisagreement, data: &str) -> Result<(), String> {
    let bytes = data.as_bytes();
    if bom_sniff(bytes).is_some() {
        return Err(format!(
            "{} {} has a BOM; the windows-1252 default is not the disagreement",
            pinned.file, pinned.identity
        ));
    }
    if prescan_meta_charset(bytes).is_some() {
        return Err(format!(
            "{} {} prescan found an encoding in the first {META_PRESCAN_BYTE_LIMIT} bytes",
            pinned.file, pinned.identity
        ));
    }
    match pinned.gap {
        PrescanGap::MetaAfterPrescanLimit => {
            if bytes.len() <= META_PRESCAN_BYTE_LIMIT {
                return Err(format!(
                    "{} {} is not longer than the {META_PRESCAN_BYTE_LIMIT}-byte prescan",
                    pinned.file, pinned.identity
                ));
            }
            let Some(offset) = meta_tag_offset(bytes) else {
                return Err(format!(
                    "{} {} has no meta tag after the prescan limit",
                    pinned.file, pinned.identity
                ));
            };
            if offset < META_PRESCAN_BYTE_LIMIT {
                return Err(format!(
                    "{} {} meta tag is at byte {offset}, not after the {META_PRESCAN_BYTE_LIMIT}-byte prescan",
                    pinned.file, pinned.identity
                ));
            }
            let Some(rest) = bytes.get(offset..) else {
                return Err(format!(
                    "{} {} meta offset {offset} is outside the fixture",
                    pinned.file, pinned.identity
                ));
            };
            if !rest
                .windows(7)
                .any(|window| window.eq_ignore_ascii_case(b"charset"))
            {
                return Err(format!(
                    "{} {} meta tag past the prescan limit has no charset",
                    pinned.file, pinned.identity
                ));
            }
            Ok(())
        }
        PrescanGap::ScriptWritesMeta => {
            // `document.write('<meta charset="ISO-8859-' + '2">')` — the label
            // exists only after script runs. The prescan sees `ISO-8859-' + '2`.
            if data.contains("<script")
                && data.contains("document.write")
                && data.contains("\"ISO-8859-' + '2\">")
            {
                Ok(())
            } else {
                Err(format!(
                    "{} {} does not write its meta charset from script",
                    pinned.file, pinned.identity
                ))
            }
        }
    }
}

fn check_pinned(
    pinned: &PinnedDisagreement,
    data: &str,
    expected: &str,
    actual: &str,
    failures: &mut Vec<String>,
) {
    if !expected.eq_ignore_ascii_case(pinned.fixture) {
        failures.push(format!(
            "{} {} #encoding is {expected}, not the pinned {}",
            pinned.file, pinned.identity, pinned.fixture
        ));
        return;
    }
    if actual.eq_ignore_ascii_case(expected) {
        failures.push(format!(
            "{} {} now matches html5lib {expected}; update the pinned prescan disagreement",
            pinned.file, pinned.identity
        ));
        return;
    }
    if !actual.eq_ignore_ascii_case(WINDOWS_1252.name()) {
        failures.push(format!(
            "{} {} prescan returned {actual}, not the windows-1252 default",
            pinned.file, pinned.identity
        ));
        return;
    }
    if let Err(reason) = gap_still_holds(pinned, data) {
        failures.push(reason);
    }
}

#[test]
fn html5lib_encoding_fixtures_match_the_prescan() -> Result<(), String> {
    let root = corpus_root();
    let mut files = Vec::new();
    collect(&root, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err(format!("no encoding fixtures under {}", root.display()));
    }

    let mut ran = 0usize;
    let mut seen = [0usize; PINNED.len()];
    let mut failures = Vec::new();
    for file in &files {
        let relative = file.strip_prefix(&root).map_err(|err| err.to_string())?;
        for (index, (data, expected)) in cases(file)?.iter().enumerate() {
            ran += 1;
            let actual = encoding_name(data.as_bytes());
            if let Some(pin) = pinned_index(relative, data) {
                seen[pin] = seen[pin].saturating_add(1);
                check_pinned(&PINNED[pin], data, expected, actual, &mut failures);
            } else if !actual.eq_ignore_ascii_case(expected) {
                let preview: String = data.chars().take(48).collect();
                failures.push(format!(
                    "{} case {} ({preview}) expected {expected}, got {actual}",
                    relative.display(),
                    index + 1
                ));
            }
        }
    }

    if ran == 0 {
        return Err("encoding fixtures contained no cases".to_owned());
    }
    for (pinned, count) in PINNED.iter().zip(seen) {
        if count != 1 {
            failures.push(format!(
                "{} {} matched {count} fixtures; expected exactly one",
                pinned.file, pinned.identity
            ));
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!("{} encoding fixture checks failed\n", failures.len());
    for failure in failures.iter().take(30) {
        report.push_str(failure);
        report.push('\n');
    }
    Err(report)
}

fn collect(dir: &Path, files: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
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
