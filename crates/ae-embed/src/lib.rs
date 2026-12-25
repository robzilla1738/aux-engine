#![forbid(unsafe_code)]

//! Embedding surface over a live runtime document, an accessibility snapshot,
//! and a devtools session.
//!
//! Spec: Aux Engine SPEC §21. [`Embed::eval_js`] sends CDP `Runtime.evaluate`
//! through [`ae_devtools::Session`]. Names come from
//! [`ae_a11y::accessibility_tree`] on the same snapshot. Every session installs
//! the runtime DOM host from [`ae_runtime`], and
//! [`ae_devtools::DocumentBridge`] is attached to it, so CDP `DOM.getDocument`
//! reports the live tree that scripts mutate rather than the accessibility
//! projection.
//!
//! Absent: a headed OS window (see `ae-shell` and `HostSurface`).

mod brokered;
mod database_thread;
pub mod host;
#[cfg(test)]
mod json;
pub mod navigation;
pub mod sdk;
mod storage_client;

use std::cell::Ref;
use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::{
    AccessibleNode, Attribute, Snapshot, SnapshotError, SnapshotNode, accessibility_tree,
};
use ae_base::NodeSlot;
use ae_devtools::{DocumentBridge, RuntimeNode, Session, SessionError};
pub use ae_devtools::{
    FetchHost, GcConfig, GcHeapStats, HostFetchRequest, HostFetchResponse,
    PendingLocationNavigation, TickReport,
};
use ae_dom::{Document, DomError};
use ae_js_vm::{
    DomHost, DomHostError, HostCompositionData, HostFocusData, HostInputEventData, HostKeyData,
    HostMouseData, HostMouseEvent, HostPointerData, HostTouchData, HostTouchPoint, HostWheelData,
};
pub use ae_runtime::ScriptTier;
pub use ae_runtime::dom::DocumentView;
use ae_runtime::dom::{DocumentRef, RuntimeDomHost, dom_host_error, node_handle, node_slot};
pub use brokered::BrokeredDatabases;
pub use storage_client::storage_process_binary;

use ae_runtime::input::{
    InputEventSink, InputModifiers, NativeKeyEvent, NativePointerEvent, NativeTouchPoint,
    NativeWheelEvent, TextSelection, to_vm_modifiers, to_vm_pointer_sample,
};

#[cfg(test)]
use json::Json;

/// C ABI version implemented by this crate and `libaux_engine`.
///
/// Version 2 adds the host contract entry points that mirror
/// [`host::CONTRACT_VERSION`]; version 3 carries host contract 2 (recovery,
/// typed history rejections, tick outcomes) through the same symbols. Earlier
/// symbols are unchanged.
pub const ABI_VERSION: u32 = 3;

type ScriptLoaderFn = Box<dyn FnMut(&str) -> Option<String>>;

struct ScriptLoaderSlot(Option<ScriptLoaderFn>);

impl fmt::Debug for ScriptLoaderSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(<script_loader>)"
        } else {
            "None"
        })
    }
}

/// Bytecode instruction fuel granted per script or dynamic-script task in
/// [`Embed`], aligned with `ae-runtime` so production React/Next hydration
/// completes cleanly while runaway loops unwind.
const EMBED_SCRIPT_FUEL: u64 = 40_000_000;
/// Cooperative wall-clock budget for queued macrotasks inside one embedded
/// `tick_detailed` call so multi-timer hydration and React concurrent
/// `MessageChannel` renders finish in a few frames instead of starving while
/// runaway loops still yield cleanly (WHATWG HTML §8.4).
const EMBED_TICK_TASK_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);
/// Hard wall-clock cap for a single embedded background tick callback so a
/// pathological loop cannot hang native navigation while legitimate
/// `ShellDocumentView`-backed layout/hydration ticks complete cleanly.
///
/// Restored to its pre-raise 1.5 s value (from 8 s); timer pumps already yield
/// cooperatively between macrotasks at `EMBED_TICK_TASK_BUDGET` and report the
/// exact next wake deadline, so multi-tick work spans frames without needing a
/// long single-callback allowance.
const EMBED_TICK_EVAL_BUDGET: std::time::Duration = std::time::Duration::from_millis(1_500);
/// Interactive wall-clock cap for user-initiated pointer/click dispatch (CPU
/// time excluding host `fetch()`/`import()` network I/O) so SPA `onClick`
/// routers finish cleanly without hanging the window on an infinite loop.
const EMBED_CLICK_EVAL_BUDGET: std::time::Duration = std::time::Duration::from_millis(4_000);

fn is_eval_deadline_error(err: &EmbedError) -> bool {
    matches!(err, EmbedError::Session(session_err) if session_err.to_string().contains("evaluation wall-clock deadline exceeded"))
}

fn js_utf16_literal(units: Option<&[u16]>) -> String {
    let Some(units) = units else {
        return "null".to_owned();
    };
    let mut out = String::with_capacity(units.len() + 2);
    out.push('"');
    for &unit in units {
        match unit {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x20..=0x7e => {
                if let Ok(byte) = u8::try_from(unit) {
                    out.push(char::from(byte));
                }
            }
            other => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{other:04x}");
            }
        }
    }
    out.push('"');
    out
}

/// One embedder session. JavaScript state and the document survive across
/// [`Embed::eval_js`].
#[derive(Debug)]
#[must_use]
pub struct Embed {
    snapshot: Snapshot,
    session: Session,
    document: Option<DocumentRef>,
    dom_host: Option<RuntimeDomHost>,
    url_base: Option<String>,
    storage_runtime: ae_runtime::WebStorageRuntime,
    storage_context: Option<ae_runtime::StorageContext>,
    prepared_scripts: std::collections::HashSet<NodeSlot>,
    loaded_links: std::collections::HashSet<NodeSlot>,
    module_index: usize,
    script_loader: ScriptLoaderSlot,
}

impl Drop for Embed {
    fn drop(&mut self) {
        if let Some(context) = self.storage_context.take() {
            let _ = self.storage_runtime.close_context(&context);
        }
    }
}

/// A snapshot, session, protocol, or evaluation failure.
#[derive(Debug)]
pub enum EmbedError {
    /// The devtools realm could not be created.
    Session(SessionError),
    /// The snapshot was not a valid accessibility tree input.
    Snapshot(SnapshotError),
    /// The runtime document could not be created.
    Document(DomError),
    /// CDP returned a protocol error. The value is the error message.
    Protocol(String),
    /// The expression threw or was rejected by the virtual machine.
    Exception(String),
    /// The CDP response was not a successful evaluation.
    Response(String),
}

impl fmt::Display for EmbedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(formatter, "embed session: {error}"),
            Self::Snapshot(error) => write!(formatter, "embed snapshot: {error}"),
            Self::Document(error) => write!(formatter, "embed document: {error}"),
            Self::Protocol(message) => write!(formatter, "embed protocol error: {message}"),
            Self::Exception(message) => write!(formatter, "embed exception: {message}"),
            Self::Response(message) => write!(formatter, "embed response: {message}"),
        }
    }
}

impl std::error::Error for EmbedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) => Some(error),
            Self::Snapshot(error) => Some(error),
            Self::Document(error) => Some(error),
            Self::Protocol(_) | Self::Exception(_) | Self::Response(_) => None,
        }
    }
}

impl Embed {
    /// Open a devtools session over `snapshot` and install a live runtime
    /// document in its realm.
    ///
    /// # Errors
    /// The JavaScript realm or the runtime document could not be constructed.
    pub fn new(snapshot: Snapshot) -> Result<Self, EmbedError> {
        Self::with_gc_config(snapshot, GcConfig::default())
    }

    /// Open a live document with an explicit heap configuration for its realm.
    ///
    /// # Errors
    /// The heap configuration was invalid or session setup failed.
    pub fn with_gc_config(snapshot: Snapshot, config: GcConfig) -> Result<Self, EmbedError> {
        let mut session =
            Session::with_gc_config(snapshot.clone(), config).map_err(EmbedError::Session)?;
        let (host, document) = RuntimeDomHost::new().map_err(EmbedError::Document)?;
        session
            .install_dom(Box::new(host.clone()))
            .map_err(EmbedError::Session)?;
        // Spec: WHATWG HTML §7.2.4 — real browsing contexts schedule
        // cross-origin `Location` navigations via `take_pending_navigation`
        // rather than throwing `SecurityError`.
        session.set_allow_cross_origin_navigation(true);
        session.attach_document(Box::new(LiveDocument {
            root: node_handle(document.borrow().root()),
            document: document.clone(),
            host: host.clone(),
        }));
        Ok(Self {
            snapshot,
            session,
            document: Some(document),
            dom_host: Some(host),
            url_base: None,
            storage_runtime: ae_runtime::WebStorageRuntime::in_memory(
                ae_base::StoragePartitionId::new(0),
                ae_runtime::DEFAULT_STORAGE_QUOTA,
                ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
            ),
            storage_context: None,
            prepared_scripts: std::collections::HashSet::new(),
            loaded_links: std::collections::HashSet::new(),
            module_index: 0,
            script_loader: ScriptLoaderSlot(None),
        })
    }

    /// Forced JavaScript execution tier for page scripts and evaluations in
    /// this embedder session. Defaults to the Tier 0 interpreter reference.
    #[must_use]
    pub fn script_tier(&self) -> ScriptTier {
        self.session.script_tier()
    }

    /// Forces the JavaScript execution tier for later page scripts and
    /// evaluations. Tier 0 is the interpreter reference; higher tiers configure
    /// the realm's real `ae-jit` loop compiler and guarded regions.
    pub fn set_script_tier(&mut self, tier: ScriptTier) {
        self.session.set_script_tier(tier);
    }

    /// Session over an empty snapshot and a fresh document. Useful for
    /// expression evaluation and DOM inspection.
    ///
    /// # Errors
    /// The empty snapshot or the JavaScript realm was rejected.
    pub fn empty() -> Result<Self, EmbedError> {
        let snapshot = Snapshot::new(Vec::new()).map_err(EmbedError::Snapshot)?;
        Self::new(snapshot)
    }

    /// Return the realm's collection counts and heap use, including the
    /// separate virtual reservation and committed byte counts.
    #[must_use]
    pub fn heap_stats(&self) -> GcHeapStats {
        self.session.heap_stats()
    }

    /// Evaluate `expression` with CDP `Runtime.evaluate`.
    ///
    /// Returns the remote object's description when CDP provides one, otherwise
    /// the value string. Protocol errors and exceptions are [`Err`].
    ///
    /// # Errors
    /// The request was rejected, the expression threw, or the response was not
    /// a successful evaluation.
    pub fn eval_js(&mut self, expression: &str) -> Result<String, EmbedError> {
        self.session
            .evaluate_value(expression)
            .map_err(EmbedError::Exception)
    }

    /// Answer one CDP JSON-RPC message from this session, including
    /// `DOM.getDocument` over the live runtime tree.
    #[must_use]
    pub fn cdp(&mut self, message: &str) -> String {
        self.session.cdp(message)
    }

