#![forbid(unsafe_code)]

//! CDP and `WebDriver` `BiDi` session over an explicit snapshot and `ae-js-vm`.
//!
//! Spec: Aux Engine SPEC §20. The session answers CDP domains for
//! `Browser`, `Target`, `Page`, `Runtime`, `DOM`, `Accessibility`, `Network`,
//! `Fetch`, `Emulation`, `Input`, `Debugger`, `Performance`, `Log`, `Tracing`,
//! `Security`, `Storage`, `HeapProfiler`, `SystemInfo`, and `ServiceWorker`,
//! including `Runtime.evaluate`, `Runtime.callFunctionOn`,
//! `Page.navigate`/`getFrameTree`/`getNavigationHistory`/`captureScreenshot`,
//! `DOM.getDocument`/`querySelector(All)`/`getAttributes`/`describeNode`/
//! `performSearch`/`requestChildNodes`, `Accessibility.getFullAXTree`/
//! `getPartialAXTree`/`queryAXTree`, `Network.*` event capture around
//! `FetchHost` exchanges, and `Input.*` validation. `WebDriver` `BiDi`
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
//! Geometry, paint, and live input injection remain host-owned: `Page.captureScreenshot`
//! reports a deterministic 1x1 PNG, `DOM.getBoxModel` answers a server error
//! until a layout host is attached, and input commands validate protocol shape
//! for the embedder to dispatch. `WebDriver` Classic, Perfetto, and the full CDP
//! surface are absent.

mod json;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

