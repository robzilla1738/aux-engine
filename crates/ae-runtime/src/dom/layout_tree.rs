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
//! This arena projects text from a boxless parent as an anonymous inline and groups
//! contiguous text in flex/grid containers into anonymous items. `ae_layout` builds
//! anonymous blocks around inline items ([`ae_layout::FragmentKind::AnonymousBlock`])
//! and anonymous table wrappers for misparented table parts, because both need the
//! used `display` values and the line-breaking state.
//!
//! Decoded images, canvas bitmaps, text fields, text areas and file
//! controls generate atomic boxes. Unsupported replaced elements and
//! `wbr` return a typed error. A `br` forces a line break.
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
//! list from a fragment position. Text fragments can carry the governing element's
//! slot, including the flat-tree parent of text inside a `display: contents` element.
//!
//! Adjacent text nodes with the same style parent are coalesced into one text run
//! (a DOM tree may hold them after `splitText`). The run keeps its first text node's slot.
//!
//! # Known gaps, stated rather than approximated
//!
//! - Other HTML replaced elements (`img` with an undecoded source, checkboxes,
//!   `iframe`, `embed`, `object`, and `audio`) return `Unsupported`. An SVG-namespace
//!   `svg` establishes an atomic viewport. [`super::svg`] resolves its geometry
//!   against the actual CSS box after layout.
//! - `wbr` returns `Unsupported`: `ae_layout` has no soft wrap opportunity, so keeping
//!   it as an empty inline would silently drop the opportunity. `br` is a forced line
//!   break and is projected.
//! - CSS Generated Content 3 §2 replacement supports strings, `counter()` /
//!   `counters()`, the four quote keywords, and a single decoded image on HTML
//!   elements. `content: ""` lays out the element's empty box; `content: "2"`
//!   lays out a text run with the element's computed style. A non-textual form
//!   (`attr()`, `image-set()`, or a `url()` that did not decode) projects no
//!   generated contents and keeps the element's own children rather than
//!   refusing the document. `::before` and `::after` with the same textual
//!   values are projected as child boxes; other non-string values make no box.
//! - Open and closed shadow roots project their own children. Named slots
//!   receive their assigned nodes or use their own fallback children.
//! - `<template>` contents live in a separate document fragment and are never traversed,
//!   matching [`ae_render_tree::StyleMap`], which does not style them.
//! - `display: list-item` has a block principal box. Layout positions outside
//!   text markers. Paint supplies geometric and image markers.
//!   `display: contents` contributes children without a box.
//!
//! Spec: CSS Content 3 §1 (`content` on elements), WHATWG DOM §4.8 (shadow trees),
//! WHATWG HTML §4.12 (the `template` element).

mod controls;
mod table_boxes;

use std::fmt;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parser::ComponentValue;
use ae_css::tokenizer::Token;
use ae_css::values::{LengthPercentage, LengthUnit};
use ae_dom::{Document, DomError};
use ae_layout::{ConstraintSpace, ElementNode, LayoutError, LayoutResult, Node};
use ae_render_tree::StyleMap;
use ae_style::ComputedStyle;
use ae_style::computed::PropertyValue;
use ae_text::FontSet;

/// HTML replaced elements this projection still refuses. Spec: WHATWG HTML §14.4 and §15.3.4.
///
/// An HTML `canvas` is not in this list: it is projected as an atomic box at its bitmap
/// size. `svg` names an HTML-namespace element only. A real `<svg>` is in the SVG
/// namespace, so this list does not see it.
const REPLACED_ELEMENTS: [&str; 6] = ["embed", "iframe", "img", "input", "object", "svg"];

/// Default UA control box width for `<audio controls>`, in CSS pixels.
/// Spec: WHATWG HTML §4.8.10.14 & §15.3.2.
const AUDIO_CONTROLS_WIDTH: f64 = 300.0;
/// Default UA control box height for `<audio controls>`, in CSS pixels.
const AUDIO_CONTROLS_HEIGHT: f64 = 32.0;

/// Default canvas bitmap width, in CSS pixels. WHATWG HTML, the `canvas` element.
const CANVAS_INTRINSIC_WIDTH: f64 = 300.0;
/// Default canvas bitmap height, in CSS pixels. WHATWG HTML, the `canvas` element.
const CANVAS_INTRINSIC_HEIGHT: f64 = 150.0;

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
    /// Computed `::first-line` style when this element is its originating block container.
    first_line: Option<Arc<ComputedStyle>>,
    /// Computed `::marker` style when this element is a list item.
    marker: Option<Arc<ComputedStyle>>,
    /// Whether a `display: run-in` box was reparented into its following block.
    /// Legacy run-ins that stay in place become block boxes; reparented ones
    /// become inline boxes. Box construction leaves this false.
    ran_in: bool,
    /// Children in source order.
    children: Vec<OwnedNode>,
}

impl Drop for OwnedElement {
    fn drop(&mut self) {
        // Iterative drop so deeply nested layout trees never overflow the call stack.
        let mut stack = std::mem::take(&mut self.children);
        while let Some(node) = stack.pop() {
            match node {
                OwnedNode::Element(mut element) | OwnedNode::Anonymous(mut element) => {
                    stack.append(&mut element.children);
                }
                OwnedNode::Text(_) => {}
            }
        }
    }
}

/// One rendered text run. Adjacent DOM text nodes are already merged.
#[derive(Debug)]
struct OwnedText {
    /// First DOM text node, or the origin of generated content.
    node: NodeSlot,
    /// The run's character data, owned by the arena.
    data: String,
    /// An anonymous inline carries inherited properties when the flat-tree
    /// parent has no box of its own. Preserve its slot for text paint.
    inline: Option<(NodeSlot, Arc<ComputedStyle>)>,
}

/// A child of an element: an element box or a text run.
#[derive(Debug)]
enum OwnedNode {
    Element(OwnedElement),
    /// The arena records the generating parent, but an anonymous box
    /// does not contribute a border box to that element's client rects.
    Anonymous(OwnedElement),
    Text(OwnedText),
}

impl OwnedElement {
    /// Index the final projection so suppressed whitespace has no slot and
    /// anonymous wrappers appear in the same order as in the borrowed view.
    fn record_slots(&self, slots: &mut Vec<NodeSlot>) -> usize {
        let mut texts = 0;
        let mut stack: Vec<&OwnedNode> = Vec::new();
        slots.push(self.node);
        for child in self.children.iter().rev() {
            stack.push(child);
        }
        while let Some(node) = stack.pop() {
            match node {
                OwnedNode::Element(element) | OwnedNode::Anonymous(element) => {
                    slots.push(element.node);
                    for child in element.children.iter().rev() {
                        stack.push(child);
                    }
                }
                OwnedNode::Text(text) => {
                    if let Some((parent, _)) = &text.inline {
                        slots.push(*parent);
                    }
                    slots.push(text.node);
                    texts += 1;
                }
            }
        }
        texts
    }

    /// Every shared style the borrowed view of this subtree refers to.
    fn collect_styles(&self, styles: &mut Vec<Arc<ComputedStyle>>) {
        let mut stack = vec![self];
        while let Some(element) = stack.pop() {
            styles.push(Arc::clone(&element.style));
            styles.extend(element.first_line.iter().chain(&element.marker).cloned());
            for child in element.children.iter().rev() {
                match child {
                    OwnedNode::Element(nested) | OwnedNode::Anonymous(nested) => {
                        stack.push(nested);
                    }
                    OwnedNode::Text(text) => {
                        styles.extend(text.inline.iter().map(|(_, style)| Arc::clone(style)));
                    }
                }
            }
        }
    }

