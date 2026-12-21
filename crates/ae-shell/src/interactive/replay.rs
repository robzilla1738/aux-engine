//! Canonical interactive browser journey, replay digest, and trace serializer.
//!
//! Executes the exact same end-to-end user interaction on any [`HostSurface`]
//! (`MacOS`, `Wayland`, `Headless`, `OffscreenGpu`) and produces a target-agnostic
//! [`InteractionDigest`] paired with per-run [`InteractionTelemetry`] (`startup_us`,
//! `spare_assign_us`, `frame_times_us`, and [`MemorySnapshot`]).

use std::fmt::Write as _;

use ae_a11y::Role;
use ae_embed::sdk::HostSurface;
use ae_kernel::FrameBox;

use super::{
    CrashRecoveryReceipt, InteractionError, InteractiveBrowser, PartitionIsolationReceipt,
    ProcessLauncher,
};

/// URL of the canonical journey's root document.
pub const ROOT_PAGE_URL: &str = "https://app.example.com/workspace";
/// Root document of the canonical journey: a toolbar search field, a
/// headline, a `contenteditable` notes host, and a save button.
pub const ROOT_PAGE_HTML: &str = "\
<!doctype html><html><head><style>\
  html, body { margin: 0; padding: 0; font-size: 16px; line-height: 20px; }\
  #toolbar { padding: 12px; height: 56px; background-color: #eef2f7; }\
  #search { display: block; width: 220px; height: 28px; }\
  #editor { margin: 12px; padding: 8px; width: 320px; height: 36px; border: 2px solid #224488; }\
  #headline { margin: 12px; font-size: 18px; line-height: 24px; color: #112233; }\
  #save-btn { display: block; margin: 12px; width: 120px; height: 32px; }\
</style></head><body>\
  <div id=\"toolbar\">\
    <input id=\"search\" type=\"text\" aria-label=\"Workspace Search\" value=\"aux\">\
  </div>\
  <h1 id=\"headline\">Aux Interactive Shell</h1>\
  <div id=\"editor\" contenteditable=\"true\" tabindex=\"0\" role=\"textbox\" aria-label=\"Notes Editor\">Draft: </div>\
  <button id=\"save-btn\" aria-label=\"Save Workspace\">Save</button>\
</body></html>";

/// URL of the canonical journey's cross-site child `OOPIF`.
pub const CHILD_OOPIF_URL: &str = "https://widget.partner.test/embed";
/// Cross-site child document, embedded at `(420, 20, 320, 140)`.
pub const CHILD_OOPIF_HTML: &str = "\
<!doctype html><html><head><style>\
  html, body { margin: 0; padding: 8px; background-color: #f7f4ea; font-size: 16px; }\
  #widget-input { display: block; width: 180px; height: 26px; margin-bottom: 8px; }\
  #widget-btn { display: block; width: 140px; height: 28px; }\
</style></head><body>\
  <input id=\"widget-input\" type=\"text\" aria-label=\"Partner Token\" value=\"init\">\
  <button id=\"widget-btn\" aria-label=\"Apply Widget\">Apply</button>\
</body></html>";

/// Document the crashed child renderer is restarted with.
pub const CHILD_OOPIF_RECOVERED_HTML: &str = "\
<!doctype html><html><head><style>\
  html, body { margin: 0; padding: 8px; background-color: #eef9f0; font-size: 16px; }\
  #widget-recovered { display: block; width: 180px; height: 28px; }\
</style></head><body>\
  <button id=\"widget-recovered\" aria-label=\"Widget Recovered\">Recovered</button>\
</body></html>";

/// Second top-level site the journey navigates to for the `BFCache` round trip.
pub const SECOND_SITE_URL: &str = "https://docs.second.example/guide";
/// Second-site document with one same-site link.
pub const SECOND_SITE_HTML: &str = "\
<!doctype html><html><head><style>\
  html, body { margin: 0; padding: 16px; font-size: 16px; }\
  #guide-link { display: block; width: 160px; height: 24px; }\
</style></head><body>\
  <h1 id=\"guide-title\">Reference Guide</h1>\
  <a id=\"guide-link\" href=\"https://docs.second.example/api\">API Reference</a>\
</body></html>";