use ae_a11y::{AccessibleNode, Snapshot, SnapshotNode, Toggle, accessibility_tree};
pub use ae_gc::{GcConfig, GcHeapStats};
use ae_js_vm::{DomHost, DomHostError, EvalOutcome, HostMouseEvent, Realm, VmError};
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
/// Deterministic 1x1 transparent PNG returned by protocol-only screenshot commands.
const TINY_PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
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
    accessibility_enabled: bool,
    debugger_enabled: bool,
    debugger_paused: bool,
    next_search_id: u64,
    search_results: BTreeMap<String, Vec<u32>>,
    scripts_on_new_document: BTreeMap<String, String>,
    compiled_scripts: BTreeMap<String, String>,
    next_script_id: u64,
    cdp_navigation: u64,
    emulation: BTreeMap<String, Json>,
    network_preferences: BTreeMap<String, Json>,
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
            accessibility_enabled: false,
            debugger_enabled: false,
            debugger_paused: false,
            next_search_id: 0,
            search_results: BTreeMap::new(),
            scripts_on_new_document: BTreeMap::new(),
            compiled_scripts: BTreeMap::new(),
            next_script_id: 0,
            cdp_navigation: 0,
            emulation: BTreeMap::new(),
            network_preferences: BTreeMap::new(),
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

    #[allow(clippy::too_many_lines)]
    #[allow(clippy::match_same_arms)]
    fn cdp_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return rpc_error(Json::Null, PARSE_ERROR, &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return rpc_error(id, INVALID_REQUEST, "method is missing");
        };
        match method {
            "Browser.getVersion" => rpc_ok(id, browser_version()),
            "Browser.getBrowserCommandLine" => {
                rpc_ok(id, Json::object([("arguments", Json::Array(Vec::new()))]))
            }
            "Browser.getWindowForTarget" => rpc_ok(id, Self::window_for_target()),
            "Browser.getWindowBounds" => rpc_ok(id, Self::window_bounds()),
            "Browser.setWindowBounds" => {
                if request.params_field("bounds").is_none() {
                    return missing_param(id, method, "bounds");
                }
                rpc_ok(id, Json::object([]))
            }
            "Browser.close" => rpc_ok(id, Json::object([])),
            "Target.setDiscoverTargets" => {
                let Some(discover) = request.params_field("discover").and_then(Json::as_bool)
                else {
                    return missing_param(id, method, "discover");
                };
                if discover {
                    self.push_event(target_created_event());
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.setAutoAttach" => {
                let Some(auto_attach) = request.params_field("autoAttach").and_then(Json::as_bool)
                else {
                    return missing_param(id, method, "autoAttach");
                };
                if auto_attach {
                    self.push_event(target_attached_event());
                }
                rpc_ok(id, Json::object([]))
            }
            "Target.getTargets" => rpc_ok(
                id,
                Json::object([(
                    "targetInfos",
                    Json::Array(vec![page_target_info(&self.current_url)]),
                )]),
            ),
            "Target.getTargetInfo" => rpc_ok(
                id,
                Json::object([("targetInfo", page_target_info(&self.current_url))]),
            ),
            "Target.attachToTarget" => {
                if request
                    .params_field("targetId")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "targetId");
                }
                rpc_ok(
                    id,
                    Json::object([("sessionId", Json::string("aux-session-1"))]),
                )
            }
            "Target.attachToBrowserTarget" => rpc_ok(
                id,
                Json::object([("sessionId", Json::string("aux-browser-session-1"))]),
            ),
            "Target.detachFromTarget" | "Target.activateTarget" | "Target.sendMessageToTarget" => {
                rpc_ok(id, Json::object([]))
            }
            "Target.createTarget" => {
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                let target_id = format!("aux-target-{}", self.next_bidi_id + 1);
                rpc_ok(id, Json::object([("targetId", Json::string(&target_id))]))
            }
            "Target.closeTarget" => {
                if request
                    .params_field("targetId")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "targetId");
                }
                rpc_ok(id, Json::object([("success", Json::Bool(true))]))
            }
            "Page.enable" => {
                self.page_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Page.disable" => {
                self.page_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Page.navigate" => self.cdp_page_navigate(&request, id),
            "Page.reload" => self.cdp_page_reload(id),
            "Page.getFrameTree" | "Page.getResourceTree" => rpc_ok(
                id,
                Json::object([("frameTree", frame_tree(&self.current_url))]),
            ),
            "Page.getNavigationHistory" => rpc_ok(id, self.navigation_history()),
            "Page.setLifecycleEventsEnabled"
            | "Page.setBypassCSP"
            | "Page.bringToFront"
            | "Page.handleJavaScriptDialog"
            | "Page.stopLoading"
            | "Page.stopScreencast"
            | "Page.setDownloadBehavior"
            | "Page.setDocumentContent" => rpc_ok(id, Json::object([])),
            "Page.addScriptToEvaluateOnNewDocument" => {
                let Some(source) = request.params_field("source").and_then(Json::as_str) else {
                    return missing_param(id, method, "source");
                };
                self.next_script_id = self.next_script_id.saturating_add(1);
                let identifier = format!("script-{}", self.next_script_id);
                self.scripts_on_new_document
                    .insert(identifier.clone(), source.to_owned());
                rpc_ok(
                    id,
                    Json::object([("identifier", Json::string(&identifier))]),
                )
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                let Some(identifier) = request.params_field("identifier").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "identifier");
                };
                self.scripts_on_new_document.remove(identifier);
                rpc_ok(id, Json::object([]))
            }
            "Page.getLayoutMetrics" => rpc_ok(id, layout_metrics()),
            "Page.captureScreenshot" => {
                rpc_ok(id, Json::object([("data", Json::string(TINY_PNG_BASE64))]))
            }
            "Page.createIsolatedWorld" => {
                rpc_ok(id, Json::object([("executionContextId", Json::number(&2))]))
            }
            "Page.startScreencast" => rpc_ok(id, Json::object([])),
            "Runtime.evaluate" => self.cdp_evaluate(&request, id),
            "Runtime.enable" => {
                self.runtime_enabled = true;
                self.push_event(execution_context_created_event(&self.current_url));
                rpc_ok(id, Json::object([]))
            }
            "Runtime.disable" => {
                self.runtime_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Runtime.callFunctionOn" => self.cdp_call_function_on(&request, id),
            "Runtime.getProperties" => Self::cdp_get_properties(&request, id),
            "Runtime.globalLexicalScopeNames" => {
                rpc_ok(id, Json::object([("names", Json::Array(Vec::new()))]))
            }
            "Runtime.compileScript" => {
                let Some(expression) = request.params_field("expression").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "source");
                };
                self.next_script_id = self.next_script_id.saturating_add(1);
                let script_id = format!("script-{}", self.next_script_id);
                self.compiled_scripts
                    .insert(script_id.clone(), expression.to_owned());
                rpc_ok(id, Json::object([("scriptId", Json::string(&script_id))]))
            }
            "Runtime.runScript" => {
                let Some(script_id) = request.params_field("scriptId").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "scriptId");
                };
                let Some(expression) = self.compiled_scripts.get(script_id).cloned() else {
                    return rpc_error(id, SERVER_ERROR, "Runtime.runScript: unknown scriptId");
                };
                match self.evaluate(&expression) {
                    Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
                    Err(text) => rpc_ok(
                        id,
                        Json::object([
                            (
                                "result",
                                Json::object([("type", Json::string("undefined"))]),
                            ),
                            (
                                "exceptionDetails",
                                Json::object([("text", Json::string(&text))]),
                            ),
                        ]),
                    ),
                }
            }
            "Runtime.releaseObject"
            | "Runtime.releaseObjectGroup"
            | "Runtime.discardConsoleEntries"
            | "Runtime.setCustomObjectFormatterEnabled"
            | "Runtime.runIfWaitingForDebugger"
            | "Runtime.terminateExecution"
            | "Runtime.addBinding"
            | "Runtime.removeBinding" => rpc_ok(id, Json::object([])),
            "Runtime.getIsolateId" => {
                rpc_ok(id, Json::object([("id", Json::string("aux-isolate-1"))]))
            }
            "Runtime.getHeapUsage" => rpc_ok(
                id,
                Json::object([
                    (
                        "usedSize",
                        Json::number(&self.realm.heap_stats().live_cells),
                    ),
                    (
                        "totalSize",
                        Json::number(&self.realm.heap_stats().live_cells),
                    ),
                ]),
            ),
            "DOM.getDocument" => match self.document_root() {
                Ok(root) => rpc_ok(id, Json::object([("root", root)])),
                Err(error) => rpc_error(id, SERVER_ERROR, &error.to_string()),
            },
            "DOM.enable" | "DOM.disable" | "DOM.hideHighlight" | "DOM.showHighlight" => {
                rpc_ok(id, Json::object([]))
            }
            "DOM.querySelector" => self.cdp_query_selector(&request, id),
            "DOM.querySelectorAll" => self.cdp_query_selector_all(&request, id),
            "DOM.getOuterHTML" => self.cdp_outer_html(&request, id),
            "DOM.setAttributeValue" => self.cdp_set_attribute_value(&request, id),
            "DOM.removeNode" => self.cdp_remove_node(&request, id),
            "DOM.requestChildNodes" => self.cdp_request_child_nodes(&request, id),
            "DOM.getAttributes" => self.cdp_dom_get_attributes(&request, id),
            "DOM.describeNode" => self.cdp_dom_describe_node(&request, id),
            "DOM.pushNodesByBackendIdsToFrontend" => Self::cdp_dom_push_nodes(&request, id),
            "DOM.focus" => self.cdp_dom_focus(&request, id),
            "DOM.performSearch" => self.cdp_dom_perform_search(&request, id),
            "DOM.getSearchResults" => self.cdp_dom_get_search_results(&request, id),
            "DOM.discardSearchResults" => self.cdp_dom_discard_search_results(&request, id),
            "DOM.resolveNode" => self.cdp_dom_resolve_node(&request, id),
            "DOM.getBoxModel" | "DOM.getContentQuads" => {
                if request.params_field("nodeId").is_none()
                    && request.params_field("backendNodeId").is_none()
                    && request.params_field("objectId").is_none()
                {
                    missing_node_id(id, method)
                } else {
                    rpc_error(
                        id,
                        SERVER_ERROR,
                        &format!("{method}: layout geometry unavailable in this session"),
                    )
                }
            }
            "DOM.setOuterHTML"
            | "DOM.setNodeValue"
            | "DOM.setNodeName"
            | "DOM.setFileInputFiles"
            | "DOM.getNodeForLocation" => rpc_error(
                id,
                SERVER_ERROR,
                &format!("{method}: unsupported by this document bridge"),
            ),
            "Accessibility.enable" => {
                self.accessibility_enabled = true;
                rpc_ok(id, Json::object([]))
            }
            "Accessibility.disable" => {
                self.accessibility_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Accessibility.getFullAXTree" => rpc_ok(id, self.cdp_accessibility_full()),
            "Accessibility.getPartialAXTree" => self.cdp_accessibility_partial(&request, id),
            "Accessibility.getRootAXNode" => self.cdp_accessibility_root(id),
            "Accessibility.getAXNodeAndAncestors" => self.cdp_accessibility_ancestors(&request, id),
            "Accessibility.queryAXTree" => self.cdp_accessibility_query(&request, id),
            "Accessibility.getChildAXNodes" => self.cdp_accessibility_children(id),
            "Network.enable" => {
                self.network_enabled.set(true);
                rpc_ok(id, Json::object([]))
            }
            "Network.disable" => {
                self.network_enabled.set(false);
                rpc_ok(id, Json::object([]))
            }
            "Network.setCacheDisabled"
            | "Network.setBypassServiceWorker"
            | "Network.setBlockedURLs"
            | "Network.setExtraHTTPHeaders"
            | "Network.setUserAgentOverride"
            | "Network.emulateNetworkConditions"
            | "Network.setCookie"
            | "Network.deleteCookie"
            | "Network.clearBrowserCache"
            | "Network.setRequestInterception"
            | "Network.setAttachDebugStack" => {
                if method == "Network.setUserAgentOverride"
                    && request
                        .params_field("userAgent")
                        .and_then(Json::as_str)
                        .is_none()
                {
                    return missing_param(id, method, "userAgent");
                }
                if method == "Network.setCacheDisabled"
                    && request
                        .params_field("cacheDisabled")
                        .and_then(Json::as_bool)
                        .is_none()
                {
                    return missing_param(id, method, "cacheDisabled");
                }
                if let Some(params) = request.field("params") {
                    self.network_preferences
                        .insert(method.to_owned(), params.clone());
                }
                if method == "Network.setCookie" {
                    match self.bidi_command("storage.setCookie", &request) {
                        Ok(_) => rpc_ok(id, Json::object([("success", Json::Bool(true))])),
                        Err(_) => rpc_ok(id, Json::object([("success", Json::Bool(false))])),
                    }
                } else {
                    rpc_ok(id, Json::object([]))
                }
            }
            "Network.clearBrowserCookies" => rpc_ok(id, Json::object([])),
            "Network.getCookies" | "Network.getAllCookies" => {
                rpc_ok(id, Json::object([("cookies", Json::Array(Vec::new()))]))
            }
            "Network.getResponseBody" => self.cdp_network_response_body(&request, id),
            "Network.getRequestPostData" => {
                if request
                    .params_field("requestId")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "requestId");
                }
                rpc_ok(id, Json::object([("postData", Json::string(""))]))
            }
            "Fetch.enable"
            | "Fetch.disable"
            | "Fetch.continueRequest"
            | "Fetch.continueWithAuth"
            | "Fetch.continueResponse"
            | "Fetch.fulfillRequest"
            | "Fetch.failRequest" => rpc_ok(id, Json::object([])),
            "Fetch.getResponseBody" => self.cdp_network_response_body(&request, id),
            "Emulation.setDeviceMetricsOverride" => {
                let width = request.params_field("width").and_then(Json::as_f64);
                let height = request.params_field("height").and_then(Json::as_f64);
                if width.is_none() || height.is_none() {
                    return missing_param(id, method, "width/height");
                }
                self.emulation.insert(
                    method.to_owned(),
                    request.field("params").cloned().unwrap_or(Json::Null),
                );
                rpc_ok(id, Json::object([]))
            }
            "Emulation.clearDeviceMetricsOverride"
            | "Emulation.clearGeolocationOverride"
            | "Emulation.setTouchEmulationEnabled"
            | "Emulation.setFocusEmulationEnabled"
            | "Emulation.setScriptExecutionDisabled"
            | "Emulation.setEmulatedMedia"
            | "Emulation.setLocaleOverride"
            | "Emulation.setTimezoneOverride"
            | "Emulation.setGeolocationOverride"
            | "Emulation.setUserAgentOverride"
            | "Emulation.setDefaultBackgroundColorOverride"
            | "Emulation.setEmulatedVisionDeficiency"
            | "Emulation.setCPUThrottlingRate" => {
                if method == "Emulation.setUserAgentOverride"
                    && request
                        .params_field("userAgent")
                        .and_then(Json::as_str)
                        .is_none()
                {
                    return missing_param(id, method, "userAgent");
                }
                self.emulation.insert(method.to_owned(), Json::Null);
                rpc_ok(id, Json::object([]))
            }
            "Input.dispatchMouseEvent" => {
                let kind = request.params_field("type").and_then(Json::as_str);
                if !matches!(
                    kind,
                    Some("mousePressed" | "mouseReleased" | "mouseMoved" | "mouseWheel")
                ) {
                    return rpc_error(
                        id,
                        INVALID_PARAMS,
                        "Input.dispatchMouseEvent requires a valid params.type",
                    );
                }
                if request.params_field("x").and_then(Json::as_f64).is_none()
                    || request.params_field("y").and_then(Json::as_f64).is_none()
                {
                    return missing_param(id, method, "x/y");
                }
                if kind == Some("mousePressed") || kind == Some("mouseReleased") {
                    let button = request.params_field("button").and_then(Json::as_str);
                    if !matches!(
                        button,
                        Some("none" | "left" | "middle" | "right" | "back" | "forward")
                    ) {
                        return rpc_error(
                            id,
                            INVALID_PARAMS,
                            "Input.dispatchMouseEvent requires params.button",
                        );
                    }
                }
                rpc_ok(id, Json::object([]))
            }
            "Input.dispatchKeyEvent" => {
                let kind = request.params_field("type").and_then(Json::as_str);
                if !matches!(kind, Some("keyDown" | "keyUp" | "rawKeyDown" | "char")) {
                    return rpc_error(
                        id,
                        INVALID_PARAMS,
                        "Input.dispatchKeyEvent requires a valid params.type",
                    );
                }
                rpc_ok(id, Json::object([]))
            }
            "Input.insertText" => {
                if request
                    .params_field("text")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "text");
                }
                rpc_ok(id, Json::object([]))
            }
            "Input.dispatchTouchEvent" => {
                if request
                    .params_field("type")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "type");
                }
                if request
                    .params_field("touchPoints")
                    .and_then(|points| match points {
                        Json::Array(_) => Some(()),
                        _ => None,
                    })
                    .is_none()
                {
                    return missing_param(id, method, "touchPoints");
                }
                rpc_ok(id, Json::object([]))
            }
            "Input.synthesizeScrollGesture" => {
                if request.params_field("x").and_then(Json::as_f64).is_none()
                    || request.params_field("y").and_then(Json::as_f64).is_none()
                {
                    return missing_param(id, method, "x/y");
                }
                rpc_ok(id, Json::object([]))
            }
            "Input.setIgnoreInputEvents" => {
                if request
                    .params_field("ignore")
                    .and_then(Json::as_bool)
                    .is_none()
                {
                    return missing_param(id, method, "ignore");
                }
                rpc_ok(id, Json::object([]))
            }
            "Input.dispatchDragEvent" => {
                if request
                    .params_field("type")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "type");
                }
                rpc_ok(id, Json::object([]))
            }
            "Debugger.enable" => {
                self.debugger_enabled = true;
                self.push_event(Json::object([
                    ("method", Json::string("Debugger.scriptParsed")),
                    (
                        "params",
                        Json::object([
                            ("scriptId", Json::string("script-1")),
                            ("url", Json::string(&self.current_url)),
                            ("startLine", Json::number(&0)),
                            ("startColumn", Json::number(&0)),
                            ("endLine", Json::number(&0)),
                            ("endColumn", Json::number(&0)),
                            ("executionContextId", Json::number(&1)),
                            ("hash", Json::string("")),
                        ]),
                    ),
                ]));
                rpc_ok(
                    id,
                    Json::object([("debuggerId", Json::string("aux-debugger-1"))]),
                )
            }
            "Debugger.disable" => {
                self.debugger_enabled = false;
                rpc_ok(id, Json::object([]))
            }
            "Debugger.setBreakpointsActive"
            | "Debugger.setSkipAllPauses"
            | "Debugger.setPauseOnExceptions"
            | "Debugger.setBlackboxPatterns"
            | "Debugger.setAsyncCallStackDepth"
            | "Debugger.removeBreakpoint"
            | "Debugger.continueToLocation"
            | "Debugger.restartFrame"
            | "Debugger.setScriptSource" => rpc_ok(id, Json::object([])),
            "Debugger.setBreakpoint" | "Debugger.setBreakpointByUrl" => rpc_ok(
                id,
                Json::object([
                    ("breakpointId", Json::string("bp-1")),
                    (
                        "actualLocation",
                        Json::object([
                            ("scriptId", Json::string("script-1")),
                            ("lineNumber", Json::number(&0)),
                        ]),
                    ),
                    ("locations", Json::Array(Vec::new())),
                ]),
            ),
            "Debugger.getScriptSource" => {
                rpc_ok(id, Json::object([("scriptSource", Json::string(""))]))
            }
            "Debugger.getPossibleBreakpoints" => {
                rpc_ok(id, Json::object([("locations", Json::Array(Vec::new()))]))
            }
            "Debugger.evaluateOnCallFrame" => {
                let Some(expression) = request.params_field("expression").and_then(Json::as_str)
                else {
                    return missing_param(id, method, "expression");
                };
                match self.evaluate(expression) {
                    Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
                    Err(text) => rpc_ok(
                        id,
                        Json::object([
                            (
                                "result",
                                Json::object([("type", Json::string("undefined"))]),
                            ),
                            (
                                "exceptionDetails",
                                Json::object([("text", Json::string(&text))]),
                            ),
                        ]),
                    ),
                }
            }
            "Debugger.resume" | "Debugger.stepOver" | "Debugger.stepInto" | "Debugger.stepOut" => {
                self.debugger_paused = false;
                rpc_ok(id, Json::object([]))
            }
            "Debugger.pause" => {
                self.debugger_paused = true;
                self.push_event(Json::object([
                    ("method", Json::string("Debugger.paused")),
                    (
                        "params",
                        Json::object([
                            ("callFrames", Json::Array(Vec::new())),
                            ("reason", Json::string("other")),
                            ("hitBreakpoints", Json::Array(Vec::new())),
                        ]),
                    ),
                ]));
                rpc_ok(id, Json::object([]))
            }
            "Performance.enable"
            | "Performance.disable"
            | "Performance.setTimeDomain"
            | "Log.enable"
            | "Log.disable"
            | "Log.clear"
            | "Log.startViolationsReport"
            | "Security.enable"
            | "Security.disable"
            | "Security.setIgnoreCertificateErrors"
            | "Tracing.start"
            | "Tracing.end"
            | "HeapProfiler.enable"
            | "HeapProfiler.disable"
            | "HeapProfiler.collectGarbage"
            | "HeapProfiler.startTrackingHeapObjects"
            | "HeapProfiler.stopTrackingHeapObjects"
            | "ServiceWorker.enable"
            | "ServiceWorker.disable"
            | "ServiceWorker.skipWaiting"
            | "ServiceWorker.stopAllWorkers"
            | "Overlay.enable"
            | "Overlay.disable"
            | "Overlay.hideHighlight"
            | "Inspector.enable"
            | "Inspector.disable" => rpc_ok(id, Json::object([])),
            "Performance.getMetrics" => rpc_ok(
                id,
                Json::object([(
                    "metrics",
                    Json::Array(vec![
                        Json::object([
                            ("name", Json::string("Timestamp")),
                            ("value", Json::number(&0)),
                        ]),
                        Json::object([
                            ("name", Json::string("TaskDuration")),
                            ("value", Json::number(&0)),
                        ]),
                    ]),
                )]),
            ),
            "Tracing.getCategories" => {
                rpc_ok(id, Json::object([("categories", Json::Array(Vec::new()))]))
            }
            "Tracing.requestMemoryDump" => rpc_ok(
                id,
                Json::object([
                    ("dumpGuid", Json::string("aux-dump-1")),
                    ("success", Json::Bool(true)),
                ]),
            ),
            "SystemInfo.getInfo" => rpc_ok(
                id,
                Json::object([
                    ("gpu", Json::object([("devices", Json::Array(Vec::new()))])),
                    ("modelName", Json::string("")),
                    ("modelVersion", Json::string("")),
                    ("commandLine", Json::string("")),
                    ("operatingSystem", Json::string(std::env::consts::OS)),
                ]),
            ),
            "Storage.getUsageAndQuota" => {
                if request
                    .params_field("origin")
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return missing_param(id, method, "origin");
                }
                rpc_ok(
                    id,
                    Json::object([
                        ("usage", Json::number(&0)),
                        ("quota", Json::number(&0)),
                        ("overrideActive", Json::Bool(false)),
                        ("usageBreakdown", Json::Array(Vec::new())),
                    ]),
                )
            }
            "Storage.clearDataForOrigin" => rpc_ok(id, Json::object([])),
            _ => rpc_error(id, METHOD_NOT_FOUND, "method not found"),
        }
    }

    fn cdp_evaluate(&mut self, request: &Json, id: Json) -> Json {
        let Some(expression) = expression(request) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Runtime.evaluate requires params.expression",
            );
        };
        match self.evaluate(expression) {
            Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
            Err(text) => rpc_ok(
                id,
                Json::object([
                    (
                        "result",
                        Json::object([
                            ("type", Json::string("object")),
                            ("subtype", Json::string("error")),
                            ("description", Json::string(&text)),
                        ]),
                    ),
                    (
                        "exceptionDetails",
                        Json::object([("text", Json::string(&text))]),
                    ),
                ]),
            ),
        }
    }

    fn bidi_message(&mut self, message: &str) -> Json {
        let request = match json::parse(message) {
            Ok(value) => value,
            Err(error) => return bidi_error(Json::Null, "invalid argument", &error.to_string()),
        };
        let id = request_id(&request);
        let Some(method) = request_method(&request) else {
            return bidi_error(id, "invalid argument", "method is missing");
        };
        match self.bidi_command(method, &request) {
            Ok(result) => bidi_ok(id, result),
            Err((error, message)) => bidi_error(id, error, message),
        }
    }

    #[allow(
        clippy::too_many_lines,
        clippy::match_same_arms,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn bidi_command(
        &mut self,
        method: &str,
        request: &Json,
    ) -> Result<Json, (&'static str, &'static str)> {
        let params = request.field("params");
        match method {
            "session.status" => Ok(Json::object([
                ("ready", Json::Bool(true)),
                ("message", Json::string("")),
            ])),
            "session.new" => Ok(Json::object([
                ("sessionId", Json::string("aux-bidi-session-1")),
                (
                    "capabilities",
                    Json::object([
                        ("acceptInsecureCerts", Json::Bool(false)),
                        ("browserName", Json::string("aux-engine")),
                        ("browserVersion", Json::string("0.1.0")),
                        ("platformName", Json::string(std::env::consts::OS)),
                        ("setWindowRect", Json::Bool(true)),
                        ("userAgent", Json::string("Aux Engine/0.1.0")),
                        ("proxy", Json::object([])),
                    ]),
                ),
            ])),
            "session.end" => Ok(Json::object([])),
            "session.subscribe" => {
                let events = params
                    .and_then(|params| params.field("events"))
                    .and_then(json_string_array)
                    .filter(|events| !events.is_empty())
                    .ok_or((
                        "invalid argument",
                        "params.events must be a non-empty array",
                    ))?;
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                let subscription = format!("sub-{}", self.next_bidi_id);
                let set: BTreeSet<String> = events.into_iter().collect();
                for event in &set {
                    self.bidi_subscriptions.insert(event.clone());
                }
                self.bidi_subscription_ids.insert(subscription.clone(), set);
                Ok(Json::object([(
                    "subscription",
                    Json::string(&subscription),
                )]))
            }
            "session.unsubscribe" => {
                let ids = params
                    .and_then(|params| params.field("subscriptions"))
                    .and_then(json_string_array);
                if let Some(ids) = ids {
                    for id in ids {
                        self.bidi_subscription_ids.remove(&id);
                    }
                } else if let Some(events) = params
                    .and_then(|params| params.field("events"))
                    .and_then(json_string_array)
                {
                    for event in &events {
                        self.bidi_subscriptions.remove(event);
                        for set in self.bidi_subscription_ids.values_mut() {
                            set.remove(event);
                        }
                    }
                } else {
                    return Err((
                        "invalid argument",
                        "session.unsubscribe requires subscriptions or events",
                    ));
                }
                self.bidi_subscriptions = self
                    .bidi_subscription_ids
                    .values()
                    .flat_map(|set| set.iter().cloned())
                    .collect();
                Ok(Json::object([]))
            }
            "browsingContext.getTree" => {
                let root = params
                    .and_then(|params| params.field("root"))
                    .and_then(Json::as_str);
                if let Some(root) = root
                    && !self.bidi_contexts.iter().any(|context| context.id == root)
                {
                    return Err(("no such frame", "unknown browsing context"));
                }
                let max_depth = params
                    .and_then(|params| params.field("maxDepth"))
                    .and_then(Json::as_f64)
                    .map(|value| value.max(0.0) as usize);
                let roots: Vec<&BidiContextState> = match root {
                    Some(root) => self
                        .bidi_contexts
                        .iter()
                        .filter(|context| context.id == root)
                        .collect(),
                    None => self
                        .bidi_contexts
                        .iter()
                        .filter(|context| context.parent.is_none())
                        .collect(),
                };
                let contexts = roots
                    .into_iter()
                    .map(|context| self.bidi_context_tree(context, max_depth, 0))
                    .collect();
                Ok(Json::object([("contexts", Json::Array(contexts))]))
            }
            "browsingContext.create" => {
                let kind = params
                    .and_then(|params| params.field("type"))
                    .and_then(Json::as_str)
                    .unwrap_or("tab");
                if !matches!(kind, "tab" | "window") {
                    return Err(("invalid argument", "params.type must be tab or window"));
                }
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                let id = format!("aux-context-{}", self.next_bidi_id + 1);
                self.bidi_contexts.push(BidiContextState {
                    id: id.clone(),
                    url: "about:blank".to_owned(),
                    parent: None,
                    children: Vec::new(),
                    width: 800.0,
                    height: 600.0,
                });
                let context = self
                    .bidi_context_info(&id)
                    .unwrap_or_else(|| Json::Object(Vec::new()));
                self.push_bidi_event(
                    "browsingContext.contextCreated",
                    Json::object([("context", context)]),
                );
                Ok(Json::object([("context", Json::string(&id))]))
            }
            "browsingContext.close" => {
                let context = bidi_required_context(params)?;
                if !self.bidi_contexts.iter().any(|entry| entry.id == context) {
                    return Err(("no such frame", "unknown browsing context"));
                }
                self.bidi_contexts.retain(|entry| entry.id != context);
                for entry in &mut self.bidi_contexts {
                    entry.children.retain(|child| child != context);
                }
                self.push_bidi_event(
                    "browsingContext.contextDestroyed",
                    Json::object([
                        ("context", Json::string(context)),
                        ("url", Json::string("about:blank")),
                    ]),
                );
                Ok(Json::object([]))
            }
            "browsingContext.navigate" => {
                let context = bidi_required_context(params)?;
                let url = params
                    .and_then(|params| params.field("url"))
                    .and_then(Json::as_str)
                    .filter(|url| !url.is_empty())
                    .ok_or(("invalid argument", "params.url must be a non-empty string"))?;
                let wait = params
                    .and_then(|params| params.field("wait"))
                    .and_then(Json::as_str)
                    .unwrap_or("none");
                if !matches!(wait, "none" | "interactive" | "complete") {
                    return Err((
                        "invalid argument",
                        "params.wait must be none, interactive, or complete",
                    ));
                }
                let context_index = self
                    .bidi_contexts
                    .iter()
                    .position(|entry| entry.id == context)
                    .ok_or(("no such frame", "unknown browsing context"))?;
                self.bidi_navigation = self.bidi_navigation.saturating_add(1);
                let navigation = format!("nav-{}", self.bidi_navigation);
                url.clone_into(&mut self.bidi_contexts[context_index].url);
                url.clone_into(&mut self.current_url);
                self.bidi_history.truncate(self.bidi_history_index + 1);
                self.bidi_history.push(url.to_owned());
                self.bidi_history_index = self.bidi_history.len().saturating_sub(1);
                self.push_bidi_event(
                    "browsingContext.navigationStarted",
                    Json::object([
                        ("context", Json::string(context)),
                        ("navigation", Json::string(&navigation)),
                        ("url", Json::string(url)),
                        ("timestamp", Json::number(&0)),
                    ]),
                );
                if wait != "none" {
                    self.push_bidi_event(
                        "browsingContext.domContentLoaded",
                        Json::object([
                            ("context", Json::string(context)),
                            ("navigation", Json::string(&navigation)),
                            ("url", Json::string(url)),
                            ("timestamp", Json::number(&0)),
                        ]),
                    );
                }
                if wait == "complete" {
                    self.push_bidi_event(
                        "browsingContext.load",
                        Json::object([
                            ("context", Json::string(context)),
                            ("navigation", Json::string(&navigation)),
                            ("url", Json::string(url)),
                            ("timestamp", Json::number(&0)),
                        ]),
                    );
                }
                if self.page_enabled {
                    self.push_event(frame_navigated_event(&self.current_url, "aux-frame-1"));
                }
                Ok(Json::object([
                    ("navigation", Json::string(&navigation)),
                    ("url", Json::string(url)),
                ]))
            }
            "browsingContext.reload" => {
                let context = bidi_required_context(params)?;
                let index = self
                    .bidi_contexts
                    .iter()
                    .position(|entry| entry.id == context)
                    .ok_or(("no such frame", "unknown browsing context"))?;
                let url = self.bidi_contexts[index].url.clone();
                self.bidi_navigation = self.bidi_navigation.saturating_add(1);
                let navigation = format!("nav-{}", self.bidi_navigation);
                self.push_bidi_event(
                    "browsingContext.navigationStarted",
                    Json::object([
                        ("context", Json::string(context)),
                        ("navigation", Json::string(&navigation)),
                        ("url", Json::string(&url)),
                        ("timestamp", Json::number(&0)),
                    ]),
                );
                Ok(Json::object([
                    ("navigation", Json::string(&navigation)),
                    ("url", Json::string(&url)),
                ]))
            }
            "browsingContext.back" | "browsingContext.forward" => {
                let context = bidi_required_context(params)?;
                if !self.bidi_contexts.iter().any(|entry| entry.id == context) {
                    return Err(("no such frame", "unknown browsing context"));
                }
                let go_back = method == "browsingContext.back";
                if go_back {
                    if self.bidi_history_index > 0 {
                        self.bidi_history_index -= 1;
                    }
                } else if self.bidi_history_index + 1 < self.bidi_history.len() {
                    self.bidi_history_index += 1;
                }
                let url = self
                    .bidi_history
                    .get(self.bidi_history_index)
                    .cloned()
                    .unwrap_or_else(|| "about:blank".to_owned());
                if let Some(entry) = self
                    .bidi_contexts
                    .iter_mut()
                    .find(|entry| entry.id == context)
                {
                    entry.url.clone_from(&url);
                }
                self.current_url.clone_from(&url);
                self.bidi_navigation = self.bidi_navigation.saturating_add(1);
                let navigation = format!("nav-{}", self.bidi_navigation);
                Ok(Json::object([
                    ("navigation", Json::string(&navigation)),
                    ("url", Json::string(&url)),
                ]))
            }
            "browsingContext.setViewport" => {
                let context = bidi_required_context(params)?;
                let viewport = params
                    .and_then(|params| params.field("viewport"))
                    .ok_or(("invalid argument", "params.viewport is required"))?;
                let width = viewport
                    .field("width")
                    .and_then(Json::as_f64)
                    .filter(|width| *width > 0.0)
                    .ok_or(("invalid argument", "viewport.width must be positive"))?;
                let height = viewport
                    .field("height")
                    .and_then(Json::as_f64)
                    .filter(|height| *height > 0.0)
                    .ok_or(("invalid argument", "viewport.height must be positive"))?;
                let entry = self
                    .bidi_contexts
                    .iter_mut()
                    .find(|entry| entry.id == context)
                    .ok_or(("no such frame", "unknown browsing context"))?;
                entry.width = width;
                entry.height = height;
                Ok(Json::object([]))
            }
            "browsingContext.captureScreenshot" => {
                let context = bidi_required_context(params)?;
                if !self.bidi_contexts.iter().any(|entry| entry.id == context) {
                    return Err(("no such frame", "unknown browsing context"));
                }
                Ok(Json::object([("data", Json::string(TINY_PNG_BASE64))]))
            }
            "browsingContext.setBypassCSP" | "browsingContext.handleUserPrompt" => {
                let _ = bidi_required_context(params)?;
                Ok(Json::object([]))
            }
            "script.evaluate" => {
                let expression = bidi_expression(params)
                    .ok_or(("invalid argument", "params.expression is required"))?;
                if let Some(target) = params.and_then(|params| params.field("target"))
                    && let Some(context) = target.field("context").and_then(Json::as_str)
                    && !self.bidi_contexts.iter().any(|entry| entry.id == context)
                {
                    return Err(("no such frame", "unknown browsing context"));
                }
                match self.evaluate(&expression) {
                    Ok(value) => Ok(bidi_remote(&value)),
                    Err(text) => Ok(Json::object([
                        ("type", Json::string("exception")),
                        (
                            "exceptionDetails",
                            Json::object([("text", Json::string(&text))]),
                        ),
                    ])),
                }
            }
            "script.callFunction" => {
                let declaration = params
                    .and_then(|params| params.field("functionDeclaration"))
                    .and_then(Json::as_str)
                    .ok_or(("invalid argument", "params.functionDeclaration is required"))?;
                let arguments = params
                    .and_then(|params| params.field("arguments"))
                    .and_then(|arguments| match arguments {
                        Json::Array(items) => Some(items.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let mut rendered = Vec::new();
                for argument in &arguments {
                    rendered.push(bidi_argument_literal(argument).ok_or((
                        "invalid argument",
                        "unsupported script.callFunction argument",
                    ))?);
                }
                let source = format!("({declaration})({})", rendered.join(","));
                match self.evaluate(&source) {
                    Ok(value) => Ok(bidi_remote(&value)),
                    Err(text) => Ok(Json::object([
                        ("type", Json::string("exception")),
                        (
                            "exceptionDetails",
                            Json::object([("text", Json::string(&text))]),
                        ),
                    ])),
                }
            }
            "script.getRealms" => Ok(Json::object([(
                "realms",
                Json::Array(vec![Json::object([
                    ("realm", Json::string("aux-realm-1")),
                    ("origin", Json::string("null")),
                    ("type", Json::string("window")),
                    ("context", Json::string(&self.bidi_current_context)),
                ])]),
            )])),
            "script.disown" => Ok(Json::object([])),
            "script.addPreloadScript" => {
                if params
                    .and_then(|params| params.field("functionDeclaration"))
                    .and_then(Json::as_str)
                    .is_none()
                {
                    return Err(("invalid argument", "params.functionDeclaration is required"));
                }
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                Ok(Json::object([(
                    "script",
                    Json::string(&format!("preload-{}", self.next_bidi_id)),
                )]))
            }
            "script.removePreloadScript" => Ok(Json::object([])),
            "script.getPreloadScripts" => Ok(Json::object([("scripts", Json::Array(Vec::new()))])),
            "input.performActions" | "input.releaseActions" | "input.setFiles" => {
                let _ = bidi_required_context(params)?;
                Ok(Json::object([]))
            }
            "network.addIntercept" => {
                if params
                    .and_then(|params| params.field("phases"))
                    .and_then(json_string_array)
                    .is_none()
                {
                    return Err(("invalid argument", "params.phases must be an array"));
                }
                self.next_bidi_id = self.next_bidi_id.saturating_add(1);
                Ok(Json::object([(
                    "intercept",
                    Json::string(&format!("intercept-{}", self.next_bidi_id)),
                )]))
            }
            "network.removeIntercept"
            | "network.continueRequest"
            | "network.continueResponse"
            | "network.failRequest"
            | "network.provideResponse"
            | "network.setCacheBehavior" => Ok(Json::object([])),
            "storage.getCookies" => Ok(Json::object([
                ("cookies", Json::Array(Vec::new())),
                ("partitionKey", Json::object([])),
            ])),
            "storage.setCookie" | "storage.deleteCookies" => {
                Ok(Json::object([("partitionKey", Json::object([]))]))
            }
            "browser.close" => Ok(Json::object([])),
            _ => Err(("unknown command", "method not found")),
        }
    }

    fn bidi_context_info(&self, id: &str) -> Option<Json> {
        let context = self.bidi_contexts.iter().find(|entry| entry.id == id)?;
        let mut fields = vec![
            ("context".to_owned(), Json::string(&context.id)),
            ("url".to_owned(), Json::string(&context.url)),
            ("children".to_owned(), Json::Array(Vec::new())),
            ("clientWindow".to_owned(), Json::string("aux-window-1")),
            ("originalOpener".to_owned(), Json::Null),
            ("userPromptHandler".to_owned(), Json::object([])),
        ];
        if let Some(parent) = &context.parent {
            fields.push(("parent".to_owned(), Json::string(parent)));
        }
        Some(Json::Object(fields))
    }

    fn bidi_context_tree(
        &self,
        context: &BidiContextState,
        max_depth: Option<usize>,
        depth: usize,
    ) -> Json {
        let children = if max_depth.is_some_and(|limit| depth >= limit) {
            Vec::new()
        } else {
            context
                .children
                .iter()
                .filter_map(|child| self.bidi_contexts.iter().find(|entry| &entry.id == child))
                .map(|child| self.bidi_context_tree(child, max_depth, depth + 1))
                .collect()
        };
        let mut fields = vec![
            ("context".to_owned(), Json::string(&context.id)),
            ("url".to_owned(), Json::string(&context.url)),
            ("children".to_owned(), Json::Array(children)),
            ("clientWindow".to_owned(), Json::string("aux-window-1")),
            ("originalOpener".to_owned(), Json::Null),
            ("userPromptHandler".to_owned(), Json::object([])),
        ];
        if let Some(parent) = &context.parent {
            fields.push(("parent".to_owned(), Json::string(parent)));
        }
        Json::Object(fields)
    }

    fn evaluate(&mut self, expression: &str) -> Result<ScriptValue, String> {
        ae_base::phase_trace::record_script_tier(self.script_tier.label());
        match ae_jit::eval_script(&mut self.realm, expression, self.script_tier) {
            Ok(outcome) => Ok(script_value(&outcome)),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Evaluates `expression` in the live realm and returns the same value
    /// string `Runtime.evaluate` reports, without constructing or parsing CDP
    /// JSON for the round trip.
    ///
    /// Spec: CDP `Runtime.evaluate` (`result.value`/`description`).
    ///
    /// # Errors
    /// Returns the interpreter error text when evaluation throws or is rejected.
    pub fn evaluate_value(&mut self, expression: &str) -> Result<String, String> {
        ae_base::phase_trace::record_script_tier(self.script_tier.label());
        ae_jit::eval_script(&mut self.realm, expression, self.script_tier)
            .map(|outcome| outcome.value)
            .map_err(|error| error.to_string())
    }

    fn document_root(&mut self) -> Result<Json, DomHostError> {
        match &mut self.document {
            Some(bridge) => {
                let root = bridge.document();
                bridge_node(bridge.as_mut(), root)
            }
            None => Ok(snapshot_document(&self.snapshot)),
        }
    }

    fn cdp_query_selector(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.querySelector";
        let Some(scope) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(selector) = string_param(request, "selector") else {
            return missing_param(id, METHOD, "selector");
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.query_selector(scope, selector) {
            Ok(found) => rpc_ok(
                id,
                Json::object([("nodeId", Json::number(&found.unwrap_or(0)))]),
            ),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    fn cdp_query_selector_all(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.querySelectorAll";
        let Some(scope) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(selector) = string_param(request, "selector") else {
            return missing_param(id, METHOD, "selector");
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.query_selector_all(scope, selector) {
            Ok(found) => rpc_ok(
                id,
                Json::object([(
                    "nodeIds",
                    Json::Array(found.iter().map(Json::number).collect()),
                )]),
            ),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    fn cdp_outer_html(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.getOuterHTML";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.outer_html(handle) {
            Ok(html) => rpc_ok(id, Json::object([("outerHTML", Json::string(&html))])),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    fn cdp_set_attribute_value(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.setAttributeValue";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(name) = string_param(request, "name") else {
            return missing_param(id, METHOD, "name");
        };
        let Some(value) = string_param(request, "value") else {
            return missing_param(id, METHOD, "value");
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        match bridge.set_attribute(handle, name, value) {
            Ok(()) => rpc_ok(id, Json::Object(Vec::new())),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    fn cdp_remove_node(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.removeNode";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Some(bridge) = self.document.as_deref_mut() else {
            return no_document(id);
        };
        let parent = match bridge.parent(handle) {
            Ok(Some(parent)) => parent,
            // Spec: CDP cannot remove the document, and a detached node has no
            // parent to remove it from.
            Ok(None) => {
                return rpc_error(
                    id,
                    SERVER_ERROR,
                    &format!("{METHOD}: node {handle} has no parent"),
                );
            }
            Err(error) => return dom_error(id, METHOD, &error),
        };
        match bridge.remove_child(parent, handle) {
            Ok(()) => rpc_ok(id, Json::Object(Vec::new())),
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    fn cdp_request_child_nodes(&mut self, request: &Json, id: Json) -> Json {
        const METHOD: &str = "DOM.requestChildNodes";
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, METHOD);
        };
        let Ok(depth) = child_depth(request) else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "DOM.requestChildNodes params.depth must be -1 or a positive integer",
            );
        };
        let collected = match self.document.as_deref_mut() {
            Some(bridge) => collect_children(bridge, handle, depth),
            None => return no_document(id),
        };
        match collected {
            Ok(nodes) => {
                self.push_event(child_nodes_event(handle, nodes));
                rpc_ok(id, Json::Object(Vec::new()))
            }
            Err(error) => dom_error(id, METHOD, &error),
        }
    }

    fn cdp_page_navigate(&mut self, request: &Json, id: Json) -> Json {
        let Some(url) = request
            .params_field("url")
            .and_then(Json::as_str)
            .filter(|url| !url.is_empty())
        else {
            return missing_param(id, "Page.navigate", "url");
        };
        self.cdp_navigation = self.cdp_navigation.saturating_add(1);
        let loader_id = format!("aux-loader-{}", self.cdp_navigation);
        let frame_id = request
            .params_field("frameId")
            .and_then(Json::as_str)
            .unwrap_or("aux-frame-1")
            .to_owned();
        url.clone_into(&mut self.current_url);
        if let Some(context) = self
            .bidi_contexts
            .iter_mut()
            .find(|context| context.id == self.bidi_current_context)
        {
            url.clone_into(&mut context.url);
        }
        self.bidi_history.truncate(self.bidi_history_index + 1);
        self.bidi_history.push(url.to_owned());
        self.bidi_history_index = self.bidi_history.len().saturating_sub(1);
        self.push_event(Json::object([
            ("method", Json::string("Page.frameStartedLoading")),
            (
                "params",
                Json::object([("frameId", Json::string(&frame_id))]),
            ),
        ]));
        self.push_event(frame_navigated_event(url, &frame_id));
        for name in ["DOMContentLoaded", "load"] {
            self.push_event(Json::object([
                ("method", Json::string("Page.lifecycleEvent")),
                (
                    "params",
                    Json::object([
                        ("frameId", Json::string(&frame_id)),
                        ("loaderId", Json::string(&loader_id)),
                        ("name", Json::string(name)),
                        ("timestamp", Json::number(&0)),
                    ]),
                ),
            ]));
        }
        self.push_event(Json::object([
            ("method", Json::string("Page.domContentEventFired")),
            ("params", Json::object([("timestamp", Json::number(&0))])),
        ]));
        self.push_event(Json::object([
            ("method", Json::string("Page.loadEventFired")),
            ("params", Json::object([("timestamp", Json::number(&0))])),
        ]));
        if self.network_enabled.get() {
            self.push_event(Json::object([
                ("method", Json::string("Network.requestWillBeSent")),
                (
                    "params",
                    Json::object([
                        ("requestId", Json::string(&loader_id)),
                        ("loaderId", Json::string(&loader_id)),
                        ("documentURL", Json::string(url)),
                        (
                            "request",
                            Json::object([
                                ("url", Json::string(url)),
                                ("method", Json::string("GET")),
                                ("headers", Json::object([])),
                            ]),
                        ),
                        ("type", Json::string("Document")),
                        ("frameId", Json::string(&frame_id)),
                    ]),
                ),
            ]));
        }
        rpc_ok(
            id,
            Json::object([
                ("frameId", Json::string(&frame_id)),
                ("loaderId", Json::string(&loader_id)),
                ("isDownload", Json::Bool(false)),
            ]),
        )
    }

    fn cdp_page_reload(&mut self, id: Json) -> Json {
        let url = self.current_url.clone();
        self.push_event(frame_navigated_event(&url, "aux-frame-1"));
        rpc_ok(
            id,
            Json::object([
                ("frameId", Json::string("aux-frame-1")),
                ("loaderId", Json::string("aux-loader-1")),
            ]),
        )
    }

    fn window_for_target() -> Json {
        Json::object([
            ("windowId", Json::number(&1)),
            ("bounds", window_bounds_json()),
        ])
    }

    fn window_bounds() -> Json {
        Json::object([("bounds", window_bounds_json())])
    }

    fn navigation_history(&self) -> Json {
        let entries = self
            .bidi_history
            .iter()
            .enumerate()
            .map(|(index, url)| {
                Json::object([
                    ("id", Json::number(&index)),
                    ("url", Json::string(url)),
                    ("userTypedURL", Json::string(url)),
                    ("title", Json::string("")),
                    ("transitionType", Json::string("typed")),
                ])
            })
            .collect();
        Json::object([
            ("currentIndex", Json::number(&self.bidi_history_index)),
            ("entries", Json::Array(entries)),
        ])
    }

    fn cdp_call_function_on(&mut self, request: &Json, id: Json) -> Json {
        let Some(declaration) = request
            .params_field("functionDeclaration")
            .and_then(Json::as_str)
        else {
            return missing_param(id, "Runtime.callFunctionOn", "functionDeclaration");
        };
        let arguments = match request.params_field("arguments") {
            Some(Json::Array(items)) => items.clone(),
            Some(_) => {
                return rpc_error(
                    id,
                    INVALID_PARAMS,
                    "Runtime.callFunctionOn params.arguments must be an array",
                );
            }
            None => Vec::new(),
        };
        let mut literals = Vec::new();
        for argument in &arguments {
            let literal = if let Some(value) = argument.field("value") {
                json_to_js_literal(value)
            } else {
                argument
                    .field("unserializableValue")
                    .and_then(Json::as_str)
                    .map(str::to_owned)
            };
            let Some(literal) = literal else {
                return rpc_error(
                    id,
                    INVALID_PARAMS,
                    "Runtime.callFunctionOn argument must carry value or unserializableValue",
                );
            };
            literals.push(literal);
        }
        let source = format!("({declaration})({})", literals.join(","));
        match self.evaluate(&source) {
            Ok(value) => rpc_ok(id, Json::object([("result", cdp_remote(&value))])),
            Err(text) => rpc_ok(
                id,
                Json::object([
                    (
                        "result",
                        Json::object([
                            ("type", Json::string("object")),
                            ("subtype", Json::string("error")),
                            ("description", Json::string(&text)),
                        ]),
                    ),
                    (
                        "exceptionDetails",
                        Json::object([("text", Json::string(&text))]),
                    ),
                ]),
            ),
        }
    }

    fn cdp_get_properties(request: &Json, id: Json) -> Json {
        if request
            .params_field("objectId")
            .and_then(Json::as_str)
            .is_none()
        {
            return missing_param(id, "Runtime.getProperties", "objectId");
        }
        rpc_ok(
            id,
            Json::object([
                ("result", Json::Array(Vec::new())),
                ("internalProperties", Json::Array(Vec::new())),
            ]),
        )
    }

    fn cdp_dom_get_attributes(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.getAttributes");
        };
        if let Some(bridge) = self.document.as_deref_mut() {
            return match bridge.node(handle) {
                Ok(node) => rpc_ok(
                    id,
                    Json::object([("attributes", attribute_pairs(node.attributes))]),
                ),
                Err(error) => dom_error(id, "DOM.getAttributes", &error),
            };
        }
        let Some(node) = self
            .snapshot
            .nodes()
            .iter()
            .find(|node| u64::from(node.id) == handle)
        else {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.getAttributes: node {handle} not found"),
            );
        };
        rpc_ok(id, Json::object([("attributes", attribute_list(node))]))
    }

    fn cdp_dom_describe_node(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.describeNode");
        };
        if let Some(bridge) = self.document.as_deref_mut() {
            return match bridge_node(bridge, handle) {
                Ok(node) => rpc_ok(id, Json::object([("node", node)])),
                Err(error) => dom_error(id, "DOM.describeNode", &error),
            };
        }
        let snapshot = self.snapshot.clone();
        match snapshot_subtree_json(&snapshot, handle) {
            Some(node) => rpc_ok(id, Json::object([("node", node)])),
            None => rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.describeNode: node {handle} not found"),
            ),
        }
    }

    fn cdp_dom_push_nodes(request: &Json, id: Json) -> Json {
        let Some(Json::Array(items)) = request.params_field("backendNodeIds") else {
            return missing_param(id, "DOM.pushNodesByBackendIdsToFrontend", "backendNodeIds");
        };
        let mut node_ids = Vec::new();
        for item in items {
            let Some(handle) = json_u64(item) else {
                return rpc_error(
                    id,
                    INVALID_PARAMS,
                    "DOM.pushNodesByBackendIdsToFrontend backendNodeIds must be numbers",
                );
            };
            node_ids.push(Json::number(&handle));
        }
        rpc_ok(id, Json::object([("nodeIds", Json::Array(node_ids))]))
    }

    fn cdp_dom_focus(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.focus");
        };
        let exists = if let Some(bridge) = self.document.as_deref_mut() {
            bridge.node(handle).is_ok()
        } else {
            self.snapshot
                .nodes()
                .iter()
                .any(|node| u64::from(node.id) == handle)
        };
        if exists {
            rpc_ok(id, Json::object([]))
        } else {
            rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.focus: node {handle} not found"),
            )
        }
    }

    fn cdp_dom_perform_search(&mut self, request: &Json, id: Json) -> Json {
        let Some(query) = request.params_field("query").and_then(Json::as_str) else {
            return missing_param(id, "DOM.performSearch", "query");
        };
        let needle = query.to_ascii_lowercase();
        let mut results = Vec::new();
        if let Some(bridge) = self.document.as_deref_mut() {
            let root = bridge.document();
            let mut stack = vec![root];
            while let Some(handle) = stack.pop() {
                let Ok(node) = bridge.node(handle) else {
                    continue;
                };
                let matched = node.node_name.to_ascii_lowercase().contains(&needle)
                    || node
                        .node_value
                        .as_deref()
                        .is_some_and(|value| value.to_ascii_lowercase().contains(&needle))
                    || node.attributes.iter().any(|(name, value)| {
                        name.to_ascii_lowercase().contains(&needle)
                            || value.to_ascii_lowercase().contains(&needle)
                    });
                if matched {
                    results.push(u32::try_from(handle).unwrap_or(u32::MAX));
                }
                for child in node.children.iter().rev() {
                    stack.push(*child);
                }
            }
        } else {
            for node in self.snapshot.nodes() {
                let matched = node.local_name.to_ascii_lowercase().contains(&needle)
                    || node.text.to_ascii_lowercase().contains(&needle)
                    || node.attributes.iter().any(|attribute| {
                        attribute.name.to_ascii_lowercase().contains(&needle)
                            || attribute.value.to_ascii_lowercase().contains(&needle)
                    });
                if matched {
                    results.push(node.id);
                }
            }
        }
        self.next_search_id = self.next_search_id.saturating_add(1);
        let search_id = format!("search-{}", self.next_search_id);
        let count = results.len();
        self.search_results.insert(search_id.clone(), results);
        rpc_ok(
            id,
            Json::object([
                ("searchId", Json::string(&search_id)),
                ("resultCount", Json::number(&count)),
            ]),
        )
    }

    fn cdp_dom_get_search_results(&mut self, request: &Json, id: Json) -> Json {
        let Some(search_id) = request.params_field("searchId").and_then(Json::as_str) else {
            return missing_param(id, "DOM.getSearchResults", "searchId");
        };
        let Some(results) = self.search_results.get(search_id) else {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.getSearchResults: unknown searchId {search_id}"),
            );
        };
        let from = request
            .params_field("fromIndex")
            .and_then(json_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0);
        let to = request
            .params_field("toIndex")
            .and_then(json_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(results.len());
        let slice = if from <= to && from <= results.len() {
            &results[from..to.min(results.len())]
        } else {
            &[]
        };
        let node_ids: Vec<Json> = slice.iter().map(Json::number).collect();
        rpc_ok(id, Json::object([("nodeIds", Json::Array(node_ids))]))
    }

    fn cdp_dom_discard_search_results(&mut self, request: &Json, id: Json) -> Json {
        let Some(search_id) = request.params_field("searchId").and_then(Json::as_str) else {
            return missing_param(id, "DOM.discardSearchResults", "searchId");
        };
        self.search_results.remove(search_id);
        rpc_ok(id, Json::object([]))
    }

    fn cdp_dom_resolve_node(&mut self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "DOM.resolveNode");
        };
        let exists = if let Some(bridge) = self.document.as_deref_mut() {
            bridge.node(handle).is_ok()
        } else {
            self.snapshot
                .nodes()
                .iter()
                .any(|node| u64::from(node.id) == handle)
        };
        if !exists {
            return rpc_error(
                id,
                SERVER_ERROR,
                &format!("DOM.resolveNode: node {handle} not found"),
            );
        }
        rpc_ok(
            id,
            Json::object([(
                "object",
                Json::object([
                    ("type", Json::string("object")),
                    ("subtype", Json::string("node")),
                    ("className", Json::string("Node")),
                    ("description", Json::string("Node")),
                    ("objectId", Json::string(&format!("node-{handle}"))),
                ]),
            )]),
        )
    }

    fn cdp_accessibility_full(&self) -> Json {
        let tree = accessibility_tree(&self.snapshot);
        Json::object([("nodes", Json::Array(all_ax_nodes(&tree)))])
    }

    fn cdp_accessibility_partial(&self, request: &Json, id: Json) -> Json {
        let handle = node_id(request).or_else(|| {
            request
                .params_field("objectId")
                .and_then(Json::as_str)
                .and_then(|object| object.strip_prefix("node-"))
                .and_then(|digits| digits.parse::<u64>().ok())
        });
        let Some(handle) = handle else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Accessibility.getPartialAXTree requires nodeId, backendNodeId, or objectId",
            );
        };
        let tree = accessibility_tree(&self.snapshot);
        let fetch_relatives = request
            .params_field("fetchRelatives")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let mut selected = BTreeSet::new();
        if let Some(entry) = flatten_ax(&tree)
            .into_iter()
            .find(|(_, _, node)| u64::from(node.id) == handle)
        {
            let node_id = entry.2.id;
            selected.insert(node_id);
            if fetch_relatives {
                for (id, parent, _) in flatten_ax(&tree) {
                    if id == node_id {
                        let mut cursor = parent;
                        while let Some(current) = cursor {
                            selected.insert(current);
                            cursor = flatten_ax(&tree)
                                .into_iter()
                                .find(|(id, _, _)| *id == current)
                                .and_then(|(_, parent, _)| parent);
                        }
                    }
                }
                for (id, _, _) in flatten_ax(&tree) {
                    if ax_descendant(&tree, node_id, id) {
                        selected.insert(id);
                    }
                }
            }
        }
        let nodes = all_ax_nodes_filtered(&tree, &selected);
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    fn cdp_accessibility_root(&self, id: Json) -> Json {
        let tree = accessibility_tree(&self.snapshot);
        let Some(root) = tree.first() else {
            return rpc_error(id, SERVER_ERROR, "Accessibility.getRootAXNode: empty tree");
        };
        rpc_ok(id, Json::object([("node", ax_node_json(root, None))]))
    }

    fn cdp_accessibility_ancestors(&self, request: &Json, id: Json) -> Json {
        let Some(handle) = node_id(request) else {
            return missing_node_id(id, "Accessibility.getAXNodeAndAncestors");
        };
        let tree = accessibility_tree(&self.snapshot);
        let flat = flatten_ax(&tree);
        let Some((_, mut parent, _)) = flat
            .iter()
            .find(|(_, _, node)| u64::from(node.id) == handle)
            .copied()
        else {
            return rpc_ok(id, Json::object([("nodes", Json::Array(Vec::new()))]));
        };
        let mut path = vec![u32::try_from(handle).unwrap_or(u32::MAX)];
        while let Some(current) = parent {
            path.push(current);
            parent = flat
                .iter()
                .find(|(id, _, _)| *id == current)
                .and_then(|(_, parent, _)| *parent);
        }
        path.reverse();
        let nodes = all_ax_nodes_filtered(&tree, &path.into_iter().collect());
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    fn cdp_accessibility_query(&self, request: &Json, id: Json) -> Json {
        let accessible_name = request
            .params_field("accessibleName")
            .and_then(Json::as_str)
            .map(str::to_ascii_lowercase);
        let role = request
            .params_field("role")
            .and_then(Json::as_str)
            .map(str::to_ascii_lowercase);
        if accessible_name.is_none() && role.is_none() {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "Accessibility.queryAXTree requires accessibleName or role",
            );
        }
        let tree = accessibility_tree(&self.snapshot);
        let mut selected = BTreeSet::new();
        for (node_id, _, node) in flatten_ax(&tree) {
            if accessible_name
                .as_deref()
                .is_some_and(|needle| !node.name.to_ascii_lowercase().contains(needle))
            {
                continue;
            }
            if role
                .as_deref()
                .is_some_and(|expected| node.role.name() != expected)
            {
                continue;
            }
            selected.insert(node_id);
        }
        let nodes = all_ax_nodes_filtered(&tree, &selected);
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    fn cdp_accessibility_children(&self, id: Json) -> Json {
        let tree = accessibility_tree(&self.snapshot);
        let nodes = all_ax_nodes(&tree);
        rpc_ok(id, Json::object([("nodes", Json::Array(nodes))]))
    }

    fn cdp_network_response_body(&self, request: &Json, id: Json) -> Json {
        let Some(request_id) = request.params_field("requestId").and_then(Json::as_str) else {
            return missing_param(id, "Network.getResponseBody", "requestId");
        };
        let Some(body) = self.network_bodies.borrow().get(request_id).cloned() else {
            return rpc_error(
                id,
                SERVER_ERROR,
                "Network.getResponseBody: no resource with given identifier",
            );
        };
        rpc_ok(
            id,
            Json::object([
                ("body", Json::string(&String::from_utf8_lossy(&body))),
                ("base64Encoded", Json::Bool(false)),
            ]),
        )
    }
}

struct ScriptValue {
    type_name: String,
    value: Option<Json>,
    description: String,
    unserializable: Option<String>,
}

fn script_value(outcome: &EvalOutcome) -> ScriptValue {
    match outcome.type_of.as_str() {
        "number" => number_value(&outcome.value),
        "string" => ScriptValue {
            type_name: "string".to_owned(),
            value: Some(Json::String(outcome.value.clone())),
            description: outcome.value.clone(),
            unserializable: None,
        },
        "boolean" => ScriptValue {
            type_name: "boolean".to_owned(),
            value: Some(Json::Bool(outcome.value == "true")),
            description: outcome.value.clone(),
            unserializable: None,
        },
        "undefined" => ScriptValue {
            type_name: "undefined".to_owned(),
            value: None,
            description: "undefined".to_owned(),
            unserializable: None,
        },
        "object" if outcome.value == "null" => ScriptValue {
            type_name: "null".to_owned(),
            value: Some(Json::Null),
            description: "null".to_owned(),
            unserializable: None,
        },
        "function" => described("function", &outcome.value),
        other => described(other, &outcome.value),
    }
}

fn number_value(display: &str) -> ScriptValue {
    if json::parse(display).is_ok_and(|value| matches!(value, Json::Number(_))) {
        return ScriptValue {
            type_name: "number".to_owned(),
            value: Some(Json::Number(display.to_owned())),
            description: display.to_owned(),
            unserializable: None,
        };
    }
    ScriptValue {
        type_name: "number".to_owned(),
        value: None,
        description: display.to_owned(),
        unserializable: Some(display.to_owned()),
    }
}

fn described(type_name: &str, description: &str) -> ScriptValue {
    ScriptValue {
        type_name: type_name.to_owned(),
        value: None,
        description: description.to_owned(),
        unserializable: None,
    }
}

fn cdp_remote(value: &ScriptValue) -> Json {
    let mut fields = Vec::new();
    if value.type_name == "null" {
        fields.push(("type".to_owned(), Json::string("object")));
        fields.push(("subtype".to_owned(), Json::string("null")));
    } else {
        fields.push(("type".to_owned(), Json::String(value.type_name.clone())));
    }
    if let Some(inner) = &value.value {
        fields.push(("value".to_owned(), inner.clone()));
    }
    if let Some(token) = &value.unserializable {
        fields.push((
            "unserializableValue".to_owned(),
            Json::String(token.clone()),
        ));
    }
    fields.push((
        "description".to_owned(),
        Json::String(value.description.clone()),
    ));
    Json::Object(fields)
}

fn bidi_remote(value: &ScriptValue) -> Json {
    let mut fields = vec![("type".to_owned(), Json::String(value.type_name.clone()))];
    if value.type_name != "null"
        && let Some(inner) = &value.value
    {
        fields.push(("value".to_owned(), inner.clone()));
    }
    if let Some(token) = &value.unserializable {
        fields.push(("value".to_owned(), Json::String(token.clone())));
    }
    Json::Object(fields)
}

fn browser_version() -> Json {
    Json::object([
        ("protocolVersion", Json::string("1.3")),
        ("product", Json::string("Aux Engine/0.1.0")),
        ("revision", Json::string("0.1.0")),
        ("userAgent", Json::string("Aux Engine/0.1.0")),
        ("jsVersion", Json::string("ae-js-vm")),
    ])
}

fn snapshot_document(snapshot: &Snapshot) -> Json {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut roots = Vec::new();
    let mut by_id = BTreeMap::new();
    for node in snapshot.nodes() {
        by_id.insert(node.id, node);
        if let Some(parent) = node.parent {
            children.entry(parent).or_default().push(node.id);
        } else {
            roots.push(node.id);
        }
    }
    let order = preorder(&roots, &children);
    let mut built = BTreeMap::<u32, Json>::new();
    for id in order.into_iter().rev() {
        let Some(node) = by_id.get(&id) else {
            continue;
        };
        let mut nested = Vec::new();
        for child in children.get(&id).into_iter().flatten() {
            if let Some(json) = built.remove(child) {
                nested.push(json);
            }
        }
        built.insert(id, dom_node(node, nested));
    }
    let mut root_children = Vec::new();
    for id in roots {
        if let Some(json) = built.remove(&id) {
            root_children.push(json);
        }
    }
    dom_document(root_children)
}

fn preorder(roots: &[u32], children: &BTreeMap<u32, Vec<u32>>) -> Vec<u32> {
    let mut order = Vec::new();
    let mut stack: Vec<u32> = roots.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        order.push(id);
        if let Some(kids) = children.get(&id) {
            for kid in kids.iter().rev() {
                stack.push(*kid);
            }
        }
    }
    order
}

fn dom_document(children: Vec<Json>) -> Json {
    let count = children.len();
    Json::object([
        ("nodeId", Json::number(&0)),
        ("backendNodeId", Json::number(&0)),
        ("nodeType", Json::number(&9)),
        ("nodeName", Json::string("#document")),
        ("localName", Json::string("")),
        ("nodeValue", Json::string("")),
        ("childNodeCount", Json::number(&count)),
        ("children", Json::Array(children)),
    ])
}

fn dom_node(node: &SnapshotNode, children: Vec<Json>) -> Json {
    if node.local_name.eq_ignore_ascii_case("#text") {
        return Json::object([
            ("nodeId", Json::number(&node.id)),
            ("backendNodeId", Json::number(&node.id)),
            ("nodeType", Json::number(&3)),
            ("nodeName", Json::string("#text")),
            ("localName", Json::string("")),
            ("nodeValue", Json::String(node.text.clone())),
            ("childNodeCount", Json::number(&0)),
            ("children", Json::Array(Vec::new())),
        ]);
    }
    let count = children.len();
    Json::object([
        ("nodeId", Json::number(&node.id)),
        ("backendNodeId", Json::number(&node.id)),
        ("nodeType", Json::number(&1)),
        (
            "nodeName",
            Json::string(&node.local_name.to_ascii_uppercase()),
        ),
        (
            "localName",
            Json::string(&node.local_name.to_ascii_lowercase()),
        ),
        ("nodeValue", Json::string("")),
        ("attributes", attribute_list(node)),
        ("childNodeCount", Json::number(&count)),
        ("children", Json::Array(children)),
    ])
}

fn attribute_list(node: &SnapshotNode) -> Json {
    attribute_pairs(
        node.attributes
            .iter()
            .map(|attribute| (attribute.name.clone(), attribute.value.clone())),
    )
}

/// `DOM.Node` for one runtime handle. The bridge answers acyclic handles reached
/// from the document, so the walk needs no cycle guard.
fn bridge_node(bridge: &mut dyn DocumentBridge, handle: u64) -> Result<Json, DomHostError> {
    let node = bridge.node(handle)?;
    let mut children = Vec::new();
    for child in node.children.iter().copied() {
        children.push(bridge_node(bridge, child)?);
    }
    Ok(bridge_node_json(handle, &node, Some(children)))
}

/// The children `DOM.requestChildNodes` reports, as a flat list in tree order.
/// `depth` counts levels below `parent`; `-1` is the whole subtree.
///
/// Spec: CDP `DOM.requestChildNodes` returns the subtree down to `depth` in one
/// `DOM.setChildNodes` event, and each node carries its own `childNodeCount`.
fn collect_children(
    bridge: &mut dyn DocumentBridge,
    parent: u64,
    depth: i64,
) -> Result<Vec<Json>, DomHostError> {
    let mut nodes = Vec::new();
    let mut stack: Vec<(u64, i64)> = bridge
        .node(parent)?
        .children
        .iter()
        .rev()
        .map(|child| (*child, 1_i64))
        .collect();
    while let Some((handle, level)) = stack.pop() {
        let node = bridge.node(handle)?;
        if depth < 0 || level < depth {
            for child in node.children.iter().rev() {
                stack.push((*child, level + 1));
            }
        }
        nodes.push(bridge_node_json(handle, &node, None));
    }
    Ok(nodes)
}

fn child_nodes_event(parent: u64, nodes: Vec<Json>) -> Json {
    Json::object([
        ("method", Json::string("DOM.setChildNodes")),
        (
            "params",
            Json::object([
                ("parentId", Json::number(&parent)),
                ("nodes", Json::Array(nodes)),
            ]),
        ),
    ])
}

/// One `DOM.Node` object. `children` is `Some` when the caller asked for the
/// nested tree (`DOM.getDocument`) and `None` for a flat event node, which then
/// reports only `childNodeCount`.
fn bridge_node_json(handle: u64, node: &RuntimeNode, children: Option<Vec<Json>>) -> Json {
    let mut fields = vec![
        ("nodeId".to_owned(), Json::number(&handle)),
        ("backendNodeId".to_owned(), Json::number(&handle)),
        ("nodeType".to_owned(), Json::number(&node.node_type)),
        ("nodeName".to_owned(), Json::string(&node.node_name)),
        (
            "localName".to_owned(),
            Json::string(node.local_name.as_deref().unwrap_or_default()),
        ),
        (
            "nodeValue".to_owned(),
            Json::string(node.node_value.as_deref().unwrap_or_default()),
        ),
    ];
    if node.node_type == 1 {
        fields.push((
            "attributes".to_owned(),
            attribute_pairs(node.attributes.clone()),
        ));
    }
    let count = match &children {
        Some(children) => children.len(),
        None => node.children.len(),
    };
    fields.push(("childNodeCount".to_owned(), Json::number(&count)));
    if let Some(children) = children {
        fields.push(("children".to_owned(), Json::Array(children)));
    }
    Json::Object(fields)
}

/// CDP `attributes`: a flat name, value array.
fn attribute_pairs(attributes: impl IntoIterator<Item = (String, String)>) -> Json {
    let mut pairs = Vec::new();
    for (name, value) in attributes {
        pairs.push(Json::String(name));
        pairs.push(Json::String(value));
    }
    Json::Array(pairs)
}

fn expression(request: &Json) -> Option<&str> {
    string_param(request, "expression")
}

fn string_param<'request>(request: &'request Json, key: &str) -> Option<&'request str> {
    request
        .field("params")
        .and_then(|params| params.field(key))
        .and_then(Json::as_str)
}