    /// The live document installed in the session realm, for embedder
    /// assertions. No script runs while the borrow is held.
    #[must_use]
    pub fn document(&self) -> Option<Ref<'_, Document>> {
        self.document.as_ref().map(|document| document.borrow())
    }

    /// Cloned shared handle to the live document so trusted input dispatch can
    /// borrow the document briefly between VM listener calls without holding a
    /// simultaneous borrow across `Embed`.
    #[must_use]
    pub fn document_ref(&self) -> Option<DocumentRef> {
        self.document.clone()
    }

    /// Active CSSOM rule overrides and `adoptedStyleSheets` for the primary document.
    #[must_use]
    pub fn cssom_state(
        &self,
    ) -> (
        std::collections::HashMap<NodeSlot, String>,
        ae_runtime::dom::AdoptedSheetMap,
    ) {
        self.dom_host
            .as_ref()
            .map(RuntimeDomHost::cssom_state)
            .unwrap_or_default()
    }

    /// Monotonic DOM/CSSOM/scroll/canvas mutation epoch reported by the active
    /// DOM host (`0` when no document is installed).
    ///
    /// Embedders compare snapshots of this epoch around an operation to detect
    /// whether it mutated observable document state in O(1), without walking
    /// the tree.
    #[must_use]
    pub fn dom_mutation_epoch(&self) -> u64 {
        self.session.dom_mutation_epoch()
    }

    /// Returns a thread-safe handle a host watchdog or renderer control thread
    /// can set to interrupt running JavaScript at the next VM safepoint.
    #[must_use]
    pub fn interrupt_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.session.interrupt_handle()
    }

    /// Requests interruption of the current or next script execution.
    pub fn request_interrupt(&self) {
        self.session.request_interrupt();
    }

    /// Clears a pending interrupt request so subsequent evaluations can run.
    pub fn clear_interrupt(&self) {
        self.session.clear_interrupt();
    }

    /// Replaces the [`DocumentView`] used for `window.innerWidth`/`innerHeight`,
    /// `matchMedia`, `getComputedStyle`, and `getBoundingClientRect` inside the
    /// live session realm, invalidating cached style and layout snapshots
    /// (CSSOM View §4 & §5).
    pub fn set_document_view(&mut self, view: std::rc::Rc<dyn DocumentView>) {
        if let Some(host) = self.dom_host.as_ref() {
            host.set_document_view(view);
        }
    }

    /// Updates the document's CSS transition/animation timeline clock without
    /// rebuilding the accessibility snapshot.
    ///
    /// Spec: CSS Transitions 2 §2.3 / CSS Animations 1 §4.9.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the session has no document or it is
    /// mutably borrowed elsewhere.
    pub fn set_transition_time_ms(&self, now_ms: f64) -> Result<(), EmbedError> {
        let Some(document) = self.document.as_ref() else {
            return Err(EmbedError::Response("embed has no document".to_owned()));
        };
        let borrowed = document
            .try_borrow()
            .map_err(|_| EmbedError::Response("document is busy".to_owned()))?;
        borrowed.set_transition_time_ms(now_ms);
        Ok(())
    }

    /// Applies an embedder interaction (focus, form input, editing, or
    /// selection) to the live document and re-syncs the accessibility snapshot.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the session has no document, the document is
    /// borrowed elsewhere, `mutate` fails, or the rebuilt snapshot is rejected.
    pub fn with_document_mut<T>(
        &mut self,
        mutate: impl FnOnce(&mut Document) -> Result<T, DomError>,
    ) -> Result<T, EmbedError> {
        let Some(document) = self.document.as_ref() else {
            return Err(EmbedError::Response("embed has no document".to_owned()));
        };
        let value = {
            let mut borrowed = document
                .try_borrow_mut()
                .map_err(|_| EmbedError::Response("document is busy".to_owned()))?;
            mutate(&mut borrowed).map_err(EmbedError::Document)?
        };
        self.sync_snapshot_from_document()?;
        Ok(value)
    }

    /// Replaces the shared [`ae_runtime::WebStorageRuntime`] backing this
    /// session's `localStorage` and `sessionStorage`, closing any previous
    /// browsing context on the old runtime.
    pub fn set_storage_runtime(&mut self, runtime: ae_runtime::WebStorageRuntime) {
        if let Some(context) = self.storage_context.take() {
            let _ = self.storage_runtime.close_context(&context);
        }
        self.storage_runtime = runtime;
    }

    /// Returns the active Web Storage context for this session, if a URL base
    /// has been installed.
    #[must_use]
    pub const fn storage_context(&self) -> Option<&ae_runtime::StorageContext> {
        self.storage_context.as_ref()
    }

    /// Drains queued cross-tab `storage` events for this session's active
    /// browsing context (WHATWG HTML §12.2.1).
    #[must_use]
    pub fn take_storage_events(&self) -> Vec<ae_runtime::WebStorageEvent> {
        self.storage_context
            .as_ref()
            .and_then(|ctx| ctx.take_storage_events().ok())
            .unwrap_or_default()
    }

    /// Drains queued `storage` events and dispatches them as DOM
    /// `StorageEvent` objects on `window`. Returns the number dispatched.
    ///
    /// Spec: WHATWG HTML §12.2.1 & §12.2.4.
    ///
    /// # Errors
    /// Returns [`EmbedError`] if the realm rejects event dispatch.
    pub fn pump_storage_events(&mut self) -> Result<usize, EmbedError> {
        let events = self.take_storage_events();
        let count = events.len();
        for event in events {
            let area_expr = match event
                .storage_area
                .as_ref()
                .map(ae_runtime::WebStorage::kind)
            {
                Some(ae_runtime::WebStorageKind::Local) => "window.localStorage",
                Some(ae_runtime::WebStorageKind::Session) => "window.sessionStorage",
                None => "null",
            };
            let url_units: Vec<u16> = event.url.encode_utf16().collect();
            let script = format!(
                "window.dispatchEvent(new StorageEvent(\"storage\", {{\
                    key: {key}, oldValue: {old}, newValue: {new}, url: {url}, storageArea: {area}\
                }}))",
                key = js_utf16_literal(event.key.as_deref()),
                old = js_utf16_literal(event.old_value.as_deref()),
                new = js_utf16_literal(event.new_value.as_deref()),
                url = js_utf16_literal(Some(&url_units)),
                area = area_expr,
            );
            let _ = self.eval_js(&script)?;
        }
        Ok(count)
    }

    /// Sets the document base URL used by `window.location`, `document.URL`,
    /// `document.domain`, import maps, and module specifier resolution.
    ///
    /// Spec: WHATWG HTML §2.5.3 & §8.1.6.5.
    ///
    /// # Errors
    /// Returns [`EmbedError::Session`] when the realm rejects the update.
    pub fn set_url_base(&mut self, base: &str) -> Result<(), EmbedError> {
        self.session
            .set_url_base(base)
            .map_err(EmbedError::Session)?;
        self.url_base = Some(base.to_owned());
        // Install partitioned Web Storage for HTTP(S) or `about:blank`
        // documents using the session's shared storage runtime, reusing the
        // tab's traversable so same-origin `sessionStorage` survives
        // navigation (WHATWG HTML §12.2).
        let previous_traversable = self.storage_context.take().and_then(|old| {
            let traversable = old.traversable().ok();
            let _ = self.storage_runtime.close_context(&old);
            traversable
        });
        let storage_url = ae_url::Url::parse(base)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map_or("about:blank", |_| base);
        let created = match previous_traversable {
            Some(traversable) => self
                .storage_runtime
                .create_context_in_traversable(storage_url, traversable),
            None => self.storage_runtime.create_top_level_context(storage_url),
        };
        if let Ok(context) = created {
            let _ = self
                .session
                .install_web_storage(ae_runtime::web_storage_host(&context));
            self.storage_context = Some(context);
        }
        Ok(())
    }

    /// Installs the embedder loader backing `<script type="module">` and
    /// dynamic `import()` (WHATWG HTML §8.1.6.7).
    pub fn set_module_loader(&mut self, loader: impl Fn(&str) -> Result<String, String> + 'static) {
        self.session.set_module_loader(loader);
    }

    /// Installs the embedder transport backing `fetch()` and `XMLHttpRequest`
    /// (WHATWG Fetch §5.6 & WHATWG XHR §4).
    pub fn install_fetch_host(&mut self, host: Box<dyn FetchHost>) {
        self.session.install_fetch_host(host);
    }

    /// Installs a closure-backed `FetchHost` on this embed's realm.
    pub fn set_fetch_handler<F>(&mut self, handler: F)
    where
        F: FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String> + 'static,
    {
        self.session.set_fetch_handler(handler);
    }

    /// Installs a persistent external script loader used to automatically
    /// execute dynamically inserted `<script src="...">` elements (e.g. Next.js
    /// and Webpack route chunks appended inside click handlers or `fetch()`
    /// callbacks, WHATWG HTML §4.12.1).
    pub fn set_script_loader(&mut self, loader: impl FnMut(&str) -> Option<String> + 'static) {
        self.script_loader = ScriptLoaderSlot(Some(Box::new(loader)));
    }

    /// Executes any connected `<script>` elements inserted since the last
    /// script drain, using the loader installed via [`Self::set_script_loader`].
    ///
    /// Spec: WHATWG HTML §4.12.1 ("when a script element becomes connected").
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the session has no document or it is busy.
    pub fn drain_dynamic_scripts(&mut self) -> Result<ScriptRunReport, EmbedError> {
        const MAX_DYNAMIC_ROUNDS: usize = 64;
        let mut report = ScriptRunReport::default();
        let mut loader = self.script_loader.0.take();
        let base_str = self
            .url_base
            .clone()
            .unwrap_or_else(|| "about:blank".to_owned());
        let mut prepared = std::mem::take(&mut self.prepared_scripts);
        let mut module_index = self.module_index;
        let mut fallback = |_: &str| None;
        let mut result = Ok(());
        for _ in 0..MAX_DYNAMIC_ROUNDS {
            let pending = match self.collect_unprepared_scripts(&mut prepared) {
                Ok(pending) => pending,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            };
            if pending.is_empty() {
                break;
            }
            let resolve: &mut dyn FnMut(&str) -> Option<String> = match loader.as_mut() {
                Some(f) => f.as_mut(),
                None => &mut fallback,
            };
            self.execute_pending_scripts(
                pending,
                EMBED_SCRIPT_FUEL,
                &base_str,
                &mut module_index,
                resolve,
                &mut report,
            );
        }
        self.prepared_scripts = prepared;
        self.module_index = module_index;
        self.script_loader.0 = loader;
        self.session.set_instruction_fuel(u64::MAX);
        let _ = self.drain_dynamic_links();
        result.map(|()| report)
    }

    /// Fires `load` on any newly connected `<link rel="stylesheet|preload|modulepreload" href="...">`
    /// elements so frameworks that await dynamic stylesheet/preload `onload`
    /// (e.g. React 19 Float / Turbopack route transitions, WHATWG HTML §4.2.4)
    /// resolve promptly without hanging.
    fn drain_dynamic_links(&mut self) -> Result<usize, EmbedError> {
        let Some(document) = self.document.as_ref() else {
            return Ok(0);
        };
        let mut pending_links = Vec::new();
        {
            let doc = document
                .try_borrow()
                .map_err(|_| EmbedError::Response("document is busy".to_owned()))?;
            collect_unloaded_links(&doc, &mut self.loaded_links, &mut pending_links)?;
        }
        let count = pending_links.len();
        if count > 0 {
            self.session.set_instruction_fuel(EMBED_SCRIPT_FUEL);
            for slot in pending_links {
                let _ = self.session.fire_element_load(node_handle(slot));
            }
            self.session.set_instruction_fuel(u64::MAX);
        }
        Ok(count)
    }

    /// Takes the latest JS-initiated non-fragment `Location` navigation
    /// (`window.location.href = ...`, `location.assign`, `location.replace`,
    /// or `location.reload()`), if any (WHATWG HTML §7.2.4).
    #[must_use]
    pub fn take_pending_navigation(&mut self) -> Option<PendingLocationNavigation> {
        self.session.take_pending_navigation()
    }

    /// The form last submitted with its `submit` event not canceled, if any
    /// since the last call.
    #[must_use]
    pub fn take_accepted_submission(&mut self) -> Option<ae_base::NodeSlot> {
        self.session.take_accepted_submission().map(node_slot)
    }

    /// Requests submission of `form` with no submitter: it fires `submit`, and
    /// [`Self::take_accepted_submission`] says whether it may go ahead.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the realm cannot run it.
    pub fn request_form_submit(&mut self, form: ae_base::NodeSlot) -> Result<(), EmbedError> {
        self.run_trusted_event(|session| {
            session
                .request_form_submit(node_handle(form))
                .map(|()| true)
        })?;
        Ok(())
    }

    /// Replaces the live document by parsing `html` (WHATWG HTML §13.2).
    ///
    /// JavaScript state in the session realm survives; the DOM tree is
    /// replaced and the accessibility snapshot re-syncs, so
    /// [`accessible_names`](Self::accessible_names) follows the new document.
    /// Used by [`sdk::WebView::navigate_html`].
    ///
    /// # Errors
    /// The session has no document, the document is borrowed elsewhere, or
    /// the HTML tree could not be installed.
    pub fn load_html(&mut self, html: &str) -> Result<(), EmbedError> {
        self.prepared_scripts.clear();
        self.loaded_links.clear();
        self.module_index = 0;
        self.session.reset_document_ready_state();
        self.with_document_mut(|document| document.set_document_html(html))
    }

    /// Runs the live document's classic scripts, import maps, and module
    /// scripts in tree order, then fires the `load` event (WHATWG HTML §4.12.1,
    /// §8.1.6.5, §8.1.7.3).
    ///
    /// Inline scripts run from their element text. External classic `src` URLs
    /// are resolved by `resolve_external`, which returns `None` when the
    /// resource cannot be loaded; that is recorded as an error and later
    /// scripts still run. `<script type="importmap">` registers mappings in
    /// tree order, `<script type="module">` evaluates via the realm module
    /// graph (using the installed module loader or `resolve_external` for
    /// external entry sources), and `nomodule` / non-JavaScript data blocks /
    /// `<template>` descendants are skipped and counted.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the session has no document or the document
    /// is borrowed elsewhere. Script failures are reported, not returned.
    pub fn run_document_scripts(
        &mut self,
        resolve_external: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<ScriptRunReport, EmbedError> {
        const MAX_DYNAMIC_ROUNDS: usize = 128;
        let mut report = ScriptRunReport::default();
        let mut prepared = std::mem::take(&mut self.prepared_scripts);
        let mut module_index = self.module_index;
        let base_str = self
            .url_base
            .clone()
            .unwrap_or_else(|| "about:blank".to_owned());

        // Install HTMLScriptElement IDL attribute reflection (WHATWG HTML §4.12.1).
        if let Err(error) = self
            .session
            .run_script(ae_runtime::SCRIPT_ELEMENT_REFLECTION)
        {
            report.errors.push(error.to_string());
        }

        // Spec: WHATWG HTML §4.12.1 — run initial scripts in document order
        // (with deferred external & module scripts after immediate scripts),
        // then drain dynamically inserted scripts up to MAX_DYNAMIC_ROUNDS.
        for _ in 0..MAX_DYNAMIC_ROUNDS {
            let pending = self.collect_unprepared_scripts(&mut prepared)?;
            if pending.is_empty() {
                break;
            }
            self.execute_pending_scripts(
                pending,
                EMBED_SCRIPT_FUEL,
                &base_str,
                &mut module_index,
                resolve_external,
                &mut report,
            );
        }

        self.session.set_instruction_fuel(EMBED_SCRIPT_FUEL);
        if let Err(error) = self.session.fire_dom_content_loaded_and_window_load() {
            report.errors.push(error.to_string());
        }
        // Drain any dynamic scripts appended by `DOMContentLoaded` or `load` handlers.
        for _ in 0..MAX_DYNAMIC_ROUNDS {
            let pending = self.collect_unprepared_scripts(&mut prepared)?;
            if pending.is_empty() {
                break;
            }
            self.execute_pending_scripts(
                pending,
                EMBED_SCRIPT_FUEL,
                &base_str,
                &mut module_index,
                resolve_external,
                &mut report,
            );
        }
        self.prepared_scripts = prepared;
        self.module_index = module_index;
        // Record initial document `<link>` elements as already loaded before
        // post-load dynamic SPA transitions insert new route stylesheets.
        if let Some(document) = self.document.as_ref()
            && let Ok(doc) = document.try_borrow()
        {
            let mut initial_links = Vec::new();
            let _ = collect_unloaded_links(&doc, &mut self.loaded_links, &mut initial_links);
        }
        self.session.set_instruction_fuel(u64::MAX);
        Ok(report)
    }

    fn collect_unprepared_scripts(
        &self,
        prepared: &mut std::collections::HashSet<NodeSlot>,
    ) -> Result<Vec<PendingScript>, EmbedError> {
        let Some(document) = self.document.as_ref() else {
            return Err(EmbedError::Response("embed has no document".to_owned()));
        };
        let document = document
            .try_borrow()
            .map_err(|_| EmbedError::Response("document is busy".to_owned()))?;
        let mut pending = Vec::new();
        collect_pending_scripts(&document, prepared, &mut pending)?;
        Ok(pending)
    }

    fn execute_pending_scripts(
        &mut self,
        pending: Vec<PendingScript>,
        fuel: u64,
        base_str: &str,
        module_index: &mut usize,
        resolve_external: &mut dyn FnMut(&str) -> Option<String>,
        report: &mut ScriptRunReport,
    ) {
        for script in pending {
            match script {
                PendingScript::Skipped => {
                    report.skipped = report.skipped.saturating_add(1);
                }
                PendingScript::ImportMap { external, text } => {
                    if external {
                        report
                            .errors
                            .push("importmap script cannot have src attribute".to_owned());
                        continue;
                    }
                    if let Err(error) = self.session.register_import_map(&text, base_str) {
                        report.errors.push(error.to_string());
                    }
                }
                PendingScript::Inline { slot, text } => {
                    let handle = node_handle(slot);
                    self.session.set_instruction_fuel(fuel);
                    let _ = self.session.set_current_script(Some(handle));
                    report.executed = report.executed.saturating_add(1);
                    if let Err(error) = self.session.run_script(&text) {
                        report.errors.push(error.to_string());
                    }
                    let _ = self.session.set_current_script(None);
                    self.session.maybe_collect_major();
                }
                PendingScript::External { slot, src } => {
                    let handle = node_handle(slot);
                    let Some(text) = resolve_external(&src) else {
                        report.errors.push(format!("cannot load script {src}"));
                        self.session.set_instruction_fuel(fuel);
                        if let Err(error) = self.session.fire_element_error(handle) {
                            report.errors.push(error.to_string());
                        }
                        continue;
                    };
                    self.session.set_instruction_fuel(fuel);
                    let _ = self.session.set_current_script(Some(handle));
                    report.executed = report.executed.saturating_add(1);
                    if let Err(error) = self.session.run_script(&text) {
                        report.errors.push(error.to_string());
                    }
                    let _ = self.session.set_current_script(None);
                    if let Err(error) = self.session.fire_element_load(handle) {
                        report.errors.push(error.to_string());
                    }
                    self.session.maybe_collect_major();
                }
                PendingScript::ModuleInline { slot, text } => {
                    *module_index += 1;
                    let entry = format!("{base_str}#inline-module-{}", *module_index);
                    self.session.set_instruction_fuel(fuel);
                    let _ = self.session.set_current_script(None);
                    report.executed = report.executed.saturating_add(1);
                    if let Err(error) = self.session.eval_page_module(&entry, Some(&text)) {
                        report.errors.push(error.to_string());
                    }
                    let _ = self.session.fire_element_load(node_handle(slot));
                    self.session.maybe_collect_major();
                }
                PendingScript::ModuleExternal { slot, src } => {
                    let handle = node_handle(slot);
                    let resolved = ae_url::Url::parse(base_str)
                        .ok()
                        .and_then(|base| ae_url::Url::parse_with_base(&src, Some(&base)).ok())
                        .map_or_else(|| src.clone(), |u| u.href());
                    let preloaded = resolve_external(&src).or_else(|| resolve_external(&resolved));
                    self.session.set_instruction_fuel(fuel);
                    let _ = self.session.set_current_script(None);
                    report.executed = report.executed.saturating_add(1);
                    if let Err(error) = self
                        .session
                        .eval_page_module(&resolved, preloaded.as_deref())
                    {
                        report.errors.push(error.to_string());
                        let _ = self.session.fire_element_error(handle);
                    } else if let Err(error) = self.session.fire_element_load(handle) {
                        report.errors.push(error.to_string());
                    }
                    self.session.maybe_collect_major();
                }
            }
        }
    }

    /// Runs due timers and animation-frame callbacks at `now_ms`, returning
    /// whether any callback ran.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the interpreter fails.
    pub fn tick(&mut self, now_ms: i64) -> Result<bool, EmbedError> {
        self.session.tick(now_ms).map_err(EmbedError::Session)
    }

    /// Runs due timers, animation-frame callbacks, and due CSS transition /
    /// `@keyframes` animation lifecycle events at `now_ms`, returning a
    /// [`TickReport`] distinguishing callback invocation from real DOM/style/
    /// canvas/scroll mutations.
    ///
    /// Spec: WHATWG HTML §8.6, "update the rendering", CSS Animations 1 §4.2,
    /// and CSS Transitions 2 §4.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the interpreter fails.
    pub fn tick_detailed(&mut self, now_ms: i64) -> Result<TickReport, EmbedError> {
        let before_epoch = self.session.dom_mutation_epoch();
        #[allow(clippy::cast_precision_loss)]
        let now_f64 = now_ms as f64;
        if let Some(doc_ref) = &self.document
            && let Ok(doc) = doc_ref.try_borrow()
        {
            doc.advance_transition_time_ms(now_f64);
        }
        let tick_start = std::time::Instant::now();
        self.session.set_instruction_fuel(EMBED_SCRIPT_FUEL);
        self.session
            .set_task_deadline(Some(tick_start + EMBED_TICK_TASK_BUDGET));
        self.session
            .set_eval_deadline(Some(tick_start + EMBED_TICK_EVAL_BUDGET));
        let tick_result = self
            .session
            .tick_detailed(now_ms)
            .map_err(EmbedError::Session);
        self.session.set_task_deadline(None);
        self.session.set_eval_deadline(None);
        self.session.set_instruction_fuel(u64::MAX);
        let mut report = match tick_result {
            Ok(report) => report,
            Err(err) if is_eval_deadline_error(&err) => TickReport {
                ran_callbacks: true,
                dom_or_style_mutated: self.session.dom_mutation_epoch() != before_epoch,
                ..TickReport::default()
            },
            Err(err) => return Err(err),
        };
        if self.pump_storage_events()? > 0 {
            report.ran_callbacks = true;
            if self.session.dom_mutation_epoch() != before_epoch {
                report.dom_or_style_mutated = true;
            }
        }
        let fired_lifecycle = self.dispatch_document_animation_and_transition_events()?;
        if fired_lifecycle {
            report.ran_callbacks = true;
            if self.session.dom_mutation_epoch() != before_epoch {
                report.dom_or_style_mutated = true;
            }
        }
        if self.script_loader.0.is_some()
            && let Ok(dynamic) = self.drain_dynamic_scripts()
            && dynamic.executed > 0
        {
            report.ran_callbacks = true;
            if self.session.dom_mutation_epoch() != before_epoch {
                report.dom_or_style_mutated = true;
            }
        }
        if let Ok(loaded_links) = self.drain_dynamic_links()
            && loaded_links > 0
        {
            report.ran_callbacks = true;
            if self.session.dom_mutation_epoch() != before_epoch {
                report.dom_or_style_mutated = true;
            }
        }
        Ok(report)
    }

    /// Samples and dispatches due CSS `@keyframes` animation lifecycle events
    /// and queued CSS transition events when listeners or pending events exist.
    ///
    /// Spec: CSS Animations 1 §4.2 and CSS Transitions 2 §4.
    fn dispatch_document_animation_and_transition_events(&mut self) -> Result<bool, EmbedError> {
        let Some(doc_ref) = &self.document else {
            return Ok(false);
        };
        let has_anim_listeners = self.session.has_animation_event_listeners();
        let (pending_lifecycle, pending_ends, pending_anims) = {
            let Ok(doc) = doc_ref.try_borrow() else {
                return Ok(false);
            };
            let pending_any = doc.has_pending_transition_or_animation_events();
            let sample_anims =
                pending_any || has_anim_listeners || doc.has_inline_animation_event_handlers();
            let mut lifecycle = if pending_any {
                doc.drain_pending_transition_lifecycle_events()
            } else {
                Vec::new()
            };
            lifecycle.retain(|(slot, _)| doc.is_connected(*slot).unwrap_or(false));
            let mut ends = if pending_any {
                doc.drain_pending_transition_events()
            } else {
                Vec::new()
            };
            ends.retain(|(slot, _)| doc.is_connected(*slot).unwrap_or(false));
            let mut anims = if sample_anims {
                doc.drain_pending_animation_events()
            } else {
                Vec::new()
            };
            anims.retain(|(slot, _)| doc.is_connected(*slot).unwrap_or(false));
            (lifecycle, ends, anims)
        };
        let mut dispatched = false;
        for (slot, event) in pending_lifecycle {
            self.session
                .fire_transition_event(
                    node_handle(slot),
                    event.kind.type_name(),
                    &event.property,
                    event.elapsed_seconds,
                    &event.pseudo_element,
                )
                .map_err(EmbedError::Session)?;
            dispatched = true;
        }
        for (slot, event) in pending_ends {
            self.session
                .fire_transition_end(
                    node_handle(slot),
                    &event.property,
                    event.elapsed_seconds,
                    &event.pseudo_element,
                )
                .map_err(EmbedError::Session)?;
            dispatched = true;
        }
        if !pending_anims.is_empty() {
            let batch: Vec<(u64, &str, &str, f64, &str)> = pending_anims
                .iter()
                .map(|(slot, event)| {
                    (
                        node_handle(*slot),
                        event.kind.type_name(),
                        event.animation_name.as_str(),
                        event.elapsed_seconds,
                        event.pseudo_element.as_str(),
                    )
                })
                .collect();
            self.session
                .fire_animation_events_batch(&batch)
                .map_err(EmbedError::Session)?;
            dispatched = true;
        }
        Ok(dispatched)
    }

    /// Earliest host timestamp (in milliseconds) at which this embed next
    /// needs a wakeup for pending `requestAnimationFrame` callbacks, active
    /// CSS transitions, pending lifecycle events, exact CSS `@keyframes`
    /// lifecycle event boundaries (when `animation*` listeners exist), or
    /// queued timers; returns `None` when completely idle.
    ///
    /// Visual CSS `@keyframes` painting is driven separately by the shell's
    /// animation pacer, so pages with infinite CSS animations and no
    /// `animation*` event listeners never wake the timer loop.
    pub fn next_wake_deadline_ms(&mut self, now_ms: i64) -> Option<i64> {
        let mut earliest = self.session.next_wake_deadline_ms(now_ms);
        let has_anim_listeners = self.session.has_animation_event_listeners();
        if let Some(doc_ref) = &self.document
            && let Ok(document) = doc_ref.try_borrow()
        {
            if document.has_active_transitions()
                || document.has_pending_transition_or_animation_events()
            {
                earliest = Some(earliest.map_or(now_ms, |d| d.min(now_ms)));
            } else if (has_anim_listeners || document.has_inline_animation_event_handlers())
                && let Some(anim_deadline) = document.next_animation_event_deadline_ms()
            {
                let clamped = anim_deadline.max(now_ms);
                earliest = Some(earliest.map_or(clamped, |d| d.min(clamped)));
            }
        }
        earliest
    }

    /// Fires one host-generated mouse event at `slot` and reports whether the
    /// event's default action may proceed (`false` means a listener called
    /// `preventDefault`).
    ///
    /// Spec: UI Events §3.2/§5.3, WHATWG DOM §2.9, WHATWG HTML §6.5. The
    /// caller runs the activation behavior (following a link, toggling a
    /// control) when this returns `true`.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the session has no document or a listener
    /// throws.
    pub fn fire_mouse_event(
        &mut self,
        slot: NodeSlot,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
        button: u16,
    ) -> Result<bool, EmbedError> {
        self.run_trusted_event(|session| {
            session.fire_mouse_event(node_handle(slot), kind, client_x, client_y, button)
        })
    }

    fn run_trusted_event(
        &mut self,
        fire: impl FnOnce(&mut Session) -> Result<bool, SessionError>,
    ) -> Result<bool, EmbedError> {
        let event_start = std::time::Instant::now();
        self.session.set_instruction_fuel(EMBED_SCRIPT_FUEL);
        self.session
            .set_eval_deadline(Some(event_start + EMBED_CLICK_EVAL_BUDGET));
        let dispatch_result = fire(&mut self.session).map_err(EmbedError::Session);
        self.session.set_eval_deadline(None);
        self.session.set_instruction_fuel(u64::MAX);
        let allowed = match dispatch_result {
            Ok(allowed) => allowed,
            Err(err) if is_eval_deadline_error(&err) => true,
            Err(err) => return Err(err),
        };
        if self.script_loader.0.is_some() {
            let _ = self.drain_dynamic_scripts();
        } else {
            let _ = self.drain_dynamic_links();
        }
        Ok(allowed)
    }

    /// The node native input at the viewport point `(x, y)` goes to: the one
    /// `elementFromPoint` hits, inside shadow trees too.
    ///
    /// Spec: CSSOM View §5.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the document cannot be laid out.
    pub fn element_at(&mut self, x: f64, y: f64) -> Result<Option<ae_base::NodeSlot>, EmbedError> {
        let handle = self
            .session
            .input_target_at(x, y)
            .map_err(EmbedError::Session)?;
        Ok(handle.map(node_slot))
    }

    /// Returns a trusted [`InputEventSink`] backed directly by `ae-js-vm`
    /// host-event dispatch (zero JS `eval`), guarded by `EMBED_SCRIPT_FUEL`
    /// and `EMBED_CLICK_EVAL_BUDGET`.
    pub fn input_sink(&mut self) -> EmbedInputSink<'_> {
        EmbedInputSink { embed: self }
    }

    /// Traverses the realm's same-document `window.history` session stack by
    /// `delta` (e.g. `-1` for Back, `1` for Forward), dispatching `popstate`
    /// (and `hashchange` when the fragment changes) per WHATWG HTML §7.4.6.
    ///
    /// Returns `Ok(true)` when the in-realm history index moved, or `Ok(false)`
    /// when `delta` is out of range for the same-document history stack.
    ///
    /// # Errors
    /// Returns [`EmbedError`] when evaluating the history traversal fails.
    pub fn history_go(&mut self, delta: i32) -> Result<bool, EmbedError> {
        let before = self.eval_js("window.location.href")?;
        let start = std::time::Instant::now();
        self.session.set_instruction_fuel(EMBED_SCRIPT_FUEL);
        self.session
            .set_eval_deadline(Some(start + EMBED_CLICK_EVAL_BUDGET));
        let expr = format!("(function(){{ history.go({delta}); return window.location.href; }})()");
        let outcome = self.eval_js(&expr);
        self.session.set_eval_deadline(None);
        self.session.set_instruction_fuel(u64::MAX);
        let after = match outcome {
            Ok(href) => href,
            Err(err) if is_eval_deadline_error(&err) => self.eval_js("window.location.href")?,
            Err(err) => return Err(err),
        };
        if self.script_loader.0.is_some() {
            let _ = self.drain_dynamic_scripts();
        }
        Ok(after != before)
    }

    /// Rebuilds the accessibility snapshot from the live document.
    ///
    /// Walks the document tree and records one snapshot node per element
    /// (`element_local_name` plus every attribute) and text node (`#text`
    /// plus character data). Document, doctype, and comment nodes structure
    /// the walk but contribute no node.
    ///
    /// Spec: WHATWG DOM §4 (node types) feeding the HTML-AAM name computation.
    ///
    /// # Errors
    /// The session has no document, the document is borrowed elsewhere, or
    /// the rebuilt snapshot is rejected.
    pub fn sync_snapshot_from_document(&mut self) -> Result<(), EmbedError> {
        let Some(document) = self.document.as_ref() else {
            return Err(EmbedError::Response("embed has no document".to_owned()));
        };
        let borrowed = document
            .try_borrow()
            .map_err(|_| EmbedError::Response("document is busy".to_owned()))?;
        let (nodes, _) = snapshot_nodes_with_slots(&borrowed).map_err(EmbedError::Document)?;
        drop(borrowed);
        self.snapshot = Snapshot::new(nodes).map_err(EmbedError::Snapshot)?;
        Ok(())
    }

    /// Current accessibility [`Snapshot`] synchronized from the live document.
    #[must_use]
    pub const fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Full [`AccessibleNode`] hierarchy computed from the current snapshot.
    #[must_use]
    pub fn accessibility_tree(&self) -> Vec<AccessibleNode> {
        accessibility_tree(&self.snapshot)
    }

    /// Recomputes the [`AccessibleNode`] tree alongside the 1-to-1 mapping from
    /// snapshot node id (`AccessibleNode::id`) to the live DOM [`NodeSlot`].
    ///
    /// # Errors
    /// Returns [`EmbedError`] when the session has no document, the document is
    /// busy, or snapshot construction fails.
    pub fn accessibility_tree_with_slots(
        &self,
    ) -> Result<(Vec<AccessibleNode>, BTreeMap<u32, NodeSlot>), EmbedError> {
        let Some(document) = self.document.as_ref() else {
            return Err(EmbedError::Response("embed has no document".to_owned()));
        };
        let borrowed = document
            .try_borrow()
            .map_err(|_| EmbedError::Response("document is busy".to_owned()))?;
        let (nodes, slots) = snapshot_nodes_with_slots(&borrowed).map_err(EmbedError::Document)?;
        drop(borrowed);
        let snapshot = Snapshot::new(nodes).map_err(EmbedError::Snapshot)?;
        Ok((accessibility_tree(&snapshot), slots))
    }

    /// Accessible names from [`accessibility_tree`], in tree order.
    ///
    /// Names follow the last [`sync_snapshot_from_document`](Self::sync_snapshot_from_document)
    /// sync. A freshly navigated document reports no names until it syncs;
    /// [`sdk::WebView::navigate_html`] syncs on every navigation.
    #[must_use]
    pub fn accessible_names(&self) -> Vec<String> {
        let mut pending = accessibility_tree(&self.snapshot);
        pending.reverse();
        let mut names = Vec::new();
        while let Some(node) = pending.pop() {
            let AccessibleNode { name, children, .. } = node;
            names.push(name);
            for child in children.into_iter().rev() {
                pending.push(child);
            }
        }
        names
    }
}

