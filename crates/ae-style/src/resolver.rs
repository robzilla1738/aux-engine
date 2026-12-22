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

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use ae_css::conditional::{ContainerCondition, SupportsCondition};
use ae_css::media::MediaEnvironment;
use ae_css::parser::{ComponentValue, RawDeclaration, parse_declaration_list};
use ae_css::selector::SelectorList;
use ae_css::stylesheet::{CompiledStyleRule, LayerSegment, RuleCondition, ScopeSpec, Stylesheet};
use ae_css::tokenizer::Token;
use ae_css::{PseudoClass, PseudoElement, SimpleSelector};

use crate::bloom::StyleBloom;
use crate::cascade::{
    CascadeInput, CascadeOrigin, CascadedProperty, DeferredShorthand, LAYER_IMPLICIT,
    cascade_declarations, cascade_property_key, deferred_shorthand, expand_shorthands,
};
use crate::computed::{
    ComputedStyle, CustomProperties, CustomPropertyLookup, PropertyMap, compute_value,
    cyclic_custom_properties, initial_value, is_inherited_property, substitute_var,
    tokens_contain_tree_counting,
};
use crate::container::ResolvedContainers;
use crate::element::Element;
use crate::matcher::{
    MatchingContext, RuleIndex, ancestor_mask, compound_mask, matches_complex, matches_part,
    matches_selector_list, matches_slotted,
};
use crate::properties::validate_declaration_value;
use crate::rule_tree::{RuleStep, RuleTree};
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
        validate_declaration_value(name, value)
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

/// Layer segment key in the document-global ordering. Named layers merge across stylesheets
/// (Cascade 5 §6.4.2: layer names are global per origin/context); anonymous layers are
/// distinct per declaration site, so they carry the sheet index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SegmentKey {
    /// Named layer segment.
    Named(String),
    /// Anonymous layer, qualified by sheet ordinal.
    Anonymous(u32, u32),
}

/// Document-global layer tree ordering.
///
/// Spec: CSS Cascade Level 5 §6.4.3 — outer layers sort by first declaration across the
/// document; nested layers group within their parent; each layer's own rules form an implicit
/// sub-layer after its nested layers; unlayered rules form the final implicit outer layer.
#[derive(Debug, Default)]
struct LayerOrdering {
    /// `(parent path, child segment)` → appearance index within that parent. Segments are
    /// only ever compared among siblings of the same parent, so per-parent indices suffice.
    child_index: HashMap<(Vec<SegmentKey>, SegmentKey), u32>,
    /// Next appearance index per parent path.
    next_index: HashMap<Vec<SegmentKey>, u32>,
}

impl LayerOrdering {
    fn keyify(path: &[LayerSegment], sheet: u32) -> Vec<SegmentKey> {
        path.iter()
            .map(|seg| match seg {
                LayerSegment::Named(name) => SegmentKey::Named(name.clone()),
                LayerSegment::Anonymous(id) => SegmentKey::Anonymous(sheet, *id),
            })
            .collect()
    }

    /// Registers a layer path (and implicit parents) in first-appearance order.
    fn register(&mut self, path: &[LayerSegment], sheet: u32) {
        let keys = Self::keyify(path, sheet);
        for depth in 1..=keys.len() {
            let parent: Vec<SegmentKey> = keys[..depth - 1].to_vec();
            let seg = keys[depth - 1].clone();
            if self
                .child_index
                .contains_key(&(parent.clone(), seg.clone()))
            {
                continue;
            }
            let next = self.next_index.get(&parent).copied().unwrap_or(0);
            self.child_index.insert((parent.clone(), seg), next);
            self.next_index.insert(parent, next + 1);
        }
    }

    /// Computes the positional layer segments for a rule path: appearance indices for each
    /// explicit segment plus the trailing implicit-sub-layer marker. Unlayered rules produce
    /// `[LAYER_IMPLICIT]` (the implicit outer layer).
    fn position(&self, path: &[LayerSegment], sheet: u32) -> Vec<u32> {
        if path.is_empty() {
            return vec![LAYER_IMPLICIT];
        }
        let keys = Self::keyify(path, sheet);
        let mut position = Vec::with_capacity(keys.len() + 1);
        for depth in 1..=keys.len() {
            let parent: Vec<SegmentKey> = keys[..depth - 1].to_vec();
            let index = self
                .child_index
                .get(&(parent.clone(), keys[depth - 1].clone()))
                .copied()
                .unwrap_or_else(|| self.next_index.get(&parent).copied().unwrap_or(0));
            position.push(index);
        }
        position.push(LAYER_IMPLICIT);
        position
    }
}

/// Per-origin cascade layer tree orderings (CSS Cascade Level 5 §6.4.2: layer names are
/// scoped per origin).
#[derive(Debug, Default)]
struct OriginLayerOrderings {
    ua: LayerOrdering,
    user: LayerOrdering,
    author: LayerOrdering,
}

impl OriginLayerOrderings {
    fn get(&self, origin: CascadeOrigin) -> &LayerOrdering {
        match origin {
            CascadeOrigin::UserAgent => &self.ua,
            CascadeOrigin::User => &self.user,
            CascadeOrigin::Author => &self.author,
        }
    }

    fn get_mut(&mut self, origin: CascadeOrigin) -> &mut LayerOrdering {
        match origin {
            CascadeOrigin::UserAgent => &mut self.ua,
            CascadeOrigin::User => &mut self.user,
            CascadeOrigin::Author => &mut self.author,
        }
    }
}

/// Style-sharing cache key. Lookup is by hash. A hit is confirmed against the original
/// inline text and the exact specificity/proximity profile, so tokenizer comments cannot
/// collapse two different `style` attributes into one computed style.
///
/// The parent [`Arc`] is stored on the record, not only as an address: holding it stops
/// that address from being reused by a different parent style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShareKey {
    /// Rule-tree path node address (stable: nodes live as long as the resolver).
    path_id: usize,
    /// FNV hash of the original inline text; 0 when the attribute is absent or empty.
    inline_hash: u64,
    /// Parent computed-style Arc address; 0 for the root element.
    parent_id: usize,
    /// Hash of the per-step specificity and proximity profile in path order.
    proximity_hash: u64,
    /// FNV hash of the sampled Web Animations values; 0 when neither is present.
    ///
    /// The samples are cascade inputs (CSS Cascade 5 §6.1): two elements that
    /// differ only in their current animation effect must never share a style.
    samples_hash: u64,
}

/// One confirmed sharing-cache record. Hashes only select the bucket.
#[derive(Debug)]
struct SharedStyle {
    /// Original `style` attribute text.
    inline: String,
    /// Specificity and proximity bytes, in rule-path order.
    profile: Vec<u8>,
    /// Sampled Web Animations marker image at computation time.
    sample_image: Option<String>,
    /// Sampled Web Animations display at computation time.
    sample_display: Option<String>,
    /// Computed style shared by elements with this key.
    style: Arc<ComputedStyle>,
    /// Pins the parent style whose address is `parent_id`.
    parent: Option<Arc<ComputedStyle>>,
    /// Last cascade pass that used this record.
    last_pass: u64,
}

impl SharedStyle {
    /// Whether the document timeline is an input of this style: the same test
    /// that decides whether the cascade samples animations at all.
    fn samples_clock(&self) -> bool {
        self.style.get("animation").is_some() || self.style.get("animation-name").is_some()
    }
}

const RULE_MASK_ELEMENT: u8 = 1 << 0;
const RULE_MASK_BEFORE: u8 = 1 << 1;
const RULE_MASK_AFTER: u8 = 1 << 2;
const RULE_MASK_FIRST_LINE: u8 = 1 << 3;
const RULE_MASK_FIRST_LETTER: u8 = 1 << 4;
const RULE_MASK_OTHER_PSEUDO: u8 = 1 << 5;
const RULE_MASK_ALL: u8 = RULE_MASK_ELEMENT
    | RULE_MASK_BEFORE
    | RULE_MASK_AFTER
    | RULE_MASK_FIRST_LINE
    | RULE_MASK_FIRST_LETTER
    | RULE_MASK_OTHER_PSEUDO;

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

