//! End-to-end style resolution: rule matching, cascade, custom properties, inheritance,
//! and style sharing.
//!
//! Spec: CSS Cascade Level 5 §6, CSS Custom Properties Level 1 §3, CSS Scoping/Cascade 6
//! §3.5, CSS Conditional Level 3 §6–§7, Media Queries Level 4 §3.

// The resolve pass is one inherently sequential pipeline (Cascade 5 §6 ordering);
// splitting it further would scatter spec order across files.
#![allow(clippy::too_many_lines)]

mod markers;
mod presentational;

mod cascade;
mod conditions;
mod matching;
#[cfg(test)]
mod probe_regressions;
mod share;
#[cfg(test)]
mod tests;
use cascade::OriginLayerOrderings;
pub use cascade::compute_custom_properties;
use cascade::preexpand_declarations;
use conditions::conditions_active;
use conditions::document_conditions_active;
use conditions::registered_property;
pub use conditions::{supports_condition_text, supports_declaration_text};
use matching::RULE_MASK_AFTER;
use matching::RULE_MASK_ALL;
use matching::RULE_MASK_BEFORE;
use matching::RULE_MASK_ELEMENT;
use matching::RULE_MASK_FIRST_LETTER;
use matching::RULE_MASK_FIRST_LINE;
use matching::RULE_MASK_OTHER_PSEUDO;
use share::ShareKey;
use share::SharedStyle;
use share::content_pseudo;
use share::cssom_pseudo_from_key;
use share::resolve_content_attr;
use share::sheet_pseudo_chains;
use share::sheet_pseudo_keys;
use share::sheet_selects_pseudo;
use share::suppress_unusual_contents;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use ae_css::media::MediaEnvironment;
use ae_css::parser::{ComponentValue, RawDeclaration};
use ae_css::selector::SelectorList;
use ae_css::stylesheet::{CompiledStyleRule, RuleCondition, Stylesheet};
use ae_css::{PseudoClass, PseudoElement, SimpleSelector};

use crate::bloom::StyleBloom;
use crate::cascade::{CascadeOrigin, CascadedProperty, DeferredShorthand, expand_shorthands};
use crate::computed::ComputedStyle;
use crate::container::ResolvedContainers;
use crate::element::Element;
use crate::matcher::{RuleIndex, ancestor_mask, compound_mask};
use crate::properties::validate_declaration_value;
use crate::rule_tree::RuleTree;
use crate::ua::ua_stylesheet;

/// Evaluation hook for `@supports` declaration tests.
///
/// Spec: CSS Conditional Rules Level 3 §6.3 — the query is true when the UA supports the
/// declaration. The default implementation validates against the real property grammar
/// registry, so `(color: not-a-real-color)` is false even though `color` exists.
pub trait SupportsEvaluator {
    /// Whether the UA supports `name` with the given token value.
    fn supports_declaration(&self, name: &str, value: &[ComponentValue]) -> bool;
    /// Whether the UA supports a font tech (`color-COLRv1` etc.).
    fn supports_font_tech(&self, tech: &str) -> bool;
    /// Whether the UA supports a font format.
    fn supports_font_format(&self, format: &str) -> bool;
    /// Whether the UA implements an at-rule by name (without `@`).
    fn supports_at_rule(&self, name: &str) -> bool;
}

/// Default evaluator backed by the same property grammar validation used at the cascade
/// boundary: a declaration is supported exactly when it would survive validation.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultSupportsEvaluator;

impl SupportsEvaluator for DefaultSupportsEvaluator {
    fn supports_declaration(&self, name: &str, value: &[ComponentValue]) -> bool {
        crate::properties::property_has_effect(name) && validate_declaration_value(name, value)
    }

    fn supports_font_tech(&self, tech: &str) -> bool {
        matches!(
            tech,
            "features-opentype"
                | "features-aat"
                | "features-graphite"
                | "color-colrv0"
                | "color-colrv1"
                | "color-svg"
                | "color-sbix"
                | "color-cbdt"
                | "variations"
                | "palettes"
                | "incremental"
        )
    }

    fn supports_font_format(&self, format: &str) -> bool {
        matches!(
            format,
            "woff" | "woff2" | "truetype" | "opentype" | "collection"
        )
    }

    fn supports_at_rule(&self, name: &str) -> bool {
        matches!(
            name,
            "media"
                | "supports"
                | "container"
                | "layer"
                | "scope"
                | "keyframes"
                | "counter-style"
                | "font-face"
                | "property"
                | "import"
                | "namespace"
                | "starting-style"
        )
    }
}
/// Pre-expanded, grammar-validated rule declaration cached per stylesheet rule.
#[derive(Debug, Clone)]
struct PreExpandedInput {
    declaration: RawDeclaration,
    declaration_index: usize,
    css_wide_only: bool,
    deferred_shorthand: Option<DeferredShorthand>,
    has_tree_counting: bool,
    static_value: Option<crate::computed::PropertyValue>,
}

/// Precomputed per-unique-`@scope`-stack metadata shared across all rules in
/// one stylesheet that live inside the same `@scope` nesting chain.
#[derive(Debug)]
struct ScopeGroupInfo {
    /// Representative rule index in `SheetIndex::sheet.style_rules` owning this
    /// `scopes` slice.
    representative_rule: usize,
    /// Required ancestor Bloom masks for each selector branch of the innermost
    /// `@scope` root prelude; `None` when any branch lacks an ancestor-indexable
    /// `#id`, `.class`, or tag key (or when the root is omitted).
    innermost_bloom_masks: Option<Vec<u128>>,
    /// Whether the innermost `@scope` root prelude itself references `:scope`.
    innermost_uses_scope: bool,
}

/// Per-sheet matching state that depends on the stylesheet alone, so every
/// resolver holding the same sheet shares one copy. Namespace bindings are
/// lexical to each stylesheet (CSS Namespaces 3 §2.1), never merged
/// document-wide.
#[derive(Debug)]
struct CompiledSheet {
    sheet: Arc<Stylesheet>,
    /// Full rule index (used for shadow `::part`/`::slotted` and pseudo-element chains).
    index: RuleIndex,
    /// Rule index containing only rules that can match an ordinary element.
    element_index: RuleIndex,
    /// Per-pseudo-element rule indices: `[::before, ::after, ::first-line, ::first-letter, other]`.
    pseudo_indices: [RuleIndex; 5],
    /// Union of `rule_pseudo_mask` across every rule in this sheet.
    sheet_pseudo_mask: u8,
    namespaces: HashMap<String, String>,
    default_namespace: Option<String>,
    /// Pre-expanded and grammar-validated declarations indexed by `style_rules` index.
    rule_inputs: Vec<Vec<PreExpandedInput>>,
    /// Whether any declaration in `style_rules[i]` contains a tree-counting function.
    rule_has_tree_counting: Vec<bool>,
    /// Bitmask of target pseudo-element categories indexed by `style_rules` index.
    rule_pseudo_mask: Vec<u8>,
    /// Unique non-empty `@scope` chains in this sheet.
    scope_groups: Vec<ScopeGroupInfo>,
    /// Index into `scope_groups` for each rule in `style_rules`, or `None` when unscoped.
    rule_scope_group: Vec<Option<u32>>,
    /// Ancestor-filter bits each selector of `style_rules[i]` requires.
    rule_ancestor_masks: Vec<Vec<u128>>,
    /// Whether `style_rules[i].selectors` contains `:scope`.
    rule_uses_scope: Vec<bool>,
    /// What a mutation can invalidate through this sheet's selectors.
    invalidation: crate::invalidation::InvalidationAnalysis,
    /// Selector-derived per-key invalidation sets for incremental restyle.
    invalidation_map: Arc<crate::invalidation::InvalidationMap>,
    /// `PSEUDO_*` bits this sheet selects.
    pseudo_flags: u8,
}

