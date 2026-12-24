//! Classic script preparation for one parsed document.
//!
//! Spec: WHATWG HTML §4.12.1 (prepare the script element), §4.12.2 (create a
//! classic script), §8.1.7.3 (load ordering), and the JavaScript MIME type list.
//!
//! # Execution points
//!
//! A script element becomes executable in one of three ways:
//!
//! - A streaming parser calls [`WindowProxy::run_classic_script_element_with`]
//!   at the element's end tag. This is the parser-inserted, parser-blocking
//!   case.
//! - The post-parse walk ([`WindowProxy::run_classic_scripts_with`]) runs every
//!   remaining classic script in tree order. In the batch HTML path all
//!   parser-inserted scripts execute here, because parsing completes before
//!   the walk; in the streaming XHTML path it is where `defer` scripts and
//!   scripts the parser could not prepare execute.
//! - A script element that a script connects through the host DOM is queued by
//!   `ae-runtime`'s host (`appendChild`, `insertBefore`, `replaceChild`) and
//!   prepared at the window's next safe point: after the mutating evaluation,
//!   after a timer or animation-frame callback, or explicitly through
//!   [`WindowProxy::run_pending_scripts_with`]. The realm cannot re-enter
//!   itself from a mutation callback, so the actual evaluation is deferred to
//!   that boundary rather than running inside `appendChild`.
//!
//! Every evaluated element is marked in the realm's "already started" set, so
//! it never executes twice, even after it is moved through the tree.
//!
//! # Attributes
//!
//! - `defer` on an external parser-inserted script postpones it to the
//!   post-parse walk, which runs the deferred scripts in document order. An
//!   inline `defer` script runs immediately: the attribute has no effect
//!   without an external source. `async` takes precedence when both attributes
//!   are present. A dynamically inserted script is always prepared "as soon as
//!   possible", so `defer` does not move it to the post-parse walk.
//! - `async` runs the script as soon as its source is available. The loaders
//!   this runtime exposes are synchronous (a file or an in-memory callback),
//!   so async scripts execute in registration order: the order the ready
//!   queue received them. There is no out-of-order ready queue yet.
//! - `type="module"` and non-JavaScript MIME types are skipped and counted in
//!   [`ClassicScriptReport::skipped`]. A module is never run as a classic
//!   script.
//!
//! This runtime has no `DOMContentLoaded` dispatch: the post-parse walk is that
//! boundary, and it completes before the caller's `load` phase.
//!
//! # `document.currentScript`
//!
//! While a classic script evaluates, its element is the top of a stack the
//! realm exposes through an accessor installed on `document`. Evaluation of
//! both parser-inserted and dynamic scripts pushes and pops that stack, so
//! `document.currentScript` is the executing element during evaluation and
//! `null` afterwards. The accessor is installed once per document and the
//! stack is keyed to the realm's global object.
//!
//! # Events
//!
//! A successful load and execution fires `load` on the script element; a
//! source that cannot be read fires `error` and records a report error. The
//! realm's host event API exposes only `load`, so the failure path invokes the
//! `onerror` property handler and then dispatches to `addEventListener('error',
//! ...)` listeners with the realm's own `dispatchEvent`.
//!
//! # Stated gaps
//!
//! - Module graphs (`import`/`export`) are not implemented; module scripts are
//!   counted as skipped.
//! - The offline loader is synchronous, so there is no asynchronous ready
//!   queue and no out-of-order `async` completion.
//! - `document.write` from a classic script is not implemented.
//! - A script connected inside a shadow root is not resolved to a wrapper for
//!   `document.currentScript` or the `error` event, because the document-level
//!   `script` collection does not cross shadow boundaries.
//! - Inline script text changed after the element is prepared does not run
//!   again: the "already started" flag is set at preparation time.

use std::fmt;

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};

use crate::{RuntimeError, WindowProxy};

/// Highest number of dynamic-script drain rounds before the chain is reported
/// and stopped. A script that appends another script forever would otherwise
/// keep this synchronous loop alive.
const MAX_DYNAMIC_SCRIPT_ROUNDS: usize = 128;

/// HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// JavaScript MIME type essences, WHATWG HTML "JavaScript MIME type".
const JAVASCRIPT_MIME_TYPES: [&str; 16] = [
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

/// Installs `HTMLScriptElement.prototype` attribute reflections (`src`, `type`,
/// `defer`, `async`, `text`) per WHATWG HTML §4.12.1.
///
/// Idempotent: existing own descriptors on `HTMLScriptElement.prototype` are preserved.
pub const SCRIPT_ELEMENT_REFLECTION: &str = "\
(function () {\
  if (typeof HTMLScriptElement === 'function' && HTMLScriptElement.prototype) {\
    var proto = HTMLScriptElement.prototype;\
    var reflect = function (name) {\
      if (Object.getOwnPropertyDescriptor(proto, name)) { return; }\
      Object.defineProperty(proto, name, {\
        configurable: true,\
        enumerable: true,\
        get: function () {\
          var value = this.getAttribute(name);\
          return value === null ? '' : value;\
        },\
        set: function (value) { this.setAttribute(name, String(value)); }\
      });\
    };\
    var reflectBoolean = function (name) {\
      if (Object.getOwnPropertyDescriptor(proto, name)) { return; }\
      Object.defineProperty(proto, name, {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.hasAttribute(name); },\
        set: function (value) {\
          if (value) { this.setAttribute(name, ''); } else { this.removeAttribute(name); }\
        }\
      });\
    };\
    reflect('src');\
    reflect('type');\
    reflectBoolean('defer');\
    reflectBoolean('async');\
    if (!Object.getOwnPropertyDescriptor(proto, 'text')) {\
      Object.defineProperty(proto, 'text', {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.textContent; },\
        set: function (value) { this.textContent = String(value); }\
      });\
    }\
  }\
  var reflectOn = function (ctor, prop, attr) {\
    if (typeof ctor !== 'function' || !ctor.prototype) { return; }\
    var p = ctor.prototype;\
    if (Object.getOwnPropertyDescriptor(p, prop)) { return; }\
    Object.defineProperty(p, prop, {\
      configurable: true,\
      enumerable: true,\
      get: function () {\
        var value = this.getAttribute(attr);\
        return value === null ? '' : value;\
      },\
      set: function (value) { this.setAttribute(attr, String(value)); }\
    });\
  };\
  if (typeof HTMLMetaElement === 'function') {\
    reflectOn(HTMLMetaElement, 'name', 'name');\
    reflectOn(HTMLMetaElement, 'httpEquiv', 'http-equiv');\
    reflectOn(HTMLMetaElement, 'content', 'content');\
    reflectOn(HTMLMetaElement, 'media', 'media');\
    reflectOn(HTMLMetaElement, 'scheme', 'scheme');\
  }\
  if (typeof HTMLLinkElement === 'function' && HTMLLinkElement.prototype) {\
    if (!Object.getOwnPropertyDescriptor(HTMLLinkElement.prototype, 'type')) {\
      reflectOn(HTMLLinkElement, 'type', 'type');\
    }\
  }\
  if (typeof HTMLMediaElement === 'function' && HTMLMediaElement.prototype) {\
    var mp = HTMLMediaElement.prototype;\
    var reflectBoolOn = function (p, prop, attr) {\
      if (Object.getOwnPropertyDescriptor(p, prop)) { return; }\
      Object.defineProperty(p, prop, {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.hasAttribute(attr); },\
        set: function (v) { if (v) { this.setAttribute(attr, ''); } else { this.removeAttribute(attr); } }\
      });\
    };\
    reflectOn(HTMLMediaElement, 'src', 'src');\
    reflectOn(HTMLMediaElement, 'preload', 'preload');\
    if (!Object.getOwnPropertyDescriptor(mp, 'crossOrigin')) {\
      Object.defineProperty(mp, 'crossOrigin', {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.getAttribute('crossorigin'); },\
        set: function (v) { if (v === null || v === undefined) { this.removeAttribute('crossorigin'); } else { this.setAttribute('crossorigin', String(v)); } }\
      });\
    }\
    reflectBoolOn(mp, 'autoplay', 'autoplay');\
    reflectBoolOn(mp, 'loop', 'loop');\
    reflectBoolOn(mp, 'controls', 'controls');\
    reflectBoolOn(mp, 'defaultMuted', 'muted');\
    if (!Object.getOwnPropertyDescriptor(mp, 'paused')) {\
      Object.defineProperty(mp, 'paused', {\
        configurable: true, enumerable: true,\
        get: function () { return this.__aeMediaPaused === undefined ? true : !!this.__aeMediaPaused; }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'muted')) {\
      Object.defineProperty(mp, 'muted', {\
        configurable: true, enumerable: true,\
        get: function () { return this.__aeMediaMuted === undefined ? this.hasAttribute('muted') : !!this.__aeMediaMuted; },\
        set: function (v) { this.__aeMediaMuted = !!v; }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'currentTime')) {\
      Object.defineProperty(mp, 'currentTime', {\
        configurable: true, enumerable: true,\
        get: function () { return typeof this.__aeMediaTime === 'number' ? this.__aeMediaTime : 0; },\
        set: function (v) { var n = Number(v); if (Number.isFinite(n) && n >= 0) { this.__aeMediaTime = n; } }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'volume')) {\
      Object.defineProperty(mp, 'volume', {\
        configurable: true, enumerable: true,\
        get: function () { return typeof this.__aeMediaVol === 'number' ? this.__aeMediaVol : 1; },\
        set: function (v) { var n = Number(v); if (n >= 0 && n <= 1) { this.__aeMediaVol = n; } }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'playbackRate')) {\
      Object.defineProperty(mp, 'playbackRate', {\
        configurable: true, enumerable: true,\
        get: function () { return typeof this.__aeMediaRate === 'number' ? this.__aeMediaRate : 1; },\
        set: function (v) { var n = Number(v); if (Number.isFinite(n)) { this.__aeMediaRate = n; } }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'readyState')) {\
      Object.defineProperty(mp, 'readyState', { configurable: true, enumerable: true, get: function () { return 0; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'networkState')) {\
      Object.defineProperty(mp, 'networkState', { configurable: true, enumerable: true, get: function () { return 0; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'ended')) {\
      Object.defineProperty(mp, 'ended', { configurable: true, enumerable: true, get: function () { return false; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'duration')) {\
      Object.defineProperty(mp, 'duration', { configurable: true, enumerable: true, get: function () { return NaN; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'currentSrc')) {\
      Object.defineProperty(mp, 'currentSrc', { configurable: true, enumerable: true, get: function () { return this.getAttribute('src') || ''; } });\
    }\
    if (typeof mp.play !== 'function') {\
      mp.play = function () { this.__aeMediaPaused = false; return Promise.resolve(); };\
    }\
    if (typeof mp.pause !== 'function') {\
      mp.pause = function () { this.__aeMediaPaused = true; };\
    }\
    if (typeof mp.load !== 'function') {\
      mp.load = function () { this.__aeMediaPaused = true; };\
    }\
    if (typeof mp.canPlayType !== 'function') {\
      mp.canPlayType = function (type) { return ''; };\
    }\
    if (typeof HTMLVideoElement === 'function' && HTMLVideoElement.prototype) {\
      reflectBoolOn(HTMLVideoElement.prototype, 'playsInline', 'playsinline');\
      reflectOn(HTMLVideoElement, 'poster', 'poster');\
    }\
  }\
})()";

/// Installs the script-element members and the `document.currentScript`
/// accessor this runtime tier's host does not provide.
///
/// The realm owns the `Document` and element wrappers, and this tier has no
/// host API for defining a document member or an IDL attribute. Both are
/// therefore JavaScript descriptors:
///
/// - `HTMLScriptElement.prototype.src`, `.type`, `.defer`, `.async`, and
///   `.text` reflect onto the content attributes, so the common dynamic
///   pattern `script.src = url; head.appendChild(script)` produces a real
///   `src` attribute the preparer can read.
/// - `document.currentScript` is backed by an evaluation stack on the global
///   object.
///
/// The bridge is idempotent and never replaces an existing own descriptor: a
/// realm (or a page) that already defined one of these members keeps it.
pub(crate) const SCRIPT_BRIDGE: &str = "\
(function () {\
  if (typeof HTMLScriptElement === 'function' && HTMLScriptElement.prototype) {\
    var proto = HTMLScriptElement.prototype;\
    var reflect = function (name) {\
      if (Object.getOwnPropertyDescriptor(proto, name)) { return; }\
      Object.defineProperty(proto, name, {\
        configurable: true,\
        enumerable: true,\
        get: function () {\
          var value = this.getAttribute(name);\
          return value === null ? '' : value;\
        },\
        set: function (value) { this.setAttribute(name, String(value)); }\
      });\
    };\
    var reflectBoolean = function (name) {\
      if (Object.getOwnPropertyDescriptor(proto, name)) { return; }\
      Object.defineProperty(proto, name, {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.hasAttribute(name); },\
        set: function (value) {\
          if (value) { this.setAttribute(name, ''); } else { this.removeAttribute(name); }\
        }\
      });\
    };\
    reflect('src');\
    reflect('type');\
    reflectBoolean('defer');\
    reflectBoolean('async');\
    if (!Object.getOwnPropertyDescriptor(proto, 'text')) {\
      Object.defineProperty(proto, 'text', {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.textContent; },\
        set: function (value) { this.textContent = String(value); }\
      });\
    }\
  }\
  var reflectOn = function (ctor, prop, attr) {\
    if (typeof ctor !== 'function' || !ctor.prototype) { return; }\
    var p = ctor.prototype;\
    if (Object.getOwnPropertyDescriptor(p, prop)) { return; }\
    Object.defineProperty(p, prop, {\
      configurable: true,\
      enumerable: true,\
      get: function () {\
        var value = this.getAttribute(attr);\
        return value === null ? '' : value;\
      },\
      set: function (value) { this.setAttribute(attr, String(value)); }\
    });\
  };\
  if (typeof HTMLMetaElement === 'function') {\
    reflectOn(HTMLMetaElement, 'name', 'name');\
    reflectOn(HTMLMetaElement, 'httpEquiv', 'http-equiv');\
    reflectOn(HTMLMetaElement, 'content', 'content');\
    reflectOn(HTMLMetaElement, 'media', 'media');\
    reflectOn(HTMLMetaElement, 'scheme', 'scheme');\
  }\
  if (typeof HTMLLinkElement === 'function' && HTMLLinkElement.prototype) {\
    if (!Object.getOwnPropertyDescriptor(HTMLLinkElement.prototype, 'type')) {\
      reflectOn(HTMLLinkElement, 'type', 'type');\
    }\
  }\
  if (typeof HTMLMediaElement === 'function' && HTMLMediaElement.prototype) {\
    var mp = HTMLMediaElement.prototype;\
    var reflectBoolOn = function (p, prop, attr) {\
      if (Object.getOwnPropertyDescriptor(p, prop)) { return; }\
      Object.defineProperty(p, prop, {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.hasAttribute(attr); },\
        set: function (v) { if (v) { this.setAttribute(attr, ''); } else { this.removeAttribute(attr); } }\
      });\
    };\
    reflectOn(HTMLMediaElement, 'src', 'src');\
    reflectOn(HTMLMediaElement, 'preload', 'preload');\
    if (!Object.getOwnPropertyDescriptor(mp, 'crossOrigin')) {\
      Object.defineProperty(mp, 'crossOrigin', {\
        configurable: true,\
        enumerable: true,\
        get: function () { return this.getAttribute('crossorigin'); },\
        set: function (v) { if (v === null || v === undefined) { this.removeAttribute('crossorigin'); } else { this.setAttribute('crossorigin', String(v)); } }\
      });\
    }\
    reflectBoolOn(mp, 'autoplay', 'autoplay');\
    reflectBoolOn(mp, 'loop', 'loop');\
    reflectBoolOn(mp, 'controls', 'controls');\
    reflectBoolOn(mp, 'defaultMuted', 'muted');\
    if (!Object.getOwnPropertyDescriptor(mp, 'paused')) {\
      Object.defineProperty(mp, 'paused', {\
        configurable: true, enumerable: true,\
        get: function () { return this.__aeMediaPaused === undefined ? true : !!this.__aeMediaPaused; }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'muted')) {\
      Object.defineProperty(mp, 'muted', {\
        configurable: true, enumerable: true,\
        get: function () { return this.__aeMediaMuted === undefined ? this.hasAttribute('muted') : !!this.__aeMediaMuted; },\
        set: function (v) { this.__aeMediaMuted = !!v; }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'currentTime')) {\
      Object.defineProperty(mp, 'currentTime', {\
        configurable: true, enumerable: true,\
        get: function () { return typeof this.__aeMediaTime === 'number' ? this.__aeMediaTime : 0; },\
        set: function (v) { var n = Number(v); if (Number.isFinite(n) && n >= 0) { this.__aeMediaTime = n; } }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'volume')) {\
      Object.defineProperty(mp, 'volume', {\
        configurable: true, enumerable: true,\
        get: function () { return typeof this.__aeMediaVol === 'number' ? this.__aeMediaVol : 1; },\
        set: function (v) { var n = Number(v); if (n >= 0 && n <= 1) { this.__aeMediaVol = n; } }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'playbackRate')) {\
      Object.defineProperty(mp, 'playbackRate', {\
        configurable: true, enumerable: true,\
        get: function () { return typeof this.__aeMediaRate === 'number' ? this.__aeMediaRate : 1; },\
        set: function (v) { var n = Number(v); if (Number.isFinite(n)) { this.__aeMediaRate = n; } }\
      });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'readyState')) {\
      Object.defineProperty(mp, 'readyState', { configurable: true, enumerable: true, get: function () { return 0; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'networkState')) {\
      Object.defineProperty(mp, 'networkState', { configurable: true, enumerable: true, get: function () { return 0; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'ended')) {\
      Object.defineProperty(mp, 'ended', { configurable: true, enumerable: true, get: function () { return false; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'duration')) {\
      Object.defineProperty(mp, 'duration', { configurable: true, enumerable: true, get: function () { return NaN; } });\
    }\
    if (!Object.getOwnPropertyDescriptor(mp, 'currentSrc')) {\
      Object.defineProperty(mp, 'currentSrc', { configurable: true, enumerable: true, get: function () { return this.getAttribute('src') || ''; } });\
    }\
    if (typeof mp.play !== 'function') {\
      mp.play = function () { this.__aeMediaPaused = false; return Promise.resolve(); };\
    }\
    if (typeof mp.pause !== 'function') {\
      mp.pause = function () { this.__aeMediaPaused = true; };\
    }\
    if (typeof mp.load !== 'function') {\
      mp.load = function () { this.__aeMediaPaused = true; };\
    }\
    if (typeof mp.canPlayType !== 'function') {\
      mp.canPlayType = function (type) { return ''; };\
    }\
    if (typeof HTMLVideoElement === 'function' && HTMLVideoElement.prototype) {\
      reflectBoolOn(HTMLVideoElement.prototype, 'playsInline', 'playsinline');\
      reflectOn(HTMLVideoElement, 'poster', 'poster');\
    }\
  }\
})()";

/// Classic scripts evaluated for one document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassicScriptReport {
    /// Scripts whose source was evaluated, including those that threw.
    pub executed: usize,
    /// Script elements not executed because their `type` is not classic
    /// JavaScript (`module`, or another MIME type).
    pub skipped: usize,
    /// Display text of each evaluation that failed, in document order.
    pub errors: Vec<String>,
}

