//! Browser controls: tabs, an address field, commands, focus ownership and recovery.
//!
//! Everything here is plain state: no Rune, no AppKit, no unsafe. The native layer supplies a
//! window, a slot and keystrokes; this model supplies the decisions and an ordered list of
//! [`Effect`]s to execute. That split is what lets every rule below be tested headless.
//!
//! # Rules this model enforces
//!
//! 1. **One `ViewHandle` per visible pane, with a generation.** A pane holds its logical view
//!    binding and a per-pane generation. Creating a fresh view (recovery) bumps it, so an event
//!    from the previous view is recognised and dropped instead of being applied.
//! 2. **UI state comes from host events only.** Loading, committed origin, recovery and the error
//!    line are set by `nav.started` / `nav.committed` / `nav.terminal` / `view.*` / `frame.*`.
//!    Nothing is set optimistically when a command is issued.
//! 3. **Pending text is not committed text.** The field holds what the user typed; a per-pane
//!    `committed_origin` holds what the view's own `nav.committed` event said. The field only
//!    follows events while it is unfocused, and a failed navigation puts the committed origin
//!    back.
//! 4. **Focus is owned by one target.** While the field is focused the page gets no keys; while
//!    the page is focused the field is a passive display. A background tab's surface is
//!    suspended and its native view detached, and the document survives: only the surface and the
//!    binding go away.
//! 5. **Reattachment invalidates first.** Every attach mints a binding generation and revokes the
//!    previous binding (and any binding on the target slot) *before* the new one is recorded, so a
//!    stale slot→view mapping can never be reused.
//! 6. **Recovery is explicit.** A revoked view or a lost renderer parks the pane in
//!    [`Phase::Recovering`] with a retry that creates a fresh view. Frames from before the crash
//!    carry the old handle or the old surface generation and are rejected by the engine.
//! 7. **Idle means idle.** [`Shell::needs_frame`] is false when no chrome value, no page clock and
//!    no command is outstanding, so the host can rest instead of redrawing.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use rune::NativeView;

use ae_embed::host::{
    AccessibleHandle, CommandId, Correlation, DamageRect, Event, EventKind, FrameEvent, FrameId,
    HitTarget, NavigationOutcome, NavigationStep, PageEvent, PixelExtent, RevokeReason,
    SurfaceGeneration, ViewEvent, ViewHandle, ViewHealth,
};

use crate::engine::{Engine, EngineError, Presented};

/// Identity of one tab inside the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabId(u32);

impl TabId {
    /// Raw number, for keys and traces.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Builds an id from a raw number.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }
}

/// A native slot, as the opaque key the engine may hold but never dereferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotId(pub u64);

/// Why a pane is in its recoverable state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// The last navigation failed.
    Navigation {
        /// Short label.
        label: String,
        /// Detail.
        detail: String,
    },
    /// The engine reports the view lost (`ViewHealth::RendererLost`).
    RendererLost {
        /// PID that went away.
        pid: u32,
    },
    /// The engine's typed health says the view must be recovered; pid may be unknown.
    Lost,
    /// The view was revoked under the pane.
    Revoked,
    /// The surface could not be bound.
    Surface(String),
}

impl Cause {
    /// One-word label for the indicator.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Navigation { label, .. } => label,
            Self::RendererLost { .. } => "renderer_lost",
            Self::Lost => "renderer_lost",
            Self::Revoked => "view_revoked",
            Self::Surface(_) => "surface",
        }
    }

    /// Full sentence for the status line.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::Navigation { label, detail } => format!("navigation failed ({label}): {detail}"),
            Self::RendererLost { pid } => format!("renderer {pid} exited"),
            Self::Lost => "the renderer owning this page exited".to_owned(),
            Self::Revoked => "the view was revoked".to_owned(),
            Self::Surface(detail) => format!("surface refused: {detail}"),
        }
    }
}

/// What the pane is doing, derived from host events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// No document has ever committed here.
    Empty,
    /// A navigation is in flight.
    Loading {
        /// Command that owns it.
        command: CommandId,
    },
    /// A document is committed and on screen.
    Live,
    /// Something failed; only a retry, close or new navigation leaves this state.
    Recovering(Cause),
}

impl Phase {
    /// Whether a document is on screen and interactive.
    #[must_use]
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live)
    }

    /// Whether the pane is recoverable.
    #[must_use]
    pub fn is_recovering(&self) -> bool {
        matches!(self, Self::Recovering(_))
    }

    /// Short label for the indicator.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Empty => "idle",
            Self::Loading { .. } => "loading",
            Self::Live => "ready",
            Self::Recovering(cause) => cause.label(),
        }
    }
}

/// One live surface binding: native slot plus the generation that makes reuse safe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Binding {
    /// Slot the pane's native view sits in.
    pub slot: SlotId,
    /// Binding generation, minted on every attach.
    pub generation: u32,
    /// Engine surface generation behind this binding.
    pub surface: SurfaceGeneration,
    /// Viewport width in points.
    pub width: f32,
    /// Viewport height in points.
    pub height: f32,
    /// Backing scale at bind time.
    pub scale: f64,
}

/// What the native page view should paint. Derived from events, never from typed text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Content {
    /// Committed origin, empty before the first commit.
    pub origin: String,
    /// Document title, when the page has one.
    pub title: String,
    /// Phase label.
    pub phase: String,
    /// Committed document identity.
    pub document: u64,
    /// Logical view generation.
    pub generation: u32,
    /// Frames this pane has presented.
    pub frames: u64,
    /// Damage of the frame on screen, as a short label.
    pub damage: String,
    /// Recovery detail, empty when healthy.
    pub detail: String,
}

impl Content {
    /// Whether the content differs in a way that needs a repaint.
    #[must_use]
    pub fn differs(&self, other: &Self) -> bool {
        self != other
    }
}

/// One tab.
#[derive(Debug)]
pub struct Pane {
    id: TabId,
    /// Rune's native slot; created once per pane, never per frame.
    native: NativeView,
    /// Slot override, so a test can hand a pane another pane's slot.
    slot_override: Option<SlotId>,
    /// The pane's logical view binding generation.
    view_generation: u32,
    view: Option<ViewHandle>,
    /// Committed document on the current view generation.
    document: Option<u64>,
    binding: Option<Binding>,
    /// View the current pane has already bound a surface on (decides bind vs reattach).
    bound_view: Option<ViewHandle>,
    /// Most recent surface generation, kept across a detach for stale-frame evidence.
    last_surface: Option<SurfaceGeneration>,
    /// Whether Back has an entry, from typed rejections and commits only.
    can_back: bool,
    /// Whether Forward has an entry.
    can_forward: bool,
    /// Whether Reload has a stored document.
    can_reload: bool,
    /// Engine health as last read from the typed state, never inferred.
    health: ViewHealth,
    /// Frame identity currently in flight, so only one request is outstanding per view.
    in_flight: Option<FrameId>,
    /// Damage of the last frame that was actually applied to the pane.
    last_damage: Option<DamageRect>,
    /// Hit target of the page's editable node, found once per commit.
    ime_target: Option<HitTarget>,
    /// Marked (composing) text the page currently holds.
    marked: Option<String>,
    /// Accessibility subtree as the engine last reported it, rebuilt per commit.
    a11y: Vec<AccessibleHandle>,
    /// Hit targets valid for the current document only.
    hits: BTreeMap<String, HitTarget>,
    /// Bitmap the pane currently shows, in device pixels.
    bitmap: Vec<u8>,
    /// Extent of `bitmap`.
    bitmap_extent: PixelExtent,
    /// Damage carried by `bitmap`, applied on the next blit.
    bitmap_damage: Option<DamageRect>,
    /// Earliest moment the page clock may run again.
    next_present_us: u64,
    /// Present intervals in microseconds, for the pacing receipt.
    present_intervals: Vec<u64>,
    /// Timestamp of the previous presented frame.
    last_present_us: Option<u64>,
    /// Intervals still to skip because they span a structural change (attach, recovery, commit).
    skip_intervals: u8,
    /// Presentations that missed the refresh period by more than half a period.
    dropped: u64,
    committed_origin: String,
    last_url: String,
    pending: Option<CommandId>,
    phase: Phase,
    content: Content,
    animation: bool,
    paint_pending: bool,
    frames: u64,
    sequence: u64,
    owner_pid: Option<u32>,
}

impl Pane {
    /// Tab identity.
    #[must_use]
    pub const fn id(&self) -> TabId {
        self.id
    }

    /// Opaque slot id.
    #[must_use]
    pub fn slot(&self) -> SlotId {
        self.slot_override.unwrap_or(SlotId(self.native.id().get()))
    }

    /// The Rune slot value.
    #[must_use]
    pub fn native(&self) -> &NativeView {
        &self.native
    }

    /// Current view handle.
    #[must_use]
    pub fn view(&self) -> Option<ViewHandle> {
        self.view
    }

