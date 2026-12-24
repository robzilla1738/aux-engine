#![forbid(unsafe_code)]

//! CDP and `WebDriver` `BiDi` session over an explicit snapshot and `ae-js-vm`.
//!
//! Spec: Aux Engine SPEC §20. The session answers CDP domains for
//! `Browser`, `Target`, `Page`, `Runtime`, `DOM`, `Accessibility`, `Network`,
//! `Fetch`, `Emulation`, `Input`, `Debugger`, `Performance`, `Log`, `Tracing`,
//! `Security`, `Storage`, `HeapProfiler`, `SystemInfo`, and `ServiceWorker`,
//! including `Runtime.evaluate`, `Runtime.callFunctionOn`,
//! `Page.navigate`/`getFrameTree`/`getNavigationHistory`,
//! `DOM.getDocument`/`querySelector(All)`/`getAttributes`/`describeNode`/
//! `performSearch`/`requestChildNodes`, `Accessibility.getFullAXTree`/
//! `getPartialAXTree`/`queryAXTree`, and `Network.*` event capture around
//! `FetchHost` exchanges. `WebDriver` `BiDi`
//! answers `session.*`, `browsingContext.*`, `script.*`, `input.*`,
//! `network.*`, `storage.*`, and `browser.close`. Unknown methods return a
//! protocol error instead of panicking.
//!
//! `DOM.getDocument` reports the accessibility [`Snapshot`] by default. Attach a
//! live runtime document with [`Session::attach_document`] and the same command
//! reports that tree instead, mapped from WHATWG DOM node accessors
//! (`w3c.github.io/dom/` §4.4 and §4.6) to CDP `DOM.Node` fields. The remaining
//! `DOM` commands run against that attached document through [`DocumentBridge`],
//! which delegates to the runtime's own `querySelector(All)`, `outerHTML`,
//! `setAttribute`, and tree-mutation operations; they answer a protocol error
//! when no document is attached. `DOM.requestChildNodes` queues the CDP
//! `DOM.setChildNodes` event that [`Session::take_events`] returns.
//!
//! Geometry, paint, and live input injection remain host-owned: commands that
//! have no backing implementation in this standalone session (including
//! `Page.captureScreenshot`, cookie/network mutation, interception, debugger
//! breakpoints, emulation overrides, tracing, profiling, storage quota, and
//! unattached input dispatch) return explicit protocol errors instead of
//! fabricated successes. `WebDriver` Classic, Perfetto, and the full CDP
//! surface are absent.

mod accessibility;
mod bidi;
mod cdp;
mod dom;
mod json;
mod network;
mod page_runtime;
mod protocol;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_dom;
pub mod webdriver;
use self::dom::{missing_node_id, node_id};
use self::network::{network_request_event, network_response_event};
use self::page_runtime::{
    bidi_remote, browser_version, cdp_remote, execution_context_created_event,
    frame_navigated_event, frame_tree, layout_metrics, page_target_info, target_attached_event,
    target_created_event,
};
use self::protocol::{
    ScriptValue, expression, missing_param, request_id, request_method, rpc_error, rpc_ok,
    string_param,
};

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

use ae_a11y::{AccessibleNode, Snapshot, SnapshotNode, Toggle, accessibility_tree};
pub use ae_gc::{GcConfig, GcHeapStats};
use ae_js_vm::{
    DomHost, DomHostError, EvalOutcome, HostCompositionData, HostFocusData, HostInputEventData,
    HostKeyData, HostMouseData, HostMouseEvent, HostPointerData, HostTouchData, HostWheelData,
    Realm, VmError,
};
pub use ae_js_vm::{
    FetchHost, HostFetchRequest, HostFetchResponse, PendingLocationNavigation, WebStorageHost,
};

use json::Json;

const PARSE_ERROR: i64 = -32_700;
const INVALID_REQUEST: i64 = -32_600;
const METHOD_NOT_FOUND: i64 = -32_601;
const INVALID_PARAMS: i64 = -32_602;
/// CDP server error, used when the runtime document cannot be read.
const SERVER_ERROR: i64 = -32_000;
/// Initial live-cell threshold before triggering opportunistic major GC between scripts.
const MAJOR_GC_INITIAL_CELLS: usize = 16_384;