/// What a caller did with one classic `src`.
#[derive(Debug)]
pub enum ClassicScriptLoad {
    /// No fetch was attempted. The script stays inert.
    Inert,
    /// The fetch was attempted and the file was not readable.
    Missing,
    /// The fetched source.
    Source(String),
}

/// What a document's policy lets its script elements and code do.
///
/// Spec: CSP3 §6.7 and §4.4.
pub trait ScriptPolicy: fmt::Debug {
    /// Whether a `<script src>` element may load and run `src`.
    fn allows_external(&self, src: &str, nonce: Option<&str>, parser_inserted: bool) -> bool;
    /// Whether an inline `<script>` with `source` may run.
    fn allows_inline(&self, nonce: Option<&str>, source: &str) -> bool;
    /// What the page may compile from strings.
    fn code_policy(&self) -> ae_js_vm::CodePolicy;
}

/// One classic script element ready for preparation.
struct ClassicItem {
    slot: NodeSlot,
    kind: ClassicKind,
    /// Whether the parser inserted the element, as opposed to a script.
    parser_inserted: bool,
    /// `defer` on an external parser-inserted script; inline scripts clear it.
    deferred: bool,
}

impl ClassicItem {
    /// Whether the script fetches an external source.
    const fn is_external(&self) -> bool {
        matches!(self.kind, ClassicKind::External(_))
    }
}

enum ClassicKind {
    Inline(String),
    External(String),
}

/// One `<script type="importmap">` element ready for registration.
struct ImportMapItem {
    slot: NodeSlot,
    external: bool,
    text: String,
}

/// The preparation decision for one `<script>` element.
enum PreparedScript {
    /// A classic script with a source to evaluate.
    Classic(ClassicItem),
    /// An ES module script (`type="module"`).
    Module(ClassicItem),
    /// An import map script (`type="importmap"`, WHATWG HTML §4.12.1.1 / §8.1.6.5).
    ImportMap(ImportMapItem),
    /// The element is a script, but its `type` is not JavaScript/module/importmap.
    Skipped,
    /// No `src` and no non-empty inline text: nothing to prepare.
    Empty,
}

/// The scripts and skips found by one tree walk.
#[derive(Default)]
struct CollectedScripts {
    import_maps: Vec<ImportMapItem>,
    items: Vec<ClassicItem>,
    modules: Vec<ClassicItem>,
    skipped: Vec<NodeSlot>,
}

impl WindowProxy {
    /// Evaluates the document's classic scripts in tree order.
    ///
    /// A syntax error, exception, or host failure is recorded in
    /// [`ClassicScriptReport::errors`] and the walk continues. Live scripts run
    /// without an instruction-fuel cutoff; embedders stop unresponsive scripts
    /// via [`Self::interrupt_handle`].
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed or a node
    /// cannot be read. Evaluation failures are not errors of this function.
    pub fn run_classic_scripts(&mut self) -> Result<ClassicScriptReport, RuntimeError> {
        self.run_classic_scripts_with(|_| ClassicScriptLoad::Inert)
    }

    /// Like [`Self::run_classic_scripts`], but `load` may supply a classic `src`.
    ///
    /// [`ClassicScriptLoad::Inert`] leaves that script unexecuted and uncounted.
    /// [`ClassicScriptLoad::Missing`] records an error and fires the element's
    /// `error` event. A fetched source is evaluated like an inline script.
    ///
    /// The walk runs every parser-inserted classic script in tree order, which
    /// for the batch HTML path is the post-parse execution point: deferred
    /// scripts therefore run in document order after parsing and before the
    /// caller's `load` phase. A script that connects further script elements
    /// leaves them queued; the trailing dynamic-script drain prepares them with
    /// the same `load` closure.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed or a node
    /// cannot be read. Evaluation failures and a missing fetch are recorded in
    /// the report, not returned.
    pub fn run_classic_scripts_with(
        &mut self,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        self.run_document_scripts_inner(&mut load, false)
    }

    /// Evaluates the document's classic scripts and ES `<script type="module">`
    /// elements in WHATWG HTML §13.2.6 order (non-deferred classic scripts first,
    /// then deferred classic scripts and module scripts in tree order).
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed or a node
    /// cannot be read.
    pub fn run_all_scripts_with(
        &mut self,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        self.run_document_scripts_inner(&mut load, true)
    }

    fn run_document_scripts_inner(
        &mut self,
        load: &mut dyn FnMut(&str) -> ClassicScriptLoad,
        execute_modules: bool,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let collected = {
            let document = self
                .document()
                .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
            collect_classic_scripts(&document)?
        };
        let mut report = ClassicScriptReport::default();
        for slot in collected.skipped {
            if self.classic_scripts_prepared.insert(slot) {
                report.skipped += 1;
            }
        }
        // Spec: WHATWG HTML §4.12.1.1 & §8.1.6.5 — register `<script type="importmap">`
        // elements in tree order before module execution and dynamic `import()`.
        for item in &collected.import_maps {
            report.absorb(self.run_import_map_item(item));
        }
        if execute_modules {
            let mut deferred = Vec::new();
            for item in collected.items {
                if item.deferred {
                    deferred.push(item);
                } else {
                    report.absorb(self.run_classic_item(item, load));
                }
            }
            for item in deferred {
                report.absorb(self.run_classic_item(item, load));
            }
            for item in collected.modules {
                report.absorb(self.run_module_item(item));
            }
        } else {
            for item in collected.modules {
                if self.classic_scripts_prepared.insert(item.slot) {
                    report.skipped += 1;
                }
            }
            for item in collected.items {
                report.absorb(self.run_classic_item(item, load));
            }
        }
        // Dynamic scripts a parser-inserted script connected are prepared here,
        // with the same loader the walk used.
        report.absorb(self.drain_pending_scripts_with_mode(load, execute_modules)?);
        report.absorb(self.take_implicit_scripts());
        Ok(report)
    }

