//! User-agent stylesheet implementing the HTML rendering section defaults.
//!
//! Spec: WHATWG HTML §15 (Rendering) — the rules below cover the flow-layout-relevant
//! parts of §15.3.1–§15.3.7 (display types, margins, phrasing content) that the engine can
//! express in CSS. Table/form/media sections are included where they are plain CSS.

use std::sync::{Arc, LazyLock};

use ae_css::stylesheet::Stylesheet;

/// UA stylesheet source text. Deliberately a string constant so it can be audited against
/// WHATWG HTML §15 line by line.
pub const UA_STYLESHEET_TEXT: &str = r#"
@namespace html "http://www.w3.org/1999/xhtml";

/* WHATWG HTML §15.3.1: hidden elements */
[hidden], template, script, style, head, title, meta, link, base, param, source, track,
datalist, area, noframes {
    display: none;
}
dialog:not([open]) { display: none; }
[popover]:not(:popover-open) { display: none; }

/* WHATWG HTML §15.3.1: slot elements expose their assigned children */
html|slot { display: contents; }
details::details-content { display: block; }

/* WHATWG HTML §15.3.2 & CSS Color Adjustment 1 §2.2: the page */
html, body { display: block; }
html { color: CanvasText; }
body { margin: 8px; }

/* WHATWG HTML §15.3.3 & §15.3.13: flow content */
article, aside, details, dialog, div, dt, figcaption, footer, form, header, hgroup, hr, main, nav,
search, section, summary { display: block; }
center { display: block; text-align: center; }
address { display: block; font-style: italic; }
h1 { display: block; font-size: 2em; margin-block: 0.67em; font-weight: bold; }
h2 { display: block; font-size: 1.5em; margin-block: 0.83em; font-weight: bold; }
h3 { display: block; font-size: 1.17em; margin-block: 1em; font-weight: bold; }
h4 { display: block; font-size: 1em; margin-block: 1.33em; font-weight: bold; }
h5 { display: block; font-size: 0.83em; margin-block: 1.67em; font-weight: bold; }
h6 { display: block; font-size: 0.67em; margin-block: 2.33em; font-weight: bold; }
p { display: block; margin-block: 1em; }
blockquote, figure { display: block; margin-block: 1em; margin-inline: 40px; }
pre { display: block; font-family: monospace; white-space: pre; margin-block: 1em; }

