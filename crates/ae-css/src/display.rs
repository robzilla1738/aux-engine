//! CSS Display Level 3 canonicalization for the `display` property.
//!
//! Spec: CSS Display Level 3 §2 (display outside/inside/list-item grammar and
//! legacy short hands) and CSS Grid Layout Level 3 §2.1 (`grid-lanes`).

use crate::parser::ComponentValue;
use crate::tokenizer::Token;

fn ident_values(values: &[ComponentValue]) -> Option<Vec<String>> {
    let mut idents = Vec::new();
    for value in values {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Ident(ident)) => {
                idents.push(ident.to_ascii_lowercase());
            }
            _ => return None,
        }
    }
    Some(idents)
}

fn is_legacy_display(keyword: &str) -> bool {
    matches!(
        keyword,
        "none"
            | "inline-block"
            | "inline-flex"
            | "inline-grid"
            | "inline-table"
            | "inline-grid-lanes"
            | "table-row"
            | "table-cell"
            | "table-column"
            | "table-column-group"
            | "table-header-group"
            | "table-footer-group"
            | "table-row-group"
            | "table-caption"
            | "contents"
            | "ruby-base"
            | "ruby-text"
            | "ruby-base-container"
            | "ruby-text-container"
    )
}

fn is_inside(keyword: &str) -> bool {
    matches!(
        keyword,
        "flow" | "flow-root" | "table" | "flex" | "grid" | "grid-lanes" | "ruby" | "math"
    )
}

fn legacy_or_inside_single(keyword: &str) -> Option<&'static str> {
    Some(match keyword {
        "flow" | "block" => "block",
        "inline" => "inline",
        "run-in" => "run-in",
        "list-item" => "list-item",
        "flow-root" => "flow-root",
        "table" => "table",
        "flex" => "flex",
        "grid" => "grid",
        "grid-lanes" => "grid-lanes",
        "ruby" => "ruby",
        // `math` is itself a valid internal display type in MathML Core.
        "math" => "math",
        _ => return None,
    })
}

fn canonical_pair(outside: &str, inside: &str, list_item: bool) -> Option<String> {
    if list_item && !matches!(inside, "flow" | "flow-root") {
        return None;
    }
    let canonical = match (outside, inside, list_item) {
        (_, "flow", false) => outside.to_owned(),
        ("block", "flow", true) => "list-item".to_owned(),
        ("inline", "flow", true) => "inline list-item".to_owned(),
        ("run-in", "flow", true) => "run-in list-item".to_owned(),

        ("block", "flow-root", false) => "flow-root".to_owned(),
        ("inline", "flow-root", false) => "inline-block".to_owned(),
        ("run-in", "flow-root", false) => "run-in flow-root".to_owned(),
        ("block", "flow-root", true) => "flow-root list-item".to_owned(),
        ("inline", "flow-root", true) => "inline flow-root list-item".to_owned(),
        ("run-in", "flow-root", true) => "run-in flow-root list-item".to_owned(),

        ("block", "table", false) => "table".to_owned(),
        ("inline", "table", false) => "inline-table".to_owned(),
        ("run-in", "table", false) => "run-in table".to_owned(),
        ("block", "flex", false) => "flex".to_owned(),
        ("inline", "flex", false) => "inline-flex".to_owned(),
        ("run-in", "flex", false) => "run-in flex".to_owned(),
        ("block", "grid", false) => "grid".to_owned(),
        ("inline", "grid", false) => "inline-grid".to_owned(),
        ("run-in", "grid", false) => "run-in grid".to_owned(),
        // Grid Lanes has no multi-keyword legacy contraction for inline.
        ("block", "grid-lanes", false) => "grid-lanes".to_owned(),
        ("inline", "grid-lanes", false) => "inline grid-lanes".to_owned(),
        ("run-in", "grid-lanes", false) => "run-in grid-lanes".to_owned(),
        // Legacy `ruby` contracts only inline ruby. Block ruby must remain explicit.
        ("inline", "ruby", false) => "ruby".to_owned(),
        ("block", "ruby", false) => "block ruby".to_owned(),
        ("run-in", "ruby", false) => "run-in ruby".to_owned(),
        ("block", "math", false) => "block math".to_owned(),
        ("inline", "math", false) => "inline math".to_owned(),
        ("run-in", "math", false) => "run-in math".to_owned(),
        _ => return None,
    };
    Some(canonical)
}

