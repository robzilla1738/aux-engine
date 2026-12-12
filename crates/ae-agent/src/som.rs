//! Generation-stamped `NodeRef`, viewport-partitioned structural diffs,
//! occlusion-aware hit-target verification, and atomic visual + semantic
//! snapshots with Set-of-Mark (`SoM`) RGBA8 overlays (`SPEC.md §22.2–22.4`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ae_a11y::Snapshot;

use crate::provenance::{
    NodeBounds, NodeProvenance, Rgba8, StyleProbe, ViewportRect, audit_provenance,
};
use crate::tree::{SemanticDiff, SemanticNode, diff, semantic_tree};

/// Generation-stamped handle addressing a specific semantic/DOM node across
/// mutations (`SPEC.md §22.2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeRef {
    /// Document / snapshot mutation generation.
    pub generation: u64,
    /// Snapshot node ID within that generation.
    pub node_id: u32,
}

impl NodeRef {
    /// Constructs a generation-stamped node reference.
    #[must_use]
    pub const fn new(generation: u64, node_id: u32) -> Self {
        Self {
            generation,
            node_id,
        }
    }

    /// Parses canonical `"g<generation>:n<node_id>"` handle text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (gen_part, node_part) = text.split_once(':')?;
        let generation = gen_part.strip_prefix('g')?.parse::<u64>().ok()?;
        let node_id = node_part.strip_prefix('n')?.parse::<u32>().ok()?;
        if node_id == 0 {
            return None;
        }
        Some(Self {
            generation,
            node_id,
        })
    }
}

impl fmt::Display for NodeRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "g{}:n{}", self.generation, self.node_id)
    }
}

/// Structural diff partitioned into in-viewport vs. out-of-viewport changes
/// (`SPEC.md §22.2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportDiff {
    /// Baseline snapshot revision compared against.
    pub since_revision: u64,
    /// Current snapshot revision.
    pub current_revision: u64,
    /// Added, removed, and renamed semantic node IDs intersecting the viewport.
    pub in_viewport: SemanticDiff,
    /// Added, removed, and renamed semantic node IDs outside the viewport.
    pub out_of_viewport: SemanticDiff,
}

/// Computes the structural diff from `before` to `after` and partitions every
/// changed ID by whether its old or new [`NodeBounds`] intersects `viewport`.
#[must_use]
pub fn diff_by_viewport(
    since_revision: u64,
    current_revision: u64,
    before: &[SemanticNode],
    before_bounds: &BTreeMap<u32, NodeBounds>,
    after: &[SemanticNode],
    after_bounds: &BTreeMap<u32, NodeBounds>,
    viewport: ViewportRect,
) -> ViewportDiff {
    let full = diff(before, after);
    let touches_viewport = |id: u32| -> bool {
        let old_vis = before_bounds
            .get(&id)
            .is_some_and(|rect| rect.intersects(viewport));
        let new_vis = after_bounds
            .get(&id)
            .is_some_and(|rect| rect.intersects(viewport));
        old_vis || new_vis
    };
    let split = |ids: Vec<u32>| -> (Vec<u32>, Vec<u32>) {
        let mut inside = Vec::new();
        let mut outside = Vec::new();
        for id in ids {
            if touches_viewport(id) {
                inside.push(id);
            } else {
                outside.push(id);
            }
        }
        (inside, outside)
    };
    let (added_in, added_out) = split(full.added);
    let (removed_in, removed_out) = split(full.removed);
    let (renamed_in, renamed_out) = split(full.renamed);
    ViewportDiff {
        since_revision,
        current_revision,
        in_viewport: SemanticDiff {
            added: added_in,
            removed: removed_in,
            renamed: renamed_in,
        },
        out_of_viewport: SemanticDiff {
            added: added_out,
            removed: removed_out,
            renamed: renamed_out,
        },
    }
}

/// Hit-testability and occlusion verdict for an interactive target (`SPEC.md §22.3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitStatus {
    /// Unoccluded clickable point `(hit_x, hit_y)` inside the viewport.
    Clear {
        /// Document/viewport X coordinate in CSS pixels.
        hit_x: i32,
        /// Document/viewport Y coordinate in CSS pixels.
        hit_y: i32,
    },
    /// Every candidate point on the target is intercepted by a higher-stacking overlay.
    Occluded {
        /// Snapshot node ID of the topmost intercepting element.
        blocker_node_id: u32,
    },
    /// Target box does not intersect the active viewport.
    OffViewport,
    /// Target box has zero area or `display: none` / `pointer-events: none`.
    NotHittable,
}