/// Report from [`Embed::run_document_scripts`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptRunReport {
    /// Classic scripts evaluated.
    pub executed: usize,
    /// Script elements deliberately not run (module script, data block, or a
    /// script inside a `<template>`).
    pub skipped: usize,
    /// Failures in document order: an unloadable `src`, a syntax error, or a
    /// thrown exception. A failing script does not stop later ones.
    pub errors: Vec<String>,
}

/// One script element found in the document, in tree order.
enum PendingScript {
    /// Inline classic source text.
    Inline { slot: NodeSlot, text: String },
    /// External classic `src`, resolved by the caller's loader.
    External { slot: NodeSlot, src: String },
    /// `<script type="importmap">` JSON block (WHATWG HTML §8.1.6.5).
    ImportMap { external: bool, text: String },
    /// Inline `<script type="module">` source text.
    ModuleInline { slot: NodeSlot, text: String },
    /// External `<script type="module" src="...">`.
    ModuleExternal { slot: NodeSlot, src: String },
    /// A script this tier skips (`nomodule` or non-JS data block).
    Skipped,
}

struct LiveDocument {
    /// The document node's handle, captured once at installation.
    root: u64,
    document: DocumentRef,
    /// A second handle to the same host the realm owns, so the bridge answers
    /// queries and mutations through the identical tree.
    host: RuntimeDomHost,
}

