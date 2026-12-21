//! Anonymous flex and grid items generated for child text.
//!
//! Spec: CSS Flexbox 1 §4 and CSS Grid 1 §6 wrap each contiguous sibling text
//! sequence (CSS Display 4) in an anonymous block item. A sequence made only of
//! document white space is not an item. CSS Text 4 §4.1 defines that class as
//! spaces (U+0020), tabs (U+0009), and segment breaks, independent of the
//! computed `white-space` value. Characters that remain inside an item are
//! collapsed or preserved by the container's `white-space` when the run is
//! shaped.

use std::rc::Rc;

use ae_base::NodeSlot;
use ae_text::FontSet;

use crate::cache::LayoutCache;
use crate::constraint::ConstraintSpace;
use crate::error::LayoutError;
use crate::exclusion::ExclusionSpace;
use crate::fragment::{Fragment, FragmentKind, PhysicalRect};
use crate::inline::{self, InlineBody, InlineItem, LineContext};
use crate::tree::{ElementNode, Node};
use crate::used::{Inherited, UsedStyle};

/// One anonymous item's source, joined from contiguous `Node::Text` siblings.
pub(crate) struct TextRun {
    /// Index of the first text node in the sequence.
    pub index: usize,
    pub source: String,
}

/// A child that generates a flex or grid item.
pub(crate) enum Child<'a> {
    Element {
        index: usize,
        element: &'a ElementNode<'a>,
    },
    Text(TextRun),
}

/// In-flow element children, plus anonymous items for text sequences.
///
/// An element node ends the current sequence even when that element later
/// generates no box. Whitespace-only sequences are omitted.
pub(crate) fn flow_children<'a>(children: &'a [Node<'a>]) -> Vec<Child<'a>> {
    let mut items = Vec::new();
    let mut text = None;
    for (index, child) in children.iter().enumerate() {
        match child {
            Node::Text(value) => append_text(&mut text, index, value),
            Node::Element(element) => {
                if let Some(run) = finish_text(&mut text) {
                    items.push(Child::Text(run));
                }
                items.push(Child::Element { index, element });
            }
        }
    }
    if let Some(run) = finish_text(&mut text) {
        items.push(Child::Text(run));
    }
    items
}

fn append_text(run: &mut Option<TextRun>, index: usize, text: &str) {
    if let Some(existing) = run {
        existing.source.push_str(text);
        return;
    }
    *run = Some(TextRun {
        index,
        source: text.to_owned(),
    });
}

fn finish_text(run: &mut Option<TextRun>) -> Option<TextRun> {
    let run = run.take()?;
    if is_document_white_space(&run.source) {
        None
    } else {
        Some(run)
    }
}

/// Whether a text sequence generates no anonymous flex or grid item.
/// Spec: CSS Text 4 §4.1 document white space, plus the line and paragraph
/// separators this engine already treats as segment breaks.
#[must_use]
pub fn is_document_white_space(text: &str) -> bool {
    text.chars().all(|ch| {
        matches!(
            ch,
            '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '\u{2028}' | '\u{2029}'
        )
    })
}

/// Inputs for laying out one anonymous item's text.
pub(crate) struct TextLayout<'a> {
    pub text: &'a str,
    /// Container used style. The item inherits its font and `white-space`.
    pub used: &'a UsedStyle,
    pub inherited: &'a Inherited,
    pub fonts: &'a FontSet,
    pub constraint: &'a ConstraintSpace,
    /// Content-box inline size. `None` is the max-content size.
    pub width: Option<f64>,
    /// Border-box block size. `None` is the height of the line boxes.
    pub height: Option<f64>,
    /// Container slot, recorded on the text fragment the way inline text is.
    pub node: Option<NodeSlot>,
    /// Owning pseudo-element identity when the flex/grid container is a generated
    /// pseudo-element (`::before`/`::after`), preserved on anonymous text items so
    /// paint resolves the pseudo-element's text style rather than the originating
    /// element's style (CSS Generated Content 3 §2.1, CSS Flexbox 1 §4).
    pub box_pseudo: Option<ae_style::computed::BoxPseudo>,
    /// Shared pass-local cache, when available.
    pub cache: Option<Rc<LayoutCache>>,
}

/// Anonymous block whose line boxes are the shaped text run.
pub(crate) fn layout_text(layout: &TextLayout<'_>) -> Result<Fragment, LayoutError> {
    let (_, max_content) = inline::measure_text_cached(
        layout.text,
        layout.used,
        layout.fonts,
        layout.cache.as_deref(),
    )?;
    let content_width = layout.width.unwrap_or(max_content).max(0.0);
    let item = InlineItem::new(
        0,
        InlineBody::Prepared {
            text: layout.text,
            used: layout.used,
            node: layout.node,
            box_pseudo: layout.box_pseudo,
        },
    );
    let lines = LineContext {
        block: layout.used,
        constraint: layout.constraint,
        fonts: layout.fonts,
        inherited: layout.inherited,
        content_width,
        content_x: 0.0,
        content_y: 0.0,
        first_line: None,
        first_line_origin: None,
        cache: layout.cache.clone(),
        shape_axes: crate::shape_image::ShapeAxes::PHYSICAL,
    };
    let mut exclusions = ExclusionSpace::new();
    let laid = inline::layout_lines(std::slice::from_ref(&item), &lines, &mut exclusions, None)?;
    let box_width = layout.width.unwrap_or(max_content).max(0.0);
    let box_height = layout.height.unwrap_or(laid.end_y).max(0.0);
    let mut fragment = Fragment::new(
        FragmentKind::AnonymousBlock,
        PhysicalRect::new(0.0, 0.0, box_width, box_height),
        None,
    );
    fragment.children = laid.lines;
    Ok(fragment)
}