/// One recorded step in an [`InteractionTrace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionStep {
    /// Stable step name.
    pub step: &'static str,
    /// Deterministic outcome summary for cross-target comparison.
    pub outcome: String,
}

/// Summary of one root-viewport pointer hit test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitTargetSummary {
    /// Whether the hit routed into the cross-site child OOPIF.
    pub in_child_frame: bool,
    /// Matched DOM element local tag name.
    pub tag: String,
    /// Matched DOM element `id` attribute.
    pub id: String,
}

/// Summary of one stitched accessible landmark and its root-viewport bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yLandmarkSummary {
    /// Whether the accessible node belongs to the cross-site child OOPIF.
    pub in_child_frame: bool,
    /// Formatted WAI-ARIA / HTML-AAM role.
    pub role: String,
    /// Computed `AccName` accessible name.
    pub name: String,
    /// Whether the element's layout bounding box has positive area.
    pub has_nonzero_bounds: bool,
    /// Whether the root-viewport origin of the node falls inside the child OOPIF box.
    pub inside_oopif_box: bool,
}

/// Process, state, and crash-recovery isolation verdicts for [`InteractionDigest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsolationVerdicts {
    /// Whether root, cross-site child, replacement child, and second-site root
    /// processes satisfied strict site-per-process inequality invariants.
    pub strict_process_isolation: bool,
    /// Whether JS realm globals and cookie/cache partitions remained isolated.
    pub strict_state_isolation: bool,
    /// Whether child renderer crash and restart recovered without disturbing root state.
    pub clean_crash_recovery: bool,
}

/// GC heap and process memory snapshot captured with an [`InteractionTrace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySnapshot {
    /// Virtual reservation of the root frame's `ae-gc` cage in bytes.
    pub root_reserved_bytes: usize,
    /// Committed heap bytes of the root frame's `ae-gc` realm.
    pub root_committed_bytes: usize,
    /// Sum of virtual reservations across active frame realms.
    pub total_reserved_bytes: usize,
    /// Sum of committed heap bytes across active frame realms.
    pub total_committed_bytes: usize,
    /// Minor nursery collections observed across active realms.
    pub minor_collections: u64,
    /// Major mark-region collections observed across active realms.
    pub major_collections: u64,
    /// Distinct live renderer processes owned by the kernel session.
    pub active_processes: usize,
}

/// Timing, frame-pacing, and memory measurements kept with an [`InteractionTrace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionTelemetry {
    /// Cold session + first navigation + first composite time in microseconds.
    pub startup_us: u64,
    /// Pre-warmed spare renderer assignment / IPC round-trip time in microseconds.
    pub spare_assign_us: u64,
    /// Per-composite frame times in microseconds across the journey.
    pub frame_times_us: Vec<u64>,
    /// Maximum frame composite duration in microseconds.
    pub max_frame_time_us: u64,
    /// Target compositor refresh rate in Hz.
    pub scheduled_refresh_hz: u32,
    /// Compositor schedule missed deadlines.
    pub missed_deadlines: u64,
    /// GC heap and process memory snapshot at trace completion.
    pub memory: MemorySnapshot,
}

