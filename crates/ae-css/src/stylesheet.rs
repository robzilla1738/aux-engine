//! Immutable stylesheet object model: at-rules, cascade layers, conditional groups,
//! `@scope`, `@starting-style`, CSS Nesting flattening, keyframes, font faces, registered
//! properties, and content-addressed sharing.
//!
//! Spec: CSS Syntax Level 3 §5, CSS Cascade Level 5 §2 and §6.4, CSS Cascade Level 6 §3.5,
//! CSS Conditional Rules Level 3/5, CSS Containment Level 3 §4.4, CSS Nesting Level 1 §3–§5,
//! CSS Transitions Level 2 §3.3, CSS Animations Level 1 §4, CSS Fonts Level 4 §4, and
//! CSS Properties and Values API §2.

// At-rule building is one long dispatch over spec-defined rule kinds; the spec
// traceability is clearer in a single table than scattered helper functions.
#![allow(clippy::too_many_lines, clippy::assigning_clones)]

use std::collections::HashMap;
use std::sync::Arc;

use crate::conditional::{
    ContainerQuery, SupportsCondition, parse_container_query, parse_supports_condition,
};
use crate::media::{MediaQueryList, parse_media_query_list};
use crate::parser::{
    ComponentValue, RawAtRule, RawDeclaration, RawQualifiedRule, RawRule, StyleBlockItem,
    parse_declaration_list_from_values, parse_rules_from_values, parse_style_block_contents,
    serialize_component_values, split_top_level_commas, trim_whitespace_slice,
};
use crate::selector::{
    Combinator, ComplexSelector, CompoundSelector, PseudoClass, SelectorList, SelectorParseOptions,
    SimpleSelector, absolutize_relative_selector, component_values_contain_nesting_selector,
    nest_selector_implicitly, parse_complex_selector, parse_selector_list,
    substitute_nesting_selector,
};
use crate::starting_style::{StartingStyleContext, StartingStyleRule, validate_starting_style};
use crate::tokenizer::Token;

/// Stable SHA-256 content address for an immutable stylesheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StylesheetHash(pub [u8; 32]);

/// Diagnostic preserved instead of silently dropping a CSS construct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StylesheetDiagnostic {
    /// Human-readable spec-oriented diagnostic.
    pub message: String,
    /// At-rule or selector context when known.
    pub context: String,
}

/// Dotted cascade-layer name (`base.theme`).
pub type LayerName = Vec<String>;

/// One segment of a cascade-layer path. Dotted names (`a.b`) and nested `@layer` blocks both
/// decompose into multiple segments; tree ordering semantics are defined over these segments.
///
/// Spec: CSS Cascade Level 5 §6.4.2 (layer naming and nesting).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LayerSegment {
    /// One name component of a named layer.
    Named(String),
    /// Anonymous layer identity, unique per block/import within one stylesheet.
    Anonymous(u32),
}

/// Full path of nested layer segments from the outermost layer inward.
pub type LayerPath = Vec<LayerSegment>;

/// Layer ordering entry recording the first declaration of one layer path within this
/// stylesheet. The resolver merges entries across document stylesheets in order to build the
/// global layer tree ordering required by CSS Cascade Level 5 §6.4.3.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerOrderEntry {
    /// Full nested path of the declared layer.
    pub path: LayerPath,
    /// Monotonic order of first appearance within this stylesheet.
    pub order: u32,
    /// Conditions (`@media`/`@supports`/etc.) wrapping the first declaration of this layer.
    /// CSS Cascade 5 §11.3: a layer order position is only established when its first
    /// declaring rule is in a conditionally-active context; a globally-false `@media` does
    /// not claim the early position for the layer.
    pub conditions: Vec<RuleCondition>,
}

/// Conditional wrapper attached to a flattened style rule.
#[derive(Debug, Clone, PartialEq)]
pub enum RuleCondition {
    /// `@media`.
    Media(MediaQueryList),
    /// `@supports`.
    Supports(SupportsCondition),
    /// `@container`.
    Container(ContainerQuery),
    /// `@starting-style`.
    StartingStyle,
}

/// `@scope` boundary selectors.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeSpec {
    /// Optional scoping-root selector list (`None` means owner-node parent/root per Cascade 6 §3.5.4).
    pub root: Option<SelectorList>,
    /// Optional scoping-limit selector list.
    pub limit: Option<SelectorList>,
}

/// Flattened immutable style rule consumed by the matcher/cascade.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledStyleRule {
    /// Selector list after CSS Nesting desugaring.
    pub selectors: SelectorList,
    /// Original selector prelude serialization for diagnostics/CSSOM text.
    pub selector_text: String,
    /// Declarations in this declaration run.
    pub declarations: Vec<RawDeclaration>,
    /// Nested layer path enclosing this rule; empty means unlayered (the implicit final
    /// outer layer of Cascade 5 §6.4.3). Tree positional ordering is computed by the resolver
    /// because layer ordering is global across all document stylesheets.
    pub layer_path: LayerPath,
    /// Nested scopes, outermost first.
    pub scopes: Vec<ScopeSpec>,
    /// Conditional group wrappers, outermost first.
    pub conditions: Vec<RuleCondition>,
    /// Document order after nested-rule expansion.
    pub source_order: u32,
}

/// Parsed style rule retaining nested structure for inspection/CSSOM.
#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    /// Parsed selectors.
    pub selectors: SelectorList,
    /// Original selector text.
    pub selector_text: String,
    /// Mixed declarations and nested rules in source order.
    pub contents: Vec<StyleRuleContent>,
}

/// Nested style-rule content.
#[derive(Debug, Clone, PartialEq)]
pub enum StyleRuleContent {
    /// One declaration.
    Declaration(RawDeclaration),
    /// Nested rule.
    Rule(CssRule),
}

/// `@import` descriptor. Network loading is deliberately external to this immutable parse tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportRule {
    /// Import URL string.
    pub url: String,
    /// Optional named layer.
    pub layer: Option<LayerName>,
    /// Whether the anonymous `layer` keyword was used.
    pub anonymous_layer: bool,
    /// Raw complete prelude preserved exactly as component values.
    pub prelude: Vec<ComponentValue>,
    /// Best-effort media query list parsed from trailing media conditions.
    pub media: MediaQueryList,
}

/// `@namespace` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceRule {
    /// Optional prefix (`None` is default namespace).
    pub prefix: Option<String>,
    /// Namespace URL.
    pub url: String,
}

/// `@font-face` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFaceRule {
    /// Raw descriptors.
    pub descriptors: Vec<RawDeclaration>,
}

/// `@font-palette-values` rule (CSS Fonts 4 §9.2).
#[derive(Debug, Clone, PartialEq)]
pub struct FontPaletteValuesRule {
    /// Case-sensitive `<dashed-ident>` palette name, including the `--`.
    pub name: String,
    /// Raw descriptors (`font-family`, `base-palette`, `override-colors`).
    pub descriptors: Vec<RawDeclaration>,
}

/// Registered custom property (`@property`).
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyRule {
    /// Custom property name including `--`.
    pub name: String,
    /// Syntax descriptor string (`*` when omitted).
    pub syntax: String,
    /// Whether the property inherits.
    pub inherits: bool,
    /// Optional initial value token stream.
    pub initial_value: Option<Vec<ComponentValue>>,
    /// Conditional group wrappers (`@media`/`@supports`/etc.) gating this registration.
    pub conditions: Vec<RuleCondition>,
}

/// One keyframe selector block.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeBlock {
    /// Offsets in the range `0.0..=1.0` after `from`/`to` conversion.
    pub offsets: Vec<f64>,
    /// Declarations.
    pub declarations: Vec<RawDeclaration>,
}

/// `@keyframes` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframesRule {
    /// Keyframes name.
    pub name: String,
    /// Keyframe blocks.
    pub keyframes: Vec<KeyframeBlock>,
}

/// Named rules keep the declaration site for layer ordering and media changes.
/// Spec: CSS Cascade 5 §6.4 and CSS Shadow 1 § "Shadow DOM and CSS Names".
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedDefinition {
    /// Layers from outermost to innermost.
    pub layer_path: LayerPath,
    /// Enclosing conditions in source order.
    pub conditions: Vec<RuleCondition>,
    /// Payload shared with the hierarchical rule list.
    pub definition: NamedDefinition,
}

/// Names introduced by stylesheets in a tree scope.
#[derive(Debug, Clone, PartialEq)]
pub enum NamedDefinition {
    /// A valid CSS Counter Styles 3 §3 definition.
    Counter(Arc<crate::CounterStyleRule>),
    /// CSS Animations 1 §3 keyframes.
    Animation(KeyframesRule),
    /// CSS Fonts 4 §6.9 `@font-feature-values`.
    FeatureValues(Arc<crate::FontFeatureValuesRule>),
}

/// Explicitly preserved unknown/unsupported at-rule.
#[derive(Debug, Clone, PartialEq)]
pub struct UnknownAtRule {
    /// At-rule name.
    pub name: String,
    /// Prelude.
    pub prelude: Vec<ComponentValue>,
    /// Optional block.
    pub block: Option<Vec<ComponentValue>>,
}

/// CSSOM-like hierarchical rule representation.
#[derive(Debug, Clone, PartialEq)]
pub enum CssRule {
    /// Style rule.
    Style(StyleRule),
    /// Declarations implicitly wrapped by CSS Nesting §5.
    NestedDeclarations(Vec<RawDeclaration>),
    /// `@import`.
    Import(ImportRule),
    /// `@namespace`.
    Namespace(NamespaceRule),
    /// `@layer` statement.
    LayerStatement(Vec<LayerName>),
    /// `@layer` block.
    LayerBlock {
        /// `None` means anonymous layer.
        name: Option<LayerName>,
        /// Child rules.
        rules: Vec<CssRule>,
    },
    /// `@media`.
    Media {
        /// Media query list.
        query: MediaQueryList,
        /// Children.
        rules: Vec<CssRule>,
    },
    /// `@supports`.
    Supports {
        /// Supports condition.
        condition: SupportsCondition,
        /// Children.
        rules: Vec<CssRule>,
    },
    /// `@container`.
    Container {
        /// Container query.
        query: ContainerQuery,
        /// Children.
        rules: Vec<CssRule>,
    },
    /// `@scope`.
    Scope {
        /// Scope boundaries.
        scope: ScopeSpec,
        /// Children.
        rules: Vec<CssRule>,
    },
    /// `@starting-style`.
    StartingStyle(StartingStyleRule),
    /// `@font-face`.
    FontFace(FontFaceRule),
    /// `@font-palette-values`.
    FontPaletteValues(FontPaletteValuesRule),
    /// `@font-feature-values`.
    FontFeatureValues(Arc<crate::FontFeatureValuesRule>),
    /// `@property`.
    Property(PropertyRule),
    /// `@keyframes` including standard vendor aliases.
    Keyframes(KeyframesRule),
    /// Parsed `@counter-style`.
    CounterStyle(Arc<crate::CounterStyleRule>),
    /// Unknown at-rule, retained rather than silently discarded.
    Unknown(UnknownAtRule),
}

/// Immutable parsed stylesheet.
#[derive(Debug, Clone, PartialEq)]
pub struct Stylesheet {
    /// Hierarchical rule representation.
    pub rules: Vec<CssRule>,
    /// Flattened nested style rules in exact cascade document order.
    pub style_rules: Vec<CompiledStyleRule>,
    /// Imports in source order.
    pub imports: Vec<ImportRule>,
    /// Namespace prefix mappings; empty prefix key is default.
    pub namespaces: HashMap<String, String>,
    /// Font faces.
    pub font_faces: Vec<FontFaceRule>,
    /// `@font-palette-values` rules in source order.
    pub font_palette_values: Vec<FontPaletteValuesRule>,
    /// Registered properties by exact `--name` (last parsed declaration per name).
    pub properties: HashMap<String, PropertyRule>,
    /// All `@property` rules in source order, retaining conditional gating for dynamic evaluation.
    pub property_rules: Vec<PropertyRule>,
    /// Active candidates in source order, including shadowed definitions.
    pub scoped_definitions: Vec<ScopedDefinition>,
    /// Keyframes by exact, case-sensitive name.
    pub keyframes: HashMap<String, KeyframesRule>,
    /// Explicit layer order entries.
    pub layer_order: Vec<LayerOrderEntry>,
    /// Non-fatal parse/semantic diagnostics.
    pub diagnostics: Vec<StylesheetDiagnostic>,
    /// SHA-256 content address over original source text.
    pub hash: StylesheetHash,
    /// Source byte length.
    pub source_len: usize,
}

