//! The one engine entry point this app is allowed: `ae_embed::host`, contract version 1.
//!
//! `Host` is UI-thread affine and `!Send`; it is created here on the AppKit main thread, driven
//! here, and dropped here. Every call returns a value — a rejection is a [`HostError`] the caller
//! can show, never a panic. No native object crosses into the engine: surfaces are a
//! [`SurfaceDescriptor`] of pure data and a numeric id the engine never dereferences.
//!
//! The wrapper exists so the rest of the app never names a `Host` type it cannot call safely:
//! every method maps to exactly one contract call, and nothing here unwraps.
//!
//! ## What contract 2 now provides, and the gaps that remain
//!
//! The frame path is real from contract 2: [`Host::frame_request`] names the document, surface,
//! sequence, extent, format and damage the producer must fill, and
//! [`Host::submit_requested_frame`] validates the result. The host still *produces* the bytes —
//! `ae-embed` has no rasterizer — so this app paints the committed document's semantic tree into
//! the requested buffer and hands it back through the contract.
//!
//! Recorded gaps, not patched:
//!
//! 1. **No rasterizer.** `frame_request` supplies metadata only; block boxes, glyphs and images
//!    are the host's problem. The pane therefore shows a host-side text layout of the engine's own
//!    semantic tree, not engine display lists.
//! 2. **`frame_request` always asks for full damage.** Incremental damage cannot be exercised
//!    from the request alone.
//! 3. **No history capability query.** Back/forward/reload availability is only learnable by
//!    calling and reading `NoBackEntry`/`NoForwardEntry`/`NoReloadEntry`.
//! 4. **`evaluate_now` is still documented as non-draining only for the value.** It settles a
//!    command each call, which moves the counters even when nothing changed.
//! 5. **No accessible-node *identity* beyond `HitTarget`.** `AccessibleHandle` carries role, name
//!    and depth but no child lists, so a platform bridge has to rebuild the tree from depth.

#![forbid(unsafe_code)]

use ae_embed::host::{
    self, AccessibleHandle, ColourSpace, CommandId, DamageRect, Event, FrameDesc, FrameId,
    FrameRequest, HitTarget, Host, HostConfig, HostError, InputEvent, InputReport, NavigateRequest,
    PartitionHandle, PixelExtent, RevokeReason, SubmitOutcome, SurfaceDescriptor,
    SurfaceGeneration, TickOutcome, ViewHandle, ViewHealth, ViewportPoints,
};
use ae_embed::sdk::PartitionSpec;

/// What happened to a submitted frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presented {
    /// Accepted, presented and released; carries the frame identity.
    Presented(FrameId),
    /// Absorbed into an in-flight frame that had not been presented yet.
    Coalesced,
}

/// Why an engine call was refused.
#[derive(Debug)]
pub enum EngineError {
    /// The host rejected the call; the payload says why and whether re-resolution is needed.
    Host(HostError),
}

impl From<HostError> for EngineError {
    fn from(error: HostError) -> Self {
        Self::Host(error)
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(error) => error.fmt(formatter),
        }
    }
}

impl EngineError {
    /// Whether the caller must re-resolve its handle before retrying.
    #[must_use]
    pub fn needs_resolve(&self) -> bool {
        match self {
            Self::Host(error) => host::requires_resolve(error),
        }
    }

    /// Whether the view needs [`Engine::recover_view`].
    #[must_use]
    pub fn needs_recovery(&self) -> bool {
        match self {
            Self::Host(error) => error.needs_recovery(),
        }
    }

    /// Whether this is a staleness rejection rather than a bad argument.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        match self {
            Self::Host(error) => error.is_stale(),
        }
    }

    /// Whether the frame call was simply too early: no surface yet, or no document yet.
    #[must_use]
    pub fn is_not_ready(&self) -> bool {
        match self {
            Self::Host(host::HostError::Frame(reject)) => matches!(
                reject,
                host::FrameReject::SurfaceInactive { .. }
                    | host::FrameReject::StaleDocument {
                        committed: None,
                        ..
                    }
            ),
            Self::Host(_) => false,
        }
    }

    /// Whether this is a typed history exhaustion (`NoBackEntry` and friends).
    #[must_use]
    pub fn is_history_exhausted(&self) -> bool {
        match self {
            Self::Host(error) => error.is_history_exhausted(),
        }
    }

    /// Short label for the UI and the trace.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Host(error) => error.label().to_owned(),
        }
    }
}

