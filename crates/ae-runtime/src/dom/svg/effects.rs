//! SVG 2 §§8.8, 13.4, 14.2 and Filter Effects 1 §§8–10.
//! Resolve resources in the referencing tree, before any output clipping.

use ae_base::NodeSlot;
use ae_css::parser::serialize_component_values;
use ae_css::{Rgba, parse_color, parse_component_values_str};
use ae_dom::DomError;
use ae_layout::{
    PhysicalRect, SvgDiffuseLighting, SvgLinearGradient, SvgPaint, SvgPreserveAspectRatio, SvgRect,
    SvgSpread, ViewBox, ViewportTransform,
};
use ae_style::computed::PropertyValue;
use ae_style::substitute_var;

use super::{Viewport, intersect, is_svg, local_fragment};

#[derive(Clone, Copy)]
pub(super) enum PaintRequest {
    Solid(Rgba),
    Server(NodeSlot),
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

    fn region(self, attrs: [Option<&str>; 4], default: PhysicalRect) -> Option<PhysicalRect> {
        let t = self.transform;
        let mut edges = [default.x, default.y, default.width, default.height];
        for (index, attr) in attrs.into_iter().enumerate() {
            let Some(raw) = attr else { continue };
            let axis = index % 2;
            let scale = [t.scale_x, t.scale_y][axis];
            let offset = if index < 2 {
                [t.translate_x, t.translate_y][axis]
            } else {
                0.0
            };
            edges[index] = self.coordinate(raw, axis)? * scale + offset;
        }
        let [x, y, width, height] = edges;
        edges.iter().all(|n| n.is_finite()).then_some(PhysicalRect {
            x,
            y,
            width,
            height,
        })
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
    fn units(&self, shape: SvgRect, object_box: bool) -> Units {
        if object_box {
            let r = shape.rect;
            return Units {
                transform: ViewportTransform {
                    translate_x: r.x,
                    translate_y: r.y,
                    scale_x: r.width,
                    scale_y: r.height,
                },
                basis: [1.0, 1.0],
            };
        }
        self.user_units()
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

    /// Spec: SVG 2 §13.11 and Filter Effects 1 §9.2. Inherited presentation
    /// attributes participate alongside declarations on the resource itself.
    fn interpolation(
        &self,
        mut node: NodeSlot,
        filters: bool,
        budget: &mut usize,
    ) -> Result<Option<bool>, DomError> {
        let name = if filters {
            "color-interpolation-filters"
        } else {
            "color-interpolation"
        };
        loop {
            let Some(remaining) = budget.checked_sub(1) else {
                return Ok(None);
            };
            *budget = remaining;
            if let Some(value) = self.value(node, name)? {
                match value.trim().to_ascii_lowercase().as_str() {
                    "linearrgb" => return Ok(Some(true)),
                    "srgb" => return Ok(Some(false)),
                    "auto" => break,
                    _ => {}
                }
            }
            let Some(parent) = self.document.parent(node)? else {
                break;
            };
            if self.document.node_type(parent)? != 1 {
                break;
            }
            node = parent;
        }
        Ok(Some(filters))
    }

    fn color(&self, node: NodeSlot, name: &str, default: Rgba) -> Result<Rgba, DomError> {
        let style = self.styles.style(node);
        if let Some(style) = style
            && style.specified.contains(name)
            && let Some(PropertyValue::Color(color)) = style.get(name)
        {
            return Ok(*color);
        }
        let current = style.map_or(Rgba::BLACK, |s| s.current_color());
        Ok(self
            .value(node, name)?
            .as_deref()
            .and_then(|v| parse_color(v).ok())
            .map_or(default, |color| color.resolve(current, false)))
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
            return Ok(self
                .ids
                .get(&(self.scope, id.as_str()))
                .copied()
                .map_or(PaintRequest::Unsupported, PaintRequest::Server));
        }
        if parse_color(&raw).is_ok() {
            return Ok(PaintRequest::Solid(self.color(
                node,
                "fill",
                Rgba::BLACK,
            )?));
        }
        Ok(PaintRequest::Unsupported)
    }

    // References can multiply traversal work independently of document size.
    fn elements(
        &self,
        node: NodeSlot,
        budget: &mut usize,
    ) -> Result<Option<Vec<NodeSlot>>, DomError> {
        let mut result = Vec::new();
        let mut child = self.document.first_child(node)?;
        while let Some(slot) = child {
            let Some(remaining) = budget.checked_sub(1) else {
                return Ok(None);
            };
            *budget = remaining;
            child = self.document.next_sibling(slot)?;
            if self.document.node_type(slot)? == 1 {
                result.push(slot);
            }
        }
        Ok(Some(result))
    }

    /// Spec: SVG 2 §§14.2.2 and 14.2.4. Offsets never decrease. Stop color
    /// and currentColor belong to the stop, independently of the paint target.
    fn gradient(
        &self,
        node: NodeSlot,
        shape: SvgRect,
        budget: &mut usize,
    ) -> Result<Option<SvgPaint>, DomError> {
        let attr = |name| self.document.attribute(node, name);
        if !is_svg(self.document, node, "linearGradient")?
            || attr("gradientTransform")?.is_some()
            || attr("href")?.is_some()
        {
            return Ok(None);
        }
        let units = self.units(shape, attr("gradientUnits")? != Some("userSpaceOnUse"));
        let mut coords = [0.0; 4];
        for (i, name) in ["x1", "y1", "x2", "y2"].into_iter().enumerate() {
            let value = attr(name)?.unwrap_or(if i == 2 { "100%" } else { "0%" });
            let Some(coord) = units.coordinate(value, i % 2) else {
                return Ok(None);
            };
            coords[i] = coord;
        }
        let Some(children) = self.elements(node, budget)? else {
            return Ok(None);
        };
        let mut stops = Vec::new();
        let mut offset = 0.0_f64;
        for child in children {
            if !is_svg(self.document, child, "stop")? {
                continue;
            }
            offset = offset.max(
                self.document
                    .attribute(child, "offset")?
                    .and_then(fraction)
                    .unwrap_or(0.0),
            );
            let mut color = self.color(child, "stop-color", Rgba::BLACK)?;
            color.a *= self.opacity(child, "stop-opacity")?;
            stops.push((offset, color));
        }
        let [x1, y1, x2, y2] = coords;
        if stops.len() < 2 {
            return Ok(Some(SvgPaint::Solid(
                stops.last().map_or(Rgba::TRANSPARENT, |stop| stop.1),
            )));
        }
        let spread = match attr("spreadMethod")? {
            Some("repeat") => SvgSpread::Repeat,
            Some("reflect") => SvgSpread::Reflect,
            _ => SvgSpread::Pad,
        };
        let Some(linear_rgb) = self.interpolation(node, false, budget)? else {
            return Ok(None);
        };
        Ok(Some(SvgPaint::Linear(SvgLinearGradient {
            units: units.transform,
            start: [x1, y1],
            end: [x2, y2],
            stops,
            linear_rgb,
            spread,
        })))
    }

    /// Spec: Filter Effects 1 §§8.3, 9.2, 9.10 and 9.13. The filter
    /// clips the primitive output. A flood can extend beyond its source.
    pub(super) fn paint(
        &self,
        node: NodeSlot,
        shape: SvgRect,
        fill: PaintRequest,
        budget: &mut usize,
    ) -> Result<Option<Operation>, DomError> {
        if self
            .value(node, "mask")?
            .is_some_and(|raw| !raw.trim().is_empty() && !raw.trim().eq_ignore_ascii_case("none"))
        {
            return Ok(None);
        }
        let mut paint = match fill {
            PaintRequest::Solid(color) => SvgPaint::Solid(color),
            PaintRequest::Server(server) => {
                let Some(paint) = self.gradient(server, shape, budget)? else {
                    return Ok(None);
                };
                paint
            }
            PaintRequest::Unsupported => return Ok(None),
        };
        // Spec: SVG 2 §13.3 (`fill-opacity`) and §13.5 (`opacity`) — element
        // opacity multiplies into the painted fill alpha alongside `fill-opacity`.
        let opacity =
            (self.opacity(node, "fill-opacity")? * self.opacity(node, "opacity")?).clamp(0.0, 1.0);
        match &mut paint {
            SvgPaint::Solid(color) => color.a *= opacity,
            SvgPaint::Linear(gradient) => {
                for (_, color) in &mut gradient.stops {
                    color.a *= opacity;
                }
            }
        }
        let mut output = Operation {
            shape: Some(shape),
            paint,
            lighting: None,
        };
        let Some(raw) = self
            .value(node, "filter")?
            .filter(|value| !value.trim().eq_ignore_ascii_case("none"))
        else {
            return Ok(Some(output));
        };
        let Some(id) = local_fragment(&raw) else {
            return Ok(None);
        };
        let Some(&filter) = self.ids.get(&(self.scope, id.as_str())) else {
            // An invalid filter reference leaves the original source visible.
            return Ok(Some(output));
        };
        if !is_svg(self.document, filter, "filter")? {
            return Ok(Some(output));
        }
        let Some(children) = self.elements(filter, budget)? else {
            return Ok(None);
        };
        let [primitive] = children.as_slice() else {
            return Ok(None);
        };
        let units = self.units(
            shape,
            self.document.attribute(filter, "filterUnits")? != Some("userSpaceOnUse"),
        );
        let primitive_units = self.units(
            shape,
            self.document.attribute(filter, "primitiveUnits")? == Some("objectBoundingBox"),
        );
        let attrs = |item| -> Result<_, DomError> {
            Ok([
                self.document.attribute(item, "x")?,
                self.document.attribute(item, "y")?,
                self.document.attribute(item, "width")?,
                self.document.attribute(item, "height")?,
            ])
        };
        let mut region_attrs = attrs(filter)?;
        for (value, default) in region_attrs
            .iter_mut()
            .zip(["-10%", "-10%", "120%", "120%"])
        {
            value.get_or_insert(default);
        }
        let Some(region) = units.region(region_attrs, shape.rect) else {
            return Ok(None);
        };
        let Some(subregion) = primitive_units.region(attrs(*primitive)?, region) else {
            return Ok(None);
        };
        output.shape = intersect(region, subregion).map(|rect| SvgRect {
            rect,
            rx: 0.0,
            ry: 0.0,
        });
        if is_svg(self.document, *primitive, "feFlood")? {
            let mut color = self.color(*primitive, "flood-color", Rgba::BLACK)?;
            color.a *= self.opacity(*primitive, "flood-opacity")?;
            output.paint = SvgPaint::Solid(color);
        } else if is_svg(self.document, *primitive, "feDiffuseLighting")? {
            let Some(light) = self.lighting(*primitive, shape, region, primitive_units, budget)?
            else {
                return Ok(None);
            };
            output.lighting = Some(light);
        } else {
            return Ok(None);
        }
        Ok(Some(output))
    }

    /// Spec: Filter Effects 1 §§9.10 and 10.2. Only a single point light
    /// using the source graphic's alpha is supported by this pass.
    fn lighting(
        &self,
        node: NodeSlot,
        source: SvgRect,
        region: PhysicalRect,
        units: Units,
        budget: &mut usize,
    ) -> Result<Option<SvgDiffuseLighting>, DomError> {
        if !matches!(
            self.document.attribute(node, "in")?,
            None | Some("SourceGraphic" | "SourceAlpha")
        ) || self.document.attribute(node, "kernelUnitLength")?.is_some()
        {
            return Ok(None);
        }
        let Some(lights) = self.elements(node, budget)? else {
            return Ok(None);
        };
        let [point] = lights.as_slice() else {
            return Ok(None);
        };
        if !is_svg(self.document, *point, "fePointLight")? {
            return Ok(None);
        }
        let mut light = [0.0; 3];
        for (axis, attr) in ["x", "y", "z"].into_iter().enumerate() {
            light[axis] = self
                .document
                .attribute(*point, attr)?
                .and_then(number)
                .unwrap_or(0.0);
        }
        let surface_scale = self
            .document
            .attribute(node, "surfaceScale")?
            .and_then(number)
            .unwrap_or(1.0);
        let diffuse_constant = self
            .document
            .attribute(node, "diffuseConstant")?
            .and_then(number)
            .filter(|value| *value >= 0.0)
            .unwrap_or(1.0);
        let Some(linear_rgb) = self.interpolation(node, true, budget)? else {
            return Ok(None);
        };
        Ok(Some(SvgDiffuseLighting {
            source,
            region,
            units: units.transform,
            light,
            surface_scale,
            diffuse_constant,
            color: self.color(node, "lighting-color", Rgba::WHITE)?,
            linear_rgb,
        }))
    }
}

pub(super) struct Operation {
    pub shape: Option<SvgRect>,
    pub paint: SvgPaint,
    pub lighting: Option<SvgDiffuseLighting>,
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}