/// One stylesheet at its place in a resolver's cascade order.
#[derive(Debug)]
struct SheetIndex {
    compiled: Arc<CompiledSheet>,
    origin: CascadeOrigin,
    /// Ordinal in document order (UA sheet = 0); high bits of the composite cascade order.
    sheet_ord: u64,
    /// Precomputed cascade layer positions indexed by `style_rules` index.
    rule_layers: Vec<Vec<u32>>,
}

impl SheetIndex {
    fn new(compiled: Arc<CompiledSheet>, origin: CascadeOrigin, sheet_ord: u64) -> Self {
        let rule_layers = vec![Vec::new(); compiled.sheet.style_rules.len()];
        Self {
            compiled,
            origin,
            sheet_ord,
            rule_layers,
        }
    }
}

impl std::ops::Deref for SheetIndex {
    type Target = CompiledSheet;

    fn deref(&self) -> &CompiledSheet {
        &self.compiled
    }
}

/// Whether `list` contains `:scope` or top-level `&` (`SimpleSelector::Nesting`),
/// the two selector forms whose match result depends on `MatchingContext::scope`
/// (CSS Nesting 1 §2.3, CSS Cascade 6 §3.5).
fn selector_list_depends_on_scope(list: &SelectorList) -> bool {
    list.selectors.iter().any(|selector| {
        selector
            .compounds
            .iter()
            .any(|compound| compound.simples.iter().any(simple_depends_on_scope))
    })
}

fn simple_depends_on_scope(simple: &SimpleSelector) -> bool {
    match simple {
        SimpleSelector::Nesting | SimpleSelector::PseudoClass(PseudoClass::Scope) => true,
        SimpleSelector::PseudoClass(pseudo) => match pseudo {
            PseudoClass::Is(list)
            | PseudoClass::Not(list)
            | PseudoClass::Where(list)
            | PseudoClass::HostSelector(list)
            | PseudoClass::HasSlotted(Some(list))
            | PseudoClass::HostContext(list) => selector_list_depends_on_scope(list),
            PseudoClass::Has(relatives) => relatives.iter().any(|rel| {
                rel.selector
                    .compounds
                    .iter()
                    .any(|compound| compound.simples.iter().any(simple_depends_on_scope))
            }),
            PseudoClass::NthChild(nth) | PseudoClass::NthLastChild(nth) => {
                nth.of.as_ref().is_some_and(selector_list_depends_on_scope)
            }
            _ => false,
        },
        SimpleSelector::PseudoElement(PseudoElement::Slotted(compound)) => {
            compound.simples.iter().any(simple_depends_on_scope)
        }
        _ => false,
    }
}

/// Extracts a required ancestor Bloom mask for each selector branch of a
/// `@scope` root selector list. Returns `None` if any branch has no `#id`,
/// `.class`, or type selector in its subject compound so pruning never
/// produces false negatives.
fn scope_root_bloom_masks(root: &SelectorList) -> Option<Vec<u128>> {
    if root.selectors.is_empty() {
        return None;
    }
    let mut masks = Vec::with_capacity(root.selectors.len());
    for selector in &root.selectors {
        let mask = compound_mask(selector.compounds.last()?);
        if mask == 0 {
            return None;
        }
        masks.push(mask);
    }
    Some(masks)
}

fn rule_pseudo_mask(selectors: &SelectorList) -> u8 {
    let mut mask = 0_u8;
    for selector in &selectors.selectors {
        let Some(subject) = selector.compounds.last() else {
            mask |= RULE_MASK_ELEMENT;
            continue;
        };
        let mut last_pseudo = None;
        for simple in &subject.simples {
            if let SimpleSelector::PseudoElement(pseudo) = simple {
                last_pseudo = Some(pseudo);
            }
        }
        match last_pseudo {
            None => mask |= RULE_MASK_ELEMENT,
            Some(PseudoElement::Before) => mask |= RULE_MASK_BEFORE,
            Some(PseudoElement::After) => mask |= RULE_MASK_AFTER,
            Some(PseudoElement::FirstLine) => mask |= RULE_MASK_FIRST_LINE,
            Some(PseudoElement::FirstLetter) => mask |= RULE_MASK_FIRST_LETTER,
            Some(PseudoElement::Part(_) | PseudoElement::Slotted(_)) => return RULE_MASK_ALL,
            Some(_) => mask |= RULE_MASK_OTHER_PSEUDO,
        }
    }
    mask
}
/// The UA sheet is immutable for the life of the process, and every shadow root
/// has its own resolver over it.
fn compiled_ua_sheet() -> Arc<CompiledSheet> {
    static COMPILED: LazyLock<Arc<CompiledSheet>> =
        LazyLock::new(|| Arc::new(compile_sheet(ua_stylesheet())));
    Arc::clone(&COMPILED)
}

