#![forbid(unsafe_code)]

//! DOM to box-tree projection: one owned [`LayoutArena`] per document.
//!
//! [`LayoutArena::build`] walks a real [`ae_dom::Document`] in tree order, pairs every
//! element with the [`ae_render_tree::StyleMap`] entry the cascade produced for it, and
//! stores one owned layout node per rendered element and text run. The arena owns every
//! name, text run, and [`ae_style::ComputedStyle`] reference, so the borrowed
//! [`ae_layout::ElementNode`] view returned by [`LayoutArena::root`] can be handed to
//! [`ae_layout::layout`] without any lifetime escaping the arena.
//!
//! Spec: CSS Display 3 §2 (the box tree is generated from the element tree and its computed
//! styles), CSS 2.2 §9.2.1.1 (anonymous boxes), CSS 2.2 §9.2.4 (`display: none` generates no
//! boxes), WHATWG DOM §4.4 (node types), and WHATWG HTML §14.4 (replaced elements).
//!
//! # What the arena does and does not synthesize
//!
//! Anonymous boxes are *not* built here. `ae_layout` synthesizes the anonymous block around
//! a run of inline items ([`ae_layout::FragmentKind::AnonymousBlock`]) and the anonymous
//! table wrapper for misparented table parts itself, because both need the used `display`
//! values and the line-breaking state. Wrapping text in an arena-side anonymous block would
//! double-wrap it and lose the originating `display` of the inline children.
//!
//! Replaced elements, forced line breaks, and generated content are reported as
//! [`LayoutTreeError::Unsupported`] instead of being approximated. They belong to the
//! replaced-element formatter, the inline break item, and the generated-content pass, none
//! of which exists in this milestone.
//!
//! # Node identity
//!
//! The render tree keys styles by [`ae_base::NodeSlot`]; the paint builder keys fragments by
//! fragment pre-order index. [`LayoutArena`] records the originating `NodeSlot` of every
//! layout node, in the pre-order in which [`LayoutArena::root`] materializes the
//! [`ae_layout::Node`] tree, so a fragment pass can map a fragment back to the DOM node that
//! generated it. See [`LayoutArena::node_slots`].
//!
//! Every element view also carries its slot in [`ae_layout::ElementNode::node`], which
//! `ae_layout` copies onto the box the element generates ([`ae_layout::Fragment::node`]).
//! A fragment pass reads the governing element directly; it does not have to index this
//! list from a fragment position. Layout-generated boxes (anonymous blocks, line boxes,
//! text runs, `MathML` rules) carry `None`.
//!
//! Adjacent text nodes are coalesced into one text run (a DOM tree may hold them after
//! `splitText`), and the run keeps the slot of its first text node.
//!
//! # Known gaps, stated rather than approximated
//!
//! - Replaced elements (`img`, form controls, `video`, `canvas`, `iframe`, `embed`,
//!   `object`, `audio`, and `svg`) return `Unsupported`. `svg` is rejected because inline
//!   SVG formatting lives in [`ae_layout::layout_svg`] and is not wired into block flow.
//! - `br` and `wbr` return `Unsupported`: `ae_layout` has no forced-break or break-
//!   opportunity inline item, so keeping them as empty inline boxes would silently drop
//!   the break.
//! - Non-`normal`/`none` `content` on an element returns `Unsupported`; CSS Content 3 §1
//!   says such a value replaces the element's contents with generated boxes.
//! - An element with an open shadow root returns `Unsupported`. A closed shadow root is not
//!   observable through [`ae_dom::Document::shadow_root`], so its light children are used;
//!   the shadow milestone owns both cases.
//! - `<template>` contents live in a separate document fragment and are never traversed,
//!   matching [`ae_render_tree::StyleMap`], which does not style them.
//! - `display: list-item` and `display: contents` reach `ae_layout`, which reports them as
//!   unsupported itself; the arena does not pre-judge supported `display` values.
//!
//! Spec: CSS Content 3 §1 (`content` on elements), WHATWG DOM §4.8 (shadow trees),
//! WHATWG HTML §4.12 (the `template` element).

use std::fmt;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, ElementNode, LayoutError, LayoutResult, Node};
use ae_render_tree::StyleMap;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;
use ae_text::FontSet;

/// HTML replaced elements. Spec: WHATWG HTML §14.4 and §15.3.4.
///
/// `svg` is included because an inline `<svg>` is a replaced element whose content is
/// formatted by [`ae_layout::layout_svg`], not by the CSS box model.
const REPLACED_ELEMENTS: [&str; 11] = [
    "audio", "button", "canvas", "embed", "iframe", "img", "input", "object", "select", "svg",
    "textarea",
];