    /// Borrowed view for [`ae_layout::ElementNode`].
    fn view(&self) -> ElementNode<'_> {
        enum Task<'a> {
            Node(&'a OwnedNode),
            Finish {
                element: &'a OwnedElement,
                anonymous: bool,
                child_count: usize,
            },
        }
        // Iterative post-order construction avoids overflowing the call stack on deep trees.
        let mut stack = Vec::with_capacity(self.children.len() + 1);
        stack.push(Task::Finish {
            element: self,
            anonymous: false,
            child_count: self.children.len(),
        });
        for child in &self.children {
            stack.push(Task::Node(child));
        }
        let mut built: Vec<Node<'_>> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Node(OwnedNode::Element(element)) => {
                    stack.push(Task::Finish {
                        element,
                        anonymous: false,
                        child_count: element.children.len(),
                    });
                    for child in &element.children {
                        stack.push(Task::Node(child));
                    }
                }
                Task::Node(OwnedNode::Anonymous(element)) => {
                    stack.push(Task::Finish {
                        element,
                        anonymous: true,
                        child_count: element.children.len(),
                    });
                    for child in &element.children {
                        stack.push(Task::Node(child));
                    }
                }
                Task::Node(OwnedNode::Text(text)) => {
                    let node = match &text.inline {
                        None => Node::Text(&text.data),
                        Some((parent, style)) => Node::Element(ElementNode {
                            name: "",
                            style,
                            node: Some(*parent),
                            first_line: None,
                            marker: None,
                            children: vec![Node::Text(&text.data)],
                        }),
                    };
                    built.push(node);
                }
                Task::Finish {
                    element,
                    anonymous,
                    child_count,
                } => {
                    let split = built.len().saturating_sub(child_count);
                    let mut children = built.split_off(split);
                    children.reverse();
                    built.push(Node::Element(ElementNode {
                        name: &element.name,
                        style: &element.style,
                        node: if anonymous { None } else { Some(element.node) },
                        first_line: element.first_line.as_deref(),
                        marker: element.marker.as_deref(),
                        children,
                    }));
                }
            }
        }
        match built.pop() {
            Some(Node::Element(root)) => root,
            _ => ElementNode {
                name: &self.name,
                style: &self.style,
                node: Some(self.node),
                first_line: self.first_line.as_deref(),
                marker: self.marker.as_deref(),
                children: Vec::new(),
            },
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
    /// Decoded alpha masks for `shape-outside` images on this page.
    shape_images: ae_layout::ShapeImageMap,
    /// Originating DOM node of each layout node, in the view's pre-order.
    slots: Vec<NodeSlot>,
    /// Number of coalesced text runs; elements are `slots.len() - texts`.
    texts: usize,
    /// Roots of pruned `display: none` / unrendered subtrees.
    hidden: usize,
    /// Unsupported elements or depth-guarded subtrees replaced with an empty box.
    unsupported: usize,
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
    /// [`LayoutTreeError::Unsupported`] for unsupported replaced elements, forced line
    /// breaks, and unsupported generated content.
    pub fn build(
        document: &Document,
        styles: &StyleMap,
        fonts: Arc<FontSet>,
    ) -> Result<Self, LayoutTreeError> {
        Self::build_with_images(document, styles, fonts, &std::collections::HashMap::new())
    }

    /// Projects with pre-decoded intrinsic sizes (keyed by DOM slot).
    ///
    /// An entry supplies the dimensions of the CSS replacement image or,
    /// absent replacement, the native `img` source. An undecoded URL keeps
    /// the typed refusal from [`Self::build`].
    ///
    /// # Errors
    /// Same as [`Self::build`].
    pub fn build_with_images(
        document: &Document,
        styles: &StyleMap,
        fonts: Arc<FontSet>,
        images: &std::collections::HashMap<NodeSlot, (u32, u32)>,
    ) -> Result<Self, LayoutTreeError> {
        Self::build_with_resources(
            document,
            styles,
            fonts,
            images,
            ae_layout::ShapeImageMap::new(),
        )
    }

    /// Projects with pre-decoded intrinsic sizes and shape-image alpha masks.
    ///
    /// Spec: CSS Shapes 1 §§4, 6.1. `shape_images` maps the float element's
    /// DOM slot to its decoded alpha mask.
    ///
    /// # Errors
    /// Same as [`Self::build`].
    pub fn build_with_resources(
        document: &Document,
        styles: &StyleMap,
        fonts: Arc<FontSet>,
        images: &std::collections::HashMap<NodeSlot, (u32, u32)>,
        shape_images: ae_layout::ShapeImageMap,
    ) -> Result<Self, LayoutTreeError> {
        Self::build_inner(document, styles, fonts, images, shape_images, false)
    }

    /// [`Self::build_with_resources`] in tolerant mode: unsupported replaced
    /// elements, unknown node types, and stack-budget cutoffs fall back to an
    /// empty box and are counted in [`Self::unsupported_element_count`].
    ///
    /// # Errors
    /// Returns [`LayoutTreeError::NoRootElement`], [`LayoutTreeError::MissingStyle`],
    /// or [`LayoutTreeError::Dom`] on structural failures.
    pub fn build_with_resources_tolerant(
        document: &Document,
        styles: &StyleMap,
        fonts: Arc<FontSet>,
        images: &std::collections::HashMap<NodeSlot, (u32, u32)>,
        shape_images: ae_layout::ShapeImageMap,
    ) -> Result<Self, LayoutTreeError> {
        Self::build_inner(document, styles, fonts, images, shape_images, true)
    }

    fn build_inner(
        document: &Document,
        styles: &StyleMap,
        fonts: Arc<FontSet>,
        images: &std::collections::HashMap<NodeSlot, (u32, u32)>,
        shape_images: ae_layout::ShapeImageMap,
        tolerant: bool,
    ) -> Result<Self, LayoutTreeError> {
        let root_slot = document_element(document)?;
        let mut builder = Builder {
            document,
            styles,
            images,
            smil: None,
            hidden: 0,
            unsupported: 0,
            tolerant,
            counters: std::collections::HashMap::new(),
            quote_depth: 0,
        };
        let style = builder.style(root_slot)?;
        let mut root = builder.element(root_slot, style)?;
        if let Some(propagated) = viewport_overflow_source(document, styles) {
            clear_used_overflow(&mut root, propagated);
        }
        insert_inside_markers(&mut root);
        apply_run_in_layout(&mut root);
        let mut slots = Vec::new();
        let texts = root.record_slots(&mut slots);
        Ok(Self {
            root,
            fonts,
            shape_images,
            slots,
            texts,
            hidden: builder.hidden,
            unsupported: builder.unsupported,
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
        self.layout_reusing(constraint, &ae_layout::LayoutReuse::default())
    }

    /// [`Self::layout`] with what `reuse` kept from the page's last layout.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::layout`].
    pub fn layout_reusing(
        &self,
        constraint: &ConstraintSpace,
        reuse: &ae_layout::LayoutReuse,
    ) -> Result<LayoutResult, LayoutTreeError> {
        let mut styles = Vec::with_capacity(self.slots.len());
        self.root.collect_styles(&mut styles);
        Ok(ae_layout::layout_reusing(
            &self.root(),
            &self.fonts,
            constraint,
            &self.shape_images,
            styles,
            reuse,
        )?)
    }

    /// [`Self::layout_reusing`] in tolerant mode: unsupported layout values and
    /// stack-budget cutoffs fall back instead of failing the document, counted
    /// in [`LayoutResult::unsupported_values`].
    ///
    /// # Errors
    /// Returns [`LayoutTreeError::Layout`] on text/font failures.
    pub fn layout_tolerant_reusing(
        &self,
        constraint: &ConstraintSpace,
        reuse: &ae_layout::LayoutReuse,
    ) -> Result<LayoutResult, LayoutTreeError> {
        let mut styles = Vec::with_capacity(self.slots.len());
        self.root.collect_styles(&mut styles);
        let mut result = ae_layout::layout_tolerant_reusing(
            &self.root(),
            &self.fonts,
            constraint,
            &self.shape_images,
            styles,
            reuse,
        )?;
        result.unsupported_values = result.unsupported_values.saturating_add(self.unsupported);
        Ok(result)
    }

    /// Number of unsupported elements or depth-guarded subtrees replaced with empty boxes.
    #[must_use]
    pub fn unsupported_element_count(&self) -> usize {
        self.unsupported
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
    /// Intrinsic sizes of decoded image resources, keyed by DOM slot.
    images: &'a std::collections::HashMap<NodeSlot, (u32, u32)>,
    /// SMIL attribute overrides sampled once on the first `<svg>` of the box
    /// projection, so many roots share one document scan and timeline sample
    /// while HTML-only documents pay no scan.
    smil: Option<super::svg::smil::SmilOverrides>,
    hidden: usize,
    unsupported: usize,
    tolerant: bool,
    /// Counter scopes visible at the current document-order position.
    counters: std::collections::HashMap<String, Vec<CounterScope>>,
    /// Open generated-content quote nesting depth (CSS 2.2 §12.3.2).
    quote_depth: usize,
}

/// One scoped CSS counter object.
#[derive(Debug, Clone, Copy)]
struct CounterScope {
    value: i64,
    /// Element whose end tag ends this object's scope. For a counter created
    /// on an element, this is that element's parent: CSS counter scope also
    /// covers following siblings inside the same parent.
    owner: NodeSlot,
}

fn check_stack() -> Result<(), LayoutTreeError> {
    if ae_base::stack::exhausted() {
        return Err(LayoutTreeError::Unsupported {
            property: "layout".to_owned(),
            value: "nesting depth exceeded stack budget".to_owned(),
        });
    }
    Ok(())
}

impl Builder<'_> {
    /// Cascaded style for `slot`, or [`LayoutTreeError::MissingStyle`].
    fn style(&self, slot: NodeSlot) -> Result<Arc<ComputedStyle>, LayoutTreeError> {
        self.styles
            .style(slot)
            .cloned()
            .ok_or(LayoutTreeError::MissingStyle(slot))
    }

    fn fallback_element(
        &mut self,
        name: String,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
        err: LayoutTreeError,
    ) -> Result<OwnedElement, LayoutTreeError> {
        if !self.tolerant {
            return Err(err);
        }
        self.unsupported = self.unsupported.saturating_add(1);
        Ok(OwnedElement {
            name,
            style,
            node: slot,
            first_line: None,
            marker: None,
            ran_in: false,
            children: Vec::new(),
        })
    }

    /// Builds one element box and its children.
    fn element(
        &mut self,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        if let Err(err) = check_stack() {
            return self.fallback_element(String::new(), slot, style, err);
        }
        let name = self.document.element_local_name(slot)?.to_owned();
        let html = is_html_element(self.document, slot)?;
        self.apply_counter_actions(slot, &style)?;
        // CSS Generated Content 3 §1: a `url()` replacement image replaces a
        // non-replaced element's contents. The replaced-element branches below
        // keep their own contents, which `content` does not generate.
        if replaces_contents(&style)
            && html
            && style.replacement_url().is_some()
            && let Some(replaced) = self.replaced_image(slot, &style)
        {
            return Ok(replaced);
        }
        if html && name == "img" {
            if let Some(replaced) = self.replaced_image(slot, &style) {
                return Ok(replaced);
            }
            // An image whose bytes are absent (not loaded yet, undecodable, or
            // no source at all) never aborts the page: it projects the
            // alternative presentation instead (WHATWG HTML §4.8.4.3.4 and
            // §15.5.1.1). Explicit CSS sizes still apply.
            return self.unloaded_image(slot, &style);
        }
        if name == "svg"
            && self.document.element_namespace_uri(slot)? == Some(super::SVG_NAMESPACE_URI)
        {
            return self.replaced_svg(slot, &style);
        }
        if html && name == "canvas" {
            return self.replaced_canvas(slot, &style);
        }
        if html
            && matches!(name.as_str(), "input" | "textarea")
            && let Some(display) = self.document.control_display(slot)?
        {
            return self.control(slot, &name, &style, display);
        }
        if html && name == "select" {
            return self.select_control(slot, style);
        }
        if html
            && matches!(name.as_str(), "iframe" | "object" | "video")
            && let Some(&(width, height)) = self.images.get(&slot)
        {
            let width = canvas_bitmap_px(self.document, slot, "width", f64::from(width))?;
            let height = canvas_bitmap_px(self.document, slot, "height", f64::from(height))?;
            return Ok(atomic_replaced(&name, slot, &style, width, height));
        }
        if html && matches!(name.as_str(), "iframe" | "embed" | "video") {
            // A nested browsing context or `<video>` without a decoded frame
            // occupies its UA-default replaced box (CSS 2.2 §10.3.2 & WHATWG
            // HTML §4.8.9 / §15.5.4: 300x150), sized by its `width`/`height`
            // attributes when present.
            return self.unloaded_frame(slot, &name, &style);
        }
        if html
            && name == "object"
            && self.document.first_child(slot)?.is_none()
            && self.images.get(&slot).is_none()
        {
            return self.unloaded_frame(slot, &name, &style);
        }
        if html && name == "audio" {
            // Spec: WHATWG HTML §4.8.10.14 & §15.3.2: `<audio controls>` lays
            // out as an atomic replaced control box (`audio:not([controls])` is
            // already excluded by `generates_no_box`).
            return Ok(atomic_replaced(
                &name,
                slot,
                &style,
                AUDIO_CONTROLS_WIDTH,
                AUDIO_CONTROLS_HEIGHT,
            ));
        }
        if html && name == "wbr" {
            // Spec: WHATWG HTML §4.5.28 and §15.3.2 (`wbr { content: '\200B'; }`):
            // represent a soft line-break opportunity as U+200B ZERO WIDTH SPACE.
            return Ok(self.generated_element(slot, name, style, "\u{200B}".to_owned()));
        }
        if html && let Err(err) = reject_unsupported_element(&name) {
            return self.fallback_element(name, slot, style, err);
        }
        // CSS Generated Content 3 §2: on a non-replaced element a textual
        // `content` value replaces the element's contents with the generated
        // text. A non-textual form (`url()` that did not decode, `attr()`,
        // `image-set()`) keeps the element's own contents instead of refusing
        // the document.
        if replaces_contents(&style)
            && let Some(text) = self.generated_text(&style)
        {
            return Ok(self.generated_element(slot, name, style, text));
        }
        let children = self.children(slot)?;
        self.close_counter_scopes_owned_by(slot);
        let mut element = OwnedElement {
            name,
            style,
            node: slot,
            first_line: self.styles.first_line(slot).cloned(),
            marker: self.styles.other_pseudo(slot, "::marker").cloned(),
            ran_in: false,
            children,
        };
        if html && element.name == "fieldset" {
            self.fieldset_boxes(&mut element)?;
        }
        if html && element.name == "button" {
            // WHATWG HTML §15.5.2. Buttons form block containers even
            // when their outside display is inline. Keep the label boxes.
            adjust_atomic_display(Arc::make_mut(&mut element.style));
        }
        if let Some(first_letter) = self.styles.first_letter(slot)
            && is_block_container_display(&element.style)
        {
            apply_first_letter(&mut element.children, slot, &element.style, first_letter);
        }
        table_boxes::normalize(&mut element);
        wrap_flex_grid_text(&mut element);
        Ok(element)
    }

    /// Builds a non-replaced element whose `content` replaces its contents.
    ///
    /// Spec: CSS Generated Content 3 §2. The generated text is the element's
    /// only child; `content: ""` leaves it with none, which is the empty box it
    /// lays out. Table and flex/grid fixups still run because the element's own
    /// display applies to the replacement boxes.
    fn generated_element(
        &mut self,
        slot: NodeSlot,
        name: String,
        style: Arc<ComputedStyle>,
        text: String,
    ) -> OwnedElement {
        let mut children = Vec::new();
        push_generated_run(slot, text, &mut children);
        self.close_counter_scopes_owned_by(slot);
        let mut element = OwnedElement {
            name,
            style,
            node: slot,
            first_line: self.styles.first_line(slot).cloned(),
            marker: self.styles.other_pseudo(slot, "::marker").cloned(),
            ran_in: false,
            children,
        };
        table_boxes::normalize(&mut element);
        wrap_flex_grid_text(&mut element);
        element
    }

    /// WHATWG HTML §15.3.12. Select the first eligible legend *box*
    /// after slot and contents projection. DOM order stays unchanged.
    fn fieldset_boxes(&self, fieldset: &mut OwnedElement) -> Result<(), LayoutTreeError> {
        let mut children = std::mem::take(&mut fieldset.children);
        for (index, child) in children.iter().enumerate() {
            let OwnedNode::Element(candidate) = child else {
                continue;
            };
            if candidate.name == "legend"
                && is_html_element(self.document, candidate.node)?
                && !matches!(candidate.style.get("float"),Some(PropertyValue::Keyword(value)) if value!="none")
                && !matches!(candidate.style.get("position"),Some(PropertyValue::Keyword(value)) if matches!(value.as_str(),"absolute"|"fixed"))
            {
                fieldset.children.push(children.remove(index));
                break;
            }
        }
        let display = match fieldset.style.get("display") {
            Some(PropertyValue::Keyword(keyword)) => keyword.as_str(),
            _ => "block",
        };
        let outer = if display.starts_with("inline") {
            "inline-block"
        } else {
            "flow-root"
        };
        let inner = match display {
            "flex" | "inline-flex" => "flex",
            "grid" | "inline-grid" => "grid",
            _ => "flow-root",
        };
        let mut style = anonymous_style(&fieldset.style, inner);
        let inner_style = Arc::make_mut(&mut style);
        for (name, value) in &fieldset.style.properties {
            if name.starts_with("grid-")
                || name.starts_with("column-")
                || matches!(
                    name,
                    "flex-direction"
                        | "flex-wrap"
                        | "align-content"
                        | "align-items"
                        | "justify-content"
                        | "justify-items"
                        | "row-gap"
                        | "gap"
                        | "overflow-x"
                        | "overflow-y"
                )
            {
                inner_style.properties.insert(name, value.clone());
            }
        }
        // Anonymous boxes have no DOM slot. Retain the fieldset's text style
        // independently from the box for unwrapped character data.
        for child in &mut children {
            if let OwnedNode::Text(text) = child
                && text.inline.is_none()
            {
                text.inline = Some((fieldset.node, anonymous_style(&fieldset.style, "inline")));
            }
        }
        Arc::make_mut(&mut fieldset.style)
            .properties
            .insert("display", PropertyValue::Keyword(outer.into()));
        let mut content = OwnedElement {
            name: String::new(),
            node: fieldset.node,
            style,
            first_line: None,
            marker: None,
            ran_in: false,
            children,
        };
        table_boxes::normalize(&mut content);
        wrap_flex_grid_text(&mut content);
        fieldset.children.push(OwnedNode::Anonymous(content));
        Ok(())
    }

    /// Samples SMIL overrides once on the first `<svg>`, then projects every
    /// root against that shared snapshot.
    ///
    /// Spec: SVG 2 §5.1, §8.12 and CSS Images 3 §4.3.1. A presentation
    /// attribute supplies a size only where CSS leaves the axis automatic.
    fn replaced_svg(
        &mut self,
        slot: NodeSlot,
        style: &Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        if self.smil.is_none() {
            let smil = super::svg::smil::sample(self.document, self.document.smil_time_ms())?;
            self.smil = Some(smil);
        }
        let Some(smil) = self.smil.as_ref() else {
            return Err(LayoutTreeError::Dom(DomError::InvalidState));
        };
        self.project_svg(slot, style, smil)
    }

    fn project_svg(
        &self,
        slot: NodeSlot,
        style: &Arc<ComputedStyle>,
        smil: &super::svg::smil::SmilOverrides,
    ) -> Result<OwnedElement, LayoutTreeError> {
        use ae_layout::{SvgLength, SvgSizing, ViewBox};
        let attrs = super::svg::geometry_attributes(self.document, slot, smil)?;
        let sizing = SvgSizing::from_attributes(&attrs)?;
        let ratio = attrs
            .iter()
            .find(|(key, _)| *key == "viewBox")
            .and_then(|(_, value)| ViewBox::parse(value))
            .and_then(ViewBox::ratio);
        let intrinsic = sizing.used_size(&ConstraintSpace::horizontal(300.0), ratio);
        let mut viewport = atomic_replaced("svg", slot, style, intrinsic.width, intrinsic.height);
        // Spec: SVG 2 §8.12 & CSS Sizing 4 §5.1. Preserve the `viewBox`
        // intrinsic aspect ratio when CSS leaves `aspect-ratio` automatic so
        // responsive percentage-sized SVGs (e.g. `width="100%" height="100%"`
        // inside a definite width and indefinite height container) transfer
        // through the ratio instead of collapsing to 0px.
        if let Some(r) = ratio
            && r.is_finite()
            && r > 0.0
            && is_auto_size(style.get("aspect-ratio"))
        {
            Arc::make_mut(&mut viewport.style)
                .properties
                .insert("aspect-ratio", PropertyValue::Number(r));
        }
        for (axis, size) in [("width", sizing.width), ("height", sizing.height)] {
            if let SvgLength::Percent(fraction) = size
                && is_auto_size(style.get(axis))
            {
                Arc::make_mut(&mut viewport.style).properties.insert(
                    axis,
                    PropertyValue::LengthPercentage(LengthPercentage::Percentage(fraction * 100.0)),
                );
            }
        }
        Ok(viewport)
    }

    /// Projects a decoded `img` or CSS Content 3 §1 replacement image.
    ///
    /// Spec: WHATWG HTML §4.8.4 (`img` is a replaced element), CSS 2.2 §9.2.1
    /// (atomic inline-level boxes). The intrinsic size comes from the decoded
    /// pixels the host pre-loaded; cascaded definite sizes win over it, and a
    /// single definite axis keeps the intrinsic size on the other axis
    /// (aspect-ratio preservation for one-sided constraints is layout's own
    /// constraint layer and stays out of this projection). An `img` without a
    /// decoded resource keeps the typed refusal (`None` here, `Unsupported`
    /// from the caller).
    fn replaced_image(&self, slot: NodeSlot, style: &Arc<ComputedStyle>) -> Option<OwnedElement> {
        let &(width, height) = self.images.get(&slot)?;
        Some(atomic_replaced(
            "img",
            slot,
            style,
            f64::from(width),
            f64::from(height),
        ))
    }

    /// Projects an `img` with no decoded bitmap.
    ///
    /// Spec: WHATWG HTML §4.8.4.3.4 ("updating the image data": the broken
    /// image state), §4.8.4.4 (`alt` is the alternative text), and §15.5.1.1
    /// (a UA paints alternative text in the image's box). The box uses the
    /// element's `width`/`height` attributes when present; otherwise alt text
    /// sizes it, and an image with neither alt nor dimensions keeps a small
    /// placeholder box. A source-less, alt-less `img` stays 0x0, the spacer
    /// case the previous projection handled.
    fn unloaded_image(
        &self,
        slot: NodeSlot,
        style: &Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        let has_source = self
            .document
            .attribute(slot, "src")?
            .is_some_and(|src| !src.trim().is_empty())
            || self.document.attribute(slot, "srcset")?.is_some();
        let alt = self
            .document
            .attribute(slot, "alt")?
            .unwrap_or_default()
            .trim()
            .to_owned();
        if !has_source && alt.is_empty() {
            return Ok(atomic_replaced("img", slot, style, 0.0, 0.0));
        }
        let width = self
            .document
            .attribute(slot, "width")?
            .and_then(super::replaced::parse_dimension_attribute);
        let height = self
            .document
            .attribute(slot, "height")?
            .and_then(super::replaced::parse_dimension_attribute);
        let mut owned = (**style).clone();
        adjust_atomic_display(&mut owned);
        for (axis, attribute) in [("width", width), ("height", height)] {
            if let Some(extent) = attribute
                && is_auto_size(owned.properties.get(axis))
            {
                owned.properties.insert(
                    axis,
                    PropertyValue::LengthPercentage(LengthPercentage::Length(
                        extent,
                        LengthUnit::Px,
                    )),
                );
            }
        }
        if width.is_none() && alt.is_empty() && is_auto_size(owned.properties.get("width")) {
            owned.properties.insert(
                "width",
                PropertyValue::LengthPercentage(LengthPercentage::Length(16.0, LengthUnit::Px)),
            );
        }
        if height.is_none() && alt.is_empty() && is_auto_size(owned.properties.get("height")) {
            owned.properties.insert(
                "height",
                PropertyValue::LengthPercentage(LengthPercentage::Length(16.0, LengthUnit::Px)),
            );
        }
        let children = if alt.is_empty() {
            Vec::new()
        } else {
            vec![OwnedNode::Text(OwnedText {
                node: slot,
                data: alt,
                inline: None,
            })]
        };
        Ok(OwnedElement {
            name: "img".to_owned(),
            node: slot,
            style: Arc::new(owned),
            first_line: None,
            marker: None,
            ran_in: false,
            children,
        })
    }

    /// Projects an `iframe`, `embed`, or childless `object` with no bitmap.
    ///
    /// Spec: CSS 2.2 §10.3.2 (a replaced element without an intrinsic size
    /// uses 300x150), WHATWG HTML §4.8.5/§4.8.7 (the `width`/`height` content
    /// attributes are dimension attributes), and §15.5.1.1 (the UA draws the
    /// frame's box). The frame's own browsing context paints once its bitmap
    /// is available through `images`.
    fn unloaded_frame(
        &self,
        slot: NodeSlot,
        name: &str,
        style: &Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        let width = self
            .document
            .attribute(slot, "width")?
            .and_then(super::replaced::parse_dimension_attribute)
            .unwrap_or(300.0);
        let height = self
            .document
            .attribute(slot, "height")?
            .and_then(super::replaced::parse_dimension_attribute)
            .unwrap_or(150.0);
        Ok(atomic_replaced(name, slot, style, width, height))
    }

    /// Projects an HTML `canvas` as an atomic replaced box at its bitmap size.
    ///
    /// Spec: WHATWG HTML, the `canvas` element. The `width` and `height` content
    /// attributes are the bitmap dimensions when they are non-negative integers;
    /// a missing or invalid attribute uses 300 and 150. That bitmap is the
    /// intrinsic size. Fallback content is not rendered.
    fn replaced_canvas(
        &self,
        slot: NodeSlot,
        style: &Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        let width = canvas_bitmap_px(self.document, slot, "width", CANVAS_INTRINSIC_WIDTH)?;
        let height = canvas_bitmap_px(self.document, slot, "height", CANVAS_INTRINSIC_HEIGHT)?;
        Ok(atomic_replaced("canvas", slot, style, width, height))
    }

    /// Projects an HTML `<select>` control.
    ///
    /// Spec: WHATWG HTML §15.5.14 (the `select` element). Direct text nodes
    /// inside `<select>` are not rendered; only non-`display: none` `<option>`
    /// Builds a `<select>` element matching HTML §4.10.7 / §15.5.12: listboxes
    /// (`multiple` or `size > 1`) lay out all `<option>` and `<optgroup>`
    /// children, while single-line drop-downs display only the selected option.
    fn select_control(
        &mut self,
        slot: NodeSlot,
        mut style: Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        adjust_atomic_display(Arc::make_mut(&mut style));
        let is_listbox = self.document.attribute(slot, "multiple")?.is_some()
            || self
                .document
                .attribute(slot, "size")?
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some_and(|n| n > 1);
        let mut children = Vec::new();
        if is_listbox {
            self.append_select_children(slot, &mut children)?;
        } else if let Some(&selected) = self.document.selected_options(slot)?.first() {
            let child_style = self.style(selected)?;
            if generates_no_box(self.document, selected, &child_style)? {
                self.hidden = self.hidden.saturating_add(1);
            } else {
                children.push(OwnedNode::Element(self.element(selected, child_style)?));
            }
        }
        Ok(OwnedElement {
            name: "select".to_owned(),
            style,
            node: slot,
            first_line: None,
            marker: None,
            ran_in: false,
            children,
        })
    }

    fn append_select_children(
        &mut self,
        parent: NodeSlot,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        if let Err(err) = check_stack() {
            if self.tolerant {
                self.unsupported = self.unsupported.saturating_add(1);
                return Ok(());
            }
            return Err(err);
        }
        let mut cursor = self.document.first_child(parent)?;
        while let Some(child) = cursor {
            if self.document.node_type(child)? == 1 && is_html_element(self.document, child)? {
                let tag = self.document.element_local_name(child)?;
                if matches!(tag, "option" | "optgroup") {
                    let child_style = self.style(child)?;
                    if generates_no_box(self.document, child, &child_style)? {
                        self.hidden = self.hidden.saturating_add(1);
                    } else if matches!(
                        child_style.get("display"),
                        Some(PropertyValue::Keyword(v)) if v == "contents"
                    ) {
                        if tag == "optgroup" {
                            self.append_select_children(child, children)?;
                        }
                    } else if tag == "optgroup" {
                        let mut group_children = Vec::new();
                        self.append_select_children(child, &mut group_children)?;
                        children.push(OwnedNode::Element(OwnedElement {
                            name: "optgroup".to_owned(),
                            style: child_style,
                            node: child,
                            first_line: None,
                            marker: None,
                            ran_in: false,
                            children: group_children,
                        }));
                    } else {
                        children.push(OwnedNode::Element(self.element(child, child_style)?));
                    }
                }
            }
            cursor = self.document.next_sibling(child)?;
        }
        Ok(())
    }

    /// Builds every rendered child of `parent`, coalescing adjacent text nodes.
    fn children(&mut self, parent: NodeSlot) -> Result<Vec<OwnedNode>, LayoutTreeError> {
        let mut children = Vec::new();
        self.append_children(parent, None, &mut children)?;
        Ok(children)
    }

    /// Spec: CSS Scoping §4. Hosts project the shadow tree. Slots project
    /// their assigned nodes or fallback content, without reparenting the DOM.
    fn append_children(
        &mut self,
        parent: NodeSlot,
        contents_style: Option<&ComputedStyle>,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        self.push_generated(parent, true, children);
        let text_parent = contents_style.map(|style| (parent, style));
        let assigned = self.styles.assigned_nodes(parent);
        if let Some(style) = self
            .styles
            .pseudo_style(parent, ae_style::computed::BoxPseudo::DetailsContent)
        {
            self.append_details_children(parent, style, children)?;
        } else if assigned.is_empty() {
            let container = self
                .document
                .shadow_root_for_rendering(parent)?
                .unwrap_or(parent);
            let mut cursor = self.document.first_child(container)?;
            while let Some(slot) = cursor {
                self.child(slot, text_parent, children)?;
                cursor = self.document.next_sibling(slot)?;
            }
        } else {
            for &slot in assigned {
                self.child(slot, text_parent, children)?;
            }
        }
        self.push_generated(parent, false, children);
        Ok(())
    }

    /// Spec: WHATWG HTML §4.11.1 and CSS Pseudo-Elements 4 §4. The
    /// first summary labels the disclosure and stays outside the content
    /// box. Only an open disclosure shows its remaining children.
    fn append_details_children(
        &mut self,
        parent: NodeSlot,
        style: &Arc<ComputedStyle>,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        let summary = self.document.details_summary(parent)?;
        if let Some(node) = summary {
            self.child(node, None, children)?;
        } else {
            // Spec: WHATWG HTML §4.11.1 and §15.3.13 — when a `<details>` element has no
            // direct `<summary>` child, the user agent provides its own default summary
            // legend ("Details"), inheriting directly from `<details>`.
            let details_style = self.style(parent)?;
            children.push(OwnedNode::Anonymous(OwnedElement {
                name: "summary".to_owned(),
                style: anonymous_style(&details_style, "block"),
                node: parent,
                first_line: None,
                marker: None,
                ran_in: false,
                children: vec![OwnedNode::Text(OwnedText {
                    node: parent,
                    data: "Details".to_owned(),
                    inline: Some((parent, anonymous_style(&details_style, "inline"))),
                })],
            }));
        }
        if matches!(style.get("display"), Some(PropertyValue::Keyword(display)) if display == "none")
        {
            return Ok(());
        }
        let boxless = matches!(style.get("display"), Some(PropertyValue::Keyword(value)) if value == "contents");
        let mut content = Vec::new();
        if let Some(before) = self.styles.content_before(parent) {
            self.push_generated_style(parent, before, true, &mut content);
        }
        // WHATWG HTML §4.11.1 hides a closed disclosure's contents with
        // `content-visibility: hidden`, not `display: none`: the
        // `::details-content` box itself still exists, so its explicit sizing,
        // padding, and borders contribute while its children are skipped.
        if self.document.details_open(parent)? {
            let mut cursor = self.document.first_child(parent)?;
            while let Some(node) = cursor {
                if Some(node) != summary {
                    self.child(
                        node,
                        boxless.then_some((parent, style.as_ref())),
                        &mut content,
                    )?;
                }
                cursor = self.document.next_sibling(node)?;
            }
        }
        if let Some(after) = self.styles.content_after(parent) {
            self.push_generated_style(parent, after, false, &mut content);
        }
        if boxless {
            children.extend(content);
            return Ok(());
        }
        children.push(OwnedNode::Element(OwnedElement {
            name: "details-content".to_owned(),
            style: Arc::clone(style),
            node: parent,
            first_line: None,
            marker: None,
            ran_in: false,
            children: content,
        }));
        Ok(())
    }

    /// Inserts a `::before` or `::after` box when its `content` is a string.
    ///
    /// Spec: CSS Generated Content 3 §1. The box inherits through the pseudo's
    /// computed style and uses the originating element's slot. Non-string values
    /// such as `open-quote` produce no box.
    fn push_generated(&mut self, parent: NodeSlot, before: bool, children: &mut Vec<OwnedNode>) {
        let style = if before {
            self.styles.before(parent)
        } else {
            self.styles.after(parent)
        };
        if let Some(style) = style {
            self.push_generated_style(parent, style, before, children);
        }
    }

    /// Inserts one generated-content box with an already resolved pseudo style.
    ///
    /// Spec: CSS Lists and Counters Level 3 §5.2 (`counter-reset`,
    /// `counter-set`, and `counter-increment` on `::before`/`::after` take
    /// effect before `content` evaluates `counter()` / `counters()`).
    fn push_generated_style(
        &mut self,
        parent: NodeSlot,
        style: &Arc<ComputedStyle>,
        before: bool,
        children: &mut Vec<OwnedNode>,
    ) {
        if is_display_none(style) || !matches!(style.get("content"), Some(PropertyValue::Tokens(_)))
        {
            return;
        }
        self.apply_counter_actions_with_owner(parent, style);
        let Some(text) = self.generated_text(style) else {
            return;
        };
        // CSS Display §2.5. A boxless pseudo still contributes a styled
        // text run. Preserve its identity for paint, but omit box decoration.
        if matches!(style.get("display"), Some(PropertyValue::Keyword(value)) if value == "contents")
        {
            if !text.is_empty() {
                let mut inline = anonymous_style(style, "inline");
                let inline_mut = Arc::make_mut(&mut inline);
                inline_mut.box_pseudo = style.box_pseudo;
                inline_mut.text_box = ae_style::computed::TextBoxOrigin::BoxlessContents;
                children.push(OwnedNode::Text(OwnedText {
                    node: parent,
                    data: text,
                    inline: Some((parent, inline)),
                }));
            }
            return;
        }
        let mut generated_children = Vec::new();
        if !text.is_empty() {
            generated_children.push(OwnedNode::Text(OwnedText {
                node: parent,
                data: text,
                inline: None,
            }));
        }
        children.push(OwnedNode::Element(OwnedElement {
            name: if before {
                "before".to_owned()
            } else {
                "after".to_owned()
            },
            style: Arc::clone(style),
            node: parent,
            first_line: None,
            marker: None,
            ran_in: false,
            children: generated_children,
        }));
    }

    /// Applies the element's counter reset/set/increment declarations.
    ///
    /// Spec: CSS 2.2 §12.4. Resets are processed first, then sets, then
    /// increments. A created counter is owned by the element's parent scope so
    /// it remains visible to following siblings, as counter scope requires.
    fn apply_counter_actions(
        &mut self,
        slot: NodeSlot,
        style: &ComputedStyle,
    ) -> Result<(), LayoutTreeError> {
        let owner = self
            .document
            .parent(slot)?
            .unwrap_or_else(|| self.document.root());
        self.apply_counter_actions_with_owner(owner, style);
        Ok(())
    }

    fn apply_counter_actions_with_owner(&mut self, owner: NodeSlot, style: &ComputedStyle) {
        for (property, default, operation) in [
            ("counter-reset", 0, CounterOperation::Reset),
            ("counter-set", 0, CounterOperation::Set),
            ("counter-increment", 1, CounterOperation::Increment),
        ] {
            for (name, value) in counter_actions(style, property, default) {
                match operation {
                    CounterOperation::Reset => {
                        self.counters
                            .entry(name)
                            .or_default()
                            .push(CounterScope { value, owner });
                    }
                    CounterOperation::Set | CounterOperation::Increment => {
                        let scopes = self.counters.entry(name).or_default();
                        if scopes.is_empty() {
                            scopes.push(CounterScope { value: 0, owner });
                        }
                        let Some(scope) = scopes.last_mut() else {
                            continue;
                        };
                        scope.value = match operation {
                            CounterOperation::Set => value,
                            CounterOperation::Increment => scope.value.saturating_add(value),
                            CounterOperation::Reset => scope.value,
                        };
                    }
                }
            }
        }
    }

    /// Ends scopes created by direct children of `slot`.
    fn close_counter_scopes_owned_by(&mut self, slot: NodeSlot) {
        for scopes in self.counters.values_mut() {
            scopes.retain(|scope| scope.owner != slot);
        }
        self.counters.retain(|_, scopes| !scopes.is_empty());
    }

    /// Evaluates a textual generated-content value at this document-order position.
    ///
    /// Unsupported non-text components still produce no box rather than a
    /// partial string. `counter()` names outside every scope represent zero.
    fn generated_text(&mut self, style: &ComputedStyle) -> Option<String> {
        let Some(PropertyValue::Tokens(tokens)) = style.get("content") else {
            return None;
        };
        let mut output = String::new();
        let mut saw_text = false;
        for token in tokens {
            match token {
                ComponentValue::PreservedToken(Token::Whitespace) => {}
                ComponentValue::PreservedToken(Token::String(text)) => {
                    output.push_str(text);
                    saw_text = true;
                }
                ComponentValue::PreservedToken(Token::Ident(ident)) => {
                    let quote = match ident.as_str() {
                        "open-quote" => QuoteUse::Open,
                        "close-quote" => QuoteUse::Close,
                        "no-open-quote" => QuoteUse::NoOpen,
                        "no-close-quote" => QuoteUse::NoClose,
                        _ => return None,
                    };
                    output.push_str(&self.quote_text(style, quote));
                    saw_text = true;
                }
                ComponentValue::Function { name, value } => {
                    let text = if name.eq_ignore_ascii_case("counter") {
                        self.counter_function_text(value, false)
                    } else if name.eq_ignore_ascii_case("counters") {
                        self.counter_function_text(value, true)
                    } else {
                        return None;
                    }?;
                    output.push_str(&text);
                    saw_text = true;
                }
                _ => return None,
            }
        }
        saw_text.then_some(output)
    }

    /// Resolves one generated-content quote keyword and updates quote depth.
    fn quote_text(&mut self, style: &ComputedStyle, quote: QuoteUse) -> String {
        match quote {
            QuoteUse::Open | QuoteUse::NoOpen => {
                let depth = self.quote_depth;
                self.quote_depth = self.quote_depth.saturating_add(1);
                if quote == QuoteUse::NoOpen {
                    return String::new();
                }
                quote_pairs(style)
                    .and_then(|pairs| pairs.get(depth).map(|pair| pair.0.clone()))
                    .unwrap_or_default()
            }
            QuoteUse::Close | QuoteUse::NoClose => {
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if quote == QuoteUse::NoClose {
                    return String::new();
                }
                quote_pairs(style)
                    .and_then(|pairs| pairs.get(self.quote_depth).map(|pair| pair.1.clone()))
                    .unwrap_or_default()
            }
        }
    }

    /// Evaluates `counter()` or `counters()` for the decimal counter style.
    fn counter_function_text(&self, values: &[ComponentValue], nested: bool) -> Option<String> {
        let significant: Vec<&ComponentValue> = values
            .iter()
            .filter(|value| !matches!(value, ComponentValue::PreservedToken(Token::Whitespace)))
            .collect();
        let Some(ComponentValue::PreservedToken(Token::Ident(name))) = significant.first() else {
            return None;
        };
        if nested {
            let Some(ComponentValue::PreservedToken(Token::Comma)) = significant.get(1) else {
                return None;
            };
            let Some(ComponentValue::PreservedToken(Token::String(separator))) = significant.get(2)
            else {
                return None;
            };
            let style_index = 3;
            if let Some(style) = significant.get(style_index)
                && !counter_style_is_decimal(style)
            {
                return None;
            }
            let scopes = self.counters.get(name)?;
            if scopes.is_empty() {
                return Some("0".to_owned());
            }
            return Some(
                scopes
                    .iter()
                    .map(|scope| scope.value.to_string())
                    .collect::<Vec<_>>()
                    .join(separator),
            );
        }
        if let Some(style) = significant.get(2)
            && !counter_style_is_decimal(style)
        {
            return None;
        }
        if significant.len() > 1
            && !matches!(
                significant.get(1),
                Some(ComponentValue::PreservedToken(Token::Comma))
            )
        {
            return None;
        }
        let value = self
            .counters
            .get(name)
            .and_then(|scopes| scopes.last())
            .map_or(0, |scope| scope.value);
        Some(value.to_string())
    }

    /// Appends `slot` to `children` when it generates a box, and skips it otherwise.
    fn child(
        &mut self,
        slot: NodeSlot,
        text_parent: Option<(NodeSlot, &ComputedStyle)>,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        match self.document.node_type(slot)? {
            1 => {
                let style = self.style(slot)?;
                if generates_no_box(self.document, slot, &style)? {
                    self.hidden = self.hidden.saturating_add(1);
                    return Ok(());
                }
                // CSS Display 3 §2.5. A contents element contributes its
                // children and generated content without a principal box.
                if matches!(style.get("display"), Some(PropertyValue::Keyword(value)) if value == "contents")
                {
                    // CSS Display 3 Appendix B.2. An outermost SVG is a
                    // replaced element. Its descendants cannot become HTML boxes.
                    if self.document.element_namespace_uri(slot)? == Some(super::SVG_NAMESPACE_URI)
                        && self.document.element_local_name(slot)? == "svg"
                    {
                        self.hidden += 1;
                        return Ok(());
                    }
                    // CSS Generated Content 3 §2. The contents element has no
                    // box of its own, so its replacement text is a boxless run
                    // styled by the element it replaced.
                    if replaces_contents(&style)
                        && let Some(text) = self.generated_text(&style)
                    {
                        push_boxless_run(slot, &style, text, children);
                        return Ok(());
                    }
                    return self.append_children(slot, Some(&style), children);
                }
                // Spec: WHATWG HTML §4.5.28 & §15.3.2 (`wbr` is an inline soft
                // wrap opportunity equivalent to U+200B ZERO WIDTH SPACE).
                if is_html_element(self.document, slot)?
                    && self.document.element_local_name(slot)? == "wbr"
                    && style
                        .get("display")
                        .is_none_or(|v| matches!(v, PropertyValue::Keyword(k) if k == "inline"))
                {
                    Self::push_text_data(slot, "\u{200B}", text_parent, children);
                    return Ok(());
                }
                children.push(OwnedNode::Element(self.element(slot, style)?));
            }
            3 => self.text(slot, text_parent, children)?,
            8 | 10 => {}
            other => {
                if self.tolerant {
                    self.unsupported = self.unsupported.saturating_add(1);
                } else {
                    return Err(unsupported("node-type", &other.to_string()));
                }
            }
        }
        Ok(())
    }

    /// Appends one DOM text node, merging only runs with the same flat-tree parent.
    ///
    /// Spec: WHATWG DOM §4.10 — the DOM keeps adjacent text nodes distinct after
    /// `splitText`. CSS Display 3 §2.5 and CSS 2.2 §9.2.2.1 preserve text
    /// inheritance even across a removed `display: contents` box.
    fn text(
        &self,
        slot: NodeSlot,
        text_parent: Option<(NodeSlot, &ComputedStyle)>,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
        let data = self.document.character_data(slot)?;
        Self::push_text_data(slot, data, text_parent, children);
        Ok(())
    }

    fn push_text_data(
        slot: NodeSlot,
        data: &str,
        text_parent: Option<(NodeSlot, &ComputedStyle)>,
        children: &mut Vec<OwnedNode>,
    ) {
        if data.is_empty() {
            return;
        }
        if let Some(OwnedNode::Text(run)) = children.last_mut()
            && run
                .inline
                .as_ref()
                .is_none_or(|(_, style)| style.box_pseudo.is_none())
            && run.inline.as_ref().map(|(node, _)| *node) == text_parent.map(|(node, _)| node)
        {
            run.data.push_str(data);
            return;
        }
        let inline = text_parent.map(|(node, style)| {
            let mut inline_style = anonymous_style(style, "inline");
            Arc::make_mut(&mut inline_style).text_box =
                ae_style::computed::TextBoxOrigin::BoxlessContents;
            (node, inline_style)
        });
        children.push(OwnedNode::Text(OwnedText {
            node: slot,
            data: data.to_owned(),
            inline,
        }));
    }
}

/// Inserts inside list markers after the whole box tree exists.
///
/// Spec: CSS Lists 3 §§3–4. An inside marker is the first inline-level box of
/// the list item's principal box, so it must participate in inline layout rather
/// than being positioned after layout like an outside marker. Ordinal assignment
/// follows the same source-order list counting as outside markers.
#[allow(clippy::too_many_lines)]
fn insert_inside_markers(root: &mut OwnedElement) {
    fn keyword<'a>(style: &'a ComputedStyle, property: &str) -> Option<&'a str> {
        match style.get(property) {
            Some(PropertyValue::Keyword(word)) => Some(word),
            _ => None,
        }
    }
    fn is_list(element: &OwnedElement) -> bool {
        matches!(element.name.as_str(), "ol" | "ul" | "menu")
    }
    fn is_list_item(style: &ComputedStyle) -> bool {
        matches!(
            keyword(style, "display"),
            Some("list-item" | "flow-root list-item")
        )
    }
    fn count_items(element: &OwnedElement) -> i32 {
        let mut count = 0_i32;
        let mut stack = vec![element];
        while let Some(current) = stack.pop() {
            for child in &current.children {
                let (OwnedNode::Element(child) | OwnedNode::Anonymous(child)) = child else {
                    continue;
                };
                if keyword(&child.style, "display") == Some("none") {
                    continue;
                }
                if is_list_item(&child.style) {
                    count = count.saturating_add(1);
                }
                if !is_list(child) {
                    stack.push(child);
                }
            }
        }
        count
    }
    fn make_marker(element: &OwnedElement, ordinal: i32) -> Option<OwnedElement> {
        if !is_list_item(&element.style)
            || keyword(&element.style, "list-style-position") != Some("inside")
        {
            return None;
        }
        let text = ComputedStyle::marker_text_with_pseudo(
            &element.style,
            element.marker.as_deref(),
            ordinal,
        )?;
        if text.is_empty() {
            return None;
        }
        let base = element.marker.as_ref().unwrap_or(&element.style);
        let mut style = (**base).clone();
        // The marker participates as an inline box regardless of the list item's
        // principal display. Its font, foreground, and content come from ::marker
        // when that pseudo-style exists.
        style
            .properties
            .insert("display", PropertyValue::Keyword("inline".to_owned()));
        style.box_pseudo = Some(ae_style::computed::BoxPseudo::Marker);
        Some(OwnedElement {
            name: "marker".to_owned(),
            style: Arc::new(style),
            node: element.node,
            first_line: None,
            marker: None,
            ran_in: false,
            children: vec![OwnedNode::Text(OwnedText {
                node: element.node,
                data: text,
                inline: None,
            })],
        })
    }
    struct Counter {
        next: i32,
        step: i32,
    }
    enum Target<'a> {
        Root(&'a mut OwnedElement),
        Element(OwnedElement),
        Anonymous(OwnedElement),
    }
    impl Target<'_> {
        fn get(&self) -> &OwnedElement {
            match self {
                Self::Root(elem) => elem,
                Self::Element(elem) | Self::Anonymous(elem) => elem,
            }
        }
        fn get_mut(&mut self) -> &mut OwnedElement {
            match self {
                Self::Root(elem) => elem,
                Self::Element(elem) | Self::Anonymous(elem) => elem,
            }
        }
    }
    struct VisitFrame<'a> {
        target: Target<'a>,
        remaining: std::vec::IntoIter<OwnedNode>,
        processed: Vec<OwnedNode>,
        item_ordinal: Option<i32>,
        pushed_scope: bool,
    }
    fn enter_frame<'a>(
        mut target: Target<'a>,
        scopes: &mut Vec<Counter>,
    ) -> Option<VisitFrame<'a>> {
        let element = target.get();
        if keyword(&element.style, "display") == Some("none") {
            return None;
        }
        let item_ordinal = if is_list_item(&element.style) {
            let scope = scopes.last_mut()?;
            let ordinal = if element.name == "li" {
                element.style.list_ordinal.unwrap_or(scope.next)
            } else {
                scope.next
            };
            scope.next = ordinal.saturating_add(scope.step);
            Some(ordinal)
        } else {
            None
        };
        let pushed_scope = if is_list(element) {
            let reversed = element.name == "ol" && element.style.reversed_list;
            scopes.push(Counter {
                next: element
                    .style
                    .list_ordinal
                    .unwrap_or_else(|| if reversed { count_items(element) } else { 1 }),
                step: if reversed { -1 } else { 1 },
            });
            true
        } else {
            false
        };
        let remaining = std::mem::take(&mut target.get_mut().children).into_iter();
        Some(VisitFrame {
            target,
            remaining,
            processed: Vec::new(),
            item_ordinal,
            pushed_scope,
        })
    }
    let mut scopes = vec![Counter { next: 1, step: 1 }];
    let Some(first) = enter_frame(Target::Root(root), &mut scopes) else {
        return;
    };
    let mut frames = vec![first];
    while let Some(mut frame) = frames.pop() {
        match frame.remaining.next() {
            Some(OwnedNode::Element(child)) => {
                if let Some(child_frame) = enter_frame(Target::Element(child), &mut scopes) {
                    frames.push(frame);
                    frames.push(child_frame);
                } else {
                    // Display:none element is skipped without pushing a frame.
                    frames.push(frame);
                }
            }
            Some(OwnedNode::Anonymous(child)) => {
                if let Some(child_frame) = enter_frame(Target::Anonymous(child), &mut scopes) {
                    frames.push(frame);
                    frames.push(child_frame);
                } else {
                    frames.push(frame);
                }
            }
            Some(text @ OwnedNode::Text(_)) => {
                frame.processed.push(text);
                frames.push(frame);
            }
            None => {
                frame.target.get_mut().children = frame.processed;
                if frame.pushed_scope {
                    scopes.pop();
                }
                if let Some(ordinal) = frame.item_ordinal
                    && let Some(marker) = make_marker(frame.target.get(), ordinal)
                {
                    frame
                        .target
                        .get_mut()
                        .children
                        .insert(0, OwnedNode::Element(marker));
                }
                match frame.target {
                    Target::Root(_) => break,
                    Target::Element(elem) => {
                        if let Some(parent) = frames.last_mut() {
                            parent.processed.push(OwnedNode::Element(elem));
                        }
                    }
                    Target::Anonymous(elem) => {
                        if let Some(parent) = frames.last_mut() {
                            parent.processed.push(OwnedNode::Anonymous(elem));
                        }
                    }
                }
            }
        }
    }
}