fn compile_sheet(sheet: Arc<Stylesheet>) -> CompiledSheet {
    let mut namespaces = HashMap::new();
    let mut default_namespace = None;
    for (key, value) in &sheet.namespaces {
        if key.is_empty() {
            default_namespace = Some(value.clone());
        } else {
            namespaces.insert(key.clone(), value.clone());
        }
    }
    let mut index = RuleIndex::new();
    let mut element_index = RuleIndex::new();
    let mut pseudo_indices = std::array::from_fn(|_| RuleIndex::new());
    let mut sheet_pseudo_mask = 0_u8;
    let mut rule_inputs = Vec::with_capacity(sheet.style_rules.len());
    let mut rule_has_tree_counting = Vec::with_capacity(sheet.style_rules.len());
    let mut rule_pseudo_mask_vec = Vec::with_capacity(sheet.style_rules.len());
    let mut scope_groups: Vec<ScopeGroupInfo> = Vec::new();
    let mut rule_scope_group = Vec::with_capacity(sheet.style_rules.len());
    let mut rule_uses_scope = Vec::with_capacity(sheet.style_rules.len());
    for (idx, rule) in sheet.style_rules.iter().enumerate() {
        index.insert(&rule.selectors, idx);
        let expanded = preexpand_declarations(&rule.declarations);
        rule_has_tree_counting.push(expanded.iter().any(|pre| pre.has_tree_counting));
        rule_inputs.push(expanded);
        let mask = rule_pseudo_mask(&rule.selectors);
        sheet_pseudo_mask |= mask;
        if (mask & RULE_MASK_ELEMENT) != 0 {
            element_index.insert(&rule.selectors, idx);
        }
        for (slot, bit) in [
            (0, RULE_MASK_BEFORE),
            (1, RULE_MASK_AFTER),
            (2, RULE_MASK_FIRST_LINE),
            (3, RULE_MASK_FIRST_LETTER),
            (4, RULE_MASK_OTHER_PSEUDO),
        ] {
            if (mask & bit) != 0 {
                pseudo_indices[slot].insert(&rule.selectors, idx);
            }
        }
        rule_pseudo_mask_vec.push(mask);
        if rule.scopes.is_empty() {
            rule_scope_group.push(None);
            rule_uses_scope.push(false);
        } else {
            // Consecutive rules in the same `@scope` block share identical `scopes`;
            // check the last group first before scanning earlier groups.
            let group_id = scope_groups
                .last()
                .filter(|g| sheet.style_rules[g.representative_rule].scopes == rule.scopes)
                .map(|_| scope_groups.len() - 1)
                .or_else(|| {
                    scope_groups.iter().position(|g| {
                        sheet.style_rules[g.representative_rule].scopes == rule.scopes
                    })
                })
                .unwrap_or_else(|| {
                    let id = scope_groups.len();
                    let innermost = rule.scopes.last();
                    let innermost_bloom_masks = innermost
                        .and_then(|spec| spec.root.as_ref())
                        .and_then(scope_root_bloom_masks);
                    let innermost_uses_scope = innermost
                        .and_then(|spec| spec.root.as_ref())
                        .is_some_and(selector_list_depends_on_scope);
                    scope_groups.push(ScopeGroupInfo {
                        representative_rule: idx,
                        innermost_bloom_masks,
                        innermost_uses_scope,
                    });
                    id
                });
            rule_scope_group.push(u32::try_from(group_id).ok());
            rule_uses_scope.push(selector_list_depends_on_scope(&rule.selectors));
        }
    }
    let mut pseudo_flags = 0_u8;
    for (pseudo, flag) in [
        (PseudoElement::FirstLine, PSEUDO_FIRST_LINE),
        (PseudoElement::FirstLetter, PSEUDO_FIRST_LETTER),
        (PseudoElement::Before, PSEUDO_BEFORE),
        (PseudoElement::After, PSEUDO_AFTER),
    ] {
        if sheet_selects_pseudo(&sheet, &pseudo) {
            pseudo_flags |= flag;
        }
    }
    let rule_ancestor_masks = sheet
        .style_rules
        .iter()
        .map(|rule| rule.selectors.selectors.iter().map(ancestor_mask).collect())
        .collect();
    CompiledSheet {
        invalidation: crate::invalidation::analyze_stylesheet(&sheet),
        invalidation_map: Arc::new(crate::invalidation::InvalidationMap::build(&sheet)),
        pseudo_flags,
        sheet,
        index,
        element_index,
        pseudo_indices,
        sheet_pseudo_mask,
        namespaces,
        default_namespace,
        rule_inputs,
        rule_has_tree_counting,
        rule_pseudo_mask: rule_pseudo_mask_vec,
        scope_groups,
        rule_scope_group,
        rule_ancestor_masks,
        rule_uses_scope,
    }
}

struct AncestorStyles<'a, E> {
    parent: Option<&'a Arc<ComputedStyle>>,
    lookup: &'a dyn Fn(&E) -> Option<Arc<ComputedStyle>>,
}

/// Source of measured element font metric ratios used by the cascade to
/// resolve element-relative units (`ex`, `cap`, `ch`, `ic`) in `font-size`
/// without coupling `ae-style` to a font library.
pub trait FontMetricsProvider: std::fmt::Debug {
    /// Measures `style`'s font metric ratios at `font_size` CSS pixels.
    fn metrics(
        &self,
        style: &crate::computed::ComputedStyle,
        font_size: f64,
    ) -> ae_css::values::RootFontMetrics;
}

/// Combined resolver state for a document.
#[derive(Debug)]
pub struct StyleResolver {
    /// Device/media environment. Changed through [`StyleResolver::set_media`].
    media: MediaEnvironment,
    indices: Vec<SheetIndex>,
    font_scope: Option<String>,
    markers: Arc<markers::MarkerScope>,
    layer_orderings: OriginLayerOrderings,
    rule_tree: RuleTree,
    sharing_cache: HashMap<ShareKey, Vec<SharedStyle>>,
    invalidation: crate::invalidation::InvalidationAnalysis,
    invalidation_map: crate::invalidation::InvalidationMap,
    /// Number of element style resolutions executed on this resolver.
    restyle_count: u64,
    /// Registered custom properties from `@property` rules across all sheets.
    property_registry: HashMap<String, RegisteredProperty>,
    /// Bitmask of tree/typographic pseudo-elements present in registered sheets.
    pseudo_flags: u8,
    /// CSSOM-visible pseudo-elements present in registered sheets, keyed by their
    /// canonical pseudo-element spelling. These pseudos do not generate ordinary
    /// element boxes, but `getComputedStyle` still exposes their cascaded style.
    pseudo_keys: HashSet<String>,
    /// Tree-abiding pseudo-element chains present in registered sheets, keyed by
    /// canonical concatenated spelling.
    pseudo_chains: HashSet<String>,
    /// Document timeline time for CSS animations, in milliseconds since the
    /// time origin.
    ///
    /// Spec: CSS Animations 1 §4.9 (an animation runs on its own timeline,
    /// started from the document timeline) and Web Animations 1 §4.4. `0.0`
    /// freezes every running animation at the origin, which is the initial
    /// value: a caller that never opts in never sees time pass.
    animation_time_ms: f64,
    /// Ordinal of the current cascade over the document, counted from 1.
    pass: u64,
    /// Measured root font metric ratios supplied by the embedding cascade
    /// caller for root-relative units (`rex`, `rcap`, `rch`, `ric`).
    root_metrics: Option<Arc<ae_css::values::RootFontMetrics>>,
    /// Measured element font metrics supplied by the embedding cascade.
    font_metrics: Option<Arc<dyn FontMetricsProvider>>,
}

/// Cascades a shared style outlives its last use by. `getComputedStyle` and
/// layout cascade in turn with different inputs, and neither may evict the
/// other's styles.
const RETAINED_PASSES: u64 = 2;

/// Rule paths are never removed one by one. Past this many the tree and the
/// styles keyed by it start over.
const MAX_RULE_NODES: usize = 1 << 17;

