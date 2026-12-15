//! HTML presentational attribute hints mapped into CSS declarations.
//!
//! Spec: WHATWG HTML §15.2 (The CSS user agent style sheet and presentational hints),
//! §15.3.2 (`bgcolor`), §15.3.4 (`align`, `<center>`), §15.3.9 (tables: `width`,
//! `height`, `cellspacing`, `cellpadding`, `border`, `valign`).

use ae_css::color::parse_color_from_values;
use ae_css::parser::{RawDeclaration, parse_component_values_str};

use crate::element::Element;

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// SVG presentation attributes that participate in the CSS cascade and may
/// contain `var()` references (SVG 2 §6, CSS Cascade 5 §6.4.4).
const SVG_PRESENTATION_ATTRIBUTES: &[&str] = &[
    "color",
    "fill",
    "fill-rule",
    "fill-opacity",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "opacity",
    "stop-color",
    "stop-opacity",
    "clip-rule",
];

/// Collects presentational CSS declarations from an HTML or SVG element's
/// attributes.
///
/// The caller inserts these at the pre-layer author precedence (specificity `0`,
/// source order `0`) so any author rule overrides them while they still win over
/// UA defaults.
pub(super) fn collect_hints<E: Element>(element: &E) -> Vec<RawDeclaration> {
    let ns = element.namespace();
    if ns == SVG_NS {
        let mut out = Vec::new();
        for &attr in SVG_PRESENTATION_ATTRIBUTES {
            if let Some(raw) = element.attribute(attr) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    push(&mut out, attr, trimmed);
                }
            }
        }
        return out;
    }
    if ns != HTML_NS {
        return Vec::new();
    }
    let tag = element.tag_name();
    let mut out = Vec::new();
    collect_bgcolor(element, &tag, &mut out);
    collect_dimensions(element, &tag, &mut out);
    collect_table_hints(element, &tag, &mut out);
    collect_align(element, &tag, &mut out);
    out
}

fn push(out: &mut Vec<RawDeclaration>, name: &str, value: &str) {
    out.push(RawDeclaration {
        name: name.to_owned(),
        value: parse_component_values_str(value),
        important: false,
    });
}

/// Spec: WHATWG HTML §15.3.2 & §15.3.9 (`bgcolor` attribute).
fn collect_bgcolor<E: Element>(element: &E, tag: &str, out: &mut Vec<RawDeclaration>) {
    if !matches!(
        tag,
        "body" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
    ) {
        return;
    }
    if let Some(raw) = element.attribute("bgcolor")
        && let Some(color) = parse_legacy_color(&raw)
    {
        push(out, "background-color", &color);
    }
}

/// Spec: WHATWG HTML §15.3.3 & §15.3.9 (`width` / `height` on tables, cells, rules).
/// Replaced elements (`img`, `svg`, `canvas`, etc.) receive hints in `ae-runtime`.
fn collect_dimensions<E: Element>(element: &E, tag: &str, out: &mut Vec<RawDeclaration>) {
    if matches!(tag, "table" | "td" | "th" | "col" | "colgroup" | "hr")
        && let Some(raw) = element.attribute("width")
        && let Some(dim) = parse_html_dimension(&raw, !matches!(tag, "td" | "th"))
    {
        push(out, "width", &dim);
    }
    if matches!(tag, "table" | "td" | "th" | "tr" | "hr")
        && let Some(raw) = element.attribute("height")
        && let Some(dim) = parse_html_dimension(&raw, true)
    {
        push(out, "height", &dim);
    }
}

/// Spec: WHATWG HTML §15.3.9 (`cellspacing`, `cellpadding`, `border`, `valign`).
fn collect_table_hints<E: Element>(element: &E, tag: &str, out: &mut Vec<RawDeclaration>) {
    if tag == "table" {
        if let Some(raw) = element.attribute("cellspacing")
            && let Some(px) = parse_non_negative_int(&raw)
        {
            push(out, "border-spacing", &format!("{px}px"));
        }
        if let Some(raw) = element.attribute("border") {
            let trimmed = raw.trim();
            if trimmed == "0" {
                push(out, "border-width", "0px");
            } else {
                let width = parse_non_negative_int(trimmed).unwrap_or(1);
                push(out, "border-width", &format!("{width}px"));
                push(out, "border-style", "outset");
            }
        }
    }
    if matches!(tag, "td" | "th")
        && let Some(table) = enclosing_table(element)
    {
        if let Some(raw) = table.attribute("cellpadding")
            && let Some(px) = parse_non_negative_int(&raw)
        {
            push(out, "padding", &format!("{px}px"));
        }
        if let Some(raw) = table.attribute("border") {
            let trimmed = raw.trim();
            if trimmed == "0" {
                push(out, "border-width", "0px");
            } else {
                push(out, "border-width", "1px");
                push(out, "border-style", "inset");
            }
        }
    }
    if matches!(tag, "tr" | "thead" | "tbody" | "tfoot" | "td" | "th")
        && let Some(raw) = element.attribute("valign")
    {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "top" | "middle" | "bottom" | "baseline") {
            push(out, "vertical-align", &lower);
        }
    }
}

