#![forbid(unsafe_code)]

//! Render-tree construction: one computed style per element of a parsed document.
//!
//! The style engine is deliberately DOM-agnostic (see [`ae_style::element::Element`]); this
//! crate is the bridge between [`ae_dom::Document`] and [`ae_style::StyleResolver`]. It walks
//! the document in tree order, projects each element onto the style engine's element trait,
//! and returns the cascade result for every element node as a [`StyleMap`].
//!
//! ```no_run
//! use ae_dom::Document;
//! use ae_render_tree::RenderTree;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut document = Document::new()?;
//! let root = document.root();
//! let html = document.create_element("html")?;
//! document.append_child(root, html)?;
//!
//! let styles = RenderTree::build(&document);
//! let display = styles.style(html).and_then(|style| style.get("display"));
//! # let _ = display;
//! # Ok(())
//! # }
//! ```
//!
//! # What is resolved
//!
//! [`RenderTree::build`] resolves the full cascade for each element: the user-agent
//! stylesheet ([`ae_style::ua_stylesheet`], WHATWG HTML §15), inherited properties from the
//! parent element, the element's own `style` attribute (CSS Style Attributes 1 §3), and any
//! author sheets passed to [`RenderTree::build_with_sheets`] (CSS Cascade 5 §6). Specificity,
//! rule order, cascade layers, `@media`/`@supports` conditions, `var()` substitution, and
//! CSS-wide keywords are all owned by [`ae_style::StyleResolver`]; this crate never re-ranks
//! declarations.
//!
//! # Known gaps, stated rather than approximated
//!
//! - Use [`RenderTree::build_scoped`] for shadow trees. The original document-only
//!   builders count omitted open roots in [`StyleMap::shadow_roots_skipped`].
//! - `<template>` contents are not traversed. They live in a separate document fragment and
//!   the UA stylesheet hides `template` itself, so they are not rendered.
//! - `@container` queries evaluate false: size queries need layout-recorded query containers,
//!   which do not exist before the layout milestone.
//! - The offline adapter computes `:any-link` and live `:placeholder-shown`.
//!   An empty hyperlink `href` points at the loaded document and matches
//!   `:visited`. Other history and interaction states require host input.
//! - `dir=auto` directionality is inherited from the parent rather than computed from the
//!   element's first strong character; that needs the bidi milestone.
//! - Pseudo styles are stored beside each element style, including
//!   `::first-line`, `::before`, `::after`, `::details-content`, `::placeholder`
//!   and `::file-selector-button`. Each map uses the originating [`ae_base::NodeSlot`].
//!
//! Spec: CSS Cascade Level 5 §6 (cascade sorting), CSS Style Attributes 1 §3, WHATWG HTML
//! §15 (rendering defaults), and W3C Selectors Level 4 §18 (evaluating a selector against a
//! tree).

mod element;
#[cfg(test)]
mod oracle;
mod scoped;
#[cfg(test)]
mod tests;
mod transitions;
mod walk;

pub use scoped::{CascadeCache, ScopedBuildOptions};

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::{Document, DomError};
use ae_style::computed::BoxPseudo;
use ae_style::element::Element;
use ae_style::resolver::ElementStyles;
use ae_style::{ComputedStyle, StyleResolver};

use crate::element::{DomElement, FactCache};
use crate::walk::visit_elements;

/// Computed styles for every element of one document, keyed by [`NodeSlot`].
///
/// Text, comment, and doctype nodes have no entry: the cascade produces styles for elements
/// only (CSS Cascade 5 §3). Lookup is by slot, so a reclaimed slot can never alias another
/// element's style.
///
/// The map holds one entry per element; entries may share one [`Arc<ComputedStyle>`] when the
/// resolver's style-sharing cache found identical inputs. Sharing is an implementation detail
/// of [`ae_style::StyleResolver`]; callers must compare values, not pointers, unless they
/// deliberately want identity.
#[derive(Debug, Clone, Default)]
pub struct StyleMap {
    styles: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::first-line` styles whose cascade set at least one applicable property.
    first_lines: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::first-letter` styles whose cascade set at least one applicable property.
    first_letters: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::before` styles whose `content` is a string, including the empty string.
    befores: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::after` styles whose `content` is a string, including the empty string.
    afters: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// Cascaded `::before` styles for CSSOM (`getComputedStyle`), regardless of `content`.
    before_cssom: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// Cascaded `::after` styles for CSSOM (`getComputedStyle`), regardless of `content`.
    after_cssom: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// Cascaded styles of non-generating pseudo-elements, keyed first by
    /// originating element and then by canonical pseudo-element spelling.
    other_pseudos: HashMap<NodeSlot, HashMap<String, Arc<ComputedStyle>>>,
    content_boxes: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::details-content::before` styles, regardless of generated content.
    content_befores: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::details-content::after` styles, regardless of generated content.
    content_afters: HashMap<NodeSlot, Arc<ComputedStyle>>,
    traversal_errors: usize,
    shadow_roots_skipped: usize,
    assignments: HashMap<NodeSlot, Vec<NodeSlot>>,
    /// `true` when this cascade patched at least one running CSS transition
    /// sample into the map (CSS Transitions 2 §2.4).
    ///
    /// A host that only repaints lazily can use this as its work signal: a
    /// running transition has per-element state (start value, active phase) and
    /// queues `transitionend`, so it must be sampled at each rendering
    /// opportunity, while a CSS animation is a pure function of the document
    /// timeline clock and is re-sampled whenever a consumer rebuilds the
    /// cascade.
    transitions_active: bool,
}

impl StyleMap {
    /// Computed style for `node`, or `None` when `node` is not an element of this document.
    #[must_use]
    pub fn style(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(&node)
    }

    /// Replaces `node`'s principal computed style.
    ///
    /// The renderer's UA widget pass uses this: a checkbox's checked fill and a
    /// color input's swatch are UA paint state, not author CSS, so the renderer
    /// writes that presentation into the computed style before layout and paint
    /// read it. Author rules still win — the pass only overrides the longhands
    /// the UA owns for the widget.
    pub fn set_style(&mut self, node: NodeSlot, style: Arc<ComputedStyle>) {
        self.styles.insert(node, style);
    }