impl DocumentBridge for LiveDocument {
    fn document(&mut self) -> u64 {
        self.root
    }

    fn node(&mut self, handle: u64) -> Result<RuntimeNode, DomHostError> {
        let document = self
            .document
            .try_borrow()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        runtime_node(&document, handle)
    }

    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
        self.host.query_selector(scope, selector)
    }

    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
        self.host.query_selector_all(scope, selector)
    }

    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.host.outer_html(handle)
    }

    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError> {
        self.host.set_attribute(handle, name, value)
    }

    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        self.host.parent(handle)
    }

    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
        self.host.remove_child(parent, child)
    }
}

/// Reads one runtime node through the WHATWG accessors the devtools mapping
/// needs. Spec: WHATWG DOM §4.4 (`nodeType`, `nodeName`, `nodeValue`,
/// `childNodes`) and §4.6 (`localName`, attributes).
fn runtime_node(document: &Document, handle: u64) -> Result<RuntimeNode, DomHostError> {
    let slot = node_slot(handle);
    let node_type = document.node_type(slot).map_err(dom_host_error)?;
    let node_name = document.node_name(slot).map_err(dom_host_error)?;
    let local_name = if node_type == 1 {
        Some(
            document
                .element_local_name(slot)
                .map_err(dom_host_error)?
                .to_owned(),
        )
    } else {
        None
    };
    let node_value = match node_type {
        3 | 8 => Some(
            document
                .character_data(slot)
                .map_err(dom_host_error)?
                .to_owned(),
        ),
        _ => None,
    };
    let attributes = if node_type == 1 {
        document
            .attribute_pairs_ns(slot)
            .map_err(dom_host_error)?
            .into_iter()
            .map(|attribute| (attribute.name, attribute.value))
            .collect()
    } else {
        Vec::new()
    };
    let mut children = Vec::new();
    let mut child = document.first_child(slot).map_err(dom_host_error)?;
    while let Some(node) = child {
        children.push(node_handle(node));
        child = document.next_sibling(node).map_err(dom_host_error)?;
    }
    Ok(RuntimeNode {
        node_type,
        node_name,
        local_name,
        node_value,
        attributes,
        children,
    })
}

/// Trusted [`InputEventSink`] delegating directly to `ae-js-vm` host-event
/// dispatch without evaluating JavaScript.
#[derive(Debug)]
pub struct EmbedInputSink<'a> {
    embed: &'a mut Embed,
}

impl InputEventSink for EmbedInputSink<'_> {
    fn pointer_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        event: &NativePointerEvent,
        related_target: Option<NodeSlot>,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, String> {
        let coalesced: Vec<_> = event
            .coalesced
            .iter()
            .copied()
            .map(to_vm_pointer_sample)
            .collect();
        let predicted: Vec<_> = event
            .predicted
            .iter()
            .copied()
            .map(to_vm_pointer_sample)
            .collect();
        self.embed
            .run_trusted_event(|session| {
                session.fire_pointer_event(
                    node_handle(target),
                    HostPointerData {
                        type_name,
                        pointer_id: event.pointer_id,
                        pointer_type: event.pointer_type.as_str(),
                        sample: to_vm_pointer_sample(event.sample),
                        width: 1.0,
                        height: 1.0,
                        button: event.button,
                        buttons: event.buttons,
                        detail: u32::from(event.click_count),
                        modifiers: to_vm_modifiers(event.modifiers),
                        is_primary: event.is_primary,
                        bubbles,
                        cancelable,
                        related_target: related_target.map(node_handle),
                        coalesced: &coalesced,
                        predicted: &predicted,
                    },
                )
            })
            .map_err(|err| err.to_string())
    }

    fn mouse_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        x: f64,
        y: f64,
        button: i32,
        buttons: u16,
        detail: u32,
        modifiers: InputModifiers,
        related_target: Option<NodeSlot>,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, String> {
        self.embed
            .run_trusted_event(|session| {
                session.fire_mouse_event_with(
                    node_handle(target),
                    HostMouseData {
                        type_name,
                        client_x: x,
                        client_y: y,
                        button,
                        buttons,
                        detail,
                        modifiers: to_vm_modifiers(modifiers),
                        bubbles,
                        cancelable,
                        related_target: related_target.map(node_handle),
                    },
                )
            })
            .map_err(|err| err.to_string())
    }

    fn wheel_event(&mut self, target: NodeSlot, event: &NativeWheelEvent) -> Result<bool, String> {
        self.embed
            .run_trusted_event(|session| {
                session.fire_wheel_event(
                    node_handle(target),
                    HostWheelData {
                        client_x: event.x,
                        client_y: event.y,
                        delta_x: event.dx,
                        delta_y: event.dy,
                        delta_z: event.dz,
                        delta_mode: event.delta_mode as u32,
                        modifiers: to_vm_modifiers(event.modifiers),
                    },
                )
            })
            .map_err(|err| err.to_string())
    }

    fn key_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        event: &NativeKeyEvent,
    ) -> Result<bool, String> {
        self.embed
            .run_trusted_event(|session| {
                session.fire_key_event(
                    node_handle(target),
                    HostKeyData {
                        type_name,
                        key: &event.key,
                        code: &event.code,
                        repeat: event.repeat,
                        is_composing: event.is_composing,
                        modifiers: to_vm_modifiers(event.modifiers),
                    },
                )
            })
            .map_err(|err| err.to_string())
    }

    fn composition_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        data: &str,
    ) -> Result<bool, String> {
        self.embed
            .run_trusted_event(|session| {
                session.fire_composition_event(
                    node_handle(target),
                    HostCompositionData { type_name, data },
                )
            })
            .map_err(|err| err.to_string())
    }

    fn input_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        data: Option<&str>,
        input_type: &str,
        is_composing: bool,
        cancelable: bool,
    ) -> Result<bool, String> {
        self.embed
            .run_trusted_event(|session| {
                session.fire_input_event(
                    node_handle(target),
                    HostInputEventData {
                        type_name,
                        data,
                        input_type,
                        is_composing,
                        cancelable,
                    },
                )
            })
            .map_err(|err| err.to_string())
    }

    fn text_selection(&mut self, target: NodeSlot) -> Result<Option<TextSelection>, String> {
        let recorded = self
            .embed
            .session
            .text_selection(node_handle(target))
            .map_err(|err| err.to_string())?;
        Ok(recorded.map(|(start, end, backward)| TextSelection {
            start,
            end,
            backward,
        }))
    }

    fn set_text_selection(
        &mut self,
        target: NodeSlot,
        selection: TextSelection,
    ) -> Result<(), String> {
        self.embed
            .session
            .set_text_selection(
                node_handle(target),
                selection.start,
                selection.end,
                selection.backward,
            )
            .map_err(|err| err.to_string())
    }

    fn focus_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        bubbles: bool,
        related_target: Option<NodeSlot>,
    ) -> Result<(), String> {
        self.embed
            .run_trusted_event(|session| {
                session
                    .fire_focus_event(
                        node_handle(target),
                        HostFocusData {
                            type_name,
                            bubbles,
                            related_target: related_target.map(node_handle),
                        },
                    )
                    .map(|()| true)
            })
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    fn touch_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        lists: ae_runtime::input::TouchLists<'_>,
        modifiers: InputModifiers,
        cancelable: bool,
    ) -> Result<bool, String> {
        let map_pts = |pts: &[(NodeSlot, NativeTouchPoint)]| -> Vec<HostTouchPoint> {
            pts.iter()
                .map(|&(slot, pt)| HostTouchPoint {
                    identifier: pt.id,
                    target: node_handle(slot),
                    client_x: pt.x,
                    client_y: pt.y,
                    radius_x: pt.radius_x,
                    radius_y: pt.radius_y,
                    rotation_angle: pt.rotation_angle,
                    force: pt.force,
                })
                .collect()
        };
        let t = map_pts(lists.touches);
        let tt = map_pts(lists.target_touches);
        let ct = map_pts(lists.changed_touches);
        self.embed
            .run_trusted_event(|session| {
                session.fire_touch_event(
                    node_handle(target),
                    HostTouchData {
                        type_name,
                        touches: &t,
                        target_touches: &tt,
                        changed_touches: &ct,
                        modifiers: to_vm_modifiers(modifiers),
                        cancelable,
                    },
                )
            })
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
fn evaluated_value(response: &str) -> Result<String, EmbedError> {
    let value = json::parse(response).map_err(|error| EmbedError::Response(error.to_string()))?;
    interpret(&value)
}

#[cfg(test)]
fn interpret(value: &Json) -> Result<String, EmbedError> {
    if let Some(error) = value.field("error") {
        let message = error
            .field("message")
            .and_then(Json::as_str)
            .unwrap_or("protocol error");
        return Err(EmbedError::Protocol(message.to_owned()));
    }
    let Some(result) = value.field("result") else {
        return Err(EmbedError::Response(
            "cdp response is missing result".to_owned(),
        ));
    };
    if let Some(details) = result.field("exceptionDetails") {
        return Err(EmbedError::Exception(exception_text(details)));
    }
    let Some(remote) = result.field("result") else {
        return Err(EmbedError::Response(
            "cdp response is missing remote object".to_owned(),
        ));
    };
    if remote.field("subtype").and_then(Json::as_str) == Some("error") {
        return Err(EmbedError::Exception(description_text(remote)));
    }
    if let Some(description) = remote.field("description").and_then(Json::as_str) {
        return Ok(description.to_owned());
    }
    if let Some(token) = remote.field("unserializableValue").and_then(Json::as_str) {
        return Ok(token.to_owned());
    }
    match remote.field("value") {
        Some(Json::String(text) | Json::Number(text)) => Ok(text.clone()),
        Some(Json::Bool(true)) => Ok("true".to_owned()),
        Some(Json::Bool(false)) => Ok("false".to_owned()),
        Some(Json::Null) => Ok("null".to_owned()),
        Some(Json::Array(_) | Json::Object(_)) | None => Err(EmbedError::Response(
            "cdp remote object has no description or value".to_owned(),
        )),
    }
}

#[cfg(test)]
fn exception_text(details: &Json) -> String {
    details
        .field("text")
        .and_then(Json::as_str)
        .unwrap_or("evaluation exception")
        .to_owned()
}

/// Walks `document` and records one snapshot node per element and text node,
/// together with the 1-to-1 [`NodeSlot`] map.
///
/// Elements keep their local name and every attribute; text nodes keep their
/// character data under `#text`. All other node types only forward their
/// parent link to their children. Ids start at 1 (0 is reserved) in
/// document order, so every parent precedes its children.
fn snapshot_nodes_with_slots(
    document: &Document,
) -> Result<(Vec<SnapshotNode>, BTreeMap<u32, NodeSlot>), DomError> {
    let mut nodes = Vec::new();
    let mut slots = BTreeMap::new();
    let mut stack = vec![(document.root(), None)];
    let mut next_id: u32 = 1;
    while let Some((slot, parent)) = stack.pop() {
        let mut children = Vec::new();
        let mut child = document.first_child(slot)?;
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node)?;
        }
        let id = next_id;
        next_id = next_id.saturating_add(1);
        match document.node_type(slot)? {
            1 => {
                let local_name = document.element_local_name(slot)?.to_owned();
                let mut attributes = Vec::new();
                for attribute in document.attribute_pairs_ns(slot)? {
                    attributes.push(Attribute {
                        name: attribute.name,
                        value: attribute.value,
                    });
                }
                slots.insert(id, slot);
                nodes.push(SnapshotNode {
                    id,
                    parent,
                    local_name,
                    attributes,
                    text: String::new(),
                });
                for node in children.into_iter().rev() {
                    stack.push((node, Some(id)));
                }
            }
            3 => {
                slots.insert(id, slot);
                nodes.push(SnapshotNode {
                    id,
                    parent,
                    local_name: "#text".to_owned(),
                    attributes: Vec::new(),
                    text: document.character_data(slot)?.to_owned(),
                });
            }
            _ => {
                for node in children.into_iter().rev() {
                    stack.push((node, parent));
                }
            }
        }
    }
    Ok((nodes, slots))
}

#[cfg(test)]
fn description_text(remote: &Json) -> String {
    remote
        .field("description")
        .and_then(Json::as_str)
        .unwrap_or("evaluation exception")
        .to_owned()
}