/// Applies the legacy `display: run-in` box-tree transformation.
///
/// Spec: CSS Display 3 §5. A run-in sequence moves ahead of the first
/// inline-level content of a following block box that continues its block
/// formatting context. The WPT run-in suite was written against the earlier
/// CSS basic-box model referenced by CSS 2.1 §9.2.3: under that model a
/// run-in containing an in-flow block-level descendant does not run in. The
/// transformation is deliberately done on this owned box tree rather than in
/// the cascade, because computed style still serializes `display: run-in`;
/// only the generated box changes sides of the block/inline boundary.
fn apply_run_in_layout(root: &mut OwnedElement) {
    block_run_ins_before_run_ins_recursive(root);
    prevent_contained_run_ins(root);
    reparent_run_in_sequences(root);
    finish_run_in_boxes(root);
}

fn display_of_style(style: &ComputedStyle) -> Option<&str> {
    match style.get("display") {
        Some(PropertyValue::Keyword(keyword)) => Some(keyword.as_str()),
        _ => None,
    }
}

fn is_run_in_display_value(display: &str) -> bool {
    display == "run-in" || display.strip_prefix("run-in ").is_some()
}

fn is_run_in_display(style: &ComputedStyle) -> bool {
    display_of_style(style).is_some_and(is_run_in_display_value)
}