/// One numbered Set-of-Mark (`SoM`) interactive target entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkEntry {
    /// 1-based Set-of-Mark badge number rendered onto the frame overlay.
    pub mark_id: u32,
    /// Generation-stamped handle for direct `perform()` dispatch.
    pub node_ref: NodeRef,
    /// Canonical ARIA role name.
    pub role: &'static str,
    /// Accessible name.
    pub name: String,
    /// Target bounding box in CSS pixels.
    pub bounds: NodeBounds,
    /// Occlusion and hit-test verification status.
    pub hit: HitStatus,
}

/// Atomic single-frame capture pairing semantic tree, Set-of-Mark interactive
/// directory, provenance audit, and RGBA8 pixels (`SPEC.md §22.4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicSnapshot {
    /// Monotonic frame / document revision.
    pub frame_revision: u64,
    /// Framebuffer width in pixels.
    pub width: u32,
    /// Framebuffer height in pixels.
    pub height: u32,
    /// Semantic accessibility tree captured at `frame_revision`.
    pub tree: Vec<SemanticNode>,
    /// 1-based Set-of-Mark interactive element table.
    pub marks: Vec<MarkEntry>,
    /// Provenance & hidden-text audit captured at `frame_revision`.
    pub provenance: Vec<NodeProvenance>,
    /// RGBA8 pixel buffer (`width * height * 4` bytes), with optional `SoM` overlay.
    pub rgba: Vec<u8>,
}

/// Error returned when frame buffer dimensions do not match `base_rgba`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotCaptureError {
    /// `width * height * 4` overflowed `usize` or disagreed with `base_rgba.len()`.
    BufferSizeMismatch {
        /// Expected byte length.
        expected: usize,
        /// Actual byte length supplied.
        actual: usize,
    },
}

impl fmt::Display for SnapshotCaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferSizeMismatch { expected, actual } => write!(
                formatter,
                "RGBA8 framebuffer size mismatch: expected {expected} bytes, got {actual}"
            ),
        }
    }
}

impl std::error::Error for SnapshotCaptureError {}

/// Evaluates occlusion-aware hit-test status for `target_id` within `viewport`.
#[must_use]
pub fn verify_hit_target(
    target_id: u32,
    snapshot: &Snapshot,
    viewport: ViewportRect,
    probes: &BTreeMap<u32, StyleProbe>,
) -> HitStatus {
    let Some(target) = probes.get(&target_id) else {
        return HitStatus::NotHittable;
    };
    if target.display_none
        || target.visibility_hidden
        || !target.pointer_events
        || target.bounds.is_empty()
    {
        return HitStatus::NotHittable;
    }
    let effective = match target.clip_rect {
        Some(clip) => match target.bounds.intersect(clip) {
            Some(clipped) => clipped,
            None => return HitStatus::OffViewport,
        },
        None => target.bounds,
    };
    let Some(visible) = effective.intersect(viewport) else {
        return HitStatus::OffViewport;
    };
    let related = related_lineage(snapshot, target_id);
    let mut first_blocker = None;
    for (px, py) in candidate_points(visible) {
        match topmost_blocker(target_id, target.z_index, (px, py), &related, probes) {
            None => {
                return HitStatus::Clear {
                    hit_x: px,
                    hit_y: py,
                };
            }
            Some(blocker) => {
                if first_blocker.is_none() {
                    first_blocker = Some(blocker);
                }
            }
        }
    }
    match first_blocker {
        Some(blocker_node_id) => HitStatus::Occluded { blocker_node_id },
        None => HitStatus::NotHittable,
    }
}

