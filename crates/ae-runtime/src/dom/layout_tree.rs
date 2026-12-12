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
//! - CSS Content 3 §1 replacement supports a single decoded image on HTML elements.
//!   Other non-`normal`/`none` values on an element return `Unsupported`.
//!   `::before` and `::after` with a string `content` (including `""`) are projected
//!   as child boxes. `open-quote` and other non-string values are not.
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
const REPLACED_ELEMENTS: [&str; 7] = ["audio", "embed", "iframe", "img", "input", "object", "svg"];

/// Default canvas bitmap width, in CSS pixels. WHATWG HTML, the `canvas` element.
const CANVAS_INTRINSIC_WIDTH: f64 = 300.0;
/// Default canvas bitmap height, in CSS pixels. WHATWG HTML, the `canvas` element.
const CANVAS_INTRINSIC_HEIGHT: f64 = 150.0;

/// A soft wrap opportunity this formatter does not represent yet.
///
/// Spec: WHATWG HTML (the `wbr` element). `br` is a forced break and is laid out.
/// Keeping `wbr` as an empty inline would silently drop the opportunity.
const SOFT_BREAK_ELEMENTS: [&str; 1] = ["wbr"];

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

impl OwnedNode {
    /// Borrowed view for [`ae_layout::Node`]. Infallible: every arena node is initialized.
    fn view(&self) -> Node<'_> {
        match self {
            Self::Element(element) => Node::Element(element.view()),
            Self::Anonymous(element) => Node::Element(ElementNode {
                node: None,
                ..element.view()
            }),
            Self::Text(text) => match &text.inline {
                None => Node::Text(&text.data),
                Some((parent, style)) => Node::Element(ElementNode {
                    name: "",
                    style,
                    node: Some(*parent),
                    children: vec![Node::Text(&text.data)],
                }),
            },
        }
    }
}