fn is_floating(style: &ComputedStyle) -> bool {
    matches!(
        style.get("float"),
        Some(PropertyValue::Keyword(float)) if matches!(float.as_str(), "left" | "right")
    )
}

fn is_out_of_flow(style: &ComputedStyle) -> bool {
    let positioned = matches!(
        style.get("position"),
        Some(PropertyValue::Keyword(position)) if matches!(position.as_str(), "absolute" | "fixed")
    );
    positioned || is_floating(style)
}

/// Display values that are block-level in flow layout and therefore prevent
/// the legacy run-in behavior when they occur inside a flow run-in.
fn is_run_in_blocking_display(display: &str) -> bool {
    matches!(
        display,
        "block"
            | "list-item"
            | "flow-root"
            | "flow-root list-item"
            | "table"
            | "flex"
            | "grid"
            | "grid-lanes"
            | "block ruby"
            | "block math"
    )
}

/// Whether a flow run-in contains an in-flow block-level descendant.
///
/// Absolutely positioned and floating descendants do not participate in the
/// inline formatting context, so they do not inhibit running in. Table/ruby
/// internal boxes are layout-internal rather than block-level flow boxes;
/// their anonymous-table fixup happens independently.
fn contains_run_in_blocking_box(element: &OwnedElement) -> bool {
    let mut stack: Vec<&OwnedNode> = element.children.iter().rev().collect();
    while let Some(child) = stack.pop() {
        let (OwnedNode::Element(child) | OwnedNode::Anonymous(child)) = child else {
            continue;
        };
        if is_out_of_flow(&child.style) {
            continue;
        }
        let Some(display) = display_of_style(&child.style) else {
            continue;
        };
        if is_run_in_display(&child.style) || is_run_in_blocking_display(display) {
            return true;
        }
        if matches!(display, "inline" | "ruby") {
            for nested in child.children.iter().rev() {
                stack.push(nested);
            }
        }
    }
    false
}