/// Captures an [`AtomicSnapshot`] from the same `frame_revision`, optionally
/// drawing crisp Set-of-Mark (`SoM`) 1px boxes and numbered badges onto `rgba`.
///
/// # Errors
/// Returns [`SnapshotCaptureError::BufferSizeMismatch`] if `base_rgba.len()`
/// does not equal `width * height * 4`.
pub fn capture_atomic_snapshot(
    frame_revision: u64,
    snapshot: &Snapshot,
    base_rgba: &[u8],
    width: u32,
    height: u32,
    probes: &BTreeMap<u32, StyleProbe>,
    draw_overlay: bool,
) -> Result<AtomicSnapshot, SnapshotCaptureError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(SnapshotCaptureError::BufferSizeMismatch {
            expected: usize::MAX,
            actual: base_rgba.len(),
        })?;
    if base_rgba.len() != expected {
        return Err(SnapshotCaptureError::BufferSizeMismatch {
            expected,
            actual: base_rgba.len(),
        });
    }
    let viewport = ViewportRect::new(0, 0, width, height);
    let tree = semantic_tree(snapshot);
    let provenance = audit_provenance(snapshot, viewport, probes);
    let marks = collect_marks(frame_revision, &tree, snapshot, viewport, probes);
    let mut rgba = base_rgba.to_vec();
    if draw_overlay {
        render_set_of_marks(&mut rgba, width, height, &marks);
    }
    Ok(AtomicSnapshot {
        frame_revision,
        width,
        height,
        tree,
        marks,
        provenance,
        rgba,
    })
}

/// Draws deterministic Set-of-Mark (`SoM`) borders and 1-based numeric badges
/// into an `RGBA8` framebuffer of dimensions `width × height`.
pub fn render_set_of_marks(rgba: &mut [u8], width: u32, height: u32, marks: &[MarkEntry]) {
    let viewport = ViewportRect::new(0, 0, width, height);
    for mark in marks {
        let Some(clipped) = mark.bounds.intersect(viewport) else {
            continue;
        };
        let accent = palette_color(mark.mark_id);
        draw_border_1px(rgba, width, height, clipped, accent);
        draw_badge(
            rgba,
            width,
            height,
            clipped.x,
            clipped.y,
            mark.mark_id,
            accent,
        );
    }
}

fn collect_marks(
    generation: u64,
    tree: &[SemanticNode],
    snapshot: &Snapshot,
    viewport: ViewportRect,
    probes: &BTreeMap<u32, StyleProbe>,
) -> Vec<MarkEntry> {
    let mut marks = Vec::new();
    let mut stack: Vec<&SemanticNode> = tree.iter().rev().collect();
    let mut next_mark = 1_u32;
    while let Some(node) = stack.pop() {
        if is_interactive_role(node.role)
            && let Some(probe) = probes.get(&node.id)
        {
            let hit = verify_hit_target(node.id, snapshot, viewport, probes);
            marks.push(MarkEntry {
                mark_id: next_mark,
                node_ref: NodeRef::new(generation, node.id),
                role: node.role,
                name: node.name.clone(),
                bounds: probe.bounds,
                hit,
            });
            next_mark = next_mark.saturating_add(1);
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    marks
}

fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "checkbox"
            | "radio"
            | "combobox"
            | "listbox"
            | "option"
            | "slider"
            | "spinbutton"
    )
}

fn candidate_points(rect: NodeBounds) -> Vec<(i32, i32)> {
    let mut pts = Vec::with_capacity(5);
    if let Some(center) = rect.center() {
        pts.push(center);
    }
    let x_q1 = rect
        .x
        .saturating_add(i32::try_from(rect.width / 4).unwrap_or(0));
    let x_q3 = rect
        .x
        .saturating_add(i32::try_from((rect.width * 3) / 4).unwrap_or(0));
    let y_q1 = rect
        .y
        .saturating_add(i32::try_from(rect.height / 4).unwrap_or(0));
    let y_q3 = rect
        .y
        .saturating_add(i32::try_from((rect.height * 3) / 4).unwrap_or(0));
    for pt in [(x_q1, y_q1), (x_q3, y_q1), (x_q1, y_q3), (x_q3, y_q3)] {
        if rect.contains_point(pt.0, pt.1) && !pts.contains(&pt) {
            pts.push(pt);
        }
    }
    pts
}

fn related_lineage(snapshot: &Snapshot, target_id: u32) -> BTreeSet<u32> {
    let mut parents = BTreeMap::new();
    for node in snapshot.nodes() {
        if let Some(p) = node.parent {
            parents.insert(node.id, p);
        }
    }
    let mut related = BTreeSet::new();
    let mut cursor = Some(target_id);
    while let Some(id) = cursor {
        related.insert(id);
        cursor = parents.get(&id).copied();
    }
    for node in snapshot.nodes() {
        let mut walk = node.parent;
        while let Some(anc) = walk {
            if anc == target_id {
                related.insert(node.id);
                break;
            }
            walk = parents.get(&anc).copied();
        }
    }
    related
}

