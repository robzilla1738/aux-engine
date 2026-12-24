//! Spec: SVG 2 §§5.5, 11.2, 11.5.1 and CSS Display 3 Appendix B.2.
//! Inheritance follows the SVG tree even when a tspan contributes only
//! its children. The current text position is shared across those children.

use ae_base::NodeSlot;
use ae_css::{LengthPercentage, LengthUnit, Rgba, parse_component_values_str};
use ae_dom::DomError;
use ae_layout::{SampledSvgPath, SvgDraw, SvgTextRun, ViewportTransform};
use ae_style::{ComputedStyle, PropertyValue};

use super::effects::{PaintRequest, Units};
use super::{LayoutTreeError, SVG_NAMESPACE_URI, Viewport, is_svg};

#[derive(Clone, Copy)]
pub(super) struct Presentation<'a> {
    pub(super) fill: PaintRequest,
    family: Option<&'a str>,
    size: Option<f64>,
    fill_opacity: f32,
    opacity: f32,
    visible: bool,
}

/// Where laid-out runs go.
pub(super) enum TextSink<'a> {
    /// Glyph runs, painted through the font provider.
    Runs(&'a mut Vec<SvgDraw>),
    /// Runs with the element whose characters each one holds, to be outlined.
    Outlines(&'a mut Vec<(NodeSlot, SvgTextRun)>),
}

impl TextSink<'_> {
    /// The glyph color. Outlines take their paint from the walk.
    fn color(&self, presentation: Presentation<'_>, unsupported: &mut usize) -> Rgba {
        match self {
            Self::Runs(_) => resolved_fill_color(presentation, unsupported),
            Self::Outlines(_) => Rgba::BLACK,
        }
    }

    fn push(
        &mut self,
        parent: NodeSlot,
        run: SvgTextRun,
        presentation: Presentation<'_>,
        color: Rgba,
    ) {
        match self {
            Self::Runs(draws) => {
                if presentation.visible && color.a > 0.0 {
                    draws.push(SvgDraw::Text(Box::new(run)));
                }
            }
            // The walk applies visibility; hidden glyphs still have a box.
            Self::Outlines(runs) => runs.push((parent, run)),
        }
    }
}

impl Default for Presentation<'_> {
    fn default() -> Self {
        Self {
            fill: PaintRequest::Solid(Rgba::BLACK),
            family: None,
            size: None,
            fill_opacity: 1.0,
            opacity: 1.0,
            visible: true,
        }
    }
}

impl Presentation<'_> {
    fn text_style(self, computed: &ComputedStyle, fill: Rgba) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        for key in [
            "font-family",
            "font-size",
            "font-style",
            "font-weight",
            "font-stretch",
            "font-kerning",
            "font-feature-settings",
            "letter-spacing",
            "word-spacing",
            "direction",
            "unicode-bidi",
        ] {
            if let Some(value) = computed.get(key) {
                style.properties.insert(key, value.clone());
            }
        }
        if let Some(family) = self.family {
            style.properties.insert(
                "font-family",
                PropertyValue::Tokens(parse_component_values_str(family)),
            );
        }
        if let Some(size) = self.size {
            style.properties.insert(
                "font-size",
                PropertyValue::LengthPercentage(LengthPercentage::Length(size, LengthUnit::Px)),
            );
        }
        style.properties.insert("color", PropertyValue::Color(fill));
        style
    }
}

#[derive(Default)]
struct Cursor {
    x: f64,
    y: f64,
    started: bool,
    space: bool,
}

impl Cursor {
    /// CSS Text 3 §4.1. Collapse spaces across text node and tspan
    /// boundaries. Defer the last space until a following character exists.
    fn collapse(&mut self, raw: &str) -> String {
        let mut text = String::new();
        for ch in raw.chars() {
            if matches!(ch, ' ' | '\t' | '\r' | '\n') {
                self.space = self.started;
            } else {
                if self.space {
                    text.push(' ');
                    self.space = false;
                }
                text.push(ch);
                self.started = true;
            }
        }
        text
    }
}

fn resolved_fill_color(presentation: Presentation<'_>, unsupported: &mut usize) -> Rgba {
    let mut color = if let PaintRequest::Solid(color) = presentation.fill {
        color
    } else {
        *unsupported += 1;
        Rgba::TRANSPARENT
    };
    color.a *= presentation.opacity * presentation.fill_opacity;
    color
}