/// The host process's engine: one `Host` and one ephemeral development partition.
pub struct Engine {
    host: Host,
    partition: PartitionHandle,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Engine")
            .field("contract", &host::contract_version())
            .field("host", &self.host)
            .finish()
    }
}

impl Engine {
    /// Creates the host and its partition.
    ///
    /// # Errors
    /// Propagates a realm-construction or partition rejection.
    pub fn new(partition_name: &str) -> Result<Self, EngineError> {
        let mut host = Host::new(HostConfig::default())?;
        let partition = host.partition(PartitionSpec::ephemeral(partition_name))?;
        Ok(Self { host, partition })
    }

    /// Contract version in force.
    #[must_use]
    pub fn contract_version(&self) -> u16 {
        host::contract_version()
    }

    /// Creates a view in the app partition.
    ///
    /// # Errors
    /// Propagates a realm-construction rejection.
    pub fn create_view(&mut self) -> Result<ViewHandle, EngineError> {
        Ok(self.host.create_view(self.partition, None)?)
    }

    /// Destroys a view and revokes every handle to it.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when the handle was already revoked.
    pub fn destroy_view(
        &mut self,
        view: ViewHandle,
        reason: RevokeReason,
    ) -> Result<(), EngineError> {
        Ok(self.host.destroy_view(view, reason)?)
    }

    /// Whether `view` still addresses a live view.
    #[must_use]
    pub fn is_live(&self, view: ViewHandle) -> bool {
        self.host.is_live(view)
    }

    /// Navigates `view` to `url`, installing `html` as the document.
    ///
    /// # Errors
    /// Propagates a navigation rejection.
    pub fn navigate(
        &mut self,
        view: ViewHandle,
        url: &str,
        html: Option<&str>,
    ) -> Result<CommandId, EngineError> {
        Ok(self.host.navigate(
            view,
            NavigateRequest {
                url: url.to_owned(),
                same_document: false,
                replace: false,
            },
            html,
        )?)
    }

    /// Steps back in history.
    ///
    /// # Errors
    /// Propagates a navigation rejection.
    pub fn back(&mut self, view: ViewHandle) -> Result<CommandId, EngineError> {
        Ok(self.host.back(view)?)
    }

    /// Steps forward in history.
    ///
    /// # Errors
    /// Propagates a navigation rejection.
    pub fn forward(&mut self, view: ViewHandle) -> Result<CommandId, EngineError> {
        Ok(self.host.forward(view)?)
    }

    /// Reloads the committed document from the stored bytes.
    ///
    /// # Errors
    /// Propagates a navigation rejection.
    pub fn reload(&mut self, view: ViewHandle) -> Result<CommandId, EngineError> {
        Ok(self.host.reload(view)?)
    }

    /// Cancels a pending command.
    ///
    /// # Errors
    /// [`HostError::UnknownCommand`] when it is not pending.
    pub fn stop(&mut self, command: CommandId, reason: RevokeReason) -> Result<(), EngineError> {
        Ok(self.host.cancel_command(command, reason)?)
    }

    /// Runs the committed document's scripts once.
    ///
    /// # Errors
    /// Propagates an engine rejection.
    pub fn run_scripts(&mut self, view: ViewHandle) -> Result<(), EngineError> {
        let mut resolve = |_source: &str| None;
        self.host.run_scripts(view, &mut resolve)?;
        Ok(())
    }

    /// Runs due timers and animation frames. `ran` says whether anything actually executed.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] when a renderer owns the document.
    pub fn tick(&mut self, view: ViewHandle, now_ms: i64) -> Result<TickOutcome, EngineError> {
        Ok(self.host.tick(view, now_ms)?)
    }

