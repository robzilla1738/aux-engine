//! Spec: CSS Backgrounds 3 §§2.11.1–2.11.2. The propagated background
//! has one paint owner and participates in the root compositing group.

use super::{
    BackgroundColor, BoxRect, BuildDiagnostics, ComputedStyle, Corners, DisplayItem, Edges,
    Fragment, NodeSlot, PropertyValue, background_color, emit_background, emit_background_image,
};
use crate::display::ImagePaintStore;

#[derive(Debug, Clone, Copy)]
pub(in crate::builder) struct Canvas<'a> {
    pub(in crate::builder) source: NodeSlot,
    style: &'a ComputedStyle,
    bounds: BoxRect,
}

fn keyword(style: &ComputedStyle, property: &str, expected: &str) -> bool {
    matches!(style.get(property), Some(PropertyValue::Keyword(value)) if value == expected)
}

fn has_box(style: &ComputedStyle) -> bool {
    !keyword(style, "display", "none") && !keyword(style, "display", "contents")
}

/// Spec: CSS Containment 2 §2. Any active containment on either element
/// prevents property propagation from the body to the canvas.
fn contained(style: &ComputedStyle) -> bool {
    (style.get("contain").is_some() && !keyword(style, "contain", "none"))
        || matches!(style.get("container-type"), Some(PropertyValue::Keyword(value))
            if matches!(value.as_str(), "size" | "inline-size"))
        || matches!(style.get("content-visibility"), Some(PropertyValue::Keyword(value))
            if matches!(value.as_str(), "auto" | "hidden"))
}

fn has_image(style: &ComputedStyle) -> bool {
    match style.get("background-image") {
        None => super::background_image_tokens(style)
            .is_some_and(|(tokens, _)| super::first_url(tokens).is_some()),
        Some(PropertyValue::Keyword(value)) => value != "none",
        Some(_) => true,
    }
}

impl<'a> Canvas<'a> {
    pub(in crate::builder) fn select(
        root: (NodeSlot, &'a ComputedStyle),
        body: Option<(NodeSlot, &'a ComputedStyle)>,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if !has_box(root.1) {
            return None;
        }
        let (source, style) = if !has_image(root.1)
            && matches!(background_color(root.1), BackgroundColor::Transparent)
        {
            let body = body?;
            if !has_box(body.1) || contained(root.1) || contained(body.1) {
                return None;
            }
            body
        } else {
            root
        };
        Some(Self {
            source,
            style,
            bounds: BoxRect {
                x0: 0.0,
                y0: 0.0,
                x1: f64::from(width),
                y1: f64::from(height),
            },
        })
    }

    pub(in crate::builder) fn emit(
        self,
        root: &Fragment,
        images: Option<&ImagePaintStore>,
        diagnostics: &mut BuildDiagnostics,
        items: &mut Vec<DisplayItem>,
    ) {
        let mut clips = Vec::new();
        emit_background(
            self.bounds,
            Corners::default(),
            self.style,
            self.source,
            images,
            diagnostics,
            &mut clips,
            items,
            false,
        );
        // The painting area covers the canvas, while the positioning area
        // remains the root's padding box, even for a body-supplied image.
        // A propagated gradient therefore paints over the root padding box;
        // tiling it over the rest of the canvas is not implemented yet.
        let padding_box = BoxRect::from_physical(root.rect).map_or(
            BoxRect {
                x0: 0.0,
                y0: 0.0,
                x1: 0.0,
                y1: 0.0,
            },
            |rect| {
                rect.inset(Edges {
                    top: root.border.top,
                    right: root.border.right,
                    bottom: root.border.bottom,
                    left: root.border.left,
                })
            },
        );
        emit_background_image(
            self.bounds,
            Corners::default(),
            padding_box,
            self.style,
            self.source,
            images,
            diagnostics,
            items,
            &mut clips,
            false,
        );
    }
}
