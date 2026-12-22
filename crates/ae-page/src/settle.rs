//! Document event-loop driving, animation-frame pumping, and subresource settling.

use std::collections::HashSet;
use std::rc::Rc;

use ae_base::phase_trace::{self, Phase};
use ae_dom::Document;

use crate::frames::{fire_frame_loads, sync_nested_frames};
use crate::layout::media_environment;
use crate::load::{OpenedLoader, fetch_subresources};
use crate::render::{PageView, RenderError, RenderOptions};
use crate::script::{
    fire_preload_link_loads, publish_window_named_elements, run_dynamic_scripts, run_scripts,
};

/// Animation-frame steps [`render_html`] pumps after classic scripts.
///
/// Two steps are enough for the nested `requestAnimationFrame` in
/// `currentcolor-005`. The cap stops a callback that reschedules itself forever.
/// A render consumes the whole budget even when the loop goes idle, so one
/// snapshot equals one browser frame sequence (CSS Animations 1 §4.9).
///
/// The pump advances the document timeline clock; it does not rebuild the
/// cascade per step. [`ae_runtime::WindowProxy::update_rendering`] runs a style
/// pass only when a mutation marked the document stale or a CSS transition is
/// running, so a page whose frames change text or geometry pays for one cascade
/// at the final paint, not thirty-two.
pub(crate) const RENDER_ANIMATION_STEPS: usize = 32;
/// What the post-load drain could not finish for one document and its frames.
#[derive(Debug, Default)]
pub(crate) struct PostLoadReport {
    /// One line per script the evaluation deadline stopped.
    pub(crate) cutoffs: Vec<String>,
    /// Whether the budget expired before every animation frame was pumped.
    pub(crate) budget_reached: bool,
}

impl PostLoadReport {
    /// Files one post-load failure: a deadline stop is a cutoff, anything else
    /// is a script error.
    pub(crate) fn record(
        &mut self,
        stage: &str,
        error: &ae_runtime::RuntimeError,
        errors: &mut Vec<String>,
    ) {
        let message = error.to_string();
        if message.contains("evaluation wall-clock deadline exceeded") {
            phase_trace::mark("script_cutoff");
            self.cutoffs.push(format!(
                "{stage} stopped at the evaluation deadline; the page keeps the state it had reached"
            ));
        } else {
            errors.push(message);
        }
    }