/// Spec: WHATWG HTML §15.3.4 & §15.3.9 (`align` and `<center>` table centering).
fn collect_align<E: Element>(element: &E, tag: &str, out: &mut Vec<RawDeclaration>) {
    if tag == "table" {
        if element.in_quirks_mode() {
            // Spec: WHATWG Quirks Mode / HTML §15.3.2: in quirks mode `table` resets
            // inherited `text-align` (such as `<center>`) back to `start`.
            push(out, "text-align", "start");
        }
        let align = element
            .attribute("align")
            .map(|raw| raw.trim().to_ascii_lowercase());
        match align.as_deref() {
            Some("center") => {
                push(out, "margin-left", "auto");
                push(out, "margin-right", "auto");
            }
            Some("left") => push(out, "float", "left"),
            Some("right") => push(out, "float", "right"),
            None if is_centered_parent(element) => {
                push(out, "margin-left", "auto");
                push(out, "margin-right", "auto");
            }
            _ => {}
        }
        return;
    }
    if matches!(
        tag,
        "div"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "tr"
            | "thead"
            | "tbody"
            | "tfoot"
            | "td"
            | "th"
            | "caption"
    ) && let Some(raw) = element.attribute("align")
    {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "left" | "right" | "center" | "justify") {
            push(out, "text-align", &lower);
        }
    }
}

fn is_centered_parent<E: Element>(element: &E) -> bool {
    let Some(parent) = element.parent_element() else {
        return false;
    };
    if parent.namespace() != HTML_NS {
        return false;
    }
    parent.tag_name() == "center"
        || parent
            .attribute("align")
            .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("center"))
}

fn enclosing_table<E: Element>(cell: &E) -> Option<E> {
    let mut cur = cell.parent_element()?;
    for _ in 0..3 {
        if cur.namespace() != HTML_NS {
            return None;
        }
        let name = cur.tag_name();
        if name == "table" {
            return Some(cur);
        }
        if !matches!(name.as_str(), "tr" | "tbody" | "thead" | "tfoot") {
            return None;
        }
        cur = cur.parent_element()?;
    }
    None
}

/// Parses an HTML dimension attribute (`85%`, `18`, `18px`).
fn parse_html_dimension(raw: &str, allow_zero: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pct) = trimmed.strip_suffix('%') {
        let num: f64 = pct.trim().parse().ok()?;
        if !num.is_finite() || num < 0.0 || (!allow_zero && num == 0.0) {
            return None;
        }
        return Some(format!("{num}%"));
    }
    let digits = trimmed.strip_suffix("px").unwrap_or(trimmed).trim();
    let num: f64 = digits.parse().ok()?;
    if !num.is_finite() || num < 0.0 || (!allow_zero && num == 0.0) {
        return None;
    }
    Some(format!("{num}px"))
}