fn preexpand_declarations(declarations: &[RawDeclaration]) -> Vec<PreExpandedInput> {
    let mut out = Vec::new();
    for (declaration_index, source) in declarations.iter().enumerate() {
        let from_all = source.name.eq_ignore_ascii_case("all");
        for declaration in expand_shorthands(std::slice::from_ref(source)) {
            if !validate_declaration_value(&declaration.name, &declaration.value) {
                continue;
            }
            let has_var = crate::properties::contains_var_reference_pub(&declaration.value);
            let deferred = if has_var {
                deferred_shorthand(&declaration.name)
            } else {
                None
            };
            let has_tree_counting = tokens_contain_tree_counting(&declaration.value);
            let static_value = if !from_all
                && deferred.is_none()
                && !has_var
                && !has_tree_counting
                && !declaration.name.starts_with("--")
                && trim_keyword(&declaration.value).is_none()
            {
                let lower = declaration.name.to_ascii_lowercase();
                Some(compute_value(&lower, &declaration.value))
            } else {
                None
            };
            out.push(PreExpandedInput {
                declaration,
                declaration_index,
                css_wide_only: from_all,
                deferred_shorthand: deferred,
                has_tree_counting,
                static_value,
            });
        }
    }
    out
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
            property_registry: HashMap::new(),
            pseudo_flags,
            pseudo_keys,
            pseudo_chains,
            animation_time_ms: 0.0,
            pass: 1,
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
                "display".to_owned(),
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
                    "display".to_owned(),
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
                "display".to_owned(),
                crate::computed::PropertyValue::Keyword(block.to_owned()),
            );
        }
        style
    }

    #[allow(clippy::too_many_arguments)]
    fn cascade_at_with_bloom<E: Element>(
        &mut self,
        element: &E,
        pseudo: Option<&PseudoElement>,
        pseudo_chain: &[PseudoElement],
        ancestors: &AncestorStyles<'_, E>,
        host: Option<&E>,
        shadow: Option<&Self>,
        assignments: &[SlotStyle<'_, E>],
        parts: &[PartStyle<'_, E>],
        shared_bloom: Option<&StyleBloom>,
    ) -> Arc<ComputedStyle> {
        let parent = ancestors.parent;
        let parent_style = parent.cloned();
        let containers = ResolvedContainers {
            lookup: ancestors.lookup,
            originating: pseudo.and(parent).map(|style| (element, style)),
        };
        // Inline declarations: element-attached, author origin. The sharing key keeps the
        // original attribute text; serialization would erase comments inside idents.
        // A pseudo-element does not take the originating element's inline style.
        let inline_text = if pseudo.is_some() {
            String::new()
        } else {
            element.style_attribute().unwrap_or_default()
        };
        let mut inline = if inline_text.is_empty() {
            Vec::new()
        } else {
            parse_declaration_list(&inline_text)
        };

        // CSS Cascade 5 §6.1. The animation sample wins over all normal rules
        // (including the last inline declaration) and loses to every !important.
        // Feed only value tokens into a fixed longhand, never declaration text.
        let sampled = pseudo
            .is_none()
            .then(|| element.animated_list_image())
            .flatten()
            .map(str::to_owned);
        if let Some(image) = sampled.as_deref() {
            inline.push(RawDeclaration {
                name: "list-style-image".to_owned(),
                value: ae_css::parser::parse_component_values_str(image),
                important: false,
            });
        }
        let sampled_display = pseudo
            .is_none()
            .then(|| element.animated_display())
            .flatten()
            .map(str::to_owned);
        if let Some(display) = sampled_display.as_deref() {
            inline.push(RawDeclaration {
                name: "display".to_owned(),
                value: ae_css::parser::parse_component_values_str(display),
                important: false,
            });
        }

        let owned_bloom;
        let bloom = if let Some(bloom) = shared_bloom {
            bloom
        } else {
            owned_bloom = StyleBloom::from_bits(element.ancestor_bloom_bits());
            &owned_bloom
        };

        let can_share =
            sampled.is_none() && shadow.is_none() && assignments.is_empty() && parts.is_empty();
        let mut inputs: Vec<CascadeInput> = Vec::new();
        let mut matched_own: Vec<(
            usize,
            usize,
            ae_css::selector::Specificity,
            Option<u32>,
            u64,
        )> = Vec::new();
        let mut has_rule_tree_counting = false;
        let mut steps: Vec<RuleStep> = Vec::new();
        let mut profile_parts: Vec<u8> = Vec::new();
        // Layer order and namespaces stay local to each tree. Only author
        // rules cross an encapsulation boundary: inward through `::slotted()`,
        // outward through `::part()`, and into a hosted shadow tree.
        let mut contexts = Vec::new();
        for (sheet_idx, entry) in self.indices.iter().enumerate() {
            contexts.push((
                &*self,
                Some(sheet_idx),
                entry,
                host,
                element,
                CascadeBoundary::Own,
                0_isize,
            ));
        }
        // CSS Shadow 1 §5.4. Inside a shadow tree, `:host::part()` is not an
        // outward cascade crossing: the declaration's tree context is still the
        // shadow tree itself. The selector merely round-trips through the host
        // to name a part exposed by that host, so the tree's own resolver needs
        // a second matching interpretation at context depth zero.
        if let Some(originating_host) = host
            && let Some(exposure) = parts.iter().find(|part| {
                part.originating_host == *originating_host && !part.requires_host_selector
            })
        {
            for (sheet_idx, entry) in self.indices.iter().enumerate() {
                contexts.push((
                    &*self,
                    Some(sheet_idx),
                    entry,
                    host,
                    originating_host,
                    CascadeBoundary::Part {
                        element,
                        names: exposure.names,
                        requires_host_selector: true,
                    },
                    0_isize,
                ));
            }
        }
        let mut inner_depth = 0_usize;
        for assigned in assignments {
            inner_depth += 1;
            let depth = isize::try_from(inner_depth).unwrap_or(isize::MAX);
            for entry in assigned
                .resolver
                .indices
                .iter()
                .filter(|entry| entry.origin == CascadeOrigin::Author)
            {
                contexts.push((
                    assigned.resolver,
                    None,
                    entry,
                    Some(&assigned.host),
                    &assigned.slot,
                    CascadeBoundary::Slotted(element),
                    depth,
                ));
            }
        }
        if let Some(tree) = shadow {
            inner_depth += 1;
            let depth = isize::try_from(inner_depth).unwrap_or(isize::MAX);
            for entry in tree
                .indices
                .iter()
                .filter(|entry| entry.origin == CascadeOrigin::Author)
            {
                contexts.push((
                    tree,
                    None,
                    entry,
                    Some(element),
                    element,
                    CascadeBoundary::Own,
                    depth,
                ));
            }
        }
        for part in parts {
            let depth = -isize::try_from(part.depth).unwrap_or(isize::MAX);
            for entry in part
                .resolver
                .indices
                .iter()
                .filter(|entry| entry.origin == CascadeOrigin::Author)
            {
                contexts.push((
                    part.resolver,
                    None,
                    entry,
                    part.boundary_host.as_ref(),
                    &part.originating_host,
                    CascadeBoundary::Part {
                        element,
                        names: part.names,
                        requires_host_selector: part.requires_host_selector,
                    },
                    depth,
                ));
            }
        }
        let wanted_pseudo_mask = match pseudo {
            None => RULE_MASK_ELEMENT,
            Some(PseudoElement::Before) => RULE_MASK_BEFORE,
            Some(PseudoElement::After) => RULE_MASK_AFTER,
            Some(PseudoElement::FirstLine) => RULE_MASK_FIRST_LINE,
            Some(PseudoElement::FirstLetter) => RULE_MASK_FIRST_LETTER,
            Some(_) => RULE_MASK_OTHER_PSEUDO,
        };
        if can_share
            && pseudo_chain.is_empty()
            && pseudo.is_some_and(|p| {
                !matches!(
                    p,
                    PseudoElement::DetailsContent
                        | PseudoElement::Placeholder
                        | PseudoElement::FileSelectorButton
                )
            })
            && !self
                .indices
                .iter()
                .any(|entry| (entry.sheet_pseudo_mask & wanted_pseudo_mask) != 0)
        {
            return Arc::new(ComputedStyle::default());
        }
        let mut candidate_buf = Vec::new();
        for (tree, own_sheet_idx, sheet_entry, matching_host, subject, boundary, context_depth) in
            contexts
        {
            let sheet_ord = sheet_entry.sheet_ord;
            let filter_own_pseudo =
                matches!(boundary, CascadeBoundary::Own) && pseudo_chain.is_empty();
            if filter_own_pseudo && (sheet_entry.sheet_pseudo_mask & wanted_pseudo_mask) == 0 {
                continue;
            }
            let active_index = if filter_own_pseudo {
                match pseudo {
                    None => &sheet_entry.element_index,
                    Some(PseudoElement::Before) => &sheet_entry.pseudo_indices[0],
                    Some(PseudoElement::After) => &sheet_entry.pseudo_indices[1],
                    Some(PseudoElement::FirstLine) => &sheet_entry.pseudo_indices[2],
                    Some(PseudoElement::FirstLetter) => &sheet_entry.pseudo_indices[3],
                    Some(_) => &sheet_entry.pseudo_indices[4],
                }
            } else {
                &sheet_entry.index
            };
            let base_ctx: MatchingContext<'_, E> = MatchingContext {
                scope: None,
                pseudo,
                pseudo_chain,
                namespaces: &sheet_entry.namespaces,
                // Quirks mode folds the case of ids and classes, the filter does not.
                bloom: (matches!(boundary, CascadeBoundary::Own) && !subject.in_quirks_mode())
                    .then_some(bloom),
                host: matching_host,
                default_namespace: sheet_entry.default_namespace.as_deref(),
            };
            active_index.candidates_into(subject, &mut candidate_buf);
            let mut scope_cache: Option<Vec<Option<ScopeCacheEntry<E>>>> = None;
            for &rule_idx in &candidate_buf {
                if filter_own_pseudo
                    && (sheet_entry.rule_pseudo_mask[rule_idx] & wanted_pseudo_mask) == 0
                {
                    continue;
                }
                let Some(rule) = sheet_entry.sheet.style_rules.get(rule_idx) else {
                    continue;
                };
                if !tree.conditions_match(element, rule, &containers) {
                    continue;
                }
                // Try every eligible scope root. Specificity wins, then the closest root
                // whose selector actually matches (CSS Cascade 6 §3.5).
                let Some((specificity, proximity)) = rule_match_cached(
                    rule,
                    sheet_entry,
                    rule_idx,
                    subject,
                    &base_ctx,
                    &boundary,
                    &mut scope_cache,
                ) else {
                    continue;
                };
                steps.push(RuleStep {
                    sheet: u32::try_from(sheet_ord).unwrap_or(u32::MAX),
                    rule: u32::try_from(rule_idx).unwrap_or(u32::MAX),
                });
                // Share-profile: cascade-relevant per-rule inputs (specificity + proximity)
                // must participate in the sharing key — identical matched-rule paths with
                // different specificities or proximities cascade differently.
                profile_parts.extend_from_slice(&specificity.ids.to_le_bytes());
                profile_parts.extend_from_slice(&specificity.classes.to_le_bytes());
                profile_parts.extend_from_slice(&specificity.types.to_le_bytes());
                profile_parts.extend_from_slice(&proximity.unwrap_or(u32::MAX).to_le_bytes());
                let order = (sheet_ord << 32) | u64::from(rule.source_order);
                has_rule_tree_counting |= sheet_entry.rule_has_tree_counting[rule_idx];
                if can_share && let Some(sheet_idx) = own_sheet_idx {
                    matched_own.push((sheet_idx, rule_idx, specificity, proximity, order));
                } else {
                    let layer_position = &sheet_entry.rule_layers[rule_idx];
                    // Declarations are already expanded and grammar-validated per rule on `SheetIndex`.
                    for pre in &sheet_entry.rule_inputs[rule_idx] {
                        inputs.push(CascadeInput {
                            declaration: pre.declaration.clone(),
                            origin: sheet_entry.origin,
                            context_depth,
                            element_attached: false,
                            layer_position: layer_position.clone(),
                            specificity,
                            proximity,
                            order,
                            declaration_index: pre.declaration_index,
                            css_wide_only: pre.css_wide_only,
                            deferred_shorthand: pre.deferred_shorthand,
                            precomputed: pre.static_value.clone(),
                        });
                    }
                }
            }
        }
        // HTML presentational hints: author origin, pre-layer, specificity 0, order 0
        // (WHATWG HTML §15.2 & CSS Cascade 5 §6.1). Loses to every author rule.
        let hints = if pseudo.is_none() {
            presentational::collect_hints(element)
        } else {
            Vec::new()
        };
        let svg_viewbox_auto =
            pseudo.is_none() && presentational::svg_needs_default_viewbox_width(element);
        if svg_viewbox_auto {
            profile_parts.extend_from_slice(b"SV");
        }
        if !hints.is_empty() {
            profile_parts.push(b'H');
            for hint in &hints {
                profile_parts.extend_from_slice(hint.name.as_bytes());
                profile_parts.push(b'=');
                profile_parts.extend_from_slice(
                    ae_css::parser::serialize_component_values(&hint.value).as_bytes(),
                );
                profile_parts.push(b';');
            }
        }
        if pseudo.is_some_and(|p| {
            !matches!(
                p,
                PseudoElement::DetailsContent
                    | PseudoElement::Placeholder
                    | PseudoElement::FileSelectorButton
            )
        }) && pseudo_chain.is_empty()
            && steps.is_empty()
            && inputs.is_empty()
            && hints.is_empty()
        {
            return Arc::new(ComputedStyle::default());
        }

        let has_tree_counting = has_rule_tree_counting
            || hints
                .iter()
                .any(|decl| tokens_contain_tree_counting(&decl.value))
            || inline
                .iter()
                .any(|decl| tokens_contain_tree_counting(&decl.value))
            || parent_style
                .as_ref()
                .is_some_and(|p| p.custom_properties.has_tree_counting());
        let tree_counts = has_tree_counting.then(|| element_sibling_counts(element));
        if let Some((si, sc)) = tree_counts {
            profile_parts.extend_from_slice(&si.to_le_bytes());
            profile_parts.extend_from_slice(&sc.to_le_bytes());
        }

        // A second rule tree has its own sheet ordinals. Its
        // matched path cannot be interned in the outer tree's cache.
        if !can_share {
            if !hints.is_empty() {
                let hint_layer = vec![0];
                append_expanded_inputs(
                    &mut inputs,
                    &hints,
                    &CascadeSlot {
                        origin: CascadeOrigin::Author,
                        context_depth: 0,
                        element_attached: false,
                        layer_position: &hint_layer,
                        specificity: ae_css::selector::Specificity::ZERO,
                        proximity: None,
                        order: 0,
                    },
                );
            }
            if pseudo.is_none() && !inline.is_empty() {
                let inline_layer = vec![LAYER_IMPLICIT];
                append_expanded_inputs(
                    &mut inputs,
                    &inline,
                    &CascadeSlot {
                        origin: CascadeOrigin::Author,
                        context_depth: 0,
                        element_attached: true,
                        layer_position: &inline_layer,
                        specificity: ae_css::selector::Specificity::ZERO,
                        proximity: None,
                        order: u64::MAX,
                    },
                );
            }
            let inner: Vec<_> = assignments
                .iter()
                .map(|slot| slot.resolver.markers.as_ref())
                .chain(shadow.map(|tree| tree.markers.as_ref()))
                .collect();
            let outer = Self::outward_marker_scopes(parts);
            let winners = cascade_declarations(&inputs);
            let mut style = self.compute_style(
                &inputs,
                winners,
                parent,
                &self.property_registry,
                pseudo,
                &inner,
                &outer,
                tree_counts.unwrap_or((1, 1)),
            );
            if svg_viewbox_auto {
                presentational::apply_svg_viewbox_default_width(&mut style);
            }
            return style;
        }

        // Style sharing: intern the matched-rule path and consult the cache before paying
        // for input materialization, cascade, and computation. Equality confirms the original
        // text and profile.
        let path = self.rule_tree.path(&steps);
        let mut inline_hash = if inline_text.is_empty() {
            0
        } else {
            Self::fnv(inline_text.as_bytes())
        };
        // The pseudo is a cascade input. An empty rule path must not share with
        // the originating element's own style.
        if let Some(pseudo) = pseudo {
            inline_hash ^= pseudo_share_salt(pseudo);
        }
        if !pseudo_chain.is_empty() {
            inline_hash ^= Self::fnv(format!("{pseudo_chain:?}").as_bytes());
        }
        let parent_id = parent_style
            .as_ref()
            .map_or(0, |arc| Arc::as_ptr(arc).addr());
        let proximity_hash = Self::fnv(&profile_parts);
        let samples_hash = match (&sampled, &sampled_display) {
            (None, None) => 0,
            (image, display) => Self::fnv(
                format!(
                    "{}\0{}",
                    image.as_deref().unwrap_or(""),
                    display.as_deref().unwrap_or("")
                )
                .as_bytes(),
            ),
        };
        let share_key = ShareKey {
            path_id: std::rc::Rc::as_ptr(&path).addr(),
            inline_hash,
            parent_id,
            proximity_hash,
            samples_hash,
        };
        let pass = self.pass;
        if let Some(hit) = self.sharing_cache.get_mut(&share_key).and_then(|bucket| {
            bucket
                .iter_mut()
                .find(|record| {
                    record.inline == inline_text
                        && record.profile == profile_parts
                        && record.sample_image == sampled
                        && record.sample_display == sampled_display
                        && record
                            .parent
                            .as_ref()
                            .map_or(0, |arc| Arc::as_ptr(arc).addr())
                            == parent_id
                })
                .map(|record| {
                    record.last_pass = pass;
                    Arc::clone(&record.style)
                })
        }) {
            return hit;
        }

        // Cache miss: materialize CascadeInputs from matched own-tree rules, hints, and inline.
        for (sheet_idx, rule_idx, specificity, proximity, order) in matched_own {
            let sheet_entry = &self.indices[sheet_idx];
            let layer_position = &sheet_entry.rule_layers[rule_idx];
            for pre in &sheet_entry.rule_inputs[rule_idx] {
                inputs.push(CascadeInput {
                    declaration: pre.declaration.clone(),
                    origin: sheet_entry.origin,
                    context_depth: 0,
                    element_attached: false,
                    layer_position: layer_position.clone(),
                    specificity,
                    proximity,
                    order,
                    declaration_index: pre.declaration_index,
                    css_wide_only: pre.css_wide_only,
                    deferred_shorthand: pre.deferred_shorthand,
                    precomputed: pre.static_value.clone(),
                });
            }
        }
        if !hints.is_empty() {
            let hint_layer = vec![0];
            append_expanded_inputs(
                &mut inputs,
                &hints,
                &CascadeSlot {
                    origin: CascadeOrigin::Author,
                    context_depth: 0,
                    element_attached: false,
                    layer_position: &hint_layer,
                    specificity: ae_css::selector::Specificity::ZERO,
                    proximity: None,
                    order: 0,
                },
            );
        }
        if pseudo.is_none() && !inline.is_empty() {
            let inline_layer = vec![LAYER_IMPLICIT];
            append_expanded_inputs(
                &mut inputs,
                &inline,
                &CascadeSlot {
                    origin: CascadeOrigin::Author,
                    context_depth: 0,
                    element_attached: true,
                    layer_position: &inline_layer,
                    specificity: ae_css::selector::Specificity::ZERO,
                    proximity: None,
                    order: u64::MAX,
                },
            );
        }

        let winners = cascade_declarations(&inputs);
        let mut style = self.compute_style(
            &inputs,
            winners,
            parent_style.as_ref(),
            &self.property_registry,
            pseudo,
            &[],
            &[],
            tree_counts.unwrap_or((1, 1)),
        );
        if svg_viewbox_auto {
            presentational::apply_svg_viewbox_default_width(&mut style);
        }

        self.sharing_cache
            .entry(share_key)
            .or_default()
            .push(SharedStyle {
                inline: inline_text,
                profile: profile_parts,
                sample_image: sampled,
                sample_display: sampled_display,
                style: Arc::clone(&style),
                parent: parent_style,
                last_pass: pass,
            });
        style
    }

    /// Computes the final style from cascaded winners: custom properties (with substitution
    /// and cyclic handling), cascade-wide keywords, rollback keywords, typed computation,
    /// and inheritance.
    #[allow(clippy::too_many_arguments)]
    fn compute_style(
        &self,
        inputs: &[CascadeInput],
        mut cascaded: Vec<crate::cascade::CascadedProperty>,
        parent_style: Option<&Arc<ComputedStyle>>,
        registry: &HashMap<String, RegisteredProperty>,
        pseudo: Option<&PseudoElement>,
        inner: &[&markers::MarkerScope],
        outer: &[Option<&markers::MarkerScope>],
        tree_counts: (i64, i64),
    ) -> Arc<ComputedStyle> {
        // Pass 1: custom properties. CSS-wide keywords are interpreted at cascaded-value
        // time (CSS Cascade 5 §7.3): they never survive as literal tokens in the computed
        // custom property map.
        let mut own_custom: HashMap<String, Vec<ComponentValue>> = HashMap::new();
        let mut invalidated_custom: Vec<String> = Vec::new();
        let empty_custom = CustomProperties::new();
        let inherited_custom: &CustomProperties =
            parent_style.map_or(&empty_custom, |parent| &parent.custom_properties);
        for winner in &cascaded {
            let name = &winner.input.declaration.name;
            if !name.starts_with("--") {
                continue;
            }
            match resolve_custom_property_with_rollback(
                &winner.input,
                inputs,
                name,
                inherited_custom,
                registry,
            ) {
                CustomPropertyOutcome::Value(tokens) => {
                    own_custom.insert(name.clone(), tokens);
                }
                CustomPropertyOutcome::GuaranteedInvalid => {
                    invalidated_custom.push(name.clone());
                }
            }
        }
        let custom = compute_custom_properties_registered(
            inherited_custom,
            &own_custom,
            &invalidated_custom,
            registry,
        );
        let mut had_invalid_var = false;
        overlay_deferred_shorthands(&mut cascaded, &custom, &mut had_invalid_var);
        crate::cascade::apply_animation_resets(&mut cascaded);
        // Custom properties already ran from the unfiltered winners. Drop longhands
        // `::first-line` does not apply (CSS 2.1 §5.12.1) after shorthand expansion
        // so a deferred `font` or `background` is not discarded by its shorthand name.
        if pseudo == Some(&FIRST_LINE) {
            cascaded.retain(|winner| first_line_longhand(&winner.input.declaration.name));
        } else if pseudo == Some(&FIRST_LETTER) {
            cascaded.retain(|winner| first_letter_longhand(&winner.input.declaration.name));
        }

        // Pass 2: regular longhands. Deferred shorthands have already been expanded
        // against the substituted value, or replaced with `unset` when that value is invalid.
        let mut style = ComputedStyle {
            box_pseudo: match pseudo {
                Some(PseudoElement::Before) => Some(crate::computed::BoxPseudo::Before),
                Some(PseudoElement::After) => Some(crate::computed::BoxPseudo::After),
                Some(PseudoElement::FirstLetter) => Some(crate::computed::BoxPseudo::FirstLetter),
                Some(PseudoElement::DetailsContent) => {
                    Some(crate::computed::BoxPseudo::DetailsContent)
                }
                Some(PseudoElement::Placeholder) => Some(crate::computed::BoxPseudo::Placeholder),
                Some(PseudoElement::FileSelectorButton) => {
                    Some(crate::computed::BoxPseudo::FileSelectorButton)
                }
                _ => None,
            },
            properties: PropertyMap::with_capacity_and_hasher(
                cascaded.len() + parent_style.map_or(0, |parent| parent.properties.len().min(32)),
                ae_base::fast_hash::FastHashState::default(),
            ),
            custom_properties: custom,
            had_invalid_var: false,
            ..ComputedStyle::default()
        };
        let mut effective_winners: Vec<(String, CascadeInput)> = Vec::new();
        for winner in &cascaded {
            if winner.input.declaration.name.starts_with("--") {
                continue;
            }
            let name = winner.input.declaration.name.to_ascii_lowercase();
            if let Some(effective) = Self::resolve_property_with_rollback(
                &mut style,
                &name,
                inputs,
                &winner.input,
                parent_style,
                &mut had_invalid_var,
                (&self.markers, inner, outer),
                tree_counts,
            ) {
                effective_winners.push((name, effective));
            }
        }

        // Spec: CSS Color Level 4 §4.4 — `color: currentcolor` behaves as `color: inherit`.
        if matches!(
            style.properties.get("color"),
            Some(crate::computed::PropertyValue::Keyword(k)) if k == "currentcolor"
        ) {
            style.properties.remove("color");
            Self::inherit_or_initial(&mut style, "color", parent_style, true);
            if style.specified.contains("color") {
                style.color_from_inherit = true;
            }
        }

        // Pass 3: inheritance for inherited properties never declared.
        if let Some(parent) = parent_style {
            for (name, value) in &parent.properties {
                if is_inherited_property(name) && !style.properties.contains_key(name) {
                    if name == "list-style-type" {
                        style.marker_binding.clone_from(&parent.marker_binding);
                    }
                    if let Some(tokens) = parent.cssom_color_tokens.get(name) {
                        style
                            .cssom_color_tokens
                            .insert(name.clone(), tokens.clone());
                    }
                    style.properties.insert(name.clone(), value.clone());
                }
            }
        }
        self.markers
            .animate(&mut style, &cascaded, inner, outer, self.animation_time_ms);
        if !effective_winners.is_empty() {
            project_logical_box_properties(&mut style, &effective_winners);
        }
        // CSS Color 5 §7 and CSS Color Adjustment 1 §3.1. Select the
        // image before inheritance by descendants. Honor the user's
        // preference if the element supports both schemes.
        let dark = if style.specified.contains("color-scheme") {
            style.get("color-scheme").is_some_and(|value| {
                let scheme = value.serialize().to_ascii_lowercase();
                scheme.split_ascii_whitespace().any(|s| s == "dark")
                    && (self.media.prefers_color_scheme.eq_ignore_ascii_case("dark")
                        || !scheme.split_ascii_whitespace().any(|s| s == "light"))
            })
        } else {
            parent_style.is_some_and(|parent| parent.dark_color_scheme)
        };
        style.dark_color_scheme = dark;
        if let Some(crate::computed::PropertyValue::Tokens(values)) = style.get("list-style-image")
            && let Some(image) = ae_css::property::list_style_image(values, dark)
        {
            style.properties.insert(
                "list-style-image".to_owned(),
                crate::computed::PropertyValue::Tokens(vec![image]),
            );
        }
        for (prop, allow_comma_list) in [
            ("background-image", true),
            ("border-image-source", false),
            ("content", false),
        ] {
            if let Some(crate::computed::PropertyValue::Tokens(values)) = style.get(prop)
                && ae_css::property::contains_light_dark_function(values)
                && let Some(resolved) =
                    ae_css::property::resolve_image_light_dark_list(values, dark, allow_comma_list)
            {
                style.properties.insert(
                    prop.to_owned(),
                    crate::computed::PropertyValue::Tokens(resolved),
                );
            }
        }
        // Pass 4: `currentcolor` and `light-dark()` resolution. CSS Color 4 §4.4 + Color 5 §3–§5:
        // `currentcolor` (bare or nested in `color-mix()`, `color-layers()`,
        // `light-dark()`, `contrast-color()`, or relative syntax) resolves against the
        // element's own used `color` at used-value time. Only the `color`
        // property itself (and `light-dark()` expressions without `currentcolor`)
        // freeze here; every `currentcolor`-dependent property stays live so that
        // `inherit` and property inheritance re-resolve it against the inheriting
        // element's own color (WPT `*-currentcolor-*` reftests).
        let inherited = parent_style
            .and_then(|parent| parent.properties.get("color"))
            .and_then(|value| match value {
                crate::computed::PropertyValue::Color(color) => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| ae_css::color::Rgba::from_u8(0, 0, 0, 255));
        if let Some(value) = style.properties.get_mut("color")
            && let crate::computed::PropertyValue::DynamicColor(dynamic) = value
        {
            let resolved = dynamic.resolve(inherited, dark);
            *value = crate::computed::PropertyValue::Color(resolved);
        }
        if let Some(tokens) = style.cssom_color_tokens.get("color") {
            if let [ComponentValue::PreservedToken(Token::Ident(ident))] =
                ae_css::parser::trim_whitespace_slice(tokens)
                && let Some(sys) =
                    ae_css::color::lookup_system_color_for_scheme(&ident.to_ascii_lowercase(), dark)
            {
                style.properties.insert(
                    "color".to_owned(),
                    crate::computed::PropertyValue::Color(sys),
                );
                style.cssom_color_tokens.remove("color");
            } else if ae_css::color::parse_color_from_values(tokens)
                .is_ok_and(|c| c.uses_currentcolor() || c.uses_light_dark())
            {
                let parent_color_tokens =
                    parent_style.and_then(|p| p.cssom_color_tokens.get("color").map(Vec::as_slice));
                if let Some(frozen) = ae_css::color::serialize_cssom_color(
                    tokens,
                    inherited,
                    parent_color_tokens,
                    dark,
                ) {
                    style.cssom_color_tokens.insert(
                        "color".to_owned(),
                        ae_css::parser::parse_component_values_str(&frozen),
                    );
                }
            }
        }
        let own_current = style.current_color();
        let mut resolved_sys_props = Vec::new();
        let mut frozen_light_dark_props = Vec::new();
        for (name, value) in &mut style.properties {
            if name == "color" {
                continue;
            }
            if matches!(value, crate::computed::PropertyValue::Keyword(keyword) if keyword == "currentcolor")
            {
                *value = crate::computed::PropertyValue::DynamicColor(
                    ae_css::color::CssColor::CurrentColor,
                );
            } else if let crate::computed::PropertyValue::DynamicColor(dynamic) = value
                && !dynamic.uses_currentcolor()
            {
                if dynamic.uses_light_dark()
                    && let Some(tokens) = style.cssom_color_tokens.get(name)
                    && let Some(frozen) =
                        ae_css::color::serialize_cssom_color(tokens, own_current, None, dark)
                {
                    frozen_light_dark_props.push((
                        name.clone(),
                        ae_css::parser::parse_component_values_str(&frozen),
                    ));
                }
                *value = crate::computed::PropertyValue::Color(dynamic.resolve(own_current, dark));
            } else if !style.cssom_color_tokens.is_empty()
                && let Some(tokens) = style.cssom_color_tokens.get(name)
                && let [ComponentValue::PreservedToken(Token::Ident(ident))] =
                    ae_css::parser::trim_whitespace_slice(tokens)
                && let Some(sys) =
                    ae_css::color::lookup_system_color_for_scheme(&ident.to_ascii_lowercase(), dark)
            {
                *value = crate::computed::PropertyValue::Color(sys);
                resolved_sys_props.push(name.clone());
            } else if matches!(name.as_str(), "box-shadow" | "text-shadow")
                && let crate::computed::PropertyValue::Tokens(tokens) = value
                && tokens.iter().any(|cv| {
                    matches!(cv, ComponentValue::PreservedToken(Token::Ident(ident))
                        if ae_css::color::lookup_system_color_for_scheme(
                            &ident.to_ascii_lowercase(),
                            dark,
                        )
                        .is_some())
                })
            {
                let mut rewritten = Vec::with_capacity(tokens.len());
                for cv in tokens.iter() {
                    if let ComponentValue::PreservedToken(Token::Ident(ident)) = cv
                        && let Some(sys) = ae_css::color::lookup_system_color_for_scheme(
                            &ident.to_ascii_lowercase(),
                            dark,
                        )
                    {
                        rewritten.extend(ae_css::parser::parse_component_values_str(
                            &ae_css::color::serialize_cssom_rgba(sys),
                        ));
                    } else {
                        rewritten.push(cv.clone());
                    }
                }
                *tokens = rewritten;
            }
        }
        for prop in resolved_sys_props {
            style.cssom_color_tokens.remove(&prop);
        }
        for (prop, tokens) in frozen_light_dark_props {
            style.cssom_color_tokens.insert(prop, tokens);
        }
        style.registered_colors =
            crate::computed::RegisteredColors::compute(&style, registry, dark);
        style.had_invalid_var = had_invalid_var;
        if self.media.width > 0.0 && self.media.height > 0.0 {
            style.viewport_width = Some(self.media.width);
            style.viewport_height = Some(self.media.height);
        }
        self.absolutize_font_size(&mut style, parent_style);
        Arc::new(style)
    }

    /// Spec: CSS Fonts 4 §5 and CSS Values 4 §5.1.2, §6.1.1. Relative and
    /// viewport-percentage font sizes compute once before inheritance. On the
    /// root, rem and rlh refer to initial metrics to avoid a circular dependency.
    fn absolutize_font_size(
        &self,
        style: &mut ComputedStyle,
        parent_style: Option<&Arc<ComputedStyle>>,
    ) {
        use crate::computed::PropertyValue;
        use ae_css::values::{LengthPercentage, LengthUnit};
        let parent_px = parent_style
            .and_then(|parent| parent.font_size_px())
            .unwrap_or(16.0);
        let mut context = Self::font_value_context(parent_px, self.media.width, self.media.height);
        if let Some(parent) = parent_style {
            style.root_font_size_px = parent.root_font_size_px;
            style.root_line_height_px = parent.root_line_height_px;
            context.root_font_size = parent.root_font_size_px.unwrap_or(16.0);
            context.root_line_height = parent.root_line_height_px.unwrap_or(19.2);
        }
        let resolved = match style.properties.get("font-size") {
            Some(PropertyValue::Number(number)) if number.abs() <= f64::EPSILON => Some(0.0),
            Some(PropertyValue::Percentage(percent)) => Some(parent_px * percent / 100.0),
            Some(PropertyValue::LengthPercentage(length)) => match length {
                LengthPercentage::Length(value, unit)
                    if unit.is_element_font_relative()
                        || unit.is_viewport_relative()
                        || *unit == LengthUnit::Rlh
                        || (*unit == LengthUnit::Rem && parent_style.is_none()) =>
                {
                    Some(unit.resolve_px(*value, &context))
                }
                LengthPercentage::Calc(_) => length.resolve(&context),
                _ => None,
            },
            Some(PropertyValue::Keyword(keyword)) if keyword == "smaller" => Some(parent_px / 1.2),
            Some(PropertyValue::Keyword(keyword)) if keyword == "larger" => Some(parent_px * 1.2),
            _ => None,
        };
        if let Some(px) = resolved {
            style.properties.insert(
                "font-size".to_owned(),
                PropertyValue::LengthPercentage(LengthPercentage::Length(
                    px.max(0.0),
                    LengthUnit::Px,
                )),
            );
        }
        if parent_style.is_none() {
            let root = style.font_size_px().unwrap_or(16.0);
            style.root_font_size_px = Some(root);
            context.font_size = root;
            context.root_font_size = root;
            context.percentage_basis = Some(root);
            style.root_line_height_px = Some(match style.get("line-height") {
                Some(PropertyValue::Number(n)) => root * n,
                Some(PropertyValue::Percentage(p)) => root * p / 100.0,
                Some(PropertyValue::LengthPercentage(length)) => {
                    length.resolve(&context).unwrap_or(root * 1.2)
                }
                _ => root * 1.2,
            });
        }
    }

    /// Value context for font-relative, root-relative, and viewport-relative
    /// `font-size` resolution (CSS Values 4 §5.1.1–§5.1.2).
    fn font_value_context(
        parent_px: f64,
        viewport_width: f64,
        viewport_height: f64,
    ) -> ae_css::values::ValueContext {
        ae_css::values::ValueContext {
            viewport_width,
            viewport_height,
            small_viewport_width: viewport_width,
            small_viewport_height: viewport_height,
            large_viewport_width: viewport_width,
            large_viewport_height: viewport_height,
            dynamic_viewport_width: viewport_width,
            dynamic_viewport_height: viewport_height,
            font_size: parent_px,
            root_font_size: 16.0,
            line_height: parent_px * 1.2,
            root_line_height: 19.2,
            percentage_basis: Some(parent_px),
            container_width: None,
            container_height: None,
            is_vertical_writing_mode: false,
        }
    }

    /// Resolves one standard property from its winning cascaded declaration, looping through
    /// arbitrary chains of `revert` and `revert-layer` (including those produced via `var()`).
    ///
    /// Spec: CSS Cascade Level 5 §7.3.4 (`revert`) and §7.3.5 (`revert-layer`).
    #[allow(clippy::too_many_arguments)]
    fn resolve_property_with_rollback(
        style: &mut ComputedStyle,
        name: &str,
        all_inputs: &[CascadeInput],
        winner: &CascadeInput,
        parent_style: Option<&Arc<ComputedStyle>>,
        had_invalid_var: &mut bool,
        scopes: (
            &markers::MarkerScope,
            &[&markers::MarkerScope],
            &[Option<&markers::MarkerScope>],
        ),
        tree_counts: (i64, i64),
    ) -> Option<CascadeInput> {
        // Fast path for precomputed static stylesheet declarations: already
        // grammar-validated and free of var()/env()/tree-counting/CSS-wide keywords.
        if let Some(static_val) = &winner.precomputed {
            style.properties.insert(name.to_owned(), static_val.clone());
            if crate::computed::is_color_property(name) {
                style
                    .cssom_color_tokens
                    .insert(name.to_owned(), winner.declaration.value.clone());
            }
            if name == "list-style-type" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, winner.context_depth)
                    .bind(style);
            } else if name == "font-family" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, winner.context_depth)
                    .bind_font_family(style);
            }
            Self::note_specified(style, name, false);
            return is_box_logical_pair_property(name).then(|| winner.clone());
        }

        let mut current = winner.clone();
        let mut remaining: Option<Vec<CascadeInput>> = None;

        loop {
            let mut resolved_tokens = if trim_keyword(&current.declaration.value).is_some() {
                current.declaration.value.clone()
            } else if let Ok(substituted) =
                substitute_var(&current.declaration.value, &style.custom_properties)
            {
                substituted
            } else {
                *had_invalid_var = true;
                Self::inherit_or_initial(style, name, parent_style, false);
                Self::note_specified(style, name, name == "color");
                return Some(current);
            };
            if tokens_contain_tree_counting(&resolved_tokens) {
                resolved_tokens =
                    substitute_tree_counting(&resolved_tokens, tree_counts.0, tree_counts.1);
            }

            if let Some(keyword) = trim_keyword(&resolved_tokens) {
                match keyword.as_str() {
                    "inherit" => {
                        Self::inherit_or_initial(style, name, parent_style, true);
                        Self::note_specified(style, name, name == "color");
                        return Some(current);
                    }
                    "initial" => {
                        if let Some(value) = initial_value(name) {
                            style.properties.insert(name.to_owned(), value);
                        }
                        Self::note_specified(style, name, false);
                        return Some(current);
                    }
                    "revert" => {
                        let pool = remaining.get_or_insert_with(|| {
                            all_inputs
                                .iter()
                                .filter(|input| {
                                    cascade_property_key(&input.declaration.name) == name
                                })
                                .cloned()
                                .collect()
                        });
                        let excluded_origin = current.origin;
                        pool.retain(|input| keep_for_revert(input, excluded_origin));
                        let winners = cascade_declarations(pool);
                        if let Some(next) = winners.into_iter().next() {
                            current = next.input;
                            continue;
                        }
                        Self::inherit_or_initial(style, name, parent_style, false);
                        return None;
                    }
                    "revert-layer" => {
                        let pool = remaining.get_or_insert_with(|| {
                            all_inputs
                                .iter()
                                .filter(|input| {
                                    cascade_property_key(&input.declaration.name) == name
                                })
                                .cloned()
                                .collect()
                        });
                        let excluded = current.clone();
                        pool.retain(|input| keep_for_revert_layer(input, &excluded));
                        let winners = cascade_declarations(pool);
                        if let Some(next) = winners.into_iter().next() {
                            current = next.input;
                            continue;
                        }
                        Self::inherit_or_initial(style, name, parent_style, false);
                        return None;
                    }
                    "revert-rule" => {
                        let pool = remaining.get_or_insert_with(|| {
                            all_inputs
                                .iter()
                                .filter(|input| {
                                    cascade_property_key(&input.declaration.name) == name
                                })
                                .cloned()
                                .collect()
                        });
                        let excluded = current.clone();
                        pool.retain(|input| crate::cascade::keep_for_revert_rule(input, &excluded));
                        let winners = cascade_declarations(pool);
                        if let Some(next) = winners.into_iter().next() {
                            current = next.input;
                            continue;
                        }
                        Self::inherit_or_initial(style, name, parent_style, false);
                        return None;
                    }
                    // `unset` (Cascade 5 §7.3.2). `trim_keyword` only yields CSS-wide keywords.
                    _ => {
                        Self::inherit_or_initial(style, name, parent_style, false);
                        Self::note_specified(
                            style,
                            name,
                            name == "color" && is_inherited_property(name),
                        );
                        return Some(current);
                    }
                }
            }

            // Spec: CSS Cascade Level 5 §3.3 — longhands expanded from `all` accept only a
            // CSS-wide keyword after substitution. A non-keyword value invalidates every
            // expanded longhand (computed as `unset`), rather than applying to the subset
            // of longhands whose own grammar would accept it.
            if current.css_wide_only || !validate_declaration_value(name, &resolved_tokens) {
                *had_invalid_var = true;
                Self::inherit_or_initial(style, name, parent_style, false);
                Self::note_specified(style, name, name == "color" && is_inherited_property(name));
                return Some(current);
            }
            let value = compute_value(name, &resolved_tokens);
            style.properties.insert(name.to_owned(), value);
            if crate::computed::is_color_property(name) {
                style
                    .cssom_color_tokens
                    .insert(name.to_owned(), resolved_tokens);
            }
            if name == "list-style-type" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, current.context_depth)
                    .bind(style);
            } else if name == "font-family" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, current.context_depth)
                    .bind_font_family(style);
            }
            Self::note_specified(style, name, false);
            return is_box_logical_pair_property(name).then_some(current);
        }
    }

    /// Records a winning declaration. `revert` that falls off the cascade does not call this.
    fn note_specified(style: &mut ComputedStyle, name: &str, color_inherits: bool) {
        style.specified.insert(name.to_owned());
        if name == "color" && color_inherits {
            style.color_from_inherit = true;
        }
    }

    /// Shared inherit/initial defaulting: for `inherit` always inherits; for `unset`/
    /// guaranteed-invalid behavior, inherited properties inherit and others go initial.
    fn inherit_or_initial(
        style: &mut ComputedStyle,
        name: &str,
        parent_style: Option<&Arc<ComputedStyle>>,
        force_inherit: bool,
    ) {
        let inherited = is_inherited_property(name) || force_inherit;
        if inherited
            && let Some(parent) = parent_style
            && let Some(value) = parent.properties.get(name)
        {
            if name == "list-style-type" {
                style.marker_binding.clone_from(&parent.marker_binding);
            }
            if let Some(tokens) = parent.cssom_color_tokens.get(name) {
                style
                    .cssom_color_tokens
                    .insert(name.to_owned(), tokens.clone());
            } else {
                style.cssom_color_tokens.remove(name);
            }
            style.properties.insert(name.to_owned(), value.clone());
            return;
        }
        style.cssom_color_tokens.remove(name);
        if let Some(value) = initial_value(name) {
            style.properties.insert(name.to_owned(), value);
        }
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

fn is_box_logical_pair_property(name: &str) -> bool {
    matches!(
        name,
        "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline-start"
            | "margin-inline-end"
            | "margin-block-start"
            | "margin-block-end"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block-start"
            | "padding-block-end"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset-inline-start"
            | "inset-inline-end"
            | "inset-block-start"
            | "inset-block-end"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
    )
}

fn element_sibling_counts<E: Element>(element: &E) -> (i64, i64) {
    let mut before = 0_i64;
    let mut cur = element.prev_sibling_element();
    while let Some(prev) = cur {
        before = before.saturating_add(1);
        cur = prev.prev_sibling_element();
    }
    let mut after = 0_i64;
    let mut cur = element.next_sibling_element();
    while let Some(next) = cur {
        after = after.saturating_add(1);
        cur = next.next_sibling_element();
    }
    let index = before.saturating_add(1);
    let count = index.saturating_add(after);
    (index, count)
}

#[allow(clippy::cast_precision_loss)]
fn substitute_tree_counting(
    values: &[ComponentValue],
    sibling_index: i64,
    sibling_count: i64,
) -> Vec<ComponentValue> {
    let mut out = Vec::with_capacity(values.len());
    for cv in values {
        match cv {
            ComponentValue::Function { name, value }
                if name.eq_ignore_ascii_case("sibling-index")
                    && ae_css::parser::trim_whitespace_slice(value).is_empty() =>
            {
                out.push(ComponentValue::PreservedToken(Token::Number {
                    value: sibling_index as f64,
                    int_value: Some(sibling_index),
                    has_sign: false,
                }));
            }
            ComponentValue::Function { name, value }
                if name.eq_ignore_ascii_case("sibling-count")
                    && ae_css::parser::trim_whitespace_slice(value).is_empty() =>
            {
                out.push(ComponentValue::PreservedToken(Token::Number {
                    value: sibling_count as f64,
                    int_value: Some(sibling_count),
                    has_sign: false,
                }));
            }
            ComponentValue::Function { name, value } => {
                out.push(ComponentValue::Function {
                    name: name.clone(),
                    value: substitute_tree_counting(value, sibling_index, sibling_count),
                });
            }
            ComponentValue::SimpleBlock { kind, value } => {
                out.push(ComponentValue::SimpleBlock {
                    kind: *kind,
                    value: substitute_tree_counting(value, sibling_index, sibling_count),
                });
            }
            ComponentValue::PreservedToken(_) => out.push(cv.clone()),
        }
    }
    out
}

/// Spec: CSS Logical Properties and Values Level 1 §4.1–§4.4, CSS Writing Modes Level 4 §6.4 & §7.2.
/// The element's own computed flow maps every logical box longhand (`margin-*`, `padding-*`,
/// `inset-*`, and `*-size`) onto its paired physical longhand so both names share the computed
/// value of whichever declaration won the cascade.
pub(crate) fn project_logical_box_properties(
    style: &mut ComputedStyle,
    winners: &[(String, CascadeInput)],
) {
    use crate::logical::{Flow, LogicalAxis, LogicalEdge, LogicalLonghand, SizeBound};

    const ALL_LOGICAL_LONGHANDS: [LogicalLonghand; 18] = [
        LogicalLonghand::Margin(LogicalEdge::InlineStart),
        LogicalLonghand::Margin(LogicalEdge::InlineEnd),
        LogicalLonghand::Margin(LogicalEdge::BlockStart),
        LogicalLonghand::Margin(LogicalEdge::BlockEnd),
        LogicalLonghand::Padding(LogicalEdge::InlineStart),
        LogicalLonghand::Padding(LogicalEdge::InlineEnd),
        LogicalLonghand::Padding(LogicalEdge::BlockStart),
        LogicalLonghand::Padding(LogicalEdge::BlockEnd),
        LogicalLonghand::Inset(LogicalEdge::InlineStart),
        LogicalLonghand::Inset(LogicalEdge::InlineEnd),
        LogicalLonghand::Inset(LogicalEdge::BlockStart),
        LogicalLonghand::Inset(LogicalEdge::BlockEnd),
        LogicalLonghand::Size {
            axis: LogicalAxis::Inline,
            bound: SizeBound::Preferred,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Block,
            bound: SizeBound::Preferred,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Inline,
            bound: SizeBound::Minimum,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Block,
            bound: SizeBound::Minimum,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Inline,
            bound: SizeBound::Maximum,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Block,
            bound: SizeBound::Maximum,
        },
    ];

    let flow = Flow::from_style(style);
    for longhand in ALL_LOGICAL_LONGHANDS {
        let logical = longhand.name();
        let physical = longhand.physical(flow).name();
        let logical_source = winners
            .iter()
            .find(|(name, _)| name == logical)
            .map(|(_, input)| input);
        let physical_source = winners
            .iter()
            .find(|(name, _)| name == physical)
            .map(|(_, input)| input);
        let (winner, alias) = match (logical_source, physical_source) {
            (Some(l), Some(p)) => {
                if p.compare_precedence(l).is_gt() {
                    (physical, logical)
                } else {
                    (logical, physical)
                }
            }
            (Some(_), None) => (logical, physical),
            (None, Some(_)) => (physical, logical),
            (None, None) => continue,
        };
        if let Some(value) = style.get(winner).cloned() {
            style.properties.insert(alias.to_owned(), value);
        } else {
            style.properties.remove(alias);
        }
    }
}

/// Properties that apply to `::first-line` (CSS 2.1 §5.12.1 and CSS Pseudo-Elements).
fn first_line_longhand(name: &str) -> bool {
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
fn first_letter_longhand(name: &str) -> bool {
    if first_line_longhand(name) {
        return true;
    }
    let name = name.to_ascii_lowercase();
    name.starts_with("margin-")
        || name.starts_with("padding-")
        || name.starts_with("border-")
        || matches!(
            name.as_str(),
            "float" | "margin" | "padding" | "border" | "opacity"
        )
}

fn sheet_selects_pseudo(sheet: &Stylesheet, pseudo: &PseudoElement) -> bool {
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
fn cssom_pseudo_from_key(key: &str) -> Option<PseudoElement> {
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
fn sheet_pseudo_keys(sheet: &Stylesheet) -> HashSet<String> {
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
fn sheet_pseudo_chains(sheet: &Stylesheet) -> HashSet<String> {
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
fn content_pseudo<E: Element>(element: &E) -> Option<PseudoElement> {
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
fn pseudo_share_salt(pseudo: &PseudoElement) -> u64 {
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

/// Cascade metadata shared by every longhand expanded from one declaration.
struct CascadeSlot<'a> {
    origin: CascadeOrigin,
    context_depth: isize,
    element_attached: bool,
    layer_position: &'a [u32],
    specificity: ae_css::selector::Specificity,
    proximity: Option<u32>,
    order: u64,
}

/// Expands shorthands and appends the declarations that survive grammar validation.
///
/// `all` is flagged [`CascadeInput::css_wide_only`] so a later `var()` substitution that
/// is not a CSS-wide keyword invalidates every expanded longhand (Cascade 5 §3.3).
fn append_expanded_inputs(
    inputs: &mut Vec<CascadeInput>,
    declarations: &[RawDeclaration],
    slot: &CascadeSlot<'_>,
) {
    for (declaration_index, source) in declarations.iter().enumerate() {
        let from_all = source.name.eq_ignore_ascii_case("all");
        for declaration in expand_shorthands(std::slice::from_ref(source)) {
            if !validate_declaration_value(&declaration.name, &declaration.value) {
                continue;
            }
            let deferred = if crate::properties::contains_var_reference_pub(&declaration.value) {
                deferred_shorthand(&declaration.name)
            } else {
                None
            };
            inputs.push(CascadeInput {
                declaration,
                origin: slot.origin,
                context_depth: slot.context_depth,
                element_attached: slot.element_attached,
                layer_position: slot.layer_position.to_vec(),
                specificity: slot.specificity,
                proximity: slot.proximity,
                order: slot.order,
                declaration_index,
                css_wide_only: from_all,
                deferred_shorthand: deferred,
                precomputed: None,
            });
        }
    }
}

/// Substitutes pending shorthands and writes one longhand winner per component.
///
/// An invalid substituted value becomes `unset` on every longhand the shorthand affects,
/// with the shorthand's cascade metadata, so an earlier longhand is not revived.
fn overlay_deferred_shorthands(
    winners: &mut Vec<CascadedProperty>,
    custom: &CustomProperties,
    had_invalid_var: &mut bool,
) {
    let pending: Vec<CascadeInput> = winners
        .iter()
        .filter(|winner| winner.input.deferred_shorthand.is_some())
        .map(|winner| winner.input.clone())
        .collect();
    if pending.is_empty() {
        return;
    }
    winners.retain(|winner| winner.input.deferred_shorthand.is_none());
    for input in pending {
        let Some(kind) = input.deferred_shorthand else {
            continue;
        };
        let longhands = kind.longhands();
        let expanded = substituted_shorthand(&input, custom)
            .map(|declaration| expand_shorthands(std::slice::from_ref(&declaration)))
            .filter(|declarations| shorthand_expansion_is_atomic(declarations));
        if let Some(declarations) = expanded {
            for declaration in declarations {
                let mut next = input.clone();
                next.declaration = declaration;
                next.deferred_shorthand = None;
                next.css_wide_only = false;
                next.precomputed = None;
                upsert_cascaded(winners, next);
            }
            continue;
        }
        *had_invalid_var = true;
        for name in longhands {
            upsert_cascaded(winners, deferred_unset(&input, name));
        }
    }
}

fn substituted_shorthand(
    input: &CascadeInput,
    custom: &CustomProperties,
) -> Option<RawDeclaration> {
    let value = if trim_keyword(&input.declaration.value).is_some() {
        input.declaration.value.clone()
    } else {
        substitute_var(&input.declaration.value, custom).ok()?
    };
    Some(RawDeclaration {
        name: input.declaration.name.clone(),
        value,
        important: input.declaration.important,
    })
}

fn shorthand_expansion_is_atomic(declarations: &[RawDeclaration]) -> bool {
    !declarations.is_empty()
        && declarations.iter().all(|declaration| {
            deferred_shorthand(&declaration.name).is_none()
                && validate_declaration_value(&declaration.name, &declaration.value)
        })
}

fn deferred_unset(input: &CascadeInput, name: &str) -> CascadeInput {
    let mut next = input.clone();
    next.declaration = RawDeclaration {
        name: name.to_owned(),
        value: vec![ComponentValue::PreservedToken(Token::Ident(
            "unset".to_owned(),
        ))],
        important: input.declaration.important,
    };
    next.deferred_shorthand = None;
    next.css_wide_only = false;
    next.precomputed = None;
    next
}

fn upsert_cascaded(winners: &mut Vec<CascadedProperty>, input: CascadeInput) {
    let name = cascade_property_key(&input.declaration.name);
    if let Some(existing) = winners
        .iter_mut()
        .find(|winner| cascade_property_key(&winner.input.declaration.name) == name)
    {
        if input.compare_precedence(&existing.input) != std::cmp::Ordering::Less {
            existing.input = input;
        }
        return;
    }
    winners.push(CascadedProperty { input });
}

/// Container condition subset evaluable without layout: pure style queries are still
/// container-dependent, so only boolean combinations of nothing qualify. Returns true only
/// for tautologies (currently: never, except empty-general-enclosed nests that are true).
fn container_trivially_true(condition: &ContainerCondition) -> bool {
    match condition {
        ContainerCondition::Not(inner) => !container_trivially_true(inner),
        ContainerCondition::And(parts) => parts.iter().all(container_trivially_true),
        ContainerCondition::Or(parts) => parts.iter().any(container_trivially_true),
        // Size/style/scroll-state queries all depend on container geometry or computed style
        // of an ancestor container: without a layout oracle they evaluate false, matching
        // the no-eligible-container behavior of CSS Contain 3 §4.2.
        ContainerCondition::Size(_)
        | ContainerCondition::Style(_)
        | ContainerCondition::ScrollState(_)
        | ContainerCondition::GeneralEnclosed => false,
    }
}

fn eval_supports_with(condition: &SupportsCondition, evaluator: &impl SupportsEvaluator) -> bool {
    match condition {
        SupportsCondition::Not(inner) => !eval_supports_with(inner, evaluator),
        SupportsCondition::And(parts) => parts.iter().all(|c| eval_supports_with(c, evaluator)),
        SupportsCondition::Or(parts) => parts.iter().any(|c| eval_supports_with(c, evaluator)),
        SupportsCondition::Declaration(decl) => {
            if decl.name.starts_with("--") {
                decl.name.len() > 2
            } else {
                evaluator.supports_declaration(&decl.name.to_ascii_lowercase(), &decl.value)
            }
        }
        SupportsCondition::Selector(list) => {
            // CSS Conditional 5 §2.2: true only when every feature used by the selector is
            // actually implemented — parsing alone must not overstate support.
            crate::matcher::selector_list_is_supported(list)
        }
        SupportsCondition::FontTech(tech) => evaluator.supports_font_tech(tech),
        SupportsCondition::FontFormat(format) => evaluator.supports_font_format(format),
        SupportsCondition::AtRule(name) => evaluator.supports_at_rule(name),
        SupportsCondition::GeneralEnclosed => false,
    }
}

/// Evaluates `CSS.supports(conditionText)` against [`DefaultSupportsEvaluator`].
///
/// Spec: CSS Conditional Rules Level 3 §7.1 (`CSS.supports(conditionText)`).
#[must_use]
pub fn supports_condition_text(condition_text: &str) -> bool {
    let tokens = ae_css::parser::parse_component_values_str(condition_text);
    if let Ok(condition) = ae_css::conditional::parse_supports_condition(&tokens) {
        return eval_supports_with(&condition, &DefaultSupportsEvaluator);
    }
    // CSS Conditional Rules Level 3 §7.1: single-argument `CSS.supports(conditionText)`
    // also accepts an unparenthesized declaration (`property: value`) by wrapping in `(...)`.
    let wrapped = [ComponentValue::SimpleBlock {
        kind: ae_css::parser::BlockKind::Paren,
        value: tokens,
    }];
    ae_css::conditional::parse_supports_condition(&wrapped)
        .is_ok_and(|condition| eval_supports_with(&condition, &DefaultSupportsEvaluator))
}

/// Evaluates `CSS.supports(property, value)` against [`DefaultSupportsEvaluator`].
///
/// Spec: CSS Conditional Rules Level 3 §7.1 (`CSS.supports(property, value)`).
#[must_use]
pub fn supports_declaration_text(property: &str, value_text: &str) -> bool {
    let prop_tokens = ae_css::parser::parse_component_values_str(property);
    let [ComponentValue::PreservedToken(Token::Ident(ident))] = prop_tokens.as_slice() else {
        return false;
    };
    let source = format!("{ident}: {value_text}");
    let parsed = parse_declaration_list(&source);
    if parsed.len() != 1 {
        return false;
    }
    let decl = &parsed[0];
    if ident.starts_with("--") {
        ident.len() > 2 && decl.name == *ident
    } else {
        let lower = ident.to_ascii_lowercase();
        decl.name.eq_ignore_ascii_case(&lower)
            && DefaultSupportsEvaluator.supports_declaration(&lower, &decl.value)
    }
}

/// Whether a list of rule conditions matches with no layout oracle.
///
/// `@container` is false here. Element rule application reads the query container layout
/// recorded on an ancestor. `@property` registration still uses this check, so a container
/// query does not register a custom property. Layer order uses [`document_conditions_active`].
fn conditions_active(conditions: &[RuleCondition], media: &MediaEnvironment) -> bool {
    for condition in conditions {
        match condition {
            RuleCondition::Media(list) => {
                if !list.matches(media) {
                    return false;
                }
            }
            RuleCondition::Supports(condition) => {
                let evaluator = DefaultSupportsEvaluator;
                if !eval_supports_with(condition, &evaluator) {
                    return false;
                }
            }
            RuleCondition::Container(query) => {
                if !container_trivially_true(&query.condition) {
                    return false;
                }
            }
            RuleCondition::StartingStyle => return false,
        }
    }
    true
}

/// Conditions that establish document-wide layer order.
///
/// Spec: CSS Cascade Level 5 §6.4.3 — `@media` and `@supports` are document-wide. A first
/// `@layer` inside `@container` still claims its position when the query matches no element.
/// `@starting-style` is not a document-wide condition.
fn document_conditions_active(conditions: &[RuleCondition], media: &MediaEnvironment) -> bool {
    for condition in conditions {
        match condition {
            RuleCondition::Media(list) => {
                if !list.matches(media) {
                    return false;
                }
            }
            RuleCondition::Supports(condition) => {
                let evaluator = DefaultSupportsEvaluator;
                if !eval_supports_with(condition, &evaluator) {
                    return false;
                }
            }
            RuleCondition::Container(_) => {}
            RuleCondition::StartingStyle => return false,
        }
    }
    true
}

/// Derives the effective custom-property registration from a parsed `@property` rule
/// (CSS Properties & Values API 1 §2.3). Non-universal syntax (`syntax != "*"`) requires a
/// valid `initial-value` matching the syntax; invalid `@property` rules are ignored.
fn registered_property(rule: &ae_css::stylesheet::PropertyRule) -> Option<RegisteredProperty> {
    let syntax = rule.syntax.trim();
    // Spec: CSS Properties and Values API Level 1 §5.4 — an unparsable syntax string makes
    // the whole registration invalid, even when the initial value would match one branch.
    if !registered_syntax_is_supported(syntax) {
        return None;
    }
    if syntax == "*" {
        return Some(RegisteredProperty {
            syntax: rule.syntax.clone(),
            inherits: rule.inherits,
            initial_value: rule.initial_value.clone(),
        });
    }
    let initial = rule
        .initial_value
        .as_ref()
        .filter(|tokens| validate_registered_syntax(syntax, tokens))?;
    Some(RegisteredProperty {
        syntax: rule.syntax.clone(),
        inherits: rule.inherits,
        initial_value: Some(canonicalize_registered_tokens(syntax, initial)),
    })
}

/// Canonicalizes a validated registered custom-property value at computed-value time.
///
/// Spec: CSS Properties and Values API Level 1 §2.4 & CSS Values 4 §5 — a
/// registered `<length>` or `<length-percentage>` value whose unitless `0`
/// matched as a length computes to `0px`, so substituting it into `calc()`
/// (for example `calc(8px + var(--offset) / 4)`) preserves length typing.
#[allow(clippy::float_cmp)]
fn canonicalize_registered_tokens(syntax: &str, tokens: &[ComponentValue]) -> Vec<ComponentValue> {
    let syntax = syntax.trim();
    if syntax == "*" {
        return tokens.to_vec();
    }
    let trimmed = ae_css::parser::trim_whitespace_slice(tokens);
    let Some(branch) = syntax
        .split('|')
        .map(str::trim)
        .find(|branch| syntax_branch_matches(branch, trimmed))
    else {
        return tokens.to_vec();
    };
    let Some((core, multiplier)) = split_syntax_branch(branch) else {
        return tokens.to_vec();
    };
    let is_length = matches!(data_type_name(core), Some("length" | "length-percentage"));
    if !is_length {
        return tokens.to_vec();
    }
    let zero_px = || {
        ComponentValue::PreservedToken(Token::Dimension {
            value: 0.0,
            int_value: Some(0),
            has_sign: false,
            unit: "px".to_owned(),
        })
    };
    let is_unitless_zero = |slice: &[ComponentValue]| {
        matches!(
            slice,
            [ComponentValue::PreservedToken(Token::Number { value, .. })] if *value == 0.0
        )
    };
    match multiplier {
        SyntaxMultiplier::Single => {
            if is_unitless_zero(trimmed) {
                vec![zero_px()]
            } else {
                tokens.to_vec()
            }
        }
        SyntaxMultiplier::Space => {
            let groups = crate::cascade::whitespace_groups(trimmed);
            let mut out = Vec::with_capacity(trimmed.len());
            for (idx, group) in groups.iter().enumerate() {
                if idx > 0 {
                    out.push(ComponentValue::PreservedToken(Token::Whitespace));
                }
                if is_unitless_zero(group) {
                    out.push(zero_px());
                } else {
                    out.extend(group.iter().cloned());
                }
            }
            out
        }
        SyntaxMultiplier::Comma => {
            let parts = ae_css::parser::split_top_level_commas(trimmed);
            let mut out = Vec::with_capacity(trimmed.len());
            for (idx, part) in parts.iter().enumerate() {
                if idx > 0 {
                    out.push(ComponentValue::PreservedToken(Token::Comma));
                }
                let part = ae_css::parser::trim_whitespace_slice(part);
                if is_unitless_zero(part) {
                    out.push(zero_px());
                } else {
                    out.extend(part.iter().cloned());
                }
            }
            out
        }
    }
}

/// Whether `syntax` is a universal definition or a list of supported components.
///
/// Spec: CSS Properties and Values API Level 1 §5.1–§5.4. Bracketed numeric ranges are
/// CSS value-definition notation, not `@property` syntax, so they fail here. `*` cannot
/// be combined or multiplied. `<image>`, `<transform-function>`, and `<transform-list>`
/// are unsupported until those values can be parsed, so a registration using them is invalid.
fn registered_syntax_is_supported(syntax: &str) -> bool {
    let syntax = syntax.trim();
    if syntax.is_empty() {
        return false;
    }
    if syntax == "*" {
        return true;
    }
    syntax
        .split('|')
        .all(|branch| syntax_branch_is_supported(branch.trim()))
}

fn syntax_branch_is_supported(branch: &str) -> bool {
    split_syntax_branch(branch).is_some_and(|(core, _)| syntax_component_is_supported(core))
}

/// Validates a token stream against a registered `@property` syntax descriptor.
///
/// Spec: CSS Properties and Values API Level 1 §2.4 and §5. Callers must pass a syntax
/// string that [`registered_syntax_is_supported`] already accepted.
fn validate_registered_syntax(syntax: &str, tokens: &[ComponentValue]) -> bool {
    let syntax = syntax.trim();
    if syntax == "*" {
        return true;
    }
    let trimmed = ae_css::parser::trim_whitespace_slice(tokens);
    if trimmed.is_empty() {
        return false;
    }
    syntax
        .split('|')
        .any(|branch| syntax_branch_matches(branch.trim(), trimmed))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyntaxMultiplier {
    Single,
    Space,
    Comma,
}

/// Splits a syntax component from an immediate `+` or `#` multiplier.
///
/// Spec: CSS Properties and Values API Level 1 §5.2 — the multiplier must follow the
/// component with no intervening whitespace. A space before `+`/`#` is not a multiplier
/// and is not a valid component name either.
fn split_syntax_branch(branch: &str) -> Option<(&str, SyntaxMultiplier)> {
    let branch = branch.trim();
    if branch.is_empty() {
        return None;
    }
    if let Some(stripped) = branch.strip_suffix('+') {
        if stripped.is_empty() || stripped.ends_with(char::is_whitespace) {
            return None;
        }
        return Some((stripped, SyntaxMultiplier::Space));
    }
    if let Some(stripped) = branch.strip_suffix('#') {
        if stripped.is_empty() || stripped.ends_with(char::is_whitespace) {
            return None;
        }
        return Some((stripped, SyntaxMultiplier::Comma));
    }
    Some((branch, SyntaxMultiplier::Single))
}

fn syntax_branch_matches(branch: &str, tokens: &[ComponentValue]) -> bool {
    let Some((core, multiplier)) = split_syntax_branch(branch) else {
        return false;
    };
    match multiplier {
        SyntaxMultiplier::Single => syntax_component_matches(core, tokens),
        SyntaxMultiplier::Space => {
            let groups = crate::cascade::whitespace_groups(tokens);
            !groups.is_empty()
                && groups
                    .iter()
                    .all(|group| syntax_component_matches(core, group))
        }
        SyntaxMultiplier::Comma => {
            let parts = ae_css::parser::split_top_level_commas(tokens);
            !parts.is_empty()
                && parts.iter().all(|part| {
                    let part = ae_css::parser::trim_whitespace_slice(part);
                    !part.is_empty() && syntax_component_matches(core, part)
                })
        }
    }
}

fn syntax_component_is_supported(core: &str) -> bool {
    if let Some(type_name) = data_type_name(core) {
        return matches!(
            type_name,
            "length"
                | "number"
                | "percentage"
                | "length-percentage"
                | "string"
                | "color"
                | "url"
                | "integer"
                | "angle"
                | "time"
                | "resolution"
                | "custom-ident"
        );
    }
    is_syntax_literal(core)
}

fn syntax_component_matches(core: &str, tokens: &[ComponentValue]) -> bool {
    if let Some(type_name) = data_type_name(core) {
        return match type_name {
            "color" => ae_css::color::parse_color_from_values(tokens).is_ok(),
            "length" => ae_css::values::parse_length(tokens).is_ok(),
            "length-percentage" => ae_css::values::LengthPercentage::parse(tokens).is_ok(),
            "number" => is_number_token(tokens),
            "integer" => is_integer_token(tokens),
            "percentage" => is_percentage_value(tokens),
            "angle" => ae_css::values::parse_angle(tokens).is_ok(),
            "time" => ae_css::values::parse_time(tokens).is_ok(),
            "resolution" => ae_css::values::parse_resolution(tokens).is_ok(),
            "custom-ident" => is_custom_ident(tokens),
            "string" => {
                matches!(tokens, [ComponentValue::PreservedToken(Token::String(_))])
            }
            "url" => is_url_value(tokens),
            _ => false,
        };
    }
    // Keyword literals are compared codepoint-wise (Properties and Values API §5.1).
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Ident(ident))] if ident == core
    )
}

fn data_type_name(core: &str) -> Option<&str> {
    let inner = core.strip_prefix('<')?.strip_suffix('>')?;
    (!inner.is_empty() && !inner.contains(['<', '>', ' ', '\t'])).then_some(inner)
}

fn is_syntax_literal(core: &str) -> bool {
    !core.is_empty()
        && !core.contains(char::is_whitespace)
        && core
            .chars()
            .next()
            .is_some_and(|ch| ch == '_' || ch == '-' || ch.is_ascii_alphabetic())
        && core
            .chars()
            .all(|ch| ch == '_' || ch == '-' || ch.is_ascii_alphanumeric())
        && !is_css_wide_keyword_ident(core)
}

fn is_css_wide_keyword_ident(ident: &str) -> bool {
    matches!(
        ident.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

fn is_number_token(tokens: &[ComponentValue]) -> bool {
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Number { .. })]
    )
}

fn is_integer_token(tokens: &[ComponentValue]) -> bool {
    // CSS Syntax §4.3.2: `<integer>` is a number token with the integer flag, not `1.0`.
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Number {
            int_value: Some(_),
            ..
        })]
    )
}

fn is_percentage_value(tokens: &[ComponentValue]) -> bool {
    match ae_css::values::LengthPercentage::parse(tokens) {
        Ok(ae_css::values::LengthPercentage::Percentage(_)) => true,
        Ok(ae_css::values::LengthPercentage::Calc(expr)) => {
            matches!(expr.calc_type(), Ok(ae_css::values::CalcType::Percentage))
        }
        _ => false,
    }
}

/// Spec: CSS Display 3 Appendix B.1. These HTML elements cannot expose
/// their fallback children through unboxing. Resolve after rule sharing so
/// an ordinary sibling with the same declarations still projects children.
fn suppress_unusual_contents(style: &mut Arc<ComputedStyle>, element: &impl Element) {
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
fn resolve_content_attr(style: &mut Arc<ComputedStyle>, element: &impl Element) {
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

fn is_custom_ident(tokens: &[ComponentValue]) -> bool {
    // Spec: CSS Values Level 4 §4.2 — `<custom-ident>` excludes CSS-wide keywords.
    match tokens {
        [ComponentValue::PreservedToken(Token::Ident(ident))] => !is_css_wide_keyword_ident(ident),
        _ => false,
    }
}

fn is_url_value(tokens: &[ComponentValue]) -> bool {
    match tokens {
        [ComponentValue::PreservedToken(Token::Url(_))] => true,
        [ComponentValue::Function { name, .. }] => name.eq_ignore_ascii_case("url"),
        _ => false,
    }
}

/// Per-element cached evaluation of one unique `@scope` chain in a stylesheet.
enum ScopeCacheEntry<E> {
    /// Closest valid scoping-root proximity (or `None` when out of scope).
    Closest(Option<u32>),
    /// All valid innermost `(root, proximity)` pairs in ascending proximity order.
    AllRoots(Vec<(E, u32)>),
}

/// Specificity of the best selector, and proximity when the rule is scoped,
/// reusing per-element `@scope` evaluations across rules in the same scope block.
///
/// Spec: CSS Cascade Level 6 §3.5 — among matching `(selector, root)` pairs, higher
/// specificity wins and then the closer scoping root. An unscoped rule has no proximity.
fn rule_match_cached<E: Element>(
    rule: &CompiledStyleRule,
    sheet_entry: &SheetIndex,
    rule_idx: usize,
    element: &E,
    ctx: &MatchingContext<'_, E>,
    boundary: &CascadeBoundary<'_, E>,
    scope_cache: &mut Option<Vec<Option<ScopeCacheEntry<E>>>>,
) -> Option<(ae_css::selector::Specificity, Option<u32>)> {
    let masks = sheet_entry.rule_ancestor_masks.get(rule_idx)?;
    let Some(group_id) = sheet_entry
        .rule_scope_group
        .get(rule_idx)
        .copied()
        .flatten()
    else {
        return matching_specificity(rule, masks, element, ctx, boundary)
            .map(|specificity| (specificity, None));
    };
    let group_idx = group_id as usize;
    let group_info = sheet_entry.scope_groups.get(group_idx)?;
    let uses_scope = sheet_entry
        .rule_uses_scope
        .get(rule_idx)
        .copied()
        .unwrap_or(true);

    if !uses_scope {
        // When `rule.selectors` does not reference `:scope`, matching is independent
        // of the chosen scoping root: test the selector first to avoid walking
        // ancestors for non-matching rules, then take the closest covering root.
        let specificity = matching_specificity(rule, masks, element, ctx, boundary)?;
        let entries = scope_cache
            .get_or_insert_with(|| (0..sheet_entry.scope_groups.len()).map(|_| None).collect());
        let proximity = match entries.get(group_idx).and_then(Option::as_ref) {
            Some(ScopeCacheEntry::Closest(prox)) => *prox,
            Some(ScopeCacheEntry::AllRoots(roots)) => roots.first().map(|(_, prox)| *prox),
            None => {
                let prox = closest_scope_proximity(&rule.scopes, group_info, element, ctx);
                if let Some(slot) = entries.get_mut(group_idx) {
                    *slot = Some(ScopeCacheEntry::Closest(prox));
                }
                prox
            }
        }?;
        return Some((specificity, Some(proximity)));
    }

    let entries = scope_cache
        .get_or_insert_with(|| (0..sheet_entry.scope_groups.len()).map(|_| None).collect());
    let need_collect = match entries.get(group_idx).and_then(Option::as_ref) {
        Some(ScopeCacheEntry::AllRoots(_)) => false,
        Some(ScopeCacheEntry::Closest(None)) => return None,
        Some(ScopeCacheEntry::Closest(Some(_))) | None => true,
    };
    if need_collect {
        let roots = collect_scope_roots(&rule.scopes, group_info, element, ctx);
        if let Some(slot) = entries.get_mut(group_idx) {
            *slot = Some(ScopeCacheEntry::AllRoots(roots));
        }
    }
    let Some(Some(ScopeCacheEntry::AllRoots(roots))) = entries.get(group_idx) else {
        return None;
    };
    let mut best: Option<(ae_css::selector::Specificity, u32)> = None;
    for (root, proximity) in roots {
        let scoped = MatchingContext {
            scope: Some(root),
            ..ctx.clone()
        };
        if let Some(specificity) = matching_specificity(rule, masks, element, &scoped, boundary) {
            let wins = best.is_none_or(|(best_spec, best_prox)| {
                specificity > best_spec || (specificity == best_spec && *proximity < best_prox)
            });
            if wins {
                best = Some((specificity, *proximity));
            }
        }
    }
    best.map(|(specificity, proximity)| (specificity, Some(proximity)))
}

/// Whether the subject compound of `selector` uses both `:host` and `::part()`.
///
/// Inside the shadow tree itself, `:host::part()` is the one form that may style
/// a part through its own host: bare `::part()` in that same tree is instead a
/// query for parts of descendant shadow hosts (CSS Shadow 1 §5.4).
fn part_selector_names_host(selector: &ae_css::ComplexSelector) -> bool {
    let Some(subject) = selector.compounds.last() else {
        return false;
    };
    let has_part = subject.simples.iter().any(|simple| {
        matches!(
            simple,
            SimpleSelector::PseudoElement(PseudoElement::Part(_))
        )
    });
    let has_host = subject.simples.iter().any(simple_contains_host_pseudo);
    has_part && has_host
}

/// Whether `simple` is or contains a host pseudo-class. CSS Nesting substitutes
/// `&` as `:is(<parent>)`, so the author-written nested form `:host { &::part() }`
/// reaches the matcher as `:is(:host)::part()` rather than literal `:host::part()`.
fn simple_contains_host_pseudo(simple: &SimpleSelector) -> bool {
    let SimpleSelector::PseudoClass(pseudo) = simple else {
        return false;
    };
    match pseudo {
        PseudoClass::Host | PseudoClass::HostSelector(_) | PseudoClass::HostContext(_) => true,
        PseudoClass::Is(list) | PseudoClass::Not(list) | PseudoClass::Where(list) => {
            list.selectors.iter().any(|selector| {
                selector
                    .compounds
                    .iter()
                    .any(|compound| compound.simples.iter().any(simple_contains_host_pseudo))
            })
        }
        _ => false,
    }
}

fn matching_specificity<E: Element>(
    rule: &CompiledStyleRule,
    ancestor_masks: &[u128],
    element: &E,
    ctx: &MatchingContext<'_, E>,
    boundary: &CascadeBoundary<'_, E>,
) -> Option<ae_css::selector::Specificity> {
    let mut best = None;
    for (selector, mask) in rule.selectors.selectors.iter().zip(ancestor_masks) {
        if ctx
            .bloom
            .is_some_and(|bloom| !bloom.may_contain_mask(*mask))
        {
            continue;
        }
        let matches = match boundary {
            CascadeBoundary::Own => matches_complex(selector, element, ctx),
            CascadeBoundary::Slotted(assigned) => matches_slotted(selector, element, assigned, ctx),
            CascadeBoundary::Part {
                element: part,
                names,
                requires_host_selector,
            } => {
                (!requires_host_selector || part_selector_names_host(selector))
                    && matches_part(selector, element, part, names, ctx)
            }
        };
        if matches {
            let specificity = selector.specificity();
            best = Some(best.map_or(specificity, |current| {
                if specificity >= current {
                    specificity
                } else {
                    current
                }
            }));
        }
    }
    best
}

/// Whether `ctx.bloom` allows any strict ancestor of `subject` to match the
/// innermost `@scope` root prelude.
fn ancestors_may_match_innermost<E: Element>(
    group_info: &ScopeGroupInfo,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if subject.in_quirks_mode() {
        return true;
    }
    let (Some(bloom), Some(masks)) = (ctx.bloom, &group_info.innermost_bloom_masks) else {
        return true;
    };
    masks.iter().any(|&mask| bloom.may_contain_mask(mask))
}

/// Closest valid scoping-root proximity for `subject`, or `None` when out of scope.
///
/// Spec: CSS Cascade Level 6 §3.5.1.
fn closest_scope_proximity<E: Element>(
    scopes: &[ScopeSpec],
    group_info: &ScopeGroupInfo,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> Option<u32> {
    if let [spec] = scopes {
        let root_ctx = MatchingContext {
            scope: None,
            ..ctx.clone()
        };
        let mut candidate = Some(subject.clone());
        let mut hops = 0_u32;
        while let Some(current) = candidate {
            if scope_root_matches(spec, &current, &root_ctx)
                && !scope_limit_blocks(spec, &current, subject, ctx)
            {
                return Some(hops);
            }
            if hops == 0 && !ancestors_may_match_innermost(group_info, subject, ctx) {
                return None;
            }
            if ctx.host == Some(&current) {
                break;
            }
            candidate = current.parent_element();
            hops = hops.saturating_add(1);
        }
        return None;
    }
    collect_scope_roots(scopes, group_info, subject, ctx)
        .first()
        .map(|(_, prox)| *prox)
}

/// All valid innermost `(root, proximity)` pairs covering `subject`, ordered by
/// ascending proximity (closest first) with duplicate roots collapsed.
///
/// Spec: CSS Cascade Level 6 §3.5.1.
fn collect_scope_roots<E: Element>(
    scopes: &[ScopeSpec],
    group_info: &ScopeGroupInfo,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> Vec<(E, u32)> {
    if let [spec] = scopes {
        let root_ctx = MatchingContext {
            scope: None,
            ..ctx.clone()
        };
        let mut out = Vec::new();
        let mut candidate = Some(subject.clone());
        let mut hops = 0_u32;
        while let Some(current) = candidate {
            if scope_root_matches(spec, &current, &root_ctx)
                && !scope_limit_blocks(spec, &current, subject, ctx)
            {
                out.push((current.clone(), hops));
            }
            if hops == 0 && !ancestors_may_match_innermost(group_info, subject, ctx) {
                break;
            }
            if ctx.host == Some(&current) {
                break;
            }
            candidate = current.parent_element();
            hops = hops.saturating_add(1);
        }
        return out;
    }
    let Some((innermost, outer_scopes)) = scopes.split_last() else {
        return Vec::new();
    };
    let mut out: Vec<(E, u32)> = Vec::new();
    let mut candidate = Some(subject.clone());
    let mut hops = 0_u32;
    let neutral_ctx = MatchingContext {
        scope: None,
        ..ctx.clone()
    };
    while let Some(current) = candidate {
        let innermost_prefilter_ok = group_info.innermost_uses_scope
            || scope_root_matches(innermost, &current, &neutral_ctx);
        if innermost_prefilter_ok && !scope_limit_blocks(innermost, &current, subject, ctx) {
            for outer_roots in scope_root_chains(outer_scopes, &current, subject, ctx) {
                if group_info.innermost_uses_scope {
                    let prelude_ctx = MatchingContext {
                        scope: outer_roots.last(),
                        ..ctx.clone()
                    };
                    if !scope_root_matches(innermost, &current, &prelude_ctx) {
                        continue;
                    }
                }
                if chain_limits_clear(outer_scopes, &outer_roots, subject, ctx) {
                    out.push((current.clone(), hops));
                    break;
                }
            }
        }
        if hops == 0 && !ancestors_may_match_innermost(group_info, subject, ctx) {
            break;
        }
        if ctx.host == Some(&current) {
            break;
        }
        candidate = current.parent_element();
        hops = hops.saturating_add(1);
    }
    out
}

/// Outermost-first root chains that cover `subject` for nested `@scope` blocks.
///
/// The inner prelude is tested with `:scope` bound to the immediate outer root. A closer
/// outer root that fails the prelude or the element's limits is skipped for the next hit.
fn scope_root_chains<E: Element>(
    scopes: &[ScopeSpec],
    anchor: &E,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> Vec<Vec<E>> {
    let Some((innermost, outer_scopes)) = scopes.split_last() else {
        return vec![Vec::new()];
    };
    let mut found = Vec::new();
    let mut candidate = Some(anchor.clone());
    while let Some(current) = candidate {
        if !scope_limit_blocks(innermost, &current, subject, ctx) {
            for outer_roots in scope_root_chains(outer_scopes, &current, subject, ctx) {
                let prelude_ctx = MatchingContext {
                    scope: outer_roots.last(),
                    ..ctx.clone()
                };
                if !scope_root_matches(innermost, &current, &prelude_ctx) {
                    continue;
                }
                if chain_limits_clear(outer_scopes, &outer_roots, subject, ctx) {
                    let mut roots = outer_roots;
                    roots.push(current.clone());
                    found.push(roots);
                }
            }
        }
        if ctx.host == Some(&current) {
            break;
        }
        candidate = current.parent_element();
    }
    found
}

fn scope_root_matches<E: Element>(
    spec: &ScopeSpec,
    candidate: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match &spec.root {
        Some(root) => matches_selector_list(root, candidate, ctx),
        // An omitted start uses the root of this selector tree.
        None => ctx.host == Some(candidate) || candidate.parent_element().is_none(),
    }
}

/// Returns `true` when `spec.limit` matches `subject` or any strict descendant
/// of `root` on the path from `subject` up to (excluding) `root`.
///
/// Spec: CSS Cascade Level 6 §3.5.1 — the limit element is out of scope. `:scope` in the
/// limit is the root of that scope. The scoping root itself stays in scope.
fn scope_limit_blocks<E: Element>(
    spec: &ScopeSpec,
    root: &E,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let Some(limit) = &spec.limit else {
        return false;
    };
    let limit_ctx = MatchingContext {
        scope: Some(root),
        bloom: None,
        ..ctx.clone()
    };
    let mut current = subject.clone();
    loop {
        if &current == root {
            return false;
        }
        if matches_selector_list(limit, &current, &limit_ctx) {
            return true;
        }
        let Some(parent) = current.parent_element() else {
            return true;
        };
        current = parent;
    }
}

/// Whether every `(spec, root)` pair in `scopes`/`roots` has no limit match
/// strictly between `root` and `subject`.
fn chain_limits_clear<E: Element>(
    scopes: &[ScopeSpec],
    roots: &[E],
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    roots.len() == scopes.len()
        && scopes
            .iter()
            .zip(roots)
            .all(|(spec, root)| !scope_limit_blocks(spec, root, subject, ctx))
}

fn trim_keyword(values: &[ComponentValue]) -> Option<String> {
    let trimmed = ae_css::parser::trim_whitespace_slice(values);
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = trimmed {
        let lower = ident.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "revert-rule"
        ) {
            return Some(lower);
        }
    }
    None
}

/// Initial-value descriptor of a registered custom property, if valid.
fn registered_initial_of(
    registry: &HashMap<String, RegisteredProperty>,
    name: &str,
) -> Option<Vec<ComponentValue>> {
    registry.get(name).and_then(|reg| reg.initial_value.clone())
}

/// Whether a custom property inherits: unregistered properties always do
/// (CSS Custom Properties 1 §2.3); registered ones follow their `inherits` descriptor.
fn registered_inherits_of(registry: &HashMap<String, RegisteredProperty>, name: &str) -> bool {
    registry.get(name).is_none_or(|reg| reg.inherits)
}

/// Whether `input` survives rolling back a `revert` declaration in `winner_origin`.
///
/// Spec: CSS Cascade Level 5 §7.3.4 —
/// - `Author` `revert` rolls back to `User` (and `UserAgent`), excluding all `Author` rules.
/// - `User` `revert` rolls back to `UserAgent` only, excluding BOTH `User` AND `Author`
///   (including `Author !important`).
/// - `UserAgent` `revert` excludes all origins (behaves as `unset`).
fn keep_for_revert(input: &CascadeInput, winner_origin: CascadeOrigin) -> bool {
    match winner_origin {
        CascadeOrigin::Author => {
            matches!(input.origin, CascadeOrigin::User | CascadeOrigin::UserAgent)
        }
        CascadeOrigin::User => matches!(input.origin, CascadeOrigin::UserAgent),
        CascadeOrigin::UserAgent => false,
    }
}

/// Whether `input` survives rolling back a `revert-layer` declaration at `winner`.
///
/// Spec: CSS Cascade Level 5 §7.3.5 — the value is recomputed "as if no rules were specified
/// in the current cascade layer — or between its normal and important levels". An inline
/// `revert-layer` therefore drops only inline styles in that origin, and a normal rollback
/// drops that same layer. An important rollback drops the whole layer (its normal
/// declarations included) plus the open interval between its normal and important slots, so
/// neither a later normal nor a later important declaration beats the earlier layer that the
/// important rollback was supposed to reach.
fn keep_for_revert_layer(input: &CascadeInput, winner: &CascadeInput) -> bool {
    if input.origin != winner.origin || input.context_depth != winner.context_depth {
        return true;
    }
    if winner.element_attached {
        return !input.element_attached;
    }
    if !winner.declaration.important {
        return input.element_attached || input.layer_position != winner.layer_position;
    }
    if !input.element_attached && input.layer_position == winner.layer_position {
        return false;
    }
    let mut important_slot = winner.clone();
    important_slot.element_attached = false;
    important_slot.declaration.important = true;
    let mut normal_slot = winner.clone();
    normal_slot.element_attached = false;
    normal_slot.declaration.important = false;
    let below = input.compare_layer_slot(&important_slot) == std::cmp::Ordering::Less;
    let above = input.compare_layer_slot(&normal_slot) == std::cmp::Ordering::Greater;
    !(below && above)
}

enum CustomPropertyOutcome {
    Value(Vec<ComponentValue>),
    GuaranteedInvalid,
}

/// Applies `unset` semantics to a custom property: inherits from parent if unregistered or
/// registered with `inherits: true`, otherwise falls back to registered `initial-value`, or
/// guaranteed-invalid if none.
fn resolve_custom_unset(
    name: &str,
    inherited_custom: &CustomProperties,
    registry: &HashMap<String, RegisteredProperty>,
) -> CustomPropertyOutcome {
    if registered_inherits_of(registry, name)
        && let Some(inherited) = inherited_custom.get(name)
    {
        return CustomPropertyOutcome::Value(inherited.clone());
    }
    if let Some(initial) = registered_initial_of(registry, name) {
        CustomPropertyOutcome::Value(initial)
    } else {
        CustomPropertyOutcome::GuaranteedInvalid
    }
}

/// Resolves one cascaded custom property, interpreting CSS-wide keywords and looping through
/// arbitrary chains of `revert` and `revert-layer`.
///
/// Spec: CSS Cascade Level 5 §7.3.4–§7.3.5 & CSS Custom Properties Level 1 §2–§3 — when a
/// rollback finds no declaration in any lower origin/layer, it behaves as `unset` (inheriting
/// from parent when `inherits: true`/unregistered, NEVER erasing the parent's inherited value).
fn resolve_custom_property_with_rollback(
    winner: &CascadeInput,
    all_inputs: &[CascadeInput],
    name: &str,
    inherited_custom: &CustomProperties,
    registry: &HashMap<String, RegisteredProperty>,
) -> CustomPropertyOutcome {
    let mut current = winner.clone();
    let mut remaining: Option<Vec<CascadeInput>> = None;

    loop {
        match trim_keyword(&current.declaration.value).as_deref() {
            Some("inherit") => {
                if let Some(inherited) = inherited_custom.get(name) {
                    return CustomPropertyOutcome::Value(inherited.clone());
                }
                return if let Some(initial) = registered_initial_of(registry, name) {
                    CustomPropertyOutcome::Value(initial)
                } else {
                    CustomPropertyOutcome::GuaranteedInvalid
                };
            }
            Some("initial") => {
                return if let Some(initial) = registered_initial_of(registry, name) {
                    CustomPropertyOutcome::Value(initial)
                } else {
                    CustomPropertyOutcome::GuaranteedInvalid
                };
            }
            Some("unset") => {
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            Some("revert") => {
                let pool = remaining.get_or_insert_with(|| {
                    all_inputs
                        .iter()
                        .filter(|input| input.declaration.name == name)
                        .cloned()
                        .collect()
                });
                let excluded_origin = current.origin;
                pool.retain(|input| keep_for_revert(input, excluded_origin));
                let winners = cascade_declarations(pool);
                if let Some(next) = winners.into_iter().next() {
                    current = next.input;
                    continue;
                }
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            Some("revert-layer") => {
                let pool = remaining.get_or_insert_with(|| {
                    all_inputs
                        .iter()
                        .filter(|input| input.declaration.name == name)
                        .cloned()
                        .collect()
                });
                let excluded = current.clone();
                pool.retain(|input| keep_for_revert_layer(input, &excluded));
                let winners = cascade_declarations(pool);
                if let Some(next) = winners.into_iter().next() {
                    current = next.input;
                    continue;
                }
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            Some("revert-rule") => {
                let pool = remaining.get_or_insert_with(|| {
                    all_inputs
                        .iter()
                        .filter(|input| input.declaration.name == name)
                        .cloned()
                        .collect()
                });
                let excluded = current.clone();
                pool.retain(|input| crate::cascade::keep_for_revert_rule(input, &excluded));
                let winners = cascade_declarations(pool);
                if let Some(next) = winners.into_iter().next() {
                    current = next.input;
                    continue;
                }
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            _ => return CustomPropertyOutcome::Value(current.declaration.value),
        }
    }
}

/// Computes the substituted custom-property map for one element.
///
/// Spec: CSS Custom Properties Level 1 §3.1 and CSS Properties and Values API Level 1 §2.4 —
/// the computed value of a custom property is its specified token stream with `var()`
/// references substituted; cyclic dependencies render every participating property invalid at
/// computed-value time. Registered `@property` values are validated against their registered
/// syntax after substitution; invalid values fall back to `unset` (inherited if `inherits:
/// true` and parent has a valid value, else `initial-value`).
struct OverlayLookup<'a> {
    base: &'a CustomProperties,
    changes: &'a HashMap<String, Option<Vec<ComponentValue>>>,
}

impl CustomPropertyLookup for OverlayLookup<'_> {
    fn get_custom_property(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        if let Some(entry) = self.changes.get(name) {
            entry.as_ref()
        } else {
            self.base.get(name)
        }
    }
}

fn registered_fallback<'a>(
    name: &str,
    inherited: &'a CustomProperties,
    reg: Option<&'a RegisteredProperty>,
) -> Option<&'a Vec<ComponentValue>> {
    let r = reg?;
    if r.inherits {
        inherited.get(name).or(r.initial_value.as_ref())
    } else {
        r.initial_value.as_ref()
    }
}

/// Computes the substituted custom-property map for one element without cloning
/// unchanged inherited entries.
fn compute_custom_properties_registered(
    inherited: &CustomProperties,
    own: &HashMap<String, Vec<ComponentValue>>,
    invalidated: &[String],
    registry: &HashMap<String, RegisteredProperty>,
) -> CustomProperties {
    let mut base_changes: HashMap<String, Option<Vec<ComponentValue>>> = HashMap::new();
    for (name, reg) in registry {
        if !reg.inherits {
            if let Some(initial) = &reg.initial_value {
                if inherited.get(name) != Some(initial) {
                    base_changes.insert(name.clone(), Some(initial.clone()));
                }
            } else if inherited.contains_key(name) {
                base_changes.insert(name.clone(), None);
            }
        } else if !inherited.contains_key(name)
            && let Some(initial) = &reg.initial_value
        {
            base_changes.insert(name.clone(), Some(initial.clone()));
        }
    }
    compute_custom_properties_overlay(inherited, base_changes, own, invalidated, Some(registry))
}

#[must_use]
pub fn compute_custom_properties<S2: std::hash::BuildHasher>(
    inherited: &CustomProperties,
    own: &HashMap<String, Vec<ComponentValue>, S2>,
) -> CustomProperties {
    let own_owned: HashMap<String, Vec<ComponentValue>> = own
        .iter()
        .map(|(name, tokens)| (name.clone(), tokens.clone()))
        .collect();
    compute_custom_properties_overlay(inherited, HashMap::new(), &own_owned, &[], None)
}

fn compute_custom_properties_overlay(
    inherited: &CustomProperties,
    mut result_changes: HashMap<String, Option<Vec<ComponentValue>>>,
    own: &HashMap<String, Vec<ComponentValue>>,
    invalidated: &[String],
    registry: Option<&HashMap<String, RegisteredProperty>>,
) -> CustomProperties {
    // Properties whose cascaded value was a CSS-wide keyword resolving to guaranteed-invalid
    // shadow the inherited value while contributing nothing themselves — exactly the
    // invalid-at-computed-value-time shadowing behavior of CSS Custom Properties 1 §3.1.
    for name in invalidated {
        result_changes.insert(name.clone(), None);
    }
    if own.is_empty() {
        return CustomProperties::from_overlay(inherited, result_changes);
    }
    // Cycles are removed before any substitution. A fallback inside the cycle must not
    // become the computed value on a later pass (CSS Custom Properties 1 §2.3).
    let cyclic = cyclic_custom_properties(own);
    for name in &cyclic {
        result_changes.insert(name.clone(), None);
    }
    let mut lookup_changes = result_changes.clone();
    for (name, tokens) in own {
        if !cyclic.contains(name) {
            lookup_changes.insert(name.clone(), Some(tokens.clone()));
        }
    }
    // Substitute non-cyclic own properties, then validate registered `@property` syntax.
    // A registered property that fails falls back to `unset` (inherited when
    // `inherits: true`, otherwise `initial-value`). Cyclic names stay absent for the whole
    // substitution.
    let max_passes = own.len().saturating_add(1);
    for _ in 0..max_passes {
        let mut changed = false;
        for (name, tokens) in own {
            if cyclic.contains(name) {
                continue;
            }
            let reg = registry.and_then(|r| r.get(name));
            let valid_value = {
                let lookup = OverlayLookup {
                    base: inherited,
                    changes: &lookup_changes,
                };
                substitute_var(tokens, &lookup).ok().filter(|substituted| {
                    reg.is_none_or(|r| validate_registered_syntax(&r.syntax, substituted))
                })
            };
            match valid_value {
                Some(substituted) => {
                    let canonical = match reg {
                        Some(r) => canonicalize_registered_tokens(&r.syntax, &substituted),
                        None => substituted,
                    };
                    let cur_lookup = OverlayLookup {
                        base: inherited,
                        changes: &lookup_changes,
                    };
                    if cur_lookup.get_custom_property(name) != Some(&canonical) {
                        lookup_changes.insert(name.clone(), Some(canonical.clone()));
                        changed = true;
                    }
                    result_changes.insert(name.clone(), Some(canonical));
                }
                None => {
                    if let Some(fallback) = registered_fallback(name, inherited, reg) {
                        let cur_lookup = OverlayLookup {
                            base: inherited,
                            changes: &lookup_changes,
                        };
                        let cur = cur_lookup.get_custom_property(name);
                        if cur != Some(fallback) {
                            lookup_changes.insert(name.clone(), Some(fallback.clone()));
                            changed = true;
                        }
                        result_changes.insert(name.clone(), Some(fallback.clone()));
                    } else {
                        let cur_lookup = OverlayLookup {
                            base: inherited,
                            changes: &lookup_changes,
                        };
                        let was_present = cur_lookup.get_custom_property(name).is_some();
                        if was_present {
                            lookup_changes.insert(name.clone(), None);
                            changed = true;
                        }
                        result_changes.insert(name.clone(), None);
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    CustomProperties::from_overlay(inherited, result_changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::TestTree;
    use ae_css::parser::parse_component_values_str;
    use std::rc::Rc;

    fn media_env() -> MediaEnvironment {
        MediaEnvironment {
            width: 1024.0,
            height: 768.0,
            ..MediaEnvironment::default()
        }
    }

    fn color_rgb(r: u8, g: u8, b: u8) -> crate::computed::PropertyValue {
        crate::computed::PropertyValue::Color(ae_css::color::Rgba::from_u8(r, g, b, 255))
    }

    #[test]
    fn style_query_compares_registered_colors_and_preserves_untyped_tokens() {
        let sheet = Stylesheet::parse(
            r"
            @property --ink { syntax: '<color>'; inherits: false; initial-value: red }
            :root { --ink: contrast-color(black); --plain: white; --alias: #fff }
            body { background: red }
            @container style(--ink: var(--alias)) { body { background: green } }
            @container style(--plain: #fff) { body { background: black } }
            @container style(--ink: initial) { body { background: blue } }
            @container style(--ink: rgba(255,255,255,0.5)) { body { background: yellow } }
        ",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let root = tree.add("html", None);
        let body = tree.element(tree.add("body", Some(root)));
        assert_eq!(
            resolver.resolve(&body).get("background-color"),
            Some(&color_rgb(0, 128, 0))
        );
    }

    #[test]
    fn style_query_uses_nearest_eligible_container_even_when_it_does_not_match() {
        let sheet = Stylesheet::parse(
            r"
            html { --mode: compact; container-name: outer Theme }
            body { --mode: roomy }
            @container style(--mode: compact) { span { color: red } }
            @container Theme style(--mode: compact) { span { background-color: green } }
            @container theme style(--mode: compact) { span { background-color: red } }
            @container style(--mode: roomy) { span { contain: layout paint } }
        ",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let html = tree.add("html", None);
        let body = tree.add("body", Some(html));
        let span = tree.element(tree.add("span", Some(body)));
        let style = resolver.resolve(&span);
        assert_ne!(style.get("color"), Some(&color_rgb(255, 0, 0)));
        assert_eq!(style.get("background-color"), Some(&color_rgb(0, 128, 0)));
        assert_eq!(
            style
                .get("contain")
                .map(crate::PropertyValue::serialize)
                .as_deref(),
            Some("layout paint")
        );
    }

    #[test]
    fn named_marker_rules_respect_layers_conditions_and_case() {
        let sheet = Stylesheet::parse(
            r"
            @layer first, last;
            @layer last { @counter-style Stamp { system: cyclic; symbols: 'X' } }
            @layer first { @counter-style Stamp { system: cyclic; symbols: 'Y' } }
            @counter-style stamp { system: cyclic; symbols: 'Z' }
            @media (max-width: 500px) {
                @counter-style Stamp { system: cyclic; symbols: 'M' }
            }
            ul { list-style-type: Stamp }
            .lower { list-style-type: stamp }
        ",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("ul", None);
        let first = tree.element(tree.add("li", Some(parent)));
        let second = tree.element(tree.add("li", Some(parent)));
        second.add_class("lower");
        assert_eq!(
            resolver.resolve(&first).marker_text(1).as_deref(),
            Some("X. ")
        );
        assert_eq!(
            resolver.resolve(&second).marker_text(1).as_deref(),
            Some("Z. ")
        );
        resolver.set_media(MediaEnvironment {
            width: 400.0,
            ..media_env()
        });
        assert_eq!(
            resolver.resolve(&first).marker_text(2).as_deref(),
            Some("M. ")
        );
    }

    /// Computed `opacity` of `.a` after resolving at `time_ms` on the document
    /// timeline.
    fn animated_opacity(css: &str, time_ms: f64) -> Option<f64> {
        let sheet = Stylesheet::parse(css);
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        resolver.set_animation_time_ms(time_ms);
        let tree = Rc::new(TestTree::new());
        let node = tree.add("div", None);
        let element = tree.element(node);
        element.add_class("a");
        match resolver.resolve(&element).get("opacity") {
            Some(crate::computed::PropertyValue::Number(value)) => Some(*value),
            _ => None,
        }
    }

    /// Spec: CSS Animations 1 §4.9. A running animation advances on the
    /// document timeline instead of freezing at its first keyframe.
    #[test]
    fn css_animation_samples_the_document_timeline() {
        let forwards = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { animation: fade 1000ms linear forwards }";
        assert_eq!(animated_opacity(forwards, 0.0), Some(0.0));
        assert_eq!(animated_opacity(forwards, 250.0), Some(0.25));
        assert_eq!(animated_opacity(forwards, 500.0), Some(0.5));
        assert_eq!(animated_opacity(forwards, 1000.0), Some(1.0));
        // `forwards` keeps the end frame past the active interval.
        assert_eq!(animated_opacity(forwards, 4000.0), Some(1.0));
    }

    #[test]
    fn animation_without_forwards_reverts_to_the_base_style() {
        let css = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms linear }";
        assert_eq!(animated_opacity(css, 500.0), Some(0.5));
        assert_eq!(animated_opacity(css, 1500.0), Some(0.25));
    }

    #[test]
    fn backwards_fill_paints_the_from_value_before_a_positive_delay() {
        let css = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms 500ms linear backwards }";
        assert_eq!(animated_opacity(css, 100.0), Some(0.0));
        assert_eq!(animated_opacity(css, 1000.0), Some(0.5));
    }

    #[test]
    fn infinite_iteration_wraps_and_differs_between_quarters() {
        let css = "@keyframes pulse { from { opacity: 0.2 } to { opacity: 1 } }
            .a { animation: pulse 1000ms linear infinite }";
        assert_eq!(animated_opacity(css, 250.0), Some(0.4));
        assert_eq!(animated_opacity(css, 750.0), Some(0.8));
        assert_eq!(animated_opacity(css, 1250.0), Some(0.4));
    }

    #[test]
    fn paused_animation_holds_its_pause_offset_across_document_time() {
        let paused = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms -400ms linear paused }";
        assert_eq!(animated_opacity(paused, 0.0), Some(0.4));
        assert_eq!(animated_opacity(paused, 2000.0), Some(0.4));
        let running = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
            .a { opacity: 0.25; animation: fade 1000ms -400ms linear }";
        assert_eq!(animated_opacity(running, 0.0), Some(0.4));
        assert_eq!(animated_opacity(running, 2000.0), Some(0.25));
    }

    #[test]
    fn important_declaration_beats_paused_marker() {
        let sheet = Stylesheet::parse(
            r"
            @keyframes switch { from { list-style-type: decimal } to { list-style-type: lower-alpha } }
            ol { animation: switch 2s -1s paused linear; list-style-type: upper-roman !important }
        ",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let list = tree.element(tree.add("ol", None));
        assert_eq!(
            resolver.resolve(&list).marker_text(4).as_deref(),
            Some("IV. ")
        );
    }

    #[test]
    fn resolves_cascade_specificity_inheritance_and_var() {
        let css = "
            div { color: blue; --brand: rgb(1, 2, 3); }
            .a { color: red; }
            #x { border-top-width: 5px; }
            span { color: var(--brand); margin: 1px 2px 3px 4px; }
        ";
        let sheet = Stylesheet::parse(css);
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let div_idx = tree.add("div", None);
        let span_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        div.add_class("a");
        div.set_id("x");
        let div_style = resolver.resolve(&div);
        assert_eq!(
            div_style.properties.get("color"),
            Some(&color_rgb(255, 0, 0))
        );
        let span = tree.element(span_idx);
        let span_style = resolver.resolve(&span);
        assert!(matches!(
            span_style.properties.get("color"),
            Some(crate::computed::PropertyValue::Color(_))
        ));
        assert!(matches!(
            span_style.properties.get("margin-left"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
    }

    #[test]
    fn first_line_color_comes_from_the_pseudo_not_the_element() {
        let sheet =
            Stylesheet::parse("div { color: red } div::first-line { display: none; color: green }");
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let div_idx = tree.add("div", None);
        let plain_idx = tree.add("span", Some(div_idx));
        let blue_idx = tree.add("span", Some(div_idx));
        let inherit_idx = tree.add("span", Some(div_idx));
        let current_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        let div_style = resolver.resolve(&div);
        assert_eq!(div_style.get("color"), Some(&color_rgb(255, 0, 0)));
        assert!(div_style.specifies_concrete_color());

        let first = resolver.resolve_first_line(&div, &div_style);
        assert!(first.as_ref().is_some_and(|style| {
            style.get("color") == Some(&color_rgb(0, 128, 0))
                && style.specifies_concrete_color()
                && !style.properties.contains_key("display")
        }));

        let plain = tree.element(plain_idx);
        let plain_style = resolver.resolve(&plain);
        assert!(!plain_style.specifies_concrete_color());
        assert!(!plain_style.specified.contains("color"));

        let blue = tree.element(blue_idx);
        blue.set_attr("style", "color: blue");
        let blue_style = resolver.resolve(&blue);
        assert_eq!(blue_style.get("color"), Some(&color_rgb(0, 0, 255)));
        assert!(blue_style.specifies_concrete_color());

        let inherited = tree.element(inherit_idx);
        inherited.set_attr("style", "color: inherit");
        let inherited_style = resolver.resolve(&inherited);
        assert_eq!(inherited_style.get("color"), Some(&color_rgb(255, 0, 0)));
        assert!(inherited_style.specified.contains("color"));
        assert!(!inherited_style.specifies_concrete_color());

        let current = tree.element(current_idx);
        current.set_attr("style", "color: currentcolor");
        let current_style = resolver.resolve(&current);
        assert_eq!(current_style.get("color"), Some(&color_rgb(255, 0, 0)));
        assert!(current_style.specified.contains("color"));
        assert!(!current_style.specifies_concrete_color());
    }

    #[test]
    fn invalid_declarations_never_enter_computed_style() {
        let sheet = Stylesheet::parse(
            "div { color: not-a-real-color; width: nonsense; made-up-property: x; margin-top: 4px; }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el);
        // The invalid color declaration is dropped before the cascade. Computed styles are
        // sparse: undeclared properties materialize their initial values through
        // `initial_value()` at consumption time, so `color` is absent here rather than
        // carrying the invalid token stream — critically, it is never the invalid value.
        assert!(!style.properties.contains_key("color"));
        assert_eq!(
            crate::computed::initial_value("color"),
            Some(crate::computed::PropertyValue::Color(
                ae_css::color::Rgba::from_u8(0, 0, 0, 255)
            ))
        );
        assert!(!style.properties.contains_key("width"));
        assert!(!style.properties.contains_key("made-up-property"));
        assert!(matches!(
            style.properties.get("margin-top"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
    }

    #[test]
    fn inline_style_is_element_attached_and_parent_inline_inherits() {
        let tree = Rc::new(TestTree::new());
        let div_idx = tree.add("div", None);
        let span_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        div.set_attr("style", "color: rgb(9, 9, 9); --brand: rgb(7, 7, 7)");
        let sheet = Stylesheet::parse(
            "@layer a { div { color: rgb(1, 1, 1) !important; } } span { color: var(--brand); }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let div_style = resolver.resolve(&div);
        // Important beats element-attached normal (importance first).
        assert_eq!(div_style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
        // Parent inline custom property inherits into the child's var() substitution.
        let span = tree.element(span_idx);
        let span_style = resolver.resolve(&span);
        assert!(matches!(
            span_style.properties.get("color"),
            Some(crate::computed::PropertyValue::Color(_))
        ));
    }

    #[test]
    fn inline_important_beats_layered_author_important() {
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        el.set_attr("style", "color: rgb(4, 4, 4) !important");
        let sheet = Stylesheet::parse("@layer a { div { color: rgb(1, 1, 1) !important; } }");
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let style = resolver.resolve(&el);
        assert_eq!(style.properties.get("color"), Some(&color_rgb(4, 4, 4)));
    }

    #[test]
    fn nested_layer_direct_rules_beat_nested_sublayer_normal() {
        // Probe regression: direct normal rules in @layer a must beat rules in nested a.b.
        let sheet = Stylesheet::parse(
            "@layer a { @layer b { div { color: rgb(1, 1, 1); } } div { color: rgb(2, 2, 2); } }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el);
        assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    }

    #[test]
    fn cross_sheet_layers_merge_by_name_in_document_order() {
        let sheet1 = Stylesheet::parse("@layer x { div { color: rgb(1, 1, 1); } }");
        let sheet2 = Stylesheet::parse("@layer x { div { color: rgb(2, 2, 2); } }");
        let mut resolver = StyleResolver::new(&[sheet1, sheet2], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el);
        // Same layer: later document order wins.
        assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    }

    #[test]
    fn var_cycle_uses_fallback_and_custom_case_preserved() {
        let sheet = Stylesheet::parse(
            "div { --x: var(--y); --y: var(--x); --A: rgb(5, 5, 5); color: var(--x, rgb(3, 3, 3)); }
             span { color: var(--A); border-top-color: var(--a, rgb(6, 6, 6)); }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let div_idx = tree.add("div", None);
        let span_idx = tree.add("span", Some(div_idx));
        let div = tree.element(div_idx);
        let div_style = resolver.resolve(&div);
        // Cyclic --x is guaranteed-invalid → fallback rgb(3,3,3) applies.
        assert_eq!(div_style.properties.get("color"), Some(&color_rgb(3, 3, 3)));
        let span = tree.element(span_idx);
        let span_style = resolver.resolve(&span);
        // --A (uppercase) is distinct from --a: var(--A) resolves, var(--a) misses → fallback.
        assert!(matches!(
            span_style.properties.get("color"),
            Some(crate::computed::PropertyValue::Color(_))
        ));
        assert_eq!(
            span_style.properties.get("border-top-color"),
            Some(&color_rgb(6, 6, 6))
        );
    }

    #[test]
    fn custom_properties_compute_with_substitution() {
        let sheet = Stylesheet::parse("div { --a: rgb(1, 1, 1); --b: var(--a); }");
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el);
        // Computed --b must be the substituted stream, not raw var(--a) tokens.
        let b = style.custom_properties.get("--b");
        assert!(b.is_some());
        if let Some(b) = b {
            assert!(!b.iter().any(|v| matches!(
                v,
                ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("var")
            )));
        }
    }

    #[test]
    fn media_and_supports_conditions_gate_rules() {
        let sheet = Stylesheet::parse(
            "@media (width > 5000px) { div { color: rgb(9, 9, 9); } }
             @media (width > 500px) { div { border-top-width: 3px; } }
             @supports (display: grid) { div { margin-top: 7px; } }
             @supports (color: not-a-real-color) { div { margin-left: 9px; } }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el);
        assert!(!matches!(
            style.properties.get("color"),
            Some(crate::computed::PropertyValue::Color(c)) if c.to_u8_rgba() == [9, 9, 9, 255]
        ));
        assert!(matches!(
            style.properties.get("border-top-width"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
        assert!(matches!(
            style.properties.get("margin-top"),
            Some(crate::computed::PropertyValue::LengthPercentage(_))
        ));
        assert!(!style.properties.contains_key("margin-left"));
    }

    #[test]
    fn revert_rolls_back_to_lower_origin_and_unset_fallback() {
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        // The second declaration wins the author cascade, but `revert` rolls the property
        // back to lower origins. The UA stylesheet carries no border-top-width for div, so
        // nothing survives the rollback and the property must not be 1px.
        let sheet = Stylesheet::parse("div { border-top-width: 1px; border-top-width: revert; }");
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let style = resolver.resolve(&el);
        assert!(!matches!(
            style.properties.get("border-top-width"),
            Some(crate::computed::PropertyValue::LengthPercentage(
                ae_css::values::LengthPercentage::Length(_, _)
            ))
        ));
    }

    #[test]
    fn important_inline_and_layer_precedence() {
        let sheet = Stylesheet::parse(
            "@layer a, b; @layer a { div { color: rgb(1, 1, 1); } } @layer b { div { color: rgb(2, 2, 2); } } div { color: rgb(3, 3, 3); }",
        );
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let el = tree.element(idx);
        let style = resolver.resolve(&el);
        // Unlayered beats layered for normal declarations.
        assert_eq!(style.properties.get("color"), Some(&color_rgb(3, 3, 3)));
        // Element-attached inline beats unlayered rule-mapped author normal.
        el.set_attr("style", "color: rgb(4, 4, 4)");
        let style = resolver.resolve(&el);
        assert_eq!(style.properties.get("color"), Some(&color_rgb(4, 4, 4)));
    }

    #[test]
    fn identical_elements_share_computed_style_instances() {
        let sheet = Stylesheet::parse("div span { color: rgb(1, 2, 3); }");
        let mut resolver = StyleResolver::new(&[sheet], media_env());
        let tree = Rc::new(TestTree::new());
        let div_idx = tree.add("div", None);
        let s1 = tree.add("span", Some(div_idx));
        let s2 = tree.add("span", Some(div_idx));
        let first = resolver.resolve(&tree.element(s1));
        let second = resolver.resolve(&tree.element(s2));
        // Same parent, same matched rules, no inline: sharing cache must dedupe.
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn list_images_select_the_scheme_before_inheritance() {
        let css = "ul { color-scheme: light dark; list-style-image: light-dark(image(blue), none); }
                   li { color-scheme: only light; list-style-image: light-dark(image(red), bogus); }";
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("ul", None);
        let item = tree.element(tree.add("li", Some(parent)));
        assert_eq!(
            resolver.resolve(&item).list_image_css_text(),
            "image(rgb(0, 0, 255))"
        );
        resolver.set_media(MediaEnvironment {
            prefers_color_scheme: "dark".to_owned(),
            ..media_env()
        });
        assert_eq!(
            resolver.resolve(&item).list_image_css_text(),
            "image(rgba(0, 0, 0, 0))"
        );
    }

    #[test]
    fn parse_component_values_str_smoke() {
        assert_eq!(parse_component_values_str("1px").len(), 1);
    }
}

#[cfg(test)]
mod probe_regressions {
    //! Regression tests mirroring the adversarial probe suite: each test names the exact
    //! spec-derived behavior that must not regress.
    use super::*;
    use crate::element::TestTree;
    use ae_css::parser::ComponentValue;
    use ae_css::tokenizer::Token;
    use std::rc::Rc;

    fn media_env() -> MediaEnvironment {
        MediaEnvironment {
            width: 1024.0,
            height: 768.0,
            ..MediaEnvironment::default()
        }
    }

    fn color_rgb(r: u8, g: u8, b: u8) -> crate::computed::PropertyValue {
        crate::computed::PropertyValue::Color(ae_css::color::Rgba::from_u8(r, g, b, 255))
    }

    /// Used-value resolution for tests: live dynamics resolve against the
    /// style's own computed `color`, matching the paint-time behavior.
    fn used_color(
        style: &crate::computed::ComputedStyle,
        property: &str,
    ) -> Option<crate::computed::PropertyValue> {
        let current = style.current_color();
        match style.get(property) {
            Some(crate::computed::PropertyValue::Color(color)) => {
                Some(crate::computed::PropertyValue::Color(*color))
            }
            Some(crate::computed::PropertyValue::DynamicColor(dynamic)) => Some(
                crate::computed::PropertyValue::Color(dynamic.resolve(current, false)),
            ),
            _ => None,
        }
    }

    fn px(value: f64) -> crate::computed::PropertyValue {
        crate::computed::PropertyValue::LengthPercentage(ae_css::values::LengthPercentage::Length(
            value,
            ae_css::values::LengthUnit::Px,
        ))
    }

    fn resolve_single(css: &str) -> Arc<ComputedStyle> {
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        resolver.resolve(&tree.element(idx))
    }

    #[test]
    fn root_relative_font_sizes_use_the_initial_basis_once() {
        let tree = Rc::new(TestTree::new());
        let root = tree.add("html", None);
        let child = tree.add("div", Some(root));
        let nested = tree.add("span", Some(child));
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "html { font-size: 2rem; line-height: 1.5 } div { font-size: .5rem } span { font-size: calc(1rlh + 1em) }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(root)).font_size_px(),
            Some(32.0)
        );
        assert_eq!(
            resolver.resolve(&tree.element(child)).font_size_px(),
            Some(16.0)
        );
        assert_eq!(
            resolver.resolve(&tree.element(nested)).font_size_px(),
            Some(64.0)
        );
    }

    #[test]
    fn logical_padding_uses_the_cascaded_flow_and_precedence() {
        for (css, side, expected) in [
            (
                "direction:rtl; padding-inline-start:9px",
                "padding-right",
                9.0,
            ),
            (
                "padding-inline-start:9px; padding-left:7px",
                "padding-left",
                7.0,
            ),
            (
                "padding-left:7px; padding-inline-start:9px",
                "padding-left",
                9.0,
            ),
            (
                "padding-inline-start:9px!important; padding:7px",
                "padding-left",
                9.0,
            ),
            (
                "writing-mode:vertical-rl; padding-inline-start:9px",
                "padding-top",
                9.0,
            ),
            (
                "writing-mode:vertical-lr; direction:rtl; padding-inline-start:9px",
                "padding-bottom",
                9.0,
            ),
        ] {
            let style = resolve_single(&format!("div {{ {css} }}"));
            assert_eq!(style.get(side), Some(&px(expected)), "{css}");
            assert_eq!(style.get("padding-inline-start"), style.get(side), "{css}");
        }
    }

    #[test]
    fn cross_sheet_order_concatenates_document_order() {
        let sheet1 = Stylesheet::parse(
            ".dummy-before { color: rgb(9, 9, 9); } div { color: rgb(1, 1, 1); }",
        );
        let sheet2 = Stylesheet::parse("div { color: rgb(2, 2, 2); }");
        let mut resolver = StyleResolver::new(&[sheet1, sheet2], media_env());
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let style = resolver.resolve(&tree.element(idx));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    }

    #[test]
    fn scoped_finite_proximity_beats_unscoped_infinite_on_tie() {
        let css = "@scope (.card) { div { color: rgb(1, 1, 1); } } div { color: rgb(2, 2, 2); }";
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let card = tree.add("section", Some(main));
        let target = tree.add("div", Some(card));
        tree.element(card).add_class("card");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(target));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn nested_scope_proximity_uses_innermost_root_only() {
        let css = "
          @scope (.outer) { @scope (.mid) { div { color: rgb(1, 1, 1); } } }
          @scope (.outer) { div { color: rgb(2, 2, 2); } }
        ";
        let tree = Rc::new(TestTree::new());
        let outer = tree.add("section", None);
        let a = tree.add("article", Some(outer));
        let b = tree.add("article", Some(a));
        let mid = tree.add("section", Some(b));
        let target = tree.add("div", Some(mid));
        tree.element(outer).add_class("outer");
        tree.element(mid).add_class("mid");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(target));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn scope_limit_element_itself_is_excluded() {
        let css = "@scope (.outer) to (.limit) { .limit { color: rgb(1, 1, 1); } }";
        let tree = Rc::new(TestTree::new());
        let outer = tree.add("section", None);
        let limit = tree.add("div", Some(outer));
        tree.element(outer).add_class("outer");
        tree.element(limit).add_class("limit");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(limit));
        assert!(!style.properties.contains_key("color"));
    }

    #[test]
    fn scope_pseudo_denotes_scoping_root_and_relative_selectors_work() {
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let card = tree.add("section", Some(main));
        let target = tree.add("div", Some(card));
        tree.element(card).add_class("card");

        let css = "@scope (.card) { :scope { color: rgb(1, 1, 1); } }";
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(card));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));

        let css = "@scope (.card) { > div { color: rgb(1, 1, 1); } }";
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(target));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));

        let css = "@scope (.card) { :scope > div { color: rgb(1, 1, 1); } }";
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(target));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn false_conditional_does_not_establish_layer_order() {
        let css = "
          @media (width: 1px) { @layer a { } }
          @layer b { div { color: rgb(1, 1, 1); } }
          @layer a { div { color: rgb(2, 2, 2); } }
        ";
        let style = resolve_single(css);
        assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    }

    #[test]
    fn namespaces_are_lexical_per_stylesheet() {
        let sheet1 = Stylesheet::parse(
            "@namespace x \"http://www.w3.org/1999/xhtml\"; x|div { color: rgb(1, 1, 1); }",
        );
        let sheet2 = Stylesheet::parse("@namespace x \"http://www.w3.org/2000/svg\";");
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let mut resolver = StyleResolver::new(&[sheet1, sheet2], media_env());
        let style = resolver.resolve(&tree.element(idx));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn namespaced_attribute_never_matches_no_namespace_attribute() {
        let css = "@namespace x \"urn:example\"; [x|data-v] { color: rgb(1, 1, 1); }";
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        tree.element(idx).set_attr("data-v", "yes");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(idx));
        assert!(!style.properties.contains_key("color"));
    }

    #[test]
    fn invalid_shorthand_component_invalidates_whole_shorthand() {
        let style = resolve_single("div { margin: 1px nonsense; }");
        assert!(!style.properties.contains_key("margin-top"));
        let style = resolve_single("div { margin: 1px 2px 3px 4px 5px; }");
        assert!(!style.properties.contains_key("margin"));
        assert!(!style.properties.contains_key("margin-top"));
    }

    #[test]
    fn all_shorthand_resets_longhands_with_currentcolor_resolution() {
        let style = resolve_single(
            "div { color: rgb(1, 1, 1); border-top-color: rgb(2, 2, 2); all: initial; }",
        );
        assert_eq!(style.properties.get("color"), Some(&color_rgb(0, 0, 0)));
        // Used-value model: the `currentcolor` initial value stays live and
        // resolves against the element's own (initial black) color at use.
        assert!(matches!(
            style.properties.get("border-top-color"),
            Some(crate::computed::PropertyValue::DynamicColor(_))
        ));
        assert_eq!(
            used_color(&style, "border-top-color"),
            Some(color_rgb(0, 0, 0))
        );
    }

    #[test]
    fn post_var_substitution_is_revalidated_and_keywords_honored() {
        // nonsense substituted into color is invalid at computed-value time, not a keyword.
        let style = resolve_single("div { --x: nonsense; color: var(--x); }");
        assert!(!matches!(
            style.properties.get("color"),
            Some(crate::computed::PropertyValue::Keyword(k)) if k == "nonsense"
        ));
        // CSS-wide keyword arriving through var() fallback is honored.
        let style = resolve_single("div { color: var(--missing, initial); }");
        assert_eq!(style.properties.get("color"), Some(&color_rgb(0, 0, 0)));
    }

    #[test]
    fn custom_property_wide_keywords_at_cascaded_value_time() {
        // revert rolls the custom property back; nothing remains → fallback applies.
        let style = resolve_single(
            "div { --x: rgb(1, 1, 1); --x: revert; color: var(--x, rgb(2, 2, 2)); }",
        );
        assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
        // initial on a custom property is the guaranteed-invalid value → fallback applies.
        let style = resolve_single(
            "div { --x: rgb(1, 1, 1); --x: initial; color: var(--x, rgb(2, 2, 2)); }",
        );
        assert_eq!(style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
    }

    #[test]
    fn empty_custom_property_is_valid_empty_stream() {
        let style = resolve_single("div { --x:; color: var(--x, rgb(2, 2, 2)); }");
        assert!(style.custom_properties.contains_key("--x"));
    }

    #[test]
    fn custom_property_inherit_keyword_inherits_computed_value() {
        let tree = Rc::new(TestTree::new());
        let div = tree.add("div", None);
        let span = tree.add("span", Some(div));
        let css = "div { --x: rgb(5, 5, 5); } span { --x: inherit; color: var(--x); }";
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(span));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(5, 5, 5)));
    }

    #[test]
    fn property_registration_initial_participates() {
        let css = "@property --brand { syntax: '<color>'; inherits: false; initial-value: rgb(1, 1, 1); } div { color: var(--brand, rgb(2, 2, 2)); }";
        let style = resolve_single(css);
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn property_length_zero_canonicalizes_to_px_for_calc() {
        // Spec: CSS Properties & Values API 1 §2.4 — unitless `0` in a registered
        // `<length>` computes to `0px` so `calc(8px + var(--x) / 4)` remains a valid length.
        let css = r#"
            @property --overscroll { syntax: "<length>"; inherits: false; initial-value: 0; }
            @property --corner { syntax: "<length>"; inherits: false; initial-value: 0; }
            div {
                --inset: 8px;
                --radius: 12px;
                --gutter: calc(var(--inset) + var(--overscroll) / 4);
                --corner: calc(var(--radius) + var(--overscroll) / 4);
                margin-left: var(--gutter);
                margin-right: var(--corner);
            }
        "#;
        let style = resolve_single(css);
        let resolve_px = |prop: &str| match style.properties.get(prop) {
            Some(crate::PropertyValue::LengthPercentage(lp)) => {
                lp.resolve(&ae_css::ValueContext::default())
            }
            _ => None,
        };
        assert_eq!(resolve_px("margin-left"), Some(8.0));
        assert_eq!(resolve_px("margin-right"), Some(12.0));
    }

    #[test]
    fn uppercase_html_type_selectors_index_and_bloom_correctly() {
        let style = resolve_single("DIV { color: rgb(1, 1, 1); }");
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));

        let css = "DIV SECTION span { color: rgb(1, 1, 1); }";
        let tree = Rc::new(TestTree::new());
        let div = tree.add("div", None);
        let section = tree.add("section", Some(div));
        let span = tree.add("span", Some(section));
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(span));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn styles_no_recent_cascade_used_are_released() {
        let tree = Rc::new(TestTree::new());
        let steady = tree.add("main", None);
        let changing = tree.add("p", None);
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse("main { color: rgb(1, 1, 1) }")],
            media_env(),
        );
        let first = resolver.resolve(&tree.element(steady));
        let mut kept = Vec::new();
        for pass in 0..20 {
            tree.element(changing)
                .set_attr("style", &format!("width: {pass}px"));
            assert!(Arc::ptr_eq(
                &first,
                &resolver.resolve(&tree.element(steady))
            ));
            let _changed = resolver.resolve(&tree.element(changing));
            resolver.finish_pass();
            kept.push(resolver.sharing_cache.values().map(Vec::len).sum::<usize>());
        }
        assert_eq!(kept[5], kept[19], "a changing page adds up: {kept:?}");
    }

    #[test]
    fn sharing_does_not_merge_different_specificity_matches() {
        let css = "#x, .low { color: rgb(1, 1, 1); } .mid { color: rgb(2, 2, 2); }";
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("main", None);
        let high = tree.add("span", Some(parent));
        let low = tree.add("span", Some(parent));
        tree.element(high).set_id("x");
        tree.element(high).add_class("mid");
        tree.element(low).add_class("low");
        tree.element(low).add_class("mid");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let high_style = resolver.resolve(&tree.element(high));
        let low_style = resolver.resolve(&tree.element(low));
        assert_eq!(
            high_style.properties.get("color"),
            Some(&color_rgb(1, 1, 1))
        );
        assert_eq!(low_style.properties.get("color"), Some(&color_rgb(2, 2, 2)));
        assert!(!Arc::ptr_eq(&high_style, &low_style));
    }

    #[test]
    fn rolled_back_lower_layer_keywords_keep_meaning() {
        let css = "
          main { color: rgb(9, 9, 9); }
          @layer low { span { color: initial; } }
          @layer high { span { color: revert-layer; } }
        ";
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let span = tree.add("span", Some(main));
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        let style = resolver.resolve(&tree.element(span));
        assert_eq!(style.properties.get("color"), Some(&color_rgb(0, 0, 0)));
    }

    #[test]
    fn supports_structural_and_display_validation() {
        let style = resolve_single(
            "@supports (grid-template-columns: nonsense) { div { color: rgb(1, 1, 1); } }",
        );
        assert!(!style.properties.contains_key("color"));
        let style =
            resolve_single("@supports (display: block inline) { div { color: rgb(1, 1, 1); } }");
        assert!(!style.properties.contains_key("color"));
        // Valid display combinations still support.
        let style =
            resolve_single("@supports (display: block flow) { div { color: rgb(1, 1, 1); } }");
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn top_level_nesting_selector_behaves_as_scope() {
        let style = resolve_single("& { color: rgb(1, 1, 1); }");
        assert_eq!(style.properties.get("color"), Some(&color_rgb(1, 1, 1)));
    }

    #[test]
    fn unregistered_custom_element_is_not_defined() {
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("x-never-registered", None);
        let el = tree.element(idx);
        let namespaces = HashMap::new();
        let parsed = ae_css::selector::parse_selector_list_str("x-never-registered:defined");
        assert!(parsed.is_ok());
        if let Ok(list) = parsed {
            assert!(!crate::matcher::matches_selector_list(
                &list,
                &el,
                &crate::matcher::MatchingContext::unscoped(&namespaces)
            ));
        }
    }

    #[derive(Clone)]
    struct SvgNode {
        id: usize,
        tag: String,
        parent: Option<Rc<SvgNode>>,
    }

    impl PartialEq for SvgNode {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }

    impl Element for SvgNode {
        fn tag_name(&self) -> String {
            self.tag.clone()
        }
        fn namespace(&self) -> String {
            "http://www.w3.org/2000/svg".to_owned()
        }
        fn id(&self) -> Option<String> {
            None
        }
        fn has_class(&self, _: &str) -> bool {
            false
        }
        fn class_attr(&self) -> Option<String> {
            None
        }
        fn attribute(&self, _: &str) -> Option<String> {
            None
        }
        fn parent_element(&self) -> Option<Self> {
            self.parent.as_deref().cloned()
        }
        fn prev_sibling_element(&self) -> Option<Self> {
            None
        }
        fn next_sibling_element(&self) -> Option<Self> {
            None
        }
        fn first_child_element(&self) -> Option<Self> {
            None
        }
        fn is_empty_element(&self) -> bool {
            true
        }
        fn is_root(&self) -> bool {
            self.parent.is_none()
        }
        fn state(&self) -> crate::element::ElementState {
            crate::element::ElementState::default()
        }
    }

    #[test]
    fn has_with_bloom_descendants_siblings_and_mixed_case_svg_ancestor() {
        // P0-1a: `div:has(.a .b)` and `div:has(> .a .b)` through StyleResolver (Bloom active).
        for css in [
            "div:has(.a .b) { color: rgb(1, 2, 3); }",
            "div:has(> .a .b) { color: rgb(1, 2, 3); }",
        ] {
            let tree = Rc::new(TestTree::new());
            let div = tree.add("div", None);
            let sec = tree.add("section", Some(div));
            let span = tree.add("span", Some(sec));
            tree.element(sec).add_class("a");
            tree.element(span).add_class("b");
            let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
            let style = resolver.resolve(&tree.element(div));
            assert_eq!(style.get("color"), Some(&color_rgb(1, 2, 3)), "{css}");
        }

        // P0-1c: `div:has(+ .a .b)` and `div:has(~ .a > .b)` and `div:has(+ .a + .b)`.
        {
            let tree = Rc::new(TestTree::new());
            let root = tree.add("main", None);
            let div = tree.add("div", Some(root));
            let sec = tree.add("section", Some(root));
            let span = tree.add("span", Some(sec));
            let tail = tree.add("aside", Some(root));
            tree.element(sec).add_class("a");
            tree.element(span).add_class("b");
            tree.element(tail).add_class("c");

            let mut r1 = StyleResolver::new(
                &[Stylesheet::parse(
                    "div:has(+ .a .b) { color: rgb(1, 2, 3); }",
                )],
                media_env(),
            );
            assert_eq!(
                r1.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(1, 2, 3))
            );

            let mut r2 = StyleResolver::new(
                &[Stylesheet::parse(
                    "div:has(+ .a + .c) { color: rgb(4, 5, 6); }",
                )],
                media_env(),
            );
            assert_eq!(
                r2.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(4, 5, 6))
            );
        }
        {
            let tree = Rc::new(TestTree::new());
            let root = tree.add("main", None);
            let div = tree.add("div", Some(root));
            let _mid = tree.add("p", Some(root));
            let sec = tree.add("section", Some(root));
            let span = tree.add("span", Some(sec));
            tree.element(sec).add_class("a");
            tree.element(span).add_class("b");
            let mut resolver = StyleResolver::new(
                &[Stylesheet::parse(
                    "div:has(~ .a > .b) { color: rgb(7, 8, 9); }",
                )],
                media_env(),
            );
            assert_eq!(
                resolver.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(7, 8, 9))
            );
        }

        // P0-1b: Bloom filter handles mixed-case SVG ancestor `<linearGradient>`.
        let svg = Rc::new(SvgNode {
            id: 1,
            tag: "svg".to_owned(),
            parent: None,
        });
        let grad = Rc::new(SvgNode {
            id: 2,
            tag: "linearGradient".to_owned(),
            parent: Some(Rc::clone(&svg)),
        });
        let stop = SvgNode {
            id: 3,
            tag: "stop".to_owned(),
            parent: Some(Rc::clone(&grad)),
        };
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "svg linearGradient stop { color: rgb(1, 2, 3); }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&stop).get("color"),
            Some(&color_rgb(1, 2, 3))
        );
    }

    #[test]
    fn conditional_layer_ordering_user_sheet_and_invalid_layer_block() {
        // P0-2: False @media @layer a must not claim early order against @layer b (#x) then @layer a (div).
        let css = "
            @media (width: 1px) { @layer a { } }
            @layer b { #x { color: rgb(1, 1, 1); } }
            @layer a { div { color: rgb(2, 2, 2); } }
        ";
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        tree.element(idx).set_id("x");
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        assert_eq!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(2, 2, 2))
        );

        // False @media @layer a followed by `@layer b, a;` -> a beats b even when b's rule is later.
        let style = resolve_single(
            "@media (width: 1px) { @layer a {} } @layer b, a; @layer a { div { color: rgb(2, 2, 2); } } @layer b { div { color: rgb(1, 1, 1); } }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(2, 2, 2)));

        // add_user_sheet also respects conditional @layer gating.
        let user_sheet = Stylesheet::parse(
            "@media (width: 1px) { @layer u1 { } } @layer u2 { #x { color: rgb(1, 1, 1); } } @layer u1 { div { color: rgb(2, 2, 2); } }",
        );
        let mut resolver = StyleResolver::new(&[], media_env());
        resolver.add_user_sheet(user_sheet);
        assert_eq!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(2, 2, 2))
        );

        // Invalid `@layer a, b { ... }` is discarded.
        let style = resolve_single("@layer a, b { div { color: rgb(1, 1, 1); } }");
        assert!(style.get("color").is_none());
    }

    #[test]
    fn shorthand_atomicity_all_and_core_property_grammars() {
        let style = resolve_single("div { all: red; }");
        assert!(style.get("color").is_none());
        let style = resolve_single("@supports (all: red) { div { color: rgb(1, 1, 1); } }");
        assert!(style.get("color").is_none());
        let style = resolve_single("div { overflow: hidden bogus; }");
        assert!(style.get("overflow-x").is_none() && style.get("overflow-y").is_none());
        let style = resolve_single("div { overflow: hidden auto scroll; }");
        assert!(style.get("overflow").is_none() && style.get("overflow-x").is_none());
        let style = resolve_single(
            "div { gap: 10px 20px; overscroll-behavior: contain; font-size: medium; line-height: 20px; }",
        );
        assert!(style.get("row-gap").is_some());
        assert!(style.get("column-gap").is_some());
        assert_eq!(
            style.get("overscroll-behavior-x"),
            Some(&crate::computed::PropertyValue::Keyword(
                "contain".to_owned()
            ))
        );
        assert_eq!(
            style.get("font-size"),
            Some(&crate::computed::PropertyValue::Keyword(
                "medium".to_owned()
            ))
        );
        assert!(style.get("line-height").is_some());
    }

    #[test]
    fn revert_and_revert_layer_inline_chained_user_important_and_custom() {
        // Inline `color: revert-layer` rolls back only inline, preserving unlayered author rule.
        {
            let tree = Rc::new(TestTree::new());
            let idx = tree.add("div", None);
            let el = tree.element(idx);
            el.set_attr("style", "color: revert-layer");
            let mut resolver = StyleResolver::new(
                &[Stylesheet::parse("div { color: rgb(1, 1, 1); }")],
                media_env(),
            );
            assert_eq!(
                resolver.resolve(&el).get("color"),
                Some(&color_rgb(1, 1, 1))
            );
        }

        // Chained 3-layer `revert-layer` resolves all the way down to layer a.
        {
            let style = resolve_single(
                "@layer a { div { color: rgb(1, 1, 1); } }
                 @layer b { div { color: revert-layer; } }
                 @layer c { div { color: revert-layer; } }",
            );
            assert_eq!(style.get("color"), Some(&color_rgb(1, 1, 1)));
        }

        // User !important `revert` excludes BOTH User and Author (including Author !important).
        {
            let author = Stylesheet::parse("div { color: rgb(255, 0, 0) !important; }");
            let user = Stylesheet::parse("div { color: revert !important; }");
            let tree = Rc::new(TestTree::new());
            let idx = tree.add("div", None);
            let mut resolver = StyleResolver::new(&[author], media_env());
            resolver.add_user_sheet(user);
            assert_ne!(
                resolver.resolve(&tree.element(idx)).get("color"),
                Some(&color_rgb(255, 0, 0))
            );
        }

        // Custom property `revert-layer` with no lower layer inherits from parent (unset semantics).
        {
            let css = "
                main { --x: rgb(7, 8, 9); }
                @layer a { div { --x: revert-layer; color: var(--x, rgb(2, 2, 2)); } }
            ";
            let tree = Rc::new(TestTree::new());
            let main = tree.add("main", None);
            let div = tree.add("div", Some(main));
            let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
            assert_eq!(
                resolver.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(7, 8, 9))
            );
        }
    }

    #[test]
    fn currentcolor_and_at_property_validation_last_wins_and_gating() {
        // Explicit `border-top-color: currentcolor` stays live and resolves
        // to the element's computed `color` at used-value time.
        let style =
            resolve_single("div { color: rgb(200, 10, 20); border-top-color: currentcolor; }");
        assert!(matches!(
            style.get("border-top-color"),
            Some(crate::computed::PropertyValue::DynamicColor(_))
        ));
        assert_eq!(
            used_color(&style, "border-top-color"),
            Some(color_rgb(200, 10, 20))
        );

        // `color: currentcolor` inherits parent's `color` (CSS Color 4 §4.4).
        {
            let tree = Rc::new(TestTree::new());
            let main = tree.add("main", None);
            let div = tree.add("div", Some(main));
            let mut resolver = StyleResolver::new(
                &[Stylesheet::parse(
                    "main { color: rgb(200, 10, 20); } div { color: currentcolor; }",
                )],
                media_env(),
            );
            assert_eq!(
                resolver.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(200, 10, 20))
            );
        }

        // `@property` rejects invalid direct and post-var() values, falling back to initial-value.
        let style = resolve_single(
            "@property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(1, 2, 3); }
             div { --accent: not-a-color; color: var(--accent, rgb(9, 9, 9)); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(1, 2, 3)));

        let style = resolve_single(
            "@property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(1, 2, 3); }
             div { --raw: not-a-color; --accent: var(--raw); color: var(--accent, rgb(9, 9, 9)); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(1, 2, 3)));

        // `@property` with `inherits: true` falls back to parent's valid value when child is invalid.
        {
            let tree = Rc::new(TestTree::new());
            let main = tree.add("main", None);
            let div = tree.add("div", Some(main));
            let css = "
                @property --accent { syntax: '<color>'; inherits: true; initial-value: rgb(1, 2, 3); }
                main { --accent: rgb(4, 5, 6); }
                div { --accent: not-a-color; color: var(--accent, rgb(9, 9, 9)); }
            ";
            let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
            assert_eq!(
                resolver.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(4, 5, 6))
            );
        }

        // Last-wins across stylesheets.
        {
            let s1 = Stylesheet::parse(
                "@property --p { syntax: '<color>'; inherits: false; initial-value: rgb(1, 1, 1); }",
            );
            let s2 = Stylesheet::parse(
                "@property --p { syntax: '<color>'; inherits: false; initial-value: rgb(2, 2, 2); } div { color: var(--p); }",
            );
            let tree = Rc::new(TestTree::new());
            let idx = tree.add("div", None);
            let mut resolver = StyleResolver::new(&[s1, s2], media_env());
            assert_eq!(
                resolver.resolve(&tree.element(idx)).get("color"),
                Some(&color_rgb(2, 2, 2))
            );
        }

        // `@property` inside false `@media` is inactive.
        let style = resolve_single(
            "@media (width: 1px) { @property --g { syntax: '<color>'; inherits: false; initial-value: rgb(1, 1, 1); } }
             div { color: var(--g, rgb(2, 2, 2)); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(2, 2, 2)));
    }

    #[test]
    fn scope_comma_relative_scope_limit_and_nested_not_ampersand() {
        // P0-6a: `@scope (.card) { > div, > span { ... } }`
        {
            let tree = Rc::new(TestTree::new());
            let card = tree.add("section", None);
            let div = tree.add("div", Some(card));
            let span = tree.add("span", Some(card));
            tree.element(card).add_class("card");
            let mut resolver = StyleResolver::new(
                &[Stylesheet::parse(
                    "@scope (.card) { > div, > span { color: rgb(1, 2, 3); } }",
                )],
                media_env(),
            );
            assert_eq!(
                resolver.resolve(&tree.element(div)).get("color"),
                Some(&color_rgb(1, 2, 3))
            );
            assert_eq!(
                resolver.resolve(&tree.element(span)).get("color"),
                Some(&color_rgb(1, 2, 3))
            );
        }

        // P0-6b: `@scope (.card) to (:scope > .limit)`
        {
            let tree = Rc::new(TestTree::new());
            let card = tree.add("section", None);
            let lim = tree.add("div", Some(card));
            let p_in_lim = tree.add("p", Some(lim));
            let p_direct = tree.add("p", Some(card));
            tree.element(card).add_class("card");
            tree.element(lim).add_class("limit");
            let mut resolver = StyleResolver::new(
                &[Stylesheet::parse(
                    "@scope (.card) to (:scope > .limit) { p { color: rgb(1, 2, 3); } }",
                )],
                media_env(),
            );
            assert_eq!(
                resolver.resolve(&tree.element(p_direct)).get("color"),
                Some(&color_rgb(1, 2, 3))
            );
            assert!(
                resolver
                    .resolve(&tree.element(p_in_lim))
                    .get("color")
                    .is_none()
            );
        }

        // P0-6c: CSS Nesting `.card { :not(&) { ... } }`
        {
            let tree = Rc::new(TestTree::new());
            let card = tree.add("div", None);
            let child_not_card = tree.add("span", Some(card));
            let child_also_card = tree.add("div", Some(card));
            tree.element(card).add_class("card");
            tree.element(child_also_card).add_class("card");
            let mut resolver = StyleResolver::new(
                &[Stylesheet::parse(
                    ".card { :not(&) { color: rgb(1, 2, 3); } }",
                )],
                media_env(),
            );
            assert_eq!(
                resolver.resolve(&tree.element(child_not_card)).get("color"),
                Some(&color_rgb(1, 2, 3))
            );
            assert!(
                resolver
                    .resolve(&tree.element(child_also_card))
                    .get("color")
                    .is_none()
            );
        }
    }

    #[test]
    fn all_var_substitution_stays_a_css_wide_keyword() {
        // Spec: CSS Cascade Level 5 §3.3 — `all: var(--x)` that substitutes to a non-keyword
        // is invalid at computed-value time for every longhand. It must not paint `color`
        // red just because `color` accepts that token.
        let style = resolve_single(
            "div { color: rgb(1, 2, 3); background-color: rgb(4, 5, 6); --x: red; all: var(--x); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 0)));
        assert_eq!(
            style.get("background-color"),
            Some(&crate::computed::PropertyValue::Color(
                ae_css::color::Rgba::from_u8(0, 0, 0, 0)
            ))
        );

        // A keyword arriving through var() still applies to every longhand.
        let tree = Rc::new(TestTree::new());
        let main = tree.add("main", None);
        let div = tree.add("div", Some(main));
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "main { color: rgb(4, 5, 6); } div { --x: inherit; all: var(--x); }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(div)).get("color"),
            Some(&color_rgb(4, 5, 6))
        );
    }

    #[test]
    fn property_syntax_multipliers_idents_and_unknown_types() {
        // `<color>+` checks every item. A non-color invalidates the value back to initial.
        let style = resolve_single(
            "@property --accent { syntax: \"<color>+\"; inherits: false; initial-value: rgb(1, 2, 3); }
             div { --accent: red not-a-color; }",
        );
        let accent = style
            .custom_properties
            .get("--accent")
            .cloned()
            .unwrap_or_default();
        assert!(
            ae_css::color::parse_color_from_values(&accent).is_ok(),
            "invalid <color>+ must fall back to the initial color"
        );

        // Keyword literals are case-sensitive (Properties and Values API §5.1).
        let style = resolve_single(
            "@property --k { syntax: \"Red\"; inherits: false; initial-value: Red; }
             div { --k: red; }",
        );
        assert_eq!(
            custom_ident(&style, "--k").as_deref(),
            Some("Red"),
            "red must not match the literal syntax Red"
        );
        let style = resolve_single(
            "@property --k { syntax: \"Red\"; inherits: false; initial-value: Red; }
             div { --k: Red; }",
        );
        assert_eq!(custom_ident(&style, "--k").as_deref(), Some("Red"));

        // `<integer>` rejects `1.5` and the non-integer token `1.0`.
        let style = resolve_single(
            "@property --i { syntax: \"<integer>\"; inherits: false; initial-value: 2; }
             div { --i: 1.5; }",
        );
        assert_eq!(custom_number(&style, "--i"), Some(2.0));

        // Unknown syntax and a multiplier separated by whitespace invalidate the registration.
        let style = resolve_single(
            "@property --img { syntax: \"<image>\"; inherits: false; initial-value: none; }
             div { color: var(--img, rgb(2, 2, 2)); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(2, 2, 2)));
        let style = resolve_single(
            "@property --g { syntax: \"<length> +\"; inherits: false; initial-value: 1px; }
             div { color: var(--g, rgb(3, 3, 3)); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(3, 3, 3)));

        // A real comma-separated length list is kept (whitespace tokens included).
        let style = resolve_single(
            "@property --g { syntax: \"<length>#\"; inherits: false; initial-value: 1px; }
             div { --g: 2px, 3px; }",
        );
        let dimensions = style.custom_properties.get("--g").map_or(0, |tokens| {
            tokens
                .iter()
                .filter(|token| {
                    matches!(
                        token,
                        ComponentValue::PreservedToken(Token::Dimension { .. })
                    )
                })
                .count()
        });
        assert_eq!(dimensions, 2);
    }

    #[test]
    fn inline_comment_does_not_share_a_serialized_style() {
        let tree = Rc::new(TestTree::new());
        let parent = tree.add("div", None);
        let first_idx = tree.add("span", Some(parent));
        let second_idx = tree.add("span", Some(parent));
        tree.element(first_idx).set_attr("style", "color:red");
        tree.element(second_idx).set_attr("style", "color:re/**/d");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse("span { color: rgb(0, 0, 255); }")],
            media_env(),
        );
        let first = resolver.resolve(&tree.element(first_idx));
        let second = resolver.resolve(&tree.element(second_idx));
        assert_eq!(first.get("color"), Some(&color_rgb(255, 0, 0)));
        assert_eq!(second.get("color"), Some(&color_rgb(0, 0, 255)));
        assert!(!Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn cyclic_custom_property_fallback_stays_invalid() {
        let style = resolve_single("div { --a: var(--a, red); color: var(--a, rgb(0, 0, 255)); }");
        assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 255)));
        assert!(style.custom("--a").is_none());
    }

    #[test]
    fn var_shorthand_expands_after_substitution() {
        let style = resolve_single("div { --gap: 10px 20px; gap: var(--gap); }");
        assert_eq!(style.get("row-gap"), Some(&px(10.0)));
        assert_eq!(style.get("column-gap"), Some(&px(20.0)));
        let style = resolve_single("div { --m: 1px 2px 3px 4px; margin: var(--m); }");
        assert_eq!(style.get("margin-top"), Some(&px(1.0)));
        assert_eq!(style.get("margin-right"), Some(&px(2.0)));
        assert_eq!(style.get("margin-bottom"), Some(&px(3.0)));
        assert_eq!(style.get("margin-left"), Some(&px(4.0)));
        let style = resolve_single("div { row-gap: 5px; --gap: bogus; gap: var(--gap); }");
        assert!(style.get("row-gap").is_none());
    }

    #[test]
    fn important_revert_layer_skips_the_interval_to_the_earlier_layer() {
        let style = resolve_single(
            "@layer a { div { color: rgb(0, 128, 0); } }
             @layer b { div { color: revert-layer !important; } }
             div { color: rgb(255, 0, 0); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(0, 128, 0)));
        let style = resolve_single(
            "@layer a { div { --x: rgb(0, 128, 0); } }
             @layer b { div { --x: revert-layer !important; } }
             div { --x: rgb(255, 0, 0); color: var(--x); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(0, 128, 0)));
    }

    #[test]
    fn container_layer_order_survives_and_media_rebuilds_the_cache() {
        let style = resolve_single(
            "@container (400px < width < 800px) { @layer a; }
             @layer b { div { color: rgb(1, 1, 1); } }
             @layer a { div { color: rgb(2, 2, 2); } }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(1, 1, 1)));

        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@media (min-width: 2000px) { @layer early {} }
                 @layer late { div { color: rgb(1, 1, 1); } }
                 @layer early { div { color: rgb(2, 2, 2); } }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(2, 2, 2))
        );
        let mut wide = media_env();
        wide.width = 3000.0;
        resolver.set_media(wide);
        assert_eq!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(1, 1, 1))
        );

        let narrow = resolve_single(
            "@media (min-width: 2000px) {
                @property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(9, 0, 0); }
             }
             div { color: var(--accent, rgb(0, 0, 255)); }",
        );
        assert_eq!(narrow.get("color"), Some(&color_rgb(0, 0, 255)));
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@media (min-width: 2000px) {
                    @property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(9, 0, 0); }
                 }
                 div { color: var(--accent, rgb(0, 0, 255)); }",
            )],
            media_env(),
        );
        let mut wide = media_env();
        wide.width = 3000.0;
        resolver.set_media(wide);
        assert_eq!(
            resolver.resolve(&tree.element(idx)).get("color"),
            Some(&color_rgb(9, 0, 0))
        );

        let hidden = resolve_single(
            "@container (400px < width < 800px) {
                @property --accent { syntax: '<color>'; inherits: false; initial-value: rgb(9, 0, 0); }
             }
             div { color: var(--accent, rgb(0, 0, 255)); }",
        );
        assert_eq!(hidden.get("color"), Some(&color_rgb(0, 0, 255)));
    }

    #[test]
    fn scope_keeps_the_closest_root_that_matches() {
        let tree = Rc::new(TestTree::new());
        let outer = tree.add("section", None);
        let middle = tree.add("div", Some(outer));
        let inner = tree.add("section", Some(middle));
        let target = tree.add("p", Some(inner));
        tree.element(outer).add_class("root");
        tree.element(inner).add_class("root");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@scope (.root) { :scope > div p { color: rgb(255, 0, 0); } }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(target)).get("color"),
            Some(&color_rgb(255, 0, 0))
        );

        let tree = Rc::new(TestTree::new());
        let outer = tree.add("section", None);
        let inner_a = tree.add("div", Some(outer));
        let stop = tree.add("div", Some(inner_a));
        let blocked = tree.add("p", Some(stop));
        let inner_b = tree.add("div", Some(outer));
        let open = tree.add("p", Some(inner_b));
        tree.element(outer).add_class("outer");
        tree.element(inner_a).add_class("inner");
        tree.element(inner_b).add_class("inner");
        tree.element(stop).add_class("stop");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@scope (.outer) to (.stop) { @scope (:scope > .inner) { p { color: rgb(255, 0, 0); } } }",
            )],
            media_env(),
        );
        assert!(
            resolver
                .resolve(&tree.element(blocked))
                .get("color")
                .is_none()
        );
        assert_eq!(
            resolver.resolve(&tree.element(open)).get("color"),
            Some(&color_rgb(255, 0, 0))
        );

        let tree = Rc::new(TestTree::new());
        let outer = tree.add("section", None);
        let inner_el = tree.add("div", Some(outer));
        let closer = tree.add("section", Some(inner_el));
        let target = tree.add("p", Some(closer));
        tree.element(outer).add_class("outer");
        tree.element(closer).add_class("outer");
        tree.element(inner_el).add_class("inner");
        let mut resolver = StyleResolver::new(
            &[Stylesheet::parse(
                "@scope (.outer) { @scope (:scope > .inner) { p { color: rgb(4, 0, 0); } } }",
            )],
            media_env(),
        );
        assert_eq!(
            resolver.resolve(&tree.element(target)).get("color"),
            Some(&color_rgb(4, 0, 0))
        );
    }

    #[test]
    fn empty_var_fallback_and_ill_formed_var_at_computed_value_time() {
        let style = resolve_single("div { color: var(--missing,) red; }");
        assert_eq!(style.get("color"), Some(&color_rgb(255, 0, 0)));
        let style =
            resolve_single("div { --x: red; color: rgb(0, 0, 255); color: var(--x junk); }");
        assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 255)));
        let style = resolve_single(
            "div { --x: red; --y: var(--x junk); color: var(--y, rgb(0, 0, 255)); }",
        );
        assert_eq!(style.get("color"), Some(&color_rgb(0, 0, 255)));
    }

    #[test]
    fn all_resets_transform_and_background_resets_omitted_longhands() {
        let style = resolve_single("div { transform: rotate(15deg); all: initial; }");
        assert_eq!(
            style.get("transform"),
            Some(&crate::computed::PropertyValue::Keyword("none".to_owned()))
        );
        let style = resolve_single("div { background-color: red; background: blue; }");
        assert_eq!(style.get("background-color"), Some(&color_rgb(0, 0, 255)));
        assert_eq!(
            style.get("background-image"),
            Some(&crate::computed::PropertyValue::Keyword("none".to_owned()))
        );
    }

    #[test]
    fn env_safe_area_and_fallbacks_substitute_in_calc_and_shorthands() {
        // Spec: CSS Environment Variables 1 §2 — known safe-area insets resolve to 0px;
        // unknown env() variables use their fallback or invalidate the declaration.
        let style = resolve_single(
            "div { --frame: 12px; padding: calc(var(--frame) + 12px + env(safe-area-inset-top)) 14px 0; margin-top: env(unknown-inset, 18px); margin-bottom: 10px; margin-bottom: env(unknown-no-fallback); }",
        );
        let ctx = ae_css::values::ValueContext::default();
        let pad_top = match style.get("padding-top") {
            Some(crate::computed::PropertyValue::LengthPercentage(lp)) => lp.resolve(&ctx),
            _ => None,
        };
        assert_eq!(pad_top, Some(24.0));
        let margin_top = match style.get("margin-top") {
            Some(crate::computed::PropertyValue::LengthPercentage(lp)) => lp.resolve(&ctx),
            _ => None,
        };
        assert_eq!(margin_top, Some(18.0));
        // Unknown env() without fallback is invalid at computed-value time (resets to initial 0px).
        assert_ne!(
            style.get("margin-bottom"),
            Some(&crate::computed::PropertyValue::LengthPercentage(
                ae_css::values::LengthPercentage::Length(10.0, ae_css::values::LengthUnit::Px)
            ))
        );
    }

    #[test]
    fn viewport_units_in_font_size_resolve_against_media_environment() {
        // Spec: CSS Values 4 §5.1.2 — vw/vh/svh in font-size and clamp() resolve
        // against the active MediaEnvironment viewport dimensions.
        let tree = Rc::new(TestTree::new());
        let root = tree.add("html", None);
        let h1 = tree.add("h1", Some(root));
        let h2 = tree.add("h2", Some(root));
        let sheet = Stylesheet::parse(
            "h1 { font-size: clamp(44px, 5.4vw, 96px); } h2 { font-size: 8.9vw; }",
        );
        let env = MediaEnvironment {
            width: 1280.0,
            height: 800.0,
            ..MediaEnvironment::default()
        };
        let mut resolver = StyleResolver::new(&[sheet], env);
        let h1_style = resolver.resolve(&tree.element(h1));
        let h2_style = resolver.resolve(&tree.element(h2));
        assert!((h1_style.font_size_px().unwrap_or(0.0) - 69.12).abs() < 0.01);
        assert!((h2_style.font_size_px().unwrap_or(0.0) - 113.92).abs() < 0.01);
        assert_eq!(h1_style.viewport_width, Some(1280.0));
        assert_eq!(h1_style.viewport_height, Some(800.0));
    }

    #[test]
    fn content_attr_resolves_per_element_without_poisoning_style_sharing() {
        // Spec: CSS Values 4 §4.3 & CSS Generated Content 3 §2.1 — `content: attr(...)`
        // resolves against each originating element's attribute (defaulting to "" or
        // explicit fallback when absent) without breaking shared pseudo styles.
        let tree = Rc::new(TestTree::new());
        let root = tree.add("div", None);
        let btn_a = tree.add("button", Some(root));
        tree.element(btn_a).set_attr("text", "Get Started");
        let btn_b = tree.add("button", Some(root));
        tree.element(btn_b).set_attr("text", "Learn More");
        let btn_c = tree.add("button", Some(root));

        let sheet = Stylesheet::parse(
            "button::before { content: attr(text); } \
             button::after { content: \"[\" attr(text, \"default\") \"]\"; }",
        );
        let mut resolver = StyleResolver::new(&[sheet], MediaEnvironment::default());

        let a_el = tree.element(btn_a);
        let b_el = tree.element(btn_b);
        let c_el = tree.element(btn_c);
        let a_style = resolver.resolve(&a_el);
        let b_style = resolver.resolve(&b_el);
        let c_style = resolver.resolve(&c_el);

        let a_before = resolver.resolve_before(&a_el, &a_style);
        let b_before = resolver.resolve_before(&b_el, &b_style);
        let c_before = resolver.resolve_before(&c_el, &c_style);
        assert_eq!(
            a_before
                .as_deref()
                .and_then(crate::computed::generated_string_content)
                .as_deref(),
            Some("Get Started")
        );
        assert_eq!(
            b_before
                .as_deref()
                .and_then(crate::computed::generated_string_content)
                .as_deref(),
            Some("Learn More")
        );
        assert_eq!(
            c_before
                .as_deref()
                .and_then(crate::computed::generated_string_content)
                .as_deref(),
            Some("")
        );

        let a_after = resolver.resolve_after(&a_el, &a_style);
        let c_after = resolver.resolve_after(&c_el, &c_style);
        assert_eq!(
            a_after
                .as_deref()
                .and_then(crate::computed::generated_string_content)
                .as_deref(),
            Some("[Get Started]")
        );
        assert_eq!(
            c_after
                .as_deref()
                .and_then(crate::computed::generated_string_content)
                .as_deref(),
            Some("[default]")
        );
    }

    #[test]
    fn cached_scope_matching_preserves_proximity_limits_and_scope_pseudo() {
        // Spec: CSS Cascade Level 6 §3.5 — verifies per-element scope caching,
        // selector-first short-circuiting, Bloom pruning, `:scope` roots, and
        // `to (...)` limits across mixed scoped rules sharing one scope group.
        let css = r"
            @scope (.outer) {
                .leaf { --a: outer; color: rgb(255, 0, 0); }
                :scope > .leaf { --direct: outer; }
            }
            @scope (.inner) to (.hole) {
                .leaf { --a: inner; color: rgb(0, 128, 0); }
                :scope > .leaf { --direct: inner; }
                .unmatched { --never: 1; }
            }
            @scope (.absent-ancestor) {
                .leaf { --absent: bad; }
                :scope .leaf { --absent-scoped: bad; }
            }
        ";
        let tree = Rc::new(TestTree::new());
        let root = tree.add("div", None);
        tree.element(root).add_class("outer");
        let inner = tree.add("div", Some(root));
        tree.element(inner).add_class("inner");
        let leaf_in_inner = tree.add("span", Some(inner));
        tree.element(leaf_in_inner).add_class("leaf");
        let hole = tree.add("div", Some(inner));
        tree.element(hole).add_class("hole");
        let leaf_in_hole = tree.add("span", Some(hole));
        tree.element(leaf_in_hole).add_class("leaf");

        let sheet = Stylesheet::parse(css);
        let mut resolver = StyleResolver::new(&[sheet], MediaEnvironment::default());

        let s_inner = resolver.resolve(&tree.element(leaf_in_inner));
        assert_eq!(custom_ident(&s_inner, "--a").as_deref(), Some("inner"));
        assert_eq!(custom_ident(&s_inner, "--direct").as_deref(), Some("inner"));
        assert_eq!(custom_ident(&s_inner, "--absent"), None);
        assert_eq!(custom_ident(&s_inner, "--absent-scoped"), None);

        // Inside `.hole`, `.inner`'s scope limit blocks `.inner` so `.outer` wins.
        let s_hole = resolver.resolve(&tree.element(leaf_in_hole));
        assert_eq!(custom_ident(&s_hole, "--a").as_deref(), Some("outer"));
        assert_eq!(custom_ident(&s_hole, "--direct"), None);
        assert_eq!(custom_ident(&s_hole, "--absent"), None);
    }

    fn custom_ident(style: &ComputedStyle, name: &str) -> Option<String> {
        match style.custom_properties.get(name).map(Vec::as_slice) {
            Some([ComponentValue::PreservedToken(Token::Ident(ident))]) => Some(ident.clone()),
            _ => None,
        }
    }

    fn custom_number(style: &ComputedStyle, name: &str) -> Option<f64> {
        match style.custom_properties.get(name).map(Vec::as_slice) {
            Some([ComponentValue::PreservedToken(Token::Number { value, .. })]) => Some(*value),
            _ => None,
        }
    }
}