    /// Every element slot with a principal computed style in this map.
    pub fn style_nodes(&self) -> impl Iterator<Item = NodeSlot> + '_ {
        self.styles.keys().copied()
    }

    /// `::first-line` style for `node`, when a rule set an applicable property.
    #[must_use]
    pub fn first_line(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.first_lines.get(&node)
    }

    /// Every resolved `::first-line` style, keyed by the originating element.
    #[must_use]
    pub fn first_lines(&self) -> &HashMap<NodeSlot, Arc<ComputedStyle>> {
        &self.first_lines
    }

    /// `::first-letter` style for `node`, when a rule set an applicable property.
    #[must_use]
    pub fn first_letter(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.first_letters.get(&node)
    }

    /// `::before` style for `node`, when `content` is a string.
    #[must_use]
    pub fn before(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.befores.get(&node)
    }

    /// `::after` style for `node`, when `content` is a string.
    #[must_use]
    pub fn after(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.afters.get(&node)
    }

    /// Cascaded style of a non-generating pseudo-element by canonical key
    /// (`::marker`, `::selection`, `::highlight(name)`, ...).
    #[must_use]
    pub fn other_pseudo(&self, node: NodeSlot, key: &str) -> Option<&Arc<ComputedStyle>> {
        self.other_pseudos.get(&node)?.get(key)
    }

    /// `::details-content::before` style for `node`.
    #[must_use]
    pub fn content_before(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.content_befores.get(&node)
    }

    /// `::details-content::after` style for `node`.
    #[must_use]
    pub fn content_after(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.content_afters.get(&node)
    }

    /// Style of a tree-abiding pseudo box on an originating element.
    #[must_use]
    pub fn pseudo_style(&self, node: NodeSlot, pseudo: BoxPseudo) -> Option<&Arc<ComputedStyle>> {
        match pseudo {
            BoxPseudo::Before => self.before(node),
            BoxPseudo::After => self.after(node),
            BoxPseudo::FirstLetter => self.first_letter(node),
            BoxPseudo::Marker => self.other_pseudo(node, "::marker"),
            BoxPseudo::DetailsContent | BoxPseudo::Placeholder | BoxPseudo::FileSelectorButton => {
                self.content_boxes
                    .get(&node)
                    .filter(|style| style.box_pseudo == Some(pseudo))
            }
        }
    }

    /// Resolves the computed style exposed by `Window.getComputedStyle(element, pseudoElt)`.
    ///
    /// Spec: CSSOM §6.5. An empty or omitted `pseudo` selects `element` itself.
    /// Recognized pseudo-elements return their cascaded pseudo style (or an
    /// inherited-only projection of the originating element when no rule matched
    /// that pseudo-element). Unrecognized pseudo-element selectors return `None`,
    /// yielding an empty `CSSStyleDeclaration`.
    #[must_use]
    pub fn cssom_style(&self, node: NodeSlot, pseudo: Option<&str>) -> Option<Arc<ComputedStyle>> {
        let orig = self.style(node)?;
        let Some(raw) = pseudo else {
            return Some(Arc::clone(orig));
        };
        if raw.is_empty() {
            return Some(Arc::clone(orig));
        }
        let lower = cssom_pseudo_lookup_key(raw);
        let found = match lower.as_str() {
            "::before" | ":before" => self
                .before_cssom
                .get(&node)
                .or_else(|| self.befores.get(&node)),
            "::after" | ":after" => self
                .after_cssom
                .get(&node)
                .or_else(|| self.afters.get(&node)),
            "::first-line" | ":first-line" => self.first_lines.get(&node),
            "::first-letter" | ":first-letter" => self.first_letters.get(&node),
            "::details-content" => self
                .content_boxes
                .get(&node)
                .filter(|s| s.box_pseudo == Some(BoxPseudo::DetailsContent)),
            "::details-content::before" => self.content_befores.get(&node),
            "::details-content::after" => self.content_afters.get(&node),
            "::placeholder" => self
                .content_boxes
                .get(&node)
                .filter(|s| s.box_pseudo == Some(BoxPseudo::Placeholder)),
            "::file-selector-button" => self
                .content_boxes
                .get(&node)
                .filter(|s| s.box_pseudo == Some(BoxPseudo::FileSelectorButton)),
            "::backdrop" | "::marker" | "::selection" | "::target-text" | "::search-text"
            | "::spelling-error" | "::grammar-error" => self
                .other_pseudos
                .get(&node)
                .and_then(|styles| styles.get(lower.as_str())),
            _ if lower.starts_with("::highlight(") && lower.ends_with(')') => self
                .other_pseudos
                .get(&node)
                .and_then(|styles| styles.get(lower.as_str())),
            _ => return None,
        };
        if let Some(style) = found {
            return Some(blockify_cssom_pseudo_style(orig, style, &lower));
        }
        let synth = Arc::new(inherited_only_from_originating(orig));
        Some(blockify_cssom_pseudo_style(orig, &synth, &lower))
    }

    /// Every resolved `::before` style, keyed by the originating element.
    #[must_use]
    pub fn befores(&self) -> &HashMap<NodeSlot, Arc<ComputedStyle>> {
        &self.befores
    }

    /// Every resolved `::after` style, keyed by the originating element.
    #[must_use]
    pub fn afters(&self) -> &HashMap<NodeSlot, Arc<ComputedStyle>> {
        &self.afters
    }

    /// All resolved element styles, keyed by element slot.
    #[must_use]
    pub fn map(&self) -> &HashMap<NodeSlot, Arc<ComputedStyle>> {
        &self.styles
    }

    /// Number of elements with a resolved style.
    #[must_use]
    pub fn len(&self) -> usize {
        self.styles.len()
    }

    /// Whether the document contained no elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }

    /// Tree-link reads that failed during the walk.
    ///
    /// A live, immutably borrowed document cannot produce one; the count exists so a corrupt
    /// slot table truncates the walk loudly instead of silently dropping elements.
    #[must_use]
    pub fn traversal_errors(&self) -> usize {
        self.traversal_errors
    }

    /// Open shadow roots encountered on visited elements and left unresolved.
    ///
    /// [`RenderTree::build_scoped`] includes both open and closed trees.
    #[must_use]
    pub fn shadow_roots_skipped(&self) -> usize {
        self.shadow_roots_skipped
    }

    /// Whether this cascade sampled a still-running CSS transition.
    ///
    /// Spec: CSS Transitions 2 §2.4. Transitions, unlike CSS animations, carry
    /// per-element state across timeline samples and queue `transitionend`
    /// completions, so a rendering host that repaints lazily still has to run a
    /// style pass every animation frame while this is `true`.
    #[must_use]
    pub fn transitions_active(&self) -> bool {
        self.transitions_active
    }

    /// Whether any resolved style carries a running CSS animation.
    ///
    /// Spec: CSS Animations 1 §4.9. A sampled animation value is a pure
    /// function of the document timeline time, which the host advances on every
    /// animation frame, so a lazy host does not need to rebuild the cascade just
    /// to keep an animation current: the next style consumer samples the same
    /// clock. The flag exists so a host that presents every frame can decide to
    /// sample, and so diagnostics can report it.
    #[must_use]
    pub fn has_active_animations(&self) -> bool {
        let animated = |style: &Arc<ComputedStyle>| !style.active_animations.is_empty();
        self.styles.values().any(animated)
            || self.first_lines.values().any(animated)
            || self.first_letters.values().any(animated)
            || self.befores.values().any(animated)
            || self.afters.values().any(animated)
            || self.content_boxes.values().any(animated)
            || self
                .other_pseudos
                .values()
                .flat_map(HashMap::values)
                .any(animated)
    }
}