/// Elements that force a line break or a break opportunity.
///
/// Spec: WHATWG HTML §4.5 (the `br` and `wbr` elements). `ae_layout` has no inline item
/// for either, so a document that uses one is reported instead of losing the break.
const FORCED_BREAK_ELEMENTS: [&str; 2] = ["br", "wbr"];

/// Why a document could not be projected onto a layout arena, or laid out from one.
#[derive(Debug)]
pub enum LayoutTreeError {
    /// A DOM read failed: a stale slot, or a node kind the read does not accept.
    Dom(DomError),
    /// The document has no document element: nothing generates a box.
    NoRootElement,
    /// An element of the rendered tree has no computed style in the supplied map.
    ///
    /// The map was built from a different document, or from a newer tree, than the one
    /// being projected. Rebuilding the map from the same document is the only fix.
    MissingStyle(NodeSlot),
    /// The box tree needs a formatter or property this milestone does not implement.
    Unsupported {
        /// Longhand name, or the feature that produced the gap.
        property: String,
        /// Serialized value or element name.
        value: String,
    },
    /// `ae_layout` rejected an input while laying the arena out.
    Layout(LayoutError),
}

impl fmt::Display for LayoutTreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dom(err) => write!(f, "DOM read failed: {err}"),
            Self::NoRootElement => write!(f, "the document has no document element"),
            Self::MissingStyle(slot) => write!(f, "no computed style for {slot:?}"),
            Self::Unsupported { property, value } => {
                write!(f, "unsupported layout input {property}: {value}")
            }
            Self::Layout(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for LayoutTreeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dom(err) => Some(err),
            Self::Layout(err) => Some(err),
            Self::NoRootElement | Self::MissingStyle(_) | Self::Unsupported { .. } => None,
        }
    }
}

impl From<DomError> for LayoutTreeError {
    fn from(err: DomError) -> Self {
        Self::Dom(err)
    }
}

impl From<LayoutError> for LayoutTreeError {
    fn from(err: LayoutError) -> Self {
        Self::Layout(err)
    }
}

/// One rendered element: owned local name, computed style, and children.
#[derive(Debug)]
struct OwnedElement {
    /// Lowercase local name for HTML and `MathML`, verbatim for other foreign namespaces.
    name: String,
    /// Computed style shared with the render tree; never copied per box.
    style: Arc<ComputedStyle>,
    /// DOM slot of the element that generated this box, copied onto its fragments.
    node: NodeSlot,
    /// Children in source order.
    children: Vec<OwnedNode>,
}

/// One rendered text run. Adjacent DOM text nodes are already merged.
#[derive(Debug)]
struct OwnedText {
    /// The run's character data, owned by the arena.
    data: String,
}

/// A child of an element: an element box or a text run.
#[derive(Debug)]
enum OwnedNode {
    Element(OwnedElement),
    Text(OwnedText),
}

impl OwnedNode {
    /// Borrowed view for [`ae_layout::Node`]. Infallible: every arena node is initialized.
    fn view(&self) -> Node<'_> {
        match self {
            Self::Element(element) => Node::Element(element.view()),
            Self::Text(text) => Node::Text(&text.data),
        }
    }
}

impl OwnedElement {
    /// Borrowed view for [`ae_layout::ElementNode`].
    fn view(&self) -> ElementNode<'_> {
        ElementNode {
            name: &self.name,
            style: &self.style,
            node: Some(self.node),
            children: self.children.iter().map(OwnedNode::view).collect(),
        }
    }
}

/// The owned box tree of one document: one node per rendered element and text run.
///
/// Build it with [`LayoutArena::build`], then either lay it out with
/// [`LayoutArena::layout`] or materialize the borrowed view with [`LayoutArena::root`] and
/// call [`ae_layout::layout`] directly. Both paths use the one shared [`FontSet`] the arena
/// was built with.
///
/// The arena owns everything the view borrows, so it can be moved, stored, and laid out
/// repeatedly without re-reading the document. It does not track DOM mutations; rebuild it
/// after the tree or the cascade changes.
#[derive(Debug)]
pub struct LayoutArena {
    /// The document element's box. Present even when it is hidden, so that a
    /// `display: none` root lays out to an empty fragment instead of an error.
    root: OwnedElement,
    /// The single face set used for every box of this tree.
    fonts: Arc<FontSet>,
    /// Originating DOM node of each layout node, in the view's pre-order.
    slots: Vec<NodeSlot>,
    /// Number of coalesced text runs; elements are `slots.len() - texts`.
    texts: usize,
    /// Roots of pruned `display: none` / unrendered subtrees.
    hidden: usize,
}