/// Returns the canonical serialization of a valid CSS `display` value.
///
/// The grammar is `<display-outside> || <display-inside> || <display-listitem>`
/// with legacy single-keyword forms. CSS `||` accepts the independent keywords
/// in any order, but CSSOM serializes them in outside/inside/list-item order
/// and uses legacy contractions where one exists.
///
/// Spec: CSS Display Level 3 §2.1–§2.7 and §3.
#[must_use]
pub fn canonical_display_value(values: &[ComponentValue]) -> Option<String> {
    let idents = ident_values(values)?;
    match idents.as_slice() {
        [] => None,
        [single] => {
            if is_legacy_display(single) {
                return Some(single.clone());
            }
            legacy_or_inside_single(single).map(str::to_owned)
        }
        many if many.len() <= 3 => {
            let mut outside: Option<&str> = None;
            let mut inside: Option<&str> = None;
            let mut list_item = false;
            for ident in many {
                match ident.as_str() {
                    "block" | "inline" | "run-in" if outside.is_none() => {
                        outside = Some(match ident.as_str() {
                            "block" => "block",
                            "inline" => "inline",
                            _ => "run-in",
                        });
                    }
                    "list-item" if !list_item => list_item = true,
                    name if is_inside(name) && inside.is_none() => {
                        inside = Some(match name {
                            "flow" => "flow",
                            "flow-root" => "flow-root",
                            "table" => "table",
                            "flex" => "flex",
                            "grid" => "grid",
                            "grid-lanes" => "grid-lanes",
                            "ruby" => "ruby",
                            _ => "math",
                        });
                    }
                    _ => return None,
                }
            }
            // With `list-item`, omitted outside/inside values default to
            // block flow. Without `list-item`, both independent values are
            // required in a multi-keyword value.
            if !list_item && (outside.is_none() || inside.is_none()) {
                return None;
            }
            let outside = outside.unwrap_or("block");
            let inside = inside.unwrap_or("flow");
            canonical_pair(outside, inside, list_item)
        }
        _ => None,
    }
}

/// Whether the component values form a valid `display` property value.
///
/// Spec: CSS Display Level 3 §2.1.
#[must_use]
pub fn is_valid_display_value(values: &[ComponentValue]) -> bool {
    canonical_display_value(values).is_some()
}

/// Spec: CSS Display 3 §2.7 and Web Animations 1 §5.5. Display animates
/// discretely: endpoints are exact, interior progress flips at ½, except that
/// when exactly one endpoint is `none` the non-`none` value is used throughout
/// the interior so the box survives the whole interpolation.
///
/// `from`/`to` are canonical display strings as produced by
/// [`canonical_display_value`]; `progress` is the eased interpolation
/// progress, which may overshoot outside `[0, 1]` through easing.
#[must_use]
pub fn interpolate_display(from: &str, to: &str, progress: f64) -> String {
    if progress <= 0.0 {
        return from.to_owned();
    }
    if progress >= 1.0 {
        return to.to_owned();
    }
    match (from == "none", to == "none") {
        (true, false) => to.to_owned(),
        (false, true) => from.to_owned(),
        _ if progress < 0.5 => from.to_owned(),
        _ => to.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{canonical_display_value, interpolate_display};
    use crate::parser::parse_component_values_str;

    fn canonical(text: &str) -> Option<String> {
        canonical_display_value(&parse_component_values_str(text))
    }

    #[test]
    fn interpolates_display_with_none_preference() {
        assert_eq!(interpolate_display("none", "flex", -1.0), "none");
        assert_eq!(interpolate_display("none", "flex", 0.0), "none");
        assert_eq!(interpolate_display("none", "flex", 0.3), "flex");
        assert_eq!(interpolate_display("none", "flex", 1.0), "flex");
        assert_eq!(interpolate_display("flex", "none", 0.7), "flex");
        assert_eq!(interpolate_display("flex", "none", 1.0), "none");
        assert_eq!(interpolate_display("flex", "none", -0.5), "flex");
        assert_eq!(interpolate_display("grid", "flex", 0.3), "grid");
        assert_eq!(interpolate_display("grid", "flex", 0.5), "flex");
        assert_eq!(interpolate_display("grid", "flex", 1.5), "flex");
        assert_eq!(interpolate_display("grid", "flex", -0.3), "grid");
    }

    #[test]
    fn canonicalizes_permutations_and_legacy_contractions() {
        assert_eq!(canonical("flow"), Some("block".to_owned()));
        assert_eq!(canonical("run-in"), Some("run-in".to_owned()));
        assert_eq!(canonical("block flow"), Some("block".to_owned()));
        assert_eq!(canonical("flow inline"), Some("inline".to_owned()));
        assert_eq!(
            canonical("inline flow-root"),
            Some("inline-block".to_owned())
        );
        assert_eq!(canonical("flex inline"), Some("inline-flex".to_owned()));
        assert_eq!(canonical("ruby block"), Some("block ruby".to_owned()));
        assert_eq!(canonical("inline ruby"), Some("ruby".to_owned()));
        assert_eq!(
            canonical("list-item inline"),
            Some("inline list-item".to_owned())
        );
        assert_eq!(
            canonical("list-item flow-root inline"),
            Some("inline flow-root list-item".to_owned())
        );
        assert_eq!(
            canonical("flow-root run-in"),
            Some("run-in flow-root".to_owned())
        );
        assert_eq!(
            canonical("list-item flow-root run-in"),
            Some("run-in flow-root list-item".to_owned())
        );
        assert_eq!(canonical("grid-lanes block"), Some("grid-lanes".to_owned()));
        assert_eq!(
            canonical("grid-lanes inline"),
            Some("inline grid-lanes".to_owned())
        );
    }

    #[test]
    fn rejects_repeated_or_incompatible_keywords() {
        assert_eq!(canonical("block inline"), None);
        assert_eq!(canonical("flex grid"), None);
        assert_eq!(canonical("flex list-item"), None);
        assert_eq!(canonical("block flex list-item"), None);
        assert_eq!(canonical("contents block"), None);
    }
}