/// What finishing one cascade keeps for the next one of the same page.
#[derive(Debug, Default)]
struct KeptStyles {
    /// Values the transition machine compares between cascades.
    comparable: transitions::ComparableStyles,
    blockified: BlockifiedStyles,
}

/// The address of a computed style, the `display` it is rewritten to and
/// whether its `float` is cleared.
type BlockifiedKey = (usize, &'static str, bool);

/// Blockified forms of the computed styles elements share.
///
/// Elements that share a style share its blockified form too, within a cascade
/// and in the next, so layout recognizes and resolves it once. Each entry holds
/// the original, which keeps the address it is keyed by from being reused.
#[derive(Debug, Default)]
struct BlockifiedStyles {
    previous: HashMap<BlockifiedKey, BlockifiedStyle>,
    current: HashMap<BlockifiedKey, BlockifiedStyle>,
}

#[derive(Debug)]
struct BlockifiedStyle {
    _original: Arc<ComputedStyle>,
    rewritten: Arc<ComputedStyle>,
}

impl BlockifiedStyles {
    fn rewrite(
        &mut self,
        style: &Arc<ComputedStyle>,
        display: &'static str,
        clear_float: bool,
        build: impl FnOnce() -> ComputedStyle,
    ) -> Arc<ComputedStyle> {
        let key = (Arc::as_ptr(style).addr(), display, clear_float);
        let previous = &mut self.previous;
        let entry = self.current.entry(key).or_insert_with(|| {
            previous.remove(&key).unwrap_or_else(|| BlockifiedStyle {
                _original: Arc::clone(style),
                rewritten: Arc::new(build()),
            })
        });
        Arc::clone(&entry.rewritten)
    }

    /// Ends one cascade. Styles it did not rewrite are released.
    fn finish_pass(&mut self) {
        self.previous = std::mem::take(&mut self.current);
    }
}

/// Entry point for building a [`StyleMap`].
///
/// The type is a namespace, not stateful builder: every call takes the document explicitly,
/// so styles can never be resolved against a document the caller no longer holds.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTree;

/// Keeps both traversal modes on the same inheritance and pseudo-element path.
#[derive(Default)]
struct StyleBuilder {
    map: StyleMap,
    summaries: HashMap<NodeSlot, NodeSlot>,
    cells: Vec<NodeSlot>,
}

impl StyleBuilder {
    /// Spec: CSS Scoping §4 and CSS Pseudo-Elements §4.3. The first summary
    /// inherits directly from details, outside its content pseudo-element.
    fn inherited(
        &self,
        document: &Document,
        node: NodeSlot,
        slot: Option<NodeSlot>,
        host: Option<NodeSlot>,
    ) -> Result<Option<&Arc<ComputedStyle>>, DomError> {
        let parent = document.parent(node)?;
        Ok(parent
            .filter(|parent| self.summaries.get(parent) != Some(&node))
            .and_then(|parent| self.map.pseudo_style(parent, BoxPseudo::DetailsContent))
            .or_else(|| slot.or(parent).and_then(|parent| self.map.style(parent)))
            .or_else(|| host.and_then(|host| self.map.style(host))))
    }

    fn insert(
        &mut self,
        document: &Document,
        node: NodeSlot,
        mut resolved: ElementStyles,
    ) -> Result<(), DomError> {
        let name = document.element_local_name(node)?;
        if name == "table" {
            resolved.element =
                RenderTree::apply_table_spacing_hint(document, node, resolved.element);
        } else if matches!(name, "td" | "th") {
            self.cells.push(node);
        }
        if let Some(style) = resolved.content_box {
            if style.box_pseudo == Some(BoxPseudo::DetailsContent)
                && let Some(summary) = document.details_summary(node)?
            {
                self.summaries.insert(node, summary);
            }
            self.map.content_boxes.insert(node, style);
        }
        if let Some(style) = resolved.content_before {
            self.map.content_befores.insert(node, style);
        }
        if let Some(style) = resolved.content_after {
            self.map.content_afters.insert(node, style);
        }
        if let Some(style) = resolved.first_line {
            self.map.first_lines.insert(node, style);
        }
        if let Some(style) = resolved.first_letter {
            self.map.first_letters.insert(node, style);
        }
        if let Some(style) = resolved.before {
            self.map.befores.insert(node, style);
        }
        if let Some(style) = resolved.after {
            self.map.afters.insert(node, style);
        }
        if let Some(style) = resolved.before_cssom {
            self.map.before_cssom.insert(node, style);
        }
        if let Some(style) = resolved.after_cssom {
            self.map.after_cssom.insert(node, style);
        }
        if !resolved.other_pseudos.is_empty() {
            self.map.other_pseudos.insert(node, resolved.other_pseudos);
        }
        self.map.styles.insert(node, resolved.element);
        Ok(())
    }

    fn finish(mut self, document: &Document, kept: &mut KeptStyles) -> StyleMap {
        // CSS Transitions 2 §2. The natural cascade is complete at this point;
        // diffing and patching here keeps transitions out of the cascade inputs,
        // so detection never feeds back into itself.
        transitions::apply_display_transitions(document, &mut self.map);
        transitions::apply_opacity_transitions(document, &mut self.map);
        transitions::apply_property_transitions(document, &mut self.map, &mut kept.comparable);
        transitions::apply_css_animation_events(document, &self.map);
        // Inject layout-only hints after inheritance. A nested cell must not
        // inherit the enclosing cell's synthetic row or column span.
        for &node in &self.cells {
            if let Some(style) = self.map.styles.get_mut(&node) {
                let with_spans =
                    RenderTree::apply_table_span_hints(document, node, Arc::clone(style));
                *style = RenderTree::apply_table_cellpadding_hint(document, node, with_spans);
            }
        }
        self.apply_computed_display_blockification(document, &mut kept.blockified);
        self.apply_image_dimension_hints(document);
        self.resolve_first_letter_inheritance(document);
        self.map
    }

    /// Applies an `img` element's `width`/`height` content attributes as
    /// presentational hints.
    ///
    /// Spec: WHATWG HTML §15.5.1.1 (`img` dimension attributes map to the
    /// `width`/`height` properties, percentages allowed) and CSS Cascade 5
    /// §6.4.4 (presentational hints sit at the start of the author origin, so
    /// any author declaration wins). A hint fills only an author-unspecified
    /// axis whose computed value is `auto`; an invalid attribute contributes
    /// nothing and the intrinsic size remains.
    fn apply_image_dimension_hints(&mut self, document: &Document) {
        let nodes: Vec<NodeSlot> = self.map.styles.keys().copied().collect();
        for node in nodes {
            if document.element_local_name(node).ok() != Some("img") {
                continue;
            }
            for (attribute, property) in [("width", "width"), ("height", "height")] {
                if self
                    .map
                    .styles
                    .get(&node)
                    .is_some_and(|style| style.specified.contains(property))
                {
                    continue;
                }
                let Ok(Some(raw)) = document.attribute(node, attribute) else {
                    continue;
                };
                let Some(size) = parse_image_dimension(raw) else {
                    continue;
                };
                let Some(style) = self.map.styles.get_mut(&node) else {
                    continue;
                };
                let computed = Arc::make_mut(style);
                let auto = match computed.properties.get(property) {
                    None => true,
                    Some(ae_style::computed::PropertyValue::Keyword(keyword)) => keyword == "auto",
                    Some(_) => false,
                };
                if auto {
                    computed.properties.insert(property.to_owned(), size);
                }
            }
        }
    }

    /// Spec: CSS Display 3 §2.7, CSS 2.2 §9.7, CSS Flexbox 1 §4, CSS Grid 2 §6 —
    /// out-of-flow, floated, and in-flow flex/grid child boxes (walking up the flat
    /// tree through `display: contents` and `<slot>` elements) blockify their
    /// computed `display` value.
    #[allow(clippy::too_many_lines)]
    fn apply_computed_display_blockification(
        &mut self,
        document: &Document,
        blockified_styles: &mut BlockifiedStyles,
    ) {
        use ae_style::computed::PropertyValue;

        let mut assigned_to: HashMap<NodeSlot, NodeSlot> = HashMap::new();
        for (&slot_el, assigned_children) in &self.map.assignments {
            for &child in assigned_children {
                assigned_to.insert(child, slot_el);
            }
        }

        let flat_parent = |node: NodeSlot| -> Option<NodeSlot> {
            if let Some(&slot_el) = assigned_to.get(&node) {
                return Some(slot_el);
            }
            let parent = document.parent(node).ok().flatten()?;
            if parent == document.root() {
                return None;
            }
            if let Some(host) = document.shadow_host(parent).ok().flatten() {
                return Some(host);
            }
            (document.node_type(parent).ok() == Some(1)).then_some(parent)
        };

        let display_of = |map: &StyleMap, node: NodeSlot| -> String {
            match map.style(node).and_then(|s| s.get("display")) {
                Some(PropertyValue::Keyword(d)) => d.clone(),
                _ => "inline".to_owned(),
            }
        };

        let nodes: Vec<NodeSlot> = self.map.styles.keys().copied().collect();
        let mut updates: Vec<(NodeSlot, &'static str, bool, String)> = Vec::new();

        for node in nodes {
            let Some(style) = self.map.styles.get(&node) else {
                continue;
            };
            let own_display = match style.get("display") {
                Some(PropertyValue::Keyword(d)) => d.as_str(),
                _ => "inline",
            };
            if matches!(own_display, "none" | "contents") {
                continue;
            }
            let out_of_flow = matches!(
                style.get("position"),
                Some(PropertyValue::Keyword(p)) if matches!(p.as_str(), "absolute" | "fixed")
            );
            let floated = matches!(
                style.get("float"),
                Some(PropertyValue::Keyword(f))
                    if matches!(f.as_str(), "left" | "right" | "inline-start" | "inline-end")
            );

            let mut in_flex_or_grid = false;
            if !out_of_flow {
                let mut ancestor = flat_parent(node);
                let mut hops = 0usize;
                while let Some(anc) = ancestor {
                    if hops >= 256 {
                        break;
                    }
                    hops += 1;
                    let anc_display = display_of(&self.map, anc);
                    if anc_display == "contents" {
                        ancestor = flat_parent(anc);
                        continue;
                    }
                    in_flex_or_grid = matches!(
                        anc_display.as_str(),
                        "flex"
                            | "inline-flex"
                            | "grid"
                            | "inline-grid"
                            | "grid-lanes"
                            | "inline-grid-lanes"
                    );
                    break;
                }
            }

            if out_of_flow || floated || in_flex_or_grid {
                let blockified = match own_display {
                    "inline-flex" => Some("flex"),
                    "inline-grid" => Some("grid"),
                    "inline-grid-lanes" | "inline grid-lanes" => Some("grid-lanes"),
                    "inline-table" => Some("table"),
                    "inline math" => Some("block math"),
                    "inline"
                    | "inline-block"
                    | "table-row"
                    | "table-row-group"
                    | "table-header-group"
                    | "table-footer-group"
                    | "table-cell"
                    | "table-caption"
                    | "table-column"
                    | "table-column-group"
                    | "ruby"
                    | "ruby-base"
                    | "ruby-text"
                    | "ruby-base-container"
                    | "ruby-text-container" => Some("block"),
                    _ => None,
                };
                if blockified.is_some() || (out_of_flow && floated) {
                    updates.push((
                        node,
                        blockified.unwrap_or(""),
                        out_of_flow && floated,
                        own_display.to_owned(),
                    ));
                }
            }
        }

        for (node, new_display, clear_float, original_display) in updates {
            if let Some(entry) = self.map.styles.get_mut(&node) {
                *entry = blockified_styles.rewrite(entry, new_display, clear_float, || {
                    let mut owned = (**entry).clone();
                    if !new_display.is_empty() {
                        if owned.pre_blockified_display.is_none() {
                            owned.pre_blockified_display = Some(original_display);
                        }
                        owned.properties.insert(
                            "display".to_owned(),
                            PropertyValue::Keyword(new_display.to_owned()),
                        );
                    }
                    if clear_float {
                        owned.properties.insert(
                            "float".to_owned(),
                            PropertyValue::Keyword("none".to_owned()),
                        );
                    }
                    owned
                });
            }
        }
        blockified_styles.finish_pass();
    }

    /// Spec: CSS Pseudo-Elements 4 §2.2 and §3.7 — `::first-letter` is nested inside
    /// the innermost inline or `display: contents` ancestor containing the first letter,
    /// so any inherited property not explicitly declared on `::first-letter` inherits
    /// from that innermost ancestor rather than the originating block container.
    fn resolve_first_letter_inheritance(&mut self, document: &Document) {
        use std::ops::ControlFlow;

        if self.map.first_letters.is_empty() {
            return;
        }
        let origins: Vec<NodeSlot> = self.map.first_letters.keys().copied().collect();
        for originating in origins {
            let Some(orig_style) = self.map.styles.get(&originating).cloned() else {
                continue;
            };
            if !is_first_letter_block_container(&orig_style) {
                continue;
            }
            let found = find_first_letter_parent(&self.map, document, originating, &orig_style);
            let Ok(ControlFlow::Break(Some(innermost))) = found else {
                continue;
            };
            let innermost = innermost.clone();
            if Arc::ptr_eq(&innermost, &orig_style) {
                continue;
            }
            let Some(fl_entry) = self.map.first_letters.get_mut(&originating) else {
                continue;
            };
            let mut updated = (**fl_entry).clone();
            for (name, value) in &innermost.properties {
                if ae_style::computed::is_inherited_property(name) {
                    let specified_here = updated.specified.contains(name)
                        && !(name == "color" && updated.color_from_inherit);
                    if !specified_here {
                        if name == "list-style-type" {
                            updated.marker_binding.clone_from(&innermost.marker_binding);
                        }
                        updated.properties.insert(name.clone(), value.clone());
                    }
                }
            }
            *fl_entry = Arc::new(updated);
        }
    }
}

fn is_first_letter_block_container(style: &ComputedStyle) -> bool {
    matches!(
        style.get("display"),
        Some(ae_style::computed::PropertyValue::Keyword(d))
            if matches!(
                d.as_str(),
                "block" | "flow-root" | "inline-block" | "list-item" | "table-cell" | "table-caption"
            )
    )
}

fn is_non_atomic_inline_or_contents(style: &ComputedStyle) -> bool {
    match style.get("display") {
        None => true,
        Some(ae_style::computed::PropertyValue::Keyword(d)) => {
            matches!(d.as_str(), "inline" | "contents")
        }
        _ => false,
    }
}

fn check_first_letter_pseudo(
    pseudo: Option<&Arc<ComputedStyle>>,
) -> std::ops::ControlFlow<Option<Arc<ComputedStyle>>> {
    use ae_style::computed::PropertyValue;
    use std::ops::ControlFlow;

    let Some(pstyle) = pseudo else {
        return ControlFlow::Continue(());
    };
    if matches!(pstyle.get("display"), Some(PropertyValue::Keyword(d)) if d == "none") {
        return ControlFlow::Continue(());
    }
    let Some(text) = ae_style::computed::generated_string_content(pstyle) else {
        return ControlFlow::Continue(());
    };
    let floated = matches!(
        pstyle.get("float"),
        Some(PropertyValue::Keyword(f)) if f == "left" || f == "right"
    );
    let out_of_flow = matches!(
        pstyle.get("position"),
        Some(PropertyValue::Keyword(p)) if p == "absolute" || p == "fixed"
    );
    if out_of_flow {
        return ControlFlow::Continue(());
    }
    if floated || !is_non_atomic_inline_or_contents(pstyle) {
        return ControlFlow::Break(None);
    }
    if text.chars().any(|ch| !ch.is_ascii_whitespace()) {
        return ControlFlow::Break(Some(Arc::clone(pstyle)));
    }
    ControlFlow::Continue(())
}

enum FirstLetterStep<'a> {
    Skip,
    Descend(&'a Arc<ComputedStyle>),
    Stop,
}

fn classify_first_letter_element<'a>(
    map: &'a StyleMap,
    document: &Document,
    slot: NodeSlot,
) -> Result<FirstLetterStep<'a>, DomError> {
    use ae_style::computed::PropertyValue;

    const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
    const SVG_NS: &str = "http://www.w3.org/2000/svg";

    let Some(style) = map.style(slot) else {
        return Ok(FirstLetterStep::Skip);
    };
    if matches!(style.get("display"), Some(PropertyValue::Keyword(d)) if d == "none") {
        return Ok(FirstLetterStep::Skip);
    }
    let ns = document.element_namespace_uri(slot)?;
    let tag = document.element_local_name(slot)?;
    if ns == Some(HTML_NS)
        && tag == "input"
        && document
            .attribute(slot, "type")?
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
    {
        return Ok(FirstLetterStep::Skip);
    }
    if matches!(
        style.get("position"),
        Some(PropertyValue::Keyword(p)) if p == "absolute" || p == "fixed"
    ) {
        return Ok(FirstLetterStep::Skip);
    }
    if matches!(
        style.get("float"),
        Some(PropertyValue::Keyword(f)) if f == "left" || f == "right"
    ) {
        return Ok(FirstLetterStep::Stop);
    }
    if ns == Some(SVG_NS) && tag == "svg" {
        return Ok(
            if matches!(style.get("display"), Some(PropertyValue::Keyword(d)) if d == "contents") {
                FirstLetterStep::Skip
            } else {
                FirstLetterStep::Stop
            },
        );
    }
    if ns == Some(HTML_NS)
        && matches!(
            tag,
            "audio"
                | "button"
                | "canvas"
                | "embed"
                | "iframe"
                | "img"
                | "input"
                | "object"
                | "select"
                | "textarea"
        )
        && !matches!(style.get("display"), Some(PropertyValue::Keyword(d)) if d == "contents")
    {
        return Ok(FirstLetterStep::Stop);
    }
    Ok(if is_non_atomic_inline_or_contents(style) {
        FirstLetterStep::Descend(style)
    } else {
        FirstLetterStep::Stop
    })
}