/// Target-independent semantic digest asserted identically across `MacOS`,
/// `Wayland`, and `Headless` replays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionDigest {
    /// Ordered focus element IDs visited during `Tab` traversal across root and OOPIF.
    pub focus_ring_ids: Vec<String>,
    /// Hit-tested targets for root and cross-site points.
    pub hit_targets: Vec<HitTargetSummary>,
    /// Typed value in the root `<input id="search">`.
    pub typed_input_value: String,
    /// Typed text inside the root `contenteditable` `#editor`.
    pub edited_notes_text: String,
    /// Typed value inside the cross-site child OOPIF `<input id="widget-input">`.
    pub typed_child_value: String,
    /// Extracted and copied selection string from `#headline`.
    pub copied_selection: String,
    /// Whether selection produced highlighted text fragments in the live display list.
    pub selection_highlighted: bool,
    /// Key named accessible nodes across the stitched tree with root-viewport bounds checks.
    pub a11y_landmarks: Vec<A11yLandmarkSummary>,
    /// Process, realm/partition, and crash-recovery isolation verdicts.
    pub isolation: IsolationVerdicts,
    /// Whether cross-site navigation + `back()` restored from `BFCache` (`persisted: true`)
    /// and `forward()` returned to the second site.
    pub bfcache_round_trip: bool,
}

/// Full trace of a replayed interactive browser session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractionTrace {
    /// Surface description (`macos`, `wayland`, `headless`, `offscreen-gpu`).
    pub surface: String,
    /// Renderer launcher kind (`sandboxed-renderer`).
    pub launcher: &'static str,
    /// Recorded interaction steps in execution order.
    pub steps: Vec<InteractionStep>,
    /// Target-independent semantic digest.
    pub digest: InteractionDigest,
    /// Partition isolation proof.
    pub partition_isolation: PartitionIsolationReceipt,
    /// Renderer crash & restart proof.
    pub crash_recovery: CrashRecoveryReceipt,
    /// Startup, frame-time, and GC memory telemetry.
    pub telemetry: InteractionTelemetry,
}

impl InteractionTrace {
    /// Renders a deterministic JSON report of the trace, digest, and telemetry.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"surface\": \"{}\",", escape_json(&self.surface));
        let _ = writeln!(out, "  \"launcher\": \"{}\",", self.launcher);
        let _ = writeln!(out, "  \"steps_completed\": {},", self.steps.len());
        let _ = writeln!(
            out,
            "  \"strict_process_isolation\": {},",
            self.digest.isolation.strict_process_isolation
        );
        let _ = writeln!(
            out,
            "  \"strict_state_isolation\": {},",
            self.digest.isolation.strict_state_isolation
        );
        let _ = writeln!(
            out,
            "  \"clean_crash_recovery\": {},",
            self.digest.isolation.clean_crash_recovery
        );
        let _ = writeln!(
            out,
            "  \"bfcache_round_trip\": {},",
            self.digest.bfcache_round_trip
        );
        let _ = writeln!(
            out,
            "  \"copied_selection\": \"{}\",",
            escape_json(&self.digest.copied_selection)
        );
        let _ = writeln!(
            out,
            "  \"selection_highlighted\": {},",
            self.digest.selection_highlighted
        );
        out.push_str("  \"focus_ring_ids\": [");
        for (idx, id) in self.digest.focus_ring_ids.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "\"{}\"", escape_json(id));
        }
        out.push_str("],\n");
        out.push_str("  \"telemetry\": {\n");
        let _ = writeln!(out, "    \"startup_us\": {},", self.telemetry.startup_us);
        let _ = writeln!(
            out,
            "    \"spare_assign_us\": {},",
            self.telemetry.spare_assign_us
        );
        let _ = writeln!(
            out,
            "    \"frames_composited\": {},",
            self.telemetry.frame_times_us.len()
        );
        let _ = writeln!(
            out,
            "    \"max_frame_time_us\": {},",
            self.telemetry.max_frame_time_us
        );
        let _ = writeln!(
            out,
            "    \"scheduled_refresh_hz\": {},",
            self.telemetry.scheduled_refresh_hz
        );
        let _ = writeln!(
            out,
            "    \"missed_deadlines\": {},",
            self.telemetry.missed_deadlines
        );
        let _ = writeln!(
            out,
            "    \"root_reserved_bytes\": {},",
            self.telemetry.memory.root_reserved_bytes
        );
        let _ = writeln!(
            out,
            "    \"root_committed_bytes\": {},",
            self.telemetry.memory.root_committed_bytes
        );
        let _ = writeln!(
            out,
            "    \"total_committed_bytes\": {},",
            self.telemetry.memory.total_committed_bytes
        );
        let _ = writeln!(
            out,
            "    \"active_processes\": {}",
            self.telemetry.memory.active_processes
        );
        out.push_str("  }\n}");
        out
    }

    /// Renders a human-readable multi-line summary for the `ae-shell replay` CLI.
    #[must_use]
    pub fn to_summary_lines(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!("surface={}", self.surface));
        lines.push(format!("launcher={}", self.launcher));
        lines.push(format!("steps={}", self.steps.len()));
        lines.push(format!(
            "focus_ring={}",
            self.digest.focus_ring_ids.join("->")
        ));
        lines.push(format!(
            "typed_root={} edited_notes={} typed_child={}",
            self.digest.typed_input_value,
            self.digest.edited_notes_text,
            self.digest.typed_child_value
        ));
        lines.push(format!(
            "selection={:?} highlighted={}",
            self.digest.copied_selection, self.digest.selection_highlighted
        ));
        lines.push(format!(
            "isolation=process:{} state:{} crash_recovery:{} bfcache:{}",
            self.digest.isolation.strict_process_isolation,
            self.digest.isolation.strict_state_isolation,
            self.digest.isolation.clean_crash_recovery,
            self.digest.bfcache_round_trip
        ));
        lines.push(format!(
            "telemetry=startup_us:{} spare_assign_us:{} frames:{} max_frame_us:{} committed_bytes:{}",
            self.telemetry.startup_us,
            self.telemetry.spare_assign_us,
            self.telemetry.frame_times_us.len(),
            self.telemetry.max_frame_time_us,
            self.telemetry.memory.total_committed_bytes
        ));
        lines.join("\n")
    }
}

