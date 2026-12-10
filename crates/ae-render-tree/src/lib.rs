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
//! - Shadow trees are not traversed: a shadow root is not a light-tree child, and
//!   [`ae_style::StyleResolver`] exposes no host-context hook for `:host`. Open roots that
//!   are encountered are counted in [`StyleMap::shadow_roots_skipped`].
//! - `<template>` contents are not traversed. They live in a separate document fragment and
//!   the UA stylesheet hides `template` itself, so they are not rendered.
//! - `@container` queries evaluate false: size queries need layout-recorded query containers,
//!   which do not exist before the layout milestone.
//! - Element state is limited to `:any-link` (derived from a hyperlink `href`); form-control
//!   states, `:visited`, and history-dependent states stay false until the DOM/runtime
//!   exposes them.
//! - `dir=auto` directionality is inherited from the parent rather than computed from the
//!   element's first strong character; that needs the bidi milestone.
//! - Pseudo-elements (`::before`, `::selection`, …) are not resolved; the map is keyed by
//!   element [`ae_base::NodeSlot`] and has no pseudo key.
//!
//! Spec: CSS Cascade Level 5 §6 (cascade sorting), CSS Style Attributes 1 §3, WHATWG HTML
//! §15 (rendering defaults), and W3C Selectors Level 4 §18 (evaluating a selector against a
//! tree).

mod element;
#[cfg(test)]
mod oracle;
#[cfg(test)]
mod tests;
mod walk;

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::media::MediaEnvironment;
use ae_css::stylesheet::Stylesheet;
use ae_dom::Document;
use ae_style::element::Element;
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
    traversal_errors: usize,
    shadow_roots_skipped: usize,
}

impl StyleMap {
    /// Computed style for `node`, or `None` when `node` is not an element of this document.
    #[must_use]
    pub fn style(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(&node)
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
    /// Shadow-tree style resolution needs a host context the resolver does not yet accept
    /// (see the crate docs). The count makes the omission observable instead of silent.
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
        Self::build_with(document, sheets, media, |slot| {
            DomElement::new(document, &cache, slot)
        })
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
    ) -> StyleMap {
        let mut resolver = StyleResolver::new(sheets, media);
        let mut styles = HashMap::new();
        let mut shadow_roots_skipped = 0usize;
        let traversal_errors = visit_elements(document, |slot| {
            if document.shadow_root(slot).is_ok_and(|root| root.is_some()) {
                shadow_roots_skipped = shadow_roots_skipped.saturating_add(1);
            }
            let style = resolver.resolve(&element_of(slot));
            styles.insert(slot, style);
        });
        StyleMap {
            styles,
            traversal_errors,
            shadow_roots_skipped,
        }
    }

    /// Reference build with the pre-snapshot projection, for the differential test.
    #[cfg(test)]
    pub(crate) fn build_uncached(
        document: &Document,
        sheets: &[Arc<Stylesheet>],
        media: MediaEnvironment,
    ) -> StyleMap {
        Self::build_with(document, sheets, media, |slot| {
            crate::oracle::UncachedElement::new(document, slot)
        })
    }
}