fn set_display(style: &mut Arc<ComputedStyle>, display: &str) {
    Arc::make_mut(style)
        .properties
        .insert("display", PropertyValue::Keyword(display.to_owned()));
}

/// Converts a legacy flow run-in containing a block into its final block box.
/// Children are inspected before they are rewritten, so a nested run-in still
/// inhibits its ancestor even when the nested box itself later becomes inline.
fn prevent_contained_run_ins(root: &mut OwnedElement) {
    let mut stack = vec![root];
    while let Some(element) = stack.pop() {
        if display_of_style(&element.style) == Some("run-in")
            && !is_out_of_flow(&element.style)
            && contains_run_in_blocking_box(element)
        {
            set_display(&mut element.style, "block");
        }
        for child in element.children.iter_mut().rev() {
            if let OwnedNode::Element(child) | OwnedNode::Anonymous(child) = child {
                stack.push(child);
            }
        }
    }
}

fn preserves_white_space(style: &ComputedStyle) -> bool {
    matches!(
        style.get("white-space"),
        Some(PropertyValue::Keyword(value))
            if matches!(value.as_str(), "pre" | "pre-wrap" | "break-spaces")
    )
}

/// Collapsible separator white space is not a box and does not inhibit a
/// run-in. Preserved white space is inline-level content and does.
fn is_white_space_only(node: &OwnedNode, parent_style: &ComputedStyle) -> bool {
    match node {
        OwnedNode::Text(text) => {
            ae_layout::is_document_white_space(&text.data)
                && !preserves_white_space(
                    text.inline
                        .as_ref()
                        .map_or(parent_style, |(_, style)| style.as_ref()),
                )
        }
        OwnedNode::Element(_) | OwnedNode::Anonymous(_) => false,
    }
}

fn is_intervening_out_of_flow(node: &OwnedNode) -> bool {
    match node {
        OwnedNode::Element(element) | OwnedNode::Anonymous(element) => {
            is_out_of_flow(&element.style)
        }
        OwnedNode::Text(_) => false,
    }
}

fn is_intervening_float(node: &OwnedNode) -> bool {
    match node {
        OwnedNode::Element(element) | OwnedNode::Anonymous(element) => is_floating(&element.style),
        OwnedNode::Text(_) => false,
    }
}