fn topmost_blocker(
    target_id: u32,
    target_z: i32,
    point: (i32, i32),
    related: &BTreeSet<u32>,
    probes: &BTreeMap<u32, StyleProbe>,
) -> Option<u32> {
    let mut winner: Option<(i32, u32)> = None;
    for (&id, probe) in probes {
        if related.contains(&id)
            || probe.display_none
            || probe.visibility_hidden
            || !probe.pointer_events
        {
            continue;
        }
        let paints_above = (probe.z_index, id) > (target_z, target_id);
        if !paints_above {
            continue;
        }
        let box_rect = match probe.clip_rect {
            Some(clip) => match probe.bounds.intersect(clip) {
                Some(r) => r,
                None => continue,
            },
            None => probe.bounds,
        };
        if box_rect.contains_point(point.0, point.1)
            && winner.is_none_or(|prev| (probe.z_index, id) > prev)
        {
            winner = Some((probe.z_index, id));
        }
    }
    winner.map(|(_, id)| id)
}

const fn palette_color(mark_id: u32) -> Rgba8 {
    match mark_id % 4 {
        1 => Rgba8::rgb(220, 38, 38),
        2 => Rgba8::rgb(37, 99, 235),
        3 => Rgba8::rgb(5, 150, 105),
        _ => Rgba8::rgb(147, 51, 234),
    }
}

fn put_pixel(rgba: &mut [u8], width: u32, height: u32, x: i32, y: i32, color: Rgba8) {
    if x < 0 || y < 0 {
        return;
    }
    let (Ok(ux), Ok(uy)) = (u32::try_from(x), u32::try_from(y)) else {
        return;
    };
    if ux >= width || uy >= height {
        return;
    }
    let idx = ((uy as usize) * (width as usize) + (ux as usize)) * 4;
    if let Some(dst) = rgba.get_mut(idx..idx + 4) {
        dst[0] = color.r;
        dst[1] = color.g;
        dst[2] = color.b;
        dst[3] = color.a;
    }
}

fn draw_border_1px(rgba: &mut [u8], width: u32, height: u32, rect: NodeBounds, color: Rgba8) {
    let w = i32::try_from(rect.width).unwrap_or(0);
    let h = i32::try_from(rect.height).unwrap_or(0);
    for dx in 0..w {
        put_pixel(rgba, width, height, rect.x + dx, rect.y, color);
        put_pixel(rgba, width, height, rect.x + dx, rect.y + h - 1, color);
    }
    for dy in 0..h {
        put_pixel(rgba, width, height, rect.x, rect.y + dy, color);
        put_pixel(rgba, width, height, rect.x + w - 1, rect.y + dy, color);
    }
}

fn draw_badge(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    mark_id: u32,
    bg: Rgba8,
) {
    let text = mark_id.to_string();
    let badge_w = i32::try_from(text.len() * 4 + 3).unwrap_or(7);
    let badge_h = 7_i32;
    for dy in 0..badge_h {
        for dx in 0..badge_w {
            put_pixel(rgba, width, height, origin_x + dx, origin_y + dy, bg);
        }
    }
    let white = Rgba8::rgb(255, 255, 255);
    for (idx, ch) in text.chars().enumerate() {
        let glyph = digit_glyph_3x5(ch);
        let gx = origin_x + 2 + i32::try_from(idx * 4).unwrap_or(0);
        let gy = origin_y + 1;
        for row in 0..5_u8 {
            let bits = (glyph >> ((4 - row) * 3)) & 0b111;
            for col in 0..3_u8 {
                if (bits >> (2 - col)) & 1 == 1 {
                    put_pixel(
                        rgba,
                        width,
                        height,
                        gx + i32::from(col),
                        gy + i32::from(row),
                        white,
                    );
                }
            }
        }
    }
}