/// Replays the canonical interactive browser journey on `surface` using `launcher`.
///
/// Exercises:
/// 1. Root navigation, site process assignment, and initial rendering/compositing.
/// 2. Cross-site child OOPIF attachment at `(420, 20, 320, 140)` in a distinct renderer process.
/// 3. Root-viewport pointer hit-testing into both root controls and the cross-site OOPIF.
/// 4. Cross-process `Tab` focus ring traversal across root and child OOPIF stops.
/// 5. Form `<input>` typing, `contenteditable` rich-text insertion, and child OOPIF `<input>` typing.
/// 6. UTF-16 text selection, clipboard copy, and painted selection highlight verification.
/// 7. Stitched cross-process accessibility tree with root-viewport bounds verification.
/// 8. JS realm state isolation and site-partitioned cookie/HTTP-cache isolation checks.
/// 9. Child OOPIF renderer crash, `ViewDelegate::on_crash`, spare-pool replacement spawn,
///    and verification that root DOM/JS/process state survives untouched.
/// 10. Cross-site root navigation (`SessionHistory`), `BFCache` freeze & `back()` restore
///     (`PageShow { persisted: true }`), `forward()` traversal, and clean kernel shutdown.
///
/// # Errors
/// Returns [`InteractionError`] if any browser operation or invariant fails.
pub fn replay_canonical_journey(
    surface: HostSurface,
    launcher: ProcessLauncher,
) -> Result<InteractionTrace, InteractionError> {
    let surface_tag = describe_surface(&surface);
    let launcher_tag = launcher.label();
    let mut steps = Vec::new();

    let mut browser = InteractiveBrowser::open(surface, launcher, ROOT_PAGE_URL, ROOT_PAGE_HTML)?;
    let root_frame = browser.root_frame();
    let root_pid = browser.frame_process(root_frame)?;
    steps.push(InteractionStep {
        step: "navigate_root_initial",
        outcome: format!("url={ROOT_PAGE_URL} frames=1"),
    });

    let child_rect = FrameBox::new(420.0, 20.0, 320.0, 140.0)
        .map_err(|err| InteractionError::Kernel(err.into()))?;
    let (child_frame, child_render) =
        browser.attach_child_frame(root_frame, CHILD_OOPIF_URL, CHILD_OOPIF_HTML, child_rect)?;
    if child_render.non_background_pixels == 0 {
        return Err(InteractionError::InvalidState(
            "cross-site OOPIF rendered zero non-background pixels".to_owned(),
        ));
    }
    steps.push(InteractionStep {
        step: "attach_cross_site_oopif",
        outcome: format!(
            "child_url={CHILD_OOPIF_URL} distinct_pid={}",
            child_frame.process_id != root_pid
        ),
    });

    let (hit_targets, typed_values) =
        exercise_input_and_focus(&mut browser, root_frame, child_frame.frame_id, &mut steps)?;
    let (copied_selection, selection_highlighted) =
        exercise_selection_and_scroll(&mut browser, root_frame, &mut steps)?;
    let a11y_landmarks =
        verify_stitched_a11y(&mut browser, child_frame.frame_id, child_rect, &mut steps)?;

    let realm_isolated = verify_js_realm_isolation(&mut browser, root_frame, child_frame.frame_id)?;
    let partition_isolation = browser.verify_partition_isolation(CHILD_OOPIF_URL)?;
    let strict_state_isolation = realm_isolated
        && partition_isolation.root_site_cookies == 1
        && partition_isolation.cross_site_visible_root_cookies == 0
        && partition_isolation.cross_jar_write_rejected
        && partition_isolation.cache_double_keyed;
    steps.push(InteractionStep {
        step: "verify_state_and_partition_isolation",
        outcome: format!("isolated={strict_state_isolation}"),
    });

    let (crash_recovery, recovered_render) =
        browser.crash_and_restart_child_frame(child_frame.frame_id, CHILD_OOPIF_RECOVERED_HTML)?;
    let root_secret_survived =
        browser.evaluate_in_frame(root_frame, "window.__rootSecret")? == "alpha-only";
    let clean_crash_recovery = crash_recovery.replacement_pid != crash_recovery.crashed_pid
        && crash_recovery.replacement_pid != root_pid
        && crash_recovery.crashed_ping_failed
        && crash_recovery.survivors_responsive
        && !crash_recovery.delegate_crash_reports.is_empty()
        && recovered_render.non_background_pixels > 0
        && root_secret_survived;
    steps.push(InteractionStep {
        step: "crash_and_restart_oopif_renderer",
        outcome: format!("recovered={clean_crash_recovery}"),
    });

    let (second_root_pid, bfcache_round_trip) =
        exercise_history_and_bfcache(&mut browser, root_pid, &mut steps)?;

    let strict_process_isolation = child_frame.process_id != root_pid
        && crash_recovery.replacement_pid != child_frame.process_id
        && crash_recovery.replacement_pid != root_pid
        && second_root_pid != root_pid
        && second_root_pid != child_frame.process_id;

    let telemetry = browser.telemetry();
    browser.shutdown()?;

    Ok(InteractionTrace {
        surface: surface_tag,
        launcher: launcher_tag,
        steps,
        digest: InteractionDigest {
            focus_ring_ids: typed_values.focus_ring_ids,
            hit_targets,
            typed_input_value: typed_values.typed_input_value,
            edited_notes_text: typed_values.edited_notes_text,
            typed_child_value: typed_values.typed_child_value,
            copied_selection,
            selection_highlighted,
            a11y_landmarks,
            isolation: IsolationVerdicts {
                strict_process_isolation,
                strict_state_isolation,
                clean_crash_recovery,
            },
            bfcache_round_trip,
        },
        partition_isolation,
        crash_recovery,
        telemetry,
    })
}

