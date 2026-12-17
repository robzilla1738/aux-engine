#![forbid(unsafe_code)]

//! CDP and `WebDriver` `BiDi` session over an explicit snapshot and `ae-js-vm`.
//!
//! Spec: Aux Engine SPEC §20. The session answers `Browser.getVersion`,
//! `Runtime.evaluate`, `DOM.getDocument`, `DOM.querySelector`,
//! `DOM.querySelectorAll`, `DOM.getOuterHTML`, `DOM.setAttributeValue`,
//! `DOM.removeNode`, `DOM.requestChildNodes`, and `BiDi` `script.evaluate`.
//! Unknown methods return a protocol error instead of panicking.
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
//! `WebDriver` Classic, Perfetto, and the rest of CDP are absent.

mod json;

use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::{Snapshot, SnapshotNode};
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
/// Initial live-cell threshold before triggering opportunistic major GC between scripts.
const MAJOR_GC_INITIAL_CELLS: usize = 16_384;

/// One devtools session. `JavaScript` state survives across evaluations.
pub struct Session {
    snapshot: Snapshot,
    realm: Realm,
    document: Option<Box<dyn DocumentBridge>>,
    events: Vec<Json>,
    next_major_gc_cells: usize,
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

impl fmt::Debug for Session {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Session")
            .field("snapshot", &self.snapshot)
            .field("realm", &self.realm)
            .field("document_attached", &self.document.is_some())
            .field("events", &self.events.len())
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
        let realm = Realm::with_config(config).map_err(SessionError::Realm)?;
        Ok(Self {
            snapshot,
            realm,
            document: None,
            events: Vec::new(),
            next_major_gc_cells: MAJOR_GC_INITIAL_CELLS,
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
            .drain(..)
            .map(|event| json::stringify(&event))
            .collect()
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
        self.realm.eval(source).map_err(SessionError::Realm)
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

    /// Installs a closure-backed `FetchHost` on this session's realm.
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
        self.install_fetch_host(Box::new(ClosureFetchHost(handler)));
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
            "Runtime.evaluate" => self.cdp_evaluate(&request, id),
            "DOM.getDocument" => match self.document_root() {
                Ok(root) => rpc_ok(id, Json::object([("root", root)])),
                Err(error) => rpc_error(id, SERVER_ERROR, &error.to_string()),
            },
            "DOM.querySelector" => self.cdp_query_selector(&request, id),
            "DOM.querySelectorAll" => self.cdp_query_selector_all(&request, id),
            "DOM.getOuterHTML" => self.cdp_outer_html(&request, id),
            "DOM.setAttributeValue" => self.cdp_set_attribute_value(&request, id),
            "DOM.removeNode" => self.cdp_remove_node(&request, id),
            "DOM.requestChildNodes" => self.cdp_request_child_nodes(&request, id),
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
        if method != "script.evaluate" {
            return bidi_error(id, "unknown command", "method not found");
        }
        let Some(expression) = expression(&request) else {
            return bidi_error(
                id,
                "invalid argument",
                "script.evaluate requires params.expression",
            );
        };
        match self.evaluate(expression) {
            Ok(value) => bidi_ok(id, bidi_remote(&value)),
            Err(text) => bidi_ok(
                id,
                Json::object([
                    ("type", Json::string("exception")),
                    (
                        "exceptionDetails",
                        Json::object([("text", Json::string(&text))]),
                    ),
                ]),
            ),
        }
    }

    fn evaluate(&mut self, expression: &str) -> Result<ScriptValue, String> {
        match self.realm.eval(expression) {
            Ok(outcome) => Ok(script_value(&outcome)),
            Err(error) => Err(error.to_string()),
        }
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
                self.events.push(child_nodes_event(handle, nodes));
                rpc_ok(id, Json::Object(Vec::new()))
            }
            Err(error) => dom_error(id, METHOD, &error),
        }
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

        let unknown =
            parsed(&session.cdp(
                r#"{"id":6,"method":"Page.navigate","params":{"url":"https://example.test"}}"#,
            ))?;
        assert_eq!(number_at(&unknown, &["error", "code"])?, "-32601");

        let broken = parsed(&session.cdp("{"))?;
        assert_eq!(number_at(&broken, &["error", "code"])?, "-32700");

        let missing = parsed(&session.cdp(r#"{"id":10,"method":"Runtime.evaluate","params":{}}"#))?;
        assert_eq!(number_at(&missing, &["error", "code"])?, "-32602");

        let bidi_unknown =
            parsed(&session.bidi(r#"{"id":7,"method":"browsingContext.navigate","params":{}}"#))?;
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
}