fn find_first_letter_parent(
    map: &StyleMap,
    document: &Document,
    root: NodeSlot,
    root_style: &Arc<ComputedStyle>,
) -> Result<std::ops::ControlFlow<Option<Arc<ComputedStyle>>>, DomError> {
    use std::ops::ControlFlow;

    enum Task<'a> {
        Before(NodeSlot),
        After(NodeSlot),
        Child(NodeSlot, &'a Arc<ComputedStyle>),
    }

    fn push_children<'a>(
        stack: &mut Vec<Task<'a>>,
        map: &StyleMap,
        document: &Document,
        parent: NodeSlot,
        style: &'a Arc<ComputedStyle>,
    ) -> Result<(), DomError> {
        stack.push(Task::After(parent));
        let assigned = map.assigned_nodes(parent);
        if assigned.is_empty() {
            let container = document
                .shadow_root_for_rendering(parent)?
                .unwrap_or(parent);
            let mut kids = Vec::new();
            let mut cursor = document.first_child(container)?;
            while let Some(slot) = cursor {
                kids.push(slot);
                cursor = document.next_sibling(slot)?;
            }
            for slot in kids.into_iter().rev() {
                stack.push(Task::Child(slot, style));
            }
        } else {
            for &slot in assigned.iter().rev() {
                stack.push(Task::Child(slot, style));
            }
        }
        stack.push(Task::Before(parent));
        Ok(())
    }

    // Iterative pre-order walk avoids overflowing the call stack on deep inline chains.
    let mut stack = Vec::new();
    push_children(&mut stack, map, document, root, root_style)?;
    while let Some(task) = stack.pop() {
        match task {
            Task::Before(parent) => {
                if let ControlFlow::Break(res) = check_first_letter_pseudo(map.before(parent)) {
                    return Ok(ControlFlow::Break(res));
                }
            }
            Task::After(parent) => {
                if let ControlFlow::Break(res) = check_first_letter_pseudo(map.after(parent)) {
                    return Ok(ControlFlow::Break(res));
                }
            }
            Task::Child(slot, current_style) => match document.node_type(slot)? {
                3 => {
                    let data = document.character_data(slot)?;
                    if data.chars().any(|ch| !ch.is_ascii_whitespace()) {
                        return Ok(ControlFlow::Break(Some(Arc::clone(current_style))));
                    }
                }
                1 => match classify_first_letter_element(map, document, slot)? {
                    FirstLetterStep::Skip => {}
                    FirstLetterStep::Descend(style) => {
                        push_children(&mut stack, map, document, slot, style)?;
                    }
                    FirstLetterStep::Stop => return Ok(ControlFlow::Break(None)),
                },
                _ => {}
            },
        }
    }
    Ok(ControlFlow::Continue(()))
}