struct TypedValues {
    focus_ring_ids: Vec<String>,
    typed_input_value: String,
    edited_notes_text: String,
    typed_child_value: String,
}

fn exercise_input_and_focus(
    browser: &mut InteractiveBrowser,
    root_frame: ae_base::FrameId,
    child_frame: ae_base::FrameId,
    steps: &mut Vec<InteractionStep>,
) -> Result<(Vec<HitTargetSummary>, TypedValues), InteractionError> {
    let root_hit = browser.click_at(30.0, 26.0)?.hit;
    let typed_input_value = browser.type_into_focused("-engine")?;

    let child_hit = browser.click_at(450.0, 40.0)?.hit;
    let typed_child_value = browser.type_into_focused("-42")?;

    // Walk the full cross-process Tab ring from the current stop (`widget-input`):
    // `widget-btn` (child) -> `search` (root) -> `editor` (root) -> `save-btn` (root) -> `widget-input` (child).
    let mut focus_ring_ids = Vec::with_capacity(5);
    let mut edited_notes_text = String::new();
    for _ in 0..5 {
        let (_, focused_id) = browser.tab_next()?;
        let id = focused_id.unwrap_or_else(|| "frame".to_owned());
        if id == "editor" {
            edited_notes_text = browser.type_into_focused("ready")?;
        }
        focus_ring_ids.push(id);
    }

    let hits = vec![
        HitTargetSummary {
            in_child_frame: root_hit.frame_id == child_frame,
            tag: root_hit.tag_name.unwrap_or_default(),
            id: root_hit.element_id.unwrap_or_default(),
        },
        HitTargetSummary {
            in_child_frame: child_hit.frame_id == child_frame,
            tag: child_hit.tag_name.unwrap_or_default(),
            id: child_hit.element_id.unwrap_or_default(),
        },
    ];
    let _ = root_frame;
    steps.push(InteractionStep {
        step: "hit_test_focus_and_type",
        outcome: format!(
            "focus_ring={} input={typed_input_value} notes={edited_notes_text} child={typed_child_value}",
            focus_ring_ids.join("->")
        ),
    });
    Ok((
        hits,
        TypedValues {
            focus_ring_ids,
            typed_input_value,
            edited_notes_text,
            typed_child_value,
        },
    ))
}

