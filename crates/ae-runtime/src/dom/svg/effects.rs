//! SVG text presentation resolution: paint requests, opacities, and the
//! user-unit mapping of the viewport (SVG 2 §§8.8 and 13.4). Shape, gradient,
//! and filter resolution live in the single vector pipeline
//! (`ae_layout::svg_path` and `ae_layout::svg_filter`).

use ae_base::NodeSlot;
use ae_css::filter::parse_filter_value_list;
use ae_css::parser::serialize_component_values;
use ae_css::values::ValueContext;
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
    /// Text lays out in user units and is drawn from its glyph outlines, which
    /// take any paint, transform, and effect a shape does.
    pub(super) outlines: bool,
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

impl<'a> Viewport<'a> {
    /// The SMIL-animated value of `name` on `node`, when one applies.
    pub(super) fn smil_value(&self, node: NodeSlot, name: &str) -> Option<&'a str> {
        let smil: &'a super::smil::SmilOverrides = self.smil;
        smil.value(node, name)
    }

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
                outlines: false,
            };
        }
        Units {
            transform: ViewportTransform::IDENTITY,
            basis: [self.bounds.width, self.bounds.height],
            outlines: false,
        }
    }

    pub(super) fn value(&self, node: NodeSlot, name: &str) -> Result<Option<String>, DomError> {
        if let Some(value) = self.smil_value(node, name) {
            return Ok(Some(value.to_owned()));
        }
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

    /// The element's `filter` with lengths in px, or `None` for `none` and for
    /// an attribute outside the grammar.
    ///
    /// Spec: Filter Effects 1 §5.
    pub(super) fn used_filter(&self, node: NodeSlot) -> Result<Option<String>, DomError> {
        let Some(raw) = self.value(node, "filter")? else {
            return Ok(None);
        };
        let Some(list) = parse_filter_value_list(&parse_component_values_str(&raw)) else {
            return Ok(None);
        };
        let style = self.styles.style(node);
        let mut values = match style.map(|style| (style.viewport_width, style.viewport_height)) {
            Some((Some(width), Some(height))) if width > 0.0 && height > 0.0 => {
                ValueContext::with_viewport(width, height)
            }
            _ => ValueContext::default(),
        };
        let color = style.map_or(Rgba::BLACK, |style| style.current_color());
        if let Some(style) = style {
            values.root_font_size = style.root_font_size_px.unwrap_or(values.root_font_size);
            values.font_size = style.font_size_px().unwrap_or(values.font_size);
            values.root_metrics = style.root_metrics().unwrap_or_default();
        }
        let used: Option<Vec<String>> = list
            .iter()
            .map(|function| Some(function.resolve(&values, color)?.to_string()))
            .collect();
        // A function that depends on more than fonts and the viewport stays
        // as written, and the draw collection counts it.
        let used = used.map_or(raw, |used| used.join(" "));
        Ok(Some(used).filter(|used| !used.is_empty()))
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