const PSEUDO_FIRST_LINE: u8 = 1 << 0;
const PSEUDO_FIRST_LETTER: u8 = 1 << 1;
const PSEUDO_BEFORE: u8 = 1 << 2;
const PSEUDO_AFTER: u8 = 1 << 3;

/// The shadow tree which assigns the element to a slot. Its rules can
/// reach the assigned element through `::slotted()` only.
#[derive(Debug)]
pub struct SlotStyle<'a, E> {
    /// The slot acting as the originating element.
    pub slot: E,
    /// Host of the tree containing the slot.
    pub host: E,
    /// Stylesheets and layer order for that tree.
    pub resolver: &'a StyleResolver,
}

/// A shadow-part exposure through which an outer tree's rules may reach this element.
///
/// Spec: CSS Shadow 1 §5.2–§5.4. `originating_host` is the host named by the
/// `::part()` selector prefix; `boundary_host` is the host of the tree that owns
/// those rules (`None` at document scope), used only to bound selector matching.
#[derive(Debug)]
pub struct PartStyle<'a, E> {
    /// Originating shadow host for the `::part()` pseudo-element.
    pub originating_host: E,
    /// Host of the stylesheet's own tree, when that tree is a shadow tree.
    pub boundary_host: Option<E>,
    /// Names exposed through `originating_host`, after forwarding.
    pub names: &'a [String],
    /// Stylesheets and layer order for the outer tree.
    pub resolver: &'a StyleResolver,
    /// Positive outward encapsulation distance from the element's own tree.
    pub depth: usize,
    /// True when consulting `originating_host`'s own shadow stylesheet for `:host::part()`.
    pub requires_host_selector: bool,
}

#[derive(Debug, Clone, Copy)]
enum CascadeBoundary<'a, E> {
    Own,
    Slotted(&'a E),
    Part {
        element: &'a E,
        names: &'a [String],
        requires_host_selector: bool,
    },
}

/// Computed style and the generated styles of one element in a tree-scope pass.
#[derive(Debug)]
pub struct ElementStyles {
    /// The cascade result on the element itself.
    pub element: Arc<ComputedStyle>,
    /// Applicable first-line properties.
    pub first_line: Option<Arc<ComputedStyle>>,
    /// Applicable first-letter properties.
    pub first_letter: Option<Arc<ComputedStyle>>,
    /// Generated leading box.
    pub before: Option<Arc<ComputedStyle>>,
    /// Generated trailing box.
    pub after: Option<Arc<ComputedStyle>>,
    /// Cascaded `::before` style for CSSOM even when `content` does not generate a box.
    pub before_cssom: Option<Arc<ComputedStyle>>,
    /// Cascaded `::after` style for CSSOM even when `content` does not generate a box.
    pub after_cssom: Option<Arc<ComputedStyle>>,
    /// The content pseudo of a disclosure or form control.
    pub content_box: Option<Arc<ComputedStyle>>,
    /// `::details-content::before` style of a disclosure element.
    pub content_before: Option<Arc<ComputedStyle>>,
    /// `::details-content::after` style of a disclosure element.
    pub content_after: Option<Arc<ComputedStyle>>,
    /// Cascaded styles of non-generating pseudo-elements, keyed by canonical
    /// pseudo-element spelling (`::selection`, `::highlight(name)`, ...).
    pub other_pseudos: HashMap<String, Arc<ComputedStyle>>,
}

const FIRST_LINE: PseudoElement = PseudoElement::FirstLine;
const FIRST_LETTER: PseudoElement = PseudoElement::FirstLetter;
const BEFORE: PseudoElement = PseudoElement::Before;
const AFTER: PseudoElement = PseudoElement::After;

/// Effective registration of a custom property per CSS Properties and Values API Level 1.
/// `@property` registration governs inheritance behavior, syntax validation, and the
/// initial value used when no cascaded value exists.
#[derive(Debug, Clone)]
pub struct RegisteredProperty {
    /// Syntax descriptor (e.g. `"<color>"`); `"*"` accepts everything.
    pub syntax: String,
    /// Whether the property inherits.
    pub inherits: bool,
    /// Parsed initial-value token stream, if valid for the syntax.
    pub initial_value: Option<Vec<ComponentValue>>,
}

/// Active `@font-feature-values` rules of author `sheets`, lowest precedence
/// first: by cascade layer, then source order.
///
/// Spec: CSS Fonts 4 §6.9; CSS Cascade 5 §6.4.
#[must_use]
pub fn feature_value_rules(
    sheets: &[Arc<Stylesheet>],
    media: &MediaEnvironment,
) -> Vec<Arc<ae_css::FontFeatureValuesRule>> {
    let defines = |sheet: &Arc<Stylesheet>| {
        sheet.scoped_definitions.iter().any(|scoped| {
            matches!(
                scoped.definition,
                ae_css::stylesheet::NamedDefinition::FeatureValues(_)
            )
        })
    };
    if !sheets.iter().any(defines) {
        return Vec::new();
    }
    StyleResolver::new(sheets, media.clone())
        .markers
        .feature_values()
        .to_vec()
}

impl StyleResolver {
    /// Creates a resolver with the UA sheet plus author sheets in document order.
    #[must_use]
    pub fn new(author_sheets: &[Arc<Stylesheet>], media: MediaEnvironment) -> Self {
        Self::with_reuse(author_sheets, media, None)
    }

    /// [`StyleResolver::new`], taking the rule index of every sheet `previous`
    /// also held instead of building it again.
    ///
    /// Only sheet-local state carries over. Cascade order, layer positions,
    /// conditional rules and shared styles are computed for the new inputs, so
    /// the result equals a resolver built from nothing.
    #[must_use]
    pub fn with_reuse(
        author_sheets: &[Arc<Stylesheet>],
        media: MediaEnvironment,
        previous: Option<&Self>,
    ) -> Self {
        let known: HashMap<*const Stylesheet, &Arc<CompiledSheet>> = previous
            .into_iter()
            .flat_map(|resolver| &resolver.indices)
            .map(|entry| (Arc::as_ptr(&entry.sheet), &entry.compiled))
            .collect();
        let mut indices = vec![SheetIndex::new(
            compiled_ua_sheet(),
            CascadeOrigin::UserAgent,
            0,
        )];
        for sheet in author_sheets {
            let compiled = known.get(&Arc::as_ptr(sheet)).map_or_else(
                || Arc::new(compile_sheet(Arc::clone(sheet))),
                |compiled| Arc::clone(compiled),
            );
            let sheet_ord = u64::try_from(indices.len()).unwrap_or(u64::MAX);
            indices.push(SheetIndex::new(compiled, CascadeOrigin::Author, sheet_ord));
        }
        let invalidation = indices.iter().map(|entry| entry.invalidation).fold(
            crate::invalidation::InvalidationAnalysis::default(),
            crate::invalidation::InvalidationAnalysis::union,
        );
        let mut invalidation_map = crate::invalidation::InvalidationMap::default();
        for entry in &indices {
            invalidation_map.union(&entry.invalidation_map);
        }
        let pseudo_flags = indices
            .iter()
            .fold(0_u8, |flags, entry| flags | entry.pseudo_flags);
        let pseudo_keys = indices
            .iter()
            .flat_map(|entry| sheet_pseudo_keys(&entry.sheet))
            .collect();
        let pseudo_chains = indices
            .iter()
            .flat_map(|entry| sheet_pseudo_chains(&entry.sheet))
            .collect();
        let mut resolver = Self {
            media,
            indices,
            font_scope: None,
            markers: Arc::default(),
            layer_orderings: OriginLayerOrderings::default(),
            rule_tree: RuleTree::new(),
            sharing_cache: HashMap::new(),
            invalidation,
            invalidation_map,
            restyle_count: 0,
            property_registry: HashMap::new(),
            pseudo_flags,
            pseudo_keys,
            pseudo_chains,
            animation_time_ms: 0.0,
            pass: 1,
            root_metrics: None,
            font_metrics: None,
        };
        resolver.rebuild_conditional_state();
        resolver
    }

