//! Host contract: the only surface a host that never sees a document needs.
//!
//! A host owns a [`Host`], mints [`PartitionHandle`]s from it, and addresses
//! [`ViewHandle`]s by value. It never holds an [`Embed`](crate::Embed), never
//! borrows a `RefCell<Document>`, and never links `ae-shell`. Every page
//! operation the Rune host needs is a method here.
//!
//! # Contract version
//!
//! [`CONTRACT_VERSION`] increments whenever a signature, a terminal rule, or a
//! rejection changes meaning. [`crate::ABI_VERSION`] tracks the C ABI in
//! `ae-embed-ffi`, which mirrors this module.
//!
//! # The six ratified contracts
//!
//! 1. **Engine → Partition → View.** [`PartitionHandle`] and [`ViewHandle`] carry
//!    a generation. [`Host::destroy_view`], [`Host::replace_view`], and
//!    [`Host::destroy_partition`] revoke every outstanding handle and settle that
//!    view's pending work as cancelled. `StorageScope` keeps normal and ephemeral
//!    namespaces apart ([`PartitionHandle::storage_key`]).
//! 2. **Command → Event.** [`Host::navigate`] and friends return a
//!    [`CommandId`] and queue ordered events: `started`, `redirected` as needed,
//!    `committed` or `same_document`, then exactly one terminal record.
//!    [`Host::complete_command`] rejects a second completion. Stale navigations
//!    are rejected after Back, replacement, close, and renderer restart.
//! 3. **Surface binding.** [`Host::bind_surface`], [`Host::resize_surface`],
//!    [`Host::suspend_surface`], [`Host::reattach_surface`], and
//!    [`Host::detach_surface`] validate scale, viewport in points, pixel extent,
//!    colour space, and visibility, and mint a generation per binding.
//! 4. **Frame delivery.** [`Host::submit_frame`] validates document and surface
//!    generation, sequence, extent, format, stride, byte length, ownership, and
//!    damage; in-flight work is bounded and only replaceable updates coalesce.
//!    [`FrameLease`] is the completion signal; bytes retire with the last lease.
//! 5. **Input and delegates.** [`Host::dispatch_input`] carries trusted origin,
//!    document and surface generation, modifiers, and explicit pointer-capture and
//!    IME ownership. Delegates are asked out of cell, never re-entered, so the UI
//!    thread sees no reentrant mutable app call.
//! 6. **Diagnostics.** Every event carries a [`Correlation`] and a host-monotonic
//!    timestamp; URLs are redacted; errors, cancellations, deadline exits,
//!    dropped messages, frame misses, and copies are counted separately.
//!
//! # Thread affinity
//!
//! A [`Host`] is `!Send`: it owns a JavaScript realm per view. Create it, drive
//! it, and drop it on one thread. Every entry point checks the creating thread
//! and returns [`HostError::WrongThread`] instead of touching state (and never
//! panics). Delegate callbacks run on that same thread, synchronously, inside the
//! call that raised them.
//!
//! # Failure semantics
//!
//! Rejections are values. A rejected call leaves the view exactly as it was:
//! nothing is queued, no generation is minted, and the matching counter moves.
//! Revocation is permanent for a handle generation; callers must re-resolve.
//! Late frames and late completions are rejected, never applied.
//!
//! # Ownership map
//!
//! | State | Owner | Revoked by |
//! | --- | --- | --- |
//! | partition slot | [`Host`] | `destroy_partition` |
//! | view slot + document | [`Host`] (one view at a time) | `destroy_view`, `replace_view` |
//! | surface binding | view, on behalf of the host | `detach_surface`, destroy |
//! | in-flight frame + lease | view, until every lease drops | destroy, detach, suspend |
//! | pointer capture | one view | `PointerCancel`, destroy, navigation |
//! | IME composition | view | commit, cancel, destroy |
//! | prompt / download | request ID until answered | destroy, session close |
//! | pending command | submitting view | destroy, close, supersede |
//!
//! Spec: Aux Engine SPEC §21; Moonshot 03 contract table and node C.

pub mod delegate;
pub mod diag;
pub mod error;
pub mod event;
pub mod frames;
pub mod ids;
pub mod input;
pub mod surface;
pub mod view;

use std::collections::{BTreeMap, VecDeque};
use std::thread::ThreadId;

pub use delegate::{
    CrashReport, DownloadDecision, DownloadRequest, HostDelegate, NavigateRequest,
    NavigationDecision, NavigationGeneration, PermissiveDelegate, PromptDecision, PromptKind,
    PromptRequest,
};
pub use diag::{Clock, Counters, DiagRecord, MonotonicClock, OutcomeClass, StepClock};
pub use error::{FrameReject, HostError, InputReject, SurfaceReject};
pub use event::{
    CommandTerminal, Correlation, DiagnosticEvent, DownloadEvent, Event, EventKind, FrameEvent,
    InputRecord, NavigationOutcome, NavigationRecord, NavigationStep, PageEvent, PromptEvent,
    SurfaceEvent, ViewEvent,
};
pub use frames::{
    DamageRect, FrameDesc, FrameLease, FrameLife, FrameRecord, FrameTable, PixelFormat,
    SubmitOutcome,
};
pub use ids::{
    CommandId, DownloadId, FrameId, LayoutId, NavigationId, PartitionGeneration, PartitionHandle,
    PartitionId, PresentationId, PromptId, StorageKey, StorageScope, SurfaceGeneration, TaskId,
    ViewGeneration, ViewHandle, ViewId,
};
pub use input::{
    CommandKind, GestureContext, HitTarget, InputEvent, InputReport, InputSource, Modifiers,
    PendingCommand, PointerButton, PromptOutcome, RevokeReason, ShortcutAction,
};
pub use surface::{
    ColourSpace, PixelExtent, SurfaceBinding, SurfaceDescriptor, SurfaceState, SurfaceTable,
    ViewportPoints,
};
pub use view::{DocumentOwner, full_damage, origin_of, site_of};

use diag::{Diagnostics, MonotonicClock as DefaultClock};
use ids::PartitionId as PartId;
use sdk::PartitionSpec;
use view::ViewState;

