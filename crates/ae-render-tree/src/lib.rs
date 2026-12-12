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
mod walk;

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
#[derive(Debug, Default)]
pub struct StyleMap {
    styles: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::first-line` styles whose cascade set at least one applicable property.
    first_lines: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::before` styles whose `content` is a string, including the empty string.
    befores: HashMap<NodeSlot, Arc<ComputedStyle>>,
    /// `::after` styles whose `content` is a string, including the empty string.
    afters: HashMap<NodeSlot, Arc<ComputedStyle>>,
    content_boxes: HashMap<NodeSlot, Arc<ComputedStyle>>,
    traversal_errors: usize,
    shadow_roots_skipped: usize,
    assignments: HashMap<NodeSlot, Vec<NodeSlot>>,
}

impl StyleMap {
    /// Computed style for `node`, or `None` when `node` is not an element of this document.
    #[must_use]
    pub fn style(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(&node)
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

    /// Style of a tree-abiding pseudo box on an originating element.
    #[must_use]
    pub fn pseudo_style(&self, node: NodeSlot, pseudo: BoxPseudo) -> Option<&Arc<ComputedStyle>> {
        match pseudo {
            BoxPseudo::Before => self.before(node),
            BoxPseudo::After => self.after(node),
            BoxPseudo::DetailsContent | BoxPseudo::Placeholder | BoxPseudo::FileSelectorButton => {
                self.content_boxes
                    .get(&node)
                    .filter(|style| style.box_pseudo == Some(pseudo))
            }
        }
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
        resolved: ElementStyles,
    ) -> Result<(), DomError> {
        if matches!(document.element_local_name(node)?, "td" | "th") {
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
        if let Some(style) = resolved.first_line {
            self.map.first_lines.insert(node, style);
        }
        if let Some(style) = resolved.before {
            self.map.befores.insert(node, style);
        }
        if let Some(style) = resolved.after {
            self.map.afters.insert(node, style);
        }
        self.map.styles.insert(node, resolved.element);
        Ok(())
    }

    fn finish(mut self, document: &Document) -> StyleMap {
        // Inject layout-only hints after inheritance. A nested cell must not
        // inherit the enclosing cell's synthetic row or column span.
        for node in self.cells {
            if let Some(style) = self.map.styles.get_mut(&node) {
                *style = RenderTree::apply_table_span_hints(document, node, Arc::clone(style));
            }
        }
        self.map
    }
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
                &|ancestor| builder.map.style(slot_of(ancestor)).cloned(),
            );
            builder.insert(document, slot, styles)
        });
        builder.finish(document)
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
