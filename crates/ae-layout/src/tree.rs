#![forbid(unsafe_code)]

//! Element tree and the layout entry points.
//!
//! Spec: CSS Display 3 §2 (box tree) and CSS 2.2 §9.4 (normal flow).

use std::rc::Rc;

use ae_base::NodeSlot;
use ae_style::{ComputedStyle, ContainerBox};
use ae_text::FontSet;

use crate::block::{self, BlockContext};
use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::ExclusionSpace;
use crate::fragment::FragmentTree;
use crate::reuse::LayoutReuse;
use crate::token::BreakToken;
use crate::used::{Inherited, Role};

/// A size query container recorded after the box was laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct LaidQueryContainer {
    /// Child indexes from the laid-out root down to the container. Empty is the root.
    pub path: Vec<usize>,
    /// Content box the next style pass should match against.
    pub size: ContainerBox,
}

/// One element and the computed style the formatters read.
#[derive(Debug, Clone)]
pub struct ElementNode<'a> {
    /// Element local name, lowercase for HTML and `MathML`. Empty when the caller
    /// has no name (for example an anonymous box).
    pub name: &'a str,
    /// Computed style. Layout does not invent a parallel property bag.
    pub style: &'a ComputedStyle,
    /// Originating DOM element, or `None` for an anonymous box.
    ///
    /// Layout never interprets the slot; it copies it onto the fragments the
    /// element generates and onto the text runs shaped from its own character
    /// data, so a caller can map a fragment back to the style that governs it.
    pub node: Option<NodeSlot>,
    /// Computed `::first-line` style of this block container, when one applies.
    pub first_line: Option<&'a ComputedStyle>,
    /// Computed `::marker` style of this list item, when one applies.
    pub marker: Option<&'a ComputedStyle>,
    /// Child nodes in source order.
    pub children: Vec<Node<'a>>,
}

impl Drop for ElementNode<'_> {
    fn drop(&mut self) {
        // Iterative drop so deeply nested element trees never overflow the call stack.
        let mut stack = std::mem::take(&mut self.children);
        while let Some(node) = stack.pop() {
            if let Node::Element(mut element) = node {
                stack.append(&mut element.children);
            }
        }
    }
}