    /// Sets the document timeline time CSS animations sample, in milliseconds
    /// since the time origin.
    ///
    /// Spec: CSS Animations 1 §4.9 and Web Animations 1 §4.4. Non-finite values
    /// are ignored and negative values clamp to the origin, so a host clock that
    /// has not advanced yet samples at `t = 0`. Changing the time drops the
    /// shared styles that sampled the old one: an equal declaration no longer
    /// implies an equal animated style. A descendant's share key names its
    /// parent style, so it follows the parent.
    pub fn set_animation_time_ms(&mut self, ms: f64) {
        if !ms.is_finite() {
            return;
        }
        let ms = ms.max(0.0);
        if ms.total_cmp(&self.animation_time_ms).is_eq() {
            return;
        }
        self.animation_time_ms = ms;
        self.retain_shared(|record| !record.samples_clock());
    }

    /// Sets measured root font metric ratios for root-relative units.
    ///
    /// Changing the metrics drops shared styles computed with the previous
    /// metrics, because equal selectors can now produce different values.
    pub fn set_root_font_metrics(&mut self, metrics: Option<ae_css::values::RootFontMetrics>) {
        if self.root_metrics.as_deref().copied() == metrics {
            return;
        }
        self.root_metrics = metrics.map(Arc::new);
        self.sharing_cache.clear();
    }

    /// Measured root font metric ratios currently supplied to this resolver.
    #[must_use]
    pub fn root_font_metrics(&self) -> Option<ae_css::values::RootFontMetrics> {
        self.root_metrics.as_deref().copied()
    }

    /// Sets the element font metric provider used for `ex`/`cap`/`ch`/`ic`
    /// in `font-size`. Changing the provider drops shared styles computed with
    /// the old metrics.
    pub fn set_font_metrics_provider(&mut self, provider: Option<Arc<dyn FontMetricsProvider>>) {
        let unchanged = match (&self.font_metrics, &provider) {
            (None, None) => true,
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            _ => false,
        };
        if unchanged {
            return;
        }
        self.font_metrics = provider;
        self.sharing_cache.clear();
    }

    /// Element font metric provider currently supplied to this resolver.
    #[must_use]
    pub fn font_metrics_provider(&self) -> Option<&Arc<dyn FontMetricsProvider>> {
        self.font_metrics.as_ref()
    }

    /// Whether a resolver built from `author_sheets` and `media` would resolve
    /// every element exactly as this one does.
    ///
    /// Sheets compare by identity: a changed sheet is a new allocation, and this
    /// resolver keeps its own sheets alive, so an address cannot be reused.
    #[must_use]
    pub fn built_from(&self, author_sheets: &[Arc<Stylesheet>], media: &MediaEnvironment) -> bool {
        self.media == *media
            && self.indices.len() == author_sheets.len() + 1
            && self
                .indices
                .iter()
                .skip(1)
                .zip(author_sheets)
                .all(|(entry, sheet)| {
                    entry.origin == CascadeOrigin::Author && Arc::ptr_eq(&entry.sheet, sheet)
                })
    }

    /// Ends one cascade over a document, before this resolver runs another.
    ///
    /// Shared styles stay for the next cascade, which finds the same ones for
    /// every element whose matched rules, inline text and parent did not change.
    /// Those no recent cascade asked for are dropped, so a document that keeps
    /// changing does not accumulate styles.
    pub fn finish_pass(&mut self) {
        let oldest = self.pass.saturating_sub(RETAINED_PASSES);
        self.retain_shared(|record| record.last_pass > oldest);
        self.pass = self.pass.saturating_add(1);
        if self.rule_tree.len() > MAX_RULE_NODES {
            self.sharing_cache.clear();
            self.rule_tree = RuleTree::new();
        }
    }

    fn retain_shared(&mut self, keep: impl Fn(&SharedStyle) -> bool) {
        self.sharing_cache.retain(|_, bucket| {
            bucket.retain(&keep);
            !bucket.is_empty()
        });
    }

    /// The document timeline time CSS animations sample, in milliseconds.
    #[must_use]
    pub fn animation_time_ms(&self) -> f64 {
        self.animation_time_ms
    }

    /// Adds a user sheet (participates in the user origin) and re-registers its layers in
    /// document order after existing sheets.
    pub fn add_user_sheet(&mut self, sheet: Arc<Stylesheet>) {
        let sheet_ord = u64::try_from(self.indices.len()).unwrap_or(u64::MAX);
        self.pseudo_keys.extend(sheet_pseudo_keys(&sheet));
        self.pseudo_chains.extend(sheet_pseudo_chains(&sheet));
        let compiled = Arc::new(compile_sheet(sheet));
        self.pseudo_flags |= compiled.pseudo_flags;
        self.invalidation = self.invalidation.union(compiled.invalidation);
        self.invalidation_map.union(&compiled.invalidation_map);
        self.indices
            .push(SheetIndex::new(compiled, CascadeOrigin::User, sheet_ord));
        self.rebuild_conditional_state();
    }

    /// Current media environment.
    #[must_use]
    pub fn media(&self) -> &MediaEnvironment {
        &self.media
    }

    /// Replaces the media environment and rebuilds layer order and `@property` state.
    ///
    /// Spec: CSS Cascade Level 5 §6.4.3 — layer order follows the first declaration whose
    /// document-wide conditions are active. A media change can activate or suppress those
    /// declarations, so shared styles computed under the old environment are dropped.
    pub fn set_media(&mut self, media: MediaEnvironment) {
        self.media = media;
        self.rebuild_conditional_state();
    }