/// Whether `style` continues its parent block formatting context instead of
/// establishing a new one. This projection implements the properties that can
/// appear in the run-in tests; unsupported values remain explicit elsewhere
/// in layout rather than being silently approximated here.
fn continues_block_formatting_context(style: &ComputedStyle) -> bool {
    let multicol = style.get("column-count").is_some_and(
        |value| !matches!(value, PropertyValue::Keyword(keyword) if keyword == "auto"),
    ) || style.get("column-width").is_some_and(
        |value| !matches!(value, PropertyValue::Keyword(keyword) if keyword == "auto"),
    );
    if multicol {
        return false;
    }
    let contained = match style.get("contain") {
        Some(PropertyValue::Keyword(value)) => value
            .split_whitespace()
            .any(|part| matches!(part, "strict" | "content" | "size" | "layout" | "paint")),
        Some(_) => true,
        None => false,
    };
    !contained
}

/// A target block must be an in-flow block box that does not establish a new
/// block formatting context (CSS Display 3 §5).
fn is_run_in_target(node: &OwnedNode) -> bool {
    let (OwnedNode::Element(element) | OwnedNode::Anonymous(element)) = node else {
        return false;
    };
    if is_out_of_flow(&element.style) {
        return false;
    }
    matches!(
        display_of_style(&element.style),
        Some("block" | "list-item")
    ) && continues_block_formatting_context(&element.style)
}

fn is_run_in_box(node: &OwnedNode) -> bool {
    match node {
        OwnedNode::Element(element) | OwnedNode::Anonymous(element) => {
            is_run_in_display(&element.style) && !is_out_of_flow(&element.style)
        }
        OwnedNode::Text(_) => false,
    }
}

/// Finds the movable boxes of the sequence beginning at `start`, the following
/// target candidate, and the floats jumped over on the way. White-space-only
/// text is ignored as a separator but is not moved: in the source block
/// formatting context it collapses away between block-level siblings, and
/// moving it would incorrectly add a space between the run-in and the target's
/// first text. Trailing out-of-flow boxes are likewise ignored as separators.
///
/// Floats are reported separately because they shorten line boxes: the run-in
/// sequence reaches the target past them, so they can no longer be positioned
/// ahead of the line the run-in now begins.
fn run_in_sequence_and_target(
    children: &[OwnedNode],
    start: usize,
    parent_style: &ComputedStyle,
) -> Option<(Vec<usize>, usize, Vec<usize>)> {
    if !is_run_in_box(&children[start]) {
        return None;
    }
    let indices = vec![start];
    let mut jumped_floats = Vec::new();
    let mut cursor = start + 1;
    while cursor < children.len() {
        let node = &children[cursor];
        if is_white_space_only(node, parent_style) {
            cursor += 1;
            continue;
        }
        if is_intervening_out_of_flow(node) {
            // The legacy WPT model only reparents the run-in box itself, so a
            // skipped abspos or fixed box keeps the static position it would
            // have had in the source flow.
            if is_intervening_float(node) {
                jumped_floats.push(cursor);
            }
            cursor += 1;
            continue;
        }
        // The legacy WPT model processes each run-in greedily: a following
        // run-in is itself the first in-flow blocker, never part of this
        // sequence. It is considered separately on a later pass.
        if is_run_in_box(node) {
            break;
        }
        break;
    }
    (cursor < children.len() && is_run_in_target(&children[cursor])).then_some((
        indices,
        cursor,
        jumped_floats,
    ))
}

fn clear_keyword(style: &ComputedStyle) -> &str {
    match style.get("clear") {
        Some(PropertyValue::Keyword(keyword)) => keyword.as_str(),
        _ => "none",
    }
}

fn merged_clear(first: &str, second: &str) -> String {
    if first == "none" {
        return second.to_owned();
    }
    if second == "none" || first == second || second == "both" {
        return if second == "both" { second } else { first }.to_owned();
    }
    if first == "both" {
        return first.to_owned();
    }
    "both".to_owned()
}

/// Legacy run-in clearance moves to the block the run-in joins. This is why a
/// clearing run-in can push the whole following block below a preceding float.
fn propagate_run_in_clear(target: &mut OwnedElement, run_in: &OwnedElement) {
    let incoming = clear_keyword(&run_in.style);
    if incoming == "none" {
        return;
    }
    let merged = merged_clear(clear_keyword(&target.style), incoming);
    Arc::make_mut(&mut target.style)
        .properties
        .insert("clear", PropertyValue::Keyword(merged));
}

fn marker_insertion_index(target: &OwnedElement) -> usize {
    target
        .children
        .iter()
        .take_while(|child| {
            matches!(child, OwnedNode::Element(element) | OwnedNode::Anonymous(element) if element.name == "marker")
        })
        .count()
}

/// Whether the target's first generated content box is itself a run-in.
///
/// The legacy WPT model keeps the incoming run-in inside the target but as a
/// block in this collision case: it is inside the target's border, while the
/// target's own run-in content starts on the next line.
fn target_begins_with_run_in(target: &OwnedElement) -> bool {
    target.children.iter().find_map(|child| {
        if is_white_space_only(child, &target.style) {
            return None;
        }
        Some(is_run_in_box(child))
    }) == Some(true)
}

/// Moves the first reparentable sequence in `children`. Repetition reaches a
/// fixed point without recursively borrowing the child vector being edited.
///
/// Spec: CSS 2.1 §9.5.1 rule 6 (`float`'s outer top may be no higher than a
/// line box an earlier element generated). A float that the sequence jumps
/// over sits in source order after the run-in, so once the run-in begins the
/// target's first line the float no longer precedes that line. The box tree
/// expresses this by carrying the jumped floats past the block the run-in
/// joined: layout then starts them where the source flow has moved to, and the
/// line holding the run-in keeps its full width. Floats alone are carried —
/// positioned boxes take no line space, so they keep their source position.
fn move_one_run_in_sequence(children: &mut Vec<OwnedNode>, parent_style: &ComputedStyle) -> bool {
    for start in 0..children.len() {
        let Some((indices, target_index, jumped_floats)) =
            run_in_sequence_and_target(children, start, parent_style)
        else {
            continue;
        };
        let mut moved = Vec::with_capacity(indices.len());
        for &index in indices.iter().rev() {
            moved.push(children.remove(index));
        }
        moved.reverse();
        let mut carried = Vec::with_capacity(jumped_floats.len());
        for (removed, &index) in jumped_floats.iter().enumerate() {
            carried.push(children.remove(index - indices.len() - removed));
        }
        let shifted_target = target_index - indices.len() - jumped_floats.len();
        let (OwnedNode::Element(target) | OwnedNode::Anonymous(target)) =
            &mut children[shifted_target]
        else {
            return false;
        };
        let insertion = marker_insertion_index(target);
        let collision = target_begins_with_run_in(target);
        for (offset, mut node) in moved.into_iter().enumerate() {
            if let OwnedNode::Element(run_in) | OwnedNode::Anonymous(run_in) = &mut node
                && is_run_in_display(&run_in.style)
            {
                propagate_run_in_clear(target, run_in);
                run_in.ran_in = true;
                if collision && offset == 0 {
                    set_display(&mut run_in.style, "block");
                }
            }
            target.children.insert(insertion + offset, node);
        }
        if !carried.is_empty() {
            children.splice((shifted_target + 1)..=shifted_target, carried);
        }
        return true;
    }
    false
}

/// A run-in followed by another run-in never catches up after that following
/// box moves. Its inhibition is part of the original sibling order, so mark it
/// before any reparenting pass mutates that order.
fn block_run_ins_before_run_ins(children: &mut [OwnedNode], parent_style: &ComputedStyle) {
    for start in 0..children.len() {
        if !is_run_in_box(&children[start]) {
            continue;
        }
        let mut cursor = start + 1;
        while cursor < children.len() {
            let node = &children[cursor];
            if is_white_space_only(node, parent_style) || is_intervening_out_of_flow(node) {
                cursor += 1;
                continue;
            }
            break;
        }
        if cursor < children.len() && is_run_in_box(&children[cursor]) {
            let (OwnedNode::Element(run_in) | OwnedNode::Anonymous(run_in)) = &mut children[start]
            else {
                continue;
            };
            set_display(&mut run_in.style, "block");
        }
    }
}

fn block_run_ins_before_run_ins_recursive(root: &mut OwnedElement) {
    let mut stack = vec![root];
    while let Some(element) = stack.pop() {
        block_run_ins_before_run_ins(&mut element.children, &element.style);
        for child in element.children.iter_mut().rev() {
            if let OwnedNode::Element(child) | OwnedNode::Anonymous(child) = child {
                stack.push(child);
            }
        }
    }
}

fn reparent_run_in_sequences(root: &mut OwnedElement) {
    let mut stack = vec![root];
    while let Some(element) = stack.pop() {
        while move_one_run_in_sequence(&mut element.children, &element.style) {}
        for child in element.children.iter_mut().rev() {
            if let OwnedNode::Element(child) | OwnedNode::Anonymous(child) = child {
                stack.push(child);
            }
        }
    }
}

/// Converts the surviving run-in display values into their used equivalents.
/// Reparented flow run-ins are inline; flow run-ins that stay in place use the
/// legacy block behavior asserted by the WPT run-in suite. Floating and
/// absolutely positioned boxes are blockified by CSS Display 3 §2.7 before
/// run-in layout, so they use the block-side equivalent.
fn finish_run_in_boxes(root: &mut OwnedElement) {
    let mut stack = vec![root];
    while let Some(element) = stack.pop() {
        if let Some(display) = display_of_style(&element.style).map(str::to_owned)
            && is_run_in_display(&element.style)
        {
            let ran_in = element.ran_in;
            let replacement = if is_out_of_flow(&element.style) {
                match display.as_str() {
                    "run-in"
                    | "run-in list-item"
                    | "run-in flow-root"
                    | "run-in flow-root list-item" => Some("block"),
                    "run-in table" => Some("table"),
                    "run-in flex" => Some("flex"),
                    "run-in grid" => Some("grid"),
                    "run-in grid-lanes" => Some("grid-lanes"),
                    "run-in ruby" => Some("block ruby"),
                    "run-in math" => Some("block math"),
                    _ => None,
                }
            } else {
                match display.as_str() {
                    "run-in" | "run-in list-item" => Some(if ran_in { "inline" } else { "block" }),
                    "run-in flow-root" | "run-in flow-root list-item" => Some("inline-block"),
                    "run-in table" => Some("inline-table"),
                    "run-in flex" => Some("inline-flex"),
                    "run-in grid" => Some("inline-grid"),
                    "run-in grid-lanes" => Some("inline grid-lanes"),
                    "run-in ruby" => Some("ruby"),
                    "run-in math" => Some("inline math"),
                    _ => None,
                }
            };
            if let Some(replacement) = replacement {
                set_display(&mut element.style, replacement);
            }
        }
        for child in element.children.iter_mut().rev() {
            if let OwnedNode::Element(child) | OwnedNode::Anonymous(child) = child {
                stack.push(child);
            }
        }
    }
}

/// Wraps contiguous text runs inside flex and grid containers in anonymous
/// block boxes. Spec: CSS Flexbox §4 and CSS Grid §6. Runs made solely
/// of document whitespace do not generate items, even across boxless parents.
///
/// Each in-flow child of a flex/grid container becomes a flex/grid item, and
/// a run of text becomes one anonymous block-level item that inherits from
/// the container. The wrapper carries a fresh style with only inherited
/// properties (plus `display: block`), so container margins and sizing never
/// leak onto the item. Its DOM slot is the container's.
fn wrap_flex_grid_text(element: &mut OwnedElement) {
    if !is_flex_or_grid_container(&element.style) {
        return;
    }
    if !element
        .children
        .iter()
        .any(|child| matches!(child, OwnedNode::Text(_)))
    {
        return;
    }
    let mut wrapped: Vec<OwnedNode> = Vec::with_capacity(element.children.len());
    let mut run: Vec<OwnedNode> = Vec::new();
    for child in std::mem::take(&mut element.children) {
        if matches!(child, OwnedNode::Text(_)) {
            run.push(child);
            continue;
        }
        append_text_item(element, &mut run, &mut wrapped);
        wrapped.push(child);
    }
    append_text_item(element, &mut run, &mut wrapped);
    element.children = wrapped;
}

/// Whether the computed `display` establishes a flex or grid formatting context.
fn is_flex_or_grid_container(style: &ComputedStyle) -> bool {
    matches!(
        style.get("display"),
        Some(PropertyValue::Keyword(keyword))
            if matches!(
                keyword.as_str(),
                "flex" | "inline-flex" | "grid" | "inline-grid"
            )
    )
}

/// One anonymous block item inheriting from its flex/grid container.
fn append_text_item(
    container: &OwnedElement,
    run: &mut Vec<OwnedNode>,
    items: &mut Vec<OwnedNode>,
) {
    if run.iter().all(|child| match child {
        OwnedNode::Text(text) => ae_layout::is_document_white_space(&text.data),
        OwnedNode::Element(_) | OwnedNode::Anonymous(_) => false,
    }) {
        run.clear();
        return;
    }
    items.push(OwnedNode::Anonymous(OwnedElement {
        name: String::new(),
        style: anonymous_style(&container.style, "block"),
        node: container.node,
        first_line: None,
        marker: None,
        ran_in: false,
        children: std::mem::take(run),
    }));
}

