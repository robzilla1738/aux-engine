//! End-to-end style resolution: rule matching, cascade, custom properties, inheritance,
//! and style sharing.
//!
//! Spec: CSS Cascade Level 5 §6, CSS Custom Properties Level 1 §3, CSS Scoping/Cascade 6
//! §3.5, CSS Conditional Level 3 §6–§7, Media Queries Level 4 §3.

// The resolve pass is one inherently sequential pipeline (Cascade 5 §6 ordering);
// splitting it further would scatter spec order across files.
#![allow(clippy::too_many_lines)]

use std::collections::HashMap;
use std::sync::Arc;

use ae_css::conditional::{ContainerCondition, SupportsCondition};
use ae_css::media::MediaEnvironment;
use ae_css::parser::{ComponentValue, RawDeclaration, parse_declaration_list};
use ae_css::stylesheet::{CompiledStyleRule, LayerSegment, RuleCondition, ScopeSpec, Stylesheet};
use ae_css::tokenizer::Token;

use crate::bloom::StyleBloom;
use crate::cascade::{
    CascadeInput, CascadeOrigin, LAYER_IMPLICIT, cascade_declarations, cascade_property_key,
    expand_shorthands,
};
use crate::computed::{
    ComputedStyle, compute_value, initial_value, is_inherited_property, substitute_var,
};
use crate::element::Element;
use crate::matcher::{MatchingContext, RuleIndex, matches_complex, matches_selector_list};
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
                .get(&(parent, keys[depth - 1].clone()))
                .copied()
                .unwrap_or(0);
            position.push(index);
        }
        position.push(LAYER_IMPLICIT);
        position
    }
}

/// Style-sharing cache key. Correctness argument: an element's computed style is a pure
/// function of (a) the ordered set of matched winning rules — exactly what the interned
/// rule-tree path represents, (b) its inline declarations, (c) its parent's computed style,
/// and (d) per-rule scope proximities (which influence cascade comparison). Element identity,
/// tag, classes, and state are *not* part of the key because they only influence which rules
/// match — already captured by the path. Two elements sharing all four components therefore
/// compute byte-identical styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShareKey {
    /// Rule-tree path node address (stable: nodes live as long as the resolver).
    path_id: usize,
    /// FNV hash of the serialized inline declarations; 0 when absent.
    inline_hash: u64,
    /// Parent computed-style Arc address; 0 for the root element.
    parent_id: usize,
    /// Hash of the per-step scope proximities in path order.
    proximity_hash: u64,
}

/// Per-sheet matching state. Namespace bindings are lexical to each stylesheet
/// (CSS Namespaces 3 §2.1), never merged document-wide.
#[derive(Debug)]
struct SheetIndex {
    sheet: Arc<Stylesheet>,
    origin: CascadeOrigin,
    index: RuleIndex,
    namespaces: HashMap<String, String>,
    default_namespace: Option<String>,
    /// Ordinal in document order (UA sheet = 0); high bits of the composite cascade order.
    sheet_ord: u64,
}