impl LayoutArena {
    /// Projects `document` onto a layout arena using `styles` as the cascade result.
    ///
    /// `fonts` is moved into the arena: every box of this document shapes against the same
    /// [`FontSet`], and one `Arc` may be shared across documents.
    ///
    /// # Errors
    /// Returns [`LayoutTreeError::NoRootElement`] for a document without a document element,
    /// [`LayoutTreeError::MissingStyle`] when the map has no entry for a rendered element,
    /// [`LayoutTreeError::Dom`] when a tree read fails, and
    /// [`LayoutTreeError::Unsupported`] for replaced elements, forced line breaks, generated
    /// content, and open shadow roots.
    pub fn build(
        document: &Document,
        styles: &StyleMap,
        fonts: Arc<FontSet>,
    ) -> Result<Self, LayoutTreeError> {
        let root_slot = document_element(document)?;
        let mut builder = Builder {
            document,
            styles,
            slots: Vec::new(),
            texts: 0,
            hidden: 0,
        };
        let style = builder.style(root_slot)?;
        let root = builder.element(root_slot, style)?;
        Ok(Self {
            root,
            fonts,
            slots: builder.slots,
            texts: builder.texts,
            hidden: builder.hidden,
        })
    }

    /// The document element as a borrowed [`ae_layout::ElementNode`] view over this arena.
    ///
    /// The view borrows the arena's name, style, and text data; it allocates one child
    /// vector per element, mirroring [`ae_layout::ElementNode`]'s shape.
    #[must_use]
    pub fn root(&self) -> ElementNode<'_> {
        self.root.view()
    }

    /// Lays the arena out with its shared [`FontSet`].
    ///
    /// # Errors
    /// Returns [`LayoutTreeError::Layout`] when a used value is not implemented, or when
    /// shaping reports a text error ([`ae_layout::LayoutError::Text`]).
    pub fn layout(&self, constraint: &ConstraintSpace) -> Result<LayoutResult, LayoutTreeError> {
        Ok(ae_layout::layout(&self.root(), &self.fonts, constraint)?)
    }

    /// The face set every box of this tree shapes against.
    #[must_use]
    pub fn fonts(&self) -> &FontSet {
        &self.fonts
    }

    /// Originating DOM node of each layout node, in the order [`Self::root`] produces them.
    ///
    /// Index `i` names the `i`-th node of the view's pre-order, so a fragment pass that
    /// records a layout-node index can recover the DOM [`NodeSlot`] that generated it. A
    /// coalesced text run appears once, keyed by its first DOM text node.
    #[must_use]
    pub fn node_slots(&self) -> &[NodeSlot] {
        &self.slots
    }

    /// Originating DOM node of the layout node at pre-order `index`.
    #[must_use]
    pub fn node_slot(&self, index: usize) -> Option<NodeSlot> {
        self.slots.get(index).copied()
    }

    /// Number of element boxes in the arena.
    #[must_use]
    pub fn element_count(&self) -> usize {
        self.slots.len().saturating_sub(self.texts)
    }

    /// Number of text runs in the arena. Adjacent DOM text nodes form one run.
    #[must_use]
    pub fn text_count(&self) -> usize {
        self.texts
    }

    /// Number of subtree roots pruned because they generate no box.
    ///
    /// A pruned root's descendants are not counted: the walk stops at the root, which is
    /// what makes `display: none` subtrees cheap.
    #[must_use]
    pub fn hidden_element_count(&self) -> usize {
        self.hidden
    }
}

/// Mutable state of one projection walk.
struct Builder<'a> {
    document: &'a Document,
    styles: &'a StyleMap,
    slots: Vec<NodeSlot>,
    texts: usize,
    hidden: usize,
}

