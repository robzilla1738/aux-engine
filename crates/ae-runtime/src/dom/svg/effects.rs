//! SVG text presentation resolution: paint requests, opacities, and the
//! user-unit mapping of the viewport (SVG 2 §§8.8 and 13.4). Shape, gradient,
//! and filter resolution live in the single vector pipeline
//! (`ae_layout::svg_path` and `ae_layout::svg_filter`).

use ae_base::NodeSlot;
use ae_css::parser::serialize_component_values;
use ae_css::{Rgba, parse_color, parse_component_values_str};
use ae_dom::DomError;
use ae_layout::{SvgPreserveAspectRatio, ViewBox, ViewportTransform};
use ae_style::substitute_var;

use super::{Viewport, local_fragment};

#[derive(Clone, Copy)]
pub(super) enum PaintRequest {
    Solid(Rgba),
    /// A paint-server reference; text falls back to refusing it, the vector
    /// pipeline resolves it.
    Server,
    Unsupported,
}

/// Maps percentages and numeric coordinates to one resource's coordinate system.
#[derive(Clone, Copy)]
pub(super) struct Units {
    pub(super) transform: ViewportTransform,
    pub(super) basis: [f64; 2],
}

impl Units {
    pub(super) fn coordinate(self, value: &str, axis: usize) -> Option<f64> {
        let value = value.trim();
        if let Some(percent) = value.strip_suffix('%') {
            return Some(number(percent)? * 0.01 * self.basis[axis]);
        }
        number(value.strip_suffix("px").unwrap_or(value))
    }
}

fn number(raw: &str) -> Option<f64> {
    raw.trim()
        .parse()
        .ok()
        .filter(|value: &f64| value.is_finite())
}

fn fraction(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    let value = if let Some(p) = raw.strip_suffix('%') {
        number(p)? / 100.0
    } else {
        number(raw)?
    };
    Some(value.clamp(0.0, 1.0))
}

impl Viewport<'_> {
    pub(super) fn user_units(&self) -> Units {
        let attr = |key| {
            self.root
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, v)| *v)
        };
        if let Some(view_box) = attr("viewBox").and_then(ViewBox::parse) {
            let preserve = attr("preserveAspectRatio")
                .and_then(SvgPreserveAspectRatio::parse)
                .unwrap_or(SvgPreserveAspectRatio::DEFAULT);
            return Units {
                transform: ViewportTransform::for_viewport(self.bounds, view_box, preserve),
                basis: [view_box.width, view_box.height],
            };
        }
        Units {
            transform: ViewportTransform::IDENTITY,
            basis: [self.bounds.width, self.bounds.height],
        }
    }

    pub(super) fn value(&self, node: NodeSlot, name: &str) -> Result<Option<String>, DomError> {
        if let Some(style) = self.styles.style(node)
            && style.specified.contains(name)
            && let Some(value) = style.get(name)
        {
            return Ok(Some(value.serialize()));
        }
        let Some(raw) = self.document.attribute(node, name)? else {
            return Ok(None);
        };
        if contains_ascii_ignore_case(raw, "var(")
            && let Some(style) = self.styles.style(node)
        {
            let tokens = parse_component_values_str(raw);
            if let Ok(resolved) = substitute_var(&tokens, &style.custom_properties) {
                return Ok(Some(serialize_component_values(&resolved)));
            }
        }
        Ok(Some(raw.to_owned()))
    }

    pub(super) fn opacity(&self, node: NodeSlot, name: &str) -> Result<f32, DomError> {
        #[allow(clippy::cast_possible_truncation)]
        let value = self
            .value(node, name)?
            .as_deref()
            .and_then(fraction)
            .unwrap_or(1.0) as f32;
        Ok(value)
    }

    pub(super) fn fill(
        &self,
        node: NodeSlot,
        inherited: PaintRequest,
    ) -> Result<PaintRequest, DomError> {
        let Some(raw) = self.value(node, "fill")? else {
            return Ok(inherited);
        };
        if raw.trim().eq_ignore_ascii_case("none") {
            return Ok(PaintRequest::Solid(Rgba::TRANSPARENT));
        }
        if let Some(id) = local_fragment(&raw) {
            return Ok(if self.ids.contains_key(&(self.scope, id.as_str())) {
                PaintRequest::Server
            } else {
                PaintRequest::Unsupported
            });
        }
        if let Ok(color) = parse_color(&raw) {
            let current = self
                .styles
                .style(node)
                .map_or(Rgba::BLACK, |style| style.current_color());
            return Ok(PaintRequest::Solid(color.resolve(current, false)));
        }
        Ok(PaintRequest::Unsupported)
    }
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}