    /// Logical view generation.
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.view_generation
    }

    /// Current binding.
    #[must_use]
    pub fn binding(&self) -> Option<Binding> {
        self.binding
    }

    /// Most recent surface generation, even while detached.
    #[must_use]
    pub fn last_surface(&self) -> Option<SurfaceGeneration> {
        self.last_surface
    }

    /// Committed origin the view itself reported.
    #[must_use]
    pub fn committed_origin(&self) -> &str {
        &self.committed_origin
    }

    /// Phase.
    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Renderer PID owning the document, when one does.
    #[must_use]
    pub fn owner_pid(&self) -> Option<u32> {
        self.owner_pid
    }

    /// What the native view should paint.
    #[must_use]
    pub fn content(&self) -> &Content {
        &self.content
    }

    /// Frames presented by this pane.
    #[must_use]
    pub fn presented(&self) -> u64 {
        self.frames
    }

    /// View the pane last bound a surface on.
    #[must_use]
    pub fn bound_view(&self) -> Option<ViewHandle> {
        self.bound_view
    }

    /// Engine health as last read.
    #[must_use]
    pub fn health(&self) -> ViewHealth {
        self.health
    }

    /// Damage of the frame on screen.
    #[must_use]
    pub fn last_damage(&self) -> Option<DamageRect> {
        self.last_damage
    }

    /// Whether a frame request is outstanding.
    #[must_use]
    pub fn in_flight(&self) -> Option<FrameId> {
        self.in_flight
    }

    /// Marked text of the current composition, if any.
    #[must_use]
    pub fn marked(&self) -> Option<&str> {
        self.marked.as_deref()
    }

    /// Hit target the input method edits.
    #[must_use]
    pub fn ime_target(&self) -> Option<HitTarget> {
        self.ime_target
    }

    /// Accessibility subtree the engine reported for the committed document.
    #[must_use]
    pub fn a11y(&self) -> &[AccessibleHandle] {
        &self.a11y
    }

    /// Cached hit targets for the current document.
    #[must_use]
    pub fn hits(&self) -> &BTreeMap<String, HitTarget> {
        &self.hits
    }

    /// Device-pixel bitmap the pane shows, and its extent.
    #[must_use]
    pub fn bitmap(&self) -> (&[u8], PixelExtent, Option<DamageRect>) {
        (&self.bitmap, self.bitmap_extent, self.bitmap_damage)
    }
}

/// A native action the model wants performed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Create a native page view for the pane and add it to its slot's container.
    Attach {
        /// Pane to attach.
        tab: TabId,
    },
    /// Remove the pane's native view from its container; the slot and document stay.
    Detach {
        /// Pane to detach.
        tab: TabId,
    },
    /// Repaint the pane's native view from its content.
    Paint {
        /// Pane to repaint.
        tab: TabId,
    },
    /// Copy the pane's new bitmap into its native view, honouring the stored damage.
    Blit {
        /// Pane to blit.
        tab: TabId,
    },
    /// Install the pane's accessibility subtree on its native view.
    A11y {
        /// Pane whose subtree changed.
        tab: TabId,
    },
    /// Make the pane's native view the first responder.
    FocusPage {
        /// Pane to focus.
        tab: TabId,
    },
}

/// One line of the event→change trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceLine {
    /// Host-monotonic microseconds from the event.
    pub ts_us: u64,
    /// Event label as reported by the host.
    pub event: &'static str,
    /// Correlation rendered by the engine.
    pub correlation: String,
    /// The UI change the event caused.
    pub change: String,
}

/// What one [`Shell::step`] produced.
#[derive(Debug, Default)]
pub struct Stepped {
    /// Whether the chrome changed.
    pub dirty: bool,
    /// Native work to perform, in order.
    pub effects: Vec<Effect>,
}

/// The window's browser state.
pub struct Shell {
    engine: Engine,
    tabs: Vec<Pane>,
    /// Binding table: one owner per slot, so reuse is always an invalidation first.
    slots: BTreeMap<SlotId, (TabId, u32)>,
    /// Selected tab per window.
    active: [Option<TabId>; 2],
    /// Window this call is acting for.
    window: usize,
    next_tab: u32,
    /// Pending typed text; the user owns every byte of it until a terminal event.
    /// Set when the field must be rewritten from the committed origin.
    field_rewrite: bool,
    /// Origin text a forced rewrite must show (a failure takes the field back).
    field_force: Option<String>,
    /// Whether the field owns the keyboard (mirrored from the app).
    field_focused: bool,
    next_binding: u32,
    clock: i64,
    trace: Vec<TraceLine>,
    stale_events: u64,
    rejected_frames: u64,
    stale_paints: u64,
    applied_damage: u64,
    /// `frame_request` calls issued, so idle can prove none happen.
    frame_requests: u64,
    /// Pending page-input arrivals waiting for the frame that shows them.
    latency_pending: Vec<(crate::page_view::InputClass, u64)>,
    /// Page input-to-present latencies in microseconds.
    input_latency: Vec<u64>,
    /// Chrome input-to-present latencies in microseconds.
    chrome_latency: Vec<u64>,
    /// Field text at the previous frame, to detect a chrome edit.
    last_field_text: String,
    /// Arrival timestamp of the chrome edit being measured, if one is pending.
    chrome_arrival: Option<u64>,
    /// Display refresh period in microseconds.
    refresh_us: u64,
    /// Present budget in microseconds: the display period, floored at 60 Hz.
    pace_us: u64,
    paints: u64,
    coalesced: u64,
    errors: u64,
    attach_errors: u64,
    dirty: bool,
    effects: Vec<Effect>,
}

impl std::fmt::Debug for Shell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Shell")
            .field("tabs", &self.tabs.len())
            .field("active", &self.active())
            .field("slots", &self.slots.len())
            .field("stale_events", &self.stale_events)
            .finish_non_exhaustive()
    }
}

impl Shell {
    /// Builds the window state with no tabs.
    ///
    /// # Errors
    /// Propagates engine construction.
    pub fn new() -> Result<Self, EngineError> {
        Ok(Self {
            engine: Engine::new("aux-rune")?,
            tabs: Vec::new(),
            slots: BTreeMap::new(),
            active: [None, None],
            window: 0,
            next_tab: 0,
            field_rewrite: false,
            field_force: None,
            field_focused: false,
            next_binding: 0,
            clock: 0,
            trace: Vec::new(),
            stale_events: 0,
            rejected_frames: 0,
            stale_paints: 0,
            applied_damage: 0,
            frame_requests: 0,
            latency_pending: Vec::new(),
            input_latency: Vec::new(),
            chrome_latency: Vec::new(),
            last_field_text: String::new(),
            chrome_arrival: None,
            refresh_us: 16_667,
            pace_us: 16_667,
            paints: 0,
            coalesced: 0,
            errors: 0,
            attach_errors: 0,
            dirty: true,
            effects: Vec::new(),
        })
    }

    /// Host contract version in force.
    #[must_use]
    pub fn contract_version(&self) -> u16 {
        self.engine.contract_version()
    }

    /// Whether the field owns the keyboard.
    #[must_use]
    pub fn field_focused(&self) -> bool {
        self.field_focused
    }

    /// Whether the field must be rewritten from the committed origin, once.
    pub fn take_field_rewrite(&mut self) -> bool {
        std::mem::take(&mut self.field_rewrite)
    }

    /// Origin a forced rewrite must show, once. Overrides focus.
    pub fn take_field_force(&mut self) -> Option<String> {
        self.field_force.take()
    }

    /// Tabs in order.
    #[must_use]
    pub fn tabs(&self) -> &[Pane] {
        &self.tabs
    }

