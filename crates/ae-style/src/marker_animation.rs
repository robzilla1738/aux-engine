//! CSS Animations 1 §§3–4. Sample `@keyframes` declarations on the document
//! timeline. The caller owns the name map for the originating tree scope.

use std::fmt::Write as _;
use std::sync::Arc;

use ae_css::animation::{
    AnimationDirection, AnimationFillMode, AnimationName, AnimationParseError, AnimationPlayState,
    AnimationTiming, EasingFunction, StepPosition, parse_animation_delay,
    parse_animation_direction, parse_animation_duration, parse_animation_fill_mode,
    parse_animation_iteration_count, parse_animation_name, parse_animation_play_state,
    parse_animation_shorthand, parse_animation_timing_function,
};
use ae_css::parser::{
    parse_component_values_str, serialize_component_values, trim_whitespace_slice,
};
use ae_css::stylesheet::KeyframesRule;
use ae_css::{ComponentValue, Token};

use crate::scroll_timeline::AnimationTimeline;
use crate::{ComputedStyle, PropertyValue};

#[derive(Debug, Clone, PartialEq)]
enum MarkerValue {
    Literal(String),
    Deferred(Vec<ComponentValue>),
}

impl MarkerValue {
    fn parse(values: &[ComponentValue]) -> Option<Self> {
        if values.iter().any(|value| {
            matches!(
                value, ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("var")
            )
        }) {
            Some(Self::Deferred(values.to_vec()))
        } else {
            marker_text(values).map(Self::Literal)
        }
    }

