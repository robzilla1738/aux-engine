//! Engine-native action preparation and quiescence-gated execution
//! (`SPEC.md §22.3`).
//!
//! Actions target a generation-stamped [`NodeRef`] directly. Before dispatch
//! the engine verifies the generation, checks real paint geometry and
//! occlusion from [`StyleProbe`]s, and computes the scroll delta needed to
//! bring an off-viewport target into the active viewport. A target that is
//! occluded by a higher stacking overlay is rejected instead of clicking
//! through it. Dispatch is a caller-supplied closure so this crate stays free
//! of an input backend; after dispatch the action only succeeds once
//! [`Quiescence::is_quiet`] is true, and the result carries the exact
//! viewport-partitioned structural diff between the before and after frames.

use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::Snapshot;

use crate::provenance::{NodeBounds, StyleProbe, ViewportRect};
use crate::quiescence::Quiescence;
use crate::som::{HitStatus, NodeRef, ViewportDiff, diff_by_viewport, verify_hit_target};
use crate::tree::SemanticNode;

/// An engine-native agent action targeting a [`NodeRef`] (`SPEC.md §22.3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    /// Single primary click on the target.
    Click {
        /// Generation-stamped target handle.
        target: NodeRef,
    },
    /// Double click on the target.
    DoubleClick {
        /// Generation-stamped target handle.
        target: NodeRef,
    },
    /// Type text into the focused control at the target.
    Type {
        /// Generation-stamped target handle.
        target: NodeRef,
        /// UTF-8 text to type.
        text: String,
    },
    /// Replace the value of the target control with `text`.
    Fill {
        /// Generation-stamped target handle.
        target: NodeRef,
        /// Replacement text.
        text: String,
    },
    /// Choose `value` in a select/listbox target.
    Select {
        /// Generation-stamped target handle.
        target: NodeRef,
        /// Option value to select.
        value: String,
    },
    /// Scroll the target's scroller by the given offsets.
    Scroll {
        /// Generation-stamped target handle.
        target: NodeRef,
        /// Horizontal scroll delta in CSS pixels.
        scroll_x: i32,
        /// Vertical scroll delta in CSS pixels.
        scroll_y: i32,
    },
    /// Drag from the target center to `(to_x, to_y)`.
    Drag {
        /// Generation-stamped target handle.
        target: NodeRef,
        /// Destination X in CSS pixels.
        to_x: i32,
        /// Destination Y in CSS pixels.
        to_y: i32,
    },
    /// Hover the pointer over the target.
    Hover {
        /// Generation-stamped target handle.
        target: NodeRef,
    },
    /// Send a key press, optionally after focusing `target`.
    Key {
        /// Optional generation-stamped target to focus first.
        target: Option<NodeRef>,
        /// Key identifier such as `"Enter"` or `"Tab"`.
        key: String,
    },
}

impl AgentAction {
    /// Target handle when the action has one.
    #[must_use]
    pub const fn target(&self) -> Option<NodeRef> {
        match self {
            Self::Click { target }
            | Self::DoubleClick { target }
            | Self::Type { target, .. }
            | Self::Fill { target, .. }
            | Self::Select { target, .. }
            | Self::Scroll { target, .. }
            | Self::Drag { target, .. }
            | Self::Hover { target } => Some(*target),
            Self::Key { target, .. } => *target,
        }
    }
}

/// Why an action could not be prepared or completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionError {
    /// The action's [`NodeRef`] came from an older generation.
    StaleNodeRef {
        /// Stale handle supplied by the caller.
        target: NodeRef,
        /// Live document generation.
        current_generation: u64,
    },
    /// The generation is current but no probe exists for the node.
    UnknownTarget {
        /// Target handle.
        target: NodeRef,
    },
    /// The target has no painted, hit-testable box.
    NotHittable {
        /// Target handle.
        target: NodeRef,
    },
    /// A higher-stacking element intercepts every candidate point.
    Occluded {
        /// Target handle.
        target: NodeRef,
        /// Topmost intercepting node.
        blocker_node_id: u32,
    },
    /// The target stayed outside the viewport after scrolling into view.
    OffViewport {
        /// Target handle.
        target: NodeRef,
    },
    /// The engine was still busy after dispatch.
    NotQuiescent {
        /// Remaining open tasks.
        open_tasks: u64,
    },
    /// The caller's input backend rejected dispatch.
    Dispatch {
        /// Input error detail.
        reason: String,
    },
}