fn exercise_selection_and_scroll(
    browser: &mut InteractiveBrowser,
    root_frame: ae_base::FrameId,
    steps: &mut Vec<InteractionStep>,
) -> Result<(String, bool), InteractionError> {
    let selection = browser.select_and_copy_text(root_frame, "headline", 4, 15)?;
    let highlighted = selection.highlighted_fragments > 0;
    let scrolled_frame = browser.scroll_at(20.0, 20.0, 0.0, 16.0)?;
    if scrolled_frame != root_frame {
        return Err(InteractionError::InvalidState(
            "root scroll hit unexpected frame".to_owned(),
        ));
    }
    // Restore scroll to (0, 0) so subsequent geometry assertions stay anchored.
    let _ = browser.scroll_at(20.0, 20.0, 0.0, -16.0)?;
    steps.push(InteractionStep {
        step: "select_copy_and_highlight",
        outcome: format!(
            "selected={:?} copied={:?} highlighted={highlighted}",
            selection.selected_text, selection.copied_text
        ),
    });
    Ok((selection.copied_text, highlighted))
}

fn verify_stitched_a11y(
    browser: &mut InteractiveBrowser,
    child_frame: ae_base::FrameId,
    child_rect: FrameBox,
    steps: &mut Vec<InteractionStep>,
) -> Result<Vec<A11yLandmarkSummary>, InteractionError> {
    let stitched = browser.stitched_accessibility_tree()?;
    let wanted = [
        "Workspace Search",
        "Aux Interactive Shell",
        "Notes Editor",
        "Save Workspace",
        "Partner Token",
        "Apply Widget",
    ];
    let mut landmarks = Vec::with_capacity(wanted.len());
    for expected_name in wanted {
        let node = stitched
            .iter()
            .find(|item| item.name == expected_name && item.role != Role::Document)
            .ok_or_else(|| {
                InteractionError::InvalidState(format!(
                    "missing accessible landmark {expected_name:?} in stitched tree"
                ))
            })?;
        let in_child_frame = node.frame_id == child_frame;
        let has_nonzero_bounds = node.bounds_in_root.area() > 0.0;
        let inside_oopif_box = child_rect.contains(node.bounds_in_root.x, node.bounds_in_root.y);
        landmarks.push(A11yLandmarkSummary {
            in_child_frame,
            role: format!("{:?}", node.role),
            name: node.name.clone(),
            has_nonzero_bounds,
            inside_oopif_box,
        });
    }
    steps.push(InteractionStep {
        step: "stitched_accessibility_bounds",
        outcome: format!("landmarks={}", landmarks.len()),
    });
    Ok(landmarks)
}