    /// Prepares the classic scripts that scripts connected through the host DOM.
    ///
    /// This is the explicit drain for an embedder that has finished a driver
    /// turn (a task, a timer, or an animation frame). External sources stay
    /// unstarted without a loader; pass [`Self::run_pending_scripts_with`] when
    /// one is available. Inline scripts need no loader and always run.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed or a queued
    /// node cannot be read.
    pub fn run_pending_scripts(&mut self) -> Result<ClassicScriptReport, RuntimeError> {
        self.run_pending_scripts_with(|_| ClassicScriptLoad::Inert)
    }

    /// Like [`Self::run_pending_scripts`], but `load` may supply a classic `src`.
    ///
    /// Queued elements are prepared in connection order. Each element is
    /// prepared at most once: the "already started" mark is set before its
    /// source is evaluated, and re-connecting a prepared element does not run
    /// it again. An element removed before this drain runs is dropped.
    ///
    /// The report also folds in classic scripts prepared implicitly since the
    /// last report (after an evaluation, a `load` handler, a timer, or a
    /// frame), so an embedder that only drains at turn boundaries still counts
    /// every execution once.
    ///
    /// # Errors
    /// See [`Self::run_pending_scripts`].
    pub fn run_pending_scripts_with(
        &mut self,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let mut report = self.drain_pending_scripts(&mut load)?;
        report.absorb(self.take_implicit_scripts());
        Ok(report)
    }

    /// Like [`Self::run_pending_scripts_with`], also evaluating dynamically
    /// inserted `<script type="module">` elements via the realm module loader.
    ///
    /// # Errors
    /// See [`Self::run_pending_scripts`].
    pub fn run_pending_all_scripts_with(
        &mut self,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let mut report = self.drain_pending_scripts_with_mode(&mut load, true)?;
        report.absorb(self.take_implicit_scripts());
        Ok(report)
    }

    /// Evaluates one classic script element unless it was already prepared.
    ///
    /// This entry point lets a streaming parser run a parser-inserted script at
    /// its end tag instead of waiting until the document is complete. The
    /// element is marked prepared even when its external source is missing: a
    /// failed parser-inserted script does not become executable again later.
    ///
    /// An external `defer` script is not executed here; it waits for the
    /// post-parse walk. An inline `defer` script runs immediately, because the
    /// attribute only affects a fetching script. An `async` external script
    /// runs here: the loader is synchronous, so its source is already available.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed, `script` is
    /// unreadable, or the node is not a script in the document being prepared.
    /// Evaluation failures are recorded in the report, not returned.
    pub fn run_classic_script_element_with(
        &mut self,
        script: NodeSlot,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let prepared = {
            let document = self
                .document()
                .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
            if !is_script_element(&document, script)? {
                return Err(RuntimeError::Dom(DomError::InvalidState));
            }
            classic_source(&document, script)?
        };
        let mut report = ClassicScriptReport::default();
        match prepared {
            PreparedScript::Empty => {}
            PreparedScript::Skipped => {
                if self.classic_scripts_prepared.insert(script) {
                    report.skipped = 1;
                }
            }
            PreparedScript::Module(_) => {
                // WHATWG HTML §4.12.1.1: module scripts execute after parsing,
                // not at the parser end tag, so leave them queued for the
                // post-parse script pass.
                return Ok(report);
            }
            PreparedScript::ImportMap(item) => {
                report.absorb(self.run_import_map_item(&item));
            }
            PreparedScript::Classic(item) => {
                // WHATWG HTML §4.12.1: a parser-inserted external `defer`
                // script executes after parsing, not at its end tag.
                if item.deferred && item.is_external() {
                    return Ok(report);
                }
                report.absorb(self.run_classic_item(item, &mut load));
            }
        }
        report.absorb(self.take_implicit_scripts());
        Ok(report)
    }

    /// Evaluates one prepared item, loading its source when it has one.
    fn run_classic_item(
        &mut self,
        item: ClassicItem,
        load: &mut dyn FnMut(&str) -> ClassicScriptLoad,
    ) -> ClassicScriptReport {
        if self.classic_scripts_prepared.contains(&item.slot) {
            return ClassicScriptReport::default();
        }
        if !self.policy_allows(&item) {
            return self.block_script(&item);
        }
        let mut report = ClassicScriptReport::default();
        let source = match item.kind {
            ClassicKind::Inline(source) => source,
            ClassicKind::External(src) => match load(&src) {
                // `Inert` means the embedder did not attempt this fetch. That is
                // not the script's terminal preparation state, so a later caller
                // with a loader may still prepare it.
                ClassicScriptLoad::Inert => return report,
                ClassicScriptLoad::Missing => {
                    self.classic_scripts_prepared.insert(item.slot);
                    report.errors.push(format!("missing classic script {src}"));
                    // Spec: WHATWG HTML §4.12.1 step 9, a fetch failure fires
                    // `error` at the element.
                    if let Err(error) = self.fire_script_error(item.slot) {
                        report.errors.push(error.to_string());
                    }
                    return report;
                }
                ClassicScriptLoad::Source(source) => source,
            },
        };
        self.classic_scripts_prepared.insert(item.slot);
        let marked = match self.push_current_script(item.slot) {
            Ok(()) => true,
            Err(error) => {
                report.errors.push(error.to_string());
                false
            }
        };
        let outcome = self.eval(&source);
        if marked && let Err(error) = self.pop_current_script() {
            report.errors.push(error.to_string());
        }
        report.executed = 1;
        if let Err(error) = outcome {
            report.errors.push(error.to_string());
        }
        // Spec: WHATWG HTML §4.12.1, "execute the script block" fires `load`
        // after evaluation, whether or not the script threw.
        if let Err(error) = self.fire_element_load(item.slot) {
            report.errors.push(error.to_string());
        }
        self.maybe_collect_major();
        report
    }

    /// Registers one `<script type="importmap">` element into the realm's
    /// import map (WHATWG HTML §4.12.1.1 & §8.1.6.5).
    fn run_import_map_item(&mut self, item: &ImportMapItem) -> ClassicScriptReport {
        if !self.classic_scripts_prepared.insert(item.slot) {
            return ClassicScriptReport::default();
        }
        let mut report = ClassicScriptReport::default();
        let inline = ClassicItem {
            slot: item.slot,
            kind: ClassicKind::Inline(item.text.clone()),
            parser_inserted: true,
            deferred: false,
        };
        if !item.external && !self.policy_allows(&inline) {
            report.skipped = 1;
            return report;
        }
        if item.external {
            // Spec: WHATWG HTML §4.12.1.1 step 17 — external import maps are
            // not supported and fire an `error` event on the script element.
            report
                .errors
                .push("external import map scripts are not supported".to_owned());
            if let Err(err) = self.fire_script_error(item.slot) {
                report.errors.push(err.to_string());
            }
            return report;
        }
        let base_url = if self.url_base.is_empty() {
            "about:blank"
        } else {
            &self.url_base
        };
        if let Err(err) = self.realm.register_import_map(&item.text, base_url) {
            report.errors.push(err.to_string());
        }
        report
    }

    /// Whether the document's policy lets this script element run.
    ///
    /// Spec: WHATWG HTML §4.12.1.1 (prepare the script element), the Content
    /// Security Policy steps.
    fn policy_allows(&self, item: &ClassicItem) -> bool {
        let Some(policy) = &self.script_policy else {
            return true;
        };
        // The `nonce` attribute reads empty once the DOM has taken its value
        // (HTML §2.5.6, nonce hiding).
        let nonce = self
            .document()
            .and_then(|document| document.cryptographic_nonce(item.slot).ok());
        match &item.kind {
            ClassicKind::Inline(source) => policy.allows_inline(nonce.as_deref(), source),
            ClassicKind::External(src) => {
                policy.allows_external(src, nonce.as_deref(), item.parser_inserted)
            }
        }
    }

    /// Marks a script the policy refused as started. An external one fails its
    /// fetch, which fires `error` at the element.
    fn block_script(&mut self, item: &ClassicItem) -> ClassicScriptReport {
        self.classic_scripts_prepared.insert(item.slot);
        let mut report = ClassicScriptReport {
            skipped: 1,
            ..ClassicScriptReport::default()
        };
        if item.is_external()
            && let Err(error) = self.fire_script_error(item.slot)
        {
            report.errors.push(error.to_string());
        }
        report
    }

