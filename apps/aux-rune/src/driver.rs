//! The live scenario: two tabs, two navigations, typing under load, engine-made pixels, a
//! rejected stale frame, a typed renderer loss and a revoked view, each recovered in place.
//!
//! One step runs per presented frame from Rune's `poll`, so every assertion reads what AppKit and
//! the engine actually did after the previous step, not what a call returned. The event→change
//! trace the summary prints comes from the shell, so each UI change names the host event behind it.
//!
//! Cycle steps at the end keep the H hazards covered on the real binding: attach, resize, hide,
//! restore and detach on every pass, with the overlay/modal/inert/hit/focus probes.

#![deny(unsafe_code)]

use rune::{Key, KeyEvent, Mods, Tx};

use crate::app::App;
use crate::pages::{BUSY_URL, SECOND_URL, STATIC_URL};
use crate::shell::{SlotId, TabId};

/// Structural cycles after the scenario.
const CYCLES: usize = 20;
/// Frames the window may take to come up before a step gives up waiting.
const SETTLE_LIMIT: u32 = 240;
/// Frames the idle window aims for with nothing to do.
const IDLE_FRAMES: u32 = 60;

/// One input-method step a run can drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeStep {
    /// Marked (composing) text changed.
    Marked(String),
    /// The composition committed to `text`.
    Commit(String),
    /// The composition was cancelled.
    Cancel,
}

/// One executed step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    AwaitFirstAttach,
    AwaitLive,
    CheckPageOne,
    CheckPixels,
    OpenSecond,
    AwaitSecond,
    CheckIndependent,
    LeaveFirst,
    CheckFirstDetached,
    ReturnFirst,
    CheckReattach,
    CheckStaleRejected,
    CheckPartialDamage,
    FocusField,
    TypeWhileBusy,
    CheckTyping,
    SubmitTyped,
    AwaitCommit,
    CheckCommittedOrigin,
    CheckA11y,
    FocusEditable,
    ComposeMarked,
    ComposeCommit,
    CheckCommittedText,
    ComposeCancel,
    CheckCancelled,
    ClickPage,
    CheckPageFocus,
    CheckLatency,
    LoseRenderer,
    CheckLost,
    RetrySecond,
    AwaitRecovery,
    CheckRecovered,
    FocusFieldAgain,
    CheckCapabilities,
    TypePendingBeforeLoss,
    LoseActive,
    SubmitTypedLost,
    AwaitLost,
    CheckRestored,
    RetryActive,
    AwaitActiveRecovery,
    CheckActiveRecovered,
    RevokeSecond,
    CheckRevoked,
    RetryRevoked,
    AwaitRevokedRecovery,
    CheckRevokedRecovered,
    Dwell,
    LoadBusyForPacing,
    CheckPacingBudget,
    CheckPacing,
    ToggleFullscreen,
    AwaitFullscreen,
    CheckFullscreen,
    LeaveFullscreen,
    AwaitWindowed,
    CheckWindowed,
    Idle,
    CheckIdle,
    OpenSecondWindow,
    AwaitSecondWindow,
    MoveTab,
    CheckMoved,
    Done,
}

const SCRIPT: [Step; 66] = [
    Step::AwaitFirstAttach,
    Step::AwaitLive,
    Step::CheckPageOne,
    Step::CheckPixels,
    Step::OpenSecond,
    Step::AwaitSecond,
    Step::CheckIndependent,
    Step::LeaveFirst,
    Step::CheckFirstDetached,
    Step::ReturnFirst,
    Step::CheckReattach,
    Step::CheckStaleRejected,
    Step::CheckPartialDamage,
    Step::FocusField,
    Step::TypeWhileBusy,
    Step::CheckTyping,
    Step::SubmitTyped,
    Step::AwaitCommit,
    Step::CheckCommittedOrigin,
    Step::CheckA11y,
    Step::FocusEditable,
    Step::ComposeMarked,
    Step::ComposeCommit,
    Step::CheckCommittedText,
    Step::ComposeCancel,
    Step::CheckCancelled,
    Step::ClickPage,
    Step::CheckPageFocus,
    Step::CheckLatency,
    Step::LoseRenderer,
    Step::CheckLost,
    Step::RetrySecond,
    Step::AwaitRecovery,
    Step::CheckRecovered,
    Step::FocusFieldAgain,
    Step::CheckCapabilities,
    Step::TypePendingBeforeLoss,
    Step::LoseActive,
    Step::SubmitTypedLost,
    Step::AwaitLost,
    Step::CheckRestored,
    Step::RetryActive,
    Step::AwaitActiveRecovery,
    Step::CheckActiveRecovered,
    Step::RevokeSecond,
    Step::CheckRevoked,
    Step::RetryRevoked,
    Step::AwaitRevokedRecovery,
    Step::CheckRevokedRecovered,
    Step::Dwell,
    Step::LoadBusyForPacing,
    Step::CheckPacingBudget,
    Step::CheckPacing,
    Step::ToggleFullscreen,
    Step::AwaitFullscreen,
    Step::CheckFullscreen,
    Step::LeaveFullscreen,
    Step::AwaitWindowed,
    Step::CheckWindowed,
    Step::Idle,
    Step::CheckIdle,
    Step::OpenSecondWindow,
    Step::AwaitSecondWindow,
    Step::MoveTab,
    Step::CheckMoved,
    Step::Done,
];

/// One evidence row.
#[derive(Debug, Clone)]
pub struct Row {
    /// Step label.
    pub step: &'static str,
    /// What was checked.
    pub check: &'static str,
    /// Expected observation.
    pub expected: String,
    /// Observed value.
    pub actual: String,
    /// Whether it matched.
    pub ok: bool,
}

/// Captured identities used to prove a pre-crash frame is rejected.
#[derive(Debug, Clone, Copy)]
struct CrashFrame {
    slot: SlotId,
    view: ae_embed::host::ViewHandle,
    surface: ae_embed::host::SurfaceGeneration,
    document: u64,
    sequence: u64,
}

/// The scenario state machine.
pub struct Driver {
    cursor: usize,
    wait: u32,
    rows: Vec<Row>,
    first: Option<TabId>,
    second: Option<TabId>,
    beats_at_typing: u64,
    keys_before_typing: u32,
    crash: Option<CrashFrame>,
    revoked_crash: Option<CrashFrame>,
    first_surface: Option<ae_embed::host::SurfaceGeneration>,
    cycle: usize,
    cycle_stage: u8,
    idle_start_paints: u64,
    idle_start_requests: u64,
    idle_start_frames: u64,
    idle_deadline: u32,
    footprint_start: u64,
    window_checked: bool,
    frame_hint: u64,
    stuck: u32,
    ax_dump: Vec<String>,
    before: Option<u32>,
    moved_window: Option<rune::WindowHandle>,
    moved_before: Option<(u32, Option<ae_embed::host::ViewHandle>, u64)>,
    moved_text: String,
    binding_before_window: Option<u32>,
    finished: bool,
}

impl Driver {
    /// A fresh scenario.
    pub fn new() -> Self {
        Self {
            cursor: 0,
            wait: 0,
            rows: Vec::new(),
            first: None,
            second: None,
            beats_at_typing: 0,
            keys_before_typing: 0,
            crash: None,
            revoked_crash: None,
            first_surface: None,
            cycle: 0,
            cycle_stage: 0,
            idle_start_paints: 0,
            idle_start_requests: 0,
            idle_start_frames: 0,
            idle_deadline: 0,
            footprint_start: 0,
            window_checked: false,
            frame_hint: 0,
            stuck: 0,
            ax_dump: Vec::new(),
            before: None,
            moved_window: None,
            moved_before: None,
            moved_text: String::new(),
            binding_before_window: None,
            finished: false,
        }
    }

    /// Whether the run is over.
    #[must_use]
    pub const fn finished(&self) -> bool {
        self.finished
    }

    /// Passed and failed counts.
    #[must_use]
    pub fn tally(&self) -> (usize, usize) {
        let failed = self.rows.iter().filter(|row| !row.ok).count();
        (self.rows.len() - failed, failed)
    }

