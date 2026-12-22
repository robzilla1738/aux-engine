#![no_main]
#![forbid(unsafe_code)]

//! Totality target for `ae-style` stylesheet analysis, shorthand expansion, and `@supports`/anchor parsing.

use ae_style::{
    AnchorName, LogicalLonghand, PhysicalLonghand, analyze_stylesheet, expand_shorthands,
    supports_condition_text, supports_declaration_text,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let sheet = ae_css::Stylesheet::parse(&text);
    let _ = analyze_stylesheet(&sheet);

    let _ = AnchorName::parse(&text);
    let _ = LogicalLonghand::parse(&text);
    let _ = PhysicalLonghand::parse(&text);
    let (prop, val) = text.split_once(':').unwrap_or((text.as_ref(), ""));
    let _ = supports_declaration_text(prop.trim(), val.trim());
    let _ = supports_condition_text(&text);

    for decl in ae_css::parser::parse_declaration_list(&text) {
        let _ = expand_shorthands(&[decl]);
    }
});