impl OwnedElement {
    /// Index the final projection so suppressed whitespace has no slot and
    /// anonymous wrappers appear in the same order as in the borrowed view.
    fn record_slots(&self, slots: &mut Vec<NodeSlot>) -> usize {
        slots.push(self.node);
        let mut texts = 0;
        for child in &self.children {
            match child {
                OwnedNode::Element(element) | OwnedNode::Anonymous(element) => {
                    texts += element.record_slots(slots);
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
        let root_slot = document_element(document)?;
        let mut builder = Builder {
            document,
            styles,
            images,
            hidden: 0,
        };
        let style = builder.style(root_slot)?;
        let root = builder.element(root_slot, style)?;
        let mut slots = Vec::new();
        let texts = root.record_slots(&mut slots);
        Ok(Self {
            root,
            fonts,
            slots,
            texts,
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
    /// Intrinsic sizes of decoded image resources, keyed by DOM slot.
    images: &'a std::collections::HashMap<NodeSlot, (u32, u32)>,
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

    /// Builds one element box and its children.
    fn element(
        &mut self,
        slot: NodeSlot,
        style: Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        let name = self.document.element_local_name(slot)?.to_owned();
        let html = is_html_element(self.document, slot)?;
        if let Some(value) = generated_content(&style) {
            if html
                && style.replacement_url().is_some()
                && let Some(replaced) = self.replaced_image(slot, &style)
            {
                return Ok(replaced);
            }
            return Err(unsupported("content", &value));
        }
        if html && name == "img" {
            if let Some(replaced) = self.replaced_image(slot, &style) {
                return Ok(replaced);
            }
            // WHATWG HTML §4.8.4. With no image request and no alternative
            // text, there is no intrinsic ink. Explicit CSS sizes still apply.
            if self
                .document
                .attribute(slot, "src")?
                .is_none_or(str::is_empty)
                && self.document.attribute(slot, "srcset")?.is_none()
                && self
                    .document
                    .attribute(slot, "alt")?
                    .is_none_or(str::is_empty)
            {
                return Ok(atomic_replaced("img", slot, &style, 0.0, 0.0));
            }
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
            && matches!(name.as_str(), "iframe" | "object")
            && let Some(&(width, height)) = self.images.get(&slot)
        {
            let width = canvas_bitmap_px(self.document, slot, "width", f64::from(width))?;
            let height = canvas_bitmap_px(self.document, slot, "height", f64::from(height))?;
            return Ok(atomic_replaced(&name, slot, &style, width, height));
        }
        if html {
            reject_unsupported_element(&name)?;
        }
        let children = self.children(slot)?;
        let mut element = OwnedElement {
            name,
            style,
            node: slot,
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
                    name.as_str(),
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
                inner_style.properties.insert(name.clone(), value.clone());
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
            .insert("display".into(), PropertyValue::Keyword(outer.into()));
        let mut content = OwnedElement {
            name: String::new(),
            node: fieldset.node,
            style,
            children,
        };
        table_boxes::normalize(&mut content);
        wrap_flex_grid_text(&mut content);
        fieldset.children.push(OwnedNode::Anonymous(content));
        Ok(())
    }

    /// Spec: SVG 2 §5.1, §8.12 and CSS Images 3 §4.3.1. A presentation
    /// attribute supplies a size only where CSS leaves the axis automatic.
    fn replaced_svg(
        &self,
        slot: NodeSlot,
        style: &Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        use ae_layout::{SvgLength, SvgSizing, ViewBox};
        let attrs = super::svg::geometry_attributes(self.document, slot)?;
        let sizing = SvgSizing::from_attributes(&attrs)?;
        let ratio = self
            .document
            .attribute(slot, "viewBox")?
            .and_then(ViewBox::parse)
            .and_then(ViewBox::ratio);
        let intrinsic = sizing.used_size(&ConstraintSpace::horizontal(300.0), ratio);
        let mut viewport = atomic_replaced("svg", slot, style, intrinsic.width, intrinsic.height);
        for (axis, size) in [("width", sizing.width), ("height", sizing.height)] {
            if let SvgLength::Percent(fraction) = size
                && is_auto_size(style.get(axis))
            {
                Arc::make_mut(&mut viewport.style).properties.insert(
                    axis.to_owned(),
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
    /// and `<optgroup>` children participate in the control's rendered box.
    fn select_control(
        &mut self,
        slot: NodeSlot,
        mut style: Arc<ComputedStyle>,
    ) -> Result<OwnedElement, LayoutTreeError> {
        adjust_atomic_display(Arc::make_mut(&mut style));
        let mut children = Vec::new();
        self.append_select_children(slot, &mut children)?;
        Ok(OwnedElement {
            name: "select".to_owned(),
            style,
            node: slot,
            children,
        })
    }

    fn append_select_children(
        &mut self,
        parent: NodeSlot,
        children: &mut Vec<OwnedNode>,
    ) -> Result<(), LayoutTreeError> {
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
                children: vec![OwnedNode::Text(OwnedText {
                    node: parent,
                    data: "Details".to_owned(),
                    inline: Some((parent, anonymous_style(&details_style, "inline"))),
                })],
            }));
        }
        if !self.document.details_open(parent)?
            || matches!(style.get("display"), Some(PropertyValue::Keyword(display)) if display == "none")
        {
            return Ok(());
        }
        let boxless = matches!(style.get("display"), Some(PropertyValue::Keyword(value)) if value == "contents");
        let mut content = Vec::new();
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
        if boxless {
            children.extend(content);
            return Ok(());
        }
        children.push(OwnedNode::Element(OwnedElement {
            name: "details-content".to_owned(),
            style: Arc::clone(style),
            node: parent,
            children: content,
        }));
        Ok(())
    }

    /// Inserts a `::before` or `::after` box when its `content` is a string.
    ///
    /// Spec: CSS Generated Content 3 §1. The box inherits through the pseudo's
    /// computed style and uses the originating element's slot. Non-string values
    /// such as `open-quote` produce no box.
    fn push_generated(&self, parent: NodeSlot, before: bool, children: &mut Vec<OwnedNode>) {
        let style = if before {
            self.styles.before(parent)
        } else {
            self.styles.after(parent)
        };
        let Some(style) = style else {
            return;
        };
        let Some(text) = ae_style::computed::generated_string_content(style) else {
            return;
        };
        // CSS Display §2.5. A boxless pseudo still contributes a styled
        // text run. Preserve its identity for paint, but omit box decoration.
        if is_display_none(style) {
            return;
        }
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
            children: generated_children,
        }));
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
                    return self.append_children(slot, Some(&style), children);
                }
                children.push(OwnedNode::Element(self.element(slot, style)?));
            }
            3 => self.text(slot, text_parent, children)?,
            8 | 10 => {}
            other => return Err(unsupported("node-type", &other.to_string())),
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
        if data.is_empty() {
            return Ok(());
        }
        if let Some(OwnedNode::Text(run)) = children.last_mut()
            && run
                .inline
                .as_ref()
                .is_none_or(|(_, style)| style.box_pseudo.is_none())
            && run.inline.as_ref().map(|(node, _)| *node) == text_parent.map(|(node, _)| node)
        {
            run.data.push_str(data);
            return Ok(());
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
        Ok(())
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
        children: std::mem::take(run),
    }));
}

/// Spec: CSS 2.2 §9.2.1.1 and §9.2.2.1. Anonymous boxes inherit from
/// their parent and take initial values for non-inherited properties.
fn anonymous_style(container: &ComputedStyle, display: &str) -> Arc<ComputedStyle> {
    use ae_style::computed::is_inherited_property;
    let mut properties = std::collections::HashMap::new();
    properties.insert(
        "display".to_owned(),
        PropertyValue::Keyword(display.to_owned()),
    );
    for (name, value) in &container.properties {
        if is_inherited_property(name) {
            properties.insert(name.clone(), value.clone());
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
fn apply_first_letter(
    children: &mut Vec<OwnedNode>,
    originating: NodeSlot,
    originating_style: &ComputedStyle,
    first_letter_style: &Arc<ComputedStyle>,
) -> bool {
    for index in 0..children.len() {
        match &mut children[index] {
            OwnedNode::Text(text) => {
                let replacement = split_first_letter(&text.data).map(|(lead, letter, tail)| {
                    let mut fl_style = (**first_letter_style).clone();
                    if let Some((_, text_parent_style)) = &text.inline {
                        inherit_from_inline_ancestor(
                            &mut fl_style,
                            originating_style,
                            text_parent_style,
                        );
                    }
                    let floated = matches!(
                        fl_style.get("float"),
                        Some(PropertyValue::Keyword(f)) if f == "left" || f == "right"
                    );
                    fl_style.properties.insert(
                        "display".to_owned(),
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
                    out
                });
                if let Some(replacement) = replacement {
                    children.splice(index..=index, replacement);
                    return true;
                }
            }
            OwnedNode::Element(nested) => {
                let is_inline = match nested.style.get("display") {
                    None => true,
                    Some(PropertyValue::Keyword(d)) => d == "inline",
                    _ => false,
                };
                if is_inline {
                    let mut nested_fl = (**first_letter_style).clone();
                    inherit_from_inline_ancestor(&mut nested_fl, originating_style, &nested.style);
                    if apply_first_letter(
                        &mut nested.children,
                        originating,
                        &nested.style,
                        &Arc::new(nested_fl),
                    ) {
                        return true;
                    }
                } else {
                    return false;
                }
            }
            OwnedNode::Anonymous(anon) => {
                if apply_first_letter(
                    &mut anon.children,
                    originating,
                    originating_style,
                    first_letter_style,
                ) {
                    return true;
                }
            }
        }
    }
    false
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
            fl_style.properties.insert(name.clone(), value.clone());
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
/// Inline and layout-internal boxes become atomic before table fixup.
/// A cascaded size that is not `auto` wins; an `auto` axis takes the
/// intrinsic size.
fn atomic_replaced(
    name: &str,
    slot: NodeSlot,
    style: &Arc<ComputedStyle>,
    width: f64,
    height: f64,
) -> OwnedElement {
    let mut owned = (**style).clone();
    adjust_atomic_display(&mut owned);
    if is_auto_size(owned.properties.get("width")) {
        owned.properties.insert(
            "width".to_owned(),
            PropertyValue::LengthPercentage(LengthPercentage::Length(width, LengthUnit::Px)),
        );
    }
    if is_auto_size(owned.properties.get("height")) {
        owned.properties.insert(
            "height".to_owned(),
            PropertyValue::LengthPercentage(LengthPercentage::Length(height, LengthUnit::Px)),
        );
    }
    OwnedElement {
        name: name.to_owned(),
        style: Arc::new(owned),
        node: slot,
        children: Vec::new(),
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
    let atomic = match style.get("display") {
        None => true,
        Some(PropertyValue::Keyword(display)) => {
            display == "inline" || display.starts_with("table-") || display.starts_with("ruby-")
        }
        _ => false,
    };
    if atomic {
        style.properties.insert(
            "display".to_owned(),
            PropertyValue::Keyword("inline-block".to_owned()),
        );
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

/// Rejects elements that need a formatter this milestone does not have.
fn reject_unsupported_element(name: &str) -> Result<(), LayoutTreeError> {
    if REPLACED_ELEMENTS.contains(&name) {
        return Err(unsupported("element", name));
    }
    if SOFT_BREAK_ELEMENTS.contains(&name) {
        return Err(unsupported("element", name));
    }
    Ok(())
}

/// The serialized `content` value that replaces an element's contents, if any.
///
/// Spec: CSS Content 3 §1 — on an element `normal` and `none` both behave as `contents`;
/// every other value replaces the element's contents with generated boxes.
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