impl RenderTree {
    /// Resolves user-agent defaults, inheritance, and inline `style` for every element.
    ///
    /// Author rules are empty; use [`RenderTree::build_with_sheets`] to supply them.
    #[must_use]
    pub fn build(document: &Document) -> StyleMap {
        Self::build_with_sheets(document, &[])
    }

    /// Resolves the cascade with `sheets` as author-origin stylesheets, in document order.
    ///
    /// Each sheet participates exactly as a `<style>` element's parsed sheet does: at equal
    /// specificity and origin a later sheet wins over an earlier one (CSS Cascade 5 §6.4.4),
    /// and `@media` conditions evaluate against [`MediaEnvironment::default`]. Parse author
    /// CSS with [`ae_css::stylesheet::Stylesheet::parse`]; a [`Stylesheet`] is the flattened
    /// form (nesting desugared, `@layer` order registered, conditions attached) that the
    /// resolver consumes, which is why rules are passed as sheets rather than as raw
    /// [`ae_css::StyleRule`] parse nodes.
    #[must_use]
    pub fn build_with_sheets(document: &Document, sheets: &[Arc<Stylesheet>]) -> StyleMap {
        Self::build_with_sheets_and_media(document, sheets, MediaEnvironment::default())
    }

    /// Resolves the cascade against an explicit media environment.
    ///
    /// Use this when the viewport size is known: `@media (min-width: …)` and the other
    /// media features depend on it. [`RenderTree::build_with_sheets`] uses
    /// [`MediaEnvironment::default`].
    #[must_use]
    pub fn build_with_sheets_and_media(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        media: MediaEnvironment,
    ) -> StyleMap {
        let cache = FactCache::new();
        Self::build_with(
            document,
            sheets,
            media,
            |slot| DomElement::new(document, &cache, slot),
            |element| element.slot,
        )
    }