/* WHATWG HTML §15.3.4: phrasing content */
cite, dfn, em, i, var { font-style: italic; }
b, strong { font-weight: bold; }
code, kbd, samp, tt { font-family: monospace; }
u, ins { text-decoration-line: underline; }
s, strike, del { text-decoration-line: line-through; }
big { font-size: larger; }
small { font-size: smaller; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
mark { background-color: Mark; color: MarkText; }
abbr[title], acronym[title] { text-decoration-line: underline; }
br { display: inline; }
q::before { content: open-quote; }
q::after { content: close-quote; }

/* WHATWG HTML §15.3.4: ruby annotations */
ruby { display: ruby; }
rb { display: ruby-base; }
rt { display: ruby-text; font-size: 50%; }
rtc { display: ruby-text-container; }
rp { display: none; }

/* MathML Core §2.2: display types. `math` is a block-level math container and
   every other MathML element is an inline-level math container. Token elements
   stay inline math; `mi` is italic per the MathML user-agent defaults. */
math { display: block math; }
mrow, mi, mn, mo, mtext, ms, msup, msub, msubsup, mfrac, msqrt, mroot, mspace,
mphantom, merror, mtable, mtr, mtd { display: math; }
mi { font-style: italic; }

/* WHATWG HTML §15.3.5: lists */
ul, menu, dir { display: block; list-style-type: disc; margin-block: 1em; padding-inline-start: 40px; }
ol { display: block; list-style-type: decimal; margin-block: 1em; padding-inline-start: 40px; }
li { display: list-item; }
ol ul, ul ul, ol ol, ul ol { margin-block: 0px; }
dd { display: block; margin-inline-start: 40px; }
dl { display: block; margin-block: 1em; }

/* WHATWG HTML §15.3.6 & §15.3.9: tables */
table { display: table; border-collapse: separate; border-spacing: 2px; }
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
tr { display: table-row; vertical-align: middle; }
td, th { display: table-cell; padding: 1px; vertical-align: inherit; }
th { font-weight: bold; text-align: center; }
caption { display: table-caption; }
colgroup { display: table-column-group; }
col { display: table-column; }

/* links and forms */
/* CSS UI 4 §3.3: the default focus indicator is UA-defined. A 2px ring is the
   desktop-browser shape; author outline rules still win over this. */
:focus-visible { outline: 2px solid #1a73e8; outline-offset: 0px; }
a:any-link { color: LinkText; text-decoration-line: underline; cursor: pointer; }
a:any-link:visited { color: VisitedText; }
a:active { color: ActiveText; }
input, textarea, select, button { display: inline-block; font-family: inherit; }
input, textarea { border: 1px solid ButtonBorder; padding: 2px; background-color: Field; color: FieldText; }
input { white-space: pre; }
textarea { white-space: pre-wrap; }
::placeholder { color: #757575; }
::file-selector-button { display: inline-block; border: 1px solid ButtonBorder; padding: 2px 6px; background-color: ButtonFace; color: ButtonText; }
fieldset { display: block; margin-inline: 2px; padding-block: 0.35em; padding-inline: 0.75em; }
legend { display: block; padding-inline: 2px; }
button, input[type=button i], input[type=submit i], input[type=reset i], input[type=color i] {
  cursor: default; box-sizing: border-box; text-align: center;
  border: 1px solid ButtonBorder; padding: 2px 6px; background-color: ButtonFace; color: ButtonText;
}
/* Spec: WHATWG HTML §15.5.4 — buttons shrink-wrap to content width even under block/flex display. */
button { width: fit-content; }
input[type=file i] { border: none; padding: 0; background-color: transparent; }
/* WHATWG HTML §15.3.1: hidden input controls render nothing. */
input[type=hidden i] { display: none; }
img { display: inline; }
iframe { border: 2px solid #767676; }
/* Spec: WHATWG HTML §15.3.1 — hidden when scripting is enabled (cannot be overridden by author CSS). */
noscript { display: none !important; }
/* Spec: WHATWG HTML §15.3.5 — bidirectional rendering from `dir` attribute. */
[dir="ltr" i] { direction: ltr; }
[dir="rtl" i] { direction: rtl; }
"#;

/// Parses and returns the immutable UA stylesheet.
///
/// Spec: WHATWG HTML §15. The parse is deterministic; the stylesheet is content-addressed
/// and therefore trivially shareable across documents.
#[must_use]
pub fn ua_stylesheet() -> Arc<Stylesheet> {
    // A document can have many shadow scopes. All share the immutable UA rules.
    static SHEET: LazyLock<Arc<Stylesheet>> =
        LazyLock::new(|| Stylesheet::parse(UA_STYLESHEET_TEXT));
    Arc::clone(&SHEET)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ua_sheet_parses_with_style_rules() {
        let sheet = ua_stylesheet();
        assert_ne!(sheet.style_rules.len(), 0);
        assert!(
            sheet
                .style_rules
                .iter()
                .any(|rule| rule.selector_text.contains("body"))
        );
    }

    #[test]
    fn ua_sheet_declares_mathml_containers() {
        // Spec: MathML Core §2.2. `math` is block-level; token and layout
        // elements share the inline-level internal `math` display type.
        let sheet = ua_stylesheet();
        for element in ["math", "mrow", "mi", "mfrac", "mtable"] {
            assert!(
                sheet.style_rules.iter().any(|rule| rule
                    .selector_text
                    .split(',')
                    .any(|part| part.trim() == element)),
                "missing UA rule for {element}"
            );
        }
    }

    #[test]
    fn ua_sheet_hides_noscript_when_scripting_enabled() {
        // Spec: WHATWG HTML §15.3.1 — `<noscript>` does not render when scripting is enabled.
        let sheet = ua_stylesheet();
        let rule = sheet
            .style_rules
            .iter()
            .find(|rule| rule.selector_text.trim() == "noscript");
        assert!(rule.is_some(), "expected UA rule for noscript");
        assert!(
            rule.is_some_and(|rule| rule.declarations.iter().any(|decl| {
                decl.name == "display"
                    && decl.important
                    && ae_css::parser::serialize_component_values(&decl.value).trim() == "none"
            })),
            "expected UA noscript rule to set display: none !important"
        );
    }

    #[test]
    fn ua_sheet_maps_dir_attribute_to_css_direction() {
        // Spec: WHATWG HTML §15.3.5 — `[dir="ltr" i]` / `[dir="rtl" i]` map to CSS `direction`.
        let sheet = ua_stylesheet();
        for (selector, expected) in [("[dir=\"ltr\" i]", "ltr"), ("[dir=\"rtl\" i]", "rtl")] {
            let rule = sheet
                .style_rules
                .iter()
                .find(|rule| rule.selector_text.trim() == selector);
            assert!(rule.is_some(), "missing UA rule for {selector}");
            assert!(
                rule.is_some_and(|rule| rule.declarations.iter().any(|decl| {
                    decl.name == "direction"
                        && ae_css::parser::serialize_component_values(&decl.value).trim()
                            == expected
                })),
                "expected UA rule {selector} to set direction: {expected}"
            );
        }
    }

    #[test]
    fn ua_sheet_hides_closed_dialog_popover_and_hidden_inputs() {
        // Spec: WHATWG HTML §15.3.1 — closed `<dialog>`, closed `[popover]`,
        // `<datalist>`, and `<input type="hidden">` default to `display: none`.
        let sheet = ua_stylesheet();
        for selector in [
            "dialog:not([open])",
            "[popover]:not(:popover-open)",
            "input[type=hidden i]",
        ] {
            let rule = sheet
                .style_rules
                .iter()
                .find(|rule| rule.selector_text.trim() == selector);
            assert!(rule.is_some(), "missing UA rule for {selector}");
            assert!(
                rule.is_some_and(|rule| rule.declarations.iter().any(|decl| {
                    decl.name == "display"
                        && ae_css::parser::serialize_component_values(&decl.value).trim() == "none"
                })),
                "expected UA rule {selector} to set display: none"
            );
        }
        assert!(
            sheet
                .style_rules
                .iter()
                .any(|rule| rule.selector_text.split(',').any(|p| p.trim() == "search")),
            "expected UA block rule for <search>"
        );
        let button_width = sheet.style_rules.iter().any(|rule| {
            rule.selector_text.trim() == "button"
                && rule.declarations.iter().any(|decl| {
                    decl.name == "width"
                        && ae_css::parser::serialize_component_values(&decl.value).trim()
                            == "fit-content"
                })
        });
        assert!(button_width, "expected UA width: fit-content on <button>");
    }
}
