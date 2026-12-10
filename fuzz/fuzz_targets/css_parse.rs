#![no_main]
#![forbid(unsafe_code)]

//! Totality target for the CSS Syntax Level 3 parser and the stylesheet compiler.
//!
//! Input bytes are decoded to text the way the style pipeline sees them. Every
//! stage is exercised: tokenization, component-value and rule parsing, selector
//! parsing, and full `Stylesheet::parse` rule compilation.
//!
//! CSS is defined to recover from any token stream, so the target asserts no
//! error contract beyond totality: no panic, hang, or unbounded allocation for
//! arbitrary input.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);

    // Tokenize, serialize back to source text, and tokenize the result again.
    let tokens = ae_css::tokenize(&text);
    let serialized = ae_css::tokenizer::serialize_tokens(&tokens);
    let _ = ae_css::tokenize(&serialized);

    // Component values, rule lists, declarations.
    let _ = ae_css::parser::parse_component_values_str(&text);
    let _ = ae_css::parser::parse_stylesheet_rules(&text);
    let _ = ae_css::parser::parse_declaration_list(&text);

    // Selector parsing is a separate grammar over the same token stream.
    if let Ok(list) = ae_css::selector::parse_selector_list_str(&text) {
        let _ = list.max_specificity();
        let _ = list.selectors.len();
    }

    // Production entry point: compile the full immutable stylesheet.
    let sheet = ae_css::Stylesheet::parse(&text);
    let _ = sheet.rules.len();
    let _ = sheet.style_rules.len();
    let _ = sheet.diagnostics.len();
    let _ = sheet.source_len;
});
