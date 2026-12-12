//! Selectors 5 §§2.1 and 8. Check the parser and the stylesheet serialization path.

use ae_css::stylesheet::Stylesheet;
use ae_css::{Specificity, parse_selector_list_str};

#[test]
fn heading_and_class_prefix_specificity_survive_serialization() -> Result<(), String> {
    for (source, classes, types) in [
        (":heading", 1, 0),
        ("h2:heading(0, 2, -1)", 1, 1),
        ("p.foo-*.bar--*", 2, 1),
        (".foo- *", 1, 0),
        (":has(+ .foo-*)", 1, 0),
        (":is(.foo-*, .bar---*):heading(3)", 2, 0),
        (":where(.foo-*, :heading)", 0, 0),
    ] {
        let parsed = parse_selector_list_str(source).map_err(|e| e.to_string())?;
        assert_eq!(
            parsed.max_specificity(),
            Specificity::new(0, classes, types),
            "{source}"
        );
        let sheet = Stylesheet::parse(&format!("{source}{{color:red}}"));
        let rule = sheet
            .style_rules
            .first()
            .ok_or_else(|| format!("lost {source}"))?;
        assert_eq!(rule.selector_text, source);
        assert_eq!(
            parse_selector_list_str(&rule.selector_text).map_err(|e| e.to_string())?,
            parsed
        );
    }
    Ok(())
}

#[test]
fn heading_and_class_prefix_reject_invalid_arguments_in_strict_lists() {
    for source in [
        ":heading(1e0)",
        ":heading(,2)",
        ":heading(2,)",
        ":heading(1 2)",
        ":heading(1.0)",
        ":has(.foo-*, .bar*)",
        ".foo-**",
    ] {
        assert!(parse_selector_list_str(source).is_err(), "{source}");
    }
}
