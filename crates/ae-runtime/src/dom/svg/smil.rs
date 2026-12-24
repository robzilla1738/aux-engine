//! SMIL animation sampling on the document timeline.
//!
//! Spec: SVG 1.1 §19 and SMIL Animation 1.0 (as profiled by SVG 2 §"it is
//! expected that SVG user agents support declarative animation"), sampled at
//! the same document clock CSS animations use
//! ([`ae_dom::Document::transition_time_ms`]), so there is one clock.
//!
//! The sampler resolves one begin interval per animation element: explicit
//! offsets, `indefinite`, and syncbase values (`other.begin+1s`, `other.end`)
//! through a bounded fixpoint. Event values (`click`, `other.click`) stay
//! unresolved until scripting begins them. The result is a per-target list of
//! attribute overrides the geometry pass prepends, so an animated value wins
//! over the static attribute and the author style exactly like the SMIL
//! override cascade level.

use std::collections::HashMap;

use ae_base::NodeSlot;
use ae_css::{Rgba, parse_color};
use ae_dom::{Document, DomError};

use super::SVG_NAMESPACE_URI;

/// Milliseconds per SMIL second.
const MS: f64 = 1000.0;
/// Fixpoint passes for syncbase chains.
const SYNC_PASSES: usize = 8;

/// Animated attribute overrides for every animation target in the document.
#[derive(Debug, Default)]
pub(crate) struct SmilOverrides {
    /// One winning `(attribute, value)` override per attribute and target.
    by_target: HashMap<NodeSlot, Vec<(String, String)>>,
}

impl SmilOverrides {
    /// Overrides for one element, highest precedence first.
    pub(super) fn for_node(&self, node: NodeSlot) -> &[(String, String)] {
        self.by_target.get(&node).map_or(&[], Vec::as_slice)
    }

