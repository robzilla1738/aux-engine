//! html5lib encoding fixtures through the shipped prescan and BOM sniff.

use std::fs;
use std::path::Path;

use ae_encoding::{META_PRESCAN_BYTE_LIMIT, bom_sniff, prescan_meta_charset};
use encoding_rs::WINDOWS_1252;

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
    let mut failures = Vec::new();
    let mut past_end_condition = 0usize;
    for file in files {
        let scripted = file.components().any(|part| part.as_os_str() == "scripted");
        for (index, (data, expected)) in cases(&file)?.into_iter().enumerate() {
            ran += 1;
            let actual = encoding_name(data.as_bytes());
            if actual.eq_ignore_ascii_case(&expected) {
                continue;
            }
            // WHATWG HTML encourages a 1024-byte end condition, and the prescan
            // does not execute `<script>`. html5lib still expects the later or
            // script-written declaration. Those rows stay disagreements.
            let allowed = actual.eq_ignore_ascii_case(WINDOWS_1252.name())
                && (scripted || data.len() > META_PRESCAN_BYTE_LIMIT);
            if allowed {
                past_end_condition += 1;
                continue;
            }
            failures.push(format!(
                "{} case {}: expected {expected}, got {actual}",
                file.display(),
                index + 1
            ));
        }
    }
    if ran == 0 {
        return Err("encoding fixtures contained no cases".to_owned());
    }
    if past_end_condition != 8 {
        failures.push(format!(
            "expected 8 prescan disagreements (1024-byte end condition or script), found {past_end_condition}"
        ));
    }
    if failures.is_empty() {
        return Ok(());
    }
    let mut report = format!("{} of {ran} encoding cases failed\n", failures.len());
    for failure in failures.iter().take(20) {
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
        } else if path.extension().is_some_and(|ext| ext == "dat") {
            files.push(path);
        }
    }
    Ok(())
}