    /// Builds with a caller-chosen projection of each element slot.
    ///
    /// Production always projects through [`DomElement`] and its per-build [`FactCache`];
    /// the differential test swaps in the pre-snapshot projection to prove that reading
    /// each element's DOM facts once does not change a single computed value.
    fn build_with<E: Element>(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        media: MediaEnvironment,
        element_of: impl Fn(NodeSlot) -> E,
        slot_of: impl Fn(&E) -> NodeSlot,
    ) -> StyleMap {
        let mut resolver = StyleResolver::new(sheets, media);
        let mut builder = StyleBuilder::default();
        builder.map.traversal_errors = visit_elements(document, |slot| {
            if document.shadow_root(slot)?.is_some() {
                builder.map.shadow_roots_skipped += 1;
            }
            let inherited = builder.inherited(document, slot, None, None)?;
            let styles = resolver.resolve_with_ancestors(
                &element_of(slot),
                inherited,
                None,
                None,
                &[],
                &[],
                &|ancestor| builder.map.style(slot_of(ancestor)).cloned(),
            );
            builder.insert(document, slot, styles)
        });
        builder.finish(document, &mut KeptStyles::default())
    }

    /// Carries HTML `colspan`/`rowspan` into layout as custom properties.
    ///
    /// WHATWG HTML §4.9.11 gives `td`/`th` spanning attributes; `ae-layout` reads
    /// them from its span properties, which are unreachable by name from this
    /// crate — the property strings are repeated here (and pinned equal by the
    /// `table_span_property_names` test below).
    ///
    /// Every `td`/`th` gets explicit values (attribute text, or `1` when absent)
    /// so a nested table never inherits its ancestor cell's span through the
    /// default custom-property inheritance. Author declarations of the same
    /// properties win: hints only fill gaps, matching presentational-hint
    /// priority (CSS Cascade 5 §6.4.4).
    fn apply_table_span_hints(
        document: &Document,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
    ) -> Arc<ComputedStyle> {
        use ae_css::parser::parse_component_values_str;

        const COLSPAN_PROPERTY: &str = "--ae-table-colspan";
        const ROWSPAN_PROPERTY: &str = "--ae-table-rowspan";

        if style.custom_properties.contains_key(COLSPAN_PROPERTY)
            && style.custom_properties.contains_key(ROWSPAN_PROPERTY)
        {
            return style;
        }
        let mut owned = (*style).clone();
        for (property, attribute) in [(COLSPAN_PROPERTY, "colspan"), (ROWSPAN_PROPERTY, "rowspan")]
        {
            if owned.custom_properties.contains_key(property) {
                continue;
            }
            let text = document
                .attribute(slot, attribute)
                .ok()
                .flatten()
                .unwrap_or_default();
            let tokens = if text.is_empty() {
                parse_component_values_str("1")
            } else {
                parse_component_values_str(text)
            };
            owned.custom_properties.insert(property.to_owned(), tokens);
        }
        Arc::new(owned)
    }