/// One `WebDriver` `BiDi` browsing context this session tracks.
#[derive(Debug, Clone)]
struct BidiContextState {
    id: String,
    url: String,
    parent: Option<String>,
    children: Vec<String>,
    width: f64,
    height: f64,
}

/// One devtools session. `JavaScript` state survives across evaluations.
#[allow(clippy::struct_excessive_bools)]
pub struct Session {
    snapshot: Snapshot,
    realm: Realm,
    document: Option<Box<dyn DocumentBridge>>,
    events: Rc<RefCell<Vec<Json>>>,
    bidi_events: Vec<Json>,
    network_enabled: Rc<Cell<bool>>,
    next_network_id: Rc<Cell<u64>>,
    network_bodies: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
    next_major_gc_cells: usize,
    current_url: String,
    page_enabled: bool,
    runtime_enabled: bool,
    dom_enabled: bool,
    accessibility_enabled: bool,
    debugger_enabled: bool,
    next_search_id: u64,
    search_results: BTreeMap<String, Vec<u32>>,
    scripts_on_new_document: BTreeMap<String, String>,
    compiled_scripts: BTreeMap<String, String>,
    next_script_id: u64,
    cdp_navigation: u64,
    bidi_subscriptions: BTreeSet<String>,
    bidi_subscription_ids: BTreeMap<String, BTreeSet<String>>,
    bidi_contexts: Vec<BidiContextState>,
    bidi_current_context: String,
    bidi_navigation: u64,
    next_bidi_id: u64,
    bidi_history: Vec<String>,
    bidi_history_index: usize,
    /// Forced JavaScript execution tier for this session's realm.
    script_tier: ae_jit::ScriptTier,
}

/// One runtime node as CDP `DOM.getDocument` needs it.
///
/// Spec: WHATWG DOM §4.4 (`nodeType`, `nodeName`, `nodeValue`, `childNodes`) and
/// §4.6 (`localName`, attributes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeNode {
    /// `Node.nodeType`, WHATWG DOM §4.4.
    pub node_type: u16,
    /// `Node.nodeName`, WHATWG DOM §4.4, already qualified per the interface.
    pub node_name: String,
    /// `Element.localName`, WHATWG DOM §4.6; `None` for a non-element.
    pub local_name: Option<String>,
    /// `Node.nodeValue`, WHATWG DOM §4.4; `None` where the interface is null.
    pub node_value: Option<String>,
    /// Element attributes in source order; empty for a non-element.
    pub attributes: Vec<(String, String)>,
    /// `Node.childNodes` in tree order, WHATWG DOM §4.4.
    pub children: Vec<u64>,
}

/// Live runtime document behind CDP `DOM.getDocument`.
///
/// Spec: CDP `DOM.getDocument` reports the inspected document's `DOM.Node` tree.
/// Handles are opaque to devtools and meaningful only to the bridge; an embedder
/// whose runtime already implements `ae_js_vm::DomHost` adapts it here, so this
/// crate never reads the `JavaScript` heap itself.
pub trait DocumentBridge {
    /// The runtime `Document` node.
    fn document(&mut self) -> u64;
    /// Read `handle` through the runtime node accessors.
    ///
    /// # Errors
    /// The runtime rejected `handle`; `DOM.getDocument` then answers with a
    /// CDP server error.
    fn node(&mut self, handle: u64) -> Result<RuntimeNode, DomHostError>;

    /// `ParentNode.querySelector` with `scope` as the document or element the
    /// query runs on; descendants only, in tree order.
    ///
    /// Spec: WHATWG DOM §4.2.6; CDP `DOM.querySelector` (`nodeId` `0` when no
    /// descendant matches).
    ///
    /// # Errors
    /// An unknown scope, or a selector list the runtime cannot parse as
    /// [`DomHostError::Syntax`].
    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError>;

    /// `ParentNode.querySelectorAll`, WHATWG DOM §4.2.6; every matching
    /// descendant in tree order. CDP `DOM.querySelectorAll` reports these ids.
    ///
    /// # Errors
    /// An unknown scope, or [`DomHostError::Syntax`].
    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError>;

    /// `Element.outerHTML`, WHATWG DOM §4.6 and WHATWG HTML §13.3, for CDP
    /// `DOM.getOuterHTML`.
    ///
    /// # Errors
    /// An unknown handle, or a node kind the runtime cannot serialize.
    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError>;

