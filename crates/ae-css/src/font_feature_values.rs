//! `@font-feature-values` rules.
//!
//! Spec: CSS Fonts 4 §6.9.

use crate::font_face::parse_family_list;
use crate::parser::{
    ComponentValue, RawAtRule, RawDeclaration, RawRule, parse_declaration_list_from_values,
    parse_rules_from_values, trim_whitespace_slice,
};
use crate::tokenizer::Token;

/// One `@font-feature-values <family-name># { … }` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFeatureValuesRule {
    /// Family names the definitions apply to.
    pub families: Vec<String>,
    /// Feature type blocks in source order.
    pub blocks: Vec<FeatureValueBlock>,
}

/// One feature type block, such as `@styleset { … }`.
#[derive(Debug, Clone, PartialEq)]
pub struct FeatureValueBlock {
    /// At-keyword without the `@`, in lower case.
    pub kind: String,
    /// `(name, indexes)` definitions in source order. Names keep their case.
    pub definitions: Vec<(String, Vec<u32>)>,
}

impl FontFeatureValuesRule {
    /// Parses the rule, or `None` when the family list is invalid.
    ///
    /// Spec: CSS Fonts 4 §6.9 — generic family names are not allowed, and an
    /// invalid definition is dropped without its neighbors.
    #[must_use]
    pub fn parse(at: &RawAtRule) -> Option<Self> {
        let families = parse_family_list(&at.prelude)?;
        let blocks = at
            .block
            .as_deref()
            .map(parse_rules_from_values)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|rule| match rule {
                RawRule::At(at) => Some(FeatureValueBlock {
                    kind: at.name.to_ascii_lowercase(),
                    definitions: at
                        .block
                        .as_deref()
                        .map(parse_declaration_list_from_values)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(definition)
                        .collect(),
                }),
                RawRule::Qualified(_) => None,
            })
            .collect();
        Some(Self { families, blocks })
    }
}

/// `<ident>: <integer [0,∞]>+`.
fn definition(declaration: &RawDeclaration) -> Option<(String, Vec<u32>)> {
    let mut values = Vec::new();
    for value in trim_whitespace_slice(&declaration.value) {
        match value {
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            ComponentValue::PreservedToken(Token::Number {
                int_value: Some(number),
                ..
            }) => values.push(u32::try_from(*number).ok()?),
            _ => return None,
        }
    }
    (!values.is_empty() && !declaration.important).then(|| (declaration.name.clone(), values))
}

#[cfg(test)]
mod tests {
    use super::FontFeatureValuesRule;
    use crate::parser::{RawRule, parse_stylesheet_rules};

    fn parse(css: &str) -> Option<FontFeatureValuesRule> {
        match parse_stylesheet_rules(css).into_iter().next()? {
            RawRule::At(at) => FontFeatureValuesRule::parse(&at),
            RawRule::Qualified(_) => None,
        }
    }

    #[test]
    fn definitions_keep_their_block_name_case_and_order() -> Result<(), String> {
        let rule = parse(
            "@font-feature-values Fancy Font, \"Other\" {
               @styleset { aLtW: 5; bad: x; several: 1 3 5; }
               @Swash { flow: 2 }
             }",
        )
        .ok_or("the rule is valid")?;
        assert_eq!(rule.families, ["Fancy Font", "Other"]);
        assert_eq!(rule.blocks[0].kind, "styleset");
        assert_eq!(
            rule.blocks[0].definitions,
            [
                ("aLtW".to_owned(), vec![5]),
                ("several".to_owned(), vec![1, 3, 5])
            ]
        );
        assert_eq!(rule.blocks[1].kind, "swash");
        assert_eq!(rule.blocks[1].definitions, [("flow".to_owned(), vec![2])]);
        Ok(())
    }

    #[test]
    fn generic_families_are_invalid() {
        assert_eq!(
            parse("@font-feature-values serif { @swash { a: 1 } }"),
            None
        );
        assert_eq!(parse("@font-feature-values { @swash { a: 1 } }"), None);
        assert_eq!(parse("@font-feature-values a,,b { @swash { a: 1 } }"), None);
    }
}
