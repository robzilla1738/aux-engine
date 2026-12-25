//! Spec: CSS Lists 3 §§3.2–3.5. Outside markers are painted beside the
//! principal box on the inline-start side. The marker image takes precedence
//! over the type, including a fully transparent but valid image.

use super::{
    BoxRect, BuildDiagnostics, ComputedStyle, Corners, DisplayItem, Fragment, FragmentKind,
    NodeSlot, Path, PropertyValue, Radius, fill_item, linear_color, rounded_rect_path,
};

fn keyword<'a>(style: &'a ComputedStyle, property: &str) -> Option<&'a str> {
    match style.get(property) {
        Some(PropertyValue::Keyword(word)) => Some(word),
        _ => None,
    }
}

pub(super) fn paint(
    fragment: &Fragment,
    rect: BoxRect,
    style: &ComputedStyle,
    slot: NodeSlot,
    diagnostics: &mut BuildDiagnostics,
    items: &mut Vec<DisplayItem>,
) {
    if keyword(style, "list-style-position") == Some("inside")
        || keyword(style, "writing-mode").is_some_and(|mode| mode != "horizontal-tb")
    {
        return;
    }
    let Some(em) = style.font_size_px() else {
        return;
    };
    // CSS Lists 3 §3.3. Images with no natural dimensions use a 1em square.
    let (size, round, color) = if let Some((_, color)) = style.solid_list_image() {
        (em, false, color)
    } else {
        if style.get("list-style-image").is_some()
            && keyword(style, "list-style-image") != Some("none")
        {
            diagnostics.unresolved_images += 1;
        }
        // The anonymous glyph run is painted by the ordinary text path.
        if fragment.has_marker_text() {
            return;
        }
        let round = match keyword(style, "list-style-type").unwrap_or("disc") {
            "square" => false,
            "disc" => true,
            _ => return,
        };
        (em * 0.35, round, style.current_color())
    };
    if color.a <= 0.0 || size <= 0.0 {
        return;
    }
    let Some(ink) = linear_color(color) else {
        return;
    };
    // CSS Lists 3 §3.5 leaves the precise position of outside markers to
    // the UA. Keep a half-em gap to the principal box.
    let left = if keyword(style, "direction") == Some("rtl") {
        rect.x1 + em / 2.0
    } else {
        rect.x0 - em / 2.0 - size
    };
    let center = first_line_center(fragment).unwrap_or(rect.y0 + em / 2.0);
    let bounds = BoxRect {
        x0: left,
        x1: left + size,
        y0: center - size / 2.0,
        y1: center + size / 2.0,
    };
    let radius = if round { size / 2.0 } else { 0.0 };
    let mut path = Path::builder();
    if rounded_rect_path(
        &mut path,
        bounds,
        Corners::all(Radius {
            x: radius,
            y: radius,
        }),
        true,
    )
    .is_err()
    {
        diagnostics.invalid_rects += 1;
        return;
    }
    items.push(fill_item(slot, path.finish(), ink));
}

/// Vertical midpoint of the first in-flow line box inside a list item.
///
/// Spec: CSS Lists 3 §3.1 / CSS 2.2 §12.5.1. An outside marker aligns with
/// the first line box of its principal box, descending through in-flow block
/// children when the list item starts with a block rather than a direct line.
fn first_line_center(fragment: &Fragment) -> Option<f64> {
    for child in &fragment.children {
        match child.kind {
            FragmentKind::Line => return Some(child.rect.y + child.rect.height / 2.0),
            FragmentKind::Block | FragmentKind::AnonymousBlock | FragmentKind::InlineBoundary => {
                if let Some(center) = first_line_center(child) {
                    return Some(center);
                }
            }
            _ => {}
        }
    }
    None
}
