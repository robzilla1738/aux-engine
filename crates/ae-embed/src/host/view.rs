//! Per-view state and the operations behind it.
//!
//! Everything here is owner-thread affine: the [`Embed`] session holds `Rc`
//! realms, so a view moves between threads only by moving the whole
//! [`Host`](super::Host).
//!
//! Spec: Aux Engine SPEC §21; Moonshot 03 contract table.

use std::collections::{BTreeMap, BTreeSet};

use ae_dom::{CodeUnitRange, CompositionSession, EditSession};

use super::EventBus;
use super::delegate::{
    CrashReport, DownloadDecision, DownloadRequest, HostDelegate, NavigateRequest,
    NavigationDecision, NavigationGeneration, PromptDecision, PromptRequest,
};
use super::diag::{Clock, Diagnostics, OutcomeClass};
use super::error::{FrameReject, HostError, InputReject, SurfaceReject};
use super::event::{
    Correlation, DownloadEvent, Event, EventKind, FrameEvent, InputRecord, MAX_VALUE_CHARS,
    NavigationOutcome, NavigationRecord, NavigationStep, PageEvent, PromptEvent, SurfaceEvent,
    ViewEvent,
};
use ae_a11y::AccessibleNode;

use super::frames::{
    DamageRect, FrameDesc, FrameLife, FrameRequest, FrameTable, PixelFormat, SubmitOutcome,
};
use super::ids::{
    CommandId, FrameId, LayoutId, NavigationId, PresentationId, SurfaceGeneration, ViewGeneration,
    ViewHandle,
};
use super::input::{
    AccessibleHandle, GestureContext, HitTarget, InputEvent, InputReport, InputSource, Modifiers,
    PromptOutcome as PromptResult, RevokeReason, ShortcutAction,
};
use super::surface::{SurfaceDescriptor, SurfaceTable};
use crate::Embed;

/// Result of starting a navigation.
pub(super) enum NavResult {
    /// Committed; the command settles at first paint.
    Committed {
        /// New document identity.
        document: u64,
        /// No document body was installed, so the previous DOM is still live.
        empty: bool,
    },
    /// Already ended; settle with this outcome now.
    Settled(NavigationOutcome),
}

/// The navigation a view is currently painting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ActiveNavigation {
    /// Command to settle at first paint.
    pub(super) command: CommandId,
    /// Navigation generation.
    pub(super) navigation: NavigationId,
    /// The commit installed no document body.
    pub(super) empty: bool,
}

/// A history operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Traversal {
    /// One entry backwards.
    Back,
    /// One entry forwards.
    Forward,
    /// Re-load the current entry.
    Reload,
}

impl Traversal {
    /// History delta this operation applies.
    #[must_use]
    pub const fn delta(self) -> isize {
        match self {
            Self::Back => -1,
            Self::Forward => 1,
            Self::Reload => 0,
        }
    }

    /// Typed rejection used when the operation has no target.
    #[must_use]
    pub const fn exhausted(self) -> HostError {
        match self {
            Self::Back => HostError::NoBackEntry,
            Self::Forward => HostError::NoForwardEntry,
            Self::Reload => HostError::NoReloadEntry,
        }
    }

    /// Label for the failure terminal.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Back => "no_back_entry",
            Self::Forward => "no_forward_entry",
            Self::Reload => "no_reload_entry",
        }
    }
}

/// Health of a view's document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewHealth {
    /// Nothing is lost; the view accepts work.
    Live,
    /// The owning renderer exited. The view is recoverable, not usable.
    RendererLost(LossState),
}

/// Details of a renderer exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LossState {
    /// Renderer process that exited.
    pub pid: u32,
    /// Host-monotonic microseconds at the loss.
    pub since_us: u64,
    /// Navigation generation that was live at the loss.
    pub navigation_generation: u64,
}

impl ViewHealth {
    /// Whether the view is usable without recovery.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }

    /// Renderer that exited, when lost.
    #[must_use]
    pub const fn lost_pid(self) -> Option<u32> {
        match self {
            Self::Live => None,
            Self::RendererLost(state) => Some(state.pid),
        }
    }
}

/// Who may mutate the live document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentOwner {
    /// Nobody has committed a document yet.
    Empty,
    /// The host process owns it: in-process evaluation is legal.
    Host,
    /// A renderer process owns it: host-side mutation is refused.
    Renderer(u32),
}

impl DocumentOwner {
    /// Label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Host => "host",
            Self::Renderer(_) => "renderer",
        }
    }
}

/// One live view.
pub(super) struct ViewState {
    pub(super) id: super::ids::ViewId,
    pub(super) partition: super::ids::PartitionId,
    pub(super) scope: super::ids::StorageScope,
    pub(super) partition_generation: super::ids::PartitionGeneration,
    pub(super) generation: ViewGeneration,
    pub(super) embed: Embed,
    pub(super) coordinator: super::super::navigation::NavigationCoordinator,
    pub(super) surface: SurfaceTable,
    pub(super) frames: FrameTable,
    pub(super) owner: DocumentOwner,
    pub(super) health: ViewHealth,
    pub(super) last_surface_reject: Option<SurfaceReject>,
    pub(super) delegate: Option<Box<dyn HostDelegate>>,
    pub(super) composition: CompositionSession,
    pub(super) focus: Option<HitTarget>,
    pub(super) capture: bool,
    pub(super) input: ae_runtime::input::InputDispatcher,
    /// Node the button went down on; the release is delivered to it.
    pub(super) pressed: Option<HitTarget>,
    pub(super) shortcuts: BTreeMap<String, ShortcutAction>,
    pub(super) pending: BTreeSet<CommandId>,
    pub(super) active_navigation: Option<ActiveNavigation>,
    pub(super) site: String,
    pub(super) url: String,
    pub(super) history_html: BTreeMap<usize, String>,
}