/// CDP addresses a node by `nodeId`; this session maps that id to the bridge's
/// handle, and the two id spaces are the same, so `backendNodeId` also resolves.
fn node_id(request: &Json) -> Option<u64> {
    let params = request.field("params")?;
    params
        .field("nodeId")
        .or_else(|| params.field("backendNodeId"))
        .and_then(json_u64)
}

fn json_u64(value: &Json) -> Option<u64> {
    match value {
        Json::Number(token) => token.parse().ok(),
        Json::Null | Json::Bool(_) | Json::String(_) | Json::Array(_) | Json::Object(_) => None,
    }
}

/// `DOM.requestChildNodes` `depth`: `-1` for the whole subtree, otherwise a
/// positive level count. Absent means the CDP default of one level.
fn child_depth(request: &Json) -> Result<i64, ()> {
    let Some(depth) = request
        .field("params")
        .and_then(|params| params.field("depth"))
    else {
        return Ok(1);
    };
    let Json::Number(token) = depth else {
        return Err(());
    };
    match token.parse::<i64>() {
        Ok(depth) if depth == -1 || depth >= 1 => Ok(depth),
        Ok(_) | Err(_) => Err(()),
    }
}

fn missing_node_id(id: Json, method: &str) -> Json {
    rpc_error(
        id,
        INVALID_PARAMS,
        &format!("{method} requires params.nodeId"),
    )
}