    /// `Element.setAttribute(name, value)`, WHATWG DOM §4.6, for CDP
    /// `DOM.setAttributeValue`. An existing attribute is replaced in place.
    ///
    /// # Errors
    /// An unknown handle, a non-element, or an invalid attribute name
    /// ([`DomHostError::InvalidCharacter`]).
    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError>;

    /// `Node.parentNode`, WHATWG DOM §4.4; `None` for a detached node or the
    /// document. CDP `DOM.removeNode` needs it to find the node's tree parent.
    ///
    /// # Errors
    /// An unknown handle.
    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError>;

    /// `Node.removeChild(child)` on `parent`, WHATWG DOM §4.2.3 pre-remove, for
    /// CDP `DOM.removeNode`.
    ///
    /// # Errors
    /// An unknown handle, or a child that is not a child of `parent`
    /// ([`DomHostError::NotFound`]).
    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError>;
}

#[allow(clippy::missing_fields_in_debug)]
impl fmt::Debug for Session {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Session")
            .field("snapshot", &self.snapshot)
            .field("realm", &self.realm)
            .field("document_attached", &self.document.is_some())
            .field("events", &self.events.borrow().len())
            .field("bidi_events", &self.bidi_events.len())
            .field("current_url", &self.current_url)
            .field("next_major_gc_cells", &self.next_major_gc_cells)
            .finish()
    }
}

/// The `JavaScript` realm could not be created.
#[derive(Debug)]
pub enum SessionError {
    /// `ae-js-vm` rejected the cage or bootstrap.
    Realm(VmError),
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Realm(error) => write!(formatter, "devtools realm: {error}"),
        }
    }
}

impl std::error::Error for SessionError {}

/// Detailed outcome of one [`Session::tick_detailed`] turn, separating callback
/// invocation from observable DOM/CSSOM/canvas/scroll mutations so interactive
/// shells do not repaint after no-op `requestAnimationFrame` or timer callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TickReport {
    /// Whether at least one timer callback, animation frame callback, or timer
    /// exception occurred during this turn.
    pub ran_callbacks: bool,
    /// Whether any DOM tree, CSSOM/style, scroll offset, or `<canvas>` bitmap
    /// mutation occurred during this turn.
    pub dom_or_style_mutated: bool,
    /// Number of timer callbacks fired.
    pub timers_fired: usize,
    /// Number of `requestAnimationFrame` callbacks fired.
    pub animation_frames_fired: usize,
    /// Number of uncaught timer callback exceptions recorded.
    pub timer_errors: usize,
}

impl Session {
    /// Session bound to `snapshot` with the VM's production heap (SPEC §9).
    ///
    /// # Errors
    /// The `JavaScript` realm could not be constructed.
    pub fn new(snapshot: Snapshot) -> Result<Self, SessionError> {
        Self::with_gc_config(snapshot, GcConfig::default())
    }

    /// Open a session with explicit per-realm heap sizing.
    ///
    /// # Errors
    /// The heap configuration was invalid or the realm could not be constructed.
    pub fn with_gc_config(snapshot: Snapshot, config: GcConfig) -> Result<Self, SessionError> {
        let tier = ae_jit::ScriptTier::default();
        let mut realm = Realm::with_config(config).map_err(SessionError::Realm)?;
        ae_jit::configure_script_tier(&mut realm, tier);
        ae_base::phase_trace::record_script_tier(tier.label());
        let context_id = "aux-context-1".to_owned();
        Ok(Self {
            snapshot,
            realm,
            script_tier: tier,
            document: None,
            events: Rc::new(RefCell::new(Vec::new())),
            bidi_events: Vec::new(),
            network_enabled: Rc::new(Cell::new(false)),
            next_network_id: Rc::new(Cell::new(0)),
            network_bodies: Rc::new(RefCell::new(BTreeMap::new())),
            next_major_gc_cells: MAJOR_GC_INITIAL_CELLS,
            current_url: "about:blank".to_owned(),
            page_enabled: false,
            runtime_enabled: false,
            dom_enabled: false,
            accessibility_enabled: false,
            debugger_enabled: false,
            next_search_id: 0,
            search_results: BTreeMap::new(),
            scripts_on_new_document: BTreeMap::new(),
            compiled_scripts: BTreeMap::new(),
            next_script_id: 0,
            cdp_navigation: 0,
            bidi_subscriptions: BTreeSet::new(),
            bidi_subscription_ids: BTreeMap::new(),
            bidi_contexts: vec![BidiContextState {
                id: context_id.clone(),
                url: "about:blank".to_owned(),
                parent: None,
                children: Vec::new(),
                width: 800.0,
                height: 600.0,
            }],
            bidi_current_context: context_id,
            bidi_navigation: 0,
            next_bidi_id: 0,
            bidi_history: vec!["about:blank".to_owned()],
            bidi_history_index: 0,
        })
    }