    /// Evaluates `source` and returns its value, draining the event queue.
    ///
    /// # Errors
    /// Propagates an evaluation rejection.
    pub fn probe(&mut self, view: ViewHandle, source: &str) -> Result<String, EngineError> {
        Ok(self.host.evaluate_now(view, source)?)
    }

    /// Binds a surface of `width`×`height` points at `scale`.
    ///
    /// # Errors
    /// Propagates a surface rejection.
    pub fn bind_surface(
        &mut self,
        view: ViewHandle,
        width: f64,
        height: f64,
        scale: f64,
        visible: bool,
    ) -> Result<SurfaceGeneration, EngineError> {
        let descriptor = descriptor(width, height, scale, visible);
        Ok(self.host.bind_surface(view, descriptor)?)
    }

    /// Resizes the bound surface.
    ///
    /// # Errors
    /// Propagates a surface rejection.
    pub fn resize_surface(
        &mut self,
        view: ViewHandle,
        width: f64,
        height: f64,
        scale: f64,
        visible: bool,
    ) -> Result<SurfaceGeneration, EngineError> {
        let descriptor = descriptor(width, height, scale, visible);
        Ok(self.host.resize_surface(view, descriptor)?)
    }

    /// Puts the surface to sleep (frames rejected, window kept).
    ///
    /// # Errors
    /// Propagates a surface rejection.
    pub fn suspend_surface(&mut self, view: ViewHandle) -> Result<(), EngineError> {
        Ok(self.host.suspend_surface(view)?)
    }

    /// Wakes a suspended surface with fresh geometry; mints a new generation.
    ///
    /// # Errors
    /// Propagates a surface rejection.
    pub fn reattach_surface(
        &mut self,
        view: ViewHandle,
        width: f64,
        height: f64,
        scale: f64,
        visible: bool,
    ) -> Result<SurfaceGeneration, EngineError> {
        let descriptor = descriptor(width, height, scale, visible);
        Ok(self.host.reattach_surface(view, descriptor)?)
    }

    /// Asks what frame the producer must make next.
    ///
    /// # Errors
    /// [`HostError::Frame`] when the surface cannot take frames or nothing is committed, and
    /// [`HostError::RendererLost`] while the view is lost.
    pub fn frame_request(&mut self, view: ViewHandle) -> Result<FrameRequest, EngineError> {
        Ok(self.host.frame_request(view)?)
    }

    /// Submits `request` with `bytes`, presents the accepted frame and releases it.
    ///
    /// # Errors
    /// Propagates every frame rule; a rejection leaves the view running.
    pub fn present_request(
        &mut self,
        view: ViewHandle,
        request: &FrameRequest,
        bytes: &[u8],
    ) -> Result<Presented, EngineError> {
        match self.host.submit_requested_frame(view, request, bytes)? {
            SubmitOutcome::Accepted(lease) => {
                let frame = lease.frame();
                self.host.present_frame(view, frame)?;
                self.host.release_frame(view, lease)?;
                self.host.retire_presented(view)?;
                Ok(Presented::Presented(frame))
            }
            SubmitOutcome::Coalesced { .. } => Ok(Presented::Coalesced),
        }
    }

    /// Submits a frame, presents it and releases the lease.
    ///
    /// # Errors
    /// Propagates a validation rejection; the view keeps running.
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        view: ViewHandle,
        document: u64,
        surface: SurfaceGeneration,
        sequence: u64,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> Result<Presented, EngineError> {
        let stride = width as usize * 4;
        let damage = [DamageRect::new(0, 0, width, height)];
        let desc = FrameDesc::new(document, surface, sequence, bytes)
            .extent(width, height, stride)
            .damage(&damage);
        match self.host.submit_frame(view, &desc)? {
            SubmitOutcome::Accepted(lease) => {
                let frame = lease.frame();
                self.host.present_frame(view, frame)?;
                // A presented record only leaves the table once it is retired *and* released;
                // skipping the retire would pin a slot per frame and hit the in-flight bound.
                self.host.release_frame(view, lease)?;
                self.host.retire_presented(view)?;
                Ok(Presented::Presented(frame))
            }
            SubmitOutcome::Coalesced { .. } => Ok(Presented::Coalesced),
        }
    }