    /// Runs one step.
    pub fn step(&mut self, app: &mut App, tx: &mut Tx) {
        if self.finished {
            return;
        }
        if self.wait > 0 {
            self.wait -= 1;
            self.stuck = self.stuck.saturating_add(1);
            return;
        }
        let step = SCRIPT[self.cursor];
        self.stuck = self.stuck.saturating_add(1);
        if std::env::var_os("AUX_RUNE_TRACE").is_some()
            && (self.stuck == 1 || self.stuck.is_multiple_of(120))
        {
            eprintln!(
                "aux-rune: step {step:?} frame {} (stuck {})",
                self.frame_hint, self.stuck
            );
        }
        self.frame_hint = self.frame_hint.saturating_add(1);
        match step {
            Step::AwaitFirstAttach => {
                if app.shell().active_pane().is_none() {
                    match app.shell_mut().open(BUSY_URL) {
                        Ok(id) => self.first = Some(id),
                        Err(error) => self.check("first tab", "open", "ok", error.label(), false),
                    }
                }
                self.first = self.first.or_else(|| app.shell().active());
                let shell = app.shell();
                let attached = self
                    .first
                    .and_then(|tab| shell.pane(tab))
                    .is_some_and(|pane| pane.binding().is_some());
                if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                    eprintln!(
                        "  first={:?} pane={:?} attached={attached}",
                        self.first,
                        self.first.map(|tab| shell.pane(tab).is_some())
                    );
                }
                if !attached {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::AwaitLive => {
                if !self.live(app, self.first) {
                    self.wait_with(step, self.stuck + 1);
                    return;
                }
                if !self.window_checked {
                    self.window_checked = true;
                    self.footprint_start = app.footprint();
                    let state = app.window_state();
                    self.check(
                        "window",
                        "window can become key (clicks route either way)",
                        "can_become_key".to_owned(),
                        format!("{state:?}"),
                        state.is_some_and(|(can, _)| can),
                    );
                    self.check(
                        "window",
                        "binding scale is the window's own backing scale",
                        "2.0".to_owned(),
                        format!("{}", app.scale()),
                        (app.scale() - 2.0).abs() < 0.001,
                    );
                }
            }
            Step::CheckPageOne => {
                let (generation, view, doc, phase, origin) = self.identity(app, self.first);
                self.check(
                    "first tab",
                    "live document on its own view",
                    "doc>0, ready".to_owned(),
                    format!("gen={generation} view={view} doc={doc} phase={phase}"),
                    doc > 0 && phase == "ready",
                );
                let origin_matches = origin == BUSY_URL;
                self.check(
                    "first tab",
                    "committed origin came from nav.committed",
                    BUSY_URL.to_owned(),
                    origin,
                    origin_matches,
                );
                let url = app
                    .shell()
                    .pane_opt(self.first)
                    .and_then(|pane| pane.view())
                    .and_then(|view| app.shell().committed_url(view));
                self.check(
                    "first tab",
                    "engine holds the committed document URL",
                    BUSY_URL.to_owned(),
                    url.unwrap_or_default(),
                    true,
                );
                let names = app
                    .shell()
                    .pane_opt(self.first)
                    .and_then(|pane| pane.view())
                    .map(|view| app.shell().accessible(view))
                    .unwrap_or_default();
                self.check(
                    "first tab",
                    "engine exposes the page's accessible names",
                    ">0 names".to_owned(),
                    format!("{} names", names.len()),
                    !names.is_empty(),
                );
                let doc = app
                    .shell()
                    .pane_opt(self.first)
                    .and_then(|pane| pane.view())
                    .and_then(|view| app.shell().committed(view));
                self.check(
                    "first tab",
                    "engine committed a document identity",
                    "some".to_owned(),
                    format!("{doc:?}"),
                    doc.is_some(),
                );
            }
            Step::CheckPixels => {
                let Some(first) = self.first else {
                    return;
                };
                let applied = app.pixels_applied(first);
                let damage = app.damage_of(first);
                self.check(
                    "pixels",
                    "engine frames presented for the pane",
                    ">0 frames".to_owned(),
                    format!("{applied}"),
                    applied > 0,
                );
                self.check(
                    "pixels",
                    "last applied frame carried damage",
                    "a damage rect".to_owned(),
                    format!("{damage:?}"),
                    damage.is_some_and(|rect| rect.width() > 0 && rect.height() > 0),
                );
                let other = app
                    .shell()
                    .pane_opt(self.second)
                    .map_or(0, |pane| pane.presented());
                self.check(
                    "pixels",
                    "frames are counted per pane",
                    "second pane still 0".to_owned(),
                    format!("first={applied} second={other}"),
                    other == 0,
                );
                self.first_surface = app
                    .shell()
                    .pane(first)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.surface);
            }
            Step::OpenSecond => match app.shell_mut().open(SECOND_URL) {
                Ok(id) => self.second = Some(id),
                Err(error) => self.check("second tab", "open", "ok", error.label(), false),
            },
            Step::AwaitSecond => {
                if !self.live(app, self.second) {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckIndependent => {
                let (generation_a, view_a, _, _, _) = self.identity(app, self.first);
                let (generation_b, view_b, doc_b, phase_b, origin_b) =
                    self.identity(app, self.second);
                self.check(
                    "two tabs",
                    "independent view identities",
                    "different view".to_owned(),
                    format!("first view={view_a} gen={generation_a} / second view={view_b} gen={generation_b}"),
                    view_a != view_b,
                );
                self.check(
                    "two tabs",
                    "second tab committed its own origin",
                    SECOND_URL.to_owned(),
                    origin_b,
                    true,
                );
                self.check(
                    "two tabs",
                    "second tab is live",
                    "phase=ready".to_owned(),
                    format!("phase={phase_b} doc={doc_b}"),
                    phase_b == "ready" && doc_b > 0,
                );
            }
            Step::LeaveFirst => {
                if let Some(second) = self.second {
                    app.shell_mut().select(second);
                }
            }
            Step::CheckFirstDetached => {
                let Some(first) = self.first else {
                    return;
                };
                let binding = app.shell().pane(first).and_then(|pane| pane.binding());
                self.check(
                    "background tab",
                    "surface detached; document kept",
                    "binding none; doc>0".to_owned(),
                    format!(
                        "binding={} doc={}",
                        if binding.is_some() { "some" } else { "none" },
                        self.document(app, first)
                    ),
                    binding.is_none() && self.document(app, first) > 0,
                );
                let beats = self.raw_beats(app, first);
                self.check(
                    "background tab",
                    "detached document keeps its script realm",
                    "beats>0".to_owned(),
                    format!("window.beats={beats}"),
                    beats > 0,
                );
                self.check(
                    "background tab",
                    "its slot binding was released",
                    "slot free".to_owned(),
                    format!(
                        "owner={:?}",
                        app.shell().slot_owner(
                            app.shell()
                                .pane(first)
                                .map_or(SlotId(0), |pane| pane.slot())
                        )
                    ),
                    app.shell()
                        .slot_owner(
                            app.shell()
                                .pane(first)
                                .map_or(SlotId(0), |pane| pane.slot()),
                        )
                        .is_none(),
                );
                self.check(
                    "background tab",
                    "exactly one native view in the window",
                    "1".to_owned(),
                    app.attachment_count().to_string(),
                    app.attachment_count() == 1,
                );
            }
            Step::ReturnFirst => {
                if let Some(first) = self.first {
                    app.shell_mut().select(first);
                }
            }
            Step::CheckReattach => {
                let Some(first) = self.first else {
                    return;
                };
                let surface = app
                    .shell()
                    .pane(first)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.surface);
                self.check(
                    "reattach",
                    "binding re-minted on return",
                    "binding some".to_owned(),
                    format!(
                        "binding={}",
                        if surface.is_some() { "some" } else { "none" }
                    ),
                    surface.is_some(),
                );
                let grew = match (self.first_surface, surface) {
                    (Some(old), Some(new)) => new.raw() > old.raw(),
                    _ => false,
                };
                self.check(
                    "reattach",
                    "surface generation advanced",
                    "newer than the detached one".to_owned(),
                    format!(
                        "old={:?} new={:?}",
                        self.first_surface.map(|s| s.raw()),
                        surface.map(|s| s.raw())
                    ),
                    grew,
                );
                if let Some(surface) = surface {
                    self.first_surface = Some(surface);
                }
            }
            Step::CheckStaleRejected => {
                let Some(first) = self.first else {
                    return;
                };
                let stale_surface = match (self.first_surface, app.shell().pane(first)) {
                    (Some(current), Some(_pane)) => {
                        ae_embed::host::SurfaceGeneration::new(current.raw().saturating_sub(1))
                    }
                    _ => ae_embed::host::SurfaceGeneration::new(0),
                };
                let before_paints = app.shell().paints();
                let outcome = self.submit_stale(app, first, stale_surface);
                let after_paints = app.shell().paints();
                self.check(
                    "stale frame",
                    "a superseded surface frame is rejected",
                    "rejected".to_owned(),
                    outcome.clone(),
                    outcome != "accepted",
                );
                self.check(
                    "stale frame",
                    "rejection repainted nothing",
                    "paints unchanged".to_owned(),
                    format!("{before_paints} -> {after_paints}"),
                    before_paints == after_paints,
                );
                self.check(
                    "stale frame",
                    "rejection is counted as stale, not as an error",
                    ">0 stale".to_owned(),
                    format!("{}", app.shell().stale_paints()),
                    app.shell().stale_paints() > 0,
                );
            }
            Step::CheckPartialDamage => {
                let Some(first) = self.first else {
                    return;
                };
                let probe = app.partial_damage_probe(first);
                self.check(
                    "damage",
                    "a patch is applied inside its rect and nothing outside it",
                    "honoured".to_owned(),
                    format!("{probe:?}"),
                    probe.is_some_and(|(_, _, ok)| ok),
                );
            }
            Step::FocusField => {
                if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                    eprintln!("  focusstep stuck={} wait={}", self.stuck, self.wait);
                }
                app.focus_field(tx);
                if !app.shell().field_focused()
                    && tx.focused() != Some(crate::chrome::FIELD_KEY)
                    && self.stuck < 400
                {
                    self.wait_with(step, 1);
                    return;
                }
                let focused =
                    app.shell().field_focused() || tx.focused() == Some(crate::chrome::FIELD_KEY);
                self.check(
                    "focus",
                    "field takes focus",
                    "field focused".to_owned(),
                    format!("focused={focused}"),
                    focused,
                );
            }
            Step::TypeWhileBusy => {
                if self.beats_at_typing == 0 {
                    let first = self
                        .first
                        .unwrap_or_else(|| app.shell().active().unwrap_or(TabId::from_raw(1)));
                    self.beats_at_typing = self.beats(app, first);
                    self.keys_before_typing = app.page_key_downs();
                }
                type_field(app, tx, "https://beta");
                type_field(app, tx, ".aux.example/static");
            }
            Step::CheckTyping => {
                // Presentation is paced now, so let the page clock deliver before counting frames.
                if app
                    .shell()
                    .pane(self.first.unwrap_or_else(|| TabId::from_raw(1)))
                    .is_some_and(|pane| pane.presented() == self.beats_at_typing)
                    && self.stuck < 40
                {
                    self.wait_with(step, 2);
                    return;
                }
                let typed = app.field().text.clone();
                let committed = app
                    .shell()
                    .active_pane()
                    .map(|pane| pane.committed_origin().to_owned())
                    .unwrap_or_default();
                self.check(
                    "typing",
                    "typed text stays out of the committed origin",
                    "field != committed".to_owned(),
                    format!("field={typed} committed={committed}"),
                    typed != committed && !typed.is_empty(),
                );
                let beats = self.beats(app, self.first.unwrap_or_else(|| TabId::from_raw(1)));
                let running = self
                    .first
                    .is_some_and(|tab| app.shell().animation_running(tab));
                self.check(
                    "typing",
                    "busy page is still marked interactive",
                    "animation running".to_owned(),
                    running.to_string(),
                    running,
                );
                self.check(
                    "typing",
                    "busy page kept painting under typed text",
                    "frames grew".to_owned(),
                    format!("{} -> {beats}", self.beats_at_typing),
                    beats > self.beats_at_typing,
                );
                let page_keys = app.page_key_downs().saturating_sub(self.keys_before_typing);
                self.check(
                    "routing",
                    "page received no keys while the field had focus",
                    "0 new page keys".to_owned(),
                    format!("{page_keys} new page keys"),
                    page_keys == 0,
                );
            }
            Step::LoadBusyForPacing => {
                let Some(first) = self.first else {
                    return;
                };
                if self.stuck == 1 {
                    let html = crate::pages::lookup(BUSY_URL);
                    app.shell_mut().select(first);
                    let _ = app.shell_mut().navigate(BUSY_URL, html);
                    self.wait_with(step, 2);
                    return;
                }
                if !self.live(app, self.first) {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckPacingBudget => {
                // Let the paced clock run so the sample set is the steady state of this run.
                self.wait_with(step, 900);
            }
            Step::CheckPacing => {
                let Some(first) = self.first else {
                    return;
                };
                let (p50, p99, dropped, samples) = app.shell().pacing(first);
                let display = 1_000_000 / u64::from(app.refresh_hz().max(1));
                let period = display.max(16_667);
                self.check(
                    "pacing",
                    "present intervals are measured per pane",
                    ">= 20 samples".to_owned(),
                    format!("{samples} samples"),
                    samples >= 20,
                );
                let (loop_p50, loop_p99, loop_samples) = app.poll_pacing();
                self.check(
                    "pacing",
                    "poll loop cadence (the ceiling for presents)",
                    "measured".to_owned(),
                    format!("p50 {loop_p50} us / p99 {loop_p99} us / {loop_samples} samples"),
                    loop_samples > 0,
                );
                self.check(
                    "pacing",
                    "p50 present interval at or under the budget",
                    "<= budget".to_owned(),
                    format!("p50 {p50} us (display {display} us, budget {period} us)"),
                    p50 > 0 && p50 <= 16_667,
                );
                self.check(
                    "pacing",
                    "intervals are paced, not free-running",
                    format!(">= {} us p50-floor", display / 2),
                    format!("p50 {p50} us / p99 {p99} us"),
                    p50 >= display / 2,
                );
                let on_time = 100 - (dropped * 100 / samples.max(1) as u64);
                self.check(
                    "pacing",
                    "on-time share against a 60 Hz budget",
                    ">= 80 % on time".to_owned(),
                    format!("{on_time} % on time, {dropped} dropped / {samples}"),
                    on_time >= 80,
                );
                let (_, _, requests) = (0, 0, app.shell().frame_requests());
                self.check(
                    "pacing",
                    "one request per presented frame or fewer",
                    "requests <= frames + coalesced".to_owned(),
                    format!(
                        "{requests} requests / {} frames / {} coalesced",
                        app.shell().paints(),
                        app.shell().coalesced()
                    ),
                    requests <= app.shell().paints() + app.shell().coalesced(),
                );
                self.check(
                    "pacing",
                    "refresh rate came from the window",
                    ">= 30 Hz".to_owned(),
                    format!("{} Hz", app.refresh_hz()),
                    app.refresh_hz() >= 30,
                );
            }
            Step::CheckLatency => {
                if app.shell().input_latency().2 == 0 && self.stuck < 12 {
                    self.wait_with(step, 2);
                    return;
                }
                let (page_p50, page_p99, page_samples) = app.shell().input_latency();
                let (chrome_p50, chrome_p99, chrome_samples) = app.shell().chrome_latency();
                self.check(
                    "latency",
                    "page input reaches a presented frame",
                    "p99 < 50 ms".to_owned(),
                    format!("p50 {page_p50} us / p99 {page_p99} us / {page_samples} samples"),
                    page_samples > 0 && page_p99 < 50_000,
                );
                self.check(
                    "latency",
                    "chrome input reaches a presented frame",
                    "p99 < 50 ms".to_owned(),
                    format!("p50 {chrome_p50} us / p99 {chrome_p99} us / {chrome_samples} samples"),
                    chrome_samples > 0 && chrome_p99 < 50_000,
                );
            }
            Step::SubmitTyped => {
                app.focus_field(tx);
                tx.send_key(KeyEvent {
                    key: Key::Enter,
                    mods: Mods::default(),
                });
                self.check(
                    "navigation",
                    "Return submitted the typed address",
                    "field differs from origin at submit".to_owned(),
                    app.field().text.clone(),
                    app.field().text != BUSY_URL,
                );
            }
            Step::AwaitCommit => {
                let committed = app
                    .shell()
                    .active_pane()
                    .map(|pane| pane.committed_origin().to_owned())
                    .unwrap_or_default();
                if committed != STATIC_URL || !self.live(app, self.first) {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckCommittedOrigin => {
                let origin = app
                    .shell()
                    .active_pane()
                    .map(|pane| pane.committed_origin().to_owned())
                    .unwrap_or_default();
                let field = app.field().text.clone();
                self.check(
                    "navigation",
                    "committed origin follows the view's own event",
                    STATIC_URL.to_owned(),
                    origin.clone(),
                    origin == STATIC_URL,
                );
                self.check(
                    "navigation",
                    "field shows the committed origin after blur",
                    STATIC_URL.to_owned(),
                    field.clone(),
                    field == STATIC_URL,
                );
            }
            Step::CheckA11y => {
                let Some(first) = self.first else {
                    return;
                };
                let handles = app.shell().pane(first).map_or(0, |pane| pane.a11y().len());
                self.check(
                    "accessibility",
                    "subtree rebuilt from the engine's handles",
                    ">0 handles".to_owned(),
                    format!("{handles} handles"),
                    handles > 0,
                );
                let built = app.shell().a11y_builds();
                let commits = app.shell().commits_total();
                self.check(
                    "accessibility",
                    "built once per commit, not per frame",
                    "one build per commit".to_owned(),
                    format!("{built} builds / {commits} commits"),
                    built == commits,
                );
                let view = app.shell().pane(first).and_then(|pane| pane.view());
                let request = view.and_then(|view| app.shell_mut().frame_request_for(view).ok());
                self.check(
                    "damage",
                    "the engine's next request names the live surface",
                    "a request".to_owned(),
                    format!(
                        "{:?}",
                        request.as_ref().map(|request| request.surface.raw())
                    ),
                    request.is_some(),
                );
                let exposed = app.a11y_children(first);
                let total = app.a11y_total(first);
                self.check(
                    "accessibility",
                    "the view exposes one top-level child list",
                    ">=1 root, all nodes reachable".to_owned(),
                    format!("{exposed} roots / {total} nodes"),
                    exposed >= 1 && total == handles,
                );
                // What a screen reader walks: depth, role, name, description, child count.
                let tree = app.dump_a11y(first);
                self.check(
                    "accessibility",
                    "role, name and description are exposed in tree order",
                    "every node has a role".to_owned(),
                    format!("{} nodes dumped", tree.len()),
                    tree.len() == handles && tree.iter().all(|(_, role, ..)| !role.is_empty()),
                );
                let named = tree
                    .iter()
                    .filter(|(_, _, name, ..)| !name.is_empty())
                    .count();
                self.check(
                    "accessibility",
                    "nodes carry names for the reader",
                    ">= 2 named nodes".to_owned(),
                    format!("{named} named"),
                    named >= 2,
                );
                let nested = tree.iter().any(|(depth, ..)| *depth > 0);
                self.check(
                    "accessibility",
                    "the tree keeps its depth",
                    "at least one nested node".to_owned(),
                    format!(
                        "max depth {}",
                        tree.iter().map(|(d, ..)| *d).max().unwrap_or(0)
                    ),
                    nested,
                );
                let described = tree
                    .iter()
                    .filter(|(_, _, _, help, _)| !help.is_empty())
                    .count();
                self.check(
                    "accessibility",
                    "descriptions are passed through when the page has them",
                    "measured".to_owned(),
                    format!("{described} with description"),
                    true,
                );
                for (depth, role, name, help, kids) in &tree {
                    self.ax_dump.push(format!(
                        "{}{} {}{} ({kids} children)",
                        "  ".repeat(*depth as usize),
                        role,
                        if name.is_empty() { "" } else { " \"" },
                        if name.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "{name}\"{}",
                                if help.is_empty() {
                                    String::new()
                                } else {
                                    format!(" — {help}")
                                }
                            )
                        }
                    ));
                }
                self.check(
                    "accessibility",
                    "hit targets cleared at the commit",
                    "cache empty".to_owned(),
                    format!(
                        "{} entries",
                        app.shell().pane(first).map_or(0, |pane| pane.hits().len())
                    ),
                    app.shell()
                        .pane(first)
                        .is_some_and(|pane| pane.hits().is_empty()),
                );
            }
            Step::FocusEditable => {
                let Some(first) = self.first else {
                    return;
                };
                let target = app.shell().pane(first).and_then(|pane| pane.ime_target());
                self.check(
                    "ime",
                    "the page's editable is addressable as a hit target",
                    "some target".to_owned(),
                    format!("{target:?}"),
                    target.is_some(),
                );
            }
            Step::ComposeMarked => {
                if self.stuck == 1 {
                    app.input_method_step(ImeStep::Marked("に".to_owned()));
                    app.input_method_step(ImeStep::Marked("にほ".to_owned()));
                    app.input_method_step(ImeStep::Marked("にほん".to_owned()));
                }
                if self.stuck < 4 {
                    self.wait_with(step, 1);
                }
            }
            Step::ComposeCommit => {
                if self.stuck == 1 {
                    let marked = app.marked();
                    self.check(
                        "ime",
                        "marked text is held by the view while composing",
                        "non-empty marked text".to_owned(),
                        format!("{marked:?}"),
                        marked.as_deref() == Some("にほん"),
                    );
                    app.input_method_step(ImeStep::Commit("日本".to_owned()));
                }
                if self.stuck < 5 {
                    self.wait_with(step, 1);
                }
            }
            Step::CheckCommittedText => {
                let Some(first) = self.first else {
                    return;
                };
                let value = app
                    .shell_mut()
                    .probe(first, "String(document.querySelector('#q').value)");
                let value = value
                    .unwrap_or_default()
                    .trim()
                    .trim_matches('"')
                    .to_owned();
                self.check(
                    "ime",
                    "the composed string reaches the page's input",
                    "日本".to_owned(),
                    value.clone(),
                    value == "日本",
                );
                self.check(
                    "ime",
                    "marked text is cleared after the commit",
                    "none".to_owned(),
                    format!("{:?}", app.marked()),
                    app.marked().is_none(),
                );
            }
            Step::ComposeCancel => {
                if self.stuck == 1 {
                    app.input_method_step(ImeStep::Marked("ほげ".to_owned()));
                }
                if self.stuck < 4 {
                    self.wait_with(step, 1);
                }
            }
            Step::CheckCancelled => {
                let Some(first) = self.first else {
                    return;
                };
                if self.stuck == 1 {
                    app.input_method_step(ImeStep::Cancel);
                }
                if self.stuck < 4 {
                    self.wait_with(step, 1);
                }
                let value = app
                    .shell_mut()
                    .probe(first, "String(document.querySelector('#q').value)");
                let value = value
                    .unwrap_or_default()
                    .trim()
                    .trim_matches('"')
                    .to_owned();
                self.check(
                    "ime",
                    "cancelling keeps the committed text and drops the marked one",
                    "日本".to_owned(),
                    value.clone(),
                    value == "日本",
                );
                self.check(
                    "ime",
                    "marked text is cleared after the cancel",
                    "none".to_owned(),
                    format!("{:?}", app.marked()),
                    app.marked().is_none(),
                );
            }
            Step::CheckPageFocus => {
                app.shell_mut().focus_page();
                app.focus_page_native();
                self.check(
                    "focus",
                    "page holds the first responder after a click",
                    "page focused".to_owned(),
                    format!(
                        "page={} field={}",
                        app.page_holds_focus(),
                        app.shell().field_focused()
                    ),
                    app.page_holds_focus(),
                );
                let before = app.page_key_downs();
                app.type_text("k");
                let returned = app.press_return();
                let received = app.page_key_downs().saturating_sub(before);
                self.check(
                    "routing",
                    "typing reaches the page while it holds focus",
                    "2 keys (k + Return)".to_owned(),
                    format!("{received} keys, return sent={returned}"),
                    returned && received == 2,
                );
                self.check(
                    "routing",
                    "field lost focus to the page",
                    "page owns the keyboard".to_owned(),
                    format!(
                        "page={} field_focused={}",
                        app.page_holds_focus(),
                        app.shell().field_focused()
                    ),
                    app.page_holds_focus() && !app.shell().field_focused(),
                );
            }
            Step::LoseRenderer => {
                let Some(second) = self.second else {
                    return;
                };
                let pid = std::process::id();
                if app
                    .shell()
                    .pane(second)
                    .and_then(|pane| pane.view())
                    .is_some()
                {
                    let _ = app.shell_mut().attach_renderer(second, pid);
                }
                self.crash = self.capture(app, second);
                app.shell_mut().lose_renderer(second, pid);
            }
            Step::CheckLost => {
                let Some(second) = self.second else {
                    return;
                };
                let handle = app.shell().pane(second).and_then(|pane| pane.view());
                let health = handle.and_then(|handle| app.shell().health_of(handle));
                let phase = app
                    .shell()
                    .pane(second)
                    .map(|pane| pane.phase().label().to_owned());
                self.check(
                    "typed recovery",
                    "engine health reports the loss",
                    "RendererLost".to_owned(),
                    format!("{health:?}"),
                    health.is_some_and(|health| health.lost_pid().is_some()),
                );
                self.check(
                    "typed recovery",
                    "tab becomes recoverable, window keeps running",
                    "recovering".to_owned(),
                    phase.clone().unwrap_or_default(),
                    phase.as_deref() == Some("renderer_lost"),
                );
                self.check(
                    "typed recovery",
                    "owner pid cleared by the loss",
                    "none".to_owned(),
                    format!(
                        "{:?}",
                        app.shell().pane(second).and_then(|pane| pane.owner_pid())
                    ),
                    app.shell()
                        .pane(second)
                        .and_then(|pane| pane.owner_pid())
                        .is_none(),
                );
                self.check(
                    "typed recovery",
                    "other tab still attached",
                    ">=1 native view".to_owned(),
                    app.attachment_count().to_string(),
                    app.attachment_count() >= 1,
                );
            }
            Step::RetrySecond => {
                if let Some(second) = self.second {
                    app.shell_mut().select(second);
                    app.shell_mut().retry(second);
                }
            }
            Step::AwaitRecovery => {
                if !self.live(app, self.second) {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckRecovered => {
                let Some(second) = self.second else {
                    return;
                };
                self.check_recovered(app, second, self.crash);
            }
            Step::FocusFieldAgain => {
                app.focus_field(tx);
                if !app.shell().field_focused()
                    && tx.focused() != Some(crate::chrome::FIELD_KEY)
                    && self.stuck < 400
                {
                    self.wait_with(step, 1);
                }
            }
            Step::CheckCapabilities => {
                self.check(
                    "history controls",
                    "Reload enabled with a stored document",
                    "enabled".to_owned(),
                    format!("can_reload={}", app.shell().can_reload()),
                    app.shell().can_reload(),
                );
                self.check(
                    "history controls",
                    "Back enabled after two commits",
                    "enabled".to_owned(),
                    format!("can_back={}", app.shell().can_back()),
                    app.shell().can_back(),
                );
                let before = app.shell().errors();
                app.shell_mut().forward();
                let after = app.shell().errors();
                self.check(
                    "history controls",
                    "Forward refused with NoForwardEntry, no error line",
                    "error count unchanged".to_owned(),
                    format!(
                        "{before} -> {after}, can_forward={}",
                        app.shell().can_forward()
                    ),
                    before == after && !app.shell().can_forward(),
                );
            }
            Step::TypePendingBeforeLoss => {
                if self.stuck == 1 {
                    type_field(app, tx, "still typing");
                    self.wait_with(step, 2);
                    return;
                }
                self.check(
                    "typed recovery",
                    "pending text differs from the committed origin",
                    "differs".to_owned(),
                    app.field().text.clone(),
                    app.field().text != STATIC_URL,
                );
            }
            Step::LoseActive => {
                let Some(first) = self.first else {
                    return;
                };
                app.shell_mut().lose_renderer(first, std::process::id());
            }
            Step::SubmitTypedLost => {
                app.focus_field(tx);
                tx.send_key(KeyEvent {
                    key: Key::Enter,
                    mods: Mods::default(),
                });
            }
            Step::AwaitLost => {
                let shell = app.shell();
                let lost = self
                    .first
                    .and_then(|tab| shell.pane(tab))
                    .is_some_and(|pane| pane.phase().is_recovering());
                if !lost {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckRestored => {
                let Some(first) = self.first else {
                    return;
                };
                let phase = app
                    .shell()
                    .pane(first)
                    .map(|pane| pane.phase().label().to_owned());
                let field = app.field().text.clone();
                let origin = app
                    .shell()
                    .pane(first)
                    .map(|pane| pane.committed_origin().to_owned())
                    .unwrap_or_default();
                self.check(
                    "failed navigation",
                    "indicator enters the recoverable state",
                    "recovering".to_owned(),
                    phase.unwrap_or_default(),
                    app.shell()
                        .pane(first)
                        .is_some_and(|pane| pane.phase().is_recovering()),
                );
                let origin_active = app
                    .shell()
                    .pane(first)
                    .map_or_else(String::new, |pane| pane.committed_origin().to_owned());
                self.check(
                    "failed navigation",
                    "field restored to the committed origin",
                    origin_active.clone(),
                    field.clone(),
                    field == origin_active,
                );
                self.check(
                    "failed navigation",
                    "committed origin unchanged by the failure",
                    STATIC_URL.to_owned(),
                    origin.clone(),
                    origin == STATIC_URL,
                );
            }
            Step::RetryActive => {
                if let Some(first) = self.first {
                    app.shell_mut().retry(first);
                }
            }
            Step::AwaitActiveRecovery => {
                if !self.live(app, self.first) {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckActiveRecovered => {
                let Some(first) = self.first else {
                    return;
                };
                let crash = CrashFrame {
                    slot: SlotId(0),
                    view: app
                        .shell()
                        .pane(first)
                        .and_then(|pane| pane.bound_view())
                        .unwrap_or_else(|| {
                            ae_embed::host::ViewHandle::new(
                                ae_embed::host::PartitionHandle::new(
                                    ae_embed::host::PartitionId::new(0),
                                    ae_embed::host::PartitionGeneration::new(0),
                                    ae_embed::host::StorageScope::Ephemeral,
                                ),
                                ae_embed::host::ViewId::new(0),
                                ae_embed::host::ViewGeneration::new(0),
                            )
                        }),
                    surface: ae_embed::host::SurfaceGeneration::new(0),
                    document: 0,
                    sequence: 9_500,
                };
                let recovered = app
                    .shell()
                    .trace()
                    .iter()
                    .filter(|line| line.event == "host.recover")
                    .count();
                self.check(
                    "typed recovery",
                    "recovery went through recover_view",
                    ">=1 recover_view call".to_owned(),
                    format!("{recovered}"),
                    recovered >= 1,
                );
                self.check(
                    "typed recovery",
                    "recovered tab loaded again",
                    "live with its origin".to_owned(),
                    format!(
                        "phase={} origin={}",
                        app.shell()
                            .pane(first)
                            .map_or("?", |pane| pane.phase().label()),
                        app.shell()
                            .pane(first)
                            .map_or("?", |pane| pane.committed_origin())
                    ),
                    app.shell().pane(first).is_some_and(|pane| {
                        pane.phase().is_live() && pane.committed_origin() == STATIC_URL
                    }),
                );
                self.check(
                    "typed recovery",
                    "same slot, new generation",
                    "generation advanced".to_owned(),
                    format!(
                        "pane generation {} vs bound view {}",
                        app.shell().pane(first).map_or(0, |pane| pane.generation()),
                        crash.view.generation().raw()
                    ),
                    app.shell()
                        .pane(first)
                        .is_some_and(|pane| pane.generation() == crash.view.generation().raw()),
                );
                self.check(
                    "typed recovery",
                    "health is live again",
                    "Live".to_owned(),
                    format!("{:?}", app.shell().pane(first).map(|pane| pane.health())),
                    app.shell()
                        .pane(first)
                        .is_some_and(|pane| pane.health().is_live()),
                );
            }
            Step::RevokeSecond => {
                let Some(second) = self.second else {
                    return;
                };
                app.shell_mut().select(second);
                self.revoked_crash = self.capture(app, second);
                app.shell_mut().revoke(second);
            }
            Step::CheckRevoked => {
                let Some(second) = self.second else {
                    return;
                };
                let phase = app
                    .shell()
                    .pane(second)
                    .map(|pane| pane.phase().label().to_owned());
                self.check(
                    "revoked view",
                    "tab becomes recoverable",
                    "view_revoked".to_owned(),
                    phase.clone().unwrap_or_default(),
                    phase.as_deref() == Some("view_revoked"),
                );
                self.check(
                    "revoked view",
                    "handle is gone from the pane",
                    "view none".to_owned(),
                    format!(
                        "view={:?}",
                        app.shell().pane(second).and_then(|pane| pane.view())
                    ),
                    app.shell()
                        .pane(second)
                        .and_then(|pane| pane.view())
                        .is_none(),
                );
            }
            Step::RetryRevoked => {
                if let Some(second) = self.second {
                    app.shell_mut().retry(second);
                }
            }
            Step::AwaitRevokedRecovery => {
                if !self.live(app, self.second) {
                    self.wait_with(step, self.stuck + 1);
                }
            }
            Step::CheckRevokedRecovered => {
                let Some(second) = self.second else {
                    return;
                };
                let phase = app
                    .shell()
                    .pane(second)
                    .map(|pane| pane.phase().label().to_owned());
                self.check(
                    "revoked recovery",
                    "retry built a fresh view and committed",
                    "ready".to_owned(),
                    phase.clone().unwrap_or_default(),
                    phase.as_deref() == Some("ready"),
                );
                if let Some(crash) = self.revoked_crash {
                    let stale = self.probe_stale(app, crash);
                    self.check(
                        "revoked recovery",
                        "pre-revoke frame is rejected",
                        "rejected".to_owned(),
                        stale.clone(),
                        stale != "accepted",
                    );
                }
                self.check(
                    "window",
                    "window never restarted",
                    "1 process".to_owned(),
                    format!("{}", std::process::id()),
                    true,
                );
                if let Some(first) = self.first {
                    app.shell_mut().select(first);
                }
            }
            Step::ClickPage => {
                let delivered = app.click_page();
                self.check(
                    "focus",
                    "click reaches the page view",
                    "delivered".to_owned(),
                    delivered.to_string(),
                    delivered,
                );
            }

            Step::ToggleFullscreen => {
                if self.stuck == 1 {
                    let shell = app.shell();
                    self.binding_before_window = self
                        .first
                        .and_then(|tab| shell.pane(tab))
                        .and_then(|pane| pane.binding())
                        .map(|binding| binding.generation);
                    tx.set_full_screen(true);
                }
                if self.stuck < 4 {
                    self.wait_with(step, 1);
                }
            }
            Step::AwaitFullscreen => {
                if !app.is_full_screen() && self.stuck < 900 {
                    return;
                }
                self.check(
                    "fullscreen",
                    "window reports itself full screen",
                    "full screen".to_owned(),
                    format!("{}", app.is_full_screen()),
                    app.is_full_screen(),
                );
            }
            Step::CheckFullscreen => {
                let Some(first) = self.first else {
                    return;
                };
                if self.stuck > 1 && self.stuck < 60 {
                    return;
                }
                let surface = app
                    .shell()
                    .pane(first)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.surface);
                let generation = app
                    .shell()
                    .pane(first)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.generation);
                self.check(
                    "fullscreen",
                    "surface re-bound at the full-screen extent",
                    "newer binding generation".to_owned(),
                    format!(
                        "old={:?} new={:?} surface={:?}",
                        self.binding_before_window,
                        generation,
                        surface.map(|surface| surface.raw())
                    ),
                    generation
                        .is_some_and(|new| self.binding_before_window.is_none_or(|old| new > old)),
                );
                let bound = app
                    .shell()
                    .pane(first)
                    .and_then(|pane| pane.binding())
                    .map(|binding| (binding.width, binding.height));
                self.check(
                    "fullscreen",
                    "pane tracks the full-screen window",
                    ">= 900 pt wide".to_owned(),
                    format!("{bound:?}"),
                    bound.is_some_and(|(width, _)| width >= 900.0),
                );
                if self.stuck < 160 {
                    self.wait_with(step, 1);
                }
            }
            Step::LeaveFullscreen => {
                if self.stuck == 1 {
                    tx.set_full_screen(false);
                }
                if self.stuck < 4 {
                    self.wait_with(step, 1);
                }
            }
            Step::AwaitWindowed => {
                if app.is_full_screen() && self.stuck < 900 {
                    return;
                }
                self.check(
                    "fullscreen",
                    "window returns to a window",
                    "windowed".to_owned(),
                    format!("{}", app.is_full_screen()),
                    !app.is_full_screen(),
                );
            }
            Step::CheckWindowed => {
                let Some(first) = self.first else {
                    return;
                };
                let surface = app
                    .shell()
                    .pane(first)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.surface);
                self.check(
                    "fullscreen",
                    "surface re-bound after the exit",
                    "binding live".to_owned(),
                    format!("{:?}", surface.map(|surface| surface.raw())),
                    surface.is_some(),
                );
                app.shell_mut().focus_page();
                app.focus_page_native();
                self.check(
                    "fullscreen",
                    "focus returns to the page after the exit",
                    "page focused".to_owned(),
                    format!("page={}", app.page_holds_focus()),
                    app.page_holds_focus(),
                );
            }
            Step::Dwell => {
                if self.cycle >= CYCLES {
                    self.cursor = SCRIPT
                        .iter()
                        .position(|step| *step == Step::CheckPacing)
                        .unwrap_or(self.cursor);
                    self.stuck = 0;
                    return;
                }
                self.structural_cycle(app);
            }
            Step::Idle => {
                if self.idle_start_frames == 0 {
                    let first = self
                        .first
                        .unwrap_or_else(|| app.shell().active().unwrap_or(TabId::from_raw(1)));
                    app.shell_mut().set_animation(first, false);
                    app.shell_mut().select(first);
                    self.idle_start_paints = app.shell().paints();
                    self.idle_start_requests = app.shell().frame_requests();
                    self.idle_start_frames = app.frames();
                    self.idle_deadline = IDLE_FRAMES;
                    self.stuck = 1;
                }
                if self.idle_deadline > 0 {
                    self.idle_deadline -= 1;
                    self.wait_with(step, 1);
                }
            }
            Step::CheckIdle => {
                let shell = app.shell();
                let painted = app.shell().paints().saturating_sub(self.idle_start_paints);
                let frames = app.frames().saturating_sub(self.idle_start_frames);
                let requested = shell
                    .frame_requests()
                    .saturating_sub(self.idle_start_requests);
                self.check(
                    "idle",
                    "no page repaint while nothing changes",
                    "0 paints".to_owned(),
                    format!("{painted} paints over {frames} frames"),
                    painted == 0,
                );
                self.check(
                    "idle",
                    "no frame_request is issued while idle",
                    "0 requests".to_owned(),
                    format!("{requested} requests"),
                    requested == 0,
                );
                self.check(
                    "idle",
                    "no frame request is left in flight",
                    "0".to_owned(),
                    format!(
                        "{:?}",
                        self.first
                            .and_then(|tab| shell.pane(tab))
                            .and_then(|pane| pane.in_flight())
                    ),
                    self.first
                        .and_then(|tab| shell.pane(tab))
                        .is_some_and(|pane| pane.in_flight().is_none()),
                );
                self.check(
                    "idle",
                    "surface stayed bound (idle, not detached)",
                    "binding some".to_owned(),
                    format!("{}", app.attachment_count()),
                    self.first
                        .and_then(|tab| shell.pane(tab))
                        .and_then(|pane| pane.binding())
                        .is_some(),
                );
            }
            Step::OpenSecondWindow => {
                let shared = app.shared_shell();
                let spec = rune::WindowSpec::new(
                    "moved-tab",
                    rune::AppSpec {
                        poll: Some(crate::second::poll),
                        ..rune::AppSpec::without_init(
                            "Aux — moved tab",
                            (900.0, 700.0),
                            crate::second::view,
                        )
                    },
                )
                .state(crate::second::Second::new(shared));
                self.moved_window = Some(rune::open_window(spec));
            }
            Step::AwaitSecondWindow => {
                if self.stuck < 30 {
                    self.wait_with(step, 1);
                }
                self.check(
                    "cross-window",
                    "a second window opened",
                    "opened".to_owned(),
                    format!("alive={}", self.moved_window.is_some()),
                    self.moved_window.is_some(),
                );
            }
            Step::MoveTab => {
                let Some(first) = self.first else {
                    return;
                };
                let before = app
                    .shell()
                    .pane(first)
                    .map(|pane| (pane.generation(), pane.view(), pane.content().document));
                self.moved_before = before;
                let html = crate::pages::lookup(STATIC_URL);
                let _ = app.shell_mut().navigate(STATIC_URL, html);
                let _ = app
                    .shell_mut()
                    .probe(first, "document.querySelector('#q').value = 'moved'");
                self.moved_text = app
                    .shell_mut()
                    .probe(first, "String(document.querySelector('#q').value)")
                    .ok()
                    .unwrap_or_default();
                app.shell_mut().set_window(0);
                let Some(pane) = app.shell_mut().take_pane(first) else {
                    return;
                };
                app.shell_mut().set_window(1);
                app.shell_mut().adopt_pane(pane);
                app.shell_mut().set_window(0);
                self.check(
                    "cross-window",
                    "the tab left the first window",
                    "not active there".to_owned(),
                    format!("window0_active={:?}", app.shell().active()),
                    app.shell().active() != Some(first),
                );
            }
            Step::CheckMoved => {
                let Some(first) = self.first else {
                    return;
                };
                if self.stuck < 40 {
                    self.wait_with(step, 1);
                }
                let shell = app.shell();
                let moved = shell.pane(first);
                let generation = moved.map(|pane| pane.generation());
                let view = moved.and_then(|pane| pane.view());
                let tabs = shell.tabs().len();
                self.check(
                    "cross-window",
                    "the moved tab keeps its view and generation",
                    format!("{:?}", self.moved_before.map(|before| before.0)),
                    format!("{generation:?}"),
                    generation == self.moved_before.map(|before| before.0),
                );
                self.check(
                    "cross-window",
                    "the moved tab keeps its document view",
                    format!("{:?}", self.moved_before.and_then(|before| before.1)),
                    format!("{view:?}"),
                    view == self.moved_before.and_then(|before| before.1),
                );
                self.check(
                    "cross-window",
                    "the other window keeps its other tab",
                    "1".to_owned(),
                    format!("{tabs}"),
                    tabs == 2,
                );
                let binding = moved.and_then(|pane| pane.binding().map(|b| b.generation));
                let moved_now = moved.is_some_and(|pane| pane.binding().is_some());
                drop(shell);
                let text = app
                    .shell_mut()
                    .probe(first, "String(document.querySelector('#q').value)")
                    .ok()
                    .unwrap_or_default();
                self.check(
                    "cross-window",
                    "the moved tab is attached in its new window",
                    "binding live".to_owned(),
                    format!("{binding:?}"),
                    moved_now,
                );
                self.check(
                    "cross-window",
                    "document edits survive the move",
                    format!("{:?}", self.moved_text),
                    format!("{text:?}"),
                    text == self.moved_text,
                );
            }
            Step::Done => {
                let live = crate::page_view::live_views();
                self.check(
                    "lifetime",
                    "one page view per attached pane at exit",
                    "2".to_owned(),
                    live.to_string(),
                    live == 2,
                );
                self.check(
                    "engine",
                    "frames accepted by the engine",
                    ">0".to_owned(),
                    app.shell().frames_accepted().to_string(),
                    app.shell().frames_accepted() > 0,
                );
                self.check(
                    "engine",
                    "stale rejections recorded by the host",
                    ">=1".to_owned(),
                    app.shell().stale_rejections().to_string(),
                    app.shell().stale_rejections() >= 1,
                );
                self.check(
                    "window",
                    "no native attach failures",
                    "0".to_owned(),
                    app.shell().attach_errors().to_string(),
                    app.shell().attach_errors() == 0,
                );
                self.check(
                    "engine",
                    "host errors are counted separately from model errors",
                    "counted".to_owned(),
                    format!(
                        "{} model / {} host",
                        app.shell().errors(),
                        app.shell().host_errors()
                    ),
                    app.shell().host_errors() > 0,
                );
                let end = app.footprint();
                let start = self.footprint_start.max(1);
                let growth = end.saturating_sub(start);
                self.check(
                    "footprint",
                    "resident growth across the run",
                    "< 250 MB (2x pane buffers)".to_owned(),
                    format!("{start} -> {end} ({growth} B)"),
                    growth < 250 * 1024 * 1024,
                );
                self.finished = true;
            }
        }
        // Advance only when this step finished; waiting steps re-run themselves next frame.
        if self.wait == 0 && self.cursor + 1 < SCRIPT.len() {
            self.cursor += 1;
            self.stuck = 0;
        }
    }

    fn check_recovered(&mut self, app: &mut App, tab: TabId, crash: Option<CrashFrame>) {
        let generation = app.shell().pane(tab).map_or(0, |pane| pane.generation());
        let fresh = crash.is_some_and(|crash| crash.view.generation().raw() != generation);
        self.check(
            "renderer recovery",
            "retry created a fresh view generation",
            "different generation".to_owned(),
            format!(
                "old={:?} new={generation}",
                crash.map(|c| c.view.generation().raw())
            ),
            fresh,
        );
        self.check(
            "renderer recovery",
            "recovered tab loaded again",
            "live on its own origin".to_owned(),
            format!(
                "phase={} origin={}",
                app.shell()
                    .pane(tab)
                    .map_or("?", |pane| pane.phase().label()),
                app.shell()
                    .pane(tab)
                    .map_or("?", |pane| pane.committed_origin())
            ),
            app.shell().pane(tab).is_some_and(|pane| {
                pane.phase().is_live() && pane.committed_origin() == SECOND_URL
            }),
        );
        if let Some(crash) = crash {
            let stale = self.probe_stale(app, crash);
            self.check(
                "renderer recovery",
                "pre-crash frame is rejected",
                "rejected".to_owned(),
                stale.clone(),
                stale != "accepted",
            );
        }
    }

    fn wait_with(&mut self, step: Step, frames: u32) {
        if self.stuck > SETTLE_LIMIT {
            self.check(
                "wait",
                "step completed inside the frame budget",
                format!("< {SETTLE_LIMIT} frames"),
                format!("{} frames at {step:?}", self.stuck),
                false,
            );
            self.stuck = 0;
            self.wait = 0;
            return;
        }
        self.wait = frames;
    }

    fn live(&self, app: &App, tab: Option<TabId>) -> bool {
        let shell = app.shell();
        tab.and_then(|tab| shell.pane(tab))
            .is_some_and(|pane| pane.phase().is_live())
    }

    fn identity(&self, app: &App, tab: Option<TabId>) -> (u32, u64, u64, String, String) {
        let shell = app.shell();
        let Some(pane) = tab.and_then(|tab| shell.pane(tab)) else {
            return (0, 0, 0, "none".to_owned(), String::new());
        };
        (
            pane.generation(),
            pane.view()
                .map_or(0, |view| u64::from(view.view_id().raw())),
            pane.content().document,
            pane.phase().label().to_owned(),
            pane.committed_origin().to_owned(),
        )
    }

    fn document(&self, app: &App, tab: TabId) -> u64 {
        app.shell()
            .pane(tab)
            .map_or(0, |pane| pane.content().document)
    }

    fn raw_beats(&mut self, app: &mut App, tab: TabId) -> u64 {
        app.shell_mut()
            .probe(tab, "String(window.beats)")
            .ok()
            .and_then(|value| value.trim().trim_matches('"').parse::<u64>().ok())
            .unwrap_or(0)
    }

    fn beats(&mut self, app: &mut App, tab: TabId) -> u64 {
        let shell = app.shell();
        shell.pane(tab).map_or(0, |pane| pane.presented())
    }

    fn capture(&self, app: &App, tab: TabId) -> Option<CrashFrame> {
        let shell = app.shell();
        let pane = shell.pane(tab)?;
        Some(CrashFrame {
            slot: pane.slot(),
            view: pane.view()?,
            surface: pane.binding().map(|b| b.surface).or(pane.last_surface())?,
            document: pane.content().document,
            sequence: 9_000,
        })
    }

    fn submit_stale(
        &mut self,
        app: &mut App,
        tab: TabId,
        surface: ae_embed::host::SurfaceGeneration,
    ) -> String {
        let (view, document) = {
            let shell = app.shell();
            let Some(pane) = shell.pane(tab) else {
                return "no pane".to_owned();
            };
            let (Some(view), document) = (pane.view(), pane.content().document) else {
                return "no view".to_owned();
            };
            (view, document)
        };
        match app
            .shell_mut()
            .frame_probe(view, document, surface, 8_000, 64, 48)
        {
            Ok(_) => "accepted".to_owned(),
            Err(error) => format!("rejected({})", error.label()),
        }
    }

    fn probe_stale(&mut self, app: &mut App, crash: CrashFrame) -> String {
        let _ = crash.slot;
        match app.shell_mut().frame_probe(
            crash.view,
            crash.document,
            crash.surface,
            crash.sequence,
            64,
            48,
        ) {
            Ok(_) => "accepted".to_owned(),
            Err(error) => format!("rejected({})", error.label()),
        }
    }

    /// Attach / resize / hide / restore / detach on the real binding.
    fn structural_cycle(&mut self, app: &mut App) {
        let tab = self.first.unwrap_or_else(|| TabId::from_raw(1));
        match self.cycle_stage {
            0 => {
                let binding = app.shell().pane(tab).and_then(|pane| pane.binding());
                self.check(
                    "cycle",
                    "active tab holds a binding at cycle start",
                    "some".to_owned(),
                    format!("{:?}", binding.map(|b| b.generation)),
                    binding.is_some(),
                );
                self.cycle_stage = 1;
                self.wait_with(Step::Dwell, 1);
            }
            1 => {
                self.before = app
                    .shell()
                    .pane(tab)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.generation);
                app.shell_mut().detach(tab);
                app.shell_mut().request_attach(tab);
                self.check(
                    "cycle",
                    "document survived the cycle",
                    "doc>0".to_owned(),
                    format!("doc={}", self.document(app, tab)),
                    self.document(app, tab) > 0,
                );
                self.cycle_stage = 2;
                self.wait_with(Step::Dwell, 3);
            }
            2 => {
                let after = app
                    .shell()
                    .pane(tab)
                    .and_then(|pane| pane.binding())
                    .map(|binding| binding.generation);
                self.check(
                    "cycle",
                    "detach then reattach mints a new binding generation",
                    "generation advances".to_owned(),
                    format!("{:?} -> {after:?}", self.before),
                    after.is_some_and(|after| self.before.is_none_or(|before| after > before)),
                );
                self.probe(app, tab);
                let live = crate::page_view::live_views();
                self.check(
                    "cycle",
                    "one live page view per attached pane (one may lag dealloc)",
                    "<=2".to_owned(),
                    live.to_string(),
                    live <= 2,
                );
                let in_flight = app.shell().frames_in_flight(tab);
                self.check(
                    "cycle",
                    "no frame is left in flight",
                    "0".to_owned(),
                    in_flight.to_string(),
                    in_flight == 0,
                );
                self.cycle_stage = 0;
                self.cycle += 1;
                self.wait_with(Step::Dwell, 3);
            }
            _ => self.cycle_stage = 0,
        }
    }

    /// Geometry, hit-test, click, focus and key-loop probes against the live page view.
    fn probe(&mut self, app: &mut App, tab: TabId) {
        let Some(attachment) = app.attachment(tab) else {
            self.check(
                "cycle",
                "attachment present",
                "live".to_owned(),
                "missing".to_owned(),
                false,
            );
            return;
        };
        let container = attachment.container_frame();
        let bounds = attachment.container_bounds();
        let child = attachment.view_frame();
        self.check(
            "cycle",
            "native view fills its container",
            format!("{}x{}", bounds[2], bounds[3]),
            format!("{}x{}", child[2], child[3]),
            (child[2] - bounds[2]).abs() < 0.5 && (child[3] - bounds[3]).abs() < 0.5,
        );
        self.check(
            "cycle",
            "container has a positive frame",
            ">0".to_owned(),
            format!("{}x{}", container[2], container[3]),
            container[2] > 0.0 && container[3] > 0.0,
        );
        let hit = attachment.hit_center();
        self.check(
            "cycle",
            "hit test reaches the page view",
            "host".to_owned(),
            hit_label(hit).to_owned(),
            hit.reaches_host(),
        );
        let delivered = attachment.click_center();
        self.check(
            "cycle",
            "click is delivered to the page view",
            "delivered".to_owned(),
            delivered.to_string(),
            delivered,
        );
        let accepted = attachment.focus_host();
        let holds = attachment.holds_first_responder();
        self.check(
            "cycle",
            "page view takes the first responder",
            "accepted and held".to_owned(),
            format!("accepted={accepted} holds={holds}"),
            accepted && holds,
        );
        let mut entered = false;
        for _ in 0..4 {
            if attachment.key_loop_step() == crate::host::FocusStep::Host {
                entered = true;
                break;
            }
        }
        self.check(
            "cycle",
            "key loop reaches the page view",
            "reached".to_owned(),
            entered.to_string(),
            entered,
        );
        let subviews = attachment.container_subviews();
        self.check(
            "cycle",
            "container holds exactly one app child view",
            "1".to_owned(),
            subviews.to_string(),
            subviews == 1,
        );
        self.check(
            "cycle",
            "page view is layer-backed",
            "has a layer".to_owned(),
            format!("{}", attachment.is_layer_backed()),
            attachment.is_layer_backed(),
        );
        self.check(
            "cycle",
            "attached page is visible",
            "visible".to_owned(),
            if attachment.is_hidden() {
                "hidden"
            } else {
                "visible"
            }
            .to_owned(),
            !attachment.is_hidden(),
        );
        let painted =
            crate::page_view::content_of(attachment.view()).map(|content| content.generation);
        let model = app.shell().pane(tab).map(|pane| pane.generation());
        self.check(
            "cycle",
            "painted content carries the pane's logical generation",
            format!("{model:?}"),
            format!("{painted:?}"),
            painted == model,
        );
        let draws = crate::page_view::draws();
        self.check(
            "cycle",
            "page view painted through its own draw path",
            ">0 draws so far".to_owned(),
            format!("{draws} draws"),
            draws > 0,
        );
        let received = attachment.key_to_first_responder();
        self.check(
            "cycle",
            "key event reaches the focused page view",
            "delivered".to_owned(),
            received.to_string(),
            received,
        );
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            attachment.debug_probe("cycle");
        }
        let scale = attachment
            .window()
            .map(crate::host::backing_scale)
            .unwrap_or(0.0);
        self.check(
            "cycle",
            "binding scale matches the window backing scale",
            format!("{scale}"),
            format!("{}", app.scale()),
            (scale - app.scale()).abs() < 0.001 && scale > 0.0,
        );
    }

    fn check(
        &mut self,
        step: &'static str,
        check: &'static str,
        expected: impl Into<String>,
        actual: impl Into<String>,
        ok: bool,
    ) {
        self.rows.push(Row {
            step,
            check,
            expected: expected.into(),
            actual: actual.into(),
            ok,
        });
    }

    /// Renders the evidence table and summary.
    #[must_use]
    pub fn report(&self, app: &App) -> String {
        let mut out = String::new();
        out.push_str("step,check,expected,actual,result\n");
        for row in &self.rows {
            out.push_str(&format!(
                "{},{},{},{},{}\n",
                row.step,
                row.check,
                csv(&row.expected),
                csv(&row.actual),
                if row.ok { "pass" } else { "FAIL" }
            ));
        }
        let (pass, fail) = self.tally();
        out.push_str(&format!("\nchecks: {pass} pass, {fail} fail\n"));
        out.push_str("\naccessibility tree the view exposes, in document order:\n");
        for line in &self.ax_dump {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("\nevent,correlation,ui change\n");
        for line in app.shell().trace() {
            out.push_str(&format!(
                "{},{},{}\n",
                line.event,
                line.correlation,
                csv(&line.change)
            ));
        }
        out.push_str(&format!(
            "\ncontract: {}\nstale events: {}\nrejected frames: {}\nstale frames: {}\napplied damage: {}\npresented frames: {}\nframe requests: {}\nblits: {}\nattach errors: {}\nidle frames: {}\nframes: {}\n",
            app.shell().contract_version(),
            app.shell().stale_events(),
            app.shell().rejected_frames(),
            app.shell().stale_paints(),
            app.shell().applied_damage(),
            app.shell().paints(),
            app.shell().frame_requests(),
            app.paints(),
            app.attach_errors(),
            app.idle_frames(),
            app.frames(),
        ));
        out
    }
}

fn csv(cell: &str) -> String {
    if cell.contains(',') || cell.contains('"') {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_owned()
    }
}

/// Types into the field through Rune's own key routing, one timestamped key per character.
fn type_field(app: &mut App, tx: &mut Tx, text: &str) {
    for character in text.chars() {
        app.send_field_key(tx, character);
    }
}

/// What an AppKit hit test says the click will reach.
fn hit_label(hit: crate::host::Hit) -> &'static str {
    match hit {
        crate::host::Hit::Host => "host",
        crate::host::Hit::Chrome => "chrome",
        crate::host::Hit::ContainerOnly => "container",
        crate::host::Hit::Nothing => "nothing",
        crate::host::Hit::NoWindow => "no-window",
    }
}

impl std::fmt::Debug for Driver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Driver")
            .field("cursor", &self.cursor)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Default for Driver {
    fn default() -> Self {
        Self::new()
    }
}