    /// Report this session's heap use without running script or collecting.
    #[must_use]
    pub fn heap_stats(&self) -> GcHeapStats {
        self.realm.heap_stats()
    }

    /// Drain the CDP events earlier commands queued, as JSON-RPC notification
    /// messages (`method` and `params`, no `id`).
    ///
    /// Spec: CDP sends `DOM.setChildNodes` in response to
    /// `DOM.requestChildNodes` rather than in the command result. The caller
    /// writes the returned notifications after the command response.
    #[must_use]
    pub fn take_events(&mut self) -> Vec<String> {
        self.events
            .borrow_mut()
            .drain(..)
            .map(|event| json::stringify(&event))
            .collect()
    }

    /// Drain the `WebDriver` `BiDi` event messages queued by earlier commands.
    ///
    /// Spec: `WebDriver` `BiDi` delivers subscribed domain events as
    /// `{"type":"event","method":...,"params":...}` messages independent of
    /// command responses.
    #[must_use]
    pub fn take_bidi_events(&mut self) -> Vec<String> {
        self.bidi_events
            .drain(..)
            .map(|event| json::stringify(&event))
            .collect()
    }

    fn push_event(&self, event: Json) {
        self.events.borrow_mut().push(event);
    }

    fn push_bidi_event(&mut self, method: &str, params: Json) {
        let subscribed = self.bidi_subscriptions.contains(method)
            || self
                .bidi_subscriptions
                .iter()
                .any(|entry| method.starts_with(&format!("{entry}.")));
        if subscribed {
            self.bidi_events.push(Json::object([
                ("type", Json::string("event")),
                ("method", Json::string(method)),
                ("params", params),
            ]));
        }
    }

    /// Report the live runtime document from `bridge` in `DOM.getDocument`
    /// instead of the accessibility snapshot.
    ///
    /// Spec: CDP `DOM.getDocument` returns the `DOM.Node` tree of the inspected
    /// document, which is the runtime tree, not the accessibility projection.
    pub fn attach_document(&mut self, bridge: Box<dyn DocumentBridge>) {
        self.document = Some(bridge);
    }

    /// Install `host` as the session realm's `document`, so evaluated scripts
    /// and `DOM.getDocument` see the same tree.
    ///
    /// # Errors
    /// The realm already has a document, or platform installation failed.
    pub fn install_dom(&mut self, host: Box<dyn DomHost>) -> Result<(), SessionError> {
        self.realm.install_dom(host).map_err(SessionError::Realm)
    }

    /// Runs `source` as a classic script in the session realm, returning the
    /// completion value.
    ///
    /// This is the embedder entry point for page scripts: the realm is the one
    /// that already owns the installed document, so a listener registered here
    /// sees the same tree the embedder reads and calls back through
    /// [`Self::fire_mouse_event`].
    ///
    /// # Errors
    /// Returns [`SessionError`] for a syntax error, a thrown exception, or a
    /// host failure.
    pub fn run_script(&mut self, source: &str) -> Result<EvalOutcome, SessionError> {
        ae_base::phase_trace::record_script_tier(self.script_tier.label());
        ae_jit::eval_script(&mut self.realm, source, self.script_tier).map_err(SessionError::Realm)
    }

    /// Forced JavaScript execution tier for this session.
    #[must_use]
    pub const fn script_tier(&self) -> ae_jit::ScriptTier {
        self.script_tier
    }

