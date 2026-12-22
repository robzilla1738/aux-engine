use crate::computed::ComputedStyle;
use crate::element::Element;
use ae_css::PseudoElement;
use ae_css::SimpleSelector;
use ae_css::parser::ComponentValue;
use ae_css::stylesheet::Stylesheet;
use ae_css::tokenizer::Token;
use std::collections::HashSet;
use std::sync::Arc;
/// Style-sharing cache key. Lookup is by hash. A hit is confirmed against the original
/// inline text and the exact specificity/proximity profile, so tokenizer comments cannot
/// collapse two different `style` attributes into one computed style.
///
/// The parent [`Arc`] is stored on the record, not only as an address: holding it stops
/// that address from being reused by a different parent style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ShareKey {
    /// Rule-tree path node address (stable: nodes live as long as the resolver).
    pub(super) path_id: usize,
    /// FNV hash of the original inline text; 0 when the attribute is absent or empty.
    pub(super) inline_hash: u64,
    /// Parent computed-style Arc address; 0 for the root element.
    pub(super) parent_id: usize,
    /// Hash of the per-step specificity and proximity profile in path order.
    pub(super) proximity_hash: u64,
    /// FNV hash of the sampled Web Animations values; 0 when neither is present.
    ///
    /// The samples are cascade inputs (CSS Cascade 5 §6.1): two elements that
    /// differ only in their current animation effect must never share a style.
    pub(super) samples_hash: u64,
}

/// One confirmed sharing-cache record. Hashes only select the bucket.
#[derive(Debug)]
pub(super) struct SharedStyle {
    /// Original `style` attribute text.
    pub(super) inline: String,
    /// Specificity and proximity bytes, in rule-path order.
    pub(super) profile: Vec<u8>,
    /// Sampled Web Animations marker image at computation time.
    pub(super) sample_image: Option<String>,
    /// Sampled Web Animations display at computation time.
    pub(super) sample_display: Option<String>,
    /// Computed style shared by elements with this key.
    pub(super) style: Arc<ComputedStyle>,
    /// Pins the parent style whose address is `parent_id`.
    pub(super) parent: Option<Arc<ComputedStyle>>,
    /// Last cascade pass that used this record.
    pub(super) last_pass: u64,
}

impl SharedStyle {
    /// Whether the document timeline is an input of this style: the same test
    /// that decides whether the cascade samples animations at all.
    pub(super) fn samples_clock(&self) -> bool {
        self.style.get("animation").is_some() || self.style.get("animation-name").is_some()
    }
}
/// Properties that apply to `::first-line` (CSS 2.1 §5.12.1 and CSS Pseudo-Elements).
pub(super) fn first_line_longhand(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("--")
        || name.starts_with("font-")
        || name.starts_with("background-")
        || name.starts_with("text-decoration-")
        || matches!(
            name.as_str(),
            "color"
                | "word-spacing"
                | "letter-spacing"
                | "text-transform"
                | "line-height"
                | "vertical-align"
                | "text-shadow"
                | "font"
                | "background"
                | "text-decoration"
        )
}

/// Properties that apply to `::first-letter` (CSS Pseudo-Elements 4 §2.2).
pub(super) fn first_letter_longhand(name: &str) -> bool {
    if first_line_longhand(name) {
        return true;
    }
    let name = name.to_ascii_lowercase();
    name.starts_with("margin-")
        || name.starts_with("padding-")
        || name.starts_with("border-")
        || matches!(
            name.as_str(),
            "float"
                | "margin"
                | "padding"
                | "border"
                | "opacity"
                | "initial-letter"
                | "initial-letter-align"
                | "initial-letter-wrap"
        )
}

pub(super) fn sheet_selects_pseudo(sheet: &Stylesheet, pseudo: &PseudoElement) -> bool {
    sheet.style_rules.iter().any(|rule| {
        rule.selectors.selectors.iter().any(|selector| {
            selector.compounds.iter().any(|compound| {
                compound.simples.iter().any(|simple| {
                    matches!(simple, SimpleSelector::PseudoElement(found) if found == pseudo)
                })
            })
        })
    })
}