    /// Detaches a pane from its window and hands it over, without destroying its document.
    ///
    /// The surface goes first; the logical view generation survives for [`Shell::adopt_pane`].
    pub fn take_pane(&mut self, id: TabId) -> Option<Pane> {
        let window = self.window;
        self.detach(id);
        let index = self.tabs.iter().position(|pane| pane.id == id)?;
        let pane = self.tabs.remove(index);
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!(
                "  take_pane id={id:?} window={window} tabs={} active={:?}",
                self.tabs.len(),
                self.active
            );
        }
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!(
                "  take_pane id={id:?} window={window} tabs={}",
                self.tabs.len()
            );
        }
        if let Some(binding) = pane.binding {
            self.slots.remove(&binding.slot);
        }
        if self.active[window] == Some(id) {
            self.active[window] = self.tabs.first().map(|pane| pane.id);
        }
        Some(pane)
    }

    /// Takes a moved pane into the current window and selects it.
    pub fn adopt_pane(&mut self, mut pane: Pane) {
        pane.binding = None;
        pane.paint_pending = true;
        let id = pane.id;
        let window = self.window;
        self.tabs.push(pane);
        self.active[window] = Some(id);
        self.effects.push(Effect::Attach { tab: id });
        self.dirty = true;
    }

    /// Selects the window later calls act for.
    pub fn set_window(&mut self, window: usize) {
        self.window = window.min(1);
    }

    /// Active tab id.
    #[must_use]
    pub fn active(&self) -> Option<TabId> {
        self.active[self.window]
    }

    /// Active pane.
    #[must_use]
    pub fn active_pane(&self) -> Option<&Pane> {
        let id = self.active()?;
        self.pane(id)
    }

    /// A pane by id.
    #[must_use]
    pub fn pane(&self, id: TabId) -> Option<&Pane> {
        self.tabs.iter().find(|pane| pane.id == id)
    }

    /// A pane by optional id.
    #[must_use]
    pub fn pane_opt(&self, id: Option<TabId>) -> Option<&Pane> {
        id.and_then(|id| self.pane(id))
    }

    /// Binding table entry for a slot: owner and generation.
    #[must_use]
    pub fn slot_owner(&self, slot: SlotId) -> Option<(TabId, u32)> {
        self.slots.get(&slot).copied()
    }

    /// The trace collected so far.
    #[must_use]
    pub fn trace(&self) -> &[TraceLine] {
        &self.trace
    }

    /// Events that named a view the model no longer holds.
    #[must_use]
    pub fn stale_events(&self) -> u64 {
        self.stale_events
    }

    /// Frames the engine rejected.
    #[must_use]
    pub fn rejected_frames(&self) -> u64 {
        self.rejected_frames
    }

    /// Frames this shell presented.
    #[must_use]
    pub fn paints(&self) -> u64 {
        self.paints
    }

    /// Submissions absorbed by an in-flight frame.
    #[must_use]
    pub fn coalesced(&self) -> u64 {
        self.coalesced
    }

    /// Frames rejected as stale, never applied.
    #[must_use]
    pub fn stale_paints(&self) -> u64 {
        self.stale_paints
    }

    /// Frames whose damage was actually applied to a view.
    #[must_use]
    pub fn applied_damage(&self) -> u64 {
        self.applied_damage
    }

    /// `frame_request` calls issued so far.
    #[must_use]
    pub fn frame_requests(&self) -> u64 {
        self.frame_requests
    }

    /// Sets the display refresh period used to judge dropped presentations.
    pub fn set_refresh_us(&mut self, refresh_us: u64) {
        self.refresh_us = refresh_us.max(1);
        // CPU-presented pane: never paint faster than 60 Hz even on a faster display.
        self.pace_us = self.refresh_us.max(16_667);
    }

    /// Records a chrome-input arrival for the latency receipt.
    pub fn note_chrome_input(&mut self, at_us: u64) {
        // Keep the earliest unresolved arrival: that is the one the user waited on.
        self.chrome_arrival = Some(match self.chrome_arrival {
            Some(existing) => existing.min(at_us),
            None => at_us,
        });
        if let Some(id) = self.active() {
            self.mark_paint(id);
        }
    }

    /// Records a page-input arrival for the latency receipt.
    pub fn note_input(&mut self, class: crate::page_view::InputClass, at_us: u64) {
        self.latency_pending.push((class, at_us));
        // An input is a reason to present: the host repaints focus, caret and click feedback.
        if let Some(id) = self.active() {
            self.mark_paint(id);
        }
    }

    /// Per-pane pacing: `(p50_us, p99_us, dropped, samples)`.
    #[must_use]
    pub fn pacing(&self, id: TabId) -> (u64, u64, u64, usize) {
        let Some(pane) = self.pane(id) else {
            return (0, 0, 0, 0);
        };
        let (p50, p99, _max) =
            crate::timing::percentiles(&pane.present_intervals).unwrap_or((0, 0, 0));
        (p50, p99, pane.dropped, pane.present_intervals.len())
    }

    /// Page and chrome input latency percentiles: `(p50_us, p99_us, samples)`.
    #[must_use]
    pub fn input_latency(&self) -> (u64, u64, usize) {
        let (p50, p99, _max) = crate::timing::percentiles(&self.input_latency).unwrap_or((0, 0, 0));
        (p50, p99, self.input_latency.len())
    }

    /// Chrome input latency percentiles: `(p50_us, p99_us, samples)`.
    #[must_use]
    pub fn chrome_latency(&self) -> (u64, u64, usize) {
        let (p50, p99, _max) =
            crate::timing::percentiles(&self.chrome_latency).unwrap_or((0, 0, 0));
        (p50, p99, self.chrome_latency.len())
    }

    /// Errors seen from the engine.
    #[must_use]
    pub fn errors(&self) -> u64 {
        self.errors
    }

    /// Whether Back is available on the active pane.
    #[must_use]
    pub fn can_back(&self) -> bool {
        self.active_pane().is_some_and(|pane| pane.can_back)
    }

    /// Whether Forward is available on the active pane.
    #[must_use]
    pub fn can_forward(&self) -> bool {
        self.active_pane().is_some_and(|pane| pane.can_forward)
    }

    /// Whether Reload is available on the active pane.
    #[must_use]
    pub fn can_reload(&self) -> bool {
        self.active_pane().is_some_and(|pane| pane.can_reload)
    }

    /// Whether anything needs the loop *now*, as opposed to at the next paced tick.
    #[must_use]
    pub fn work_immediate(&self) -> bool {
        self.dirty
            || !self.effects.is_empty()
            || self
                .tabs
                .iter()
                .any(|pane| pane.paint_pending || pane.phase.is_recovering())
    }

    /// Whether an animated page wants the next display frame (a zero-duration wake).
    #[must_use]
    pub fn wants_display_frame(&self) -> bool {
        self.active_pane()
            .is_some_and(|pane| pane.phase.is_live() && pane.animation && pane.binding.is_some())
    }

    /// Adds a tab, navigates it and selects it.
    ///
    /// # Errors
    /// Propagates view creation or the first navigation.
    pub fn open(&mut self, url: &str) -> Result<TabId, EngineError> {
        let id = self.mint_tab()?;
        self.select(id);
        self.navigate(url, crate::pages::lookup(url))?;
        Ok(id)
    }

    fn mint_tab(&mut self) -> Result<TabId, EngineError> {
        let view = self.engine.create_view()?;
        let generation = view.generation().raw();
        self.next_tab = self.next_tab.saturating_add(1);
        let id = TabId(self.next_tab);
        let pane = Pane {
            id,
            native: NativeView::new(),
            slot_override: None,
            view_generation: generation,
            view: Some(view),
            document: None,
            binding: None,
            bound_view: None,
            last_surface: None,
            can_back: false,
            can_forward: false,
            can_reload: false,
            health: ViewHealth::Live,
            in_flight: None,
            last_damage: None,
            ime_target: None,
            marked: None,
            a11y: Vec::new(),
            hits: BTreeMap::new(),
            bitmap: Vec::new(),
            bitmap_extent: PixelExtent::new(0, 0),
            bitmap_damage: None,
            next_present_us: 0,
            present_intervals: Vec::new(),
            last_present_us: None,
            skip_intervals: 2,
            dropped: 0,
            committed_origin: String::new(),
            last_url: String::new(),
            pending: None,
            phase: Phase::Empty,
            content: Content {
                phase: Phase::Empty.label().to_owned(),
                generation,
                ..Content::default()
            },
            animation: false,
            paint_pending: true,
            frames: 0,
            sequence: 0,
            owner_pid: None,
        };
        pane.native.set_occupied(true);
        self.tabs.push(pane);
        self.dirty = true;
        Ok(id)
    }

    /// Selects a tab, moving the surface with the selection.
    pub fn select(&mut self, id: TabId) {
        let window = self.window;
        if self.active[window] == Some(id) || self.pane(id).is_none() {
            return;
        }
        let previous = self.active[window];
        self.active[window] = Some(id);
        if let Some(previous) = previous
            && window == 0
        {
            self.detach(previous);
        }
        self.effects.push(Effect::Attach { tab: id });
        self.focus_field_if_typing();
        self.sync_field_to_active();
        self.dirty = true;
    }

    /// Closes a tab and destroys its view.
    pub fn close(&mut self, id: TabId) {
        let Some(index) = self.tabs.iter().position(|pane| pane.id == id) else {
            return;
        };
        let pane = self.tabs.remove(index);
        if let Some(binding) = pane.binding {
            self.slots.remove(&binding.slot);
        }
        if let Some(view) = pane.view
            && let Err(error) = self.engine.destroy_view(view, RevokeReason::Closed)
        {
            self.note_error(&error, "close");
        }
        if self.active[self.window] == Some(id) {
            self.active[self.window] = None;
            if let Some(next) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                let next = next.id;
                self.select(next);
            }
        }
        self.sync_field_to_active();
        self.dirty = true;
    }

    /// Takes or releases keyboard focus for the field. The page never keeps focus while it does.
    pub fn set_field_focused(&mut self, focused: bool) {
        if self.field_focused == focused {
            return;
        }
        self.field_focused = focused;
        if !focused
            && let Some(id) = self.active()
            && self.pane(id).is_some_and(|pane| pane.binding.is_some())
        {
            // Hand the keyboard back to the page it was taken from.
            self.effects.push(Effect::FocusPage { tab: id });
        }
        self.dirty = true;
    }

    /// The user asked to focus the page again.
    pub fn focus_page(&mut self) {
        if let Some(id) = self.active()
            && self.pane(id).is_some_and(|pane| pane.binding.is_some())
        {
            self.effects.push(Effect::FocusPage { tab: id });
        }
    }

    /// Runs the pending field text as a command.
    ///
    /// Unchanged text reloads, exactly as a browser does with an unedited address.
    pub fn submit_field(&mut self, typed: &str) {
        let Some(id) = self.active() else {
            return;
        };
        let typed = typed.trim().to_owned();
        let Some(pane) = self.pane(id) else {
            return;
        };
        if typed.is_empty() {
            return;
        }
        if typed == pane.committed_origin {
            self.reload();
        } else {
            let html = crate::pages::lookup(&typed);
            if let Err(error) = self.navigate(&typed, html) {
                self.note_error(&error, "navigate");
            }
        }
    }

    /// Navigates the active pane to `url`.
    ///
    /// # Errors
    /// Propagates view creation when the pane needs a new view first.
    pub fn navigate(&mut self, url: &str, html: Option<&str>) -> Result<(), EngineError> {
        let Some(id) = self.active() else {
            return Ok(());
        };
        if self.pane(id).is_some_and(Pane::phase_is_recovering) {
            return self.recover_with(id, url, html);
        }
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return self.recover_with(id, url, html);
        };
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.last_url = url.to_owned();
        }
        match self.engine.navigate(view, url, html) {
            Ok(_command) => Ok(()),
            Err(error) => {
                self.note_error(&error, "navigate");
                if error.needs_recovery() {
                    self.park_lost(id);
                } else if error.needs_resolve() {
                    self.park(id, Cause::Revoked);
                }
                Ok(())
            }
        }
    }

    /// Runs a command from the chrome.
    pub fn back(&mut self) {
        self.traverse(Step::Back);
    }

    /// Runs a command from the chrome.
    pub fn forward(&mut self) {
        self.traverse(Step::Forward);
    }

    /// Runs a command from the chrome.
    pub fn reload(&mut self) {
        self.traverse(Step::Reload);
    }

    fn traverse(&mut self, step: Step) {
        let Some(id) = self.active() else {
            return;
        };
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        let result = match step {
            Step::Back => self.engine.back(view),
            Step::Forward => self.engine.forward(view),
            Step::Reload => self.engine.reload(view),
        };
        match result {
            Ok(_) => {
                // Traversals move the history pointer: Back makes Forward available again.
                if matches!(step, Step::Back)
                    && let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id)
                {
                    pane.can_forward = true;
                }
            }
            Err(error) => {
                if error.is_history_exhausted() {
                    if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                        match step {
                            Step::Back => pane.can_back = false,
                            Step::Forward => pane.can_forward = false,
                            Step::Reload => pane.can_reload = false,
                        }
                    }
                } else {
                    self.note_error(&error, step.label());
                    if error.needs_resolve() {
                        self.park(id, Cause::Revoked);
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Stops the active pane's pending command.
    pub fn stop(&mut self) {
        let Some(id) = self.active() else {
            return;
        };
        let Some(command) = self.pane(id).and_then(|pane| pane.pending) else {
            return;
        };
        match self
            .engine
            .stop(command, RevokeReason::Cancelled("stop".to_owned()))
        {
            Ok(()) => {}
            Err(error) => self.note_error(&error, "stop"),
        }
    }

    /// Retries a pane in its recoverable state with a fresh view.
    pub fn retry(&mut self, id: TabId) {
        let Some(pane) = self.pane(id) else {
            return;
        };
        let url = if pane.last_url.is_empty() {
            pane.committed_origin.clone()
        } else {
            pane.last_url.clone()
        };
        if url.is_empty() {
            return;
        }
        let html = crate::pages::lookup(&url);
        if let Err(error) = self.recover_with(id, &url, html) {
            self.note_error(&error, "retry");
        }
    }

    /// Recovers a lost view through the typed state, then navigates.
    ///
    /// Healthy views are only navigated. Lost ones go through [`Engine::recover_view`], which
    /// replaces the realm in place at a new generation and surface binding, so every pre-loss
    /// frame is stale by construction.
    ///
    /// # Errors
    /// Propagates a health query, recovery or navigation rejection.
    pub fn recover_with(
        &mut self,
        id: TabId,
        url: &str,
        html: Option<&str>,
    ) -> Result<(), EngineError> {
        let (view, owns_surface) = {
            let Some(pane) = self.pane(id) else {
                return Ok(());
            };
            (pane.view, self.active[self.window] == Some(id))
        };
        let Some(view) = view else {
            // A revoked view has no handle left: only a fresh slot entry can serve the retry.
            let fresh = self.engine.create_view()?;
            if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                pane.view_generation = fresh.generation().raw();
                pane.view = Some(fresh);
                pane.health = ViewHealth::Live;
                pane.document = None;
                pane.pending = None;
                pane.owner_pid = None;
                pane.bound_view = None;
                pane.a11y.clear();
                pane.hits.clear();
                pane.phase = Phase::Empty;
                pane.paint_pending = true;
                pane.last_url = url.to_owned();
            }
            if owns_surface {
                self.effects.push(Effect::Attach { tab: id });
            }
            self.dirty = true;
            return self.apply_navigation(id, url, html);
        };
        let health = self.engine.health(view)?;
        if health.is_live() {
            return self.apply_navigation(id, url, html);
        }
        let new_view = self.engine.recover_view(view)?;
        let surface = self.engine.surface_generation(new_view)?;
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.view_generation = new_view.generation().raw();
            pane.view = Some(new_view);
            pane.health = ViewHealth::Live;
            pane.document = None;
            pane.pending = None;
            pane.owner_pid = None;
            pane.bound_view = Some(new_view);
            pane.last_surface = Some(surface);
            pane.a11y.clear();
            pane.hits.clear();
            pane.can_back = false;
            pane.can_forward = false;
            pane.can_reload = false;
            pane.phase = Phase::Empty;
            pane.paint_pending = true;
            pane.skip_intervals = 2;
            pane.last_url = url.to_owned();
        }
        self.trace.push(TraceLine {
            ts_us: 0,
            event: "host.recover",
            correlation: format!(
                "v:{}/{}.",
                new_view.view_id().raw(),
                new_view.generation().raw()
            ),
            change: format!(
                "recover_view -> generation {} (surface {})",
                new_view.generation().raw(),
                surface.raw()
            ),
        });
        if owns_surface {
            self.effects.push(Effect::Attach { tab: id });
        }
        self.dirty = true;
        self.apply_navigation(id, url, html)
    }

    fn apply_navigation(
        &mut self,
        id: TabId,
        url: &str,
        html: Option<&str>,
    ) -> Result<(), EngineError> {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return Ok(());
        };
        match self.engine.navigate(view, url, html) {
            Ok(_) => Ok(()),
            Err(error) => {
                self.note_error(&error, "navigate");
                if error.needs_recovery() {
                    self.park_lost(id);
                } else if error.needs_resolve() {
                    self.park(id, Cause::Revoked);
                }
                Ok(())
            }
        }
    }

    // ---- attach / detach / geometry --------------------------------------

    /// Records that the native view is in place and binds the engine surface to it.
    ///
    /// # Errors
    /// Propagates a surface rejection; the caller detaches the native view again.
    pub fn attached(
        &mut self,
        id: TabId,
        width: f32,
        height: f32,
        scale: f64,
    ) -> Result<(), EngineError> {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return Ok(());
        };
        let slot = match self.pane(id) {
            Some(pane) => pane.slot(),
            None => return Ok(()),
        };
        // Reuse of a slot always invalidates first, both for the pane and for the slot's owner.
        let existing = self
            .tabs
            .iter()
            .find(|pane| pane.id == id)
            .and_then(|pane| pane.binding);
        if let Some(binding) = existing {
            self.slots.remove(&binding.slot);
        }
        let prior = self.slots.remove(&slot);
        if let Some((owner, _)) = prior
            && owner != id
            && let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == owner)
        {
            pane.binding = None;
            pane.paint_pending = true;
        }
        // Reattach only when this same view already had a surface; a fresh view needs a first bind.
        let reconnect = self
            .pane(id)
            .is_some_and(|pane| pane.bound_view.is_some() && pane.bound_view == Some(view));
        let surface = if reconnect {
            self.engine
                .reattach_surface(view, f64::from(width), f64::from(height), scale, true)?
        } else {
            self.engine
                .bind_surface(view, f64::from(width), f64::from(height), scale, true)?
        };
        self.next_binding = self.next_binding.saturating_add(1);
        let generation = self.next_binding;
        self.slots.insert(slot, (id, generation));
        // A fresh view needs the subtree that already exists for this document.
        if self.pane(id).is_some_and(|pane| !pane.a11y.is_empty()) {
            self.effects.push(Effect::A11y { tab: id });
        }
        // Content is interactive again: hand the keyboard back unless the field wants it.
        if !self.field_focused && self.active[self.window] == Some(id) {
            self.effects.push(Effect::FocusPage { tab: id });
        }
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.bound_view = Some(view);
            pane.last_surface = Some(surface);
            pane.binding = Some(Binding {
                slot,
                generation,
                surface,
                width,
                height,
                scale,
            });
            pane.paint_pending = true;
            pane.skip_intervals = 2;
        }
        self.dirty = true;
        Ok(())
    }

    /// Suspends the pane's surface and drops its binding; the document stays.
    pub fn detach(&mut self, id: TabId) {
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!("  detach: tab={:?}", id);
        }
        let Some(pane) = self.pane(id) else {
            return;
        };
        if pane.binding.is_none() {
            return;
        }
        let (slot, view) = (pane.slot(), pane.view);
        self.invalidate_binding_by_id(id);
        self.slots.remove(&slot);
        if let Some(view) = view
            && let Err(error) = self.engine.suspend_surface(view)
        {
            self.note_error(&error, "suspend");
        }
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.binding = None;
        }
        self.effects.push(Effect::Detach { tab: id });
        self.dirty = true;
    }

    /// Reports new geometry for a pane's surface.
    pub fn resized(&mut self, id: TabId, width: f32, height: f32, scale: f64) {
        let Some(pane) = self.pane(id) else {
            return;
        };
        let (Some(binding), Some(view)) = (pane.binding, pane.view) else {
            return;
        };
        if (binding.width - width).abs() < 0.5
            && (binding.height - height).abs() < 0.5
            && (binding.scale - scale).abs() < 0.001
        {
            return;
        }
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!(
                "  resize: {width}x{height} old {}x{} surface {:?}",
                binding.width,
                binding.height,
                binding.surface.raw()
            );
        }
        match self
            .engine
            .resize_surface(view, f64::from(width), f64::from(height), scale, true)
        {
            Ok(surface) => {
                self.next_binding = self.next_binding.saturating_add(1);
                let generation = self.next_binding;
                let slot = binding.slot;
                self.slots.insert(slot, (id, generation));
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.last_surface = Some(surface);
                    pane.binding = Some(Binding {
                        width,
                        height,
                        scale,
                        surface,
                        generation,
                        slot,
                    });
                    pane.paint_pending = true;
                }
                self.dirty = true;
                if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                    eprintln!("  resize: surface -> {}", surface.raw());
                }
            }
            Err(error) => self.note_error(&error, "resize"),
        }
    }

    /// Points a pane at `slot` and re-attaches there (reuse without a detach).
    ///
    /// Only the headless cross-pane reuse test needs it today; a live run always gets a fresh slot
    /// per pane from Rune.
    #[allow(dead_code)]
    pub fn adopt_slot(&mut self, id: TabId, slot: SlotId) {
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.slot_override = Some(slot);
            pane.binding = None;
        }
        let binding = self.pane(id).and_then(|pane| pane.binding);
        let _ = binding;
        self.effects.push(Effect::Attach { tab: id });
        self.dirty = true;
    }

    /// Whether the pane should have a native view but has none.
    #[must_use]
    pub fn awaiting_attach(&self, id: TabId) -> bool {
        self.active() == Some(id)
            && self
                .pane(id)
                .is_some_and(|pane| pane.view.is_some() && pane.binding.is_none())
    }

    /// Asks for a native attach without changing any other state.
    pub fn request_attach(&mut self, id: TabId) {
        self.effects.push(Effect::Attach { tab: id });
        self.dirty = true;
    }

    /// Records a failed native attach or surface bind for a pane.
    pub fn attach_failed(&mut self, id: TabId, detail: String) {
        self.attach_errors = self.attach_errors.saturating_add(1);
        self.park(id, Cause::Surface(detail));
    }

    /// Simulates an external revoke (a helper closing the view out from under the pane).
    pub fn revoke(&mut self, id: TabId) {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        if let Err(error) = self.engine.destroy_view(view, RevokeReason::Destroyed) {
            self.note_error(&error, "revoke");
        }
    }

    /// Attaches a renderer process as the document owner.
    pub fn attach_renderer(&mut self, id: TabId, pid: u32) -> Result<(), EngineError> {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return Ok(());
        };
        self.engine.attach_renderer(view, pid)
    }

    /// Simulates the renderer `pid` exiting.
    /// Reports a renderer exit and adopts whatever typed health the engine now reports.
    pub fn lose_renderer(&mut self, id: TabId, pid: u32) {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        if let Err(error) = self.engine.report_renderer_loss(view, pid) {
            self.note_error(&error, "loss");
        }
        self.refresh_health(id);
    }

    /// Re-reads the typed health of `id` and parks the pane when the engine says it is lost.
    pub fn refresh_health(&mut self, id: TabId) {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        match self.engine.health(view) {
            Ok(health) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.health = health;
                }
                if health.lost_pid().is_some()
                    && !self.pane(id).is_some_and(|pane| pane.phase.is_recovering())
                {
                    self.park_lost(id);
                }
            }
            Err(error) => {
                if error.needs_resolve() {
                    self.park(id, Cause::Revoked);
                }
            }
        }
    }

    // ---- the frame --------------------------------------------------------

    /// Runs one frame: due page work, then events, then paints.
    pub fn step(&mut self) -> Stepped {
        self.clock = self.clock.saturating_add(16);
        let clock = self.clock;
        self.dirty = false;

        if let Some(id) = self.active() {
            self.run_page_clock(id, clock);
        }
        self.last_field_text.clear();
        for event in self.engine.drain_events() {
            self.apply(&event);
        }
        for id in self.tabs.iter().map(|pane| pane.id).collect::<Vec<_>>() {
            self.paint(id);
        }

        let effects = std::mem::take(&mut self.effects);
        Stepped {
            dirty: self.dirty || !effects.is_empty(),
            effects,
        }
    }

    fn run_page_clock(&mut self, id: TabId, now_ms: i64) {
        let Some(pane) = self.pane(id) else {
            return;
        };
        if !pane.phase.is_live() || !pane.animation || pane.binding.is_none() {
            return;
        }
        // Never queue page work while a frame is still in flight: the next present decides.
        if pane.in_flight.is_some() {
            return;
        }
        let view = pane.view;
        let Some(view) = view else {
            return;
        };
        match self.engine.tick(view, now_ms) {
            Ok(outcome) => {
                if outcome.ran
                    && let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id)
                {
                    // Only a tick that actually executed a callback can change the frame.
                    pane.paint_pending = true;
                    self.dirty = true;
                }
            }
            Err(error) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.animation = false;
                }
                self.note_error(&error, "tick");
            }
        }
    }

    /// Asks the engine for the next frame, paints it and hands it back through the contract.
    ///
    /// Exactly one request is in flight per view; a stale rejection repaints nothing and is only
    /// logged, because the newer request that superseded it owns the surface now.
    fn paint(&mut self, id: TabId) {
        let Some(pane) = self.pane(id) else {
            return;
        };
        if !pane.paint_pending || pane.in_flight.is_some() {
            return;
        }
        if pane.binding.is_none() {
            // Nothing to paint into until the pane is attached again.
            if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                pane.paint_pending = false;
            }
            return;
        }
        // Hold the frame until the next slot in the present budget; the first frame of a new
        // binding or document is presented at once so a change is never delayed by the clock.
        if crate::timing::now_us() < pane.next_present_us && pane.skip_intervals == 0 {
            return;
        }
        let (Some(view), Some(document)) = (pane.view, pane.document) else {
            return;
        };
        self.frame_requests = self.frame_requests.saturating_add(1);
        let request = match self.engine.frame_request(view) {
            Ok(request) => request,
            Err(error) => {
                if error.needs_recovery() {
                    self.park_lost(id);
                } else if !error.is_stale() && !error.is_not_ready() {
                    self.note_error(&error, "frame_request");
                }
                return;
            }
        };
        // The pane paints its own semantic tree into the buffer the engine asked for, reusing the
        // pane's allocation so a frame costs no heap round trip.
        let extent = request.extent;
        let damage = request.damage;
        let mut bytes = match self.tabs.iter_mut().find(|pane| pane.id == id) {
            Some(pane) => std::mem::take(&mut pane.bitmap),
            None => Vec::new(),
        };
        bytes.resize(request.required_len(), 0);
        let render_at = crate::timing::now_us();
        self.render_into(&mut bytes, extent, damage, document, id);
        let submit_at = crate::timing::now_us();
        let outcome = self.engine.present_request(view, &request, &bytes);
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            let done = crate::timing::now_us();
            let render = submit_at.saturating_sub(render_at);
            let submit = done.saturating_sub(submit_at);
            if render + submit > 4_000 {
                eprintln!("  paint cost: render {render} us, submit {submit} us");
            }
        }
        match outcome {
            Ok(Presented::Presented(frame)) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    let _ = frame;
                    pane.in_flight = None;
                    pane.paint_pending = false;
                    pane.frames = pane.frames.saturating_add(1);
                    let now = crate::timing::now_us();
                    if pane.skip_intervals > 0 {
                        pane.skip_intervals -= 1;
                    }
                    if let Some(previous) = pane.last_present_us
                        && pane.skip_intervals == 0
                    {
                        let interval = now.saturating_sub(previous);
                        pane.present_intervals.push(interval);
                        if interval > self.pace_us + self.pace_us / 2 {
                            pane.dropped = pane.dropped.saturating_add(1);
                            if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                                eprintln!(
                                    "  late present: {interval} us (extent {}x{}, a11y {}, effects {})",
                                    extent.width,
                                    extent.height,
                                    pane.a11y.len(),
                                    self.effects.len()
                                );
                            }
                        }
                    }
                    pane.last_present_us = Some(now);
                    // Pace the next tick from this present, so the cadence is the period.
                    pane.next_present_us = now.saturating_add(self.pace_us);
                    pane.last_damage = Some(damage);
                    pane.bitmap = bytes;
                    pane.bitmap_extent = extent;
                    pane.bitmap_damage = Some(damage);
                }
                self.paints = self.paints.saturating_add(1);
                self.applied_damage = self.applied_damage.saturating_add(1);
                // The blit effect carries this frame; the loop can wait for the next display one
                // instead of asking for an immediate round.
                // This frame is the first that can show every input that arrived before it.
                let present_us = crate::timing::now_us();
                for (class, arrival) in std::mem::take(&mut self.latency_pending) {
                    let latency = present_us.saturating_sub(arrival);
                    match class {
                        crate::page_view::InputClass::Pointer
                        | crate::page_view::InputClass::Key => self.input_latency.push(latency),
                    }
                }
                if let Some(arrival) = self.chrome_arrival.take() {
                    self.chrome_latency.push(present_us.saturating_sub(arrival));
                }
                self.effects.push(Effect::Blit { tab: id });
            }
            Ok(Presented::Coalesced) => {
                self.coalesced = self.coalesced.saturating_add(1);
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.paint_pending = false;
                }
            }
            Err(error) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.in_flight = None;
                }
                if error.is_stale() {
                    // Nothing on screen changes: the next request names the live surface.
                    self.stale_paints = self.stale_paints.saturating_add(1);
                    self.trace.push(TraceLine {
                        ts_us: 0,
                        event: "frame.stale",
                        correlation: format!(
                            "v:{}/{}.",
                            view.view_id().raw(),
                            view.generation().raw()
                        ),
                        change: format!("rejected ({}), no repaint", error.label()),
                    });
                    self.dirty = true;
                } else {
                    self.rejected_frames = self.rejected_frames.saturating_add(1);
                    if error.needs_recovery() {
                        self.park_lost(id);
                    } else {
                        self.note_error(&error, "paint");
                    }
                }
            }
        }
        let _ = document;
    }

    /// Paints `id`'s committed semantic tree into `bytes`, clamped to `damage`.
    ///
    /// The engine has no rasterizer, so this is the host's own text layout of the engine's tree:
    /// headings larger, links underlined, buttons boxed, blocks stacked in document order.
    fn render_into(
        &self,
        bytes: &mut [u8],
        extent: PixelExtent,
        damage: DamageRect,
        document: u64,
        id: TabId,
    ) {
        let (width, height) = (extent.width as usize, extent.height as usize);
        if width == 0 || height == 0 {
            return;
        }
        let stride = width * 4;
        let tint = tint_of(document);
        // Clear the damaged region to the page background.
        let x0 = damage.x() as usize;
        let y0 = damage.y() as usize;
        let x1 = (damage.x() + damage.width()) as usize;
        let y1 = (damage.y() + damage.height()) as usize;
        for y in y0..y1.min(height) {
            for x in x0..x1.min(width) {
                let offset = y * stride + x * 4;
                bytes[offset..offset + 4].copy_from_slice(&[tint[0], tint[1], tint[2], 255]);
            }
        }
        let Some(pane) = self.pane(id) else {
            return;
        };
        let scale = pane.binding.map_or(2.0, |binding| binding.scale).max(1.0);
        let mut cursor = (18.0 * scale) as usize;
        for handle in &pane.a11y {
            let size = match handle.role.as_str() {
                "heading" | "h1" | "h2" | "h3" => 7.0,
                "button" | "link" => 5.0,
                _ => 4.0,
            };
            let advance = ((size + 5.0) * scale) as usize;
            if cursor + advance > (height as f64 * 0.8) as usize {
                break;
            }
            let indent = (14.0 + f64::from(handle.depth) * 12.0) * scale;
            let bar = paragraph_colour(&handle.role);
            // A role bar plus one bar per ~34 characters of name: a readable block, not a status.
            fill_rect(
                bytes,
                width,
                height,
                indent as usize,
                cursor,
                (3.0 * scale) as usize,
                advance.saturating_sub(2),
                bar,
            );
            let text = if handle.name.is_empty() {
                handle.role.clone()
            } else {
                handle.name.clone()
            };
            let mut column = indent as usize + (7.0 * scale) as usize;
            let per_line = 34;
            for chunk in text.as_bytes().chunks(per_line) {
                if column >= width.saturating_sub(8) {
                    break;
                }
                let run = chunk.len() * 3;
                fill_rect(
                    bytes,
                    width,
                    height,
                    column,
                    cursor,
                    run,
                    (2.0 * scale).max(2.0) as usize,
                    bar,
                );
                column += run + (4.0 * scale) as usize;
            }
            cursor += advance;
        }
        let _ = pane;
    }

    // ---- events -----------------------------------------------------------

    fn apply(&mut self, event: &Event) {
        let label = event.label();
        let target = self.resolve(&event.correlation);
        let Some(id) = target else {
            // A pre-crash frame, a close, or a view this window no longer owns.
            self.stale_events = self.stale_events.saturating_add(1);
            self.line(event, label, "stale: view generation not held".to_owned());
            return;
        };
        let change = match &event.kind {
            EventKind::Navigation(record) => match &record.step {
                NavigationStep::Started { same_document, .. } => {
                    self.set_phase(
                        id,
                        Phase::Loading {
                            command: record.command,
                        },
                    );
                    if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                        pane.pending = Some(record.command);
                        pane.content.detail.clear();
                    }
                    format!("indicator -> loading (same_document={same_document})")
                }
                NavigationStep::Redirected { hop, .. } => format!("redirect hop {hop}"),
                NavigationStep::Committed {
                    document,
                    url_redacted,
                    empty,
                } => {
                    if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                        pane.document = Some(*document);
                        pane.committed_origin.clone_from(url_redacted);
                        pane.last_url.clone_from(url_redacted);
                        pane.owner_pid = None;
                        pane.animation = crate::pages::animated(url_redacted);
                        pane.sequence = 0;
                        pane.skip_intervals = 2;
                        // A commit is a new document: hit targets are only valid for the document
                        // they came from, so the cache starts empty here.
                        pane.hits.clear();
                        pane.can_back = true;
                        pane.can_forward = false;
                        pane.can_reload = !*empty;
                    }
                    self.refresh_content(id);
                    // One semantic subtree per committed document, built here and nowhere else.
                    self.rebuild_a11y(id);
                    self.find_editable(id);
                    // A committed document's scripts never run on their own (gap in engine.rs).
                    if let Some(view) = self.pane(id).and_then(Pane::view)
                        && let Err(error) = self.engine.run_scripts(view)
                    {
                        self.note_error(&error, "scripts");
                    }
                    let field_change = self.sync_field_after_commit();
                    self.set_phase(id, Phase::Live);
                    self.mark_paint(id);
                    format!("committed origin -> {url_redacted}; {field_change}")
                }
                NavigationStep::SameDocument { url_redacted } => {
                    if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                        pane.committed_origin.clone_from(url_redacted);
                    }
                    self.refresh_content(id);
                    let field_change = self.sync_field_after_commit();
                    format!("same-document origin -> {url_redacted}; {field_change}")
                }
                NavigationStep::FirstPaint { frame } => {
                    format!("first paint (frame {})", frame.raw())
                }
                NavigationStep::Terminal { outcome } => self.terminal(id, outcome),
            },
            EventKind::Frame(FrameEvent::Rejected { reject, .. }) => {
                self.rejected_frames = self.rejected_frames.saturating_add(1);
                format!("frame rejected: {reject}")
            }
            EventKind::Frame(FrameEvent::Presented { id: frame, .. }) => {
                format!("presented frame {}", frame.raw())
            }
            EventKind::View(ViewEvent::Destroyed { reason }) => {
                self.on_destroyed(id, reason.clone())
            }
            EventKind::View(ViewEvent::RendererAttached { pid }) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.owner_pid = Some(*pid);
                }
                format!("renderer {pid} owns the document")
            }
            EventKind::View(ViewEvent::RenderLost { pid }) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.owner_pid = None;
                }
                self.park(id, Cause::RendererLost { pid: *pid });
                format!("view.health -> renderer_lost({pid}); recoverable")
            }
            EventKind::View(ViewEvent::Recovered { pid, surface }) => {
                self.on_recovered(id, *pid, *surface)
            }
            EventKind::View(ViewEvent::RendererDetached { pid }) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.owner_pid = None;
                }
                format!("renderer {pid} released the document")
            }
            EventKind::Page(PageEvent::Evaluated { .. }) => "evaluated".to_owned(),
            _ => String::new(),
        };
        self.line(event, label, change);
    }

    fn terminal(&mut self, id: TabId, outcome: &NavigationOutcome) -> String {
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.pending = None;
        }
        match outcome {
            NavigationOutcome::Painted | NavigationOutcome::CommittedOnly => {
                self.set_phase(id, Phase::Live);
                format!("indicator -> ready ({})", outcome.label())
            }
            NavigationOutcome::CommittedEmpty => {
                self.set_phase(id, Phase::Live);
                "indicator -> ready (committed without a body)".to_owned()
            }
            NavigationOutcome::Failed { label, detail } => {
                if matches!(
                    label.as_str(),
                    "no_back_entry" | "no_forward_entry" | "no_reload_entry"
                ) {
                    // The controls own this outcome: no banner, no phase change, no error line.
                    if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                        match label.as_str() {
                            "no_back_entry" => pane.can_back = false,
                            "no_forward_entry" => pane.can_forward = false,
                            _ => pane.can_reload = false,
                        }
                    }
                    // The traversal never left the current document: back to the settled phase.
                    if self.pane(id).is_some_and(|pane| pane.document.is_some()) {
                        self.set_phase(id, Phase::Live);
                    } else {
                        self.set_phase(id, Phase::Empty);
                    }
                    return format!("{label}: control disabled, no error");
                }
                self.park(
                    id,
                    Cause::Navigation {
                        label: label.clone(),
                        detail: detail.clone(),
                    },
                );
                "indicator -> recovering; field restored to committed origin".to_owned()
            }
            NavigationOutcome::RendererLost { pid } => {
                self.park(id, Cause::RendererLost { pid: *pid });
                "indicator -> recovering (renderer lost)".to_owned()
            }
            NavigationOutcome::Closed => {
                let live = self
                    .pane(id)
                    .and_then(Pane::view)
                    .is_some_and(|view| self.engine.is_live(view));
                if live {
                    self.park(
                        id,
                        Cause::Navigation {
                            label: "closed".to_owned(),
                            detail: "the navigation was refused (unusable URL)".to_owned(),
                        },
                    );
                    "indicator -> recovering; field restored to committed origin".to_owned()
                } else {
                    self.park(id, Cause::Revoked);
                    "indicator -> recovering (view gone)".to_owned()
                }
            }
            NavigationOutcome::Cancelled { reason } => {
                if self.pane(id).is_some_and(|pane| pane.document.is_some()) {
                    self.set_phase(id, Phase::Live);
                } else {
                    self.set_phase(id, Phase::Empty);
                }
                format!(
                    "indicator -> {} (cancelled: {})",
                    self.phase_label(id),
                    reason.label()
                )
            }
            NavigationOutcome::Superseded => "superseded".to_owned(),
        }
    }

    fn on_destroyed(&mut self, id: TabId, reason: RevokeReason) -> String {
        let slot = self.pane(id).map(Pane::slot);
        if let Some(slot) = slot {
            self.slots.remove(&slot);
        }
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.view = None;
            pane.binding = None;
            pane.document = None;
            pane.owner_pid = None;
        }
        self.refresh_content(id);
        self.effects.push(Effect::Detach { tab: id });
        if matches!(reason, RevokeReason::Closed | RevokeReason::Destroyed) {
            self.park(id, Cause::Revoked);
            format!("view destroyed ({}); retry offered", reason.label())
        } else {
            format!("view destroyed ({}); already recovering", reason.label())
        }
    }

    fn resolve(&self, correlation: &Correlation) -> Option<TabId> {
        let view = correlation.view;
        self.tabs
            .iter()
            .find(|pane| {
                pane.view_generation == view.generation
                    && pane
                        .view
                        .is_some_and(|handle| handle.view_id().raw() == view.view)
            })
            .map(|pane| pane.id)
    }

    fn set_phase(&mut self, id: TabId, phase: Phase) {
        let label = phase.label().to_owned();
        let detail = match &phase {
            Phase::Recovering(cause) => cause.detail(),
            _ => String::new(),
        };
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.content.phase = label;
            pane.content.detail = detail;
            pane.phase = phase;
            pane.paint_pending = true;
        }
        self.refresh_content(id);
        self.dirty = true;
    }

    fn phase_label(&self, id: TabId) -> String {
        self.pane(id)
            .map_or_else(String::new, |pane| pane.phase.label().to_owned())
    }

    /// Parks a pane for a typed loss, keeping the pid when the health still knows it.
    fn park_lost(&mut self, id: TabId) {
        let pid = self
            .pane(id)
            .and_then(Pane::view)
            .and_then(|view| self.engine.health(view).ok())
            .and_then(ViewHealth::lost_pid);
        match pid {
            Some(pid) => self.park(id, Cause::RendererLost { pid }),
            None => self.park(id, Cause::Lost),
        }
    }

    fn park(&mut self, id: TabId, cause: Cause) {
        self.set_phase(id, Phase::Recovering(cause));
        // A failure always puts the committed origin back in the field, focused or not: the typed
        // text did not become the origin, so it must not keep looking as if it might.
        self.force_field_to_committed(id);
    }

    fn force_field_to_committed(&mut self, id: TabId) {
        let origin = self
            .pane(id)
            .map_or_else(String::new, |pane| pane.committed_origin.clone());
        self.field_rewrite = true;
        self.field_force = Some(origin);
        self.dirty = true;
    }

    /// Rebuilds the painted content from pane state (events only, never typed text).
    fn refresh_content(&mut self, id: TabId) {
        let previous = self.pane(id).map(|pane| pane.content.clone());
        let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) else {
            return;
        };
        pane.content.origin.clone_from(&pane.committed_origin);
        pane.content.phase = pane.phase.label().to_owned();
        pane.content.generation = pane.view_generation;
        pane.content.document = pane.document.unwrap_or_default();
        pane.content.frames = pane.frames;
        pane.content.damage = pane.last_damage.map_or_else(String::new, |damage| {
            format!(
                "dmg {}x{}+{}+{}",
                damage.width(),
                damage.height(),
                damage.x(),
                damage.y()
            )
        });
        pane.content.detail = match &pane.phase {
            Phase::Recovering(cause) => cause.detail(),
            _ => String::new(),
        };
        if previous.is_some_and(|previous| previous.differs(&pane.content)) {
            // The strip changed without a new frame: repaint the view, no engine round trip.
            self.effects.push(Effect::Paint { tab: id });
        }
    }

    /// Rebuilds the pane's cached accessibility subtree from the engine.
    fn rebuild_a11y(&mut self, id: TabId) {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        match self.engine.accessible_handles(view) {
            Ok(handles) => {
                let count = handles.len();
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.a11y = handles;
                    pane.hits.clear();
                }
                self.effects.push(Effect::A11y { tab: id });
                self.trace.push(TraceLine {
                    ts_us: 0,
                    event: "host.a11y",
                    correlation: format!("v:{}/{}.", view.view_id().raw(), view.generation().raw()),
                    change: format!("accessibility subtree rebuilt once: {count} handles"),
                });
                self.dirty = true;
            }
            Err(error) => self.note_error(&error, "a11y"),
        }
    }

    /// Adopts a completed recovery reported by the engine.
    fn on_recovered(&mut self, id: TabId, pid: u32, surface: SurfaceGeneration) -> String {
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.health = ViewHealth::Live;
            pane.owner_pid = Some(pid);
            pane.bound_view = pane.view;
            pane.last_surface = Some(surface);
            pane.a11y.clear();
            pane.hits.clear();
            pane.in_flight = None;
            pane.paint_pending = true;
        }
        self.refresh_content(id);
        self.effects.push(Effect::A11y { tab: id });
        if self.pane(id).is_some_and(|pane| pane.phase.is_recovering()) {
            self.set_phase(
                id,
                Phase::Loading {
                    command: CommandId::new(0),
                },
            );
        }
        format!(
            "view.recovered (pid {pid}, surface {}); caches cleared",
            surface.raw()
        )
    }

    /// Looks up the page's editable node so composition has a target.
    fn find_editable(&mut self, id: TabId) {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        let target = self
            .engine
            .find_target(view, "q")
            .ok()
            .flatten()
            .or_else(|| self.engine.find_target(view, "input").ok().flatten());
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.ime_target = target;
        }
    }

    /// Starts a composition on the active pane's editable, if it has one.
    pub fn ime_start(&mut self) {
        let Some(id) = self.active() else {
            return;
        };
        let (Some(view), Some(target)) = (
            self.pane(id).and_then(Pane::view),
            self.pane(id).and_then(Pane::ime_target),
        ) else {
            return;
        };
        let _ = self.engine.dispatch_input(
            view,
            ae_embed::host::InputEvent::Focus {
                target: Some(target),
            },
        );
        match self
            .engine
            .dispatch_input(view, ae_embed::host::InputEvent::ImeStart)
        {
            Ok(_) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.marked = Some(String::new());
                    pane.paint_pending = true;
                }
                self.dirty = true;
            }
            Err(error) => self.note_error(&error, "ime_start"),
        }
    }

    /// Updates the marked text.
    pub fn ime_update(&mut self, text: &str) {
        let Some(id) = self.active() else {
            return;
        };
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        match self.engine.dispatch_input(
            view,
            ae_embed::host::InputEvent::ImeUpdate {
                text: text.to_owned(),
            },
        ) {
            Ok(_) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.marked = Some(text.to_owned());
                    pane.paint_pending = true;
                }
                self.dirty = true;
            }
            Err(error) => self.note_error(&error, "ime_update"),
        }
    }

    /// Commits the composition; the marked text becomes document text.
    pub fn ime_commit(&mut self) {
        let Some(id) = self.active() else {
            return;
        };
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        match self
            .engine
            .dispatch_input(view, ae_embed::host::InputEvent::ImeCommit)
        {
            Ok(_) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.marked = None;
                    pane.paint_pending = true;
                }
                self.dirty = true;
            }
            Err(error) => self.note_error(&error, "ime_commit"),
        }
    }

    /// Cancels the composition, discarding marked text.
    pub fn ime_cancel(&mut self) {
        let Some(id) = self.active() else {
            return;
        };
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return;
        };
        match self
            .engine
            .dispatch_input(view, ae_embed::host::InputEvent::ImeCancel)
        {
            Ok(_) => {
                if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
                    pane.marked = None;
                    pane.paint_pending = true;
                }
                self.dirty = true;
            }
            Err(error) => self.note_error(&error, "ime_cancel"),
        }
    }

    fn focus_field_if_typing(&mut self) {
        let _ = self.field_focused;
    }

    fn mark_paint(&mut self, id: TabId) {
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.paint_pending = true;
        }
        self.dirty = true;
    }

    /// Rewrites the field from the active pane unless the user is typing in it.
    fn sync_field_to_active(&mut self) {
        if self.field_focused {
            return;
        }
        let text = self
            .active_pane()
            .map_or_else(String::new, |pane| pane.committed_origin.clone());
        if !text.is_empty() {
            self.field_rewrite = true;
            self.dirty = true;
        }
    }

    fn sync_field_after_commit(&mut self) -> String {
        if self.field_focused {
            "field keeps typed text (focused)".to_owned()
        } else {
            self.sync_field_to_active();
            "field follows committed origin".to_owned()
        }
    }

    fn invalidate_binding_by_id(&mut self, id: TabId) {
        let slot = self.pane(id).and_then(|pane| pane.binding).map(|b| b.slot);
        if let Some(slot) = slot {
            self.slots.remove(&slot);
        }
    }

    fn line(&mut self, event: &Event, label: &'static str, change: String) {
        self.trace.push(TraceLine {
            ts_us: event.ts_us,
            event: label,
            correlation: event.correlation.to_string(),
            change,
        });
        self.dirty = true;
    }

    fn note_error(&mut self, error: &EngineError, what: &str) {
        self.errors = self.errors.saturating_add(1);
        self.trace.push(TraceLine {
            ts_us: 0,
            event: "host.error",
            correlation: what.to_owned(),
            change: format!("{}: {error}", error.label()),
        });
        self.dirty = true;
    }

    /// Evaluates `source` in a pane and returns the value.
    ///
    /// # Errors
    /// Propagates an evaluation rejection.
    pub fn probe(&mut self, id: TabId, source: &str) -> Result<String, EngineError> {
        let Some(view) = self.pane(id).and_then(Pane::view) else {
            return Ok(String::new());
        };
        self.engine.probe(view, source)
    }

    /// Whether a page animation is running on the pane (drives idle evidence).
    pub fn animation_running(&self, id: TabId) -> bool {
        let Some(pane) = self.pane(id) else {
            return false;
        };
        pane.animation
    }

    /// Marks the pane's page as animated for the frame clock.
    pub fn set_animation(&mut self, id: TabId, running: bool) {
        if let Some(pane) = self.tabs.iter_mut().find(|pane| pane.id == id) {
            pane.animation = running;
        }
    }

    /// Next frame request for a view, for tests and probes.
    ///
    /// # Errors
    /// Propagates a frame rejection.
    pub fn frame_request_for(
        &mut self,
        view: ViewHandle,
    ) -> Result<ae_embed::host::FrameRequest, EngineError> {
        self.engine.frame_request(view)
    }

    /// Health of a handle, for probes.
    #[must_use]
    pub fn health_of(&self, view: ViewHandle) -> Option<ViewHealth> {
        self.engine.health(view).ok()
    }

    /// Frames in flight on a pane, straight from the host.
    #[must_use]
    pub fn frames_in_flight(&self, id: TabId) -> usize {
        self.pane(id)
            .and_then(Pane::view)
            .and_then(|view| self.engine.frames_in_flight(view).ok())
            .unwrap_or(0)
    }

    /// Submits one frame against an explicit handle, for stale-frame evidence.
    ///
    /// # Errors
    /// Propagates the engine's rejection.
    pub fn frame_probe(
        &mut self,
        view: ViewHandle,
        document: u64,
        surface: SurfaceGeneration,
        sequence: u64,
        width: u32,
        height: u32,
    ) -> Result<Presented, EngineError> {
        let bytes = vec![0_u8; width as usize * 4 * height as usize];
        let outcome = self
            .engine
            .present(view, document, surface, sequence, width, height, &bytes);
        if outcome.as_ref().is_err_and(EngineError::is_stale) {
            self.stale_paints = self.stale_paints.saturating_add(1);
            self.trace.push(TraceLine {
                ts_us: 0,
                event: "frame.stale",
                correlation: format!("v:{}/{}.", view.view_id().raw(), view.generation().raw()),
                change: "probe rejected as stale, no repaint".to_owned(),
            });
        }
        outcome
    }

    /// Committed URL straight from the host.
    #[must_use]
    pub fn committed_url(&self, view: ViewHandle) -> Option<String> {
        self.engine.url(view).ok().map(str::to_owned)
    }

    /// Accessible names of the committed document.
    #[must_use]
    pub fn accessible(&self, view: ViewHandle) -> Vec<String> {
        self.engine.accessible_names(view).unwrap_or_default()
    }

    /// Committed document identity straight from the host.
    #[must_use]
    pub fn committed(&self, view: ViewHandle) -> Option<u64> {
        self.engine.committed_document(view).ok().flatten()
    }

    /// Commits seen in the trace, across every pane and generation.
    #[must_use]
    pub fn commits_total(&self) -> usize {
        self.trace
            .iter()
            .filter(|line| line.event == "nav.committed")
            .count()
    }

    /// Accessibility rebuilds seen in the trace.
    #[must_use]
    pub fn a11y_builds(&self) -> usize {
        self.trace
            .iter()
            .filter(|line| line.event == "host.a11y")
            .count()
    }

    /// Total frames the engine accepted.
    #[must_use]
    pub fn frames_accepted(&self) -> u64 {
        self.engine.frames_accepted()
    }

    /// Total stale rejections counted by the host.
    #[must_use]
    pub fn stale_rejections(&self) -> u64 {
        self.engine.stale_rejections()
    }

    /// Native attach or bind failures reported to the model.
    #[must_use]
    pub fn attach_errors(&self) -> u64 {
        self.attach_errors
    }

    /// Whole-tree CPU counters, for the summary line.
    #[must_use]
    pub fn host_errors(&self) -> u64 {
        self.engine.errors()
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}