use crate::Embed;
use crate::sdk;

/// Version of this host contract. See the module documentation.
pub const CONTRACT_VERSION: u16 = 1;

/// Bound kept on retained events before the oldest is dropped.
const DEFAULT_EVENT_CAPACITY: usize = 4096;
/// Bound kept on retained diagnostic records.
const DEFAULT_DIAG_CAPACITY: usize = 512;
/// Bound on settled command IDs kept for duplicate detection.
const SETTLED_MEMORY: usize = 256;
/// Default in-flight frame bound per view.
const DEFAULT_IN_FLIGHT: u8 = 2;

/// Host configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostConfig {
    /// In-flight frames allowed per view. Two lets a present lag one submission
    /// without stalling the producer; zero is clamped to one.
    pub max_in_flight_frames: u8,
    /// Retained event capacity.
    pub event_capacity: usize,
    /// Retained diagnostic record capacity.
    pub diagnostic_capacity: usize,
    /// Whether diagnostic records are retained at all.
    pub record_diagnostics: bool,
}

impl HostConfig {
    /// Builds a configuration with explicit bounds.
    #[must_use]
    pub const fn new(
        max_in_flight_frames: u8,
        event_capacity: usize,
        diagnostic_capacity: usize,
        record_diagnostics: bool,
    ) -> Self {
        Self {
            max_in_flight_frames,
            event_capacity,
            diagnostic_capacity,
            record_diagnostics,
        }
    }
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            max_in_flight_frames: DEFAULT_IN_FLIGHT,
            event_capacity: DEFAULT_EVENT_CAPACITY,
            diagnostic_capacity: DEFAULT_DIAG_CAPACITY,
            record_diagnostics: true,
        }
    }
}

/// Ordered, bounded event queue.
#[derive(Debug)]
pub struct EventBus {
    queue: VecDeque<Event>,
    capacity: usize,
}

impl EventBus {
    /// Builds a bus with `capacity` retained events (at least one).
    #[must_use]
    pub const fn new(capacity: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            capacity,
        }
    }

    /// Queues `event`, dropping the oldest when full and counting the loss.
    pub fn push(&mut self, event: Event, diag: &mut Diagnostics) {
        diag.count_event();
        if self.queue.len() >= self.capacity.max(1) {
            self.queue.pop_front();
            diag.bump(OutcomeClass::DroppedMessage);
        }
        self.queue.push_back(event);
    }

    /// Number of queued events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether the queue is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[derive(Debug)]
struct PartitionSlot {
    generation: PartitionGeneration,
    scope: StorageScope,
    name: String,
    live: bool,
}

#[derive(Debug)]
struct ViewSlot {
    generation: ViewGeneration,
    live: bool,
    revoke: Option<RevokeReason>,
    state: Option<Box<ViewState>>,
}

#[derive(Debug)]
struct PromptEntry {
    view: ViewHandle,
    answered: Option<PromptOutcome>,
}

/// One host process's engine.
///
/// Created once per host process on the UI thread; see the module documentation
/// for thread affinity and failure semantics.
pub struct Host {
    config: HostConfig,
    owner_thread: ThreadId,
    clock: Box<dyn Clock>,
    partitions: BTreeMap<PartId, PartitionSlot>,
    views: BTreeMap<ViewId, ViewSlot>,
    next_partition: u32,
    next_view: u32,
    next_command: u64,
    next_request: u64,
    pending: BTreeMap<CommandId, PendingCommand>,
    settled: VecDeque<CommandId>,
    prompts: BTreeMap<PromptId, PromptEntry>,
    events: EventBus,
    diag: Diagnostics,
    appearance: AppearanceNotice,
    shutdown: bool,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Host")
            .field("partitions", &self.partitions.len())
            .field("views", &self.views.len())
            .field("pending", &self.pending.len())
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl Host {
    /// Creates a host.
    ///
    /// # Errors
    /// [`HostError::Engine`] when the JavaScript realm used to validate the
    /// engine cannot be built.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        Self::with_clock(config, Box::new(DefaultClock::new()))
    }

    /// Creates a host with an explicit clock (tests, trace replay).
    ///
    /// # Errors
    /// Same as [`Host::new`].
    pub fn with_clock(config: HostConfig, clock: Box<dyn Clock>) -> Result<Self, HostError> {
        let diag = Diagnostics::new(config.diagnostic_capacity, config.record_diagnostics);
        Ok(Self {
            config,
            owner_thread: std::thread::current().id(),
            clock,
            partitions: BTreeMap::new(),
            views: BTreeMap::new(),
            next_partition: 0,
            next_view: 0,
            next_command: 0,
            next_request: 0,
            pending: BTreeMap::new(),
            settled: VecDeque::new(),
            prompts: BTreeMap::new(),
            events: EventBus::new(config.event_capacity),
            diag,
            appearance: AppearanceNotice::default(),
            shutdown: false,
        })
    }

    // ---- thread affinity --------------------------------------------------

    /// Whether the caller is on the host's owner thread.
    #[must_use]
    pub fn is_owner_thread(&self) -> bool {
        std::thread::current().id() == self.owner_thread
    }

    fn check_thread(&self) -> Result<(), HostError> {
        if self.shutdown {
            return Err(HostError::Shutdown);
        }
        if !self.is_owner_thread() {
            return Err(HostError::WrongThread);
        }
        Ok(())
    }

    /// Configuration.
    #[must_use]
    pub const fn config(&self) -> &HostConfig {
        &self.config
    }

    // ---- partitions -------------------------------------------------------

    /// Mints a partition. Ephemeral and persistent partitions never share a
    /// storage namespace.
    ///
    /// # Errors
    /// [`HostError::WrongThread`] or [`HostError::Shutdown`].
    pub fn partition(&mut self, spec: PartitionSpec) -> Result<PartitionHandle, HostError> {
        self.check_thread()?;
        self.next_partition = self.next_partition.saturating_add(1);
        let id = PartId::new(self.next_partition);
        let generation = PartitionGeneration::new(1);
        let scope = if spec.persistent {
            StorageScope::Persistent
        } else {
            StorageScope::Ephemeral
        };
        self.partitions.insert(
            id,
            PartitionSlot {
                generation,
                scope,
                name: spec.name,
                live: true,
            },
        );
        Ok(PartitionHandle::new(id, generation, scope))
    }