/// Canonical key for a pseudo-element whose style is observable through CSSOM
/// but which does not generate an ordinary element box in this engine.
fn cssom_pseudo_key(pseudo: &PseudoElement) -> Option<String> {
    match pseudo {
        PseudoElement::Selection => Some("::selection".to_owned()),
        PseudoElement::Marker => Some("::marker".to_owned()),
        PseudoElement::Backdrop => Some("::backdrop".to_owned()),
        PseudoElement::TargetText => Some("::target-text".to_owned()),
        PseudoElement::SearchText => Some("::search-text".to_owned()),
        PseudoElement::SpellingError => Some("::spelling-error".to_owned()),
        PseudoElement::GrammarError => Some("::grammar-error".to_owned()),
        PseudoElement::Highlight(name) => Some(format!("::highlight({name})")),
        _ => None,
    }
}

/// Inverse of [`cssom_pseudo_key`] for the canonical keys this resolver emits.
pub(super) fn cssom_pseudo_from_key(key: &str) -> Option<PseudoElement> {
    match key {
        "::selection" => Some(PseudoElement::Selection),
        "::marker" => Some(PseudoElement::Marker),
        "::backdrop" => Some(PseudoElement::Backdrop),
        "::target-text" => Some(PseudoElement::TargetText),
        "::search-text" => Some(PseudoElement::SearchText),
        "::spelling-error" => Some(PseudoElement::SpellingError),
        "::grammar-error" => Some(PseudoElement::GrammarError),
        _ => key
            .strip_prefix("::highlight(")
            .and_then(|inner| inner.strip_suffix(')'))
            .map(|name| PseudoElement::Highlight(name.to_owned())),
    }
}

/// Every CSSOM-visible non-generating pseudo-element selected by `sheet`.
pub(super) fn sheet_pseudo_keys(sheet: &Stylesheet) -> HashSet<String> {
    let mut keys = HashSet::new();
    for rule in &sheet.style_rules {
        for selector in &rule.selectors.selectors {
            for compound in &selector.compounds {
                for simple in &compound.simples {
                    if let SimpleSelector::PseudoElement(pseudo) = simple
                        && let Some(key) = cssom_pseudo_key(pseudo)
                    {
                        keys.insert(key);
                    }
                }
            }
        }
    }
    keys
}

/// Tree-abiding pseudo chains this engine can generate below a content pseudo.
///
/// The selector parser represents a chain as adjacent pseudo-element simple
/// selectors; cascade resolution needs a compact presence index so it does not
/// resolve speculative chains for every element.
pub(super) fn sheet_pseudo_chains(sheet: &Stylesheet) -> HashSet<String> {
    let mut chains = HashSet::new();
    for rule in &sheet.style_rules {
        for selector in &rule.selectors.selectors {
            for compound in &selector.compounds {
                let pseudos: Vec<&PseudoElement> = compound
                    .simples
                    .iter()
                    .filter_map(|simple| match simple {
                        SimpleSelector::PseudoElement(pseudo) => Some(pseudo),
                        _ => None,
                    })
                    .collect();
                for pair in pseudos.windows(2) {
                    if pair[0] == &PseudoElement::DetailsContent
                        && pair[1] == &PseudoElement::Before
                    {
                        chains.insert("::details-content::before".to_owned());
                    }
                    if pair[0] == &PseudoElement::DetailsContent && pair[1] == &PseudoElement::After
                    {
                        chains.insert("::details-content::after".to_owned());
                    }
                }
            }
        }
    }
    chains
}

/// The tree-abiding pseudo describing an HTML element's internal content.
/// Spec: CSS Pseudo-Elements 4 §4, WHATWG HTML §4.10.5 and §4.11.1.
pub(super) fn content_pseudo<E: Element>(element: &E) -> Option<PseudoElement> {
    let pseudo = match element.tag_name().as_str() {
        "details" => PseudoElement::DetailsContent,
        "input"
            if element
                .attribute("type")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("file")) =>
        {
            PseudoElement::FileSelectorButton
        }
        "input" | "textarea" if element.attribute("placeholder").is_some() => {
            PseudoElement::Placeholder
        }
        _ => return None,
    };
    (element.namespace() == "http://www.w3.org/1999/xhtml").then_some(pseudo)
}