    /// Attaches a renderer as document owner.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn attach_renderer(&mut self, view: ViewHandle, pid: u32) -> Result<(), EngineError> {
        Ok(self.host.attach_renderer(view, pid)?)
    }

    /// Current health of the view: live, or lost with its loss details.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn health(&self, view: ViewHandle) -> Result<ViewHealth, EngineError> {
        Ok(self.host.health(view)?)
    }

    /// Replaces a lost view with a fresh realm at a new generation.
    ///
    /// # Errors
    /// [`HostError::NotLost`] when the view is healthy, or a handle/engine rejection.
    pub fn recover_view(&mut self, view: ViewHandle) -> Result<ViewHandle, EngineError> {
        Ok(self.host.recover_view(view, None)?)
    }

    /// Reports the owning renderer lost.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn report_renderer_loss(&mut self, view: ViewHandle, pid: u32) -> Result<(), EngineError> {
        Ok(self.host.report_renderer_loss(view, pid)?)
    }

    /// Committed document identity.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn committed_document(&self, view: ViewHandle) -> Result<Option<u64>, EngineError> {
        Ok(self.host.committed_document(view)?)
    }

    /// Finds a hit target by accessible name in the committed document.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn find_target(
        &self,
        view: ViewHandle,
        name: &str,
    ) -> Result<Option<HitTarget>, EngineError> {
        Ok(self.host.find_target(view, name)?)
    }

    /// Delivers one input event to the document.
    ///
    /// # Errors
    /// Propagates an input or handle rejection.
    pub fn dispatch_input(
        &mut self,
        view: ViewHandle,
        event: InputEvent,
    ) -> Result<InputReport, EngineError> {
        Ok(self.host.dispatch_input(view, event)?)
    }

    /// Current surface generation.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn surface_generation(&self, view: ViewHandle) -> Result<SurfaceGeneration, EngineError> {
        Ok(self.host.surface_generation(view)?)
    }

    /// Current URL as the engine holds it.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn url(&self, view: ViewHandle) -> Result<&str, EngineError> {
        Ok(self.host.url(view)?)
    }

    /// Accessible handles of the committed document, in tree order.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn accessible_handles(
        &self,
        view: ViewHandle,
    ) -> Result<Vec<AccessibleHandle>, EngineError> {
        Ok(self.host.accessible_handles(view)?)
    }

    /// Accessible names of the committed document.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn accessible_names(&self, view: ViewHandle) -> Result<Vec<String>, EngineError> {
        Ok(self.host.accessible_names(view)?)
    }

    /// Number of frames currently in flight.
    ///
    /// # Errors
    /// Propagates a handle rejection.
    pub fn frames_in_flight(&self, view: ViewHandle) -> Result<usize, EngineError> {
        Ok(self.host.frames_in_flight(view)?)
    }

    /// Drains every retained event.
    pub fn drain_events(&mut self) -> Vec<Event> {
        self.host.drain_events()
    }

    /// Total frames accepted by the engine.
    #[must_use]
    pub fn frames_accepted(&self) -> u64 {
        self.host.counters().frames
    }

    /// Total stale frames or navigations rejected.
    #[must_use]
    pub fn stale_rejections(&self) -> u64 {
        self.host.counters().stale
    }

    /// Total errors counted by the host.
    #[must_use]
    pub fn errors(&self) -> u64 {
        self.host.counters().errors
    }

    /// Shuts the host down, revoking every view.
    pub fn shutdown(&mut self) {
        self.host.shutdown();
    }
}

/// Builds a validated surface descriptor; the pixel extent is the ceiling of points × scale.
fn descriptor(width: f64, height: f64, scale: f64, visible: bool) -> SurfaceDescriptor {
    let viewport = ViewportPoints::new(width.max(1.0), height.max(1.0));
    let (pixel_width, pixel_height) = viewport.to_pixels(scale);
    SurfaceDescriptor::new(
        scale,
        viewport,
        PixelExtent::new(pixel_width, pixel_height),
        ColourSpace::Srgb,
        visible,
    )
}