    fn run_module_item(&mut self, item: ClassicItem) -> ClassicScriptReport {
        if self.classic_scripts_prepared.contains(&item.slot) {
            return ClassicScriptReport::default();
        }
        if !self.policy_allows(&item) {
            return self.block_script(&item);
        }
        self.classic_scripts_prepared.insert(item.slot);
        let mut report = ClassicScriptReport::default();
        let base_url = (!self.url_base.is_empty())
            .then(|| ae_url::Url::parse(&self.url_base).ok())
            .flatten();
        let (entry_id, inline_source) = match item.kind {
            ClassicKind::Inline(source) => {
                self.inline_module_seq += 1;
                let base = if self.url_base.is_empty() {
                    "about:blank"
                } else {
                    &self.url_base
                };
                (
                    format!("{base}#inline-module-{}", self.inline_module_seq),
                    Some(source),
                )
            }
            ClassicKind::External(src) => {
                let resolved = ae_url::Url::parse_with_base(&src, base_url.as_ref())
                    .map(|u| u.href())
                    .unwrap_or(src);
                (resolved, None)
            }
        };
        let is_external = inline_source.is_none();
        match self
            .realm
            .eval_page_module(&entry_id, inline_source.as_deref())
        {
            Ok(_) => {
                report.executed = 1;
                if let Err(error) = self.fire_element_load(item.slot) {
                    report.errors.push(error.to_string());
                }
            }
            Err(error @ ae_js_vm::VmError::Exception { .. }) => {
                report.executed = 1;
                report.errors.push(error.to_string());
                if let Err(err) = self.fire_element_load(item.slot) {
                    report.errors.push(err.to_string());
                }
            }
            Err(error) => {
                report.errors.push(error.to_string());
                if is_external {
                    if let Err(err) = self.fire_script_error(item.slot) {
                        report.errors.push(err.to_string());
                    }
                } else {
                    report.executed = 1;
                }
            }
        }
        self.maybe_collect_major();
        report
    }

    /// Drains the host's connection queue until no further script can run.
    pub(crate) fn drain_pending_scripts(
        &mut self,
        load: &mut dyn FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        self.drain_pending_scripts_with_mode(load, false)
    }

    fn drain_pending_scripts_with_mode(
        &mut self,
        load: &mut dyn FnMut(&str) -> ClassicScriptLoad,
        execute_modules: bool,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        if self.draining_scripts {
            return Ok(ClassicScriptReport::default());
        }
        self.draining_scripts = true;
        let result = self.drain_pending_scripts_inner(load, execute_modules);
        self.draining_scripts = false;
        result
    }

    fn drain_pending_scripts_inner(
        &mut self,
        load: &mut dyn FnMut(&str) -> ClassicScriptLoad,
        execute_modules: bool,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let mut report = ClassicScriptReport::default();
        let mut rounds = 0usize;
        loop {
            let batch = self.take_pending_scripts()?;
            if batch.is_empty() {
                break;
            }
            let mut retained = Vec::new();
            let mut progressed = false;
            for slot in batch {
                let prepared = {
                    let document = self
                        .document()
                        .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
                    if !document.is_connected(slot)? || !is_script_element(&document, slot)? {
                        // Removed or retargeted before the drain: never started.
                        continue;
                    }
                    classic_source(&document, slot)?
                };
                match prepared {
                    PreparedScript::Empty => {
                        // A connected script with no source is still prepared:
                        // later text changes must not start it.
                        self.classic_scripts_prepared.insert(slot);
                    }
                    PreparedScript::Skipped => {
                        if self.classic_scripts_prepared.insert(slot) {
                            report.skipped += 1;
                        }
                    }
                    PreparedScript::ImportMap(item) => {
                        report.absorb(self.run_import_map_item(&item));
                        progressed = true;
                    }
                    PreparedScript::Module(mut item) => {
                        item.parser_inserted = false;
                        if execute_modules {
                            let item_report = self.run_module_item(item);
                            report.absorb(item_report);
                            progressed = true;
                        } else if self.classic_scripts_prepared.insert(slot) {
                            report.skipped += 1;
                        }
                    }
                    PreparedScript::Classic(mut item) => {
                        item.parser_inserted = false;
                        let item_report = self.run_classic_item(item, load);
                        let started = item_report.executed > 0
                            || self.classic_scripts_prepared.contains(&slot);
                        report.absorb(item_report);
                        if started {
                            progressed = true;
                        } else {
                            // No loader attempted the fetch; keep the element
                            // ready for the next caller that has one.
                            retained.push(slot);
                        }
                    }
                }
            }
            if !retained.is_empty() {
                self.requeue_pending_scripts(retained)?;
            }
            if !progressed {
                break;
            }
            rounds += 1;
            if rounds >= MAX_DYNAMIC_SCRIPT_ROUNDS {
                report.errors.push(format!(
                    "dynamic classic script chain exceeded {MAX_DYNAMIC_SCRIPT_ROUNDS} rounds"
                ));
                break;
            }
        }
        Ok(report)
    }

    /// Removes the implicit-drain counts for the next explicit report.
    fn take_implicit_scripts(&mut self) -> ClassicScriptReport {
        std::mem::take(&mut self.implicit_scripts)
    }

    /// Removes and returns the queued script elements.
    fn take_pending_scripts(&self) -> Result<Vec<NodeSlot>, RuntimeError> {
        let Some(shared) = &self.shared_dom else {
            return Ok(Vec::new());
        };
        let mut shared = shared
            .try_borrow_mut()
            .map_err(|_| RuntimeError::Dom(DomError::InvalidState))?;
        Ok(shared.take_pending_scripts())
    }

    /// Puts elements that still need a loader back at the end of the queue.
    fn requeue_pending_scripts(&self, slots: Vec<NodeSlot>) -> Result<(), RuntimeError> {
        let Some(shared) = &self.shared_dom else {
            return Ok(());
        };
        let mut shared = shared
            .try_borrow_mut()
            .map_err(|_| RuntimeError::Dom(DomError::InvalidState))?;
        for slot in slots {
            shared.queue_pending_script(slot);
        }
        Ok(())
    }

    /// Installs the script-element bridge once per document.
    fn ensure_current_script_bridge(&mut self) -> Result<(), RuntimeError> {
        if self.current_script_bridge {
            return Ok(());
        }
        self.realm
            .eval(SCRIPT_BRIDGE)
            .map_err(RuntimeError::Realm)?;
        self.current_script_bridge = true;
        Ok(())
    }

    /// Makes `slot` the value of `document.currentScript` during evaluation.
    ///
    /// The element is resolved to its realm wrapper once, so later tree edits
    /// during the script cannot change what `document.currentScript` reports.
    fn push_current_script(&mut self, slot: NodeSlot) -> Result<(), RuntimeError> {
        self.ensure_current_script_bridge()?;
        let ordinal = {
            let document = self
                .document()
                .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
            script_element_ordinal(&document, slot)?
        };
        // The document-level collection does not cross a shadow boundary,
        // so a shadow tree script evaluates with `currentScript === null`.
        let handle = ordinal.map(|_| crate::dom::node_handle(slot));
        self.realm
            .push_classic_script(handle)
            .map_err(RuntimeError::Realm)
    }

    /// Clears the element installed by [`Self::push_current_script`].
    fn pop_current_script(&mut self) -> Result<(), RuntimeError> {
        self.realm.pop_classic_script().map_err(RuntimeError::Realm)
    }

    /// Fires the `error` event at a script element whose fetch failed.
    ///
    /// The realm's host event API exposes `load` only and its script-level
    /// `dispatchEvent` runs listeners but not the `on<type>` property handler,
    /// so the handler is invoked first and the listener path dispatched after,
    /// which is the observable order of a host-fired event. The event's
    /// `isTrusted` bit is `false` because a script-level dispatch clears it.
    fn fire_script_error(&mut self, slot: NodeSlot) -> Result<(), RuntimeError> {
        let ordinal = {
            let document = self
                .document()
                .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
            script_element_ordinal(&document, slot)?
        };
        let Some(index) = ordinal else {
            return Ok(());
        };
        let source = format!(
            "(function () {{\
               var element = document.getElementsByTagName('script')[{index}];\
               if (!element) {{ return; }}\
               var event = new Event('error');\
               element.dispatchEvent(event);\
             }})()"
        );
        self.realm
            .eval(&source)
            .map(|_| ())
            .map_err(RuntimeError::Realm)
    }
}

impl ClassicScriptReport {
    /// Folds `other` into this report, preserving evaluation order.
    pub(crate) fn absorb(&mut self, other: Self) {
        self.executed += other.executed;
        self.skipped += other.skipped;
        self.errors.extend(other.errors);
    }
}