/// Share-cache salt so two pseudos with the same rule path do not alias.
pub(super) fn pseudo_share_salt(pseudo: &PseudoElement) -> u64 {
    match pseudo {
        PseudoElement::FirstLine => 0xF125_71E0,
        PseudoElement::FirstLetter => 0xF125_71E1,
        PseudoElement::Before => 0xB4E0_0001,
        PseudoElement::After => 0xB4E0_0002,
        PseudoElement::DetailsContent => 0xB4E0_0003,
        PseudoElement::Placeholder => 0xB4E0_0004,
        PseudoElement::FileSelectorButton => 0xB4E0_0005,
        _ => 0xB4E0_0100,
    }
}
/// Spec: CSS Display 3 Appendix B.1. These HTML elements cannot expose
/// their fallback children through unboxing. Resolve after rule sharing so
/// an ordinary sibling with the same declarations still projects children.
pub(super) fn suppress_unusual_contents(style: &mut Arc<ComputedStyle>, element: &impl Element) {
    use crate::computed::PropertyValue;
    if matches!(style.get("display"), Some(PropertyValue::Keyword(value)) if value == "contents")
        && matches!(
            element.tag_name().as_str(),
            "br" | "wbr"
                | "meter"
                | "progress"
                | "canvas"
                | "embed"
                | "object"
                | "audio"
                | "iframe"
                | "img"
                | "video"
                | "input"
                | "textarea"
                | "select"
        )
        && element.namespace() == "http://www.w3.org/1999/xhtml"
    {
        Arc::make_mut(style).properties.insert(
            "display".to_owned(),
            PropertyValue::Keyword("none".to_owned()),
        );
    }
}

/// Evaluates `attr()` functions in computed `content` against the originating
/// element's attributes after style-sharing lookup so distinct elements sharing
/// a pseudo rule path never cross-contaminate cached `content` strings.
///
/// Spec: CSS Values 4 §4.3 (`attr()`), CSS Generated Content 3 §2.1.
pub(super) fn resolve_content_attr(style: &mut Arc<ComputedStyle>, element: &impl Element) {
    use crate::computed::PropertyValue;
    let Some(PropertyValue::Tokens(tokens)) = style.get("content") else {
        return;
    };
    let has_attr = tokens.iter().any(|token| {
        matches!(
            token,
            ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("attr")
        )
    });
    if !has_attr {
        return;
    }
    let mut resolved = Vec::with_capacity(tokens.len());
    let mut changed = false;
    for token in tokens {
        if let ComponentValue::Function { name, value } = token
            && name.eq_ignore_ascii_case("attr")
            && let Some(text) = eval_content_attr_args(value, element)
        {
            resolved.push(ComponentValue::PreservedToken(Token::String(text)));
            changed = true;
            continue;
        }
        resolved.push(token.clone());
    }
    if changed {
        Arc::make_mut(style)
            .properties
            .insert("content".to_owned(), PropertyValue::Tokens(resolved));
    }
}

fn eval_content_attr_args(args: &[ComponentValue], element: &impl Element) -> Option<String> {
    let parts = ae_css::parser::split_top_level_commas(args);
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    let head: Vec<&ComponentValue> = parts[0]
        .iter()
        .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let attr_name = match head.as_slice() {
        [ComponentValue::PreservedToken(Token::Ident(name))] => name.as_str(),
        [
            ComponentValue::PreservedToken(Token::Ident(name)),
            ComponentValue::PreservedToken(Token::Ident(ty)),
        ] if ty.eq_ignore_ascii_case("string") => name.as_str(),
        _ => return None,
    };
    let fallback = if let Some(raw_fallback) = parts.get(1) {
        let fb: Vec<&ComponentValue> = raw_fallback
            .iter()
            .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect();
        match fb.as_slice() {
            [] => String::new(),
            [ComponentValue::PreservedToken(Token::String(text))] => text.clone(),
            _ => return None,
        }
    } else {
        String::new()
    };
    let value = element.attribute(attr_name).or_else(|| {
        (element.namespace() == "http://www.w3.org/1999/xhtml")
            .then(|| element.attribute(&attr_name.to_ascii_lowercase()))
            .flatten()
    });
    Some(value.unwrap_or(fallback))
}