impl Stylesheet {
    /// Parses an immutable stylesheet.
    ///
    /// Spec: CSS Syntax Level 3 §5.3.3 and CSS Nesting Level 1 §3–§5.
    #[must_use]
    pub fn parse(input: &str) -> Arc<Self> {
        let hash = crate::sha256::digest(input.as_bytes());
        let (raw_rules, depth_capped) = crate::parser::parse_stylesheet_rules_with_meta(input);
        let mut builder = StylesheetBuilder::default();
        if depth_capped {
            builder.diagnostic(
                "component-value nesting exceeded the deterministic depth budget; deep subtrees recovered as flat tokens",
                format!("budget {}", crate::parser::MAX_NESTING_DEPTH),
            );
        }
        let rules = builder.build_rule_list(&raw_rules, None, &BuildContext::default());
        // CSS Namespaces Level 1 §2.1: a selector using a namespace prefix never declared
        // through `@namespace` is invalid, and the entire style rule must be dropped — the
        // same error recovery a conforming parser applies at parse time.
        validate_namespace_prefixes(&mut builder);
        Arc::new(Self {
            rules,
            style_rules: builder.style_rules,
            imports: builder.imports,
            namespaces: builder.namespaces,
            font_faces: builder.font_faces,
            font_palette_values: builder.font_palette_values,
            properties: builder.properties,
            property_rules: builder.property_rules,
            scoped_definitions: builder.scoped_definitions,
            keyframes: builder.keyframes,
            layer_order: builder.layer_entries,
            diagnostics: builder.diagnostics,
            hash: StylesheetHash(hash),
            source_len: input.len(),
        })
    }
}

/// Content-addressed stylesheet cache sharing immutable arcs across documents/processes.
#[derive(Debug, Default)]
pub struct StylesheetCache {
    by_hash: HashMap<StylesheetHash, Arc<Stylesheet>>,
}

impl StylesheetCache {
    /// Returns a shared stylesheet, parsing it if this exact byte content has not been seen.
    #[must_use]
    pub fn get_or_parse(&mut self, input: &str) -> Arc<Stylesheet> {
        let key = StylesheetHash(crate::sha256::digest(input.as_bytes()));
        if let Some(existing) = self.by_hash.get(&key) {
            return Arc::clone(existing);
        }
        let sheet = Stylesheet::parse(input);
        self.by_hash.insert(key, Arc::clone(&sheet));
        sheet
    }

    /// Number of cached unique stylesheets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    /// Whether the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
struct BuildContext {
    layer_path: LayerPath,
    conditions: Vec<RuleCondition>,
    scopes: Vec<ScopeSpec>,
    /// Whether the rule being built is a direct child of an `@scope` block (its declarations
    /// and relative selectors belong to the scoping root rather than the enclosing style rule).
    scope_body: bool,
    depth: u32,
}

#[derive(Debug, Default)]
struct StylesheetBuilder {
    style_rules: Vec<CompiledStyleRule>,
    imports: Vec<ImportRule>,
    namespaces: HashMap<String, String>,
    font_faces: Vec<FontFaceRule>,
    font_palette_values: Vec<FontPaletteValuesRule>,
    properties: HashMap<String, PropertyRule>,
    property_rules: Vec<PropertyRule>,
    scoped_definitions: Vec<ScopedDefinition>,
    keyframes: HashMap<String, KeyframesRule>,
    layer_entries: Vec<LayerOrderEntry>,
    diagnostics: Vec<StylesheetDiagnostic>,
    next_order: u32,
    next_anonymous_layer: u32,
}

impl StylesheetBuilder {
    fn diagnostic(&mut self, message: impl Into<String>, context: impl Into<String>) {
        self.diagnostics.push(StylesheetDiagnostic {
            message: message.into(),
            context: context.into(),
        });
    }

    fn order(&mut self) -> u32 {
        let out = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        out
    }

    /// Records a layer path and every implicit parent prefix in outermost-first source order,
    /// attaching the active conditional wrapper chain.
    ///
    /// Spec: CSS Cascade Level 5 §6.4.2 & §11.3 — a layer's position is established by its
    /// first *active* declaration. Earlier conditional declarations must NOT deduplicate later
    /// unconditional or differently-conditioned occurrences because the earlier condition may
    /// evaluate false at style resolution time; only an earlier unconditional entry is
    /// guaranteed active.
    fn intern_layer_path(&mut self, path: &LayerPath, conditions: &[RuleCondition]) {
        for depth in 1..=path.len() {
            let prefix: LayerPath = path[..depth].to_vec();
            if self
                .layer_entries
                .iter()
                .any(|entry| entry.path == prefix && entry.conditions.is_empty())
            {
                continue;
            }
            let order = u32::try_from(self.layer_entries.len()).unwrap_or(u32::MAX);
            self.layer_entries.push(LayerOrderEntry {
                path: prefix,
                order,
                conditions: conditions.to_vec(),
            });
        }
    }

