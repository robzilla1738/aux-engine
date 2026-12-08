//! Quirks mode selected by the shipped HTML parser.
//!
//! Spec: WHATWG HTML §13.2.6.4.1 (initial insertion mode).

use ae_html::{HtmlParserOptions, QuirksMode, parse_document, parse_document_with_options};

fn mode(source: &str) -> Result<QuirksMode, String> {
    parse_document(source)
        .map(|parsed| parsed.document.quirks_mode())
        .map_err(|err| err.to_string())
}

#[test]
fn doctype_selects_the_whatwg_quirks_mode() -> Result<(), String> {
    let cases = [
        ("<!DOCTYPE html><p>", QuirksMode::NoQuirks),
        ("<p>", QuirksMode::Quirks),
        ("<!DOCTYPE foo><p>", QuirksMode::Quirks),
        (
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\"><p>",
            QuirksMode::Quirks,
        ),
        (
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\"><p>",
            QuirksMode::LimitedQuirks,
        ),
        (
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\"><p>",
            QuirksMode::LimitedQuirks,
        ),
        (
            "<!DOCTYPE html SYSTEM \"http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd\"><p>",
            QuirksMode::Quirks,
        ),
    ];
    for (source, expected) in cases {
        let actual = mode(source)?;
        if actual != expected {
            return Err(format!("{source:?}: expected {expected:?}, got {actual:?}"));
        }
    }

    let options = HtmlParserOptions {
        iframe_srcdoc: true,
        ..HtmlParserOptions::default()
    };
    let srcdoc = parse_document_with_options(
        "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\"><p>",
        options,
    )
    .map_err(|err| err.to_string())?;
    if srcdoc.document.quirks_mode() != QuirksMode::NoQuirks {
        return Err(format!(
            "iframe srcdoc selected {:?}",
            srcdoc.document.quirks_mode()
        ));
    }
    Ok(())
}