    /// Maps the HTML `table` `cellspacing` attribute to `border-spacing`.
    ///
    /// Spec: WHATWG HTML §15.3.9 (tables presentational hints) and CSS Cascade 5 §6.4.4.
    /// Applies only when `border-spacing` is still at the UA default (`2px`), so any
    /// author declaration wins.
    fn apply_table_spacing_hint(
        document: &Document,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
    ) -> Arc<ComputedStyle> {
        use ae_css::values::{LengthPercentage, LengthUnit};
        use ae_style::computed::PropertyValue;

        let Some(raw) = document.attribute(slot, "cellspacing").ok().flatten() else {
            return style;
        };
        let Some(px) = parse_html_non_negative_px(raw) else {
            return style;
        };
        let is_ua_default = match style.get("border-spacing") {
            None => true,
            Some(PropertyValue::LengthPercentage(LengthPercentage::Length(v, LengthUnit::Px))) => {
                (*v - 2.0).abs() < 1e-6
            }
            _ => false,
        };
        if !is_ua_default {
            return style;
        }
        let mut owned = (*style).clone();
        let val = PropertyValue::LengthPercentage(LengthPercentage::Length(px, LengthUnit::Px));
        owned
            .properties
            .insert("border-spacing".to_owned(), val.clone());
        owned
            .properties
            .insert("border-spacing-x".to_owned(), val.clone());
        owned.properties.insert("border-spacing-y".to_owned(), val);
        Arc::new(owned)
    }

    /// Maps an enclosing HTML `table`'s `cellpadding` attribute to cell `padding-*`.
    ///
    /// Spec: WHATWG HTML §15.3.9 (tables presentational hints) and CSS Cascade 5 §6.4.4.
    /// Applies per side only when that side is still at the UA default (`1px`), so any
    /// author declaration wins.
    fn apply_table_cellpadding_hint(
        document: &Document,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
    ) -> Arc<ComputedStyle> {
        use ae_css::values::{LengthPercentage, LengthUnit};
        use ae_style::computed::PropertyValue;

        let mut cursor = document.parent(slot).ok().flatten();
        let mut table_slot = None;
        while let Some(ancestor) = cursor {
            if document.node_type(ancestor).ok() == Some(1)
                && let Ok(name) = document.element_local_name(ancestor)
            {
                if name == "table" {
                    table_slot = Some(ancestor);
                    break;
                }
                if matches!(name, "td" | "th") {
                    break;
                }
            }
            cursor = document.parent(ancestor).ok().flatten();
        }
        let Some(table) = table_slot else {
            return style;
        };
        let Some(raw) = document.attribute(table, "cellpadding").ok().flatten() else {
            return style;
        };
        let Some(px) = parse_html_non_negative_px(raw) else {
            return style;
        };
        let val = PropertyValue::LengthPercentage(LengthPercentage::Length(px, LengthUnit::Px));
        let mut owned = (*style).clone();
        let mut changed = false;
        for prop in [
            "padding-top",
            "padding-right",
            "padding-bottom",
            "padding-left",
        ] {
            let is_ua_default = match owned.properties.get(prop) {
                None => true,
                Some(PropertyValue::LengthPercentage(LengthPercentage::Length(
                    v,
                    LengthUnit::Px,
                ))) => (*v - 1.0).abs() < 1e-6,
                _ => false,
            };
            if is_ua_default {
                owned.properties.insert(prop.to_owned(), val.clone());
                changed = true;
            }
        }
        if changed { Arc::new(owned) } else { style }
    }

    /// Reference build with the pre-snapshot projection, for the differential test.
    #[cfg(test)]
    pub(crate) fn build_uncached(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        media: MediaEnvironment,
    ) -> StyleMap {
        Self::build_with(
            document,
            sheets,
            media,
            |slot| crate::oracle::UncachedElement::new(document, slot),
            |element| element.slot,
        )
    }
}