    /// Adds the report of a nested frame loaded from `source`.
    pub(crate) fn absorb_frame(&mut self, source: &str, frame: &Self) {
        self.budget_reached |= frame.budget_reached;
        self.cutoffs.extend(
            frame
                .cutoffs
                .iter()
                .map(|line| format!("frame {source}: {line}")),
        );
    }
}
pub(crate) fn drive_document_loop(
    mut event_loop: ae_runtime::EventLoop,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<(ae_runtime::EventLoop, ae_runtime::ClassicScriptReport), RenderError> {
    let initial_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    let mut early_errors = Vec::new();
    publish_window_named_elements(event_loop.window(), &mut early_errors);
    let media = media_environment(base);
    let mut scripts = run_scripts(&mut event_loop, &view.opened, &media, &mut early_errors)?;
    settle_if_needed(event_loop.window(), base, &mut view.opened.borrow_mut())?;
    let mut loaded_preload_links = HashSet::new();
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    let script_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    fire_frame_loads(&mut event_loop, initial_frames, &mut scripts.errors);
    fire_frame_loads(&mut event_loop, script_frames, &mut scripts.errors);
    let post_load_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    fire_frame_loads(&mut event_loop, post_load_frames, &mut scripts.errors);
    publish_window_named_elements(event_loop.window(), &mut scripts.errors);
    run_dynamic_scripts(&mut event_loop, &view.opened, &mut scripts)?;
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    // Spec: WHATWG HTML §8.1.7.2 & §13.2.7 — forward `<body onload="...">` to
    // `window.onload` when unset, then run the standard document readiness
    // sequence (`readystatechange("interactive")` -> `DOMContentLoaded` ->
    // `readystatechange("complete")` -> trusted `window.load`).
    let _ = event_loop.window().eval(
        "(function(){var b=document.body;var c=b&&b.getAttribute&&b.getAttribute('onload');if(typeof window.onload!=='function'&&c){window.addEventListener('load',new Function('event',c));}})()",
    );
    if let Err(error) = event_loop
        .window()
        .fire_trusted_dom_content_loaded_and_load()
    {
        scripts.errors.push(error.to_string());
    }
    phase_trace::mark("load");
    publish_window_named_elements(event_loop.window(), &mut scripts.errors);
    run_dynamic_scripts(&mut event_loop, &view.opened, &mut scripts)?;
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    let drained = pump_animation_frames(
        &mut event_loop,
        base.animation_pump_budget,
        MIN_EVALUATION_LIMIT,
        &mut scripts.errors,
    );
    // Frames loaded earlier have already added theirs.
    let mut post_load = view.post_load.borrow_mut();
    post_load.budget_reached |= drained.budget_reached;
    post_load.cutoffs.extend(drained.cutoffs);
    drop(post_load);
    let settled_frames = sync_nested_frames(event_loop.window(), base, view, depth)?;
    fire_frame_loads(&mut event_loop, settled_frames, &mut scripts.errors);
    run_dynamic_scripts(&mut event_loop, &view.opened, &mut scripts)?;
    fire_preload_link_loads(
        &mut event_loop,
        &view.opened,
        &mut scripts.errors,
        &mut loaded_preload_links,
    );
    settle_if_needed(event_loop.window(), base, &mut view.opened.borrow_mut())?;
    Ok((event_loop, scripts))
}

/// Least time one post-load script may run in a budgeted render before the host
/// stops it, however small the budget is.
const MIN_EVALUATION_LIMIT: std::time::Duration = std::time::Duration::from_secs(6);

/// Pumps up to [`RENDER_ANIMATION_STEPS`] animation frames, or until
/// `budget` expires.
///
/// The virtual clock advances one frame interval per pump, so an unbudgeted
/// run is deterministic. A budgeted run stops between frames; it never splits
/// a frame, and the document stays in the state the page's own callbacks left.
/// Any script/realm failure (such as instruction-fuel exhaustion on a runaway
/// callback) is recorded in `errors` rather than discarding the rendered page.
/// A script stopped by the evaluation deadline is returned as a cutoff.
pub(crate) fn pump_animation_frames(
    event_loop: &mut ae_runtime::EventLoop,
    budget: Option<std::time::Duration>,
    min_evaluation_limit: std::time::Duration,
    errors: &mut Vec<String>,
) -> PostLoadReport {
    let mut report = PostLoadReport::default();
    let _idle_span = phase_trace::span(Phase::IdleWait);
    let started = std::time::Instant::now();
    // Bound cooperative macrotask/rAF chains inside a single `pump(1)` to the
    // embedder's wall-clock budget, plus a hard eval deadline so a single long
    // post-load callback cannot stall far past the pump budget.
    let hard_eval_deadline =
        budget.map(|b| started + b.saturating_mul(3).max(min_evaluation_limit));
    event_loop
        .window()
        .set_task_deadline(budget.map(|b| started + b));
    event_loop.window().set_eval_deadline(hard_eval_deadline);
    for _ in 0..RENDER_ANIMATION_STEPS {
        if budget.is_some_and(|budget| started.elapsed() >= budget) {
            report.budget_reached = true;
            break;
        }
        if let Err(error) = event_loop.pump(1) {
            report.record("animation-frame script", &error, errors);
            break;
        }
    }
    // For budgeted live renders, also settle short post-load fallback timers
    // (<= 1.5s, matching the compositor transition timeline below — e.g.
    // experiment/hydration overlay fallback `setTimeout(..., 900)`) under a
    // tight cap clamped to `started + budget` so repeating timers cannot extend
    // page load.
    if let Some(budget) = budget {
        const LIVE_TIMER_SETTLE_HORIZON_MS: i64 = 1_500;
        const LIVE_TIMER_SETTLE_MAX_STEPS: usize = 16;
        const LIVE_TIMER_SETTLE_CAP: std::time::Duration = std::time::Duration::from_secs(2);
        let settle_deadline =
            (std::time::Instant::now() + LIVE_TIMER_SETTLE_CAP).min(started + budget);
        event_loop.window().set_task_deadline(Some(settle_deadline));
        for _ in 0..LIVE_TIMER_SETTLE_MAX_STEPS {
            if std::time::Instant::now() >= settle_deadline {
                break;
            }
            match event_loop.next_timer_deadline() {
                Ok(Some(deadline)) if deadline <= LIVE_TIMER_SETTLE_HORIZON_MS => {
                    match event_loop.run_due_timers(deadline) {
                        Ok(outcome) => {
                            if outcome.fired == 0 {
                                break;
                            }
                            if let Err(error) = event_loop.pump(1) {
                                report.record("animation-frame script", &error, errors);
                            }
                        }
                        Err(error) => {
                            report.record("timer script", &error, errors);
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }
    event_loop.window().set_task_deadline(None);
    event_loop.window().set_eval_deadline(None);
    // Spec: CSS Animations 1 §4.9. Live budgeted renders advance the document's
    // compositor animation timeline past typical post-load entry fade durations
    // (1.5s) even when a script stops early on fuel or wall-clock budget.
    // Unbudgeted runs (local WPT reftests and deterministic unit tests) keep
    // the exact virtual clock from `RENDER_ANIMATION_STEPS`.
    if budget.is_some()
        && let Some(document) = event_loop.window().document()
        && document.transition_time_ms() < 1_500.0
    {
        document.set_transition_time_ms(1_500.0);
    }
    report
}
/// Whether the document element still carries WPT's `reftest-wait` class.
///
/// The class is harness state rather than a web-platform rendering primitive;
/// it is reported as diagnostics so the WPT runner can apply its timeout
/// policy instead of treating an unfinished test as a screenshot.
pub(crate) fn has_reftest_wait_class(document: &Document) -> Result<bool, RenderError> {
    let mut child = document
        .first_child(document.root())
        .map_err(RenderError::Html)?;
    while let Some(node) = child {
        if document.node_type(node).map_err(RenderError::Html)? == 1 {
            return Ok(document
                .attribute(node, "class")
                .map_err(RenderError::Html)?
                .is_some_and(|class| {
                    class
                        .split_ascii_whitespace()
                        .any(|token| token == "reftest-wait")
                }));
        }
        child = document.next_sibling(node).map_err(RenderError::Html)?;
    }
    Ok(false)
}
/// Fetches stylesheets, images, and faces before `load` when the loader asks.
pub(crate) fn settle_if_needed(
    window: &ae_runtime::WindowProxy,
    base: &RenderOptions,
    opened: &mut OpenedLoader,
) -> Result<(), RenderError> {
    let Some(loader) = opened.as_page() else {
        return Ok(());
    };
    if !loader.settles_before_load() {
        return Ok(());
    }
    let Some(document) = window.document() else {
        return Ok(());
    };
    fetch_subresources(&document, base, loader)
}