fn missing_param(id: Json, method: &str, parameter: &str) -> Json {
    rpc_error(
        id,
        INVALID_PARAMS,
        &format!("{method} requires params.{parameter}"),
    )
}

fn window_bounds_json() -> Json {
    Json::object([
        ("left", Json::number(&0)),
        ("top", Json::number(&0)),
        ("width", Json::number(&800)),
        ("height", Json::number(&600)),
        ("windowState", Json::string("normal")),
    ])
}

fn frame_tree(url: &str) -> Json {
    let frame = Json::object([
        ("id", Json::string("aux-frame-1")),
        ("loaderId", Json::string("aux-loader-1")),
        ("url", Json::string(url)),
        ("domainAndRegistry", Json::string("")),
        ("securityOrigin", Json::string(url)),
        ("mimeType", Json::string("text/html")),
        ("secureContext", Json::Bool(true)),
        ("isInMainFrame", Json::Bool(true)),
    ]);
    Json::object([("frame", frame), ("childFrames", Json::Array(Vec::new()))])
}

fn layout_metrics() -> Json {
    let viewport = Json::object([
        ("pageX", Json::number(&0)),
        ("pageY", Json::number(&0)),
        ("clientWidth", Json::number(&800)),
        ("clientHeight", Json::number(&600)),
    ]);
    let visual = Json::object([
        ("offsetX", Json::number(&0)),
        ("offsetY", Json::number(&0)),
        ("pageX", Json::number(&0)),
        ("pageY", Json::number(&0)),
        ("clientWidth", Json::number(&800)),
        ("clientHeight", Json::number(&600)),
        ("scale", Json::number(&1)),
        ("zoom", Json::number(&1)),
    ]);
    let content = Json::object([
        ("x", Json::number(&0)),
        ("y", Json::number(&0)),
        ("width", Json::number(&800)),
        ("height", Json::number(&600)),
    ]);
    Json::object([
        ("layoutViewport", viewport.clone()),
        ("visualViewport", visual.clone()),
        ("contentSize", content.clone()),
        ("cssLayoutViewport", viewport),
        ("cssVisualViewport", visual),
        ("cssContentSize", content),
    ])
}

fn page_target_info(url: &str) -> Json {
    Json::object([
        ("targetId", Json::string("aux-target-1")),
        ("type", Json::string("page")),
        ("title", Json::string("")),
        ("url", Json::string(url)),
        ("attached", Json::Bool(false)),
        ("canAccessOpener", Json::Bool(false)),
        ("browserContextId", Json::string("aux-browser-context-1")),
    ])
}

fn target_created_event() -> Json {
    Json::object([
        ("method", Json::string("Target.targetCreated")),
        (
            "params",
            Json::object([("targetInfo", page_target_info("about:blank"))]),
        ),
    ])
}

fn target_attached_event() -> Json {
    Json::object([
        ("method", Json::string("Target.attachedToTarget")),
        (
            "params",
            Json::object([
                ("sessionId", Json::string("aux-session-1")),
                ("targetInfo", page_target_info("about:blank")),
                ("waitingForDebugger", Json::Bool(false)),
            ]),
        ),
    ])
}

fn execution_context_created_event(url: &str) -> Json {
    Json::object([
        ("method", Json::string("Runtime.executionContextCreated")),
        (
            "params",
            Json::object([(
                "context",
                Json::object([
                    ("id", Json::number(&1)),
                    ("origin", Json::string(url)),
                    ("name", Json::string("")),
                    ("uniqueId", Json::string("aux-context-unique-1")),
                    (
                        "auxData",
                        Json::object([
                            ("isDefault", Json::Bool(true)),
                            ("type", Json::string("default")),
                            ("frameId", Json::string("aux-frame-1")),
                        ]),
                    ),
                ]),
            )]),
        ),
    ])
}

fn flatten_ax(tree: &[AccessibleNode]) -> Vec<(u32, Option<u32>, &AccessibleNode)> {
    let mut flat = Vec::new();
    let mut stack: Vec<(&AccessibleNode, Option<u32>)> =
        tree.iter().rev().map(|node| (node, None)).collect();
    while let Some((node, parent)) = stack.pop() {
        flat.push((node.id, parent, node));
        for child in node.children.iter().rev() {
            stack.push((child, Some(node.id)));
        }
    }
    flat
}

fn ax_descendant(tree: &[AccessibleNode], ancestor: u32, target: u32) -> bool {
    let flat = flatten_ax(tree);
    let mut cursor = flat
        .iter()
        .find(|(id, _, _)| *id == target)
        .and_then(|(_, parent, _)| *parent);
    while let Some(current) = cursor {
        if current == ancestor {
            return true;
        }
        cursor = flat
            .iter()
            .find(|(id, _, _)| *id == current)
            .and_then(|(_, parent, _)| *parent);
    }
    false
}

fn ax_property(name: &str, kind: &str, value: Json) -> Json {
    Json::object([
        ("name", Json::string(name)),
        (
            "value",
            Json::object([("type", Json::string(kind)), ("value", value)]),
        ),
    ])
}

fn ax_toggle_value(toggle: Toggle) -> &'static str {
    match toggle {
        Toggle::True => "true",
        Toggle::False => "false",
        Toggle::Mixed => "mixed",
    }
}