fn verify_js_realm_isolation(
    browser: &mut InteractiveBrowser,
    root_frame: ae_base::FrameId,
    child_frame: ae_base::FrameId,
) -> Result<bool, InteractionError> {
    let _ = browser.evaluate_in_frame(root_frame, "window.__rootSecret = 'alpha-only'")?;
    let _ = browser.evaluate_in_frame(child_frame, "window.__childSecret = 'partner-only'")?;
    let child_sees_root = browser.evaluate_in_frame(child_frame, "typeof window.__rootSecret")?;
    let root_sees_child = browser.evaluate_in_frame(root_frame, "typeof window.__childSecret")?;
    Ok(child_sees_root == "undefined" && root_sees_child == "undefined")
}

fn exercise_history_and_bfcache(
    browser: &mut InteractiveBrowser,
    initial_root_pid: ae_base::ProcessId,
    steps: &mut Vec<InteractionStep>,
) -> Result<(ae_base::ProcessId, bool), InteractionError> {
    let (second_pid, second_render) = browser.navigate_root(SECOND_SITE_URL, SECOND_SITE_HTML)?;
    let (restored_back, back_pid, back_render) = browser.go_back()?;
    let back_url = browser.history().current().url;
    let restored_html = browser.checkpoint_root_document()?;
    let edits_preserved =
        restored_html.contains("aux-engine") && restored_html.contains("Draft: ready");
    let saw_persisted = browser.saw_bfcache_restore();
    let (restored_fwd, fwd_pid, fwd_render) = browser.go_forward()?;
    let fwd_url = browser.history().current().url;

    let ok = second_pid != initial_root_pid
        && second_render.non_background_pixels > 0
        && restored_back
        && edits_preserved
        && saw_persisted
        && back_pid == initial_root_pid
        && back_url == ROOT_PAGE_URL
        && back_render.non_background_pixels > 0
        && restored_fwd
        && fwd_pid == second_pid
        && fwd_url == SECOND_SITE_URL
        && fwd_render.non_background_pixels > 0;

    steps.push(InteractionStep {
        step: "history_bfcache_back_and_forward",
        outcome: format!(
            "restored_back={restored_back} edits_preserved={edits_preserved} restored_forward={restored_fwd} bfcache_ok={ok}"
        ),
    });
    Ok((second_pid, ok))
}

fn describe_surface(surface: &HostSurface) -> String {
    match surface {
        HostSurface::Headless { width, height } => format!("headless:{width}x{height}"),
        HostSurface::Wayland {
            display,
            surface_id,
        } => format!(
            "wayland:{}:{surface_id}",
            display.as_deref().unwrap_or("wayland-0")
        ),
        HostSurface::MacOS { layer_id } => format!("macos:layer-{layer_id}"),
        HostSurface::Windows { window_id } => format!("windows:hwnd-{window_id}"),
        HostSurface::Android { surface_id } => format!("android:surface-{surface_id}"),
        HostSurface::OffscreenGpu { width, height } => format!("offscreen-gpu:{width}x{height}"),
    }
}

fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use ae_embed::sdk::HostSurface;

    use super::{HitTargetSummary, replay_canonical_journey};
    use crate::ProcessLauncher;

    /// Real renderer beside the test binary: the journey reads and types in the
    /// child, which the in-process stub does not implement.
    fn launcher() -> ProcessLauncher {
        let renderer = std::env::current_exe()
            .ok()
            .and_then(|exe| {
                exe.parent()
                    .and_then(std::path::Path::parent)
                    .map(|debug| debug.join("ae-renderer"))
            })
            .unwrap_or_else(|| std::path::PathBuf::from("target/debug/ae-renderer"));
        ProcessLauncher::SandboxedRenderer(renderer)
    }

    #[test]
    fn canonical_interaction_replays_identically_across_macos_wayland_and_headless()
    -> Result<(), String> {
        let macos = replay_canonical_journey(HostSurface::MacOS { layer_id: 7 }, launcher())
            .map_err(|err| err.to_string())?;
        let wayland = replay_canonical_journey(
            HostSurface::Wayland {
                display: Some("wayland-0".to_owned()),
                surface_id: 11,
            },
            launcher(),
        )
        .map_err(|err| err.to_string())?;
        let headless = replay_canonical_journey(
            HostSurface::Headless {
                width: 1024,
                height: 768,
            },
            launcher(),
        )
        .map_err(|err| err.to_string())?;

        // Assert every Priority 5 semantic invariant on the trace digest.
        assert_eq!(macos.steps.len(), 8);
        assert_eq!(
            macos.digest.focus_ring_ids,
            vec!["widget-btn", "search", "editor", "save-btn", "widget-input"]
        );
        assert_eq!(
            macos.digest.hit_targets,
            vec![
                HitTargetSummary {
                    in_child_frame: false,
                    tag: "input".to_owned(),
                    id: "search".to_owned(),
                },
                HitTargetSummary {
                    in_child_frame: true,
                    tag: "input".to_owned(),
                    id: "widget-input".to_owned(),
                },
            ]
        );
        assert_eq!(macos.digest.typed_input_value, "aux-engine");
        assert_eq!(macos.digest.edited_notes_text, "Draft: ready");
        assert_eq!(macos.digest.typed_child_value, "init-42");
        assert_eq!(macos.digest.copied_selection, "Interactive");
        assert!(macos.digest.selection_highlighted);
        assert!(macos.digest.isolation.strict_process_isolation);
        assert!(macos.digest.isolation.strict_state_isolation);
        assert!(macos.digest.isolation.clean_crash_recovery);
        assert!(macos.digest.bfcache_round_trip);

        for landmark in &macos.digest.a11y_landmarks {
            assert!(
                landmark.has_nonzero_bounds,
                "landmark {} had zero accessibility bounds",
                landmark.name
            );
            assert_eq!(
                landmark.in_child_frame, landmark.inside_oopif_box,
                "landmark {} OOPIF containment mismatch",
                landmark.name
            );
        }

        // Cross-target replay equivalence: MacOS, Wayland, and Headless must
        // produce identical interaction steps and identical semantic digests.
        assert_eq!(macos.steps, wayland.steps);
        assert_eq!(macos.steps, headless.steps);
        assert_eq!(macos.digest, wayland.digest);
        assert_eq!(macos.digest, headless.digest);
        assert_eq!(macos.partition_isolation, wayland.partition_isolation);
        assert_eq!(macos.partition_isolation, headless.partition_isolation);

        // Verify startup, frame-time, and GC memory telemetry were recorded.
        for trace in [&macos, &wayland, &headless] {
            assert!(trace.telemetry.startup_us > 0);
            assert_ne!(trace.telemetry.frame_times_us.len(), 0);
            assert_eq!(trace.telemetry.scheduled_refresh_hz, 120);
            assert!(trace.telemetry.memory.root_reserved_bytes > 0);
            assert!(trace.telemetry.memory.root_committed_bytes > 0);
            assert!(
                trace.telemetry.memory.root_committed_bytes
                    < trace.telemetry.memory.root_reserved_bytes
            );
            assert!(
                trace
                    .to_json()
                    .contains("\"strict_process_isolation\": true")
            );
        }
        Ok(())
    }
}