    /// Forces the JavaScript execution tier for later evaluations in this
    /// session's realm. Tier 0 is the bytecode interpreter reference; higher
    /// tiers install the real `ae-jit` loop compiler and guarded regions.
    pub fn set_script_tier(&mut self, tier: ae_jit::ScriptTier) {
        self.script_tier = tier;
        ae_jit::configure_script_tier(&mut self.realm, tier);
        ae_base::phase_trace::record_script_tier(tier.label());
    }

    /// Sets the document base URL used by `window.location`, `document.URL`,
    /// `document.domain`, import maps, and module resolution.
    ///
    /// Spec: WHATWG HTML §2.5.3 & §8.1.6.5.
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm cannot update its base URL.
    pub fn set_url_base(&mut self, base: &str) -> Result<(), SessionError> {
        self.realm.set_url_base(base).map_err(SessionError::Realm)?;
        self.realm.set_script_referrer(base);
        Ok(())
    }

    /// Parses and merges one `<script type="importmap">` JSON document against
    /// `base_url` (WHATWG HTML §8.1.6.5).
    ///
    /// # Errors
    /// Returns [`SessionError`] if the import map JSON is malformed.
    pub fn register_import_map(&mut self, json: &str, base_url: &str) -> Result<(), SessionError> {
        self.realm
            .register_import_map(json, base_url)
            .map_err(SessionError::Realm)
    }

    /// Installs the embedder module loader backing `<script type="module">`
    /// and dynamic `import()` (WHATWG HTML §8.1.6.7).
    pub fn set_module_loader(&mut self, loader: impl Fn(&str) -> Result<String, String> + 'static) {
        self.realm.set_module_loader(loader);
    }

    /// Installs the embedder transport backing `fetch()` and `XMLHttpRequest`
    /// (WHATWG Fetch §5.6 & WHATWG XHR §4).
    pub fn install_fetch_host(&mut self, host: Box<dyn FetchHost>) {
        self.realm.install_fetch_host(host);
    }

    /// Installs a closure-backed `FetchHost` on this session's realm and emits
    /// `Network.*` CDP events around each exchange when that domain is enabled.
    pub fn set_fetch_handler<F>(&mut self, handler: F)
    where
        F: FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String> + 'static,
    {
        struct ClosureFetchHost<F>(F);
        impl<F> FetchHost for ClosureFetchHost<F>
        where
            F: FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String> + 'static,
        {
            fn fetch(&mut self, request: &HostFetchRequest) -> Result<HostFetchResponse, String> {
                (self.0)(request)
            }
        }

        let events = Rc::clone(&self.events);
        let network_enabled = Rc::clone(&self.network_enabled);
        let next_network_id = Rc::clone(&self.next_network_id);
        let network_bodies = Rc::clone(&self.network_bodies);
        let mut handler = handler;
        let host = ClosureFetchHost(move |request: &HostFetchRequest| {
            let number = next_network_id.get().saturating_add(1);
            next_network_id.set(number);
            let request_id = format!("net-{number}");
            if network_enabled.get() {
                events
                    .borrow_mut()
                    .push(network_request_event(&request_id, request, number));
            }
            match handler(request) {
                Ok(response) => {
                    if network_enabled.get() {
                        network_bodies
                            .borrow_mut()
                            .insert(request_id.clone(), response.body.clone());
                        let mut queue = events.borrow_mut();
                        queue.push(network_response_event(
                            &request_id,
                            &response,
                            response.body.len(),
                        ));
                        queue.push(Json::object([
                            ("method", Json::string("Network.loadingFinished")),
                            (
                                "params",
                                Json::object([
                                    ("requestId", Json::string(&request_id)),
                                    ("timestamp", Json::number(&0)),
                                    ("encodedDataLength", Json::number(&response.body.len())),
                                ]),
                            ),
                        ]));
                    }
                    Ok(response)
                }
                Err(message) => {
                    if network_enabled.get() {
                        events.borrow_mut().push(Json::object([
                            ("method", Json::string("Network.loadingFailed")),
                            (
                                "params",
                                Json::object([
                                    ("requestId", Json::string(&request_id)),
                                    ("timestamp", Json::number(&0)),
                                    ("type", Json::string("Fetch")),
                                    ("errorText", Json::string(&message)),
                                    ("canceled", Json::Bool(false)),
                                ]),
                            ),
                        ]));
                    }
                    Err(message)
                }
            }
        });
        self.install_fetch_host(Box::new(host));
    }