fn parse_non_negative_int(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

fn parse_legacy_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("transparent") {
        return None;
    }
    let values = parse_component_values_str(trimmed);
    if parse_color_from_values(&values).is_ok() {
        return Some(trimmed.to_owned());
    }
    if (trimmed.len() == 6 || trimmed.len() == 3) && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let with_hash = format!("#{trimmed}");
        let hashed = parse_component_values_str(&with_hash);
        if parse_color_from_values(&hashed).is_ok() {
            return Some(with_hash);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use ae_css::color::Rgba;
    use ae_css::media::MediaEnvironment;
    use ae_css::values::{LengthPercentage, LengthUnit};

    use super::SVG_NS;
    use crate::computed::PropertyValue;
    use crate::element::TestTree;
    use crate::resolver::StyleResolver;

    #[test]
    fn html_presentational_hints_apply_below_author_rules_and_center_tables() {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("html", None);
        let body = tree.add("body", Some(root));
        let center = tree.add("center", Some(body));
        let table = tree.add("table", Some(center));
        let tr = tree.add("tr", Some(table));
        let td_orange = tree.add("td", Some(tr));
        let td_override = tree.add("td", Some(tr));

        let table_el = tree.element(table);
        table_el.set_attr("bgcolor", "#f6f6ef");
        table_el.set_attr("width", "85%");
        table_el.set_attr("cellpadding", "4");
        table_el.set_attr("cellspacing", "0");
        table_el.set_attr("border", "0");

        let td_orange_el = tree.element(td_orange);
        td_orange_el.set_attr("bgcolor", "#ff6600");

        let td_override_el = tree.element(td_override);
        td_override_el.set_attr("bgcolor", "#ff6600");
        td_override_el.set_attr("style", "background-color: rgb(0, 128, 0)");

        let mut resolver = StyleResolver::new(&[], MediaEnvironment::default());
        let table_style = resolver.resolve(&table_el);
        let td_orange_style = resolver.resolve(&td_orange_el);
        let td_override_style = resolver.resolve(&td_override_el);

        assert_eq!(
            table_style.get("background-color"),
            Some(&PropertyValue::Color(Rgba::from_u8(246, 246, 239, 255)))
        );
        assert_eq!(
            table_style.get("width"),
            Some(&PropertyValue::Percentage(85.0))
        );
        assert_eq!(
            table_style.get("margin-left"),
            Some(&PropertyValue::Keyword("auto".to_owned()))
        );
        assert_eq!(
            td_orange_style.get("background-color"),
            Some(&PropertyValue::Color(Rgba::from_u8(255, 102, 0, 255)))
        );
        assert_eq!(
            td_orange_style.get("padding-top"),
            Some(&PropertyValue::LengthPercentage(LengthPercentage::Length(
                4.0,
                LengthUnit::Px
            )))
        );
        assert_eq!(
            td_override_style.get("background-color"),
            Some(&PropertyValue::Color(Rgba::from_u8(0, 128, 0, 255)))
        );
    }

    #[test]
    fn quirks_mode_table_resets_inherited_center_text_align() {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("html", None);
        let body = tree.add("body", Some(root));
        let center = tree.add("center", Some(body));
        let table = tree.add("table", Some(center));
        let tr = tree.add("tr", Some(table));
        let td = tree.add("td", Some(tr));

        tree.set_quirks_mode(true);
        let table_el = tree.element(table);
        let td_el = tree.element(td);

        let mut resolver = StyleResolver::new(&[], MediaEnvironment::default());
        let table_style = resolver.resolve(&table_el);
        let td_style = resolver.resolve(&td_el);
        assert_eq!(
            table_style.get("text-align"),
            Some(&PropertyValue::Keyword("start".to_owned()))
        );
        assert_eq!(
            td_style.get("text-align"),
            Some(&PropertyValue::Keyword("start".to_owned()))
        );
    }

    #[test]
    fn svg_presentation_attributes_resolve_var_and_author_css_overrides() {
        let tree = Rc::new(TestTree::new());
        let html = tree.add("html", None);
        let body = tree.add("body", Some(html));
        let svg = tree.add_with_namespace("svg", SVG_NS, Some(body));
        let path_var = tree.add_with_namespace("path", SVG_NS, Some(svg));
        let path_css = tree.add_with_namespace("path", SVG_NS, Some(svg));

        tree.element(html)
            .set_attr("style", "--brand: #123456; --line: #654321;");
        tree.element(svg).set_attr("color", "currentColor");
        tree.element(path_var).set_attr("fill", "var(--brand)");
        tree.element(path_var)
            .set_attr("stroke", "var(--line, #111111)");
        tree.element(path_css).set_attr("fill", "var(--brand)");

        let sheet = ae_css::stylesheet::Stylesheet::parse(
            "body { color: rgb(255, 255, 255); } path:last-child { fill: rgb(0, 0, 255); }",
        );
        let mut resolver = StyleResolver::new(&[sheet], MediaEnvironment::default());
        let svg_style = resolver.resolve(&tree.element(svg));
        let var_style = resolver.resolve(&tree.element(path_var));
        let css_style = resolver.resolve(&tree.element(path_css));

        assert_eq!(
            svg_style.get("color"),
            Some(&PropertyValue::Color(Rgba::from_u8(255, 255, 255, 255)))
        );
        assert_eq!(
            var_style.get("fill"),
            Some(&PropertyValue::Color(Rgba::from_u8(0x12, 0x34, 0x56, 255)))
        );
        assert_eq!(
            var_style.get("stroke"),
            Some(&PropertyValue::Color(Rgba::from_u8(0x65, 0x43, 0x21, 255)))
        );
        assert_eq!(
            css_style.get("fill"),
            Some(&PropertyValue::Color(Rgba::from_u8(0, 0, 255, 255)))
        );
    }
}
