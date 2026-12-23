//! The `font-variant` shorthand.
//!
//! Spec: CSS Fonts 4 §6.11.

use ae_css::parser::{ComponentValue, RawDeclaration, trim_whitespace_slice};
use ae_css::tokenizer::Token;

/// Longhands `font-variant` writes, in the order its value serializes.
pub(crate) const FONT_VARIANT_LONGHANDS: [&str; 7] = [
    "font-variant-ligatures",
    "font-variant-caps",
    "font-variant-alternates",
    "font-variant-numeric",
    "font-variant-east-asian",
    "font-variant-position",
    "font-variant-emoji",
];

const LIGATURES: usize = 0;
const CAPS: usize = 1;
const ALTERNATES: usize = 2;
const NUMERIC: usize = 3;
const EAST_ASIAN: usize = 4;
const POSITION: usize = 5;
const EMOJI: usize = 6;

/// The longhand a `font-variant` component belongs to.
fn slot_of(component: &ComponentValue) -> Option<usize> {
    let ident = match component {
        // Only `font-variant-alternates` takes functions; its own grammar
        // rejects an unknown one.
        ComponentValue::Function { .. } => return Some(ALTERNATES),
        ComponentValue::PreservedToken(Token::Ident(ident)) => ident.to_ascii_lowercase(),
        _ => return None,
    };
    Some(match ident.as_str() {
        "common-ligatures"
        | "no-common-ligatures"
        | "discretionary-ligatures"
        | "no-discretionary-ligatures"
        | "historical-ligatures"
        | "no-historical-ligatures"
        | "contextual"
        | "no-contextual" => LIGATURES,
        "small-caps" | "all-small-caps" | "petite-caps" | "all-petite-caps" | "unicase"
        | "titling-caps" => CAPS,
        "historical-forms" => ALTERNATES,
        "lining-nums" | "oldstyle-nums" | "proportional-nums" | "tabular-nums"
        | "diagonal-fractions" | "stacked-fractions" | "ordinal" | "slashed-zero" => NUMERIC,
        "jis78" | "jis83" | "jis90" | "jis04" | "simplified" | "traditional" | "full-width"
        | "proportional-width" | "ruby" => EAST_ASIAN,
        "sub" | "super" => POSITION,
        "text" | "emoji" | "unicode" => EMOJI,
        _ => return None,
    })
}

/// Expands `font-variant`, or drops the declaration when any component is
/// invalid.
///
/// Spec: CSS Fonts 4 §6.11. `normal` resets every longhand, and `none` also
/// turns the optional ligatures off.
pub(crate) fn expand_font_variant(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = trim_whitespace_slice(&declaration.value);
    let normal = || ComponentValue::PreservedToken(Token::Ident("normal".to_owned()));
    let mut values: [Vec<ComponentValue>; 7] = std::array::from_fn(|_| Vec::new());
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        values = std::array::from_fn(|_| trimmed.to_vec());
    } else {
        match trimmed {
            [] => return,
            [ComponentValue::PreservedToken(Token::Ident(ident))]
                if ident.eq_ignore_ascii_case("normal") => {}
            [ComponentValue::PreservedToken(Token::Ident(ident))]
                if ident.eq_ignore_ascii_case("none") =>
            {
                values[LIGATURES] = trimmed.to_vec();
            }
            components => {
                for component in components {
                    if matches!(component, ComponentValue::PreservedToken(Token::Whitespace)) {
                        continue;
                    }
                    let Some(slot) = slot_of(component) else {
                        return;
                    };
                    if !values[slot].is_empty() {
                        values[slot].push(ComponentValue::PreservedToken(Token::Whitespace));
                    }
                    values[slot].push(component.clone());
                }
            }
        }
        for value in &mut values {
            if value.is_empty() {
                value.push(normal());
            }
        }
    }
    let valid = FONT_VARIANT_LONGHANDS
        .iter()
        .zip(&values)
        .all(|(name, value)| crate::properties::validate_declaration_value(name, value));
    if !valid {
        return;
    }
    out.extend(
        FONT_VARIANT_LONGHANDS
            .iter()
            .zip(values)
            .map(|(name, value)| RawDeclaration {
                name: (*name).to_owned(),
                value,
                important: declaration.important,
            }),
    );
}

/// Serializes `font-variant` from its longhands' serializations, in
/// [`FONT_VARIANT_LONGHANDS`] order. Empty when no `font-variant` value says it.
///
/// Spec: CSSOM §6.7.2; CSS Fonts 4 §6.11.
pub(crate) fn serialize_font_variant(values: &[String; 7]) -> String {
    let set: Vec<&str> = values
        .iter()
        .map(String::as_str)
        .filter(|value| !value.is_empty() && *value != "normal")
        .collect();
    match set.as_slice() {
        [] => "normal".to_owned(),
        [only] => (*only).to_owned(),
        // `none` for the ligatures cannot be combined with another component.
        _ if values[LIGATURES] == "none" => String::new(),
        parts => parts.join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::{expand_font_variant, serialize_font_variant};
    use ae_css::parser::{RawDeclaration, parse_component_values_str, serialize_component_values};

    fn expand(value: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let declaration = RawDeclaration {
            name: "font-variant".to_owned(),
            value: parse_component_values_str(value),
            important: false,
        };
        expand_font_variant(&declaration, &mut out);
        out.into_iter()
            .map(|raw| (raw.name, serialize_component_values(&raw.value)))
            .filter(|(_, value)| value != "normal")
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn components_go_to_their_longhands() {
        assert_eq!(
            expand("small-caps swash(fancy) common-ligatures historical-forms sub"),
            pairs(&[
                ("font-variant-ligatures", "common-ligatures"),
                ("font-variant-caps", "small-caps"),
                ("font-variant-alternates", "swash(fancy) historical-forms"),
                ("font-variant-position", "sub"),
            ])
        );
        assert_eq!(expand("none"), pairs(&[("font-variant-ligatures", "none")]));
        assert_eq!(expand("small-caps all-small-caps"), []);
        assert_eq!(expand("none small-caps"), []);
    }

    #[test]
    fn serialization_drops_normal_components() {
        let mut values: [String; 7] = std::array::from_fn(|_| "normal".to_owned());
        assert_eq!(serialize_font_variant(&values), "normal");
        values[1] = "small-caps".to_owned();
        values[5] = "super".to_owned();
        assert_eq!(serialize_font_variant(&values), "small-caps super");
        values[0] = "none".to_owned();
        assert_eq!(serialize_font_variant(&values), "");
    }
}