    /// The winning override for one attribute, when an animation sets it.
    pub(super) fn value(&self, node: NodeSlot, name: &str) -> Option<&str> {
        self.for_node(node)
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// One parsed animation element.
struct Animation {
    node: NodeSlot,
    target: NodeSlot,
    kind: Kind,
    id: Option<String>,
    attribute: Option<String>,
    /// `animateTransform` `type`: translate, scale, rotate, skewX, skewY.
    transform_kind: String,
    begin: Begin,
    dur_ms: Option<f64>,
    end: Begin,
    repeat_count: Option<f64>,
    repeat_dur_ms: Option<f64>,
    fill: Fill,
    values: Vec<String>,
    key_times: Vec<f64>,
    key_splines: Vec<[f64; 4]>,
    calc_mode: CalcMode,
    additive_sum: bool,
    accumulate_sum: bool,
    by_only: bool,
    /// `beginElementAt` instance times, in timeline ms.
    instance_begins: Vec<f64>,
    /// `endElementAt` instance times, in timeline ms.
    instance_ends: Vec<f64>,
    /// Resolved begin instant in ms, when known.
    begin_ms: Option<f64>,
    /// Resolved end-of-active instant in ms, when bounded.
    active_end_ms: Option<f64>,
}

/// `fill` attribute: whether the final value freezes after the active end.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Fill {
    Remove,
    Freeze,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Animate,
    Set,
    Transform,
    Motion,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalcMode {
    Discrete,
    Linear,
    Paced,
    Spline,
}

/// A begin/end specification reduced to what the static sampler can resolve.
enum Begin {
    /// Earliest plain offset in ms.
    Offset(f64),
    /// `base.begin+offset` / `base.end+offset` referencing another animation
    /// element by id.
    Syncbase {
        id: String,
        end: bool,
        offset_ms: f64,
    },
    /// Indefinite, an event value, or unparsable: never resolves statically.
    Unresolved,
    /// Attribute absent: begin defaults to `0s`; end is open.
    Default,
}

/// Samples every SMIL animation in `document` at `time_ms`.
pub(crate) fn sample(document: &Document, time_ms: f64) -> Result<SmilOverrides, DomError> {
    let mut animations = collect_animations(document)?;
    if animations.is_empty() {
        return Ok(SmilOverrides::default());
    }
    resolve_intervals(&mut animations);
    let mut out = SmilOverrides::default();
    for animation in &animations {
        let Some(begin_ms) = animation.begin_ms else {
            continue;
        };
        if time_ms < begin_ms {
            continue;
        }
        let active_end = animation.active_end_ms;
        let in_active = active_end.is_none_or(|end| time_ms < end);
        if !in_active && animation.fill == Fill::Remove {
            continue;
        }
        let sample_at = if in_active {
            time_ms
        } else {
            active_end.unwrap_or(time_ms)
        };
        if let Some((attr, value)) =
            sample_animation(document, animation, begin_ms, sample_at, !in_active)?
        {
            merge_override(document, &mut out, animation, attr, value)?;
        }
    }
    Ok(out)
}

/// One animation element's resolved timing boundaries, for event dispatch.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SmilBoundary {
    /// The animation element.
    pub(crate) node: NodeSlot,
    /// Resolved begin instant on the document timeline, in ms.
    pub(crate) begin_ms: f64,
    /// Resolved end of the active interval, in ms, when bounded.
    pub(crate) end_ms: Option<f64>,
    /// The simple duration, in ms, when repeating produces `repeatEvent`s.
    pub(crate) repeat_every_ms: Option<f64>,
}

/// Whether any boundary is still ahead or active at `now`, so rendering must
/// keep producing frames. `prev` is the timeline instant the last tick saw.
pub(crate) fn has_pending_work(boundaries: &[SmilBoundary], prev: f64, now: f64) -> bool {
    boundaries.iter().any(|boundary| {
        boundary.begin_ms > now
            || (prev < boundary.begin_ms && boundary.begin_ms <= now)
            || (boundary.begin_ms <= now && boundary.end_ms.is_none())
            || (boundary.begin_ms <= now && boundary.end_ms.is_some_and(|end| now < end))
            || boundary.end_ms.is_some_and(|end| prev < end && end <= now)
    })
}

/// Resolved timing boundaries of every SMIL animation in `document`.
///
/// Spec: SMIL Animation §3.6.8 — `beginEvent`, `endEvent`, and `repeatEvent`
/// fire at these instants on the document timeline.
pub(crate) fn boundaries(document: &Document) -> Result<Vec<SmilBoundary>, DomError> {
    let mut animations = collect_animations(document)?;
    resolve_intervals(&mut animations);
    Ok(animations
        .iter()
        .filter_map(|animation| {
            let begin_ms = animation.begin_ms?;
            let repeats = animation.repeat_count.is_some() || animation.repeat_dur_ms.is_some();
            Some(SmilBoundary {
                node: animation.node,
                begin_ms,
                end_ms: animation.active_end_ms,
                repeat_every_ms: animation
                    .dur_ms
                    .filter(|_| repeats)
                    .filter(|dur| *dur > 0.0),
            })
        })
        .collect())
}

/// Whether the document holds any SMIL animation element at all, so callers
/// can skip the sampler entirely.
pub(crate) fn document_has_animations(document: &Document) -> Result<bool, DomError> {
    let mut found = false;
    document.visit_shadow_including_elements(|node, _| {
        if !found
            && document.element_namespace_uri(node)? == Some(SVG_NAMESPACE_URI)
            && matches!(
                document.element_local_name(node)?,
                "animate" | "set" | "animateTransform" | "animateMotion"
            )
        {
            found = true;
        }
        Ok(())
    })?;
    Ok(found)
}

fn merge_override(
    document: &Document,
    out: &mut SmilOverrides,
    animation: &Animation,
    attr: String,
    value: String,
) -> Result<(), DomError> {
    let entry = out.by_target.entry(animation.target).or_default();
    if attr == "transform" {
        if animation.additive_sum {
            // Additive transforms append to the prior animation stack and,
            // for the first one, to the element's base transform list.
            if let Some(existing) = entry.iter_mut().find(|(k, _)| k == "transform") {
                existing.1.push(' ');
                existing.1.push_str(&value);
                return Ok(());
            }
            let base = document
                .attribute(animation.target, "transform")?
                .map(str::trim)
                .filter(|raw| !raw.is_empty() && !raw.eq_ignore_ascii_case("none"))
                .map(str::to_owned);
            let composed = match base {
                Some(base) => format!("{base} {value}"),
                None => value,
            };
            entry.push(("transform".to_owned(), composed));
            return Ok(());
        }
        // A replace transform discards earlier additions and the base value.
        entry.retain(|(k, _)| k != "transform");
        entry.push(("transform".to_owned(), value));
        return Ok(());
    }
    // Later animation elements override earlier ones for the same attribute.
    entry.retain(|(k, _)| *k != attr);
    entry.push((attr, value));
    Ok(())
}

fn collect_animations(document: &Document) -> Result<Vec<Animation>, DomError> {
    let mut list = Vec::new();
    document.visit_shadow_including_elements(|node, _| {
        if document.element_namespace_uri(node)? != Some(SVG_NAMESPACE_URI) {
            return Ok(());
        }
        let kind = match document.element_local_name(node)? {
            "animate" => Kind::Animate,
            "set" => Kind::Set,
            "animateTransform" => Kind::Transform,
            "animateMotion" => Kind::Motion,
            _ => return Ok(()),
        };
        if let Some(animation) = parse_animation(document, node, kind)? {
            list.push(animation);
        }
        Ok(())
    })?;
    Ok(list)
}

fn animation_target(document: &Document, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
    let href = match document.attribute(node, "href")? {
        Some(value) => Some(value),
        None => document.get_attribute_ns(node, Some("http://www.w3.org/1999/xlink"), "href")?,
    };
    if let Some(href) = href {
        let Some(id) = href.trim().strip_prefix('#') else {
            return Ok(None);
        };
        return document.get_element_by_id(id);
    }
    document.parent(node)
}

/// Spec: SVG 2 §5.8.2–5.8.5 — conditional processing attributes apply to
/// animation elements too.
fn conditionals_pass(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    for name in ["requiredExtensions", "requiredFeatures"] {
        if document
            .attribute(node, name)?
            .is_some_and(|raw| !raw.trim().is_empty())
        {
            return Ok(false);
        }
    }
    if let Some(langs) = document.attribute(node, "systemLanguage")? {
        let matches = langs
            .split(',')
            .map(str::trim)
            .any(|lang| lang == "en" || lang.starts_with("en-"));
        if !matches {
            return Ok(false);
        }
    }
    Ok(true)
}

fn parse_animation(
    document: &Document,
    node: NodeSlot,
    kind: Kind,
) -> Result<Option<Animation>, DomError> {
    if !conditionals_pass(document, node)? {
        return Ok(None);
    }
    let Some(target) = animation_target(document, node)? else {
        return Ok(None);
    };
    let attribute = document
        .attribute(node, "attributeName")?
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    if matches!(kind, Kind::Animate | Kind::Set) && attribute.is_none() {
        return Ok(None);
    }
    let attr = |name: &str| document.attribute(node, name);
    let transform_kind = attr("type")?
        .map(str::trim)
        .filter(|kind| matches!(*kind, "translate" | "scale" | "rotate" | "skewX" | "skewY"))
        .unwrap_or("translate")
        .to_owned();
    let (from, to, by) = (attr("from")?, attr("to")?, attr("by")?);
    let (values, by_only) = parse_value_list(attr("values")?, from, to, by, kind);
    if values.is_empty() && kind != Kind::Motion {
        return Ok(None);
    }
    let key_times = attr("keyTimes")?
        .map(|raw| {
            raw.split(';')
                .filter_map(|part| part.trim().parse::<f64>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let key_splines = attr("keySplines")?
        .map(|raw| {
            raw.split(';')
                .filter_map(|part| {
                    let numbers: Vec<f64> = part
                        .split([' ', ',', '\t'])
                        .filter(|token| !token.is_empty())
                        .filter_map(|token| token.parse::<f64>().ok())
                        .collect();
                    <[f64; 4]>::try_from(numbers).ok()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let calc_mode = match attr("calcMode")?.map(str::trim) {
        Some("discrete") => CalcMode::Discrete,
        Some("paced") => CalcMode::Paced,
        Some("spline") => CalcMode::Spline,
        _ if kind == Kind::Set => CalcMode::Discrete,
        _ => CalcMode::Linear,
    };
    Ok(Some(Animation {
        node,
        target,
        kind,
        id: document
            .attribute(node, "id")?
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        attribute,
        transform_kind,
        begin: parse_begin_attr(attr("begin")?),
        dur_ms: attr("dur")?.and_then(parse_clock_ms),
        end: parse_begin_attr(attr("end")?),
        repeat_count: attr("repeatCount")?.and_then(|raw| {
            let raw = raw.trim();
            if raw == "indefinite" {
                Some(f64::INFINITY)
            } else {
                raw.parse::<f64>().ok().filter(|count| *count > 0.0)
            }
        }),
        repeat_dur_ms: attr("repeatDur")?.and_then(|raw| {
            if raw.trim() == "indefinite" {
                Some(f64::INFINITY)
            } else {
                parse_clock_ms(raw)
            }
        }),
        fill: if attr("fill")?.map(str::trim) == Some("freeze") {
            Fill::Freeze
        } else {
            Fill::Remove
        },
        values,
        key_times,
        key_splines,
        calc_mode,
        additive_sum: attr("additive")?.map(str::trim) == Some("sum"),
        accumulate_sum: attr("accumulate")?.map(str::trim) == Some("sum"),
        by_only,
        instance_begins: document.smil_instants(node).0,
        instance_ends: document.smil_instants(node).1,
        begin_ms: None,
        active_end_ms: None,
    }))
}

/// The animation's value list from `values` or the from/to/by shorthand
/// (SMIL Animation §3.2.2), plus whether `by` supplies a delta.
fn parse_value_list(
    values_attr: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    by: Option<&str>,
    kind: Kind,
) -> (Vec<String>, bool) {
    if let Some(raw) = values_attr {
        let list: Vec<String> = raw
            .split(';')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        if !list.is_empty() {
            return (list, false);
        }
    }
    match (from, to, by, kind) {
        (_, Some(to), _, Kind::Set) | (None, Some(to), None, _) => {
            (vec![to.trim().to_owned()], false)
        }
        (Some(from), Some(to), _, _) => (vec![from.trim().to_owned(), to.trim().to_owned()], false),
        (Some(from), None, Some(by), _) => {
            (vec![from.trim().to_owned(), by.trim().to_owned()], true)
        }
        (None, None, Some(by), _) => (vec![by.trim().to_owned()], true),
        _ => (Vec::new(), false),
    }
}

/// Parses one begin/end attribute into its earliest statically resolvable value.
fn parse_begin_attr(raw: Option<&str>) -> Begin {
    let Some(raw) = raw else {
        return Begin::Default;
    };
    let mut best: Option<Begin> = None;
    for part in raw.split(';') {
        let part = part.trim();
        if part.is_empty() || part == "indefinite" {
            continue;
        }
        if let Some(ms) = parse_clock_offset_ms(part) {
            let better = match &best {
                Some(Begin::Offset(existing)) => ms < *existing,
                None => true,
                _ => false,
            };
            if better {
                best = Some(Begin::Offset(ms));
            }
            continue;
        }
        if best.is_none()
            && let Some(sync) = parse_syncbase(part)
        {
            best = Some(sync);
        }
    }
    best.unwrap_or(Begin::Unresolved)
}

fn parse_syncbase(part: &str) -> Option<Begin> {
    let (base, offset) = match part.find(['+', '-']) {
        Some(index) if index > 0 => {
            let (head, tail) = part.split_at(index);
            (head.trim(), parse_clock_offset_ms(tail)?)
        }
        _ => (part, 0.0),
    };
    let (id, event) = base.split_once('.')?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    match event.trim() {
        "begin" => Some(Begin::Syncbase {
            id: id.to_owned(),
            end: false,
            offset_ms: offset,
        }),
        "end" => Some(Begin::Syncbase {
            id: id.to_owned(),
            end: true,
            offset_ms: offset,
        }),
        _ => None,
    }
}

/// Parses a SMIL clock value (`2s`, `1.5`, `500ms`, `0:01:30`, `1min`).
fn parse_clock_ms(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains(':') {
        let parts: Vec<&str> = raw.split(':').collect();
        let seconds: f64 = match parts.as_slice() {
            [h, m, s] => {
                h.parse::<f64>().ok()? * 3600.0
                    + m.parse::<f64>().ok()? * 60.0
                    + s.parse::<f64>().ok()?
            }
            [m, s] => m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?,
            _ => return None,
        };
        return Some(seconds * MS);
    }
    for (suffix, scale) in [
        ("ms", 1.0),
        ("min", 60.0 * MS),
        ("h", 3600.0 * MS),
        ("s", MS),
    ] {
        if let Some(number) = raw.strip_suffix(suffix) {
            return number.trim().parse::<f64>().ok().map(|value| value * scale);
        }
    }
    raw.parse::<f64>().ok().map(|value| value * MS)
}

/// A clock value with an optional sign, for begin offsets.
fn parse_clock_offset_ms(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('-') {
        return parse_clock_ms(rest).map(|ms| -ms);
    }
    let rest = raw.strip_prefix('+').unwrap_or(raw);
    parse_clock_ms(rest)
}

fn active_duration_ms(animation: &Animation) -> Option<f64> {
    let simple = animation.dur_ms;
    let repeated = match (simple, animation.repeat_count, animation.repeat_dur_ms) {
        (_, _, Some(repeat_dur)) => Some(repeat_dur),
        (Some(simple), Some(count), None) => Some(simple * count),
        (Some(simple), None, None) => Some(simple),
        (None, _, None) => None,
    };
    repeated.filter(|value| value.is_finite())
}

fn resolve_intervals(animations: &mut [Animation]) {
    // Seed with plain offsets, then settle syncbase chains by fixpoint.
    // A scripted `beginElement` restarts the element, so its latest instance
    // time wins over the parsed begin list (SMIL Animation §3.7.1).
    for animation in animations.iter_mut() {
        let instance = animation
            .instance_begins
            .iter()
            .copied()
            .fold(None, |best: Option<f64>, value| {
                Some(best.map_or(value, |b| b.max(value)))
            });
        animation.begin_ms = instance.or(match &animation.begin {
            Begin::Offset(ms) => Some(*ms),
            Begin::Default => Some(0.0),
            _ => None,
        });
    }
    for _ in 0..SYNC_PASSES {
        update_active_ends(animations);
        let resolved: HashMap<String, (Option<f64>, Option<f64>)> = animations
            .iter()
            .filter_map(|animation| {
                animation
                    .id
                    .clone()
                    .map(|id| (id, (animation.begin_ms, animation.active_end_ms)))
            })
            .collect();
        let mut changed = false;
        for animation in animations.iter_mut() {
            if animation.begin_ms.is_some() {
                continue;
            }
            if let Begin::Syncbase { id, end, offset_ms } = &animation.begin
                && let Some(&(base_begin, base_end)) = resolved.get(id.as_str())
            {
                let base = if *end { base_end } else { base_begin };
                if let Some(base) = base {
                    animation.begin_ms = Some(base + offset_ms);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    update_active_ends(animations);
}

/// Computes each animation's active-end instant from its begin, duration, and
/// `end` attribute (offsets and already-resolved syncbases).
fn update_active_ends(animations: &mut [Animation]) {
    let resolved: HashMap<String, (Option<f64>, Option<f64>)> = animations
        .iter()
        .filter_map(|animation| {
            animation
                .id
                .clone()
                .map(|id| (id, (animation.begin_ms, animation.active_end_ms)))
        })
        .collect();
    for animation in animations.iter_mut() {
        let Some(begin) = animation.begin_ms else {
            animation.active_end_ms = None;
            continue;
        };
        let by_duration = active_duration_ms(animation).map(|duration| begin + duration);
        let by_end_attr = match &animation.end {
            Begin::Offset(ms) => Some(*ms),
            Begin::Syncbase { id, end, offset_ms } => resolved
                .get(id.as_str())
                .and_then(|&(base_begin, base_end)| if *end { base_end } else { base_begin })
                .map(|base| base + offset_ms),
            Begin::Default | Begin::Unresolved => None,
        };
        let by_instance = animation
            .instance_ends
            .iter()
            .copied()
            .filter(|end| *end >= begin)
            .fold(None, |best: Option<f64>, value| {
                Some(best.map_or(value, |b| b.min(value)))
            });
        let bounded = match (by_duration, by_end_attr) {
            (Some(a), Some(b)) => Some(a.min(b.max(begin))),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b.max(begin)),
            (None, None) => None,
        };
        animation.active_end_ms = match (bounded, by_instance) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        };
    }
}

/// Samples one animation at `at_ms`, returning `(attribute, value)`.
fn sample_animation(
    document: &Document,
    animation: &Animation,
    begin_ms: f64,
    at_ms: f64,
    frozen: bool,
) -> Result<Option<(String, String)>, DomError> {
    let local = (at_ms - begin_ms).max(0.0);
    let simple = animation.dur_ms.unwrap_or(f64::INFINITY);
    let (iteration, simple_time) = if simple.is_finite() && simple > 0.0 {
        let mut iteration = (local / simple).floor();
        let mut time = local - iteration * simple;
        // The frozen sample at the active end uses the last instant.
        if frozen && time == 0.0 && iteration > 0.0 {
            iteration -= 1.0;
            time = simple;
        }
        (iteration, time)
    } else {
        (0.0, local)
    };
    let progress = if simple.is_finite() && simple > 0.0 {
        (simple_time / simple).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let value = compute_value(document, animation, progress, iteration)?;
    let Some(value) = value else {
        return Ok(None);
    };
    let attr = match animation.kind {
        Kind::Transform | Kind::Motion => "transform".to_owned(),
        _ => animation.attribute.clone().unwrap_or_default(),
    };
    if attr.is_empty() {
        return Ok(None);
    }
    Ok(Some((attr, value)))
}

fn spline(progress: f64, control: [f64; 4]) -> f64 {
    // Cubic Bezier on (0,0)..(1,1) with the given control points, solved for
    // the parameter by bisection (CSS Easing 1 §2.2.1).
    let [x1, y1, x2, y2] = control;
    let x =
        |t: f64| 3.0 * t * (1.0 - t) * (1.0 - t) * x1 + 3.0 * t * t * (1.0 - t) * x2 + t * t * t;
    let y =
        |t: f64| 3.0 * t * (1.0 - t) * (1.0 - t) * y1 + 3.0 * t * t * (1.0 - t) * y2 + t * t * t;
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for _ in 0..32 {
        let mid = f64::midpoint(lo, hi);
        if x(mid) < progress {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    y(f64::midpoint(lo, hi))
}

/// Picks the segment and local progress across the value list.
fn segment_progress(animation: &Animation, progress: f64) -> (usize, f64) {
    let count = animation.values.len();
    if count < 2 {
        return (0, progress);
    }
    let segments = count - 1;
    if animation.key_times.len() == count {
        let times = &animation.key_times;
        let mut index = 0;
        while index + 1 < segments && progress >= times[index + 1] && times[index + 1] < 1.0 {
            index += 1;
        }
        if progress >= 1.0 {
            index = segments - 1;
        }
        let span = (times[index + 1] - times[index]).max(1e-9);
        let local = ((progress - times[index]) / span).clamp(0.0, 1.0);
        return (index, local);
    }
    #[allow(clippy::cast_precision_loss)]
    let scaled = progress * segments as f64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let index = (scaled.floor() as usize).min(segments - 1);
    #[allow(clippy::cast_precision_loss)]
    (index, scaled - index as f64)
}

fn compute_value(
    document: &Document,
    animation: &Animation,
    progress: f64,
    iteration: f64,
) -> Result<Option<String>, DomError> {
    if animation.kind == Kind::Motion {
        return motion_value(document, animation, progress);
    }
    if animation.kind == Kind::Set {
        return Ok(animation.values.first().cloned());
    }
    if animation.values.len() == 1 {
        // A to- or by-animation blends from the target's underlying value
        // (SMIL Animation §3.2.2); without one, only the final value is exact.
        let single = animation.values.first().cloned();
        let Some(single) = single else {
            return Ok(None);
        };
        if animation.kind == Kind::Transform {
            return Ok((progress >= 1.0).then(|| transform_value(animation, &single)));
        }
        let underlying = animation
            .attribute
            .as_deref()
            .map(|name| document.attribute(animation.target, name))
            .transpose()?
            .flatten()
            .map(str::to_owned);
        if let Some(underlying) = underlying
            && let Some(mixed) =
                interpolate_value(&underlying, &single, progress, animation.by_only)
        {
            return Ok(Some(mixed));
        }
        return Ok((progress >= 1.0 && !animation.by_only).then_some(single));
    }
    let (index, mut local) = segment_progress(animation, progress);
    match animation.calc_mode {
        CalcMode::Discrete => {
            let pick = if local >= 1.0 { index + 1 } else { index };
            let value = animation.values.get(pick.min(animation.values.len() - 1));
            if animation.kind == Kind::Transform {
                return Ok(value.map(|args| transform_value(animation, args)));
            }
            return Ok(value.cloned());
        }
        CalcMode::Spline => {
            if let Some(control) = animation.key_splines.get(index) {
                local = spline(local, *control);
            }
        }
        CalcMode::Linear | CalcMode::Paced => {}
    }
    let from = &animation.values[index];
    let to = &animation.values[index + 1];
    let interpolated = interpolate_value(from, to, local, animation.by_only).unwrap_or_else(|| {
        if local < 0.5 {
            from.clone()
        } else {
            to.clone()
        }
    });
    let mut value = interpolated;
    if animation.accumulate_sum
        && iteration > 0.0
        && let Some(last) = animation.values.last()
        && let Some(accumulated) = accumulate_value(&value, last, iteration)
    {
        value = accumulated;
    }
    if animation.kind == Kind::Transform {
        return Ok(Some(transform_value(animation, &value)));
    }
    Ok(Some(value))
}

fn transform_value(animation: &Animation, args: &str) -> String {
    format!("{}({})", animation.transform_kind, args.replace(',', " "))
}

fn motion_value(
    document: &Document,
    animation: &Animation,
    progress: f64,
) -> Result<Option<String>, DomError> {
    let path_data = if let Some(d) = document.attribute(animation.node, "path")? {
        Some(d.to_owned())
    } else {
        let mut found = None;
        let mut child = document.first_child(animation.node)?;
        while let Some(slot) = child {
            child = document.next_sibling(slot)?;
            if document.node_type(slot)? == 1 && document.element_local_name(slot)? == "mpath" {
                let href = match document.attribute(slot, "href")? {
                    Some(value) => Some(value),
                    None => document.get_attribute_ns(
                        slot,
                        Some("http://www.w3.org/1999/xlink"),
                        "href",
                    )?,
                };
                if let Some(id) = href.and_then(|href| href.trim().strip_prefix('#'))
                    && let Some(target) = document.get_element_by_id(id)?
                    && let Some(d) = document.attribute(target, "d")?
                {
                    found = Some(d.to_owned());
                }
                break;
            }
        }
        found
    };
    let (point, angle) = if let Some(d) = path_data {
        let sampled = ae_layout::SampledSvgPath::from_path_data(&d);
        let total = sampled.total_length();
        if total <= 0.0 {
            return Ok(None);
        }
        let Some((point, angle)) = sampled.sample((progress * total).clamp(0.0, total)) else {
            return Ok(None);
        };
        (point, angle)
    } else if animation.values.len() >= 2 {
        let (index, local) = segment_progress(animation, progress);
        let from = parse_point(&animation.values[index]);
        let to = parse_point(&animation.values[index + 1]);
        let (Some(from), Some(to)) = (from, to) else {
            return Ok(None);
        };
        (
            [
                from[0] + (to[0] - from[0]) * local,
                from[1] + (to[1] - from[1]) * local,
            ],
            (to[1] - from[1]).atan2(to[0] - from[0]),
        )
    } else {
        return Ok(None);
    };
    let rotate = document.attribute(animation.node, "rotate")?;
    let mut value = format!("translate({}, {})", point[0], point[1]);
    let rotation = match rotate.map(str::trim) {
        Some("auto") => Some(angle.to_degrees()),
        Some("auto-reverse") => Some(angle.to_degrees() + 180.0),
        Some(deg) => deg.parse::<f64>().ok(),
        None => None,
    };
    if let Some(rotation) = rotation {
        use std::fmt::Write as _;
        let _ = write!(value, " rotate({rotation})");
    }
    Ok(Some(value))
}

fn parse_point(raw: &str) -> Option<[f64; 2]> {
    let mut parts = raw
        .split([',', ' '])
        .filter(|token| !token.is_empty())
        .map(|token| token.trim().parse::<f64>().ok());
    let x = parts.next()??;
    let y = parts.next()??;
    Some([x, y])
}

/// Linear interpolation between two attribute values: number lists with a
/// shared suffix, or colors. `by_mode` treats `to` as a delta.
fn interpolate_value(from: &str, to: &str, t: f64, by_mode: bool) -> Option<String> {
    if let (Some(a), Some(b)) = (parse_number_suffix(from), parse_number_suffix(to)) {
        if a.1 == b.1 {
            let target = if by_mode { a.0 + b.0 } else { b.0 };
            let value = a.0 + (target - a.0) * t;
            return Some(format!("{value}{}", a.1));
        }
        return None;
    }
    if let (Ok(a), Ok(b)) = (parse_color(from), parse_color(to)) {
        let a = a.resolve(Rgba::BLACK, false);
        let b = b.resolve(Rgba::BLACK, false);
        #[allow(clippy::cast_possible_truncation)]
        let mix = |x: f32, y: f32| f64::from(x) + (f64::from(y) - f64::from(x)) * t;
        let color = Rgba::new(
            #[allow(clippy::cast_possible_truncation)]
            {
                mix(a.r, b.r) as f32
            },
            #[allow(clippy::cast_possible_truncation)]
            {
                mix(a.g, b.g) as f32
            },
            #[allow(clippy::cast_possible_truncation)]
            {
                mix(a.b, b.b) as f32
            },
            #[allow(clippy::cast_possible_truncation)]
            {
                mix(a.a, b.a) as f32
            },
        );
        let [red, green, blue, alpha] = color.to_u8_rgba();
        return Some(if alpha == 255 {
            format!("rgb({red}, {green}, {blue})")
        } else {
            format!("rgba({red}, {green}, {blue}, {})", f64::from(alpha) / 255.0)
        });
    }
    // Number lists of equal length with matching separators (e.g. transform
    // arguments, viewBox, dash arrays).
    let a_numbers = parse_number_list(from)?;
    let b_numbers = parse_number_list(to)?;
    if a_numbers.len() != b_numbers.len() || a_numbers.is_empty() {
        return None;
    }
    let mixed: Vec<String> = a_numbers
        .iter()
        .zip(&b_numbers)
        .map(|(a, b)| {
            let target = if by_mode { a + b } else { *b };
            let value = a + (target - a) * t;
            format!("{value}")
        })
        .collect();
    Some(mixed.join(" "))
}

fn accumulate_value(value: &str, last: &str, iteration: f64) -> Option<String> {
    let base = parse_number_suffix(value)?;
    let step = parse_number_suffix(last)?;
    if base.1 != step.1 {
        return None;
    }
    let accumulated = base.0 + step.0 * iteration;
    Some(format!("{accumulated}{}", base.1))
}

fn parse_number_suffix(raw: &str) -> Option<(f64, String)> {
    let raw = raw.trim();
    let split = raw
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .unwrap_or(raw.len());
    let (number, suffix) = raw.split_at(split);
    let value = number
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())?;
    Some((value, suffix.trim().to_owned()))
}

fn parse_number_list(raw: &str) -> Option<Vec<f64>> {
    let mut out = Vec::new();
    for token in raw
        .split([' ', ',', '\t', '\n', '\r'])
        .filter(|t| !t.is_empty())
    {
        out.push(token.parse::<f64>().ok().filter(|v| v.is_finite())?);
    }
    (!out.is_empty()).then_some(out)
}