///Synthesizes a pseudo-element `ComputedStyle` when no author/UA rule matched
/// that pseudo-element, inheriting only inherited properties and custom properties
/// from `originating` while non-inherited properties fall back to initial values.
fn inherited_only_from_originating(originating: &ComputedStyle) -> ComputedStyle {
    let mut properties = ae_style::PropertyMap::default();
    let mut cssom_color_tokens = HashMap::new();
    for (name, value) in &originating.properties {
        if ae_style::computed::is_inherited_property(name) {
            properties.insert(name.clone(), value.clone());
            if let Some(tokens) = originating.cssom_color_tokens.get(name) {
                cssom_color_tokens.insert(name.clone(), tokens.clone());
            }
        }
    }
    ComputedStyle {
        properties,
        custom_properties: originating.custom_properties.clone(),
        registered_colors: originating.registered_colors.clone(),
        marker_binding: originating.marker_binding.clone(),
        cssom_color_tokens,
        dark_color_scheme: originating.dark_color_scheme,
        ..ComputedStyle::default()
    }
}

/// Spec: CSS Display 3 §2.7 and CSS Pseudo-Elements 4 §2.2 — blockify floated
/// `::first-letter` and floated, out-of-flow, or flex/grid-child `::before`/`::after`
/// computed `display` values for `getComputedStyle(element, pseudoElt)`.
/// Canonical lookup key for a CSSOM pseudo-element argument. Pseudo-element
/// names are ASCII case-insensitive, while a custom highlight name is an
/// identifier and keeps its case.
fn cssom_pseudo_lookup_key(raw: &str) -> String {
    let trimmed = raw.trim_ascii();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("::highlight(") && lower.ends_with(')') {
        let name = &trimmed["::highlight(".len()..trimmed.len() - 1];
        return format!("::highlight({name})");
    }
    lower
}

fn blockify_cssom_pseudo_style(
    originating: &Arc<ComputedStyle>,
    pseudo_style: &Arc<ComputedStyle>,
    lower_pseudo: &str,
) -> Arc<ComputedStyle> {
    use ae_style::computed::PropertyValue;

    let is_first_letter = matches!(lower_pseudo, "::first-letter" | ":first-letter");
    let is_before_after = matches!(lower_pseudo, "::before" | ":before" | "::after" | ":after");
    if !is_first_letter && !is_before_after {
        return Arc::clone(pseudo_style);
    }
    let floated = matches!(
        pseudo_style.get("float"),
        Some(PropertyValue::Keyword(f))
            if matches!(f.as_str(), "left" | "right" | "inline-start" | "inline-end")
    );
    let out_of_flow = is_before_after
        && matches!(
            pseudo_style.get("position"),
            Some(PropertyValue::Keyword(p)) if matches!(p.as_str(), "absolute" | "fixed")
        );
    let in_flex_or_grid = is_before_after
        && !out_of_flow
        && matches!(
            originating.get("display"),
            Some(PropertyValue::Keyword(d))
                if matches!(d.as_str(), "flex" | "inline-flex" | "grid" | "inline-grid" | "grid-lanes" | "inline-grid-lanes")
        );
    if !floated && !out_of_flow && !in_flex_or_grid {
        return Arc::clone(pseudo_style);
    }
    let own_display = match pseudo_style.get("display") {
        Some(PropertyValue::Keyword(d)) => d.as_str(),
        _ => "inline",
    };
    let blockified = match own_display {
        "inline-flex" => Some("flex"),
        "inline-grid" => Some("grid"),
        "inline-grid-lanes" | "inline grid-lanes" => Some("grid-lanes"),
        "inline-table" => Some("table"),
        "inline math" => Some("block math"),
        "inline"
        | "inline-block"
        | "table-row"
        | "table-row-group"
        | "table-header-group"
        | "table-footer-group"
        | "table-cell"
        | "table-caption"
        | "table-column"
        | "table-column-group"
        | "ruby"
        | "ruby-base"
        | "ruby-text"
        | "ruby-base-container"
        | "ruby-text-container" => Some("block"),
        _ => None,
    };
    if blockified.is_none() && !(out_of_flow && floated) {
        return Arc::clone(pseudo_style);
    }
    let mut owned = (**pseudo_style).clone();
    if let Some(new_display) = blockified {
        if owned.pre_blockified_display.is_none() {
            owned.pre_blockified_display = Some(own_display.to_owned());
        }
        owned.properties.insert(
            "display".to_owned(),
            PropertyValue::Keyword(new_display.to_owned()),
        );
    }
    if out_of_flow && floated {
        owned.properties.insert(
            "float".to_owned(),
            PropertyValue::Keyword("none".to_owned()),
        );
    }
    Arc::new(owned)
}

/// Parses an HTML non-negative dimension value (`cellspacing`, `cellpadding`) as pixels.
///
/// Spec: WHATWG HTML §2.3.4.5 (rules for parsing dimension values).
fn parse_html_non_negative_px(raw: &str) -> Option<f64> {
    let trimmed = raw.trim_start_matches(['\t', '\n', '\x0C', '\r', ' ']);
    let digits_end = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits_end == 0 {
        return None;
    }
    trimmed[..digits_end].parse::<u32>().ok().map(f64::from)
}

/// Parses an `img` dimension attribute into a length or percentage.
///
/// Spec: WHATWG HTML §2.3.5.4 (dimension attribute value) — a non-negative
/// integer, optionally followed by `%` for `img`.
fn parse_image_dimension(value: &str) -> Option<ae_style::computed::PropertyValue> {
    let trimmed = value.trim();
    let percentage = trimmed.ends_with('%');
    let number = trimmed.strip_suffix('%').unwrap_or(trimmed).trim();
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let parsed: f64 = number.parse().ok()?;
    let length = if percentage {
        ae_css::values::LengthPercentage::Percentage(parsed)
    } else {
        ae_css::values::LengthPercentage::Length(parsed, ae_css::values::LengthUnit::Px)
    };
    Some(ae_style::computed::PropertyValue::LengthPercentage(length))
}