#[allow(clippy::too_many_lines)]
fn ax_node_json(node: &AccessibleNode, parent: Option<u32>) -> Json {
    let mut fields = vec![
        (
            "nodeId".to_owned(),
            Json::string(&format!("ax-{}", node.id)),
        ),
        ("ignored".to_owned(), Json::Bool(false)),
        (
            "role".to_owned(),
            Json::object([
                ("type", Json::string("role")),
                ("value", Json::string(node.role.name())),
            ]),
        ),
        ("backendDOMNodeId".to_owned(), Json::number(&node.id)),
        ("frameId".to_owned(), Json::string("aux-frame-1")),
        (
            "childIds".to_owned(),
            Json::Array(
                node.children
                    .iter()
                    .map(|child| Json::string(&format!("ax-{}", child.id)))
                    .collect(),
            ),
        ),
    ];
    if let Some(parent) = parent {
        fields.push(("parentId".to_owned(), Json::string(&format!("ax-{parent}"))));
    }
    if !node.name.is_empty() {
        fields.push((
            "name".to_owned(),
            Json::object([
                ("type", Json::string("computedString")),
                ("value", Json::string(&node.name)),
            ]),
        ));
    }
    if !node.description.is_empty() {
        fields.push((
            "description".to_owned(),
            Json::object([
                ("type", Json::string("computedString")),
                ("value", Json::string(&node.description)),
            ]),
        ));
    }
    let mut properties = Vec::new();
    if node.states.checked.is_some() {
        properties.push(ax_property(
            "checked",
            "tristate",
            Json::string(ax_toggle_value(
                node.states.checked.unwrap_or(Toggle::False),
            )),
        ));
    }
    if let Some(pressed) = node.states.pressed {
        properties.push(ax_property(
            "pressed",
            "tristate",
            Json::string(ax_toggle_value(pressed)),
        ));
    }
    if let Some(expanded) = node.states.expanded {
        properties.push(ax_property("expanded", "boolean", Json::Bool(expanded)));
    }
    if let Some(selected) = node.states.selected {
        properties.push(ax_property("selected", "boolean", Json::Bool(selected)));
    }
    if node.states.disabled {
        properties.push(ax_property("disabled", "boolean", Json::Bool(true)));
    }
    if node.states.required {
        properties.push(ax_property("required", "boolean", Json::Bool(true)));
    }
    if node.states.readonly {
        properties.push(ax_property("readonly", "boolean", Json::Bool(true)));
    }
    if node.states.modal {
        properties.push(ax_property("modal", "boolean", Json::Bool(true)));
    }
    if node.states.busy {
        properties.push(ax_property("busy", "boolean", Json::Bool(true)));
    }
    if node.states.multiple {
        properties.push(ax_property("multiselectable", "boolean", Json::Bool(true)));
    }
    if node.states.focusable {
        properties.push(ax_property("focusable", "boolean", Json::Bool(true)));
    }
    if let Some(current) = &node.states.current {
        properties.push(ax_property("current", "string", Json::string(current)));
    }
    if let Some(live) = &node.states.live {
        properties.push(ax_property("live", "string", Json::string(live)));
    }
    if let Some(invalid) = node.states.invalid {
        properties.push(ax_property(
            "invalid",
            "string",
            Json::string(match invalid {
                ae_a11y::Invalid::True => "true",
                ae_a11y::Invalid::Grammar => "grammar",
                ae_a11y::Invalid::Spelling => "spelling",
            }),
        ));
    }
    fields.push(("properties".to_owned(), Json::Array(properties)));
    Json::Object(fields)
}

fn all_ax_nodes(tree: &[AccessibleNode]) -> Vec<Json> {
    flatten_ax(tree)
        .into_iter()
        .map(|(_, parent, node)| ax_node_json(node, parent))
        .collect()
}

fn all_ax_nodes_filtered(tree: &[AccessibleNode], selected: &BTreeSet<u32>) -> Vec<Json> {
    flatten_ax(tree)
        .into_iter()
        .filter(|(id, _, _)| selected.contains(id))
        .map(|(_, parent, node)| ax_node_json(node, parent))
        .collect()
}

fn snapshot_subtree_json(snapshot: &Snapshot, handle: u64) -> Option<Json> {
    let target = u32::try_from(handle).ok()?;
    let by_id: BTreeMap<u32, &SnapshotNode> = snapshot
        .nodes()
        .iter()
        .map(|node| (node.id, node))
        .collect();
    if !by_id.contains_key(&target) {
        return None;
    }
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for node in snapshot.nodes() {
        if let Some(parent) = node.parent {
            children.entry(parent).or_default().push(node.id);
        }
    }
    snapshot_subtree_build(target, &by_id, &children)
}

fn snapshot_subtree_build(
    id: u32,
    by_id: &BTreeMap<u32, &SnapshotNode>,
    children: &BTreeMap<u32, Vec<u32>>,
) -> Option<Json> {
    let node = by_id.get(&id)?;
    let nested = children
        .get(&id)
        .into_iter()
        .flatten()
        .filter_map(|child| snapshot_subtree_build(*child, by_id, children))
        .collect();
    Some(dom_node(node, nested))
}

fn json_to_js_literal(value: &Json) -> Option<String> {
    match value {
        Json::Null => Some("null".to_owned()),
        Json::Bool(true) => Some("true".to_owned()),
        Json::Bool(false) => Some("false".to_owned()),
        Json::Number(token) => Some(token.clone()),
        Json::String(text) => Some(json::stringify(&Json::String(text.clone()))),
        Json::Array(items) => {
            let mut rendered = Vec::new();
            for item in items {
                rendered.push(json_to_js_literal(item)?);
            }
            Some(format!("[{}]", rendered.join(",")))
        }
        Json::Object(fields) => {
            let mut rendered = Vec::new();
            for (key, item) in fields {
                let key_literal = json::stringify(&Json::String(key.clone()));
                rendered.push(format!("{key_literal}:{}", json_to_js_literal(item)?));
            }
            Some(format!("{{{}}}", rendered.join(",")))
        }
    }
}

fn no_document(id: Json) -> Json {
    rpc_error(id, SERVER_ERROR, "no runtime document attached")
}

fn dom_error(id: Json, method: &str, error: &DomHostError) -> Json {
    rpc_error(id, SERVER_ERROR, &format!("{method}: {error}"))
}

fn request_id(request: &Json) -> Json {
    request.field("id").cloned().unwrap_or(Json::Null)
}

fn request_method(request: &Json) -> Option<&str> {
    request.field("method").and_then(Json::as_str)
}

fn json_string_array(value: &Json) -> Option<Vec<String>> {
    match value {
        Json::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => None,
    }
}

fn bidi_required_context(params: Option<&Json>) -> Result<&str, (&'static str, &'static str)> {
    params
        .and_then(|params| params.field("context"))
        .and_then(Json::as_str)
        .filter(|context| !context.is_empty())
        .ok_or(("invalid argument", "params.context is required"))
}