    /// Rebuilds per-origin layer order and the conditional `@property` registry.
    ///
    /// `@container` does not suppress layer order: container queries are not document-wide.
    /// `@property` still follows [`conditions_active`], so a container query does not
    /// register a property. `@starting-style` never establishes layer order.
    fn rebuild_conditional_state(&mut self) {
        self.layer_orderings = OriginLayerOrderings::default();
        self.property_registry.clear();
        for entry in &mut self.indices {
            let sheet_ord = u32::try_from(entry.sheet_ord).unwrap_or(u32::MAX);
            let mut layers = entry.sheet.layer_order.clone();
            layers.sort_by_key(|layer| layer.order);
            for layer in &layers {
                if document_conditions_active(&layer.conditions, &self.media) {
                    self.layer_orderings
                        .get_mut(entry.origin)
                        .register(&layer.path, sheet_ord);
                }
            }
            // Spec: CSS Properties and Values API Level 1 §2.3 — later active valid
            // `@property` rules overwrite earlier ones. Inactive conditions are skipped.
            for rule in &entry.sheet.property_rules {
                if conditions_active(&rule.conditions, &self.media)
                    && let Some(reg) = registered_property(rule)
                {
                    self.property_registry.insert(rule.name.clone(), reg);
                }
            }
            let ordering = self.layer_orderings.get(entry.origin);
            let rules = &entry.compiled.sheet.style_rules;
            for (layers, rule) in entry.rule_layers.iter_mut().zip(rules) {
                *layers = ordering.position(&rule.layer_path, sheet_ord);
            }
        }
        self.markers = Arc::new(markers::MarkerScope::collect(self));
        self.sharing_cache.clear();
    }

    /// Stylesheet-wide invalidation analysis across all registered sheets: which elements
    /// may need restyling when an element's attributes/state change or the tree mutates.
    /// Consumers use this to bound restyle scope on DOM mutation instead of invalidating
    /// the whole document unconditionally.
    #[must_use]
    pub fn invalidation_analysis(&self) -> crate::invalidation::InvalidationAnalysis {
        self.invalidation
    }

    /// Selector-derived per-key invalidation sets across all registered sheets.
    #[must_use]
    pub fn invalidation_map(&self) -> &crate::invalidation::InvalidationMap {
        &self.invalidation_map
    }

    /// Total number of element cascades executed via [`Self::resolve_with_ancestors`].
    #[must_use]
    pub fn restyle_count(&self) -> u64 {
        self.restyle_count
    }

    /// Resets [`Self::restyle_count`] to zero before an incremental pass.
    pub fn reset_restyle_count(&mut self) {
        self.restyle_count = 0;
    }

    /// Invalidation directions for a mutation of `element`.
    ///
    /// The directions come from the stylesheet-wide analysis (Selectors 4 §4.5, §13, §14):
    /// `:has()` ancestors, sibling combinators, and end-relative structural pseudos. The
    /// analysis is not per-element, so every mutation of the same kind shares one direction
    /// set; callers walk those directions from `element`. Passing the element keeps the
    /// call site honest about which node mutated.
    #[must_use]
    pub fn restyle_targets<E: Element>(
        &self,
        _element: &E,
        structural: bool,
    ) -> crate::invalidation::InvalidationKind {
        if structural {
            self.invalidation.structural_change
        } else {
            self.invalidation.attribute_change
        }
    }

    /// Resolves the full computed style for `element`, recursing through ancestors for
    /// inheritance. Inline style is read from the element's own `style` attribute so that
    /// ancestor inline declarations (including custom properties) participate correctly.
    #[must_use]
    pub fn resolve<E: Element>(&mut self, element: &E) -> Arc<ComputedStyle> {
        self.resolve_inner(element, None, None)
    }

