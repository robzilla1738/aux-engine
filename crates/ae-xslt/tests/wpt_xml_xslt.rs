//! Exercises the vendored WPT `/xml/xslt` static fixtures that are runnable without a browser DOM.
//!
//! Most files under `.corpora/wpt/xml/xslt` are browser `XSLTProcessor` API tests (`.html`/`.window.js`).
//! This test measures the XML/XSL resources that exist as plain documents and stylesheets.
#![allow(clippy::print_stdout, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ae_xml::XmlParser;
use ae_xslt::{StylesheetLoader, XsltError, XsltStylesheet};

fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.corpora/wpt/xml/xslt")
}

struct DirectoryLoader {
    root: PathBuf,
}

impl StylesheetLoader for DirectoryLoader {
    fn load(&mut self, href: &str, _base: &str) -> Result<String, XsltError> {
        let relative = href.strip_prefix("./").unwrap_or(href);
        let path = self.root.join(relative);
        std::fs::read_to_string(&path).map_err(|error| XsltError {
            message: format!("cannot read {}: {error}", path.display()),
        })
    }
}

fn compile_and_transform(
    root: &Path,
    stylesheet_name: &str,
    source_xml: &str,
) -> Result<String, String> {
    let stylesheet_xml = std::fs::read_to_string(root.join(stylesheet_name))
        .map_err(|error| format!("{stylesheet_name}: {error}"))?;
    let mut loader = DirectoryLoader {
        root: root.to_path_buf(),
    };
    let mut sheet = XsltStylesheet::compile_with_loader(&stylesheet_xml, &mut loader)
        .map_err(|error| format!("{stylesheet_name}: compile: {error}"))?;
    sheet
        .transform_with_loader(source_xml, &BTreeMap::new(), &mut loader)
        .map_err(|error| format!("{stylesheet_name}: transform: {error}"))
}

fn extract_script(html: &str, id: &str) -> Result<String, String> {
    let marker = format!("id=\"{id}\"");
    let start = html
        .find(&marker)
        .ok_or_else(|| format!("missing script {id}"))?;
    let open_end = html[start..]
        .find('>')
        .ok_or_else(|| format!("unterminated script tag {id}"))?
        + start
        + 1;
    let close = html[open_end..]
        .find("</script>")
        .ok_or_else(|| format!("unterminated script {id}"))?
        + open_end;
    Ok(html[open_end..close].to_owned())
}

#[test]
fn wpt_xml_xslt_static_fixtures_flatten_and_transform() -> Result<(), String> {
    let root = corpus_root();
    if !root.is_dir() {
        return Ok(());
    }
    // 1. XML well-formedness over all XML-syntax fixtures in the directory.
    let mut xml_total = 0usize;
    let mut xml_passed = 0usize;
    let mut failures = Vec::new();
    let mut xml_paths = Vec::new();
    for directory in [root.clone(), root.join("resources")] {
        for entry in std::fs::read_dir(&directory).map_err(|error| error.to_string())? {
            xml_paths.push(entry.map_err(|error| error.to_string())?.path());
        }
    }
    xml_paths.sort();
    for path in xml_paths {
        let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
            continue;
        };
        if !matches!(extension, "xml" | "xsl" | "xhtml") {
            continue;
        }
        xml_total += 1;
        let text = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
        match XmlParser::parse_document(&text) {
            Ok(_) => xml_passed += 1,
            Err(error) => failures.push(format!(
                "{}: {error}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    if !failures.is_empty() {
        return Err(format!("WPT XML fixture parse failures: {failures:?}"));
    }

    // 2. Executable transformations from the WPT fixtures and its resources directory.
    let resources = root.join("resources");
    let mut passed = 0usize;
    let mut total = 0usize;

    total += 1;
    let sort_html = std::fs::read_to_string(root.join("sort.html")).map_err(|e| e.to_string())?;
    let sort_source = extract_script(&sort_html, "sampleXml")?;
    let sort_stylesheet = extract_script(&sort_html, "sampleXsl")?;
    let mut sort_sheet = XsltStylesheet::compile(&sort_stylesheet).map_err(|e| e.to_string())?;
    let sorted = sort_sheet
        .transform(&sort_source, &BTreeMap::new())
        .map_err(|e| e.to_string())?;
    let positions: Vec<usize> = [">1</div>", ">2</div>", ">3</div>", ">7</div>"]
        .iter()
        .map(|needle| sorted.find(needle))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| format!("sort.html rows missing: {sorted:?}"))?;
    if sorted.matches("<div").count() == 4 && positions.windows(2).all(|pair| pair[0] < pair[1]) {
        passed += 1;
    } else {
        return Err(format!("sort.html transform mismatch: {sorted:?}"));
    }

    total += 1;
    let catalog =
        std::fs::read_to_string(resources.join("large_CDATA.xml")).map_err(|e| e.to_string())?;
    let catalog_html = compile_and_transform(&resources, "xml2html.xsl", &catalog)?;
    if catalog_html.contains("<td>Empire Burlesque</td>")
        && catalog_html.contains("<td>Bob Dylan</td>")
        && catalog_html.matches("<tr>").count() >= 20
    {
        passed += 1;
    } else {
        return Err(format!("large_CDATA transform mismatch: {catalog_html}"));
    }

    total += 1;
    let req_source =
        std::fs::read_to_string(resources.join("test.xml")).map_err(|e| e.to_string())?;
    let req_html = compile_and_transform(&resources, "reqLine.xsl", &req_source)?;
    if req_html.ends_with("<html><body><h1>hello world</h1></body></html>") {
        passed += 1;
    } else {
        return Err(format!("reqLine transform mismatch: {req_html:?}"));
    }

    for (stylesheet, source_file, expected) in [
        (
            "xslt-number-reentrancy-import.xsl",
            "xslt-number-reentrancy-import.xml",
            "<html><body>P11</body></html>",
        ),
        (
            "xslt-number-reentrancy-union.xsl",
            "xslt-number-reentrancy-union.xml",
            "<html><body>1</body></html>",
        ),
        (
            "xslt-fix-imported-elem-match.xsl",
            "xslt-fix-imported-elem-match.xml",
            "<html><body>P1P</body></html>",
        ),
        (
            "xslt-normalize-comp-steps-union.xsl",
            "xslt-normalize-comp-steps-union.xml",
            "<html><body>I1I</body></html>",
        ),
    ] {
        total += 1;
        let source =
            std::fs::read_to_string(resources.join(source_file)).map_err(|e| e.to_string())?;
        let output = compile_and_transform(&resources, stylesheet, &source)?;
        if output == expected {
            passed += 1;
        } else {
            return Err(format!(
                "{stylesheet} mismatch: got {output:?}, expected {expected:?}"
            ));
        }
    }

    println!(
        "WPT /xml/xslt: XML fixtures {xml_passed}/{xml_total} parsed; static transforms {passed}/{total}"
    );
    Ok(())
}
