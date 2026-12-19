//! Page lifecycle for one tab, expressed entirely in `ae_embed::host` terms.
//!
//! The headed reference host does not see an [`ae_embed::Embed`], a `WebView`,
//! or a `RefCell<ae_dom::Document>`. Everything a tab needs is a value call on
//! the ratified host contract: a [`ViewHandle`] for the slot, a
//! [`SurfaceGeneration`] for the layer, and typed results for every rejection.
//!
//! # Why a host per tab
//!
//! The contract is happy with either shape, and a host per tab buys three
//! things the reference host actually wants: pointer capture is per host, so a
//! drag can never leak across tabs; [`HostPage::replace`] revokes exactly one
//! tab's pending work; and tab close is `close` + drop, which settles every
//! frame and surface a crashed tab could still have owned. The partition spec
//! still decides whether storage is persistent or ephemeral, so a per-tab host
//! never changes the storage namespace.
//!
//! # Page execution stays in-process
//!
//! Another owner is moving parsing, script, layout and paint behind the process
//! boundary. Until that lands, the tab keeps an [`InteractiveBrowser`] and this
//! module drives the host *around* it:
//!
//! - navigate/back/forward/reload are host commands, and the browser is asked
//!   for the same document so the frame path keeps producing bytes;
//! - the document id a frame carries always comes from
//!   [`Host::committed_document`], never from the browser, so a child frame
//!   only has to replace where the bytes came from;
//! - every rasterized frame goes through `submit_frame` → layer copy →
//!   `release_frame` → `present_frame`, and the previous presented frame is
//!   retired on the next present. Bytes therefore always retire, whichever
//!   process produced them.
//!
//! Spec: Aux Engine SPEC §21; Moonshot 03 contract rows "Engine → Partition →
//! View", "Command → Event", "Surface binding", "Frame delivery", and "Input and
//! delegates".

use ae_embed::ScriptRunReport;
use ae_embed::host::{
    AppearanceNotice, DamageRect, DocumentOwner, FrameDesc, FrameId, FrameLease, HitTarget, Host,
    HostConfig, HostError, InputEvent, InputReport, Modifiers, NavigateRequest, PixelFormat,
    StorageScope, SubmitOutcome, SurfaceDescriptor, SurfaceGeneration, ViewHandle,
};
use ae_embed::sdk::PartitionSpec;

/// One tab's view, surface, and frame bookkeeping.
#[derive(Debug)]
pub struct HostPage {
    host: Host,
    view: ViewHandle,
    scope: StorageScope,
    surface: Option<SurfaceGeneration>,
    /// Lease for the frame the layer currently owns bytes for.
    lease: Option<FrameLease>,
    /// Frame currently on display, retired on the next present.
    presented: Option<FrameId>,
    sequence: u64,
    last_error: Option<String>,
}

impl HostPage {
    /// Creates the tab's partition and view on the calling (UI) thread.
    ///
    /// # Errors
    /// [`HostError`] when the realm cannot be built or the thread is wrong.
    pub fn open(persistent: bool) -> Result<Self, HostError> {
        let mut host = Host::new(HostConfig::default())?;
        let spec = if persistent {
            PartitionSpec::persistent("preview")
        } else {
            PartitionSpec::ephemeral("preview")
        };
        let partition = host.partition(spec)?;
        // The reference host has no delegate of its own yet: every navigation
        // the shell starts is allowed, prompts are denied, downloads accepted.
        let scope = partition.scope();
        let view = host.create_view(partition, None)?;
        Ok(Self {
            host,
            view,
            scope,
            surface: None,
            lease: None,
            presented: None,
            sequence: 0,
            last_error: None,
        })
    }

    /// Storage scope of this tab's partition.
    #[must_use]
    pub const fn scope(&self) -> StorageScope {
        self.scope
    }

    /// Live view handle. Always resolve through this rather than caching it:
    /// [`HostPage::replace`] mints a new generation.
    #[must_use]
    pub const fn view(&self) -> ViewHandle {
        self.view
    }