    /// Partition name as minted.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when the partition is gone.
    pub fn partition_name(&self, handle: PartitionHandle) -> Result<&str, HostError> {
        let slot = self
            .partitions
            .get(&handle.id())
            .ok_or(HostError::StaleHandle {
                used: handle.generation().raw(),
                live: 0,
            })?;
        if slot.generation != handle.generation() {
            return Err(HostError::StaleHandle {
                used: handle.generation().raw(),
                live: slot.generation.raw(),
            });
        }
        Ok(&slot.name)
    }

    /// Storage scope of a partition.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when the partition is gone.
    pub fn partition_scope(&self, handle: PartitionHandle) -> Result<StorageScope, HostError> {
        let slot = self
            .partitions
            .get(&handle.id())
            .ok_or(HostError::StaleHandle {
                used: handle.generation().raw(),
                live: 0,
            })?;
        if slot.generation != handle.generation() {
            return Err(HostError::StaleHandle {
                used: handle.generation().raw(),
                live: slot.generation.raw(),
            });
        }
        Ok(slot.scope)
    }

    /// Sets the host appearance (theme accent, auto-dark, translucency).
    pub fn set_appearance(&mut self, notice: AppearanceNotice) {
        self.appearance = notice;
    }

    /// Current appearance.
    #[must_use]
    pub const fn appearance(&self) -> &AppearanceNotice {
        &self.appearance
    }