fn collect_classic_scripts(document: &Document) -> Result<CollectedScripts, DomError> {
    let mut collected = CollectedScripts::default();
    walk_classic_scripts(document, document.root(), &mut collected)?;
    Ok(collected)
}

fn walk_classic_scripts(
    document: &Document,
    node: NodeSlot,
    collected: &mut CollectedScripts,
) -> Result<(), DomError> {
    let mut child = document.first_child(node)?;
    while let Some(current) = child {
        // An HTML `<template>` element's contents run only when it is cloned.
        // A declarative `<template shadowrootmode=...>` was already converted
        // into a live shadow root on its host element during HTML parsing, and
        // classic `<script>` elements inside that shadow tree execute in
        // shadow-including tree order (WHATWG HTML §13.2.6.4.4).
        if document.node_type(current)? == 1 && !is_html(document, current, "template")? {
            if is_script_element(document, current)? {
                match classic_source(document, current)? {
                    PreparedScript::Classic(item) => collected.items.push(item),
                    PreparedScript::Module(item) => collected.modules.push(item),
                    PreparedScript::ImportMap(item) => collected.import_maps.push(item),
                    PreparedScript::Skipped => collected.skipped.push(current),
                    PreparedScript::Empty => {}
                }
            }
            if let Some(shadow_root) = document.shadow_root_for_rendering(current)? {
                walk_classic_scripts(document, shadow_root, collected)?;
            }
            walk_classic_scripts(document, current, collected)?;
        }
        child = document.next_sibling(current)?;
    }
    Ok(())
}

/// Visits every HTML `script` element in the document in tree order.
///
/// The traversal matches `document.getElementsByTagName('script')`: template
/// contents and shadow trees are separate roots and are not visited.
fn walk_script_elements(
    document: &Document,
    node: NodeSlot,
    visit: &mut impl FnMut(NodeSlot),
) -> Result<(), DomError> {
    let mut child = document.first_child(node)?;
    while let Some(current) = child {
        if document.node_type(current)? == 1 && !is_html(document, current, "template")? {
            if is_script_element(document, current)? {
                visit(current);
            }
            walk_script_elements(document, current, visit)?;
        }
        child = document.next_sibling(current)?;
    }
    Ok(())
}

/// The tree-order index of `slot` among the document's HTML `script` elements.
fn script_element_ordinal(document: &Document, slot: NodeSlot) -> Result<Option<usize>, DomError> {
    let mut index = 0usize;
    let mut found = None;
    walk_script_elements(document, document.root(), &mut |current| {
        if found.is_none() {
            if current == slot {
                found = Some(index);
            }
            index += 1;
        }
    })?;
    Ok(found)
}

fn is_html(document: &Document, node: NodeSlot, name: &str) -> Result<bool, DomError> {
    Ok(document.element_local_name(node)? == name
        && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE))
}

/// Whether `node` is a script element that runs as a classic script: an HTML
/// `script`, or an SVG `script` (SVG 2 §15.3, `SVGScriptElement` processes
/// like its HTML counterpart).
fn is_script_element(document: &Document, node: NodeSlot) -> Result<bool, DomError> {
    if document.element_local_name(node)? != "script" {
        return Ok(false);
    }
    Ok(matches!(
        document.element_namespace_uri(node)?,
        Some(HTML_NAMESPACE | "http://www.w3.org/2000/svg")
    ))
}

/// The external source attribute of a script element: HTML `src`, or SVG
/// `href` / `xlink:href` (SVG 2 §15.3, `SVGScriptElement`).
fn script_source(document: &Document, node: NodeSlot) -> Result<Option<String>, DomError> {
    if document.element_namespace_uri(node)? == Some("http://www.w3.org/2000/svg") {
        if let Some(href) = document.attribute(node, "href")? {
            return Ok(Some(href.to_owned()));
        }
        if let Some(href) =
            document.get_attribute_ns(node, Some("http://www.w3.org/1999/xlink"), "href")?
        {
            return Ok(Some(href.to_owned()));
        }
        if let Some(href) = document.attribute(node, "xlink:href")? {
            return Ok(Some(href.to_owned()));
        }
        return Ok(None);
    }
    Ok(document.attribute(node, "src")?.map(str::to_owned))
}

fn classic_source(document: &Document, node: NodeSlot) -> Result<PreparedScript, DomError> {
    let type_attr = document.attribute(node, "type")?.map(str::to_owned);
    if is_importmap_type(type_attr.as_deref()) {
        if script_source(document, node)?.is_some() {
            return Ok(PreparedScript::ImportMap(ImportMapItem {
                slot: node,
                external: true,
                text: String::new(),
            }));
        }
        let text = document.text_content(node)?;
        return Ok(PreparedScript::ImportMap(ImportMapItem {
            slot: node,
            external: false,
            text,
        }));
    }
    if is_module_type(type_attr.as_deref()) {
        if let Some(src) = script_source(document, node)? {
            return Ok(PreparedScript::Module(ClassicItem {
                parser_inserted: true,
                slot: node,
                kind: ClassicKind::External(src),
                deferred: true,
            }));
        }
        let text = document.text_content(node)?;
        if text.trim().is_empty() {
            return Ok(PreparedScript::Empty);
        }
        return Ok(PreparedScript::Module(ClassicItem {
            parser_inserted: true,
            slot: node,
            kind: ClassicKind::Inline(text),
            deferred: true,
        }));
    }
    if !is_classic_type(type_attr.as_deref()) {
        return Ok(PreparedScript::Skipped);
    }
    // Spec: WHATWG HTML §4.12.1.1 step 19 — a user agent that supports
    // module scripts must not execute classic scripts carrying `nomodule`.
    if document.attribute(node, "nomodule")?.is_some() {
        return Ok(PreparedScript::Skipped);
    }
    if let Some(src) = script_source(document, node)? {
        // Spec: WHATWG HTML §4.12.1, `async` takes precedence when both
        // attributes are present, so only a non-async script is deferred.
        let is_async = document.attribute(node, "async")?.is_some();
        let deferred = !is_async && document.attribute(node, "defer")?.is_some();
        return Ok(PreparedScript::Classic(ClassicItem {
            parser_inserted: true,
            slot: node,
            kind: ClassicKind::External(src),
            deferred,
        }));
    }
    // Spec: WHATWG HTML §4.12.1, `defer` applies only to a script with a
    // source; an inline script with the attribute still runs immediately.
    let text = document.text_content(node)?;
    if text.trim().is_empty() {
        Ok(PreparedScript::Empty)
    } else {
        Ok(PreparedScript::Classic(ClassicItem {
            parser_inserted: true,
            slot: node,
            kind: ClassicKind::Inline(text),
            deferred: false,
        }))
    }
}

fn is_importmap_type(type_attr: Option<&str>) -> bool {
    type_attr.is_some_and(|raw| raw.trim().eq_ignore_ascii_case("importmap"))
}

fn is_module_type(type_attr: Option<&str>) -> bool {
    type_attr.is_some_and(|raw| {
        raw.split(';')
            .next()
            .unwrap_or(raw)
            .trim()
            .eq_ignore_ascii_case("module")
    })
}