fn bidi_expression(params: Option<&Json>) -> Option<String> {
    let expression = params?.field("expression")?;
    match expression {
        Json::String(value) => Some(value.clone()),
        Json::Object(_) => {
            let kind = expression.field("type")?.as_str()?;
            match kind {
                "string" => expression
                    .field("value")
                    .and_then(Json::as_str)
                    .map(str::to_owned),
                "undefined" => Some("undefined".to_owned()),
                "number" => expression
                    .field("value")
                    .and_then(Json::as_f64)
                    .map(|value| value.to_string()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn bidi_argument_literal(argument: &Json) -> Option<String> {
    let kind = argument.field("type")?.as_str()?;
    match kind {
        "string" => {
            let value = argument.field("value")?.as_str()?;
            Some(json::stringify(&Json::String(value.to_owned())))
        }
        "number" => {
            let value = argument.field("value")?;
            match value {
                Json::Number(token) => Some(token.clone()),
                _ => None,
            }
        }
        "boolean" => {
            let value = argument.field("value")?.as_bool()?;
            Some(if value { "true" } else { "false" }.to_owned())
        }
        "null" => Some("null".to_owned()),
        "undefined" => Some("undefined".to_owned()),
        _ => None,
    }
}

fn headers_json(headers: &[(String, String)]) -> Json {
    Json::Object(
        headers
            .iter()
            .map(|(name, value)| (name.clone(), Json::String(value.clone())))
            .collect(),
    )
}

fn network_request_event(request_id: &str, request: &HostFetchRequest, ordinal: u64) -> Json {
    let initiator = Json::object([("type", Json::string("other"))]);
    let mut request_fields = vec![
        ("url".to_owned(), Json::string(&request.url)),
        ("method".to_owned(), Json::string(&request.method)),
        ("headers".to_owned(), headers_json(&request.headers)),
        ("initialPriority".to_owned(), Json::string("High")),
        (
            "referrerPolicy".to_owned(),
            Json::string("strict-origin-when-cross-origin"),
        ),
    ];
    if !request.body.is_empty() {
        request_fields.push((
            "postData".to_owned(),
            Json::string(&String::from_utf8_lossy(&request.body)),
        ));
        request_fields.push(("hasPostData".to_owned(), Json::Bool(true)));
    }
    let _ = ordinal;
    Json::object([
        ("method", Json::string("Network.requestWillBeSent")),
        (
            "params",
            Json::object([
                ("requestId", Json::string(request_id)),
                ("loaderId", Json::string("aux-loader-1")),
                ("documentURL", Json::string(&request.url)),
                ("request", Json::Object(request_fields)),
                ("timestamp", Json::number(&0)),
                ("wallTime", Json::number(&0)),
                ("initiator", initiator),
                ("redirectHasExtraInfo", Json::Bool(false)),
                ("type", Json::string("Fetch")),
                ("frameId", Json::string("aux-frame-1")),
                ("hasUserGesture", Json::Bool(false)),
            ]),
        ),
    ])
}

fn network_response_event(request_id: &str, response: &HostFetchResponse, size: usize) -> Json {
    Json::object([
        ("method", Json::string("Network.responseReceived")),
        (
            "params",
            Json::object([
                ("requestId", Json::string(request_id)),
                ("loaderId", Json::string("aux-loader-1")),
                ("timestamp", Json::number(&0)),
                ("type", Json::string("Fetch")),
                (
                    "response",
                    Json::object([
                        ("url", Json::string(&response.url)),
                        ("status", Json::number(&response.status)),
                        ("statusText", Json::string(&response.status_text)),
                        ("headers", headers_json(&response.headers)),
                        ("mimeType", Json::string("application/octet-stream")),
                        ("connectionReused", Json::Bool(false)),
                        ("connectionId", Json::number(&0)),
                        ("encodedDataLength", Json::number(&size)),
                        ("securityState", Json::string("unknown")),
                    ]),
                ),
                ("hasExtraInfo", Json::Bool(false)),
                ("frameId", Json::string("aux-frame-1")),
            ]),
        ),
    ])
}

fn frame_navigated_event(url: &str, frame_id: &str) -> Json {
    Json::object([
        ("method", Json::string("Page.frameNavigated")),
        (
            "params",
            Json::object([(
                "frame",
                Json::object([
                    ("id", Json::string(frame_id)),
                    ("loaderId", Json::string("aux-loader-1")),
                    ("url", Json::string(url)),
                    ("domainAndRegistry", Json::string("")),
                    ("securityOrigin", Json::string(url)),
                    ("mimeType", Json::string("text/html")),
                    ("secureContext", Json::Bool(true)),
                    ("isInMainFrame", Json::Bool(true)),
                ]),
            )]),
        ),
    ])
}

fn rpc_ok(id: Json, result: Json) -> Json {
    Json::object([("id", id), ("result", result)])
}

fn rpc_error(id: Json, code: i64, message: &str) -> Json {
    Json::object([
        ("id", id),
        (
            "error",
            Json::object([
                ("code", Json::number(&code)),
                ("message", Json::string(message)),
            ]),
        ),
    ])
}

fn bidi_ok(id: Json, result: Json) -> Json {
    Json::object([
        ("id", id),
        ("type", Json::string("success")),
        ("result", result),
    ])
}

fn bidi_error(id: Json, error: &str, message: &str) -> Json {
    Json::object([
        ("id", id),
        ("type", Json::string("error")),
        ("error", Json::string(error)),
        ("message", Json::string(message)),
    ])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::too_many_lines)]

    use super::{DocumentBridge, Json, RuntimeNode, Session, json};
    use ae_a11y::{Attribute, Snapshot, SnapshotNode};
    use ae_js_vm::DomHostError;
    use std::collections::BTreeMap;

    fn element(
        id: u32,
        parent: Option<u32>,
        local_name: &str,
        text_value: &str,
    ) -> Vec<SnapshotNode> {
        let mut nodes = vec![SnapshotNode {
            id,
            parent,
            local_name: local_name.to_owned(),
            attributes: vec![Attribute {
                name: "id".to_owned(),
                value: "go".to_owned(),
            }],
            text: String::new(),
        }];
        if !text_value.is_empty() {
            nodes.push(SnapshotNode {
                id: id + 1,
                parent: Some(id),
                local_name: "#text".to_owned(),
                attributes: Vec::new(),
                text: text_value.to_owned(),
            });
        }
        nodes
    }

    fn session() -> Result<Session, String> {
        let snapshot =
            Snapshot::new(element(1, None, "button", "Go")).map_err(|error| error.to_string())?;
        Session::new(snapshot).map_err(|error| error.to_string())
    }

    fn parsed(message: &str) -> Result<Json, String> {
        json::parse(message).map_err(|error| error.to_string())
    }

    fn number_at(value: &Json, path: &[&str]) -> Result<String, String> {
        let mut cursor = value;
        for key in path {
            cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
        }
        match cursor {
            Json::Number(token) => Ok(token.clone()),
            other => Err(format!("expected a number, got {other:?}")),
        }
    }

    fn string_at<'value>(value: &'value Json, path: &[&str]) -> Result<&'value str, String> {
        let mut cursor = value;
        for key in path {
            cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
        }
        cursor
            .as_str()
            .ok_or_else(|| format!("expected a string at {path:?}"))
    }

    fn contains_string(value: &Json, needle: &str) -> bool {
        match value {
            Json::String(text) => text == needle,
            Json::Array(items) => items.iter().any(|item| contains_string(item, needle)),
            Json::Object(fields) => fields.iter().any(|(_, item)| contains_string(item, needle)),
            Json::Null | Json::Bool(_) | Json::Number(_) => false,
        }
    }

    #[test]
    fn version_document_and_unknown_commands() -> Result<(), String> {
        let mut session = session()?;
        let version = parsed(&session.cdp(r#"{"id":8,"method":"Browser.getVersion"}"#))?;
        assert_eq!(
            string_at(&version, &["result", "product"])?,
            "Aux Engine/0.1.0"
        );
        assert_eq!(string_at(&version, &["result", "jsVersion"])?, "ae-js-vm");
        assert_eq!(number_at(&version, &["id"])?, "8");

        let document = parsed(&session.cdp(r#"{"id":9,"method":"DOM.getDocument"}"#))?;
        let root = document
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        assert!(contains_string(root, "BUTTON"));
        assert!(contains_string(root, "Go"));
        assert_eq!(string_at(root, &["nodeName"])?, "#document");

        let unknown = parsed(
            &session.cdp(r#"{"id":6,"method":"Emulation.experimentalNotACommand","params":{}}"#),
        )?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32601");

        let broken = parsed(&session.cdp("{"))?;
        assert_eq!(number_at(&broken, &["error", "code"])?, "-32700");

        let missing = parsed(&session.cdp(r#"{"id":10,"method":"Runtime.evaluate","params":{}}"#))?;
        assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");

        let bidi_unknown = parsed(
            &session.bidi(r#"{"id":7,"method":"browsingContext.doesNotExist","params":{}}"#),
        )?;
        assert_eq!(string_at(&bidi_unknown, &["type"])?, "error");
        assert_eq!(string_at(&bidi_unknown, &["error"])?, "unknown command");

        let mut deep = String::new();
        for _ in 0..70 {
            deep.push('[');
        }
        deep.push('1');
        for _ in 0..70 {
            deep.push(']');
        }
        let nested = parsed(&session.cdp(&deep))?;
        assert_eq!(number_at(&nested, &["error", "code"])?, "-32700");
        Ok(())
    }

    #[test]
    fn cdp_and_bidi_evaluate_the_same_value() -> Result<(), String> {
        let mut session = session()?;
        let cdp = parsed(
            &session.cdp(r#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"1+2*3"}}"#),
        )?;
        let bidi = parsed(
            &session.bidi(r#"{"id":2,"method":"script.evaluate","params":{"expression":"1+2*3"}}"#),
        )?;
        assert_eq!(number_at(&cdp, &["result", "result", "value"])?, "7");
        assert_eq!(string_at(&cdp, &["result", "result", "type"])?, "number");
        assert_eq!(number_at(&bidi, &["result", "value"])?, "7");
        assert_eq!(string_at(&bidi, &["result", "type"])?, "number");
        assert_eq!(session.evaluate_value("1+2*3")?, "7");
        assert_eq!(session.evaluate_value("'hi'")?, "hi");
        assert!(
            session
                .evaluate_value("missingGlobal")
                .is_err_and(|message| message.contains("ReferenceError"))
        );

        let assigned = session.cdp(
            r#"{"id":3,"method":"Runtime.evaluate","params":{"expression":"let answer = 40"}}"#,
        );
        assert!(assigned.contains("\"id\":3"));
        let cdp_later =
            parsed(&session.cdp(
                r#"{"id":4,"method":"Runtime.evaluate","params":{"expression":"answer + 2"}}"#,
            ))?;
        let bidi_later =
            parsed(&session.bidi(
                r#"{"id":5,"method":"script.evaluate","params":{"expression":"answer + 2"}}"#,
            ))?;
        let value = number_at(&cdp_later, &["result", "result", "value"])?;
        assert_eq!(value, "42");
        assert_eq!(number_at(&bidi_later, &["result", "value"])?, value);

        let text = parsed(
            &session.cdp(r#"{"id":11,"method":"Runtime.evaluate","params":{"expression":"'hi'"}}"#),
        )?;
        let bidi_text = parsed(
            &session.bidi(r#"{"id":12,"method":"script.evaluate","params":{"expression":"'hi'"}}"#),
        )?;
        assert_eq!(string_at(&text, &["result", "result", "value"])?, "hi");
        assert_eq!(string_at(&bidi_text, &["result", "value"])?, "hi");

        let thrown = parsed(
            &session.cdp(r#"{"id":13,"method":"Runtime.evaluate","params":{"expression":"nope"}}"#),
        )?;
        let details = string_at(&thrown, &["result", "exceptionDetails", "text"])?;
        assert!(details.contains("ReferenceError"), "{details}");
        assert!(thrown.field("error").is_none());
        Ok(())
    }

    #[test]
    fn cdp_domain_shapes_and_events() -> Result<(), String> {
        let mut session = session()?;
        let runtime = parsed(&session.cdp(r#"{"id":1,"method":"Runtime.enable"}"#))?;
        assert_eq!(runtime.field("result"), Some(&Json::Object(Vec::new())));
        let events = session.take_events();
        assert_eq!(events.len(), 1, "Runtime.enable emits one context event");
        let context = parsed(&events[0])?;
        assert_eq!(
            string_at(&context, &["method"])?,
            "Runtime.executionContextCreated"
        );
        assert!(context.field("id").is_none(), "events carry no JSON-RPC id");
        assert_eq!(number_at(&context, &["params", "context", "id"])?, "1");
        assert!(contains_string(&context, "aux-frame-1"));

        let page = parsed(&session.cdp(r#"{"id":2,"method":"Page.enable"}"#))?;
        assert!(page.field("error").is_none());
        let navigation = parsed(&session.cdp(
            r#"{"id":3,"method":"Page.navigate","params":{"url":"https://example.test/app"}}"#,
        ))?;
        assert_eq!(
            string_at(&navigation, &["result", "frameId"])?,
            "aux-frame-1"
        );
        assert_eq!(
            string_at(&navigation, &["result", "loaderId"])?,
            "aux-loader-1"
        );
        let events = session.take_events();
        let methods: Vec<String> = events
            .iter()
            .map(|event| {
                parsed(event).and_then(|value| string_at(&value, &["method"]).map(str::to_owned))
            })
            .collect::<Result<_, _>>()?;
        assert_eq!(
            &methods[..4],
            [
                "Page.frameStartedLoading",
                "Page.frameNavigated",
                "Page.lifecycleEvent",
                "Page.lifecycleEvent"
            ]
        );
        assert_eq!(methods[4], "Page.domContentEventFired");
        assert_eq!(methods[5], "Page.loadEventFired");
        assert!(contains_string(
            &parsed(&events[1])?,
            "https://example.test/app"
        ));

        let history = parsed(&session.cdp(r#"{"id":4,"method":"Page.getNavigationHistory"}"#))?;
        let entries = array_at(&history, &["result", "entries"])?;
        assert_eq!(
            string_at(entries.last().ok_or("missing history entry")?, &["url"])?,
            "https://example.test/app"
        );
        let tree = parsed(&session.cdp(r#"{"id":5,"method":"Page.getFrameTree"}"#))?;
        assert_eq!(
            string_at(&tree, &["result", "frameTree", "frame", "id"])?,
            "aux-frame-1"
        );
        let metrics = parsed(&session.cdp(r#"{"id":6,"method":"Page.getLayoutMetrics"}"#))?;
        assert_eq!(
            number_at(&metrics, &["result", "layoutViewport", "clientWidth"])?,
            "800"
        );
        let screenshot = parsed(&session.cdp(r#"{"id":7,"method":"Page.captureScreenshot"}"#))?;
        assert!(string_at(&screenshot, &["result", "data"])?.len() > 20);

        let script = parsed(&session.cdp(
            r#"{"id":8,"method":"Page.addScriptToEvaluateOnNewDocument","params":{"source":"window.__preload=1"}}"#,
        ))?;
        assert_eq!(string_at(&script, &["result", "identifier"])?, "script-1");
        let removed = parsed(&session.cdp(
            r#"{"id":9,"method":"Page.removeScriptToEvaluateOnNewDocument","params":{"identifier":"script-1"}}"#,
        ))?;
        assert!(removed.field("error").is_none());

        let missing_url =
            parsed(&session.cdp(r#"{"id":10,"method":"Page.navigate","params":{}}"#))?;
        assert_eq!(number_at(&missing_url, &["error", "code"])?, "-32602");
        assert_eq!(
            string_at(&missing_url, &["error", "message"])?,
            "Page.navigate requires params.url"
        );
        Ok(())
    }

    #[test]
    fn cdp_runtime_target_and_input_protocol() -> Result<(), String> {
        let mut session = session()?;
        let called = parsed(&session.cdp(
            r#"{"id":1,"method":"Runtime.callFunctionOn","params":{"functionDeclaration":"function(a,b){return a+b;}","arguments":[{"value":2},{"value":3}]}}"#,
        ))?;
        assert_eq!(number_at(&called, &["result", "result", "value"])?, "5");
        let missing_fn =
            parsed(&session.cdp(r#"{"id":2,"method":"Runtime.callFunctionOn","params":{}}"#))?;
        assert_eq!(number_at(&missing_fn, &["error", "code"])?, "-32602");

        let props = parsed(
            &session
                .cdp(r#"{"id":3,"method":"Runtime.getProperties","params":{"objectId":"node-1"}}"#),
        )?;
        assert_eq!(array_at(&props, &["result", "result"])?.len(), 0);
        let missing_object =
            parsed(&session.cdp(r#"{"id":4,"method":"Runtime.getProperties","params":{}}"#))?;
        assert_eq!(number_at(&missing_object, &["error", "code"])?, "-32602");

        let compiled = parsed(&session.cdp(
            r#"{"id":5,"method":"Runtime.compileScript","params":{"expression":"6*7","sourceURL":""}}"#,
        ))?;
        assert_eq!(string_at(&compiled, &["result", "scriptId"])?, "script-1");
        let ran = parsed(
            &session
                .cdp(r#"{"id":6,"method":"Runtime.runScript","params":{"scriptId":"script-1"}}"#),
        )?;
        assert_eq!(number_at(&ran, &["result", "result", "value"])?, "42");
        let unknown_script = parsed(
            &session
                .cdp(r#"{"id":7,"method":"Runtime.runScript","params":{"scriptId":"missing"}}"#),
        )?;
        assert_eq!(number_at(&unknown_script, &["error", "code"])?, "-32000");

        let discover = parsed(
            &session
                .cdp(r#"{"id":8,"method":"Target.setDiscoverTargets","params":{"discover":true}}"#),
        )?;
        assert!(discover.field("error").is_none());
        let auto_attach = parsed(&session.cdp(
            r#"{"id":9,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#,
        ))?;
        assert!(auto_attach.field("error").is_none());
        let events = session.take_events();
        assert_eq!(events.len(), 2);
        assert_eq!(
            string_at(&parsed(&events[0])?, &["method"])?,
            "Target.targetCreated"
        );
        assert_eq!(
            string_at(&parsed(&events[1])?, &["method"])?,
            "Target.attachedToTarget"
        );
        let targets = parsed(&session.cdp(r#"{"id":10,"method":"Target.getTargets"}"#))?;
        let infos = array_at(&targets, &["result", "targetInfos"])?;
        assert_eq!(string_at(&infos[0], &["targetId"])?, "aux-target-1");
        let attached = parsed(&session.cdp(
            r#"{"id":11,"method":"Target.attachToTarget","params":{"targetId":"aux-target-1","flatten":true}}"#,
        ))?;
        assert_eq!(
            string_at(&attached, &["result", "sessionId"])?,
            "aux-session-1"
        );
        let missing_target = parsed(
            &session.cdp(r#"{"id":12,"method":"Target.attachToTarget","params":{"flatten":true}}"#),
        )?;
        assert_eq!(number_at(&missing_target, &["error", "code"])?, "-32602");

        let mouse = parsed(&session.cdp(
            r#"{"id":13,"method":"Input.dispatchMouseEvent","params":{"type":"mousePressed","x":4,"y":5,"button":"left","clickCount":1}}"#,
        ))?;
        assert!(mouse.field("error").is_none());
        let bad_mouse = parsed(&session.cdp(
            r#"{"id":14,"method":"Input.dispatchMouseEvent","params":{"type":"tap","x":4,"y":5}}"#,
        ))?;
        assert_eq!(number_at(&bad_mouse, &["error", "code"])?, "-32602");
        let key = parsed(&session.cdp(
            r#"{"id":15,"method":"Input.dispatchKeyEvent","params":{"type":"keyDown","key":"Enter","code":"Enter","windowsVirtualKeyCode":13}}"#,
        ))?;
        assert!(key.field("error").is_none());
        let text = parsed(
            &session.cdp(r#"{"id":16,"method":"Input.insertText","params":{"text":"hello"}}"#),
        )?;
        assert!(text.field("error").is_none());
        let missing_text =
            parsed(&session.cdp(r#"{"id":17,"method":"Input.insertText","params":{}}"#))?;
        assert_eq!(number_at(&missing_text, &["error", "code"])?, "-32602");
        Ok(())
    }

    #[test]
    fn cdp_dom_extensions_and_network_shapes() -> Result<(), String> {
        let mut session = session()?;
        let attributes =
            parsed(&session.cdp(r#"{"id":1,"method":"DOM.getAttributes","params":{"nodeId":1}}"#))?;
        assert_eq!(
            array_at(&attributes, &["result", "attributes"])?,
            [Json::String("id".to_owned()), Json::String("go".to_owned())]
        );
        let described =
            parsed(&session.cdp(r#"{"id":2,"method":"DOM.describeNode","params":{"nodeId":1}}"#))?;
        assert_eq!(
            string_at(&described, &["result", "node", "nodeName"])?,
            "BUTTON"
        );
        let pushed = parsed(&session.cdp(
            r#"{"id":3,"method":"DOM.pushNodesByBackendIdsToFrontend","params":{"backendNodeIds":[1,2]}}"#,
        ))?;
        let ids = array_at(&pushed, &["result", "nodeIds"])?;
        assert_eq!(ids.len(), 2);
        let missing_ids = parsed(
            &session.cdp(r#"{"id":4,"method":"DOM.pushNodesByBackendIdsToFrontend","params":{}}"#),
        )?;
        assert_eq!(number_at(&missing_ids, &["error", "code"])?, "-32602");

        let search = parsed(
            &session.cdp(r#"{"id":5,"method":"DOM.performSearch","params":{"query":"Go"}}"#),
        )?;
        let search_id = string_at(&search, &["result", "searchId"])?.to_owned();
        assert_eq!(number_at(&search, &["result", "resultCount"])?, "2");
        let results = parsed(&session.cdp(&format!(
            r#"{{"id":6,"method":"DOM.getSearchResults","params":{{"searchId":"{search_id}","fromIndex":0,"toIndex":2}}}}"#
        )))?;
        assert_eq!(array_at(&results, &["result", "nodeIds"])?.len(), 2);
        let discarded = parsed(&session.cdp(&format!(
            r#"{{"id":7,"method":"DOM.discardSearchResults","params":{{"searchId":"{search_id}"}}}}"#
        )))?;
        assert!(discarded.field("error").is_none());
        let stale = parsed(&session.cdp(&format!(
            r#"{{"id":8,"method":"DOM.getSearchResults","params":{{"searchId":"{search_id}","fromIndex":0,"toIndex":1}}}}"#
        )))?;
        assert_eq!(number_at(&stale, &["error", "code"])?, "-32000");

        let resolved =
            parsed(&session.cdp(r#"{"id":9,"method":"DOM.resolveNode","params":{"nodeId":1}}"#))?;
        assert_eq!(
            string_at(&resolved, &["result", "object", "objectId"])?,
            "node-1"
        );
        let missing_node =
            parsed(&session.cdp(r#"{"id":10,"method":"DOM.resolveNode","params":{"nodeId":99}}"#))?;
        assert_eq!(number_at(&missing_node, &["error", "code"])?, "-32000");
        let box_model =
            parsed(&session.cdp(r#"{"id":11,"method":"DOM.getBoxModel","params":{"nodeId":1}}"#))?;
        assert_eq!(number_at(&box_model, &["error", "code"])?, "-32000");
        assert!(string_at(&box_model, &["error", "message"])?.contains("layout geometry"));
        let unsupported = parsed(&session.cdp(
            r#"{"id":12,"method":"DOM.setOuterHTML","params":{"nodeId":1,"outerHTML":"<p>x</p>"}}"#,
        ))?;
        assert_eq!(number_at(&unsupported, &["error", "code"])?, "-32000");

        let network = parsed(
            &session
                .cdp(r#"{"id":13,"method":"Network.enable","params":{"maxTotalBufferSize":1000}}"#),
        )?;
        assert!(network.field("error").is_none());
        let cache = parsed(&session.cdp(
            r#"{"id":14,"method":"Network.setCacheDisabled","params":{"cacheDisabled":true}}"#,
        ))?;
        assert!(cache.field("error").is_none());
        let missing_cache =
            parsed(&session.cdp(r#"{"id":15,"method":"Network.setCacheDisabled","params":{}}"#))?;
        assert_eq!(number_at(&missing_cache, &["error", "code"])?, "-32602");
        let cookies = parsed(&session.cdp(
            r#"{"id":16,"method":"Network.getCookies","params":{"urls":["https://example.test"]}}"#,
        ))?;
        assert_eq!(array_at(&cookies, &["result", "cookies"])?.len(), 0);
        let body = parsed(&session.cdp(
            r#"{"id":17,"method":"Network.getResponseBody","params":{"requestId":"missing"}}"#,
        ))?;
        assert_eq!(number_at(&body, &["error", "code"])?, "-32000");
        Ok(())
    }

    #[test]
    fn cdp_accessibility_tree_shapes() -> Result<(), String> {
        let mut session = session()?;
        let enabled = parsed(&session.cdp(r#"{"id":1,"method":"Accessibility.enable"}"#))?;
        assert!(enabled.field("error").is_none());
        let full = parsed(&session.cdp(r#"{"id":2,"method":"Accessibility.getFullAXTree"}"#))?;
        let nodes = array_at(&full, &["result", "nodes"])?;
        assert_eq!(nodes.len(), 1);
        let node = &nodes[0];
        assert_eq!(number_at(node, &["backendDOMNodeId"])?, "1");
        assert_eq!(string_at(node, &["role", "value"])?, "button");
        assert_eq!(string_at(node, &["name", "value"])?, "Go");
        assert_eq!(string_at(node, &["nodeId"])?, "ax-1");
        assert_eq!(node.field("ignored"), Some(&Json::Bool(false)));
        let partial = parsed(&session.cdp(
            r#"{"id":3,"method":"Accessibility.getPartialAXTree","params":{"backendNodeId":1,"fetchRelatives":true}}"#,
        ))?;
        assert_eq!(array_at(&partial, &["result", "nodes"])?.len(), 1);
        let root = parsed(&session.cdp(r#"{"id":4,"method":"Accessibility.getRootAXNode"}"#))?;
        assert_eq!(
            string_at(&root, &["result", "node", "role", "value"])?,
            "button"
        );
        let query = parsed(&session.cdp(
            r#"{"id":5,"method":"Accessibility.queryAXTree","params":{"role":"button","accessibleName":"go"}}"#,
        ))?;
        assert_eq!(array_at(&query, &["result", "nodes"])?.len(), 1);
        let no_match = parsed(
            &session
                .cdp(r#"{"id":6,"method":"Accessibility.queryAXTree","params":{"role":"link"}}"#),
        )?;
        assert_eq!(array_at(&no_match, &["result", "nodes"])?.len(), 0);
        let missing = parsed(
            &session.cdp(r#"{"id":7,"method":"Accessibility.getPartialAXTree","params":{}}"#),
        )?;
        assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");
        Ok(())
    }

    #[test]
    fn bidi_session_browsing_context_and_script_protocol() -> Result<(), String> {
        let mut session = session()?;
        let status = parsed(&session.bidi(r#"{"id":1,"method":"session.status","params":{}}"#))?;
        assert_eq!(string_at(&status, &["type"])?, "success");
        assert_eq!(
            status.field("result").and_then(|r| r.field("ready")),
            Some(&Json::Bool(true))
        );
        let new = parsed(
            &session.bidi(r#"{"id":2,"method":"session.new","params":{"capabilities":{}}}"#),
        )?;
        assert_eq!(
            string_at(&new, &["result", "capabilities", "browserName"])?,
            "aux-engine"
        );
        assert_eq!(
            string_at(&new, &["result", "sessionId"])?,
            "aux-bidi-session-1"
        );

        let subscribe = parsed(&session.bidi(
            r#"{"id":3,"method":"session.subscribe","params":{"events":["browsingContext.navigationStarted","browsingContext.domContentLoaded","browsingContext.load"]}}"#,
        ))?;
        let subscription = string_at(&subscribe, &["result", "subscription"])?.to_owned();
        assert!(subscription.starts_with("sub-"), "{subscription}");
        let navigate = parsed(&session.bidi(
            r#"{"id":4,"method":"browsingContext.navigate","params":{"context":"aux-context-1","url":"https://example.test/page","wait":"complete"}}"#,
        ))?;
        assert_eq!(string_at(&navigate, &["result", "navigation"])?, "nav-1");
        assert_eq!(
            string_at(&navigate, &["result", "url"])?,
            "https://example.test/page"
        );
        let events = session.take_bidi_events();
        assert_eq!(events.len(), 3);
        let methods: Vec<String> = events
            .iter()
            .map(|event| {
                parsed(event).and_then(|value| {
                    assert_eq!(string_at(&value, &["type"])?, "event");
                    string_at(&value, &["method"]).map(str::to_owned)
                })
            })
            .collect::<Result<_, _>>()?;
        assert_eq!(
            methods,
            [
                "browsingContext.navigationStarted",
                "browsingContext.domContentLoaded",
                "browsingContext.load"
            ]
        );
        assert!(contains_string(&parsed(&events[0])?, "nav-1"));

        let tree =
            parsed(&session.bidi(r#"{"id":5,"method":"browsingContext.getTree","params":{}}"#))?;
        let contexts = array_at(&tree, &["result", "contexts"])?;
        assert_eq!(string_at(&contexts[0], &["context"])?, "aux-context-1");
        assert_eq!(
            string_at(&contexts[0], &["url"])?,
            "https://example.test/page"
        );
        let back = parsed(&session.bidi(
            r#"{"id":6,"method":"browsingContext.back","params":{"context":"aux-context-1"}}"#,
        ))?;
        assert_eq!(string_at(&back, &["result", "url"])?, "about:blank");
        let forward = parsed(&session.bidi(
            r#"{"id":7,"method":"browsingContext.forward","params":{"context":"aux-context-1"}}"#,
        ))?;
        assert_eq!(
            string_at(&forward, &["result", "url"])?,
            "https://example.test/page"
        );

        let source = parsed(&session.bidi(
            r#"{"id":8,"method":"script.evaluate","params":{"expression":{"type":"string","value":"2+3"}}}"#,
        ))?;
        assert_eq!(number_at(&source, &["result", "value"])?, "5");
        let call = parsed(&session.bidi(
            r#"{"id":9,"method":"script.callFunction","params":{"functionDeclaration":"function(a,b){return a*b;}","arguments":[{"type":"number","value":6},{"type":"number","value":7}]}}"#,
        ))?;
        assert_eq!(number_at(&call, &["result", "value"])?, "42");
        let realms = parsed(&session.bidi(r#"{"id":10,"method":"script.getRealms","params":{}}"#))?;
        assert_eq!(array_at(&realms, &["result", "realms"])?.len(), 1);

        let bad_eval =
            parsed(&session.bidi(r#"{"id":11,"method":"script.evaluate","params":{}}"#))?;
        assert_eq!(string_at(&bad_eval, &["type"])?, "error");
        assert_eq!(string_at(&bad_eval, &["error"])?, "invalid argument");
        let bad_navigate =
            parsed(&session.bidi(r#"{"id":12,"method":"browsingContext.navigate","params":{}}"#))?;
        assert_eq!(string_at(&bad_navigate, &["error"])?, "invalid argument");
        let bad_viewport = parsed(&session.bidi(
            r#"{"id":13,"method":"browsingContext.setViewport","params":{"context":"aux-context-1","viewport":{"width":0,"height":600}}}"#,
        ))?;
        assert_eq!(string_at(&bad_viewport, &["error"])?, "invalid argument");
        let viewport = parsed(&session.bidi(
            r#"{"id":14,"method":"browsingContext.setViewport","params":{"context":"aux-context-1","viewport":{"width":1024,"height":768}}}"#,
        ))?;
        assert!(viewport.field("error").is_none());
        let unknown_context = parsed(&session.bidi(
            r#"{"id":15,"method":"browsingContext.navigate","params":{"context":"missing","url":"https://example.test/"}}"#,
        ))?;
        assert_eq!(string_at(&unknown_context, &["error"])?, "no such frame");

        let _ = parsed(&session.bidi(&format!(
            r#"{{"id":16,"method":"session.unsubscribe","params":{{"subscriptions":["{subscription}"]}}}}"#
        )))?;
        let create = parsed(
            &session.bidi(r#"{"id":17,"method":"browsingContext.create","params":{"type":"tab"}}"#),
        )?;
        let created_context = string_at(&create, &["result", "context"])?.to_owned();
        assert!(created_context.starts_with("aux-context-"));
        Ok(())
    }

    #[test]
    fn bidi_subscribed_events_follow_subscription_state() -> Result<(), String> {
        let mut session = session()?;
        let created = parsed(
            &session.bidi(r#"{"id":1,"method":"browsingContext.create","params":{"type":"tab"}}"#),
        )?;
        assert!(created.field("result").is_some());
        assert!(
            session.take_bidi_events().is_empty(),
            "unsubscribed events are not sent"
        );
        let subscribe = parsed(&session.bidi(
            r#"{"id":2,"method":"session.subscribe","params":{"events":["browsingContext"]}}"#,
        ))?;
        assert!(subscribe.field("error").is_none());
        let _ = parsed(
            &session.bidi(r#"{"id":3,"method":"browsingContext.create","params":{"type":"tab"}}"#),
        )?;
        let events = session.take_bidi_events();
        assert_eq!(events.len(), 1);
        assert_eq!(
            string_at(&parsed(&events[0])?, &["method"])?,
            "browsingContext.contextCreated"
        );
        let malformed = parsed(&session.bidi("{"))?;
        assert_eq!(string_at(&malformed, &["type"])?, "error");
        assert_eq!(string_at(&malformed, &["error"])?, "invalid argument");
        Ok(())
    }

    #[derive(Debug)]
    struct FakeNode {
        handle: u64,
        node_type: u16,
        name: String,
        local_name: Option<String>,
        value: Option<String>,
        attributes: Vec<(String, String)>,
        children: Vec<u64>,
    }

    #[derive(Debug)]
    struct FakeDocument {
        document: u64,
        nodes: BTreeMap<u64, FakeNode>,
    }

    impl DocumentBridge for FakeDocument {
        fn document(&mut self) -> u64 {
            self.document
        }

        fn node(&mut self, handle: u64) -> Result<RuntimeNode, DomHostError> {
            let node = self.get(handle)?;
            Ok(RuntimeNode {
                node_type: node.node_type,
                node_name: node.name.clone(),
                local_name: node.local_name.clone(),
                node_value: node.value.clone(),
                attributes: node.attributes.clone(),
                children: node.children.clone(),
            })
        }

        fn query_selector(
            &mut self,
            scope: u64,
            selector: &str,
        ) -> Result<Option<u64>, DomHostError> {
            Ok(self.query(scope, selector)?.into_iter().next())
        }

        fn query_selector_all(
            &mut self,
            scope: u64,
            selector: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            self.query(scope, selector)
        }

        fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
            self.serialize(handle)
        }

        fn set_attribute(
            &mut self,
            handle: u64,
            name: &str,
            value: &str,
        ) -> Result<(), DomHostError> {
            let node = self
                .nodes
                .get_mut(&handle)
                .ok_or_else(|| DomHostError::NotFound(format!("node {handle}")))?;
            if node.node_type != 1 {
                return Err(DomHostError::TypeMismatch(format!("node {handle}")));
            }
            match node
                .attributes
                .iter_mut()
                .find(|(key, _)| key.as_str() == name)
            {
                Some((_, existing)) => *existing = value.to_owned(),
                None => node.attributes.push((name.to_owned(), value.to_owned())),
            }
            Ok(())
        }

        fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            self.get(handle)?;
            Ok(self.parent_of(handle))
        }

        fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
            let parent_node = self
                .nodes
                .get_mut(&parent)
                .ok_or_else(|| DomHostError::NotFound(format!("node {parent}")))?;
            let index = parent_node
                .children
                .iter()
                .position(|candidate| *candidate == child)
                .ok_or_else(|| DomHostError::NotFound(format!("child {child} of {parent}")))?;
            parent_node.children.remove(index);
            Ok(())
        }
    }

    impl FakeDocument {
        fn get(&self, handle: u64) -> Result<&FakeNode, DomHostError> {
            self.nodes
                .get(&handle)
                .ok_or_else(|| DomHostError::NotFound(format!("node {handle}")))
        }

        fn parent_of(&self, handle: u64) -> Option<u64> {
            self.nodes
                .values()
                .find(|node| node.children.contains(&handle))
                .map(|node| node.handle)
        }

        fn attribute<'node>(node: &'node FakeNode, name: &str) -> Option<&'node str> {
            node.attributes
                .iter()
                .find(|(key, _)| key.as_str() == name)
                .map(|(_, value)| value.as_str())
        }

        /// Descendant elements in tree order, the scope itself excluded.
        fn descendants(&self, scope: u64) -> Result<Vec<u64>, DomHostError> {
            let mut order = Vec::new();
            let mut stack: Vec<u64> = self.get(scope)?.children.iter().rev().copied().collect();
            while let Some(handle) = stack.pop() {
                let node = self.get(handle)?;
                order.push(handle);
                for child in node.children.iter().rev() {
                    stack.push(*child);
                }
            }
            Ok(order)
        }

        fn query(&self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
            let compound = Compound::parse(selector)?;
            let mut found = Vec::new();
            for handle in self.descendants(scope)? {
                if self.matches(handle, &compound)? {
                    found.push(handle);
                }
            }
            Ok(found)
        }

        fn matches(&self, handle: u64, compound: &Compound) -> Result<bool, DomHostError> {
            let node = self.get(handle)?;
            if node.node_type != 1 {
                return Ok(false);
            }
            let name = node.local_name.as_deref().unwrap_or_default();
            if let Some(tag) = &compound.tag
                && tag != "*"
                && !tag.eq_ignore_ascii_case(name)
            {
                return Ok(false);
            }
            if let Some(id) = &compound.id
                && Self::attribute(node, "id") != Some(id.as_str())
            {
                return Ok(false);
            }
            let classes = Self::attribute(node, "class").unwrap_or_default();
            Ok(compound.classes.iter().all(|class| {
                classes
                    .split_ascii_whitespace()
                    .any(|candidate| candidate == class.as_str())
            }))
        }

        fn serialize(&self, handle: u64) -> Result<String, DomHostError> {
            let node = self.get(handle)?;
            match node.node_type {
                1 => {
                    let name = node.local_name.as_deref().unwrap_or_default();
                    let mut out = format!("<{name}");
                    for (key, value) in &node.attributes {
                        out.push(' ');
                        out.push_str(key);
                        out.push_str("=\"");
                        out.push_str(&escape(value, true));
                        out.push('"');
                    }
                    out.push('>');
                    for child in &node.children {
                        out.push_str(&self.serialize(*child)?);
                    }
                    out.push_str("</");
                    out.push_str(name);
                    out.push('>');
                    Ok(out)
                }
                3 | 8 => Ok(escape(node.value.as_deref().unwrap_or_default(), false)),
                9 | 11 => {
                    let mut out = String::new();
                    for child in &node.children {
                        out.push_str(&self.serialize(*child)?);
                    }
                    Ok(out)
                }
                _ => Err(DomHostError::NotSupported(format!("node {handle}"))),
            }
        }
    }

    /// One compound selector (`tag`, `#id`, `.class`, `*`) for the fake host.
    #[derive(Debug, Default)]
    struct Compound {
        tag: Option<String>,
        id: Option<String>,
        classes: Vec<String>,
    }

    impl Compound {
        fn parse(selector: &str) -> Result<Self, DomHostError> {
            let selector = selector.trim();
            if selector.is_empty() {
                return Err(DomHostError::Syntax("empty selector".to_owned()));
            }
            if selector.contains(char::is_whitespace) {
                return Err(DomHostError::Syntax(format!(
                    "unsupported combinator in {selector}"
                )));
            }
            let mut compound = Self::default();
            let mut rest = selector;
            if !rest.starts_with(is_selector_marker) {
                let end = rest.find(is_selector_marker).unwrap_or(rest.len());
                compound.tag = Some(rest[..end].to_ascii_lowercase());
                rest = &rest[end..];
            }
            while let Some(marker) = rest.chars().next() {
                let end = rest[1..]
                    .find(is_selector_marker)
                    .map_or(rest.len(), |offset| offset + 1);
                let name = &rest[1..end];
                if name.is_empty() {
                    return Err(DomHostError::Syntax(format!("bad selector {selector}")));
                }
                match marker {
                    '#' => compound.id = Some(name.to_owned()),
                    '.' => compound.classes.push(name.to_owned()),
                    _ => {
                        return Err(DomHostError::Syntax(format!(
                            "unsupported selector {selector}"
                        )));
                    }
                }
                rest = &rest[end..];
            }
            Ok(compound)
        }
    }

    fn is_selector_marker(character: char) -> bool {
        character == '#' || character == '.'
    }

    fn escape(text: &str, attribute: bool) -> String {
        let mut out = String::with_capacity(text.len());
        for character in text.chars() {
            match character {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' if attribute => out.push_str("&quot;"),
                other => out.push(other),
            }
        }
        out
    }

    fn fake_document(document: u64, nodes: Vec<FakeNode>) -> FakeDocument {
        FakeDocument {
            document,
            nodes: nodes.into_iter().map(|node| (node.handle, node)).collect(),
        }
    }

    fn document_node(handle: u64, children: &[u64]) -> FakeNode {
        FakeNode {
            handle,
            node_type: 9,
            name: "#document".to_owned(),
            local_name: None,
            value: None,
            attributes: Vec::new(),
            children: children.to_vec(),
        }
    }

    fn element_node(
        handle: u64,
        name: &str,
        attributes: &[(&str, &str)],
        children: &[u64],
    ) -> FakeNode {
        FakeNode {
            handle,
            node_type: 1,
            name: name.to_ascii_uppercase(),
            local_name: Some(name.to_owned()),
            value: None,
            attributes: attributes
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            children: children.to_vec(),
        }
    }

    fn text_node(handle: u64, data: &str) -> FakeNode {
        FakeNode {
            handle,
            node_type: 3,
            name: "#text".to_owned(),
            local_name: None,
            value: Some(data.to_owned()),
            attributes: Vec::new(),
            children: Vec::new(),
        }
    }

    /// One document for the `DOM` domain tests: mixed elements, text, nesting.
    fn live_document() -> FakeDocument {
        fake_document(
            10,
            vec![
                document_node(10, &[11]),
                element_node(11, "html", &[], &[12]),
                element_node(12, "body", &[("id", "root")], &[13, 15, 19, 18]),
                element_node(13, "p", &[("id", "live"), ("class", "copy intro")], &[14]),
                text_node(14, "Live"),
                element_node(15, "div", &[("class", "item")], &[16]),
                element_node(16, "span", &[("class", "badge")], &[17]),
                text_node(17, "Badge"),
                element_node(18, "p", &[("class", "tail")], &[]),
                element_node(19, "em", &[], &[20]),
                text_node(20, "1 < 2 & 3"),
            ],
        )
    }

    fn attached() -> Result<Session, String> {
        let mut session = session()?;
        session.attach_document(Box::new(live_document()));
        Ok(session)
    }

    fn array_at<'value>(value: &'value Json, path: &[&str]) -> Result<&'value [Json], String> {
        let mut cursor = value;
        for key in path {
            cursor = cursor.field(key).ok_or_else(|| format!("missing {key}"))?;
        }
        match cursor {
            Json::Array(items) => Ok(items),
            other => Err(format!("expected an array, got {other:?}")),
        }
    }

    fn only_child<'value>(value: &'value Json, path: &[&str]) -> Result<&'value Json, String> {
        let items = array_at(value, path)?;
        match items {
            [child] => Ok(child),
            other => Err(format!("expected one child, got {}", other.len())),
        }
    }

    fn child_at<'value>(
        value: &'value Json,
        path: &[&str],
        index: usize,
    ) -> Result<&'value Json, String> {
        array_at(value, path)?
            .get(index)
            .ok_or_else(|| format!("missing child {index}"))
    }

    /// The `p#live` element under `html > body`.
    fn live_paragraph(root: &Json) -> Result<&Json, String> {
        let html = only_child(root, &["children"])?;
        let body = only_child(html, &["children"])?;
        child_at(body, &["children"], 0)
    }

    #[test]
    fn dom_get_document_reports_the_attached_runtime_document() -> Result<(), String> {
        let mut session = session()?;
        session.attach_document(Box::new(fake_document(
            10,
            vec![
                document_node(10, &[11]),
                element_node(11, "html", &[], &[12]),
                element_node(12, "body", &[("id", "live")], &[13]),
                element_node(13, "p", &[("class", "copy"), ("data-live", "yes")], &[14]),
                text_node(14, "Live"),
            ],
        )));
        let response = parsed(&session.cdp(r#"{"id":21,"method":"DOM.getDocument"}"#))?;
        let root = response
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;

        assert_eq!(number_at(root, &["nodeId"])?, "10");
        assert_eq!(number_at(root, &["backendNodeId"])?, "10");
        assert_eq!(number_at(root, &["nodeType"])?, "9");
        assert_eq!(string_at(root, &["nodeName"])?, "#document");
        assert_eq!(string_at(root, &["localName"])?, "");
        assert_eq!(string_at(root, &["nodeValue"])?, "");
        assert_eq!(number_at(root, &["childNodeCount"])?, "1");
        assert!(root.field("attributes").is_none());

        let html = only_child(root, &["children"])?;
        assert_eq!(number_at(html, &["nodeId"])?, "11");
        assert_eq!(string_at(html, &["nodeName"])?, "HTML");
        assert_eq!(string_at(html, &["localName"])?, "html");
        assert_eq!(array_at(html, &["attributes"])?, []);

        let body = only_child(html, &["children"])?;
        assert_eq!(number_at(body, &["nodeId"])?, "12");
        assert_eq!(
            array_at(body, &["attributes"])?,
            [
                Json::String("id".to_owned()),
                Json::String("live".to_owned()),
            ]
        );

        let paragraph = only_child(body, &["children"])?;
        assert_eq!(number_at(paragraph, &["nodeId"])?, "13");
        assert_eq!(
            array_at(paragraph, &["attributes"])?,
            [
                Json::String("class".to_owned()),
                Json::String("copy".to_owned()),
                Json::String("data-live".to_owned()),
                Json::String("yes".to_owned()),
            ]
        );

        let text = only_child(paragraph, &["children"])?;
        assert_eq!(number_at(text, &["nodeId"])?, "14");
        assert_eq!(number_at(text, &["nodeType"])?, "3");
        assert_eq!(string_at(text, &["nodeName"])?, "#text");
        assert_eq!(string_at(text, &["localName"])?, "");
        assert_eq!(string_at(text, &["nodeValue"])?, "Live");
        assert_eq!(number_at(text, &["childNodeCount"])?, "0");
        assert_eq!(array_at(text, &["children"])?, []);
        assert!(text.field("attributes").is_none());

        assert!(!contains_string(root, "BUTTON"), "snapshot node leaked");
        assert!(!contains_string(root, "Go"), "snapshot text leaked");
        Ok(())
    }

    #[test]
    fn dom_get_document_keeps_an_empty_runtime_document_empty() -> Result<(), String> {
        let mut session = session()?;
        session.attach_document(Box::new(fake_document(1, vec![document_node(1, &[])])));
        let response = parsed(&session.cdp(r#"{"id":22,"method":"DOM.getDocument"}"#))?;
        let root = response
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        assert_eq!(number_at(root, &["nodeId"])?, "1");
        assert_eq!(number_at(root, &["nodeType"])?, "9");
        assert_eq!(number_at(root, &["childNodeCount"])?, "0");
        assert_eq!(array_at(root, &["children"])?, []);
        assert!(!contains_string(root, "BUTTON"), "snapshot node leaked");
        Ok(())
    }

    #[test]
    fn dom_get_document_reports_a_broken_bridge_as_a_server_error() -> Result<(), String> {
        let mut session = session()?;
        session.attach_document(Box::new(fake_document(1, vec![document_node(1, &[99])])));
        let response = parsed(&session.cdp(r#"{"id":23,"method":"DOM.getDocument"}"#))?;
        assert!(response.field("result").is_none());
        assert_eq!(number_at(&response, &["error", "code"])?, "-32000");
        let message = string_at(&response, &["error", "message"])?;
        assert!(message.contains("99"), "{message}");
        Ok(())
    }

    #[test]
    fn dom_query_selectors_delegate_to_the_bridge() -> Result<(), String> {
        let mut session = attached()?;

        let found = parsed(&session.cdp(
            r##"{"id":31,"method":"DOM.querySelector","params":{"nodeId":10,"selector":"#live"}}"##,
        ))?;
        assert_eq!(number_at(&found, &["result", "nodeId"])?, "13");

        // Spec: WHATWG DOM §4.2.6 — the scope's descendants only.
        let scoped = parsed(&session.cdp(
            r##"{"id":32,"method":"DOM.querySelector","params":{"nodeId":15,"selector":"#live"}}"##,
        ))?;
        assert_eq!(number_at(&scoped, &["result", "nodeId"])?, "0");

        let compound = parsed(
            &session.cdp(
                r#"{"id":33,"method":"DOM.querySelector","params":{"nodeId":15,"selector":"span.badge"}}"#,
            ),
        )?;
        assert_eq!(number_at(&compound, &["result", "nodeId"])?, "16");

        let all = parsed(&session.cdp(
            r#"{"id":34,"method":"DOM.querySelectorAll","params":{"nodeId":12,"selector":"p"}}"#,
        ))?;
        assert_eq!(
            array_at(&all, &["result", "nodeIds"])?,
            [Json::Number("13".to_owned()), Json::Number("18".to_owned())]
        );

        let tagged = parsed(&session.cdp(
            r#"{"id":35,"method":"DOM.querySelectorAll","params":{"nodeId":10,"selector":"*"}}"#,
        ))?;
        let tagged = array_at(&tagged, &["result", "nodeIds"])?;
        assert_eq!(tagged.len(), 7, "{tagged:?}");

        // An invalid selector is a bridge `SyntaxError`, reported as a CDP error.
        let invalid = parsed(&session.cdp(
            r#"{"id":36,"method":"DOM.querySelector","params":{"nodeId":10,"selector":"div > p"}}"#,
        ))?;
        assert_eq!(number_at(&invalid, &["error", "code"])?, "-32000");
        let message = string_at(&invalid, &["error", "message"])?;
        assert!(message.contains("DOM.querySelector"), "{message}");
        assert!(message.contains("unsupported"), "{message}");

        let unknown = parsed(&session.cdp(
            r#"{"id":37,"method":"DOM.querySelectorAll","params":{"nodeId":99,"selector":"p"}}"#,
        ))?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");
        let message = string_at(&unknown, &["error", "message"])?;
        assert!(message.contains("99"), "{message}");
        Ok(())
    }

    #[test]
    fn dom_query_selectors_require_params_and_a_document() -> Result<(), String> {
        let mut detached = session()?;
        let no_document = parsed(&detached.cdp(
            r#"{"id":41,"method":"DOM.querySelector","params":{"nodeId":10,"selector":"p"}}"#,
        ))?;
        assert_eq!(number_at(&no_document, &["error", "code"])?, "-32000");
        assert_eq!(
            string_at(&no_document, &["error", "message"])?,
            "no runtime document attached"
        );

        let mut session = attached()?;
        let no_selector = parsed(
            &session.cdp(r#"{"id":42,"method":"DOM.querySelectorAll","params":{"nodeId":10}}"#),
        )?;
        assert_eq!(number_at(&no_selector, &["error", "code"])?, "-32602");
        assert_eq!(
            string_at(&no_selector, &["error", "message"])?,
            "DOM.querySelectorAll requires params.selector"
        );

        let no_node = parsed(
            &session.cdp(r#"{"id":43,"method":"DOM.querySelector","params":{"selector":"p"}}"#),
        )?;
        assert_eq!(number_at(&no_node, &["error", "code"])?, "-32602");
        assert_eq!(
            string_at(&no_node, &["error", "message"])?,
            "DOM.querySelector requires params.nodeId"
        );
        Ok(())
    }

    #[test]
    fn dom_get_outer_html_reports_the_bridge_serialization() -> Result<(), String> {
        let mut session = attached()?;

        let element = parsed(
            &session.cdp(r#"{"id":51,"method":"DOM.getOuterHTML","params":{"nodeId":13}}"#),
        )?;
        assert_eq!(
            string_at(&element, &["result", "outerHTML"])?,
            r#"<p id="live" class="copy intro">Live</p>"#
        );

        // Spec: CDP accepts `backendNodeId` where `nodeId` is accepted; both map
        // to the same bridge handle.
        let backend = parsed(
            &session.cdp(r#"{"id":52,"method":"DOM.getOuterHTML","params":{"backendNodeId":15}}"#),
        )?;
        assert_eq!(
            string_at(&backend, &["result", "outerHTML"])?,
            r#"<div class="item"><span class="badge">Badge</span></div>"#
        );

        let text = parsed(
            &session.cdp(r#"{"id":53,"method":"DOM.getOuterHTML","params":{"nodeId":14}}"#),
        )?;
        assert_eq!(string_at(&text, &["result", "outerHTML"])?, "Live");

        let escaped = parsed(
            &session.cdp(r#"{"id":54,"method":"DOM.getOuterHTML","params":{"nodeId":19}}"#),
        )?;
        assert_eq!(
            string_at(&escaped, &["result", "outerHTML"])?,
            "<em>1 &lt; 2 &amp; 3</em>"
        );

        let unknown = parsed(
            &session.cdp(r#"{"id":55,"method":"DOM.getOuterHTML","params":{"nodeId":99}}"#),
        )?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");

        let missing = parsed(&session.cdp(r#"{"id":56,"method":"DOM.getOuterHTML","params":{}}"#))?;
        assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");
        Ok(())
    }

    #[test]
    fn dom_set_attribute_value_mutates_the_tree() -> Result<(), String> {
        let mut session = attached()?;

        let set = parsed(
            &session.cdp(
                r#"{"id":61,"method":"DOM.setAttributeValue","params":{"nodeId":13,"name":"data-live","value":"yes"}}"#,
            ),
        )?;
        assert_eq!(set.field("result"), Some(&Json::Object(Vec::new())));

        let document = parsed(&session.cdp(r#"{"id":62,"method":"DOM.getDocument"}"#))?;
        let root = document
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        let paragraph = live_paragraph(root)?;
        assert_eq!(
            array_at(paragraph, &["attributes"])?,
            [
                Json::String("id".to_owned()),
                Json::String("live".to_owned()),
                Json::String("class".to_owned()),
                Json::String("copy intro".to_owned()),
                Json::String("data-live".to_owned()),
                Json::String("yes".to_owned()),
            ]
        );

        // An existing attribute keeps its position and only its value changes.
        let replaced = parsed(
            &session.cdp(
                r#"{"id":63,"method":"DOM.setAttributeValue","params":{"nodeId":13,"name":"class","value":"hero"}}"#,
            ),
        )?;
        assert!(replaced.field("error").is_none(), "{replaced:?}");
        let document = parsed(&session.cdp(r#"{"id":64,"method":"DOM.getDocument"}"#))?;
        let root = document
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        let paragraph = live_paragraph(root)?;
        assert_eq!(
            array_at(paragraph, &["attributes"])?,
            [
                Json::String("id".to_owned()),
                Json::String("live".to_owned()),
                Json::String("class".to_owned()),
                Json::String("hero".to_owned()),
                Json::String("data-live".to_owned()),
                Json::String("yes".to_owned()),
            ]
        );

        let text = parsed(
            &session.cdp(
                r#"{"id":65,"method":"DOM.setAttributeValue","params":{"nodeId":14,"name":"id","value":"x"}}"#,
            ),
        )?;
        assert_eq!(number_at(&text, &["error", "code"])?, "-32000");

        let no_value = parsed(&session.cdp(
            r#"{"id":66,"method":"DOM.setAttributeValue","params":{"nodeId":13,"name":"id"}}"#,
        ))?;
        assert_eq!(number_at(&no_value, &["error", "code"])?, "-32602");
        assert_eq!(
            string_at(&no_value, &["error", "message"])?,
            "DOM.setAttributeValue requires params.value"
        );
        Ok(())
    }

    #[test]
    fn dom_remove_node_detaches_the_subtree() -> Result<(), String> {
        let mut session = attached()?;

        let before = parsed(&session.cdp(r#"{"id":71,"method":"DOM.getDocument"}"#))?;
        assert!(contains_string(&before, "tail"));

        let removed =
            parsed(&session.cdp(r#"{"id":72,"method":"DOM.removeNode","params":{"nodeId":18}}"#))?;
        assert_eq!(removed.field("result"), Some(&Json::Object(Vec::new())));

        let after = parsed(&session.cdp(r#"{"id":73,"method":"DOM.getDocument"}"#))?;
        let root = after
            .field("result")
            .and_then(|result| result.field("root"))
            .ok_or("missing document root")?;
        assert!(!contains_string(root, "tail"));
        let body = only_child(only_child(root, &["children"])?, &["children"])?;
        assert_eq!(number_at(body, &["childNodeCount"])?, "3");

        // A detached node has no parent, so a second removal fails.
        let twice =
            parsed(&session.cdp(r#"{"id":74,"method":"DOM.removeNode","params":{"nodeId":18}}"#))?;
        assert_eq!(number_at(&twice, &["error", "code"])?, "-32000");
        let message = string_at(&twice, &["error", "message"])?;
        assert!(message.contains("no parent"), "{message}");

        // The document is not removable.
        let document =
            parsed(&session.cdp(r#"{"id":75,"method":"DOM.removeNode","params":{"nodeId":10}}"#))?;
        assert_eq!(number_at(&document, &["error", "code"])?, "-32000");

        let unknown =
            parsed(&session.cdp(r#"{"id":76,"method":"DOM.removeNode","params":{"nodeId":99}}"#))?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");
        Ok(())
    }

    #[test]
    fn dom_request_child_nodes_emits_set_child_nodes() -> Result<(), String> {
        let mut session = attached()?;

        let requested = parsed(
            &session.cdp(r#"{"id":81,"method":"DOM.requestChildNodes","params":{"nodeId":12}}"#),
        )?;
        assert_eq!(requested.field("result"), Some(&Json::Object(Vec::new())));

        let events = session.take_events();
        assert_eq!(events.len(), 1);
        let event = parsed(&events[0])?;
        assert_eq!(string_at(&event, &["method"])?, "DOM.setChildNodes");
        assert_eq!(number_at(&event, &["params", "parentId"])?, "12");
        let nodes = array_at(&event, &["params", "nodes"])?;
        assert_eq!(
            nodes
                .iter()
                .map(|node| number_at(node, &["nodeId"]))
                .collect::<Result<Vec<String>, String>>()?,
            ["13", "15", "19", "18"]
        );
        assert_eq!(number_at(&nodes[0], &["childNodeCount"])?, "1");
        assert_eq!(number_at(&nodes[3], &["childNodeCount"])?, "0");
        assert!(nodes[0].field("children").is_none());
        assert_eq!(
            array_at(&nodes[0], &["attributes"])?,
            [
                Json::String("id".to_owned()),
                Json::String("live".to_owned()),
                Json::String("class".to_owned()),
                Json::String("copy intro".to_owned()),
            ]
        );

        // Events drain: nothing is reported twice.
        assert_eq!(session.take_events().len(), 0);

        // Spec: CDP `depth` counts levels below the requested node, `-1` is all.
        let shallow = parsed(&session.cdp(
            r#"{"id":82,"method":"DOM.requestChildNodes","params":{"nodeId":12,"depth":2}}"#,
        ))?;
        assert!(shallow.field("error").is_none(), "{shallow:?}");
        let event = parsed(&session.take_events()[0])?;
        let nodes = array_at(&event, &["params", "nodes"])?;
        assert_eq!(
            nodes
                .iter()
                .map(|node| number_at(node, &["nodeId"]))
                .collect::<Result<Vec<String>, String>>()?,
            ["13", "14", "15", "16", "19", "20", "18"]
        );

        let deep = parsed(
            &session.cdp(
                r#"{"id":83,"method":"DOM.requestChildNodes","params":{"nodeId":15,"depth":-1,"pierce":false}}"#,
            ),
        )?;
        assert!(deep.field("error").is_none(), "{deep:?}");
        let event = parsed(&session.take_events()[0])?;
        let nodes = array_at(&event, &["params", "nodes"])?;
        assert_eq!(
            nodes
                .iter()
                .map(|node| number_at(node, &["nodeId"]))
                .collect::<Result<Vec<String>, String>>()?,
            ["16", "17"]
        );

        let zero = parsed(&session.cdp(
            r#"{"id":84,"method":"DOM.requestChildNodes","params":{"nodeId":12,"depth":0}}"#,
        ))?;
        assert_eq!(number_at(&zero, &["error", "code"])?, "-32602");

        let negative = parsed(&session.cdp(
            r#"{"id":85,"method":"DOM.requestChildNodes","params":{"nodeId":12,"depth":-2}}"#,
        ))?;
        assert_eq!(number_at(&negative, &["error", "code"])?, "-32602");

        let unknown = parsed(
            &session.cdp(r#"{"id":86,"method":"DOM.requestChildNodes","params":{"nodeId":99}}"#),
        )?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32000");
        assert_eq!(session.take_events().len(), 0);
        Ok(())
    }

    #[test]
    fn noop_commands_return_explicit_errors() -> Result<(), String> {
        let mut session = session()?;
        let cdp_noops = [
            r#"{"id":1,"method":"Browser.setWindowBounds","params":{"windowId":1,"bounds":{"width":800}}}"#,
            r#"{"id":2,"method":"Browser.close"}"#,
            r#"{"id":3,"method":"Target.detachFromTarget","params":{"sessionId":"s1"}}"#,
            r#"{"id":4,"method":"Target.activateTarget","params":{"targetId":"t1"}}"#,
            r#"{"id":5,"method":"Target.sendMessageToTarget","params":{"targetId":"t1","message":"{}"}}"#,
            r#"{"id":6,"method":"Page.setLifecycleEventsEnabled","params":{"enabled":true}}"#,
            r#"{"id":7,"method":"Page.setBypassCSP","params":{"enabled":true}}"#,
            r#"{"id":8,"method":"Page.bringToFront"}"#,
            r#"{"id":9,"method":"Page.handleJavaScriptDialog","params":{"accept":true}}"#,
            r#"{"id":10,"method":"Page.stopLoading"}"#,
            r#"{"id":11,"method":"Page.startScreencast"}"#,
            r#"{"id":12,"method":"Page.stopScreencast"}"#,
            r#"{"id":13,"method":"Page.setDownloadBehavior","params":{"behavior":"deny"}}"#,
            r#"{"id":14,"method":"Page.setDocumentContent","params":{"frameId":"f1","html":"<p>x</p>"}}"#,
            r#"{"id":15,"method":"Page.captureScreenshot"}"#,
            r#"{"id":16,"method":"Page.createIsolatedWorld","params":{"frameId":"f1"}}"#,
            r#"{"id":17,"method":"Runtime.releaseObject","params":{"objectId":"o1"}}"#,
            r#"{"id":18,"method":"Runtime.releaseObjectGroup","params":{"objectGroup":"g1"}}"#,
            r#"{"id":19,"method":"Runtime.discardConsoleEntries"}"#,
            r#"{"id":20,"method":"Runtime.setCustomObjectFormatterEnabled","params":{"enabled":true}}"#,
            r#"{"id":21,"method":"Runtime.runIfWaitingForDebugger"}"#,
            r#"{"id":22,"method":"Runtime.terminateExecution"}"#,
            r#"{"id":23,"method":"Runtime.addBinding","params":{"name":"b"}}"#,
            r#"{"id":24,"method":"Runtime.removeBinding","params":{"name":"b"}}"#,
            r#"{"id":25,"method":"DOM.hideHighlight"}"#,
            r#"{"id":26,"method":"DOM.showHighlight"}"#,
            r#"{"id":27,"method":"Network.setCacheDisabled","params":{"cacheDisabled":true}}"#,
            r#"{"id":28,"method":"Network.setBypassServiceWorker","params":{"bypass":true}}"#,
            r#"{"id":29,"method":"Network.setBlockedURLs","params":{"urls":[]}}"#,
            r#"{"id":30,"method":"Network.setExtraHTTPHeaders","params":{"headers":{}}}"#,
            r#"{"id":31,"method":"Network.setUserAgentOverride","params":{"userAgent":"x"}}"#,
            r#"{"id":32,"method":"Network.emulateNetworkConditions","params":{"offline":false}}"#,
            r#"{"id":33,"method":"Network.setCookie","params":{"name":"a","value":"b"}}"#,
            r#"{"id":34,"method":"Network.deleteCookie","params":{"name":"a"}}"#,
            r#"{"id":35,"method":"Network.clearBrowserCache"}"#,
            r#"{"id":36,"method":"Network.clearBrowserCookies"}"#,
            r#"{"id":37,"method":"Network.getCookies","params":{"urls":["https://example.test"]}}"#,
            r#"{"id":38,"method":"Network.getAllCookies"}"#,
            r#"{"id":39,"method":"Network.setRequestInterception","params":{"patterns":[]}}"#,
            r#"{"id":40,"method":"Network.setAttachDebugStack","params":{"enabled":true}}"#,
            r#"{"id":41,"method":"Network.getRequestPostData","params":{"requestId":"r1"}}"#,
            r#"{"id":42,"method":"Fetch.enable"}"#,
            r#"{"id":43,"method":"Fetch.disable"}"#,
            r#"{"id":44,"method":"Fetch.continueRequest","params":{"requestId":"r1"}}"#,
            r#"{"id":45,"method":"Fetch.continueWithAuth","params":{"requestId":"r1"}}"#,
            r#"{"id":46,"method":"Fetch.continueResponse","params":{"requestId":"r1"}}"#,
            r#"{"id":47,"method":"Fetch.fulfillRequest","params":{"requestId":"r1"}}"#,
            r#"{"id":48,"method":"Fetch.failRequest","params":{"requestId":"r1"}}"#,
            r#"{"id":49,"method":"Emulation.setDeviceMetricsOverride","params":{"width":800,"height":600}}"#,
            r#"{"id":50,"method":"Emulation.setEmulatedMedia","params":{"media":"print"}}"#,
            r#"{"id":51,"method":"Emulation.setUserAgentOverride","params":{"userAgent":"x"}}"#,
            r#"{"id":52,"method":"Emulation.setCPUThrottlingRate","params":{"rate":4}}"#,
            r#"{"id":53,"method":"Input.dispatchMouseEvent","params":{"type":"mousePressed","x":4,"y":5,"button":"left"}}"#,
            r#"{"id":54,"method":"Input.dispatchKeyEvent","params":{"type":"keyDown","key":"Enter"}}"#,
            r#"{"id":55,"method":"Input.insertText","params":{"text":"hello"}}"#,
            r#"{"id":56,"method":"Input.dispatchTouchEvent","params":{"type":"touchStart","touchPoints":[]}}"#,
            r#"{"id":57,"method":"Input.synthesizeScrollGesture","params":{"x":1,"y":2}}"#,
            r#"{"id":58,"method":"Input.setIgnoreInputEvents","params":{"ignore":true}}"#,
            r#"{"id":59,"method":"Input.dispatchDragEvent","params":{"type":"dragEnter"}}"#,
            r#"{"id":60,"method":"Debugger.setBreakpoint","params":{}}"#,
            r#"{"id":61,"method":"Debugger.setBreakpointByUrl","params":{}}"#,
            r#"{"id":62,"method":"Debugger.removeBreakpoint","params":{"breakpointId":"bp-1"}}"#,
            r#"{"id":63,"method":"Debugger.getScriptSource","params":{"scriptId":"s1"}}"#,
            r#"{"id":64,"method":"Debugger.getPossibleBreakpoints","params":{}}"#,
            r#"{"id":65,"method":"Debugger.setScriptSource","params":{}}"#,
            r#"{"id":66,"method":"Debugger.setBreakpointsActive","params":{"active":false}}"#,
            r#"{"id":67,"method":"Debugger.setSkipAllPauses","params":{"skip":true}}"#,
            r#"{"id":68,"method":"Debugger.setPauseOnExceptions","params":{"state":"all"}}"#,
            r#"{"id":69,"method":"Debugger.setBlackboxPatterns","params":{"patterns":[]}}"#,
            r#"{"id":70,"method":"Debugger.setAsyncCallStackDepth","params":{"maxDepth":8}}"#,
            r#"{"id":71,"method":"Debugger.continueToLocation","params":{}}"#,
            r#"{"id":72,"method":"Debugger.restartFrame","params":{}}"#,
            r#"{"id":73,"method":"Performance.enable"}"#,
            r#"{"id":74,"method":"Performance.disable"}"#,
            r#"{"id":75,"method":"Performance.setTimeDomain","params":{"timeDomain":"threadTicks"}}"#,
            r#"{"id":76,"method":"Performance.getMetrics"}"#,
            r#"{"id":77,"method":"Log.enable"}"#,
            r#"{"id":78,"method":"Log.disable"}"#,
            r#"{"id":79,"method":"Log.clear"}"#,
            r#"{"id":80,"method":"Log.startViolationsReport","params":{"config":[]}}"#,
            r#"{"id":81,"method":"Security.enable"}"#,
            r#"{"id":82,"method":"Security.disable"}"#,
            r#"{"id":83,"method":"Security.setIgnoreCertificateErrors","params":{"ignore":true}}"#,
            r#"{"id":84,"method":"Tracing.start"}"#,
            r#"{"id":85,"method":"Tracing.end"}"#,
            r#"{"id":86,"method":"Tracing.getCategories"}"#,
            r#"{"id":87,"method":"Tracing.requestMemoryDump"}"#,
            r#"{"id":88,"method":"HeapProfiler.enable"}"#,
            r#"{"id":89,"method":"HeapProfiler.disable"}"#,
            r#"{"id":90,"method":"HeapProfiler.collectGarbage"}"#,
            r#"{"id":91,"method":"HeapProfiler.startTrackingHeapObjects"}"#,
            r#"{"id":92,"method":"HeapProfiler.stopTrackingHeapObjects"}"#,
            r#"{"id":93,"method":"ServiceWorker.enable"}"#,
            r#"{"id":94,"method":"ServiceWorker.disable"}"#,
            r#"{"id":95,"method":"ServiceWorker.skipWaiting"}"#,
            r#"{"id":96,"method":"ServiceWorker.stopAllWorkers"}"#,
            r#"{"id":97,"method":"Overlay.enable"}"#,
            r#"{"id":98,"method":"Overlay.disable"}"#,
            r#"{"id":99,"method":"Overlay.hideHighlight"}"#,
            r#"{"id":100,"method":"Inspector.enable"}"#,
            r#"{"id":101,"method":"Inspector.disable"}"#,
            r#"{"id":102,"method":"Storage.getUsageAndQuota","params":{"origin":"https://example.test"}}"#,
            r#"{"id":103,"method":"Storage.clearDataForOrigin","params":{"origin":"https://example.test"}}"#,
        ];
        for req in cdp_noops {
            let resp = parsed(&session.cdp(req))?;
            assert!(
                resp.field("error").is_some(),
                "expected explicit error for no-op CDP command {req}, got {resp:?}"
            );
        }

        let bidi_noops = [
            r#"{"id":1,"method":"browsingContext.captureScreenshot","params":{"context":"aux-context-1"}}"#,
            r#"{"id":2,"method":"browsingContext.setBypassCSP","params":{"context":"aux-context-1"}}"#,
            r#"{"id":3,"method":"browsingContext.handleUserPrompt","params":{"context":"aux-context-1"}}"#,
            r#"{"id":4,"method":"input.performActions","params":{"context":"aux-context-1","actions":[]}}"#,
            r#"{"id":5,"method":"input.releaseActions","params":{"context":"aux-context-1"}}"#,
            r#"{"id":6,"method":"input.setFiles","params":{"context":"aux-context-1","files":[]}}"#,
            r#"{"id":7,"method":"script.disown","params":{"handles":[]}}"#,
            r#"{"id":8,"method":"script.removePreloadScript","params":{"script":"preload-1"}}"#,
            r#"{"id":9,"method":"script.getPreloadScripts","params":{}}"#,
            r#"{"id":10,"method":"network.addIntercept","params":{"phases":["beforeRequestSent"]}}"#,
            r#"{"id":11,"method":"network.removeIntercept","params":{"intercept":"i1"}}"#,
            r#"{"id":12,"method":"network.continueRequest","params":{"request":"r1"}}"#,
            r#"{"id":13,"method":"network.continueResponse","params":{"request":"r1"}}"#,
            r#"{"id":14,"method":"network.failRequest","params":{"request":"r1"}}"#,
            r#"{"id":15,"method":"network.provideResponse","params":{"request":"r1"}}"#,
            r#"{"id":16,"method":"network.setCacheBehavior","params":{"cacheBehavior":"bypass"}}"#,
            r#"{"id":17,"method":"storage.getCookies","params":{}}"#,
            r#"{"id":18,"method":"storage.setCookie","params":{}}"#,
            r#"{"id":19,"method":"storage.deleteCookies","params":{}}"#,
            r#"{"id":20,"method":"browser.close","params":{}}"#,
        ];
        for req in bidi_noops {
            let resp = parsed(&session.bidi(req))?;
            assert_eq!(
                string_at(&resp, &["type"])?,
                "error",
                "expected explicit error for no-op BiDi command {req}, got {resp:?}"
            );
        }
        Ok(())
    }
}