impl fmt::Display for ActionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleNodeRef {
                target,
                current_generation,
            } => write!(
                formatter,
                "stale node ref {target} (current generation {current_generation})"
            ),
            Self::UnknownTarget { target } => write!(formatter, "unknown target {target}"),
            Self::NotHittable { target } => write!(formatter, "target {target} is not hittable"),
            Self::Occluded {
                target,
                blocker_node_id,
            } => write!(
                formatter,
                "target {target} is occluded by node {blocker_node_id}"
            ),
            Self::OffViewport { target } => {
                write!(formatter, "target {target} is outside the viewport")
            }
            Self::NotQuiescent { open_tasks } => {
                write!(
                    formatter,
                    "engine is not quiescent ({open_tasks} open tasks)"
                )
            }
            Self::Dispatch { reason } => write!(formatter, "action dispatch failed: {reason}"),
        }
    }
}

impl std::error::Error for ActionError {}

/// Verified target geometry and scroll adjustment for one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedAction {
    /// Action being executed.
    pub action: AgentAction,
    /// Verified hit point in the scrolled viewport, when the action targets a
    /// node.
    pub hit_point: Option<(i32, i32)>,
    /// Scroll offset (`dx`, `dy`) needed to bring the target into view.
    pub scroll_delta: (i32, i32),
    /// Viewport after applying [`Self::scroll_delta`].
    pub effective_viewport: ViewportRect,
}

/// One captured frame view: snapshot, semantic tree, and style probes.
#[derive(Debug, Clone, Copy)]
pub struct ActionFrame<'a> {
    /// Accessibility snapshot.
    pub snapshot: &'a Snapshot,
    /// Semantic tree derived from the snapshot.
    pub tree: &'a [SemanticNode],
    /// Computed style/geometry probes keyed by snapshot node id.
    pub probes: &'a BTreeMap<u32, StyleProbe>,
}

/// Result of a completed action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionResult {
    /// The prepared action that was dispatched.
    pub prepared: PreparedAction,
    /// Exact structural diff partitioned by viewport.
    pub diff: ViewportDiff,
}

/// Validates `action` against the current frame and computes its scroll
/// adjustment and verified hit point.
///
/// # Errors
/// Returns [`ActionError::StaleNodeRef`], [`ActionError::UnknownTarget`],
/// [`ActionError::NotHittable`], [`ActionError::Occluded`], or
/// [`ActionError::OffViewport`].
pub fn prepare_action(
    action: AgentAction,
    current_generation: u64,
    snapshot: &Snapshot,
    probes: &BTreeMap<u32, StyleProbe>,
    viewport: ViewportRect,
) -> Result<PreparedAction, ActionError> {
    let Some(target) = action.target() else {
        return Ok(PreparedAction {
            action,
            hit_point: None,
            scroll_delta: (0, 0),
            effective_viewport: viewport,
        });
    };
    if target.generation != current_generation {
        return Err(ActionError::StaleNodeRef {
            target,
            current_generation,
        });
    }
    let Some(probe) = probes.get(&target.node_id) else {
        return Err(ActionError::UnknownTarget { target });
    };
    let (dx, dy) = scroll_delta_for(probe.bounds, viewport);
    let effective_viewport = shifted_viewport(viewport, dx, dy);
    match verify_hit_target(target.node_id, snapshot, effective_viewport, probes) {
        HitStatus::Clear { hit_x, hit_y } => Ok(PreparedAction {
            action,
            hit_point: Some((hit_x, hit_y)),
            scroll_delta: (dx, dy),
            effective_viewport,
        }),
        HitStatus::Occluded { blocker_node_id } => Err(ActionError::Occluded {
            target,
            blocker_node_id,
        }),
        HitStatus::OffViewport => Err(ActionError::OffViewport { target }),
        HitStatus::NotHittable => Err(ActionError::NotHittable { target }),
    }
}