fn is_classic_type(type_attr: Option<&str>) -> bool {
    let Some(raw) = type_attr else {
        return true;
    };
    let essence = raw.split(';').next().unwrap_or(raw).trim();
    if essence.is_empty() {
        return true;
    }
    if essence.eq_ignore_ascii_case("module") {
        return false;
    }
    JAVASCRIPT_MIME_TYPES
        .iter()
        .any(|mime| essence.eq_ignore_ascii_case(mime))
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use ae_base::NodeSlot;
    use ae_dom::{Document, DomError};

    use super::ClassicScriptLoad;
    use crate::{EventLoop, WindowProxy};

    type TestResult = Result<(), Box<dyn Error>>;

    /// HTML `script` elements of the installed document, in tree order.
    fn script_slots(window: &WindowProxy) -> Result<Vec<NodeSlot>, DomError> {
        let Some(document) = window.document() else {
            return Ok(Vec::new());
        };
        let mut slots = Vec::new();
        collect_scripts(&document, document.root(), &mut slots)?;
        Ok(slots)
    }

    fn collect_scripts(
        document: &Document,
        node: NodeSlot,
        slots: &mut Vec<NodeSlot>,
    ) -> Result<(), DomError> {
        let mut child = document.first_child(node)?;
        while let Some(current) = child {
            if document.node_type(current)? == 1
                && document.element_local_name(current)? == "script"
                && document.element_namespace_uri(current)? == Some("http://www.w3.org/1999/xhtml")
            {
                slots.push(current);
            }
            collect_scripts(document, current, slots)?;
            child = document.next_sibling(current)?;
        }
        Ok(())
    }

    #[test]
    fn element_style_merges_declarations_and_css_float() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html(
            "<!doctype html><body style=\"opacity: 0\"><div id=\"t\" style=\"color: black\"></div></body>",
        )?;
        window.eval(
            "var el = document.getElementById('t');\
             el.style.color = 'green';\
             el.style['background-color'] = 'white';\
             el.style.opacity = 1;\
             el.style.setProperty('color', 'green; width: 1px');\
             el.style.setProperty('opacity', '0.2', 'not-important');\
             document.body.style.opacity = 1;",
        )?;
        assert_eq!(
            window
                .eval("document.getElementById('t').getAttribute('style')")?
                .value,
            "color: green; background-color: white; opacity: 1"
        );
        assert_eq!(
            window.eval("document.body.getAttribute('style')")?.value,
            "opacity: 1"
        );
        window.eval("document.getElementById('t').style = 'float: left'")?;
        assert_eq!(
            window
                .eval("document.getElementById('t').getAttribute('style')")?
                .value,
            "float: left"
        );
        assert_eq!(
            window
                .eval("document.getElementById('t').style.cssFloat")?
                .value,
            "left"
        );
        Ok(())
    }

    #[test]
    fn classic_scripts_skip_non_classic_and_run_animation_frames() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().install_dom()?;
        event_loop.window().set_document_html(
            "<!doctype html><body>\
             <template><script>document.body.setAttribute('data-in','yes')</script></template>\
             <script src=\"nope.js\">document.body.setAttribute('data-src','yes')</script>\
             <script type=\"module\">document.body.setAttribute('data-mod','yes')</script>\
             <script type=\"text/plain\">document.body.setAttribute('data-plain','yes')</script>\
             <script type=\"text/javascript\">document.body.setAttribute('data-js','yes')</script>\
             <script type=\"text/javascript1.2\">document.body.setAttribute('data-legacy','yes')</script>\
             <script>throw new Error('stop'); document.body.setAttribute('data-later','yes')</script>\
             <script>document.body.setAttribute('data-after','yes')</script>\
             <div id=\"t\"></div>\
             <script>requestAnimationFrame(() => { requestAnimationFrame(() => {\
               document.getElementById('t').style.color = 'green';\
             }); });</script>\
             </body>",
        )?;
        let report = event_loop.window().run_classic_scripts()?;
        assert_eq!(report.executed, 5);
        assert_eq!(report.skipped, 2);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("stop"), "{}", report.errors[0]);
        let mut attr = |name: &str| {
            event_loop
                .window()
                .eval(&format!("document.body.getAttribute('{name}')"))
                .map(|outcome| outcome.value)
        };
        assert_eq!(attr("data-js")?, "yes");
        assert_eq!(attr("data-legacy")?, "yes");
        assert_eq!(attr("data-after")?, "yes");
        assert_eq!(attr("data-in")?, "null");
        assert_eq!(attr("data-src")?, "null");
        assert_eq!(attr("data-mod")?, "null");
        assert_eq!(attr("data-plain")?, "null");
        assert_eq!(attr("data-later")?, "null");
        event_loop.pump(4)?;
        assert_eq!(
            event_loop
                .window()
                .eval("document.getElementById('t').getAttribute('style')")?
                .value,
            "color: green"
        );
        Ok(())
    }

    #[test]
    fn dynamic_inline_script_runs_once_even_when_moved() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            "window.runs = 0;\
             var dynamic = document.createElement('script');\
             dynamic.textContent = 'window.runs += 1';\
             document.body.appendChild(dynamic);",
        )?;
        assert_eq!(window.eval("window.runs")?.value, "1");
        // Re-connecting an already started element must not evaluate it again.
        window.eval("document.documentElement.appendChild(dynamic)")?;
        assert_eq!(window.eval("window.runs")?.value, "1");
        window.eval("document.body.appendChild(dynamic)")?;
        assert_eq!(window.eval("window.runs")?.value, "1");

        // An empty script is prepared when it connects; later text does not
        // start it.
        window.eval(
            "window.emptyRuns = 0;\
             var empty = document.createElement('script');\
             document.body.appendChild(empty);",
        )?;
        window.eval("empty.textContent = 'window.emptyRuns += 1'")?;
        assert_eq!(window.eval("window.emptyRuns")?.value, "0");
        Ok(())
    }

    #[test]
    fn dynamic_external_script_runs_once_even_when_moved() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            "window.runs = 0;\
             var external = document.createElement('script');\
             external.src = 'once.js';\
             document.body.appendChild(external);",
        )?;
        // No loader has been supplied: the element stays ready, not started.
        assert_eq!(window.run_pending_scripts()?.executed, 0);
        let first = window.run_pending_scripts_with(|src| {
            assert_eq!(src, "once.js");
            ClassicScriptLoad::Source("window.runs += 1".to_owned())
        })?;
        assert_eq!(first.executed, 1);
        assert_eq!(window.eval("window.runs")?.value, "1");
        window.eval("document.documentElement.appendChild(external)")?;
        let second = window.run_pending_scripts_with(|_| {
            ClassicScriptLoad::Source("window.runs += 10".to_owned())
        })?;
        assert_eq!(second.executed, 0);
        assert_eq!(window.eval("window.runs")?.value, "1");
        Ok(())
    }

    #[test]
    fn current_script_is_the_element_during_evaluation_and_null_after() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            r#"
            window.dynamicSelf = false;
            window.dynamicCurrent = null;
            var element = document.createElement('script');
            element.textContent = "window.dynamicCurrent = document.currentScript; window.dynamicSelf = document.currentScript === element;";
            document.body.appendChild(element);
            "#,
        )?;
        assert_eq!(window.eval("window.dynamicSelf")?.value, "true");
        assert_eq!(
            window.eval("window.dynamicCurrent === element")?.value,
            "true"
        );
        assert_eq!(
            window.eval("document.currentScript === null")?.value,
            "true"
        );

        window.set_document_html(
            "<!doctype html><body><script>\
             window.parserSelf = document.currentScript === document.getElementsByTagName('script')[0];\
             </script></body>",
        )?;
        let report = window.run_classic_scripts()?;
        assert_eq!(report.executed, 1);
        assert_eq!(window.eval("window.parserSelf")?.value, "true");
        assert_eq!(
            window.eval("document.currentScript === null")?.value,
            "true"
        );
        Ok(())
    }

    #[test]
    fn deferred_external_scripts_wait_then_run_in_document_order() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html(
            "<!doctype html><body>\
             <script>window.order = []</script>\
             <script defer src=\"one.js\"></script>\
             <script defer src=\"two.js\"></script>\
             </body>",
        )?;
        let slots = script_slots(&window)?;
        // At the streaming end tag a deferred external script is not run; the
        // post-parse walk owns it.
        let at_end_tag = window.run_classic_script_element_with(slots[1], |_| {
            ClassicScriptLoad::Source("window.order.push('one.js')".to_owned())
        })?;
        assert_eq!(at_end_tag.executed, 0);
        let report = window.run_classic_scripts_with(|src| {
            ClassicScriptLoad::Source(format!("window.order.push('{src}')"))
        })?;
        assert_eq!(report.executed, 3);
        assert_eq!(
            window.eval("window.order.join(',')")?.value,
            "one.js,two.js"
        );
        Ok(())
    }

    #[test]
    fn inline_defer_runs_at_its_end_tag() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html(
            "<!doctype html><body><script defer>window.inlineDefer = 'ran'</script></body>",
        )?;
        let slots = script_slots(&window)?;
        let report =
            window.run_classic_script_element_with(slots[0], |_| ClassicScriptLoad::Inert)?;
        assert_eq!(report.executed, 1);
        assert_eq!(window.eval("window.inlineDefer")?.value, "ran");
        Ok(())
    }

    #[test]
    fn async_external_script_runs_at_its_end_tag() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html(
            "<!doctype html><body><script async src=\"async.js\"></script></body>",
        )?;
        let slots = script_slots(&window)?;
        let report = window.run_classic_script_element_with(slots[0], |_| {
            ClassicScriptLoad::Source("window.asyncRan = true".to_owned())
        })?;
        assert_eq!(report.executed, 1);
        assert_eq!(window.eval("window.asyncRan")?.value, "true");
        Ok(())
    }

    #[test]
    fn module_scripts_are_counted_as_skipped() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html(
            "<!doctype html><body>\
             <script type=\"module\">window.moduleRan = true</script>\
             <script>window.classicRan = true</script>\
             </body>",
        )?;
        let report = window.run_classic_scripts()?;
        assert_eq!(report.executed, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(window.eval("typeof window.moduleRan")?.value, "undefined");
        assert_eq!(window.eval("window.classicRan")?.value, "true");

        // A dynamically inserted module is skipped too, never run as classic.
        window.eval(
            "var moduleElement = document.createElement('script');\
             moduleElement.type = 'module';\
             moduleElement.textContent = 'window.dynamicModuleRan = true';\
             document.body.appendChild(moduleElement);",
        )?;
        assert_eq!(
            window.eval("typeof window.dynamicModuleRan")?.value,
            "undefined"
        );
        let pending = window.run_pending_scripts()?;
        assert_eq!(pending.executed, 0);
        assert_eq!(pending.skipped, 1);
        Ok(())
    }

    #[test]
    fn load_fires_after_execution_and_error_fires_for_a_missing_source() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            "window.loads = 0;\
             window.failures = 0;\
             window.failureType = '';\
             window.listenerFailures = 0;\
             var ok = document.createElement('script');\
             ok.src = 'ok.js';\
             ok.onload = function () { window.loads += 1; };\
             document.body.appendChild(ok);\
             var missing = document.createElement('script');\
             missing.src = 'missing.js';\
             missing.onerror = function (event) { window.failures += 1; window.failureType = event.type; };\
             missing.addEventListener('error', function () { window.listenerFailures += 1; });\
             document.body.appendChild(missing);",
        )?;
        let report = window.run_pending_scripts_with(|src| {
            if src == "ok.js" {
                ClassicScriptLoad::Source("window.okRan = true".to_owned())
            } else {
                ClassicScriptLoad::Missing
            }
        })?;
        assert_eq!(report.executed, 1);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(window.eval("window.okRan")?.value, "true");
        assert_eq!(window.eval("window.loads")?.value, "1");
        assert_eq!(window.eval("window.failures")?.value, "1");
        assert_eq!(window.eval("window.failureType")?.value, "error");
        assert_eq!(window.eval("window.listenerFailures")?.value, "1");
        Ok(())
    }

    #[test]
    fn a_script_removed_before_the_drain_does_not_run() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.eval(
            "window.removedRuns = 0;\
             var removed = document.createElement('script');\
             removed.textContent = 'window.removedRuns += 1';\
             document.body.appendChild(removed);\
             document.body.removeChild(removed);",
        )?;
        assert_eq!(window.eval("window.removedRuns")?.value, "0");
        assert_eq!(window.run_pending_scripts()?.executed, 0);
        assert_eq!(window.eval("window.removedRuns")?.value, "0");
        Ok(())
    }

    #[test]
    fn module_scripts_resolve_urls_and_share_module_graph_via_run_all_scripts() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_url_base("https://app.example.test/pages/index.html")?;
        let counter_loads = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let counter_loads_cb = std::rc::Rc::clone(&counter_loads);
        window.set_module_loader(move |specifier| match specifier {
            "https://app.example.test/pages/entry.mjs" => {
                Ok("import { bump } from '../shared/counter.mjs'; \
                 window.moduleOrder = (window.moduleOrder || []).concat(['entry:' + bump()]);"
                    .to_owned())
            }
            "https://app.example.test/shared/counter.mjs" => {
                counter_loads_cb.set(counter_loads_cb.get() + 1);
                Ok("window.counterInits = (window.counterInits || 0) + 1; \
                     let count = 0; \
                     export function bump() { count += 1; return count; }"
                    .to_owned())
            }
            _ => Err(format!("missing module {specifier}")),
        });
        window.set_document_html(
            "<!doctype html><body>\
             <script type=\"module\" src=\"./entry.mjs\"></script>\
             <script type=\"module\">import { bump } from '../shared/counter.mjs'; window.moduleOrder.push('inline:' + bump());</script>\
             <script>window.moduleOrder = (window.moduleOrder || []).concat(['classic']);</script>\
             </body>",
        )?;
        // Streaming parser end-tag pass must leave modules queued for run_all_scripts_with.
        let slots = script_slots(&window)?;
        let streaming =
            window.run_classic_script_element_with(slots[0], |_| ClassicScriptLoad::Inert)?;
        assert_eq!(streaming.executed, 0);
        assert_eq!(streaming.skipped, 0);

        let report = window.run_all_scripts_with(|_| ClassicScriptLoad::Inert)?;
        assert_eq!(report.executed, 3);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(counter_loads.get(), 1, "counter.mjs loaded more than once");
        assert_eq!(
            window.eval("window.counterInits")?.value,
            "1",
            "counter.mjs initialized more than once"
        );
        assert_eq!(
            window.eval("window.moduleOrder.join(',')")?.value,
            "classic,entry:1,inline:2"
        );
        Ok(())
    }

    /// Spec: WHATWG HTML §8.1.6.5 & §8.1.6.7 (import maps, scopes, prefix
    /// matching, backtracking guard, null blocking, merging, dynamic `import()`,
    /// and `import.meta.resolve()`).
    #[test]
    fn import_maps_resolve_bare_scoped_prefix_and_dynamic_specifiers() -> TestResult {
        let mut event_loop = EventLoop::for_document()?;
        event_loop.window().install_dom()?;
        event_loop
            .window()
            .set_url_base("https://app.example.test/pages/index.html")?;
        event_loop.window().set_module_loader(|specifier| match specifier {
            "https://cdn.example.test/react-19.mjs" => {
                Ok("export const version = 'react-19';".to_owned())
            }
            "https://cdn.example.test/react-18.mjs" => {
                Ok("export const version = 'react-18';".to_owned())
            }
            "https://cdn.example.test/pkg/sub/util.mjs" => {
                Ok("export const tag = 'util-v1';".to_owned())
            }
            "https://app.example.test/legacy/entry.mjs" => Ok(
                "import { version } from 'react'; \
                 window.legacyVersion = version; \
                 window.metaResolved = import.meta.resolve('pkg/sub/util.mjs');"
                    .to_owned(),
            ),
            "https://app.example.test/pages/main.mjs" => Ok(
                "import { version } from 'react'; \
                 import { tag } from 'pkg/sub/util.mjs'; \
                 window.mainResult = version + '|' + tag; \
                 window.mainResolved = import.meta.resolve('react'); \
                 let blocked = false; \
                 try { import.meta.resolve('blocked'); } catch (e) { blocked = e.name === 'TypeError'; } \
                 let backtrack = false; \
                 try { import.meta.resolve('pkg/../escape.mjs'); } catch (e) { backtrack = e.name === 'TypeError'; } \
                 window.guardChecks = blocked + ':' + backtrack;"
                    .to_owned(),
            ),
            _ => Err(format!("missing module {specifier}")),
        });
        event_loop.window().set_document_html(
            r#"<!doctype html><body>
              <script type="importmap">{
                "imports": {
                  "react": "https://cdn.example.test/react-19.mjs",
                  "pkg/": "https://cdn.example.test/pkg/",
                  "blocked": null
                },
                "scopes": {
                  "/legacy/": {
                    "react": "https://cdn.example.test/react-18.mjs"
                  }
                }
              }</script>
              <script type="importmap">{
                "imports": {
                  "react": "https://cdn.example.test/ignored-override.mjs",
                  "extra": "https://cdn.example.test/pkg/sub/util.mjs"
                }
              }</script>
              <script type="module" src="./main.mjs"></script>
              <script type="module" src="/legacy/entry.mjs"></script>
              <script>
                import('extra').then(function (m) { window.dynTag = m.tag; });
              </script>
            </body>"#,
        )?;
        let report = event_loop
            .window()
            .run_all_scripts_with(|_| ClassicScriptLoad::Inert)?;
        assert_eq!(report.executed, 3);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        event_loop.pump(8)?;
        assert_eq!(
            event_loop.window().eval("window.mainResult")?.value,
            "react-19|util-v1"
        );
        assert_eq!(
            event_loop.window().eval("window.legacyVersion")?.value,
            "react-18"
        );
        assert_eq!(
            event_loop.window().eval("window.mainResolved")?.value,
            "https://cdn.example.test/react-19.mjs"
        );
        assert_eq!(
            event_loop.window().eval("window.metaResolved")?.value,
            "https://cdn.example.test/pkg/sub/util.mjs"
        );
        assert_eq!(
            event_loop.window().eval("window.guardChecks")?.value,
            "true:true"
        );
        assert_eq!(event_loop.window().eval("window.dynTag")?.value, "util-v1");
        Ok(())
    }
}