const fn digit_glyph_3x5(ch: char) -> u16 {
    match ch {
        '0' => 0b111_101_101_101_111,
        '1' => 0b010_110_010_010_111,
        '2' => 0b111_001_111_100_111,
        '3' => 0b111_001_111_001_111,
        '4' => 0b101_101_111_001_001,
        '5' => 0b111_100_111_001_111,
        '6' => 0b111_100_111_101_111,
        '7' => 0b111_001_001_010_010,
        '8' => 0b111_101_111_101_111,
        '9' => 0b111_101_111_001_111,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_a11y::{Attribute, SnapshotNode};

    fn el(id: u32, parent: Option<u32>, tag: &str, attrs: &[(&str, &str)]) -> SnapshotNode {
        SnapshotNode {
            id,
            parent,
            local_name: tag.to_owned(),
            attributes: attrs
                .iter()
                .map(|(k, v)| Attribute {
                    name: (*k).to_owned(),
                    value: (*v).to_owned(),
                })
                .collect(),
            text: String::new(),
        }
    }

    #[test]
    fn atomic_snapshot_renders_som_badges_detects_occlusion_and_splits_viewport_diffs()
    -> Result<(), String> {
        let parsed_ref = NodeRef::parse("g42:n7").ok_or("parse NodeRef")?;
        assert_eq!(parsed_ref, NodeRef::new(42, 7));
        assert_eq!(parsed_ref.to_string(), "g42:n7");
        assert_eq!(NodeRef::parse("g1:n0"), None);

        let snap1 = Snapshot::new(vec![
            el(1, None, "body", &[]),
            el(2, Some(1), "button", &[("aria-label", "Pay now")]),
            el(3, Some(1), "button", &[("aria-label", "Covered button")]),
            el(4, Some(1), "div", &[("id", "modal-backdrop")]),
            el(
                5,
                Some(1),
                "a",
                &[("href", "/terms"), ("aria-label", "Terms")],
            ),
        ])
        .map_err(|e| e.to_string())?;

        let mut probes1 = BTreeMap::new();
        probes1.insert(
            2,
            StyleProbe::visible_first_party("https://pay.example", NodeBounds::new(10, 10, 40, 18)),
        );
        probes1.insert(
            3,
            StyleProbe::visible_first_party("https://pay.example", NodeBounds::new(10, 40, 40, 18)),
        );
        let mut overlay =
            StyleProbe::visible_first_party("https://pay.example", NodeBounds::new(8, 38, 44, 22));
        overlay.z_index = 10;
        probes1.insert(4, overlay);
        // Below the 100x80 viewport:
        probes1.insert(
            5,
            StyleProbe::visible_first_party(
                "https://pay.example",
                NodeBounds::new(10, 200, 50, 16),
            ),
        );

        let base_rgba = vec![240_u8; 100 * 80 * 4];
        let captured = capture_atomic_snapshot(7, &snap1, &base_rgba, 100, 80, &probes1, true)
            .map_err(|e| e.to_string())?;
        assert_eq!(captured.marks.len(), 3);
        assert_eq!(
            captured.marks[0].hit,
            HitStatus::Clear {
                hit_x: 30,
                hit_y: 19
            }
        );
        assert_eq!(
            captured.marks[1].hit,
            HitStatus::Occluded { blocker_node_id: 4 }
        );
        assert_eq!(captured.marks[2].hit, HitStatus::OffViewport);
        // SoM overlay drew badge & border pixels onto the framebuffer:
        assert_ne!(captured.rgba, base_rgba);

        // Mutate one in-viewport button and one out-of-viewport link:
        let snap2 = Snapshot::new(vec![
            el(1, None, "body", &[]),
            el(2, Some(1), "button", &[("aria-label", "Paid")]),
            el(3, Some(1), "button", &[("aria-label", "Covered button")]),
            el(
                5,
                Some(1),
                "a",
                &[("href", "/privacy"), ("aria-label", "Privacy")],
            ),
            el(6, Some(1), "button", &[("aria-label", "Footer help")]),
        ])
        .map_err(|e| e.to_string())?;
        let mut bounds1: BTreeMap<u32, NodeBounds> =
            probes1.iter().map(|(&id, p)| (id, p.bounds)).collect();
        let mut bounds2 = bounds1.clone();
        bounds2.insert(6, NodeBounds::new(10, 260, 60, 18));
        let tree2 = semantic_tree(&snap2);

        let vp_diff = diff_by_viewport(
            7,
            8,
            &captured.tree,
            &bounds1,
            &tree2,
            &bounds2,
            ViewportRect::new(0, 0, 100, 80),
        );
        bounds1.clear();
        assert_eq!(vp_diff.in_viewport.renamed, vec![2]);
        assert_eq!(vp_diff.in_viewport.added, Vec::<u32>::new());
        assert_eq!(vp_diff.out_of_viewport.renamed, vec![5]);
        assert_eq!(vp_diff.out_of_viewport.added, vec![6]);
        Ok(())
    }
}