/// Prepares and dispatches `action`, then verifies quiescence and computes the
/// post-action viewport-partitioned structural diff.
///
/// `dispatch` receives the prepared plan and performs the real input events.
///
/// # Errors
/// Returns an [`ActionError`] from preparation, dispatch, or a non-quiescent
/// engine after dispatch.
#[allow(clippy::too_many_arguments)]
pub fn perform_action<F>(
    action: AgentAction,
    current_generation: u64,
    since_revision: u64,
    current_revision: u64,
    before: ActionFrame<'_>,
    after: ActionFrame<'_>,
    viewport: ViewportRect,
    quiescence: &Quiescence,
    mut dispatch: F,
) -> Result<ActionResult, ActionError>
where
    F: FnMut(&PreparedAction) -> Result<(), String>,
{
    let prepared = prepare_action(
        action,
        current_generation,
        before.snapshot,
        before.probes,
        viewport,
    )?;
    dispatch(&prepared).map_err(|reason| ActionError::Dispatch { reason })?;
    if !quiescence.is_quiet() {
        return Err(ActionError::NotQuiescent {
            open_tasks: quiescence.open_tasks(),
        });
    }
    let before_bounds = bounds_map(before.probes);
    let after_bounds = bounds_map(after.probes);
    let diff = diff_by_viewport(
        since_revision,
        current_revision,
        before.tree,
        &before_bounds,
        after.tree,
        &after_bounds,
        prepared.effective_viewport,
    );
    Ok(ActionResult { prepared, diff })
}

fn bounds_map(probes: &BTreeMap<u32, StyleProbe>) -> BTreeMap<u32, NodeBounds> {
    probes
        .iter()
        .map(|(&id, probe)| (id, probe.bounds))
        .collect()
}

fn scroll_delta_for(bounds: NodeBounds, viewport: ViewportRect) -> (i32, i32) {
    if viewport.width == 0 || viewport.height == 0 {
        return (0, 0);
    }
    let vx = i64::from(viewport.x);
    let vy = i64::from(viewport.y);
    let vr = vx + i64::from(viewport.width);
    let vb = vy + i64::from(viewport.height);
    let dx = if bounds.right() > vr {
        bounds.right() - vr
    } else if i64::from(bounds.x) < vx {
        i64::from(bounds.x) - vx
    } else {
        0
    };
    let dy = if bounds.bottom() > vb {
        bounds.bottom() - vb
    } else if i64::from(bounds.y) < vy {
        i64::from(bounds.y) - vy
    } else {
        0
    };
    (
        i32::try_from(dx).unwrap_or(0),
        i32::try_from(dy).unwrap_or(0),
    )
}