/// A child of an element.
#[derive(Debug, Clone)]
pub enum Node<'a> {
    /// Element box.
    Element(ElementNode<'a>),
    /// Text node. Shaping and white space run in the inline formatter.
    Text(&'a str),
}

/// A fragment tree and, when the box fragmented, where to resume.
#[derive(Debug, Clone)]
pub struct LayoutResult {
    /// Root border box. Children share its coordinate space.
    pub fragment_tree: FragmentTree,
    /// Resume point for the next fragment, if the box broke.
    pub break_token: Option<BreakToken>,
    /// Size query containers produced by this fragment, paths relative to `root`.
    pub query_containers: Vec<LaidQueryContainer>,
    /// Out-of-flow subtrees layout could not place and skipped.
    ///
    /// Spec: CSS Position 3 §2 and §3.1. An absolutely or fixed positioned box
    /// whose nearest containing block is not a box this projection can attach
    /// to (a relative inline inside an atomic inline or a table cell whose
    /// formatter records no inline padding box, or a fragmented containing
    /// block) is skipped rather than failing the document. This counts the
    /// skipped subtrees so the gap is measured rather than silent.
    pub dropped_out_of_flow: usize,
    /// Unsupported layout values or depth-guarded subtrees replaced with a fallback.
    pub unsupported_values: usize,
}

/// Lays out `root` in `constraint`.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] when a layout-affecting value is not
/// implemented, and [`LayoutError::Text`] when shaping or font selection fails.
pub fn layout(
    root: &ElementNode<'_>,
    fonts: &FontSet,
    constraint: &ConstraintSpace,
) -> Result<LayoutResult, LayoutError> {
    let empty = crate::shape_image::ShapeImageMap::new();
    layout_with_shape_images(root, fonts, constraint, &empty)
}

/// Lays out `root` with decoded alpha masks for `shape-outside` images.
///
/// Spec: CSS Shapes 1 §§4, 6.1. Resources are keyed by the float element's DOM
/// slot; a missing image behaves as `shape-outside: none` at the use site.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] when a layout-affecting value is not
/// implemented, and [`LayoutError::Text`] when shaping or font selection fails.
pub fn layout_with_shape_images(
    root: &ElementNode<'_>,
    fonts: &FontSet,
    constraint: &ConstraintSpace,
    shape_images: &crate::shape_image::ShapeImageMap,
) -> Result<LayoutResult, LayoutError> {
    layout_with_break_and_resources(
        root,
        fonts,
        constraint,
        None,
        std::sync::Arc::new(shape_images.clone()),
        LayoutReuse::default(),
    )
}

/// [`layout_with_shape_images`] with what `reuse` kept from the page's previous
/// layout. The fragments are the same as those of a layout that starts from
/// nothing. `styles` are the shared styles the boxes of `root` borrow; a box whose
/// style is missing there is laid out afresh.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] when a layout-affecting value is not
/// implemented, and [`LayoutError::Text`] when shaping or font selection fails.
pub fn layout_reusing(
    root: &ElementNode<'_>,
    fonts: &std::sync::Arc<FontSet>,
    constraint: &ConstraintSpace,
    shape_images: &crate::shape_image::ShapeImageMap,
    styles: Vec<std::sync::Arc<ComputedStyle>>,
    reuse: &LayoutReuse,
) -> Result<LayoutResult, LayoutError> {
    reuse.begin(fonts, styles, !shape_images.is_empty());
    layout_with_break_and_resources(
        root,
        fonts,
        constraint,
        None,
        std::sync::Arc::new(shape_images.clone()),
        reuse.clone(),
    )
}

/// [`layout_reusing`] in tolerant mode: unsupported layout values and stack-budget
/// cutoffs fall back instead of failing the document, counted in
/// [`LayoutResult::unsupported_values`].
///
/// # Errors
/// Returns [`LayoutError::Text`] when shaping or font selection fails.
pub fn layout_tolerant_reusing(
    root: &ElementNode<'_>,
    fonts: &std::sync::Arc<FontSet>,
    constraint: &ConstraintSpace,
    shape_images: &crate::shape_image::ShapeImageMap,
    styles: Vec<std::sync::Arc<ComputedStyle>>,
    reuse: &LayoutReuse,
) -> Result<LayoutResult, LayoutError> {
    let _guard = crate::error::FallbackGuard::enter();
    let mut result = match layout_reusing(root, fonts, constraint, shape_images, styles, reuse) {
        Ok(res) => res,
        Err(LayoutError::Unsupported { .. }) => {
            crate::error::record_fallback();
            let mut fragment = block::empty_box().fragment;
            fragment.node = root.node;
            LayoutResult {
                fragment_tree: FragmentTree { root: fragment },
                break_token: None,
                query_containers: Vec::new(),
                dropped_out_of_flow: 0,
                unsupported_values: 0,
            }
        }
        Err(err) => return Err(err),
    };
    result.unsupported_values = crate::error::FallbackGuard::count();
    Ok(result)
}

/// Lays out `root`, resuming at `break_token` when a previous fragment broke.
///
/// # Errors
/// Returns [`LayoutError::Unsupported`] when a layout-affecting value is not
/// implemented, and [`LayoutError::Text`] when shaping or font selection fails.
pub fn layout_with_break(
    root: &ElementNode<'_>,
    fonts: &FontSet,
    constraint: &ConstraintSpace,
    break_token: Option<&BreakToken>,
) -> Result<LayoutResult, LayoutError> {
    layout_with_break_and_resources(
        root,
        fonts,
        constraint,
        break_token,
        std::sync::Arc::new(crate::shape_image::ShapeImageMap::new()),
        LayoutReuse::default(),
    )
}

fn layout_with_break_and_resources(
    root: &ElementNode<'_>,
    fonts: &FontSet,
    constraint: &ConstraintSpace,
    break_token: Option<&BreakToken>,
    shape_images: std::sync::Arc<crate::shape_image::ShapeImageMap>,
    reuse: LayoutReuse,
) -> Result<LayoutResult, LayoutError> {
    let cache = Rc::new(LayoutCache::for_tree_with_resources(
        root,
        Some(fonts),
        shape_images,
        reuse,
    ));
    let ctx = BlockContext::with_cache(
        fonts,
        constraint,
        Role::Root,
        break_token,
        Inherited::root(),
        cache,
    );
    let mut exclusions = ExclusionSpace::new();
    let mut laid = match block::layout_block(root, &ctx, &mut exclusions) {
        Ok(laid) => laid,
        Err(LayoutError::Unsupported { .. }) if crate::error::fallback_enabled() => {
            crate::error::record_fallback();
            block::empty_box()
        }
        Err(err) => return Err(err),
    };
    crate::flow::apply_sticky(&mut laid.fragment, constraint);
    let marker_res = crate::marker::place(root, &mut laid.fragment, fonts, break_token);
    if let Err(LayoutError::Unsupported { .. }) = &marker_res
        && crate::error::fallback_enabled()
    {
        crate::error::record_fallback();
    } else {
        marker_res?;
    }
    Ok(LayoutResult {
        fragment_tree: FragmentTree {
            root: laid.fragment,
        },
        break_token: laid.break_token,
        query_containers: laid.containers,
        dropped_out_of_flow: laid.dropped_out_of_flow,
        unsupported_values: 0,
    })
}