    /// Installs the origin-scoped Web Storage host backing `localStorage` and
    /// `sessionStorage` (WHATWG HTML §12.2).
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm rejects the storage installation.
    pub fn install_web_storage(
        &mut self,
        host: Box<dyn WebStorageHost>,
    ) -> Result<(), SessionError> {
        self.realm
            .install_web_storage(host)
            .map_err(SessionError::Realm)
    }

    /// Evaluates one page `<script type="module">` entry (WHATWG HTML §8.1.6.4).
    ///
    /// # Errors
    /// Returns [`SessionError`] on module resolution, syntax, or runtime failure.
    pub fn eval_page_module(
        &mut self,
        specifier: &str,
        inline_source: Option<&str>,
    ) -> Result<EvalOutcome, SessionError> {
        self.realm
            .eval_page_module(specifier, inline_source)
            .map_err(SessionError::Realm)
    }

    /// Sets the per-evaluation bytecode instruction fuel cap (`u64::MAX` disables).
    pub fn set_instruction_fuel(&mut self, fuel: u64) {
        self.realm.set_instruction_fuel(fuel);
    }

    /// Sets the cooperative macrotask/animation-frame wall-clock deadline (`None` disables).
    pub fn set_task_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.realm.set_task_deadline(deadline);
    }

    /// Sets the hard wall-clock evaluation deadline (`None` disables).
    pub fn set_eval_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.realm.set_eval_deadline(deadline);
    }

    /// Returns a thread-safe interrupt handle for stopping running JavaScript
    /// at the next VM safepoint.
    #[must_use]
    pub fn interrupt_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.realm.interrupt_handle()
    }

    /// Requests interruption of the current or next script execution.
    pub fn request_interrupt(&self) {
        self.realm.request_interrupt();
    }

    /// Clears a pending interrupt request so subsequent evaluations can run.
    pub fn clear_interrupt(&self) {
        self.realm.clear_interrupt();
    }

    /// Sets `document.currentScript` during classic script execution (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm cannot update the document state.
    pub fn set_current_script(&mut self, handle: Option<u64>) -> Result<(), SessionError> {
        self.realm
            .set_current_script(handle)
            .map_err(SessionError::Realm)
    }

    /// Dispatches a trusted non-bubbling `load` event at `handle` (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_element_load(&mut self, handle: u64) -> Result<(), SessionError> {
        self.realm
            .fire_dom_load(handle)
            .map_err(SessionError::Realm)
    }

    /// Dispatches a trusted non-bubbling `error` event at `handle` (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_element_error(&mut self, handle: u64) -> Result<(), SessionError> {
        self.realm
            .fire_dom_error(handle)
            .map_err(SessionError::Realm)
    }

    /// Fires trusted `DOMContentLoaded` on `document` and trusted `load` on `window`
    /// (WHATWG HTML §13.2.7).
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_dom_content_loaded_and_window_load(&mut self) -> Result<(), SessionError> {
        self.realm
            .fire_dom_content_loaded_and_window_load()
            .map_err(SessionError::Realm)
    }

    /// Configures whether cross-origin `Location` navigations record a
    /// [`PendingLocationNavigation`] instead of throwing `SecurityError`
    /// (WHATWG HTML §7.2.4).
    pub fn set_allow_cross_origin_navigation(&mut self, allow: bool) {
        self.realm.set_allow_cross_origin_navigation(allow);
    }

    /// Takes the latest JS-initiated non-fragment `Location` navigation
    /// (`location.href = ...`, `assign`, `replace`, `reload`), if any
    /// (WHATWG HTML §7.2.4).
    #[must_use]
    pub fn take_pending_navigation(&mut self) -> Option<PendingLocationNavigation> {
        self.realm.take_pending_navigation()
    }

    /// The form last submitted with its `submit` event not canceled, if any.
    #[must_use]
    pub fn take_accepted_submission(&mut self) -> Option<u64> {
        self.realm.take_accepted_submission()
    }

    /// Requests submission of the form `handle` with no submitter.
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm cannot run it.
    pub fn request_form_submit(&mut self, handle: u64) -> Result<(), SessionError> {
        self.realm
            .request_form_submit(handle)
            .map_err(SessionError::Realm)
    }

    /// Resets `document.readyState` back to `"loading"` and clears any stale
    /// pending navigation when a new document is loaded (WHATWG HTML §13.2.7).
    pub fn reset_document_ready_state(&mut self) {
        self.realm.reset_document_ready_state();
    }

    /// Triggers an opportunistic major GC pass when heap pressure crosses threshold.
    pub fn maybe_collect_major(&mut self) {
        let stats = self.realm.heap_stats();
        if stats.live_cells < self.next_major_gc_cells {
            return;
        }
        if self.realm.collect_major().is_ok() {
            let after = self.realm.heap_stats().live_cells;
            self.next_major_gc_cells = after.saturating_mul(2).max(MAJOR_GC_INITIAL_CELLS);
        }
    }

    /// Runs due timers and animation-frame callbacks at `now_ms`, returning
    /// whether any callback ran (or a timer callback threw).
    ///
    /// Spec: WHATWG HTML §8.6 (timers) and "update the rendering" (animation
    /// frame callbacks). The embedder owns the clock, so a headed shell that
    /// pumps on an idle tick and a conformance harness that pumps fixed
    /// instants observe the same deterministic behaviour.
    ///
    /// # Errors
    /// Returns [`SessionError`] when the interpreter fails.
    pub fn tick(&mut self, now_ms: i64) -> Result<bool, SessionError> {
        let report = self.tick_detailed(now_ms)?;
        Ok(report.ran_callbacks || report.dom_or_style_mutated)
    }

    /// Runs due timers and animation-frame callbacks at `now_ms`, reporting
    /// both callback activity and whether DOM/CSSOM/scroll/canvas state mutated.
    ///
    /// Spec: WHATWG HTML §8.6 (timers) and "update the rendering" (animation
    /// frame callbacks & layout observers).
    ///
    /// # Errors
    /// Returns [`SessionError`] when the interpreter fails.
    pub fn tick_detailed(&mut self, now_ms: i64) -> Result<TickReport, SessionError> {
        let before_epoch = self.realm.dom_mutation_epoch();
        let (timers, frames, _) = self
            .realm
            .tick_and_update_rendering(now_ms)
            .map_err(SessionError::Realm)?;
        let after_epoch = self.realm.dom_mutation_epoch();
        Ok(TickReport {
            ran_callbacks: timers.fired > 0 || frames > 0 || !timers.errors.is_empty(),
            dom_or_style_mutated: after_epoch != before_epoch,
            timers_fired: timers.fired,
            animation_frames_fired: frames,
            timer_errors: timers.errors.len(),
        })
    }

    /// Monotonic DOM/CSSOM/scroll/canvas mutation epoch reported by the active
    /// DOM host (`0` when no DOM is installed).
    #[must_use]
    pub fn dom_mutation_epoch(&self) -> u64 {
        self.realm.dom_mutation_epoch()
    }

    /// Whether any CSS animation lifecycle event listener has been registered
    /// in this session's realm.
    #[must_use]
    pub fn has_animation_event_listeners(&self) -> bool {
        self.realm.has_animation_event_listeners()
    }

    /// Dispatches a batch of CSS `@keyframes` animation lifecycle events
    /// (`animationstart`, `animationiteration`, `animationend`,
    /// `animationcancel`) in a single interpreter epoch (CSS Animations 1 §4.2).
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_animation_events_batch(
        &mut self,
        events: &[(u64, &str, &str, f64, &str)],
    ) -> Result<(), SessionError> {
        self.realm
            .fire_animation_events_batch(events)
            .map_err(SessionError::Realm)
    }

    /// Dispatches one CSS Transitions lifecycle event (`transitionrun`,
    /// `transitionstart`, `transitioncancel`) (CSS Transitions 2 §4).
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_transition_event(
        &mut self,
        handle: u64,
        event_type: &str,
        property: &str,
        elapsed_seconds: f64,
        pseudo_element: &str,
    ) -> Result<(), SessionError> {
        self.realm
            .fire_transition_event(
                handle,
                event_type,
                property,
                elapsed_seconds,
                pseudo_element,
            )
            .map_err(SessionError::Realm)
    }

    /// Dispatches one CSS `transitionend` event (CSS Transitions 2 §4).
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_transition_end(
        &mut self,
        handle: u64,
        property: &str,
        elapsed_seconds: f64,
        pseudo_element: &str,
    ) -> Result<(), SessionError> {
        self.realm
            .fire_transition_end(handle, property, elapsed_seconds, pseudo_element)
            .map_err(SessionError::Realm)
    }

    /// Earliest host timestamp (in milliseconds) at which this session next
    /// needs a wakeup for pending `requestAnimationFrame` callbacks or timers,
    /// or `None` when completely idle.
    pub fn next_wake_deadline_ms(&mut self, now_ms: i64) -> Option<i64> {
        self.realm.next_wake_deadline_i64(now_ms)
    }

    /// Fires one host-generated mouse event at the DOM node identified by
    /// `handle`, returning `false` when a listener canceled it.
    ///
    /// Spec: UI Events §3.2/§5.3 and WHATWG DOM §2.9. The realm dispatches the
    /// trusted event to `addEventListener` and `on*` listeners; the caller
    /// runs any activation behavior when the result is `true`.
    ///
    /// # Errors
    /// The realm has no document, or a listener threw.
    pub fn fire_mouse_event(
        &mut self,
        handle: u64,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
        button: u16,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_mouse_event(handle, kind, client_x, client_y, button)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `MouseEvent` with full modifiers, buttons, and related target.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_mouse_event_with(
        &mut self,
        handle: u64,
        data: HostMouseData<'_>,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_mouse_event_with(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `PointerEvent` including coalesced and predicted samples.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_pointer_event(
        &mut self,
        handle: u64,
        data: HostPointerData<'_>,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_pointer_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `WheelEvent`.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_wheel_event(
        &mut self,
        handle: u64,
        data: HostWheelData,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_wheel_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `KeyboardEvent`.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_key_event(
        &mut self,
        handle: u64,
        data: HostKeyData<'_>,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_key_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `CompositionEvent`.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_composition_event(
        &mut self,
        handle: u64,
        data: HostCompositionData<'_>,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_composition_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `InputEvent`.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_input_event(
        &mut self,
        handle: u64,
        data: HostInputEventData<'_>,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_input_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// The node handle native input at `(x, y)` goes to, if any.
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm cannot be entered.
    pub fn input_target_at(&mut self, x: f64, y: f64) -> Result<Option<u64>, SessionError> {
        self.realm
            .dom_input_target_at(x, y)
            .map_err(SessionError::Realm)
    }

    /// A text control's selection in UTF-16 units and whether it runs
    /// backward, if one was recorded.
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm cannot be entered.
    pub fn text_selection(
        &mut self,
        handle: u64,
    ) -> Result<Option<(u32, u32, bool)>, SessionError> {
        self.realm
            .dom_text_selection(handle)
            .map_err(SessionError::Realm)
    }

    /// Moves a text control's selection after a user edit or caret key.
    ///
    /// # Errors
    /// Returns [`SessionError`] when the realm cannot be entered.
    pub fn set_text_selection(
        &mut self,
        handle: u64,
        start: u32,
        end: u32,
        backward: bool,
    ) -> Result<(), SessionError> {
        self.realm
            .set_dom_text_selection(handle, start, end, backward)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `FocusEvent`.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_focus_event(
        &mut self,
        handle: u64,
        data: HostFocusData<'_>,
    ) -> Result<(), SessionError> {
        self.realm
            .fire_dom_focus_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Fires a trusted host `TouchEvent`.
    ///
    /// # Errors
    /// Returns [`SessionError`] when dispatch fails.
    pub fn fire_touch_event(
        &mut self,
        handle: u64,
        data: HostTouchData<'_>,
    ) -> Result<bool, SessionError> {
        self.realm
            .fire_dom_touch_event(handle, data)
            .map_err(SessionError::Realm)
    }

    /// Answer one CDP JSON-RPC message. Protocol failures are JSON errors.
    #[must_use]
    pub fn cdp(&mut self, message: &str) -> String {
        json::stringify(&self.cdp_message(message))
    }

    /// Answer one `WebDriver` `BiDi` command. `script.evaluate` uses the same
    /// `JavaScript` value as [`Self::cdp`] `Runtime.evaluate`.
    #[must_use]
    pub fn bidi(&mut self, message: &str) -> String {
        json::stringify(&self.bidi_message(message))
    }
}