impl Builder<'_> {
    /// Cascaded style for `slot`, or [`LayoutTreeError::MissingStyle`].
    fn style(&self, slot: NodeSlot) -> Result<Arc<ComputedStyle>, LayoutTreeError> {
        self.styles
            .style(slot)
            .cloned()
            .ok_or(LayoutTreeError::MissingStyle(slot))
    }

    /// Builds one element box, its pre-order slot entry, and its children.
    fn element(
        &mut self,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        let name = self.document.element_local_name(slot)?.to_owned();
        let html = is_html_element(self.document, slot)?;
        reject_shadow_root(self.document, slot, &name)?;
        if html {
            reject_unsupported_element(&name)?;
        }
        if let Some(value) = generated_content(&style) {
            return Err(unsupported("content", &value));
        }
        self.slots.push(slot);
        let children = self.children(slot)?;
        Ok(OwnedElement {
            name,
            style,
            node: slot,
            children,
        })
    }

    /// Builds every rendered child of `parent`, coalescing adjacent text nodes.
    fn children(&mut self, parent: NodeSlot) -> Result<Vec<OwnedNode>, LayoutTreeError> {
        let mut children = Vec::new();
        let mut cursor = self.document.first_child(parent)?;
        while let Some(slot) = cursor {
            self.child(slot, &mut children)?;
            cursor = self.document.next_sibling(slot)?;
        }
        Ok(children)
    }

    /// Appends `slot` to `children` when it generates a box, and skips it otherwise.
    fn child(
        &mut self,
        slot: NodeSlot,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        match self.document.node_type(slot)? {
            1 => {
                let style = self.style(slot)?;
                if generates_no_box(self.document, slot, &style)? {
                    self.hidden = self.hidden.saturating_add(1);
                    return Ok(());
                }
                children.push(OwnedNode::Element(self.element(slot, style)?));
            }
            3 => self.text(slot, children)?,
            8 | 10 => {}
            other => return Err(unsupported("node-type", &other.to_string())),
        }
        Ok(())
    }

    /// Appends one DOM text node, merging it into the preceding run when there is one.
    ///
    /// Spec: WHATWG DOM §4.10 — the DOM keeps adjacent text nodes distinct after
    /// `splitText`; the box tree has one text run for the whole contiguous sequence.
    fn text(
        &mut self,
        slot: NodeSlot,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        let data = self.document.character_data(slot)?;
        if data.is_empty() {
            return Ok(());
        }
        if let Some(OwnedNode::Text(run)) = children.last_mut() {
            run.data.push_str(data);
            return Ok(());
        }
        self.slots.push(slot);
        self.texts = self.texts.saturating_add(1);
        children.push(OwnedNode::Text(OwnedText {
            data: data.to_owned(),
        }));
        Ok(())
    }
}

/// The document element of `document`, or [`LayoutTreeError::NoRootElement`].
fn document_element(document: &Document) -> Result<NodeSlot, LayoutTreeError> {
    let mut cursor = document.first_child(document.root())?;
    while let Some(slot) = cursor {
        if document.node_type(slot)? == 1 {
            return Ok(slot);
        }
        cursor = document.next_sibling(slot)?;
    }
    Err(LayoutTreeError::NoRootElement)
}

/// Whether `slot` is an HTML element.
///
/// Spec: WHATWG Infra §6 — the HTML namespace is `http://www.w3.org/1999/xhtml`.
fn is_html_element(document: &Document, slot: NodeSlot) -> Result<bool, LayoutTreeError> {
    Ok(document.element_namespace_uri(slot)? == Some(super::HTML_NAMESPACE_URI))
}

/// Whether `slot` generates no box at all.
///
/// Spec: CSS 2.2 §9.2.4 (`display: none` removes the subtree from the box tree) and
/// WHATWG HTML §4.10.5 (`input` type `hidden` must not be rendered).
fn generates_no_box(
    document: &Document,
    slot: NodeSlot,
    style: &ComputedStyle,
) -> Result<bool, LayoutTreeError> {
    if is_display_none(style) {
        return Ok(true);
    }
    if !is_html_element(document, slot)? || document.element_local_name(slot)? != "input" {
        return Ok(false);
    }
    Ok(document
        .attribute(slot, "type")?
        .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")))
}

/// Whether the cascade computed `display: none`.
fn is_display_none(style: &ComputedStyle) -> bool {
    matches!(style.get("display"), Some(PropertyValue::Keyword(keyword)) if keyword == "none")
}

/// Rejects open shadow roots before their light children are laid out as if undistributed.
///
/// Spec: WHATWG DOM §4.8 — a shadow tree replaces the flattened view of its host's light
/// children. `ae-dom` reports closed roots as `None`, so only open roots are observable
/// here.
fn reject_shadow_root(
    document: &Document,
    slot: NodeSlot,
    name: &str,
) -> Result<(), LayoutTreeError> {
    if document.shadow_root(slot)?.is_some() {
        return Err(unsupported("shadow-root", name));
    }
    Ok(())
}

/// Rejects elements that need a formatter this milestone does not have.
fn reject_unsupported_element(name: &str) -> Result<(), LayoutTreeError> {
    if REPLACED_ELEMENTS.contains(&name) {
        return Err(unsupported("element", name));
    }
    if FORCED_BREAK_ELEMENTS.contains(&name) {
        return Err(unsupported("element", name));
    }
    Ok(())
}

/// The serialized `content` value that replaces an element's contents, if any.
///
/// Spec: CSS Content 3 §1 — on an element `normal` and `none` both behave as `contents`;
/// every other value replaces the element's contents with generated boxes, which this
/// milestone cannot build.
fn generated_content(style: &ComputedStyle) -> Option<String> {
    match style.get("content")? {
        PropertyValue::Keyword(keyword) if keyword == "normal" || keyword == "none" => None,
        value => Some(value.serialize()),
    }
}

/// A typed gap: `property` is the longhand or feature, `value` the offending value.
fn unsupported(property: &str, value: &str) -> LayoutTreeError {
    LayoutTreeError::Unsupported {
        property: property.to_owned(),
        value: value.to_owned(),
    }
}