    /// Gesture context the host would attach to an event for this view.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn gesture_context(
        &self,
        view: ViewHandle,
        modifiers: Modifiers,
        source: InputSource,
    ) -> Result<GestureContext, HostError> {
        let ts = self.clock.now_us();
        Ok(Self::view_of(&self.views, view)?.gesture(modifiers, source, ts))
    }

    /// Destroys a partition and revokes every view under it.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for an already destroyed partition.
    pub fn destroy_partition(&mut self, handle: PartitionHandle) -> Result<(), HostError> {
        self.check_thread()?;
        let slot = self
            .partitions
            .get(&handle.id())
            .ok_or(HostError::StaleHandle {
                used: handle.generation().raw(),
                live: 0,
            })?;
        if !slot.live || slot.generation != handle.generation() {
            self.diag.bump(OutcomeClass::Stale);
            return Err(HostError::StaleHandle {
                used: handle.generation().raw(),
                live: slot.generation.raw(),
            });
        }
        let doomed: Vec<ViewHandle> = self
            .views
            .iter()
            .filter(|(_, slot)| {
                slot.state
                    .as_ref()
                    .is_some_and(|state| state.partition == handle.id())
            })
            .filter_map(|(id, slot)| {
                slot.state
                    .as_ref()
                    .map(|state| build_handle(*id, slot.generation, state))
            })
            .collect();
        for view in doomed {
            let _ = self.destroy_view(view, RevokeReason::Destroyed);
        }
        if let Some(slot) = self.partitions.get_mut(&handle.id()) {
            slot.live = false;
        }
        Ok(())
    }

    // ---- views ------------------------------------------------------------

    /// Creates a view in `partition`.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when the partition is gone, or
    /// [`HostError::Engine`] when the realm cannot be built.
    pub fn create_view(
        &mut self,
        partition: PartitionHandle,
        delegate: Option<Box<dyn HostDelegate>>,
    ) -> Result<ViewHandle, HostError> {
        self.check_thread()?;
        let slot = self
            .partitions
            .get(&partition.id())
            .ok_or(HostError::StaleHandle {
                used: partition.generation().raw(),
                live: 0,
            })?;
        if !slot.live || slot.generation != partition.generation() {
            self.diag.bump(OutcomeClass::Stale);
            return Err(HostError::StaleHandle {
                used: partition.generation().raw(),
                live: slot.generation.raw(),
            });
        }
        self.next_view = self.next_view.saturating_add(1);
        let id = ViewId::new(self.next_view);
        let generation = ViewGeneration::new(1);
        let mut state = ViewState::new(
            id,
            partition.scope(),
            partition.id(),
            partition.generation(),
            generation,
            Embed::empty().map_err(|error| HostError::Engine(error.to_string()))?,
            crate::navigation::NavigationCoordinator::new(u64::from(id.raw())),
            self.config.max_in_flight_frames.max(1),
        );
        state.delegate = delegate;
        self.views.insert(
            id,
            ViewSlot {
                generation,
                live: true,
                revoke: None,
                state: Some(Box::new(state)),
            },
        );
        let handle = ViewHandle::new(partition, id, generation);
        let ts = self.clock.now_us();
        let event = Event {
            correlation: Correlation::of_view(handle),
            ts_us: ts,
            kind: EventKind::View(ViewEvent::Created {
                partition: partition.id().raw(),
            }),
            site: String::new(),
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
        Ok(handle)
    }

    /// Replaces the delegate of a view slot and mints a new generation.
    ///
    /// Pending work on the old generation is cancelled, so any handle the caller
    /// kept must be re-resolved.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn replace_view(
        &mut self,
        view: ViewHandle,
        delegate: Option<Box<dyn HostDelegate>>,
    ) -> Result<ViewHandle, HostError> {
        self.check_thread()?;
        self.revoke_pending(view, &RevokeReason::Replaced);
        let slot = self
            .views
            .get_mut(&view.view_id())
            .ok_or(HostError::Revoked { view })?;
        let generation = ViewGeneration::new(slot.generation.raw().saturating_add(1));
        slot.generation = generation;
        slot.live = true;
        if let Some(state) = slot.state.as_mut() {
            state.generation = generation;
            state.delegate = delegate;
        }
        Ok(view.with_generation(generation))
    }

    /// Destroys a view, retiring its surface, frames, prompts and commands.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when the view was already destroyed.
    pub fn destroy_view(
        &mut self,
        view: ViewHandle,
        reason: RevokeReason,
    ) -> Result<(), HostError> {
        self.check_thread()?;
        self.revoke_pending(view, &reason);
        {
            let Some(slot) = self.views.get_mut(&view.view_id()) else {
                self.diag.bump(OutcomeClass::Stale);
                return Err(HostError::Revoked { view });
            };
            if !slot.live || slot.generation != view.generation() {
                self.diag.bump(OutcomeClass::Stale);
                return Err(HostError::StaleHandle {
                    used: view.generation().raw(),
                    live: slot.generation.raw(),
                });
            }
            slot.live = false;
            slot.generation = ViewGeneration::new(slot.generation.raw().saturating_add(1));
            slot.revoke = Some(reason.clone());
            if let Some(mut state) = slot.state.take() {
                state.frames.retire_all();
                state.frames.prune();
                state.surface.revoke();
            }
        }
        let ts = self.clock.now_us();
        let event = Event {
            correlation: Correlation::of_view(view),
            ts_us: ts,
            kind: EventKind::View(ViewEvent::Destroyed { reason }),
            site: String::new(),
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
        Ok(())
    }

    /// Whether the handle still addresses a live view.
    #[must_use]
    pub fn is_live(&self, view: ViewHandle) -> bool {
        self.views
            .get(&view.view_id())
            .is_some_and(|slot| slot.live && slot.generation == view.generation())
    }

    /// Current generation for a slot, live or revoked.
    #[must_use]
    pub fn generation_of(&self, view: ViewId) -> Option<ViewGeneration> {
        self.views.get(&view).map(|slot| slot.generation)
    }

    /// Owner of the view's document.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn document_owner(&self, view: ViewHandle) -> Result<DocumentOwner, HostError> {
        let state = Self::view_of(&self.views, view)?;
        Ok(state.owner)
    }

    /// Committed document identity.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn committed_document(&self, view: ViewHandle) -> Result<Option<u64>, HostError> {
        Ok(Self::view_of(&self.views, view)?.committed())
    }

    /// Current surface generation.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn surface_generation(&self, view: ViewHandle) -> Result<SurfaceGeneration, HostError> {
        Ok(Self::view_of(&self.views, view)?.surface.generation())
    }

    /// Current surface state.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn surface_state(&self, view: ViewHandle) -> Result<SurfaceState, HostError> {
        Ok(Self::view_of(&self.views, view)?.surface.state())
    }

    /// Attaches a renderer process as document owner.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn attach_renderer(&mut self, view: ViewHandle, pid: u32) -> Result<(), HostError> {
        self.check_thread()?;
        let ts = self.clock.now_us();
        let handle = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.owner = DocumentOwner::Renderer(pid);
            state.handle(view.view_id())
        };
        let event = Event {
            correlation: Correlation::of_view(handle),
            ts_us: ts,
            kind: EventKind::View(ViewEvent::RendererAttached { pid }),
            site: String::new(),
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
        Ok(())
    }

    /// Detaches the renderer, returning the document to host ownership.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn detach_renderer(&mut self, view: ViewHandle) -> Result<(), HostError> {
        self.check_thread()?;
        let pid = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            let pid = match state.owner {
                DocumentOwner::Renderer(pid) => pid,
                _ => 0,
            };
            state.owner = DocumentOwner::Host;
            pid
        };
        let ts = self.clock.now_us();
        let event = Event {
            correlation: Correlation::of_view(view),
            ts_us: ts,
            kind: EventKind::View(ViewEvent::RendererDetached { pid }),
            site: String::new(),
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
        Ok(())
    }

    /// Reports a renderer loss: retires frames, cancels pending work, and asks
    /// the delegate.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn report_renderer_loss(&mut self, view: ViewHandle, pid: u32) -> Result<(), HostError> {
        self.check_thread()?;
        self.revoke_pending(view, &RevokeReason::RendererRestart);
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.report_crash(pid, &mut self.events, diag, clock);
        Ok(())
    }

    // ---- surfaces ---------------------------------------------------------

    /// Binds a surface.
    ///
    /// # Errors
    /// [`HostError::Surface`] when the descriptor is invalid or the surface is
    /// already bound.
    pub fn bind_surface(
        &mut self,
        view: ViewHandle,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.bind_surface(descriptor, &mut self.events, diag, clock)
    }

    /// Resizes the bound surface.
    ///
    /// # Errors
    /// [`HostError::Surface`] when the surface is inactive or the descriptor is
    /// invalid.
    pub fn resize_surface(
        &mut self,
        view: ViewHandle,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.resize_surface(descriptor, &mut self.events, diag, clock)
    }

    /// Suspends the surface.
    ///
    /// # Errors
    /// [`HostError::Surface`] when the surface is not active.
    pub fn suspend_surface(&mut self, view: ViewHandle) -> Result<(), HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.suspend_surface(&mut self.events, diag, clock)
    }

    /// Reattaches a suspended surface.
    ///
    /// # Errors
    /// [`HostError::Surface`] when the surface was never bound.
    pub fn reattach_surface(
        &mut self,
        view: ViewHandle,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.reattach_surface(descriptor, &mut self.events, diag, clock)
    }

    /// Detaches the surface.
    ///
    /// # Errors
    /// [`HostError::Surface`] when nothing is bound.
    pub fn detach_surface(&mut self, view: ViewHandle) -> Result<(), HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.detach_surface(&mut self.events, diag, clock)
    }

    // ---- commands ---------------------------------------------------------

    /// Starts a navigation.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    #[allow(clippy::needless_pass_by_value)]
    pub fn navigate(
        &mut self,
        view: ViewHandle,
        request: NavigateRequest,
        html: Option<&str>,
    ) -> Result<CommandId, HostError> {
        self.check_thread()?;
        self.require_view(view)?;
        let command = self.mint_command();
        if let Some((previous, _)) = Self::view_of(&self.views, view)?.active_navigation {
            self.settle(previous, NavigationOutcome::Superseded);
        }
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let result = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.pending.insert(command);
            state.navigate(command, &request, html, &mut self.events, diag, clock)
        };
        self.pending.insert(
            command,
            PendingCommand::new(view, CommandKind::Navigation, command),
        );
        match result {
            Ok(view::NavResult::Committed { document }) => {
                if let Ok(state) = Self::view_of_mut(&mut self.views, view) {
                    state.active_navigation = Some((command, NavigationId::new(document)));
                }
                Ok(command)
            }
            Ok(view::NavResult::Settled(outcome)) => {
                self.settle(command, outcome);
                Ok(command)
            }
            Err(error) => {
                let outcome = NavigationOutcome::Failed {
                    label: error.label().to_owned(),
                    detail: error.to_string(),
                };
                self.settle(command, outcome);
                Err(error)
            }
        }
    }

    /// Goes back one history entry.
    ///
    /// # Errors
    /// Same as [`Host::navigate`].
    pub fn back(&mut self, view: ViewHandle) -> Result<CommandId, HostError> {
        self.traverse(view, -1)
    }

    /// Goes forward one history entry.
    ///
    /// # Errors
    /// Same as [`Host::navigate`].
    pub fn forward(&mut self, view: ViewHandle) -> Result<CommandId, HostError> {
        self.traverse(view, 1)
    }

    /// Reloads the current document.
    ///
    /// # Errors
    /// Same as [`Host::navigate`].
    pub fn reload(&mut self, view: ViewHandle) -> Result<CommandId, HostError> {
        self.traverse(view, 0)
    }

    fn traverse(&mut self, view: ViewHandle, delta: isize) -> Result<CommandId, HostError> {
        self.check_thread()?;
        self.require_view(view)?;
        let command = self.mint_command();
        if let Some((previous, _)) = Self::view_of(&self.views, view)?.active_navigation {
            self.settle(previous, NavigationOutcome::Superseded);
        }
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let result = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.pending.insert(command);
            state.traverse(command, delta, &mut self.events, diag, clock)
        };
        self.pending.insert(
            command,
            PendingCommand::new(view, CommandKind::Navigation, command),
        );
        match result {
            Ok(view::NavResult::Committed { document }) => {
                if let Ok(state) = Self::view_of_mut(&mut self.views, view) {
                    state.active_navigation = Some((command, NavigationId::new(document)));
                }
                Ok(command)
            }
            Ok(view::NavResult::Settled(outcome)) => {
                self.settle(command, outcome);
                Ok(command)
            }
            Err(error) => {
                let outcome = NavigationOutcome::Failed {
                    label: error.label().to_owned(),
                    detail: error.to_string(),
                };
                self.settle(command, outcome);
                Err(error)
            }
        }
    }

    /// Closes a view: same as destroying it with [`RevokeReason::Closed`].
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when it was already destroyed.
    pub fn close_view(&mut self, view: ViewHandle) -> Result<(), HostError> {
        self.destroy_view(view, RevokeReason::Closed)
    }

    /// Finds a hit target by accessible name.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn find_target(
        &self,
        view: ViewHandle,
        name: &str,
    ) -> Result<Option<HitTarget>, HostError> {
        Ok(Self::view_of(&self.views, view)?.find_target(name))
    }

    /// Accessible names of the committed document.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn accessible_names(&self, view: ViewHandle) -> Result<Vec<String>, HostError> {
        Ok(Self::view_of(&self.views, view)?.accessible_names())
    }

    /// Evaluates `source` and returns the value without event polling.
    ///
    /// # Errors
    /// Same as [`Host::evaluate`], plus [`HostError::Engine`] when the script
    /// throws or the value cannot be read back.
    pub fn evaluate_now(&mut self, view: ViewHandle, source: &str) -> Result<String, HostError> {
        let command = self.evaluate(view, source)?;
        for event in self.drain_events() {
            if let EventKind::Page(PageEvent::Evaluated {
                command: id,
                value,
                truncated,
            }) = event.kind
                && id == command
            {
                return Ok(if truncated {
                    format!("{value}…")
                } else {
                    value
                });
            }
        }
        Err(HostError::Engine("evaluation produced no value".to_owned()))
    }

    /// Runs the committed document's scripts.
    ///
    /// # Errors
    /// [`HostError::Engine`] when the document cannot be inspected.
    pub fn run_scripts(
        &mut self,
        view: ViewHandle,
        resolve: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<crate::ScriptRunReport, HostError> {
        self.check_thread()?;
        Self::view_of_mut(&mut self.views, view)?.run_scripts(resolve)
    }

    /// Evaluates `source` in the view.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    pub fn evaluate(&mut self, view: ViewHandle, source: &str) -> Result<CommandId, HostError> {
        self.check_thread()?;
        self.require_view(view)?;
        let command = self.mint_command();
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let result = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.pending.insert(command);
            let outcome = state.evaluate(command, source, &mut self.events, diag, clock);
            state.pending.remove(&command);
            outcome
        };
        self.pending.insert(
            command,
            PendingCommand::new(view, CommandKind::Evaluate, command),
        );
        match &result {
            Ok(()) => self.settle_ok(command),
            Err(error) => self.settle_err(command, error),
        }
        result.map(|()| command)
    }

    /// Runs timers and animation frames at `now_ms`.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    pub fn tick(&mut self, view: ViewHandle, now_ms: i64) -> Result<CommandId, HostError> {
        self.check_thread()?;
        self.require_view(view)?;
        let command = self.mint_command();
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let result = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.pending.insert(command);
            let outcome = state.tick(now_ms, &mut self.events, diag, clock);
            state.pending.remove(&command);
            outcome
        };
        self.pending.insert(
            command,
            PendingCommand::new(view, CommandKind::Tick, command),
        );
        match &result {
            Ok(_) => self.settle_ok(command),
            Err(error) => self.settle_err(command, error),
        }
        result.map(|_| command)
    }

    /// Settles `command` explicitly. Used by the renderer path and by hosts that
    /// complete asynchronously.
    ///
    /// # Errors
    /// [`HostError::UnknownCommand`], or [`HostError::AlreadySettled`] when the
    /// command already reached its terminal record.
    pub fn complete_command(
        &mut self,
        command: CommandId,
        outcome: NavigationOutcome,
    ) -> Result<(), HostError> {
        self.check_thread()?;
        if !self.pending.contains_key(&command) {
            if self.settled.contains(&command) {
                self.diag.bump(OutcomeClass::Stale);
                return Err(HostError::AlreadySettled { command });
            }
            return Err(HostError::UnknownCommand { command });
        }
        self.settle(command, outcome);
        Ok(())
    }

    /// Cancels a pending command.
    ///
    /// # Errors
    /// [`HostError::UnknownCommand`] when it is not pending.
    pub fn cancel_command(
        &mut self,
        command: CommandId,
        reason: RevokeReason,
    ) -> Result<(), HostError> {
        self.check_thread()?;
        if !self.pending.contains_key(&command) {
            return Err(HostError::UnknownCommand { command });
        }
        self.settle(command, NavigationOutcome::Cancelled { reason });
        Ok(())
    }

    /// Pending commands for a view.
    #[must_use]
    pub fn pending_commands(&self, view: ViewHandle) -> Vec<CommandId> {
        self.pending
            .values()
            .filter(|pending| pending.view() == view)
            .map(|pending| pending.command())
            .collect()
    }

    // ---- frames -----------------------------------------------------------

    /// Submits a frame.
    ///
    /// # Errors
    /// [`HostError::Frame`] with the violated rule.
    pub fn submit_frame(
        &mut self,
        view: ViewHandle,
        desc: &FrameDesc<'_>,
    ) -> Result<SubmitOutcome, HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        let outcome = state.submit_frame(desc, &mut self.events, diag, clock)?;
        diag.count_frame();
        Ok(outcome)
    }

    /// Marks a frame presented. The first presented frame of a document settles
    /// its navigation as painted.
    ///
    /// # Errors
    /// [`HostError::Frame`] when the frame is stale or unknown.
    pub fn present_frame(&mut self, view: ViewHandle, frame: FrameId) -> Result<(), HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let settled = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            let (_, first) = state.present_frame(frame, &mut self.events, diag, clock)?;
            if first { state.active_navigation } else { None }
        };
        if let Some((command, _)) = settled {
            self.settle(command, NavigationOutcome::Painted);
        }
        Ok(())
    }

    /// Releases one lease. Bytes retire with the last lease.
    ///
    /// # Errors
    /// [`HostError::Frame`] when the frame is unknown.
    #[allow(clippy::needless_pass_by_value)]
    pub fn release_frame(&mut self, view: ViewHandle, lease: FrameLease) -> Result<(), HostError> {
        self.check_thread()?;
        let frame = lease.frame();
        let freed = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.frames.release(frame)
        };
        let ts = self.clock.now_us();
        let event = Event {
            correlation: Correlation::of_view(view).with_frame(frame),
            ts_us: ts,
            kind: EventKind::Frame(FrameEvent::Released {
                id: frame,
                freed_bytes: freed.unwrap_or(0),
            }),
            site: String::new(),
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
        Ok(())
    }

    /// Frames still in flight for a view.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn frames_in_flight(&self, view: ViewHandle) -> Result<usize, HostError> {
        Ok(Self::view_of(&self.views, view)?.frames.in_flight())
    }

    /// Bytes held by in-flight frames for a view.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn frame_bytes_in_flight(&self, view: ViewHandle) -> Result<usize, HostError> {
        Ok(Self::view_of(&self.views, view)?.frames.bytes_in_flight())
    }

    /// Retires presented frames. Called by the host after it presented.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn retire_presented(&mut self, view: ViewHandle) -> Result<usize, HostError> {
        self.check_thread()?;
        Ok(Self::view_of_mut(&mut self.views, view)?
            .frames
            .retire_presented())
    }

    // ---- input ------------------------------------------------------------

    /// Delivers one input event.
    ///
    /// # Errors
    /// [`HostError::Input`] when the event cannot be trusted or applied.
    pub fn dispatch_input(
        &mut self,
        view: ViewHandle,
        event: InputEvent,
    ) -> Result<InputReport, HostError> {
        self.check_thread()?;
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        let report = state.dispatch_input(event, &mut self.events, diag, clock);
        if let Err(error) = &report {
            let ts = self.clock.now_us();
            let label = error.label().to_owned();
            let event = Event {
                correlation: Correlation::of_view(view),
                ts_us: ts,
                kind: EventKind::Input(InputRecord::Rejected { label }),
                site: String::new(),
            };
            let diag = &mut self.diag;
            self.events.push(event, diag);
        }
        report
    }

    /// Takes pointer capture for `view` if no other view holds it.
    ///
    /// # Errors
    /// [`HostError::Input`] with [`InputReject::CaptureHeld`] when another view
    /// holds capture; capture is per host, not per view.
    pub fn claim_pointer_capture(&mut self, view: ViewHandle) -> Result<(), HostError> {
        self.check_thread()?;
        for (id, slot) in &mut self.views {
            if let Some(state) = slot.state.as_mut()
                && state.capture
                && build_handle(*id, slot.generation, state) != view
            {
                let owner = build_handle(*id, slot.generation, state);
                self.diag.bump(OutcomeClass::Error);
                return Err(HostError::Input(InputReject::CaptureHeld { owner }));
            }
        }
        let ts = self.clock.now_us();
        let (events, diag) = (&mut self.events, &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.capture = true;
        state.emit_capture(true, events, diag, ts);
        Ok(())
    }

    /// Releases pointer capture.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn release_pointer_capture(&mut self, view: ViewHandle) -> Result<(), HostError> {
        self.check_thread()?;
        let ts = self.clock.now_us();
        let (events, diag) = (&mut self.events, &mut self.diag);
        let state = Self::view_of_mut(&mut self.views, view)?;
        state.capture = false;
        state.emit_capture(false, events, diag, ts);
        Ok(())
    }

    /// Binds a shortcut chord (`"meta+r"`, `"escape"`, …).
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn bind_shortcut(
        &mut self,
        view: ViewHandle,
        chord: &str,
        action: ShortcutAction,
    ) -> Result<(), HostError> {
        self.check_thread()?;
        Self::view_of_mut(&mut self.views, view)?
            .shortcuts
            .insert(chord.to_ascii_lowercase(), action);
        Ok(())
    }

    // ---- prompts and downloads -------------------------------------------

    /// Raises a prompt. The delegate answers inside this call and the answer is
    /// also queued as events; [`Host::answer_prompt`] can override it later.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn request_prompt(
        &mut self,
        view: ViewHandle,
        kind: PromptKind,
        subject: &str,
    ) -> Result<PromptId, HostError> {
        self.check_thread()?;
        self.require_view(view)?;
        self.next_request = self.next_request.saturating_add(1);
        let id = PromptId::new(self.next_request);
        self.prompts.insert(
            id,
            PromptEntry {
                view,
                answered: None,
            },
        );
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let outcome = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.raise_prompt(id, kind, subject, &mut self.events, diag, clock)
        };
        if let Some(entry) = self.prompts.get_mut(&id) {
            entry.answered = Some(outcome);
        }
        Ok(id)
    }

    /// Answers a prompt. The first answer wins.
    ///
    /// # Errors
    /// [`HostError::UnknownCommand`] when the prompt is unknown,
    /// [`HostError::AlreadySettled`] when it was already answered.
    #[allow(clippy::needless_pass_by_value)]
    pub fn answer_prompt(
        &mut self,
        id: PromptId,
        decision: PromptDecision,
    ) -> Result<PromptOutcome, HostError> {
        self.check_thread()?;
        let Some(entry) = self.prompts.get(&id) else {
            return Err(HostError::UnknownCommand {
                command: CommandId::new(id.raw()),
            });
        };
        if entry.answered.is_some() {
            self.diag.bump(OutcomeClass::Stale);
            return Err(HostError::AlreadySettled {
                command: CommandId::new(id.raw()),
            });
        }
        let view = entry.view;
        let outcome = if decision.is_grant() {
            PromptOutcome::Granted
        } else {
            PromptOutcome::Denied
        };
        let ts = self.clock.now_us();
        let event = Event {
            correlation: Correlation::of_view(view),
            ts_us: ts,
            kind: EventKind::Prompt(PromptEvent::Answered { id, outcome }),
            site: String::new(),
        };
        if let Some(entry) = self.prompts.get_mut(&id) {
            entry.answered = Some(outcome);
        }
        let diag = &mut self.diag;
        self.events.push(event, diag);
        Ok(outcome)
    }

    /// Outcome of a prompt, when answered.
    #[must_use]
    pub fn prompt_outcome(&self, id: PromptId) -> Option<PromptOutcome> {
        self.prompts.get(&id).and_then(|entry| entry.answered)
    }

    /// Raises a download request. The delegate answers inside this call.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn request_download(
        &mut self,
        view: ViewHandle,
        url_redacted: &str,
        suggested_name: Option<String>,
    ) -> Result<(DownloadId, bool), HostError> {
        self.check_thread()?;
        self.require_view(view)?;
        self.next_request = self.next_request.saturating_add(1);
        let id = DownloadId::new(self.next_request);
        let (clock, diag) = (self.clock.as_ref(), &mut self.diag);
        let accepted = {
            let state = Self::view_of_mut(&mut self.views, view)?;
            state.raise_download(
                id,
                url_redacted,
                suggested_name,
                &mut self.events,
                diag,
                clock,
            )
        };
        Ok((id, accepted))
    }

    /// Cancels every prompt owned by a view.
    ///
    /// Returns how many were cancelled.
    pub fn cancel_prompts_for(&mut self, view: ViewHandle) -> usize {
        let mut cancelled = 0;
        let ids: Vec<PromptId> = self
            .prompts
            .iter()
            .filter(|(_, entry)| entry.view == view && entry.answered.is_none())
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(entry) = self.prompts.get_mut(&id) {
                entry.answered = Some(PromptOutcome::Cancelled);
            }
            cancelled += 1;
            let ts = self.clock.now_us();
            let event = Event {
                correlation: Correlation::of_view(view),
                ts_us: ts,
                kind: EventKind::Prompt(PromptEvent::Answered {
                    id,
                    outcome: PromptOutcome::Cancelled,
                }),
                site: String::new(),
            };
            let diag = &mut self.diag;
            self.events.push(event, diag);
        }
        cancelled
    }

    // ---- diagnostics ------------------------------------------------------

    /// Counter snapshot.
    #[must_use]
    pub const fn counters(&self) -> &Counters {
        self.diag.counters()
    }

    /// Retained diagnostic records.
    #[must_use]
    pub fn diagnostic_records(&self) -> Vec<DiagRecord> {
        self.diag.records().cloned().collect()
    }

    /// Site of the committed document.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn site(&self, view: ViewHandle) -> Result<&str, HostError> {
        Ok(&Self::view_of(&self.views, view)?.site)
    }

    /// Current URL.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a stale handle.
    pub fn url(&self, view: ViewHandle) -> Result<&str, HostError> {
        Ok(&Self::view_of(&self.views, view)?.url)
    }

    /// Queued events.
    pub fn events(&self) -> impl Iterator<Item = &Event> {
        self.events.queue.iter()
    }

    /// Queued event count.
    #[must_use]
    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    /// Drains the event queue.
    pub fn drain_events(&mut self) -> Vec<Event> {
        self.events.queue.drain(..).collect()
    }

    /// Shuts the host down, revoking every view.
    pub fn shutdown(&mut self) {
        if self.shutdown {
            return;
        }
        let views: Vec<ViewHandle> = self
            .views
            .iter()
            .filter(|(_, slot)| slot.live)
            .filter_map(|(id, slot)| {
                slot.state
                    .as_ref()
                    .map(|state| build_handle(*id, slot.generation, state))
            })
            .collect();
        for view in views {
            let _ = self.destroy_view(view, RevokeReason::Shutdown);
        }
        self.shutdown = true;
    }

    // ---- internals --------------------------------------------------------

    fn view_of(
        views: &BTreeMap<ViewId, ViewSlot>,
        view: ViewHandle,
    ) -> Result<&ViewState, HostError> {
        let slot = views
            .get(&view.view_id())
            .ok_or(HostError::Revoked { view })?;
        if !slot.live {
            return Err(HostError::Revoked { view });
        }
        if slot.generation != view.generation() {
            return Err(HostError::StaleHandle {
                used: view.generation().raw(),
                live: slot.generation.raw(),
            });
        }
        slot.state.as_deref().ok_or(HostError::Revoked { view })
    }

    fn view_of_mut(
        views: &mut BTreeMap<ViewId, ViewSlot>,
        view: ViewHandle,
    ) -> Result<&mut ViewState, HostError> {
        let slot = views
            .get_mut(&view.view_id())
            .ok_or(HostError::Revoked { view })?;
        if !slot.live {
            return Err(HostError::Revoked { view });
        }
        if slot.generation != view.generation() {
            return Err(HostError::StaleHandle {
                used: view.generation().raw(),
                live: slot.generation.raw(),
            });
        }
        slot.state.as_deref_mut().ok_or(HostError::Revoked { view })
    }

    fn require_view(&self, view: ViewHandle) -> Result<(), HostError> {
        Self::view_of(&self.views, view).map(|_| ())
    }

    fn mint_command(&mut self) -> CommandId {
        self.next_command = self.next_command.saturating_add(1);
        CommandId::new(self.next_command)
    }

    fn settle(&mut self, command: CommandId, outcome: NavigationOutcome) {
        let Some(pending) = self.pending.remove(&command) else {
            return;
        };
        if self.settled.len() >= SETTLED_MEMORY {
            self.settled.pop_front();
        }
        self.settled.push_back(command);
        let view = pending.view();
        let (site, document) = match Self::view_of(&self.views, view) {
            Ok(state) => (state.site.clone(), state.committed()),
            Err(_) => (String::new(), None),
        };
        if matches!(outcome, NavigationOutcome::Cancelled { .. }) {
            self.diag.bump(OutcomeClass::Cancellation);
        }
        if outcome.is_failure() {
            self.diag.bump(OutcomeClass::Error);
        }
        if matches!(
            outcome,
            NavigationOutcome::CommittedOnly | NavigationOutcome::Painted
        ) {
            self.diag.bump(OutcomeClass::Commit);
        }
        let ts = self.clock.now_us();
        let mut correlation = Correlation::of_view(view).with_command(command);
        if let Some(document) = document {
            correlation = correlation.with_document(document);
        }
        self.diag.record(
            ts,
            correlation,
            &site,
            None,
            outcome_class(&outcome),
            outcome.label(),
        );
        let event = Event {
            correlation,
            ts_us: ts,
            kind: EventKind::Navigation(NavigationRecord {
                command,
                navigation: NavigationId::new(
                    Self::view_of(&self.views, view)
                        .map_or(0, |state| state.coordinator.navigation_generation()),
                ),
                document,
                step: NavigationStep::Terminal { outcome },
            }),
            site,
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
        if let Ok(state) = Self::view_of_mut(&mut self.views, view)
            && state
                .active_navigation
                .is_some_and(|(active, _)| active == command)
        {
            state.active_navigation = None;
        }
    }

    fn settle_ok(&mut self, command: CommandId) {
        self.settled_terminal(command, None);
    }

    fn settle_err(&mut self, command: CommandId, error: &HostError) {
        self.settled_terminal(command, Some(error.to_string()));
    }

    fn settled_terminal(&mut self, command: CommandId, failure: Option<String>) {
        let Some(pending) = self.pending.remove(&command) else {
            return;
        };
        if self.settled.len() >= SETTLED_MEMORY {
            self.settled.pop_front();
        }
        self.settled.push_back(command);
        if failure.is_some() {
            self.diag.bump(OutcomeClass::Error);
        }
        let view = pending.view();
        let ts = self.clock.now_us();
        let event = Event {
            correlation: Correlation::of_view(view).with_command(command),
            ts_us: ts,
            kind: EventKind::Command(CommandTerminal {
                command,
                kind: pending.kind(),
                failure,
            }),
            site: String::new(),
        };
        let diag = &mut self.diag;
        self.events.push(event, diag);
    }

    fn revoke_pending(&mut self, view: ViewHandle, reason: &RevokeReason) {
        let commands: Vec<CommandId> = self
            .pending
            .values()
            .filter(|pending| pending.view() == view)
            .map(|pending| pending.command())
            .collect();
        for command in commands {
            let outcome = match reason {
                RevokeReason::RendererRestart => NavigationOutcome::RendererLost { pid: 0 },
                RevokeReason::Shutdown | RevokeReason::Destroyed | RevokeReason::Replaced => {
                    NavigationOutcome::Closed
                }
                other => NavigationOutcome::Cancelled {
                    reason: other.clone(),
                },
            };
            self.settle(command, outcome);
        }
        self.cancel_prompts_for(view);
    }
}

fn build_handle(view: ViewId, generation: ViewGeneration, state: &ViewState) -> ViewHandle {
    ViewHandle::new(
        PartitionHandle::new(state.partition, state.partition_generation, state.scope),
        view,
        generation,
    )
}

fn outcome_class(outcome: &NavigationOutcome) -> OutcomeClass {
    match outcome {
        NavigationOutcome::Painted | NavigationOutcome::CommittedOnly => OutcomeClass::Commit,
        NavigationOutcome::Failed { .. } | NavigationOutcome::RendererLost { .. } => {
            OutcomeClass::Error
        }
        NavigationOutcome::Superseded => OutcomeClass::Stale,
        NavigationOutcome::Cancelled { .. } | NavigationOutcome::Closed => {
            OutcomeClass::Cancellation
        }
    }
}

/// Whether the API is available at all (always true outside shutdown).
#[must_use]
pub fn contract_version() -> u16 {
    CONTRACT_VERSION
}

/// `true` when `error` means the caller must re-resolve its handle.
#[must_use]
pub fn requires_resolve(error: &HostError) -> bool {
    error.is_revocation()
}

/// Appearance notice alias for hosts that track theme changes.
pub use delegate::AppearanceNotice;
