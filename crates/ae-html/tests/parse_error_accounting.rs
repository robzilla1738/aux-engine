//! Focused parse-error accounting tests for classes exercised by the html5lib/WPT
//! tree-construction corpus.
//!
//! Spec: WHATWG HTML §13.2.5 (tokenization) and §13.2.6 (tree construction).

use ae_html::{
    HtmlParseResult, HtmlParserOptions, Namespace, parse_document_with_options,
    parse_fragment_with_options,
};

fn document(input: &str) -> Result<HtmlParseResult, String> {
    parse_document_with_options(input, HtmlParserOptions::default()).map_err(|err| err.to_string())
}

fn fragment(context: &str, input: &str) -> Result<HtmlParseResult, String> {
    parse_fragment_with_options(
        Namespace::Html,
        context,
        input,
        HtmlParserOptions::default(),
    )
    .map_err(|err| err.to_string())
}

fn count(result: &HtmlParseResult, code: &str) -> usize {
    result
        .errors
        .iter()
        .filter(|error| error.code == code)
        .count()
}

fn expect_count(result: &HtmlParseResult, code: &str, expected: usize) -> Result<(), String> {
    let actual = count(result, code);
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "expected {expected} `{code}` errors, observed {actual}"
        ))
    }
}

#[test]
fn table_character_tokens_report_one_error_per_code_point() -> Result<(), String> {
    // `<!doctype html><table> x</table>`: the pending table text " x" holds two character
    // tokens, both of which are foster-parented, so both are diagnosed.
    expect_count(
        &document("<!doctype html><table> x</table>")?,
        "non-space-table-text",
        2,
    )?;
    expect_count(
        &document("<!doctype html><table>abc</table>")?,
        "non-space-table-text",
        3,
    )?;
    // Whitespace-only table text stays legal.
    expect_count(
        &document("<!doctype html><table>   </table>")?,
        "non-space-table-text",
        0,
    )
}

#[test]
fn column_group_character_tokens_report_one_error_per_code_point() -> Result<(), String> {
    expect_count(
        &fragment("colgroup", "foo<col>")?,
        "unexpected-character-in-colgroup",
        3,
    )
}

#[test]
fn frameset_character_tokens_report_one_error_per_code_point() -> Result<(), String> {
    expect_count(
        &document("<!doctype html><frameset>test")?,
        "unexpected-char-in-frameset",
        4,
    )?;
    expect_count(
        &document("<!doctype html><frameset></frameset> te st")?,
        "unexpected-char-after-frameset",
        4,
    )?;
    expect_count(
        &document("<!doctype html><html><frameset></frameset></html>abc")?,
        "unexpected-char-after-frameset",
        3,
    )?;
    // Whitespace between the runs is legal after a frameset.
    expect_count(
        &document("<!doctype html><frameset></frameset>   ")?,
        "unexpected-char-after-frameset",
        0,
    )
}

#[test]
fn doctype_conformance_error_follows_the_initial_insertion_mode() -> Result<(), String> {
    // Spec: WHATWG HTML §13.2.6.4.1 — a public identifier is never conforming.
    expect_count(
        &document(r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01//EN">"#)?,
        "unexpected-doctype",
        1,
    )?;
    expect_count(
        &document(r#"<!DOCTYPE HTML SYSTEM "http://www.w3.org/TR/html4/strict.dtd">"#)?,
        "unexpected-doctype",
        1,
    )?;
    expect_count(
        &document(r#"<!DOCTYPE potato SYSTEM "taco">"#)?,
        "unexpected-doctype",
        1,
    )?;
    // The legacy-compat system identifier is the one conforming identifier.
    expect_count(
        &document(r#"<!DOCTYPE html SYSTEM "about:legacy-compat">"#)?,
        "unexpected-doctype",
        0,
    )?;
    expect_count(&document("<!DOCTYPE html>")?, "unexpected-doctype", 0)
}

#[test]
fn end_of_file_in_a_template_fragment_without_open_template_is_silent() -> Result<(), String> {
    // Spec: WHATWG HTML §13.2.6.4.18 — the fragment case stops parsing without a diagnostic
    // because the context element is not on the stack of open elements.
    expect_count(
        &fragment("template", "<div>second</div>")?,
        "eof-in-template",
        0,
    )?;
    // With a real template element still open the end-of-file condition is reported.
    expect_count(&document("<template><div>second")?, "eof-in-template", 1)
}

#[test]
fn table_end_tag_requires_the_table_to_be_the_current_node() -> Result<(), String> {
    expect_count(
        &document("<!doctype html><nobr><table><marquee></table>")?,
        "end-tag-too-early-named",
        1,
    )?;
    // A cleanly nested table reports nothing.
    expect_count(
        &document("<!doctype html><table><tbody><tr><td>x</td></tr></tbody></table>")?,
        "end-tag-too-early-named",
        0,
    )
}