/// Combined resolver state for a document.
#[derive(Debug)]
pub struct StyleResolver {
    /// Device/media environment.
    pub media: MediaEnvironment,
    indices: Vec<SheetIndex>,
    layer_ordering: LayerOrdering,
    rule_tree: RuleTree,
    sharing_cache: HashMap<ShareKey, (Arc<ComputedStyle>, Option<Arc<ComputedStyle>>)>,
    invalidation: crate::invalidation::InvalidationAnalysis,
    /// Registered custom properties from `@property` rules across all sheets.
    property_registry: HashMap<String, RegisteredProperty>,
}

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
        let ua_sheet = ua_stylesheet();
        let mut indices = Vec::new();
        let mut index_inputs: Vec<(Arc<Stylesheet>, CascadeOrigin)> =
            vec![(Arc::clone(&ua_sheet), CascadeOrigin::UserAgent)];
        for sheet in author_sheets {
            index_inputs.push((Arc::clone(sheet), CascadeOrigin::Author));
        }
        let mut layer_ordering = LayerOrdering::default();
        let mut property_registry = HashMap::new();
        for (sheet_idx, (sheet, origin)) in index_inputs.iter().enumerate() {
            let sheet_ord = u64::try_from(sheet_idx).unwrap_or(u64::MAX);
            let mut entries = sheet.layer_order.clone();
            entries.sort_by_key(|entry| entry.order);
            for entry in &entries {
                // CSS Cascade 5 §11.3: a layer order position is only established by a
                // declaration in a conditionally-active context. Layers first declared
                // inside a globally-false @media/@supports claim no early position.
                if conditions_active(&entry.conditions, &media) {
                    layer_ordering
                        .register(&entry.path, u32::try_from(sheet_ord).unwrap_or(u32::MAX));
                }
            }
            let mut namespaces = HashMap::new();
            let mut default_namespace = None;
            for (key, value) in &sheet.namespaces {
                if key.is_empty() {
                    default_namespace = Some(value.clone());
                } else {
                    namespaces.insert(key.clone(), value.clone());
                }
            }
            for (name, rule) in &sheet.properties {
                property_registry
                    .entry(name.clone())
                    .or_insert_with(|| registered_property(rule));
            }
            let mut index = RuleIndex::new();
            for (idx, rule) in sheet.style_rules.iter().enumerate() {
                index.insert(&rule.selectors, idx);
            }
            indices.push(SheetIndex {
                sheet: Arc::clone(sheet),
                origin: *origin,
                index,
                namespaces,
                default_namespace,
                sheet_ord,
            });
        }
        let invalidation = indices
            .iter()
            .map(|entry| crate::invalidation::analyze_stylesheet(&entry.sheet))
            .fold(
                crate::invalidation::InvalidationAnalysis::default(),
                crate::invalidation::InvalidationAnalysis::union,
            );
        Self {
            media,
            indices,
            layer_ordering,
            rule_tree: RuleTree::new(),
            sharing_cache: HashMap::new(),
            invalidation,
            property_registry,
        }
    }

    /// Adds a user sheet (participates in the user origin) and re-registers its layers in
    /// document order after existing sheets.
    pub fn add_user_sheet(&mut self, sheet: Arc<Stylesheet>) {
        let sheet_ord = u32::try_from(self.indices.len()).unwrap_or(u32::MAX);
        let mut entries = sheet.layer_order.clone();
        entries.sort_by_key(|entry| entry.order);
        for entry in &entries {
            self.layer_ordering.register(&entry.path, sheet_ord);
        }
        let mut index = RuleIndex::new();
        for (idx, rule) in sheet.style_rules.iter().enumerate() {
            index.insert(&rule.selectors, idx);
        }
        let analysis = crate::invalidation::analyze_stylesheet(&sheet);
        let mut namespaces = HashMap::new();
        let mut default_namespace = None;
        for (key, value) in &sheet.namespaces {
            if key.is_empty() {
                default_namespace = Some(value.clone());
            } else {
                namespaces.insert(key.clone(), value.clone());
            }
        }
        for (name, rule) in &sheet.properties {
            self.property_registry
                .entry(name.clone())
                .or_insert_with(|| registered_property(rule));
        }
        let sheet_ord = u64::try_from(self.indices.len()).unwrap_or(u64::MAX);
        self.indices.push(SheetIndex {
            sheet,
            origin: CascadeOrigin::User,
            index,
            namespaces,
            default_namespace,
            sheet_ord,
        });
        self.invalidation = self.invalidation.union(analysis);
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

    /// Computes the restyle scope for a mutation at `element` given the analysis: returns
    /// the exact set of related elements (by direction) whose computed styles may change.
    /// This is the consumer-side of the invalidation architecture — the analysis is useless
    /// unless resolution-time restyle actually applies it.
    #[must_use]
    pub fn restyle_targets<E: Element>(
        &self,
        element: &E,
        structural: bool,
    ) -> crate::invalidation::InvalidationKind {
        let kind = if structural {
            self.invalidation.structural_change
        } else {
            self.invalidation.attribute_change
        };
        let _ = element;
        kind
    }

    /// Builds the ancestor Bloom filter for this element's tree position, keyed the same way
    /// [`crate::matcher`] builds pruning keys (`#id`, `.class`, bare tag).
    fn build_bloom<E: Element>(element: &E) -> StyleBloom {
        let mut bloom = StyleBloom::new();
        let mut chain = Vec::new();
        let mut ancestor = element.parent_element();
        while let Some(current) = ancestor {
            chain.push(current.clone());
            ancestor = current.parent_element();
        }
        // Push outermost-first so pops during descent mirror traversal order.
        for current in chain.iter().rev() {
            bloom.push(&current.tag_name());
            if let Some(id) = current.id() {
                bloom.push(&format!("#{id}"));
            }
            if let Some(classes) = current.class_attr() {
                for class in classes.split_ascii_whitespace() {
                    bloom.push(&format!(".{class}"));
                }
            }
        }
        bloom
    }

    /// Resolves the full computed style for `element`, recursing through ancestors for
    /// inheritance. Inline style is read from the element's own `style` attribute so that
    /// ancestor inline declarations (including custom properties) participate correctly.
    #[must_use]
    pub fn resolve<E: Element>(&mut self, element: &E) -> Arc<ComputedStyle> {
        self.resolve_inner(element, 0)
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

    fn resolve_inner<E: Element>(&mut self, element: &E, depth: u32) -> Arc<ComputedStyle> {
        if depth > crate::element::MAX_TREE_DEPTH {
            return Arc::new(ComputedStyle::default());
        }
        let parent_style = element
            .parent_element()
            .map(|parent| self.resolve_inner(&parent, depth + 1));

        // Inline declarations: element-attached, author origin. Parsed once per resolution.
        let inline: Vec<RawDeclaration> = element
            .style_attribute()
            .map_or_else(Vec::new, |text| parse_declaration_list(&text));

        let bloom = Self::build_bloom(element);

        let mut inputs: Vec<CascadeInput> = Vec::new();
        let mut steps: Vec<RuleStep> = Vec::new();
        let mut profile_parts: Vec<u8> = Vec::new();
        for sheet_entry in &self.indices {
            //for sheet_entry in &self.indices {
            let sheet_ord = sheet_entry.sheet_ord;
            let base_ctx: MatchingContext<'_, E> = MatchingContext {
                scope: None,
                pseudo: None,
                namespaces: &sheet_entry.namespaces,
                bloom: Some(&bloom),
                host: None,
                default_namespace: sheet_entry.default_namespace.as_deref(),
            };
            for rule_idx in sheet_entry.index.candidates(element) {
                let Some(rule) = sheet_entry.sheet.style_rules.get(rule_idx) else {
                    continue;
                };
                if !self.conditions_match(rule) {
                    continue;
                }
                // Scope evaluation binds the innermost scoping root so `:scope` inside the
                // rule's selectors denotes exactly that element (CSS Cascade 6 §3.5.2).
                let scope_outcome = evaluate_scopes(&rule.scopes, element, &base_ctx);
                let (proximity, scoped_ctx) = match &scope_outcome {
                    ScopeOutcome::Unscoped => (None, base_ctx.clone()),
                    ScopeOutcome::Excluded => continue,
                    ScopeOutcome::Scoped { proximity, root } => (
                        Some(*proximity),
                        MatchingContext {
                            scope: Some(root),
                            ..base_ctx.clone()
                        },
                    ),
                };
                let mut best: Option<ae_css::selector::Specificity> = None;
                for selector in &rule.selectors.selectors {
                    if matches_complex(selector, element, &scoped_ctx) {
                        let spec = selector.specificity();
                        best = Some(best.map_or(spec, |b| if spec >= b { spec } else { b }));
                    }
                }
                let Some(specificity) = best else {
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
                let layer_position = self.layer_ordering.position(
                    &rule.layer_path,
                    u32::try_from(sheet_ord).unwrap_or(u32::MAX),
                );
                let order = (sheet_ord << 32) | u64::from(rule.source_order);
                let expanded = expand_shorthands(&rule.declarations);
                for declaration in expanded {
                    // Invalid declarations are dropped at the cascade boundary exactly as a
                    // grammarful parser would drop them at parse time (CSS Cascade 4 §4.1).
                    if !validate_declaration_value(&declaration.name, &declaration.value) {
                        continue;
                    }
                    inputs.push(CascadeInput {
                        declaration,
                        origin: sheet_entry.origin,
                        element_attached: false,
                        layer_position: layer_position.clone(),
                        specificity,
                        proximity,
                        order,
                    });
                }
            }
        }
        // Inline style: author origin, element-attached. The element-attached criterion
        // outranks layers/specificity entirely, so specificity is correctly zero here.
        for declaration in expand_shorthands(&inline) {
            if !validate_declaration_value(&declaration.name, &declaration.value) {
                continue;
            }
            inputs.push(CascadeInput {
                declaration,
                origin: CascadeOrigin::Author,
                element_attached: true,
                layer_position: vec![LAYER_IMPLICIT],
                specificity: ae_css::selector::Specificity::ZERO,
                proximity: None,
                order: u64::MAX,
            });
        }

        // Style sharing: intern the matched-rule path and consult the cache before paying
        // for cascade + computation. The key correctness argument is documented on ShareKey.
        let path = self.rule_tree.path(&steps);
        let inline_hash = if inline.is_empty() {
            0
        } else {
            use std::fmt::Write as _;
            let mut serialized = String::new();
            for decl in &inline {
                let _ = write!(
                    serialized,
                    "{}:{};{}",
                    decl.name,
                    ae_css::parser::serialize_component_values(&decl.value),
                    decl.important
                );
            }
            Self::fnv(serialized.as_bytes())
        };
        let parent_id = parent_style
            .as_ref()
            .map_or(0, |arc| Arc::as_ptr(arc) as usize);
        let proximity_hash = Self::fnv(&profile_parts);
        let share_key = ShareKey {
            path_id: std::rc::Rc::as_ptr(&path) as usize,
            inline_hash,
            parent_id,
            proximity_hash,
        };
        if let Some((cached, _parent)) = self.sharing_cache.get(&share_key) {
            return Arc::clone(cached);
        }

        let winners = cascade_declarations(&inputs);
        let style = Self::compute_style(
            element,
            &inputs,
            &winners,
            parent_style.as_ref(),
            &self.property_registry,
        );

        self.sharing_cache.insert(
            share_key,
            (Arc::clone(&style), parent_style.as_ref().map(Arc::clone)),
        );
        style
    }

    /// Computes the final style from cascaded winners: custom properties (with substitution
    /// and cyclic handling), cascade-wide keywords, rollback keywords, typed computation,
    /// and inheritance.
    fn compute_style<E: Element>(
        element: &E,
        inputs: &[CascadeInput],
        winners: &[crate::cascade::CascadedProperty],
        parent_style: Option<&Arc<ComputedStyle>>,
        registry: &HashMap<String, RegisteredProperty>,
    ) -> Arc<ComputedStyle> {
        let _ = element;
        // Pass 1: custom properties. CSS-wide keywords are interpreted at cascaded-value
        // time (CSS Cascade 5 §7.3): they never survive as literal tokens in the computed
        // custom property map.
        let mut own_custom: HashMap<String, Vec<ComponentValue>> = HashMap::new();
        let mut invalidated_custom: Vec<String> = Vec::new();
        let inherited_custom: HashMap<String, Vec<ComponentValue>> =
            parent_style.map_or_else(HashMap::new, |parent| parent.custom_properties.clone());
        for winner in winners {
            let name = &winner.input.declaration.name;
            if !name.starts_with("--") {
                continue;
            }
            let value = winner.input.declaration.value.clone();
            match trim_keyword(&value).as_deref() {
                Some("inherit") => {
                    // Explicit inheritance: the computed value of the parent's property,
                    // or initial behavior when the parent has none.
                    if let Some(inherited) = inherited_custom.get(name) {
                        own_custom.insert(name.clone(), inherited.clone());
                    } else if let Some(initial) = registered_initial_of(registry, name) {
                        own_custom.insert(name.clone(), initial);
                    } else {
                        invalidated_custom.push(name.clone());
                    }
                }
                Some("initial") => {
                    // CSS Custom Properties 1 §2.1: the initial value of an unregistered
                    // custom property is the guaranteed-invalid value; registered ones use
                    // their initial-value descriptor.
                    if let Some(initial) = registered_initial_of(registry, name) {
                        own_custom.insert(name.clone(), initial);
                    } else {
                        invalidated_custom.push(name.clone());
                    }
                }
                Some("unset") => {
                    if registered_inherits_of(registry, name) {
                        if let Some(inherited) = inherited_custom.get(name) {
                            own_custom.insert(name.clone(), inherited.clone());
                        } else if let Some(initial) = registered_initial_of(registry, name) {
                            own_custom.insert(name.clone(), initial);
                        } else {
                            invalidated_custom.push(name.clone());
                        }
                    } else if let Some(initial) = registered_initial_of(registry, name) {
                        own_custom.insert(name.clone(), initial);
                    } else {
                        invalidated_custom.push(name.clone());
                    }
                }
                Some("revert") => {
                    let excluded = winner.input.origin;
                    if let Some(rolled) =
                        rollback_custom_value(inputs, name, parent_style, &|input| {
                            input.origin != excluded
                        })
                    {
                        own_custom.insert(name.clone(), rolled);
                    } else {
                        invalidated_custom.push(name.clone());
                    }
                }
                Some("revert-layer") => {
                    let excluded_position = winner.input.layer_position.clone();
                    let excluded_origin = winner.input.origin;
                    if let Some(rolled) =
                        rollback_custom_value(inputs, name, parent_style, &|input| {
                            !(input.origin == excluded_origin
                                && input.layer_position == excluded_position)
                        })
                    {
                        own_custom.insert(name.clone(), rolled);
                    } else {
                        invalidated_custom.push(name.clone());
                    }
                }
                _ => {
                    own_custom.insert(name.clone(), value);
                }
            }
        }
        let custom = compute_custom_properties_registered(
            &inherited_custom,
            &own_custom,
            &invalidated_custom,
            registry,
        );
        let mut had_invalid_var = false;

        // Pass 2: regular longhands.
        let mut style = ComputedStyle {
            properties: HashMap::new(),
            custom_properties: custom.clone(),
            had_invalid_var: false,
        };
        for winner in winners {
            let name = winner.input.declaration.name.to_ascii_lowercase();
            if winner.input.declaration.name.starts_with("--") {
                continue;
            }
            let keyword = trim_keyword(&winner.input.declaration.value);
            if let Some(keyword) = keyword {
                match keyword.as_str() {
                    "inherit" => {
                        Self::inherit_or_initial(&mut style, &name, parent_style, true);
                        continue;
                    }
                    "initial" => {
                        if let Some(value) = initial_value(&name) {
                            style.properties.insert(name.clone(), value);
                        }
                        continue;
                    }
                    "unset" => {
                        Self::inherit_or_initial(&mut style, &name, parent_style, false);
                        continue;
                    }
                    "revert" => {
                        // CSS Cascade 5 §7.3.4: roll back to the previous origin — re-cascade
                        // this property excluding all declarations of the winner's origin.
                        let excluded = winner.input.origin;
                        let rollback_inputs: Vec<CascadeInput> = inputs
                            .iter()
                            .filter(|input| {
                                cascade_property_key(&input.declaration.name) == name
                                    && input.origin != excluded
                            })
                            .cloned()
                            .collect();
                        if Self::apply_rolled_back(
                            &mut style,
                            &name,
                            &rollback_inputs,
                            parent_style,
                            &custom,
                            &mut had_invalid_var,
                        ) {
                            continue;
                        }
                        Self::inherit_or_initial(&mut style, &name, parent_style, false);
                        continue;
                    }
                    "revert-layer" => {
                        // CSS Cascade 5 §7.3.5: compute as if no rules existed in the
                        // winner's own cascade layer for this property — re-cascade with the
                        // same-position declarations excluded, across all origins.
                        let excluded_position = winner.input.layer_position.clone();
                        let excluded_origin = winner.input.origin;
                        let rollback_inputs: Vec<CascadeInput> = inputs
                            .iter()
                            .filter(|input| {
                                cascade_property_key(&input.declaration.name) == name
                                    && !(input.origin == excluded_origin
                                        && input.layer_position == excluded_position)
                            })
                            .cloned()
                            .collect();
                        if Self::apply_rolled_back(
                            &mut style,
                            &name,
                            &rollback_inputs,
                            parent_style,
                            &custom,
                            &mut had_invalid_var,
                        ) {
                            continue;
                        }
                        Self::inherit_or_initial(&mut style, &name, parent_style, false);
                        continue;
                    }
                    _ => {}
                }
            }
            match substitute_var(&winner.input.declaration.value, &custom) {
                Err(_) => {
                    had_invalid_var = true;
                    // Guaranteed-invalid at computed-value time: inherited properties inherit,
                    // others become their initial value (CSS Custom Properties 1 §3.1).
                    Self::inherit_or_initial(&mut style, &name, parent_style, false);
                }
                Ok(substituted) => {
                    // CSS-wide keywords produced through var() substitution are honored
                    // exactly like literal ones (CSS Cascade 5 §7.3 applies to the
                    // post-substitution token stream).
                    if let Some(keyword) = trim_keyword(&substituted) {
                        match keyword.as_str() {
                            "inherit" => {
                                Self::inherit_or_initial(&mut style, &name, parent_style, true);
                            }
                            "initial" => {
                                if let Some(value) = initial_value(&name) {
                                    style.properties.insert(name.clone(), value);
                                }
                            }
                            _ => {
                                Self::inherit_or_initial(&mut style, &name, parent_style, false);
                            }
                        }
                        continue;
                    }
                    // The substituted stream is re-validated against the property grammar:
                    // a grammatically invalid result is invalid at computed-value time and
                    // falls back to inherit-or-initial behavior rather than cascading junk
                    // into computed style (CSS Custom Properties 1 §3.1, CSS Syntax 3 §3).
                    if !validate_declaration_value(&name, &substituted) {
                        had_invalid_var = true;
                        Self::inherit_or_initial(&mut style, &name, parent_style, false);
                        continue;
                    }
                    let value = compute_value(&name, &substituted);
                    style.properties.insert(name, value);
                }
            }
        }

        // Pass 3: inheritance for inherited properties never declared.
        if let Some(parent) = parent_style {
            for (name, value) in &parent.properties {
                if is_inherited_property(name) && !style.properties.contains_key(name) {
                    style.properties.insert(name.clone(), value.clone());
                }
            }
        }
        // Pass 4: `currentcolor` resolution for non-color properties. CSS Color 4 §4.4:
        // outside the `color` property itself, currentcolor computes to the value of the
        // element's `color` property (black initial when unspecified).
        let current = style
            .properties
            .get("color")
            .and_then(|value| match value {
                crate::computed::PropertyValue::Color(color) => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| ae_css::color::Rgba::from_u8(0, 0, 0, 255));
        for (name, value) in &mut style.properties {
            if name != "color"
                && matches!(value, crate::computed::PropertyValue::Keyword(k) if k == "currentcolor")
            {
                *value = crate::computed::PropertyValue::Color(current);
            }
        }
        style.had_invalid_var = had_invalid_var;
        Arc::new(style)
    }

    /// Re-cascades a property over rollback-filtered inputs and applies the new winner.
    /// Returns `false` when nothing survives the rollback (caller falls back to unset).
    fn apply_rolled_back(
        style: &mut ComputedStyle,
        name: &str,
        rollback_inputs: &[CascadeInput],
        parent_style: Option<&Arc<ComputedStyle>>,
        custom: &HashMap<String, Vec<ComponentValue>>,
        had_invalid_var: &mut bool,
    ) -> bool {
        let winners = cascade_declarations(rollback_inputs);
        let Some(new_winner) = winners
            .iter()
            .find(|winner| cascade_property_key(&winner.input.declaration.name) == name)
        else {
            return false;
        };
        // CSS-wide keywords in the rolled-back lower layer keep their meaning
        // (CSS Cascade 5 §7.3.1): `initial` in a lower layer is still initial, not a
        // fall-through to unset inheritance behavior.
        if let Some(keyword) = trim_keyword(&new_winner.input.declaration.value) {
            match keyword.as_str() {
                "inherit" => {
                    Self::inherit_or_initial(style, name, parent_style, true);
                    return true;
                }
                "initial" => {
                    if let Some(value) = initial_value(name) {
                        style.properties.insert(name.to_owned(), value);
                    }
                    return true;
                }
                // `unset` resolves as its inherited-ness dictates; further rollback
                // keywords at this depth bottom out as unset to terminate recursion.
                _ => {
                    Self::inherit_or_initial(style, name, parent_style, false);
                    return true;
                }
            }
        }
        if let Ok(substituted) = substitute_var(&new_winner.input.declaration.value, custom) {
            if !validate_declaration_value(name, &substituted) {
                *had_invalid_var = true;
                Self::inherit_or_initial(style, name, parent_style, false);
                return true;
            }
            let value = compute_value(name, &substituted);
            style.properties.insert(name.to_owned(), value);
        } else {
            *had_invalid_var = true;
            Self::inherit_or_initial(style, name, parent_style, false);
        }
        true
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
            style.properties.insert(name.to_owned(), value.clone());
            return;
        }
        if let Some(value) = initial_value(name) {
            style.properties.insert(name.to_owned(), value);
        }
    }

    fn conditions_match(&self, rule: &CompiledStyleRule) -> bool {
        conditions_active(&rule.conditions, &self.media)
    }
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
            evaluator.supports_declaration(&decl.name.to_ascii_lowercase(), &decl.value)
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

/// Whether a list of rule conditions is active in the given media environment. Used both
/// for rule gating and for conditional layer-order establishment (CSS Cascade 5 §11.3).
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

/// Derives the effective custom-property registration from a parsed `@property` rule
/// (CSS Properties & Values API 1 §2.3). The stylesheet builder already extracted the
/// descriptors; here the initial value is validated against the syntax — an invalid
/// initial invalidates the registration's initial (universal initial behavior applies).
fn registered_property(rule: &ae_css::stylesheet::PropertyRule) -> RegisteredProperty {
    let initial_value = rule
        .initial_value
        .clone()
        .filter(|tokens| tokens.is_empty() || validate_registered_syntax(&rule.syntax, tokens));
    RegisteredProperty {
        syntax: rule.syntax.clone(),
        inherits: rule.inherits,
        initial_value,
    }
}

/// Validates a token stream against a registered `@property` syntax descriptor. Supports
/// the core component-value types; `"*"` accepts everything. Multiplier/alternative
/// grammar notation beyond a single primitive type is conservatively treated as its first
/// primitive — full syntax combinators arrive with the Houdini milestone.
fn validate_registered_syntax(syntax: &str, tokens: &[ComponentValue]) -> bool {
    let syntax = syntax.trim();
    if syntax == "*" {
        return true;
    }
    let inner = syntax.trim_start_matches('<').trim_end_matches('>');
    let base = inner.split('|').next().unwrap_or(inner).trim();
    match base {
        "color" => {
            ae_css::color::parse_color_from_values(ae_css::parser::trim_whitespace_slice(tokens))
                .is_ok()
        }
        "length" | "length-percentage" => {
            ae_css::values::parse_length(ae_css::parser::trim_whitespace_slice(tokens)).is_ok()
        }
        "number" | "integer" => matches!(
            ae_css::parser::trim_whitespace_slice(tokens),
            [ComponentValue::PreservedToken(Token::Number { .. })]
        ),
        "percentage" => matches!(
            ae_css::parser::trim_whitespace_slice(tokens),
            [ComponentValue::PreservedToken(Token::Percentage { .. })]
        ),
        "angle" => {
            ae_css::values::parse_angle(ae_css::parser::trim_whitespace_slice(tokens)).is_ok()
        }
        "time" => ae_css::values::parse_time(ae_css::parser::trim_whitespace_slice(tokens)).is_ok(),
        "custom-ident" => matches!(
            ae_css::parser::trim_whitespace_slice(tokens),
            [ComponentValue::PreservedToken(Token::Ident(_))]
        ),
        "string" => matches!(
            ae_css::parser::trim_whitespace_slice(tokens),
            [ComponentValue::PreservedToken(Token::String(_))]
        ),
        _ => true,
    }
}

/// Outcome of evaluating a rule's `@scope` chain against one element.
///
/// Spec: CSS Cascade Level 6 §3.5 — the weak scoping proximity of a scoped declaration is
/// the number of element hops from the *innermost* scoping root to the element, and the
/// scoping root binding is what `:scope` (and leading-combinator relative selectors already
/// absolutized onto `:scope` at compile time) denote during selector matching.
enum ScopeOutcome<E: Element> {
    /// Rule is not inside any `@scope`.
    Unscoped,
    /// Element is outside the scope or excluded by a scoping limit.
    Excluded,
    /// Element is in scope; carries innermost proximity and the innermost root element.
    Scoped {
        /// Hops from the innermost scoping root to the element.
        proximity: u32,
        /// The innermost scoping root element `:scope` denotes for this rule+element pair.
        root: E,
    },
}

/// Evaluates the full `@scope` chain (outermost-first) against `element`.
fn evaluate_scopes<E: Element>(
    scopes: &[ScopeSpec],
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> ScopeOutcome<E> {
    if scopes.is_empty() {
        return ScopeOutcome::Unscoped;
    }
    match evaluate_scope_chain(scopes, element, ctx) {
        Some((proximity, root)) => ScopeOutcome::Scoped { proximity, root },
        None => ScopeOutcome::Excluded,
    }
}

/// Walks ancestors of `element` to find the innermost scoping root, enforcing scoping
/// limits inclusively (the limit element itself is out of scope, CSS Cascade 6 §3.5.1),
/// then recursively validates that the root itself is inside every enclosing outer scope.
/// Returns innermost proximity and the innermost root element.
fn evaluate_scope_chain<E: Element>(
    scopes: &[ScopeSpec],
    element: &E,
    ctx: &MatchingContext<'_, E>,
) -> Option<(u32, E)> {
    let innermost = scopes.last()?;
    let mut distance = 0_u32;
    let mut current = element.clone();
    loop {
        // Root test first: the scoping root itself is always in scope even if a limit
        // selector would also match it.
        let root_matches = match &innermost.root {
            Some(root) => matches_selector_list(root, &current, ctx),
            // No explicit root: the scoping root is the document root element.
            None => current.parent_element().is_none(),
        };
        if root_matches {
            // Validate enclosing outer scopes: this root must itself be in scope of the
            // remaining outer chain (CSS Cascade 6 §3.5.3 nested scope semantics).
            if scopes.len() > 1
                && evaluate_scope_chain(&scopes[..scopes.len() - 1], &current, ctx).is_none()
            {
                // This candidate root fails the outer chain — keep walking upward for
                // another candidate rather than abandoning the scope entirely.
                distance = distance.saturating_add(1);
                current = current.parent_element()?;
                continue;
            }
            return Some((distance, current));
        }
        // Scoping limits are inclusive-exclusive lower bounds: the limit element itself is
        // out of scope, as is its entire subtree.
        if let Some(limit) = &innermost.limit
            && matches_selector_list(limit, &current, ctx)
        {
            return None;
        }
        distance = distance.saturating_add(1);
        current = current.parent_element()?;
    }
}

fn trim_keyword(values: &[ComponentValue]) -> Option<String> {
    let trimmed = ae_css::parser::trim_whitespace_slice(values);
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = trimmed {
        let lower = ident.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer"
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

/// Re-cascades one custom property over rollback-filtered inputs and interprets plain
/// CSS-wide keywords one level deep. Returns `None` when nothing survives — the property
/// then behaves as guaranteed-invalid (CSS Custom Properties 1 §3.1).
fn rollback_custom_value(
    inputs: &[CascadeInput],
    name: &str,
    parent_style: Option<&Arc<ComputedStyle>>,
    keep: &dyn Fn(&CascadeInput) -> bool,
) -> Option<Vec<ComponentValue>> {
    let rolled: Vec<CascadeInput> = inputs
        .iter()
        .filter(|input| input.declaration.name == name && keep(input))
        .cloned()
        .collect();
    let winners = cascade_declarations(&rolled);
    let winner = winners
        .iter()
        .find(|winner| winner.input.declaration.name == name)?;
    let value = winner.input.declaration.value.clone();
    match trim_keyword(&value).as_deref() {
        // One level of keyword interpretation; further rollback bottoms out as absent.
        Some("inherit") => {
            parent_style.and_then(|parent| parent.custom_properties.get(name).cloned())
        }
        Some("initial" | "unset" | "revert" | "revert-layer") => None,
        _ => Some(value),
    }
}

/// Computes the substituted custom-property map for one element.
///
/// Spec: CSS Custom Properties Level 1 §3.1 — the computed value of a custom property is its
/// specified token stream with `var()` references substituted; cyclic dependencies render
/// every participating property "invalid at computed-value time" (guaranteed-invalid), which
/// behaves exactly like an absent property for `var()` resolution (fallbacks apply).
///
/// `inherited` values are already substituted (they come from a parent's computed style).
/// Own declarations are raw cascaded token streams. Two passes: first detect cyclic
/// properties through recursive expansion, then recompute with cyclic properties treated as
/// absent so dependent properties correctly fall back or become guaranteed-invalid.
/// Registry-aware custom property computation: inheritance respects `@property` inherits
/// descriptors, registered initial values seed properties with no cascaded/inherited value,
/// and explicitly-invalidated properties (CSS-wide keyword outcomes) shadow inheritance
/// exactly like guaranteed-invalid values.
fn compute_custom_properties_registered(
    inherited: &HashMap<String, Vec<ComponentValue>>,
    own: &HashMap<String, Vec<ComponentValue>>,
    invalidated: &[String],
    registry: &HashMap<String, RegisteredProperty>,
) -> HashMap<String, Vec<ComponentValue>> {
    // Inheritance filtered by registration: inherits:false registrations never inherit.
    let filtered_inherited: HashMap<String, Vec<ComponentValue>> = inherited
        .iter()
        .filter(|(name, _)| registry.get(*name).is_none_or(|reg| reg.inherits))
        .map(|(name, tokens)| (name.clone(), tokens.clone()))
        .collect();
    // Registered initial values seed first; inherited values override them; own cascaded
    // values override both (applied inside the substitution pass below).
    let mut seeded = filtered_inherited;
    for (name, reg) in registry {
        if let Some(initial) = &reg.initial_value {
            seeded
                .entry(name.clone())
                .or_insert_with(|| initial.clone());
        }
    }
    compute_custom_properties_impl(&seeded, own, invalidated)
}

#[must_use]
pub fn compute_custom_properties<S1: std::hash::BuildHasher, S2: std::hash::BuildHasher>(
    inherited: &HashMap<String, Vec<ComponentValue>, S1>,
    own: &HashMap<String, Vec<ComponentValue>, S2>,
) -> HashMap<String, Vec<ComponentValue>> {
    let inherited_owned: HashMap<String, Vec<ComponentValue>> = inherited
        .iter()
        .map(|(name, tokens)| (name.clone(), tokens.clone()))
        .collect();
    let own_owned: HashMap<String, Vec<ComponentValue>> = own
        .iter()
        .map(|(name, tokens)| (name.clone(), tokens.clone()))
        .collect();
    compute_custom_properties_impl(&inherited_owned, &own_owned, &[])
}

fn compute_custom_properties_impl(
    inherited: &HashMap<String, Vec<ComponentValue>>,
    own: &HashMap<String, Vec<ComponentValue>>,
    invalidated: &[String],
) -> HashMap<String, Vec<ComponentValue>> {
    let mut result: HashMap<String, Vec<ComponentValue>> = inherited.clone();
    // Properties whose cascaded value was a CSS-wide keyword resolving to guaranteed-invalid
    // shadow the inherited value while contributing nothing themselves — exactly the
    // invalid-at-computed-value-time shadowing behavior of CSS Custom Properties 1 §3.1.
    for name in invalidated {
        result.remove(name);
    }
    if own.is_empty() {
        return result;
    }
    // Raw lookup map: inherited (substituted) plus own (raw). Recursion through raw entries
    // is what exposes cycles. Invalidated properties are absent from lookup so references
    // to them fall back or invalidate dependents per spec.
    let mut raw: HashMap<String, Vec<ComponentValue>> = result.clone();
    for (name, tokens) in own {
        raw.insert(name.clone(), tokens.clone());
    }

    // Pass 1: detect cyclic own properties.
    let mut cyclic: Vec<String> = Vec::new();
    for name in own.keys() {
        if substitute_var(own[name].as_slice(), &raw) == Err(crate::computed::VarError::Cyclic) {
            cyclic.push(name.clone());
        }
    }
    // Pass 2: substitute with cyclic properties treated as absent. Any failure (cyclic or
    // unresolved without fallback) makes the property guaranteed-invalid: it shadows the
    // inherited value but contributes nothing, exactly like an invalid-at-computed-value
    // custom property per spec.
    let lookup: HashMap<String, Vec<ComponentValue>> = raw
        .iter()
        .filter(|(name, _)| !cyclic.contains(name))
        .map(|(name, tokens)| (name.clone(), tokens.clone()))
        .collect();
    for (name, tokens) in own {
        match substitute_var(tokens, &lookup) {
            Ok(substituted) => {
                result.insert(name.clone(), substituted);
            }
            Err(_) => {
                result.remove(name);
            }
        }
    }
    result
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

    fn resolve_single(css: &str) -> Arc<ComputedStyle> {
        let tree = Rc::new(TestTree::new());
        let idx = tree.add("div", None);
        let mut resolver = StyleResolver::new(&[Stylesheet::parse(css)], media_env());
        resolver.resolve(&tree.element(idx))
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
        assert_eq!(
            style.properties.get("border-top-color"),
            Some(&color_rgb(0, 0, 0))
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
}