/// Spec: CSS 2.2 §9.2.1.1 and §9.2.2.1. Anonymous boxes inherit from
/// their parent and take initial values for non-inherited properties.
fn anonymous_style(container: &ComputedStyle, display: &str) -> Arc<ComputedStyle> {
    use ae_style::computed::is_inherited_property;
    let mut properties = ae_style::PropertyMap::default();
    properties.insert("display", PropertyValue::Keyword(display.to_owned()));
    for (name, value) in &container.properties {
        if is_inherited_property(name) {
            properties.insert(name, value.clone());
        }
    }
    Arc::new(ComputedStyle {
        properties,
        custom_properties: container.custom_properties.clone(),
        had_invalid_var: container.had_invalid_var,
        ..ComputedStyle::default()
    })
}

/// Whether `style`'s `display` establishes a block container eligible for `::first-letter`.
///
/// Spec: CSS Pseudo-Elements 4 §2.2 — `::first-letter` applies only to block containers,
/// never to `display: contents` or `display: inline`.
fn is_block_container_display(style: &ComputedStyle) -> bool {
    matches!(
        style.get("display"),
        Some(PropertyValue::Keyword(d))
            if matches!(
                d.as_str(),
                "block" | "flow-root" | "inline-block" | "list-item" | "table-cell" | "table-caption"
            )
    )
}

/// Splits the first typographic letter unit in `children` into a `::first-letter` box.
///
/// Spec: CSS Pseudo-Elements 4 §2.2 and §3.7 — `::first-letter` inherits from the
/// innermost inline (including `display: contents`) ancestor containing the first letter,
/// with only properties explicitly overridden on `::first-letter` taking precedence.
fn first_letter_text_replacement(
    text: &OwnedText,
    originating: NodeSlot,
    orig_style: &ComputedStyle,
    first_letter_style: &ComputedStyle,
) -> Option<Vec<OwnedNode>> {
    let (lead, letter, tail) = split_first_letter(&text.data)?;
    let mut fl_style = first_letter_style.clone();
    if let Some((_, text_parent_style)) = &text.inline {
        inherit_from_inline_ancestor(&mut fl_style, orig_style, text_parent_style);
    }
    let floated = matches!(
        fl_style.get("float"),
        Some(PropertyValue::Keyword(f)) if f == "left" || f == "right"
    );
    fl_style.properties.insert(
        "display",
        PropertyValue::Keyword(if floated { "block" } else { "inline" }.to_owned()),
    );
    fl_style.box_pseudo = Some(ae_style::computed::BoxPseudo::FirstLetter);
    let node_slot = text.node;
    let orig_inline = text.inline.clone();
    let mut out = Vec::new();
    if !lead.is_empty() {
        out.push(OwnedNode::Text(OwnedText {
            node: node_slot,
            data: lead.to_owned(),
            inline: orig_inline.clone(),
        }));
    }
    out.push(OwnedNode::Element(OwnedElement {
        name: "first-letter".to_owned(),
        style: Arc::new(fl_style),
        node: originating,
        first_line: None,
        marker: None,
        ran_in: false,
        children: vec![OwnedNode::Text(OwnedText {
            node: node_slot,
            data: letter.to_owned(),
            inline: None,
        })],
    }));
    if !tail.is_empty() {
        out.push(OwnedNode::Text(OwnedText {
            node: node_slot,
            data: tail.to_owned(),
            inline: orig_inline,
        }));
    }
    Some(out)
}

fn finish_first_letter_frame(
    frames: &mut Vec<FirstLetterFrame>,
    frame: FirstLetterFrame,
    found: bool,
    out_children: &mut Vec<OwnedNode>,
    returning: &mut Option<(bool, Vec<OwnedNode>)>,
) -> Option<bool> {
    if frame.parent_node.is_some() {
        let done_children = frame.children;
        frames.push(FirstLetterFrame {
            children: Vec::new(),
            ..frame
        });
        *returning = Some((found, done_children));
        None
    } else {
        *out_children = frame.children;
        Some(found)
    }
}

fn unwind_first_letter_frame(
    frames: &mut [FirstLetterFrame],
    mut frame: FirstLetterFrame,
    found: bool,
    returned_children: Vec<OwnedNode>,
    out_children: &mut Vec<OwnedNode>,
    returning: &mut Option<(bool, Vec<OwnedNode>)>,
) -> Option<bool> {
    if let Some((mut child_elem, is_anon)) = frame.parent_node.take() {
        child_elem.children = returned_children;
        let restored = if is_anon {
            OwnedNode::Anonymous(child_elem)
        } else {
            OwnedNode::Element(child_elem)
        };
        if let Some(parent_frame) = frames.last_mut() {
            let slot = parent_frame.index;
            parent_frame.children.insert(slot, restored);
            if found {
                *returning = Some((true, std::mem::take(&mut parent_frame.children)));
            } else {
                parent_frame.index = slot + 1;
            }
        }
        None
    } else {
        *out_children = returned_children;
        Some(found)
    }
}

struct FirstLetterFrame {
    children: Vec<OwnedNode>,
    index: usize,
    originating_style: Option<Arc<ComputedStyle>>,
    first_letter_style: Arc<ComputedStyle>,
    parent_node: Option<(OwnedElement, bool)>,
}

fn push_first_letter_child(
    frames: &mut Vec<FirstLetterFrame>,
    mut frame: FirstLetterFrame,
    idx: usize,
    is_anon: bool,
    originating_style: &ComputedStyle,
) {
    let removed = frame.children.remove(idx);
    let (OwnedNode::Element(mut child_elem) | OwnedNode::Anonymous(mut child_elem)) = removed
    else {
        return;
    };
    let child_children = std::mem::take(&mut child_elem.children);
    let (next_orig, next_fl) = if is_anon {
        (
            frame.originating_style.clone(),
            Arc::clone(&frame.first_letter_style),
        )
    } else {
        let orig_style = frame
            .originating_style
            .as_deref()
            .unwrap_or(originating_style);
        let mut nested_fl = (*frame.first_letter_style).clone();
        inherit_from_inline_ancestor(&mut nested_fl, orig_style, &child_elem.style);
        (Some(Arc::clone(&child_elem.style)), Arc::new(nested_fl))
    };
    frames.push(frame);
    frames.push(FirstLetterFrame {
        children: child_children,
        index: 0,
        originating_style: next_orig,
        first_letter_style: next_fl,
        parent_node: Some((child_elem, is_anon)),
    });
}

fn apply_first_letter(
    children: &mut Vec<OwnedNode>,
    originating: NodeSlot,
    originating_style: &ComputedStyle,
    first_letter_style: &Arc<ComputedStyle>,
) -> bool {
    let mut frames = vec![FirstLetterFrame {
        children: std::mem::take(children),
        index: 0,
        originating_style: None,
        first_letter_style: Arc::clone(first_letter_style),
        parent_node: None,
    }];
    let mut returning: Option<(bool, Vec<OwnedNode>)> = None;
    loop {
        let Some(mut frame) = frames.pop() else {
            break returning.is_some_and(|(found, _)| found);
        };
        if let Some((found, returned_children)) = returning.take() {
            if let Some(res) = unwind_first_letter_frame(
                &mut frames,
                frame,
                found,
                returned_children,
                children,
                &mut returning,
            ) {
                break res;
            }
            continue;
        }
        if frame.index >= frame.children.len() {
            if let Some(res) =
                finish_first_letter_frame(&mut frames, frame, false, children, &mut returning)
            {
                break res;
            }
            continue;
        }
        let idx = frame.index;
        let orig_style = frame
            .originating_style
            .as_deref()
            .unwrap_or(originating_style);
        let is_anon = match &frame.children[idx] {
            OwnedNode::Text(text) => {
                if let Some(replacement) = first_letter_text_replacement(
                    text,
                    originating,
                    orig_style,
                    &frame.first_letter_style,
                ) {
                    frame.children.splice(idx..=idx, replacement);
                    if let Some(res) = finish_first_letter_frame(
                        &mut frames,
                        frame,
                        true,
                        children,
                        &mut returning,
                    ) {
                        break res;
                    }
                } else {
                    frame.index += 1;
                    frames.push(frame);
                }
                continue;
            }
            OwnedNode::Element(nested) => {
                let is_inline = match nested.style.get("display") {
                    None => true,
                    Some(PropertyValue::Keyword(d)) => d == "inline",
                    _ => false,
                };
                if !is_inline {
                    if let Some(res) = finish_first_letter_frame(
                        &mut frames,
                        frame,
                        false,
                        children,
                        &mut returning,
                    ) {
                        break res;
                    }
                    continue;
                }
                false
            }
            OwnedNode::Anonymous(_) => true,
        };
        push_first_letter_child(&mut frames, frame, idx, is_anon, originating_style);
    }
}

fn inherit_from_inline_ancestor(
    fl_style: &mut ComputedStyle,
    originating_style: &ComputedStyle,
    ancestor_style: &ComputedStyle,
) {
    for (name, value) in &ancestor_style.properties {
        if ae_style::computed::is_inherited_property(name)
            && fl_style.properties.get(name) == originating_style.properties.get(name)
        {
            fl_style.properties.insert(name, value.clone());
        }
    }
}