impl<'a> Viewport<'a> {
    pub(super) fn contents(&self, node: NodeSlot) -> Result<bool, DomError> {
        Ok(self.value(node, "display")?.as_deref() == Some("contents"))
    }

    pub(super) fn presentation(
        &self,
        node: NodeSlot,
        mut parent: Presentation<'a>,
        boxless: bool,
    ) -> Result<Presentation<'a>, DomError> {
        parent.fill = self.fill(node, parent.fill)?;
        let specified = |key: &str| {
            self.styles
                .style(node)
                .is_some_and(|s| s.specified.contains(key))
        };
        if let Some(value) = self.smil_value(node, "font-family") {
            parent.family = Some(value);
        } else if specified("font-family") {
            parent.family = None;
        } else if let Some(value) = self.document.attribute(node, "font-family")? {
            parent.family = Some(value);
        }
        if let Some(value) = self.smil_value(node, "font-size") {
            let raw = value.trim();
            if let Ok(px) = raw.strip_suffix("px").unwrap_or(raw).parse::<f64>()
                && px.is_finite()
                && px >= 0.0
            {
                parent.size = Some(px);
            }
        } else if specified("font-size") {
            parent.size = None;
        } else if let Some(value) = self.document.attribute(node, "font-size")? {
            let raw = value.trim();
            if let Ok(px) = raw.strip_suffix("px").unwrap_or(raw).parse::<f64>()
                && px.is_finite()
                && px >= 0.0
            {
                parent.size = Some(px);
            }
        }
        if let Some(visibility) = self.value(node, "visibility")? {
            parent.visible = visibility == "visible";
        }
        if self.smil_value(node, "fill-opacity").is_some()
            || specified("fill-opacity")
            || self.document.attribute(node, "fill-opacity")?.is_some()
        {
            parent.fill_opacity = self.opacity(node, "fill-opacity")?;
        }
        if !boxless {
            parent.opacity *= self.opacity(node, "opacity")?;
        }
        Ok(parent)
    }

    /// SVG 2 §5.5. Resolve a local text instance in the tree of the use.
    /// Referencing a different graphics type needs its own layout algorithm.
    pub(super) fn use_text(
        &self,
        node: NodeSlot,
        parent: Presentation<'a>,
        budget: &mut usize,
        draws: &mut Vec<SvgDraw>,
        unsupported: &mut usize,
    ) -> Result<(), LayoutTreeError> {
        let href = self
            .document
            .attribute(node, "href")?
            .or(self.document.get_attribute_ns(
                node,
                Some("http://www.w3.org/1999/xlink"),
                "href",
            )?)
            .or(self.document.attribute(node, "xlink:href")?);
        let Some(href) = href else { return Ok(()) };
        let Some(id) = href.trim().strip_prefix('#') else {
            *unsupported += 1;
            return Ok(());
        };
        let Some(&target) = self.ids.get(&(self.scope, id)) else {
            return Ok(());
        };
        if !is_svg(self.document, target, "text")? || self.has_transform(target, false)? {
            *unsupported += 1;
            return Ok(());
        }
        if self.hidden(target) || self.contents(target)? {
            return Ok(());
        }
        let mut offset = [0.0; 2];
        if !self.contents(node)? {
            let units = self.user_units();
            for (axis, key) in ["x", "y"].iter().enumerate() {
                if let Some(raw) = self.value(node, key)? {
                    let Some(value) = units.coordinate(&raw, axis) else {
                        *unsupported += 1;
                        return Ok(());
                    };
                    offset[axis] = value;
                }
            }
        }
        self.draw_text(
            target,
            self.presentation(target, parent, false)?,
            offset,
            budget,
            &mut TextSink::Runs(draws),
            unsupported,
        )
    }

    /// The glyph outlines of the `text` element `node` as path data in user
    /// units, one piece per run of characters of the same element. `None`,
    /// counted in `unsupported`, when the text cannot be reproduced.
    pub(super) fn text_outlines(
        &self,
        node: NodeSlot,
        budget: &mut usize,
        unsupported: &mut usize,
    ) -> Result<Option<Vec<(NodeSlot, String)>>, LayoutTreeError> {
        let mut runs = Vec::new();
        let before = *unsupported;
        self.draw_text(
            node,
            self.inherited_presentation(node)?,
            [0.0; 2],
            budget,
            &mut TextSink::Outlines(&mut runs),
            unsupported,
        )?;
        if *unsupported > before {
            return Ok(None);
        }
        let mut pieces: Vec<(NodeSlot, String)> = Vec::new();
        for (parent, run) in runs {
            let Some(data) = run.outline_path(self.fonts) else {
                *unsupported += 1;
                return Ok(None);
            };
            match pieces.last_mut() {
                Some((last, joined)) if *last == parent => joined.push_str(&data),
                _ => pieces.push((parent, data)),
            }
        }
        Ok(Some(pieces))
    }

    /// The presentation `node` computes from its ancestors and itself.
    pub(super) fn inherited_presentation(
        &self,
        node: NodeSlot,
    ) -> Result<Presentation<'a>, DomError> {
        let mut chain = vec![node];
        let mut cursor = self.document.parent(node)?;
        while let Some(parent) = cursor {
            if self.document.node_type(parent)? != 1
                || self.document.element_namespace_uri(parent)? != Some(SVG_NAMESPACE_URI)
            {
                break;
            }
            chain.push(parent);
            cursor = self.document.parent(parent)?;
        }
        chain
            .into_iter()
            .rev()
            .try_fold(Presentation::default(), |inherited, element| {
                self.presentation(element, inherited, false)
            })
    }

    /// Whether glyph runs cannot paint the `text` element `node` as authored:
    /// it or a span strokes, fills with a paint server, transforms, clips,
    /// masks, or filters.
    pub(super) fn text_needs_outlines(&self, node: NodeSlot) -> Result<bool, DomError> {
        let mut pending = vec![node];
        while let Some(element) = pending.pop() {
            if self.isolates(element)? || self.has_transform(element, false)? {
                return Ok(true);
            }
            if self
                .value(element, "stroke")?
                .is_some_and(|stroke| stroke.trim() != "none")
                || self
                    .value(element, "fill")?
                    .is_some_and(|fill| fill.trim_start().starts_with("url("))
            {
                return Ok(true);
            }
            let mut child = self.document.first_child(element)?;
            while let Some(slot) = child {
                child = self.document.next_sibling(slot)?;
                if self.document.node_type(slot)? == 1 {
                    pending.push(slot);
                }
            }
        }
        Ok(false)
    }

    /// SVG 2 §§11.2.1–11.2.2. Absolute and relative positions set the
    /// shared pen, while a baseline shift ends at the current span's end.
    fn position(
        &self,
        node: NodeSlot,
        units: Units,
        cursor: &mut Cursor,
        mut shift: f64,
    ) -> Result<Option<f64>, DomError> {
        if self.content_unsupported(node, units)? {
            return Ok(None);
        }
        let mut x = cursor.x;
        let mut y = cursor.y;
        for (key, axis) in [
            ("x", 0),
            ("y", 1),
            ("dx", 0),
            ("dy", 1),
            ("baseline-shift", 1),
        ] {
            if let Some(raw) = self.value(node, key)? {
                let Some(value) = units.coordinate(&raw, axis) else {
                    return Ok(None);
                };
                match key {
                    "x" => x = value,
                    "y" => y = value,
                    "dx" => x += value,
                    "dy" => y += value,
                    _ => shift += value,
                }
            }
        }
        cursor.x = x;
        cursor.y = y;
        Ok(Some(shift))
    }

    /// Whether text layout cannot place or paint `node`. Outlines take any
    /// transform, stroke, and effect through the walk.
    fn content_unsupported(&self, node: NodeSlot, units: Units) -> Result<bool, DomError> {
        let rejected: &[&str] = if units.outlines {
            &["rotate"]
        } else {
            &["rotate", "filter", "clip-path", "stroke"]
        };
        if !units.outlines && self.has_transform(node, false)? {
            return Ok(true);
        }
        for name in rejected {
            if self.value(node, name)?.is_some_and(|s| s != "none") {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn collect_text_path_segments<'b>(
        &self,
        node: NodeSlot,
        presentation: Presentation<'b>,
        budget: &mut usize,
        unsupported: &mut usize,
    ) -> Result<Vec<(String, NodeSlot, Presentation<'b>)>, LayoutTreeError>
    where
        Self: 'b,
    {
        let mut local_pen = Cursor::default();
        let mut segments: Vec<(String, NodeSlot, Presentation<'b>)> = Vec::new();
        let mut stack = vec![(self.document.first_child(node)?, node, presentation)];
        while let Some((Some(child), parent, pres)) = stack.pop() {
            let Some(remaining) = budget.checked_sub(1) else {
                *unsupported += 1;
                return Ok(Vec::new());
            };
            *budget = remaining;
            if let Some(next) = self.document.next_sibling(child)? {
                stack.push((Some(next), parent, pres));
            }
            match self.document.node_type(child)? {
                1 if self.document.element_namespace_uri(child)? == Some(SVG_NAMESPACE_URI) => {
                    if self.hidden(child) {
                        continue;
                    }
                    match self.document.element_local_name(child)? {
                        "tspan" | "a" => {
                            let contents = self.contents(child)?;
                            let style = self.presentation(child, pres, contents)?;
                            if let Some(first) = self.document.first_child(child)? {
                                stack.push((Some(first), child, style));
                            }
                        }
                        "title" | "desc" | "metadata" | "animate" | "set" | "animateTransform"
                        | "animateMotion" | "mpath" | "discard" => {}
                        _ => *unsupported += 1,
                    }
                }
                3 => {
                    let raw = self.document.character_data(child)?;
                    let Some(remaining) = budget.checked_sub(raw.len()) else {
                        *unsupported += 1;
                        return Ok(Vec::new());
                    };
                    *budget = remaining;
                    let text = local_pen.collapse(raw);
                    if !text.is_empty() && pres.size != Some(0.0) {
                        segments.push((text, parent, pres));
                    }
                }
                _ => {}
            }
        }
        Ok(segments)
    }

    fn text_path_extra_spacing(
        &self,
        target_len: f64,
        segments: &[(String, NodeSlot, Presentation<'_>)],
        scale: f64,
    ) -> Result<f64, LayoutTreeError> {
        let mut natural_len = 0.0_f64;
        let mut cluster_count = 0usize;
        for (text, parent, pres) in segments {
            let Some(style) = self.styles.style(*parent) else {
                return Err(LayoutTreeError::MissingStyle(*parent));
            };
            let (adv, count) = SvgTextRun::measure_clusters(
                text,
                &pres.text_style(style, Rgba::BLACK),
                self.fonts,
                scale,
            )?;
            natural_len += adv;
            cluster_count += count;
        }
        if cluster_count > 1 {
            let gaps = u32::try_from(cluster_count - 1).unwrap_or(u32::MAX);
            Ok((target_len - natural_len) / f64::from(gaps))
        } else {
            Ok(0.0)
        }
    }

    /// Spec: SVG 2 §11.6 (`<textPath>`) & §11.7.1 (`textLength` spacing).
    #[allow(clippy::too_many_arguments)]
    fn draw_text_path<'b>(
        &self,
        node: NodeSlot,
        parent_text: NodeSlot,
        presentation: Presentation<'b>,
        units: Units,
        perp_dy: f64,
        budget: &mut usize,
        out: &mut TextSink<'_>,
        unsupported: &mut usize,
    ) -> Result<(), LayoutTreeError>
    where
        Self: 'b,
    {
        if self.content_unsupported(node, units)? {
            *unsupported += 1;
            return Ok(());
        }
        let Some(href) = self.use_href_attr(node)? else {
            return Ok(());
        };
        let Some(id) = href.trim().strip_prefix('#') else {
            *unsupported += 1;
            return Ok(());
        };
        let Some(&target) = self.ids.get(&(self.scope, id)) else {
            return Ok(());
        };
        if !is_svg(self.document, target, "path")? {
            *unsupported += 1;
            return Ok(());
        }
        let Some(d) = self.document.attribute(target, "d")? else {
            return Ok(());
        };
        let sampled = SampledSvgPath::from_path_data(d);
        if sampled.total_length() <= 0.0 {
            return Ok(());
        }
        let mut distance = self.text_path_start_offset(node, units, sampled.total_length())?;
        let target_text_length = self
            .document
            .attribute(node, "textLength")?
            .or(self.document.attribute(parent_text, "textLength")?)
            .and_then(|raw| units.coordinate(raw, 0))
            .filter(|&len| len > 0.0);
        let segments = self.collect_text_path_segments(node, presentation, budget, unsupported)?;
        if segments.is_empty() {
            return Ok(());
        }
        let map = units.transform;
        let extra_spacing = match target_text_length {
            Some(target_len) => self.text_path_extra_spacing(target_len, &segments, map.scale_x)?,
            None => 0.0,
        };
        for (text, parent, pres) in segments {
            let Some(style) = self.styles.style(parent) else {
                return Err(LayoutTreeError::MissingStyle(parent));
            };
            let color = out.color(pres, unsupported);
            let runs = SvgTextRun::shape_along_path(
                &text,
                pres.text_style(style, color),
                self.fonts,
                &sampled,
                &mut distance,
                perp_dy,
                extra_spacing,
                map,
            )?;
            for run in runs {
                out.push(parent, run, pres, color);
            }
        }
        Ok(())
    }

    fn text_path_start_offset(
        &self,
        node: NodeSlot,
        units: Units,
        total_length: f64,
    ) -> Result<f64, DomError> {
        let Some(raw) = self.document.attribute(node, "startOffset")? else {
            return Ok(0.0);
        };
        let trimmed = raw.trim();
        if let Some(pct) = trimmed.strip_suffix('%') {
            return Ok(pct
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .map_or(0.0, |p| p * 0.01 * total_length));
        }
        Ok(units.coordinate(trimmed, 0).unwrap_or(0.0))
    }

    pub(super) fn draw_text(
        &self,
        root: NodeSlot,
        context: Presentation<'a>,
        offset: [f64; 2],
        budget: &mut usize,
        out: &mut TextSink<'_>,
        unsupported: &mut usize,
    ) -> Result<(), LayoutTreeError> {
        let mut units = self.user_units();
        if matches!(out, TextSink::Outlines(_)) {
            units.transform = ViewportTransform::IDENTITY;
            units.outlines = true;
        }
        let map = units.transform;
        let mut pen = Cursor::default();
        let Some(shift) = self.position(root, units, &mut pen, 0.0)? else {
            *unsupported += 1;
            return Ok(());
        };
        if (map.scale_x - map.scale_y).abs() > f64::EPSILON {
            *unsupported += 1;
            return Ok(());
        }
        let mut pending = vec![(self.document.first_child(root)?, root, context, shift)];
        while let Some((Some(node), parent, presentation, shift)) = pending.pop() {
            let Some(remaining) = budget.checked_sub(1) else {
                *unsupported += 1;
                return Ok(());
            };
            *budget = remaining;
            if let Some(next) = self.document.next_sibling(node)? {
                pending.push((Some(next), parent, presentation, shift));
            }
            match self.document.node_type(node)? {
                1 if self.document.element_namespace_uri(node)? == Some(SVG_NAMESPACE_URI) => {
                    if self.hidden(node) {
                        continue;
                    }
                    match self.document.element_local_name(node)? {
                        "tspan" | "a" => {}
                        "textPath" => {
                            let style =
                                self.presentation(node, presentation, self.contents(node)?)?;
                            self.draw_text_path(
                                node,
                                root,
                                style,
                                units,
                                pen.y - shift,
                                budget,
                                out,
                                unsupported,
                            )?;
                            continue;
                        }
                        "title" | "desc" | "metadata" | "animate" | "set" | "animateTransform"
                        | "animateMotion" | "mpath" | "discard" => continue,
                        _ => {
                            *unsupported += 1;
                            continue;
                        }
                    }
                    let contents = self.contents(node)?;
                    let style = self.presentation(node, presentation, contents)?;
                    let baseline = if contents {
                        shift
                    } else if let Some(value) = self.position(node, units, &mut pen, shift)? {
                        value
                    } else {
                        *unsupported += 1;
                        continue;
                    };
                    if let Some(first) = self.document.first_child(node)? {
                        pending.push((Some(first), node, style, baseline));
                    }
                }
                3 => {
                    let raw = self.document.character_data(node)?;
                    let Some(remaining) = budget.checked_sub(raw.len()) else {
                        *unsupported += 1;
                        return Ok(());
                    };
                    *budget = remaining;
                    let text = pen.collapse(raw);
                    if text.is_empty() || presentation.size == Some(0.0) {
                        continue;
                    }
                    let Some(style) = self.styles.style(parent) else {
                        return Err(LayoutTreeError::MissingStyle(parent));
                    };
                    let color = out.color(presentation, unsupported);
                    let run = SvgTextRun::shape(
                        &text,
                        presentation.text_style(style, color),
                        self.fonts,
                        (pen.x + offset[0]) * map.scale_x + map.translate_x,
                        (pen.y + offset[1] - shift) * map.scale_y + map.translate_y,
                        map.scale_x,
                    )?;
                    pen.x += run.advance() / map.scale_x;
                    out.push(parent, run, presentation, color);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Computes user-space `(x, y)` start positions for every addressable UTF-16
/// code unit rendered within `target` (an SVG `<text>` or `<tspan>` element),
/// flattening `display: contents` `<tspan>` children per SVG 2 §11.15.2 and
/// CSS Display 3 Appendix B.2.
///
/// # Errors
/// Returns [`LayoutTreeError`] when DOM traversal encounters an invalid node slot.
#[allow(clippy::too_many_lines)]
pub fn text_char_positions(
    document: &ae_dom::Document,
    styles: &ae_render_tree::StyleMap,
    fonts: &ae_text::FontSet,
    target: NodeSlot,
) -> Result<Vec<(f64, f64)>, LayoutTreeError> {
    let mut text_root = None;
    let mut cursor_anc = Some(target);
    while let Some(node) = cursor_anc {
        if document.node_type(node)? == 1 {
            if styles.style(node).is_some_and(|s| {
                matches!(
                    s.get("display"),
                    Some(PropertyValue::Keyword(kw)) if kw.eq_ignore_ascii_case("none")
                )
            }) {
                return Ok(Vec::new());
            }
            if is_svg(document, node, "text")? {
                text_root = Some(node);
                break;
            }
        }
        cursor_anc = document.parent(node)?;
    }
    let Some(root) = text_root else {
        return Ok(Vec::new());
    };
    let ids = std::collections::HashMap::new();
    let smil = super::smil::SmilOverrides::default();
    let viewport = Viewport {
        document,
        styles,
        fonts,
        scope: None,
        ids: &ids,
        smil: &smil,
        root: Vec::new(),
        bounds: ae_layout::PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 150.0,
        },
        image_size: &|_| None,
    };
    if viewport.hidden(root) {
        return Ok(Vec::new());
    }
    let units = viewport.user_units();
    let mut pen = Cursor::default();
    let shift = viewport
        .position(root, units, &mut pen, 0.0)?
        .unwrap_or(0.0);
    let context = viewport.presentation(root, Presentation::default(), false)?;
    let root_matches = root == target;
    let mut out = Vec::new();
    let mut budget = 65_536usize;
    let mut pending = vec![(
        document.first_child(root)?,
        root,
        context,
        shift,
        root_matches,
    )];
    while let Some((Some(node), parent, presentation, shift, in_target)) = pending.pop() {
        let Some(rem) = budget.checked_sub(1) else {
            break;
        };
        budget = rem;
        if let Some(next) = document.next_sibling(node)? {
            pending.push((Some(next), parent, presentation, shift, in_target));
        }
        match document.node_type(node)? {
            1 if document.element_namespace_uri(node)? == Some(SVG_NAMESPACE_URI) => {
                if viewport.hidden(node) {
                    continue;
                }
                match document.element_local_name(node)? {
                    "tspan" | "a" => {}
                    _ => continue,
                }
                let child_in_target = in_target || node == target;
                let contents = viewport.contents(node)?;
                let pres = viewport.presentation(node, presentation, contents)?;
                let baseline = if contents {
                    shift
                } else {
                    viewport
                        .position(node, units, &mut pen, shift)?
                        .unwrap_or(shift)
                };
                if let Some(first) = document.first_child(node)? {
                    pending.push((Some(first), node, pres, baseline, child_in_target));
                }
            }
            3 => {
                let raw = document.character_data(node)?;
                let Some(rem) = budget.checked_sub(raw.len()) else {
                    break;
                };
                budget = rem;
                let text = pen.collapse(raw);
                if text.is_empty() {
                    continue;
                }
                let Some(style) = styles.style(parent) else {
                    continue;
                };
                for ch in text.chars() {
                    let pos = (pen.x, pen.y - shift);
                    if in_target {
                        for _ in 0..ch.len_utf16() {
                            out.push(pos);
                        }
                    }
                    if presentation.size != Some(0.0) {
                        let mut buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut buf);
                        if let Ok(run) = SvgTextRun::shape(
                            s,
                            presentation.text_style(style, Rgba::BLACK),
                            fonts,
                            pen.x,
                            pen.y - shift,
                            1.0,
                        ) {
                            pen.x += run.advance();
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}