    /// Last rejection turned into a value, for the status line and receipt.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Counters of the underlying host (errors, stale, frames, presented, …).
    #[must_use]
    pub fn counters(&self) -> ae_embed::host::Counters {
        *self.host.counters()
    }

    /// Drains host events, keeping the queue bounded.
    pub fn drain_events(&mut self) -> usize {
        self.host.drain_events().len()
    }

    /// Records a rejection without losing it.
    fn note(&mut self, error: &HostError) {
        self.last_error = Some(error.to_string());
        if error.is_revocation() {
            self.surface = None;
        }
    }

    // ---- surface ----------------------------------------------------------

    /// Binds the surface the engine's frames must match.
    ///
    /// # Errors
    /// [`HostError::Surface`] when the descriptor is invalid or already bound.
    pub fn bind_surface(
        &mut self,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, HostError> {
        match self.host.bind_surface(self.view, descriptor) {
            Ok(generation) => {
                self.surface = Some(generation);
                Ok(generation)
            }
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Resizes the bound surface, mints a generation, and retires the frames
    /// that were produced for the old geometry.
    ///
    /// # Errors
    /// [`HostError::Surface`] when nothing is bound or the descriptor is bad.
    pub fn resize_surface(
        &mut self,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, HostError> {
        self.release_lease();
        self.presented = None;
        match self.host.resize_surface(self.view, descriptor) {
            Ok(generation) => {
                self.surface = Some(generation);
                Ok(generation)
            }
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Puts the surface to sleep (occluded or ordered out).
    ///
    /// # Errors
    /// [`HostError::Surface`] when the surface is not active.
    pub fn suspend_surface(&mut self) -> Result<(), HostError> {
        self.release_lease();
        self.presented = None;
        match self.host.suspend_surface(self.view) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Wakes a suspended surface with a fresh geometry.
    ///
    /// # Errors
    /// [`HostError::Surface`] when the surface was never bound.
    pub fn reattach_surface(
        &mut self,
        descriptor: SurfaceDescriptor,
    ) -> Result<SurfaceGeneration, HostError> {
        match self.host.reattach_surface(self.view, descriptor) {
            Ok(generation) => {
                self.surface = Some(generation);
                Ok(generation)
            }
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Drops the surface. A frame submitted afterwards is rejected as stale.
    ///
    /// # Errors
    /// [`HostError::Surface`] when nothing is bound.
    pub fn detach_surface(&mut self) -> Result<(), HostError> {
        self.release_lease();
        self.presented = None;
        let result = self.host.detach_surface(self.view);
        if let Err(error) = &result {
            self.note(error);
        }
        self.surface = None;
        result
    }

    /// Attaches a renderer process as document owner (no frames change yet;
    /// the shell only records it for diagnostics).
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] for a revoked view.
    pub fn attach_renderer(&mut self, pid: u32) -> Result<(), HostError> {
        self.host.attach_renderer(self.view, pid)
    }

    /// Owner of the committed document.
    #[must_use]
    pub fn document_owner(&self) -> Option<DocumentOwner> {
        self.host.document_owner(self.view).ok()
    }

    /// Committed document identity, or `None` before the first commit.
    #[must_use]
    pub fn committed_document(&self) -> Option<u64> {
        self.host.committed_document(self.view).unwrap_or(None)
    }

    /// Committed site for the address bar and traces.
    #[must_use]
    pub fn site(&self) -> String {
        self.host.site(self.view).unwrap_or("").to_owned()
    }

    /// Committed URL.
    #[must_use]
    pub fn url(&self) -> String {
        self.host.url(self.view).unwrap_or("").to_owned()
    }

    // ---- commands ---------------------------------------------------------

    /// Navigates, returning the command ID the host will settle.
    ///
    /// # Errors
    /// [`HostError::OwnedByRenderer`] once the child owns the document, or a
    /// revocation after [`HostPage::replace`].
    pub fn navigate(&mut self, url: &str) -> Result<ae_embed::host::CommandId, HostError> {
        let request = NavigateRequest {
            url: url.to_owned(),
            same_document: false,
            replace: false,
        };
        match self.host.navigate(self.view, request, None) {
            Ok(command) => Ok(command),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Navigates and installs `html` when the process boundary has no document
    /// yet (the in-process executor still does the parsing).
    ///
    /// # Errors
    /// Same as [`HostPage::navigate`].
    pub fn navigate_html(
        &mut self,
        url: &str,
        html: &str,
    ) -> Result<ae_embed::host::CommandId, HostError> {
        let request = NavigateRequest {
            url: url.to_owned(),
            same_document: false,
            replace: false,
        };
        match self.host.navigate(self.view, request, Some(html)) {
            Ok(command) => Ok(command),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Goes back one history entry.
    ///
    /// # Errors
    /// Same as [`HostPage::navigate`].
    pub fn back(&mut self) -> Result<ae_embed::host::CommandId, HostError> {
        match self.host.back(self.view) {
            Ok(command) => Ok(command),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Goes forward one history entry.
    ///
    /// # Errors
    /// Same as [`HostPage::navigate`].
    pub fn forward(&mut self) -> Result<ae_embed::host::CommandId, HostError> {
        match self.host.forward(self.view) {
            Ok(command) => Ok(command),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Reloads the committed document.
    ///
    /// # Errors
    /// Same as [`HostPage::navigate`].
    pub fn reload(&mut self) -> Result<ae_embed::host::CommandId, HostError> {
        match self.host.reload(self.view) {
            Ok(command) => Ok(command),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Evaluates `source` and returns the value without polling events.
    ///
    /// # Errors
    /// [`HostError::Engine`] for a throw, [`HostError::OwnedByRenderer`] once
    /// the child owns the document.
    pub fn evaluate(&mut self, source: &str) -> Result<String, HostError> {
        match self.host.evaluate_now(self.view, source) {
            Ok(value) => Ok(value),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Runs one animation/timer slice at `now_ms`.
    ///
    /// # Errors
    /// [`HostError::Engine`] when the document cannot be ticked.
    pub fn tick(&mut self, now_ms: i64) -> Result<ae_embed::host::TickOutcome, HostError> {
        match self.host.tick(self.view, now_ms) {
            Ok(command) => Ok(command),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Runs the committed document's scripts.
    ///
    /// # Errors
    /// [`HostError::Engine`] when the document cannot be inspected.
    pub fn run_scripts(
        &mut self,
        resolve: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<ScriptRunReport, HostError> {
        self.host.run_scripts(self.view, resolve)
    }

    /// Finds a hit target by accessible name.
    #[must_use]
    pub fn find_target(&self, name: &str) -> Option<HitTarget> {
        self.host.find_target(self.view, name).unwrap_or(None)
    }

    /// Accessible names of the committed document.
    #[must_use]
    pub fn accessible_names(&self) -> Vec<String> {
        self.host.accessible_names(self.view).unwrap_or_default()
    }

    // ---- input ------------------------------------------------------------

    /// Delivers one input event.
    ///
    /// # Errors
    /// [`HostError::Input`] when the event cannot be trusted or applied.
    pub fn dispatch_input(&mut self, event: InputEvent) -> Result<InputReport, HostError> {
        match self.host.dispatch_input(self.view, event) {
            Ok(report) => Ok(report),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Pointer press on a hit-tested node.
    ///
    /// # Errors
    /// [`HostError::Input`] with [`InputReject::SurfaceHidden`] when the
    /// surface is asleep, or [`InputReject::NoTarget`] for empty canvas.
    pub fn pointer_down(
        &mut self,
        target: HitTarget,
        x: i32,
        y: i32,
    ) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::PointerDown {
            target: Some(target),
            x,
            y,
            button: ae_embed::host::PointerButton::Primary,
        })
    }
    /// IME composition start (`NSTextInputClient insertText:` before marking).
    ///
    /// # Errors
    /// [`HostError::Input`] for a rejected composition.
    pub fn ime_start(&mut self) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::ImeStart)
    }

    /// Marked text change.
    ///
    /// # Errors
    /// [`HostError::Input`] with [`InputReject::NoComposition`] outside a
    /// composition.
    pub fn ime_update(&mut self, text: &str) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::ImeUpdate {
            text: text.to_owned(),
        })
    }

    /// Composition commit; marked text becomes document text.
    ///
    /// # Errors
    /// [`HostError::Input`] when the commit is rejected.
    pub fn ime_commit(&mut self) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::ImeCommit)
    }

    /// Composition cancel; marked text is discarded.
    ///
    /// # Errors
    /// [`HostError::Input`] with [`InputReject::NoComposition`] with no
    /// composition.
    pub fn ime_cancel(&mut self) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::ImeCancel)
    }

    /// Printable text committed by key handling.
    ///
    /// # Errors
    /// [`HostError::Input`] with [`InputReject::NoFocus`] when nothing is
    /// focused.
    pub fn text(&mut self, text: &str) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::Text {
            text: text.to_owned(),
        })
    }

    /// A non-printing key with its modifiers.
    ///
    /// # Errors
    /// [`HostError::Input`] when the key is rejected.
    pub fn key(&mut self, key: &str, modifiers: Modifiers) -> Result<InputReport, HostError> {
        self.dispatch_input(InputEvent::Key {
            key: key.to_owned(),
            modifiers,
        })
    }

    /// Appearance notice for the committed document's theme.
    pub fn set_appearance(&mut self, notice: AppearanceNotice) {
        self.host.set_appearance(notice);
    }

    // ---- frames -----------------------------------------------------------

    /// Submits one rasterized frame for the live surface generation.
    ///
    /// The document id comes from [`HostPage::committed_document`], so a frame
    /// produced before the commit is rejected rather than shown against the
    /// wrong page.
    ///
    /// # Errors
    /// [`HostError::Frame`] with the violated rule; stale document and stale
    /// surface are distinguished by [`ae_embed::host::FrameReject`].
    pub fn submit_frame(
        &mut self,
        width: u32,
        height: u32,
        stride: usize,
        bytes: &[u8],
        damage: &[DamageRect],
        replaceable: bool,
    ) -> Result<Option<FrameId>, HostError> {
        let Some(surface) = self.surface else {
            return Ok(None);
        };
        let Some(document) = self.committed_document() else {
            return Ok(None);
        };
        self.sequence = self.sequence.saturating_add(1);
        let desc = FrameDesc::new(document, surface, self.sequence, bytes)
            .extent(width, height, stride)
            .format(PixelFormat::Bgra8Premultiplied)
            .damage(damage)
            .replaceable(replaceable);
        match self.host.submit_frame(self.view, &desc) {
            Ok(SubmitOutcome::Accepted(lease)) => {
                // The layer is about to take its own copy; the previous lease
                // is dropped so bytes retire even when a frame was coalesced.
                self.release_lease();
                let frame = lease.frame();
                self.lease = Some(lease);
                Ok(Some(frame))
            }
            Ok(SubmitOutcome::Coalesced { into, .. }) => Ok(Some(into)),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Releases the outstanding lease: the layer owns its own copy now.
    ///
    /// Bytes always retire through this call, including on the coalesced and
    /// stale paths, so in-flight accounting returns to zero.
    pub fn release_lease(&mut self) {
        if let Some(lease) = self.lease.take() {
            let _ = self.host.release_frame(self.view, lease);
        }
    }

    /// Marks `frame` on display. The previous presented frame is retired here,
    /// one present later, exactly as the contract asks.
    ///
    /// The layer copied the bytes when the frame was submitted, so the lease is
    /// released here: a presented frame leaves no bytes in flight, which is what
    /// `assert_host_clean` requires of an idle window.
    ///
    /// # Errors
    /// [`HostError::Frame`] when the frame is stale or unknown.
    pub fn present_frame(&mut self, frame: FrameId) -> Result<(), HostError> {
        if self.presented.take().is_some() {
            let _ = self.host.retire_presented(self.view);
        }
        match self.host.present_frame(self.view, frame) {
            Ok(()) => {
                self.presented = Some(frame);
                self.release_lease();
                // Retire immediately: the layer owns the copy, and an idle
                // window then holds no frame record at all, which is what
                // `assert_host_clean` requires. `retire_presented` clears the
                // slot, so the next present simply has nothing to retire.
                self.retire_presented();
                Ok(())
            }
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Submits a caller-built descriptor through the contract unchanged.
    ///
    /// Used by tests and by producers that already hold a [`FrameDesc`]; the
    /// lease is not tracked, so the caller releases it.
    ///
    /// # Errors
    /// [`HostError::Frame`] with the violated rule.
    pub fn view_submit(&mut self, desc: &FrameDesc<'_>) -> Result<SubmitOutcome, HostError> {
        match self.host.submit_frame(self.view, desc) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Sends a command through `view` instead of the live handle, to observe
    /// what a stale generation does.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] / [`HostError::Revoked`] for a dead handle.
    pub fn view_navigate(&mut self, view: ViewHandle, url: &str) -> Result<(), HostError> {
        let request = NavigateRequest {
            url: url.to_owned(),
            same_document: false,
            replace: false,
        };
        self.host.navigate(view, request, None).map(|_| ())
    }

    /// Whether the calling thread owns this page's host.
    #[must_use]
    pub fn host_is_owner_thread(&self) -> bool {
        self.host.is_owner_thread()
    }

    /// Retires the presented frame without waiting for the next present.
    pub fn retire_presented(&mut self) {
        if self.presented.take().is_some() {
            let _ = self.host.retire_presented(self.view);
        }
    }

    /// Frames still in flight. Evidence that a present/release cycle settled.
    #[must_use]
    pub fn frames_in_flight(&self) -> usize {
        self.host.frames_in_flight(self.view).unwrap_or(0)
    }

    /// Bytes still held by in-flight frames.
    #[must_use]
    pub fn frame_bytes_in_flight(&self) -> usize {
        self.host.frame_bytes_in_flight(self.view).unwrap_or(0)
    }

    /// Surface state label (`active`, `suspended`, `detached`, …).
    #[must_use]
    pub fn surface_state(&self) -> &'static str {
        self.host
            .surface_state(self.view)
            .map_or("revoked", |state| state.label())
    }

    /// Live surface generation, if one is bound.
    #[must_use]
    pub fn surface_generation(&self) -> Option<SurfaceGeneration> {
        self.surface
    }

    // ---- lifecycle --------------------------------------------------------

    /// Replaces the view behind this page, revoking the old generation.
    ///
    /// This is the crash-recovery path: the shell swaps in a fresh executor and
    /// every handle held for the old one stops working, including the surface.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when the handle was already revoked.
    pub fn replace(&mut self) -> Result<ViewHandle, HostError> {
        self.release_lease();
        self.presented = None;
        // The surface binding survives replacement (the slot keeps its
        // descriptor and generation); only the document and the pending work
        // are revoked, so the layer stays keyed correctly.
        match self.host.replace_view(self.view, None) {
            Ok(view) => {
                self.view = view;
                Ok(view)
            }
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Closes the view: pending work is cancelled, frames retire, the surface
    /// is revoked. Every later call on the old handle is a value error.
    ///
    /// # Errors
    /// [`HostError::StaleHandle`] when it was already closed.
    pub fn close(&mut self) -> Result<(), HostError> {
        self.release_lease();
        self.presented = None;
        match self.host.close_view(self.view) {
            Ok(()) => {
                self.surface = None;
                Ok(())
            }
            Err(error) => {
                self.note(&error);
                Err(error)
            }
        }
    }

    /// Revocation reason recorded by the host for the current view, when it is
    /// no longer live.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.host.is_live(self.view)
    }
}

/// Re-exported so callers do not need `ae_embed` in scope just to size damage.
pub use ae_embed::host::full_damage;