impl Pane {
    fn phase_is_recovering(&self) -> bool {
        self.phase.is_recovering()
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Back,
    Forward,
    Reload,
}

impl Step {
    const fn label(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Reload => "reload",
        }
    }
}

/// Stable colour per document, so two panes are tellable apart on screen.
fn tint_of(document: u64) -> [u8; 4] {
    let mut hash = document.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hash ^= hash >> 29;
    let r = 24 + (hash & 0x3f) as u8;
    let g = 28 + ((hash >> 8) & 0x3f) as u8;
    let b = 44 + ((hash >> 16) & 0x7f) as u8;
    [r, g, b, 255]
}

/// Role colour for a painted block.
fn paragraph_colour(role: &str) -> [u8; 4] {
    match role {
        "heading" | "h1" | "h2" | "h3" => [236, 240, 248, 255],
        "button" => [90, 160, 250, 255],
        "link" => [120, 200, 255, 255],
        "text" | "paragraph" | "statictext" => [176, 190, 208, 255],
        _ => [150, 160, 176, 255],
    }
}

/// Fills one device-pixel rectangle, clipped to `width`×`height`.
#[allow(clippy::too_many_arguments)]
fn fill_rect(
    bytes: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    colour: [u8; 4],
) {
    let stride = width * 4;
    for row in y..(y + h).min(height) {
        for col in x..(x + w).min(width) {
            let offset = row * stride + col * 4;
            bytes[offset..offset + 4].copy_from_slice(&colour);
        }
    }
}