    fn build_rule_list(
        &mut self,
        raw_rules: &[RawRule],
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Vec<CssRule> {
        let mut out = Vec::new();
        for raw in raw_rules {
            if let Some(rule) = self.build_rule(raw, parent, context) {
                out.push(rule);
            }
        }
        out
    }

    fn build_nested_block(
        &mut self,
        values: &[ComponentValue],
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Vec<CssRule> {
        if context.depth >= crate::parser::MAX_NESTING_DEPTH {
            self.diagnostic(
                "rule nesting exceeds the deterministic depth budget; subtree dropped",
                format!("depth {}", context.depth),
            );
            return Vec::new();
        }
        let mut elevated = context.clone();
        elevated.depth = elevated.depth.saturating_add(1);
        let context = &elevated;
        // At the top level of a group rule the block is a `<rule-list>`; declarations are only
        // meaningful inside `@scope`, where they match the scoping root (CSS Cascade 6 §3.5.6).
        if parent.is_none() && !context.scope_body {
            let raw = parse_rules_from_values(values);
            return self.build_rule_list(&raw, None, context);
        }
        let mut out = Vec::new();
        // CSS Nesting 1 §3.3 and §5: runs of consecutive directly-nested properties are
        // automatically wrapped in a nested declarations rule, observable in the CSSOM.
        let mut declaration_run: Vec<RawDeclaration> = Vec::new();
        for item in parse_style_block_contents(values) {
            match item {
                StyleBlockItem::Declaration(decl) => declaration_run.push(decl),
                StyleBlockItem::Rule(raw) => {
                    self.flush_nested_declaration_run(
                        &mut declaration_run,
                        parent,
                        context,
                        &mut out,
                    );
                    if let Some(rule) = self.build_rule(&raw, parent, context) {
                        out.push(rule);
                    }
                }
            }
        }
        self.flush_nested_declaration_run(&mut declaration_run, parent, context, &mut out);
        out
    }

    /// Wraps one run of consecutive directly-nested declarations in a nested declarations rule and
    /// emits its declarations into the flattened cascade.
    ///
    /// Spec: CSS Nesting Level 1 §3.3 and §5 — a nested declarations rule matches exactly the same
    /// elements and pseudo-elements as its parent style rule, so the run reuses the parent
    /// selector list (or the implicit `:where(:scope)` target directly inside `@scope`).
    fn flush_nested_declaration_run(
        &mut self,
        run: &mut Vec<RawDeclaration>,
        parent: Option<&SelectorList>,
        context: &BuildContext,
        out: &mut Vec<CssRule>,
    ) {
        if run.is_empty() {
            return;
        }
        let target = declaration_target(parent, context);
        for declaration in &*run {
            self.emit_declarations(
                target.as_ref(),
                std::slice::from_ref(declaration),
                context,
                "",
            );
        }
        out.push(CssRule::NestedDeclarations(std::mem::take(run)));
    }

    /// Builds an `@starting-style` rule in either of its two content models.
    ///
    /// Spec: CSS Transitions Level 2 §3.3 and §3.3.1 — the rule takes no prelude and requires a
    /// block. At the top level the block is a `<rule-list>`; nested inside a style rule it is
    /// `<block-contents>` (CSS Nesting Level 1 §3), so declarations act as nested declarations of
    /// the nesting style rule. Name-defining at-rules inside the block are registered globally
    /// because CSS Transitions 2 §3.3 makes them behave as if they were outside `@starting-style`.
    fn build_starting_style(
        &mut self,
        at: &RawAtRule,
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Option<CssRule> {
        if let Err(error) = validate_starting_style(&at.prelude, at.block.is_some()) {
            self.diagnostic(error.message(), "@starting-style");
            return None;
        }
        let block = at.block.as_deref().unwrap_or_default();
        let mut nested_context = context.clone();
        nested_context.conditions.push(RuleCondition::StartingStyle);
        let (rule_context, contents) = match parent {
            None => (
                StartingStyleContext::TopLevel,
                self.build_starting_style_rule_list(block, &nested_context),
            ),
            Some(parent) => (
                StartingStyleContext::Nested,
                self.build_starting_style_block_contents(block, parent, &nested_context),
            ),
        };
        Some(CssRule::StartingStyle(StartingStyleRule::new(
            rule_context,
            contents,
        )))
    }

    /// Parses the top-level form's `<rule-list>` into source-ordered CSSOM contents.
    fn build_starting_style_rule_list(
        &mut self,
        block: &[ComponentValue],
        context: &BuildContext,
    ) -> Vec<StyleRuleContent> {
        if context.depth >= crate::parser::MAX_NESTING_DEPTH {
            self.diagnostic(
                "rule nesting exceeds the deterministic depth budget; @starting-style contents dropped",
                "@starting-style",
            );
            return Vec::new();
        }
        let mut elevated = context.clone();
        elevated.depth = elevated.depth.saturating_add(1);
        let context = &elevated;
        let mut contents = Vec::new();
        for item in parse_style_block_contents(block) {
            match item {
                StyleBlockItem::Declaration(_) => {
                    // CSS Transitions 2 §3.3: the top-level block is a rule list, so a bare
                    // declaration has no style rule to apply to and is invalid.
                    self.diagnostic(
                        "declaration directly inside a top-level @starting-style block; only style rules are allowed",
                        "@starting-style",
                    );
                }
                StyleBlockItem::Rule(raw) => {
                    if let Some(rule) = self.build_rule(&raw, None, context) {
                        contents.push(StyleRuleContent::Rule(rule));
                    }
                }
            }
        }
        contents
    }

    /// Parses the nested form's `<block-contents>` and re-exposes its implicit nested declarations.
    fn build_starting_style_block_contents(
        &mut self,
        block: &[ComponentValue],
        parent: &SelectorList,
        context: &BuildContext,
    ) -> Vec<StyleRuleContent> {
        let mut contents = Vec::new();
        for rule in self.build_nested_block(block, Some(parent), context) {
            match rule {
                CssRule::NestedDeclarations(declarations) => {
                    contents.extend(declarations.into_iter().map(StyleRuleContent::Declaration));
                }
                other => contents.push(StyleRuleContent::Rule(other)),
            }
        }
        contents
    }

    fn build_rule(
        &mut self,
        raw: &RawRule,
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Option<CssRule> {
        match raw {
            RawRule::Qualified(q) => self
                .build_style_rule(q, parent, context)
                .map(CssRule::Style),
            RawRule::At(at) => self.build_at_rule(at, parent, context),
        }
    }

    fn build_style_rule(
        &mut self,
        raw: &RawQualifiedRule,
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Option<StyleRule> {
        if context.depth >= crate::parser::MAX_NESTING_DEPTH {
            self.diagnostic(
                "style rule nesting exceeds the deterministic depth budget; rule dropped",
                serialize_component_values(&raw.prelude),
            );
            return None;
        }
        let scope_body = context.scope_body;
        let mut elevated = context.clone();
        if parent.is_some() {
            elevated.depth = elevated.depth.saturating_add(1);
        }
        // Nested rules inside this rule belong to it, not to the enclosing `@scope` block.
        elevated.scope_body = false;
        let context = &elevated;
        let selector_text = serialize_component_values(&raw.prelude);
        // CSS Cascade 6 §3.5.3: style rules directly inside `@scope` accept relative selectors
        // anchored at the scoping root, and selectors containing `:scope` or `&` are
        // non-relative. The scoping `&` keeps its zero-specificity `:where(:scope)` behavior.
        let selectors = if scope_body {
            parse_scoped_selector_list(&raw.prelude, parent).ok()
        } else if let Some(parent) = parent {
            parse_nested_selector_list(&raw.prelude, parent).ok()
        } else {
            parse_selector_list(&raw.prelude, SelectorParseOptions::default()).ok()
        };
        let Some(selectors) = selectors else {
            self.diagnostic(
                "invalid selector list; style rule dropped",
                selector_text.clone(),
            );
            return None;
        };

        let items = parse_style_block_contents(&raw.block);
        let mut contents = Vec::new();
        // CSS Nesting 1 §3.4 and §5: declarations before any nested rule stay in the style
        // rule's own declaration block (the CSSOM `style` attribute); declarations after or
        // between nested rules are wrapped in nested declarations rules in source order.
        let mut leading_declarations = true;
        let mut declaration_run: Vec<RawDeclaration> = Vec::new();
        for item in items {
            match item {
                StyleBlockItem::Declaration(decl) => {
                    if leading_declarations {
                        contents.push(StyleRuleContent::Declaration(decl.clone()));
                    }
                    declaration_run.push(decl);
                }
                StyleBlockItem::Rule(raw_rule) => {
                    if !declaration_run.is_empty() {
                        self.emit_declarations(
                            Some(&selectors),
                            &declaration_run,
                            context,
                            &selector_text,
                        );
                        if leading_declarations {
                            declaration_run.clear();
                        } else {
                            contents.push(StyleRuleContent::Rule(CssRule::NestedDeclarations(
                                std::mem::take(&mut declaration_run),
                            )));
                        }
                    }
                    leading_declarations = false;
                    if let Some(rule) = self.build_rule(&raw_rule, Some(&selectors), context) {
                        contents.push(StyleRuleContent::Rule(rule));
                    }
                }
            }
        }
        if !declaration_run.is_empty() {
            self.emit_declarations(Some(&selectors), &declaration_run, context, &selector_text);
            if !leading_declarations {
                contents.push(StyleRuleContent::Rule(CssRule::NestedDeclarations(
                    declaration_run,
                )));
            }
        }
        Some(StyleRule {
            selectors,
            selector_text,
            contents,
        })
    }

    fn emit_declarations(
        &mut self,
        selectors: Option<&SelectorList>,
        declarations: &[RawDeclaration],
        context: &BuildContext,
        selector_text: &str,
    ) {
        let Some(selectors) = selectors else {
            self.diagnostic(
                "declaration outside a style rule in nested conditional block",
                selector_text,
            );
            return;
        };
        if declarations.is_empty() {
            return;
        }
        let source_order = self.order();
        self.style_rules.push(CompiledStyleRule {
            selectors: selectors.clone(),
            selector_text: selector_text.to_owned(),
            declarations: declarations.to_vec(),
            layer_path: context.layer_path.clone(),
            scopes: context.scopes.clone(),
            conditions: context.conditions.clone(),
            source_order,
        });
    }

    fn build_at_rule(
        &mut self,
        at: &RawAtRule,
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Option<CssRule> {
        let name = at.name.to_ascii_lowercase();
        match name.as_str() {
            "layer" => self.build_layer(at, parent, context),
            "media" => {
                let query = parse_media_query_list(&at.prelude);
                let mut nested_context = context.clone();
                nested_context
                    .conditions
                    .push(RuleCondition::Media(query.clone()));
                let rules = at.block.as_ref().map_or_else(Vec::new, |block| {
                    self.build_nested_block(block, parent, &nested_context)
                });
                Some(CssRule::Media { query, rules })
            }
            "supports" => {
                let Ok(condition) = parse_supports_condition(&at.prelude) else {
                    self.diagnostic(
                        "invalid @supports condition; rule dropped",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                };
                let mut nested_context = context.clone();
                nested_context
                    .conditions
                    .push(RuleCondition::Supports(condition.clone()));
                let rules = at.block.as_ref().map_or_else(Vec::new, |block| {
                    self.build_nested_block(block, parent, &nested_context)
                });
                Some(CssRule::Supports { condition, rules })
            }
            "container" => {
                let Ok(query) = parse_container_query(&at.prelude) else {
                    self.diagnostic(
                        "invalid @container query; rule dropped",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                };
                let mut nested_context = context.clone();
                nested_context
                    .conditions
                    .push(RuleCondition::Container(query.clone()));
                let rules = at.block.as_ref().map_or_else(Vec::new, |block| {
                    self.build_nested_block(block, parent, &nested_context)
                });
                Some(CssRule::Container { query, rules })
            }
            "scope" => {
                // CSS Cascade 6 §3.5.5: a nested `@scope` prelude is relative to its nesting
                // context (an enclosing style rule or `@scope` block).
                let nested = parent.is_some() || !context.scopes.is_empty();
                let Some(scope) = parse_scope_prelude(&at.prelude, parent, nested) else {
                    self.diagnostic(
                        "invalid @scope prelude; rule dropped",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                };
                let mut nested_context = context.clone();
                nested_context.scopes.push(scope.clone());
                nested_context.scope_body = true;
                let rules = at.block.as_ref().map_or_else(Vec::new, |block| {
                    self.build_nested_block(block, parent, &nested_context)
                });
                Some(CssRule::Scope { scope, rules })
            }
            "starting-style" => self.build_starting_style(at, parent, context),
            "font-face" => {
                let descriptors = at
                    .block
                    .as_ref()
                    .map_or_else(Vec::new, |block| parse_declaration_list_from_values(block));
                let rule = FontFaceRule { descriptors };
                self.font_faces.push(rule.clone());
                Some(CssRule::FontFace(rule))
            }
            // Spec: CSS Fonts 4 §9.2 — the prelude is one case-sensitive
            // `<dashed-ident>` naming the palette.
            "font-palette-values" => {
                let trimmed = trim_whitespace_slice(&at.prelude);
                let Some(ComponentValue::PreservedToken(Token::Ident(name))) = trimmed.first()
                else {
                    self.diagnostic(
                        "@font-palette-values missing dashed-ident name",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                };
                if !name.starts_with("--") || name.len() == 2 || trimmed.len() != 1 {
                    self.diagnostic(
                        "invalid @font-palette-values prelude",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                }
                let descriptors = at
                    .block
                    .as_ref()
                    .map_or_else(Vec::new, |block| parse_declaration_list_from_values(block));
                let rule = FontPaletteValuesRule {
                    name: name.clone(),
                    descriptors,
                };
                self.font_palette_values.push(rule.clone());
                Some(CssRule::FontPaletteValues(rule))
            }
            "font-feature-values" => {
                let Some(rule) = crate::FontFeatureValuesRule::parse(at) else {
                    self.diagnostic(
                        "invalid @font-feature-values prelude",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                };
                let rule = Arc::new(rule);
                self.scoped_definitions.push(ScopedDefinition {
                    layer_path: context.layer_path.clone(),
                    conditions: context.conditions.clone(),
                    definition: NamedDefinition::FeatureValues(Arc::clone(&rule)),
                });
                Some(CssRule::FontFeatureValues(rule))
            }
            "property" => self.build_property_rule(at, context),
            "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "-o-keyframes" => {
                let keyframes = self.build_keyframes(at)?;
                self.scoped_definitions.push(ScopedDefinition {
                    layer_path: context.layer_path.clone(),
                    conditions: context.conditions.clone(),
                    definition: NamedDefinition::Animation(keyframes.clone()),
                });
                Some(CssRule::Keyframes(keyframes))
            }
            "counter-style" => {
                let Ok(rule) = crate::CounterStyleRule::parse(at) else {
                    self.diagnostic(
                        "invalid @counter-style rule",
                        serialize_component_values(&at.prelude),
                    );
                    return None;
                };
                let rule = Arc::new(rule);
                if rule.defines_counter_style() {
                    self.scoped_definitions.push(ScopedDefinition {
                        layer_path: context.layer_path.clone(),
                        conditions: context.conditions.clone(),
                        definition: NamedDefinition::Counter(Arc::clone(&rule)),
                    });
                }
                Some(CssRule::CounterStyle(rule))
            }
            "import" => {
                let rule = parse_import(at);
                if let Some(layer) = &rule.layer {
                    let path: LayerPath = layer
                        .iter()
                        .map(|seg| LayerSegment::Named(seg.clone()))
                        .collect();
                    self.intern_layer_path(&path, &context.conditions);
                } else if rule.anonymous_layer {
                    self.next_anonymous_layer = self.next_anonymous_layer.saturating_add(1);
                    self.intern_layer_path(
                        &vec![LayerSegment::Anonymous(self.next_anonymous_layer)],
                        &context.conditions,
                    );
                }
                self.imports.push(rule.clone());
                Some(CssRule::Import(rule))
            }
            "namespace" => {
                let rule = parse_namespace(at)?;
                self.namespaces
                    .insert(rule.prefix.clone().unwrap_or_default(), rule.url.clone());
                Some(CssRule::Namespace(rule))
            }
            "charset" => {
                self.diagnostic(
                    "@charset is only meaningful at byte-stream decoding time",
                    "@charset",
                );
                Some(CssRule::Unknown(UnknownAtRule {
                    name,
                    prelude: at.prelude.clone(),
                    block: at.block.clone(),
                }))
            }
            _ => {
                self.diagnostic(
                    "at-rule preserved but semantic processing is not implemented in N04",
                    format!("@{name}"),
                );
                Some(CssRule::Unknown(UnknownAtRule {
                    name,
                    prelude: at.prelude.clone(),
                    block: at.block.clone(),
                }))
            }
        }
    }

    fn build_layer(
        &mut self,
        at: &RawAtRule,
        parent: Option<&SelectorList>,
        context: &BuildContext,
    ) -> Option<CssRule> {
        let trimmed = trim_whitespace_slice(&at.prelude);
        if at.block.is_none() {
            if parent.is_some() {
                self.diagnostic(
                    "@layer statement is invalid inside a style rule; rule dropped",
                    "@layer",
                );
                return None;
            }
            if trimmed.is_empty() {
                self.diagnostic("empty @layer statement; rule dropped", "@layer");
                return None;
            }
            let Some(names) = parse_layer_names_strict(trimmed) else {
                self.diagnostic(
                    "invalid @layer statement prelude; rule dropped",
                    serialize_component_values(&at.prelude),
                );
                return None;
            };
            for name in &names {
                let path = qualify_layer_path(&context.layer_path, name);
                self.intern_layer_path(&path, &context.conditions);
            }
            return Some(CssRule::LayerStatement(names));
        }
        // Spec: CSS Cascade Level 5 §6.4.1 — a `@layer` block rule takes either an empty
        // prelude (anonymous layer) or a single `<layer-name>`. Comma-separated lists like
        // `@layer a, b { ... }` are invalid and MUST be discarded.
        let (name, path) = if trimmed.is_empty() {
            self.next_anonymous_layer = self.next_anonymous_layer.saturating_add(1);
            let mut path = context.layer_path.clone();
            path.push(LayerSegment::Anonymous(self.next_anonymous_layer));
            (None, path)
        } else {
            let Some(mut names) = parse_layer_names_strict(trimmed) else {
                self.diagnostic(
                    "invalid @layer block prelude; rule dropped",
                    serialize_component_values(&at.prelude),
                );
                return None;
            };
            if names.len() != 1 {
                self.diagnostic(
                    "invalid @layer block with multiple layer names; rule dropped",
                    serialize_component_values(&at.prelude),
                );
                return None;
            }
            let single = names.pop()?;
            let path = qualify_layer_path(&context.layer_path, &single);
            (Some(single), path)
        };
        self.intern_layer_path(&path, &context.conditions);
        let mut nested_context = context.clone();
        nested_context.layer_path = path;
        let rules = at.block.as_ref().map_or_else(Vec::new, |block| {
            self.build_nested_block(block, parent, &nested_context)
        });
        Some(CssRule::LayerBlock { name, rules })
    }

    fn build_property_rule(&mut self, at: &RawAtRule, context: &BuildContext) -> Option<CssRule> {
        let trimmed = trim_whitespace_slice(&at.prelude);
        let Some(ComponentValue::PreservedToken(Token::Ident(name))) = trimmed.first() else {
            self.diagnostic(
                "@property missing custom property name",
                serialize_component_values(&at.prelude),
            );
            return None;
        };
        if !name.starts_with("--") || name.len() == 2 || trimmed.len() != 1 {
            self.diagnostic(
                "invalid @property prelude",
                serialize_component_values(&at.prelude),
            );
            return None;
        }
        let declarations = at
            .block
            .as_ref()
            .map_or_else(Vec::new, |block| parse_declaration_list_from_values(block));
        // Spec: CSS Properties and Values API Level 1 §3 — `syntax` and `inherits` are
        // required, and a non-universal syntax requires a matching, computationally
        // independent `initial-value`. A rule that fails validation is discarded whole.
        let registration = match crate::property::parse_property_descriptors(&declarations) {
            Ok(registration) => registration,
            Err(error) => {
                self.diagnostic(
                    format!("invalid @property rule: {error}"),
                    format!("@property {name}"),
                );
                return None;
            }
        };
        for descriptor in &registration.ignored_descriptors {
            self.diagnostic(
                "unknown @property descriptor ignored",
                format!("@property {name} {descriptor}"),
            );
        }
        let rule = PropertyRule {
            name: name.clone(),
            syntax: registration.syntax_text,
            inherits: registration.inherits,
            initial_value: registration.initial_value,
            conditions: context.conditions.clone(),
        };
        self.property_rules.push(rule.clone());
        self.properties.insert(name.clone(), rule.clone());
        Some(CssRule::Property(rule))
    }

    fn build_keyframes(&mut self, at: &RawAtRule) -> Option<KeyframesRule> {
        let name = crate::parse_keyframes_name(&at.prelude)
            .ok()?
            .as_str()
            .to_owned();
        at.block.as_ref()?;
        let mut keyframes = Vec::new();
        if let Some(block) = &at.block {
            for raw in parse_rules_from_values(block) {
                if let RawRule::Qualified(q) = raw {
                    let offsets = parse_keyframe_offsets(&q.prelude);
                    let declarations = parse_declaration_list_from_values(&q.block);
                    if offsets.is_empty() {
                        self.diagnostic(
                            "invalid keyframe selector",
                            serialize_component_values(&q.prelude),
                        );
                    } else {
                        keyframes.push(KeyframeBlock {
                            offsets,
                            declarations,
                        });
                    }
                }
            }
        }
        let rule = KeyframesRule {
            name: name.clone(),
            keyframes,
        };
        self.keyframes.insert(name, rule.clone());
        Some(rule)
    }
}

/// Appends a dotted layer name to the enclosing layer path, one segment per dot component.
///
/// Spec: CSS Cascade Level 5 §6.4.2 — a layer declared inside `@layer a` as `b` or `a.b`
/// nesting semantics produce path segments in order.
fn qualify_layer_path(parent: &LayerPath, name: &LayerName) -> LayerPath {
    let mut path = parent.clone();
    path.extend(name.iter().map(|seg| LayerSegment::Named(seg.clone())));
    path
}

fn parse_single_layer_name(values: &[ComponentValue]) -> Option<LayerName> {
    let mut name = Vec::new();
    let mut expect_ident = true;
    for value in trim_whitespace_slice(values) {
        match value {
            ComponentValue::PreservedToken(Token::Ident(part)) if expect_ident => {
                name.push(part.clone());
                expect_ident = false;
            }
            ComponentValue::PreservedToken(Token::Delim('.')) if !expect_ident => {
                expect_ident = true;
            }
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            _ => return None,
        }
    }
    (!name.is_empty() && !expect_ident).then_some(name)
}

fn parse_layer_names_strict(values: &[ComponentValue]) -> Option<Vec<LayerName>> {
    let parts = split_top_level_commas(values);
    if parts.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(parse_single_layer_name(part)?);
    }
    Some(out)
}

fn parse_layer_names(values: &[ComponentValue]) -> Vec<LayerName> {
    parse_layer_names_strict(values).unwrap_or_default()
}

/// Splits a leading combinator from a trimmed selector arm.
///
/// Spec: W3C Selectors Level 4 §3.4 — a relative selector may begin with a combinator.
fn leading_combinator(values: &[ComponentValue]) -> (Option<Combinator>, usize) {
    let (combinator, mut start) = match values.first() {
        Some(ComponentValue::PreservedToken(Token::Delim('>'))) => (Some(Combinator::Child), 1),
        Some(ComponentValue::PreservedToken(Token::Delim('+'))) => {
            (Some(Combinator::NextSibling), 1)
        }
        Some(ComponentValue::PreservedToken(Token::Delim('~'))) => {
            (Some(Combinator::SubsequentSibling), 1)
        }
        Some(ComponentValue::PreservedToken(Token::Delim('|')))
            if matches!(
                values.get(1),
                Some(ComponentValue::PreservedToken(Token::Delim('|')))
            ) =>
        {
            (Some(Combinator::Column), 2)
        }
        _ => (None, 0),
    };
    while matches!(
        values.get(start),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        start += 1;
    }
    (combinator, start)
}

fn parse_nested_selector_list(
    prelude: &[ComponentValue],
    parent: &SelectorList,
) -> Result<SelectorList, ()> {
    parse_rule_selector_list(prelude, Some(parent), false)
}

/// Parses the selector list of a style rule that is a direct child of an `@scope` block.
///
/// Scoped style rules accept a `<relative-selector-list>` whose relative selectors are
/// anchored at `:scope`, and a selector that does not start with a combinator but contains
/// `:scope` or the nesting selector `&` is interpreted as non-relative.
///
/// Spec: W3C CSS Cascade Level 6 §3.5.3.
fn parse_scoped_selector_list(
    prelude: &[ComponentValue],
    parent: Option<&SelectorList>,
) -> Result<SelectorList, ()> {
    parse_rule_selector_list(prelude, parent, true)
}

fn parse_rule_selector_list(
    prelude: &[ComponentValue],
    parent: Option<&SelectorList>,
    scoped: bool,
) -> Result<SelectorList, ()> {
    let mut selectors = Vec::new();
    for part in split_top_level_commas(prelude) {
        let trimmed = trim_whitespace_slice(part);
        if trimmed.is_empty() {
            return Err(());
        }
        let (leading, start) = leading_combinator(trimmed);
        // CSS Nesting 1 §3.1: the "contains the nesting selector" test is defined over the raw
        // component values, so an `&` inside an invalid forgiving-list argument still makes the
        // nested selector non-relative instead of implicitly nested.
        let contains_nesting_selector =
            component_values_contain_nesting_selector(&trimmed[start..]);
        let complex = parse_complex_selector(&trimmed[start..], SelectorParseOptions::default())
            .map_err(|_| ())?;
        let flattened = if let Some(combinator) = leading {
            if scoped {
                // Scoped relative selectors are relative to the scoping root, not to the
                // enclosing style rule (CSS Cascade 6 §3.5.3).
                absolutize_relative_selector(&complex, combinator)
            } else {
                let parent = parent.ok_or(())?;
                nest_selector_implicitly(
                    &substitute_nesting_selector(&complex, parent),
                    parent,
                    combinator,
                )
            }
        } else if scoped && (contains_nesting_selector || complex.contains_scope_pseudo()) {
            // Non-relative scoped selector: `&` and `:scope` denote the scoping root, so the
            // selector must not be nested against an enclosing style rule.
            complex
        } else if let Some(parent) = parent {
            let substituted = substitute_nesting_selector(&complex, parent);
            if contains_nesting_selector {
                substituted
            } else {
                nest_selector_implicitly(&substituted, parent, Combinator::Descendant)
            }
        } else {
            complex
        };
        // Selectors 4 §4.5: nesting can place a parent's `:has()` inside another
        // `:has()`. That selector is invalid and drops the whole rule.
        if flattened.contains_nested_has() {
            return Err(());
        }
        selectors.push(flattened);
    }
    if selectors.is_empty() {
        return Err(());
    }
    Ok(SelectorList { selectors })
}

fn parse_scope_prelude(
    values: &[ComponentValue],
    parent: Option<&SelectorList>,
    nested: bool,
) -> Option<ScopeSpec> {
    // CSS Cascade Level 6 §3.5.2: `@scope [ (<scope-start>) ]? [ to (<scope-end>) ]?`.
    // An explicit root or limit that fails to parse invalidates the whole rule. It must
    // not become an implicit root or an unlimited scope. The limit-only form
    // `@scope to (<scope-end>)` is valid.
    let trimmed = trim_whitespace_slice(values);
    if trimmed.is_empty() {
        return Some(ScopeSpec {
            root: None,
            limit: None,
        });
    }
    let mut pos = 0_usize;
    let root = if let ComponentValue::SimpleBlock {
        kind: crate::parser::BlockKind::Paren,
        value: root_values,
    } = &trimmed[0]
    {
        pos = 1;
        Some(parse_scope_selector(root_values, parent, false, nested)?)
    } else {
        None
    };
    pos = skip_scope_whitespace(trimmed, pos);
    let limit = if pos < trimmed.len() {
        let ComponentValue::PreservedToken(Token::Ident(to)) = &trimmed[pos] else {
            return None;
        };
        if !to.eq_ignore_ascii_case("to") {
            return None;
        }
        pos += 1;
        pos = skip_scope_whitespace(trimmed, pos);
        let ComponentValue::SimpleBlock {
            kind: crate::parser::BlockKind::Paren,
            value: limit_values,
        } = trimmed.get(pos)?
        else {
            return None;
        };
        pos += 1;
        Some(parse_scope_selector(limit_values, parent, true, nested)?)
    } else if root.is_none() {
        return None;
    } else {
        None
    };
    pos = skip_scope_whitespace(trimmed, pos);
    if pos != trimmed.len() {
        return None;
    }
    Some(ScopeSpec { root, limit })
}

fn skip_scope_whitespace(values: &[ComponentValue], mut pos: usize) -> usize {
    while matches!(
        values.get(pos),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        pos += 1;
    }
    pos
}

fn parse_scope_selector(
    values: &[ComponentValue],
    parent: Option<&SelectorList>,
    is_limit: bool,
    nested: bool,
) -> Option<SelectorList> {
    // Pseudo-elements cannot be scoping roots or limits (CSS Cascade 6 §3.5.2), and both
    // selector lists are unforgiving: any invalid arm invalidates the whole `@scope` rule.
    let options = SelectorParseOptions {
        allow_pseudo_elements: false,
        ..SelectorParseOptions::default()
    };
    let mut selectors = Vec::new();
    for part in split_top_level_commas(values) {
        let trimmed = trim_whitespace_slice(part);
        if trimmed.is_empty() {
            return None;
        }
        let (leading, start) = leading_combinator(trimmed);
        if leading.is_some() && !nested && !is_limit {
            // A top-level `<scope-start>` is a plain selector list; relative syntax is only
            // meaningful for a nested prelude (CSS Cascade 6 §3.5.5).
            return None;
        }
        let parsed = parse_complex_selector(&trimmed[start..], options).ok()?;
        let selector = match leading {
            Some(combinator) => {
                if is_limit || parent.is_none() {
                    // Anchored at the scoping root of the enclosing context.
                    absolutize_relative_selector(&parsed, combinator)
                } else {
                    let parent = parent?;
                    nest_selector_implicitly(
                        &substitute_nesting_selector(&parsed, parent),
                        parent,
                        combinator,
                    )
                }
            }
            None => {
                if is_limit {
                    // `<scope-end>` is relative to the scoping root: `.limit` behaves like
                    // `:scope .limit`, while `&`/`:scope` stay explicit (CSS Cascade 6 §3.5.4).
                    if parsed.contains_nesting_selector() || parsed.contains_scope_pseudo() {
                        parsed
                    } else {
                        absolutize_relative_selector(&parsed, Combinator::Descendant)
                    }
                } else if let Some(parent) = parent {
                    // CSS Nesting Level 1 §3.3.1: `&` in `<scope-start>` refers to the nearest
                    // ancestor style rule, and other selectors are nested under it implicitly.
                    // A `:scope` refers to the outer context's scoping root and is left for
                    // the matcher to resolve (CSS Cascade 6 §3.5.4).
                    if parsed.contains_nesting_selector() {
                        substitute_nesting_selector(&parsed, parent)
                    } else if parsed.contains_scope_pseudo() {
                        parsed
                    } else {
                        nest_selector_implicitly(&parsed, parent, Combinator::Descendant)
                    }
                } else if nested
                    && !parsed.contains_nesting_selector()
                    && !parsed.contains_scope_pseudo()
                {
                    // CSS Cascade 6 §3.5.5: an inner prelude is scoped by the outer one.
                    absolutize_relative_selector(&parsed, Combinator::Descendant)
                } else {
                    parsed
                }
            }
        };
        if selector.contains_nested_has() {
            return None;
        }
        selectors.push(selector);
    }
    if selectors.is_empty() {
        return None;
    }
    Some(SelectorList { selectors })
}

/// Selector list matching the implicit scoping root with zero specificity.
///
/// Spec: CSS Cascade Level 6 §3.5.6 — declarations directly inside `@scope` are wrapped in a
/// nested declarations rule that matches the scoping root with zero specificity, equivalent to
/// `:where(:scope)`.
fn implicit_scope_selector_list() -> SelectorList {
    let scope = ComplexSelector {
        compounds: vec![CompoundSelector {
            simples: vec![SimpleSelector::PseudoClass(PseudoClass::Scope)],
        }],
        combinators: Vec::new(),
    };
    SelectorList {
        selectors: vec![ComplexSelector {
            compounds: vec![CompoundSelector {
                simples: vec![SimpleSelector::PseudoClass(PseudoClass::Where(
                    SelectorList {
                        selectors: vec![scope],
                    },
                ))],
            }],
            combinators: Vec::new(),
        }],
    }
}

/// Declarations inside `@scope` belong to the scoping root, not to the enclosing style rule.
fn declaration_target(
    parent: Option<&SelectorList>,
    context: &BuildContext,
) -> Option<SelectorList> {
    if context.scope_body {
        Some(implicit_scope_selector_list())
    } else {
        parent.cloned()
    }
}

fn parse_import(at: &RawAtRule) -> ImportRule {
    let trimmed = trim_whitespace_slice(&at.prelude);
    let mut url = String::new();
    let mut rest_start = 0;
    if let Some(first) = trimmed.first() {
        match first {
            ComponentValue::PreservedToken(Token::String(value) | Token::Url(value)) => {
                url = value.clone();
                rest_start = 1;
            }
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
                if let Some(ComponentValue::PreservedToken(Token::String(value))) =
                    trim_whitespace_slice(value).first()
                {
                    url = value.clone();
                }
                rest_start = 1;
            }
            _ => {}
        }
    }
    let rest = &trimmed[rest_start.min(trimmed.len())..];
    let mut layer = None;
    let mut anonymous_layer = false;
    for (idx, value) in rest.iter().enumerate() {
        match value {
            ComponentValue::PreservedToken(Token::Ident(ident))
                if ident.eq_ignore_ascii_case("layer") =>
            {
                anonymous_layer = true;
            }
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("layer") => {
                layer = parse_layer_names(value).into_iter().next();
            }
            _ => {
                let _ = idx;
            }
        }
    }
    let is_anonymous = anonymous_layer && layer.is_none();
    ImportRule {
        url,
        layer,
        anonymous_layer: is_anonymous,
        prelude: at.prelude.clone(),
        media: parse_media_query_list(rest),
    }
}

fn parse_namespace(at: &RawAtRule) -> Option<NamespaceRule> {
    let trimmed = trim_whitespace_slice(&at.prelude);
    let mut prefix = None;
    let mut url = None;
    for value in trimmed {
        match value {
            ComponentValue::PreservedToken(Token::Ident(ident)) if url.is_none() => {
                prefix = Some(ident.clone());
            }
            ComponentValue::PreservedToken(Token::String(value) | Token::Url(value)) => {
                url = Some(value.clone());
            }
            ComponentValue::Function { name, value } if name.eq_ignore_ascii_case("url") => {
                if let Some(ComponentValue::PreservedToken(Token::String(value))) =
                    trim_whitespace_slice(value).first()
                {
                    url = Some(value.clone());
                }
            }
            ComponentValue::PreservedToken(Token::Whitespace) => {}
            _ => return None,
        }
    }
    url.map(|url| NamespaceRule { prefix, url })
}

fn parse_keyframe_offsets(values: &[ComponentValue]) -> Vec<f64> {
    split_top_level_commas(values)
        .iter()
        .filter_map(|part| {
            let trimmed = trim_whitespace_slice(part);
            match trimmed {
                [ComponentValue::PreservedToken(Token::Ident(ident))] => {
                    if ident.eq_ignore_ascii_case("from") {
                        Some(0.0)
                    } else if ident.eq_ignore_ascii_case("to") {
                        Some(1.0)
                    } else {
                        None
                    }
                }
                [ComponentValue::PreservedToken(Token::Percentage { value, .. })] => {
                    // CSS Animations 1 §4: keyframe offsets outside 0%-100% are invalid and
                    // the keyframe selector must be ignored, never clamped.
                    (0.0..=100.0).contains(value).then_some(value / 100.0)
                }
                _ => None,
            }
        })
        .collect()
}

/// Drops compiled rules whose selectors reference undeclared namespace prefixes.
///
/// Spec: CSS Namespaces Level 1 §2.1 and Selectors Level 4 §4.2 — `:is()` and `:where()`
/// are forgiving, so an undeclared prefix drops that arm and keeps the rest. `:not()`,
/// `:has()`, and `of` lists are strict. A style rule's own selector list is not forgiving:
/// one invalid complex selector drops the whole rule.
fn validate_namespace_prefixes(builder: &mut StylesheetBuilder) {
    let namespaces = builder.namespaces.clone();
    let mut valid_rules = Vec::new();
    for mut rule in std::mem::take(&mut builder.style_rules) {
        let mut selectors = Vec::with_capacity(rule.selectors.selectors.len());
        for selector in &rule.selectors.selectors {
            let Some(sanitized) = sanitize_complex(selector, &namespaces) else {
                selectors.clear();
                break;
            };
            selectors.push(sanitized);
        }
        if selectors.is_empty() {
            builder.diagnostic(
                "style rule dropped: selector uses an undeclared namespace prefix",
                rule.selector_text.clone(),
            );
            continue;
        }
        rule.selectors = SelectorList { selectors };
        valid_rules.push(rule);
    }
    builder.style_rules = valid_rules;
}

fn constraint_declared(
    constraint: Option<&crate::selector::NamespaceConstraint>,
    namespaces: &HashMap<String, String>,
) -> bool {
    !matches!(
        constraint,
        Some(crate::selector::NamespaceConstraint::Prefix(prefix))
            if !namespaces.contains_key(prefix)
    )
}

fn sanitize_complex(
    selector: &crate::selector::ComplexSelector,
    namespaces: &HashMap<String, String>,
) -> Option<crate::selector::ComplexSelector> {
    use crate::selector::{ComplexSelector, CompoundSelector};
    let mut compounds = Vec::with_capacity(selector.compounds.len());
    for compound in &selector.compounds {
        let mut simples = Vec::with_capacity(compound.simples.len());
        for simple in &compound.simples {
            simples.push(sanitize_simple(simple, namespaces)?);
        }
        compounds.push(CompoundSelector { simples });
    }
    ComplexSelector::new(compounds, selector.combinators.clone())
}

fn sanitize_simple(
    simple: &crate::selector::SimpleSelector,
    namespaces: &HashMap<String, String>,
) -> Option<crate::selector::SimpleSelector> {
    use crate::selector::SimpleSelector;
    match simple {
        SimpleSelector::Universal(namespace) => {
            constraint_declared(namespace.as_ref(), namespaces).then(|| simple.clone())
        }
        SimpleSelector::Type { namespace, .. } => {
            constraint_declared(namespace.as_ref(), namespaces).then(|| simple.clone())
        }
        SimpleSelector::Attribute(attr) => {
            constraint_declared(attr.namespace.as_ref(), namespaces).then(|| simple.clone())
        }
        SimpleSelector::PseudoClass(pseudo) => Some(SimpleSelector::PseudoClass(sanitize_pseudo(
            pseudo, namespaces,
        )?)),
        SimpleSelector::Class(_)
        | SimpleSelector::ClassPrefix(_)
        | SimpleSelector::Id(_)
        | SimpleSelector::PseudoElement(_)
        | SimpleSelector::Nesting => Some(simple.clone()),
    }
}

fn sanitize_pseudo(
    pseudo: &crate::selector::PseudoClass,
    namespaces: &HashMap<String, String>,
) -> Option<crate::selector::PseudoClass> {
    use crate::selector::{PseudoClass, RelativeSelector};
    match pseudo {
        PseudoClass::Is(list) => Some(PseudoClass::Is(forgiving_selector_list(list, namespaces))),
        PseudoClass::Where(list) => Some(PseudoClass::Where(forgiving_selector_list(
            list, namespaces,
        ))),
        PseudoClass::Not(list) => Some(PseudoClass::Not(strict_selector_list(list, namespaces)?)),
        PseudoClass::HasSlotted(Some(list)) => Some(PseudoClass::HasSlotted(Some(
            strict_selector_list(list, namespaces)?,
        ))),
        PseudoClass::Has(relatives) => {
            let mut kept = Vec::with_capacity(relatives.len());
            for relative in relatives {
                kept.push(RelativeSelector {
                    combinator: relative.combinator,
                    selector: sanitize_complex(&relative.selector, namespaces)?,
                });
            }
            Some(PseudoClass::Has(kept))
        }
        PseudoClass::NthChild(nth) => Some(PseudoClass::NthChild(Box::new(sanitize_nth(
            nth, namespaces,
        )?))),
        PseudoClass::NthLastChild(nth) => Some(PseudoClass::NthLastChild(Box::new(sanitize_nth(
            nth, namespaces,
        )?))),
        _ => Some(pseudo.clone()),
    }
}

fn sanitize_nth(
    nth: &crate::selector::NthSelector,
    namespaces: &HashMap<String, String>,
) -> Option<crate::selector::NthSelector> {
    use crate::selector::NthSelector;
    let of = match &nth.of {
        Some(list) => Some(strict_selector_list(list, namespaces)?),
        None => None,
    };
    Some(NthSelector {
        an_plus_b: nth.an_plus_b,
        of,
    })
}

fn forgiving_selector_list(
    list: &SelectorList,
    namespaces: &HashMap<String, String>,
) -> SelectorList {
    SelectorList {
        selectors: list
            .selectors
            .iter()
            .filter_map(|selector| sanitize_complex(selector, namespaces))
            .collect(),
    }
}

fn strict_selector_list(
    list: &SelectorList,
    namespaces: &HashMap<String, String>,
) -> Option<SelectorList> {
    let mut selectors = Vec::with_capacity(list.selectors.len());
    for selector in &list.selectors {
        selectors.push(sanitize_complex(selector, namespaces)?);
    }
    Some(SelectorList { selectors })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_nested_rules_with_is_parent_and_order() {
        let sheet = Stylesheet::parse(
            ".foo, .bar { color: red; &:hover { color: blue; } + .baz, &.qux { color: green; } color: white; }",
        );
        assert_eq!(sheet.style_rules.len(), 4);
        let hover = &sheet.style_rules[1];
        assert_eq!(hover.selectors.selectors.len(), 1);
        assert_eq!(hover.declarations.len(), 1);
        let nested = &sheet.style_rules[2];
        assert_eq!(nested.selectors.selectors.len(), 2);
        assert_eq!(sheet.diagnostics.len(), 0);
    }

    #[test]
    fn parses_layers_nested_conditions_scope_and_keyframes() {
        let sheet = Stylesheet::parse(
            "@layer base, theme; @layer base { @media (width > 10px) { @scope (.card) to (.content) { .x { color: red; } } } } @keyframes spin { from { opacity: 0; } to { opacity: 1; } }",
        );
        assert!(sheet.layer_order.len() >= 2);
        assert_eq!(sheet.style_rules.len(), 1);
        let rule = &sheet.style_rules[0];
        assert_eq!(rule.layer_path.len(), 1);
        assert_eq!(rule.conditions.len(), 1);
        assert_eq!(rule.scopes.len(), 1);
        assert!(sheet.keyframes.contains_key("spin"));
    }

    #[test]
    fn parses_font_face_property_import_namespace_and_preserves_unknown() {
        let sheet = Stylesheet::parse(
            "@import url(x.css) layer(base) screen; @namespace svg url(http://www.w3.org/2000/svg); @font-face { font-family: X; src: url(x.woff2); } @property --len { syntax: '<length>'; inherits: false; initial-value: 0px; } @future-rule nonsense { x: y; }",
        );
        assert_eq!(sheet.imports.len(), 1);
        assert_eq!(
            sheet.namespaces.get("svg").map(String::as_str),
            Some("http://www.w3.org/2000/svg")
        );
        assert_eq!(sheet.font_faces.len(), 1);
        assert!(sheet.properties.contains_key("--len"));
        assert!(
            sheet
                .rules
                .iter()
                .any(|rule| matches!(rule, CssRule::Unknown(_)))
        );
        assert_ne!(sheet.diagnostics.len(), 0);
    }

    #[test]
    fn content_addressed_cache_shares_identical_sources() {
        let mut cache = StylesheetCache::default();
        let a = cache.get_or_parse(".x { color: red; }");
        let b = cache.get_or_parse(".x { color: red; }");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn invalid_selector_is_diagnostic_not_panic() {
        let sheet = Stylesheet::parse(".valid, :unknown { color: red; } .ok { color: blue; }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_ne!(sheet.diagnostics.len(), 0);
    }

    #[test]
    fn conditional_layer_does_not_dedupe_later_unconditional_layer() {
        let sheet = Stylesheet::parse(
            "@media (width: 1px) { @layer a {} } @layer b {} @layer a { div { color: red; } }",
        );
        let a_entries: Vec<_> = sheet
            .layer_order
            .iter()
            .filter(|e| e.path == vec![LayerSegment::Named("a".to_owned())])
            .collect();
        assert_eq!(a_entries.len(), 2);
        assert_ne!(a_entries[0].conditions.as_slice(), &[] as &[RuleCondition]);
        assert_eq!(a_entries[1].conditions.as_slice(), &[] as &[RuleCondition]);
    }

    #[test]
    fn invalid_comma_separated_layer_block_is_dropped() {
        let sheet = Stylesheet::parse("@layer a, b { div { color: rgb(1, 1, 1); } }");
        assert_eq!(sheet.style_rules.as_slice(), &[] as &[CompiledStyleRule]);
        assert_ne!(sheet.diagnostics.as_slice(), &[] as &[StylesheetDiagnostic]);
    }

    #[test]
    fn scope_comma_separated_leading_combinators_and_scope_limit() {
        let sheet = Stylesheet::parse(
            "@scope (.card) to (:scope > .limit) { > div, > span { color: red; } }",
        );
        assert_eq!(sheet.style_rules.len(), 1);
        let rule = &sheet.style_rules[0];
        assert_eq!(rule.selectors.selectors.len(), 2);
        assert_eq!(rule.scopes.len(), 1);
        assert!(rule.scopes[0].limit.is_some());
    }

    #[test]
    fn property_rules_preserve_source_order_and_conditions() {
        let sheet = Stylesheet::parse(
            "@property --p { syntax: '<color>'; inherits: false; initial-value: red; }
             @media (width: 1px) { @property --p { syntax: '<color>'; inherits: false; initial-value: blue; } }",
        );
        assert_eq!(sheet.property_rules.len(), 2);
        assert_eq!(
            sheet.property_rules[0].conditions.as_slice(),
            &[] as &[RuleCondition]
        );
        assert_eq!(sheet.property_rules[1].conditions.len(), 1);
    }

    #[test]
    fn invalid_property_registrations_are_dropped_with_diagnostics() {
        let sheet = Stylesheet::parse(
            "@property --missing-inherits { syntax: '<length>'; initial-value: 0px; }
             @property --missing-initial { syntax: '<length>'; inherits: false; }
             @property --bad-syntax { syntax: '<nope>'; inherits: false; initial-value: 0px; }
             @property --relative { syntax: '<length>'; inherits: false; initial-value: 1em; }
             @property --ok { syntax: '*'; inherits: true; }
             @property --unknown { syntax: '*'; inherits: false; future: 1; }",
        );
        assert_eq!(sheet.property_rules.len(), 2);
        assert_eq!(sheet.property_rules[0].name, "--ok");
        assert_eq!(sheet.property_rules[1].name, "--unknown");
        assert!(sheet.properties.contains_key("--ok"));
        assert!(!sheet.properties.contains_key("--relative"));
        assert!(!sheet.properties.contains_key("--missing-initial"));
        assert_eq!(
            sheet
                .rules
                .iter()
                .filter(|rule| matches!(rule, CssRule::Property(_)))
                .count(),
            2
        );
        assert!(sheet.diagnostics.len() >= 5);
    }

    #[test]
    fn invalid_explicit_scope_boundaries_reject_the_rule() {
        let invalid =
            Stylesheet::parse("@scope (.card) to (:unknown-pseudo) { p { color: red; } }");
        assert_eq!(invalid.style_rules.as_slice(), &[] as &[CompiledStyleRule]);
        let bad_root = Stylesheet::parse("@scope (:unknown-pseudo) { p { color: red; } }");
        assert_eq!(bad_root.style_rules.as_slice(), &[] as &[CompiledStyleRule]);
        let junk = Stylesheet::parse("@scope (.card) trailing { p { color: red; } }");
        assert_eq!(junk.style_rules.as_slice(), &[] as &[CompiledStyleRule]);

        let limit_only = Stylesheet::parse("@scope to (.stop) { p { color: red; } }");
        assert_eq!(limit_only.style_rules.len(), 1);
        assert!(limit_only.style_rules[0].scopes[0].root.is_none());
        assert!(limit_only.style_rules[0].scopes[0].limit.is_some());

        let implicit = Stylesheet::parse("@scope { p { color: red; } }");
        assert_eq!(implicit.style_rules.len(), 1);
        assert!(implicit.style_rules[0].scopes[0].root.is_none());
        assert!(implicit.style_rules[0].scopes[0].limit.is_none());
    }

    #[test]
    fn forgiving_namespace_lists_drop_invalid_arms_only() {
        let kept = Stylesheet::parse(":is(.card, undeclared|p) { color: red; }");
        assert_eq!(forgiving_arm_count(&kept), Some(1));
        assert_eq!(forgiving_class(&kept).as_deref(), Some("card"));

        let where_kept = Stylesheet::parse(":where(.card, undeclared|p) { color: red; }");
        assert_eq!(forgiving_arm_count(&where_kept), Some(1));

        let empty_is = Stylesheet::parse(":is(undeclared|p) { color: red; }");
        assert_eq!(empty_is.style_rules.len(), 1);
        assert_eq!(forgiving_arm_count(&empty_is), Some(0));

        for css in [
            ":not(.card, undeclared|p) { color: red; }",
            ":has(undeclared|p) { color: red; }",
            ":nth-child(1 of undeclared|p) { color: red; }",
            "div, undeclared|p { color: red; }",
        ] {
            let sheet = Stylesheet::parse(css);
            assert_eq!(
                sheet.style_rules.as_slice(),
                &[] as &[CompiledStyleRule],
                "{css}"
            );
        }
    }

    fn forgiving_arm_count(sheet: &Stylesheet) -> Option<usize> {
        forgiving_list(sheet).map(|list| list.selectors.len())
    }

    fn forgiving_class(sheet: &Stylesheet) -> Option<String> {
        use crate::selector::SimpleSelector;
        let list = forgiving_list(sheet)?;
        let inner = list.selectors.first()?;
        for compound in &inner.compounds {
            for simple in &compound.simples {
                if let SimpleSelector::Class(class) = simple {
                    return Some(class.clone());
                }
            }
        }
        None
    }

    fn forgiving_list(sheet: &Stylesheet) -> Option<&crate::selector::SelectorList> {
        use crate::selector::{PseudoClass, SimpleSelector};
        let rule = sheet.style_rules.first()?;
        for selector in &rule.selectors.selectors {
            for compound in &selector.compounds {
                for simple in &compound.simples {
                    if let SimpleSelector::PseudoClass(
                        PseudoClass::Is(list) | PseudoClass::Where(list),
                    ) = simple
                    {
                        return Some(list);
                    }
                }
            }
        }
        None
    }

    /// Canonical textual rendering of a parsed selector list, used to assert the flattened
    /// `@scope` model without depending on source whitespace.
    fn describe(list: &SelectorList) -> Vec<String> {
        list.selectors.iter().map(describe_complex).collect()
    }

    fn describe_complex(selector: &ComplexSelector) -> String {
        let mut out = String::new();
        for (index, compound) in selector.compounds.iter().enumerate() {
            if index > 0 {
                out.push_str(match selector.combinators[index - 1] {
                    Combinator::Descendant => " ",
                    Combinator::Child => " > ",
                    Combinator::NextSibling => " + ",
                    Combinator::SubsequentSibling => " ~ ",
                    Combinator::Column => " || ",
                });
            }
            for simple in &compound.simples {
                out.push_str(&describe_simple(simple));
            }
        }
        out
    }

    fn describe_simple(simple: &SimpleSelector) -> String {
        match simple {
            SimpleSelector::Universal(_) => "*".to_owned(),
            SimpleSelector::Type { name, .. } => name.clone(),
            SimpleSelector::Class(class) => format!(".{class}"),
            SimpleSelector::ClassPrefix(prefix) => format!(".{prefix}*"),
            SimpleSelector::Id(id) => format!("#{id}"),
            SimpleSelector::Attribute(_) => "[attribute]".to_owned(),
            SimpleSelector::PseudoClass(PseudoClass::Scope) => ":scope".to_owned(),
            SimpleSelector::PseudoClass(PseudoClass::Is(list)) => {
                format!(":is({})", describe(list).join(", "))
            }
            SimpleSelector::PseudoClass(PseudoClass::Where(list)) => {
                format!(":where({})", describe(list).join(", "))
            }
            SimpleSelector::PseudoClass(PseudoClass::Root) => ":root".to_owned(),
            SimpleSelector::PseudoClass(PseudoClass::Hover) => ":hover".to_owned(),
            SimpleSelector::PseudoClass(other) => format!("{other:?}"),
            SimpleSelector::PseudoElement(element) => format!("{element:?}"),
            SimpleSelector::Nesting => "&".to_owned(),
        }
    }

    fn scope_of(sheet: &Stylesheet) -> ScopeSpec {
        sheet
            .rules
            .iter()
            .find_map(|rule| match rule {
                CssRule::Scope { scope, .. } => Some(scope.clone()),
                _ => None,
            })
            .unwrap_or(ScopeSpec {
                root: None,
                limit: None,
            })
    }

    fn describe_optional(list: Option<&SelectorList>) -> Vec<String> {
        list.map_or_else(Vec::new, describe)
    }

    fn selector_list_text(list: &SelectorList) -> Vec<String> {
        describe(list)
    }

    #[test]
    fn scope_prelude_accepts_valid_forms_and_rejects_invalid_ones() {
        // Cases ported from WPT css/css-cascade/at-scope-parsing.html.
        for prelude in [
            "@scope (.a)",
            "@scope (.a + .b)",
            "@scope (.a:hover)",
            "@scope (.a:hover, #b, div)",
            "@scope (:is(div, span))",
            "@scope (.a) to (.b)",
            "@scope (.a)to (.b)",
            "@scope (.a) to (.b:hover, #c, div)",
            "@scope",
            "@scope to (.a)",
            "@scope (.a) to (&)",
            "@scope (.a) to (& > &)",
            "@scope (.a) to (> .b)",
            "@scope (.a) to (+ .b)",
            "@scope (.a) to (~ .b)",
        ] {
            let sheet = Stylesheet::parse(&format!("{prelude} {{ p {{ color: red; }} }}"));
            assert!(
                sheet
                    .rules
                    .iter()
                    .any(|rule| matches!(rule, CssRule::Scope { .. })),
                "{prelude} must parse as an @scope rule"
            );
            assert_eq!(
                sheet.style_rules.len(),
                1,
                "{prelude} must scope its contained style rule"
            );
            assert!(
                sheet.diagnostics.is_empty(),
                "{prelude} produced diagnostics: {:?}",
                sheet.diagnostics
            );
        }

        for prelude in [
            "@scope ()",
            "@scope to ()",
            "@scope () to ()",
            "@scope (.c <> .d)",
            "@scope (.a, .c <> .d)",
            "@scope (.a <> .b, .c)",
            "@scope (div::before)",
            "@scope (div::after)",
            "@scope (slotted(div))",
            "@scope (.a) to (div::before)",
            "@scope (> &) to (>>)",
            "@scope div",
            "@scope (.a) unknown (.c)",
            "@scope (.a) to unknown (.c)",
            "@scope (.a) 1px (.c)",
            "@scope (.a) to unknown(c)",
            "@scope unknown(.a)",
            "@scope 1px",
            "@scope creep",
            "@scope (.a) from (.c)",
        ] {
            let sheet = Stylesheet::parse(&format!("{prelude} {{ p {{ color: red; }} }}"));
            assert!(
                !sheet
                    .rules
                    .iter()
                    .any(|rule| matches!(rule, CssRule::Scope { .. })),
                "{prelude} must be rejected"
            );
            assert!(
                !sheet.diagnostics.is_empty(),
                "{prelude} must report a diagnostic for the dropped rule"
            );
        }
    }

    #[test]
    fn scope_end_selectors_are_relative_to_the_scoping_root() {
        let sheet = Stylesheet::parse("@scope (.a) to (.b) { :scope { color: red; } }");
        let scope = scope_of(&sheet);
        assert_eq!(
            describe_optional(scope.root.as_ref()),
            vec![".a".to_owned()]
        );
        // `<scope-end>` arms get an implicit `:scope` ancestor (WPT scope-nesting.html).
        assert_eq!(
            describe_optional(scope.limit.as_ref()),
            vec![":scope .b".to_owned()]
        );

        let sheet = Stylesheet::parse("@scope (.a) to (> .b) { :scope { color: red; } }");
        assert_eq!(
            describe_optional(scope_of(&sheet).limit.as_ref()),
            vec![":scope > .b".to_owned()]
        );

        // `&` in `<scope-end>` denotes the scoping root, never the enclosing style rule.
        let sheet = Stylesheet::parse("@scope (.a) to (& > .b) { :scope { color: red; } }");
        assert_eq!(
            describe_optional(scope_of(&sheet).limit.as_ref()),
            vec!["& > .b".to_owned()]
        );

        let sheet =
            Stylesheet::parse(".nest { @scope (.b) to (& .limit) { :scope { color: red; } } }");
        let scope = &sheet.style_rules[0].scopes[0];
        assert_eq!(
            describe_optional(scope.limit.as_ref()),
            vec!["& .limit".to_owned()]
        );
        // A nested `<scope-start>` is implicitly relative to its nesting context.
        assert_eq!(
            describe_optional(scope.root.as_ref()),
            vec![":is(.nest) .b".to_owned()]
        );
    }

    #[test]
    fn nested_scope_preludes_are_scoped_by_the_outer_scope() {
        let sheet = Stylesheet::parse(
            "@scope (.outer) { @scope (> .inner) { p { color: red; } } :scope { color: blue; } }",
        );
        assert_eq!(sheet.style_rules.len(), 2);
        let inner = &sheet.style_rules[0];
        assert_eq!(inner.scopes.len(), 2);
        assert_eq!(
            describe_optional(inner.scopes[0].root.as_ref()),
            vec![".outer".to_owned()]
        );
        assert_eq!(
            describe_optional(inner.scopes[1].root.as_ref()),
            vec![":scope > .inner".to_owned()]
        );

        let sheet = Stylesheet::parse("@scope (.outer) { @scope (.inner) { p { color: red; } } }");
        assert_eq!(sheet.style_rules[0].scopes.len(), 2);
        assert_eq!(
            describe_optional(sheet.style_rules[0].scopes[1].root.as_ref()),
            vec![":scope .inner".to_owned()]
        );

        // A `:scope` prelude resolves against the enclosing scope, so it is left intact.
        let sheet =
            Stylesheet::parse("@scope (.outer) { @scope (:scope) { :scope { color: red; } } }");
        assert_eq!(sheet.style_rules[0].scopes.len(), 2);
        assert_eq!(
            describe_optional(sheet.style_rules[0].scopes[1].root.as_ref()),
            vec![":scope".to_owned()]
        );

        // Same for a `:scope` prelude inside a style rule: it refers to the outer context
        // rather than being implicitly nested under the ancestor selector.
        let sheet = Stylesheet::parse(".a { @scope (:scope > .x) { p { color: red; } } }");
        assert_eq!(sheet.style_rules[0].scopes.len(), 1);
        assert_eq!(
            describe_optional(sheet.style_rules[0].scopes[0].root.as_ref()),
            vec![":scope > .x".to_owned()]
        );
    }

    #[test]
    fn top_level_scope_start_rejects_relative_selectors() {
        let sheet = Stylesheet::parse("@scope (> .a) { p { color: red; } }");
        assert_eq!(sheet.style_rules.as_slice(), &[] as &[CompiledStyleRule]);
        assert_ne!(sheet.diagnostics.as_slice(), &[] as &[StylesheetDiagnostic]);
    }

    #[test]
    fn scoped_style_rules_anchor_relative_selectors_at_the_scope_root() {
        let sheet = Stylesheet::parse("@scope (.card) { > div, > span { color: red; } }");
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":scope > div".to_owned(), ":scope > span".to_owned()]
        );

        // Even inside a nested group rule, relative selectors belong to the scoping root.
        let sheet = Stylesheet::parse(".a { @scope (.b) { > .c { color: red; } } }");
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":scope > .c".to_owned()]
        );

        // `:scope` selectors are non-relative and must not acquire the enclosing style rule.
        let sheet = Stylesheet::parse(".a { @scope (.b) { :scope .x { color: red; } } }");
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":scope .x".to_owned()]
        );

        // `&` directly inside `@scope` denotes the scoping root.
        let sheet = Stylesheet::parse(".a { @scope (.b) { &.c { color: red; } } }");
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec!["&.c".to_owned()]
        );
        assert_eq!(
            sheet.style_rules[0].selectors.selectors[0].specificity(),
            crate::selector::Specificity::new(0, 1, 0)
        );

        // Nested style rules keep their nearest ancestor style rule as `&`.
        let sheet =
            Stylesheet::parse(".a { @scope (.b) { .c { color: blue; & .d { color: red; } } } }");
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":is(.a) .c".to_owned()]
        );
        assert_eq!(
            selector_list_text(&sheet.style_rules[1].selectors),
            vec![":is(:is(.a) .c) .d".to_owned()]
        );
    }

    #[test]
    fn declarations_directly_inside_scope_match_the_scoping_root() {
        let sheet = Stylesheet::parse("@scope (.a) { color: red; }");
        assert_eq!(sheet.style_rules.len(), 1);
        let rule = &sheet.style_rules[0];
        assert_eq!(
            selector_list_text(&rule.selectors),
            vec![":where(:scope)".to_owned()]
        );
        assert_eq!(
            rule.selectors.selectors[0].specificity(),
            crate::selector::Specificity::ZERO
        );
        assert_eq!(rule.scopes.len(), 1);

        // Also true when `@scope` is nested inside a style rule: the declarations belong to
        // the root, not to the enclosing style rule.
        let sheet = Stylesheet::parse(".a { @scope (.b) { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":where(:scope)".to_owned()]
        );

        // Declarations in a conditional group rule inside `@scope` behave the same way.
        let sheet = Stylesheet::parse("@scope (.a) { @media screen { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":where(:scope)".to_owned()]
        );
        assert_eq!(sheet.style_rules[0].conditions.len(), 1);
    }

    /// Returns the `contents` of the first style rule in the stylesheet.
    fn first_style_contents(sheet: &Stylesheet) -> &[StyleRuleContent] {
        sheet
            .rules
            .iter()
            .find_map(|rule| match rule {
                CssRule::Style(style) => Some(style.contents.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Returns the child rules of the first nested group rule with the given kind name.
    fn nested_group_rules(contents: &[StyleRuleContent], want: &str) -> Vec<CssRule> {
        contents
            .iter()
            .find_map(|content| match content {
                StyleRuleContent::Rule(rule) if rule_kind_matches(rule, want) => {
                    Some(child_rules(rule))
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    fn rule_kind_matches(rule: &CssRule, want: &str) -> bool {
        matches!(
            (rule, want),
            (CssRule::Media { .. }, "media")
                | (CssRule::Supports { .. }, "supports")
                | (CssRule::Container { .. }, "container")
                | (CssRule::Scope { .. }, "scope")
                | (CssRule::LayerBlock { .. }, "layer")
        )
    }

    fn child_rules(rule: &CssRule) -> Vec<CssRule> {
        match rule {
            CssRule::Media { rules, .. }
            | CssRule::Supports { rules, .. }
            | CssRule::Container { rules, .. }
            | CssRule::Scope { rules, .. }
            | CssRule::LayerBlock { rules, .. } => rules.clone(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn nesting_selector_flattens_in_compound_and_suffix_positions() {
        // CSS Nesting 1 §4: the position of `&` inside a compound does not change behavior; it may
        // appear before or after class/id/attribute/pseudo-class simples, and it may repeat.
        let sheet = Stylesheet::parse(
            ".foo { &.bar { color: red; } .baz& { color: green; } div& { color: blue; } \
             .parent & { color: teal; } && { color: black; } [data-x]& { color: gray; } }",
        );
        assert_eq!(sheet.diagnostics, Vec::new());
        assert_eq!(
            sheet
                .style_rules
                .iter()
                .map(|rule| describe(&rule.selectors))
                .collect::<Vec<_>>(),
            vec![
                vec![":is(.foo).bar".to_owned()],
                vec![".baz:is(.foo)".to_owned()],
                vec!["div:is(.foo)".to_owned()],
                vec![".parent :is(.foo)".to_owned()],
                vec![":is(.foo):is(.foo)".to_owned()],
                vec!["[attribute]:is(.foo)".to_owned()],
            ]
        );
    }

    #[test]
    fn type_selector_must_precede_the_nesting_selector() {
        // CSS Nesting 1 §3.1 and §4: `&div` is illegal because a type selector must come first in
        // a compound selector; `div&` is the valid spelling.
        let sheet = Stylesheet::parse(".foo { &div { color: red; } div& { color: blue; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec!["div:is(.foo)".to_owned()]
        );
        assert!(
            sheet
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.context.contains("&div")),
            "the dropped rule must be reported: {:?}",
            sheet.diagnostics
        );

        // Top-level `&div` is equally invalid.
        let sheet = Stylesheet::parse("&div { color: red; }");
        assert_eq!(sheet.style_rules.as_slice(), &[] as &[CompiledStyleRule]);
    }

    #[test]
    fn invalid_nested_style_rule_is_ignored_without_invalidating_the_parent() {
        // CSS Nesting 1 §3.1: an invalid nested style rule is ignored along with its contents, but
        // the parent rule and its other declarations survive.
        let sheet =
            Stylesheet::parse(".a { color: green; .b, :unknown { color: red; } color: blue; }");
        assert_eq!(sheet.style_rules.len(), 2);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![".a".to_owned()]
        );
        assert_eq!(sheet.style_rules[0].declarations[0].name, "color");
        assert_eq!(
            selector_list_text(&sheet.style_rules[1].selectors),
            vec![".a".to_owned()]
        );
        // The trailing declaration run is a nested declarations rule, not part of `style`.
        let contents = first_style_contents(&sheet);
        assert_eq!(contents.len(), 2);
        assert!(matches!(
            &contents[0],
            StyleRuleContent::Declaration(declaration) if declaration.name == "color"
        ));
        assert!(matches!(
            &contents[1],
            StyleRuleContent::Rule(CssRule::NestedDeclarations(run)) if run.len() == 1
        ));
    }

    #[test]
    fn nesting_selector_in_invalid_forgiving_argument_stays_non_relative() {
        // CSS Nesting 1 §3.1: "contains the nesting selector" is defined over the encountered `&`
        // delimiter even when the construct holding it fails to parse, so this nested selector is
        // non-relative rather than implicitly nested under `.a`.
        let sheet = Stylesheet::parse(".a { :is(.b, & .c .) { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        let selector = &sheet.style_rules[0].selectors.selectors[0];
        assert_eq!(
            selector.compounds.len(),
            1,
            "must not gain an implicit ancestor"
        );
        assert!(!selector.contains_nesting_selector());
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":is(.b)".to_owned()]
        );
    }

    #[test]
    fn declarations_after_nested_rules_become_nested_declarations_rules() {
        // CSS Nesting 1 §3.4 and §5: declarations after or between nested rules are implicitly
        // wrapped in a nested declarations rule that preserves source order.
        let sheet = Stylesheet::parse(
            ".foo { color: black; @media (width > 1px) { color: white; } background: silver; \
             border: 0; }",
        );
        let contents = first_style_contents(&sheet);
        assert_eq!(contents.len(), 3);
        assert!(matches!(
            &contents[0],
            StyleRuleContent::Declaration(declaration) if declaration.name == "color"
        ));
        assert!(matches!(
            &contents[1],
            StyleRuleContent::Rule(CssRule::Media { .. })
        ));
        let nested_run = contents.get(2).and_then(|content| match content {
            StyleRuleContent::Rule(CssRule::NestedDeclarations(run)) => Some(run),
            _ => None,
        });
        assert_eq!(
            nested_run.map(|run| run
                .iter()
                .map(|decl| decl.name.as_str())
                .collect::<Vec<_>>()),
            Some(vec!["background", "border"])
        );
        // The flattened cascade keeps all three declaration runs in source order.
        assert_eq!(sheet.style_rules.len(), 3);
        assert_eq!(sheet.style_rules[0].conditions, Vec::<RuleCondition>::new());
        assert_eq!(sheet.style_rules[1].conditions.len(), 1);
        assert_eq!(sheet.style_rules[2].declarations.len(), 2);
    }

    #[test]
    fn consecutive_nested_group_rule_declarations_share_one_nested_declarations_rule() {
        // CSS Nesting 1 §3.3: properties directly inside a nested group rule act as if nested in a
        // nested declarations rule; a run of consecutive properties forms a single rule.
        let sheet = Stylesheet::parse(
            ".foo { @media (width > 1px) { color: red; color: blue; .bar { color: green; } } }",
        );
        let media_rules = nested_group_rules(first_style_contents(&sheet), "media");
        assert_eq!(media_rules.len(), 2);
        assert!(matches!(
            &media_rules[0],
            CssRule::NestedDeclarations(run) if run.len() == 2
        ));
        assert!(matches!(&media_rules[1], CssRule::Style(_)));
        // Directly nested properties still cascade onto the parent rule's elements.
        assert_eq!(sheet.style_rules.len(), 3);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![".foo".to_owned()]
        );
        assert_eq!(sheet.style_rules[0].conditions.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[2].selectors),
            vec![":is(.foo) .bar".to_owned()]
        );
        assert_eq!(sheet.style_rules[2].conditions.len(), 1);
    }

    #[test]
    fn nested_conditional_group_rules_stack_conditions_and_nesting_context() {
        // CSS Nesting 1 §3.3: conditional group rules can be further nested; conditions stack and
        // nested style rules keep their nearest ancestor style rule as `&`.
        let sheet = Stylesheet::parse(
            ".foo { @media (width > 1px) { .bar { @supports (display: grid) { color: red; } } } }",
        );
        assert_eq!(sheet.style_rules.len(), 1);
        let rule = &sheet.style_rules[0];
        assert_eq!(
            selector_list_text(&rule.selectors),
            vec![":is(.foo) .bar".to_owned()]
        );
        assert_eq!(rule.conditions.len(), 2);
        assert!(matches!(&rule.conditions[0], RuleCondition::Media(_)));
        assert!(matches!(&rule.conditions[1], RuleCondition::Supports(_)));
    }

    #[test]
    fn nested_layer_block_qualifies_the_layer_path_of_the_parent_rule() {
        // CSS Nesting 1 §3.3: `@layer` is a nestable group rule; a nested layer extends the
        // enclosing cascade layer path and keeps the parent style rule as `&`.
        let sheet = Stylesheet::parse("@layer outer { .a { @layer inner { color: red; } } }");
        assert_eq!(sheet.style_rules.len(), 1);
        let rule = &sheet.style_rules[0];
        assert_eq!(
            rule.layer_path,
            vec![
                LayerSegment::Named("outer".to_owned()),
                LayerSegment::Named("inner".to_owned())
            ]
        );
        assert_eq!(selector_list_text(&rule.selectors), vec![".a".to_owned()]);
    }

    #[test]
    fn implicit_nesting_specificity_matches_explicit_nesting_selector() {
        // CSS Nesting 1 §3.1: nested rules with relative selectors include the specificity of the
        // implied nesting selector, so `> .bar` and `& > .bar` are equivalent.
        let implicit = Stylesheet::parse(".foo { > .bar { color: red; } }");
        let explicit = Stylesheet::parse(".foo { & > .bar { color: red; } }");
        let implicit_specificity = implicit.style_rules[0].selectors.selectors[0].specificity();
        let explicit_specificity = explicit.style_rules[0].selectors.selectors[0].specificity();
        assert_eq!(implicit_specificity, explicit_specificity);
        assert_eq!(
            explicit_specificity,
            crate::selector::Specificity::new(0, 2, 0)
        );

        // CSS Nesting 1 §4 spec example: `#a, b { & c }` has specificity [1,0,1].
        let sheet = Stylesheet::parse("#a, b { & c { color: blue; } }");
        assert_eq!(
            sheet.style_rules[0].selectors.selectors[0].specificity(),
            crate::selector::Specificity::new(1, 0, 1)
        );

        // `:where(&)` zeroes the nesting selector's contribution (CSS Nesting 1 §3.4).
        let sheet = Stylesheet::parse("#a, b { :where(&) { color: blue; } }");
        assert_eq!(
            sheet.style_rules[0].selectors.selectors[0].specificity(),
            crate::selector::Specificity::ZERO
        );
    }

    #[test]
    fn nested_selector_list_mixes_relative_and_non_relative_arms() {
        // CSS Nesting 1 §3.1: each arm of a `<relative-selector-list>` is interpreted
        // independently; an arm without a leading combinator is nested implicitly unless it
        // contains `&`, and a relative arm with `&` still gets the implied leading nesting
        // selector.
        let sheet = Stylesheet::parse(".foo { > .a, & .b, .c, + .bar + & { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![
                ":is(.foo) > .a".to_owned(),
                ":is(.foo) .b".to_owned(),
                ":is(.foo) .c".to_owned(),
                ":is(.foo) + .bar + :is(.foo)".to_owned(),
            ]
        );
    }

    #[test]
    fn top_level_nesting_selector_represents_scope() {
        // CSS Nesting 1 §4: outside a nested style rule `&` represents the same elements as
        // `:scope` in that context and contributes zero specificity (there is no parent selector
        // list). The matcher resolves the remaining `Nesting` simple against the scoping element
        // or the document root.
        let sheet = Stylesheet::parse("&.foo { color: red; }");
        assert_eq!(sheet.style_rules.len(), 1);
        let selector = &sheet.style_rules[0].selectors.selectors[0];
        assert!(matches!(
            selector.compounds[0].simples.as_slice(),
            [SimpleSelector::Nesting, SimpleSelector::Class(class)] if class == "foo"
        ));
        assert_eq!(
            selector.specificity(),
            crate::selector::Specificity::new(0, 1, 0)
        );
    }

    #[test]
    fn nested_declarations_keep_pseudo_element_parent_arms() {
        // CSS Nesting 1 §5: a nested declarations rule matches exactly the same elements and
        // pseudo-elements as its parent style rule, unlike a nested style rule whose `&` cannot
        // represent pseudo-elements.
        let sheet = Stylesheet::parse(
            ".foo::before { color: black; @media (width > 1px) { color: white; } }",
        );
        assert_eq!(sheet.style_rules.len(), 2);
        assert!(matches!(
            sheet.style_rules[1].selectors.selectors[0].compounds[0]
                .simples
                .as_slice(),
            [SimpleSelector::Class(class), SimpleSelector::PseudoElement(
                crate::selector::PseudoElement::Before
            )] if class == "foo"
        ));
        assert_eq!(sheet.style_rules[1].conditions.len(), 1);
        assert_eq!(sheet.style_rules[1].declarations[0].name, "color");
    }

    #[test]
    fn nesting_substitution_drops_has_nested_inside_has() {
        // Selectors 4 §4.5. The source `:has(> &)` is legal on its own. Substituting
        // the parent `li:has(strong)` puts a `:has()` inside that `:has()`, which is
        // invalid. WPT css-nesting/has-nesting.html requires the nested rule to drop
        // so the list stays green. A nested `:has()` that does not contain the parent
        // `:has()` stays valid.
        let sheet =
            Stylesheet::parse("li:has(strong) { display: none; :has(> &) { background: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(sheet.style_rules[0].declarations[0].name, "display");
        assert!(sheet.style_rules.iter().all(|rule| {
            rule.declarations
                .iter()
                .all(|decl| decl.name != "background")
        }));

        let sheet = Stylesheet::parse("li:has(strong) { span { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(sheet.style_rules[0].declarations[0].name, "color");
    }

    #[test]
    fn nesting_selector_never_represents_pseudo_element_parent_arms() {
        // CSS Nesting 1 §4: `&` cannot represent pseudo-elements, identical to `:is()`.
        let sheet = Stylesheet::parse(".foo, .foo::before { &:hover { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":is(.foo):hover".to_owned()]
        );
        assert_eq!(
            sheet.style_rules[0].selectors.selectors[0].specificity(),
            crate::selector::Specificity::new(0, 2, 0)
        );

        // A parent selector list consisting only of pseudo-element arms leaves `&` matching
        // nothing, so an implicitly nested rule keeps an empty `:is()`.
        let sheet = Stylesheet::parse(".foo::before { > .bar { color: red; } }");
        assert_eq!(sheet.style_rules.len(), 1);
        assert_eq!(
            selector_list_text(&sheet.style_rules[0].selectors),
            vec![":is() > .bar".to_owned()]
        );
    }
}

#[cfg(test)]
mod depth_tests {
    use super::*;

    #[test]
    fn hostile_nesting_depth_is_bounded_without_crash() {
        // Probe regression: deeply nested input must not overflow the stack. 4000 levels of
        // nested blocks far exceeds the deterministic budget; parsing completes with
        // degraded content instead of a process abort.
        let mut input = String::new();
        for _ in 0..4000 {
            input.push_str("div { ");
        }
        input.push_str("color: red;");
        for _ in 0..4000 {
            input.push_str(" }");
        }
        let sheet = Stylesheet::parse(&input);
        // The parse completes without crash AND reports meaningful diagnostics — silent
        // degradation of hostile input is not acceptable error recovery.
        assert!(
            !sheet.diagnostics.is_empty(),
            "depth-capped parse must surface diagnostics"
        );
    }

    #[test]
    fn hostile_media_nesting_is_bounded() {
        let mut input = String::from("@media screen {");
        for _ in 0..3000 {
            input.push_str("@media screen {");
        }
        input.push_str("div { color: red; }");
        for _ in 0..3001 {
            input.push('}');
        }
        let sheet = Stylesheet::parse(&input);
        let _ = sheet.style_rules.len();
    }

    #[test]
    fn legitimate_nesting_within_budget_works() {
        let mut input = String::new();
        for _ in 0..20 {
            input.push_str("div { ");
        }
        input.push_str("color: red;");
        for _ in 0..20 {
            input.push_str(" }");
        }
        let sheet = Stylesheet::parse(&input);
        assert_eq!(sheet.style_rules.len(), 1);
    }
}