    /// Resolves one element in flattened tree order. `parent` supplies
    /// inheritance, `host` bounds selector matching in this tree, and
    /// `shadow` contributes inner-context rules if this element has a root.
    ///
    /// Spec: CSS Scoping §3.1–3.2, CSS Cascade 5 §6.1 and §7.2.
    #[must_use]
    pub fn resolve_in_tree<E: Element>(
        &mut self,
        element: &E,
        parent: Option<&Arc<ComputedStyle>>,
        host: Option<&E>,
        shadow: Option<&Self>,
        assignments: &[SlotStyle<'_, E>],
        parts: &[PartStyle<'_, E>],
    ) -> ElementStyles {
        self.resolve_with_ancestors(
            element,
            parent,
            host,
            shadow,
            assignments,
            parts,
            &|candidate| {
                parent
                    .filter(|_| element.query_container_parent().as_ref() == Some(candidate))
                    .cloned()
            },
        )
    }

    /// Spec: CSS Conditional Rules 5 §5.4. The lookup returns snapshots for
    /// already-resolved flat-tree ancestors, including named outer containers.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_with_ancestors<E: Element>(
        &mut self,
        element: &E,
        parent: Option<&Arc<ComputedStyle>>,
        host: Option<&E>,
        shadow: Option<&Self>,
        assignments: &[SlotStyle<'_, E>],
        parts: &[PartStyle<'_, E>],
        lookup: &dyn Fn(&E) -> Option<Arc<ComputedStyle>>,
    ) -> ElementStyles {
        self.restyle_count = self.restyle_count.saturating_add(1);
        let element_bloom = StyleBloom::from_bits(element.ancestor_bloom_bits());
        let style = self.resolve_at_with_bloom(
            element,
            None,
            &[],
            &AncestorStyles { parent, lookup },
            host,
            shadow,
            assignments,
            parts,
            Some(&element_bloom),
        );
        let pseudo_parent = AncestorStyles {
            parent: Some(&style),
            lookup,
        };
        let first_line = ((self.pseudo_flags & PSEUDO_FIRST_LINE != 0)
            || shadow.is_some_and(|tree| tree.pseudo_flags & PSEUDO_FIRST_LINE != 0)
            || assignments
                .iter()
                .any(|slot| slot.resolver.pseudo_flags & PSEUDO_FIRST_LINE != 0)
            || parts
                .iter()
                .any(|part| part.resolver.pseudo_flags & PSEUDO_FIRST_LINE != 0))
        .then(|| {
            self.resolve_at_with_bloom(
                element,
                Some(&FIRST_LINE),
                &[],
                &pseudo_parent,
                host,
                shadow,
                assignments,
                parts,
                Some(&element_bloom),
            )
        })
        .filter(|line| !line.specified.is_empty());
        let first_letter = ((self.pseudo_flags & PSEUDO_FIRST_LETTER != 0)
            || shadow.is_some_and(|tree| tree.pseudo_flags & PSEUDO_FIRST_LETTER != 0)
            || assignments
                .iter()
                .any(|slot| slot.resolver.pseudo_flags & PSEUDO_FIRST_LETTER != 0)
            || parts
                .iter()
                .any(|part| part.resolver.pseudo_flags & PSEUDO_FIRST_LETTER != 0))
        .then(|| {
            self.resolve_at_with_bloom(
                element,
                Some(&FIRST_LETTER),
                &[],
                &pseudo_parent,
                host,
                shadow,
                assignments,
                parts,
                Some(&element_bloom),
            )
        })
        .filter(|letter| !letter.specified.is_empty());
        let mut inner = shadow
            .into_iter()
            .chain(assignments.iter().map(|slot| slot.resolver))
            .chain(parts.iter().map(|part| part.resolver));
        let before = (self.pseudo_flags & PSEUDO_BEFORE != 0)
            || inner
                .clone()
                .any(|tree| tree.pseudo_flags & PSEUDO_BEFORE != 0);
        let after = (self.pseudo_flags & PSEUDO_AFTER != 0)
            || inner.any(|tree| tree.pseudo_flags & PSEUDO_AFTER != 0);
        let content_box = content_pseudo(element).map(|pseudo| {
            self.resolve_at_with_bloom(
                element,
                Some(&pseudo),
                &[],
                &pseudo_parent,
                host,
                shadow,
                assignments,
                parts,
                Some(&element_bloom),
            )
        });
        let chain_present = |key: &str| {
            self.pseudo_chains.contains(key)
                || shadow.is_some_and(|tree| tree.pseudo_chains.contains(key))
                || assignments
                    .iter()
                    .any(|slot| slot.resolver.pseudo_chains.contains(key))
                || parts
                    .iter()
                    .any(|part| part.resolver.pseudo_chains.contains(key))
        };
        let has_before_chain = chain_present("::details-content::before");
        let has_after_chain = chain_present("::details-content::after");
        let mut resolve_content_chain = |chain_present: bool,
                                         final_pseudo: &PseudoElement,
                                         content_box: Option<&Arc<ComputedStyle>>|
         -> Option<Arc<ComputedStyle>> {
            if content_box.is_none() || !chain_present {
                return None;
            }
            let chain = [PseudoElement::DetailsContent, final_pseudo.clone()];
            let chain_parent = AncestorStyles {
                parent: content_box,
                lookup,
            };
            Some(self.resolve_at_with_bloom(
                element,
                Some(final_pseudo),
                &chain,
                &chain_parent,
                host,
                shadow,
                assignments,
                parts,
                Some(&element_bloom),
            ))
        };
        let content_before = resolve_content_chain(has_before_chain, &BEFORE, content_box.as_ref());
        let content_after = resolve_content_chain(has_after_chain, &AFTER, content_box.as_ref());
        let mut resolve_pseudo = |pseudo| {
            let computed = self.resolve_at_with_bloom(
                element,
                Some(pseudo),
                &[],
                &pseudo_parent,
                host,
                shadow,
                assignments,
                parts,
                Some(&element_bloom),
            );
            if computed.specified.is_empty()
                && shadow.is_none()
                && assignments.is_empty()
                && parts.is_empty()
            {
                return (None, None);
            }
            let box_style = crate::computed::generated_textual_content_syntax(&computed)
                .then(|| Arc::clone(&computed));
            (box_style, Some(computed))
        };
        let (before_box, before_cssom) = if before {
            resolve_pseudo(&BEFORE)
        } else {
            (None, None)
        };
        let (after_box, after_cssom) = if after {
            resolve_pseudo(&AFTER)
        } else {
            (None, None)
        };
        let mut other_pseudos = HashMap::new();
        if shadow.is_none() && assignments.is_empty() && parts.is_empty() {
            let keys: Vec<String> = self.pseudo_keys.iter().cloned().collect();
            for key in keys {
                let Some(pseudo) = cssom_pseudo_from_key(&key) else {
                    continue;
                };
                let computed = self.resolve_at_with_bloom(
                    element,
                    Some(&pseudo),
                    &[],
                    &pseudo_parent,
                    host,
                    shadow,
                    assignments,
                    parts,
                    Some(&element_bloom),
                );
                if !computed.specified.is_empty() {
                    other_pseudos.insert(key, computed);
                }
            }
        } else {
            let mut pseudo_keys: HashSet<String> = self.pseudo_keys.clone();
            if let Some(tree) = shadow {
                pseudo_keys.extend(tree.pseudo_keys.iter().cloned());
            }
            pseudo_keys.extend(
                assignments
                    .iter()
                    .flat_map(|slot| slot.resolver.pseudo_keys.iter().cloned()),
            );
            pseudo_keys.extend(
                parts
                    .iter()
                    .flat_map(|part| part.resolver.pseudo_keys.iter().cloned()),
            );
            for key in pseudo_keys {
                let Some(pseudo) = cssom_pseudo_from_key(&key) else {
                    continue;
                };
                let computed = self.resolve_at_with_bloom(
                    element,
                    Some(&pseudo),
                    &[],
                    &pseudo_parent,
                    host,
                    shadow,
                    assignments,
                    parts,
                    Some(&element_bloom),
                );
                if !computed.specified.is_empty() {
                    other_pseudos.insert(key, computed);
                }
            }
        }
        ElementStyles {
            before: before_box,
            after: after_box,
            before_cssom,
            after_cssom,
            first_line,
            first_letter,
            content_box,
            content_before,
            content_after,
            other_pseudos,
            element: style,
        }
    }

    /// Computed style for `element`'s `::first-line`, if a rule sets one.
    ///
    /// The pseudo inherits from `originating` (the element's own computed style),
    /// not from the element's parent. The element's inline style does not apply.
    /// Only properties CSS 2.1 §5.12.1 assigns to `::first-line` are kept.
    /// `None` means no applicable declaration won, so the caller must not invent
    /// a first-line style from inheritance alone.
    #[must_use]
    pub fn resolve_first_line<E: Element>(
        &mut self,
        element: &E,
        originating: &Arc<ComputedStyle>,
    ) -> Option<Arc<ComputedStyle>> {
        if self.pseudo_flags & PSEUDO_FIRST_LINE == 0 {
            return None;
        }
        let style = self.resolve_inner(element, Some(&FIRST_LINE), Some(originating));
        if style.specified.is_empty() {
            None
        } else {
            Some(style)
        }
    }

    /// Computed style for `element`'s `::before`, when `content` is a string.
    ///
    /// The pseudo inherits from `originating`. `None` means no string `content`
    /// won, so the caller must not invent a box. `open-quote` and other
    /// non-string values stay unimplemented.
    #[must_use]
    pub fn resolve_before<E: Element>(
        &mut self,
        element: &E,
        originating: &Arc<ComputedStyle>,
    ) -> Option<Arc<ComputedStyle>> {
        self.resolve_generated(
            element,
            originating,
            &BEFORE,
            self.pseudo_flags & PSEUDO_BEFORE != 0,
        )
    }

    /// Computed style for `element`'s `::after`, when `content` is a string.
    #[must_use]
    pub fn resolve_after<E: Element>(
        &mut self,
        element: &E,
        originating: &Arc<ComputedStyle>,
    ) -> Option<Arc<ComputedStyle>> {
        self.resolve_generated(
            element,
            originating,
            &AFTER,
            self.pseudo_flags & PSEUDO_AFTER != 0,
        )
    }

    fn resolve_generated<E: Element>(
        &mut self,
        element: &E,
        originating: &Arc<ComputedStyle>,
        pseudo: &PseudoElement,
        present: bool,
    ) -> Option<Arc<ComputedStyle>> {
        if !present {
            return None;
        }
        let style = self.resolve_inner(element, Some(pseudo), Some(originating));
        crate::computed::generated_textual_content_syntax(&style).then_some(style)
    }

    /// FNV-1a hash of a byte string; used for share-key components.
    fn fnv(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    fn resolve_inner<E: Element>(
        &mut self,
        element: &E,
        pseudo: Option<&PseudoElement>,
        explicit_parent: Option<&Arc<ComputedStyle>>,
    ) -> Arc<ComputedStyle> {
        // Resolve each ancestor once, outermost first. Keep this walk local to
        // the call so a later DOM mutation never reuses a stale query snapshot.
        let mut chain = Vec::new();
        let mut ancestor = element.query_container_parent();
        while let Some(current) = ancestor {
            if chain.len() >= crate::element::MAX_TREE_DEPTH as usize {
                break;
            }
            ancestor = current.query_container_parent();
            chain.push(current);
        }
        let mut resolved: Vec<(E, Arc<ComputedStyle>)> = Vec::with_capacity(chain.len());
        for current in chain.into_iter().rev() {
            let styles = AncestorStyles {
                parent: resolved.last().map(|(_, style)| style),
                lookup: &|node| {
                    resolved
                        .iter()
                        .rev()
                        .find(|(el, _)| el == node)
                        .map(|(_, style)| Arc::clone(style))
                },
            };
            let style = self.resolve_at(&current, None, &styles, None, None, &[], &[]);
            resolved.push((current, style));
        }
        let styles = AncestorStyles {
            parent: explicit_parent.or_else(|| resolved.last().map(|(_, style)| style)),
            lookup: &|node| {
                resolved
                    .iter()
                    .rev()
                    .find(|(el, _)| el == node)
                    .map(|(_, style)| Arc::clone(style))
            },
        };
        self.resolve_at(element, pseudo, &styles, None, None, &[], &[])
    }

    /// Marker scopes of outward trees indexed by positive part depth minus one.
    ///
    /// A single element has one ancestor tree chain, so each depth identifies at
    /// most one outer resolver. Holes are impossible in a valid forwarding chain
    /// but remain represented so a corrupt internal snapshot cannot silently
    /// re-key a different tree's tree-scoped names.
    fn outward_marker_scopes<'a, E>(
        parts: &[PartStyle<'a, E>],
    ) -> Vec<Option<&'a markers::MarkerScope>> {
        let max_depth = parts.iter().map(|part| part.depth).max().unwrap_or(0);
        let mut scopes = vec![None; max_depth];
        for part in parts {
            if let Some(slot) = part
                .depth
                .checked_sub(1)
                .and_then(|index| scopes.get_mut(index))
                && slot.is_none()
            {
                *slot = Some(part.resolver.markers.as_ref());
            }
        }
        scopes
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_at<E: Element>(
        &mut self,
        element: &E,
        pseudo: Option<&PseudoElement>,
        ancestors: &AncestorStyles<'_, E>,
        host: Option<&E>,
        shadow: Option<&Self>,
        assignments: &[SlotStyle<'_, E>],
        parts: &[PartStyle<'_, E>],
    ) -> Arc<ComputedStyle> {
        self.resolve_at_with_bloom(
            element,
            pseudo,
            &[],
            ancestors,
            host,
            shadow,
            assignments,
            parts,
            None,
        )
    }

    /// Resolves a pseudo-element chain whose last member is `pseudo`, optionally reusing a
    /// precomputed ancestor Bloom filter across an element and its pseudo-elements.
    #[allow(clippy::too_many_arguments)]
    fn resolve_at_with_bloom<E: Element>(
        &mut self,
        element: &E,
        pseudo: Option<&PseudoElement>,
        pseudo_chain: &[PseudoElement],
        ancestors: &AncestorStyles<'_, E>,
        host: Option<&E>,
        shadow: Option<&Self>,
        assignments: &[SlotStyle<'_, E>],
        parts: &[PartStyle<'_, E>],
        bloom: Option<&StyleBloom>,
    ) -> Arc<ComputedStyle> {
        let mut style = self.cascade_at_with_bloom(
            element,
            pseudo,
            pseudo_chain,
            ancestors,
            host,
            shadow,
            assignments,
            parts,
            bloom,
        );
        if pseudo.is_none() {
            markers::list_hints(&mut style, element);
            suppress_unusual_contents(&mut style, element);
        }
        resolve_content_attr(&mut style, element);
        // CSS Display Level 4 §4 (`display-visibility`): `none` forces the
        // element's own computed display to `none`, independent of cascade
        // priority and before blockification or layout box construction.
        if matches!(
            style.get("display-visibility"),
            Some(crate::computed::PropertyValue::Keyword(value)) if value == "none"
        ) {
            Arc::make_mut(&mut style).properties.insert(
                "display",
                crate::computed::PropertyValue::Keyword("none".to_owned()),
            );
        }
        // Spec: MathML Core §2.2 / CSS Display 3 §2.2 — `math` inner display
        // computes to `flow` on pseudo-elements and non-MathML elements.
        if (pseudo.is_some() || element.namespace() != "http://www.w3.org/1998/Math/MathML")
            && let Some(crate::computed::PropertyValue::Keyword(value)) = style.get("display")
        {
            let flow = match value.as_str() {
                "math" | "inline math" => Some("inline"),
                "block math" => Some("block"),
                _ => None,
            };
            if let Some(flow) = flow {
                Arc::make_mut(&mut style).properties.insert(
                    "display",
                    crate::computed::PropertyValue::Keyword(flow.to_owned()),
                );
            }
        }
        // CSS Display 3 §2.5 and §2.7. Blockify the root itself, never
        // its generated pseudos or an unrelated element sharing the rule path.
        if pseudo.is_none()
            && element.is_root()
            && let Some(crate::computed::PropertyValue::Keyword(value)) = style.get("display")
        {
            let block = match value.as_str() {
                "contents" | "inline" | "inline-block" => "block",
                "inline-flex" => "flex",
                "inline-grid" => "grid",
                "inline-table" => "table",
                _ => return style,
            };
            Arc::make_mut(&mut style).properties.insert(
                "display",
                crate::computed::PropertyValue::Keyword(block.to_owned()),
            );
        }
        style
    }
    fn conditions_match<E: Element>(
        &self,
        element: &E,
        rule: &CompiledStyleRule,
        containers: &ResolvedContainers<'_, E>,
    ) -> bool {
        rule.conditions.iter().all(|condition| match condition {
            RuleCondition::Container(query) => containers.matches(element, query),
            other => conditions_active(std::slice::from_ref(other), &self.media),
        })
    }
}