fn shifted_viewport(viewport: ViewportRect, dx: i32, dy: i32) -> ViewportRect {
    ViewportRect::new(
        viewport.x.saturating_add(dx),
        viewport.y.saturating_add(dy),
        viewport.width,
        viewport.height,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ae_a11y::{Attribute, Snapshot, SnapshotNode};

    use super::{ActionError, ActionFrame, AgentAction, perform_action, prepare_action};
    use crate::provenance::{NodeBounds, StyleProbe, ViewportRect};
    use crate::quiescence::Quiescence;
    use crate::som::NodeRef;
    use crate::tree::semantic_tree;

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
    fn click_scrolls_target_into_view_dispatches_quiescently_and_returns_viewport_diff()
    -> Result<(), String> {
        let before_snap = Snapshot::new(vec![
            el(1, None, "body", &[]),
            el(2, Some(1), "button", &[("aria-label", "Save")]),
            el(3, Some(1), "button", &[("aria-label", "Hidden")]),
        ])
        .map_err(|e| e.to_string())?;
        let after_snap = Snapshot::new(vec![
            el(1, None, "body", &[]),
            el(2, Some(1), "button", &[("aria-label", "Saved")]),
            el(3, Some(1), "button", &[("aria-label", "Hidden")]),
        ])
        .map_err(|e| e.to_string())?;
        let before_tree = semantic_tree(&before_snap);
        let after_tree = semantic_tree(&after_snap);
        let mut before_probes = BTreeMap::new();
        before_probes.insert(
            2,
            StyleProbe::visible_first_party("https://a.example", NodeBounds::new(10, 200, 40, 18)),
        );
        let mut after_probe =
            StyleProbe::visible_first_party("https://a.example", NodeBounds::new(10, 200, 40, 18));
        after_probe.z_index = 0;
        let mut after_probes = BTreeMap::new();
        after_probes.insert(2, after_probe);
        let viewport = ViewportRect::new(0, 0, 100, 80);
        let action = AgentAction::Click {
            target: NodeRef::new(5, 2),
        };

        let prepared = prepare_action(action.clone(), 5, &before_snap, &before_probes, viewport)
            .map_err(|e| e.to_string())?;
        assert_eq!(prepared.scroll_delta, (0, 138));
        assert_eq!(
            prepared.effective_viewport,
            ViewportRect::new(0, 138, 100, 80)
        );
        assert_eq!(prepared.hit_point, Some((30, 209)));

        let mut quiescence = Quiescence::new();
        quiescence.begin_task().map_err(|e| e.to_string())?;
        let mut dispatched = 0_u32;
        let blocked = perform_action(
            action.clone(),
            5,
            7,
            8,
            ActionFrame {
                snapshot: &before_snap,
                tree: &before_tree,
                probes: &before_probes,
            },
            ActionFrame {
                snapshot: &after_snap,
                tree: &after_tree,
                probes: &after_probes,
            },
            viewport,
            &quiescence,
            |_| {
                dispatched += 1;
                Ok(())
            },
        );
        assert_eq!(blocked, Err(ActionError::NotQuiescent { open_tasks: 1 }));
        assert_eq!(dispatched, 1);
        quiescence.end_task().map_err(|e| e.to_string())?;

        let result = perform_action(
            action,
            5,
            7,
            8,
            ActionFrame {
                snapshot: &before_snap,
                tree: &before_tree,
                probes: &before_probes,
            },
            ActionFrame {
                snapshot: &after_snap,
                tree: &after_tree,
                probes: &after_probes,
            },
            viewport,
            &quiescence,
            |plan| {
                assert!(plan.hit_point.is_some());
                Ok(())
            },
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(result.diff.since_revision, 7);
        assert_eq!(result.diff.current_revision, 8);
        assert_eq!(result.diff.in_viewport.renamed, vec![2]);
        assert_eq!(result.diff.out_of_viewport.added, Vec::<u32>::new());
        Ok(())
    }

    #[test]
    fn stale_ref_occlusion_and_not_hittable_are_rejected() -> Result<(), String> {
        let snap = Snapshot::new(vec![
            el(1, None, "body", &[]),
            el(2, Some(1), "button", &[("aria-label", "Pay")]),
            el(3, Some(1), "div", &[("id", "overlay")]),
            el(4, Some(1), "button", &[("aria-label", "Gone")]),
        ])
        .map_err(|e| e.to_string())?;
        let mut probes = BTreeMap::new();
        probes.insert(
            2,
            StyleProbe::visible_first_party("https://a.example", NodeBounds::new(10, 10, 40, 18)),
        );
        let mut overlay =
            StyleProbe::visible_first_party("https://a.example", NodeBounds::new(5, 5, 60, 40));
        overlay.z_index = 9;
        probes.insert(3, overlay);
        let mut gone =
            StyleProbe::visible_first_party("https://a.example", NodeBounds::new(10, 60, 40, 18));
        gone.display_none = true;
        probes.insert(4, gone);
        let viewport = ViewportRect::new(0, 0, 100, 80);

        let stale = prepare_action(
            AgentAction::Click {
                target: NodeRef::new(3, 2),
            },
            4,
            &snap,
            &probes,
            viewport,
        );
        assert!(matches!(stale, Err(ActionError::StaleNodeRef { .. })));

        let occluded = prepare_action(
            AgentAction::Fill {
                target: NodeRef::new(4, 2),
                text: "x".to_owned(),
            },
            4,
            &snap,
            &probes,
            viewport,
        );
        assert_eq!(
            occluded,
            Err(ActionError::Occluded {
                target: NodeRef::new(4, 2),
                blocker_node_id: 3,
            })
        );

        let hidden = prepare_action(
            AgentAction::Hover {
                target: NodeRef::new(4, 4),
            },
            4,
            &snap,
            &probes,
            viewport,
        );
        assert_eq!(
            hidden,
            Err(ActionError::NotHittable {
                target: NodeRef::new(4, 4)
            })
        );

        let key = prepare_action(
            AgentAction::Key {
                target: None,
                key: "Enter".to_owned(),
            },
            4,
            &snap,
            &probes,
            viewport,
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(key.hit_point, None);
        assert_eq!(key.scroll_delta, (0, 0));
        Ok(())
    }
}