/// Splits `text` into `(leading_whitespace, first_letter_unit, remainder)` per CSS Pseudo-Elements 4 §2.2.
fn split_first_letter(text: &str) -> Option<(&str, &str, &str)> {
    let lead_end = text
        .char_indices()
        .find(|&(_, ch)| !ch.is_ascii_whitespace())
        .map(|(idx, _)| idx)?;
    let rest = &text[lead_end..];
    let mut iter = rest.char_indices().peekable();
    let mut letter_end = 0;
    let mut saw_letter = false;
    while let Some(&(idx, ch)) = iter.peek() {
        if !saw_letter {
            iter.next();
            letter_end = idx + ch.len_utf8();
            if !ch.is_ascii_punctuation() {
                saw_letter = true;
            }
        } else if ch.is_ascii_punctuation() {
            iter.next();
            letter_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if letter_end == 0 {
        return None;
    }
    Some((&text[..lead_end], &rest[..letter_end], &rest[letter_end..]))
}

/// An atomic replaced box with no children.
///
/// Spec: CSS 2.2 §10.3.2 & §10.6.2 (replaced element intrinsic ratio).
/// When both `width` and `height` are `auto`, each takes its intrinsic size.
/// When only one axis is `auto` and the opposite axis is a definite `px` length
/// with a positive intrinsic aspect ratio, the `auto` axis scales
/// proportionally instead of snapping unscaled to its intrinsic pixel size.
fn atomic_replaced(
    name: &str,
    slot: NodeSlot,
    style: &Arc<ComputedStyle>,
    width: f64,
    height: f64,
) -> OwnedElement {
    let mut owned = (**style).clone();
    adjust_atomic_display(&mut owned);
    let width_val = owned.properties.get("width").cloned();
    let height_val = owned.properties.get("height").cloned();
    let width_auto = is_auto_size(width_val.as_ref());
    let height_auto = is_auto_size(height_val.as_ref());
    let has_ratio = width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0;
    if width_auto && height_auto {
        owned.properties.insert(
            "width",
            PropertyValue::LengthPercentage(LengthPercentage::Length(width, LengthUnit::Px)),
        );
        owned.properties.insert(
            "height",
            PropertyValue::LengthPercentage(LengthPercentage::Length(height, LengthUnit::Px)),
        );
    } else if width_auto {
        if has_ratio && let Some(h_px) = definite_px(height_val.as_ref()) {
            owned.properties.insert(
                "width",
                PropertyValue::LengthPercentage(LengthPercentage::Length(
                    (h_px * (width / height)).max(0.0),
                    LengthUnit::Px,
                )),
            );
        } else if has_ratio {
            // Spec: CSS 2.2 §10.3.2 & CSS Sizing 4 §5.1 — when the opposite
            // axis is non-`px` (e.g. `em`, `rem`, `%`), leave `width: auto`
            // and transfer the intrinsic ratio to layout instead of snapping
            // `width` to its unscaled intrinsic pixel size.
            if is_auto_size(owned.properties.get("aspect-ratio")) {
                owned
                    .properties
                    .insert("aspect-ratio", PropertyValue::Number(width / height));
            }
        } else {
            owned.properties.insert(
                "width",
                PropertyValue::LengthPercentage(LengthPercentage::Length(width, LengthUnit::Px)),
            );
        }
    } else if height_auto {
        if has_ratio && let Some(w_px) = definite_px(width_val.as_ref()) {
            owned.properties.insert(
                "height",
                PropertyValue::LengthPercentage(LengthPercentage::Length(
                    (w_px * (height / width)).max(0.0),
                    LengthUnit::Px,
                )),
            );
        } else if has_ratio {
            if is_auto_size(owned.properties.get("aspect-ratio")) {
                owned
                    .properties
                    .insert("aspect-ratio", PropertyValue::Number(width / height));
            }
        } else {
            owned.properties.insert(
                "height",
                PropertyValue::LengthPercentage(LengthPercentage::Length(height, LengthUnit::Px)),
            );
        }
    }
    OwnedElement {
        name: name.to_owned(),
        style: Arc::new(owned),
        node: slot,
        first_line: None,
        marker: None,
        ran_in: false,
        children: Vec::new(),
    }
}

fn definite_px(value: Option<&PropertyValue>) -> Option<f64> {
    match value {
        Some(PropertyValue::LengthPercentage(LengthPercentage::Length(px, LengthUnit::Px))) => {
            Some(*px)
        }
        _ => None,
    }
}

/// One canvas bitmap axis, in CSS pixels.
///
/// Spec: WHATWG HTML, the `canvas` element. Parsing uses the same non-negative
/// integer rules as an `img` dimension attribute. An invalid value uses
/// `default_px` rather than contributing nothing.
fn canvas_bitmap_px(
    document: &Document,
    slot: NodeSlot,
    name: &str,
    default_px: f64,
) -> Result<f64, LayoutTreeError> {
    Ok(document
        .attribute(slot, name)?
        .and_then(super::replaced::parse_dimension_attribute)
        .unwrap_or(default_px))
}

/// Spec: CSS Display 3 §§2.1, 2.4. Internal table/ruby roles on a replaced
/// element or widget have the used value inline. Represent that atomic
/// inline as an inline-block in layout, without changing computed style.
fn adjust_atomic_display(style: &mut ComputedStyle) {
    let display = match style.get("display") {
        Some(PropertyValue::Keyword(display)) => Some(display.as_str()),
        _ => None,
    };
    let replacement = match display {
        // A replaced box has no flow children for run-in layout. The internal
        // `flow-root` inner marker survives the run-in scan and finishes as
        // `inline-block`, which is the atomic inline box CSS Display requires.
        Some(value) if is_run_in_display_value(value) => Some("run-in flow-root"),
        None | Some("inline") => Some("inline-block"),
        Some(value) if value.starts_with("table-") || value.starts_with("ruby-") => {
            Some("inline-block")
        }
        Some(_) => None,
    };
    if let Some(replacement) = replacement {
        style
            .properties
            .insert("display", PropertyValue::Keyword(replacement.to_owned()));
    }
}

/// Whether a computed `width`/`height` value behaves as `auto` (missing, the
/// `auto` keyword, or a `calc()` the cascade could not reduce — layout
/// recomputes the latter against the real constraint, so only the first two
/// take the intrinsic size here).
fn is_auto_size(value: Option<&PropertyValue>) -> bool {
    match value {
        None => true,
        Some(PropertyValue::Keyword(keyword)) => keyword.eq_ignore_ascii_case("auto"),
        _ => false,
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
/// Spec: CSS 2.2 §9.2.4 (`display: none` removes the subtree from the box tree),
/// WHATWG HTML §4.10.5 (`input` type `hidden` must not be rendered), and
/// WHATWG HTML §15.3.2 (`audio:not([controls])` does not render).
fn generates_no_box(
    document: &Document,
    slot: NodeSlot,
    style: &ComputedStyle,
) -> Result<bool, LayoutTreeError> {
    if is_display_none(style) {
        return Ok(true);
    }
    if !is_html_element(document, slot)? {
        return Ok(false);
    }
    let name = document.element_local_name(slot)?;
    if name == "audio" {
        return Ok(document.attribute(slot, "controls")?.is_none());
    }
    if name != "input" {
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

/// Rejects elements that need a formatter this milestone does not have.
fn reject_unsupported_element(name: &str) -> Result<(), LayoutTreeError> {
    if REPLACED_ELEMENTS.contains(&name) {
        return Err(unsupported("element", name));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CounterOperation {
    Reset,
    Set,
    Increment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteUse {
    Open,
    Close,
    NoOpen,
    NoClose,
}

/// Parses a counter property into `(name, integer)` actions.
///
/// The grammar is one or more custom-ident/integer pairs, or `none`.
/// Omitted integers use `default` (zero for reset/set, one for increment).
fn counter_actions(style: &ComputedStyle, property: &str, default: i64) -> Vec<(String, i64)> {
    let Some(value) = style.get(property) else {
        return Vec::new();
    };
    if matches!(value, PropertyValue::Keyword(keyword) if keyword == "none") {
        return Vec::new();
    }
    // Computed-value canonicalization folds a one-ident declaration into a
    // keyword. That is still one counter name with the property's default
    // integer; multi-component declarations remain token streams.
    if let PropertyValue::Keyword(name) = value {
        return vec![(name.clone(), default)];
    }
    let Some(PropertyValue::Tokens(tokens)) = Some(value) else {
        return Vec::new();
    };
    let significant: Vec<&ComponentValue> = tokens
        .iter()
        .filter(|token| !matches!(token, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let mut actions = Vec::new();
    let mut index = 0;
    while index < significant.len() {
        let Some(ComponentValue::PreservedToken(Token::Ident(name))) = significant.get(index)
        else {
            break;
        };
        index += 1;
        let mut amount = default;
        if let Some(ComponentValue::PreservedToken(Token::Number {
            int_value: Some(integer),
            ..
        })) = significant.get(index)
        {
            amount = *integer;
            index += 1;
        }
        actions.push((name.clone(), amount));
    }
    actions
}

/// Whether an optional counter-style argument is the initial `decimal`.
fn counter_style_is_decimal(value: &ComponentValue) -> bool {
    matches!(
        value,
        ComponentValue::PreservedToken(Token::Ident(style)) if style == "decimal"
    )
}

/// Parses the inherited `quotes` pairs.
///
/// The initial value is UA-dependent `auto`; this engine uses the CSS
/// specification's customary curly double/single nesting pairs. `none` has no
/// strings, while the depth-changing quote keywords still update depth.
fn quote_pairs(style: &ComputedStyle) -> Option<Vec<(String, String)>> {
    match style.get("quotes") {
        None => Some(vec![
            ("\u{201C}".to_owned(), "\u{201D}".to_owned()),
            ("\u{2018}".to_owned(), "\u{2019}".to_owned()),
        ]),
        Some(PropertyValue::Keyword(keyword)) if keyword == "none" => Some(Vec::new()),
        Some(PropertyValue::Tokens(tokens)) => {
            let strings: Vec<&str> = tokens
                .iter()
                .filter_map(|token| match token {
                    ComponentValue::PreservedToken(Token::String(value)) => Some(value.as_str()),
                    _ => None,
                })
                .collect();
            Some(
                strings
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| (pair[0].to_owned(), pair[1].to_owned()))
                    .collect(),
            )
        }
        _ => None,
    }
}

/// Whether an element's `content` value replaces its contents.
///
/// Spec: CSS Generated Content 3 §1–§2. On an element `normal` and `none` leave
/// the element's own contents in place; every other value replaces them with
/// the generated boxes.
fn replaces_contents(style: &ComputedStyle) -> bool {
    match style.get("content") {
        None => false,
        Some(PropertyValue::Keyword(keyword)) => keyword != "normal" && keyword != "none",
        Some(_) => true,
    }
}

/// Appends generated text inside a box-generating element.
///
/// Spec: CSS Generated Content 3 §2. An empty string generates the element's
/// empty box and no text run, which is what `content: ""` lays out.
fn push_generated_run(slot: NodeSlot, text: String, children: &mut Vec<OwnedNode>) {
    if text.is_empty() {
        return;
    }
    children.push(OwnedNode::Text(OwnedText {
        node: slot,
        data: text,
        inline: None,
    }));
}

/// Appends generated text contributed by a `display: contents` element.
///
/// Spec: CSS Display 3 §2.5 and CSS Generated Content 3 §2. The element has no
/// principal box, so the run is boxless and carries the element's inherited
/// style for paint and shaping.
fn push_boxless_run(
    slot: NodeSlot,
    style: &Arc<ComputedStyle>,
    text: String,
    children: &mut Vec<OwnedNode>,
) {
    if text.is_empty() {
        return;
    }
    let mut inline = anonymous_style(style, "inline");
    let inline_mut = Arc::make_mut(&mut inline);
    inline_mut.box_pseudo = style.box_pseudo;
    inline_mut.text_box = ae_style::computed::TextBoxOrigin::BoxlessContents;
    children.push(OwnedNode::Text(OwnedText {
        node: slot,
        data: text,
        inline: Some((slot, inline)),
    }));
}

/// Identifies the element whose `overflow` propagates to the viewport.
///
/// Spec: CSS Overflow Level 3 §3.2 and CSS Containment Level 2 §4.2. The root
/// element propagates a non-`visible` overflow unless layout/paint/size
/// containment suppresses propagation. When the root is an HTML `html` element
/// whose overflow is `visible` in both axes and uncontained, the first direct
/// HTML `body` child whose `display` is neither `none` nor `contents` and is
/// uncontained propagates its non-`visible` overflow instead. The element from
/// which overflow is propagated then has a used `overflow` value of `visible`
/// on its own box while keeping its computed CSSOM value.
#[must_use]
pub fn viewport_overflow_source(document: &Document, styles: &StyleMap) -> Option<NodeSlot> {
    const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
    let root = document_element(document).ok()?;
    let root_style = styles.style(root)?;
    if style_blocks_viewport_propagation(root_style) {
        return None;
    }
    if !style_overflow_is_visible(root_style) {
        return Some(root);
    }
    let is_html = document.element_namespace_uri(root).ok().flatten() == Some(HTML_NS)
        && document
            .element_local_name(root)
            .is_ok_and(|name| name == "html");
    if !is_html {
        return None;
    }
    let mut child = document.first_child(root).ok().flatten();
    while let Some(node) = child {
        let next = document.next_sibling(node).ok().flatten();
        if document.node_type(node).ok() == Some(1)
            && document.element_namespace_uri(node).ok().flatten() == Some(HTML_NS)
            && document
                .element_local_name(node)
                .is_ok_and(|name| name == "body")
        {
            let body_style = styles.style(node)?;
            let display = match body_style.get("display") {
                Some(PropertyValue::Keyword(kw)) => kw.as_str(),
                _ => "block",
            };
            if display == "none" {
                child = next;
                continue;
            }
            if display == "contents" || style_blocks_viewport_propagation(body_style) {
                return None;
            }
            return (!style_overflow_is_visible(body_style)).then_some(node);
        }
        child = next;
    }
    None
}

fn style_overflow_is_visible(style: &ComputedStyle) -> bool {
    ["overflow-x", "overflow-y"].into_iter().all(|axis| {
        !matches!(
            style.get(axis),
            Some(PropertyValue::Keyword(kw)) if !kw.eq_ignore_ascii_case("visible")
        )
    })
}

fn style_blocks_viewport_propagation(style: &ComputedStyle) -> bool {
    let contain_blocks = style.get("contain").is_some_and(|val| {
        val.serialize()
            .to_ascii_lowercase()
            .split_ascii_whitespace()
            .any(|token| {
                matches!(
                    token,
                    "layout" | "paint" | "size" | "inline-size" | "content" | "strict"
                )
            })
    });
    let container_blocks = matches!(
        style.get("container-type"),
        Some(PropertyValue::Keyword(kw))
            if kw.eq_ignore_ascii_case("size") || kw.eq_ignore_ascii_case("inline-size")
    );
    contain_blocks || container_blocks
}

fn clear_used_overflow(root: &mut OwnedElement, target: NodeSlot) {
    if root.node == target {
        let style = Arc::make_mut(&mut root.style);
        style.properties.remove("overflow-x");
        style.properties.remove("overflow-y");
        return;
    }
    for child in &mut root.children {
        if let OwnedNode::Element(el) = child
            && el.node == target
        {
            let style = Arc::make_mut(&mut el.style);
            style.properties.remove("overflow-x");
            style.properties.remove("overflow-y");
            return;
        }
    }
}

/// A typed gap: `property` is the longhand or feature, `value` the offending value.
fn unsupported(property: &str, value: &str) -> LayoutTreeError {
    LayoutTreeError::Unsupported {
        property: property.to_owned(),
        value: value.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_replaced_preserves_intrinsic_ratio_when_one_axis_is_auto() -> Result<(), DomError> {
        let doc = Document::new()?;
        let slot = doc.root();

        let mut h_only = ComputedStyle::default();
        h_only.properties.insert(
            "height",
            PropertyValue::LengthPercentage(LengthPercentage::Length(32.0, LengthUnit::Px)),
        );
        let h_el = atomic_replaced("img", slot, &Arc::new(h_only), 540.0, 180.0);
        assert_eq!(definite_px(h_el.style.properties.get("width")), Some(96.0));
        assert_eq!(definite_px(h_el.style.properties.get("height")), Some(32.0));

        let mut w_only = ComputedStyle::default();
        w_only.properties.insert(
            "width",
            PropertyValue::LengthPercentage(LengthPercentage::Length(100.0, LengthUnit::Px)),
        );
        let w_el = atomic_replaced("img", slot, &Arc::new(w_only), 200.0, 100.0);
        assert_eq!(definite_px(w_el.style.properties.get("width")), Some(100.0));
        assert_eq!(definite_px(w_el.style.properties.get("height")), Some(50.0));

        let both_auto = atomic_replaced(
            "img",
            slot,
            &Arc::new(ComputedStyle::default()),
            540.0,
            180.0,
        );
        assert_eq!(
            definite_px(both_auto.style.properties.get("width")),
            Some(540.0)
        );
        assert_eq!(
            definite_px(both_auto.style.properties.get("height")),
            Some(180.0)
        );
        Ok(())
    }
}