    fn resolve(&self, style: &ComputedStyle) -> Option<String> {
        match self {
            Self::Literal(css) => Some(css.clone()),
            Self::Deferred(values) => {
                let tokens = crate::substitute_var(values, &style.custom_properties).ok()?;
                marker_text(&tokens)
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Frame {
    offset: f64,
    marker: Option<Arc<MarkerValue>>,
    declarations: Vec<ae_css::parser::RawDeclaration>,
    easing: Option<Arc<EasingFunction>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MarkerAnimation {
    frames: Vec<Frame>,
}

impl MarkerAnimation {
    /// Spec: CSS Animations 1 §3. Duplicate offsets cascade in source order
    /// per property. Missing endpoints represent the underlying style.
    pub(crate) fn parse(rule: &KeyframesRule) -> Option<(String, Self)> {
        if rule.name.is_empty() {
            return None;
        }
        let mut frames = vec![
            Frame::default(),
            Frame {
                offset: 1.0,
                ..Frame::default()
            },
        ];
        for block in &rule.keyframes {
            let mut frame = Frame::default();
            for decl in block.declarations.iter().filter(|item| !item.important) {
                if decl.name.eq_ignore_ascii_case("list-style-type") {
                    if let Some(value) = MarkerValue::parse(&decl.value) {
                        frame.marker = Some(Arc::new(value));
                    }
                } else if decl.name.eq_ignore_ascii_case("animation-timing-function") {
                    if let Ok(values) = parse_animation_timing_function(&decl.value) {
                        frame.easing = values.into_iter().next().map(Arc::new);
                    }
                } else if !decl.name.to_ascii_lowercase().starts_with("animation-")
                    && !decl.name.eq_ignore_ascii_case("animation")
                {
                    frame.declarations.push(decl.clone());
                }
            }
            for &offset in &block.offsets {
                if (0.0..=1.0).contains(&offset) {
                    frames.push(Frame {
                        offset: offset.max(0.0),
                        ..frame.clone()
                    });
                }
            }
        }
        frames.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        let mut merged: Vec<Frame> = Vec::new();
        for frame in frames {
            if let Some(last) = merged
                .last_mut()
                .filter(|item| item.offset.total_cmp(&frame.offset).is_eq())
            {
                if frame.marker.is_some() {
                    last.marker = frame.marker;
                }
                if !frame.declarations.is_empty() {
                    last.declarations.extend(frame.declarations);
                }
                if frame.easing.is_some() {
                    last.easing = frame.easing;
                }
            } else {
                merged.push(frame);
            }
        }
        merged.retain(|frame| {
            frame.marker.is_some()
                || !frame.declarations.is_empty()
                || frame.offset <= 0.0
                || frame.offset >= 1.0
        });
        Some((rule.name.clone(), Self { frames: merged }))
    }

    /// Spec: Web Animations 1 §§5.2, 5.3.3. Only keyframes for this
    /// property form intervals. Discrete values switch at eased progress ½.
    ///
    /// Markers paint only for a `paused` animation (see [`sample`]), whose
    /// local time this tier freezes at the timeline origin — so the sample is
    /// taken at `t = 0` and the authored delay shifts it.
    fn at(&self, style: &ComputedStyle, timing: &AnimationTiming) -> Option<String> {
        let (progress, before) = directed_progress(timing, 0.0)?;
        let split = self
            .frames
            .partition_point(|frame| frame.offset <= progress);
        let end = split.min(self.frames.len().checked_sub(1)?);
        let a = self.frames.get(end.checked_sub(1)?)?;
        let b = self.frames.get(end)?;
        let local = (progress - a.offset) / (b.offset - a.offset);
        let easing = a.easing.as_deref().unwrap_or(&timing.timing_function);
        let frame = if eased(easing, local, before)? < 0.5 {
            a
        } else {
            b
        };
        frame.marker.as_ref()?.resolve(style)
    }

    /// Declarations the animation supplies at `time_ms`, in milliseconds since
    /// the document timeline origin.
    ///
    /// Spec: CSS Animations 1 §§4.9–4.10 and Web Animations 1 §§5.2–5.4. The
    /// animation contributes nothing outside its active interval unless
    /// `animation-fill-mode` keeps an end frame.
    fn declarations_at_time(
        &self,
        style: &ComputedStyle,
        timing: &AnimationTiming,
        timeline: &AnimationTimeline,
        time_ms: f64,
    ) -> Vec<ae_css::parser::RawDeclaration> {
        let Some((progress, before)) = progress_for_timeline(timing, timeline, time_ms) else {
            return Vec::new();
        };
        let split = self
            .frames
            .partition_point(|frame| frame.offset <= progress);
        let Some(max_idx) = self.frames.len().checked_sub(1) else {
            return Vec::new();
        };
        let end = split.min(max_idx);
        let Some(prev_idx) = end.checked_sub(1) else {
            return Vec::new();
        };
        let (Some(a), Some(b)) = (self.frames.get(prev_idx), self.frames.get(end)) else {
            return Vec::new();
        };
        let span = b.offset - a.offset;
        let local = if span.abs() <= f64::EPSILON {
            0.0
        } else {
            (progress - a.offset) / span
        };
        let easing = a.easing.as_deref().unwrap_or(&timing.timing_function);
        let Some(e) = eased(easing, local, before) else {
            return Vec::new();
        };
        let frame = if e < 0.5 { a } else { b };
        let mut declarations = frame.declarations.clone();
        // Spec: Web Animations 1 §§5.3.2–5.3.3, §6.1; CSS Color 4 §12;
        // CSS Backgrounds 3 §7.4. Only keyframes declaring a given property
        // form its interpolation intervals; missing 0%/100% endpoints draw from
        // the element's underlying computed style.
        for lower in self.interpolable_properties() {
            if let Some(decl) = self.interpolate_property_declaration(
                &lower, style, timing, progress, before, prev_idx, end, max_idx,
            ) {
                declarations.push(decl);
            }
        }
        // CSS Display 3 §2.7. Display interpolation is per-property, not
        // per-keyframe: a `none` endpoint yields the non-`none` value for the
        // whole interior of the interval, so a flip-at-½ frame choice must not
        // hide it.
        let display_of = |frame: &Frame| {
            frame
                .declarations
                .iter()
                .find(|decl| decl.name.eq_ignore_ascii_case("display"))
                .and_then(|decl| ae_css::canonical_display_value(&decl.value))
        };
        if let (Some(display_a), Some(display_b)) = (display_of(a), display_of(b)) {
            let interpolated = ae_css::interpolate_display(&display_a, &display_b, e);
            if let Some(existing) = declarations
                .iter_mut()
                .find(|decl| decl.name.eq_ignore_ascii_case("display"))
            {
                existing.value = ae_css::parser::parse_component_values_str(&interpolated);
            } else {
                declarations.push(ae_css::parser::RawDeclaration {
                    name: "display".to_owned(),
                    value: ae_css::parser::parse_component_values_str(&interpolated),
                    important: false,
                });
            }
        }
        declarations
    }

    fn interpolable_properties(&self) -> Vec<String> {
        let mut props = Vec::new();
        for kf in &self.frames {
            for decl in &kf.declarations {
                let lower = decl.name.to_ascii_lowercase();
                if (blends(&lower)
                    || crate::computed::is_color_property(&lower)
                    || lower == "box-shadow")
                    && !props.iter().any(|seen| seen == &lower)
                {
                    props.push(lower);
                }
            }
        }
        props
    }

    #[allow(clippy::too_many_arguments)]
    fn interpolate_property_declaration(
        &self,
        lower: &str,
        style: &ComputedStyle,
        timing: &AnimationTiming,
        progress: f64,
        before: bool,
        prev_idx: usize,
        end: usize,
        max_idx: usize,
    ) -> Option<ae_css::parser::RawDeclaration> {
        let find_decl = |idx: usize| -> Option<&ae_css::parser::RawDeclaration> {
            self.frames[idx]
                .declarations
                .iter()
                .rev()
                .find(|d| d.name.eq_ignore_ascii_case(lower))
        };
        let prev_match = (0..=prev_idx).rev().find(|&i| find_decl(i).is_some());
        let next_match = (end..=max_idx).find(|&i| find_decl(i).is_some());
        if prev_match.is_none() && next_match.is_none() {
            return None;
        }
        let start_frame_idx = prev_match.unwrap_or(0);
        let end_frame_idx = next_match.unwrap_or(max_idx);
        let start_frame = &self.frames[start_frame_idx];
        let end_frame = &self.frames[end_frame_idx];
        let span = end_frame.offset - start_frame.offset;
        let local = if span.abs() <= f64::EPSILON {
            0.0
        } else {
            (progress - start_frame.offset) / span
        };
        let easing = start_frame
            .easing
            .as_deref()
            .unwrap_or(&timing.timing_function);
        let interp = eased(easing, local, before)?;
        if interp <= 0.0 || interp >= 1.0 {
            if start_frame_idx == prev_idx && end_frame_idx == end {
                return None;
            }
            let chosen = find_decl(if interp < 0.5 {
                start_frame_idx
            } else {
                end_frame_idx
            })?;
            return Some(ae_css::parser::RawDeclaration {
                name: lower.to_owned(),
                value: chosen.value.clone(),
                important: false,
            });
        }
        let start_tokens = match find_decl(start_frame_idx) {
            Some(decl) => crate::substitute_var(&decl.value, &style.custom_properties).ok(),
            None => underlying_property_tokens(style, lower),
        }?;
        let end_tokens = match find_decl(end_frame_idx) {
            Some(decl) => crate::substitute_var(&decl.value, &style.custom_properties).ok(),
            None => underlying_property_tokens(style, lower),
        }?;
        let text = if blends(lower) {
            blend_numbers(&start_tokens, &end_tokens, interp)
        } else if crate::computed::is_color_property(lower) {
            blend_color_tokens(&start_tokens, &end_tokens, style, interp)
        } else if lower == "box-shadow" {
            blend_box_shadow_tokens(&start_tokens, &end_tokens, style, interp)
        } else {
            None
        }?;
        Some(ae_css::parser::RawDeclaration {
            name: lower.to_owned(),
            value: ae_css::parser::parse_component_values_str(&text),
            important: false,
        })
    }
}

/// Spec: Web Animations 1 §5.3.2. Resolves the underlying computed value tokens
/// for a property omitted from a 0% or 100% keyframe endpoint.
fn underlying_property_tokens(style: &ComputedStyle, lower: &str) -> Option<Vec<ComponentValue>> {
    if blends(lower) {
        let text = match style.get(lower) {
            Some(PropertyValue::Number(n)) => format!("{n}"),
            Some(PropertyValue::Percentage(p)) => format!("{}", p / 100.0),
            Some(PropertyValue::Tokens(tokens)) => return Some(tokens.clone()),
            _ => "1".to_owned(),
        };
        return Some(ae_css::parser::parse_component_values_str(&text));
    }
    if crate::computed::is_color_property(lower) {
        if let Some(tokens) = style.cssom_color_tokens.get(lower) {
            return Some(tokens.clone());
        }
        let val = style
            .get(lower)
            .cloned()
            .or_else(|| crate::computed::initial_value(lower));
        return match val {
            Some(PropertyValue::Color(c)) => Some(ae_css::parser::parse_component_values_str(
                &ae_css::color::serialize_cssom_rgba(c),
            )),
            Some(PropertyValue::Keyword(kw)) => {
                Some(ae_css::parser::parse_component_values_str(&kw))
            }
            Some(PropertyValue::Tokens(tokens)) => Some(tokens),
            _ => Some(ae_css::parser::parse_component_values_str("transparent")),
        };
    }
    if lower == "box-shadow" {
        return match style.get("box-shadow") {
            Some(PropertyValue::Tokens(tokens)) => Some(tokens.clone()),
            Some(PropertyValue::Keyword(kw)) => {
                Some(ae_css::parser::parse_component_values_str(kw))
            }
            _ => Some(ae_css::parser::parse_component_values_str("none")),
        };
    }
    None
}

/// Spec: Web Animations 1 §6.1. The properties whose keyframe values blend
/// continuously between two numbers.
fn blends(name: &str) -> bool {
    name.eq_ignore_ascii_case("opacity")
        || name.eq_ignore_ascii_case("fill-opacity")
        || name.eq_ignore_ascii_case("stroke-opacity")
}

/// Reads a single finite `<number>` from a declaration value.
fn single_number(values: &[ComponentValue]) -> Option<f64> {
    match trim_whitespace_slice(values) {
        [ComponentValue::PreservedToken(Token::Number { value, .. })] if value.is_finite() => {
            Some(*value)
        }
        _ => None,
    }
}

/// Spec: Web Animations 1 §6.1. Linear blend of two number-valued endpoints.
fn blend_numbers(from: &[ComponentValue], to: &[ComponentValue], progress: f64) -> Option<String> {
    let (start, end) = (single_number(from)?, single_number(to)?);
    let blended = start + (end - start) * progress;
    blended.is_finite().then(|| format!("{blended}"))
}

/// Spec: CSS Color 4 §12. Interpolate two resolved colors in premultiplied sRGB.
fn interpolate_premultiplied_srgb(
    from: ae_css::color::Rgba,
    to: ae_css::color::Rgba,
    progress: f64,
) -> ae_css::color::Rgba {
    let fa = f64::from(from.a).clamp(0.0, 1.0);
    let ta = f64::from(to.a).clamp(0.0, 1.0);
    let lerp = |a: f64, b: f64| a + (b - a) * progress;
    let a = lerp(fa, ta).clamp(0.0, 1.0);
    if a <= 1e-7 {
        return ae_css::color::Rgba::TRANSPARENT;
    }
    let pr = lerp(f64::from(from.r) * fa, f64::from(to.r) * ta) / a;
    let pg = lerp(f64::from(from.g) * fa, f64::from(to.g) * ta) / a;
    let pb = lerp(f64::from(from.b) * fa, f64::from(to.b) * ta) / a;
    #[allow(clippy::cast_possible_truncation)]
    ae_css::color::Rgba::new(
        pr.clamp(0.0, 1.0) as f32,
        pg.clamp(0.0, 1.0) as f32,
        pb.clamp(0.0, 1.0) as f32,
        a as f32,
    )
}

fn blend_color_tokens(
    from: &[ComponentValue],
    to: &[ComponentValue],
    style: &ComputedStyle,
    progress: f64,
) -> Option<String> {
    let current = style.current_color();
    let dark = style.dark_color_scheme;
    let c1 = ae_css::color::parse_color_from_values(from)
        .ok()?
        .resolve(current, dark);
    let c2 = ae_css::color::parse_color_from_values(to)
        .ok()?
        .resolve(current, dark);
    let blended = interpolate_premultiplied_srgb(c1, c2, progress);
    Some(ae_css::color::serialize_cssom_rgba(blended))
}

#[derive(Clone, Copy)]
struct AnimShadow {
    inset: bool,
    ox: f64,
    oy: f64,
    blur: f64,
    spread: f64,
    color: ae_css::color::Rgba,
}

fn parse_anim_shadows(values: &[ComponentValue], style: &ComputedStyle) -> Option<Vec<AnimShadow>> {
    let trimmed = trim_whitespace_slice(values);
    if let [ComponentValue::PreservedToken(Token::Ident(kw))] = trimmed
        && kw.eq_ignore_ascii_case("none")
    {
        return Some(Vec::new());
    }
    let font_size = style.font_size_px().unwrap_or(16.0);
    let root_font_size = style.root_font_size_px.unwrap_or(16.0);
    let ctx = ae_css::ValueContext {
        font_size,
        root_font_size,
        line_height: font_size * 1.2,
        root_line_height: root_font_size * 1.2,
        percentage_basis: None,
        ..ae_css::ValueContext::default()
    };
    let current = style.current_color();
    let dark = style.dark_color_scheme;
    let mut out = Vec::new();
    for item in ae_css::parser::split_top_level_commas(trimmed) {
        out.push(parse_anim_shadow_item(item, &ctx, current, dark)?);
    }
    Some(out)
}

fn parse_anim_shadow_item(
    tokens: &[ComponentValue],
    ctx: &ae_css::ValueContext,
    current: ae_css::color::Rgba,
    dark: bool,
) -> Option<AnimShadow> {
    let trimmed = trim_whitespace_slice(tokens);
    let mut groups: Vec<&[ComponentValue]> = Vec::new();
    let mut start = 0;
    for (idx, val) in trimmed.iter().enumerate() {
        if matches!(val, ComponentValue::PreservedToken(Token::Whitespace)) {
            if idx > start {
                groups.push(&trimmed[start..idx]);
            }
            start = idx + 1;
        }
    }
    if start < trimmed.len() {
        groups.push(&trimmed[start..]);
    }
    if groups.is_empty() {
        return None;
    }
    let parse_len = |g: &[ComponentValue]| -> Option<f64> {
        let lp = ae_css::LengthPercentage::parse(g).ok()?;
        if matches!(lp, ae_css::LengthPercentage::Percentage(_)) {
            return None;
        }
        lp.resolve(ctx).filter(|px| px.is_finite())
    };
    let mut inset = false;
    let mut color = None;
    let mut lengths = None;
    let mut idx = 0;
    while idx < groups.len() {
        let group = groups[idx];
        if let [ComponentValue::PreservedToken(Token::Ident(ident))] = group
            && ident.eq_ignore_ascii_case("inset")
        {
            if inset {
                return None;
            }
            inset = true;
            idx += 1;
            continue;
        }
        if let Some(px) = parse_len(group) {
            if lengths.is_some() {
                return None;
            }
            let mut run = vec![px];
            idx += 1;
            while idx < groups.len() && run.len() < 4 {
                if let Some(next_px) = parse_len(groups[idx]) {
                    run.push(next_px);
                    idx += 1;
                } else {
                    break;
                }
            }
            if run.len() < 2 {
                return None;
            }
            lengths = Some(run);
            continue;
        }
        if color.is_none()
            && let Ok(parsed) = ae_css::color::parse_color_from_values(group)
        {
            color = Some(parsed.resolve(current, dark));
            idx += 1;
            continue;
        }
        return None;
    }
    let lengths = lengths?;
    let blur = lengths.get(2).copied().unwrap_or(0.0);
    if blur < 0.0 {
        return None;
    }
    let spread = lengths.get(3).copied().unwrap_or(0.0);
    Some(AnimShadow {
        inset,
        ox: lengths[0],
        oy: lengths[1],
        blur,
        spread,
        color: color.unwrap_or(current),
    })
}

/// Spec: CSS Backgrounds 3 §7.4. Interpolate two `box-shadow` lists item-by-item,
/// padding the shorter list with `0px 0px 0px 0px transparent` of matching `inset`.
fn blend_box_shadow_tokens(
    from: &[ComponentValue],
    to: &[ComponentValue],
    style: &ComputedStyle,
    progress: f64,
) -> Option<String> {
    let list_a = parse_anim_shadows(from, style)?;
    let list_b = parse_anim_shadows(to, style)?;
    let len = list_a.len().max(list_b.len());
    if len == 0 {
        return Some("none".to_owned());
    }
    let zero_matching = |inset: bool| AnimShadow {
        inset,
        ox: 0.0,
        oy: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: ae_css::color::Rgba::TRANSPARENT,
    };
    let lerp = |a: f64, b: f64| a + (b - a) * progress;
    let mut parts = Vec::with_capacity(len);
    for idx in 0..len {
        let (sa, sb) = match (list_a.get(idx).copied(), list_b.get(idx).copied()) {
            (Some(a), Some(b)) => {
                if a.inset != b.inset {
                    return None;
                }
                (a, b)
            }
            (Some(a), None) => (a, zero_matching(a.inset)),
            (None, Some(b)) => (zero_matching(b.inset), b),
            (None, None) => return None,
        };
        let color_str = ae_css::color::serialize_cssom_rgba(interpolate_premultiplied_srgb(
            sa.color, sb.color, progress,
        ));
        let ox = lerp(sa.ox, sb.ox);
        let oy = lerp(sa.oy, sb.oy);
        let blur = lerp(sa.blur, sb.blur).max(0.0);
        let spread = lerp(sa.spread, sb.spread);
        let inset_prefix = if sa.inset { "inset " } else { "" };
        parts.push(format!(
            "{inset_prefix}{color_str} {ox}px {oy}px {blur}px {spread}px"
        ));
    }
    Some(parts.join(", "))
}

/// Spec: CSS Lists 3 §3.3 and CSS Counter Styles 3 §2.1. A string is a
/// literal marker, while a custom identifier remains a tree-scoped name.
fn marker_text(values: &[ComponentValue]) -> Option<String> {
    let values = trim_whitespace_slice(values);
    match values {
        [ComponentValue::PreservedToken(Token::Ident(name))] => {
            if name.eq_ignore_ascii_case("initial") {
                return Some("disc".to_owned());
            }
            if !name.eq_ignore_ascii_case("none") {
                ae_css::parse_counter_style_name(values).ok()?;
            }
            Some(serialize_name(name))
        }
        [ComponentValue::PreservedToken(Token::String(_))] => {
            Some(serialize_component_values(values))
        }
        [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("symbols") => {
            let mut symbols = trim_whitespace_slice(value);
            let mut minimum = 1;
            if let [
                ComponentValue::PreservedToken(Token::Ident(system)),
                rest @ ..,
            ] = symbols
            {
                match system.to_ascii_lowercase().as_str() {
                    "alphabetic" | "numeric" => minimum = 2,
                    "cyclic" | "symbolic" | "fixed" => {}
                    _ => return None,
                }
                symbols = rest;
            }
            let parsed = ae_css::parse_symbols(symbols).ok()?;
            (parsed.len() >= minimum
                && parsed
                    .iter()
                    .all(|sym| !matches!(sym, ae_css::CounterSymbol::Ident(_))))
            .then(|| serialize_component_values(values))
        }
        _ => None,
    }
}

/// Spec: CSSOM §2.1. Preserve identifier boundaries when the resolver
/// reparses a sampled value, including escaped spaces and leading digits.
fn serialize_name(name: &str) -> String {
    let mut out = String::new();
    for (index, ch) in name.chars().enumerate() {
        let leading = index == 0 || (index == 1 && name.starts_with('-'));
        if ch.is_ascii_control() || (leading && ch.is_ascii_digit()) {
            let _ = write!(out, "\\{:x} ", u32::from(ch));
        } else {
            if name == "-"
                || (ch.is_ascii() && !ch.is_ascii_alphanumeric() && !matches!(ch, '-' | '_'))
            {
                out.push('\\');
            }
            out.push(ch);
        }
    }
    out
}

fn parsed<T>(
    style: &ComputedStyle,
    name: &str,
    parse: fn(&[ComponentValue]) -> Result<Vec<T>, AnimationParseError>,
    initial: T,
) -> Option<Vec<T>> {
    match style.get(name) {
        Some(PropertyValue::Tokens(tokens)) => parse(tokens).ok(),
        Some(value) => parse(&ae_css::parse_component_values_str(&value.serialize())).ok(),
        // CSS Cascade 5 §7.3. A winning initial/unset longhand has no stored
        // value but must still override the shorthand, including via `all`.
        None => style.specified.contains(name).then(|| vec![initial]),
    }
}

fn apply<T: Clone>(
    timings: &mut [AnimationTiming],
    list: Option<Vec<T>>,
    set: fn(&mut AnimationTiming, T),
) {
    if let Some(values) = list {
        for (timing, value) in timings.iter_mut().zip(values.into_iter().cycle()) {
            set(timing, value);
        }
    }
}

/// Spec: CSS Animations 1 §§4.1–4.9. The name list sets the number of
/// animations. Repeat shorter longhand lists and ignore surplus entries.
#[must_use]
pub fn resolved_animation_timings(style: &ComputedStyle) -> Vec<AnimationTiming> {
    timings(style)
}

fn timings(style: &ComputedStyle) -> Vec<AnimationTiming> {
    let initial = AnimationTiming::default();
    let mut items = parsed(
        style,
        "animation",
        parse_animation_shorthand,
        AnimationTiming::default(),
    )
    .unwrap_or_else(|| vec![AnimationTiming::default()]);
    if let Some(names) = parsed(style, "animation-name", parse_animation_name, initial.name) {
        items = names
            .into_iter()
            .zip(items.into_iter().cycle())
            .map(|(name, timing)| AnimationTiming { name, ..timing })
            .collect();
    }
    apply(
        &mut items,
        parsed(
            style,
            "animation-duration",
            parse_animation_duration,
            initial.duration,
        ),
        |t, v| t.duration = v,
    );
    apply(
        &mut items,
        parsed(
            style,
            "animation-delay",
            parse_animation_delay,
            initial.delay,
        ),
        |t, v| t.delay = v,
    );
    apply(
        &mut items,
        parsed(
            style,
            "animation-iteration-count",
            parse_animation_iteration_count,
            initial.iteration_count,
        ),
        |t, v| t.iteration_count = v,
    );
    apply(
        &mut items,
        parsed(
            style,
            "animation-direction",
            parse_animation_direction,
            initial.direction,
        ),
        |t, v| t.direction = v,
    );
    apply(
        &mut items,
        parsed(
            style,
            "animation-fill-mode",
            parse_animation_fill_mode,
            initial.fill_mode,
        ),
        |t, v| t.fill_mode = v,
    );
    apply(
        &mut items,
        parsed(
            style,
            "animation-play-state",
            parse_animation_play_state,
            initial.play_state,
        ),
        |t, v| t.play_state = v,
    );
    apply(
        &mut items,
        parsed(
            style,
            "animation-timing-function",
            parse_animation_timing_function,
            initial.timing_function,
        ),
        |t, v| t.timing_function = v,
    );
    items
}

/// Spec: CSS Animations 1 §§2, 4.6. A paused animation holds the time it was
/// paused at — the timeline origin in this tier — so the sample is taken there
/// and the authored delay shifts it. Later active animations that affect this
/// property override earlier ones.
pub(crate) fn sample<'a>(
    style: &ComputedStyle,
    find: impl Fn(&str) -> Option<&'a MarkerAnimation>,
) -> Option<(String, String)> {
    if style.get("animation").is_none() && style.get("animation-name").is_none() {
        return None;
    }
    timings(style).iter().rev().find_map(|timing| {
        let AnimationName::Named(name) = &timing.name else {
            return None;
        };
        if timing.play_state != AnimationPlayState::Paused {
            return None;
        }
        let value = find(name.as_str())?.at(style, timing)?;
        Some((name.as_str().to_owned(), value))
    })
}

/// Fast-path classification for an element's active `@keyframes` animations.
///
/// Spec: CSS Animations 1 §3; Aux Engine SPEC §13 (compositor-driven transform,
/// opacity, and paint-only animations skip full DOM cascade and layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationFastKind {
    /// Every animated property maps directly to `PaintPropertyTrees`
    /// (`opacity`, `transform`, `translate`, `scale`, `rotate`, `filter`),
    /// allowing sub-millisecond property-tree retargeting without cascade or
    /// layout.
    CompositorOnly,
    /// Every animated property is non-layout and non-inherited (e.g.
    /// `mask-position`, `clip-path`, `box-shadow`, `background-color`), so
    /// offscreen instances can be culled safely without disqualifying the page
    /// from fast-path updates.
    PaintOnly,
}

#[derive(Debug, Clone, PartialEq)]
struct FastAnimationEntry {
    name: String,
    timing: AnimationTiming,
    timeline: AnimationTimeline,
    animation: MarkerAnimation,
}

/// Self-contained pre-animation snapshot attached only to elements whose active
/// `@keyframes` rules animate non-layout, non-inherited paint properties.
#[derive(Debug, Clone, PartialEq)]
pub struct PaintOnlyAnimationState {
    kind: AnimationFastKind,
    base_properties: Vec<(String, Option<PropertyValue>)>,
    important_props: Vec<String>,
    entries: Vec<FastAnimationEntry>,
}

impl PaintOnlyAnimationState {
    /// Returns whether every animated property is compositor-eligible or
    /// paint-only.
    #[must_use]
    pub const fn kind(&self) -> AnimationFastKind {
        self.kind
    }

    /// Returns whether any attached animation is still wall-clock active at
    /// `time_ms`.
    #[must_use]
    pub fn has_time_active_at(&self, time_ms: f64) -> bool {
        self.entries
            .iter()
            .any(|entry| is_time_active(&entry.timing, &entry.timeline, time_ms))
    }

    /// Re-samples all attached animations onto `style` at `time_ms`, returning
    /// `(updated_style, still_time_active)`.
    ///
    /// Returns `None` when [`Self::kind`] is not
    /// [`AnimationFastKind::CompositorOnly`].
    #[must_use]
    pub fn resample_compositor(
        &self,
        style: &ComputedStyle,
        time_ms: f64,
    ) -> Option<(ComputedStyle, bool)> {
        if self.kind != AnimationFastKind::CompositorOnly {
            return None;
        }
        let mut next = style.clone();
        for (prop, base_val) in &self.base_properties {
            if let Some(value) = base_val {
                next.properties.insert(prop.clone(), value.clone());
            } else {
                next.properties.remove(prop);
            }
        }
        let mut active_names = Vec::new();
        let mut decls = Vec::new();
        for entry in &self.entries {
            if is_time_active(&entry.timing, &entry.timeline, time_ms) {
                active_names.push(entry.name.clone());
            }
            decls.extend(entry.animation.declarations_at_time(
                &next,
                &entry.timing,
                &entry.timeline,
                time_ms,
            ));
        }
        for raw in decls {
            for decl in crate::expand_shorthands(std::slice::from_ref(&raw)) {
                let name = decl.name.as_str();
                if self.important_props.iter().any(|p| p == name) {
                    continue;
                }
                let Ok(resolved_tokens) =
                    crate::substitute_var(&decl.value, &next.custom_properties)
                else {
                    continue;
                };
                if !crate::properties::validate_declaration_value(name, &resolved_tokens) {
                    continue;
                }
                let value = crate::computed::compute_value(name, &resolved_tokens);
                next.properties.insert(name.to_owned(), value);
            }
        }
        let still_active = !active_names.is_empty();
        next.active_animations = active_names;
        Some((next, still_active))
    }
}

/// Returns whether a CSS longhand property maps directly to compositor
/// property trees (`TransformTree` / `EffectTree`) without layout or repaint
/// of geometry.
#[must_use]
pub fn is_compositor_animation_property(name: &str) -> bool {
    matches!(
        name,
        "opacity" | "transform" | "translate" | "scale" | "rotate" | "filter"
    )
}

/// Returns whether a CSS longhand property is strictly non-layout and
/// non-inherited so animating it cannot affect layout geometry or descendants'
/// inherited styles.
#[must_use]
pub fn is_paint_only_animation_property(name: &str) -> bool {
    is_compositor_animation_property(name)
        || matches!(
            name,
            "background-color"
                | "background-position"
                | "background-position-x"
                | "background-position-y"
                | "border-color"
                | "border-top-color"
                | "border-right-color"
                | "border-bottom-color"
                | "border-left-color"
                | "outline-color"
                | "box-shadow"
                | "clip-path"
                | "mask-position"
                | "-webkit-mask-position"
                | "mask-image"
                | "-webkit-mask-image"
        )
}

/// Captures a [`PaintOnlyAnimationState`] from the pre-animation `style` when
/// every resolved `@keyframes` rule on this element only declares paint-only,
/// non-inherited properties.
pub(crate) fn capture_fast_animations<'a>(
    style: &ComputedStyle,
    important_props: &std::collections::HashSet<&str>,
    find: impl Fn(&str) -> Option<&'a MarkerAnimation>,
) -> Option<PaintOnlyAnimationState> {
    if style.get("animation").is_none() && style.get("animation-name").is_none() {
        return None;
    }
    let timelines = animation_timelines(style);
    let mut entries = Vec::new();
    let mut all_compositor = true;
    let mut touched_props: Vec<String> = Vec::new();
    for (idx, timing) in timings(style).into_iter().enumerate() {
        let AnimationName::Named(name) = &timing.name else {
            continue;
        };
        let timeline = timelines
            .get(idx % timelines.len().max(1))
            .cloned()
            .unwrap_or(AnimationTimeline::Auto);
        if matches!(timeline, AnimationTimeline::None) {
            continue;
        }
        let Some(anim) = find(name.as_str()) else {
            continue;
        };
        for frame in &anim.frames {
            if frame.marker.is_some() {
                return None;
            }
            for raw in &frame.declarations {
                for decl in crate::expand_shorthands(std::slice::from_ref(raw)) {
                    let prop = decl.name.as_str();
                    if !is_paint_only_animation_property(prop) {
                        return None;
                    }
                    if !is_compositor_animation_property(prop) {
                        all_compositor = false;
                    }
                    if !touched_props.iter().any(|existing| existing == prop) {
                        touched_props.push(prop.to_owned());
                    }
                }
            }
        }
        entries.push(FastAnimationEntry {
            name: name.as_str().to_owned(),
            timing,
            timeline,
            animation: anim.clone(),
        });
    }
    if entries.is_empty() {
        return None;
    }
    let base_properties = touched_props
        .iter()
        .map(|prop| (prop.clone(), style.properties.get(prop).cloned()))
        .collect();
    let important = touched_props
        .iter()
        .filter(|prop| important_props.contains(prop.as_str()))
        .cloned()
        .collect();
    Some(PaintOnlyAnimationState {
        kind: if all_compositor {
            AnimationFastKind::CompositorOnly
        } else {
            AnimationFastKind::PaintOnly
        },
        base_properties,
        important_props: important,
        entries,
    })
}

/// Evaluates all tree-scoped `@keyframes` animations matching `style` at
/// `time_ms` (milliseconds since the document timeline origin), returning
/// `(active_time_animation_names, sampled_declarations)`.
///
/// Only animations actively driven by the document wall clock (`animation-timeline:
/// auto`, running, positive finite duration, positive iteration count, and not
/// yet past their finite active end) are reported in `active_time_animation_names`
/// so idle hosts do not keep ticking for finished, paused, zero-duration, or
/// scroll-driven animations. Declarations are still sampled for every attached
/// animation so `forwards`/`both` fills, paused samples, and scroll-timeline
/// initial samples render accurately.
///
/// Spec: Web Animations 1 §§4.8–4.10; CSS Scroll-Driven Animations 1 §2.2.
#[must_use]
pub(crate) fn evaluate_active<'a>(
    style: &ComputedStyle,
    time_ms: f64,
    find: impl Fn(&str) -> Option<&'a MarkerAnimation>,
) -> (Vec<String>, Vec<ae_css::parser::RawDeclaration>) {
    if style.get("animation").is_none() && style.get("animation-name").is_none() {
        return (Vec::new(), Vec::new());
    }
    let mut names = Vec::new();
    let mut decls = Vec::new();
    let timelines = animation_timelines(style);
    for (idx, timing) in timings(style).into_iter().enumerate() {
        let AnimationName::Named(name) = &timing.name else {
            continue;
        };
        let timeline = timelines
            .get(idx % timelines.len().max(1))
            .unwrap_or(&AnimationTimeline::Auto);
        if matches!(timeline, AnimationTimeline::None) {
            continue;
        }
        let Some(anim) = find(name.as_str()) else {
            continue;
        };
        if is_time_active(&timing, timeline, time_ms) {
            names.push(name.as_str().to_owned());
        }
        decls.extend(anim.declarations_at_time(style, &timing, timeline, time_ms));
    }
    (names, decls)
}

/// Returns whether an animation needs ongoing wall-clock ticks at `time_ms`.
///
/// Spec: Web Animations 1 §§4.8–4.10 (active duration and play state);
/// CSS Scroll-Driven Animations 1 §2.2 (scroll/view timelines advance on scroll,
/// not on document wall-clock ticks).
fn is_time_active(timing: &AnimationTiming, timeline: &AnimationTimeline, time_ms: f64) -> bool {
    if !matches!(timeline, AnimationTimeline::Auto) {
        return false;
    }
    if timing.play_state == AnimationPlayState::Paused {
        return false;
    }
    let duration = timing.duration.to_millis();
    if !duration.is_finite() || duration <= 0.0 {
        return false;
    }
    let count = timing.iteration_count.finite().unwrap_or(f64::INFINITY);
    if count <= 0.0 {
        return false;
    }
    if count.is_infinite() {
        return true;
    }
    let elapsed = time_ms - timing.delay.to_millis();
    elapsed < duration * count
}

fn animation_timelines(style: &ComputedStyle) -> Vec<AnimationTimeline> {
    match style.get("animation-timeline") {
        Some(PropertyValue::Keyword(kw)) => {
            let tokens = parse_component_values_str(kw);
            AnimationTimeline::parse_list(&tokens).unwrap_or_default()
        }
        Some(PropertyValue::Tokens(tokens)) => {
            AnimationTimeline::parse_list(tokens).unwrap_or_default()
        }
        None | Some(_) => Vec::new(),
    }
}

/// Spec: Web Animations 1 §§4.8–4.10 & CSS Scroll-Driven Animations 1 §2.2.
/// Scroll-progress timelines (`scroll()`) start at progress `0.0` at initial
/// scroll offset `0`.
fn progress_for_timeline(
    timing: &AnimationTiming,
    timeline: &AnimationTimeline,
    time_ms: f64,
) -> Option<(f64, bool)> {
    match timeline {
        AnimationTimeline::Auto => directed_progress(timing, time_ms),
        AnimationTimeline::None => None,
        AnimationTimeline::Scroll(_) => Some((0.0, true)),
        AnimationTimeline::View(_) | AnimationTimeline::Named(_) => {
            if matches!(
                timing.fill_mode,
                AnimationFillMode::Backwards | AnimationFillMode::Both
            ) {
                Some((0.0, true))
            } else {
                None
            }
        }
    }
}

/// Spec: Web Animations 1 §§4.8–4.10. `time_ms` is the document timeline time;
/// the delay shifts the animation's active interval relative to it. A `paused`
/// animation holds the time at which it was paused, which this tier takes to be
/// the timeline origin, so an already-painted `paused` sample keeps painting.
fn directed_progress(timing: &AnimationTiming, time_ms: f64) -> Option<(f64, bool)> {
    let duration = timing.duration.to_millis();
    let now = if timing.play_state == AnimationPlayState::Paused {
        0.0
    } else {
        time_ms
    };
    let elapsed = now - timing.delay.to_millis();
    let count = timing.iteration_count.finite().unwrap_or(f64::INFINITY);
    let active = if duration == 0.0 {
        0.0
    } else {
        duration * count
    };
    let before = elapsed < 0.0;
    let after = elapsed >= active;
    if (before
        && !matches!(
            timing.fill_mode,
            AnimationFillMode::Backwards | AnimationFillMode::Both
        ))
        || (after
            && !matches!(
                timing.fill_mode,
                AnimationFillMode::Forwards | AnimationFillMode::Both
            ))
    {
        return None;
    }
    let overall = if before {
        0.0
    } else if after {
        count
    } else {
        elapsed / duration
    };
    let (iteration, fraction) = if overall.is_infinite() {
        (0.0, 1.0)
    } else if after && overall > 0.0 && overall.fract() == 0.0 {
        (overall - 1.0, 1.0)
    } else {
        (overall.floor(), overall.fract())
    };
    let odd = iteration % 2.0 != 0.0;
    let reverse = match timing.direction {
        AnimationDirection::Normal => false,
        AnimationDirection::Reverse => true,
        AnimationDirection::Alternate => odd,
        AnimationDirection::AlternateReverse => !odd,
    };
    let progress = if reverse { 1.0 - fraction } else { fraction };
    Some((progress, if reverse { after } else { before }))
}

/// Spec: CSS Easing Functions 2 §§2.1–2.3.
fn eased(function: &EasingFunction, input: f64, before: bool) -> Option<f64> {
    Some(match function {
        EasingFunction::Linear => input,
        EasingFunction::Ease => bezier(input, 0.25, 0.1, 0.25, 1.0),
        EasingFunction::EaseIn => bezier(input, 0.42, 0.0, 1.0, 1.0),
        EasingFunction::EaseOut => bezier(input, 0.0, 0.0, 0.58, 1.0),
        EasingFunction::EaseInOut => bezier(input, 0.42, 0.0, 0.58, 1.0),
        EasingFunction::CubicBezier(c) => bezier(input, c.x1, c.y1, c.x2, c.y2),
        EasingFunction::LinearStops(stops) => {
            let points = stops.canonicalized();
            if let [point] = points.as_slice() {
                return Some(point.output);
            }
            let split = points.partition_point(|p| p.input <= input);
            let right = split.clamp(1, points.len().checked_sub(1)?);
            let a = points[right - 1];
            let b = points[right];
            let width = b.input - a.input;
            if width == 0.0 {
                if split == 0 { a.output } else { b.output }
            } else {
                a.output + (input - a.input) / width * (b.output - a.output)
            }
        }
        EasingFunction::Steps(steps) => {
            let n = f64::from(steps.steps);
            let scaled = input * n;
            let mut step = scaled.floor();
            if matches!(
                steps.position,
                StepPosition::Start | StepPosition::JumpStart | StepPosition::JumpBoth
            ) {
                step += 1.0;
            }
            if before && scaled.fract() == 0.0 {
                step -= 1.0;
            }
            let jumps = match steps.position {
                StepPosition::JumpNone => n - 1.0,
                StepPosition::JumpBoth => n + 1.0,
                _ => n,
            };
            (step / jumps).clamp(0.0, 1.0)
        }
    })
}

/// Spec: CSS Easing Functions 2 §2.2. Bisect the monotonic x coordinate
/// to obtain the curve parameter, then evaluate y at the same parameter.
fn bezier(input: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let coordinate = |t: f64, a: f64, b: f64| {
        let u = 1.0 - t;
        3.0 * u * t * (u * a + t * b) + t * t * t
    };
    if input <= 0.0 || input >= 1.0 {
        return input;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..54 {
        let mid = f64::midpoint(lo, hi);
        match coordinate(mid, x1, x2).total_cmp(&input) {
            std::cmp::Ordering::Less => lo = mid,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return coordinate(mid, y1, y2),
        }
    }
    coordinate(hi, y1, y2)
}

#[cfg(test)]
mod tests {
    use super::{MarkerAnimation, evaluate_active, sample, single_number};
    use crate::{ComputedStyle, PropertyValue, computed::compute_value};
    use ae_css::{parse_declaration_list, stylesheet::Stylesheet};
    use std::collections::BTreeMap;

    const MARKERS: &str = "@keyframes Mark {
        from { list-style-type: lower-roman }
        to { list-style-type: upper-roman }
    }";

    fn render(css: &str, declarations: &str) -> Option<(String, String)> {
        let sheet = Stylesheet::parse(css);
        let frames = sheet
            .keyframes
            .values()
            .filter_map(MarkerAnimation::parse)
            .collect::<BTreeMap<_, _>>();
        let mut style = ComputedStyle::default();
        for item in parse_declaration_list(declarations) {
            if item.name.starts_with("--") {
                style.custom_properties.insert(item.name, item.value);
                continue;
            }
            let value = compute_value(&item.name, &item.value);
            style.properties.insert(item.name, value);
        }
        sample(&style, |name| frames.get(name))
    }

    #[test]
    fn specified_initial_longhands_override_shorthand_components() {
        let mut style = ComputedStyle::default();
        let tokens = ae_css::parse_component_values_str("Mark 2s -1s linear paused");
        style
            .properties
            .insert("animation".into(), compute_value("animation", &tokens));
        let sheet = Stylesheet::parse(MARKERS);
        let frames = sheet
            .keyframes
            .values()
            .filter_map(MarkerAnimation::parse)
            .collect::<BTreeMap<_, _>>();
        let marker = |style: &ComputedStyle| {
            sample(style, |name| frames.get(name)).map(|(_, marker)| marker)
        };
        assert_eq!(marker(&style).as_deref(), Some("upper-roman"));
        style.specified.insert("animation-delay".into());
        assert_eq!(marker(&style).as_deref(), Some("lower-roman"));
        style.specified.insert("animation-name".into());
        assert_eq!(marker(&style), None);
    }

    #[test]
    fn paused_shorthand_switches_at_half_and_matches_keyframe_case() {
        for (animation, expected) in [
            ("Mark 2s -0.9s linear paused", Some("lower-roman")),
            ("Mark 2s -1s linear paused", Some("upper-roman")),
            ("Mark 2s -1s ease-in-out paused", Some("upper-roman")),
            (
                "Mark 2s -1s cubic-bezier(1,0,0,1) paused",
                Some("upper-roman"),
            ),
            (
                "Mark 2s 1s step-start backwards paused",
                Some("lower-roman"),
            ),
            ("Mark 2s step-start paused", Some("upper-roman")),
            ("paused 2000ms linear -999ms Mark", Some("lower-roman")),
            ("mark 2s -1s linear paused", None),
            ("Mark 2s -1s linear running", None),
            ("Mark -1s 2s paused", None),
        ] {
            let result = render(MARKERS, &format!("animation: {animation}"));
            assert_eq!(
                result,
                expected.map(|name| ("Mark".to_owned(), name.to_owned())),
                "{animation}"
            );
        }
    }

    #[test]
    fn longhand_lists_repeat_and_fall_through_to_the_previous_effect() {
        let css = format!(
            "{MARKERS} @keyframes Next {{ from {{list-style-type: square}} to {{list-style-type: disc}} }}"
        );
        let timing = "animation-name: Mark, missing, Next; animation-duration: 2s;
            animation-direction: normal, alternate; animation-timing-function: linear;
            animation-delay: -1s, -0.5s, -1.5s;";
        let result = render(&css, &format!("{timing} animation-play-state: paused"));
        assert_eq!(result, Some(("Next".to_owned(), "disc".to_owned())));
        let result = render(
            &css,
            &format!("{timing} animation-play-state: paused, paused, running"),
        );
        assert_eq!(result, Some(("Mark".to_owned(), "upper-roman".to_owned())));
    }

    #[test]
    fn timing_handles_fill_zero_duration_fractional_iterations_and_reverse() {
        for (components, expected) in [
            ("1s 200ms", None),
            ("1s 200ms backwards reverse", Some("upper-roman")),
            ("1s -1s", None),
            ("1s -1s forwards", Some("upper-roman")),
            ("0s forwards", Some("upper-roman")),
            ("1s -1.25s 2 alternate", Some("upper-roman")),
            ("1s -1.25s infinite alternate-reverse", Some("lower-roman")),
            ("1s -2s 2 forwards alternate", Some("lower-roman")),
            ("1s -3s 2.25 forwards", Some("lower-roman")),
            ("1s -3s 0 forwards", Some("lower-roman")),
        ] {
            let result = render(
                MARKERS,
                &format!("animation: Mark linear paused {components}"),
            );
            assert_eq!(
                result.as_ref().map(|r| r.1.as_str()),
                expected,
                "{components}"
            );
        }
    }

    #[test]
    fn discrete_choice_uses_interval_easing() {
        for (timing, expected) in [
            ("ease", "upper-roman"),
            ("ease-in", "lower-roman"),
            ("ease-out", "upper-roman"),
            ("cubic-bezier(0, 0, 1, 1)", "lower-roman"),
            ("steps(2, jump-start)", "upper-roman"),
            ("steps(2, jump-none)", "lower-roman"),
            ("linear(0, 0 40%, 1 40%, 1)", "upper-roman"),
        ] {
            let result = render(
                MARKERS,
                &format!("animation: Mark 1s -400ms paused {timing}"),
            );
            assert_eq!(
                result.as_ref().map(|r| r.1.as_str()),
                Some(expected),
                "{timing}"
            );
        }
        let frames = "@keyframes x {
            to {list-style-type: end}
            from {list-style-type: start}
            25%, 50% {list-style-type: earlier}
            50% {list-style-type: later; list-style-type: invalid !important}
            50% {animation-timing-function: step-end}
        }";
        let result = render(frames, "animation:x 1s -900ms paused linear");
        assert_eq!(result, Some(("x".to_owned(), "later".to_owned())));
    }

    #[test]
    fn only_valid_last_declarations_supply_the_marker() {
        let frames = r#"@keyframes x {
            from {list-style-type: "replacement"; list-style-type: symbols(numeric "only")}
            to {list-style-type: symbols(cyclic "A" "B"); list-style-type: none !important}
        }"#;
        let from = render(frames, "animation: x 1s linear paused");
        assert_eq!(from, Some(("x".to_owned(), r#""replacement""#.to_owned())));
        let to = render(frames, "animation: x 1s -600ms linear paused");
        assert_eq!(
            to,
            Some(("x".to_owned(), r#"symbols(cyclic "A" "B")"#.to_owned()))
        );
    }

    #[test]
    fn missing_endpoints_use_underlying_style_and_marker_names_round_trip() {
        let css = "@keyframes x {50% { list-style-type: var(--marker, fallback) }}";
        assert_eq!(render(css, "animation: x 1s linear paused"), None);
        let result = render(
            css,
            r"animation: x 1s -500ms linear paused; --marker: \31 \ x;",
        );
        let expected = ae_css::parse_component_values_str(r"\31 \ x");
        assert_eq!(
            result.map(|r| ae_css::parse_component_values_str(&r.1)),
            Some(expected)
        );
        assert_eq!(
            render(css, "animation: x 1s -1000ms linear paused forwards"),
            None
        );
    }

    #[test]
    fn missing_keyframe_endpoints_interpolate_against_underlying_style() -> Result<(), String> {
        let mut style = ComputedStyle::default();
        style.properties.insert(
            "animation".to_owned(),
            PropertyValue::Tokens(ae_css::parser::parse_component_values_str(
                "enter 1s linear -250ms paused",
            )),
        );
        style
            .properties
            .insert("opacity".to_owned(), PropertyValue::Number(0.8));
        style.properties.insert(
            "color".to_owned(),
            PropertyValue::Color(ae_css::color::Rgba::from_u8(0, 0, 200, 255)),
        );
        let sheet = Stylesheet::parse(
            "@keyframes enter { 0% { opacity: 0; } 50% { color: rgb(200, 0, 0); } }",
        );
        let rule = sheet
            .keyframes
            .values()
            .next()
            .ok_or_else(|| "missing keyframes rule".to_owned())?;
        let (_, anim) =
            MarkerAnimation::parse(rule).ok_or_else(|| "failed to parse animation".to_owned())?;
        let (_, decls) = evaluate_active(&style, 0.0, |name| (name == "enter").then_some(&anim));
        let opacity = decls
            .iter()
            .rev()
            .find(|d| d.name.eq_ignore_ascii_case("opacity"))
            .and_then(|d| single_number(&d.value))
            .ok_or_else(|| "missing opacity".to_owned())?;
        assert!((opacity - 0.2).abs() < 1e-6, "opacity={opacity}");
        let color_decl = decls
            .iter()
            .rev()
            .find(|d| d.name.eq_ignore_ascii_case("color"))
            .ok_or_else(|| "missing color decl".to_owned())?;
        let parsed_color = ae_css::color::parse_color_from_values(&color_decl.value)
            .map_err(|err| format!("{err:?}"))?;
        assert_eq!(
            parsed_color
                .resolve(style.current_color(), false)
                .to_u8_rgba(),
            [100, 0, 100, 255]
        );
        Ok(())
    }

    #[test]
    fn scroll_timeline_samples_initial_frame_and_none_timeline_stays_inactive() -> Result<(), String>
    {
        let sheet =
            Stylesheet::parse("@keyframes settle { 0% { opacity: 0.25; } 100% { opacity: 1; } }");
        let rule = sheet
            .keyframes
            .values()
            .next()
            .ok_or_else(|| "missing keyframes rule".to_owned())?;
        let (_, anim) =
            MarkerAnimation::parse(rule).ok_or_else(|| "failed to parse animation".to_owned())?;

        let mut scroll_style = ComputedStyle::default();
        scroll_style.properties.insert(
            "animation".to_owned(),
            PropertyValue::Tokens(ae_css::parser::parse_component_values_str(
                "linear backwards settle",
            )),
        );
        scroll_style.properties.insert(
            "animation-timeline".to_owned(),
            PropertyValue::Tokens(ae_css::parser::parse_component_values_str("scroll(root)")),
        );
        let (scroll_names, decls) = evaluate_active(&scroll_style, 0.0, |name| {
            (name == "settle").then_some(&anim)
        });
        assert!(
            scroll_names.is_empty(),
            "scroll-driven timeline must not stay time-active: {scroll_names:?}"
        );
        let opacity = decls
            .iter()
            .rev()
            .find(|d| d.name.eq_ignore_ascii_case("opacity"))
            .and_then(|d| single_number(&d.value))
            .ok_or_else(|| "missing scroll timeline opacity".to_owned())?;
        assert!((opacity - 0.25).abs() < 1e-6, "opacity={opacity}");

        let mut none_style = scroll_style;
        none_style.properties.insert(
            "animation-timeline".to_owned(),
            PropertyValue::Keyword("none".to_owned()),
        );
        let (none_names, none_decls) =
            evaluate_active(&none_style, 0.0, |name| (name == "settle").then_some(&anim));
        assert_eq!(none_names, Vec::<String>::new());
        assert_eq!(none_decls, Vec::new());
        Ok(())
    }

    #[test]
    fn active_names_exclude_finished_paused_zero_duration_and_scroll_timelines()
    -> Result<(), String> {
        let sheet =
            Stylesheet::parse("@keyframes fade { 0% { opacity: 0.1; } 100% { opacity: 0.9; } }");
        let rule = sheet
            .keyframes
            .values()
            .next()
            .ok_or_else(|| "missing keyframes rule".to_owned())?;
        let (_, anim) =
            MarkerAnimation::parse(rule).ok_or_else(|| "failed to parse animation".to_owned())?;

        let eval = |animation: &str, timeline: Option<&str>, time_ms: f64| {
            let mut style = ComputedStyle::default();
            style.properties.insert(
                "animation".to_owned(),
                PropertyValue::Tokens(ae_css::parser::parse_component_values_str(animation)),
            );
            if let Some(tl) = timeline {
                style.properties.insert(
                    "animation-timeline".to_owned(),
                    PropertyValue::Tokens(ae_css::parser::parse_component_values_str(tl)),
                );
            }
            evaluate_active(&style, time_ms, |name| (name == "fade").then_some(&anim))
        };

        // Running finite animation is active during delay and active phase, inactive once finished,
        // while still preserving `forwards` fill declarations.
        let (delayed_names, _) = eval("fade 1s 200ms linear forwards", None, 100.0);
        assert_eq!(delayed_names, vec!["fade".to_owned()]);
        let (running_names, _) = eval("fade 1s linear forwards", None, 500.0);
        assert_eq!(running_names, vec!["fade".to_owned()]);
        let (done_names, done_decls) = eval("fade 1s linear forwards", None, 1000.0);
        assert_eq!(done_names, Vec::<String>::new());
        let done_opacity = done_decls
            .iter()
            .rev()
            .find(|d| d.name.eq_ignore_ascii_case("opacity"))
            .and_then(|d| single_number(&d.value))
            .ok_or_else(|| "missing forwards opacity".to_owned())?;
        assert!((done_opacity - 0.9).abs() < 1e-6);

        // Infinite running animation stays active; paused/0s/0-iterations/scroll/view do not.
        let (inf_names, _) = eval("fade 1s linear infinite", None, 60_000.0);
        assert_eq!(inf_names, vec!["fade".to_owned()]);
        let (paused_names, paused_decls) = eval("fade 1s linear infinite paused", None, 500.0);
        assert_eq!(paused_names, Vec::<String>::new());
        assert_ne!(paused_decls, Vec::new());
        let (zero_dur_names, _) = eval("fade 0s linear forwards", None, 0.0);
        assert_eq!(zero_dur_names, Vec::<String>::new());
        let (zero_iter_names, _) = eval("fade 1s linear 0 forwards", None, 0.0);
        assert_eq!(zero_iter_names, Vec::<String>::new());
        let (view_names, _) = eval("fade linear both", Some("view()"), 0.0);
        assert_eq!(view_names, Vec::<String>::new());
        let (named_names, _) = eval("fade linear both", Some("--hero"), 0.0);
        assert_eq!(named_names, Vec::<String>::new());
        Ok(())
    }
}