/// The HTML spec's "JavaScript MIME type" essence list (WHATWG HTML §4.12.1).
fn is_javascript_mime(value: &str) -> bool {
    matches!(
        value,
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

/// Collects the document's classic scripts in tree order.
///
/// Spec: WHATWG HTML §4.12.1 (script element processing). A `<template>`'s
/// contents never run; a `type` that is neither absent, empty, nor a
/// JavaScript MIME type is a data block (module scripts included) and is
/// reported as skipped rather than executed.
fn collect_pending_scripts(
    document: &Document,
    prepared: &mut std::collections::HashSet<NodeSlot>,
    out: &mut Vec<PendingScript>,
) -> Result<(), EmbedError> {
    let mut import_maps = Vec::new();
    let mut immediate = Vec::new();
    let mut deferred = Vec::new();
    let mut modules = Vec::new();
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        let is_element = document.node_type(slot).map_err(EmbedError::Document)? == 1;
        if is_element {
            let name = document
                .element_local_name(slot)
                .map_err(EmbedError::Document)?;
            if name == "template" {
                continue;
            }
            if name == "script" {
                if !prepared.insert(slot) {
                    continue;
                }
                let raw_type = document
                    .attribute(slot, "type")
                    .map_err(EmbedError::Document)?
                    .map(|v| {
                        v.split(';')
                            .next()
                            .unwrap_or_default()
                            .trim()
                            .to_ascii_lowercase()
                    });
                let has_nomodule = document
                    .attribute(slot, "nomodule")
                    .map_err(EmbedError::Document)?
                    .is_some();
                let has_defer = document
                    .attribute(slot, "defer")
                    .map_err(EmbedError::Document)?
                    .is_some();
                let has_async = document
                    .attribute(slot, "async")
                    .map_err(EmbedError::Document)?
                    .is_some();
                let src = document
                    .attribute(slot, "src")
                    .map_err(EmbedError::Document)?
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                match raw_type.as_deref() {
                    Some("importmap") => {
                        let text = document.text_content(slot).map_err(EmbedError::Document)?;
                        import_maps.push(PendingScript::ImportMap {
                            external: src.is_some(),
                            text,
                        });
                    }
                    Some("module") => {
                        // Spec: WHATWG HTML §4.12.1.1 & §8.1.6.5 — register
                        // import maps and execute parser-blocking inline
                        // scripts (e.g. Next.js RSC `self.__next_f` payloads)
                        // before evaluating deferred or `async` module graphs,
                        // matching `ae-runtime` (`run_all_scripts_with`).
                        let item = if let Some(src) = src {
                            PendingScript::ModuleExternal { slot, src }
                        } else {
                            let text = document.text_content(slot).map_err(EmbedError::Document)?;
                            PendingScript::ModuleInline { slot, text }
                        };
                        modules.push(item);
                    }
                    t if t.is_none_or(|e| e.is_empty() || is_javascript_mime(e)) => {
                        push_classic_script(
                            document,
                            slot,
                            src,
                            has_nomodule,
                            has_defer,
                            has_async,
                            &mut immediate,
                            &mut deferred,
                        )?;
                    }
                    _ => {
                        immediate.push(PendingScript::Skipped);
                    }
                }
                continue;
            }
        }
        let mut child = document.first_child(slot).map_err(EmbedError::Document)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).map_err(EmbedError::Document)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    out.extend(import_maps);
    out.extend(immediate);
    out.extend(deferred);
    out.extend(modules);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_classic_script(
    document: &Document,
    slot: ae_base::NodeSlot,
    src: Option<String>,
    has_nomodule: bool,
    has_defer: bool,
    has_async: bool,
    out: &mut Vec<PendingScript>,
    deferred: &mut Vec<PendingScript>,
) -> Result<(), EmbedError> {
    if has_nomodule {
        out.push(PendingScript::Skipped);
    } else if let Some(src) = src {
        // Spec: WHATWG HTML §4.12.1.1 — external `defer` and `async` classic
        // scripts do not block inline document scripts (such as Next.js App
        // Router flight payload `<script>` blocks at the end of `<body>`).
        if has_defer || has_async {
            deferred.push(PendingScript::External { slot, src });
        } else {
            out.push(PendingScript::External { slot, src });
        }
    } else {
        let text = document.text_content(slot).map_err(EmbedError::Document)?;
        out.push(PendingScript::Inline { slot, text });
    }
    Ok(())
}

/// Collects connected HTML `<link href="...">` elements with `rel` containing
/// `preload` or `modulepreload` (excluding `stylesheet`, which `RuntimeDomHost`
/// already loads and dispatches per WHATWG HTML §4.2.4.11) that have not yet
/// had their `load` event recorded (WHATWG HTML §4.2.4).
fn collect_unloaded_links(
    document: &Document,
    seen: &mut std::collections::HashSet<NodeSlot>,
    out: &mut Vec<NodeSlot>,
) -> Result<(), EmbedError> {
    let mut stack = vec![document.root()];
    while let Some(slot) = stack.pop() {
        let node_type = document.node_type(slot).map_err(EmbedError::Document)?;
        if node_type == 1 {
            let local = document
                .element_local_name(slot)
                .map_err(EmbedError::Document)?;
            if local.eq_ignore_ascii_case("template") {
                continue;
            }
            if local.eq_ignore_ascii_case("link")
                && let Some(href) = document
                    .attribute(slot, "href")
                    .map_err(EmbedError::Document)?
                && !href.trim().is_empty()
                && let Some(rel) = document
                    .attribute(slot, "rel")
                    .map_err(EmbedError::Document)?
            {
                let mut is_preload = false;
                let mut is_stylesheet = false;
                for tok in rel.split_ascii_whitespace() {
                    if tok.eq_ignore_ascii_case("stylesheet") {
                        is_stylesheet = true;
                    } else if tok.eq_ignore_ascii_case("preload")
                        || tok.eq_ignore_ascii_case("modulepreload")
                    {
                        is_preload = true;
                    }
                }
                if is_preload && !is_stylesheet && seen.insert(slot) {
                    out.push(slot);
                }
            }
        }
        let mut child = document.first_child(slot).map_err(EmbedError::Document)?;
        let mut children = Vec::new();
        while let Some(node) = child {
            children.push(node);
            child = document.next_sibling(node).map_err(EmbedError::Document)?;
        }
        for node in children.into_iter().rev() {
            stack.push(node);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::json::Json;
    use super::{ABI_VERSION, Embed, EmbedError, GcConfig, ScriptTier, evaluated_value};
    use ae_a11y::{Attribute, Snapshot, SnapshotNode};
    use ae_runtime::host_can_publish_native;

    fn button_snapshot(label: &str) -> Result<Embed, EmbedError> {
        let nodes = vec![
            SnapshotNode {
                id: 1,
                parent: None,
                local_name: "button".to_owned(),
                attributes: vec![Attribute {
                    name: "aria-label".to_owned(),
                    value: label.to_owned(),
                }],
                text: String::new(),
            },
            SnapshotNode {
                id: 2,
                parent: Some(1),
                local_name: "#text".to_owned(),
                attributes: Vec::new(),
                text: "Click".to_owned(),
            },
        ];
        let snapshot = Snapshot::new(nodes).map_err(EmbedError::Snapshot)?;
        Embed::new(snapshot)
    }

    fn parsed(message: &str) -> Result<Json, String> {
        super::json::parse(message).map_err(|error| error.to_string())
    }

    fn field<'value>(value: &'value Json, name: &str) -> Result<&'value Json, String> {
        value
            .field(name)
            .ok_or_else(|| format!("missing {name} in {value:?}"))
    }

    fn child(value: &Json, index: usize) -> Result<&Json, String> {
        match field(value, "children")? {
            Json::Array(children) => children
                .get(index)
                .ok_or_else(|| format!("missing child {index} in {value:?}")),
            other => Err(format!("children is not an array: {other:?}")),
        }
    }

    fn text_field(value: &Json, name: &str) -> Result<String, String> {
        match field(value, name)? {
            Json::String(text) | Json::Number(text) => Ok(text.clone()),
            other => Err(format!("{name} is not text in {value:?} ({other:?})")),
        }
    }

    fn document_root(message: &str) -> Result<Json, String> {
        let response = parsed(message)?;
        let result = field(&response, "result")?;
        field(result, "root").cloned()
    }

    #[test]
    fn abi_version_is_three() {
        assert_eq!(ABI_VERSION, 3);
    }

    #[test]
    fn document_is_a_live_global_in_the_session_realm() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        let tag = embed
            .eval_js("document.documentElement.tagName")
            .map_err(|error| error.to_string())?;
        assert_eq!(tag, "HTML");
        let created = embed
            .eval_js("document.body.appendChild(document.createElement('p')).tagName")
            .map_err(|error| error.to_string())?;
        assert_eq!(created, "P");
        let document = embed.document().ok_or("no live document")?;
        let body = document
            .first_child(document.root())
            .map_err(|error| error.to_string())?
            .and_then(|html| document.first_child(html).ok().flatten())
            .ok_or("missing body")?;
        let first = document
            .first_child(body)
            .map_err(|error| error.to_string())?;
        assert!(
            first.is_some(),
            "script mutation reached the shared document"
        );
        Ok(())
    }

    #[test]
    fn dom_get_document_reports_the_live_runtime_tree() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        embed
            .eval_js(
                "const paragraph = document.createElement('p'); \
                 paragraph.setAttribute('id', 'go'); \
                 paragraph.textContent = 'Click'; \
                 document.body.appendChild(paragraph); \
                 'ok'",
            )
            .map_err(|error| error.to_string())?;
        let root = document_root(&embed.cdp(r#"{"id":1,"method":"DOM.getDocument"}"#))?;
        assert_eq!(text_field(&root, "nodeName")?, "#document");
        assert_eq!(text_field(&root, "nodeType")?, "9");

        let html = child(&root, 0)?;
        assert_eq!(text_field(html, "nodeName")?, "HTML");
        assert_eq!(text_field(html, "localName")?, "html");

        let body = child(html, 0)?;
        assert_eq!(text_field(body, "nodeName")?, "BODY");

        let paragraph = child(body, 0)?;
        assert_eq!(text_field(paragraph, "nodeName")?, "P");
        assert_eq!(text_field(paragraph, "localName")?, "p");
        assert_eq!(
            field(paragraph, "attributes")?,
            &Json::Array(vec![
                Json::String("id".to_owned()),
                Json::String("go".to_owned()),
            ])
        );

        let text = child(paragraph, 0)?;
        assert_eq!(text_field(text, "nodeName")?, "#text");
        assert_eq!(text_field(text, "nodeType")?, "3");
        assert_eq!(text_field(text, "nodeValue")?, "Click");
        Ok(())
    }

    #[test]
    fn dom_get_document_reflects_later_mutations() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        embed
            .eval_js("document.body.appendChild(document.createElement('p')); 'ok'")
            .map_err(|error| error.to_string())?;
        let first = document_root(&embed.cdp(r#"{"id":2,"method":"DOM.getDocument"}"#))?;
        let body = child(child(&first, 0)?, 0)?;
        assert_eq!(text_field(body, "childNodeCount")?, "1");

        embed
            .eval_js("document.body.appendChild(document.createElement('section')); 'ok'")
            .map_err(|error| error.to_string())?;
        let second = document_root(&embed.cdp(r#"{"id":3,"method":"DOM.getDocument"}"#))?;
        let body = child(child(&second, 0)?, 0)?;
        assert_eq!(text_field(body, "childNodeCount")?, "2");
        assert_eq!(text_field(child(body, 0)?, "nodeName")?, "P");
        assert_eq!(text_field(child(body, 1)?, "nodeName")?, "SECTION");
        Ok(())
    }

    #[test]
    fn array_from_keeps_results_across_evaluations_on_both_heap_sizes() -> Result<(), EmbedError> {
        let small = GcConfig {
            reserved_bytes: 2 * 1024 * 1024,
            nursery_semi_space_bytes: 32 * 1024,
            ..GcConfig::default()
        };
        for config in [GcConfig::default(), small] {
            let mut embed = if config == small {
                Embed::with_gc_config(
                    Snapshot::new(Vec::new()).map_err(EmbedError::Snapshot)?,
                    config,
                )?
            } else {
                Embed::empty()?
            };
            let before = embed.heap_stats();
            assert_eq!(before.reserved_bytes, config.reserved_bytes);
            assert!(before.committed_bytes < before.reserved_bytes);
            assert_eq!(
                embed.eval_js(
                    r#"let a = Array.from({length:512}, () => "".padStart(2,"0")); a.length"#
                )?,
                "512"
            );
            let after = embed.heap_stats();
            if config == small {
                assert!(after.minor_collections > before.minor_collections);
            }
            assert_eq!(embed.eval_js("a.join('')")?, "00".repeat(512));
        }
        Ok(())
    }

    #[test]
    fn page_scripts_run_and_host_clicks_reach_their_listeners() -> Result<(), EmbedError> {
        use ae_js_vm::HostMouseEvent;

        let mut embed = Embed::empty()?;
        embed.load_html(
            "<!doctype html><html><head><title>t</title></head><body>\
             <button id=\"b\">go</button>\
             <button id=\"c\">cancel</button>\
             <script>\
               window.hits = 0;\
               window.trusted = null;\
               window.micro = 0;\
               document.getElementById('b').addEventListener('click', function (e) {\
                 window.hits += 1;\
                 window.trusted = e.isTrusted;\
                 Promise.resolve().then(function () { window.micro += 1; });\
               });\
               document.getElementById('c').addEventListener('click', function (e) {\
                 e.preventDefault();\
               });\
             </script></body></html>",
        )?;
        let mut no_external = |_src: &str| None;
        let report = embed.run_document_scripts(&mut no_external)?;
        assert_eq!(report.executed, 1, "one inline classic script");
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.skipped, 0);
        assert_eq!(embed.eval_js("String(window.hits)")?, "0");

        let (button, cancel) = {
            let document = embed
                .document()
                .ok_or_else(|| EmbedError::Response("no document".to_owned()))?;
            let button = document
                .get_element_by_id("b")
                .map_err(EmbedError::Document)?
                .ok_or_else(|| EmbedError::Response("button missing".to_owned()))?;
            let cancel = document
                .get_element_by_id("c")
                .map_err(EmbedError::Document)?
                .ok_or_else(|| EmbedError::Response("cancel button missing".to_owned()))?;
            (button, cancel)
        };

        // A host click is trusted, bubbles, and drains microtasks it queued.
        assert!(embed.fire_mouse_event(button, HostMouseEvent::Click, 12.0, 34.0, 0)?);
        assert_eq!(embed.eval_js("String(window.hits)")?, "1");
        assert_eq!(embed.eval_js("String(window.trusted)")?, "true");
        assert_eq!(embed.eval_js("String(window.micro)")?, "1");

        // A listener that prevents the default suppresses activation.
        assert!(!embed.fire_mouse_event(cancel, HostMouseEvent::Click, 0.0, 0.0, 0)?);

        // A second load replaces the tree but keeps the realm's globals, and
        // the new document's script runs against the new tree.
        embed.load_html(
            "<!doctype html><html><body><script>window.second = (window.hits || 0) + 1;</script></body></html>",
        )?;
        let report = embed.run_document_scripts(&mut no_external)?;
        assert_eq!(report.executed, 1);
        assert_eq!(embed.eval_js("String(window.second)")?, "2");
        Ok(())
    }

    #[test]
    fn inline_event_handler_content_attributes_fire_and_cancel() -> Result<(), EmbedError> {
        use ae_js_vm::HostMouseEvent;

        let mut embed = Embed::empty()?;
        embed.load_html(
            "<!doctype html><html><body>\
             <button id=\"a\" onclick=\"window.inlineHits = (window.inlineHits || 0) + 1; \
               window.inlineThis = this.id;\">go</button>\
             <button id=\"b\" onclick=\"return false\">stop</button>\
             </body></html>",
        )?;
        let mut no_external = |_src: &str| None;
        let report = embed.run_document_scripts(&mut no_external)?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        let (button, cancel) = {
            let document = embed
                .document()
                .ok_or_else(|| EmbedError::Response("no document".to_owned()))?;
            let button = document
                .get_element_by_id("a")
                .map_err(EmbedError::Document)?
                .ok_or_else(|| EmbedError::Response("button missing".to_owned()))?;
            let cancel = document
                .get_element_by_id("b")
                .map_err(EmbedError::Document)?
                .ok_or_else(|| EmbedError::Response("cancel button missing".to_owned()))?;
            (button, cancel)
        };

        // An inline handler from the parsed document runs with `this` = element.
        assert!(embed.fire_mouse_event(button, HostMouseEvent::Click, 1.0, 2.0, 0)?);
        assert_eq!(embed.eval_js("String(window.inlineHits)")?, "1");
        assert_eq!(embed.eval_js("String(window.inlineThis)")?, "a");

        // `return false` from a content attribute cancels the host click.
        assert!(!embed.fire_mouse_event(cancel, HostMouseEvent::Click, 0.0, 0.0, 0)?);

        // A second load replaces the tree in the same realm: the new document's
        // attribute compiles fresh and the old handler never runs again.
        embed.load_html(
            "<!doctype html><html><body>\
             <button id=\"a\" onclick=\"window.secondHits = (window.secondHits || 0) + 1;\">go</button>\
             </body></html>",
        )?;
        let report = embed.run_document_scripts(&mut no_external)?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let button = {
            let document = embed
                .document()
                .ok_or_else(|| EmbedError::Response("no document".to_owned()))?;
            document
                .get_element_by_id("a")
                .map_err(EmbedError::Document)?
                .ok_or_else(|| EmbedError::Response("button missing".to_owned()))?
        };
        assert!(embed.fire_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?);
        assert_eq!(embed.eval_js("String(window.secondHits)")?, "1");
        assert_eq!(embed.eval_js("String(window.inlineHits)")?, "1");

        // removeAttribute disables the parsed handler in the real host too.
        embed.eval_js("document.getElementById('a').removeAttribute('onclick')")?;
        assert!(embed.fire_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?);
        assert_eq!(embed.eval_js("String(window.secondHits)")?, "1");
        Ok(())
    }

    #[test]
    fn page_scripts_execute_modules_skip_data_blocks_and_report_unloadable_sources()
    -> Result<(), EmbedError> {
        let mut embed = Embed::empty()?;
        embed.set_url_base("https://app.example.test/index.html")?;
        embed.set_module_loader(|spec| match spec {
            "https://cdn.example.test/lib.mjs" => Ok("export const answer = 42;".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        embed.load_html(
            "<!doctype html><html><body>\
             <script type=\"importmap\">{\"imports\":{\"pkg\":\"https://cdn.example.test/lib.mjs\"}}</script>\
             <script type=\"module\">import { answer } from 'pkg'; window.modVal = answer;</script>\
             <script nomodule>window.noModRan = true;</script>\
             <script type=\"application/json\">{\"a\":1}</script>\
             <script src=\"missing.js\"></script>\
             <script>window.after = 1;</script>\
             </body></html>",
        )?;
        let mut resolve = |_src: &str| None;
        let report = embed.run_document_scripts(&mut resolve)?;
        assert_eq!(report.skipped, 2, "nomodule and JSON data block");
        assert_eq!(report.executed, 2, "module and inline classic script");
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].contains("missing.js"));
        assert_eq!(embed.eval_js("String(window.modVal)")?, "42");
        assert_eq!(embed.eval_js("String(window.noModRan)")?, "undefined");
        assert_eq!(embed.eval_js("String(window.after)")?, "1");
        Ok(())
    }

    #[test]
    fn eval_js_returns_integer_results_and_keeps_bindings() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        let sum = embed.eval_js("1+2").map_err(|error| error.to_string())?;
        assert_eq!(sum, "3");
        let product = embed.eval_js("1+2*3").map_err(|error| error.to_string())?;
        assert_eq!(product, "7");
        embed
            .eval_js("let answer = 40")
            .map_err(|error| error.to_string())?;
        let later = embed
            .eval_js("answer + 2")
            .map_err(|error| error.to_string())?;
        assert_eq!(later, "42");
        let quoted = embed.eval_js("\"a\"").map_err(|error| error.to_string())?;
        assert_eq!(quoted, "a");
        Ok(())
    }

    #[test]
    fn eval_js_rejects_exceptions_and_protocol_errors() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        match embed.eval_js("nope") {
            Err(EmbedError::Exception(message)) => {
                assert!(message.contains("ReferenceError"), "{message}");
            }
            Err(error) => return Err(error.to_string()),
            Ok(value) => return Err(format!("invented success {value}")),
        }
        let protocol = evaluated_value(
            r#"{"id":1,"error":{"code":-32602,"message":"Runtime.evaluate requires params.expression"}}"#,
        );
        match protocol {
            Err(EmbedError::Protocol(message)) => {
                assert!(message.contains("params.expression"), "{message}");
            }
            Err(error) => return Err(error.to_string()),
            Ok(value) => return Err(format!("invented success {value}")),
        }
        let thrown = evaluated_value(
            r#"{"id":1,"result":{"result":{"type":"object","subtype":"error","description":"ReferenceError"},"exceptionDetails":{"text":"ReferenceError: nope"}}}"#,
        );
        match thrown {
            Err(EmbedError::Exception(message)) => {
                assert!(message.contains("ReferenceError"), "{message}");
            }
            Err(error) => return Err(error.to_string()),
            Ok(value) => return Err(format!("invented success {value}")),
        }
        Ok(())
    }

    #[test]
    fn accessible_names_use_aria_label() -> Result<(), String> {
        let embed = button_snapshot("Save").map_err(|error| error.to_string())?;
        assert_eq!(embed.accessible_names(), vec!["Save".to_owned()]);
        Ok(())
    }

    #[test]
    fn accessibility_tree_with_slots_maps_live_nodes() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        embed
            .load_html("<!doctype html><html><body><button id=\"save\">Save</button></body></html>")
            .map_err(|error| error.to_string())?;
        let (tree, slots) = embed
            .accessibility_tree_with_slots()
            .map_err(|error| error.to_string())?;
        assert_ne!(tree.len(), 0);
        let doc = embed.document().ok_or("no document")?;
        let root_a11y = &tree[0];
        let slot = slots
            .get(&root_a11y.id)
            .copied()
            .ok_or("missing root slot")?;
        assert_eq!(
            doc.element_local_name(slot).map_err(|e| e.to_string())?,
            "html"
        );
        Ok(())
    }

    #[test]
    fn run_document_scripts_sets_current_script_drains_dynamic_and_fires_dcl() -> Result<(), String>
    {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html(
                r#"<!doctype html><html><body>
                  <div id="log"></div>
                  <script id="s1">
                    window.__seq = [];
                    window.__seq.push('cur:' + (document.currentScript && document.currentScript.id));
                    document.addEventListener('DOMContentLoaded', function () {
                      window.__seq.push('dcl');
                    });
                    window.addEventListener('load', function () {
                      window.__seq.push('load');
                    });
                    var dyn = document.createElement('script');
                    dyn.src = 'dyn.js';
                    dyn.onload = function () { window.__seq.push('dyn-load'); };
                    document.body.appendChild(dyn);
                  </script>
                </body></html>"#,
            )
            .map_err(|e| e.to_string())?;
        let report = embed
            .run_document_scripts(&mut |src| {
                (src == "dyn.js").then(|| "window.__seq.push('dyn-exec');".to_owned())
            })
            .map_err(|e| e.to_string())?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.executed, 2);
        let seq = embed
            .eval_js("window.__seq.join(',')")
            .map_err(|e| e.to_string())?;
        assert_eq!(seq, "cur:s1,dyn-exec,dyn-load,dcl,load");
        Ok(())
    }

    #[test]
    fn live_document_ids_stay_reachable_as_window_named_properties() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html(
                r#"<!doctype html><html><body>
                  <button id="target">b</button>
                  <div id="0">zero</div>
                  <div id="123">one-two-three</div>
                  <div id="4294967294">edge</div>
                  <div id="4294967295">non-index</div>
                  <div id="01">leading</div>
                  <div id="dup">first</div>
                  <div id="dup">second</div>
                  <script>
                    window.__named = [
                      window.target === document.getElementById('target'),
                      window[0] === document.getElementById('0'),
                      window['0'] === document.getElementById('0'),
                      (0 in window),
                      window[123] === document.getElementById('123'),
                      (123 in window),
                      window[4294967294] === document.getElementById('4294967294'),
                      (4294967294 in window),
                      window[4294967295] === document.getElementById('4294967295'),
                      (4294967295 in window),
                      window['01'] === document.getElementById('01'),
                      ('01' in window),
                      window[-1] === undefined,
                      !(-1 in window),
                      window[7] === undefined,
                      !(7 in window),
                      window.dup === document.getElementById('dup')
                    ].join(',');
                  </script>
                </body></html>"#,
            )
            .map_err(|e| e.to_string())?;
        let report = embed
            .run_document_scripts(&mut |_| None)
            .map_err(|e| e.to_string())?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            embed
                .eval_js("String(window.__named)")
                .map_err(|e| e.to_string())?,
            vec!["true"; 17].join(",")
        );
        for source in [
            "String(window.target === document.getElementById('target'))",
            "String(window[0] === document.getElementById('0'))",
            "String(window['0'] === document.getElementById('0'))",
            "String(0 in window)",
            "String(window[123] === document.getElementById('123'))",
            "String(123 in window)",
            "String(window[4294967294] === document.getElementById('4294967294'))",
            "String(4294967294 in window)",
            "String(window[4294967295] === document.getElementById('4294967295'))",
            "String(4294967295 in window)",
            "String(window['01'] === document.getElementById('01'))",
            "String('01' in window)",
            "String(window[-1] === undefined && !(-1 in window))",
            "String(window[7] === undefined && !(7 in window))",
            "String(window.dup === document.getElementById('dup'))",
            // HTML puts named properties on the named-properties object, not as
            // own properties of the global.
            "String(!window.hasOwnProperty('0') && Object.getOwnPropertyDescriptor(window, '0') === undefined)",
            // An own property shadows named access and deleting it restores it.
            "window[123] = 'shadow'; String(window[123] === 'shadow' && 123 in window)",
            "delete window[123]; String(window[123] === document.getElementById('123'))",
            // An inherited property also shadows named access.
            "Window.prototype[123] = 'proto'; String(window[123] === 'proto' && !window.hasOwnProperty('123'))",
            "delete Window.prototype[123]; String(window[123] === document.getElementById('123'))",
            // Renaming an id updates named access immediately, including
            // between two canonical numeric names.
            "var zero = document.getElementById('0'); zero.id = 'renamed-zero'; String(window[0] === undefined && !(0 in window) && window['renamed-zero'] === zero)",
            "zero.id = '999'; String(window[999] === zero && (999 in window) && window['renamed-zero'] === undefined)",
            "zero.id = '0'; String(window[0] === zero && (0 in window))",
            // Document order wins for duplicate ids and follows renames and
            // removals.
            "var firstDup = document.getElementById('dup'); firstDup.id = 'dup-first'; String(window.dup === document.getElementById('dup') && window.dup.textContent === 'second')",
            "firstDup.id = 'dup'; String(window.dup === firstDup && window.dup.textContent === 'first')",
            "firstDup.remove(); String(window.dup !== firstDup && window.dup.textContent === 'second')",
            "var lastDup = document.getElementById('dup'); lastDup.remove(); String(typeof window.dup === 'undefined' && !('dup' in window))",
            // Dynamically inserted, renamed, and removed elements are live.
            "var made = document.createElement('div'); made.id = '77'; String(window[77] === undefined && !(77 in window))",
            "document.body.appendChild(made); String(window[77] === made && (77 in window))",
            "made.id = '88'; String(window[77] === undefined && !(77 in window) && window[88] === made)",
            "made.remove(); String(typeof window[88] === 'undefined' && !(88 in window))",
        ] {
            assert_eq!(
                embed.eval_js(source).map_err(|e| e.to_string())?,
                "true",
                "{source}"
            );
        }
        Ok(())
    }

    #[test]
    fn tick_detailed_separates_noop_callbacks_from_dom_mutations_and_tracks_deadlines()
    -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html("<!doctype html><html><body><div id=\"out\">init</div></body></html>")
            .map_err(|e| e.to_string())?;
        assert_eq!(embed.next_wake_deadline_ms(0), None);
        let idle = embed.tick_detailed(16).map_err(|e| e.to_string())?;
        assert!(!idle.ran_callbacks);
        assert!(!idle.dom_or_style_mutated);

        // No-op rAF and no-op interval run callbacks without marking DOM dirty.
        embed
            .eval_js(
                "window.__ticks = 0;
                 requestAnimationFrame(function () { window.__ticks += 1; });
                 setInterval(function () { window.__ticks += 10; }, 50);",
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(embed.next_wake_deadline_ms(16), Some(16));
        let noop_raf = embed.tick_detailed(16).map_err(|e| e.to_string())?;
        assert!(noop_raf.ran_callbacks);
        assert_eq!(noop_raf.animation_frames_fired, 1);
        assert!(!noop_raf.dom_or_style_mutated);

        assert_eq!(embed.next_wake_deadline_ms(16), Some(66));
        let noop_interval = embed.tick_detailed(66).map_err(|e| e.to_string())?;
        assert!(noop_interval.ran_callbacks);
        assert_eq!(noop_interval.timers_fired, 1);
        assert!(!noop_interval.dom_or_style_mutated);

        // Updating transition clock without mutating DOM succeeds cleanly.
        embed
            .set_transition_time_ms(100.0)
            .map_err(|e| e.to_string())?;

        // A timer that mutates DOM sets both `ran_callbacks` and `dom_or_style_mutated`.
        embed
            .eval_js(
                "setTimeout(function () {
                   document.getElementById('out').textContent = 'updated';
                 }, 10);",
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(embed.next_wake_deadline_ms(66), Some(76));
        let mutated = embed.tick_detailed(76).map_err(|e| e.to_string())?;
        assert!(mutated.ran_callbacks);
        assert!(mutated.dom_or_style_mutated);
        Ok(())
    }

    /// Spec: CSS Animations 1 §4.2. A finite CSS `@keyframes` animation with an
    /// `animationend` listener wakes only at its exact lifecycle boundaries
    /// (start -> end), dispatches `animationend` via `tick_detailed`, marks DOM
    /// mutation, and settles to `None`.
    #[test]
    fn finite_css_animation_wakes_only_at_lifecycle_boundaries_and_fires_animationend()
    -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html(
                "<!doctype html><html><body>\
                 <div id=\"target\"></div><p id=\"done\">running</p>\
                 </body></html>",
            )
            .map_err(|e| e.to_string())?;
        embed
            .eval_js(
                "document.getElementById('target').addEventListener('animationend', function() {
                   document.getElementById('done').textContent = 'finished';
                 });",
            )
            .map_err(|e| e.to_string())?;
        {
            let doc = embed.document().ok_or("missing document")?;
            let target = doc
                .get_element_by_id("target")
                .map_err(|e| e.to_string())?
                .ok_or("missing #target")?;
            doc.set_transition_time_ms(0.0);
            doc.with_transitions_mut(target, |state| {
                state.active_animations.insert(
                    "slideIn".to_owned(),
                    ae_dom::ActiveCssAnimation {
                        start_ms: 0.0,
                        paused_at_ms: None,
                        duration_ms: 600.0,
                        delay_ms: 0.0,
                        iterations: 1.0,
                        started: false,
                        last_iteration: 0,
                        finished: false,
                    },
                );
            })
            .map_err(|e| e.to_string())?;
        }

        // First wake is animationstart at t=0; then next wake jumps straight to t=600.
        assert_eq!(embed.next_wake_deadline_ms(0), Some(0));
        let start_tick = embed.tick_detailed(0).map_err(|e| e.to_string())?;
        assert!(start_tick.ran_callbacks);
        assert!(!start_tick.dom_or_style_mutated);
        assert_eq!(embed.next_wake_deadline_ms(16), Some(600));
        assert_eq!(embed.next_wake_deadline_ms(300), Some(600));

        // At t=600, animationend fires, updates #done, and settles permanently to None.
        let end_tick = embed.tick_detailed(600).map_err(|e| e.to_string())?;
        assert!(end_tick.ran_callbacks);
        assert!(end_tick.dom_or_style_mutated);
        let done_text = embed
            .eval_js("document.getElementById('done').textContent")
            .map_err(|e| e.to_string())?;
        assert_eq!(done_text, "finished");
        assert_eq!(embed.next_wake_deadline_ms(600), None);
        assert_eq!(embed.next_wake_deadline_ms(5000), None);
        Ok(())
    }

    /// Spec: CSS Animations 1 §4.2. An infinite CSS `@keyframes` animation on a
    /// scripted page without `animation*` listeners must never wake the timer
    /// event loop (visual frames are paced separately by the compositor).
    #[test]
    fn infinite_css_animation_without_listeners_never_wakes_timer_loop() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html("<!doctype html><html><body><div id=\"spinner\"></div></body></html>")
            .map_err(|e| e.to_string())?;
        embed
            .eval_js("window.__loaded = true;")
            .map_err(|e| e.to_string())?;
        {
            let doc = embed.document().ok_or("missing document")?;
            let spinner = doc
                .get_element_by_id("spinner")
                .map_err(|e| e.to_string())?
                .ok_or("missing #spinner")?;
            doc.set_transition_time_ms(0.0);
            doc.with_transitions_mut(spinner, |state| {
                state.active_animations.insert(
                    "pulse".to_owned(),
                    ae_dom::ActiveCssAnimation {
                        start_ms: 0.0,
                        paused_at_ms: None,
                        duration_ms: 1200.0,
                        delay_ms: 0.0,
                        iterations: f64::INFINITY,
                        started: false,
                        last_iteration: 0,
                        finished: false,
                    },
                );
            })
            .map_err(|e| e.to_string())?;
        }

        assert_eq!(embed.next_wake_deadline_ms(0), None);
        assert_eq!(embed.next_wake_deadline_ms(5000), None);
        Ok(())
    }

    /// Spec: WHATWG Fetch §5.6, WHATWG HTML §4.12.1 & §7.2.2.2.
    /// Simulates a Next.js `<Link>` click inside [`Embed`]: the click handler
    /// calls `event.preventDefault()`, invokes `fetch()` for the route JSON,
    /// dynamically appends a route chunk `<script src>`, awaits both, calls
    /// `history.pushState`, and updates the DOM.
    #[test]
    fn embed_spa_link_click_runs_fetch_and_dynamic_chunk_script_to_push_state() -> Result<(), String>
    {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .set_url_base("https://spa.example/")
            .map_err(|e| e.to_string())?;
        embed
            .load_html(
                "<!doctype html><html><head></head><body>\
                 <a id=\"versions\" href=\"/versions\">v19</a>\
                 <h1 id=\"heading\">Home</h1>\
                 <script>\
                 window.__chunks = {};\
                 document.getElementById('versions').addEventListener('click', function (e) {\
                   e.preventDefault();\
                   var s = document.createElement('script');\
                   s.src = '/_next/static/pages/versions.js';\
                   var chunkReady = new Promise(function (res) { s.addEventListener('load', res); });\
                   document.head.appendChild(s);\
                   Promise.all([\
                     fetch('/_next/data/versions.json').then(function (r) { return r.json(); }),\
                     chunkReady\
                   ]).then(function (pair) {\
                     history.pushState({ route: '/versions' }, '', '/versions');\
                     document.getElementById('heading').textContent =\
                       window.__chunks.versions + ':' + pair[0].latest;\
                   });\
                 });\
                 </script></body></html>",
            )
            .map_err(|e| e.to_string())?;

        embed.set_fetch_handler(|req| {
            if req.url == "https://spa.example/_next/data/versions.json" {
                Ok(super::HostFetchResponse {
                    status: 200,
                    status_text: "OK".to_owned(),
                    url: req.url.clone(),
                    redirected: false,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body: br#"{"latest":"19.3"}"#.to_vec(),
                })
            } else {
                Err(format!("unexpected fetch {}", req.url))
            }
        });
        embed.set_script_loader(|src| {
            (src == "/_next/static/pages/versions.js")
                .then(|| "window.__chunks.versions = 'React Versions';".to_owned())
        });

        let mut no_initial = |_: &str| None;
        let report = embed
            .run_document_scripts(&mut no_initial)
            .map_err(|e| e.to_string())?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        let link_slot = {
            let doc = embed.document().ok_or("missing document")?;
            doc.get_element_by_id("versions")
                .map_err(|e| e.to_string())?
                .ok_or("missing #versions")?
        };
        let allowed = embed
            .fire_mouse_event(link_slot, super::HostMouseEvent::Click, 10.0, 10.0, 0)
            .map_err(|e| e.to_string())?;
        assert!(!allowed, "SPA <Link> handler must preventDefault()");

        let _ = embed.tick_detailed(16).map_err(|e| e.to_string())?;
        assert_eq!(
            embed
                .eval_js("location.pathname")
                .map_err(|e| e.to_string())?,
            "/versions"
        );
        assert_eq!(
            embed
                .eval_js("document.getElementById('heading').textContent")
                .map_err(|e| e.to_string())?,
            "React Versions:19.3"
        );
        // Origin-scoped localStorage is also installed on set_url_base.
        assert_eq!(
            embed
                .eval_js("localStorage.setItem('k','v'); localStorage.getItem('k')")
                .map_err(|e| e.to_string())?,
            "v"
        );
        Ok(())
    }

    #[test]
    fn tick_detailed_bounds_runaway_timer_chain_cooperatively() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html("<!doctype html><body><div id='out'>0</div></body>")
            .map_err(|e| e.to_string())?;
        embed
            .eval_js(
                "window.__n = 0; function spin() { window.__n++; var s = 0; for (var i = 0; i < 4000; i++) s += i; setTimeout(spin, 0); } setTimeout(spin, 0);",
            )
            .map_err(|e| e.to_string())?;
        let started = std::time::Instant::now();
        let report = embed.tick_detailed(16).map_err(|e| e.to_string())?;
        let elapsed = started.elapsed();
        assert!(report.ran_callbacks);
        assert!(
            elapsed < std::time::Duration::from_millis(2_500),
            "bounded tick_detailed exceeded the restored 1.5 s eval budget: {elapsed:?}"
        );
        Ok(())
    }

    #[test]
    fn embed_tick_eval_budget_matches_pre_raise_value() {
        assert_eq!(
            super::EMBED_TICK_EVAL_BUDGET,
            std::time::Duration::from_millis(1_500)
        );
    }

    #[test]
    fn set_document_view_loads_external_css_and_invalidates_style_cache() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("ae-embed-doc-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let css_path = dir.join("theme.css");
        std::fs::write(&css_path, "#box { width: 320px; }").map_err(|e| e.to_string())?;

        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html(
                "<!doctype html><head><link rel='stylesheet' href='theme.css'></head><body><div id='box'>hi</div></body>",
            )
            .map_err(|e| e.to_string())?;
        // Default OfflineView has no external stylesheet loader.
        let before = embed
            .eval_js("getComputedStyle(document.getElementById('box')).width")
            .map_err(|e| e.to_string())?;
        assert_ne!(before, "320px");

        // Installing a DocumentView with an external stylesheet loader must
        // invalidate cached styles and serve the external CSS to JS.
        let view = ae_runtime::dom::FileDocumentView::new(Some(dir.clone()), Some(dir.clone()));
        embed.set_document_view(std::rc::Rc::new(view));
        let after = embed
            .eval_js("getComputedStyle(document.getElementById('box')).width")
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after, "320px");
        Ok(())
    }

    #[test]
    fn async_head_modules_and_scripts_run_after_body_inline_payloads() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .set_url_base("https://app.example/")
            .map_err(|e| e.to_string())?;
        embed.set_module_loader(|url| {
            if url == "https://static.app.example/boot.mjs" {
                Ok(
                    "globalThis.__seen = (globalThis.__rsc || []).join(',') + ':' + (globalThis.__classicAsync || '');"
                        .to_owned(),
                )
            } else {
                Err(format!("unexpected module {url}"))
            }
        });
        embed
            .load_html(
                r#"<!doctype html>
                <head>
                  <script type="module" src="https://static.app.example/boot.mjs" async></script>
                  <script src="https://static.app.example/classic.js" async></script>
                </head>
                <body>
                  <script>globalThis.__rsc = ['chunk1'];</script>
                  <script>globalThis.__rsc.push('chunk2');</script>
                </body>"#,
            )
            .map_err(|e| e.to_string())?;
        let report = embed
            .run_document_scripts(&mut |src| {
                if src == "https://static.app.example/classic.js" {
                    Some(
                        "globalThis.__classicAsync = (globalThis.__rsc || []).length.toString();"
                            .to_owned(),
                    )
                } else {
                    None
                }
            })
            .map_err(|e| e.to_string())?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            embed
                .eval_js("globalThis.__seen")
                .map_err(|e| e.to_string())?,
            "chunk1,chunk2:2"
        );
        Ok(())
    }

    #[test]
    fn history_go_dispatches_popstate_for_same_document_spa_traversal() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .set_url_base("https://app.example/")
            .map_err(|e| e.to_string())?;
        embed
            .load_html("<!doctype html><body><div id='route'>home</div></body>")
            .map_err(|e| e.to_string())?;
        embed
            .eval_js(
                "window.__pops = [];
                 window.addEventListener('popstate', function (e) {
                   window.__pops.push(location.pathname + ':' + (e.state && e.state.page));
                   document.getElementById('route').textContent = location.pathname;
                 });
                 history.replaceState({ page: 'home' }, '', '/');
                 history.pushState({ page: 'versions' }, '', '/versions');
                 document.getElementById('route').textContent = '/versions';",
            )
            .map_err(|e| e.to_string())?;
        assert!(embed.history_go(-1).map_err(|e| e.to_string())?);
        assert_eq!(
            embed
                .eval_js(
                    "document.getElementById('route').textContent + '|' + window.__pops.join(',')"
                )
                .map_err(|e| e.to_string())?,
            "/|/:home"
        );
        assert!(embed.history_go(1).map_err(|e| e.to_string())?);
        assert_eq!(
            embed
                .eval_js(
                    "document.getElementById('route').textContent + '|' + window.__pops.join(',')"
                )
                .map_err(|e| e.to_string())?,
            "/versions|/:home,/versions:versions"
        );
        Ok(())
    }

    #[test]
    fn pending_location_navigation_tracks_assign_replace_reload_and_ignores_push_state()
    -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .set_url_base("https://app.example/start")
            .map_err(|e| e.to_string())?;
        embed
            .load_html("<!doctype html><body>hi</body>")
            .map_err(|e| e.to_string())?;
        assert_eq!(embed.take_pending_navigation(), None);

        // `history.pushState` and hash-only `location.hash` are same-document
        // updates and must NOT queue a hard navigation.
        embed
            .eval_js("history.pushState({ p: 1 }, '', '/spa'); location.hash = '#sec';")
            .map_err(|e| e.to_string())?;
        assert_eq!(embed.take_pending_navigation(), None);

        // Same-origin `location.assign` queues a push navigation.
        embed
            .eval_js("location.assign('/next');")
            .map_err(|e| e.to_string())?;
        assert_eq!(
            embed.take_pending_navigation(),
            Some(super::PendingLocationNavigation {
                url: "https://app.example/next".to_owned(),
                replace: false,
                reload: false,
            })
        );
        assert_eq!(embed.take_pending_navigation(), None);

        // Cross-origin `location.replace` queues a replace navigation without throwing.
        embed
            .eval_js(
                "setTimeout(function () { location.replace('https://docs.example/guide'); }, 0);",
            )
            .map_err(|e| e.to_string())?;
        let _ = embed.tick_detailed(10).map_err(|e| e.to_string())?;
        assert_eq!(
            embed.take_pending_navigation(),
            Some(super::PendingLocationNavigation {
                url: "https://docs.example/guide".to_owned(),
                replace: true,
                reload: false,
            })
        );

        // `location.reload()` marks `reload: true`.
        embed
            .eval_js("location.reload();")
            .map_err(|e| e.to_string())?;
        assert_eq!(
            embed.take_pending_navigation(),
            Some(super::PendingLocationNavigation {
                url: "https://app.example/next".to_owned(),
                replace: true,
                reload: true,
            })
        );
        Ok(())
    }

    #[test]
    fn dynamic_link_elements_fire_load_and_load_html_resets_ready_state() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .set_url_base("https://app.example/")
            .map_err(|e| e.to_string())?;
        embed
            .load_html("<!doctype html><head></head><body><script>window.__r = document.readyState;</script></body>")
            .map_err(|e| e.to_string())?;
        let mut no_ext = |_: &str| None;
        let _ = embed
            .run_document_scripts(&mut no_ext)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            embed
                .eval_js("window.__r + '|' + document.readyState")
                .map_err(|e| e.to_string())?,
            "loading|complete"
        );

        // Inserting dynamic stylesheet and preload `<link>` elements inside a
        // timer fires each element's `load` listener exactly once.
        embed
            .eval_js(
                "window.__linkLoaded = [];
                 setTimeout(function () {
                   var l1 = document.createElement('link');
                   l1.rel = 'stylesheet';
                   l1.href = '/route.css';
                   l1.addEventListener('load', function () { window.__linkLoaded.push('css'); });
                   document.head.appendChild(l1);
                   var l2 = document.createElement('link');
                   l2.rel = 'preload';
                   l2.as = 'style';
                   l2.href = '/preload.css';
                   l2.addEventListener('load', function () { window.__linkLoaded.push('preload'); });
                   document.head.appendChild(l2);
                 }, 0);",
            )
            .map_err(|e| e.to_string())?;
        let report = embed.tick_detailed(10).map_err(|e| e.to_string())?;
        assert!(report.ran_callbacks);
        assert_eq!(
            embed
                .eval_js("window.__linkLoaded.join(',')")
                .map_err(|e| e.to_string())?,
            "css,preload"
        );

        // Loading a new HTML document resets `document.readyState` back to `"loading"`.
        embed
            .load_html(
                "<!doctype html><body><script>window.__r2 = document.readyState;</script></body>",
            )
            .map_err(|e| e.to_string())?;
        let _ = embed
            .run_document_scripts(&mut no_ext)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            embed
                .eval_js("window.__r2 + '|' + document.readyState")
                .map_err(|e| e.to_string())?,
            "loading|complete"
        );
        Ok(())
    }

    #[test]
    fn forced_script_tiers_run_real_jit_and_agree_through_embed() -> Result<(), String> {
        let source = "function sum(n) { var i = 0, s = 0; while (i < n) { s = s + i; i = i + 1; } return s; } sum(600);";
        let mut values = Vec::new();
        for tier in ScriptTier::ALL {
            let mut embed = Embed::empty().map_err(|error| error.to_string())?;
            assert_eq!(embed.script_tier(), ScriptTier::Tier0Interpreter);
            embed.set_script_tier(tier);
            assert_eq!(embed.script_tier(), tier);
            let (result, trace) = ae_base::phase_trace::collect_page(|| embed.eval_js(source));
            let value = result.map_err(|error| error.to_string())?;
            assert_eq!(trace.script_tier.as_deref(), Some(tier.label()));
            values.push((tier, value));
            if tier == ScriptTier::Tier0Interpreter || !host_can_publish_native() {
                assert_eq!(trace.script_native_calls, 0, "{tier}");
                assert_eq!(trace.script_native_ns, 0, "{tier}");
            } else {
                assert!(
                    trace.script_native_loop_calls > 0,
                    "{tier}: eval_js hot loop did not reach native OSR: {trace:?}"
                );
                assert!(trace.script_native_ns > 0, "{tier}");
            }
            assert!(trace.script_interpreted_steps > 0, "{tier}");
        }
        for (tier, value) in &values {
            assert_eq!(value, "179700", "{tier}");
        }
        Ok(())
    }

    /// The `#t` input and `#b` button slots of the trusted-input test page.
    fn find_test_slots(
        doc_ref: &std::cell::RefCell<ae_dom::Document>,
    ) -> Result<(ae_base::NodeSlot, ae_base::NodeSlot), String> {
        let doc = doc_ref.borrow();
        let mut found = (None, None);
        let mut stack = vec![doc.root()];
        while let Some(s) = stack.pop() {
            if doc.node_type(s).ok() == Some(1) {
                match doc.attribute(s, "id").ok().flatten() {
                    Some("t") => found.0 = Some(s),
                    Some("b") => found.1 = Some(s),
                    _ => {}
                }
            }
            let mut c = doc.first_child(s).ok().flatten();
            while let Some(n) = c {
                stack.push(n);
                c = doc.next_sibling(n).ok().flatten();
            }
        }
        Ok((found.0.ok_or("missing #t")?, found.1.ok_or("missing #b")?))
    }

    /// Drives the pointer down/move/up and wheel legs of the trusted-input
    /// journey against `input_slot`.
    fn drive_trusted_pointer_and_wheel(
        disp: &mut ae_runtime::input::InputDispatcher,
        sink: &mut dyn ae_runtime::input::InputEventSink,
        doc_ref: &std::cell::RefCell<ae_dom::Document>,
        input_slot: ae_base::NodeSlot,
    ) -> Result<(), String> {
        use ae_runtime::input::{
            InputModifiers, NativePointerAction, NativePointerEvent, NativePointerType,
            NativeWheelDeltaMode, NativeWheelEvent, PointerSample,
        };
        let down = NativePointerEvent {
            pointer_id: 1,
            pointer_type: NativePointerType::Pen,
            action: NativePointerAction::Down,
            button: 0,
            buttons: 1,
            click_count: 1,
            modifiers: InputModifiers::default(),
            is_primary: true,
            sample: PointerSample {
                x: 10.0,
                y: 10.0,
                pressure: 0.5,
                ..PointerSample::default()
            },
            coalesced: Vec::new(),
            predicted: Vec::new(),
        };
        let _ = disp.dispatch_pointer(sink, doc_ref, Some(input_slot), &down)?;
        let mv = NativePointerEvent {
            action: NativePointerAction::Move,
            coalesced: vec![PointerSample {
                x: 11.0,
                y: 10.0,
                ..PointerSample::default()
            }],
            predicted: vec![PointerSample {
                x: 14.0,
                y: 12.0,
                ..PointerSample::default()
            }],
            ..down.clone()
        };
        let _ = disp.dispatch_pointer(sink, doc_ref, Some(input_slot), &mv)?;
        let up = NativePointerEvent {
            action: NativePointerAction::Up,
            buttons: 0,
            ..down
        };
        let _ = disp.dispatch_pointer(sink, doc_ref, Some(input_slot), &up)?;
        let _ = disp.dispatch_wheel(
            sink,
            input_slot,
            &NativeWheelEvent {
                x: 10.0,
                y: 10.0,
                dx: 0.0,
                dy: 12.0,
                dz: 0.0,
                delta_mode: NativeWheelDeltaMode::Pixel,
                modifiers: InputModifiers::default(),
                timestamp_us: 1,
            },
            600.0,
        )?;
        Ok(())
    }

    /// Drives the key, IME composition, and touch legs of the trusted-input
    /// journey against `input_slot`.
    fn drive_trusted_keys_ime_and_touch(
        disp: &mut ae_runtime::input::InputDispatcher,
        sink: &mut dyn ae_runtime::input::InputEventSink,
        doc_ref: &std::cell::RefCell<ae_dom::Document>,
        input_slot: ae_base::NodeSlot,
    ) -> Result<(), String> {
        use ae_runtime::input::{
            InputModifiers, NativeCompositionAction, NativeCompositionEvent, NativeKeyAction,
            NativeKeyEvent, NativePointerAction, NativeTouchEvent, NativeTouchPoint,
        };
        let _ = disp.dispatch_key(
            sink,
            doc_ref,
            input_slot,
            &NativeKeyEvent {
                action: NativeKeyAction::Down,
                key: "x".to_owned(),
                code: "KeyX".to_owned(),
                text: "x".to_owned(),
                modifiers: InputModifiers::default(),
                repeat: false,
                is_composing: false,
                timestamp_us: 2,
            },
        )?;
        let _ = disp.dispatch_key(
            sink,
            doc_ref,
            input_slot,
            &NativeKeyEvent {
                action: NativeKeyAction::Up,
                key: "x".to_owned(),
                code: "KeyX".to_owned(),
                text: String::new(),
                modifiers: InputModifiers::default(),
                repeat: false,
                is_composing: false,
                timestamp_us: 3,
            },
        )?;
        let _ = disp.dispatch_composition(
            sink,
            doc_ref,
            input_slot,
            &NativeCompositionEvent {
                action: NativeCompositionAction::Preedit,
                text: "a".to_owned(),
                timestamp_us: 4,
            },
        )?;
        let _ = disp.dispatch_composition(
            sink,
            doc_ref,
            input_slot,
            &NativeCompositionEvent {
                action: NativeCompositionAction::Commit,
                text: "A".to_owned(),
                timestamp_us: 5,
            },
        )?;
        let pt = NativeTouchPoint {
            id: 1,
            x: 10.0,
            y: 10.0,
            radius_x: 2.0,
            radius_y: 2.0,
            rotation_angle: 0.0,
            force: 0.4,
        };
        let _ = disp.dispatch_touch(
            sink,
            doc_ref,
            input_slot,
            &NativeTouchEvent {
                action: NativePointerAction::Down,
                changed: vec![pt],
                modifiers: InputModifiers::default(),
                timestamp_us: 6,
            },
        )?;
        let _ = disp.dispatch_touch(
            sink,
            doc_ref,
            input_slot,
            &NativeTouchEvent {
                action: NativePointerAction::Up,
                changed: vec![pt],
                modifiers: InputModifiers::default(),
                timestamp_us: 7,
            },
        )?;
        Ok(())
    }

    #[test]
    fn trusted_native_input_events_report_is_trusted_and_script_events_do_not() -> Result<(), String>
    {
        use ae_runtime::input::InputDispatcher;
        let mut embed = Embed::empty().map_err(|e| e.to_string())?;
        embed
            .load_html(
                "<!doctype html><body><input id='t' type='text'><button id='b'>Go</button>\
                 <script>\
                   window.__log = [];\
                   var t = document.getElementById('t');\
                   ['pointerdown','pointermove','pointerup','mousedown','mouseup','click',\
                    'wheel','keydown','beforeinput','input','keyup','compositionstart',\
                    'compositionupdate','compositionend','touchstart','touchend','focus','blur']\
                   .forEach(function(n){\
                     t.addEventListener(n, function(e){\
                       window.__log.push(n + ':' + e.isTrusted);\
                       if (n === 'pointermove') {\
                         window.__coal = e.getCoalescedEvents().length;\
                         window.__pred = e.getPredictedEvents().length;\
                       }\
                     });\
                   });\
                   window.__scriptTrusted = new MouseEvent('click').isTrusted;\
                 </script></body>",
            )
            .map_err(|e| e.to_string())?;
        embed
            .run_document_scripts(&mut |_| None)
            .map_err(|e| e.to_string())?;
        let doc_ref = embed.document_ref().ok_or("missing document")?;
        let (input_slot, btn_slot) = find_test_slots(&doc_ref)?;
        let mut disp = InputDispatcher::new();
        {
            let mut sink = embed.input_sink();
            drive_trusted_pointer_and_wheel(&mut disp, &mut sink, &doc_ref, input_slot)?;
            drive_trusted_keys_ime_and_touch(&mut disp, &mut sink, &doc_ref, input_slot)?;
            let _ = disp.set_focus(&mut sink, &doc_ref, Some(btn_slot), false)?;
        }
        assert_eq!(
            embed
                .eval_js("String(window.__scriptTrusted)")
                .map_err(|e| e.to_string())?,
            "false"
        );
        assert_eq!(
            embed
                .eval_js("window.__coal + ',' + window.__pred")
                .map_err(|e| e.to_string())?,
            "1,1"
        );
        let log = embed
            .eval_js("window.__log.join('|')")
            .map_err(|e| e.to_string())?;
        for expected in [
            "pointerdown:true",
            "mousedown:true",
            "focus:true",
            "pointermove:true",
            "pointerup:true",
            "mouseup:true",
            "click:true",
            "wheel:true",
            "keydown:true",
            "beforeinput:true",
            "input:true",
            "keyup:true",
            "compositionstart:true",
            "compositionupdate:true",
            "compositionend:true",
            "touchstart:true",
            "touchend:true",
            "blur:true",
        ] {
            assert!(log.contains(expected), "missing {expected} in {log}");
        }
        assert!(!log.contains(":false"), "untrusted native event in {log}");
        assert_eq!(
            embed
                .eval_js("document.getElementById('t').value")
                .map_err(|e| e.to_string())?,
            "xA"
        );
        Ok(())
    }
    #[test]
    fn element_at_reflects_control_state_edits_through_the_input_dispatcher() -> Result<(), String>
    {
        use ae_runtime::input::{InputDispatcher, InputModifiers, NativeKeyAction, NativeKeyEvent};
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        embed
            .load_html(
                "<!doctype html><style>body{margin:0}\
                 #i{position:fixed;left:0;top:0;width:100px;height:40px;padding:0;border:0}\
                 #i:placeholder-shown{pointer-events:none}\
                 #under{position:fixed;left:0;top:0;width:100px;height:40px}</style>\
                 <div id=under></div><input id=i placeholder=p>",
            )
            .map_err(|error| error.to_string())?;
        let (input, under) = {
            let document = embed.document().ok_or("missing document")?;
            let mut found = (None, None);
            let mut stack = vec![document.root()];
            while let Some(slot) = stack.pop() {
                if document.node_type(slot).ok() == Some(1) {
                    match document.attribute(slot, "id").ok().flatten() {
                        Some("i") => found.0 = Some(slot),
                        Some("under") => found.1 = Some(slot),
                        _ => {}
                    }
                }
                let mut child = document.first_child(slot).ok().flatten();
                while let Some(node) = child {
                    stack.push(node);
                    child = document.next_sibling(node).ok().flatten();
                }
            }
            (
                found.0.ok_or("missing #i")?,
                found.1.ok_or("missing #under")?,
            )
        };
        assert_eq!(
            embed
                .eval_js("document.elementFromPoint(50,20).id")
                .map_err(|error| error.to_string())?,
            "under"
        );
        assert_eq!(
            embed
                .element_at(50.0, 20.0)
                .map_err(|error| error.to_string())?,
            Some(under)
        );

        let doc_ref = embed.document_ref().ok_or("missing document ref")?;
        let mut dispatcher = InputDispatcher::new();
        let mut sink = embed.input_sink();
        let _ = dispatcher.dispatch_key(
            &mut sink,
            &doc_ref,
            input,
            &NativeKeyEvent {
                action: NativeKeyAction::Down,
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                text: "a".to_owned(),
                modifiers: InputModifiers::default(),
                repeat: false,
                is_composing: false,
                timestamp_us: 1,
            },
        )?;

        assert_eq!(
            embed
                .eval_js("document.elementFromPoint(50,20).id")
                .map_err(|error| error.to_string())?,
            "i"
        );
        assert_eq!(
            embed
                .element_at(50.0, 20.0)
                .map_err(|error| error.to_string())?,
            Some(input)
        );
        Ok(())
    }

    fn dispatch_text_key(
        embed: &mut Embed,
        input: ae_base::NodeSlot,
        text: &str,
        timestamp_us: u64,
    ) -> Result<(), String> {
        use ae_runtime::input::{InputDispatcher, InputModifiers, NativeKeyAction, NativeKeyEvent};
        let doc_ref = embed.document_ref().ok_or("missing document ref")?;
        let mut dispatcher = InputDispatcher::new();
        let mut sink = embed.input_sink();
        let _ = dispatcher.dispatch_key(
            &mut sink,
            &doc_ref,
            input,
            &NativeKeyEvent {
                action: NativeKeyAction::Down,
                key: text.to_owned(),
                code: format!("Key{}", text.to_ascii_uppercase()),
                text: text.to_owned(),
                modifiers: InputModifiers::default(),
                repeat: false,
                is_composing: false,
                timestamp_us,
            },
        )?;
        Ok(())
    }

    #[test]
    fn layout_observers_redeliver_after_trusted_input_changes_geometry() -> Result<(), String> {
        let mut embed = Embed::empty().map_err(|error| error.to_string())?;
        embed
            .load_html(
                "<!doctype html><style>body{margin:0}\
                 #i{position:fixed;left:0;top:0;width:100px;height:40px;border:0;padding:0}\
                 #i:placeholder-shown{left:2000px;height:80px}</style><input id=i placeholder=p>",
            )
            .map_err(|error| error.to_string())?;
        embed
            .eval_js(
                "window.RO=0; window.IO=0; window.IOIntersecting=null;\
                 var ro=new ResizeObserver(function(entries){ window.RO += entries.length; });\
                 ro.observe(document.getElementById('i'));\
                 var io=new IntersectionObserver(function(entries){\
                 window.IO += entries.length;\
                 window.IOIntersecting = entries[entries.length-1].isIntersecting; });\
                 io.observe(document.getElementById('i')); 1",
            )
            .map_err(|error| error.to_string())?;
        let _ = embed.tick_detailed(16).map_err(|error| error.to_string())?;
        let count = |embed: &mut Embed, expr: &str| -> Result<u32, String> {
            embed
                .eval_js(expr)
                .map_err(|error| error.to_string())?
                .parse()
                .map_err(|error| format!("{expr}: {error}"))
        };
        let ro_before = count(&mut embed, "window.RO")?;
        let io_before = count(&mut embed, "window.IO")?;
        assert_eq!(ro_before, 1, "initial ResizeObserver delivery");
        assert_eq!(io_before, 1, "initial IntersectionObserver delivery");
        assert_eq!(
            embed
                .eval_js("String(window.IOIntersecting)")
                .map_err(|error| error.to_string())?,
            "false",
            "initial input is offscreen"
        );

        let input = {
            let document = embed.document().ok_or("missing document")?;
            document
                .get_element_by_id("i")
                .map_err(|error| error.to_string())?
                .ok_or("missing #i")?
        };
        dispatch_text_key(&mut embed, input, "a", 1)?;
        let _ = embed.tick_detailed(32).map_err(|error| error.to_string())?;
        let ro_after = count(&mut embed, "window.RO")?;
        let io_after = count(&mut embed, "window.IO")?;
        assert!(
            ro_after > ro_before && io_after > io_before,
            "trusted input geometry change must redeliver observers: \
             ResizeObserver {ro_before} -> {ro_after}, \
             IntersectionObserver {io_before} -> {io_after}"
        );
        assert_eq!(
            embed
                .eval_js("String(window.IOIntersecting)")
                .map_err(|error| error.to_string())?,
            "true",
            "input should move onscreen after clearing placeholder-shown"
        );
        let state_before_idle = embed.document().ok_or("missing document")?.state_version();
        let _ = embed.tick_detailed(48).map_err(|error| error.to_string())?;
        let _ = embed.tick_detailed(64).map_err(|error| error.to_string())?;
        assert_eq!(
            embed.document().ok_or("missing document")?.state_version(),
            state_before_idle,
            "idle ticks must not bump interaction state"
        );
        assert_eq!(
            count(&mut embed, "window.RO")?,
            ro_after,
            "idle ticks must not redeliver ResizeObserver"
        );
        assert_eq!(
            count(&mut embed, "window.IO")?,
            io_after,
            "idle ticks must not redeliver IntersectionObserver"
        );

        dispatch_text_key(&mut embed, input, "b", 2)?;
        let state_after_edit = embed.document().ok_or("missing document")?.state_version();
        assert!(
            state_after_edit > state_before_idle,
            "value edit must bump interaction state"
        );
        let _ = embed.tick_detailed(80).map_err(|error| error.to_string())?;
        assert_eq!(
            count(&mut embed, "window.RO")?,
            ro_after,
            "geometry-neutral value edit must not redeliver ResizeObserver"
        );
        assert_eq!(
            count(&mut embed, "window.IO")?,
            io_after,
            "geometry-neutral value edit must not redeliver IntersectionObserver"
        );
        Ok(())
    }
}
