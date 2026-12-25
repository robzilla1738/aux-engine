//! Native macOS browser window ("Aux Engine Preview"): integrated titlebar
//! tabs, vector chrome, light/dark appearance, 2x Retina rendering, shortcuts,
//! find-in-page, zoom, OS clipboard, New Tab Page, and crash/error recovery.
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell`: headed reference browser) and SPEC §1.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ae_appkit::{
    Appearance, ContentPoint, EventDisposition, KeyCode, Modifiers, MouseButton, PumpWake,
    RichEvent, SurfaceView, Visibility, Window, classify_key_code,
};
use ae_base::{NodeSlot, StoragePartitionId};
use ae_compositor::{
    DamageKind, FrameDecision, FramePacer, MotionPreference as CompositorMotion,
    PresentationVisibility,
};
use ae_embed::navigation::{
    ContentFailureKind, NavigationCoordinator, NavigationFailure, NavigationMethod,
    NavigationStage, NavigationToken, NetworkFailureKind, RetryConsent, RetryPlan,
    redact_url_for_trace,
};
use ae_embed::sdk::HostSurface;
use ae_kernel::BrowserKernel;
use ae_raster::Image;
use ae_shell::chrome_icons::draw_rounded_pill;
use ae_shell::clipboard;
use ae_shell::cpu_trace::{
    CpuTraceCollector, DamageRect, DamageReport, FallbackReason, FrameRequest, RenderPath,
    WakeReason, WindowVisibility,
};
use ae_shell::host_page::HostPage;
use ae_shell::live_replay::{
    A11yRecord, BfcacheVerdict, ClickRecord, FocusCause, FocusRecord, FrameStats, IsolationVerdict,
    LiveReplayReport, RssSample, StepVerdict,
};
use ae_shell::trace::{RedactedTextMeta, RedactedUrl, SessionTrace, TraceEvent, TraceIds};
use ae_shell::window_chrome::{
    CHROME_HEIGHT, ChromeHit, ChromeState, ChromeTab, ContextMenuAction, ContextMenuItem,
    ContextMenuState, FindBarState, MotionPreference, OmniboxAction, OmniboxEditState,
    SecurityKind, ThemeMode, about_page_html, address_rect, badge_char_for_url, chrome_html_scaled,
    compute_tab_strip_layout, context_menu_html_scaled, crash_page_html, error_page_html,
    hit_test_state, new_tab_html, paint_chrome_overlays, resolve_omnibox_input,
    scrollbar_offset_for_click, scrollbar_thumb, truncate,
};
use ae_shell::{
    CHILD_OOPIF_HTML, CHILD_OOPIF_RECOVERED_HTML, CHILD_OOPIF_URL, CaretMove, ClickNavigation,
    DiagnosticsSource, InteractionError, InteractiveBrowser, ProcessLauncher, ROOT_PAGE_HTML,
    ROOT_PAGE_URL, SECOND_SITE_HTML, SECOND_SITE_URL, ViewportRenderer, locate_renderer_binary,
};
use ae_shell_headless::net_loader::NetworkPolicy;
use ae_shell_headless::progressive::{
    CriticalDocumentReady, ProgressiveEvent, ProgressiveNavigation, ProgressiveRequest,
    ProgressiveResourceKind, ResourceReadyUpdate,
};
use ae_shell_headless::render::SharedSubresourceCache;

use crate::window_journey::{self, JourneyStep};

const DEFAULT_WIDTH: u32 = 1120;
const DEFAULT_HEIGHT: u32 = 760;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const BUILD_COMMIT: &str = match option_env!("AE_BUILD_COMMIT") {
    Some(commit) => commit,
    None => "preview",
};
const MAX_CLOSED_TABS: usize = 16;
/// Bound on retained host rejections reported at session end.
const MAX_HOST_ERRORS: usize = 8;

/// Initial tab target passed on the CLI or from app launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaunchTarget {
    File(PathBuf),
    Url(String),
    NewTab,
}

/// Configuration for [`run`].
#[derive(Debug, Clone, Default)]
pub(crate) struct WindowLaunchConfig {
    pub(crate) targets: Vec<LaunchTarget>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) theme: Option<ThemeMode>,
    pub(crate) script: Option<PathBuf>,
    /// Keeps the pages' databases across restarts; absent means this run only.
    pub(crate) profile_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct ClosedTab {
    url: String,
    base_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
struct CachedPageMeta {
    zoom_percent: u32,
    width: u32,
    page_height: u32,
    dpr_bits: u64,
    scroll: (i32, i32),
    content_height: f64,
    has_active_animations: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProgressivePhase {
    CriticalPending,
    SubresourcesPending,
    Settled,
}

struct TabProgressiveState {
    nav: ProgressiveNavigation,
    token: NavigationToken,
    requested_url: String,
    method: NavigationMethod,
    phase: ProgressivePhase,
    started: Instant,
    last_spinner_tick: Instant,
    late_pending_urls: Vec<String>,
}

impl TabProgressiveState {
    fn new(
        nav: ProgressiveNavigation,
        token: NavigationToken,
        requested_url: String,
        method: NavigationMethod,
    ) -> Self {
        let now = Instant::now();
        Self {
            nav,
            token,
            requested_url,
            method,
            phase: ProgressivePhase::CriticalPending,
            started: now,
            last_spinner_tick: now,
            late_pending_urls: Vec::new(),
        }
    }

    fn has_active_work(&self, cache: &SharedSubresourceCache) -> bool {
        if self.nav.is_cancelled() {
            return false;
        }
        match self.phase {
            ProgressivePhase::CriticalPending | ProgressivePhase::SubresourcesPending => true,
            ProgressivePhase::Settled => self
                .late_pending_urls
                .iter()
                .any(|url| !cache.contains(url)),
        }
    }

    fn enqueue_late_misses(&mut self, misses: &[String], cache: &SharedSubresourceCache) {
        let fresh: Vec<String> = misses
            .iter()
            .filter(|url| {
                !cache.contains(url) && !self.late_pending_urls.iter().any(|seen| seen == *url)
            })
            .cloned()
            .collect();
        if fresh.is_empty() {
            return;
        }
        let accepted = self
            .nav
            .enqueue_missing(ProgressiveResourceKind::Other, &fresh);
        self.late_pending_urls.extend(accepted);
    }

    fn note_urls_ready(&mut self, resolved_urls: &[String]) {
        if self.late_pending_urls.is_empty() {
            return;
        }
        self.late_pending_urls
            .retain(|url| !resolved_urls.iter().any(|ready| ready == url));
    }
}

#[derive(Debug)]
struct TabScheduleState {
    pending_damage: Option<FrameRequest>,
    dirty_while_hidden: bool,
    settled_anim_frames: u8,
    noop_tick_streak: u8,
    post_commit_settle_ticks: u8,
    last_tick_mutated: bool,
    last_tick_at: Instant,
    last_input_at: Instant,
    had_rendered_frame: bool,
    page_generation: u64,
    pacer_origin: Instant,
    pacer: Option<FramePacer>,
}

impl TabScheduleState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            pending_damage: None,
            dirty_while_hidden: false,
            settled_anim_frames: 0,
            noop_tick_streak: 0,
            post_commit_settle_ticks: 0,
            last_tick_mutated: false,
            last_tick_at: now,
            last_input_at: now,
            had_rendered_frame: false,
            page_generation: 0,
            pacer_origin: now,
            pacer: FramePacer::new(0, 60, 2).ok(),
        }
    }

    fn pacer_now_ns(&self) -> u64 {
        u64::try_from(self.pacer_origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn note_activity(&mut self) {
        self.settled_anim_frames = 0;
        self.noop_tick_streak = 0;
        self.post_commit_settle_ticks = 0;
        self.last_input_at = Instant::now();
    }

    fn reset_for_navigation(&mut self) {
        let now = Instant::now();
        self.pending_damage = None;
        self.dirty_while_hidden = false;
        self.settled_anim_frames = 0;
        self.noop_tick_streak = 0;
        self.post_commit_settle_ticks = 0;
        self.last_tick_mutated = false;
        self.last_tick_at = now;
        self.last_input_at = now;
        self.had_rendered_frame = false;
        self.page_generation = self.page_generation.wrapping_add(1);
        self.pacer_origin = now;
        self.pacer = FramePacer::new(0, 60, 2).ok();
    }

    fn noop_backoff(&self) -> Duration {
        let shift = u32::from(self.noop_tick_streak.min(4));
        Duration::from_millis((16_u64 << shift).min(250))
    }
}

#[allow(clippy::struct_excessive_bools)]
struct Tab {
    /// Stable monotonic tab identifier (`aux-engine/trace@1` `tab_id`).
    id: u64,
    browser: InteractiveBrowser,
    /// The tab's whole page lifecycle, in `ae_embed::host` terms: view handle,
    /// surface generation, frame leases, and input delivery.
    page: HostPage,
    /// Layer generation installed for this tab. The page's own handle can go
    /// stale (a view replacement), so the layer is keyed off this instead.
    installed_surface: Option<ae_embed::host::SurfaceGeneration>,
    /// Per-tab single-winner navigation coordinator (history preservation,
    /// typed failures, and non-idempotent POST retry protection).
    nav: NavigationCoordinator,
    url: String,
    /// Original URL requested when showing an error/crash page (`Reload` target).
    pending_reload_url: Option<String>,
    /// Active or most recent fetch request identifier for trace correlation.
    last_request_id: Option<u64>,
    /// Off-thread progressive HTTP(S) navigation & background subresource handle
    /// (auto-cancels on drop, Stop, Escape, Back/Forward, or tab close).
    progressive: Option<TabProgressiveState>,
    /// Per-tab loading progress `[0.0, 1.0]`, independent across tabs.
    loading_progress: Option<f64>,
    base_dir: Option<PathBuf>,
    /// Whether the tab's initial `about:newtab` document is only a loading
    /// placeholder that should be replaced on first real commit (CLI URL launch
    /// or `target="_blank"` new tabs) so Back never lands on `about:newtab`.
    replace_placeholder_history: bool,
    loading: bool,
    crashed: bool,
    unresponsive: bool,
    zoom_percent: u32,
    cached_page: Option<CachedPageMeta>,
    /// Per-document time origin (`0 ms` when the current document committed),
    /// matching WHATWG HTML §8.1.4.2 so `tick(now_ms)` never fires long
    /// `setTimeout` timers prematurely based on total window uptime.
    nav_started: Instant,
    subresource_cache: SharedSubresourceCache,
    viewport_renderer: ViewportRenderer,
    schedule: TabScheduleState,
}

impl Tab {
    fn new(
        id: u64,
        mut browser: InteractiveBrowser,
        page: HostPage,
        url: String,
        base_dir: Option<PathBuf>,
        initial_failure: Option<NavigationFailure>,
    ) -> Self {
        let mut nav = NavigationCoordinator::new(id);
        let subresource_cache = SharedSubresourceCache::new();
        browser.set_subresource_cache(subresource_cache.clone());
        let mut last_request_id = None;
        let pending_reload_url = if let Some(failure) = initial_failure {
            if let Ok(token) = nav.begin(&url, NavigationMethod::Get) {
                last_request_id = Some(token.request_id);
                let _ = nav.fail(token, failure);
            }
            Some(url.clone())
        } else {
            if let Ok(token) = nav.begin(&url, NavigationMethod::Get) {
                last_request_id = Some(token.request_id);
                let _ = nav.commit(token, &url, 200, NavigationMethod::Get);
            }
            None
        };
        Self {
            id,
            browser,
            page,
            installed_surface: None,
            nav,
            url,
            pending_reload_url,
            last_request_id,
            progressive: None,
            loading_progress: None,
            base_dir,
            replace_placeholder_history: false,
            loading: false,
            crashed: false,
            unresponsive: false,
            zoom_percent: 100,
            cached_page: None,
            nav_started: Instant::now(),
            subresource_cache,
            viewport_renderer: ViewportRenderer::new(),
            schedule: TabScheduleState::new(),
        }
    }

    fn new_progressive_http(
        id: u64,
        mut browser: InteractiveBrowser,
        page: HostPage,
        url: String,
    ) -> Self {
        let mut nav = NavigationCoordinator::new(id);
        let subresource_cache = SharedSubresourceCache::new();
        browser.set_subresource_cache(subresource_cache.clone());
        let (progressive, last_request_id, loading, loading_progress) =
            if let Ok(token) = nav.begin(&url, NavigationMethod::Get) {
                let handle = ProgressiveNavigation::start_with_wake(
                    token,
                    ProgressiveRequest::Get { url: url.clone() },
                    subresource_cache.clone(),
                    NetworkPolicy::default(),
                    None,
                );
                (
                    Some(TabProgressiveState::new(
                        handle,
                        token,
                        url.clone(),
                        NavigationMethod::Get,
                    )),
                    Some(token.request_id),
                    true,
                    Some(0.24),
                )
            } else {
                (None, None, false, None)
            };
        Self {
            id,
            browser,
            page,
            installed_surface: None,
            nav,
            url,
            pending_reload_url: None,
            last_request_id,
            progressive,
            loading_progress,
            base_dir: None,
            replace_placeholder_history: true,
            loading,
            crashed: false,
            unresponsive: false,
            zoom_percent: 100,
            cached_page: None,
            nav_started: Instant::now(),
            subresource_cache,
            viewport_renderer: ViewportRenderer::new(),
            schedule: TabScheduleState::new(),
        }
    }

    fn has_active_progressive_work(&self) -> bool {
        self.progressive
            .as_ref()
            .is_some_and(|prog| prog.has_active_work(&self.subresource_cache))
    }

    fn trace_ids(&self) -> TraceIds {
        let nav_gen = self.nav.navigation_generation();
        TraceIds {
            tab_id: Some(self.id),
            document_id: self
                .nav
                .committed_document_id()
                .or_else(|| Some(self.browser.history().current().document_id)),
            navigation_generation: (nav_gen > 0).then_some(nav_gen),
            request_id: self.last_request_id,
            input_event_id: None,
            presented_frame_id: None,
        }
    }

    fn cancel_pending_nav(&mut self, reason: &str) -> Option<(NavigationToken, String)> {
        let cancelled = self.progressive.take().and_then(|prog| {
            (prog.phase == ProgressivePhase::CriticalPending)
                .then_some((prog.token, prog.requested_url))
        });
        self.nav.cancel_active(reason);
        self.loading = false;
        self.loading_progress = None;
        cancelled
    }
    fn title(&self) -> String {
        if self.crashed {
            return "Tab Crashed".to_owned();
        }
        let from_document = self
            .browser
            .with_root_document(document_title)
            .ok()
            .flatten()
            .map(|t| t.trim().to_owned())
            .filter(|title| !title.is_empty());
        if let Some(title) = from_document {
            return title;
        }
        if self.url == "about:newtab" {
            return "New Tab".to_owned();
        }
        if self.url == "about:aux" {
            return "About Aux Engine".to_owned();
        }
        let trimmed = self.url.trim_end_matches('/');
        trimmed
            .rsplit('/')
            .next()
            .filter(|segment| !segment.is_empty() && *segment != "about:blank")
            .unwrap_or("New Tab")
            .to_owned()
    }

    fn script_errors(&self) -> usize {
        self.browser.script_errors().len()
    }

    fn invalidate_cache(&mut self) {
        self.cached_page = None;
    }

    /// Invalidates the active page metadata after a viewport scroll so
    /// `ViewportRenderer` re-blits or re-renders at the new scroll offset.
    fn invalidate_for_scroll(&mut self) {
        self.cached_page = None;
    }

    /// Resets per-document render caches and time origin on a navigation commit.
    fn reset_for_navigation(&mut self) {
        self.invalidate_cache();
        self.viewport_renderer.invalidate();
        self.nav_started = Instant::now();
        self.schedule.reset_for_navigation();
    }
}

/// One click as the page path saw it (live-replay instrumentation).
#[derive(Debug, Clone)]
struct ClickProbe {
    page_point: (f64, f64),
    hit_tag: Option<String>,
    hit_id: Option<String>,
    frame_id: ae_base::FrameId,
    bounds: Option<ae_shell::A11yBounds>,
    focus_id: Option<String>,
}

/// One focus stop as the page path saw it (live-replay instrumentation).
#[derive(Debug, Clone)]
struct FocusProbe {
    element: Option<String>,
    frame_id: ae_base::FrameId,
}

/// Live-replay instrumentation carried by a [`Session`].
///
/// `None` for the plain `window` command, so the browser path pays one
/// `Option` check per present and nothing else.
#[derive(Debug, Default)]
struct Probe {
    /// Uploaded present duration of every present, in microseconds.
    frames_us: std::cell::RefCell<Vec<u64>>,
    /// Presents that reached the window (a non-zero upload).
    frames_uploaded: std::cell::Cell<u64>,
    /// Raw `locationInWindow` of the last handled mouse-down. `AppKit` may
    /// round a synthesized location through screen coordinates; the caller
    /// calibrates its posted points against this and reports the offset.
    last_content_point: std::cell::Cell<Option<(f64, f64)>>,
    last_click: std::cell::RefCell<Option<ClickProbe>>,
    last_focus: std::cell::RefCell<Option<FocusProbe>>,
}

/// Per-run counters and status, shared with the receipt.
#[derive(Debug, Default)]
struct Counters {
    refused_chars: u64,
    navigations: u64,
    navigations_stopped: u64,
    navigation_failures: Vec<String>,
    journey_steps: u64,
    journey_log: Vec<String>,
    /// Surface lifecycle counts. Every bind has a detach; a leak shows as a
    /// positive difference at session end.
    surfaces_attached: u64,
    surfaces_reattached: u64,
    surfaces_suspended: u64,
    surfaces_detached: u64,
    /// Frames the host accepted, presented, and refused as stale.
    frames_submitted: u64,
    frames_presented: u64,
    frames_stale: u64,
    /// Frames refused because the child that produced them died.
    frames_rejected: u64,
    /// Child deaths observed by the host.
    child_deaths: u64,
    /// Settled child requests that failed.
    requests_failed: u64,
    frames_coalesced: u64,
    /// Host rejections turned into values instead of panics.
    host_errors: u64,
    /// Input events delivered through the host contract.
    inputs_delivered: u64,
    pointer_captures: u64,
    /// Views revoked by tab close / tab replace.
    views_closed: u64,
    views_replaced: u64,
}

#[derive(Debug, Clone, Copy)]
struct TabDrag {
    index: usize,
    start_x: f64,
    moved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PagePointerState {
    #[default]
    Idle,
    Pressed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InputFocus {
    #[default]
    Page,
    Omnibox,
    FindBar,
}

#[derive(Debug, Clone)]
struct CachedChrome {
    state: ChromeState,
    dpr_bits: u64,
    generation: u64,
    image: Rc<Image>,
}

type ScrollbarCacheKey = (u32, u32, u32, u64, u64, u64, ThemeMode);

#[derive(Debug, Clone)]
struct CachedScrollbar {
    key: ScrollbarCacheKey,
    rect: Option<(u32, u32, u32, u32)>,
    pill: Option<Image>,
}

/// Persistent native macOS opaque BGRA8 window buffer that patches only
/// dirty page rectangles, caches the overlay scrollbar pill, and skips
/// redundant `Core Animation` uploads when zero window pixels changed.
#[derive(Debug, Default)]
struct PresentBuffer {
    width: u32,
    height: u32,
    chrome_height: u32,
    bgra: Vec<u8>,
    patch_scratch: Vec<u8>,
    patch_union: Option<(u32, u32, u32, u32)>,
    surface_valid: bool,
    last_chrome_gen: u64,
    last_page_gen: u64,
    last_tab: usize,
    last_scroll: (i32, i32),
    had_context_menu: bool,
    scrollbar: Option<CachedScrollbar>,
    scrollbar_drawn_rect: Option<(u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentOutcome {
    Unchanged,
    Full,
    Patch((u32, u32, u32, u32)),
}

#[derive(Debug, Default)]
struct FindMatches {
    hits: Vec<(NodeSlot, u32, u32)>,
    current: usize,
}

#[allow(clippy::struct_excessive_bools)]
struct Session {
    tabs: Vec<Tab>,
    closed_tabs: Vec<ClosedTab>,
    active: usize,
    tab_scroll: usize,
    hovered: Option<ChromeHit>,
    dragging_tab: Option<TabDrag>,
    page_pointer: PagePointerState,
    hovered_page_link: Option<String>,
    launcher: ProcessLauncher,
    kernel: Arc<Mutex<BrowserKernel>>,
    width: u32,
    height: u32,
    dpr: f64,
    theme: ThemeMode,
    theme_locked: bool,
    motion: MotionPreference,
    context_menu: Option<ContextMenuState>,
    focus: InputFocus,
    omnibox: OmniboxEditState,
    find_open: bool,
    find_edit: OmniboxEditState,
    find_matches: FindMatches,
    status: String,
    spinner_phase: f32,
    counters: Counters,
    /// Present once even while the window reports itself occluded.
    force_hidden_present: bool,
    cached_chrome: Option<CachedChrome>,
    chrome_generation: u64,
    chrome_renderer: ViewportRenderer,
    present_buffer: PresentBuffer,
    content_height: Cell<f64>,
    animated: Cell<bool>,
    last_anim_present: Instant,
    last_page_render_ms: u64,
    last_window_title: String,
    visibility: WindowVisibility,
    scheduled_wake_reason: WakeReason,
    cpu_trace: Option<CpuTraceCollector>,
    trace: Option<SessionTrace>,
    next_tab_id: u64,
    next_input_event_id: u64,
    last_input_event_id: Option<u64>,
    next_presented_frame_id: u64,
    /// Set by `Cmd+Q` / closing last tab.
    should_close: bool,
    /// Host rejections, newest last, bounded.
    host_errors: Vec<String>,
    /// Layer count and stale-frame count sampled at teardown.
    surface_counters: Option<(usize, u64)>,
    /// Live-replay instrumentation, present only in `replay --window`.
    probe: Option<Probe>,
}

impl Session {
    /// Polls every tab for a dead child and handles each death once.
    ///
    /// A death is observed here, not invented: the cached frame for the dead
    /// document is refused (and traced) before the crash page replaces it, so a
    /// frame stamped for a dead child never reaches the compositor silently.
    fn poll_child_deaths(&mut self, window: &mut Window) {
        let tab_count = self.tabs.len();
        for idx in 0..tab_count {
            let (pids, root, url, crashed) = match self.tabs.get_mut(idx) {
                Some(tab) => (
                    tab.browser.poll_child_deaths().unwrap_or_default(),
                    tab.browser.root_frame(),
                    tab.url.clone(),
                    tab.crashed,
                ),
                None => continue,
            };
            if pids.is_empty() {
                continue;
            }
            let Some(tab) = self.tabs.get(idx) else {
                continue;
            };
            let stale = tab.browser.stale_child_frame(root);
            let ids = tab.trace_ids();
            let dead = tab.browser.frame_child_is_dead(root);
            if let Some(reason) = stale {
                self.counters.frames_rejected = self.counters.frames_rejected.saturating_add(1);
                self.record_trace(
                    ids,
                    &TraceEvent::FrameRejected {
                        frame: 0,
                        why_stale: reason,
                    },
                );
            }
            if !dead || crashed {
                continue;
            }
            self.counters.child_deaths = self.counters.child_deaths.saturating_add(1);
            let detail = pids.first().map_or_else(
                || "renderer died".to_owned(),
                |pid| format!("renderer pid {pid} died"),
            );
            let failure = NavigationFailure::Paint {
                url: url.clone(),
                detail,
            };
            let _ = window;
            self.recover_into_crash_page_in_tab(idx, &url, &failure);
        }
    }

    /// Drains settled child requests and applies their answers.
    ///
    /// A settled frame-bearing command already recorded its frame on the tab's
    /// browser, so this only invalidates the cache to make the next present
    /// show it; failures are counted and surfaced once.
    fn apply_request_outcomes(&mut self, window: &mut Window) -> bool {
        let mut any_present = false;
        let tab_count = self.tabs.len();
        for idx in 0..tab_count {
            let Some(tab) = self.tabs.get_mut(idx) else {
                continue;
            };
            let outcomes = tab.browser.poll_requests(Instant::now());
            let unresponsive = tab.browser.has_unresponsive_frame();
            let responsiveness_changed = unresponsive != tab.unresponsive;
            if responsiveness_changed {
                tab.unresponsive = unresponsive;
                any_present = true;
                if idx == self.active {
                    if unresponsive {
                        "Page unresponsive — click Stop to interrupt".clone_into(&mut self.status);
                    } else if self.status.starts_with("Page unresponsive") {
                        self.status.clear();
                    }
                }
            }
            if outcomes.is_empty() {
                continue;
            }
            let mut present = false;
            for outcome in outcomes {
                match outcome.result {
                    Ok(ref applied) => {
                        present |= matches!(
                            applied,
                            ae_kernel::Outcome::Load(_)
                                | ae_kernel::Outcome::Scroll(_)
                                | ae_kernel::Outcome::Input(_)
                                | ae_kernel::Outcome::Eval(_)
                        );
                    }
                    Err(ref problem) => {
                        self.counters.requests_failed =
                            self.counters.requests_failed.saturating_add(1);
                        let label =
                            format!("{} frame {}", outcome.kind.label(), outcome.frame.raw());
                        self.record_host_error_msg(&format!("{label}: {problem}"));
                    }
                }
            }
            if present {
                any_present = true;
                self.force_hidden_present = true;
                self.tabs[idx].invalidate_cache();
                self.tabs[idx].schedule.dirty_while_hidden = true;
                let _ = window;
            }
        }
        any_present
    }

    fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        id
    }

    fn alloc_input_event_id(&mut self) -> u64 {
        let id = self.next_input_event_id;
        self.next_input_event_id = self.next_input_event_id.saturating_add(1);
        self.last_input_event_id = Some(id);
        id
    }

    fn alloc_presented_frame_id(&mut self) -> u64 {
        let id = self.next_presented_frame_id;
        self.next_presented_frame_id = self.next_presented_frame_id.saturating_add(1);
        id
    }

    fn active_trace_ids(&self) -> TraceIds {
        let mut ids = self.active().trace_ids();
        ids.input_event_id = self.last_input_event_id;
        ids
    }

    fn record_trace(&mut self, ids: TraceIds, event: &TraceEvent) {
        if let Some(trace) = self.trace.as_mut() {
            trace.record(ids, event);
        }
    }

    fn chrome_height_pts(&self) -> f64 {
        if self.find_open {
            CHROME_HEIGHT + ae_shell::window_chrome::FIND_BAR_HEIGHT
        } else {
            CHROME_HEIGHT
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn chrome_height_px_pts(&self) -> u32 {
        self.chrome_height_pts().round() as u32
    }

    fn page_height_pts(&self) -> u32 {
        self.height
            .saturating_sub(self.chrome_height_px_pts())
            .max(1)
    }

    fn chrome_state(&self) -> ChromeState {
        let active_tab = self.active();
        let editing = self.focus == InputFocus::Omnibox;
        let display_address = if editing {
            self.omnibox.text.clone()
        } else if active_tab.url == "about:newtab" {
            String::new()
        } else {
            active_tab.url.clone()
        };
        let active_match = if self.find_matches.hits.is_empty() {
            0
        } else {
            self.find_matches.current + 1
        };
        ChromeState {
            width: f64::from(self.width),
            tabs: self
                .tabs
                .iter()
                .map(|tab| ChromeTab {
                    title: truncate(&tab.title(), 44),
                    has_error: tab.script_errors() > 0,
                    loading: tab.loading,
                    crashed: tab.crashed,
                    unresponsive: tab.unresponsive,
                    badge_char: badge_char_for_url(&tab.url),
                })
                .collect(),
            active: self.active,
            tab_scroll: self.tab_scroll,
            hovered: self.hovered,
            address: display_address,
            editing,
            caret: self.omnibox.caret,
            selection: self.omnibox.selection_range(),
            security: SecurityKind::from_url(&active_tab.url),
            status: self.status.clone(),
            can_go_back: active_tab.browser.history().can_go_back(),
            can_go_forward: active_tab.browser.history().can_go_forward(),
            loading_progress: active_tab.loading_progress,
            spinner_phase: self.spinner_phase,
            zoom_percent: active_tab.zoom_percent,
            theme: self.theme,
            motion: self.motion,
            find: FindBarState {
                open: self.find_open,
                focused: self.focus == InputFocus::FindBar,
                query: self.find_edit.text.clone(),
                active_match,
                total_matches: self.find_matches.hits.len(),
            },
        }
    }

    /// Presents the child's frame for the committed document and binding.
    ///
    /// Returns `None` when there is no child frame that answers them yet, which
    /// is the only case the shadow raster covers: the isolated path is what the
    /// window shows as soon as it exists.
    #[allow(clippy::too_many_lines)]
    fn try_present_child(
        &mut self,
        page_h_pts: u32,
        chrome: &Image,
        chrome_gen: u64,
        context_overlay: Option<&(u32, u32, Image)>,
    ) -> Result<Option<(PresentOutcome, CachedPageMeta)>, String> {
        let width = self.width;
        let zoom_percent = self.active().zoom_percent;
        let zoom = f64::from(zoom_percent) / 100.0;
        let dpr = self.dpr;
        let target_w = scale_u32(width, dpr);
        let target_page_h = scale_u32(page_h_pts, dpr);
        let document = self.active().page.committed_document().unwrap_or_default();
        let generation = self
            .active()
            .page
            .surface_generation()
            .map_or(0, ae_embed::host::SurfaceGeneration::raw);
        let root = self.active().browser.root_frame();
        let scroll = self
            .active_mut()
            .browser
            .frame_scroll(root)
            .unwrap_or((0, 0));
        {
            let browser = &mut self.active_mut().browser;
            browser.set_presentation_target(document, generation);
            if browser
                .child_frame(root, document, generation, scroll)
                .is_none()
            {
                let _ = browser.request_child_frame(root);
            }
        }
        let Some(slot) = self
            .active()
            .browser
            .child_frame(root, document, generation, scroll)
        else {
            if std::env::var_os("AUX_ASYNC_DEBUG").is_some() {
                let cached = self
                    .active()
                    .browser
                    .child_frame(root, 0, 0, scroll)
                    .is_some();
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr(),
                    format!(
                        "CHILD-MISS doc={document} gen={generation} scroll={scroll:?} pending={} cached_at_0={cached}\n",
                        self.active().browser.pending_requests()
                    )
                    .as_bytes(),
                );
            }
            self.active_mut().browser.note_shadow_present();
            return Ok(None);
        };
        let page = if slot.width == target_w && slot.height == target_page_h {
            Image::new(slot.width, slot.height, slot.pixels.clone())
                .map_err(|error| error.to_string())?
        } else {
            // Child rasters are CSS-pixel sized; scale to the composited target.
            let pixels = scale_rgba_nearest(
                &slot.pixels,
                slot.width,
                slot.height,
                target_w,
                target_page_h,
            );
            Image::new(target_w, target_page_h, pixels).map_err(|error| error.to_string())?
        };
        let cached = self.active().cached_page;
        let content_height = cached.map_or(f64::from(page_h_pts), |meta| meta.content_height);
        let has_active_animations = cached.is_some_and(|meta| meta.has_active_animations);
        let active_tab = self.active;
        let report = DamageReport {
            path: RenderPath::FullFallback(FallbackReason::UncertainDependency),
            ..DamageReport::default()
        };
        let theme = self.theme;
        let (page_gen, force_upload) = {
            let tab = self.active_mut();
            tab.schedule.had_rendered_frame = true;
            tab.schedule.page_generation = tab.schedule.page_generation.wrapping_add(1);
            tab.browser.note_child_frame_consumed();
            (
                tab.schedule.page_generation,
                tab.schedule.dirty_while_hidden,
            )
        };
        let outcome = self.present_buffer.update(
            PresentFrameInput {
                active_tab,
                chrome_gen,
                page_gen,
                chrome,
                page: &page,
                target_w,
                target_page_h,
                page_h_pts,
                content_height_pts: content_height * zoom,
                scroll_px: scroll,
                scroll_y_pts: f64::from(scroll.1) * zoom,
                dpr,
                theme,
                damage_path: report.path,
                dirty_rects: &report.dirty_rects,
                context_overlay,
            },
            force_upload,
        )?;
        let meta = CachedPageMeta {
            zoom_percent,
            width,
            page_height: page_h_pts,
            dpr_bits: dpr.to_bits(),
            scroll,
            content_height,
            has_active_animations,
        };
        Ok(Some((outcome, meta)))
    }

    #[allow(clippy::too_many_lines)]
    fn render_and_update_present(
        &mut self,
        page_h_pts: u32,
        chrome: &Image,
        chrome_gen: u64,
        context_overlay: Option<&(u32, u32, Image)>,
    ) -> Result<(PresentOutcome, CachedPageMeta), String> {
        if let Some(presented) =
            self.try_present_child(page_h_pts, chrome, chrome_gen, context_overlay)?
        {
            return Ok(presented);
        }
        let width = self.width;
        let zoom_percent = self.active().zoom_percent;
        let zoom = f64::from(zoom_percent) / 100.0;
        let dpr = self.dpr;
        let dpr_bits = dpr.to_bits();
        let theme = self.theme;
        let active_tab = self.active;
        let target_w = scale_u32(width, dpr);
        let target_page_h = scale_u32(page_h_pts, dpr);

        let Session {
            tabs,
            present_buffer,
            cpu_trace,
            last_page_render_ms,
            ..
        } = self;
        let tab = &mut tabs[active_tab];
        let page_was_valid = tab.cached_page.is_some_and(|cached| {
            cached.width == width
                && cached.page_height == page_h_pts
                && cached.zoom_percent == zoom_percent
                && cached.dpr_bits == dpr_bits
        });
        let options = build_page_render_options(tab, width, page_h_pts, dpr);
        let had_prior_frame = tab.schedule.had_rendered_frame;
        let force_upload = tab.schedule.dirty_while_hidden;
        let Tab {
            browser,
            viewport_renderer,
            schedule,
            ..
        } = tab;

        let (outcome, meta) = browser
            .with_root_document(
                |document| -> Result<(PresentOutcome, CachedPageMeta), String> {
                    let borrowed =
                        viewport_renderer.render_document_view_borrowed(document, &options)?;
                    let report = borrowed.damage_report;
                    if !page_was_valid {
                        *last_page_render_ms = report.render_us / 1000;
                        if let Some(trace) = cpu_trace.as_mut() {
                            trace.record_render(report);
                        }
                        let is_noop = report.path == RenderPath::NoOp;
                        let settled = had_prior_frame && is_noop && borrowed.has_active_animations;
                        schedule.settled_anim_frames = if settled {
                            schedule.settled_anim_frames.saturating_add(1)
                        } else {
                            0
                        };
                        schedule.had_rendered_frame = true;
                        schedule.page_generation = schedule.page_generation.wrapping_add(1);
                    }
                    let outcome = present_buffer.update(
                        PresentFrameInput {
                            active_tab,
                            chrome_gen,
                            page_gen: schedule.page_generation,
                            chrome,
                            page: borrowed.image,
                            target_w,
                            target_page_h,
                            page_h_pts,
                            content_height_pts: borrowed.content_height * zoom,
                            scroll_px: borrowed.scroll,
                            scroll_y_pts: f64::from(borrowed.scroll.1) * zoom,
                            dpr,
                            theme,
                            damage_path: report.path,
                            dirty_rects: &report.dirty_rects,
                            context_overlay,
                        },
                        force_upload,
                    )?;
                    let meta = CachedPageMeta {
                        zoom_percent,
                        width,
                        page_height: page_h_pts,
                        dpr_bits,
                        scroll: borrowed.scroll,
                        content_height: borrowed.content_height,
                        has_active_animations: borrowed.has_active_animations,
                    };
                    Ok((outcome, meta))
                },
            )
            .map_err(|error| error.to_string())??;
        tab.cached_page = Some(meta);
        let pending_misses = tab.subresource_cache.drain_pending_misses();
        if !pending_misses.is_empty()
            && let Some(prog) = tab.progressive.as_mut()
            && prog.phase != ProgressivePhase::CriticalPending
        {
            prog.enqueue_late_misses(&pending_misses, &tab.subresource_cache);
        }
        Ok((outcome, meta))
    }

    fn chrome_image(&mut self, state: &ChromeState) -> Result<(Rc<Image>, u64), String> {
        let dpr = self.dpr;
        let dpr_bits = dpr.to_bits();
        if let Some(cached) = &self.cached_chrome
            && cached.dpr_bits == dpr_bits
            && &cached.state == state
        {
            return Ok((Rc::clone(&cached.image), cached.generation));
        }
        let html = chrome_html_scaled(state, dpr);
        let mut img = self
            .chrome_renderer
            .render_static_html_rgba(&html, state.width * dpr, state.total_height() * dpr, true)
            .map_err(|error| format!("chrome render failed: {error}"))?;
        paint_chrome_overlays(&mut img, state, dpr);
        self.chrome_generation = self.chrome_generation.wrapping_add(1);
        let generation = self.chrome_generation;
        let shared = Rc::new(img);
        self.cached_chrome = Some(CachedChrome {
            state: state.clone(),
            dpr_bits,
            generation,
            image: Rc::clone(&shared),
        });
        Ok((shared, generation))
    }

    fn present(&mut self, window: &mut Window) -> Result<(), String> {
        self.sync_tab_pacers();
        self.sync_tab_surfaces(window)?;
        // A hidden window still answers input: the user just acted, so the
        // response is on screen the moment the window is unoccluded.
        let hidden = !self.visibility.should_paint();
        let recent_input =
            self.active().schedule.last_input_at.elapsed() < Duration::from_millis(500);
        if hidden && !self.force_hidden_present && !recent_input {
            self.active_mut().schedule.dirty_while_hidden = true;
            return Ok(());
        }
        let forced = std::mem::take(&mut self.force_hidden_present) || (hidden && recent_input);
        let Some((pacer_submitted, queue_depth)) = self.begin_pacer_present(forced) else {
            return Ok(());
        };
        self.sync_window_title(window);
        let page_h_pts = self.page_height_pts();
        let state = self.chrome_state();
        let (chrome, chrome_gen) = self.chrome_image(&state)?;
        let context_overlay = self.render_context_menu_overlay();
        let (outcome, meta) = match self.render_and_update_present(
            page_h_pts,
            &chrome,
            chrome_gen,
            context_overlay.as_ref(),
        ) {
            Ok(result) => result,
            Err(err) if self.active().pending_reload_url.is_none() => {
                let failed_url = self.active().url.clone();
                let failure = NavigationFailure::Paint {
                    url: failed_url.clone(),
                    detail: err,
                };
                self.show_error_page(&failed_url, &failure);
                self.sync_window_title(window);
                let err_state = self.chrome_state();
                let (err_chrome, err_chrome_gen) = self.chrome_image(&err_state)?;
                self.render_and_update_present(
                    page_h_pts,
                    &err_chrome,
                    err_chrome_gen,
                    context_overlay.as_ref(),
                )?
            }
            Err(err) => return Err(err),
        };
        let root = self.active().browser.root_frame();
        if let Ok(cur_scroll) = self.active_mut().browser.frame_scroll(root)
            && cur_scroll != meta.scroll
        {
            let _ = self
                .active_mut()
                .browser
                .sync_root_scroll(meta.scroll.0, meta.scroll.1);
        }
        let zoom = f64::from(meta.zoom_percent) / 100.0;
        self.content_height.set(meta.content_height * zoom);
        self.animated.set(meta.has_active_animations);

        // Host frame path: submit → layer copy (upload) → release → present. The
        // bytes retire on the release, which happens only once the layer holds
        // its own copy; the presented frame retires on the next present, so
        // in-flight stays bounded and bytes always return to zero.
        let frame = self.submit_host_frame(outcome);
        let present_started = Instant::now();
        let present_res = self.upload_present_outcome(window, outcome);
        if pacer_submitted && let Some(pacer) = self.active_mut().schedule.pacer.as_mut() {
            let _ = pacer.complete_frame();
        }
        let uploaded_px = present_res?;
        self.active_mut().page.release_lease();
        if let Some(frame) = frame {
            match self.active_mut().page.present_frame(frame) {
                Ok(()) => {
                    self.counters.frames_presented =
                        self.counters.frames_presented.saturating_add(1);
                }
                Err(error) => self.record_host_error("frame present", &error),
            }
            // A presented frame owns no bytes: the layer copied them at submit.
            self.active_mut().page.release_lease();
        } else {
            // Nothing to present: retire the held lease so an idle window is
            // clean.
            self.active_mut().page.release_lease();
        }
        let present_us = u64::try_from(present_started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.record_present_telemetry(outcome, uploaded_px, present_us, queue_depth);
        if let Some(probe) = &self.probe {
            probe.frames_us.borrow_mut().push(present_us);
            if uploaded_px > 0 {
                probe
                    .frames_uploaded
                    .set(probe.frames_uploaded.get().saturating_add(1));
            }
        }
        let tab_mut = self.active_mut();
        tab_mut.schedule.dirty_while_hidden = false;
        tab_mut.schedule.pending_damage = None;
        let active_anim = meta.has_active_animations && tab_mut.schedule.settled_anim_frames < 2;
        if let Some(pacer) = tab_mut.schedule.pacer.as_mut() {
            pacer.set_active_animation(active_anim, None);
        }
        Ok(())
    }

    fn record_present_telemetry(
        &mut self,
        outcome: PresentOutcome,
        uploaded_px: u64,
        present_us: u64,
        queue_depth: u64,
    ) {
        if uploaded_px > 0
            && let Some(trace) = &mut self.cpu_trace
        {
            trace.record_present(self.visibility, uploaded_px, present_us, queue_depth);
        }
        let presented_frame_id = if uploaded_px > 0 {
            let frame_id = self.alloc_presented_frame_id();
            let active_tab = self.active_mut();
            if !active_tab.nav.has_first_visible_paint()
                && let Some(doc_id) = active_tab.nav.committed_document_id()
            {
                let _ = active_tab.nav.record_first_visible_paint(doc_id, frame_id);
            }
            Some(frame_id)
        } else {
            None
        };
        if self.trace.is_some() {
            let outcome_label = match outcome {
                PresentOutcome::Unchanged => "unchanged",
                PresentOutcome::Full => "full",
                PresentOutcome::Patch(_) => "patch",
            };
            let mut ids = self.active_trace_ids();
            ids.presented_frame_id = presented_frame_id;
            self.record_trace(
                ids,
                &TraceEvent::FramePresent {
                    outcome: outcome_label,
                    pixels_uploaded: uploaded_px,
                    present_us,
                    visible: self.visibility.should_paint(),
                },
            );
        }
    }

    /// Submits the composed window buffer to the host as one frame.
    ///
    /// The document id and surface generation come from the host, so a frame
    /// produced before a commit or for a superseded binding is refused rather
    /// than shown against the wrong page. Returns the frame to present.
    fn submit_host_frame(&mut self, outcome: PresentOutcome) -> Option<ae_embed::host::FrameId> {
        let (width, height) = (self.present_buffer.width, self.present_buffer.height);
        if width == 0 || height == 0 {
            return None;
        }
        let stride = usize::try_from(width).ok()?.saturating_mul(4);
        let active = self.active;
        let (bytes, damage, replaceable) = match outcome {
            PresentOutcome::Unchanged => return None,
            PresentOutcome::Full => (
                &self.present_buffer.bgra,
                vec![ae_embed::host::DamageRect::new(0, 0, width, height)],
                false,
            ),
            PresentOutcome::Patch((x, y, w, h)) => (
                &self.present_buffer.patch_scratch,
                vec![ae_embed::host::DamageRect::new(
                    x,
                    y,
                    w.min(width.saturating_sub(x)),
                    h.min(height.saturating_sub(y)),
                )],
                true,
            ),
        };
        let submitted = self.tabs.get_mut(active)?.page.submit_frame(
            width,
            height,
            stride,
            bytes,
            &damage,
            replaceable,
        );
        match submitted {
            Ok(frame) => {
                self.counters.frames_submitted = self.counters.frames_submitted.saturating_add(1);
                frame
            }
            Err(error) => {
                if error.is_frame_reject() {
                    self.counters.frames_stale = self.counters.frames_stale.saturating_add(1);
                }
                self.record_host_error("frame submit", &error);
                // A rejected frame still leaves the last presented one valid.
                None
            }
        }
    }

    fn upload_present_outcome(
        &self,
        window: &mut Window,
        outcome: PresentOutcome,
    ) -> Result<u64, String> {
        let generation = self.active().page.surface_generation();
        match outcome {
            PresentOutcome::Unchanged => Ok(0),
            PresentOutcome::Full => {
                let view = SurfaceView::new(self.active().id);
                let presented = match generation {
                    Some(generation) => window.present_surface_frame(
                        view,
                        generation,
                        &self.present_buffer.bgra,
                        self.present_buffer.width,
                        self.present_buffer.height,
                    ),
                    None => window.present_bgra_opaque(
                        &self.present_buffer.bgra,
                        self.present_buffer.width,
                        self.present_buffer.height,
                    ),
                };
                presented.map_err(|error| error.to_string())?;
                Ok(u64::from(self.present_buffer.width)
                    .saturating_mul(u64::from(self.present_buffer.height)))
            }
            PresentOutcome::Patch(rect_px) => {
                let view = SurfaceView::new(self.active().id);
                let presented = match generation {
                    Some(generation) => window.present_surface_patch(
                        view,
                        generation,
                        &self.present_buffer.patch_scratch,
                        rect_px,
                        self.present_buffer.width,
                        self.present_buffer.height,
                    ),
                    None => window.present_bgra_opaque_patch(
                        &self.present_buffer.patch_scratch,
                        rect_px,
                        self.present_buffer.width,
                        self.present_buffer.height,
                    ),
                };
                presented.map_err(|error| error.to_string())?;
                Ok(u64::from(rect_px.2).saturating_mul(u64::from(rect_px.3)))
            }
        }
    }

    fn render_context_menu_overlay(&mut self) -> Option<(u32, u32, Image)> {
        let menu = self.context_menu.as_ref()?;
        let (rect, html) = context_menu_html_scaled(
            menu,
            f64::from(self.width),
            f64::from(self.height),
            self.dpr,
            self.theme,
        );
        let overlay = self
            .chrome_renderer
            .render_static_html_rgba(&html, rect.2 * self.dpr, rect.3 * self.dpr, true)
            .ok()?;
        Some((
            scale_u32(pts_to_u32(rect.0), self.dpr),
            scale_u32(pts_to_u32(rect.1), self.dpr),
            overlay,
        ))
    }

    fn begin_pacer_present(&mut self, forced: bool) -> Option<(bool, u64)> {
        let pacer_now = self.active().schedule.pacer_now_ns();
        let Some(pacer) = self.active_mut().schedule.pacer.as_mut() else {
            return Some((false, 1));
        };
        pacer.mark_damage(DamageKind::FullContent);
        match pacer.poll_frame(pacer_now) {
            Ok(FrameDecision::SkipHidden) => {
                if forced {
                    Some((true, 1))
                } else {
                    self.active_mut().schedule.dirty_while_hidden = true;
                    None
                }
            }
            Ok(FrameDecision::FullFrame { .. } | FrameDecision::CompositeOnly { .. }) => {
                Some((true, u64::from(pacer.in_flight().max(1))))
            }
            Ok(FrameDecision::SkipIdle | FrameDecision::DeferInFlight { .. }) | Err(_) => {
                Some((false, 1))
            }
        }
    }

    /// Records a host rejection as a value on the status line and the receipt.
    fn record_host_error(&mut self, what: &str, error: &ae_embed::host::HostError) {
        self.record_host_error_msg(&format!("{what}: {error}"));
    }

    /// Records an already-formatted host-side rejection.
    fn record_host_error_msg(&mut self, message: &str) {
        self.host_errors.push(message.to_owned());
        if self.host_errors.len() > MAX_HOST_ERRORS {
            let _ = self.host_errors.remove(0);
        }
        if self.counters.host_errors == 0 {
            self.status = truncate(message, 64);
        }
        self.counters.host_errors = self.counters.host_errors.saturating_add(1);
    }

    /// Opens a composition (when none is live) and records the marked text.
    fn record_host_marked_text(&mut self, text: &str) {
        let tab = self.active_mut();
        match tab.page.ime_update(text) {
            Ok(_) => {}
            Err(ae_embed::host::HostError::Input(ae_embed::host::InputReject::NoComposition)) => {
                let _ = tab.page.ime_start();
                let _ = tab.page.ime_update(text);
            }
            Err(error) => self.record_host_error("ime preedit", &error),
        }
    }

    /// Binds or re-wakes the surface of tab `idx` from the live window geometry.
    ///
    /// The descriptor is built by `ae-appkit` from `backingScaleFactor` and the
    /// content rect in points; `ae-embed` mints the generation and `ae-appkit`
    /// keys the layer table by it.
    fn attach_tab_surface(&mut self, idx: usize, window: &mut Window) -> Result<(), String> {
        // A window opened with no reachable display keeps a 1x1 content view;
        // size it to the session viewport before describing the surface, so a
        // bound descriptor can hold the frames the shell produces.
        // Describe the surface from the viewport the shell rasterizes, not from
        // the live content view: a display-less window reports 0x0 there.
        let descriptor = Window::surface_descriptor_for(
            f64::from(self.width),
            f64::from(self.height),
            self.dpr,
            ae_embed::host::ColourSpace::Srgb,
            self.visibility.should_paint(),
        )
        .or_else(|_| {
            window.surface_descriptor(
                ae_embed::host::ColourSpace::Srgb,
                self.visibility.should_paint(),
            )
        })
        .map_err(|error| error.to_string())?;
        let Some(page) = self.tabs.get(idx).map(|tab| &tab.page) else {
            return Ok(());
        };
        let previous = page.surface_generation();
        if page.surface_state() == "active" {
            return Ok(());
        }
        let reviving = previous.is_some() && page.surface_state() == "suspended";
        if reviving {
            self.counters.surfaces_reattached = self.counters.surfaces_reattached.saturating_add(1);
        } else {
            self.counters.surfaces_attached = self.counters.surfaces_attached.saturating_add(1);
        }
        let bound = match self.tabs.get_mut(idx) {
            Some(tab) if reviving => tab.page.reattach_surface(descriptor),
            Some(tab) => tab.page.bind_surface(descriptor),
            None => return Ok(()),
        };
        let generation = match bound {
            Ok(generation) => generation,
            Err(error) => {
                self.record_host_error("surface attach", &error);
                return Ok(());
            }
        };
        let Some(view) = self.surface_view(idx) else {
            return Ok(());
        };
        let installed = match previous {
            Some(from) if reviving => window.reattach_surface(view, from, generation, descriptor),
            _ => window.install_surface(view, generation, descriptor),
        };
        match installed {
            Ok(()) => {
                if let Some(tab) = self.tabs.get_mut(idx) {
                    tab.installed_surface = Some(generation);
                }
                Ok(())
            }
            Err(error) => {
                if let Some(tab) = self.tabs.get_mut(idx) {
                    let _ = tab.page.detach_surface();
                }
                Err(error.to_string())
            }
        }
    }

    /// Puts the surface of tab `idx` to sleep (occluded, ordered out, background).
    fn suspend_tab_surface(&mut self, idx: usize, window: &mut Window) {
        let Some(page) = self.tabs.get(idx).map(|tab| &tab.page) else {
            return;
        };
        if page.surface_state() != "active" {
            return;
        }
        let generation = page.surface_generation();
        let suspended = match self.tabs.get_mut(idx) {
            Some(tab) => tab.page.suspend_surface(),
            None => return,
        };
        match suspended {
            Ok(()) => {
                self.counters.surfaces_suspended =
                    self.counters.surfaces_suspended.saturating_add(1);
                if let Some(generation) = generation
                    && let Some(view) = self.surface_view(idx)
                    && let Err(error) = window.suspend_surface(view, generation)
                {
                    self.record_host_error_msg(&error.to_string());
                    if let Some(tab) = self.tabs.get_mut(idx) {
                        let _ = tab.page.detach_surface();
                    }
                }
            }
            Err(error) => self.record_host_error("surface suspend", &error),
        }
    }

    /// Drops the surface of tab `idx` for good (tab close, tab replace).
    ///
    /// The page's host handle can be stale after a view replacement, so the
    /// layer generation comes from what was installed, not from the handle: a
    /// stale handle must never turn into a leaked layer.
    /// Removes every layer installed for `view` and counts the surface as
    /// detached. The layer is keyed by view, not by generation: a page whose
    /// host handle went stale still owns a layer, and a leaked layer outlives
    /// the tab.
    fn detach_surface_view(&mut self, view: SurfaceView, window: &mut Window) {
        match window.detach_view(view) {
            Ok(removed) => {
                self.counters.surfaces_detached = self
                    .counters
                    .surfaces_detached
                    .saturating_add(u64::try_from(removed).unwrap_or(1).max(1));
            }
            Err(error) => self.record_host_error_msg(&error.to_string()),
        }
    }

    /// Surface identity of tab `idx`: its stable tab id, which survives a view
    /// replacement so the layer keeps matching the slot.
    fn surface_view(&self, idx: usize) -> Option<SurfaceView> {
        self.tabs.get(idx).map(|tab| SurfaceView::new(tab.id))
    }

    /// Keeps exactly one awake surface: the active tab's, and only while the
    /// window paints. Idempotent, so every present can call it.
    fn sync_tab_surfaces(&mut self, window: &mut Window) -> Result<(), String> {
        let active = self.active;
        let want_awake = self.visibility.should_paint();
        let states: Vec<(usize, &str)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(idx, tab)| (idx, tab.page.surface_state()))
            .collect();
        for (idx, state) in states {
            let awake = state == "active";
            let target = idx == active && want_awake;
            if target && !awake {
                self.attach_tab_surface(idx, window)?;
            } else if !target && awake {
                self.suspend_tab_surface(idx, window);
            }
        }
        Ok(())
    }

    fn sync_tab_pacers(&mut self) {
        let active_idx = self.active;
        let active_vis = map_pacer_visibility(self.visibility);
        let motion = match self.motion {
            MotionPreference::Reduced => CompositorMotion::Reduced,
            MotionPreference::Full => CompositorMotion::Full,
        };
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(pacer) = tab.schedule.pacer.as_mut() {
                pacer.set_motion_preference(motion);
                pacer.set_visibility(if idx == active_idx {
                    active_vis
                } else {
                    PresentationVisibility::Hidden
                });
            }
        }
    }

    fn sync_window_title(&mut self, window: &mut Window) {
        let title = format!("{} — Aux Engine Preview", self.active().title());

        if title != self.last_window_title {
            let _ = window.set_title(&title);
            self.last_window_title = title;
        }
    }

    /// Appearance notice forwarded to every tab's host.
    fn appearance_notice(&self) -> ae_embed::host::AppearanceNotice {
        ae_embed::host::AppearanceNotice {
            dark: self.theme == ThemeMode::Dark,
            accent: String::new(),
            translucent: true,
            auto_dark: !self.theme_locked,
        }
    }

    /// Closes every tab view and detaches every surface at session end.
    fn teardown_host_views(&mut self, window: &mut Window) {
        for tab in &mut self.tabs {
            let generation = tab.page.surface_generation();
            let view = SurfaceView::new(tab.id);
            let _ = tab.browser.cancel_requests();
            if tab.page.close().is_ok() {
                self.counters.views_closed = self.counters.views_closed.saturating_add(1);
            }
            if let Some(generation) = generation
                && window.detach_surface(view, generation).is_ok()
            {
                self.counters.surfaces_detached = self.counters.surfaces_detached.saturating_add(1);
            }
        }
        self.surface_counters = window.surface_counters().ok();
    }

    fn ensure_active_tab_visible(&mut self) {
        let layout =
            compute_tab_strip_layout(f64::from(self.width), self.tabs.len(), self.tab_scroll);
        if self.active < layout.first_visible {
            self.tab_scroll = self.active;
        } else if self.active >= layout.first_visible + layout.visible_count {
            self.tab_scroll = (self.active + 1).saturating_sub(layout.visible_count);
        }
    }

    fn set_active(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
            self.focus = InputFocus::Page;
            self.context_menu = None;
            self.status.clear();
            let active_animated = self.tabs[index]
                .cached_page
                .is_some_and(|cached| cached.has_active_animations);
            self.animated.set(active_animated);
            self.tabs[index].schedule.note_activity();
            self.ensure_active_tab_visible();
            if self.trace.is_some() {
                let ids = self.active_trace_ids();
                let url = RedactedUrl::from_raw(&self.tabs[index].url);
                self.record_trace(ids, &TraceEvent::TabActivate { url });
            }
        }
    }

    fn reorder_active_tab(&mut self, delta: isize, window: &mut Window) -> Result<(), String> {
        let len = self.tabs.len();
        if len <= 1 {
            return Ok(());
        }
        let target = self
            .active
            .cast_signed()
            .saturating_add(delta)
            .clamp(0, len.saturating_sub(1).cast_signed())
            .cast_unsigned();
        if target != self.active {
            self.tabs.swap(self.active, target);
            self.active = target;
            self.ensure_active_tab_visible();
            return self.present(window);
        }
        Ok(())
    }

    fn open_context_menu(&mut self, x: f64, y: f64, window: &mut Window) -> Result<(), String> {
        let chrome_h = self.chrome_height_pts();
        if y < chrome_h {
            self.context_menu = None;
            return self.present(window);
        }
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation)]
        let (lx, ly) = ((x / zoom) as f32, ((y - chrome_h) / zoom) as f32);
        let link_url = {
            let tab = self.active_mut();
            tab.browser
                .link_at_point_with_renderer(&tab.viewport_renderer, lx, ly)
                .ok()
                .flatten()
        };
        let has_copyable = self
            .active_mut()
            .browser
            .copy_root_selection_or_control()
            .is_ok_and(|text| !text.is_empty());
        let mut items = vec![
            ContextMenuItem {
                label: "Back".to_owned(),
                action: ContextMenuAction::Back,
                enabled: self.active().browser.history().can_go_back(),
            },
            ContextMenuItem {
                label: "Forward".to_owned(),
                action: ContextMenuAction::Forward,
                enabled: self.active().browser.history().can_go_forward(),
            },
            ContextMenuItem {
                label: if self.active().loading {
                    "Stop".to_owned()
                } else {
                    "Reload".to_owned()
                },
                action: ContextMenuAction::ReloadOrStop,
                enabled: true,
            },
        ];
        if let Some(url) = link_url {
            items.push(ContextMenuItem {
                label: "Open Link in New Tab".to_owned(),
                action: ContextMenuAction::OpenLinkInNewTab(url.clone()),
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Copy Link Address".to_owned(),
                action: ContextMenuAction::CopyLinkAddress(url),
                enabled: true,
            });
        }
        if has_copyable {
            items.push(ContextMenuItem {
                label: "Copy".to_owned(),
                action: ContextMenuAction::CopySelection,
                enabled: true,
            });
        }
        self.context_menu = Some(ContextMenuState {
            x,
            y,
            items,
            hovered: None,
        });
        self.present(window)
    }

    fn handle_context_menu_click(
        &mut self,
        x: f64,
        y: f64,
        window: &mut Window,
    ) -> Result<bool, String> {
        let Some(menu) = self.context_menu.take() else {
            return Ok(false);
        };
        if let Some(idx) = menu.hit_test(x, y, f64::from(self.width), f64::from(self.height))
            && let Some(item) = menu.items.get(idx)
            && item.enabled
        {
            match item.action.clone() {
                ContextMenuAction::Back => self.go_back(window)?,
                ContextMenuAction::Forward => self.go_forward(window)?,
                ContextMenuAction::ReloadOrStop => {
                    if self.active().loading {
                        self.stop_active_load(window)?;
                    } else {
                        self.reload(false, window)?;
                    }
                }
                ContextMenuAction::OpenLinkInNewTab(url) => {
                    self.open_url_in_new_tab(&url, window)?;
                }
                ContextMenuAction::CopyLinkAddress(url) => {
                    let _ = clipboard::write_text(&url);
                    "Link copied".clone_into(&mut self.status);
                    self.present(window)?;
                }
                ContextMenuAction::CopySelection => {
                    self.handle_copy(window)?;
                    self.present(window)?;
                }
            }
            return Ok(true);
        }
        self.present(window)?;
        Ok(true)
    }

    fn open_new_tab(&mut self, window: &mut Window) -> Result<(), String> {
        let html = new_tab_html(self.theme, BUILD_COMMIT);
        let browser = new_browser(
            &self.launcher,
            &self.kernel,
            "about:newtab",
            &html,
            None,
            self.width,
            self.page_height_pts(),
        )?;
        let tab_id = self.alloc_tab_id();
        let page = HostPage::open(false).map_err(|error| error.to_string())?;
        let mut tab = Tab::new(tab_id, browser, page, "about:newtab".to_owned(), None, None);
        let _ = tab.page.navigate_html("about:newtab", &html);
        self.tabs.push(tab);
        self.active = self.tabs.len().saturating_sub(1);
        self.focus = InputFocus::Omnibox;
        self.omnibox.focus_and_select_all("");
        self.status.clear();
        self.ensure_active_tab_visible();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            self.record_trace(
                ids,
                &TraceEvent::TabOpen {
                    url: RedactedUrl::from_raw("about:newtab"),
                },
            );
        }
        self.present(window)
    }

    fn open_url_in_new_tab(&mut self, url: &str, window: &mut Window) -> Result<(), String> {
        let html = new_tab_html(self.theme, BUILD_COMMIT);
        let browser = new_browser(
            &self.launcher,
            &self.kernel,
            "about:newtab",
            &html,
            None,
            self.width,
            self.page_height_pts(),
        )?;
        let tab_id = self.alloc_tab_id();
        let page = HostPage::open(false).map_err(|error| error.to_string())?;
        let mut tab = Tab::new(tab_id, browser, page, "about:newtab".to_owned(), None, None);
        tab.replace_placeholder_history = true;
        self.tabs.push(tab);
        self.active = self.tabs.len().saturating_sub(1);
        self.ensure_active_tab_visible();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            self.record_trace(
                ids,
                &TraceEvent::TabOpen {
                    url: RedactedUrl::from_raw(url),
                },
            );
        }
        self.load_url_in_active(url, window)
    }

    fn close_tab(&mut self, index: usize, window: &mut Window) -> Result<(), String> {
        if index >= self.tabs.len() {
            return Ok(());
        }
        if self.tabs.len() <= 1 {
            self.should_close = true;
            let _ = window.request_close();
            return Ok(());
        }
        let mut tab = self.tabs.remove(index);
        let pre_close_ids = tab.trace_ids();
        let closed_url = RedactedUrl::from_raw(&tab.url);
        let cancelled = tab.cancel_pending_nav("tab_closed");
        tab.nav.mark_tab_closed();
        // Surface first (the view's surface is revoked by `close`), then the
        // view itself: both revocations are values, neither panics. The layer is
        // addressed by the removed tab's identity, because `index` now names
        // whatever tab slid into its place.
        let closed_view = SurfaceView::new(tab.id);
        let _ = tab.page.detach_surface();
        self.detach_surface_view(closed_view, window);
        match tab.page.close() {
            Ok(()) => self.counters.views_closed = self.counters.views_closed.saturating_add(1),
            Err(error) => self.record_host_error("view close", &error),
        }
        if self.trace.is_some() {
            if let Some((token, pending_url)) = cancelled {
                let mut cancel_ids = pre_close_ids;
                cancel_ids.navigation_generation = Some(token.navigation_generation);
                cancel_ids.request_id = Some(token.request_id);
                self.record_trace(
                    cancel_ids,
                    &TraceEvent::NavigationCancel {
                        url: RedactedUrl::from_raw(&pending_url),
                        reason: "tab_closed",
                    },
                );
            }
            self.record_trace(pre_close_ids, &TraceEvent::TabClose { url: closed_url });
        }
        tab.viewport_renderer.clear_caches();
        if tab.url != "about:newtab" {
            self.closed_tabs.push(ClosedTab {
                url: tab.pending_reload_url.unwrap_or(tab.url),
                base_dir: tab.base_dir,
            });
            if self.closed_tabs.len() > MAX_CLOSED_TABS {
                let _ = self.closed_tabs.remove(0);
            }
        }
        let _ = tab.browser.shutdown();
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.focus = InputFocus::Page;
        self.ensure_active_tab_visible();
        self.present(window)
    }

    fn reopen_closed_tab(&mut self, window: &mut Window) -> Result<(), String> {
        let Some(closed) = self.closed_tabs.pop() else {
            "No recently closed tab".clone_into(&mut self.status);
            return self.present(window);
        };
        let html = new_tab_html(self.theme, BUILD_COMMIT);
        let browser = new_browser(
            &self.launcher,
            &self.kernel,
            "about:newtab",
            &html,
            closed.base_dir.clone(),
            self.width,
            self.page_height_pts(),
        )?;
        let tab_id = self.alloc_tab_id();
        let page = HostPage::open(false).map_err(|error| error.to_string())?;
        let mut tab = Tab::new(
            tab_id,
            browser,
            page,
            "about:newtab".to_owned(),
            closed.base_dir,
            None,
        );
        let _ = tab.page.navigate_html("about:newtab", &html);
        self.tabs.push(tab);
        self.active = self.tabs.len().saturating_sub(1);
        self.ensure_active_tab_visible();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            self.record_trace(
                ids,
                &TraceEvent::TabOpen {
                    url: RedactedUrl::from_raw(&closed.url),
                },
            );
        }
        self.load_url_in_active(&closed.url, window)
    }

    fn load_internal_page(&mut self, url: &str) -> Result<(), String> {
        let html = match url {
            "about:aux" => about_page_html(APP_VERSION, BUILD_COMMIT, self.theme),
            _ => new_tab_html(self.theme, BUILD_COMMIT),
        };
        let host_failure = {
            let tab = self.active_mut();
            let token = tab
                .nav
                .begin(url, NavigationMethod::Get)
                .map_err(|error| error.to_string())?;
            tab.last_request_id = Some(token.request_id);
            tab.browser
                .navigate_root(url, &html)
                .map_err(|error| error.to_string())?;
            let failure = tab.page.navigate_html(url, &html).err();
            let _ = tab.nav.commit(token, url, 200, NavigationMethod::Get);
            failure
        };
        if let Some(error) = host_failure {
            self.record_host_error("navigate", &error);
        }
        let tab = self.active_mut();
        url.clone_into(&mut tab.url);
        tab.pending_reload_url = None;
        tab.base_dir = None;
        tab.crashed = false;
        tab.reset_for_navigation();
        tab.invalidate_cache();
        Ok(())
    }

    fn handle_navigation_failure_in_tab(&mut self, tab_idx: usize, failure: &NavigationFailure) {
        let target_url = failure.url().to_owned();
        if failure.is_renderer_loss() {
            self.recover_into_crash_page_in_tab(tab_idx, &target_url, failure);
        } else {
            self.show_error_page_in_tab(tab_idx, &target_url, failure);
        }
    }

    fn show_error_page(&mut self, target_url: &str, failure: &NavigationFailure) {
        self.show_error_page_in_tab(self.active, target_url, failure);
    }

    fn show_error_page_in_tab(
        &mut self,
        tab_idx: usize,
        target_url: &str,
        failure: &NavigationFailure,
    ) {
        let summary = failure.to_string();
        let html = error_page_html(target_url, &summary, self.theme);
        let mut host_failure = None;
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.progressive = None;
            let _ = tab.browser.navigate_root("about:error", &html);
            host_failure = tab.page.navigate_html("about:error", &html).err();
            target_url.clone_into(&mut tab.url);
            tab.pending_reload_url = Some(target_url.to_owned());
            tab.crashed = false;
            tab.loading = false;
            tab.loading_progress = None;
            tab.reset_for_navigation();
            tab.invalidate_cache();
            if self.trace.is_some() {
                let ids = tab.trace_ids();
                self.record_trace(
                    ids,
                    &TraceEvent::NavigationFail {
                        url: RedactedUrl::from_raw(target_url),
                        category: failure.category_str(),
                        status: failure_http_status(failure),
                        renderer_loss: false,
                    },
                );
            }
        }
        if let Some(error) = host_failure {
            self.record_host_error("navigate", &error);
        }
        if tab_idx == self.active {
            self.status = truncate(&summary, 64);
        }
        self.counters.navigation_failures.push(summary);
    }

    fn recover_into_crash_page_in_tab(
        &mut self,
        tab_idx: usize,
        url: &str,
        failure: &NavigationFailure,
    ) {
        let reason = failure.to_string();
        let html = crash_page_html(url, &reason, self.theme);
        let mut replaced_ok = false;
        let mut replaced_err = None;
        let mut navigated_err = None;
        if let Ok(fresh) = new_browser(
            &self.launcher,
            &self.kernel,
            "about:crash",
            &html,
            None,
            self.width,
            self.page_height_pts(),
        ) && let Some(tab) = self.tabs.get_mut(tab_idx)
        {
            tab.progressive = None;
            let old = std::mem::replace(&mut tab.browser, fresh);
            let _ = old.shutdown();
            // The surface belonged to the old view: revoke the old generation,
            // keep this view's slot, then install the crash page.
            let replaced = tab.page.replace();
            let navigated = tab.page.navigate_html("about:crash", &html);
            replaced_ok = replaced.is_ok();
            replaced_err = replaced.err();
            navigated_err = navigated.err();
            url.clone_into(&mut tab.url);
            tab.pending_reload_url = Some(url.to_owned());
            tab.crashed = true;
            tab.loading = false;
            tab.loading_progress = None;
            tab.reset_for_navigation();
            tab.invalidate_cache();
            if self.trace.is_some() {
                let ids = tab.trace_ids();
                self.record_trace(
                    ids,
                    &TraceEvent::NavigationFail {
                        url: RedactedUrl::from_raw(url),
                        category: failure.category_str(),
                        status: failure_http_status(failure),
                        renderer_loss: true,
                    },
                );
            }
        }
        if replaced_ok {
            self.counters.views_replaced = self.counters.views_replaced.saturating_add(1);
        }
        if let Some(error) = replaced_err {
            self.record_host_error("view replace", &error);
        }
        if let Some(error) = navigated_err {
            self.record_host_error("navigate", &error);
        }
        if tab_idx == self.active {
            self.status = truncate(&reason, 64);
        }
        self.counters.navigation_failures.push(reason);
    }

    fn cancel_active_pending_nav(&mut self, reason: &'static str) -> bool {
        let Some((token, pending_url)) = self.active_mut().cancel_pending_nav(reason) else {
            return false;
        };
        if self.trace.is_some() {
            let mut ids = self.active_trace_ids();
            ids.navigation_generation = Some(token.navigation_generation);
            ids.request_id = Some(token.request_id);
            self.record_trace(
                ids,
                &TraceEvent::NavigationCancel {
                    url: RedactedUrl::from_raw(&pending_url),
                    reason,
                },
            );
        }
        true
    }

    fn navigate_active_fragment(
        &mut self,
        target_url: &str,
        window: &mut Window,
    ) -> Result<(), String> {
        let _ = self.cancel_active_pending_nav("superseded");
        self.find_matches = FindMatches::default();
        self.focus = InputFocus::Page;
        self.status.clear();
        let tab = self.active_mut();
        tab.browser
            .navigate_fragment(target_url)
            .map_err(|error| error.to_string())?;
        tab.url = tab.browser.current_url();
        tab.invalidate_cache();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            let url = RedactedUrl::from_raw(&self.active().url);
            self.record_trace(
                ids,
                &TraceEvent::NavigationCommit {
                    url,
                    same_document: true,
                    restored_from_bfcache: false,
                },
            );
        }
        self.present(window)
    }

    fn load_url_in_active(&mut self, url: &str, window: &mut Window) -> Result<(), String> {
        if url == "about:reload" {
            return self.reload(false, window);
        }
        if !self.active().crashed
            && self.active().pending_reload_url.is_none()
            && is_same_document_fragment(&self.active().url, url)
        {
            return self.navigate_active_fragment(url, window);
        }
        let _ = self.cancel_active_pending_nav("superseded");
        self.find_matches = FindMatches::default();
        if matches!(url, "about:newtab" | "about:aux" | "about:blank") {
            let canonical = if url == "about:blank" {
                "about:newtab"
            } else {
                url
            };
            self.load_internal_page(canonical)?;
            self.focus = InputFocus::Page;
            self.status.clear();
            if self.trace.is_some() {
                let ids = self.active_trace_ids();
                self.record_trace(
                    ids,
                    &TraceEvent::NavigationCommit {
                        url: RedactedUrl::from_raw(canonical),
                        same_document: false,
                        restored_from_bfcache: false,
                    },
                );
            }
            return self.present(window);
        }

        let lower = url.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return self.start_http_navigation(url, NavigationMethod::Get, None, window);
        }

        // Local file navigation stays synchronous and immediate.
        let token = self
            .active_mut()
            .nav
            .begin(url, NavigationMethod::Get)
            .map_err(|error| error.to_string())?;
        let tab = self.active_mut();
        tab.last_request_id = Some(token.request_id);
        tab.loading = true;
        tab.loading_progress = Some(0.28);
        self.focus = InputFocus::Page;
        self.status.clear();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            self.record_trace(
                ids,
                &TraceEvent::NavigationStart {
                    url: RedactedUrl::from_raw(url),
                    method: "FILE",
                },
            );
        }
        let _ = self.present(window);

        let result = self.navigate_active_to(ClickNavigation::Load(url.to_owned()));
        let tab = self.active_mut();
        tab.loading = false;
        tab.loading_progress = None;
        match result {
            Ok(()) => {
                let committed_url = tab.url.clone();
                let _ = tab
                    .nav
                    .commit(token, &committed_url, 200, NavigationMethod::Get);
                if self.trace.is_some() {
                    let ids = self.active_trace_ids();
                    self.record_trace(
                        ids,
                        &TraceEvent::NavigationCommit {
                            url: RedactedUrl::from_raw(&committed_url),
                            same_document: false,
                            restored_from_bfcache: false,
                        },
                    );
                }
            }
            Err(err) => {
                let failure = interaction_error_to_navigation_failure(url, &err);
                let _ = self.active_mut().nav.fail(token, failure.clone());
                self.handle_navigation_failure_in_tab(self.active, &failure);
            }
        }
        self.present(window)
    }

    fn start_http_navigation(
        &mut self,
        url: &str,
        method: NavigationMethod,
        post_payload: Option<(Vec<u8>, String)>,
        window: &mut Window,
    ) -> Result<(), String> {
        let token = self
            .active_mut()
            .nav
            .begin(url, method)
            .map_err(|error| error.to_string())?;
        let request = match post_payload {
            Some((body, content_type)) => ProgressiveRequest::Post {
                url: url.to_owned(),
                body,
                content_type,
            },
            None => ProgressiveRequest::Get {
                url: url.to_owned(),
            },
        };
        let tab = self.active_mut();
        let handle = ProgressiveNavigation::start_with_wake(
            token,
            request,
            tab.subresource_cache.clone(),
            NetworkPolicy::default(),
            None,
        );
        tab.last_request_id = Some(token.request_id);
        tab.progressive = Some(TabProgressiveState::new(
            handle,
            token,
            url.to_owned(),
            method,
        ));
        tab.loading = true;
        tab.loading_progress = Some(0.24);
        self.focus = InputFocus::Page;
        self.status.clear();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            self.record_trace(
                ids,
                &TraceEvent::NavigationStart {
                    url: RedactedUrl::from_raw(url),
                    method: method.as_str(),
                },
            );
        }
        self.present(window)
    }

    fn stop_active_load(&mut self, window: &mut Window) -> Result<(), String> {
        let busy = self.active().unresponsive || self.active().browser.any_frame_busy();
        if !self.active().loading && !self.active().has_active_progressive_work() && !busy {
            return Ok(());
        }
        let was_unresponsive = self.active().unresponsive;
        let _ = self.cancel_active_pending_nav("user_stop");
        if busy {
            let _ = self.active_mut().browser.stop_all_frames();
        }
        if was_unresponsive {
            "Stopping unresponsive page…".clone_into(&mut self.status);
        } else {
            "Stopped loading".clone_into(&mut self.status);
        }
        self.counters.navigations_stopped = self.counters.navigations_stopped.saturating_add(1);
        self.present(window)
    }

    fn poll_pending_navigation(&mut self, window: &mut Window) -> Result<(), String> {
        let mut drained: Vec<(usize, Vec<ProgressiveEvent>)> = Vec::new();
        let mut needs_repaint = false;
        let mut spinner_ticked = false;
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            let Some(prog) = tab.progressive.as_mut() else {
                continue;
            };
            let mut events = prog.nav.drain_events();
            if events.is_empty()
                && prog.phase == ProgressivePhase::CriticalPending
                && prog.nav.is_complete()
                && !prog.nav.is_cancelled()
            {
                events.push(ProgressiveEvent::Failed {
                    token: prog.token,
                    failure: NavigationFailure::Network {
                        kind: NetworkFailureKind::WorkerDisconnected,
                        url: prog.requested_url.clone(),
                        detail: "network worker exited unexpectedly".to_owned(),
                    },
                });
            }
            if !events.is_empty() {
                drained.push((idx, events));
            } else if prog.phase == ProgressivePhase::CriticalPending
                && prog.last_spinner_tick.elapsed() >= Duration::from_millis(120)
            {
                prog.last_spinner_tick = Instant::now();
                let elapsed = prog.started.elapsed().as_secs_f64();
                tab.loading_progress = Some((0.24 + elapsed * 0.08).min(0.86));
                spinner_ticked = true;
                needs_repaint = true;
            }
        }
        if spinner_ticked && self.motion != MotionPreference::Reduced {
            self.spinner_phase = (self.spinner_phase + 0.55) % std::f32::consts::TAU;
        }
        for (idx, events) in drained {
            for event in events {
                if self.handle_progressive_event(idx, event) {
                    needs_repaint = true;
                }
            }
        }
        needs_repaint |= self.end_font_periods();
        if needs_repaint {
            self.present(window)?;
        }
        Ok(())
    }

    /// Repaints a tab whose webfont block period has ended with its text in the
    /// fallback font (CSS Fonts 4 §4.9). Returns whether the visible tab did.
    fn end_font_periods(&mut self) -> bool {
        let mut visible = false;
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            if !tab.viewport_renderer.end_font_periods() {
                continue;
            }
            tab.browser.invalidate_document_view();
            tab.invalidate_cache();
            if idx == self.active {
                visible = true;
            } else {
                tab.schedule.dirty_while_hidden = true;
            }
        }
        visible
    }

    fn record_stale_discard(&mut self, token: NavigationToken, url: &str) {
        if self.trace.is_some() {
            let ids = TraceIds {
                tab_id: Some(token.tab_id),
                document_id: None,
                navigation_generation: Some(token.navigation_generation),
                request_id: Some(token.request_id),
                input_event_id: self.last_input_event_id,
                presented_frame_id: None,
            };
            self.record_trace(
                ids,
                &TraceEvent::NavigationCancel {
                    url: RedactedUrl::from_raw(url),
                    reason: "stale_discarded",
                },
            );
        }
    }

    fn handle_progressive_event(&mut self, idx: usize, event: ProgressiveEvent) -> bool {
        match event {
            ProgressiveEvent::Stage {
                token,
                stage,
                url_redacted,
            } => {
                if let Some(tab) = self.tabs.get_mut(idx) {
                    let _ = tab.nav.accept_stage(token, stage, &url_redacted);
                }
                false
            }
            ProgressiveEvent::CriticalReady(ready) => self.commit_critical_document(idx, &ready),
            ProgressiveEvent::ResourceReady(update) => {
                self.apply_progressive_resource_ready(idx, &update)
            }
            ProgressiveEvent::AllComplete { token, .. } => {
                if let Some(tab) = self.tabs.get_mut(idx)
                    && let Some(prog) = tab.progressive.as_mut()
                    && prog.token == token
                {
                    prog.phase = ProgressivePhase::Settled;
                }
                false
            }
            ProgressiveEvent::Failed { token, failure } => {
                let Some(tab) = self.tabs.get_mut(idx) else {
                    return false;
                };
                if tab.nav.fail(token, failure.clone()).is_err() {
                    self.record_stale_discard(token, failure.url());
                    return false;
                }
                tab.progressive = None;
                tab.loading = false;
                tab.loading_progress = None;
                if idx == self.active {
                    self.find_matches = FindMatches::default();
                }
                self.handle_navigation_failure_in_tab(idx, &failure);
                true
            }
        }
    }

    fn apply_progressive_resource_ready(
        &mut self,
        idx: usize,
        update: &ResourceReadyUpdate,
    ) -> bool {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return false;
        };
        let Some(prog) = tab.progressive.as_mut() else {
            return false;
        };
        // Ignore stale or pre-commit background arrivals so another origin or
        // superseded navigation can never flash onto the live viewport.
        if prog.token != update.token || prog.phase == ProgressivePhase::CriticalPending {
            return false;
        }
        prog.note_urls_ready(&update.resolved_urls);
        tab.viewport_renderer
            .notify_progressive_resource_arrival(update.invalidation, &update.resolved_urls);
        if matches!(
            update.invalidation,
            ae_shell_headless::progressive::ResourceInvalidation::StylesAndLayout
                | ae_shell_headless::progressive::ResourceInvalidation::FontsAndLayout
        ) {
            tab.browser.invalidate_document_view();
        }
        tab.invalidate_cache();
        if idx == self.active {
            true
        } else {
            tab.schedule.dirty_while_hidden = true;
            false
        }
    }

    fn accept_critical_stages(
        &mut self,
        idx: usize,
        token: NavigationToken,
        requested_url: &str,
        ready: &CriticalDocumentReady,
    ) -> bool {
        let mut redirect_traces = Vec::new();
        {
            let Some(tab) = self.tabs.get_mut(idx) else {
                return false;
            };
            let mut prev_url = requested_url;
            for (hop_idx, hop_url) in ready.redirect_chain.iter().enumerate() {
                let hop = u8::try_from(hop_idx.saturating_add(1)).unwrap_or(u8::MAX);
                let stage = NavigationStage::Redirected {
                    from_redacted: redact_url_for_trace(prev_url),
                    to_redacted: redact_url_for_trace(hop_url),
                    hop,
                };
                if tab.nav.accept_stage(token, stage, hop_url).is_err() {
                    self.record_stale_discard(token, &ready.final_url);
                    return false;
                }
                if self.trace.is_some() {
                    redirect_traces.push((
                        RedactedUrl::from_raw(prev_url),
                        RedactedUrl::from_raw(hop_url),
                    ));
                }
                prev_url = hop_url.as_str();
            }
            let response_stage = NavigationStage::ResponseReceived {
                status: ready.status,
                content_type: (!ready.content_type.is_empty()).then(|| ready.content_type.clone()),
            };
            if tab
                .nav
                .accept_stage(token, response_stage, &ready.final_url)
                .is_err()
            {
                self.record_stale_discard(token, &ready.final_url);
                return false;
            }
        }
        for (from, to) in redirect_traces {
            let ids = TraceIds {
                tab_id: Some(token.tab_id),
                document_id: None,
                navigation_generation: Some(token.navigation_generation),
                request_id: Some(token.request_id),
                input_event_id: self.last_input_event_id,
                presented_frame_id: None,
            };
            self.record_trace(
                ids,
                &TraceEvent::NavigationRedirect {
                    from,
                    to,
                    status: 0,
                },
            );
        }
        true
    }

    fn commit_critical_document(&mut self, idx: usize, ready: &CriticalDocumentReady) -> bool {
        let Some((requested_url, method)) = self
            .tabs
            .get(idx)
            .and_then(|tab| tab.progressive.as_ref())
            .filter(|prog| prog.token == ready.token)
            .map(|prog| (prog.requested_url.clone(), prog.method))
        else {
            self.record_stale_discard(ready.token, &ready.final_url);
            return false;
        };
        if !self.accept_critical_stages(idx, ready.token, &requested_url, ready) {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(idx) else {
            return false;
        };
        tab.loading = false;
        tab.loading_progress = None;
        if idx == self.active {
            self.find_matches = FindMatches::default();
        }
        let final_url = ready.final_url.clone();
        let mut host_failure = None;
        match tab.browser.navigate_root_preloaded(
            &ready.final_url,
            &ready.html,
            &ready.preloaded_scripts,
        ) {
            Ok(_) => {
                if std::mem::take(&mut tab.replace_placeholder_history) {
                    let _ = tab.browser.reset_initial_history_to_current();
                }
                if tab
                    .nav
                    .commit(ready.token, &final_url, ready.status, method)
                    .is_err()
                {
                    self.record_stale_discard(ready.token, &final_url);
                    return false;
                }
                // Same document the browser just installed, same URL: the host
                // owns the document id every frame will carry from here.
                host_failure = tab.page.navigate_html(&final_url, &ready.html).err();
                if let Some(prog) = tab.progressive.as_mut()
                    && prog.token == ready.token
                {
                    prog.phase = if ready.pending_subresource_count > 0 && !prog.nav.is_complete() {
                        ProgressivePhase::SubresourcesPending
                    } else {
                        ProgressivePhase::Settled
                    };
                }
                tab.url = tab.browser.current_url();
                tab.pending_reload_url = None;
                tab.base_dir = base_dir_for_url(&tab.url);
                tab.crashed = false;
                tab.reset_for_navigation();
                tab.viewport_renderer.notify_resource_arrival();
                tab.invalidate_cache();
                if idx != self.active {
                    tab.schedule.dirty_while_hidden = true;
                }
                self.counters.navigations = self.counters.navigations.saturating_add(1);
                if self.trace.is_some() {
                    let ids = tab.trace_ids();
                    let committed_url = RedactedUrl::from_raw(&tab.url);
                    self.record_trace(
                        ids,
                        &TraceEvent::NavigationCommit {
                            url: committed_url,
                            same_document: false,
                            restored_from_bfcache: false,
                        },
                    );
                }
            }
            Err(err) => {
                tab.progressive = None;
                let failure = interaction_error_to_navigation_failure(&final_url, &err);
                let _ = tab.nav.fail(ready.token, failure.clone());
                self.handle_navigation_failure_in_tab(idx, &failure);
            }
        }
        if let Some(error) = host_failure {
            self.record_host_error("navigate", &error);
        }
        true
    }

    fn navigate_active_to(&mut self, navigation: ClickNavigation) -> Result<(), InteractionError> {
        let failure = {
            let tab = self.active_mut();
            tab.browser.navigate(navigation)?;
            tab.url = tab.browser.current_url();
            let url = tab.url.clone();
            tab.page.navigate(&url).err()
        };
        if let Some(error) = failure {
            self.record_host_error("navigate", &error);
        }
        let tab = self.active_mut();
        tab.pending_reload_url = None;
        tab.base_dir = base_dir_for_url(&tab.url);
        tab.crashed = false;
        tab.reset_for_navigation();
        tab.invalidate_cache();
        self.counters.navigations = self.counters.navigations.saturating_add(1);
        Ok(())
    }

    fn commit_address(&mut self, window: &mut Window) -> Result<(), String> {
        let input = self.omnibox.text.clone();
        match resolve_omnibox_input(&input) {
            OmniboxAction::Internal(url) | OmniboxAction::Navigate(url) => {
                self.focus = InputFocus::Page;
                self.load_url_in_active(&url, window)
            }
            OmniboxAction::Refuse(reason) => {
                self.status = reason;
                self.present(window)
            }
        }
    }

    fn go_back(&mut self, window: &mut Window) -> Result<(), String> {
        let _ = self.cancel_active_pending_nav("superseded");
        self.find_matches = FindMatches::default();
        let tab = self.active_mut();
        let was_error_page = tab.pending_reload_url.is_some() || tab.crashed;
        let mut back_failure = None;
        match tab.browser.go_back() {
            Ok((restored, _, _)) => {
                let delta = if was_error_page { 0 } else { -1 };
                if let Ok(Some(committed)) = tab.nav.traverse_history(delta) {
                    tab.last_request_id = Some(committed.token.request_id);
                }
                back_failure = tab.page.back().err();
                tab.url = tab.browser.current_url();
                tab.pending_reload_url = None;
                tab.base_dir = base_dir_for_url(&tab.url);
                tab.crashed = false;
                let _ = tab.browser.set_root_selection(None);
                tab.invalidate_cache();
                self.status.clear();
                if self.trace.is_some() {
                    let ids = self.active_trace_ids();
                    let url = RedactedUrl::from_raw(&self.active().url);
                    self.record_trace(
                        ids,
                        &TraceEvent::HistoryTraverse {
                            direction: "back",
                            url,
                            restored_from_bfcache: restored,
                        },
                    );
                }
            }
            Err(error) => self.status = truncate(&format!("back: {error}"), 64),
        }
        if let Some(error) = back_failure {
            self.record_host_error("back", &error);
        }
        self.present(window)
    }

    fn go_forward(&mut self, window: &mut Window) -> Result<(), String> {
        let _ = self.cancel_active_pending_nav("superseded");
        self.find_matches = FindMatches::default();
        let tab = self.active_mut();
        let mut forward_failure = None;
        match tab.browser.go_forward() {
            Ok((restored, _, _)) => {
                if let Ok(Some(committed)) = tab.nav.traverse_history(1) {
                    tab.last_request_id = Some(committed.token.request_id);
                }
                forward_failure = tab.page.forward().err();
                tab.url = tab.browser.current_url();
                tab.pending_reload_url = None;
                tab.base_dir = base_dir_for_url(&tab.url);
                tab.crashed = false;
                let _ = tab.browser.set_root_selection(None);
                tab.invalidate_cache();
                self.status.clear();
                if self.trace.is_some() {
                    let ids = self.active_trace_ids();
                    let url = RedactedUrl::from_raw(&self.active().url);
                    self.record_trace(
                        ids,
                        &TraceEvent::HistoryTraverse {
                            direction: "forward",
                            url,
                            restored_from_bfcache: restored,
                        },
                    );
                }
            }
            Err(error) => self.status = truncate(&format!("forward: {error}"), 64),
        }
        if let Some(error) = forward_failure {
            self.record_host_error("forward", &error);
        }
        self.present(window)
    }

    fn reload(&mut self, bypass_cache: bool, window: &mut Window) -> Result<(), String> {
        let retry_url = match self.active().nav.plan_retry(RetryConsent::Implicit) {
            Some(RetryPlan::RequiresResubmitConsent { method, .. }) => {
                self.status = format!(
                    "Reload paused: {} requires resubmission consent",
                    method.as_str()
                );
                return self.present(window);
            }
            Some(RetryPlan::Execute { url, .. }) => url,
            None => self
                .active()
                .pending_reload_url
                .clone()
                .unwrap_or_else(|| self.active().url.clone()),
        };
        if bypass_cache {
            self.active().subresource_cache.clear();
            self.active().browser.clear_stylesheet_cache();
            self.active_mut().viewport_renderer.clear_caches();
        } else {
            self.active_mut()
                .viewport_renderer
                .notify_resource_arrival();
        }
        self.load_url_in_active(&retry_url, window)
    }

    fn adjust_zoom(&mut self, delta: i32, reset: bool, window: &mut Window) -> Result<(), String> {
        let next = next_zoom_percent(self.active().zoom_percent, delta, reset);
        let page_h = self.page_height_pts();
        let zoom = f64::from(next) / 100.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lw = ((f64::from(self.width) / zoom).round() as u32).max(64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lh = ((f64::from(page_h) / zoom).round() as u32).max(64);
        let tab = self.active_mut();
        tab.zoom_percent = next;
        let _ = tab.browser.resize_root_frame(lw, lh);
        tab.invalidate_cache();
        self.present(window)
    }

    fn run_find(&mut self, forward: bool, step: bool) {
        let query = self.find_edit.text.trim().to_ascii_lowercase();
        if query.is_empty() {
            self.find_matches = FindMatches::default();
            let _ = self.active_mut().browser.set_root_selection(None);
            self.active_mut().invalidate_cache();
            return;
        }
        let hits = self
            .active_mut()
            .browser
            .find_text_matches(&query)
            .unwrap_or_default();
        if hits.is_empty() {
            self.find_matches = FindMatches::default();
            let _ = self.active_mut().browser.set_root_selection(None);
            self.active_mut().invalidate_cache();
            return;
        }
        let next_idx = if step && !self.find_matches.hits.is_empty() {
            if forward {
                (self.find_matches.current + 1) % hits.len()
            } else if self.find_matches.current == 0 {
                hits.len() - 1
            } else {
                self.find_matches.current - 1
            }
        } else {
            0
        };
        let target = hits.get(next_idx).copied();
        let _ = self.active_mut().browser.set_root_selection(target);
        if let Some((slot, _, _)) = target
            && let Ok(Some(bounds)) = self.active_mut().browser.node_bounds_in_root(slot)
        {
            let root = self.active_mut().browser.root_frame();
            let (sx, sy) = self
                .active_mut()
                .browser
                .frame_scroll(root)
                .unwrap_or((0, 0));
            let page_h = f64::from(self.page_height_pts());
            let top = f64::from(bounds.y);
            let bottom = top + f64::from(bounds.height);
            let view_top = f64::from(sy);
            if top < view_top || bottom > view_top + page_h {
                #[allow(clippy::cast_possible_truncation)]
                let target_y = (top - page_h * 0.35).max(0.0).round() as i32;
                let _ = self.active_mut().browser.sync_root_scroll(sx, target_y);
            }
        }
        self.find_matches = FindMatches {
            hits,
            current: next_idx,
        };
        self.active_mut().invalidate_cache();
    }

    fn focus_omnibox_select_all(&mut self, window: &mut Window) -> Result<(), String> {
        let url = if self.active().url == "about:newtab" {
            String::new()
        } else {
            self.active().url.clone()
        };
        self.omnibox.focus_and_select_all(&url);
        self.focus = InputFocus::Omnibox;
        self.status.clear();
        self.present(window)
    }

    fn handle_chrome_click(
        &mut self,
        x: f64,
        y: f64,
        click_count: usize,
        window: &mut Window,
    ) -> Result<EventDisposition, String> {
        let state = self.chrome_state();
        let Some(hit) = hit_test_state(&state, x, y) else {
            return Ok(EventDisposition::Handled);
        };
        match hit {
            ChromeHit::TrafficLights => Ok(EventDisposition::ForwardToAppKit),
            ChromeHit::TitlebarDrag => Ok(if click_count >= 2 {
                EventDisposition::PerformZoom
            } else {
                EventDisposition::StartWindowDrag
            }),
            ChromeHit::Tab(_)
            | ChromeHit::CloseTab(_)
            | ChromeHit::NewTab
            | ChromeHit::TabScrollLeft
            | ChromeHit::TabScrollRight => {
                self.handle_tab_strip_click(hit, x, window)?;
                Ok(EventDisposition::Handled)
            }
            _ => {
                self.handle_toolbar_click(hit, window)?;
                Ok(EventDisposition::Handled)
            }
        }
    }

    fn handle_tab_strip_click(
        &mut self,
        hit: ChromeHit,
        x: f64,
        window: &mut Window,
    ) -> Result<(), String> {
        match hit {
            ChromeHit::Tab(idx) => {
                self.set_active(idx);
                self.dragging_tab = Some(TabDrag {
                    index: idx,
                    start_x: x,
                    moved: false,
                });
                self.present(window)
            }
            ChromeHit::CloseTab(idx) => self.close_tab(idx, window),
            ChromeHit::NewTab => self.open_new_tab(window),
            ChromeHit::TabScrollLeft => {
                self.tab_scroll = self.tab_scroll.saturating_sub(1);
                self.present(window)
            }
            ChromeHit::TabScrollRight => {
                self.tab_scroll = self.tab_scroll.saturating_add(1);
                self.present(window)
            }
            _ => Ok(()),
        }
    }

    fn handle_toolbar_click(&mut self, hit: ChromeHit, window: &mut Window) -> Result<(), String> {
        match hit {
            ChromeHit::Back if self.active().browser.history().can_go_back() => {
                self.go_back(window)
            }
            ChromeHit::Forward if self.active().browser.history().can_go_forward() => {
                self.go_forward(window)
            }
            ChromeHit::Reload => {
                if self.active().loading || self.active().unresponsive {
                    self.stop_active_load(window)
                } else {
                    self.reload(false, window)
                }
            }
            ChromeHit::SecurityBadge => {
                SecurityKind::from_url(&self.active().url)
                    .summary_note()
                    .clone_into(&mut self.status);
                self.present(window)
            }
            ChromeHit::ZoomReset => self.adjust_zoom(0, true, window),
            ChromeHit::Address => self.focus_omnibox_select_all(window),
            ChromeHit::About => {
                let _ = window.open_about_panel();
                self.load_url_in_active("about:aux", window)
            }
            ChromeHit::FindInput => {
                self.focus = InputFocus::FindBar;
                self.present(window)
            }
            ChromeHit::FindNext if !self.find_matches.hits.is_empty() => {
                self.run_find(true, true);
                self.present(window)
            }
            ChromeHit::FindPrev if !self.find_matches.hits.is_empty() => {
                self.run_find(false, true);
                self.present(window)
            }
            ChromeHit::FindClose => {
                self.find_open = false;
                self.focus = InputFocus::Page;
                self.find_matches = FindMatches::default();
                let _ = self.active_mut().browser.set_root_selection(None);
                self.active_mut().invalidate_cache();
                self.present(window)
            }
            _ => Ok(()),
        }
    }

    fn handle_page_mouse_down(
        &mut self,
        x: f64,
        y: f64,
        click_count: usize,
        window: &mut Window,
    ) -> Result<(), String> {
        self.focus = InputFocus::Page;
        if x >= f64::from(self.width) - ae_shell::window_chrome::SCROLLBAR_WIDTH {
            self.page_pointer = PagePointerState::Idle;
            let content = self.content_height.get();
            let page_h = f64::from(self.page_height_pts());
            if let Some(offset) = scrollbar_offset_for_click(page_h, content, y) {
                let zoom = f64::from(self.active().zoom_percent) / 100.0;
                #[allow(clippy::cast_possible_truncation)]
                let target_y = (offset / zoom).round() as i32;
                self.active_mut()
                    .browser
                    .scroll_to(0, target_y)
                    .map_err(|error| error.to_string())?;
                self.active_mut().invalidate_for_scroll();
            }
            return self.present(window);
        }
        self.page_pointer = PagePointerState::Pressed;
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation)]
        let (lx, ly) = ((x / zoom) as f32, (y / zoom) as f32);
        let outcome = {
            let Tab {
                browser,
                viewport_renderer,
                ..
            } = self.active_mut();
            match browser.pointer_down_with_renderer(viewport_renderer, lx, ly, click_count) {
                Ok(outcome) => outcome,
                Err(InteractionError::Embed(ae_embed::EmbedError::Session(_))) => {
                    return self.present(window);
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        if outcome.selection_changed || outcome.hit.element.is_some() {
            self.active_mut().invalidate_cache();
        }
        // The hit target the engine just produced is a node slot, which is
        // exactly what the host's `HitTarget` names: the pointer event goes
        // through the contract, not through the document.
        if let Some(slot) = outcome.hit.element {
            let target = ae_embed::host::HitTarget::new(slot.raw_index(), slot.generation());
            let zoom_x = lx.round();
            let zoom_y = ly.round();
            #[allow(clippy::cast_possible_truncation)]
            let (px, py) = (zoom_x as i32, zoom_y as i32);
            match self.active_mut().page.pointer_down(target, px, py) {
                Ok(report) => {
                    self.counters.inputs_delivered =
                        self.counters.inputs_delivered.saturating_add(1);
                    if report.capture_held {
                        self.counters.pointer_captures =
                            self.counters.pointer_captures.saturating_add(1);
                    }
                }
                Err(error) => self.record_host_error("pointer down", &error),
            }
            let _ = &self.active;
        }
        let focus_id = if self.probe.is_some() {
            self.active_mut().browser.focused_dom_id().ok().flatten()
        } else {
            None
        };
        if let Some(probe) = &self.probe {
            *probe.last_click.borrow_mut() = Some(ClickProbe {
                page_point: (f64::from(lx), f64::from(ly)),
                hit_tag: outcome.hit.tag_name.clone(),
                hit_id: outcome.hit.element_id.clone(),
                frame_id: outcome.hit.frame_id,
                bounds: outcome.hit.bounds_in_root,
                focus_id,
            });
        }
        self.present(window)
    }

    /// Records the focus stop an interaction just produced, when probed.
    fn record_focus_probe(&mut self) {
        if self.probe.is_none() {
            return;
        }
        let element = self.active_mut().browser.focused_dom_id().ok().flatten();
        let frame_id = self.active().browser.focused_target().frame_id;
        if let Some(probe) = &self.probe {
            *probe.last_focus.borrow_mut() = Some(FocusProbe { element, frame_id });
        }
    }

    fn handle_page_pointer_move(
        &mut self,
        x: f64,
        y: f64,
        dragging: bool,
        window: &mut Window,
    ) -> Result<(), String> {
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation)]
        let (lx, ly) = ((x / zoom) as f32, (y / zoom) as f32);
        let outcome = {
            let Tab {
                browser,
                viewport_renderer,
                ..
            } = self.active_mut();
            match browser.pointer_move_with_renderer(viewport_renderer, lx, ly, dragging) {
                Ok(outcome) => outcome,
                Err(InteractionError::Embed(ae_embed::EmbedError::Session(_))) => {
                    return Ok(());
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        let link_changed = outcome.hovered_link != self.hovered_page_link;
        if link_changed {
            self.hovered_page_link = outcome.hovered_link;
            if let Some(url) = self.hovered_page_link.as_deref() {
                self.status = truncate(url, 84);
            } else if !self.active().loading {
                self.status.clear();
            }
        }
        if outcome.hover_changed || outcome.selection_changed {
            self.active_mut().invalidate_cache();
            return self.present(window);
        }
        if link_changed {
            return self.present(window);
        }
        Ok(())
    }

    fn handle_page_mouse_up(
        &mut self,
        x: f64,
        y: f64,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation)]
        let (lx, ly) = ((x / zoom) as f32, (y / zoom) as f32);
        let outcome = {
            let Tab {
                browser,
                viewport_renderer,
                ..
            } = self.active_mut();
            match browser.pointer_up_with_renderer(viewport_renderer, lx, ly) {
                Ok(outcome) => outcome,
                Err(InteractionError::Embed(ae_embed::EmbedError::Session(_))) => {
                    return self.present(window);
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        self.finish_activation_navigation(outcome.navigation, modifiers, window)
    }

    fn finish_activation_navigation(
        &mut self,
        navigation: Option<ClickNavigation>,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        if let Some(navigation) = navigation {
            match navigation {
                ClickNavigation::NewTab(target) => {
                    self.active_mut().invalidate_cache();
                    return self.open_url_in_new_tab(&target, window);
                }
                ClickNavigation::Load(target) if modifiers.command() => {
                    self.active_mut().invalidate_cache();
                    return self.open_url_in_new_tab(&target, window);
                }
                ClickNavigation::Load(target) => {
                    // Preserve the cached old page frame while the toolbar loading
                    // indicator animates so clicking a link never re-rasterizes the
                    // outgoing page at 2x Retina right before replacing it.
                    return self.load_url_in_active(&target, window);
                }
                ClickNavigation::Fragment(target) => {
                    self.active_mut().invalidate_for_scroll();
                    return self.navigate_active_fragment(&target, window);
                }
                ClickNavigation::Post {
                    url,
                    body,
                    content_type,
                } => {
                    let lower = url.to_ascii_lowercase();
                    if lower.starts_with("http://") || lower.starts_with("https://") {
                        return self.start_http_navigation(
                            &url,
                            NavigationMethod::Post,
                            Some((body, content_type)),
                            window,
                        );
                    }
                    let token = self
                        .active_mut()
                        .nav
                        .begin(&url, NavigationMethod::Post)
                        .map_err(|error| error.to_string())?;
                    let tab = self.active_mut();
                    tab.last_request_id = Some(token.request_id);
                    tab.loading = true;
                    tab.loading_progress = Some(0.35);
                    let _ = self.present(window);
                    let post_nav = ClickNavigation::Post {
                        url: url.clone(),
                        body,
                        content_type,
                    };
                    match self.navigate_active_to(post_nav) {
                        Ok(()) => {
                            let committed_url = self.active().url.clone();
                            let _ = self.active_mut().nav.commit(
                                token,
                                &committed_url,
                                200,
                                NavigationMethod::Post,
                            );
                        }
                        Err(err) => {
                            let failure = interaction_error_to_navigation_failure(&url, &err);
                            let _ = self.active_mut().nav.fail(token, failure.clone());
                            self.handle_navigation_failure_in_tab(self.active, &failure);
                        }
                    }
                    let tab = self.active_mut();
                    tab.loading = false;
                    tab.loading_progress = None;
                    tab.invalidate_cache();
                }
            }
        } else {
            if let Some(pending_nav) = self.active_mut().browser.take_root_pending_navigation() {
                return self.finish_activation_navigation(Some(pending_nav), modifiers, window);
            }
            if let Some(spa_url) = self.active_mut().browser.sync_root_spa_url() {
                let tab = self.active_mut();
                if let Ok(tok) = tab.nav.begin(&spa_url, NavigationMethod::Get) {
                    let _ = tab.nav.commit(tok, &spa_url, 200, NavigationMethod::Get);
                }
                tab.url.clone_from(&spa_url);
                self.counters.navigations = self.counters.navigations.saturating_add(1);
                if self.trace.is_some() {
                    let ids = self.active_trace_ids();
                    self.record_trace(
                        ids,
                        &TraceEvent::NavigationCommit {
                            url: RedactedUrl::from_raw(&spa_url),
                            same_document: true,
                            restored_from_bfcache: false,
                        },
                    );
                }
            }
            self.active_mut().invalidate_cache();
        }
        self.present(window)
    }

    fn handle_key_down(
        &mut self,
        text: &str,
        unmodified: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        if modifiers.command() {
            return self.handle_command_shortcut(unmodified, key_code, modifiers, window);
        }
        if modifiers.control() && key_code == KeyCode::Tab {
            let len = self.tabs.len();
            if len > 1 {
                let next = if modifiers.shift() {
                    (self.active + len - 1) % len
                } else {
                    (self.active + 1) % len
                };
                self.set_active(next);
                return self.present(window);
            }
            return Ok(());
        }
        match self.focus {
            InputFocus::FindBar => self.handle_find_key(text, key_code, modifiers, window),
            InputFocus::Omnibox => self.handle_omnibox_key(text, key_code, modifiers, window),
            InputFocus::Page => self.handle_page_key(text, key_code, modifiers, window),
        }
    }

    fn cycle_tab(&mut self, forward: bool, window: &mut Window) -> Result<(), String> {
        let len = self.tabs.len();
        if len > 1 {
            let next = if forward {
                (self.active + 1) % len
            } else {
                (self.active + len - 1) % len
            };
            self.set_active(next);
            return self.present(window);
        }
        Ok(())
    }

    fn handle_focused_command_shortcut(
        &mut self,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<bool, String> {
        let focused_text_entry =
            self.focus == InputFocus::Page && self.active_mut().browser.is_focused_text_entry();
        match (self.focus, key_code) {
            (InputFocus::Omnibox, KeyCode::Left) => {
                self.omnibox.move_home(modifiers.shift());
                self.present(window)?;
                Ok(true)
            }
            (InputFocus::Omnibox, KeyCode::Right) => {
                self.omnibox.move_end(modifiers.shift());
                self.present(window)?;
                Ok(true)
            }
            (InputFocus::Omnibox, KeyCode::Backspace) => {
                self.omnibox.delete_to_start();
                self.present(window)?;
                Ok(true)
            }
            (InputFocus::FindBar, KeyCode::Backspace) => {
                self.find_edit.delete_to_start();
                self.run_find(true, false);
                self.present(window)?;
                Ok(true)
            }
            (InputFocus::Page, KeyCode::Left) if focused_text_entry => {
                let _ = self
                    .active_mut()
                    .browser
                    .move_caret_in_focused(CaretMove::Home, modifiers.shift());
                self.present(window)?;
                Ok(true)
            }
            (InputFocus::Page, KeyCode::Right) if focused_text_entry => {
                let _ = self
                    .active_mut()
                    .browser
                    .move_caret_in_focused(CaretMove::End, modifiers.shift());
                self.present(window)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn handle_command_shortcut(
        &mut self,
        unmodified: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        if self.handle_focused_command_shortcut(key_code, modifiers, window)? {
            return Ok(());
        }
        let lower = unmodified.to_ascii_lowercase();
        let ch = lower.chars().next();
        match (ch, key_code) {
            (Some('q'), _) => {
                self.should_close = true;
                let _ = window.request_close();
                Ok(())
            }
            (Some('h'), _) => {
                let _ = window.hide_app();
                Ok(())
            }
            (Some('m'), _) => {
                let _ = window.miniaturize();
                Ok(())
            }
            (Some('l'), _) => self.focus_omnibox_select_all(window),
            (Some('t'), _) if modifiers.shift() => self.reopen_closed_tab(window),
            (Some('t'), _) => self.open_new_tab(window),
            (Some('n'), _) => {
                spawn_new_window();
                Ok(())
            }
            (Some('w'), _) => {
                let idx = self.active;
                self.close_tab(idx, window)
            }
            (Some('r'), _) => self.reload(modifiers.shift(), window),
            (Some('.'), _) if self.active().loading || self.active().unresponsive => {
                self.stop_active_load(window)
            }
            (Some('f'), _) => {
                self.find_open = true;
                self.focus = InputFocus::FindBar;
                self.present(window)
            }
            (Some('g'), _) if self.find_open && !self.find_edit.text.is_empty() => {
                self.run_find(!modifiers.shift(), true);
                self.present(window)
            }
            (Some('=' | '+'), _) => self.adjust_zoom(10, false, window),
            (Some('-'), _) => self.adjust_zoom(-10, false, window),
            (Some('0'), _) => self.adjust_zoom(0, true, window),
            (Some('{' | '['), _) if modifiers.shift() => self.cycle_tab(false, window),
            (Some('}' | ']'), _) if modifiers.shift() => self.cycle_tab(true, window),
            (_, KeyCode::Left) if modifiers.shift() && self.focus == InputFocus::Page => {
                self.reorder_active_tab(-1, window)
            }
            (_, KeyCode::Right) if modifiers.shift() && self.focus == InputFocus::Page => {
                self.reorder_active_tab(1, window)
            }
            (Some('['), _) | (_, KeyCode::Left)
                if !modifiers.shift() && self.active().browser.history().can_go_back() =>
            {
                self.go_back(window)
            }
            (Some(']'), _) | (_, KeyCode::Right)
                if !modifiers.shift() && self.active().browser.history().can_go_forward() =>
            {
                self.go_forward(window)
            }
            (Some(digit @ '1'..='9'), _) => {
                let idx = if digit == '9' {
                    self.tabs.len().saturating_sub(1)
                } else {
                    usize::from(digit as u8 - b'1')
                };
                if idx < self.tabs.len() {
                    self.set_active(idx);
                    return self.present(window);
                }
                Ok(())
            }
            (Some('a'), _) => self.handle_select_all(window),
            (Some('c'), _) => self.handle_copy(window),
            (Some('x'), _) => self.handle_cut(window),
            (Some('v'), _) => self.handle_paste(window),
            _ => Ok(()),
        }
    }

    fn handle_select_all(&mut self, window: &mut Window) -> Result<(), String> {
        match self.focus {
            InputFocus::Omnibox => {
                self.omnibox.select_all();
                self.present(window)
            }
            InputFocus::FindBar => {
                self.find_edit.select_all();
                self.present(window)
            }
            InputFocus::Page => {
                if self
                    .active_mut()
                    .browser
                    .select_all_in_root()
                    .unwrap_or(false)
                {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                Ok(())
            }
        }
    }

    fn focus_trace_label(&self) -> &'static str {
        match self.focus {
            InputFocus::Page => "page",
            InputFocus::Omnibox => "omnibox",
            InputFocus::FindBar => "find_bar",
        }
    }

    fn record_clipboard_trace(&mut self, action: &'static str, text: &str, blocked_secure: bool) {
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            let focus = self.focus_trace_label();
            self.record_trace(
                ids,
                &TraceEvent::InputClipboard {
                    action,
                    focus,
                    text: RedactedTextMeta::from_text(text, blocked_secure),
                    blocked_secure,
                },
            );
        }
    }

    fn handle_copy(&mut self, window: &mut Window) -> Result<(), String> {
        if self.focus == InputFocus::Omnibox {
            let text = self
                .omnibox
                .selected_text()
                .unwrap_or_else(|| self.omnibox.text.clone());
            self.record_clipboard_trace("copy", &text, false);
            if let Err(err) = clipboard::write_text(&text) {
                self.status = truncate(&err, 64);
                return self.present(window);
            }
            return Ok(());
        }
        if self.focus == InputFocus::FindBar && !self.find_edit.text.is_empty() {
            let text = self
                .find_edit
                .selected_text()
                .unwrap_or_else(|| self.find_edit.text.clone());
            self.record_clipboard_trace("copy", &text, false);
            let _ = clipboard::write_text(&text);
            return Ok(());
        }
        let outcome = self
            .active_mut()
            .browser
            .copy_root_selection_or_control_checked()
            .unwrap_or_default();
        self.record_clipboard_trace("copy", &outcome.text, outcome.blocked_secure);
        if outcome.blocked_secure {
            "Copy disabled in password field".clone_into(&mut self.status);
            return self.present(window);
        }
        if !outcome.text.is_empty() {
            let _ = clipboard::write_text(&outcome.text);
        }
        Ok(())
    }

    fn handle_cut(&mut self, window: &mut Window) -> Result<(), String> {
        if self.focus == InputFocus::Omnibox {
            let text = self
                .omnibox
                .selected_text()
                .unwrap_or_else(|| self.omnibox.text.clone());
            if !text.is_empty() {
                self.record_clipboard_trace("cut", &text, false);
                let _ = clipboard::write_text(&text);
                if !self.omnibox.delete_selection() {
                    self.omnibox.text.clear();
                    self.omnibox.caret = 0;
                }
                return self.present(window);
            }
            return Ok(());
        }
        if self.focus == InputFocus::FindBar && !self.find_edit.text.is_empty() {
            let text = self
                .find_edit
                .selected_text()
                .unwrap_or_else(|| self.find_edit.text.clone());
            self.record_clipboard_trace("cut", &text, false);
            let _ = clipboard::write_text(&text);
            if !self.find_edit.delete_selection() {
                self.find_edit.text.clear();
                self.find_edit.caret = 0;
            }
            self.run_find(true, false);
            return self.present(window);
        }
        let outcome = self
            .active_mut()
            .browser
            .cut_in_focused()
            .unwrap_or_default();
        self.record_clipboard_trace("cut", &outcome.text, outcome.blocked_secure);
        if outcome.blocked_secure {
            "Cut disabled in password field".clone_into(&mut self.status);
            return self.present(window);
        }
        if !outcome.text.is_empty() {
            let _ = clipboard::write_text(&outcome.text);
            self.active_mut().invalidate_cache();
            return self.present(window);
        }
        Ok(())
    }

    fn handle_paste(&mut self, window: &mut Window) -> Result<(), String> {
        let Ok(pasted) = clipboard::read_text() else {
            return Ok(());
        };
        let clean: String = pasted.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return Ok(());
        }
        let is_secure =
            self.focus == InputFocus::Page && self.active_mut().browser.is_focused_secure_field();
        self.record_clipboard_trace("paste", &clean, is_secure);
        match self.focus {
            InputFocus::Omnibox => {
                self.omnibox.insert_str(&clean);
                self.present(window)
            }
            InputFocus::FindBar => {
                self.find_edit.insert_str(&clean);
                self.run_find(true, false);
                self.present(window)
            }
            InputFocus::Page => {
                if self.active_mut().browser.type_into_focused(&clean).is_ok() {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                Ok(())
            }
        }
    }

    fn handle_ime_preedit(
        &mut self,
        text: &str,
        selection_utf16: (u32, u32),
        window: &mut Window,
    ) -> Result<(), String> {
        let is_secure =
            self.focus == InputFocus::Page && self.active_mut().browser.is_focused_secure_field();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            let focus = self.focus_trace_label();
            self.record_trace(
                ids,
                &TraceEvent::InputIme {
                    phase: "preedit",
                    focus,
                    text: RedactedTextMeta::from_text(text, is_secure),
                },
            );
        }
        match self.focus {
            InputFocus::Omnibox => {
                self.omnibox.set_marked_text(text);
                self.present(window)
            }
            InputFocus::FindBar => {
                self.find_edit.set_marked_text(text);
                self.run_find(true, false);
                self.present(window)
            }
            InputFocus::Page => {
                if self
                    .active_mut()
                    .browser
                    .ime_preedit_in_focused(text, selection_utf16)
                    .is_ok()
                {
                    // Marked text ownership is the composition's, not the
                    // page's: the host records the same marked string, and an
                    // `ImeStart` is opened when none is active yet.
                    self.record_host_marked_text(text);
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                Ok(())
            }
        }
    }

    fn handle_ime_commit(&mut self, text: &str, window: &mut Window) -> Result<(), String> {
        let is_secure =
            self.focus == InputFocus::Page && self.active_mut().browser.is_focused_secure_field();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            let focus = self.focus_trace_label();
            self.record_trace(
                ids,
                &TraceEvent::InputIme {
                    phase: "commit",
                    focus,
                    text: RedactedTextMeta::from_text(text, is_secure),
                },
            );
        }
        match self.focus {
            InputFocus::Omnibox => {
                self.omnibox.commit_marked_text(Some(text));
                self.present(window)
            }
            InputFocus::FindBar => {
                self.find_edit.commit_marked_text(Some(text));
                self.run_find(true, false);
                self.present(window)
            }
            InputFocus::Page => {
                if self
                    .active_mut()
                    .browser
                    .ime_commit_in_focused(Some(text))
                    .is_ok()
                {
                    let _ = self.active_mut().page.ime_commit();
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                Ok(())
            }
        }
    }

    fn handle_ime_cancel(&mut self, window: &mut Window) -> Result<(), String> {
        let is_secure =
            self.focus == InputFocus::Page && self.active_mut().browser.is_focused_secure_field();
        if self.trace.is_some() {
            let ids = self.active_trace_ids();
            let focus = self.focus_trace_label();
            self.record_trace(
                ids,
                &TraceEvent::InputIme {
                    phase: "cancel",
                    focus,
                    text: RedactedTextMeta::from_text("", is_secure),
                },
            );
        }
        match self.focus {
            InputFocus::Omnibox => {
                if self.omnibox.cancel_marked_text() {
                    return self.present(window);
                }
                Ok(())
            }
            InputFocus::FindBar => {
                if self.find_edit.cancel_marked_text() {
                    self.run_find(true, false);
                    return self.present(window);
                }
                Ok(())
            }
            InputFocus::Page => {
                if self
                    .active_mut()
                    .browser
                    .ime_cancel_in_focused()
                    .unwrap_or(false)
                {
                    let _ = self.active_mut().page.ime_cancel();
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                Ok(())
            }
        }
    }

    fn handle_find_key(
        &mut self,
        text: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        match key_code {
            KeyCode::Escape if self.find_edit.has_marked_text() => {
                let _ = self.find_edit.cancel_marked_text();
                self.run_find(true, false);
                return self.present(window);
            }
            KeyCode::Escape => {
                self.find_open = false;
                self.focus = InputFocus::Page;
                self.find_matches = FindMatches::default();
                let _ = self.active_mut().browser.set_root_selection(None);
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            KeyCode::Enter if self.find_edit.has_marked_text() => {
                self.find_edit.commit_marked_text(None);
                self.run_find(true, false);
                return self.present(window);
            }
            KeyCode::Enter => {
                self.run_find(!modifiers.shift(), true);
                return self.present(window);
            }
            KeyCode::Backspace => {
                self.find_edit.backspace();
                self.run_find(true, false);
                return self.present(window);
            }
            KeyCode::ForwardDelete => {
                self.find_edit.delete_forward();
                self.run_find(true, false);
                return self.present(window);
            }
            KeyCode::Left => {
                self.find_edit.move_left(modifiers.shift());
                return self.present(window);
            }
            KeyCode::Right => {
                self.find_edit.move_right(modifiers.shift());
                return self.present(window);
            }
            _ => {
                let printable = ae_shell::printable_key_text(text);
                if !printable.is_empty() {
                    self.find_edit.insert_str(&printable);
                    self.run_find(true, false);
                    return self.present(window);
                }
            }
        }
        Ok(())
    }

    fn handle_omnibox_key(
        &mut self,
        text: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        let extend = modifiers.shift();
        match key_code {
            KeyCode::Enter if self.omnibox.has_marked_text() => {
                self.omnibox.commit_marked_text(None);
                return self.present(window);
            }
            KeyCode::Enter => return self.commit_address(window),
            KeyCode::Escape if self.omnibox.has_marked_text() => {
                let _ = self.omnibox.cancel_marked_text();
                return self.present(window);
            }
            KeyCode::Escape => {
                self.focus = InputFocus::Page;
                self.status.clear();
                return self.present(window);
            }
            KeyCode::Backspace if modifiers.option() => {
                self.omnibox.delete_word_backward();
                return self.present(window);
            }
            KeyCode::Backspace => {
                self.omnibox.backspace();
                return self.present(window);
            }
            KeyCode::ForwardDelete if modifiers.option() => {
                self.omnibox.delete_word_forward();
                return self.present(window);
            }
            KeyCode::ForwardDelete => {
                self.omnibox.delete_forward();
                return self.present(window);
            }
            KeyCode::Left if modifiers.option() => {
                self.omnibox.move_word_left(extend);
                return self.present(window);
            }
            KeyCode::Left => {
                self.omnibox.move_left(extend);
                return self.present(window);
            }
            KeyCode::Right if modifiers.option() => {
                self.omnibox.move_word_right(extend);
                return self.present(window);
            }
            KeyCode::Right => {
                self.omnibox.move_right(extend);
                return self.present(window);
            }
            KeyCode::Character('a' | 'A') if modifiers.control() => {
                self.omnibox.move_home(extend);
                return self.present(window);
            }
            KeyCode::Character('e' | 'E') if modifiers.control() => {
                self.omnibox.move_end(extend);
                return self.present(window);
            }
            KeyCode::Character('k' | 'K') if modifiers.control() => {
                self.omnibox.delete_to_end();
                return self.present(window);
            }
            KeyCode::Home | KeyCode::Up => {
                self.omnibox.move_home(extend);
                return self.present(window);
            }
            KeyCode::End | KeyCode::Down => {
                self.omnibox.move_end(extend);
                return self.present(window);
            }
            _ => {
                let printable = ae_shell::printable_key_text(text);
                let control_count = text.chars().filter(|c| c.is_control()).count();
                self.counters.refused_chars = self
                    .counters
                    .refused_chars
                    .saturating_add(u64::try_from(control_count).unwrap_or(0));
                if !printable.is_empty() {
                    self.omnibox.insert_str(&printable);
                    return self.present(window);
                }
            }
        }
        Ok(())
    }

    fn handle_page_escape(&mut self, window: &mut Window) -> Result<(), String> {
        if self.active_mut().browser.has_marked_text() {
            return self.handle_ime_cancel(window);
        }
        if self.context_menu.is_some() {
            self.context_menu = None;
            return self.present(window);
        }
        if self.active().loading || self.active().unresponsive {
            return self.stop_active_load(window);
        }
        if self.find_open {
            self.find_open = false;
            self.find_matches = FindMatches::default();
            let _ = self.active_mut().browser.set_root_selection(None);
            self.active_mut().invalidate_cache();
            return self.present(window);
        }
        if self
            .active_mut()
            .browser
            .clear_active_selection()
            .unwrap_or(false)
        {
            self.active_mut().invalidate_cache();
            return self.present(window);
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn handle_page_key(
        &mut self,
        text: &str,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        let focused_text_entry = self.active_mut().browser.is_focused_text_entry();
        let marked_text = self.active_mut().browser.has_marked_text();
        match key_code {
            KeyCode::Escape => return self.handle_page_escape(window),
            KeyCode::Tab => {
                let res = if modifiers.shift() {
                    self.active_mut().browser.tab_prev()
                } else {
                    self.active_mut().browser.tab_next()
                };
                if let Err(err) = res {
                    self.status = truncate(&err.to_string(), 64);
                }
                self.active_mut().invalidate_cache();
                return self.present(window);
            }
            KeyCode::Backspace => {
                if self.active_mut().browser.backspace_in_focused().is_ok() {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                return Ok(());
            }
            KeyCode::ForwardDelete => {
                if self
                    .active_mut()
                    .browser
                    .delete_forward_in_focused()
                    .is_ok()
                {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                return Ok(());
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End if focused_text_entry => {
                let dir = match key_code {
                    KeyCode::Left => CaretMove::Left,
                    KeyCode::Right => CaretMove::Right,
                    KeyCode::Home => CaretMove::Home,
                    _ => CaretMove::End,
                };
                let _ = self
                    .active_mut()
                    .browser
                    .move_caret_in_focused(dir, modifiers.shift());
                return self.present(window);
            }
            KeyCode::Enter if marked_text => {
                if self
                    .active_mut()
                    .browser
                    .ime_commit_in_focused(None)
                    .is_ok()
                {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
                return Ok(());
            }
            KeyCode::Enter => {
                let nav = self
                    .active_mut()
                    .browser
                    .activate_focused_with_key(true)
                    .ok()
                    .flatten();
                return self.finish_activation_navigation(nav, modifiers, window);
            }
            KeyCode::Space if !focused_text_entry => {
                if let Ok(nav) = self.active_mut().browser.activate_focused_with_key(false)
                    && nav.is_some()
                {
                    return self.finish_activation_navigation(nav, modifiers, window);
                }
                if self.active_mut().browser.focused_element_id().is_some() {
                    self.active_mut().invalidate_cache();
                    return self.present(window);
                }
            }
            _ => {}
        }

        let printable = ae_shell::printable_key_text(text);
        if !printable.is_empty()
            && self
                .active_mut()
                .browser
                .type_into_focused(&printable)
                .is_ok()
        {
            // Printable text is the host's `Text` event; the modifiers travel
            // with non-printing keys only.
            match self.active_mut().page.text(&printable) {
                Ok(_) => {
                    self.counters.inputs_delivered =
                        self.counters.inputs_delivered.saturating_add(1);
                }
                Err(error) => self.record_host_error("text", &error),
            }
            self.active_mut().invalidate_cache();
            return self.present(window);
        }

        if let Some(name) = host_key_name(key_code) {
            let host_mods = host_modifiers(modifiers);
            match self.active_mut().page.key(name, host_mods) {
                Ok(_) => {
                    self.counters.inputs_delivered =
                        self.counters.inputs_delivered.saturating_add(1);
                }
                Err(error) => self.record_host_error("key", &error),
            }
        }
        self.handle_page_scroll_key(key_code, modifiers, window)
    }

    fn handle_page_scroll_key(
        &mut self,
        key_code: KeyCode,
        modifiers: Modifiers,
        window: &mut Window,
    ) -> Result<(), String> {
        let page_step =
            (f32::from(u16::try_from(self.page_height_pts()).unwrap_or(600)) * 0.85).max(120.0);
        let dy = match key_code {
            KeyCode::Space => {
                if modifiers.shift() {
                    -page_step
                } else {
                    page_step
                }
            }
            KeyCode::PageDown => page_step,
            KeyCode::PageUp => -page_step,
            KeyCode::Down => 64.0,
            KeyCode::Up => -64.0,
            KeyCode::Home => {
                let _ = self.active_mut().browser.scroll_to(0, 0);
                self.active_mut().invalidate_for_scroll();
                return self.present(window);
            }
            KeyCode::End => {
                #[allow(clippy::cast_possible_truncation)]
                let max_y = self.content_height.get().round() as i32;
                let _ = self.active_mut().browser.scroll_to(0, max_y);
                self.active_mut().invalidate_for_scroll();
                return self.present(window);
            }
            _ => return Ok(()),
        };
        if self
            .active_mut()
            .browser
            .scroll_at(20.0, 20.0, 0.0, dy)
            .is_ok()
        {
            self.active_mut().invalidate_for_scroll();
            return self.present(window);
        }
        Ok(())
    }

    fn scroll_tab_strip(&mut self, dx: f64, dy: f64, window: &mut Window) -> Result<(), String> {
        let layout =
            compute_tab_strip_layout(f64::from(self.width), self.tabs.len(), self.tab_scroll);
        if layout.has_overflow {
            let delta = if dx.abs() > dy.abs() { dx } else { dy };
            let max_scroll = self.tabs.len().saturating_sub(layout.visible_count);
            if delta < -2.0 && self.tab_scroll < max_scroll {
                self.tab_scroll += 1;
                self.present(window)?;
            } else if delta > 2.0 && self.tab_scroll > 0 {
                self.tab_scroll -= 1;
                self.present(window)?;
            }
        }
        Ok(())
    }

    fn handle_drag(&mut self, x: f64, window: &mut Window) -> Result<(), String> {
        let Some(mut drag) = self.dragging_tab else {
            return Ok(());
        };
        if !drag.moved && (x - drag.start_x).abs() < 8.0 {
            return Ok(());
        }
        drag.moved = true;
        let layout =
            compute_tab_strip_layout(f64::from(self.width), self.tabs.len(), self.tab_scroll);
        let rel = ((x - layout.strip_left) / (layout.tab_width + 4.0)).floor();
        #[allow(clippy::cast_possible_truncation)]
        let rel_i = rel as isize;
        let max_idx = self.tabs.len().saturating_sub(1).cast_signed();
        #[allow(clippy::cast_sign_loss)]
        let target = (layout.first_visible.cast_signed() + rel_i).clamp(0, max_idx) as usize;
        if target != drag.index && target < self.tabs.len() {
            self.tabs.swap(drag.index, target);
            self.active = target;
            drag.index = target;
            self.dragging_tab = Some(drag);
            return self.present(window);
        }
        self.dragging_tab = Some(drag);
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32, window: &mut Window) -> Result<(), String> {
        self.width = width.max(320);
        self.height = height.max(160);
        let page_h = self.page_height_pts();
        let zoom = f64::from(self.active().zoom_percent) / 100.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lw = ((f64::from(self.width) / zoom).round() as u32).max(64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lh = ((f64::from(page_h) / zoom).round() as u32).max(64);
        self.active_mut()
            .browser
            .resize_root_frame(lw, lh)
            .map_err(|error| error.to_string())?;
        self.active_mut().invalidate_cache();
        self.ensure_active_tab_visible();
        self.resize_active_surface(window)?;
        self.present(window)
    }

    /// Re-binds the active surface at the new content geometry.
    ///
    /// The host mints a new generation, so a frame produced for the old extent
    /// is rejected as stale instead of stretched over the new one.
    fn resize_active_surface(&mut self, window: &mut Window) -> Result<(), String> {
        let Some(previous) = self.active().page.surface_generation() else {
            return Ok(());
        };
        let descriptor = Window::surface_descriptor_for(
            f64::from(self.width),
            f64::from(self.height),
            self.dpr,
            ae_embed::host::ColourSpace::Srgb,
            self.visibility.should_paint(),
        )
        .or_else(|_| {
            window.surface_descriptor(
                ae_embed::host::ColourSpace::Srgb,
                self.visibility.should_paint(),
            )
        })
        .map_err(|error| error.to_string())?;
        let view = SurfaceView::new(self.active().id);
        let tab = self.active_mut();
        match tab.page.resize_surface(descriptor) {
            Ok(generation) => {
                self.counters.surfaces_attached = self.counters.surfaces_attached.saturating_add(1);
                window
                    .resize_surface(view, previous, generation, descriptor)
                    .map_err(|error| error.to_string())
            }
            Err(error) => {
                self.record_host_error("surface resize", &error);
                Ok(())
            }
        }
    }
}

fn handle_mouse_moved(
    session: &mut Session,
    point: ContentPoint,
    total_h: f64,
    chrome_h: f64,
    handle: &mut Window,
) -> Result<EventDisposition, String> {
    let (x, y) = ae_appkit::content_point_to_css(point, total_h);
    if let Some(menu) = &mut session.context_menu {
        let next = menu.hit_test(x, y, f64::from(session.width), f64::from(session.height));
        if next != menu.hovered {
            menu.hovered = next;
            session.present(handle)?;
        }
        return Ok(EventDisposition::Handled);
    }
    let next_hover = if y < chrome_h {
        let state = session.chrome_state();
        match hit_test_state(&state, x, y) {
            Some(ChromeHit::TrafficLights | ChromeHit::TitlebarDrag) => None,
            other => other,
        }
    } else {
        None
    };
    if next_hover != session.hovered {
        session.hovered = next_hover;
        if y < chrome_h && session.hovered_page_link.take().is_some() && !session.active().loading {
            session.status.clear();
        }
        session.present(handle)?;
    }
    if y >= chrome_h {
        session.handle_page_pointer_move(x, y - chrome_h, false, handle)?;
    }
    Ok(EventDisposition::ForwardToAppKit)
}

fn detect_motion_preference() -> MotionPreference {
    if let Ok(val) = std::env::var("AUX_REDUCED_MOTION") {
        let trimmed = val.trim();
        if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
            return MotionPreference::Reduced;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("/usr/bin/defaults")
            .args(["read", "com.apple.universalaccess", "reduceMotion"])
            .output()
            && output.status.success()
            && String::from_utf8_lossy(&output.stdout).trim() == "1"
        {
            return MotionPreference::Reduced;
        }
    }
    MotionPreference::Full
}

fn interaction_error_to_navigation_failure(url: &str, err: &InteractionError) -> NavigationFailure {
    match err {
        InteractionError::Kernel(_) => NavigationFailure::RendererLoss {
            url: url.to_owned(),
            detail: err.to_string(),
        },
        InteractionError::Render(_) | InteractionError::Compositor(_) => NavigationFailure::Paint {
            url: url.to_owned(),
            detail: err.to_string(),
        },
        InteractionError::Network(_) => NavigationFailure::Network {
            kind: NetworkFailureKind::OfflineOrUnreachable,
            url: url.to_owned(),
            detail: err.to_string(),
        },
        InteractionError::Dom(_)
        | InteractionError::Embed(_)
        | InteractionError::History(_)
        | InteractionError::InvalidState(_) => NavigationFailure::Content {
            kind: ContentFailureKind::ParseFailed,
            url: url.to_owned(),
            detail: err.to_string(),
        },
    }
}

const fn failure_http_status(failure: &NavigationFailure) -> Option<u16> {
    match failure {
        NavigationFailure::HttpErrorStatus { status, .. } => Some(*status),
        _ => None,
    }
}

fn is_same_document_fragment(current_url: &str, target_url: &str) -> bool {
    let Some((target_base, _)) = target_url.split_once('#') else {
        return false;
    };
    let current_base = current_url.split('#').next().unwrap_or(current_url);
    !target_base.is_empty() && target_base == current_base
}

fn page_render_dimensions(width: u32, page_h: u32, dpr: f64, zoom_percent: u32) -> (f64, f64, f64) {
    let scale = (f64::from(zoom_percent) / 100.0).clamp(0.5, 2.5);
    let logical_w = (f64::from(width) / scale).max(64.0);
    let logical_h = (f64::from(page_h) / scale).max(64.0);
    let effective_dpr = if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    };
    let device_scale = (effective_dpr * scale).clamp(1.0, 4.0);
    (logical_w, logical_h, device_scale)
}

fn build_page_render_options(
    tab: &Tab,
    width: u32,
    page_h_pts: u32,
    dpr: f64,
) -> ae_shell_headless::render::RenderOptions {
    let (logical_w, logical_h, device_scale) =
        page_render_dimensions(width, page_h_pts, dpr, tab.zoom_percent);
    let mut options = ae_shell_headless::render::RenderOptions::new(logical_w);
    options.viewport_height = logical_h;
    options.device_scale = device_scale;
    options.canvas_covers_viewport = true;
    options.system_fonts = true;
    options.subresource_cache = Some(tab.subresource_cache.clone());
    if tab.url.starts_with("http://") || tab.url.starts_with("https://") {
        options.document_url = Some(tab.url.clone());
        options.non_blocking_subresources = true;
    } else {
        options.document_dir.clone_from(&tab.base_dir);
    }
    options
}

/// Resizes/upscales `page` (`1x` or `zoom`-sized) into `(target_w, target_h)` and
/// stacks it directly below `chrome`.
#[derive(Clone, Copy)]
struct PresentFrameInput<'a> {
    active_tab: usize,
    chrome_gen: u64,
    page_gen: u64,
    chrome: &'a Image,
    page: &'a Image,
    target_w: u32,
    target_page_h: u32,
    page_h_pts: u32,
    content_height_pts: f64,
    scroll_px: (i32, i32),
    scroll_y_pts: f64,
    dpr: f64,
    theme: ThemeMode,
    damage_path: RenderPath,
    dirty_rects: &'a [DamageRect],
    context_overlay: Option<&'a (u32, u32, Image)>,
}

impl PresentBuffer {
    fn update(
        &mut self,
        input: PresentFrameInput<'_>,
        force_upload: bool,
    ) -> Result<PresentOutcome, String> {
        if input.chrome.width != input.target_w {
            return Err(format!(
                "chrome width {} does not match target {}",
                input.chrome.width, input.target_w
            ));
        }
        let chrome_h = input.chrome.height;
        let total_h = chrome_h.saturating_add(input.target_page_h);
        let has_menu = input.context_overlay.is_some();

        let sb_changed = self.sync_cached_scrollbar(&input, chrome_h);

        let same_surface = self.surface_valid
            && self.width == input.target_w
            && self.height == total_h
            && self.chrome_height == chrome_h
            && self.last_tab == input.active_tab
            && !has_menu
            && !self.had_context_menu
            && input.page.width == input.target_w
            && input.page.height == input.target_page_h;

        let chrome_changed = input.chrome_gen != self.last_chrome_gen;
        let same_scroll = input.scroll_px == self.last_scroll;
        let page_same_gen = input.page_gen == self.last_page_gen;
        let page_unchanged =
            same_surface && same_scroll && (page_same_gen || input.damage_path == RenderPath::NoOp);
        if page_unchanged && !chrome_changed && !sb_changed {
            self.last_page_gen = input.page_gen;
            if force_upload {
                self.patch_union = None;
                return Ok(PresentOutcome::Full);
            }
            return Ok(PresentOutcome::Unchanged);
        }

        let can_dirty_patch = same_surface
            && same_scroll
            && (page_same_gen
                || input.damage_path == RenderPath::NoOp
                || (input.damage_path == RenderPath::Incremental && !input.dirty_rects.is_empty()));

        if can_dirty_patch {
            let frame_dirty = self.apply_dirty_patch(
                &input,
                chrome_h,
                chrome_changed,
                sb_changed,
                !page_same_gen,
            );
            self.last_chrome_gen = input.chrome_gen;
            self.last_page_gen = input.page_gen;
            if force_upload {
                self.patch_union = None;
                return Ok(PresentOutcome::Full);
            }
            let Some(frame_rect) = frame_dirty else {
                return Ok(PresentOutcome::Unchanged);
            };
            if let Some(patch_rect) = self.prepare_sublayer_patch(frame_rect, input.dpr) {
                return Ok(PresentOutcome::Patch(patch_rect));
            }
            self.patch_union = None;
            return Ok(PresentOutcome::Full);
        }

        self.write_full_bgra(&input, chrome_h, total_h, same_surface, chrome_changed)?;
        self.surface_valid = true;
        self.patch_union = None;
        self.last_chrome_gen = input.chrome_gen;
        self.last_page_gen = input.page_gen;
        self.last_tab = input.active_tab;
        self.last_scroll = input.scroll_px;
        self.had_context_menu = has_menu;
        Ok(PresentOutcome::Full)
    }

    fn prepare_sublayer_patch(
        &mut self,
        frame_rect: (u32, u32, u32, u32),
        dpr: f64,
    ) -> Option<(u32, u32, u32, u32)> {
        let snap = integer_dpr_snap(dpr, self.width, self.height)?;
        let merged = union_rect_opt(self.patch_union, frame_rect);
        let snapped = snap_rect_to_grid(merged, snap, self.width, self.height)?;
        let patch_area = u64::from(snapped.2).saturating_mul(u64::from(snapped.3));
        let full_area = u64::from(self.width).saturating_mul(u64::from(self.height));
        // Promote to a full base-layer flush once accumulated patch area
        // exceeds 25% of the window so the base layer stays fresh.
        if full_area == 0 || patch_area.saturating_mul(4) > full_area {
            return None;
        }
        pack_bgra_subrect(&self.bgra, self.width, snapped, &mut self.patch_scratch);
        self.patch_union = Some(snapped);
        Some(snapped)
    }

    fn sync_cached_scrollbar(&mut self, input: &PresentFrameInput<'_>, chrome_h: u32) -> bool {
        let sb_key: ScrollbarCacheKey = (
            chrome_h,
            input.target_w,
            input.page_h_pts,
            input.content_height_pts.to_bits(),
            input.scroll_y_pts.to_bits(),
            input.dpr.to_bits(),
            input.theme,
        );
        let changed = self
            .scrollbar
            .as_ref()
            .is_none_or(|cached| cached.key != sb_key);
        if changed {
            self.scrollbar = Some(build_cached_scrollbar(
                sb_key,
                input.target_w,
                chrome_h,
                f64::from(input.page_h_pts),
                input.content_height_pts,
                input.scroll_y_pts,
                input.dpr,
                input.theme,
            ));
        }
        changed
    }

    fn restore_scrollbar_region_from_page(
        &mut self,
        page: &Image,
        chrome_h: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        let (ox, oy, ow, oh) = self.scrollbar_drawn_rect.take()?;
        if oy < chrome_h {
            return None;
        }
        let py = oy - chrome_h;
        let rx = ox.min(page.width);
        let ry = py.min(page.height);
        let rw = ow.min(page.width.saturating_sub(rx));
        let rh = oh.min(page.height.saturating_sub(ry));
        if rw == 0 || rh == 0 {
            return None;
        }
        rgba_to_bgra_rect(
            page,
            rx,
            ry,
            rw,
            rh,
            &mut self.bgra,
            self.width,
            rx,
            chrome_h + ry,
        );
        Some((rx, chrome_h + ry, rw, rh))
    }

    fn apply_dirty_patch(
        &mut self,
        input: &PresentFrameInput<'_>,
        chrome_h: u32,
        chrome_changed: bool,
        sb_changed: bool,
        page_changed: bool,
    ) -> Option<(u32, u32, u32, u32)> {
        let mut dirty_bbox: Option<(u32, u32, u32, u32)> = None;
        if chrome_changed && input.target_w > 0 && chrome_h > 0 {
            rgba_to_bgra_rect(
                input.chrome,
                0,
                0,
                input.target_w,
                chrome_h,
                &mut self.bgra,
                self.width,
                0,
                0,
            );
            dirty_bbox = Some(union_rect_opt(dirty_bbox, (0, 0, input.target_w, chrome_h)));
        }
        let mut sb_needs_reblend = sb_changed;
        if sb_changed
            && let Some(restored) = self.restore_scrollbar_region_from_page(input.page, chrome_h)
        {
            dirty_bbox = Some(union_rect_opt(dirty_bbox, restored));
        }
        if page_changed && input.damage_path == RenderPath::Incremental {
            let sb_rect = self
                .scrollbar_drawn_rect
                .or_else(|| self.scrollbar.as_ref().and_then(|s| s.rect));
            for rect in input.dirty_rects {
                let rx = rect.x.min(input.page.width);
                let ry = rect.y.min(input.page.height);
                let rw = rect.width.min(input.page.width.saturating_sub(rx));
                let rh = rect.height.min(input.page.height.saturating_sub(ry));
                if rw == 0 || rh == 0 {
                    continue;
                }
                rgba_to_bgra_rect(
                    input.page,
                    rx,
                    ry,
                    rw,
                    rh,
                    &mut self.bgra,
                    self.width,
                    rx,
                    chrome_h + ry,
                );
                let win_rect = (rx, chrome_h + ry, rw, rh);
                dirty_bbox = Some(union_rect_opt(dirty_bbox, win_rect));
                if let Some(sr) = sb_rect
                    && rects_overlap(win_rect, sr)
                {
                    sb_needs_reblend = true;
                }
            }
        }
        if sb_needs_reblend {
            // Restore any un-patched portion of the translucent scrollbar pill
            // before re-blending so partial dirty-rect overlaps never double-blend.
            if let Some(restored) = self.restore_scrollbar_region_from_page(input.page, chrome_h) {
                dirty_bbox = Some(union_rect_opt(dirty_bbox, restored));
            }
            self.blend_cached_scrollbar();
            if let Some(drawn) = self.scrollbar_drawn_rect {
                dirty_bbox = Some(union_rect_opt(dirty_bbox, drawn));
            }
        }
        dirty_bbox
    }

    fn write_full_bgra(
        &mut self,
        input: &PresentFrameInput<'_>,
        chrome_h: u32,
        total_h: u32,
        same_surface: bool,
        chrome_changed: bool,
    ) -> Result<(), String> {
        let needed_bytes = usize::try_from(input.target_w)
            .unwrap_or(0)
            .saturating_mul(usize::try_from(total_h).unwrap_or(0))
            .saturating_mul(4);
        if self.bgra.len() != needed_bytes {
            self.bgra.resize(needed_bytes, 0);
        }
        self.width = input.target_w;
        self.height = total_h;
        self.chrome_height = chrome_h;

        if !same_surface || chrome_changed {
            rgba_to_bgra_rect(
                input.chrome,
                0,
                0,
                input.target_w,
                chrome_h,
                &mut self.bgra,
                self.width,
                0,
                0,
            );
        }
        if input.page.width == input.target_w && input.page.height == input.target_page_h {
            rgba_to_bgra_rect(
                input.page,
                0,
                0,
                input.target_w,
                input.target_page_h,
                &mut self.bgra,
                self.width,
                0,
                chrome_h,
            );
        } else {
            let scaled = composite_retina(
                input.page,
                input.chrome,
                input.target_w,
                input.target_page_h,
            )?;
            rgba_to_bgra_rect(
                &scaled,
                0,
                0,
                scaled.width,
                scaled.height,
                &mut self.bgra,
                self.width,
                0,
                0,
            );
        }
        self.scrollbar_drawn_rect = None;
        self.blend_cached_scrollbar();
        if let Some((ox, oy, overlay)) = input.context_overlay {
            blend_rgba_overlay_onto_bgra(
                overlay,
                &mut self.bgra,
                self.width,
                self.height,
                *ox,
                *oy,
            );
        }
        Ok(())
    }

    fn blend_cached_scrollbar(&mut self) {
        let Some(cached) = self.scrollbar.as_ref() else {
            self.scrollbar_drawn_rect = None;
            return;
        };
        let (Some((rx, ry, _, _)), Some(pill)) = (cached.rect, cached.pill.as_ref()) else {
            self.scrollbar_drawn_rect = None;
            return;
        };
        blend_rgba_overlay_onto_bgra(pill, &mut self.bgra, self.width, self.height, rx, ry);
        self.scrollbar_drawn_rect = cached.rect;
    }
}

#[allow(clippy::too_many_arguments)]
fn build_cached_scrollbar(
    key: ScrollbarCacheKey,
    frame_w: u32,
    chrome_rows_px: u32,
    viewport_height_pts: f64,
    content_height_pts: f64,
    scroll_y_pts: f64,
    dpr: f64,
    theme: ThemeMode,
) -> CachedScrollbar {
    let Some((thumb_top, thumb_height)) =
        scrollbar_thumb(viewport_height_pts, content_height_pts, scroll_y_pts)
    else {
        return CachedScrollbar {
            key,
            rect: None,
            pill: None,
        };
    };
    let dpr_f = f64_to_f32(if dpr.is_finite() && dpr >= 1.0 {
        dpr
    } else {
        1.0
    });
    let bar_w = 6.0 * dpr_f;
    let right_pad = 3.0 * dpr_f;
    let x = (u32_to_f32(frame_w) - bar_w - right_pad).max(0.0);
    let y = u32_to_f32(chrome_rows_px) + f64_to_f32(thumb_top) * dpr_f;
    let h = (f64_to_f32(thumb_height) * dpr_f).max(16.0 * dpr_f);
    let color = match theme {
        ThemeMode::Light => [24, 24, 27, 92],
        ThemeMode::Dark => [244, 244, 245, 96],
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rx = x.floor().max(0.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ry = y.floor().max(0.0) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rw = ((x + bar_w).ceil() as u32)
        .saturating_sub(rx)
        .saturating_add(1)
        .max(1);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rh = ((y + h).ceil() as u32)
        .saturating_sub(ry)
        .saturating_add(1)
        .max(1);
    let pill_len = usize::try_from(rw)
        .unwrap_or(0)
        .saturating_mul(usize::try_from(rh).unwrap_or(0))
        .saturating_mul(4);
    let Ok(mut pill) = Image::new(rw, rh, vec![0_u8; pill_len]) else {
        return CachedScrollbar {
            key,
            rect: None,
            pill: None,
        };
    };
    draw_rounded_pill(
        &mut pill,
        x - u32_to_f32(rx),
        y - u32_to_f32(ry),
        bar_w,
        h,
        bar_w * 0.5,
        color,
    );
    CachedScrollbar {
        key,
        rect: Some((rx, ry, pill.width, pill.height)),
        pill: Some(pill),
    }
}

#[allow(clippy::cast_possible_truncation)]
const fn f64_to_f32(val: f64) -> f32 {
    val as f32
}

const fn rects_overlap(a: (u32, u32, u32, u32), b: (u32, u32, u32, u32)) -> bool {
    let a_r = a.0.saturating_add(a.2);
    let a_b = a.1.saturating_add(a.3);
    let b_r = b.0.saturating_add(b.2);
    let b_b = b.1.saturating_add(b.3);
    a.0 < b_r && b.0 < a_r && a.1 < b_b && b.1 < a_b
}

const fn union_rect_opt(
    existing: Option<(u32, u32, u32, u32)>,
    next: (u32, u32, u32, u32),
) -> (u32, u32, u32, u32) {
    let Some(prev) = existing else {
        return next;
    };
    let x0 = if prev.0 < next.0 { prev.0 } else { next.0 };
    let y0 = if prev.1 < next.1 { prev.1 } else { next.1 };
    let prev_r = prev.0.saturating_add(prev.2);
    let next_r = next.0.saturating_add(next.2);
    let prev_b = prev.1.saturating_add(prev.3);
    let next_b = next.1.saturating_add(next.3);
    let x1 = if prev_r > next_r { prev_r } else { next_r };
    let y1 = if prev_b > next_b { prev_b } else { next_b };
    (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn integer_dpr_snap(dpr: f64, width: u32, height: u32) -> Option<u32> {
    if !dpr.is_finite() {
        return None;
    }
    let rounded = dpr.round();
    if (dpr - rounded).abs() > 1e-6 || !(1.0..=3.0).contains(&rounded) {
        return None;
    }
    let snap = rounded as u32;
    if width.is_multiple_of(snap) && height.is_multiple_of(snap) {
        Some(snap)
    } else {
        None
    }
}

fn snap_rect_to_grid(
    rect: (u32, u32, u32, u32),
    snap: u32,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    let x0 = (rect.0.min(max_w) / snap) * snap;
    let y0 = (rect.1.min(max_h) / snap) * snap;
    let x1 = rect
        .0
        .saturating_add(rect.2)
        .min(max_w)
        .div_ceil(snap)
        .saturating_mul(snap)
        .min(max_w);
    let y1 = rect
        .1
        .saturating_add(rect.3)
        .min(max_h)
        .div_ceil(snap)
        .saturating_mul(snap)
        .min(max_h);
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    (w > 0 && h > 0).then_some((x0, y0, w, h))
}

fn pack_bgra_subrect(
    src_bgra: &[u8],
    src_width: u32,
    rect: (u32, u32, u32, u32),
    dst: &mut Vec<u8>,
) {
    let (rx, ry, rw, rh) = rect;
    let src_stride = usize::try_from(src_width).unwrap_or(0) * 4;
    let row_bytes = usize::try_from(rw).unwrap_or(0) * 4;
    let total_bytes = row_bytes.saturating_mul(usize::try_from(rh).unwrap_or(0));
    dst.resize(total_bytes, 0);
    let x_off = usize::try_from(rx).unwrap_or(0) * 4;
    for row in 0..usize::try_from(rh).unwrap_or(0) {
        let s_off = (usize::try_from(ry).unwrap_or(0) + row) * src_stride + x_off;
        let d_off = row * row_bytes;
        if s_off + row_bytes > src_bgra.len() || d_off + row_bytes > dst.len() {
            break;
        }
        dst[d_off..d_off + row_bytes].copy_from_slice(&src_bgra[s_off..s_off + row_bytes]);
    }
}

#[allow(clippy::too_many_arguments)]
fn rgba_to_bgra_rect(
    src: &Image,
    src_x: u32,
    src_y: u32,
    width: u32,
    height: u32,
    dst_bgra: &mut [u8],
    dst_stride_px: u32,
    dst_x: u32,
    dst_y: u32,
) {
    let w = usize::try_from(width).unwrap_or(0);
    let h = usize::try_from(height).unwrap_or(0);
    let src_stride = usize::try_from(src.width).unwrap_or(0) * 4;
    let dst_stride = usize::try_from(dst_stride_px).unwrap_or(0) * 4;
    let sx = usize::try_from(src_x).unwrap_or(0) * 4;
    let dx = usize::try_from(dst_x).unwrap_or(0) * 4;
    let row_bytes = w * 4;
    for row in 0..h {
        let sy = usize::try_from(src_y).unwrap_or(0) + row;
        let dy = usize::try_from(dst_y).unwrap_or(0) + row;
        let s_off = sy * src_stride + sx;
        let d_off = dy * dst_stride + dx;
        if s_off + row_bytes > src.pixels.len() || d_off + row_bytes > dst_bgra.len() {
            break;
        }
        let s_row = &src.pixels[s_off..s_off + row_bytes];
        let d_row = &mut dst_bgra[d_off..d_off + row_bytes];
        let (s_chunks, _) = s_row.as_chunks::<4>();
        let (d_chunks, _) = d_row.as_chunks_mut::<4>();
        for (s, d) in s_chunks.iter().zip(d_chunks.iter_mut()) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
    }
}

fn blend_rgba_overlay_onto_bgra(
    overlay: &Image,
    dst_bgra: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    offset_x: u32,
    offset_y: u32,
) {
    let dst_stride = usize::try_from(dst_w).unwrap_or(0) * 4;
    let ov_stride = usize::try_from(overlay.width).unwrap_or(0) * 4;
    let max_x = dst_w.saturating_sub(offset_x).min(overlay.width);
    let max_y = dst_h.saturating_sub(offset_y).min(overlay.height);
    let row_px = usize::try_from(max_x).unwrap_or(0);
    for row in 0..usize::try_from(max_y).unwrap_or(0) {
        let s_off = row * ov_stride;
        let d_off = (usize::try_from(offset_y).unwrap_or(0) + row) * dst_stride
            + usize::try_from(offset_x).unwrap_or(0) * 4;
        if s_off + row_px * 4 > overlay.pixels.len() || d_off + row_px * 4 > dst_bgra.len() {
            break;
        }
        let s_row = &overlay.pixels[s_off..s_off + row_px * 4];
        let d_row = &mut dst_bgra[d_off..d_off + row_px * 4];
        let (s_chunks, _) = s_row.as_chunks::<4>();
        let (d_chunks, _) = d_row.as_chunks_mut::<4>();
        for (s, d) in s_chunks.iter().zip(d_chunks.iter_mut()) {
            let a = u16::from(s[3]);
            if a == 0 {
                continue;
            }
            if a == 255 {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
                continue;
            }
            let inv = 255 - a;
            #[allow(clippy::cast_possible_truncation)]
            {
                d[0] = ((u16::from(s[2]) * a + u16::from(d[0]) * inv + 127) / 255) as u8;
                d[1] = ((u16::from(s[1]) * a + u16::from(d[1]) * inv + 127) / 255) as u8;
                d[2] = ((u16::from(s[0]) * a + u16::from(d[2]) * inv + 127) / 255) as u8;
                d[3] = 255;
            }
        }
    }
}

fn composite_retina(
    page: &Image,
    chrome: &Image,
    target_w: u32,
    target_page_h: u32,
) -> Result<Image, String> {
    if chrome.width != target_w {
        return Err(format!(
            "chrome width {} does not match target {target_w}",
            chrome.width
        ));
    }
    let total_h = chrome.height.saturating_add(target_page_h);
    let row_bytes = usize::try_from(target_w).unwrap_or(0) * 4;
    let mut pixels = vec![0_u8; row_bytes * usize::try_from(total_h).unwrap_or(0)];
    let chrome_bytes = row_bytes * usize::try_from(chrome.height).unwrap_or(0);
    if chrome.pixels.len() >= chrome_bytes {
        pixels[..chrome_bytes].copy_from_slice(&chrome.pixels[..chrome_bytes]);
    }

    let sw = u32_to_f32(page.width);
    let sh = u32_to_f32(page.height);
    let tw = u32_to_f32(target_w);
    let th = u32_to_f32(target_page_h);
    let chrome_rows = usize::try_from(chrome.height).unwrap_or(0);
    let sw_usize = usize::try_from(page.width).unwrap_or(0);
    let src_row_bytes = sw_usize * 4;
    if page.width == target_w && page.height == target_page_h {
        let page_bytes = row_bytes * usize::try_from(target_page_h).unwrap_or(0);
        let dst_end = chrome_bytes + page_bytes;
        if dst_end <= pixels.len() && page.pixels.len() >= page_bytes {
            pixels[chrome_bytes..dst_end].copy_from_slice(&page.pixels[..page_bytes]);
        }
    } else if page.width.saturating_mul(2) == target_w
        && page.height.saturating_mul(2) == target_page_h
        && page.pixels.len() >= src_row_bytes * usize::try_from(page.height).unwrap_or(0)
    {
        for sy in 0..usize::try_from(page.height).unwrap_or(0) {
            let src_row = &page.pixels[sy * src_row_bytes..(sy + 1) * src_row_bytes];
            let dst_y0 = chrome_rows + sy * 2;
            let row0_start = dst_y0 * row_bytes;
            let row1_start = row0_start + row_bytes;
            {
                let dst0 = &mut pixels[row0_start..row0_start + row_bytes];
                for (sx, px) in src_row.as_chunks::<4>().0.iter().enumerate() {
                    let dx = sx * 8;
                    dst0[dx..dx + 4].copy_from_slice(px);
                    dst0[dx + 4..dx + 8].copy_from_slice(px);
                }
            }
            pixels.copy_within(row0_start..row0_start + row_bytes, row1_start);
        }
    } else {
        for dy in 0..target_page_h {
            let sy = (((u32_to_f32(dy)) + 0.5) * sh / th - 0.5).clamp(0.0, (sh - 1.0).max(0.0));
            let y0 = f32_to_u32(sy.floor());
            let y1 = (y0 + 1).min(page.height.saturating_sub(1));
            let fy = sy - u32_to_f32(y0);
            let dst_row = (chrome_rows + usize::try_from(dy).unwrap_or(0)) * row_bytes;
            for dx in 0..target_w {
                let sx = (((u32_to_f32(dx)) + 0.5) * sw / tw - 0.5).clamp(0.0, (sw - 1.0).max(0.0));
                let x0 = f32_to_u32(sx.floor());
                let x1 = (x0 + 1).min(page.width.saturating_sub(1));
                let fx = sx - u32_to_f32(x0);
                let c00 = page.pixel(x0, y0).unwrap_or([255, 255, 255, 255]);
                let c10 = page.pixel(x1, y0).unwrap_or(c00);
                let c01 = page.pixel(x0, y1).unwrap_or(c00);
                let c11 = page.pixel(x1, y1).unwrap_or(c00);
                let off = dst_row + usize::try_from(dx).unwrap_or(0) * 4;
                for ch in 0..4 {
                    let top = f32::from(c00[ch]) * (1.0 - fx) + f32::from(c10[ch]) * fx;
                    let bot = f32::from(c01[ch]) * (1.0 - fx) + f32::from(c11[ch]) * fx;
                    let val = top * (1.0 - fy) + bot * fy;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    {
                        pixels[off + ch] = val.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
    Image::new(target_w, total_h, pixels).map_err(|error| error.to_string())
}

#[allow(clippy::cast_precision_loss)]
const fn u32_to_f32(val: u32) -> f32 {
    val as f32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f32_to_u32(val: f32) -> u32 {
    if !val.is_finite() || val <= 0.0 {
        0
    } else {
        val as u32
    }
}

#[cfg(test)]
fn collect_text_matches(
    document: &ae_dom::Document,
    query_lower: &str,
) -> Vec<(NodeSlot, u32, u32)> {
    let mut matches = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if let Ok(1) = document.node_type(slot) {
            if document.attribute(slot, "hidden").ok().flatten().is_some() {
                continue;
            }
            if let Ok(name) = document.element_local_name(slot)
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "head" | "title" | "script" | "style" | "noscript" | "template"
                )
            {
                continue;
            }
        }
        if let Ok(3) = document.node_type(slot)
            && let Ok(raw) = document.character_data(slot)
        {
            let lower = raw.to_ascii_lowercase();
            let mut offset = 0;
            while let Some(found) = lower[offset..].find(query_lower) {
                let start_byte = offset + found;
                let end_byte = start_byte + query_lower.len();
                let start_u16 =
                    u32::try_from(raw[..start_byte].encode_utf16().count()).unwrap_or(u32::MAX);
                let end_u16 =
                    u32::try_from(raw[..end_byte].encode_utf16().count()).unwrap_or(u32::MAX);
                matches.push((slot, start_u16, end_u16));
                offset = end_byte.max(offset + 1);
            }
        }
        let mut children = Vec::new();
        if let Ok(mut child) = document.first_child(slot) {
            while let Some(node) = child {
                children.push(node);
                child = document.next_sibling(node).ok().flatten();
            }
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    matches
}

fn spawn_new_window() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("window").spawn();
    }
}

/// Returns the first HTML `<title>` element text in document tree order,
/// skipping foreign `<svg>` subtrees (WHATWG HTML §3.2.5).
fn document_title(document: &ae_dom::Document) -> Option<String> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        if document.node_type(slot).ok()? == 1 {
            let name = document.element_local_name(slot).ok()?;
            if name.eq_ignore_ascii_case("title") {
                return document.text_content(slot).ok();
            }
            if name.eq_ignore_ascii_case("svg") {
                continue;
            }
        }
        let mut children = Vec::new();
        let mut child = document.first_child(slot).ok()?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).ok()?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    None
}

fn base_dir_for_url(url: &str) -> Option<PathBuf> {
    let parsed = ae_url::Url::parse(url).ok()?;
    if parsed.protocol() != "file:" {
        return None;
    }
    let decoded = ae_url::percent_decode_str(parsed.pathname().trim_start_matches('/'));
    Path::new(&format!("/{decoded}"))
        .parent()
        .map(Path::to_path_buf)
}

fn new_kernel(
    launcher: &ProcessLauncher,
    profile_dir: Option<&Path>,
) -> Result<Arc<Mutex<BrowserKernel>>, String> {
    let ProcessLauncher::SandboxedRenderer(bin) = launcher;
    let mut kernel = BrowserKernel::new(bin.clone());
    if let Some(profile_dir) = profile_dir {
        let storage = ae_embed::storage_process_binary().map_err(|error| error.to_string())?;
        kernel
            .use_profile(
                &storage,
                profile_dir,
                ae_runtime::DEFAULT_STORAGE_QUOTA,
                ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(Arc::new(Mutex::new(kernel)))
}

#[allow(clippy::too_many_arguments)]
fn open_window_session(
    targets: &[LaunchTarget],
    launcher: ProcessLauncher,
    width: u32,
    height: u32,
    backing_scale: f64,
    theme: ThemeMode,
    theme_locked: bool,
    profile_dir: Option<&Path>,
) -> Result<Rc<RefCell<Session>>, String> {
    let page_height = height
        .saturating_sub(ae_shell::window_chrome::CHROME_HEIGHT_PX)
        .max(1);
    let kernel = new_kernel(&launcher, profile_dir)?;
    let tabs = open_initial_tabs(targets, &launcher, &kernel, width, page_height, theme)?;
    Ok(Rc::new(RefCell::new(build_session(
        tabs,
        launcher,
        kernel,
        width,
        height,
        backing_scale,
        theme,
        theme_locked,
    ))))
}

fn new_browser(
    launcher: &ProcessLauncher,
    kernel: &Arc<Mutex<BrowserKernel>>,
    url: &str,
    html: &str,
    base_dir: Option<PathBuf>,
    width: u32,
    page_height: u32,
) -> Result<InteractiveBrowser, String> {
    let mut browser = InteractiveBrowser::open_for_window_with_kernel(
        HostSurface::MacOS { layer_id: 0 },
        launcher.clone(),
        Arc::clone(kernel),
        StoragePartitionId::new(1),
        url,
        html,
        base_dir,
        (width, page_height),
    )
    .map_err(|error| error.to_string())?;
    // The child raster must be device-resolution, like the chrome band.
    browser.set_device_scale(device_scale());
    Ok(browser)
}

/// Device scale for child raster extents: the main display's backing scale.
fn device_scale() -> f64 {
    ae_appkit::main_display_scale()
        .unwrap_or(2.0)
        .clamp(1.0, 4.0)
}

fn open_initial_tabs(
    targets: &[LaunchTarget],
    launcher: &ProcessLauncher,
    kernel: &Arc<Mutex<BrowserKernel>>,
    width: u32,
    page_height: u32,
    theme: ThemeMode,
) -> Result<Vec<Tab>, String> {
    let effective = if targets.is_empty() {
        vec![LaunchTarget::NewTab]
    } else {
        targets.to_vec()
    };
    let mut tabs = Vec::with_capacity(effective.len());
    let mut next_tab_id = 1_u64;
    for target in &effective {
        let tab_id = next_tab_id;
        next_tab_id = next_tab_id.saturating_add(1);
        match target {
            LaunchTarget::File(path) => {
                let html = std::fs::read_to_string(path)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
                let url = format!("file://{}", path.display());
                let base_dir = path.parent().map(Path::to_path_buf);
                let browser = new_browser(
                    launcher,
                    kernel,
                    &url,
                    &html,
                    base_dir.clone(),
                    width,
                    page_height,
                )?;
                let page = HostPage::open(false).map_err(|error| error.to_string())?;
                let mut tab = Tab::new(tab_id, browser, page, url.clone(), base_dir, None);
                let _ = tab.page.navigate_html(&url, &html);
                tabs.push(tab);
            }
            LaunchTarget::Url(url) => {
                let placeholder = "<!doctype html><html><body style=\"margin:0;background:#ffffff\"></body></html>";
                let browser = new_browser(
                    launcher,
                    kernel,
                    "about:blank",
                    placeholder,
                    None,
                    width,
                    page_height,
                )?;
                let page = HostPage::open(false).map_err(|error| error.to_string())?;
                tabs.push(Tab::new_progressive_http(
                    tab_id,
                    browser,
                    page,
                    url.clone(),
                ));
            }
            LaunchTarget::NewTab => {
                let html = new_tab_html(theme, BUILD_COMMIT);
                let browser = new_browser(
                    launcher,
                    kernel,
                    "about:newtab",
                    &html,
                    None,
                    width,
                    page_height,
                )?;
                let page = HostPage::open(false).map_err(|error| error.to_string())?;
                let mut tab =
                    Tab::new(tab_id, browser, page, "about:newtab".to_owned(), None, None);
                let _ = tab.page.navigate_html("about:newtab", &html);
                tabs.push(tab);
            }
        }
    }
    Ok(tabs)
}

type PendingScroll = Rc<Cell<Option<(f32, f32, f32, f32)>>>;

const fn next_zoom_percent(current: u32, delta: i32, reset: bool) -> u32 {
    if reset {
        return 100;
    }
    let next = current.saturating_add_signed(delta);
    if next < 50 {
        50
    } else if next > 250 {
        250
    } else {
        next
    }
}

fn parse_theme_str(raw: &str) -> Option<ThemeMode> {
    if raw.eq_ignore_ascii_case("light") {
        Some(ThemeMode::Light)
    } else if raw.eq_ignore_ascii_case("dark") {
        Some(ThemeMode::Dark)
    } else {
        None
    }
}

fn resolve_initial_theme(
    cli_theme: Option<ThemeMode>,
    env_theme: Option<&str>,
    system_appearance: Appearance,
) -> (ThemeMode, bool) {
    if let Some(forced) = cli_theme {
        return (forced, true);
    }
    if let Some(parsed) = env_theme.and_then(parse_theme_str) {
        return (parsed, true);
    }
    let theme = match system_appearance {
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    (theme, false)
}

#[allow(clippy::too_many_arguments)]
fn build_session(
    tabs: Vec<Tab>,
    launcher: ProcessLauncher,
    kernel: Arc<Mutex<BrowserKernel>>,
    width: u32,
    height: u32,
    dpr: f64,
    theme: ThemeMode,
    theme_locked: bool,
) -> Session {
    let next_tab_id = u64::try_from(tabs.len()).unwrap_or(0).saturating_add(1);
    let mut trace = SessionTrace::from_env();
    if let Some(t) = trace.as_mut() {
        t.record(
            TraceIds::default(),
            &TraceEvent::SessionStart {
                viewport_pts: (width, height),
                backing_scale: dpr,
            },
        );
        for tab in &tabs {
            t.record(
                tab.trace_ids(),
                &TraceEvent::TabOpen {
                    url: RedactedUrl::from_raw(&tab.url),
                },
            );
        }
    }
    Session {
        tabs,
        closed_tabs: Vec::new(),
        active: 0,
        tab_scroll: 0,
        hovered: None,
        dragging_tab: None,
        page_pointer: PagePointerState::Idle,
        hovered_page_link: None,
        launcher,
        kernel,
        width,
        height,
        dpr,
        theme,
        theme_locked,
        motion: detect_motion_preference(),
        context_menu: None,
        focus: InputFocus::Page,
        omnibox: OmniboxEditState::default(),
        find_open: false,
        find_edit: OmniboxEditState::default(),
        find_matches: FindMatches::default(),
        status: String::new(),
        spinner_phase: 0.0,
        counters: Counters::default(),
        force_hidden_present: false,
        cached_chrome: None,
        chrome_generation: 0,
        chrome_renderer: ViewportRenderer::new(),
        present_buffer: PresentBuffer::default(),
        content_height: Cell::new(0.0),
        animated: Cell::new(false),
        last_anim_present: Instant::now(),
        last_page_render_ms: 0,
        last_window_title: String::new(),
        visibility: WindowVisibility::Visible,
        scheduled_wake_reason: WakeReason::AppearanceOrResize,
        cpu_trace: CpuTraceCollector::from_env((width, height), dpr),
        trace,
        next_tab_id,
        next_input_event_id: 1,
        last_input_event_id: None,
        next_presented_frame_id: 1,
        should_close: false,
        host_errors: Vec::new(),
        surface_counters: None,
        probe: None,
    }
}

/// Maximum bounded post-commit/post-click settle ticks `JourneyRunner::WaitIdle`
/// allows for multi-tick concurrent JS renders (e.g. React 18/19 `MessageChannel`
/// fiber slices) without affecting normal interactive browsing or idle CPU.
///
/// Restored to its pre-raise 16-tick / 10 s window; each settle wake now uses
/// the child's exact next-wake deadline instead of a fixed 4 ms poll, so those
/// ticks are driven by due work rather than fixed timer polls.
const MAX_POST_COMMIT_SETTLE_TICKS: u8 = 16;
const POST_COMMIT_SETTLE_WINDOW: Duration = Duration::from_secs(10);

struct JourneyRunner {
    steps: Vec<JourneyStep>,
    index: usize,
    wait_started: Option<Instant>,
    saved_scroll_y: Option<i32>,
    saved_url: Option<String>,
}

impl JourneyRunner {
    fn new(steps: Vec<JourneyStep>) -> Self {
        Self {
            steps,
            index: 0,
            wait_started: None,
            saved_scroll_y: None,
            saved_url: None,
        }
    }

    fn next_wake_delay(&self, session: &mut Session) -> Option<Duration> {
        let step = self.steps.get(self.index)?;
        match *step {
            JourneyStep::WaitMs(ms) => match self.wait_started {
                Some(started) => Some(Duration::from_millis(ms).saturating_sub(started.elapsed())),
                None => Some(Duration::ZERO),
            },
            JourneyStep::WaitIdle { timeout_ms } => {
                if session.active().loading {
                    let remaining = self.wait_started.map(|started| {
                        Duration::from_millis(timeout_ms).saturating_sub(started.elapsed())
                    });
                    Some(remaining.map_or(Duration::from_millis(16), |left| {
                        left.min(Duration::from_millis(16))
                    }))
                } else if session.active().schedule.post_commit_settle_ticks > 0
                    && session.active().schedule.post_commit_settle_ticks
                        < MAX_POST_COMMIT_SETTLE_TICKS
                {
                    let remaining = self.wait_started.map(|started| {
                        Duration::from_millis(timeout_ms).saturating_sub(started.elapsed())
                    });
                    let next_script_delay = near_term_script_delay_ms(session);
                    Some(settle_wake_delay(next_script_delay, remaining))
                } else {
                    Some(Duration::ZERO)
                }
            }
            JourneyStep::WaitLoading { .. } => {
                if session.active().loading {
                    Some(Duration::ZERO)
                } else {
                    Some(Duration::from_millis(16))
                }
            }
            _ => Some(Duration::ZERO),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn step(
        &mut self,
        session: &mut Session,
        handle: &mut Window,
        pending_scroll: &PendingScroll,
    ) -> Result<(), String> {
        let Some(step) = self.steps.get(self.index).cloned() else {
            return Ok(());
        };
        match step {
            JourneyStep::WaitIdle { .. }
            | JourneyStep::WaitLoading { .. }
            | JourneyStep::WaitMs(_) => self.step_wait(&step, session),
            JourneyStep::ClickOmnibox
            | JourneyStep::ClickBack
            | JourneyStep::ClickForward
            | JourneyStep::ClickReloadOrStop
            | JourneyStep::TypeText(_)
            | JourneyStep::PressKey { .. }
            | JourneyStep::ScrollDown(_)
            | JourneyStep::ScrollUp(_)
            | JourneyStep::ClickLink(_)
            | JourneyStep::RightClickLink(_)
            | JourneyStep::HoverLink(_)
            | JourneyStep::ClickSameOriginLink(_)
            | JourneyStep::FocusTextInput
            | JourneyStep::ImePreedit(_)
            | JourneyStep::ImeCommit(_)
            | JourneyStep::ImeCancel => self.step_input(step, session, handle, pending_scroll),
            JourneyStep::SaveScroll
            | JourneyStep::AssertScrollGt(_)
            | JourneyStep::AssertScrollOrFocusChanged(_)
            | JourneyStep::AssertScrollNear { .. }
            | JourneyStep::AssertScrollRestored { .. } => self.step_scroll_assert(&step, session),
            JourneyStep::SaveUrl
            | JourneyStep::AssertUrl(_)
            | JourneyStep::AssertUrlChanged
            | JourneyStep::AssertOriginAllowed(_)
            | JourneyStep::AssertTitle(_)
            | JourneyStep::AssertText(_)
            | JourneyStep::AssertVisibleWordsGte(_)
            | JourneyStep::AssertFocusedValueContains(_)
            | JourneyStep::AssertFocusedId(_)
            | JourneyStep::AssertSelectionContains(_)
            | JourneyStep::AssertClipboardEquals(_)
            | JourneyStep::AssertTabCount(_)
            | JourneyStep::AssertFindMatchesGt(_)
            | JourneyStep::AssertStopped
            | JourneyStep::AssertErrorPage
            | JourneyStep::AssertNoErrorPage => self.step_state_assert(&step, session),
            JourneyStep::Screenshot(path) => {
                capture_native_screenshot(handle, &path)?;
                self.advance(session, &format!("screenshot:{}", path.display()));
                Ok(())
            }
            JourneyStep::Close => {
                self.advance(session, "close");
                session.should_close = true;
                let _ = handle.request_close();
                Ok(())
            }
            JourneyStep::OpenTab(url) => {
                session.open_url_in_new_tab(&url, handle)?;
                self.advance(session, &format!("open_tab:{}", session.tabs.len()));
                Ok(())
            }
            JourneyStep::CloseTab => {
                let before = session.tabs.len();
                session.close_tab(session.active, handle)?;
                self.advance(
                    session,
                    &format!("close_tab:{before}->{}", session.tabs.len()),
                );
                Ok(())
            }
            JourneyStep::CrashChild => {
                let pid = session
                    .active()
                    .browser
                    .frame_os_pid(session.active().browser.root_frame());
                let Some(pid) = pid else {
                    return Err("crash_child: tab has no renderer process".to_owned());
                };
                let killed = std::process::Command::new("kill")
                    .arg("-9")
                    .arg(pid.to_string())
                    .status()
                    .is_ok_and(|status| status.success());
                if !killed {
                    return Err(format!("crash_child: kill -9 {pid} failed"));
                }
                self.advance(session, &format!("crash_child:{pid}"));
                Ok(())
            }
            JourneyStep::AssertCrashed => {
                let crashed = session.active().crashed;
                let rejected = session.counters.frames_rejected;
                if !crashed || rejected == 0 {
                    return Err(format!(
                        "assert_crashed failed: crashed={crashed} frames_rejected={rejected}"
                    ));
                }
                self.advance(session, &format!("assert_crashed:rejected={rejected}"));
                Ok(())
            }
            JourneyStep::Resize(width, height) => {
                session.resize(width, height, handle)?;
                self.advance(session, &format!("resize:{width}x{height}"));
                Ok(())
            }
            JourneyStep::AttachCycles(count) => {
                self.step_attach_cycles(count, session, handle)?;
                Ok(())
            }
            JourneyStep::AssertHostClean => {
                let (layers, _) = handle
                    .surface_counters()
                    .map_err(|error| error.to_string())?;
                let in_flight: usize = session
                    .tabs
                    .iter()
                    .map(|tab| tab.page.frames_in_flight())
                    .sum();
                let bytes: usize = session
                    .tabs
                    .iter()
                    .map(|tab| tab.page.frame_bytes_in_flight())
                    .sum();
                if layers > session.tabs.len() || in_flight > 0 || bytes > 0 {
                    let per_tab: Vec<String> = session
                        .tabs
                        .iter()
                        .enumerate()
                        .map(|(idx, tab)| {
                            format!(
                                "tab{idx}=f{}b{}g{:?}",
                                tab.page.frames_in_flight(),
                                tab.page.frame_bytes_in_flight(),
                                tab.page
                                    .surface_generation()
                                    .map(ae_embed::host::SurfaceGeneration::raw)
                            )
                        })
                        .collect();
                    return Err(format!(
                        "assert_host_clean failed: layers={layers} tabs={} in_flight={in_flight} bytes={bytes} presented={} submitted={} [{}]",
                        session.tabs.len(),
                        session.counters.frames_presented,
                        session.counters.frames_submitted,
                        per_tab.join(" ")
                    ));
                }
                self.advance(session, &format!("assert_host_clean:layers={layers}"));
                Ok(())
            }
        }
    }

    /// Suspends and re-attaches the active surface `count` times and records
    /// the layer and lease accounting after each half-cycle.
    fn step_attach_cycles(
        &mut self,
        count: u32,
        session: &mut Session,
        handle: &mut Window,
    ) -> Result<(), String> {
        let (layers_before, _) = handle
            .surface_counters()
            .map_err(|error| error.to_string())?;
        let started = Instant::now();
        for cycle in 0..count {
            session.suspend_tab_surface(session.active, handle);
            session.attach_tab_surface(session.active, handle)?;
            if session.active().page.frames_in_flight() > 0 {
                return Err(format!(
                    "cycle {cycle}: frame still in flight after reattach"
                ));
            }
        }
        let (layers_after, _) = handle
            .surface_counters()
            .map_err(|error| error.to_string())?;
        if layers_after > layers_before {
            return Err(format!(
                "attach cycles leaked layers: {layers_before} -> {layers_after}"
            ));
        }
        let elapsed_ms = started.elapsed().as_millis();
        self.advance(
            session,
            &format!("attach_cycles:{count}:layers={layers_after}:{elapsed_ms}ms"),
        );
        Ok(())
    }

    fn step_wait(&mut self, step: &JourneyStep, session: &mut Session) -> Result<(), String> {
        match *step {
            JourneyStep::WaitIdle { timeout_ms } => {
                if !session.active().loading {
                    let recent_activity = session
                        .active()
                        .nav_started
                        .elapsed()
                        .min(session.active().schedule.last_input_at.elapsed())
                        < POST_COMMIT_SETTLE_WINDOW;
                    // Allow bounded immediate/near-term timer/MessageChannel/rAF
                    // ticks (including React 18/19 multi-tick concurrent renders
                    // that schedule 0-50ms fiber slices before committing) to
                    // settle before declaring idle.
                    let near_term_due = near_term_script_delay_ms(session).is_some();
                    if recent_activity
                        && session.active().schedule.post_commit_settle_ticks
                            < MAX_POST_COMMIT_SETTLE_TICKS
                        && near_term_due
                    {
                        let started = *self.wait_started.get_or_insert_with(Instant::now);
                        if started.elapsed() < Duration::from_millis(timeout_ms) {
                            if is_immediate_script_work_due(session) {
                                session.active_mut().schedule.post_commit_settle_ticks = session
                                    .active()
                                    .schedule
                                    .post_commit_settle_ticks
                                    .saturating_add(1);
                            }
                            return Ok(());
                        }
                    }
                    self.wait_started = None;
                    self.advance(session, "wait_idle:ok");
                    return Ok(());
                }
                let started = *self.wait_started.get_or_insert_with(Instant::now);
                if started.elapsed() >= Duration::from_millis(timeout_ms) {
                    return Err(format!(
                        "journey step {} timed out waiting for idle after {timeout_ms}ms (url={})",
                        self.index + 1,
                        session.active().url
                    ));
                }
            }
            JourneyStep::WaitLoading { timeout_ms } => {
                if session.active().loading {
                    self.wait_started = None;
                    self.advance(session, "wait_loading:ok");
                    return Ok(());
                }
                let started = *self.wait_started.get_or_insert_with(Instant::now);
                if started.elapsed() >= Duration::from_millis(timeout_ms) {
                    return Err(format!(
                        "journey step {} timed out waiting for loading state after {timeout_ms}ms",
                        self.index + 1
                    ));
                }
            }
            JourneyStep::WaitMs(ms) => {
                let started = *self.wait_started.get_or_insert_with(Instant::now);
                if started.elapsed() >= Duration::from_millis(ms) {
                    self.wait_started = None;
                    self.advance(session, &format!("wait_ms:{ms}"));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn step_input(
        &mut self,
        step: JourneyStep,
        session: &mut Session,
        handle: &mut Window,
        pending_scroll: &PendingScroll,
    ) -> Result<(), String> {
        let total_h = f64::from(session.height);
        let chrome_h = session.chrome_height_pts();
        match step {
            JourneyStep::ClickOmnibox => {
                let (ax, ay, aw, ah) = address_rect(f64::from(session.width));
                dispatch_click(
                    session,
                    handle,
                    pending_scroll,
                    ax + aw * 0.5,
                    ay + ah * 0.5,
                    total_h,
                )?;
                self.advance(session, "click_omnibox");
            }
            JourneyStep::ClickBack => {
                dispatch_click(session, handle, pending_scroll, 26.0, 58.0, total_h)?;
                self.advance(session, "click_back");
            }
            JourneyStep::ClickForward => {
                dispatch_click(session, handle, pending_scroll, 58.0, 58.0, total_h)?;
                self.advance(session, "click_forward");
            }
            JourneyStep::ClickReloadOrStop => {
                dispatch_click(session, handle, pending_scroll, 90.0, 58.0, total_h)?;
                self.advance(session, "click_reload_or_stop");
            }
            JourneyStep::TypeText(text) => {
                dispatch_type_text(session, handle, pending_scroll, &text)?;
                self.advance(session, &format!("type:{}", truncate(&text, 48)));
            }
            JourneyStep::PressKey {
                text,
                unmodified,
                key_code,
                modifiers,
            } => {
                let event = RichEvent::KeyDown {
                    text,
                    unmodified,
                    key_code,
                    modifiers,
                    at: None,
                };
                let _ = handle_rich_event(session, event, handle, pending_scroll)?;
                self.advance(session, &format!("key:{key_code:?}"));
            }
            JourneyStep::ScrollDown(px) | JourneyStep::ScrollUp(px) => {
                let is_down = matches!(step, JourneyStep::ScrollDown(_));
                let dy = if is_down { -px } else { px };
                let point = css_to_content_point(
                    f64::from(session.width) * 0.5,
                    chrome_h + f64::from(session.page_height_pts()) * 0.5,
                    total_h,
                );
                let _ = handle_rich_event(
                    session,
                    RichEvent::ScrollWheel {
                        point,
                        dx: 0.0,
                        dy,
                        modifiers: Modifiers::NONE,
                        at: None,
                    },
                    handle,
                    pending_scroll,
                )?;
                let label = if is_down { "scroll_down" } else { "scroll_up" };
                self.advance(session, &format!("{label}:{px}"));
            }
            JourneyStep::ClickLink(query) => {
                let note = dispatch_click_link(session, handle, pending_scroll, &query)?;
                self.advance(session, &note);
            }
            JourneyStep::RightClickLink(query) => {
                let note = dispatch_right_click_link(session, handle, pending_scroll, &query)?;
                self.advance(session, &note);
            }
            JourneyStep::HoverLink(query) => {
                let note = dispatch_hover_link(session, handle, pending_scroll, &query)?;
                self.advance(session, &note);
            }
            JourneyStep::ClickSameOriginLink(origins) => {
                let note =
                    dispatch_click_same_origin_link(session, handle, pending_scroll, &origins)?;
                self.advance(session, &note);
            }
            JourneyStep::FocusTextInput => {
                let note = dispatch_focus_text_input(session, handle, pending_scroll)?;
                self.advance(session, &note);
            }
            JourneyStep::ImePreedit(_) | JourneyStep::ImeCommit(_) | JourneyStep::ImeCancel => {
                self.step_ime_input(step, session, handle, pending_scroll)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn step_ime_input(
        &mut self,
        step: JourneyStep,
        session: &mut Session,
        handle: &mut Window,
        pending_scroll: &PendingScroll,
    ) -> Result<(), String> {
        match step {
            JourneyStep::ImePreedit(text) => {
                let len_u16 = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
                let _ = handle_rich_event(
                    session,
                    RichEvent::ImePreedit {
                        text,
                        selection_utf16: (0, len_u16),
                    },
                    handle,
                    pending_scroll,
                )?;
                self.advance(session, "ime_preedit");
            }
            JourneyStep::ImeCommit(text) => {
                let _ = handle_rich_event(
                    session,
                    RichEvent::ImeCommit { text },
                    handle,
                    pending_scroll,
                )?;
                self.advance(session, "ime_commit");
            }
            JourneyStep::ImeCancel => {
                let _ = handle_rich_event(session, RichEvent::ImeCancel, handle, pending_scroll)?;
                self.advance(session, "ime_cancel");
            }
            _ => {}
        }
        Ok(())
    }

    fn step_scroll_assert(
        &mut self,
        step: &JourneyStep,
        session: &mut Session,
    ) -> Result<(), String> {
        let root = session.active().browser.root_frame();
        let (_, sy) = session
            .active_mut()
            .browser
            .frame_scroll(root)
            .map_err(|err| err.to_string())?;
        match *step {
            JourneyStep::SaveScroll => {
                self.saved_scroll_y = Some(sy);
                self.advance(session, &format!("save_scroll:{sy}"));
            }
            JourneyStep::AssertScrollGt(min_y) => {
                if sy <= min_y {
                    return Err(format!(
                        "assert_scroll_gt failed: scroll_y={sy} is not > {min_y}"
                    ));
                }
                self.advance(session, &format!("assert_scroll_gt:{sy}>{min_y}"));
            }
            JourneyStep::AssertScrollOrFocusChanged(min_px) => {
                let has_focus = session
                    .active_mut()
                    .browser
                    .focused_control_value()
                    .ok()
                    .flatten()
                    .is_some();
                if sy < min_px && !has_focus {
                    return Err(format!(
                        "assert_scroll_or_focus_changed failed: scroll_y={sy} (< {min_px}) and no focused control"
                    ));
                }
                self.advance(
                    session,
                    &format!("assert_scroll_or_focus:sy={sy},focus={has_focus}"),
                );
            }
            JourneyStep::AssertScrollNear { target, tolerance } => {
                if (sy - target).abs() > tolerance {
                    return Err(format!(
                        "assert_scroll_near failed: scroll_y={sy}, expected {target}±{tolerance}"
                    ));
                }
                self.advance(session, &format!("assert_scroll_near:{sy}~={target}"));
            }
            JourneyStep::AssertScrollRestored { tolerance } => {
                let saved = self
                    .saved_scroll_y
                    .ok_or_else(|| "assert_scroll_restored called before save_scroll".to_owned())?;
                if (sy - saved).abs() > tolerance {
                    return Err(format!(
                        "assert_scroll_restored failed: scroll_y={sy}, expected saved={saved}±{tolerance}"
                    ));
                }
                self.advance(session, &format!("assert_scroll_restored:{sy}~={saved}"));
            }
            _ => {}
        }
        Ok(())
    }

    fn step_state_assert(
        &mut self,
        step: &JourneyStep,
        session: &mut Session,
    ) -> Result<(), String> {
        let note = match step {
            JourneyStep::SaveUrl => {
                let url = session.active().url.clone();
                self.saved_url = Some(url.clone());
                format!("save_url:{url}")
            }
            JourneyStep::AssertUrl(needle) => check_assert_url(session, needle)?,
            JourneyStep::AssertUrlChanged => {
                let saved = self
                    .saved_url
                    .as_deref()
                    .ok_or_else(|| "assert_url_changed called before save_url".to_owned())?;
                let actual = &session.active().url;
                if actual == saved {
                    return Err(format!("assert_url_changed failed: URL stayed {actual:?}"));
                }
                format!("assert_url_changed:{actual}")
            }
            JourneyStep::AssertOriginAllowed(origins) => check_origin_allowed(session, origins)?,
            JourneyStep::AssertTitle(needle) => check_assert_title(session, needle)?,
            JourneyStep::AssertText(needle) => check_assert_text(session, needle)?,
            JourneyStep::AssertVisibleWordsGte(min_words) => {
                check_visible_words(session, *min_words)?
            }
            JourneyStep::AssertFocusedValueContains(needle) => {
                check_focused_value(session, needle)?
            }
            JourneyStep::AssertFocusedId(expected) => check_focused_id(session, expected)?,
            JourneyStep::AssertSelectionContains(needle) => {
                check_selection_contains(session, needle)?
            }
            JourneyStep::AssertClipboardEquals(expected) => check_clipboard_equals(expected)?,
            JourneyStep::AssertTabCount(expected) => check_tab_count(session, *expected)?,
            JourneyStep::AssertFindMatchesGt(min_count) => check_find_matches(session, *min_count)?,
            JourneyStep::AssertStopped => check_stopped(session)?,
            JourneyStep::AssertErrorPage => check_error_page(session)?,
            JourneyStep::AssertNoErrorPage => check_no_error_page(session)?,
            _ => return Ok(()),
        };
        self.advance(session, &note);
        Ok(())
    }

    fn advance(&mut self, session: &mut Session, note: &str) {
        self.index = self.index.saturating_add(1);
        session.counters.journey_steps = session.counters.journey_steps.saturating_add(1);
        session.counters.journey_log.push(note.to_owned());
        if session.trace.is_some() {
            let ids = session.active_trace_ids();
            let command = match note.split(':').next().unwrap_or("step") {
                "wait_idle" => "wait_idle",
                "wait_loading" => "wait_loading",
                "wait_ms" => "wait_ms",
                "click_omnibox" => "click_omnibox",
                "click_back" => "click_back",
                "click_forward" => "click_forward",
                "click_reload_or_stop" => "click_reload_or_stop",
                "type" => "type",
                "key" => "key",
                "scroll_down" => "scroll_down",
                "scroll_up" => "scroll_up",
                "click_link" => "click_link",
                "right_click_link" => "right_click_link",
                "hover_link" => "hover_link",
                "click_same_origin_link" => "click_same_origin_link",
                "focus_text_input" => "focus_text_input",
                "ime_preedit" => "ime_preedit",
                "ime_commit" => "ime_commit",
                "ime_cancel" => "ime_cancel",
                "screenshot" => "screenshot",
                "close" => "close",
                _ => "assert",
            };
            session.record_trace(
                ids,
                &TraceEvent::JourneyStep {
                    step_index: self.index,
                    command,
                    ok: true,
                },
            );
        }
    }
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn dispatch_type_text(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    text: &str,
) -> Result<(), String> {
    for ch in text.chars() {
        let s = ch.to_string();
        let event = RichEvent::KeyDown {
            key_code: classify_key_code(&s, &s),
            text: s.clone(),
            unmodified: s,
            modifiers: Modifiers::NONE,
            at: None,
        };
        let _ = handle_rich_event(session, event, handle, pending_scroll)?;
    }
    Ok(())
}

fn dispatch_click_link(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    query: &str,
) -> Result<String, String> {
    let target = {
        let tab = session.active_mut();
        tab.browser
            .visible_link_center_with_renderer(&tab.viewport_renderer, query)
            .map_err(|err| format!("click_link {query:?} layout failed: {err}"))?
    };
    let Some((vx, vy, href, text)) = target else {
        return Err(format!(
            "click_link {query:?} found no visible clickable link on {}",
            session.active().url
        ));
    };
    dispatch_viewport_click(session, handle, pending_scroll, vx, vy)?;
    Ok(format!(
        "click_link:{}->{}",
        truncate(&text, 30),
        truncate(&href, 48)
    ))
}

fn dispatch_right_click_link(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    query: &str,
) -> Result<String, String> {
    let target = {
        let tab = session.active_mut();
        tab.browser
            .visible_link_center_with_renderer(&tab.viewport_renderer, query)
            .map_err(|err| format!("right_click_link {query:?} layout failed: {err}"))?
    };
    let Some((vx, vy, href, text)) = target else {
        return Err(format!(
            "right_click_link {query:?} found no visible clickable link on {}",
            session.active().url
        ));
    };
    let zoom = f64::from(session.active().zoom_percent) / 100.0;
    let total_h = f64::from(session.height);
    let chrome_h = session.chrome_height_pts();
    let point = css_to_content_point(
        f64::from(vx) * zoom,
        chrome_h + f64::from(vy) * zoom,
        total_h,
    );
    let _ = handle_rich_event(
        session,
        RichEvent::MouseDown {
            point,
            button: MouseButton::Right,
            click_count: 1,
            modifiers: Modifiers::NONE,
            at: None,
        },
        handle,
        pending_scroll,
    )?;
    Ok(format!(
        "right_click_link:{}->{}",
        truncate(&text, 30),
        truncate(&href, 48)
    ))
}

fn dispatch_hover_link(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    query: &str,
) -> Result<String, String> {
    let target = {
        let tab = session.active_mut();
        tab.browser
            .visible_link_center_with_renderer(&tab.viewport_renderer, query)
            .map_err(|err| format!("hover_link {query:?} layout failed: {err}"))?
    };
    let Some((vx, vy, href, text)) = target else {
        return Err(format!(
            "hover_link {query:?} found no visible link on {}",
            session.active().url
        ));
    };
    let zoom = f64::from(session.active().zoom_percent) / 100.0;
    let total_h = f64::from(session.height);
    let chrome_h = session.chrome_height_pts();
    let point = css_to_content_point(
        f64::from(vx) * zoom,
        chrome_h + f64::from(vy) * zoom,
        total_h,
    );
    let _ = handle_rich_event(
        session,
        RichEvent::MouseMoved { point },
        handle,
        pending_scroll,
    )?;
    Ok(format!(
        "hover_link:{}->{}",
        truncate(&text, 30),
        truncate(&href, 48)
    ))
}

fn find_same_origin_link_with_scroll(
    session: &mut Session,
    handle: &mut Window,
    allowed_origins: &[String],
) -> Result<Option<(f32, f32, String, String)>, String> {
    const MAX_SCROLL_PAGES: usize = 6;
    if let Some(target) = {
        let tab = session.active_mut();
        tab.browser
            .visible_same_origin_link_center_with_renderer(&tab.viewport_renderer, allowed_origins)
            .map_err(|err| format!("click_same_origin_link layout failed: {err}"))?
    } {
        return Ok(Some(target));
    }
    // On narrow/responsive viewports where header navigation collapses behind a
    // hamburger toggle, safe same-origin links often begin just below the
    // initial fold. Scroll viewport-by-viewport so the cached HitTestScene
    // updates and any click lands at genuine visible viewport coordinates.
    let root = session.active().browser.root_frame();
    let initial_scroll = session
        .active_mut()
        .browser
        .frame_scroll(root)
        .unwrap_or((0, 0));
    let step_px = (i32::try_from(session.page_height_pts()).unwrap_or(600) * 3 / 4).max(200);
    let mut prev_y = initial_scroll.1;
    for _ in 0..MAX_SCROLL_PAGES {
        let next_y = prev_y.saturating_add(step_px);
        let _ = session
            .active_mut()
            .browser
            .scroll_to(initial_scroll.0, next_y);
        let actual_y = session
            .active_mut()
            .browser
            .frame_scroll(root)
            .map_or(prev_y, |(_, y)| y);
        if actual_y == prev_y {
            break;
        }
        prev_y = actual_y;
        session.active_mut().invalidate_for_scroll();
        session.present(handle)?;
        let target = {
            let tab = session.active_mut();
            tab.browser
                .visible_same_origin_link_center_with_renderer(
                    &tab.viewport_renderer,
                    allowed_origins,
                )
                .map_err(|err| format!("click_same_origin_link layout failed: {err}"))?
        };
        if target.is_some() {
            return Ok(target);
        }
    }
    let _ = session
        .active_mut()
        .browser
        .scroll_to(initial_scroll.0, initial_scroll.1);
    session.active_mut().invalidate_for_scroll();
    session.present(handle)?;
    Ok(None)
}

fn dispatch_click_same_origin_link(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    allowed_origins: &[String],
) -> Result<String, String> {
    let target = find_same_origin_link_with_scroll(session, handle, allowed_origins)?;
    let Some((vx, vy, href, text)) = target else {
        return Err(format!(
            "click_same_origin_link found no visible safe same-origin link on {}",
            session.active().url
        ));
    };
    dispatch_viewport_click(session, handle, pending_scroll, vx, vy)?;
    Ok(format!(
        "click_same_origin_link:{}->{}",
        truncate(&text, 30),
        truncate(&href, 48)
    ))
}

fn dispatch_focus_text_input(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
) -> Result<String, String> {
    let target = {
        let tab = session.active_mut();
        tab.browser
            .visible_text_input_center_with_renderer(&tab.viewport_renderer)
            .map_err(|err| format!("focus_text_input layout failed: {err}"))?
    };
    let Some((vx, vy, label)) = target else {
        return Err(format!(
            "focus_text_input found no visible text input on {}",
            session.active().url
        ));
    };
    dispatch_viewport_click(session, handle, pending_scroll, vx, vy)?;
    Ok(format!("focus_text_input:{}", truncate(&label, 32)))
}

fn dispatch_viewport_click(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    vx: f32,
    vy: f32,
) -> Result<(), String> {
    let zoom = f64::from(session.active().zoom_percent) / 100.0;
    let total_h = f64::from(session.height);
    let chrome_h = session.chrome_height_pts();
    dispatch_click(
        session,
        handle,
        pending_scroll,
        f64::from(vx) * zoom,
        chrome_h + f64::from(vy) * zoom,
        total_h,
    )
}

fn check_assert_url(session: &Session, needle: &str) -> Result<String, String> {
    let actual = &session.active().url;
    if !contains_ignore_case(actual, needle) {
        return Err(format!(
            "assert_url failed: expected {needle:?} in {actual:?}"
        ));
    }
    Ok(format!("assert_url:{actual}"))
}

fn check_origin_allowed(session: &Session, origins: &[String]) -> Result<String, String> {
    let actual = &session.active().url;
    let parsed = ae_url::Url::parse(actual)
        .map_err(|err| format!("assert_origin_allowed: invalid URL {actual:?}: {err}"))?;
    let host = parsed.hostname();
    let origin = match parsed.port() {
        Some(port) => format!("{}//{host}:{port}", parsed.protocol()),
        None => format!("{}//{host}", parsed.protocol()),
    };
    if !origins.iter().any(|o| o.eq_ignore_ascii_case(&origin)) {
        return Err(format!(
            "assert_origin_allowed failed: origin {origin:?} not in {origins:?}"
        ));
    }
    Ok(format!("assert_origin_allowed:{origin}"))
}

fn check_assert_title(session: &Session, needle: &str) -> Result<String, String> {
    let actual = session.active().title();
    if !contains_ignore_case(&actual, needle) {
        return Err(format!(
            "assert_title failed: expected {needle:?} in {actual:?}"
        ));
    }
    Ok(format!("assert_title:{}", truncate(&actual, 40)))
}

fn check_assert_text(session: &mut Session, needle: &str) -> Result<String, String> {
    let text = session
        .active_mut()
        .browser
        .visible_text()
        .map_err(|err| err.to_string())?;
    if !contains_ignore_case(&text, needle) {
        return Err(format!(
            "assert_text failed: expected {needle:?} in visible text (len={}, sample={:?})",
            text.len(),
            truncate(&text, 160)
        ));
    }
    Ok(format!("assert_text:{needle}"))
}

fn check_visible_words(session: &mut Session, min_words: usize) -> Result<String, String> {
    let text = session
        .active_mut()
        .browser
        .visible_text()
        .map_err(|err| err.to_string())?;
    let count = text.split_whitespace().count();
    if count < min_words {
        return Err(format!(
            "assert_visible_words_gte failed: words={count} < {min_words} on {}",
            session.active().url
        ));
    }
    Ok(format!("assert_visible_words:{count}>={min_words}"))
}

fn check_focused_value(session: &mut Session, needle: &str) -> Result<String, String> {
    let val = session
        .active_mut()
        .browser
        .focused_control_value()
        .map_err(|err| err.to_string())?
        .unwrap_or_default();
    if !contains_ignore_case(&val, needle) {
        return Err(format!(
            "assert_focused_value_contains failed: expected {needle:?} in {val:?}"
        ));
    }
    Ok(format!("assert_focused_value:{}", truncate(&val, 40)))
}

fn check_focused_id(session: &mut Session, expected: &str) -> Result<String, String> {
    let actual = session
        .active_mut()
        .browser
        .focused_element_id()
        .unwrap_or_default();
    if actual != expected {
        return Err(format!(
            "assert_focused_id failed: expected {expected:?}, got {actual:?}"
        ));
    }
    Ok(format!("assert_focused_id:{actual}"))
}

fn check_selection_contains(session: &mut Session, needle: &str) -> Result<String, String> {
    let selected = session
        .active_mut()
        .browser
        .copy_root_selection_or_control_checked()
        .map_err(|err| err.to_string())?
        .text;
    if !contains_ignore_case(&selected, needle) {
        return Err(format!(
            "assert_selection_contains failed: expected {needle:?} in {selected:?}"
        ));
    }
    Ok(format!(
        "assert_selection_contains:{}",
        truncate(&selected, 40)
    ))
}

fn check_clipboard_equals(expected: &str) -> Result<String, String> {
    let actual = clipboard::read_text()?;
    if actual != expected {
        return Err(format!(
            "assert_clipboard_equals failed: expected {expected:?}, got {actual:?}"
        ));
    }
    Ok("assert_clipboard_equals:ok".to_owned())
}

fn check_tab_count(session: &Session, expected: usize) -> Result<String, String> {
    let actual = session.tabs.len();
    if actual != expected {
        return Err(format!(
            "assert_tab_count failed: expected {expected}, got {actual}"
        ));
    }
    Ok(format!("assert_tab_count:{actual}"))
}

fn check_find_matches(session: &Session, min_count: usize) -> Result<String, String> {
    let count = session.find_matches.hits.len();
    if count <= min_count {
        return Err(format!(
            "assert_find_matches_gt failed: matches={count} is not > {min_count} (query={:?})",
            session.find_edit.text
        ));
    }
    Ok(format!("assert_find_matches:{count}>{min_count}"))
}

fn check_stopped(session: &Session) -> Result<String, String> {
    if session.counters.navigations_stopped == 0 || session.active().loading {
        return Err(format!(
            "assert_stopped failed: stopped={}, loading={}",
            session.counters.navigations_stopped,
            session.active().loading
        ));
    }
    Ok(format!(
        "assert_stopped:{}",
        session.counters.navigations_stopped
    ))
}

fn check_error_page(session: &mut Session) -> Result<String, String> {
    let text = session
        .active_mut()
        .browser
        .visible_text()
        .map_err(|err| err.to_string())?;
    if session.active().pending_reload_url.is_none()
        || !text.contains("This page could not be loaded")
    {
        return Err(format!(
            "assert_error_page failed: pending_reload={:?}, text={:?}",
            session.active().pending_reload_url,
            truncate(&text, 120)
        ));
    }
    Ok("assert_error_page:ok".to_owned())
}

fn check_no_error_page(session: &Session) -> Result<String, String> {
    if session.active().pending_reload_url.is_some() || session.active().crashed {
        return Err(format!(
            "assert_no_error_page failed: url={}, crashed={}, status={:?}",
            session.active().url,
            session.active().crashed,
            session.status
        ));
    }
    Ok("assert_no_error_page:ok".to_owned())
}

fn capture_native_screenshot(handle: &Window, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let wid = handle.window_number().map_err(|err| err.to_string())?;
    if wid == 0 {
        return Err("screenshot failed: NSWindow windowNumber was 0".to_owned());
    }
    std::thread::sleep(Duration::from_millis(120));
    let status = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-o", "-l", &wid.to_string()])
        .arg(path)
        .status()
        .map_err(|err| format!("screencapture spawn failed: {err}"))?;
    if !status.success() {
        return Err(format!(
            "screencapture failed with {status} for {}",
            path.display()
        ));
    }
    Ok(())
}

fn css_to_content_point(x: f64, y: f64, total_h: f64) -> ContentPoint {
    ContentPoint { x, y: total_h - y }
}

fn dispatch_click(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    x: f64,
    y: f64,
    total_h: f64,
) -> Result<(), String> {
    let point = css_to_content_point(x, y, total_h);
    let _ = handle_rich_event(
        session,
        RichEvent::MouseDown {
            point,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: Modifiers::NONE,
            at: None,
        },
        handle,
        pending_scroll,
    )?;
    let _ = handle_rich_event(
        session,
        RichEvent::MouseUp {
            point,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
            at: None,
        },
        handle,
        pending_scroll,
    )?;
    Ok(())
}

/// Runs the native macOS browser window until closed or `timeout_ms` elapses.
///
/// # Errors
/// Missing renderer binary, unreadable local target, or `AppKit` failure.
pub(crate) fn run(config: &WindowLaunchConfig) -> Result<String, String> {
    let journey_steps = match &config.script {
        Some(path) => Some(window_journey::load_script(path)?),
        None => None,
    };
    let launcher = ProcessLauncher::SandboxedRenderer(
        locate_renderer_binary().map_err(|error| error.to_string())?,
    );
    let (width, height) = (
        config.width.unwrap_or(DEFAULT_WIDTH).clamp(360, 4096),
        config.height.unwrap_or(DEFAULT_HEIGHT).clamp(240, 2400),
    );
    let mut window =
        Window::open(width, height, "Aux Engine Preview").map_err(|error| error.to_string())?;
    let backing_scale = window
        .backing_scale_factor()
        .map_err(|error| error.to_string())?
        .clamp(1.0, 4.0);
    let env_theme = std::env::var("AUX_PREVIEW_THEME").ok();
    let (theme, theme_locked) = resolve_initial_theme(
        config.theme,
        env_theme.as_deref(),
        window.appearance().unwrap_or(Appearance::Light),
    );
    let session = open_window_session(
        &config.targets,
        launcher,
        width,
        height,
        backing_scale,
        theme,
        theme_locked,
        config.profile_dir.as_deref(),
    )?;
    session.borrow_mut().present(&mut window)?;

    let pending_scroll: PendingScroll = Rc::new(Cell::new(None));
    let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let journey = Rc::new(RefCell::new(journey_steps.map(JourneyRunner::new)));

    let mut handle = window.clone();
    let handler_session = Rc::clone(&session);
    let handler_scroll = Rc::clone(&pending_scroll);
    let handler_error = Rc::clone(&error);
    let mut handler = move |event: RichEvent| -> EventDisposition {
        let Ok(mut session) = handler_session.try_borrow_mut() else {
            return EventDisposition::Handled;
        };
        match handle_rich_event(&mut session, event, &mut handle, &handler_scroll) {
            Ok(disp) => disp,
            Err(problem) => {
                if let Ok(mut slot) = handler_error.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = Some(problem);
                }
                EventDisposition::Handled
            }
        }
    };

    let mut idle_handle = window.clone();
    let idle_session = Rc::clone(&session);
    let idle_scroll = Rc::clone(&pending_scroll);
    let idle_error = Rc::clone(&error);
    let idle_journey = Rc::clone(&journey);
    let mut schedule = move |wake: PumpWake| -> Option<Duration> {
        run_schedule_step(
            wake,
            &idle_session,
            &mut idle_handle,
            &idle_scroll,
            &idle_journey,
            &idle_error,
        )
    };

    let pump_receipt = window
        .run_rich_with_schedule(
            config.timeout_ms.map(Duration::from_millis),
            &mut handler,
            &mut schedule,
        )
        .map_err(|error| error.to_string())?;
    let pending = error.try_borrow().ok().and_then(|slot| slot.clone());
    if let Some(problem) = pending {
        return Err(format!("window input failed: {problem}"));
    }
    if std::env::var_os("AUX_IDLE_DEBUG").is_some() {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            format!(
                "PUMP-OK close={:?} frames={}\n",
                pump_receipt.close_reason, pump_receipt.frames_presented
            )
            .as_bytes(),
        );
    }
    let mut session = session.borrow_mut();
    record_session_end_trace(&mut session, &pump_receipt);
    flush_session_cpu_trace(&mut session, backing_scale);
    session.teardown_host_views(&mut window);
    Ok(format_receipt(&mut session, backing_scale, &pump_receipt))
}

fn record_session_end_trace(session: &mut Session, pump_receipt: &ae_appkit::Receipt) {
    if session.trace.is_none() {
        return;
    }
    let reason = match pump_receipt.close_reason {
        ae_appkit::CloseReason::Timeout => "timeout",
        ae_appkit::CloseReason::UserClosed => "user-closed",
    };
    let ids = session.active_trace_ids();
    let event = TraceEvent::SessionEnd {
        reason,
        tabs: session.tabs.len(),
        navigations: session.counters.navigations,
        frames_presented: pump_receipt.frames_presented,
    };
    session.record_trace(ids, &event);
    if let Some(trace) = session.trace.as_mut() {
        trace.flush();
    }
}

fn trace_rich_input_event(session: &mut Session, event: &RichEvent, total_h: f64, chrome_h: f64) {
    if session.trace.is_none() {
        return;
    }
    let input_id = match event {
        RichEvent::MouseDown { .. }
        | RichEvent::MouseUp { .. }
        | RichEvent::KeyDown { .. }
        | RichEvent::ScrollWheel { .. } => session.alloc_input_event_id(),
        _ => return,
    };
    let mut ids = session.active().trace_ids();
    ids.input_event_id = Some(input_id);
    let trace_event = match event {
        RichEvent::MouseDown {
            point,
            button,
            click_count,
            ..
        } => {
            let (_, y) = ae_appkit::content_point_to_css(*point, total_h);
            TraceEvent::InputPointer {
                action: "down",
                button: match button {
                    MouseButton::Left => "left",
                    MouseButton::Right => "right",
                },
                region: if session.context_menu.is_some() {
                    "context_menu"
                } else if y < chrome_h {
                    "chrome"
                } else {
                    "page"
                },
                click_count: *click_count,
            }
        }
        RichEvent::MouseUp { point, button, .. } => {
            let (_, y) = ae_appkit::content_point_to_css(*point, total_h);
            TraceEvent::InputPointer {
                action: "up",
                button: match button {
                    MouseButton::Left => "left",
                    MouseButton::Right => "right",
                },
                region: if y < chrome_h { "chrome" } else { "page" },
                click_count: 0,
            }
        }
        RichEvent::ScrollWheel { point, .. } => {
            let (_, y) = ae_appkit::content_point_to_css(*point, total_h);
            TraceEvent::InputPointer {
                action: "wheel",
                button: "none",
                region: if y < chrome_h { "chrome" } else { "page" },
                click_count: 0,
            }
        }
        RichEvent::KeyDown {
            text,
            key_code,
            modifiers,
            ..
        } => classify_trace_key_event(session.focus, text, *key_code, *modifiers),
        _ => return,
    };
    session.record_trace(ids, &trace_event);
}

fn classify_trace_key_event(
    focus: InputFocus,
    text: &str,
    key_code: KeyCode,
    modifiers: Modifiers,
) -> TraceEvent {
    let mod_bits = u8::from(modifiers.shift())
        | (u8::from(modifiers.control()) << 1)
        | (u8::from(modifiers.option()) << 2)
        | (u8::from(modifiers.command()) << 3);
    let key_class = if modifiers.command() {
        "shortcut"
    } else {
        match key_code {
            KeyCode::Enter => "enter",
            KeyCode::Escape => "escape",
            KeyCode::Backspace | KeyCode::ForwardDelete => "delete",
            KeyCode::Tab => "tab",
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown => "navigation",
            KeyCode::Space | KeyCode::Character(_) => "printable",
            KeyCode::Unknown => "unknown",
        }
    };
    let focus_label = match focus {
        InputFocus::Page => "page",
        InputFocus::Omnibox => "omnibox",
        InputFocus::FindBar => "find_bar",
    };
    let text_meta = (!modifiers.command() && !text.is_empty())
        .then(|| RedactedTextMeta::from_text(text, false));
    TraceEvent::InputKey {
        key_class,
        focus: focus_label,
        modifiers: mod_bits,
        text: text_meta,
    }
}

fn run_schedule_step(
    wake: PumpWake,
    idle_session: &Rc<RefCell<Session>>,
    idle_handle: &mut Window,
    idle_scroll: &PendingScroll,
    idle_journey: &Rc<RefCell<Option<JourneyRunner>>>,
    idle_error: &Rc<RefCell<Option<String>>>,
) -> Option<Duration> {
    let Ok(mut session) = idle_session.try_borrow_mut() else {
        return Some(Duration::from_millis(16));
    };
    session.visibility = map_visibility(wake.visibility);
    let wake_reason = if wake.events_drained > 0 {
        WakeReason::UserInput
    } else {
        session.scheduled_wake_reason
    };
    if let Some(trace) = &mut session.cpu_trace {
        trace.record_wakeup(wake_reason);
    }
    let mut runner = idle_journey.borrow_mut();
    match idle_tick(&mut session, idle_handle, idle_scroll, runner.as_mut()) {
        Ok(Some((delay, next_reason))) => {
            session.scheduled_wake_reason = next_reason;
            Some(delay)
        }
        Ok(None) => None,
        Err(problem) => {
            if std::env::var_os("AUX_IDLE_DEBUG").is_some() {
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr(),
                    format!("IDLE-ERR: {problem}\n").as_bytes(),
                );
            }
            if let Ok(mut slot) = idle_error.try_borrow_mut()
                && slot.is_none()
            {
                *slot = Some(problem);
            }
            session.should_close = true;
            let _ = idle_handle.request_close();
            None
        }
    }
}

fn flush_session_cpu_trace(session: &mut Session, backing_scale: f64) {
    let final_url = session.active().url.clone();
    let (final_w, final_h) = (session.width, session.height);
    if let Some(trace) = &mut session.cpu_trace {
        trace.update_context(&final_url, (final_w, final_h), backing_scale);
        let _ = trace.flush_to_disk();
    }
}

fn handle_pointer_rich_event(
    session: &mut Session,
    event: &RichEvent,
    total_h: f64,
    chrome_h: f64,
    handle: &mut Window,
) -> Result<EventDisposition, String> {
    match *event {
        RichEvent::MouseDown {
            point,
            button: MouseButton::Left,
            click_count,
            ..
        } => {
            if let Some(probe) = &session.probe {
                probe.last_content_point.set(Some((point.x, point.y)));
            }
            session.active_mut().schedule.note_activity();
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            if session.handle_context_menu_click(x, y, handle)? {
                session.page_pointer = PagePointerState::Idle;
                return Ok(EventDisposition::Handled);
            }
            if y < chrome_h {
                session.page_pointer = PagePointerState::Idle;
                return session.handle_chrome_click(x, y, click_count, handle);
            }
            session.handle_page_mouse_down(x, y - chrome_h, click_count, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseDown {
            point,
            button: MouseButton::Right,
            ..
        } => {
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            session.open_context_menu(x, y, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseUp {
            button: MouseButton::Right,
            ..
        } => Ok(EventDisposition::Handled),
        RichEvent::MouseUp {
            point, modifiers, ..
        } => {
            session.dragging_tab = None;
            if session.page_pointer == PagePointerState::Pressed {
                session.page_pointer = PagePointerState::Idle;
                let (x, y) = ae_appkit::content_point_to_css(point, total_h);
                session.handle_page_mouse_up(x, (y - chrome_h).max(0.0), modifiers, handle)?;
            }
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseDragged { point, .. } => {
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            if session.dragging_tab.is_some() && y < ae_shell::window_chrome::TAB_ROW_HEIGHT {
                session.handle_drag(x, handle)?;
            } else if session.page_pointer == PagePointerState::Pressed && y >= chrome_h {
                session.handle_page_pointer_move(x, y - chrome_h, true, handle)?;
            }
            Ok(EventDisposition::Handled)
        }
        RichEvent::MouseMoved { point } => {
            handle_mouse_moved(session, point, total_h, chrome_h, handle)
        }
        _ => Ok(EventDisposition::Handled),
    }
}

fn handle_rich_event(
    session: &mut Session,
    event: RichEvent,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
) -> Result<EventDisposition, String> {
    let total_h = f64::from(session.height);
    let chrome_h = session.chrome_height_pts();
    trace_rich_input_event(session, &event, total_h, chrome_h);
    match event {
        RichEvent::MouseDown { .. }
        | RichEvent::MouseUp { .. }
        | RichEvent::MouseDragged { .. }
        | RichEvent::MouseMoved { .. } => {
            handle_pointer_rich_event(session, &event, total_h, chrome_h, handle)
        }
        RichEvent::ScrollWheel { point, dx, dy, .. } => {
            if session.context_menu.take().is_some() {
                session.present(handle)?;
            }
            let (x, y) = ae_appkit::content_point_to_css(point, total_h);
            if y < ae_shell::window_chrome::TAB_ROW_HEIGHT {
                session.scroll_tab_strip(dx, dy, handle)?;
                return Ok(EventDisposition::Handled);
            }
            if y < chrome_h {
                return Ok(EventDisposition::Handled);
            }
            let zoom = f64::from(session.active().zoom_percent) / 100.0;
            #[allow(clippy::cast_possible_truncation)]
            let (lx, ly) = ((x / zoom) as f32, ((y - chrome_h) / zoom) as f32);
            #[allow(clippy::cast_possible_truncation)]
            let (delta_x, delta_y) = ((-dx / zoom) as f32, (-dy / zoom) as f32);
            let (_, _, acc_x, acc_y) = pending_scroll.get().unwrap_or((lx, ly, 0.0, 0.0));
            pending_scroll.set(Some((lx, ly, acc_x + delta_x, acc_y + delta_y)));
            Ok(EventDisposition::Handled)
        }
        RichEvent::KeyDown {
            text,
            unmodified,
            key_code,
            modifiers,
            ..
        } => {
            session.active_mut().schedule.note_activity();
            session.handle_key_down(&text, &unmodified, key_code, modifiers, handle)?;
            session.record_focus_probe();
            Ok(EventDisposition::Handled)
        }
        RichEvent::ImePreedit {
            text,
            selection_utf16,
        } => {
            session.active_mut().schedule.note_activity();
            session.handle_ime_preedit(&text, selection_utf16, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::ImeCommit { text } => {
            session.active_mut().schedule.note_activity();
            session.handle_ime_commit(&text, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::ImeCancel => {
            session.active_mut().schedule.note_activity();
            session.handle_ime_cancel(handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::Resized { content_pts } => {
            session.active_mut().schedule.note_activity();
            let (w, h) = (pts_to_u32(content_pts.0), pts_to_u32(content_pts.1));
            session.resize(w, h, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::AppearanceChanged { appearance } => {
            handle_appearance_changed(session, appearance, handle)?;
            Ok(EventDisposition::Handled)
        }
        RichEvent::VisibilityChanged { visibility } => {
            handle_visibility_changed(session, visibility, handle)?;
            Ok(EventDisposition::Handled)
        }
    }
}

fn handle_appearance_changed(
    session: &mut Session,
    appearance: Appearance,
    handle: &mut Window,
) -> Result<(), String> {
    if session.theme_locked {
        return Ok(());
    }
    let new_theme = match appearance {
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    if new_theme != session.theme {
        session.theme = new_theme;
        let notice = session.appearance_notice();
        for tab in &mut session.tabs {
            tab.page.set_appearance(notice.clone());
        }
        if matches!(session.active().url.as_str(), "about:newtab" | "about:aux") {
            let url = session.active().url.clone();
            let _ = session.load_internal_page(&url);
        }
        session.present(handle)?;
    }
    Ok(())
}

fn handle_visibility_changed(
    session: &mut Session,
    visibility: Visibility,
    handle: &mut Window,
) -> Result<(), String> {
    let next = map_visibility(visibility);
    let became_visible = !session.visibility.should_paint() && next.should_paint();
    session.visibility = next;
    session.sync_tab_pacers();
    if became_visible {
        session.active_mut().schedule.note_activity();
        let needs_restore_paint = session.active().schedule.dirty_while_hidden
            || session.active().schedule.pending_damage.is_some();
        if needs_restore_paint {
            session.present(handle)?;
        }
    }
    Ok(())
}

/// `KeyboardEvent.key` value for a non-printing key, as the host expects it.
fn host_key_name(key_code: KeyCode) -> Option<&'static str> {
    match key_code {
        KeyCode::Backspace => Some("Backspace"),
        KeyCode::ForwardDelete => Some("Delete"),
        KeyCode::Tab => Some("Tab"),
        KeyCode::Enter => Some("Enter"),
        KeyCode::Escape => Some("Escape"),
        KeyCode::Left => Some("ArrowLeft"),
        KeyCode::Right => Some("ArrowRight"),
        KeyCode::Up => Some("ArrowUp"),
        KeyCode::Down => Some("ArrowDown"),
        KeyCode::Home => Some("Home"),
        KeyCode::End => Some("End"),
        KeyCode::PageUp => Some("PageUp"),
        KeyCode::PageDown => Some("PageDown"),
        KeyCode::Space | KeyCode::Character(_) | KeyCode::Unknown => None,
    }
}

/// Host modifiers from `AppKit` modifier flags.
fn host_modifiers(modifiers: Modifiers) -> ae_embed::host::Modifiers {
    ae_embed::host::Modifiers {
        shift: modifiers.shift(),
        control: modifiers.control(),
        alt: modifiers.option(),
        meta: modifiers.command(),
    }
}

fn map_visibility(visibility: Visibility) -> WindowVisibility {
    match visibility {
        Visibility::Visible => WindowVisibility::Visible,
        Visibility::Occluded => WindowVisibility::Occluded,
        Visibility::Minimized => WindowVisibility::Minimized,
    }
}

fn map_pacer_visibility(visibility: WindowVisibility) -> PresentationVisibility {
    match visibility {
        WindowVisibility::Visible => PresentationVisibility::Visible,
        WindowVisibility::Occluded => PresentationVisibility::Occluded,
        WindowVisibility::Minimized => PresentationVisibility::Minimized,
        WindowVisibility::Closed => PresentationVisibility::Hidden,
    }
}

fn push_wake(
    current: &mut Option<(Duration, WakeReason)>,
    candidate: Duration,
    reason: WakeReason,
) {
    if !matches!(*current, Some((best, _)) if best <= candidate) {
        *current = Some((candidate, reason));
    }
}

fn animation_interval_for(session: &Session, is_network: bool) -> Duration {
    let reduced = session.motion == MotionPreference::Reduced;
    if reduced {
        return Duration::from_millis(1200);
    }
    if session.last_page_render_ms <= 8 {
        return Duration::from_millis(16);
    }
    if is_network {
        let adaptive_ms = session
            .last_page_render_ms
            .saturating_mul(2)
            .clamp(250, 2500);
        Duration::from_millis(adaptive_ms)
    } else {
        let adaptive_ms = session.last_page_render_ms.saturating_mul(2).clamp(16, 500);
        Duration::from_millis(adaptive_ms)
    }
}

fn schedule_next_visual_wakes(
    session: &mut Session,
    is_network: bool,
    tick_ran_callbacks: bool,
    tick_mutated: bool,
    next_wake: &mut Option<(Duration, WakeReason)>,
) {
    if let Some(delay) = session.active().viewport_renderer.font_period_ends_in() {
        push_wake(next_wake, delay, WakeReason::Timer);
    }
    if session.active().loading
        || session.active().unresponsive
        || session.active().browser.any_frame_busy()
    {
        return;
    }
    let anim_settled = session.active().schedule.settled_anim_frames >= 2;
    let dom_animating = session.active_mut().browser.has_active_dom_animations();
    let still_animating = !anim_settled && (session.animated.get() || dom_animating);
    if still_animating {
        let next_interval = animation_interval_for(session, is_network);
        let pacer_delay = session
            .active()
            .schedule
            .pacer
            .as_ref()
            .and_then(|pacer| {
                let now_ns = session.active().schedule.pacer_now_ns();
                pacer
                    .next_wake_ns(now_ns)
                    .map(|wake_ns| Duration::from_nanos(wake_ns.saturating_sub(now_ns)))
            })
            .unwrap_or(next_interval);
        let remaining = next_interval
            .max(pacer_delay)
            .saturating_sub(session.last_anim_present.elapsed());
        // Never emit a zero-duration animation wake: if the condition did not
        // present on this turn, sleep the full interval instead of busy-spinning.
        let delay = if remaining.is_zero() {
            next_interval.max(Duration::from_millis(8))
        } else {
            remaining
        };
        push_wake(next_wake, delay, WakeReason::Animation);
    }
    let now_ms =
        i64::try_from(session.active().nav_started.elapsed().as_millis()).unwrap_or(i64::MAX);
    if let Some(deadline_ms) = session.active_mut().browser.next_wake_deadline_ms(now_ms) {
        let raw_delay =
            Duration::from_millis(u64::try_from(deadline_ms.saturating_sub(now_ms)).unwrap_or(0));
        let delay = if !raw_delay.is_zero() {
            raw_delay
        } else if tick_mutated {
            animation_interval_for(session, is_network).max(Duration::from_millis(8))
        } else if session.active().schedule.noop_tick_streak > 0 {
            let backoff = session.active().schedule.noop_backoff();
            let remaining =
                backoff.saturating_sub(session.active().schedule.last_tick_at.elapsed());
            if remaining.is_zero() {
                backoff
            } else {
                remaining
            }
        } else {
            Duration::from_millis(16)
        };
        let reason = if tick_ran_callbacks && tick_mutated {
            WakeReason::Animation
        } else {
            WakeReason::Timer
        };
        push_wake(next_wake, delay, reason);
    }
}

fn apply_pending_scroll(session: &mut Session, pending_scroll: &PendingScroll) -> bool {
    let Some((x, y, dx, dy)) = pending_scroll.take() else {
        return false;
    };
    if dx == 0.0 && dy == 0.0 {
        return false;
    }
    let scrolled = {
        let Tab {
            browser,
            viewport_renderer,
            ..
        } = session.active_mut();
        browser
            .scroll_at_with_renderer(viewport_renderer, x, y, dx, dy)
            .is_ok()
    };
    if scrolled {
        let tab = session.active_mut();
        tab.schedule.note_activity();
        if let Some(pacer) = tab.schedule.pacer.as_mut() {
            pacer.mark_damage(DamageKind::CompositorOnly);
        }
    }
    scrolled
}

#[allow(clippy::too_many_lines)]
fn idle_tick(
    session: &mut Session,
    handle: &mut Window,
    pending_scroll: &PendingScroll,
    mut journey: Option<&mut JourneyRunner>,
) -> Result<Option<(Duration, WakeReason)>, String> {
    if session.should_close {
        return Ok(None);
    }
    if std::env::var_os("AUX_ASYNC_DEBUG").is_some() {
        let pending: usize = session
            .tabs
            .iter()
            .map(|tab| tab.browser.pending_requests())
            .sum();
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            format!("TICK pending={pending}\n").as_bytes(),
        );
    }
    session.poll_child_deaths(handle);
    // A settled child frame is the new truth for the page: present it before
    // anything else can decide the window is idle.
    // A settled child frame is new truth for the page; present it even when
    // the window currently reports itself occluded, so the buffer and the
    // child frame loop stay current.
    if session.apply_request_outcomes(handle) {
        session.present(handle)?;
    }
    session.poll_pending_navigation(handle)?;
    if let Some(runner) = journey.as_deref_mut() {
        runner.step(session, handle, pending_scroll)?;
        if session.should_close {
            return Ok(None);
        }
    }

    let mut next_wake: Option<(Duration, WakeReason)> = None;
    // Child deaths are delivered to the host, not to this event loop, so an
    // idle window must still look for them.
    push_wake(
        &mut next_wake,
        Duration::from_millis(500),
        WakeReason::Timer,
    );
    if let Some(runner) = journey
        && let Some(delay) = runner.next_wake_delay(session)
    {
        push_wake(&mut next_wake, delay, WakeReason::Journey);
    }
    if session.tabs.iter().any(Tab::has_active_progressive_work) {
        push_wake(
            &mut next_wake,
            Duration::from_millis(25),
            WakeReason::Navigation,
        );
    }
    // Poll in-flight child requests until they all settle, so a frame that
    // arrives while the window is otherwise idle is presented promptly.
    if session.tabs.iter().any(|tab| tab.browser.any_frame_busy()) {
        push_wake(&mut next_wake, Duration::from_millis(4), WakeReason::Timer);
    }

    let scrolled = apply_pending_scroll(session, pending_scroll);

    if !session.visibility.should_paint() {
        if scrolled {
            session.active_mut().invalidate_for_scroll();
            session.active_mut().schedule.dirty_while_hidden = true;
        }
        return Ok(next_wake);
    }

    let is_network =
        session.active().url.starts_with("http://") || session.active().url.starts_with("https://");
    let anim_interval = animation_interval_for(session, is_network);
    let anim_due = !session.active().loading
        && session.animated.get()
        && session.active().schedule.settled_anim_frames < 2
        && session.last_anim_present.elapsed() >= anim_interval;
    let loading = session.active().loading
        || session.active().unresponsive
        || session.active().browser.any_frame_busy();
    let settled_anim = session.active().schedule.settled_anim_frames < 2;
    let dom_animating = if !loading && settled_anim {
        session.active_mut().browser.has_active_dom_animations()
    } else {
        false
    };
    let has_dom_anim = !loading && settled_anim && dom_animating;
    let settling = session.active().schedule.post_commit_settle_ticks > 0
        && session.active().schedule.post_commit_settle_ticks <= MAX_POST_COMMIT_SETTLE_TICKS
        && session
            .active()
            .nav_started
            .elapsed()
            .min(session.active().schedule.last_input_at.elapsed())
            < POST_COMMIT_SETTLE_WINDOW;
    let script_due = if settling {
        is_immediate_script_work_due(session)
    } else {
        is_script_tick_due(session)
    };

    let (tick_ran_callbacks, tick_mutated, spa_url_changed, pending_nav) =
        if script_due || has_dom_anim {
            run_scheduled_browser_tick(session, anim_due || has_dom_anim, script_due)
        } else if anim_due {
            let now_ms = i64::try_from(session.active().nav_started.elapsed().as_millis())
                .unwrap_or(i64::MAX);
            let _ = session.active_mut().browser.advance_animation_clock(now_ms);
            (false, false, false, None)
        } else {
            (false, false, false, None)
        };

    if let Some(nav) = pending_nav {
        session.finish_activation_navigation(Some(nav), Modifiers::NONE, handle)?;
        return Ok(Some((Duration::ZERO, WakeReason::Navigation)));
    }

    if tick_mutated || anim_due || spa_url_changed {
        let reason = if tick_mutated {
            WakeReason::Timer
        } else if spa_url_changed {
            WakeReason::Navigation
        } else {
            WakeReason::Animation
        };
        session.active_mut().schedule.pending_damage = Some(FrameRequest {
            reason,
            earliest_present_after_ms: 0,
            page_dirty: true,
            chrome_dirty: spa_url_changed,
            force_full_page: false,
        });
        session.active_mut().invalidate_cache();
        session.present(handle)?;
        // Stamp AFTER present() so slow frames never eat the next interval.
        session.last_anim_present = Instant::now();
    } else if scrolled {
        session.active_mut().invalidate_for_scroll();
        session.present(handle)?;
    }

    schedule_next_visual_wakes(
        session,
        is_network,
        tick_ran_callbacks,
        tick_mutated,
        &mut next_wake,
    );
    Ok(next_wake)
}

/// Wake delay for a settling `WaitIdle` step: use the exact next due script
/// deadline reported by the child (zero when no near-term work remains), capped
/// by the journey step's remaining timeout. No fixed polling interval.
fn settle_wake_delay(
    near_term_delay_ms: Option<u64>,
    remaining_timeout: Option<Duration>,
) -> Duration {
    let delay = near_term_delay_ms.map_or(Duration::ZERO, Duration::from_millis);
    remaining_timeout.map_or(delay, |remaining| delay.min(remaining))
}

fn near_term_script_delay_ms(session: &mut Session) -> Option<u64> {
    const NEAR_TERM_HORIZON_MS: i64 = 50;
    if session.active().loading
        || session.active().unresponsive
        || session.active().browser.any_frame_busy()
    {
        return None;
    }
    let now_ms =
        i64::try_from(session.active().nav_started.elapsed().as_millis()).unwrap_or(i64::MAX);
    session
        .active_mut()
        .browser
        .next_wake_deadline_ms(now_ms)
        .filter(|&deadline_ms| deadline_ms <= now_ms.saturating_add(NEAR_TERM_HORIZON_MS))
        .map(|deadline_ms| u64::try_from(deadline_ms.saturating_sub(now_ms)).unwrap_or(0))
}

fn is_immediate_script_work_due(session: &mut Session) -> bool {
    if session.active().loading
        || session.active().unresponsive
        || session.active().browser.any_frame_busy()
    {
        return false;
    }
    let now_ms =
        i64::try_from(session.active().nav_started.elapsed().as_millis()).unwrap_or(i64::MAX);
    session
        .active_mut()
        .browser
        .next_wake_deadline_ms(now_ms)
        .is_some_and(|deadline_ms| deadline_ms <= now_ms)
}

fn is_script_tick_due(session: &mut Session) -> bool {
    if session.active().loading
        || session.active().unresponsive
        || session.active().browser.any_frame_busy()
    {
        return false;
    }
    let now_ms =
        i64::try_from(session.active().nav_started.elapsed().as_millis()).unwrap_or(i64::MAX);
    session
        .active_mut()
        .browser
        .next_wake_deadline_ms(now_ms)
        .is_some_and(|deadline_ms| {
            deadline_ms <= now_ms
                && (session.active().schedule.noop_tick_streak == 0
                    || session.active().schedule.last_tick_at.elapsed()
                        >= session.active().schedule.noop_backoff())
        })
}

fn run_scheduled_browser_tick(
    session: &mut Session,
    advance_animation_clock: bool,
    script_due: bool,
) -> (bool, bool, bool, Option<ClickNavigation>) {
    let now_ms =
        i64::try_from(session.active().nav_started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let outcome = session
        .active_mut()
        .browser
        .tick_scheduled(now_ms, advance_animation_clock)
        .unwrap_or_default();
    if let Some(trace) = &mut session.cpu_trace {
        trace.record_tick(outcome.dom_mutated);
    }
    let tab = session.active_mut();
    tab.schedule.last_tick_at = Instant::now();
    tab.schedule.last_tick_mutated = outcome.dom_mutated;
    if outcome.dom_mutated {
        tab.schedule.noop_tick_streak = 0;
        tab.schedule.settled_anim_frames = 0;
    } else if outcome.callbacks_ran || script_due {
        tab.schedule.noop_tick_streak = tab.schedule.noop_tick_streak.saturating_add(1);
    }
    if let Some(pending_nav) = tab.browser.take_root_pending_navigation() {
        return (
            outcome.callbacks_ran,
            outcome.dom_mutated,
            false,
            Some(pending_nav),
        );
    }
    let mut spa_url_changed = false;
    if let Some(spa_url) = tab.browser.sync_root_spa_url() {
        if let Ok(tok) = tab.nav.begin(&spa_url, NavigationMethod::Get) {
            let _ = tab.nav.commit(tok, &spa_url, 200, NavigationMethod::Get);
        }
        tab.url = spa_url;
        session.counters.navigations = session.counters.navigations.saturating_add(1);
        spa_url_changed = true;
    }
    (
        outcome.callbacks_ran,
        outcome.dom_mutated,
        spa_url_changed,
        None,
    )
}

#[allow(clippy::too_many_lines)]
fn format_receipt(
    session: &mut Session,
    backing_scale: f64,
    pump_receipt: &ae_appkit::Receipt,
) -> String {
    let failures = session
        .counters
        .navigation_failures
        .last()
        .map_or_else(String::new, |failure| truncate(failure, 120));
    let scripts: usize = session
        .tabs
        .iter()
        .map(|tab| tab.browser.scripts_executed())
        .sum();
    let script_errors: usize = session.tabs.iter().map(Tab::script_errors).sum();
    let title = session.active().title();
    let visible_words = session
        .active_mut()
        .browser
        .visible_text()
        .map_or(0, |text| text.split_whitespace().count());
    let root = session.active().browser.root_frame();
    let scroll_y = session
        .active_mut()
        .browser
        .frame_scroll(root)
        .map_or(0, |(_, y)| y);
    let active = session.active();
    let mut lines = vec![
        format!(
            "window=created {}x{} title={title} chrome={CHROME_HEIGHT}",
            session.width, session.height
        ),
        format!("final_url={}", active.url),
        format!("visible_words={visible_words}"),
        format!("scroll_y={scroll_y}"),
        format!("crashed={}", active.crashed),
        format!("error_page={}", active.pending_reload_url.is_some()),
        format!("tabs={}", session.tabs.len()),
        format!("frames_presented={}", pump_receipt.frames_presented),
        format!("close_reason={}", pump_receipt.close_reason),
        format!("events_handled={}", pump_receipt.events_handled),
        format!("clicks={}", pump_receipt.clicks),
        format!("keys={}", pump_receipt.keys),
        format!("resizes={}", pump_receipt.resizes),
        format!("typed_refused={}", session.counters.refused_chars),
        format!("navigations={}", session.counters.navigations),
        format!(
            "navigations_stopped={}",
            session.counters.navigations_stopped
        ),
        format!("navigation_failure={failures}"),
        format!("scripts_executed={scripts}"),
        format!("script_errors={script_errors}"),
        format!("backing_scale={backing_scale}"),
    ];
    // Host contract counters. `frames_in_flight` and `frame_bytes_in_flight`
    // must reach zero after teardown: a non-zero value is a leaked frame.
    let (layers, stale_layers) = session.surface_counters.unwrap_or((0, 0));
    let host_frames: usize = session
        .tabs
        .iter()
        .map(|tab| tab.page.frames_in_flight())
        .sum();
    let host_bytes: usize = session
        .tabs
        .iter()
        .map(|tab| tab.page.frame_bytes_in_flight())
        .sum();
    let host_errors: u64 = session
        .tabs
        .iter()
        .map(|tab| tab.page.counters().errors)
        .sum();
    let host_stale: u64 = session
        .tabs
        .iter()
        .map(|tab| tab.page.counters().stale)
        .sum();
    lines.push(format!(
        "surfaces_attached={}",
        session.counters.surfaces_attached
    ));
    lines.push(format!(
        "surfaces_reattached={}",
        session.counters.surfaces_reattached
    ));
    lines.push(format!(
        "surfaces_suspended={}",
        session.counters.surfaces_suspended
    ));
    lines.push(format!(
        "surfaces_detached={}",
        session.counters.surfaces_detached
    ));
    lines.push(format!(
        "frames_submitted={}",
        session.counters.frames_submitted
    ));
    lines.push(format!(
        "frames_host_presented={}",
        session.counters.frames_presented
    ));
    lines.push(format!(
        "frames_coalesced={}",
        session.counters.frames_coalesced
    ));
    lines.push(format!("frames_in_flight={host_frames}"));
    lines.push(format!("frame_bytes_in_flight={host_bytes}"));
    lines.push(format!("layers_live={layers}"));
    lines.push(format!("stale_surface_frames={stale_layers}"));
    lines.push(format!("views_closed={}", session.counters.views_closed));
    lines.push(format!(
        "views_replaced={}",
        session.counters.views_replaced
    ));
    lines.push(format!(
        "frames_rejected={}",
        session.counters.frames_rejected
    ));
    lines.push(format!("child_deaths={}", session.counters.child_deaths));
    let (submitted, settled, retried) = session
        .tabs
        .iter()
        .map(|tab| tab.browser.request_totals())
        .fold((0_u64, 0_u64, 0_u64), |acc, cur| {
            (acc.0 + cur.0, acc.1 + cur.1, acc.2 + cur.2)
        });
    lines.push(format!("requests_submitted={submitted}"));
    lines.push(format!("requests_settled={settled}"));
    lines.push(format!("requests_retried={retried}"));
    lines.push(format!(
        "requests_pending={}",
        session
            .tabs
            .iter()
            .map(|tab| tab.browser.pending_requests())
            .sum::<usize>()
    ));
    lines.push(format!(
        "requests_failed={}",
        session.counters.requests_failed
    ));
    lines.push(format!("host_errors={host_errors}"));
    lines.push(format!("host_stale={host_stale}"));
    lines.push(format!(
        "inputs_delivered={}",
        session.counters.inputs_delivered
    ));
    lines.push(format!(
        "host_error_log={}",
        session.host_errors.join(" | ")
    ));
    // Pixel provenance per tab: which present path ran and how many child
    // frames it consumed. `child` is the isolated path; `shadow` means no child
    // frame answered that document and binding yet.
    for (idx, tab) in session.tabs.iter().enumerate() {
        lines.push(format!(
            "pixels_tab={idx} source={} shadow_presents={} child_frames_consumed={} child_load_failures={} child_loads={} child_scrolls={} renderer_pid={}",
            tab.browser.diagnostics_source().label(),
            tab.browser.shadow_presents(),
            tab.browser.child_frames_consumed(),
            tab.browser.child_frame_failures(),
            tab.browser.child_round_trips().0,
            tab.browser.child_round_trips().1,
            tab.browser
                .renderer_os_pid(tab.browser.root_frame())
                .map_or_else(|| "-".to_owned(), |pid| pid.to_string()),
        ));
    }
    let consumed: u64 = session
        .tabs
        .iter()
        .map(|tab| tab.browser.child_frames_consumed())
        .sum();
    lines.push(format!("child_frames_consumed={consumed}"));
    let child_sources = session
        .tabs
        .iter()
        .filter(|tab| tab.browser.diagnostics_source() == DiagnosticsSource::ChildFrame)
        .count();
    lines.push(format!(
        "pixel_sources=child:{child_sources} tabs:{}",
        session.tabs.len()
    ));
    if session.counters.journey_steps > 0 {
        lines.push(format!("journey_steps={}", session.counters.journey_steps));
        lines.push(format!(
            "journey_log={}",
            session.counters.journey_log.join(" | ")
        ));
    }
    lines.join("\n")
}

/// Nearest-neighbour upscale of a tightly packed RGBA8 image.
#[allow(clippy::cast_possible_truncation)]
fn scale_rgba_nearest(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut out =
        vec![0_u8; usize::try_from(dst_w).unwrap_or(0) * usize::try_from(dst_h).unwrap_or(0) * 4];
    if src_w == 0 || src_h == 0 {
        return out;
    }
    for y in 0..dst_h {
        let sy = (u64::from(y) * u64::from(src_h) / u64::from(dst_h.max(1))) as u32;
        for x in 0..dst_w {
            let sx = (u64::from(x) * u64::from(src_w) / u64::from(dst_w.max(1))) as u32;
            let from = ((u64::from(sy) * u64::from(src_w) + u64::from(sx)) * 4) as usize;
            let to = ((u64::from(y) * u64::from(dst_w) + u64::from(x)) * 4) as usize;
            if let (Some(source), Some(target)) = (src.get(from..from + 4), out.get_mut(to..to + 4))
            {
                target.copy_from_slice(source);
            }
        }
    }
    out
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scale_u32(value: u32, dpr: f64) -> u32 {
    ((f64::from(value) * dpr).round() as u32).max(1)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pts_to_u32(value: f64) -> u32 {
    if !value.is_finite() {
        return 1;
    }
    (value.round().clamp(1.0, 16_384.0) as u32).max(1)
}

/// Names of the accessible landmarks the journey touches, in traversal order.
const JOURNEY_LANDMARKS: [&str; 6] = [
    "Workspace Search",
    "Aux Interactive Shell",
    "Notes Editor",
    "Save Workspace",
    "Partner Token",
    "Apply Widget",
];

/// Width in CSS pixels of the band scanned around a focused element's border
/// box when measuring whether the UA focus ring painted. The UA outline is 2px
/// wide with zero offset, so 4px covers it with margin.
const RING_BAND_PX: f32 = 4.0;

/// `rgb(26, 115, 232)`, the UA `:focus-visible` outline colour.
const FOCUS_RING_RGB: [u8; 3] = [26, 115, 232];

/// Per-channel tolerance when matching UA focus-ring pixels (antialiasing and
/// subpixel edges shift the exact value).
const RING_TOLERANCE: u8 = 12;

/// Hard cap on the ring scan area, so a pathological box never scans a whole
/// frame per focus.
const RING_SCAN_CAP: usize = 400_000;

/// Pump slices to wait after posting events before reading the result. A
/// posted event wakes the pump immediately, so three slices deliver a posted
/// down/up pair with slack.
const POST_WAIT_SLICES: u8 = 3;

/// Pump slices without progress after which the journey declares itself stalled
/// and fails the step it is on.
const STALL_SLICES: u32 = 400;

/// Hard wall-clock cap on a live replay.
const LIVE_TIMEOUT: Duration = Duration::from_secs(180);

/// Page CSS point used to discover whether `AppKit` round-trips a synthesized
/// `locationInWindow` unchanged. It sits on empty page background, so the click
/// changes nothing.
const CALIBRATION_POINT: (f64, f64) = (600.0, 300.0);

/// Largest accepted calibration offset in points. Anything bigger means the
/// posting path is not delivering the coordinates it was given.
const CALIBRATION_LIMIT: f64 = 8.0;

/// One click the journey posts.
#[derive(Debug, Clone, Copy)]
struct ClickPlan {
    /// Page CSS pixel the click aims at.
    css: (f64, f64),
    /// Element `id` the click must land on.
    expected_id: &'static str,
    /// Whether the element is inside the cross-site child frame.
    child: bool,
}

/// Where typed text must land and what it must produce.
#[derive(Debug, Clone, Copy)]
enum TypeTarget {
    /// `#search`'s `value` must equal this.
    SearchValue(&'static str),
    /// The cross-site `#widget-input`'s `value` must equal this.
    ChildValue(&'static str),
    /// `#editor`'s text content must equal this.
    NotesText(&'static str),
}

/// One `Tab` the journey posts, optionally followed by typing.
#[derive(Debug, Clone, Copy)]
struct TabPlan {
    /// Element `id` that must take focus.
    expected_id: &'static str,
    /// Whether the element is inside the cross-site child frame.
    child: bool,
    /// Text to type after the focus is verified, and what it must produce.
    then_type: Option<(&'static str, TypeTarget)>,
}

/// A posted action awaiting verification.
#[derive(Debug, Clone, Copy)]
enum Posted {
    /// Post-synthesis calibration click, with the content point it posted.
    Calibrate { content_point: (f64, f64) },
    /// A page click.
    Click {
        index: u32,
        plan: ClickPlan,
        content_point: (f64, f64),
    },
    /// A `Tab` keypress.
    Tab { index: u32, plan: TabPlan },
    /// Typed text.
    Text { target: TypeTarget },
}

/// One stage of the replay plan.
#[derive(Debug, Clone)]
enum Stage {
    /// Post a click and verify where it landed.
    Click { step: &'static str, plan: ClickPlan },
    /// Post a `Tab` and verify focus.
    Tab { step: &'static str, plan: TabPlan },
    /// Post typed text and verify the live value.
    Type {
        step: &'static str,
        text: &'static str,
        target: TypeTarget,
    },
    /// Post a calibration click and adopt the measured posting offset.
    Calibrate { step: &'static str },
    /// Run a step body that does not go through the input queue.
    Run {
        step: &'static str,
        body: fn(&mut LiveDriver) -> Result<String, String>,
    },
}

/// Drives the canonical journey through a live native window.
///
/// The driver is the pump's schedule callback: every input step is a
/// synthesized `NSEvent` posted into the application queue, and verification
/// reads what the pump's classification actually delivered (the page hit test,
/// the attached focus, the presented frame). Non-input steps run against the
/// same live [`InteractiveBrowser`] the window is showing.
struct LiveDriver {
    window: Window,
    session: Rc<RefCell<Session>>,
    page_height: u32,
    refresh_hz: u32,
    window_number: usize,
    location_offset: (f64, f64),
    plan: Vec<Stage>,
    position: usize,
    posted: Option<Posted>,
    wait: u8,
    stalls: u32,
    finished: bool,
    current_step: Option<&'static str>,
    step_notes: Vec<String>,
    step_failures: Vec<String>,
    steps: Vec<StepVerdict>,
    clicks: Vec<ClickRecord>,
    focuses: Vec<FocusRecord>,
    a11y: Vec<A11yRecord>,
    click_index: u32,
    focus_index: u32,
    click_points: std::collections::BTreeMap<String, (f64, f64)>,
    isolation: IsolationVerdict,
    bfcache: BfcacheVerdict,
    startup_us: u64,
    close_reason: String,
    rss_start: Option<RssSample>,
    rss_end: Option<RssSample>,
    child_frame: Option<ae_base::FrameId>,
    root_pid: Option<ae_base::ProcessId>,
    events_handled: u64,
    launcher_label: &'static str,
}

impl LiveDriver {
    /// Runs `f` against the probe, when the session has one.
    fn with_probe<R>(&self, f: impl FnOnce(&Probe) -> R) -> Option<R> {
        let session = self.session.try_borrow().ok()?;
        let probe = session.probe.as_ref()?;
        Some(f(probe))
    }

    /// Posts one click as a mouse-down/mouse-up pair at `css` page pixels.
    fn post_click(&mut self, css: (f64, f64)) -> Result<(f64, f64), String> {
        let (total_h, chrome_h) = match self.session.try_borrow() {
            Ok(session) => (f64::from(session.height), session.chrome_height_pts()),
            Err(_) => return Err("session busy".to_owned()),
        };
        let content = (
            css.0 + self.location_offset.0,
            total_h - (chrome_h + css.1) + self.location_offset.1,
        );
        let point = ae_appkit::ContentPoint {
            x: content.0,
            y: content.1,
        };
        self.window
            .post_mouse_event(ae_appkit::EVENT_TYPE_LEFT_MOUSE_DOWN, point, 1)
            .map_err(|error| error.to_string())?;
        self.window
            .post_mouse_event(ae_appkit::EVENT_TYPE_LEFT_MOUSE_UP, point, 1)
            .map_err(|error| error.to_string())?;
        Ok(content)
    }

    /// Posts each character of `text` as its own key-down event, which is what
    /// a keyboard produces; the pump classifies each one.
    fn post_text(&mut self, text: &str) -> Result<(), String> {
        for ch in text.chars() {
            let mut buffer = [0_u8; 4];
            let encoded = ch.encode_utf8(&mut buffer);
            self.window
                .post_key_down(encoded, key_code_for(ch))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Opens a step's assertion accumulator, closing the previous step when the
    /// name changes (stages of one step keep accumulating).
    fn begin_step(&mut self, step: &'static str) {
        if self.current_step == Some(step) {
            return;
        }
        self.flush_step();
        self.current_step = Some(step);
    }

    /// Closes the current step into a verdict.
    fn flush_step(&mut self) {
        let Some(step) = self.current_step.take() else {
            return;
        };
        let notes = std::mem::take(&mut self.step_notes);
        let failures = std::mem::take(&mut self.step_failures);
        if failures.is_empty() {
            self.steps.push(StepVerdict::pass(step, notes.join("; ")));
        } else {
            self.steps
                .push(StepVerdict::fail(step, failures.join("; ")));
        }
    }

    /// Records one assertion: a pass adds a note, a failure is kept.
    fn assert(&mut self, condition: bool, note: impl Into<String>) {
        let note = note.into();
        if condition {
            self.step_notes.push(note);
        } else {
            self.step_failures.push(note);
        }
    }

    /// Runs one schedule tick: verify what the pump delivered, or post the next
    /// input action.
    fn tick(&mut self) {
        if self.finished {
            return;
        }
        if self.wait > 0 {
            self.wait = self.wait.saturating_sub(1);
            return;
        }
        if let Some(posted) = self.posted.take() {
            self.verify(posted);
            self.stalls = 0;
            return;
        }
        if self.position >= self.plan.len() {
            self.finish();
            return;
        }
        self.stalls = self.stalls.saturating_add(1);
        if self.stalls > STALL_SLICES {
            if let Some(step) = self.current_step {
                self.step_failures
                    .push(format!("no progress for {STALL_SLICES} pump slices"));
                self.flush_step();
                self.current_step = Some(step);
            }
            self.finish();
            return;
        }
        let stage = self.plan[self.position].clone();
        self.position = self.position.saturating_add(1);
        match stage {
            Stage::Click { step, plan } => {
                self.begin_step(step);
                match self.post_click(plan.css) {
                    Ok(content_point) => {
                        let index = self.click_index.saturating_add(1);
                        self.click_index = index;
                        self.posted = Some(Posted::Click {
                            index,
                            plan,
                            content_point,
                        });
                        self.wait = POST_WAIT_SLICES;
                    }
                    Err(error) => self.step_failures.push(error),
                }
            }
            Stage::Tab { step, plan } => {
                self.begin_step(step);
                match self.post_text("\t") {
                    Ok(()) => {
                        let index = self.focus_index.saturating_add(1);
                        self.focus_index = index;
                        self.posted = Some(Posted::Tab { index, plan });
                        self.wait = POST_WAIT_SLICES;
                    }
                    Err(error) => self.step_failures.push(error),
                }
            }
            Stage::Type { step, text, target } => {
                self.begin_step(step);
                match self.post_text(text) {
                    Ok(()) => {
                        self.posted = Some(Posted::Text { target });
                        let chars = u8::try_from(text.chars().count()).unwrap_or(u8::MAX);
                        self.wait = POST_WAIT_SLICES.saturating_add(chars);
                    }
                    Err(error) => self.step_failures.push(error),
                }
            }
            Stage::Calibrate { step } => {
                self.begin_step(step);
                match self.post_click(CALIBRATION_POINT) {
                    Ok(content_point) => {
                        self.posted = Some(Posted::Calibrate { content_point });
                        self.wait = POST_WAIT_SLICES;
                    }
                    Err(error) => self.step_failures.push(error),
                }
            }
            Stage::Run { step, body } => {
                self.begin_step(step);
                match body(self) {
                    Ok(note) => self.step_notes.push(note),
                    Err(error) => self.step_failures.push(error),
                }
            }
        }
    }

    /// Verifies the action the pump just delivered.
    fn verify(&mut self, posted: Posted) {
        match posted {
            Posted::Calibrate { content_point } => self.verify_calibration(content_point),
            Posted::Click {
                index,
                plan,
                content_point,
            } => self.verify_click(index, plan, content_point),
            Posted::Tab { index, plan } => self.verify_tab(index, plan),
            Posted::Text { target } => self.verify_text(target),
        }
    }

    /// Compares what the pump read back from the calibration click with what was
    /// posted, and adopts the difference as a posting offset.
    fn verify_calibration(&mut self, posted: (f64, f64)) {
        let observed = self.with_probe(|probe| probe.last_content_point.get());
        let Some(observed) = observed.flatten() else {
            self.step_failures
                .push("calibration click never reached the handler".to_owned());
            return;
        };
        let offset = (posted.0 - observed.0, posted.1 - observed.1);
        let within = offset.0.is_finite()
            && offset.1.is_finite()
            && offset.0.abs() <= CALIBRATION_LIMIT
            && offset.1.abs() <= CALIBRATION_LIMIT;
        let note = format!(
            "posted=({:.1},{:.1}) read_back=({:.1},{:.1}) offset=({:.1},{:.1})",
            posted.0, posted.1, observed.0, observed.1, offset.0, offset.1
        );
        self.assert(within, note);
        self.location_offset = if within { offset } else { (0.0, 0.0) };
    }

    /// Checks a click's recorded hit test, its focus, and its own hit bounds.
    fn verify_click(&mut self, index: u32, plan: ClickPlan, content_point: (f64, f64)) {
        let record = self.with_probe(|probe| probe.last_click.borrow_mut().take());
        let Some(record) = record.flatten() else {
            self.step_failures
                .push(format!("click {index} reached no page hit test"));
            return;
        };
        let is_child = Some(record.frame_id) == self.child_frame;
        let hit_ok = record.hit_id.as_deref() == Some(plan.expected_id) && is_child == plan.child;
        let bounds_ok = record.bounds.is_some_and(|bounds| {
            #[allow(clippy::cast_possible_truncation)]
            bounds.contains(record.page_point.0 as f32, record.page_point.1 as f32)
        });
        let focus_ok = record.focus_id.as_deref() == Some(plan.expected_id);
        self.click_points
            .insert(plan.expected_id.to_owned(), record.page_point);
        let note = format!(
            "hit {}#{} child={is_child}",
            record.hit_tag.as_deref().unwrap_or("-"),
            record.hit_id.as_deref().unwrap_or("-")
        );
        self.clicks.push(ClickRecord {
            index,
            expected_id: plan.expected_id,
            expected_child_frame: plan.child,
            content_point,
            page_point: record.page_point,
            hit_tag: record.hit_tag.clone(),
            hit_id: record.hit_id.clone(),
            in_child_frame: is_child,
            hit_bounds: record.bounds,
            passed: hit_ok && bounds_ok && focus_ok,
        });
        self.assert(hit_ok, format!("click {index} {note}"));
        self.assert(
            bounds_ok,
            format!("click {index} point lies inside its own hit bounds"),
        );
        self.assert(
            focus_ok,
            format!(
                "click {index} focused {}",
                record.focus_id.as_deref().unwrap_or("nothing")
            ),
        );
        // A pointer focus does not match `:focus-visible`, so no ring paints.
        self.record_focus(
            index,
            FocusCause::Click,
            plan.expected_id,
            record.focus_id.clone(),
            is_child,
        );
    }

    /// Checks that a posted `Tab` moved focus to the expected element and that
    /// the UA focus ring painted around it, then types any follow-up text.
    fn verify_tab(&mut self, index: u32, plan: TabPlan) {
        let observed = self.with_probe(|probe| probe.last_focus.borrow_mut().take());
        let Some(observed) = observed.flatten() else {
            self.step_failures
                .push(format!("tab {index} produced no focus stop"));
            return;
        };
        let is_child = Some(observed.frame_id) == self.child_frame;
        let element_ok =
            observed.element.as_deref() == Some(plan.expected_id) && is_child == plan.child;
        self.assert(
            element_ok,
            format!(
                "tab {index} focused {} child={is_child}",
                observed.element.as_deref().unwrap_or("nothing")
            ),
        );
        self.record_focus(
            index,
            FocusCause::Tab,
            plan.expected_id,
            observed.element,
            is_child,
        );
        if let Some((text, target)) = plan.then_type {
            match self.post_text(text) {
                Ok(()) => {
                    self.posted = Some(Posted::Text { target });
                    let chars = u8::try_from(text.chars().count()).unwrap_or(u8::MAX);
                    self.wait = POST_WAIT_SLICES.saturating_add(chars);
                }
                Err(error) => self.step_failures.push(error),
            }
        }
    }

    /// Records one focus stop and whether its ring painted.
    fn record_focus(
        &mut self,
        index: u32,
        cause: FocusCause,
        expected: &'static str,
        element: Option<String>,
        in_child: bool,
    ) {
        let ring_pixels = self.measure_ring_pixels();
        let ring_painted = ring_pixels > 0;
        let ring_ok = cause.expects_ring() == ring_painted;
        let passed = element.is_some() && ring_ok;
        let note = format!("focus {index} ring_painted={ring_painted} pixels={ring_pixels}");
        self.focuses.push(FocusRecord {
            index,
            cause,
            expected_id: expected,
            element,
            in_child_frame: in_child,
            ring_pixels,
            ring_painted,
            passed,
        });
        self.assert(passed, note);
    }

    /// Counts the UA focus-ring pixels around the focused element.
    ///
    /// The UA sheet paints `:focus-visible { outline: 2px solid #1a73e8 }`; the
    /// scan rasterizes the focused frame's own live document and looks for that
    /// colour in the band just outside the element's border box. The window's
    /// root raster does not composite a cross-site child, so measuring the
    /// owning frame is the only honest place to look.
    fn measure_ring_pixels(&mut self) -> usize {
        let Ok(mut session) = self.session.try_borrow_mut() else {
            return 0;
        };
        let Ok(Some((frame, bounds))) = session.active_mut().browser.focused_local_bounds() else {
            return 0;
        };
        // The shadow raster is CSS-pixel sized, so frame-local CSS bounds index
        // it directly.
        let Ok(raster) = session.active_mut().browser.shadow_raster(frame) else {
            return 0;
        };
        let ring = count_ring_pixels(&raster.pixels, raster.width, raster.height, bounds);
        if std::env::var_os("AUX_FOCUS_DEBUG").is_some() {
            let visited = raster
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| {
                    p[0].abs_diff(26) <= 12 && p[1].abs_diff(115) <= 12 && p[2].abs_diff(232) <= 12
                })
                .count();
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                format!("FOCUS frame={frame:?} raster={}x{} bounds={:?} ring={ring} ringcolor={visited}\n", raster.width, raster.height, bounds).as_bytes(),
            );
        }
        ring
    }

    /// Reads the value typed text must have produced.
    fn verify_text(&mut self, target: TypeTarget) {
        let (expression, expected, label) = match target {
            TypeTarget::SearchValue(expected) => (
                "document.getElementById('search').value",
                expected,
                "search value",
            ),
            TypeTarget::ChildValue(expected) => (
                "document.getElementById('widget-input').value",
                expected,
                "child value",
            ),
            TypeTarget::NotesText(expected) => (
                "document.getElementById('editor').textContent",
                expected,
                "notes text",
            ),
        };
        let Ok(mut session) = self.session.try_borrow_mut() else {
            return;
        };
        let root = session.active().browser.root_frame();
        let frame = match target {
            TypeTarget::ChildValue(_) => self.child_frame.unwrap_or(root),
            TypeTarget::SearchValue(_) | TypeTarget::NotesText(_) => root,
        };
        let actual = session
            .active_mut()
            .browser
            .evaluate_in_frame(frame, expression);
        drop(session);
        match actual {
            Ok(actual) => self.assert(actual == expected, format!("{label}={actual:?}")),
            Err(error) => self.step_failures.push(format!("{label}: {error}")),
        }
    }

    /// Ends the run: flushes the last step, samples RSS, and closes the window.
    fn finish(&mut self) {
        self.flush_step();
        self.rss_end = ae_appkit::process_resident_memory().map(|memory| RssSample {
            resident_bytes: memory.resident_bytes,
            peak_resident_bytes: memory.peak_resident_bytes,
        });
        self.finished = true;
        if let Err(error) = self.window.request_close() {
            self.step_failures.push(error.to_string());
        }
    }

    /// Builds the receipt from everything recorded.
    fn report(&self) -> LiveReplayReport {
        let failed: Vec<&'static str> = self
            .steps
            .iter()
            .filter(|step| !step.passed)
            .map(|step| step.step)
            .collect();
        let frames = self
            .with_probe(|probe| probe.frames_us.borrow().clone())
            .unwrap_or_default();
        let (width, height) = self
            .session
            .try_borrow()
            .map_or((DEFAULT_WIDTH, DEFAULT_HEIGHT), |session| {
                (session.width, session.height)
            });
        LiveReplayReport {
            surface: format!("macos:layer-{}", self.window_number),
            launcher: self.launcher_label.to_owned(),
            window_number: isize::try_from(self.window_number).unwrap_or(0),
            content_pts: (width, height),
            page_px: (width, self.page_height),
            location_offset: self.location_offset,
            steps: self.steps.clone(),
            clicks: self.clicks.clone(),
            focuses: self.focuses.clone(),
            a11y: self.a11y.clone(),
            isolation: self.isolation,
            bfcache: self.bfcache.clone(),
            rss_start: self.rss_start,
            rss_end: self.rss_end,
            startup_us: self.startup_us,
            frames: FrameStats::new(frames, self.refresh_hz),
            close_reason: self.close_reason.clone(),
            events_handled: self.events_handled,
            failed_steps: failed,
        }
    }
}

/// Counts UA focus-ring pixels in the band just outside `bounds`.
///
/// `rgba` is a tightly packed RGBA8 raster of `width` x `height`. The band is
/// `bounds` grown by [`RING_BAND_PX`] minus the box interior, so a ring drawn
/// outside the border box is counted and the element's own fill is not.
fn count_ring_pixels(rgba: &[u8], width: u32, height: u32, bounds: ae_shell::A11yBounds) -> usize {
    if width == 0 || height == 0 || !bounds.x.is_finite() || !bounds.width.is_finite() {
        return 0;
    }
    let max_x = (f64::from(width) - 1.0).max(0.0);
    let max_y = (f64::from(height) - 1.0).max(0.0);
    let left = f64::from(bounds.x - RING_BAND_PX).round().clamp(0.0, max_x);
    let top = f64::from(bounds.y - RING_BAND_PX).round().clamp(0.0, max_y);
    let right = f64::from(bounds.x + bounds.width + RING_BAND_PX)
        .round()
        .clamp(0.0, max_x);
    let bottom = f64::from(bounds.y + bounds.height + RING_BAND_PX)
        .round()
        .clamp(0.0, max_y);
    let mut count = 0;
    let mut y = top;
    while y <= bottom && count < RING_SCAN_CAP {
        let mut x = left;
        while x <= right && count < RING_SCAN_CAP {
            let inside = f64::from(bounds.x) <= x
                && x < f64::from(bounds.x + bounds.width)
                && f64::from(bounds.y) <= y
                && y < f64::from(bounds.y + bounds.height);
            if !inside && pixel_is_ring(rgba, width, height, x, y) {
                count = count.saturating_add(1);
            }
            x += 1.0;
        }
        y += 1.0;
    }
    count
}

/// Whether the pixel at `(x, y)` matches the UA focus-ring colour.
fn pixel_is_ring(rgba: &[u8], width: u32, height: u32, x: f64, y: f64) -> bool {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (px, py) = (x as usize, y as usize);
    let row = usize::try_from(width).unwrap_or(0);
    let rows = usize::try_from(height).unwrap_or(0);
    if px >= row || py >= rows {
        return false;
    }
    let Some(index) = py
        .checked_mul(row)
        .and_then(|start| start.checked_add(px))
        .and_then(|pixel| pixel.checked_mul(4))
    else {
        return false;
    };
    let Some(chunk) = rgba.get(index..index.saturating_add(3)) else {
        return false;
    };
    chunk[0].abs_diff(FOCUS_RING_RGB[0]) <= RING_TOLERANCE
        && chunk[1].abs_diff(FOCUS_RING_RGB[1]) <= RING_TOLERANCE
        && chunk[2].abs_diff(FOCUS_RING_RGB[2]) <= RING_TOLERANCE
}

/// Virtual key code to record on a synthesized key event: Tab, Return, and
/// minus get their `AppKit` codes; other keys carry 0 because the pump
/// classifies on `characters`, not on the code.
const fn key_code_for(ch: char) -> u16 {
    match ch {
        '\t' => 48,
        '\r' | '\n' => 36,
        '-' => 27,
        _ => 0,
    }
}

/// Builds the journey's stage list.
#[allow(clippy::too_many_lines)]
fn journey_plan() -> Vec<Stage> {
    const CLICK: &str = "hit_test_focus_and_type";
    vec![
        Stage::Run {
            step: "navigate_root_initial",
            body: step_root_ready,
        },
        Stage::Calibrate {
            step: "navigate_root_initial",
        },
        Stage::Run {
            step: "attach_cross_site_oopif",
            body: step_attach_child,
        },
        Stage::Click {
            step: CLICK,
            plan: ClickPlan {
                css: (30.0, 26.0),
                expected_id: "search",
                child: false,
            },
        },
        Stage::Type {
            step: CLICK,
            text: "-engine",
            target: TypeTarget::SearchValue("aux-engine"),
        },
        Stage::Click {
            step: CLICK,
            plan: ClickPlan {
                css: (450.0, 40.0),
                expected_id: "widget-input",
                child: true,
            },
        },
        Stage::Type {
            step: CLICK,
            text: "-42",
            target: TypeTarget::ChildValue("init-42"),
        },
        Stage::Tab {
            step: CLICK,
            plan: TabPlan {
                expected_id: "widget-btn",
                child: true,
                then_type: None,
            },
        },
        Stage::Tab {
            step: CLICK,
            plan: TabPlan {
                expected_id: "search",
                child: false,
                then_type: None,
            },
        },
        Stage::Tab {
            step: CLICK,
            plan: TabPlan {
                expected_id: "editor",
                child: false,
                then_type: Some(("ready", TypeTarget::NotesText("Draft: ready"))),
            },
        },
        Stage::Tab {
            step: CLICK,
            plan: TabPlan {
                expected_id: "save-btn",
                child: false,
                then_type: None,
            },
        },
        Stage::Tab {
            step: CLICK,
            plan: TabPlan {
                expected_id: "widget-input",
                child: true,
                then_type: None,
            },
        },
        Stage::Run {
            step: "select_copy_and_highlight",
            body: step_selection,
        },
        Stage::Run {
            step: "stitched_accessibility_bounds",
            body: step_accessibility,
        },
        Stage::Run {
            step: "verify_state_and_partition_isolation",
            body: step_isolation,
        },
        Stage::Run {
            step: "crash_and_restart_oopif_renderer",
            body: step_recovery,
        },
        Stage::Run {
            step: "history_bfcache_back_and_forward",
            body: step_bfcache,
        },
    ]
}

/// Borrows the session through a cloned `Rc`, so the driver's own fields stay
/// usable while the borrow is held.
fn session_of(driver: &LiveDriver) -> Rc<RefCell<Session>> {
    Rc::clone(&driver.session)
}

/// Step 1: the root document is loaded and one frame is on screen.
fn step_root_ready(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let s = session
        .try_borrow()
        .map_err(|_| "session busy".to_owned())?;
    let url = s.active().url.clone();
    let uploaded = driver
        .with_probe(|probe| probe.frames_uploaded.get())
        .unwrap_or(0);
    let root_pid = s
        .active()
        .browser
        .frame_process(s.active().browser.root_frame())
        .ok();
    let extent = s.active().browser.child_extent();
    let vp = s
        .active()
        .browser
        .frame_viewport(s.active().browser.root_frame());
    let ok = url == ROOT_PAGE_URL && uploaded >= 1;
    drop(s);
    driver.root_pid = root_pid;
    driver.assert(
        ok,
        format!(
            "url={url} frames_before_replay={uploaded} device={}x{}@{} vp={vp:?}",
            extent.0, extent.1, extent.2
        ),
    );
    if !ok {
        return Err(format!("root document not on screen (url={url})"));
    }
    Ok(format!("url={url} root_frame=1"))
}

/// Step 2: attach the cross-site child `OOPIF` in its own process.
fn step_attach_child(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let mut s = session
        .try_borrow_mut()
        .map_err(|_| "session busy".to_owned())?;
    let root = s.active().browser.root_frame();
    let root_pid = s
        .active()
        .browser
        .frame_process(root)
        .map_err(|error| error.to_string())?;
    let rect =
        ae_kernel::FrameBox::new(420.0, 20.0, 320.0, 140.0).map_err(|error| error.to_string())?;
    let (child, _receipt) = s
        .active_mut()
        .browser
        .attach_child_frame(root, CHILD_OOPIF_URL, CHILD_OOPIF_HTML, rect)
        .map_err(|error| error.to_string())?;
    driver.child_frame = Some(child.frame_id);
    driver.root_pid = Some(root_pid);
    let distinct = child.process_id != root_pid;
    let doc = s.active().browser.presentation_target();
    let slot = s
        .active()
        .browser
        .child_frame(child.frame_id, doc.0, doc.1, (0, 0))
        .map(|slot| (slot.width, slot.height, slot.non_background_pixels));
    let extent = s.active().browser.child_extent();
    let failures = s.active().browser.child_frame_failures();
    let vp = s.active().browser.frame_viewport(child.frame_id);
    let load_extent = s.active().browser.last_child_extent();
    let child_raster = s
        .active_mut()
        .browser
        .frame_raster(child.frame_id)
        .map_err(|error| error.to_string())?;
    let (painted, child_w, child_h) = slot.map_or(
        (
            child_raster.non_background_pixels,
            child_raster.width,
            child_raster.height,
        ),
        |(width, height, pixels)| (pixels, width, height),
    );
    s.present(&mut driver.window)?;
    drop(s);
    driver.assert(
        painted > 0 && distinct,
        format!(
            "child_url={CHILD_OOPIF_URL} painted_pixels={painted} extent={child_w}x{child_h} device={}x{}@{} slot={slot:?} failures={failures} vp={vp:?} load={load_extent:?} doc={doc:?} distinct_pid={distinct}",
            extent.0, extent.1, extent.2
        ),
    );
    if painted == 0 {
        return Err("cross-site child painted zero non-background pixels".to_owned());
    }
    Ok(format!("child_painted={painted} distinct_pid={distinct}"))
}

/// Step 4: select, copy, highlight, and scroll the root document.
fn step_selection(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let mut s = session
        .try_borrow_mut()
        .map_err(|_| "session busy".to_owned())?;
    let root = s.active().browser.root_frame();
    let selection = s
        .active_mut()
        .browser
        .select_and_copy_text(root, "headline", 4, 15)
        .map_err(|error| error.to_string())?;
    let highlights = s
        .active_mut()
        .browser
        .frame_raster(root)
        .map_err(|error| error.to_string())?
        .selected_fragments;
    let highlighted = highlights > 0;
    let scrolled = s
        .active_mut()
        .browser
        .scroll_at(20.0, 20.0, 0.0, 16.0)
        .map_err(|error| error.to_string())?;
    let _ = s.active_mut().browser.scroll_at(20.0, 20.0, 0.0, -16.0);
    s.present(&mut driver.window)?;
    drop(s);
    let copied = selection.copied_text.clone();
    let right_frame = scrolled == root;
    driver.assert(right_frame, format!("scroll frame={scrolled:?}"));
    driver.assert(highlighted, format!("highlight fragments={highlights}"));
    driver.assert(
        copied == "Interactive",
        format!("copied={copied:?} selected={:?}", selection.selected_text),
    );
    if !(highlighted && right_frame && copied == "Interactive") {
        return Err(format!("selection round trip failed (copied={copied:?})"));
    }
    Ok(format!("copied={copied:?}"))
}

/// Step 5: stitched accessibility bounds, cross-checked two ways.
fn step_accessibility(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let mut s = session
        .try_borrow_mut()
        .map_err(|_| "session busy".to_owned())?;
    let browser = &mut s.active_mut().browser;
    let Some(child) = driver.child_frame else {
        return Err("child frame missing".to_owned());
    };
    let rect =
        ae_kernel::FrameBox::new(420.0, 20.0, 320.0, 140.0).map_err(|error| error.to_string())?;
    let stitched = browser
        .stitched_accessibility_tree()
        .map_err(|error| error.to_string())?;
    let mut records = Vec::with_capacity(JOURNEY_LANDMARKS.len());
    for name in JOURNEY_LANDMARKS {
        let node = stitched
            .iter()
            .find(|node| node.name == name && node.role != ae_a11y::Role::Document)
            .ok_or_else(|| format!("missing accessible landmark {name:?}"))?;
        let in_child = node.frame_id == child;
        let stitched_bounds = node.bounds_in_root;
        let slot = browser
            .slot_a11y_target(node.frame_id, name)
            .map_err(|error| error.to_string())?;
        let slot_bounds = slot.map(|(_, bounds)| bounds);
        let delta = ae_shell::live_replay::bounds_delta(Some(stitched_bounds), slot_bounds);
        // Probe just inside the node's own top-left corner: a root node whose
        // centre sits under the child frame box still hit-tests to itself
        // there, so the probe compares hit testing with the bounds rather than
        // with the stacking order.
        let probe = (stitched_bounds.x + 2.0, stitched_bounds.y + 2.0);
        let hit = browser
            .hit_test_point(probe.0, probe.1)
            .map_err(|error| error.to_string())?;
        let hit_agrees = Some(hit.frame_id) == Some(node.frame_id)
            && hit.element.is_some()
            && hit.element == slot.map(|(slot, _)| slot);
        let hit_point = driver.click_points.get(name).copied();
        let point_inside = hit_point.is_none_or(|point| {
            #[allow(clippy::cast_possible_truncation)]
            let (x, y) = (point.0 as f32, point.1 as f32);
            stitched_bounds.contains(x, y) || (!in_child && rect.contains(x, y))
        });
        let nonzero = stitched_bounds.area() > 0.0;
        let agree = delta <= 0.5;
        let passed = nonzero && agree && hit_agrees && point_inside;
        records.push(A11yRecord {
            name: name.to_owned(),
            role: format!("{:?}", node.role),
            in_child_frame: in_child,
            stitched_bounds,
            slot_bounds,
            slot_delta_px: if delta.is_finite() { delta } else { -1.0 },
            hit_point,
            hit_agrees: hit_agrees && point_inside,
            passed,
        });
    }
    drop(s);
    let mut failed = Vec::new();
    for record in &records {
        if !record.passed {
            failed.push(record.name.clone());
        }
    }
    let count = records.len();
    driver.a11y = records;
    driver.assert(
        failed.is_empty(),
        format!("landmarks={count} failed={}", failed.join(",")),
    );
    if !failed.is_empty() {
        return Err(format!(
            "accessibility bounds disagreed for {}",
            failed.join(",")
        ));
    }
    Ok(format!("landmarks={count}"))
}

/// Step 6: JS realm and storage-partition isolation.
fn step_isolation(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let mut s = session
        .try_borrow_mut()
        .map_err(|_| "session busy".to_owned())?;
    let child = driver
        .child_frame
        .ok_or_else(|| "child frame missing".to_owned())?;
    let root = s.active().browser.root_frame();
    let run = s
        .active_mut()
        .browser
        .verify_realm_isolation(root, child)
        .map_err(|error| error.to_string())?;
    let receipt = s
        .active_mut()
        .browser
        .verify_partition_isolation(CHILD_OOPIF_URL)
        .map_err(|error| error.to_string())?;
    drop(s);
    let state = run
        && receipt.root_site_cookies == 1
        && receipt.cross_site_visible_root_cookies == 0
        && receipt.cross_jar_write_rejected
        && receipt.cache_double_keyed;
    driver.isolation.strict_state_isolation = state;
    driver.assert(
        run,
        "root and child realms do not share window globals".to_owned(),
    );
    driver.assert(
        receipt.cross_jar_write_rejected && receipt.cache_double_keyed,
        format!(
            "cookies visible={} jar_write_rejected={} cache_double_keyed={}",
            receipt.cross_site_visible_root_cookies,
            receipt.cross_jar_write_rejected,
            receipt.cache_double_keyed
        ),
    );
    if !state {
        return Err("state isolation did not hold".to_owned());
    }
    Ok(format!("state_isolated={state}"))
}

/// Step 7: crash the child renderer, restart it, and prove the root survived.
fn step_recovery(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let mut s = session
        .try_borrow_mut()
        .map_err(|_| "session busy".to_owned())?;
    let child = driver
        .child_frame
        .ok_or_else(|| "child frame missing".to_owned())?;
    let root = s.active().browser.root_frame();
    let (receipt, _render) = s
        .active_mut()
        .browser
        .crash_and_restart_child_frame(child, CHILD_OOPIF_RECOVERED_HTML)
        .map_err(|error| error.to_string())?;
    let repainted = s
        .active_mut()
        .browser
        .frame_raster(child)
        .map_err(|error| error.to_string())?
        .non_background_pixels;
    let secret = s
        .active_mut()
        .browser
        .evaluate_in_frame(root, "window.__rootSecret")
        .map_err(|error| error.to_string())?;
    driver.child_frame = Some(child);
    s.present(&mut driver.window)?;
    drop(s);
    let root_pid = driver.root_pid.unwrap_or(ae_base::ProcessId::new(0));
    driver.isolation.clean_crash_recovery = receipt.replacement_pid != receipt.crashed_pid
        && receipt.replacement_pid != root_pid
        && receipt.crashed_ping_failed
        && receipt.survivors_responsive
        && !receipt.delegate_crash_reports.is_empty()
        && repainted > 0
        && secret == "alpha-only";
    let recovered = driver.isolation.clean_crash_recovery;
    driver.assert(
        recovered,
        format!(
            "crashed={} replacement={} root={} ping_failed={} survivors_ok={} reports={} repainted={} secret={secret:?}",
            receipt.crashed_pid.raw(),
            receipt.replacement_pid.raw(),
            root_pid.raw(),
            receipt.crashed_ping_failed,
            receipt.survivors_responsive,
            receipt.delegate_crash_reports.len(),
            repainted
        ),
    );
    if !recovered {
        return Err("crash recovery did not hold".to_owned());
    }
    Ok(format!(
        "crashed={} replacement={}",
        receipt.crashed_pid.raw(),
        receipt.replacement_pid.raw()
    ))
}

/// Step 8: cross-site navigation, `BFCache` back restore, and forward return.
#[allow(clippy::too_many_lines)]
fn step_bfcache(driver: &mut LiveDriver) -> Result<String, String> {
    let session = session_of(driver);
    let mut s = session
        .try_borrow_mut()
        .map_err(|_| "session busy".to_owned())?;
    let root_pid = driver.root_pid.unwrap_or(ae_base::ProcessId::new(0));
    let root = s.active().browser.root_frame();
    let (second_pid, _second_receipt) = s
        .active_mut()
        .browser
        .navigate_root(SECOND_SITE_URL, SECOND_SITE_HTML)
        .map_err(|error| error.to_string())?;
    let second_painted = s
        .active_mut()
        .browser
        .frame_raster(root)
        .map_err(|error| error.to_string())?
        .non_background_pixels;
    let (restored_back, back_pid, _back_receipt) = s
        .active_mut()
        .browser
        .go_back()
        .map_err(|error| error.to_string())?;
    let back_painted = s
        .active_mut()
        .browser
        .frame_raster(root)
        .map_err(|error| error.to_string())?
        .non_background_pixels;
    let back_url = s.active().browser.current_url();
    let restored_html = s
        .active_mut()
        .browser
        .checkpoint_root_document()
        .map_err(|error| error.to_string())?;
    let edits_preserved =
        restored_html.contains("aux-engine") && restored_html.contains("Draft: ready");
    let persisted = s.active().browser.saw_bfcache_restore();
    let (restored_forward, forward_pid, _forward_receipt) = s
        .active_mut()
        .browser
        .go_forward()
        .map_err(|error| error.to_string())?;
    let forward_painted = s
        .active_mut()
        .browser
        .frame_raster(root)
        .map_err(|error| error.to_string())?
        .non_background_pixels;
    let forward_url = s.active().browser.current_url();
    s.present(&mut driver.window)?;
    drop(s);
    let child_pid = driver.child_frame.and_then(|frame| {
        session
            .try_borrow()
            .ok()
            .and_then(|s| s.active().browser.frame_process(frame).ok())
    });
    let process = second_pid != root_pid && child_pid != Some(second_pid);
    let passed = process
        && second_painted > 0
        && restored_back
        && edits_preserved
        && persisted
        && back_pid == root_pid
        && back_url == ROOT_PAGE_URL
        && back_painted > 0
        && restored_forward
        && forward_pid == second_pid
        && forward_url == SECOND_SITE_URL
        && forward_painted > 0;
    driver.bfcache = BfcacheVerdict {
        restored_back,
        persisted,
        restored_forward,
        passed,
    };
    driver.isolation.strict_process_isolation = process;
    driver.assert(
        process,
        format!(
            "second_site_pid={} root_pid={}",
            second_pid.raw(),
            root_pid.raw()
        ),
    );
    driver.assert(
        restored_back && edits_preserved && persisted,
        format!("back restored={restored_back} edits={edits_preserved} persisted={persisted}"),
    );
    driver.assert(
        restored_forward && forward_url == SECOND_SITE_URL,
        format!("forward restored={restored_forward} url={forward_url}"),
    );
    if !passed {
        return Err("BFCache round trip did not hold".to_owned());
    }
    Ok(format!(
        "restored_back={restored_back} persisted={persisted} restored_forward={restored_forward}"
    ))
}

/// Runs the canonical journey on a live window and returns its receipt.
///
/// # Errors
/// A missing renderer binary, window creation failure, first present failure,
/// or a typed framework failure from the pump. A journey whose steps do not
/// hold is *not* an error here: the receipt names them and
/// [`LiveReplayReport::passed`] reports it, so the caller can print every
/// measurement before failing.
#[allow(clippy::too_many_lines)]
pub(crate) fn run_live_replay(
    launcher: ProcessLauncher,
    emit_json: bool,
) -> Result<String, String> {
    let started = Instant::now();
    let width = DEFAULT_WIDTH;
    let height = DEFAULT_HEIGHT;
    let mut window =
        Window::open(width, height, "Aux Engine live replay").map_err(|error| error.to_string())?;
    let dpr = window
        .backing_scale_factor()
        .map_err(|error| error.to_string())?
        .clamp(1.0, 4.0);
    let theme = ThemeMode::Light;
    let page_height = height
        .saturating_sub(ae_shell::window_chrome::CHROME_HEIGHT_PX)
        .max(1);
    let launcher_label = launcher.label();
    let kernel = new_kernel(&launcher, None)?;
    let browser = new_browser(
        &launcher,
        &kernel,
        ROOT_PAGE_URL,
        ROOT_PAGE_HTML,
        None,
        width,
        page_height,
    )?;
    // The tab's reference-host page is not what the journey drives (it drives
    // the `InteractiveBrowser`), but every tab owns one.
    let page = HostPage::open(false).map_err(|error| error.to_string())?;
    let mut tab = Tab::new(1, browser, page, ROOT_PAGE_URL.to_owned(), None, None);
    let _ = tab.page.navigate_html(ROOT_PAGE_URL, ROOT_PAGE_HTML);
    let session = Rc::new(RefCell::new(build_session(
        vec![tab],
        launcher,
        kernel,
        width,
        height,
        dpr,
        theme,
        false,
    )));
    {
        let mut s = session
            .try_borrow_mut()
            .map_err(|_| "session busy".to_owned())?;
        s.probe = Some(Probe::default());
        s.present(&mut window)?;
    }
    let startup_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let refresh_hz = window.display_refresh_hz();
    let window_number = window.window_number().map_err(|error| error.to_string())?;
    let rss_start = ae_appkit::process_resident_memory().map(|memory| RssSample {
        resident_bytes: memory.resident_bytes,
        peak_resident_bytes: memory.peak_resident_bytes,
    });

    let driver = Rc::new(RefCell::new(LiveDriver {
        window,
        session: Rc::clone(&session),
        page_height,
        refresh_hz,
        window_number,
        location_offset: (0.0, 0.0),
        plan: journey_plan(),
        position: 0,
        posted: None,
        wait: 0,
        stalls: 0,
        finished: false,
        current_step: None,
        step_notes: Vec::new(),
        step_failures: Vec::new(),
        steps: Vec::new(),
        clicks: Vec::new(),
        focuses: Vec::new(),
        a11y: Vec::new(),
        click_index: 0,
        focus_index: 0,
        click_points: std::collections::BTreeMap::new(),
        isolation: IsolationVerdict {
            strict_process_isolation: false,
            strict_state_isolation: false,
            clean_crash_recovery: false,
        },
        bfcache: BfcacheVerdict {
            restored_back: false,
            persisted: false,
            restored_forward: false,
            passed: false,
        },
        startup_us,
        close_reason: "running".to_owned(),
        rss_start,
        rss_end: None,
        child_frame: None,
        root_pid: None,
        events_handled: 0,
        launcher_label,
    }));

    let mut parked = driver.borrow().window.clone();
    let pending_scroll: PendingScroll = Rc::new(Cell::new(None));
    let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let handler_session = Rc::clone(&session);
    let handler_scroll = Rc::clone(&pending_scroll);
    let handler_error = Rc::clone(&error);
    let mut handle = parked.clone();
    let mut handler = move |event: RichEvent| -> EventDisposition {
        let Ok(mut state) = handler_session.try_borrow_mut() else {
            return EventDisposition::Handled;
        };
        match handle_rich_event(&mut state, event, &mut handle, &handler_scroll) {
            Ok(disposition) => disposition,
            Err(problem) => {
                if let Ok(mut slot) = handler_error.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = Some(problem);
                }
                EventDisposition::Handled
            }
        }
    };

    let idle_driver = Rc::clone(&driver);
    let mut schedule = move |_wake: PumpWake| -> Option<Duration> {
        if let Ok(mut state) = idle_driver.try_borrow_mut() {
            state.tick();
            if state.finished {
                return None;
            }
        }
        Some(Duration::from_millis(16))
    };

    let receipt = parked
        .run_rich_with_schedule(Some(LIVE_TIMEOUT), &mut handler, &mut schedule)
        .map_err(|error| error.to_string())?;
    if let Ok(problem) = error.try_borrow()
        && let Some(problem) = problem.clone()
    {
        return Err(format!("live replay input failed: {problem}"));
    }
    if let Ok(mut state) = driver.try_borrow_mut() {
        state.events_handled = receipt.events_handled;
        state.close_reason = receipt.close_reason.to_string();
        if !state.finished {
            state
                .step_failures
                .push("pump ended before the plan finished".to_owned());
            state.flush_step();
        }
    }

    let driver = driver.borrow();
    let report = driver.report();
    let text = if emit_json {
        report.to_json()
    } else {
        report.to_lines()
    };
    if report.passed() { Ok(text) } else { Err(text) }
}

#[cfg(test)]
mod tests {
    use super::{CHROME_HEIGHT, composite_retina, document_title};
    use ae_raster::Image;
    use ae_shell::window_chrome::{
        CHROME_HEIGHT_PX, ChromeState, ThemeMode, chrome_html_scaled, paint_overlay_scrollbar,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn solid_image(
        width: u32,
        height: u32,
        color: [u8; 4],
    ) -> Result<Image, Box<dyn std::error::Error>> {
        let mut pixels = Vec::with_capacity(usize::try_from(width * height * 4)?);
        for _ in 0..width * height {
            pixels.extend_from_slice(&color);
        }
        Ok(Image::new(width, height, pixels)?)
    }

    #[test]
    fn composite_retina_upscales_page_below_retina_chrome() -> TestResult {
        let page = solid_image(4, 6, [10, 20, 30, 255])?;
        let chrome = solid_image(8, CHROME_HEIGHT_PX * 2, [200, 0, 0, 255])?;
        let frame = composite_retina(&page, &chrome, 8, 12)?;
        assert_eq!((frame.width, frame.height), (8, CHROME_HEIGHT_PX * 2 + 12));
        assert_eq!(frame.pixel(0, 0), Some([200, 0, 0, 255]));
        assert_eq!(
            frame.pixel(0, CHROME_HEIGHT_PX * 2),
            Some([10, 20, 30, 255])
        );
        assert!((CHROME_HEIGHT - f64::from(CHROME_HEIGHT_PX)).abs() < f64::EPSILON);
        let _ = chrome_html_scaled(&ChromeState::default(), 2.0);
        Ok(())
    }

    #[test]
    fn overlay_scrollbar_paints_only_when_overflowing() -> TestResult {
        let page = solid_image(80, 200, [255, 255, 255, 255])?;
        let chrome = solid_image(80, CHROME_HEIGHT_PX * 2, [220, 220, 220, 255])?;
        let mut frame = composite_retina(&page, &chrome, 80, 200)?;
        paint_overlay_scrollbar(
            &mut frame,
            CHROME_HEIGHT_PX * 2,
            100.0,
            400.0,
            50.0,
            2.0,
            ThemeMode::Light,
        );
        let right = frame
            .pixel(72, CHROME_HEIGHT_PX * 2 + 30)
            .unwrap_or([255, 255, 255, 255]);
        assert!(right[0] < 250);
        Ok(())
    }

    fn test_present_input<'a>(
        chrome_gen: u64,
        page_gen: u64,
        chrome: &'a Image,
        page: &'a Image,
        damage_path: super::RenderPath,
        dirty_rects: &'a [super::DamageRect],
    ) -> super::PresentFrameInput<'a> {
        super::PresentFrameInput {
            active_tab: 0,
            chrome_gen,
            page_gen,
            chrome,
            page,
            target_w: 80,
            target_page_h: 120,
            page_h_pts: 60,
            content_height_pts: 240.0,
            scroll_px: (0, 0),
            scroll_y_pts: 0.0,
            dpr: 2.0,
            theme: ThemeMode::Light,
            damage_path,
            dirty_rects,
            context_overlay: None,
        }
    }

    #[test]
    fn present_buffer_patches_dirty_rects_and_skips_noop() -> TestResult {
        use super::{DamageRect, PresentBuffer, PresentOutcome, RenderPath};
        let chrome = solid_image(80, CHROME_HEIGHT_PX * 2, [200, 100, 50, 255])?;
        let chrome_updated = solid_image(80, CHROME_HEIGHT_PX * 2, [20, 40, 60, 255])?;
        let mut page = solid_image(80, 120, [220, 220, 220, 255])?;
        let mut buf = PresentBuffer::default();
        let first_path = RenderPath::FullFallback(ae_shell::cpu_trace::FallbackReason::FirstFrame);
        assert_eq!(
            buf.update(
                test_present_input(1, 1, &chrome, &page, first_path, &[]),
                false
            )?,
            PresentOutcome::Full
        );
        assert_eq!(&buf.bgra[0..4], &[50, 100, 200, 255]);
        // Repeat identical NoOp frame skips upload cleanly.
        assert_eq!(
            buf.update(
                test_present_input(1, 2, &chrome, &page, RenderPath::NoOp, &[]),
                false,
            )?,
            PresentOutcome::Unchanged
        );
        // Localized dirty rect returns a DPR-snapped sublayer Patch rather than
        // uploading the full window backing buffer.
        let px_off = (10 * 80 + 12) * 4;
        page.pixels[px_off..px_off + 4].copy_from_slice(&[240, 180, 90, 255]);
        let dirty = [DamageRect {
            x: 12,
            y: 10,
            width: 1,
            height: 1,
        }];
        let patch_outcome = buf.update(
            test_present_input(1, 3, &chrome, &page, RenderPath::Incremental, &dirty),
            false,
        )?;
        assert_eq!(
            patch_outcome,
            PresentOutcome::Patch((12, CHROME_HEIGHT_PX * 2 + 10, 2, 2))
        );
        // Packed patch_scratch top-left pixel is the mutated BGRA8 pixel.
        assert_eq!(&buf.patch_scratch[0..4], &[90, 180, 240, 255]);
        let dst_off = ((CHROME_HEIGHT_PX * 2 + 10) * 80 + 12) as usize * 4;
        assert_eq!(&buf.bgra[dst_off..dst_off + 4], &[90, 180, 240, 255]);
        // Bumping chrome_gen covers the full chrome band (>25% of this tiny
        // test surface) and cleanly promotes to a Full upload without pointer casts.
        assert_eq!(
            buf.update(
                test_present_input(2, 4, &chrome_updated, &page, RenderPath::NoOp, &[]),
                false,
            )?,
            PresentOutcome::Full
        );
        assert_eq!(&buf.bgra[0..4], &[60, 40, 20, 255]);
        assert!(buf.patch_union.is_none());
        Ok(())
    }

    #[test]
    fn present_buffer_partial_scrollbar_overlap_never_double_blends() -> TestResult {
        use super::{DamageRect, PresentBuffer, PresentOutcome, RenderPath};
        let chrome = solid_image(80, CHROME_HEIGHT_PX * 2, [200, 100, 50, 255])?;
        let page = solid_image(80, 120, [220, 220, 220, 255])?;
        let mut buf = PresentBuffer::default();
        let first_path = RenderPath::FullFallback(ae_shell::cpu_trace::FallbackReason::FirstFrame);
        assert_eq!(
            buf.update(
                test_present_input(1, 1, &chrome, &page, first_path, &[]),
                false
            )?,
            PresentOutcome::Full
        );
        let initial_bgra = buf.bgra.clone();
        let (sx, sy, sw, sh) = buf
            .scrollbar_drawn_rect
            .ok_or("expected overlay scrollbar on overflowing page")?;
        let partial_dirty = [DamageRect {
            x: sx,
            y: sy.saturating_sub(CHROME_HEIGHT_PX * 2),
            width: sw,
            height: (sh / 2).max(1),
        }];
        for frame_gen in 2..=5 {
            assert_ne!(
                buf.update(
                    test_present_input(
                        1,
                        frame_gen,
                        &chrome,
                        &page,
                        RenderPath::Incremental,
                        &partial_dirty,
                    ),
                    false,
                )?,
                PresentOutcome::Unchanged
            );
            assert_eq!(
                buf.bgra, initial_bgra,
                "partial dirty-rect overlap over scrollbar must not darken pixels on gen {frame_gen}"
            );
        }
        Ok(())
    }

    #[test]
    fn document_title_reads_the_title_element() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><head><title> Hello </title></head>\
             <body><svg><title>Logo</title></svg></body></html>",
        )?;
        assert_eq!(document_title(&document).as_deref(), Some(" Hello "));
        Ok(())
    }

    #[test]
    fn zoom_clamps_and_theme_precedence_is_deterministic() {
        assert_eq!(super::next_zoom_percent(100, 15, false), 115);
        assert_eq!(super::next_zoom_percent(250, 15, false), 250);
        assert_eq!(super::next_zoom_percent(50, -15, false), 50);
        assert_eq!(super::next_zoom_percent(145, 0, true), 100);

        assert_eq!(
            super::resolve_initial_theme(
                Some(ThemeMode::Light),
                Some("dark"),
                ae_appkit::Appearance::Dark
            ),
            (ThemeMode::Light, true)
        );
        assert_eq!(
            super::resolve_initial_theme(None, Some("light"), ae_appkit::Appearance::Dark),
            (ThemeMode::Light, true)
        );
        assert_eq!(
            super::resolve_initial_theme(None, None, ae_appkit::Appearance::Dark),
            (ThemeMode::Dark, false)
        );
    }

    #[test]
    fn shared_subresource_cache_clones_and_clears_across_repaints() {
        let cache = ae_shell_headless::render::SharedSubresourceCache::new();
        let cloned = cache.clone();
        assert!(cache.is_empty());
        assert_eq!(cache, cloned);
        cloned.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn collect_text_matches_skips_script_style_head_and_hidden() -> TestResult {
        let mut document = ae_dom::Document::new()?;
        document.set_document_html(
            "<!doctype html><html><head><title>needle</title>\
             <style>.needle{color:red}</style></head><body>\
             <script>var needle = 1;</script>\
             <noscript>needle</noscript>\
             <div hidden>needle</div>\
             <p>Visible needle one</p><p>Another NEEDLE two</p>\
             </body></html>",
        )?;
        let hits = super::collect_text_matches(&document, "needle");
        assert_eq!(hits.len(), 2, "only visible body occurrences should match");
        Ok(())
    }

    #[test]
    fn page_render_dimensions_combines_dpr_and_zoom_for_retina() {
        let (lw, lh, ds) = super::page_render_dimensions(1120, 682, 2.0, 100);
        assert!((lw * ds - 2240.0).abs() < 0.01);
        assert!((lh * ds - 1364.0).abs() < 0.01);
        assert!((ds - 2.0).abs() < f64::EPSILON);

        let (zlw, zlh, zds) = super::page_render_dimensions(1120, 682, 2.0, 125);
        assert!((zlw * zds - 2240.0).abs() < 0.01);
        assert!((zlh * zds - 1364.0).abs() < 0.01);
        assert!((zds - 2.5).abs() < f64::EPSILON);
    }

    #[test]
    fn navigation_coordinator_typed_errors_and_post_retry_guards_hold() -> TestResult {
        use ae_embed::navigation::{
            NavigationCoordinator, NavigationFailure, NavigationMethod, RetryConsent, RetryPlan,
            StaleNavigation,
        };
        use ae_shell::InteractionError;

        let mut nav = NavigationCoordinator::new(1);
        let first = nav.begin("https://example.com/slow", NavigationMethod::Get)?;
        let second = nav.begin("https://example.com/fast", NavigationMethod::Get)?;
        assert!(matches!(
            nav.commit(
                first,
                "https://example.com/slow",
                200,
                NavigationMethod::Get
            ),
            Err(StaleNavigation::Superseded { .. })
        ));
        let committed = nav.commit(
            second,
            "https://example.com/fast",
            200,
            NavigationMethod::Get,
        )?;
        assert_eq!(committed.final_url, "https://example.com/fast");

        // A network error whose text mentions "renderer" must remain a typed
        // Network failure rather than triggering crash recovery via substring match.
        let net_err = InteractionError::Network("upstream renderer proxy timed out".to_owned());
        let failure =
            super::interaction_error_to_navigation_failure("https://example.com/", &net_err);
        assert!(!failure.is_renderer_loss());
        assert_eq!(failure.category_str(), "network");
        assert_eq!(super::failure_http_status(&failure), None);

        let http_err = NavigationFailure::HttpErrorStatus {
            url: "https://example.com/missing".to_owned(),
            status: 404,
            content_type: Some("text/html".to_owned()),
            error_body_html: None,
        };
        assert_eq!(super::failure_http_status(&http_err), Some(404));
        assert!(!http_err.is_renderer_loss());

        // POST reload must require explicit resubmission consent.
        let post_tok = nav.begin("https://example.com/submit", NavigationMethod::Post)?;
        let _ = nav.commit(
            post_tok,
            "https://example.com/submit",
            200,
            NavigationMethod::Post,
        )?;
        assert!(matches!(
            nav.plan_retry(RetryConsent::Implicit),
            Some(RetryPlan::RequiresResubmitConsent {
                method: NavigationMethod::Post,
                ..
            })
        ));

        assert!(super::is_same_document_fragment(
            "https://example.com/guide",
            "https://example.com/guide#section-2"
        ));
        assert!(super::is_same_document_fragment(
            "https://example.com/guide#section-1",
            "https://example.com/guide#section-2"
        ));
        assert!(!super::is_same_document_fragment(
            "https://example.com/guide",
            "https://example.com/other#section-2"
        ));
        assert!(!super::is_same_document_fragment(
            "https://example.com/guide",
            "https://example.com/guide"
        ));
        Ok(())
    }

    #[test]
    fn ring_scan_counts_the_outline_colour_only_outside_the_box() {
        let mut pixels = vec![255_u8; 16 * 16 * 4];
        // Paint "the element" white in the box and its outline dark blue one
        // pixel outside.
        let set = |pixels: &mut Vec<u8>, x: u32, y: u32, color: [u8; 4]| {
            let index = ((y * 16 + x) * 4) as usize;
            pixels[index..index + 4].copy_from_slice(&color);
        };
        for y in 6..10 {
            for x in 6..10 {
                set(&mut pixels, x, y, [255, 255, 255, 255]);
            }
        }
        for x in 5..11 {
            set(&mut pixels, x, 5, [26, 115, 232, 255]);
            set(&mut pixels, x, 10, [26, 115, 232, 255]);
        }
        let bounds = ae_shell::A11yBounds {
            x: 6.0,
            y: 6.0,
            width: 4.0,
            height: 4.0,
        };
        assert_eq!(super::count_ring_pixels(&pixels, 16, 16, bounds), 12);
        // The interior colour is not counted, so an unpainted band reads zero.
        let empty = vec![255_u8; 16 * 16 * 4];
        assert_eq!(super::count_ring_pixels(&empty, 16, 16, bounds), 0);
        assert_eq!(super::count_ring_pixels(&[], 0, 0, bounds), 0);
    }

    #[test]
    fn journey_plan_covers_the_eight_steps_in_order() {
        let plan = super::journey_plan();
        let mut steps: Vec<&'static str> = Vec::new();
        for stage in &plan {
            let step = match stage {
                super::Stage::Click { step, .. }
                | super::Stage::Tab { step, .. }
                | super::Stage::Type { step, .. }
                | super::Stage::Calibrate { step }
                | super::Stage::Run { step, .. } => *step,
            };
            if steps.last() != Some(&step) {
                steps.push(step);
            }
        }
        assert_eq!(
            steps,
            vec![
                "navigate_root_initial",
                "attach_cross_site_oopif",
                "hit_test_focus_and_type",
                "select_copy_and_highlight",
                "stitched_accessibility_bounds",
                "verify_state_and_partition_isolation",
                "crash_and_restart_oopif_runner",
                "history_bfcache_back_and_forward",
            ]
            .into_iter()
            .map(|step| if step == "crash_and_restart_oopif_runner" {
                "crash_and_restart_oopif_renderer"
            } else {
                step
            })
            .collect::<Vec<_>>()
        );
        // Five tab stops plus two clicks are the journey's posted input.
        assert_eq!(
            plan.iter()
                .filter(|stage| matches!(stage, super::Stage::Tab { .. }))
                .count(),
            5
        );
        assert_eq!(
            plan.iter()
                .filter(|stage| matches!(stage, super::Stage::Click { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn nearest_upscale_repeats_source_pixels() {
        // 2x1 source: red then blue.
        let source = [255, 0, 0, 255, 0, 0, 255, 255];
        let scaled = super::scale_rgba_nearest(&source, 2, 1, 4, 2);
        assert_eq!(scaled.len(), 4 * 2 * 4);
        // Each source pixel covers a 2x2 block.
        assert_eq!(&scaled[0..4], &[255, 0, 0, 255]);
        assert_eq!(&scaled[4..8], &[255, 0, 0, 255]);
        assert_eq!(&scaled[8..12], &[0, 0, 255, 255]);
        let row = 4 * 4;
        assert_eq!(&scaled[row..row + 4], &[255, 0, 0, 255]);
        // A degenerate source yields a zero-filled target, never a panic.
        assert_eq!(super::scale_rgba_nearest(&[], 0, 0, 2, 2).len(), 16);
    }

    #[test]
    fn key_codes_match_the_appkit_virtual_keys() {
        assert_eq!(super::key_code_for('\t'), 48);
        assert_eq!(super::key_code_for('\r'), 36);
        assert_eq!(super::key_code_for('-'), 27);
        assert_eq!(super::key_code_for('a'), 0);
    }

    #[test]
    fn restored_post_commit_settle_budgets_match_pre_raise_values() {
        assert_eq!(super::MAX_POST_COMMIT_SETTLE_TICKS, 16);
        assert_eq!(
            super::POST_COMMIT_SETTLE_WINDOW,
            std::time::Duration::from_secs(10)
        );
    }

    #[test]
    fn settle_wake_delay_uses_exact_next_deadline_and_respects_timeout() {
        use super::settle_wake_delay;
        use std::time::Duration;
        // Due-immediate work wakes immediately; a future deadline wakes exactly
        // at that deadline instead of polling every 4 ms.
        assert_eq!(settle_wake_delay(Some(0), None), Duration::ZERO);
        assert_eq!(settle_wake_delay(Some(37), None), Duration::from_millis(37));
        assert_eq!(settle_wake_delay(None, None), Duration::ZERO);
        // The journey timeout caps a long wait, and an already-zero timeout
        // returns zero instead of overshooting.
        assert_eq!(
            settle_wake_delay(Some(37), Some(Duration::from_millis(5))),
            Duration::from_millis(5)
        );
        assert_eq!(
            settle_wake_delay(Some(37), Some(Duration::ZERO)),
            Duration::ZERO
        );
    }
}