impl std::fmt::Debug for ViewState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ViewState")
            .field("partition", &self.partition)
            .field("generation", &self.generation)
            .field("owner", &self.owner)
            .field("surface", &self.surface.state())
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl ViewState {
    /// Builds a view over a fresh [`Embed`] realm.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        id: super::ids::ViewId,
        scope: super::ids::StorageScope,
        partition: super::ids::PartitionId,
        partition_generation: super::ids::PartitionGeneration,
        generation: ViewGeneration,
        embed: Embed,
        coordinator: super::super::navigation::NavigationCoordinator,
        frame_limit: u8,
    ) -> Self {
        Self {
            id,
            scope,
            partition,
            partition_generation,
            generation,
            embed,
            coordinator,
            surface: SurfaceTable::new(),
            frames: FrameTable::new(frame_limit),
            owner: DocumentOwner::Empty,
            health: ViewHealth::Live,
            last_surface_reject: None,
            delegate: None,
            composition: CompositionSession::default(),
            focus: None,
            capture: false,
            input: ae_runtime::input::InputDispatcher::new(),
            pressed: None,
            shortcuts: default_shortcuts(),
            pending: BTreeSet::new(),
            active_navigation: None,
            site: String::new(),
            url: String::new(),
            history_html: BTreeMap::new(),
        }
    }

    /// Handle naming this view.
    pub(super) fn handle(&self, _view: super::ids::ViewId) -> ViewHandle {
        ViewHandle::new(
            super::ids::PartitionHandle::new(self.partition, self.partition_generation, self.scope),
            self.id,
            self.generation,
        )
    }

    /// Committed document, if any.
    pub(super) fn committed(&self) -> Option<u64> {
        self.coordinator.committed_document_id()
    }

    /// Correlation carrying this view's document and a command.
    fn correlation(&self, command: Option<CommandId>) -> Correlation {
        let base = Correlation::of_view(self.handle(super::ids::ViewId::new(0)));
        let base = match self.committed() {
            Some(document) => base.with_document(document),
            None => base,
        };
        match command {
            Some(command) => base.with_command(command),
            None => base,
        }
    }

    fn emit(&self, bus: &mut EventBus, ts_us: u64, kind: EventKind, diag: &mut Diagnostics) {
        bus.push(
            Event {
                serial: 0,
                correlation: self.correlation(None),
                ts_us,
                kind,
                site: self.site.clone(),
            },
            diag,
        );
    }

    /// Emits a capture claim or release.
    pub(super) fn emit_capture(
        &self,
        claimed: bool,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        ts_us: u64,
    ) {
        let kind = if claimed {
            EventKind::Input(InputRecord::CaptureClaimed)
        } else {
            EventKind::Input(InputRecord::CaptureReleased)
        };
        self.emit(bus, ts_us, kind, diag);
    }

    fn emit_for(
        &self,
        bus: &mut EventBus,
        ts_us: u64,
        command: CommandId,
        kind: EventKind,
        diag: &mut Diagnostics,
    ) {
        bus.push(
            Event {
                serial: 0,
                correlation: self.correlation(Some(command)),
                ts_us,
                kind,
                site: self.site.clone(),
            },
            diag,
        );
    }

    /// Renderer that exited, when the view is lost.
    pub(super) fn lost(&self) -> Option<u32> {
        self.health.lost_pid()
    }

    pub(super) fn lost_error(&self) -> Option<HostError> {
        self.lost().map(|pid| HostError::RendererLost { pid })
    }

    /// Records a rejected surface request and turns it into an error.
    fn surface_failed(&mut self, reject: SurfaceReject, diag: &mut Diagnostics) -> HostError {
        diag.bump(OutcomeClass::Error);
        self.last_surface_reject = Some(reject.clone());
        HostError::Surface(reject)
    }

    /// Surface state as the frame validator wants it.
    pub(super) fn binding_triplet(
        &self,
    ) -> Option<(
        SurfaceGeneration,
        SurfaceDescriptor,
        super::surface::SurfaceState,
    )> {
        self.surface
            .descriptor()
            .map(|descriptor| (self.surface.generation(), *descriptor, self.surface.state()))
    }

    /// Binds a surface.
    ///
    /// # Errors
    /// Surface rejections or [`HostError::Engine`] for a stale handle.
    pub(super) fn bind_surface(
        &mut self,
        descriptor: SurfaceDescriptor,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<SurfaceGeneration, HostError> {
        let generation = match self.surface.bind(descriptor) {
            Ok(generation) => {
                self.last_surface_reject = None;
                generation
            }
            Err(reject) => return Err(self.surface_failed(reject, diag)),
        };
        self.frames.reset_sequence();
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::Surface(SurfaceEvent::Bound {
                generation,
                extent: descriptor.pixel_extent,
                scale_milli: scale_milli(descriptor.device_scale),
            }),
            diag,
        );
        Ok(generation)
    }

    /// Resizes the bound surface.
    pub(super) fn resize_surface(
        &mut self,
        descriptor: SurfaceDescriptor,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<SurfaceGeneration, HostError> {
        let generation = match self.surface.resize(descriptor) {
            Ok(generation) => {
                self.last_surface_reject = None;
                generation
            }
            Err(reject) => return Err(self.surface_failed(reject, diag)),
        };
        self.frames.reset_sequence();
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::Surface(SurfaceEvent::Resized {
                generation,
                extent: descriptor.pixel_extent,
            }),
            diag,
        );
        Ok(generation)
    }

    /// Suspends the surface and rejects its in-flight frames.
    pub(super) fn suspend_surface(
        &mut self,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<(), HostError> {
        if let Err(reject) = self.surface.suspend() {
            return Err(self.surface_failed(reject, diag));
        }
        self.last_surface_reject = None;
        let held = self.frames.bytes_in_flight();
        let retired = self.frames.retire_all();
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::Frame(FrameEvent::Retired {
                count: retired,
                reason: RevokeReason::Cancelled("suspend".to_owned()),
                bytes: held,
            }),
            diag,
        );
        self.emit(bus, ts, EventKind::Surface(SurfaceEvent::Suspended), diag);
        Ok(())
    }

    /// Reattaches a suspended surface.
    pub(super) fn reattach_surface(
        &mut self,
        descriptor: SurfaceDescriptor,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<SurfaceGeneration, HostError> {
        let generation = match self.surface.reattach(descriptor) {
            Ok(generation) => {
                self.last_surface_reject = None;
                generation
            }
            Err(reject) => return Err(self.surface_failed(reject, diag)),
        };
        self.frames.reset_sequence();
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::Surface(SurfaceEvent::Reattached {
                generation,
                extent: descriptor.pixel_extent,
            }),
            diag,
        );
        Ok(generation)
    }

    /// Detaches the surface and retires pending frames.
    pub(super) fn detach_surface(
        &mut self,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<(), HostError> {
        if let Err(reject) = self.surface.detach() {
            return Err(self.surface_failed(reject, diag));
        }
        self.last_surface_reject = None;
        let held = self.frames.bytes_in_flight();
        let retired = self.frames.retire_all();
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::Frame(FrameEvent::Retired {
                count: retired,
                reason: RevokeReason::Cancelled("detach".to_owned()),
                bytes: held,
            }),
            diag,
        );
        self.emit(bus, ts, EventKind::Surface(SurfaceEvent::Detached), diag);
        Ok(())
    }

    // ---- navigation -------------------------------------------------------

    /// Starts a navigation. Emits `started` then either `committed` (the caller
    /// settles it at first paint) or a terminal outcome.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document, or
    /// [`HostError::Engine`] when the document cannot be installed.
    #[allow(clippy::too_many_lines)]
    pub(super) fn navigate(
        &mut self,
        command: CommandId,
        request: &NavigateRequest,
        html: Option<&str>,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<NavResult, HostError> {
        if let DocumentOwner::Renderer(pid) = self.owner {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::OwnedByRenderer { pid });
        }
        let same_document = request.same_document || fragment_only(&self.url, &request.url);
        let redacted = super::delegate::redact_url(&request.url);
        let verdict = self.ask_navigate(request);
        let ts = clock.now_us();
        let started = |navigation: NavigationId| NavigationRecord {
            command,
            navigation,
            document: None,
            step: NavigationStep::Started {
                same_document,
                url_redacted: redacted.clone(),
                renderer_pid: renderer_pid(self.owner),
            },
        };
        if verdict == NavigationDecision::Cancel {
            let navigation = NavigationId::new(self.coordinator.navigation_generation());
            self.emit_for(
                bus,
                ts,
                command,
                EventKind::Navigation(started(navigation)),
                diag,
            );
            return Ok(NavResult::Settled(NavigationOutcome::Cancelled {
                reason: RevokeReason::Cancelled("delegate".to_owned()),
            }));
        }
        let Ok(token) = self.coordinator.begin(
            &request.url,
            super::super::navigation::NavigationMethod::Get,
        ) else {
            let navigation = NavigationId::new(self.coordinator.navigation_generation());
            self.emit_for(
                bus,
                ts,
                command,
                EventKind::Navigation(started(navigation)),
                diag,
            );
            return Ok(NavResult::Settled(NavigationOutcome::Closed));
        };
        let navigation = NavigationId::new(token.navigation_generation);
        self.emit_for(
            bus,
            ts,
            command,
            EventKind::Navigation(started(navigation)),
            diag,
        );
        diag.count_navigation();

        let method = super::super::navigation::NavigationMethod::Get;
        if same_document {
            // A fragment or `pushState` change keeps the document and its
            // in-flight frames; only the URL and the history entry move.
            let document = self.committed().unwrap_or_default();
            let _ = self.coordinator.accept_stage(
                token,
                super::super::navigation::NavigationStage::Parsed,
                &request.url,
            );
            self.url.clone_from(&request.url);
            self.site = site_of(&request.url);
            let _ = self.embed.set_url_base(&request.url);
            if let Ok(parsed) = ae_url::Url::parse(&request.url) {
                let _ = self.embed.with_document_mut(|document| {
                    document.set_document_url(parsed);
                    Ok(())
                });
            }
            let ts = clock.now_us();
            self.emit_for(
                bus,
                ts,
                command,
                EventKind::Navigation(NavigationRecord {
                    command,
                    navigation,
                    document: Some(document),
                    step: NavigationStep::SameDocument {
                        url_redacted: redacted,
                    },
                }),
                diag,
            );
            return Ok(NavResult::Settled(NavigationOutcome::CommittedOnly));
        }

        if let Some(html) = html {
            self.embed
                .load_html(html)
                .map_err(|error| HostError::Engine(error.to_string()))?;
            if let Ok(parsed) = ae_url::Url::parse(&request.url) {
                let _ = self.embed.with_document_mut(|document| {
                    document.set_document_url(parsed);
                    Ok(())
                });
            }
            let _ = self.embed.set_url_base(&request.url);
        }
        let empty = html.is_none();
        let Ok(committed) = self.coordinator.commit(token, &request.url, 200, method) else {
            return Ok(NavResult::Settled(NavigationOutcome::Failed {
                label: "commit".to_owned(),
                detail: "commit rejected".to_owned(),
            }));
        };
        self.owner = DocumentOwner::Host;
        self.focus = None;
        self.capture = false;
        self.pressed = None;
        self.input.reset();
        self.frames.retire_all();
        self.frames.reset_sequence();
        self.url.clone_from(&request.url);
        self.site = site_of(&request.url);
        if let Some(html) = html {
            self.history_html
                .insert(committed.history_index, html.to_owned());
        }
        let ts = clock.now_us();
        self.emit_for(
            bus,
            ts,
            command,
            EventKind::Navigation(NavigationRecord {
                command,
                navigation,
                document: Some(committed.document_id),
                step: NavigationStep::Committed {
                    document: committed.document_id,
                    url_redacted: redacted,
                    empty,
                },
            }),
            diag,
        );
        Ok(NavResult::Committed {
            document: committed.document_id,
            empty,
        })
    }

    fn ask_navigate(&mut self, request: &NavigateRequest) -> NavigationDecision {
        let mut delegate = self.delegate.take();
        let verdict = match delegate.as_mut() {
            Some(delegate) => delegate.on_navigate(request),
            None => NavigationDecision::Allow,
        };
        self.delegate = delegate;
        verdict
    }

    /// Evaluates `source` and records the result.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    pub(super) fn evaluate(
        &mut self,
        command: CommandId,
        source: &str,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<(), HostError> {
        if let Some(error) = self.lost_error() {
            diag.bump(OutcomeClass::Error);
            return Err(error);
        }
        if let DocumentOwner::Renderer(pid) = self.owner {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::OwnedByRenderer { pid });
        }
        match self.embed.eval_js(source) {
            Ok(value) => {
                let truncated = value.chars().count() > MAX_VALUE_CHARS;
                let shown: String = if truncated {
                    value.chars().take(MAX_VALUE_CHARS).collect()
                } else {
                    value
                };
                let ts = clock.now_us();
                self.emit_for(
                    bus,
                    ts,
                    command,
                    EventKind::Page(PageEvent::Evaluated {
                        command,
                        value: shown,
                        truncated,
                    }),
                    diag,
                );
                Ok(())
            }
            Err(error) => {
                let text = error.to_string();
                let deadline = text.contains("deadline");
                let ts = clock.now_us();
                if deadline {
                    self.emit_for(
                        bus,
                        ts,
                        command,
                        EventKind::Page(PageEvent::DeadlineExited {
                            command,
                            budget_ms: 8_000,
                        }),
                        diag,
                    );
                    diag.record(
                        ts,
                        self.correlation(Some(command)),
                        &self.site,
                        None,
                        OutcomeClass::DeadlineExit,
                        "evaluate",
                    );
                }
                Err(HostError::Engine(text))
            }
        }
    }

    /// Finds a hit target by accessible name.
    pub(super) fn find_target(&self, name: &str) -> Option<HitTarget> {
        let (nodes, slots) = self.embed.accessibility_tree_with_slots().ok()?;
        let mut stack = nodes;
        while let Some(node) = stack.pop() {
            if node.name == name
                && let Some(slot) = slots.get(&node.id)
            {
                return Some(HitTarget::new(slot.raw_index(), slot.generation()));
            }
            stack.extend(node.children);
        }
        None
    }

    /// Accessible names of the live document.
    pub(super) fn accessible_names(&self) -> Vec<String> {
        self.embed.accessible_names()
    }

    /// Accessible nodes with their live targets, flattened in tree order.
    pub(super) fn accessible_handles(&self) -> Vec<AccessibleHandle> {
        let Ok((nodes, slots)) = self.embed.accessibility_tree_with_slots() else {
            return Vec::new();
        };
        let mut handles = Vec::new();
        let mut stack: Vec<(AccessibleNode, u16)> =
            nodes.into_iter().rev().map(|node| (node, 0)).collect();
        while let Some((node, depth)) = stack.pop() {
            let target = slots
                .get(&node.id)
                .map(|slot| HitTarget::new(slot.raw_index(), slot.generation()));
            if let Some(target) = target {
                handles.push(AccessibleHandle {
                    target,
                    depth,
                    role: format!("{:?}", node.role).to_ascii_lowercase(),
                    name: node.name.clone(),
                    description: node.description.clone(),
                });
            }
            for child in node.children.into_iter().rev() {
                stack.push((child, depth.saturating_add(1)));
            }
        }
        handles
    }

    /// Describes the frame the producer should generate next.
    pub(super) fn frame_request(&mut self) -> Result<FrameRequest, HostError> {
        if let Some(error) = self.lost_error() {
            return Err(error);
        }
        let Some((generation, descriptor, state)) = self.binding_triplet() else {
            return Err(HostError::Frame(FrameReject::SurfaceInactive {
                state: super::surface::SurfaceState::Unbound.label(),
            }));
        };
        if !state.accepts_frames() {
            return Err(HostError::Frame(FrameReject::SurfaceInactive {
                state: state.label(),
            }));
        }
        let Some(document) = self.committed() else {
            return Err(HostError::Frame(FrameReject::StaleDocument {
                document: 0,
                committed: None,
            }));
        };
        let sequence = self.frames.newest_sequence().saturating_add(1);
        Ok(FrameRequest {
            document,
            surface: generation,
            sequence,
            extent: descriptor.pixel_extent,
            format: PixelFormat::Rgba8,
            colour_space: descriptor.colour_space,
            damage: DamageRect::full(descriptor.pixel_extent),
        })
    }

    /// Runs the document's classic, module, and deferred scripts.
    ///
    /// # Errors
    /// [`HostError::Engine`] when the document cannot be inspected.
    pub(super) fn run_scripts(
        &mut self,
        resolve: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<crate::ScriptRunReport, HostError> {
        if let Some(error) = self.lost_error() {
            return Err(error);
        }
        self.embed
            .run_document_scripts(resolve)
            .map_err(|error| HostError::Engine(error.to_string()))
    }

    /// Runs due timers and animation frames at `now_ms`.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    pub(super) fn tick(
        &mut self,
        now_ms: i64,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<bool, HostError> {
        if let Some(error) = self.lost_error() {
            diag.bump(OutcomeClass::Error);
            return Err(error);
        }
        if let DocumentOwner::Renderer(pid) = self.owner {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::OwnedByRenderer { pid });
        }
        let ran = self
            .embed
            .tick(now_ms)
            .map_err(|error| HostError::Engine(error.to_string()))?;
        if let Some(pending) = self.embed.take_pending_navigation() {
            let ts = clock.now_us();
            self.emit(
                bus,
                ts,
                EventKind::Page(PageEvent::LocationRequested {
                    url_redacted: super::delegate::redact_url(&pending.url),
                    replace: pending.replace,
                }),
                diag,
            );
        }
        Ok(ran)
    }

    // ---- frames -----------------------------------------------------------

    /// Validates and accepts `desc`.
    ///
    /// # Errors
    /// [`HostError::Frame`] with the violated rule.
    pub(super) fn submit_frame(
        &mut self,
        desc: &FrameDesc<'_>,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<SubmitOutcome, HostError> {
        let triplet = self.binding_triplet();
        let validated = self
            .frames
            .validate(desc, triplet.as_ref(), self.committed(), self.lost());
        if let Err(reject) = validated {
            let stale = reject.is_stale();
            diag.bump(if stale {
                OutcomeClass::Stale
            } else {
                OutcomeClass::Error
            });
            let ts = clock.now_us();
            diag.record(
                ts,
                self.correlation(None),
                &self.site,
                renderer_pid(self.owner),
                if stale {
                    OutcomeClass::Stale
                } else {
                    OutcomeClass::Error
                },
                &reject.to_string(),
            );
            self.emit(
                bus,
                ts,
                EventKind::Frame(FrameEvent::Rejected {
                    surface: desc.surface_generation(),
                    reject: reject.clone(),
                }),
                diag,
            );
            return Err(HostError::Frame(reject));
        }
        let handle = self.handle(super::ids::ViewId::new(0));
        let outcome = self.frames.push(handle, desc).map_err(|reject| {
            diag.bump(OutcomeClass::Error);
            HostError::Frame(reject)
        })?;
        let ts = clock.now_us();
        match &outcome {
            SubmitOutcome::Accepted(lease) => {
                self.emit(
                    bus,
                    ts,
                    EventKind::Frame(FrameEvent::Accepted {
                        id: lease.frame(),
                        document: desc.document(),
                        damage: desc.damage_rects().len(),
                        bytes: lease.bytes(),
                    }),
                    diag,
                );
            }
            SubmitOutcome::Coalesced { into, damage } => {
                self.emit(
                    bus,
                    ts,
                    EventKind::Frame(FrameEvent::Coalesced {
                        into: *into,
                        damage: *damage,
                    }),
                    diag,
                );
                diag.bump(OutcomeClass::Coalesced);
            }
        }
        Ok(outcome)
    }

    /// Marks `frame` presented and settles the navigation when it is the first
    /// paint of the document.
    ///
    /// # Errors
    /// [`HostError::Frame`] when the frame is unknown or belongs to an older
    /// document or surface generation.
    pub(super) fn present_frame(
        &mut self,
        frame: FrameId,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<(LayoutId, bool), HostError> {
        if let Some(error) = self.lost_error() {
            diag.bump(OutcomeClass::Error);
            return Err(error);
        }
        let Some(record) = self.frames.get(frame) else {
            diag.bump(OutcomeClass::Stale);
            return Err(HostError::Frame(FrameReject::StaleDocument {
                document: 0,
                committed: self.committed(),
            }));
        };
        let document = record.document();
        let surface = record.surface_generation();
        if self.committed() != Some(document) {
            diag.bump(OutcomeClass::Stale);
            return Err(HostError::Frame(FrameReject::StaleDocument {
                document,
                committed: self.committed(),
            }));
        }
        if self.surface.generation() != surface {
            diag.bump(OutcomeClass::Stale);
            return Err(HostError::Frame(FrameReject::StaleSurface {
                used: surface,
                live: Some(self.surface.generation()),
            }));
        }
        let life = self.frames.presented(frame);
        if life == Some(FrameLife::InFlight) || life == Some(FrameLife::Presented) {
            let presentation =
                PresentationId::new(diag.counters().presented.saturating_add(1).max(frame.raw()));
            let ts = clock.now_us();
            let correlation = self
                .correlation(None)
                .with_document(document)
                .with_frame(frame)
                .with_presentation(presentation);
            bus.push(
                Event {
                    serial: 0,
                    correlation,
                    ts_us: ts,
                    kind: EventKind::Frame(FrameEvent::Presented {
                        id: frame,
                        presentation,
                    }),
                    site: self.site.clone(),
                },
                diag,
            );
            if !self.coordinator.has_first_visible_paint()
                && self
                    .coordinator
                    .record_first_visible_paint(document, frame.raw())
                    .is_ok()
            {
                let generation = self.coordinator.navigation_generation();
                self.emit_for(
                    bus,
                    ts,
                    CommandId::new(generation),
                    EventKind::Navigation(NavigationRecord {
                        command: CommandId::new(generation),
                        navigation: NavigationId::new(generation),
                        document: Some(document),
                        step: NavigationStep::FirstPaint { frame },
                    }),
                    diag,
                );
            }
            let first = self.coordinator.has_first_visible_paint();
            diag.count_presented();
            return Ok((LayoutId::new(frame.raw()), first));
        }
        Ok((
            LayoutId::new(frame.raw()),
            self.coordinator.has_first_visible_paint(),
        ))
    }

    // ---- input ------------------------------------------------------------

    /// Applies one input event.
    ///
    /// # Errors
    /// [`HostError::Input`] when the event cannot be trusted or applied.
    #[allow(clippy::too_many_lines)]
    pub(super) fn dispatch_input(
        &mut self,
        event: InputEvent,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<InputReport, HostError> {
        if let Some(error) = self.lost_error() {
            diag.bump(OutcomeClass::Error);
            return Err(error);
        }
        let mut report = InputReport::idle();
        report.capture_held = self.capture;
        match event {
            InputEvent::PointerDown {
                target,
                x,
                y,
                button,
            } => {
                let Some(target) = target else {
                    diag.bump(OutcomeClass::Error);
                    return Err(HostError::Input(InputReject::NoTarget));
                };
                if !self.surface_visible() {
                    diag.bump(OutcomeClass::Error);
                    return Err(HostError::Input(InputReject::SurfaceHidden));
                }
                let doc_ref = self
                    .embed
                    .document_ref()
                    .ok_or_else(|| HostError::Engine("view has no live document".to_owned()))?;
                let ev = ae_runtime::input::NativePointerEvent {
                    pointer_id: 1,
                    pointer_type: ae_runtime::input::NativePointerType::Mouse,
                    action: ae_runtime::input::NativePointerAction::Down,
                    button: i32::from(button.dom_button()),
                    buttons: ae_runtime::input::buttons_for(button.dom_button()),
                    click_count: 1,
                    modifiers: ae_runtime::input::InputModifiers::default(),
                    is_primary: true,
                    sample: ae_runtime::input::PointerSample {
                        x: f64::from(x),
                        y: f64::from(y),
                        pressure: 0.5,
                        ..ae_runtime::input::PointerSample::default()
                    },
                    coalesced: Vec::new(),
                    predicted: Vec::new(),
                };
                self.pressed = Some(target);
                let mut sink = self.embed.input_sink();
                let outcome = self
                    .input
                    .dispatch_pointer(&mut sink, &doc_ref, Some(target.to_slot()), &ev)
                    .map_err(HostError::Engine)?;
                report.prevented = !outcome.allowed;
                if outcome.allowed {
                    self.focus_target(target)?;
                }
            }
            InputEvent::PointerMove { x, y } => {
                if let Some(doc_ref) = self.embed.document_ref() {
                    let ev = ae_runtime::input::NativePointerEvent {
                        pointer_id: 1,
                        pointer_type: ae_runtime::input::NativePointerType::Mouse,
                        action: ae_runtime::input::NativePointerAction::Move,
                        button: -1,
                        buttons: u16::from(self.capture),
                        click_count: 0,
                        modifiers: ae_runtime::input::InputModifiers::default(),
                        is_primary: true,
                        sample: ae_runtime::input::PointerSample {
                            x: f64::from(x),
                            y: f64::from(y),
                            ..ae_runtime::input::PointerSample::default()
                        },
                        coalesced: Vec::new(),
                        predicted: Vec::new(),
                    };
                    let mut sink = self.embed.input_sink();
                    let _ = self.input.dispatch_pointer(&mut sink, &doc_ref, None, &ev);
                }
            }
            InputEvent::PointerUp { x, y, button } => {
                let Some(target) = self.pressed.take().or(self.focus) else {
                    diag.bump(OutcomeClass::Error);
                    return Err(HostError::Input(InputReject::NoTarget));
                };
                let doc_ref = self
                    .embed
                    .document_ref()
                    .ok_or_else(|| HostError::Engine("view has no live document".to_owned()))?;
                let ev = ae_runtime::input::NativePointerEvent {
                    pointer_id: 1,
                    pointer_type: ae_runtime::input::NativePointerType::Mouse,
                    action: ae_runtime::input::NativePointerAction::Up,
                    button: i32::from(button.dom_button()),
                    buttons: 0,
                    click_count: u8::from(button == super::input::PointerButton::Primary),
                    modifiers: ae_runtime::input::InputModifiers::default(),
                    is_primary: true,
                    sample: ae_runtime::input::PointerSample {
                        x: f64::from(x),
                        y: f64::from(y),
                        ..ae_runtime::input::PointerSample::default()
                    },
                    coalesced: Vec::new(),
                    predicted: Vec::new(),
                };
                let mut sink = self.embed.input_sink();
                let outcome = self
                    .input
                    .dispatch_pointer(&mut sink, &doc_ref, Some(target.to_slot()), &ev)
                    .map_err(HostError::Engine)?;
                report.prevented = !outcome.allowed;
            }
            InputEvent::PointerCancel => {
                if let Some(doc_ref) = self.embed.document_ref() {
                    let ev = ae_runtime::input::NativePointerEvent {
                        pointer_id: 1,
                        pointer_type: ae_runtime::input::NativePointerType::Mouse,
                        action: ae_runtime::input::NativePointerAction::Cancel,
                        button: -1,
                        buttons: 0,
                        click_count: 0,
                        modifiers: ae_runtime::input::InputModifiers::default(),
                        is_primary: true,
                        sample: ae_runtime::input::PointerSample::default(),
                        coalesced: Vec::new(),
                        predicted: Vec::new(),
                    };
                    let mut sink = self.embed.input_sink();
                    let _ = self.input.dispatch_pointer(
                        &mut sink,
                        &doc_ref,
                        self.focus.map(HitTarget::to_slot),
                        &ev,
                    );
                }
                self.capture = false;
                let ts = clock.now_us();
                self.emit(
                    bus,
                    ts,
                    EventKind::Input(InputRecord::CaptureReleased),
                    diag,
                );
            }
            InputEvent::Text { text } => {
                self.insert_text(&text)?;
            }
            InputEvent::Key { key, modifiers } => {
                if key == "Backspace" {
                    self.delete_back()?;
                } else if let Some(action) = self.match_shortcut(&key, modifiers) {
                    report.shortcut = Some(action.clone());
                    let ts = clock.now_us();
                    self.emit(
                        bus,
                        ts,
                        EventKind::Input(InputRecord::Shortcut { action }),
                        diag,
                    );
                }
            }
            InputEvent::ImeStart => {
                self.composition = CompositionSession::default();
                let ts = clock.now_us();
                self.emit(
                    bus,
                    ts,
                    EventKind::Input(InputRecord::CompositionStarted),
                    diag,
                );
            }
            InputEvent::ImeUpdate { text } => {
                if self
                    .composition
                    .set_marked_text(&text, zero_range(), None)
                    .is_err()
                {
                    diag.bump(OutcomeClass::Error);
                    return Err(HostError::Input(InputReject::NoComposition));
                }
                let marked = self
                    .composition
                    .marked_text()
                    .ok()
                    .flatten()
                    .unwrap_or("")
                    .to_owned();
                report.marked_text = Some(marked.clone());
                let ts = clock.now_us();
                self.emit(
                    bus,
                    ts,
                    EventKind::Input(InputRecord::MarkedText { text: marked }),
                    diag,
                );
            }
            InputEvent::ImeCommit => {
                let marked = self
                    .composition
                    .marked_text()
                    .ok()
                    .flatten()
                    .map(str::to_owned);
                self.composition.unmark_text();
                if let Some(text) = marked.filter(|text| !text.is_empty()) {
                    self.insert_text(&text)?;
                }
                let ts = clock.now_us();
                self.emit(
                    bus,
                    ts,
                    EventKind::Input(InputRecord::CompositionCommitted),
                    diag,
                );
            }
            InputEvent::ImeCancel => {
                let had = self.composition.has_marked_text();
                self.composition.unmark_text();
                if !had {
                    diag.bump(OutcomeClass::Error);
                    return Err(HostError::Input(InputReject::NoComposition));
                }
                let ts = clock.now_us();
                self.emit(
                    bus,
                    ts,
                    EventKind::Input(InputRecord::CompositionCancelled {
                        reason: "host".to_owned(),
                    }),
                    diag,
                );
            }
            InputEvent::Select {
                start,
                start_offset,
                end,
                end_offset,
            } => {
                self.embed
                    .with_document_mut(|document| {
                        document.set_selection(
                            start.to_slot(),
                            start_offset,
                            end.to_slot(),
                            end_offset,
                        )
                    })
                    .map_err(|error| HostError::Engine(error.to_string()))?;
            }
            InputEvent::Focus { target } => match target {
                Some(target) => self.focus_target(target)?,
                None => self.focus = None,
            },
        }
        report.capture_held = self.capture;
        Ok(report)
    }

    fn surface_visible(&self) -> bool {
        self.surface
            .descriptor()
            .is_some_and(|descriptor| descriptor.visible)
            && self.surface.state().accepts_frames()
    }

    /// Sets focus to `target` and places the caret at the end of editable text.
    fn focus_target(&mut self, target: HitTarget) -> Result<(), HostError> {
        let slot = target.to_slot();
        let editable = self
            .embed
            .with_document_mut(|document| {
                let name = document.node_name(slot)?;
                let text_like = matches!(name.as_str(), "INPUT" | "TEXTAREA");
                let editable = document.is_editable(slot).unwrap_or(false);
                Ok((text_like, editable))
            })
            .map_err(|error| HostError::Engine(error.to_string()))?;
        let _ = editable;
        self.focus = Some(target);
        Ok(())
    }

    fn insert_text(&mut self, text: &str) -> Result<(), HostError> {
        let Some(target) = self.focus else {
            return Err(HostError::Input(InputReject::NoFocus));
        };
        let slot = target.to_slot();
        self.embed
            .with_document_mut(|document| {
                document.set_user_activation(true);
                let name = document.node_name(slot)?;
                if matches!(name.as_str(), "INPUT" | "TEXTAREA") {
                    let current = document.attribute(slot, "value")?.unwrap_or("").to_owned();
                    let mut next = current;
                    next.push_str(text);
                    return document.set_attribute(slot, "value", &next);
                }
                if !document.is_editable(slot).unwrap_or(false) {
                    return Err(ae_dom::DomError::InvalidState);
                }
                match document.first_child(slot)? {
                    Some(child) if document.node_name(child)? == "#text" => {
                        let mut next = document.text_content(child)?;
                        next.push_str(text);
                        document.set_text_content(child, &next)
                    }
                    _ => {
                        let child = document.create_text(text)?;
                        document.append_child(slot, child).map(|_| ())
                    }
                }
            })
            .map_err(|error| HostError::Engine(error.to_string()))
    }

    fn delete_back(&mut self) -> Result<(), HostError> {
        let Some(target) = self.focus else {
            return Err(HostError::Input(InputReject::NoFocus));
        };
        let slot = target.to_slot();
        self.embed
            .with_document_mut(|document| {
                document.set_user_activation(true);
                let name = document.node_name(slot)?;
                if matches!(name.as_str(), "INPUT" | "TEXTAREA") {
                    let current = document.attribute(slot, "value")?.unwrap_or("").to_owned();
                    let mut next = current;
                    next.pop();
                    return document.set_attribute(slot, "value", &next);
                }
                if let Some(child) = document.first_child(slot)?
                    && document.node_name(child)? == "#text"
                {
                    let mut next = document.text_content(child)?;
                    next.pop();
                    return document.set_text_content(child, &next);
                }
                Ok(())
            })
            .map_err(|error| HostError::Engine(error.to_string()))
    }

    fn match_shortcut(&self, key: &str, modifiers: Modifiers) -> Option<ShortcutAction> {
        let mut chord = String::new();
        if modifiers.meta {
            chord.push_str("meta+");
        }
        if modifiers.control {
            chord.push_str("ctrl+");
        }
        if modifiers.alt {
            chord.push_str("alt+");
        }
        if modifiers.shift {
            chord.push_str("shift+");
        }
        chord.push_str(&key.to_ascii_lowercase());
        self.shortcuts.get(&chord).cloned()
    }

    // ---- delegate requests ------------------------------------------------

    pub(super) fn raise_prompt(
        &mut self,
        id: super::ids::PromptId,
        kind: super::delegate::PromptKind,
        subject: &str,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> PromptResult {
        let ts = clock.now_us();
        let request = PromptRequest {
            id,
            view: self.handle(super::ids::ViewId::new(0)),
            kind,
            subject: subject.to_owned(),
            origin: origin_of(&self.url),
            navigation: NavigationGeneration(self.coordinator.navigation_generation()),
            renderer_pid: renderer_pid(self.owner),
            ts_us: ts,
        };
        self.emit(
            bus,
            ts,
            EventKind::Prompt(PromptEvent::Requested {
                id,
                kind,
                subject: subject.to_owned(),
            }),
            diag,
        );
        let mut delegate = self.delegate.take();
        let decision = match delegate.as_mut() {
            Some(delegate) => delegate.on_prompt(&request),
            None => PromptDecision::Deny,
        };
        self.delegate = delegate;
        let outcome = if decision.is_grant() {
            PromptResult::Granted
        } else {
            PromptResult::Denied
        };
        self.emit(
            bus,
            ts,
            EventKind::Prompt(PromptEvent::AutoAnswered { id, outcome }),
            diag,
        );
        outcome
    }

    #[allow(clippy::needless_pass_by_value)]
    pub(super) fn raise_download(
        &mut self,
        id: super::ids::DownloadId,
        url_redacted: &str,
        suggested_name: Option<String>,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> bool {
        let ts = clock.now_us();
        let request = DownloadRequest {
            id,
            view: self.handle(super::ids::ViewId::new(0)),
            url_redacted: url_redacted.to_owned(),
            suggested_name: suggested_name.clone(),
            origin: origin_of(&self.url),
            gesture: None,
            ts_us: ts,
        };
        self.raise_download_request(&request, bus, diag, clock)
    }

    fn raise_download_request(
        &mut self,
        request: &DownloadRequest,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> bool {
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::Download(DownloadEvent::Requested {
                id: request.id,
                url_redacted: request.url_redacted.clone(),
            }),
            diag,
        );
        let mut delegate = self.delegate.take();
        let decision = match delegate.as_mut() {
            Some(delegate) => delegate.on_download(request),
            None => DownloadDecision::Accept,
        };
        self.delegate = delegate;
        let accepted = !matches!(decision, DownloadDecision::Discard);
        self.emit(
            bus,
            ts,
            EventKind::Download(DownloadEvent::Decided {
                id: request.id,
                accepted,
            }),
            diag,
        );
        accepted
    }

    /// Records a renderer exit. A second report for the same view is a no-op.
    pub(super) fn report_crash(
        &mut self,
        pid: u32,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> bool {
        if self.health.lost_pid().is_some() {
            return false;
        }
        let ts = clock.now_us();
        let report = CrashReport {
            view: self.handle(super::ids::ViewId::new(0)),
            pid,
            reason: RevokeReason::RendererRestart,
            ts_us: ts,
        };
        let mut delegate = self.delegate.take();
        if let Some(delegate) = delegate.as_mut() {
            delegate.on_crash(&report);
        }
        self.delegate = delegate;
        self.owner = DocumentOwner::Empty;
        let held_bytes = self.frames.bytes_in_flight();
        let retired = self.frames.retire_all();
        self.frames.prune();
        self.health = ViewHealth::RendererLost(LossState {
            pid,
            since_us: ts,
            navigation_generation: self.coordinator.navigation_generation(),
        });
        self.focus = None;
        let had_capture = self.capture;
        self.capture = false;
        let had_composition = self.composition.has_marked_text();
        self.composition.unmark_text();
        // Everything the dead realm owned is retired, but bytes stay accounted
        // until the consumer that holds a lease releases them.
        self.emit(
            bus,
            ts,
            EventKind::Frame(FrameEvent::Retired {
                count: retired,
                reason: RevokeReason::RendererRestart,
                bytes: held_bytes,
            }),
            diag,
        );
        if had_capture {
            self.emit(
                bus,
                ts,
                EventKind::Input(InputRecord::CaptureReleased),
                diag,
            );
        }
        if had_composition {
            self.emit(
                bus,
                ts,
                EventKind::Input(InputRecord::CompositionCancelled {
                    reason: "renderer_loss".to_owned(),
                }),
                diag,
            );
        }
        let ts = clock.now_us();
        self.emit(
            bus,
            ts,
            EventKind::View(ViewEvent::RenderLost { pid }),
            diag,
        );
        true
    }

    /// Gesture context for delegate and diagnostic records.
    pub(super) fn gesture(
        &self,
        modifiers: Modifiers,
        source: InputSource,
        _ts_us: u64,
    ) -> GestureContext {
        GestureContext {
            origin: origin_of(&self.url),
            document: self.committed().unwrap_or_default(),
            surface_generation: self.surface.generation(),
            modifiers,
            source,
        }
    }
}

/// Frame damage helper used by the contract tests and examples.
#[must_use]
pub fn full_damage(desc: &FrameDesc<'_>) -> DamageRect {
    DamageRect::full(desc.pixel_extent())
}

fn renderer_pid(owner: DocumentOwner) -> Option<u32> {
    match owner {
        DocumentOwner::Renderer(pid) => Some(pid),
        _ => None,
    }
}

fn scale_milli(scale: f64) -> u32 {
    let scaled = (scale * 1000.0).round();
    if !scaled.is_finite() || scaled <= 0.0 {
        return 0;
    }
    if scaled >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        scaled as u32
    }
}

fn zero_range() -> CodeUnitRange {
    CodeUnitRange::default()
}

/// Splits the origin out of a URL without trusting the page.
#[must_use]
pub fn origin_of(raw: &str) -> String {
    match ae_url::Url::parse(raw) {
        Ok(url) => url.origin().to_string(),
        Err(_) => String::new(),
    }
}

/// Registrable site (eTLD+1) for correlation, falling back to the origin.
#[must_use]
pub fn site_of(raw: &str) -> String {
    match ae_url::Url::parse(raw) {
        Ok(url) => {
            if url.origin().is_opaque() {
                return "opaque".to_owned();
            }
            ae_url::registrable_domain_str(&url.hostname())
        }
        Err(_) => String::new(),
    }
}

fn fragment_only(current: &str, next: &str) -> bool {
    if current.is_empty() || !next.contains('#') {
        return false;
    }
    let strip = |value: &str| match value.find('#') {
        Some(index) => value[..index].to_owned(),
        None => value.to_owned(),
    };
    strip(current) == strip(next)
}

fn default_shortcuts() -> BTreeMap<String, ShortcutAction> {
    let mut map = BTreeMap::new();
    for prefix in ["meta+", "ctrl+"] {
        map.insert(format!("{prefix}ArrowLeft"), ShortcutAction::Back);
        map.insert(format!("{prefix}ArrowRight"), ShortcutAction::Forward);
        map.insert(format!("{prefix}r"), ShortcutAction::Reload);
        map.insert(format!("{prefix}l"), ShortcutAction::FocusAddress);
        map.insert(format!("{prefix}w"), ShortcutAction::Close);
    }
    map.insert("Escape".to_owned(), ShortcutAction::Stop);
    map
}

/// Owner of a surface reject converted for external callers.
#[must_use]
pub fn surface_reject(reject: &SurfaceReject) -> String {
    reject.to_string()
}

impl ViewState {
    /// Traverses session history by `delta`, re-installing the stored document.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    pub(super) fn traverse(
        &mut self,
        command: CommandId,
        traversal: Traversal,
        bus: &mut EventBus,
        diag: &mut Diagnostics,
        clock: &dyn Clock,
    ) -> Result<NavResult, HostError> {
        if let DocumentOwner::Renderer(pid) = self.owner {
            diag.bump(OutcomeClass::Error);
            return Err(HostError::OwnedByRenderer { pid });
        }
        let generation = self.coordinator.navigation_generation();
        let navigation = NavigationId::new(generation);
        let ts = clock.now_us();
        let started = NavigationRecord {
            command,
            navigation,
            document: None,
            step: NavigationStep::Started {
                same_document: false,
                url_redacted: super::delegate::redact_url(&self.url),
                renderer_pid: renderer_pid(self.owner),
            },
        };
        self.emit_for(bus, ts, command, EventKind::Navigation(started), diag);
        if traversal == Traversal::Reload
            && !self
                .coordinator
                .history_index()
                .is_some_and(|index| self.history_html.contains_key(&index))
        {
            return Err(Traversal::Reload.exhausted());
        }
        let target = match self.coordinator.traverse_history(traversal.delta()) {
            Ok(Some(target)) => target,
            Ok(None) => return Err(traversal.exhausted()),
            Err(_) => return Ok(NavResult::Settled(NavigationOutcome::Closed)),
        };
        let html = self.history_html.get(&target.history_index).cloned();
        if html.is_none() && traversal == Traversal::Reload {
            return Err(Traversal::Reload.exhausted());
        }
        if let Some(html) = &html {
            self.embed
                .load_html(html)
                .map_err(|error| HostError::Engine(error.to_string()))?;
            if let Ok(parsed) = ae_url::Url::parse(&target.final_url) {
                let _ = self.embed.with_document_mut(|document| {
                    document.set_document_url(parsed);
                    Ok(())
                });
            }
            let _ = self.embed.set_url_base(&target.final_url);
        }
        self.owner = DocumentOwner::Host;
        self.focus = None;
        self.capture = false;
        self.pressed = None;
        self.input.reset();
        self.frames.retire_all();
        self.frames.reset_sequence();
        self.url.clone_from(&target.final_url);
        self.site = site_of(&target.final_url);
        let ts = clock.now_us();
        self.emit_for(
            bus,
            ts,
            command,
            EventKind::Navigation(NavigationRecord {
                command,
                navigation,
                document: Some(target.document_id),
                step: NavigationStep::Committed {
                    document: target.document_id,
                    url_redacted: super::delegate::redact_url(&target.final_url),
                    empty: html.is_none(),
                },
            }),
            diag,
        );
        Ok(NavResult::Committed {
            document: target.document_id,
            empty: html.is_none(),
        })
    }
}
