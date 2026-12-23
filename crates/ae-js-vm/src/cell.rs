//! One garbage-collected JavaScript cell.
//!
//! Spec: ECMA-262 §6.1.7 (objects), §9.1 (environment records), §10.2 (function objects).
//! Every strong edge is a [`GcField`]. The NaN-box bits stored beside an edge are a cache;
//! after a moving collection the VM rebuilds them from the field.

use std::collections::{BTreeMap, HashMap, VecDeque};

use ae_gc::cage::CompressedPtr;
use ae_gc::snapshot::{SnapshotCodec, SnapshotEdgeBuilder};
use ae_gc::{GcField, PointerUpdater, SnapshotError, Trace, Tracer};
use ae_js_syntax::SourceText;

use crate::collection_snapshot::CollectionSnapshot;
use crate::name::Name;
use crate::value;

/// Ordinary object.
pub(crate) const KIND_ORDINARY: u8 = 1;
/// Array exotic object.
pub(crate) const KIND_ARRAY: u8 = 2;
/// Function, method, or native.
pub(crate) const KIND_FUNCTION: u8 = 3;
/// Declarative or `with` environment.
pub(crate) const KIND_ENV: u8 = 4;
/// String exotic / boxed string.
pub(crate) const KIND_STRING: u8 = 5;
/// RegExp instance.
pub(crate) const KIND_REGEXP: u8 = 6;
/// Boxed number.
pub(crate) const KIND_NUMBER: u8 = 7;
/// Boxed boolean.
pub(crate) const KIND_BOOL: u8 = 8;
/// Error instance.
pub(crate) const KIND_ERROR: u8 = 9;
/// Unmapped arguments object. Sloppy mapped arguments are absent.
pub(crate) const KIND_ARGUMENTS: u8 = 10;
/// Array or for-in iterator.
pub(crate) const KIND_ITER: u8 = 11;
/// Boxed BigInt.
pub(crate) const KIND_BIGINT: u8 = 12;
/// Map exotic object (ECMA-262 §24.1).
pub(crate) const KIND_MAP: u8 = 13;
/// Set exotic object (ECMA-262 §24.2). The value is stored in the entry key.
pub(crate) const KIND_SET: u8 = 14;
/// WeakMap exotic object (ECMA-262 §24.3). `primitive_id` is the ephemeron map id.
/// Entries are not strong edges on this cell.
pub(crate) const KIND_WEAKMAP: u8 = 15;
/// Value box for one WeakMap entry. Only the ephemeron table keeps it alive.
pub(crate) const KIND_WEAK_BOX: u8 = 16;
/// WeakSet exotic object (ECMA-262 §24.4). `primitive_id` is the ephemeron map id.
/// The value cell is the member itself, so membership is not a strong edge.
pub(crate) const KIND_WEAKSET: u8 = 17;
/// `ArrayBuffer`. `primitive_id` is the external backing-store handle, or `0` when detached.
/// `strict` means resizable. `number` is `maxByteLength` when resizable.
pub(crate) const KIND_ARRAY_BUFFER: u8 = 18;
/// Integer-indexed typed array. `primitive_id` is the element kind. `number` is
/// `[[ByteOffset]]`. `length` is `[[ArrayLength]]`, or NaN when the length is `auto`.
/// `target` is the viewed `ArrayBuffer`. Indexed elements are not strong slots.
pub(crate) const KIND_TYPED_ARRAY: u8 = 19;
/// `DataView`. `number` is `[[ByteOffset]]`. `length` is `[[ByteLength]]`, or NaN when `auto`.
/// `target` is the viewed `ArrayBuffer`.
pub(crate) const KIND_DATA_VIEW: u8 = 20;
/// Promise exotic object (ECMA-262 §27.2). `primitive_id` is the promise state:
/// 0 pending, 1 fulfilled, or 2 rejected.
pub(crate) const KIND_PROMISE: u8 = 21;
/// Internal PromiseCapability record (ECMA-262 §27.2.1.1). `target` is the promise,
/// `capability_resolve` and `capability_reject` are the extracted functions, and
/// `primitive_id` records which executor arguments have been stored.
pub(crate) const KIND_PROMISE_CAPABILITY: u8 = 22;
/// Internal shared `[[AlreadyResolved]]` record (ECMA-262 §27.2.1.3). `target` is
/// the promise and `iter_done` is the boolean flag.
pub(crate) const KIND_PROMISE_RESOLVING: u8 = 23;
/// Internal combinator state shared by every element callback of one
/// `Promise.all` / `allSettled` / `any` invocation (ECMA-262 §27.2.4.1–3).
/// `target` is the result PromiseCapability record, `parent` is the values or
/// errors array under construction, and `length` is the shared
/// `remainingElementsCount` record value.
pub(crate) const KIND_PROMISE_COMBINATOR: u8 = 24;
/// Internal per-element or per-callback promise record. For combinator element
/// functions `target` is the combinator state, `number` is the element index,
/// and `iter_done` is the spec `[[AlreadyCalled]]` flag, shared between the
/// fulfill and reject callbacks of one `allSettled` element. For `finally`
/// closures `promise_result` captures `onFinally` and `capability_resolve`
/// captures the species constructor; for the value thunk and thrower closures
/// `promise_result` captures the value or reason.
pub(crate) const KIND_PROMISE_ELEMENT: u8 = 25;
/// Boxed Symbol. `primitive_id` is the symbol id.
pub(crate) const KIND_SYMBOL: u8 = 26;
/// Web Storage legacy platform object (WHATWG HTML §12.2.1). `primitive_id`
/// is 1 for local storage and 2 for session storage.
pub(crate) const KIND_WEB_STORAGE: u8 = 27;
/// Internal suspended async-function continuation (ECMA-262 §25.7.5). The
/// flattened frame is stored in indexed slots so every register, environment,
/// pending completion, and result promise remains an ordinary traced edge.
pub(crate) const KIND_ASYNC_CONTINUATION: u8 = 28;
/// `Date` instance (ECMA-262 §21.4). `number` is the clipped time value in
/// epoch milliseconds, or NaN for an invalid date.
pub(crate) const KIND_DATE: u8 = 29;
/// Generator object (ECMA-262 §27.3.1). `iter_index` is the state machine
/// (0 suspended-start, 1 suspended-yield, 2 completed), `iter_done` is the
/// reentrancy guard while running, `target` is the captured continuation,
/// `promise_result` is the delivery slot for yielded/returned values, and
/// before the first `next` the initial call inputs live in `func_id`, `env`,
/// `captured_this`/`captured_target`, and `entries` (the argument list).
pub(crate) const KIND_GENERATOR: u8 = 30;
/// Proxy exotic object (ECMA-262 §28.2). `target` is the wrapped target object,
/// `parent` is the handler object, and `iter_done` is the revoked flag: once
/// revoked both references are cleared and every internal method throws.
pub(crate) const KIND_PROXY: u8 = 31;
/// The legacy `document.all` shape (ECMA-262 §B.5.1): an ordinary object in
/// every internal-method respect except the three [[IsHTMLDDA]] behaviors —
/// typeof reports `undefined`, loose equality treats it as nullish, and
/// boolean conversion answers false.
pub(crate) const KIND_HTMLDDA: u8 = 32;
/// `SharedArrayBuffer` (ECMA-262 §25.2): a fixed-length, non-detachable data
/// block. Shares the backing-store layout of [`KIND_ARRAY_BUFFER`] but brands
/// separately so detach/transfer paths reject it.
pub(crate) const KIND_SHARED_ARRAY_BUFFER: u8 = 33;

/// `WeakRef` exotic object (ECMA-262 §24.5). `primitive_id` is the external
/// handle of the GC weak-reference box, or zero when the target is a symbol —
/// symbols never collect, so `length` then carries the target symbol id.
pub(crate) const KIND_WEAKREF: u8 = 34;

/// `FinalizationRegistry` exotic object (ECMA-262 §24.6). `primitive_id` is
/// the GC finalization registry id selecting which table entries belong to
/// this registry.
pub(crate) const KIND_FINALREG: u8 = 35;
pub(crate) const KIND_DISPOSABLE: u8 = 36;
/// A Temporal value object (TC39 Temporal §1–§13): the brand and the value
/// live in [`JsCell::temporal`].
pub(crate) const KIND_TEMPORAL: u8 = 41;
pub(crate) const KIND_ASYNC_DISPOSABLE: u8 = 37;
/// Module namespace exotic object (ECMA-262 §10.4.6). `primitive_id` is the
/// module index in the active graph. `keys` lists the sorted export names.
pub(crate) const KIND_MODULE_NS: u8 = 38;
/// Module source exotic object (ECMA-262 source phase). `name` is
/// [[ModuleSourceClassName]]. The prototype chain reaches
/// `%AbstractModuleSource%.prototype`.
pub(crate) const KIND_MODULE_SOURCE: u8 = 39;
/// ECMA-402 Intl service object. `primitive_id` is the service brand, `keys`
/// holds the internal slots as alternating name/value strings, and
/// `iter_done` records that the slots are initialized.
pub(crate) const KIND_INTL: u8 = 40;
/// Host-backed DOM node wrapper. `text` stores the host handle as decimal so
/// the full `u64` is exact; `proto` selects `Node`, `Element`, or `Text`
/// wrapper behavior. The host, not the VM, interprets the handle.
pub(crate) const KIND_DOM_NODE: u8 = 42;
/// Host-backed static DOM collection (`NodeList` or `HTMLCollection`).
/// `target` holds the hidden array of wrapper values, `length` snapshots its
/// size, and `primitive_id` selects `NodeList` (`0`) or `HTMLCollection` (`1`).
/// The own indexed properties mirror `target` so ordinary indexed reads,
/// `Object.keys`, and `hasOwnProperty` need no exotic internal methods.
pub(crate) const KIND_DOM_COLLECTION: u8 = 44;
/// Host-backed DOM event (`Event` or `CustomEvent`). `text` is the event type,
/// `primitive_id` packs the boolean and phase slots, `number` is `timeStamp`,
/// `keys` stores the target and current-target node handles as decimal, and
/// `promise_result` is `CustomEvent.detail` (unused, hence `undefined`, for a
/// plain `Event`). The listener registry lives in a hidden VM root, so the
/// event cell owns no callback list.
pub(crate) const KIND_DOM_EVENT: u8 = 43;
/// Host-backed `DOMTokenList` (WHATWG DOM §7.1). `text` stores the associated
/// element's host handle as decimal; the token set itself is read back from the
/// element's `class` attribute on every call, so the object stays live.
pub(crate) const KIND_DOM_TOKEN_LIST: u8 = 45;
/// Host-backed `DOMImplementation` (WHATWG DOM §4.7). Every `Document` has one
/// `[SameObject]` instance; `text` stores that document's node handle as
/// decimal so `createDocumentType` can create the doctype in the right document.
pub(crate) const KIND_DOM_IMPLEMENTATION: u8 = 46;
/// Host-backed `Range` (WHATWG DOM §5.6). `text` stores the packed live-range
/// handle as decimal; the host owns the live-range registry and the boundary
/// points. The wrapper is cached by handle, so one live range keeps one
/// JavaScript identity.
pub(crate) const KIND_DOM_RANGE: u8 = 47;
/// Host-backed `StaticRange` (WHATWG DOM §5.7). `keys` holds the four
/// constructor values as decimal strings, in the order `startContainer`,
/// `startOffset`, `endContainer`, `endOffset`. A `StaticRange` never joins the
/// live-range registry, so tree mutation does not move its stored points.
pub(crate) const KIND_DOM_STATIC_RANGE: u8 = 48;
/// Host-backed `TreeWalker` (WHATWG DOM §6.2). `text` stores the root handle as
/// decimal and `target` is the wrapper of the walker's current node, both for
/// the whole `u64` range. `length` is `whatToShow`, `promise_result` holds the
/// filter callback (a `null` slot when the filter is null), and `iter_done` is
/// the spec's `is active` guard against a reentrant filter call.
pub(crate) const KIND_DOM_TREE_WALKER: u8 = 60;
/// `URL` platform object (WHATWG URL §6.1). `text` is the serialized URL, which
/// is the only internal state the object needs; `target` roots the lazily
/// created `URLSearchParams` returned by the `searchParams` getter.
pub(crate) const KIND_URL: u8 = 61;
/// `URLSearchParams` platform object (WHATWG URL §6.2). `text` is the
/// `application/x-www-form-urlencoded` serialization of the entry list, and
/// `target` is the associated `URL` object when the pair came from
/// `URL.searchParams`, so mutations write back into the URL's query.
pub(crate) const KIND_URL_SEARCH_PARAMS: u8 = 62;
/// Host-backed document `Selection` (Selection API §Selection interface) or its
/// `Range` handle (WHATWG DOM §5.6). `primitive_id` is 0 for the `Selection`
/// singleton and 1 for the cached `Range`; a `Range` stores its four boundary
/// fields in `keys` as decimal node handle, start offset, node handle, end offset.
pub(crate) const KIND_DOM_SELECTION: u8 = 63;
/// Host-backed `NodeIterator` (WHATWG DOM §6.1). `text` stores the root node
/// handle as decimal, `keys[0]` the reference node handle, `iter_index` the
/// `whatToShow` bitmask, `primitive_id` the pointer-before-reference and active
/// flags, and `promise_result` owns the filter value. The iterator keeps no
/// node list: every step re-reads the live host tree.
pub(crate) const KIND_DOM_NODE_ITERATOR: u8 = 64;
/// `Attr` wrapper (WHATWG DOM §4.9). `name` is the qualified name, `keys` holds
/// the local name, prefix, and namespace URI (`""` is the null prefix or null
/// namespace), and `primitive_id` selects the mode: attached (`1`) or detached
/// (`0`). An attached wrapper stores its owner element's host handle as decimal
/// in `text` and reads the value back from the host on every access, so the
/// wrapper stays live; a detached wrapper owns its value in `text`.
pub(crate) const KIND_DOM_ATTR: u8 = 65;
/// Live `NamedNodeMap` (WHATWG DOM §4.9) over one element's attributes. `text`
/// stores the element's host handle as decimal; `primitive_id` records how many
/// own indexed properties the map currently defines, and every name/value read
/// goes back to the host so the map stays live.
pub(crate) const KIND_DOM_ATTR_MAP: u8 = 66;
/// `DOMParser` (WHATWG DOM Parsing and Serialization §3). The interface has no
/// internal state; the kind exists so `parseFromString` can brand its receiver
/// like every other platform object.
pub(crate) const KIND_DOM_PARSER: u8 = 67;
/// Host-backed `MutationObserver` (WHATWG DOM §4.3). `text` stores the host
/// observer handle as decimal and `target` holds the callback; the host owns the
/// record queue, so the cell keeps no records.
pub(crate) const KIND_DOM_OBSERVER: u8 = 68;
/// Author-created `EventTarget` (WHATWG DOM §2.7). `text` holds the listener
/// registry key (`t` followed by the realm-local id) and the object is its own
/// dispatch target: it has no ancestor path, so every listener runs at target.
pub(crate) const KIND_DOM_EVENT_TARGET: u8 = 69;
/// `[SameObject]` `DOMStringMap` (WHATWG HTML §3.2.6.5) over one element's
/// `data-*` attributes. `text` stores the element's host handle as decimal;
/// every named property and supported name is re-derived from the host
/// attribute list, so the map stays live.
pub(crate) const KIND_DOM_STRING_MAP: u8 = 70;
/// `[SameObject]` `CSSStyleDeclaration` for one element's inline `style`
/// attribute (CSSOM §2.1, WHATWG HTML §3.2.6.5). `text` stores the element's
/// host handle as decimal. Every read re-parses the attribute and every write
/// replaces it, so the declaration the cascade sees is the one the script set.
pub(crate) const KIND_DOM_STYLE: u8 = 71;
/// `CanvasRenderingContext2D` (WHATWG HTML, the `canvas` element). `text` is
/// the canvas element's host handle as decimal. `name` is the current
/// `fillStyle` CSS color string. One canvas keeps one context object.
pub(crate) const KIND_CANVAS_CONTEXT: u8 = 72;
/// CSSOM §6.2.2. A linked or embedded stylesheet. `text` is its owner handle.
pub(crate) const KIND_DOM_STYLE_SHEET: u8 = 73;
/// Geometry Interfaces §4. Readonly snapshot of an element's CSS boxes.
pub(crate) const KIND_DOM_RECT_LIST: u8 = 74;
/// CSSOM §6.4 `CSSRule` hierarchy (`CSSStyleRule`, `CSSMediaRule`, `CSSSupportsRule`, `CSSNestedDeclarations`, etc.).
pub(crate) const KIND_CSS_RULE: u8 = 75;
/// CSSOM §6.3 live `CSSRuleList`.
pub(crate) const KIND_CSS_RULE_LIST: u8 = 76;

/// Host-backed `XPathResult` (DOM Level 3 XPath `XPathResult`). `primitive_id`
/// is the result type; `number`, `text`, and `iter_done` hold the scalar
/// value; `target` is the hidden array of node wrappers; `iter_index` is the
/// iterator cursor; `keys` holds the creation mutation epoch and node count.
pub(crate) const KIND_DOM_XPATH_RESULT: u8 = 77;
/// Compiled `XPathExpression` (DOM Level 3 XPath). `text` is the source and
/// `keys` stores resolved `(prefix, namespaceURI)` pairs.
pub(crate) const KIND_DOM_XPATH_EXPRESSION: u8 = 78;
/// Host-backed `XPathEvaluator` platform object.
pub(crate) const KIND_DOM_XPATH_EVALUATOR: u8 = 79;
/// Host-backed `ValidityState` platform object (WHATWG HTML §4.10.21.1).
/// `text` stores the owning form control's node handle as decimal; each
/// attribute getter re-reads the host's live validation flags.
pub(crate) const KIND_DOM_VALIDITY_STATE: u8 = 80;
/// Host-backed `XSLTProcessor` (WHATWG DOM §9.1). `text` stores the imported
/// stylesheet node handle as decimal, `iter_done` records whether a stylesheet
/// is imported, `target` owns the hidden parameter Map, and `keys` holds the
/// parameter `(namespace, localName)` pairs in insertion order.
pub(crate) const KIND_DOM_XSLT_PROCESSOR: u8 = 81;
/// Host-independent Web `Origin` platform object (WHATWG HTML §7.5).
/// `primitive_id` is `1` for an opaque origin and `0` for a tuple origin;
/// `text` is the serialized tuple origin (`scheme://host[:port]`) and `number`
/// carries the unique opaque-origin id.
pub(crate) const KIND_DOM_ORIGIN: u8 = 82;
/// `CanvasGradient` opaque object (WHATWG HTML canvas 2D). `primitive_id`
/// selects linear (`0`), radial (`1`), or conic (`2`); stops live in the hidden
/// `\0stops` property.
pub(crate) const KIND_CANVAS_GRADIENT: u8 = 83;
/// `CanvasPattern` opaque object (WHATWG HTML canvas 2D). `text` is the source
/// image element handle as decimal, `name` is the repetition string, and the
/// pattern transform lives in the hidden `\0transform` property.
pub(crate) const KIND_CANVAS_PATTERN: u8 = 84;
/// `OffscreenCanvas` platform object (WHATWG HTML canvas). `text` stores the
/// hidden detached canvas element handle as decimal.
pub(crate) const KIND_OFFSCREEN_CANVAS: u8 = 85;
/// `ImageBitmap` platform object (WHATWG HTML canvas). `text` stores the
/// hidden detached canvas element holding its pixels as decimal.
pub(crate) const KIND_IMAGE_BITMAP: u8 = 86;
/// `TextMetrics` platform object (WHATWG HTML canvas 2D). Metric values live
/// in hidden `\0`-prefixed own properties read by the prototype accessors.
pub(crate) const KIND_TEXT_METRICS: u8 = 87;
/// Generic HTML media platform object (`TimeRanges`, `MediaError`, tracks,
/// cues, track lists). `name` is the interface brand for receiver checks and
/// each object's fields live in hidden `\0`-prefixed own properties.
pub(crate) const KIND_MEDIA_OBJECT: u8 = 88;

/// FNV-1a 64-bit offset basis for [`JsCell::layout_id`].
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime for [`JsCell::layout_id`].
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// `Map.prototype.keys` iterator. `0` on a [`KIND_ITER`] is an array or string cursor.
pub(crate) const ITER_MAP_KEY: u32 = 1;

/// `Map.prototype.values` iterator.
pub(crate) const ITER_MAP_VALUE: u32 = 2;
/// `Map.prototype.entries` iterator.
pub(crate) const ITER_MAP_ENTRY: u32 = 3;
/// `Set.prototype.values` and `Set.prototype.keys` iterator.
pub(crate) const ITER_SET_VALUE: u32 = 4;
/// `Set.prototype.entries` iterator. Each yield is `[value, value]`.
pub(crate) const ITER_SET_ENTRY: u32 = 5;
/// `%TypedArray%.prototype.keys`. `0` on a [`KIND_ITER`] stays the value cursor.
pub(crate) const ITER_TA_KEY: u32 = 6;
/// `%TypedArray%.prototype.entries`. Each yield is `[index, value]`.
pub(crate) const ITER_TA_ENTRY: u32 = 7;
/// TypedArray values iteration — distinct from the array-values zero mode
/// because typed-array steps validate their view bounds.
pub(crate) const ITER_TA_VALUE: u32 = 15;
/// Iterator cursor kind for `Array.prototype.keys` — yields indices.
pub(crate) const ITER_ARR_KEY: u32 = 8;
/// Iterator cursor kind for `Array.prototype.entries` — yields `[index, value]` pairs.
pub(crate) const ITER_ARR_ENTRY: u32 = 9;
pub(crate) const ITER_RE_MATCHALL: u32 = 10;

/// `var`
pub(crate) const BIND_VAR: u8 = 0;
/// `let`
pub(crate) const BIND_LET: u8 = 1;
/// `const`
pub(crate) const BIND_CONST: u8 = 2;
/// Immutable indirect import binding (ECMA-262 §9.1.1.6).
pub(crate) const BIND_IMPORT: u8 = 3;

/// Generates by-value getters and setters, the only way to reach a scalar cell field.
macro_rules! scalar_accessors {
    ($($(#[$doc:meta])* $field:ident, $set:ident: $ty:ty;)*) => {$(
        $(#[$doc])*
        #[inline]
        #[must_use]
        pub(crate) const fn $field(&self) -> $ty {
            self.$field
        }

        /// Stores the field read by the getter of the same name.
        #[inline]
        pub(crate) const fn $set(&mut self, value: $ty) {
            self.$field = value;
        }
    )*};
}

/// Generates borrowing getters for traced edges and slots.
macro_rules! edge_accessors {
    ($($(#[$doc:meta])* $field:ident: $ty:ty;)*) => {$(
        $(#[$doc])*
        #[inline]
        #[must_use]
        pub(crate) const fn $field(&self) -> &$ty {
            &self.$field
        }
    )*};
}

/// Generates replacing setters. An edge value comes from a write-barrier token.
macro_rules! setters {
    ($($(#[$doc:meta])* $field:ident, $set:ident: $ty:ty;)*) => {$(
        $(#[$doc])*
        #[inline]
        pub(crate) fn $set(&mut self, value: $ty) {
            self.$field = value;
        }
    )*};
}

/// Generates in-place access for edges and slots written through a barrier helper.
macro_rules! edge_mut_accessors {
    ($($(#[$doc:meta])* $field:ident, $get_mut:ident: $ty:ty;)*) => {$(
        $(#[$doc])*
        #[inline]
        pub(crate) const fn $get_mut(&mut self) -> &mut $ty {
            &mut self.$field
        }
    )*};
}

/// Generates text access that never exposes how the cell stores its characters.
macro_rules! text_accessors {
    ($($(#[$doc:meta])* $field:ident, $set:ident, $assign:ident;)*) => {$(
        $(#[$doc])*
        #[inline]
        #[must_use]
        pub(crate) fn $field(&self) -> &str {
            &self.$field
        }

        /// Takes ownership of the new text.
        #[inline]
        pub(crate) fn $set(&mut self, value: String) {
            self.$field = value;
        }

        /// Copies the new text into the existing storage.
        #[inline]
        pub(crate) fn $assign(&mut self, value: &str) {
            value.clone_into(&mut self.$field);
        }
    )*};
}

/// Property or binding key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Key {
    /// String key. Lone surrogates are not represented.
    Str(Name),
    /// Symbol id.
    Sym(u32),
}

/// Immediate bits plus the only real object edge.
#[derive(Debug)]
pub(crate) struct Slot {
    /// NaN-box bits. Ignored for the pointer when `edge` is non-null.
    pub imm: u64,
    /// Object capability. Null when the value is an immediate.
    pub edge: GcField<JsCell>,
}

impl Slot {
    /// `undefined`, with no edge.
    #[must_use]
    pub(crate) fn undef() -> Self {
        Self {
            imm: value::undef(),
            edge: GcField::null(),
        }
    }

    /// Immediate with a null edge.
    #[must_use]
    pub(crate) fn imm(bits: u64) -> Self {
        Self {
            imm: bits,
            edge: GcField::null(),
        }
    }
}

impl Default for Slot {
    fn default() -> Self {
        Self::undef()
    }
}

/// Data or accessor property (ECMA-262 §6.1.7.1).
#[derive(Debug)]
pub(crate) struct Prop {
    /// Key.
    pub key: Key,
    /// Data value.
    pub value: Slot,
    /// Getter function, or null.
    pub getter: GcField<JsCell>,
    /// Setter function, or null.
    pub setter: GcField<JsCell>,
    /// `[[Writable]]` for data properties.
    pub writable: bool,
    /// `[[Enumerable]]`.
    pub enumerable: bool,
    /// `[[Configurable]]`.
    pub configurable: bool,
    /// Accessor when true.
    pub accessor: bool,
}

impl Prop {
    /// Writable, enumerable, configurable data property.
    #[must_use]
    pub(crate) fn data(key: Key, imm: u64) -> Self {
        Self {
            key,
            value: Slot::imm(imm),
            getter: GcField::null(),
            setter: GcField::null(),
            writable: true,
            enumerable: true,
            configurable: true,
            accessor: false,
        }
    }
}

/// One array-index element. The attributes are part of the object model because
/// they are observable through `Object.defineProperty` and `Reflect`.
#[derive(Debug)]
pub(crate) struct Element {
    /// Element value.
    pub slot: Slot,
    /// `[[Writable]]`.
    pub writable: bool,
    /// `[[Enumerable]]`.
    pub enumerable: bool,
    /// `[[Configurable]]`.
    pub configurable: bool,
}

impl Element {
    /// True when this slot is a plain writable, enumerable, configurable data element.
    #[inline]
    #[must_use]
    pub(crate) const fn is_plain_data(&self) -> bool {
        self.writable && self.enumerable && self.configurable
    }
}

impl Default for Element {
    fn default() -> Self {
        Self {
            slot: Slot::undef(),
            writable: true,
            enumerable: true,
            configurable: true,
        }
    }
}

/// Lazy hash index attached to `Map`/`Set` [`CellExtra`] once `entries` grows
/// past the linear-scan threshold. Owns no GC edges (`entries` owns all edges
/// and preserves exact ECMA-262 insertion order).
#[derive(Debug, Default)]
pub(crate) struct MapHashIndex {
    /// Number of `entries` slots already inserted into this index.
    pub indexed_len: usize,
    /// Value-identity hash (primitive keys: `String`, `Number`, `Bool`, `Null`,
    /// `Undefined`, `Symbol`, `BigInt`) -> indices into `CellExtra::entries`.
    pub value_buckets: std::collections::HashMap<u64, Vec<usize>>,
    /// Entry indices whose keys are heap objects (`Object`/`Function`/`Array`/`DOM`).
    pub object_indices: Vec<usize>,
    /// `CompressedPtr::raw()` -> entry index for live object keys, valid while
    /// [`Self::object_epoch`] matches `Interp::gc_epoch`.
    pub object_buckets: std::collections::HashMap<u32, usize>,
    /// Monotonic GC epoch at which [`Self::object_buckets`] was built.
    pub object_epoch: u64,
}

/// One `[[MapData]]` record (ECMA-262 §24.1.1.1). An empty record keeps its index.
#[derive(Debug)]
pub(crate) struct MapEntry {
    /// Key. `undefined` when [`Self::empty`].
    pub key: Slot,
    /// Value. `undefined` when [`Self::empty`].
    pub value: Slot,
    /// Spec empty slot. Iteration skips it; the index stays put.
    pub empty: bool,
}

/// One pending promise reaction (ECMA-262 §27.2.1.2). The reaction type is
/// implicit in whether the containing promise stores it in its fulfill or reject
/// reaction list.
#[derive(Debug)]
pub(crate) struct PromiseReaction {
    /// Job callback function, or `undefined` when the spec handler is empty.
    pub handler: Slot,
    /// Internal object holding the derived promise and its resolve/reject functions.
    pub capability: GcField<JsCell>,
}

/// Environment binding.
#[derive(Debug)]
pub(crate) struct Binding {
    /// Name.
    pub name: Name,
    /// [`BIND_VAR`], [`BIND_LET`], or [`BIND_CONST`].
    pub kind: u8,
    /// `const` is not mutable.
    pub mutable: bool,
    /// False while a `let` or `const` is in the temporal dead zone.
    pub initialized: bool,
    /// Delete of an unqualified reference removes the binding. True only for
    /// eval-instantiated declarations, which are created deletable
    /// (ECMA-262 §19.2.1.1 CreateMutableBinding with D = true).
    pub deletable: bool,
    /// Value.
    pub slot: Slot,
    /// Target environment of a [`BIND_IMPORT`] binding. Null for local bindings.
    pub alias_env: GcField<JsCell>,
    /// Binding index in [`Self::alias_env`].
    pub alias_index: u32,
}

/// Lazy `O(1)` lookup index for own properties on cells with many properties.
#[derive(Debug, Default)]
pub(crate) struct PropIndex {
    str_keys: HashMap<Name, usize>,
    sym_keys: HashMap<u32, usize>,
}

/// Lazy `O(1)` lookup index for environment bindings on scopes with many bindings.
#[derive(Debug, Default)]
pub(crate) struct BindingIndex {
    names: HashMap<Name, usize>,
}

/// Maximum gap allowed when growing the dense array backing [`ElementTable`].
/// Larger jumps land in `sparse` so sparse arrays (`a[1e9] = 1`) use O(1) memory.
const DENSE_GAP_LIMIT: usize = 64;
/// Upper bound on dense element storage length before spilling to `sparse`.
pub(crate) const DENSE_MAX_LEN: usize = 1_048_576;

/// Indexed element table boxed off [`JsCell`] so non-array cells keep their
/// nursery footprint compact.
///
/// Spec: ECMA-262 §10.4.2 (Array exotic objects). Contiguous dense indices
/// `0..dense.len()` live in a `VecDeque<Option<Element>>` for O(1) lookup,
/// O(1) amortized `shift`/`unshift`, and cache-local GC scanning, while sparse
/// indices `>= dense.len()` live in a sorted `BTreeMap<u32, Element>`.
/// Invariant: every key in `sparse` is strictly `>= dense.len() as u32`.
#[derive(Debug, Default)]
pub(crate) struct ElementTable {
    dense: VecDeque<Option<Element>>,
    sparse: BTreeMap<u32, Element>,
    dense_special: bool,
}

impl ElementTable {
    /// Look up element at `index` in O(1) for dense arrays.
    #[inline]
    #[must_use]
    pub(crate) fn get(&self, index: u32) -> Option<&Element> {
        let idx = index as usize;
        if let Some(slot) = self.dense.get(idx) {
            return slot.as_ref();
        }
        if self.sparse.is_empty() {
            return None;
        }
        self.sparse.get(&index)
    }

    /// Look up or insert a default element at `index`.
    #[inline]
    pub(crate) fn get_or_insert_default(&mut self, index: u32) -> &mut Element {
        let idx = index as usize;
        if idx < self.dense.len() {
            return self.dense[idx].get_or_insert_with(Element::default);
        }
        if idx < DENSE_MAX_LEN && idx <= self.dense.len().saturating_add(DENSE_GAP_LIMIT) {
            self.grow_dense_to(idx + 1);
            return self.dense[idx].get_or_insert_with(Element::default);
        }
        self.sparse.entry(index).or_default()
    }

    /// Insert or replace an element at `index`.
    #[inline]
    pub(crate) fn insert(&mut self, index: u32, element: Element) {
        let idx = index as usize;
        if idx < self.dense.len() {
            if !element.is_plain_data() {
                self.dense_special = true;
            }
            self.dense[idx] = Some(element);
            return;
        }
        if idx < DENSE_MAX_LEN && idx <= self.dense.len().saturating_add(DENSE_GAP_LIMIT) {
            if !element.is_plain_data() {
                self.dense_special = true;
            }
            self.grow_dense_to(idx + 1);
            self.dense[idx] = Some(element);
            return;
        }
        self.sparse.insert(index, element);
    }

    /// Marks dense storage as potentially containing non-default element attributes.
    #[inline]
    pub(crate) fn mark_dense_special(&mut self) {
        self.dense_special = true;
    }

    /// True when all elements live in `dense` with default data attributes and `dense.len() <= len`.
    #[inline]
    #[must_use]
    pub(crate) fn is_dense_plain(&self, len: usize) -> bool {
        self.sparse.is_empty() && !self.dense_special && self.dense.len() <= len
    }

    /// Number of slots currently tracked in dense storage (including leading/interior holes).
    #[inline]
    #[must_use]
    pub(crate) fn dense_len(&self) -> usize {
        self.dense.len()
    }

    /// Borrow the dense slot at `index`, if present.
    #[inline]
    #[must_use]
    pub(crate) fn dense_get(&self, index: usize) -> Option<&Element> {
        self.dense.get(index).and_then(Option::as_ref)
    }

    /// Removes index 0 from plain dense storage in O(1) amortized time.
    pub(crate) fn pop_front_dense(&mut self) -> Option<Element> {
        let removed = self.dense.pop_front().flatten();
        while matches!(self.dense.back(), Some(None)) {
            self.dense.pop_back();
        }
        if self.dense.is_empty() {
            self.dense_special = false;
        }
        removed
    }

    /// Prepends plain data elements (given in reverse order so the first yielded lands at index 0).
    pub(crate) fn push_front_dense_rev(&mut self, values: impl Iterator<Item = Element>) {
        for element in values {
            if !element.is_plain_data() {
                self.dense_special = true;
            }
            self.dense.push_front(Some(element));
        }
    }

    /// Replaces `start..end` inside plain dense storage with `insert`, trimming trailing holes.
    pub(crate) fn splice_dense(
        &mut self,
        start: usize,
        delete_end: usize,
        insert: impl IntoIterator<Item = Option<Element>>,
    ) {
        let s = start.min(self.dense.len());
        let e = delete_end.min(self.dense.len()).max(s);
        if s == 0 && e == 1 && start == 0 {
            let mut iter = insert.into_iter();
            let Some(first) = iter.next() else {
                let _ = self.pop_front_dense();
                return;
            };
            let rest: Vec<_> = self.dense.drain(1..).collect();
            self.dense.clear();
            self.dense.push_back(first);
            self.dense.extend(iter);
            self.dense.extend(rest);
        } else {
            let tail: Vec<_> = self.dense.drain(e..).collect();
            self.dense.truncate(s);
            if start > self.dense.len() {
                self.dense.resize_with(start, || None);
            }
            self.dense.extend(insert);
            self.dense.extend(tail);
        }
        while matches!(self.dense.back(), Some(None)) {
            self.dense.pop_back();
        }
        if self.dense.is_empty() {
            self.dense_special = false;
        }
    }

    /// Remove any element at `index`.
    #[inline]
    pub(crate) fn remove(&mut self, index: u32) -> Option<Element> {
        let idx = index as usize;
        if idx < self.dense.len() {
            let removed = self.dense[idx].take();
            while matches!(self.dense.back(), Some(None)) {
                self.dense.pop_back();
            }
            if self.dense.is_empty() {
                self.dense_special = false;
            }
            return removed;
        }
        self.sparse.remove(&index)
    }

    /// True when no elements are stored in either dense or sparse storage.
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.sparse.is_empty() && self.dense.iter().all(Option::is_none)
    }

    /// Number of present elements across dense and sparse storage.
    #[must_use]
    pub(crate) fn present_len(&self) -> usize {
        self.dense.iter().filter(|slot| slot.is_some()).count() + self.sparse.len()
    }

    /// Present indices in strict ascending order.
    #[must_use]
    pub(crate) fn keys_vec(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.dense.len() + self.sparse.len());
        for (idx, slot) in self.dense.iter().enumerate() {
            if slot.is_some()
                && let Ok(index) = u32::try_from(idx)
            {
                out.push(index);
            }
        }
        out.extend(self.sparse.keys().copied());
        out
    }

    /// Visits all `(index, &Element)` pairs in strict ascending index order.
    pub(crate) fn for_each_in_order(&self, mut f: impl FnMut(u32, &Element)) {
        for (idx, slot) in self.dense.iter().enumerate() {
            if let Some(element) = slot
                && let Ok(index) = u32::try_from(idx)
            {
                f(index, element);
            }
        }
        for (&index, element) in &self.sparse {
            f(index, element);
        }
    }

    /// Smallest present index in `start..end_excl`, if any.
    #[must_use]
    pub(crate) fn next_in_range(&self, start: u32, end_excl: u32) -> Option<u32> {
        if start >= end_excl {
            return None;
        }
        let dense_start = (start as usize).min(self.dense.len());
        let dense_end = (end_excl as usize).min(self.dense.len());
        for idx in dense_start..dense_end {
            if self.dense[idx].is_some()
                && let Ok(index) = u32::try_from(idx)
            {
                return Some(index);
            }
        }
        if self.sparse.is_empty() {
            return None;
        }
        self.sparse
            .range(start..end_excl)
            .next()
            .map(|(&index, _)| index)
    }

    /// Smallest present index `>= start`, if any.
    #[must_use]
    pub(crate) fn next_from(&self, start: u32) -> Option<u32> {
        let dense_start = (start as usize).min(self.dense.len());
        for idx in dense_start..self.dense.len() {
            if self.dense[idx].is_some()
                && let Ok(index) = u32::try_from(idx)
            {
                return Some(index);
            }
        }
        if self.sparse.is_empty() {
            return None;
        }
        self.sparse.range(start..).next().map(|(&index, _)| index)
    }

    /// Largest present index `<= max`, if any.
    #[must_use]
    pub(crate) fn prev_at_most(&self, max: u32) -> Option<u32> {
        if !self.sparse.is_empty()
            && let Some((&index, _)) = self.sparse.range(..=max).next_back()
        {
            return Some(index);
        }
        if self.dense.is_empty() {
            return None;
        }
        let top = (max as usize).min(self.dense.len() - 1);
        for idx in (0..=top).rev() {
            if self.dense[idx].is_some()
                && let Ok(index) = u32::try_from(idx)
            {
                return Some(index);
            }
        }
        None
    }

    /// Grows `dense` to `new_len`, absorbing any `sparse` keys `< new_len` so
    /// the disjointness invariant (`sparse` keys `>= dense.len()`) holds.
    fn grow_dense_to(&mut self, new_len: usize) {
        self.dense.resize_with(new_len, || None);
        if self.sparse.is_empty() {
            return;
        }
        let Ok(limit) = u32::try_from(new_len) else {
            return;
        };
        let to_move: Vec<u32> = self
            .sparse
            .range(..limit)
            .map(|(&index, _)| index)
            .collect();
        for index in to_move {
            if let Some(element) = self.sparse.remove(&index) {
                if !element.is_plain_data() {
                    self.dense_special = true;
                }
                self.dense[index as usize] = Some(element);
            }
        }
    }
}

/// Environment binding storage boxed off [`JsCell`] so non-environment cells
/// keep the nursery footprint compact.
#[derive(Debug, Default)]
pub(crate) struct EnvBindings {
    pub list: Vec<Binding>,
    index: Option<BindingIndex>,
}

/// Rare-kind storage boxed off [`JsCell`] so hot objects (strings, ordinary
/// objects, arrays, functions, environments, DOM wrappers) stay compact in the
/// nursery and skip scanning unused fields during GC.
#[derive(Debug)]
pub(crate) struct CellExtra {
    /// RegExp flags source, Intl Segmenter table, or cached CSS sheet text.
    flags: String,
    /// Enumerated keys for `for-in`, iterator state, Intl slots, or DOM handles.
    keys: Vec<String>,
    /// Arrow-captured `this` bits.
    captured_this_imm: u64,
    /// Arrow-captured `this` object.
    captured_this: GcField<JsCell>,
    /// Arrow-captured `new.target` bits.
    captured_target_imm: u64,
    /// Arrow-captured `new.target` object.
    captured_target: GcField<JsCell>,
    /// Constructor function an arrow's `super()` must invoke. Lexical, so it
    /// survives after the constructor frame is gone (ECMA-262 §13.3.7.1).
    captured_ctor: GcField<JsCell>,
    /// `[[MapData]]` in insertion order. Empty on every other kind.
    entries: Vec<MapEntry>,
    /// Lazy O(1) hash index over [`Self::entries`] for `Map`/`Set` lookups.
    entry_index: Option<Box<MapHashIndex>>,
    /// RegExp `lastIndex`. A data property holds whatever value was assigned
    /// — coercion to a length happens only when a matcher reads it — so the
    /// slot keeps the raw value (ECMA-262 §22.2.7.2 step 4).
    regexp_last: Slot,
    /// Promise `[[PromiseResult]]` (ECMA-262 §27.2).
    promise_result: Slot,
    /// Promise `[[PromiseFulfillReactions]]`, in FIFO order.
    promise_fulfill_reactions: Vec<PromiseReaction>,
    /// Promise `[[PromiseRejectReactions]]`, in FIFO order.
    promise_reject_reactions: Vec<PromiseReaction>,
    /// PromiseCapability `[[Resolve]]` storage (ECMA-262 §27.2.1.1).
    capability_resolve: Slot,
    /// PromiseCapability `[[Reject]]` storage (ECMA-262 §27.2.1.1).
    capability_reject: Slot,
    /// UTF-16 code units of a string that is not valid Unicode. Empty means
    /// `text` is the canonical scalar content and `encode_utf16` is exact.
    /// Lone surrogates cannot live in a Rust `String` (ECMA-262 §6.1.4).
    code_units: Vec<u16>,
    /// The Temporal internal slots of a [`KIND_TEMPORAL`] object. The value
    /// owns no GC edges, so tracing has nothing to visit here.
    temporal: Option<Box<crate::temporal::TemporalSlot>>,
    /// The members of a live DOM collection at one tree version. Node handles
    /// only, so tracing has nothing to visit here.
    snapshot: Option<Box<CollectionSnapshot>>,
}

impl CellExtra {
    /// The remembered members of a live collection.
    pub(crate) fn snapshot(&self) -> Option<&CollectionSnapshot> {
        self.snapshot.as_deref()
    }

    pub(crate) fn set_snapshot(&mut self, snapshot: Option<Box<CollectionSnapshot>>) {
        self.snapshot = snapshot;
    }

    edge_accessors! {
        /// Promise result, or the value captured by an internal closure.
        promise_result: Slot;
        /// Capability resolve function.
        capability_resolve: Slot;
    }

    edge_mut_accessors! {
        /// Captured `this` edge, in place.
        captured_this, captured_this_mut: GcField<JsCell>;
        /// RegExp `lastIndex` value, in place.
        regexp_last, regexp_last_mut: Slot;
        /// Promise result, in place.
        promise_result, promise_result_mut: Slot;
        /// Capability resolve function, in place.
        capability_resolve, capability_resolve_mut: Slot;
        /// Capability reject function, in place.
        capability_reject, capability_reject_mut: Slot;
        /// Map and Set entries in insertion order, in place.
        entries, entries_mut: Vec<MapEntry>;
        /// Auxiliary string slots, in place.
        keys, keys_mut: Vec<String>;
        /// Exact UTF-16 code units, in place.
        code_units, code_units_mut: Vec<u16>;
        /// Fulfillment reactions, in place.
        promise_fulfill_reactions, promise_fulfill_reactions_mut: Vec<PromiseReaction>;
        /// Rejection reactions, in place.
        promise_reject_reactions, promise_reject_reactions_mut: Vec<PromiseReaction>;
    }

    setters! {
        /// NaN-box bits of the captured `this`.
        captured_this_imm, set_captured_this_imm: u64;
        /// Captured `this` edge.
        captured_this, set_captured_this: GcField<JsCell>;
        /// NaN-box bits of the captured `new.target`.
        captured_target_imm, set_captured_target_imm: u64;
        /// Captured `new.target` edge.
        captured_target, set_captured_target: GcField<JsCell>;
        /// Captured active constructor edge.
        captured_ctor, set_captured_ctor: GcField<JsCell>;
        /// RegExp flags, or the secondary text of a platform object.
        flags, set_flags: String;
        /// Auxiliary string slots.
        keys, set_keys: Vec<String>;
        /// Map and Set entries in insertion order.
        entries, set_entries: Vec<MapEntry>;
        /// Exact UTF-16 code units of a string with unpaired surrogates.
        code_units, set_code_units: Vec<u16>;
        /// Temporal value slot.
        temporal, set_temporal: Option<Box<crate::temporal::TemporalSlot>>;
    }

    /// Copies RegExp flags, or the secondary text, into the existing storage.
    #[inline]
    pub(crate) fn assign_flags(&mut self, value: &str) {
        value.clone_into(&mut self.flags);
    }

    /// Lazy Map/Set lookup index.
    #[inline]
    #[must_use]
    pub(crate) fn entry_index(&self) -> Option<&MapHashIndex> {
        self.entry_index.as_deref()
    }

    /// Lookup index, created empty on first use.
    #[inline]
    pub(crate) fn entry_index_or_default(&mut self) -> &mut MapHashIndex {
        self.entry_index.get_or_insert_default()
    }

    /// Drops the lookup index after an edit that moved entries.
    #[inline]
    pub(crate) fn clear_entry_index(&mut self) {
        self.entry_index = None;
    }

    /// Entries together with their lookup index, for repairing the index in place.
    #[inline]
    pub(crate) fn entries_with_index_mut(&mut self) -> (&[MapEntry], Option<&mut MapHashIndex>) {
        (&self.entries, self.entry_index.as_deref_mut())
    }

    /// Fulfillment reactions of a pending promise.
    #[inline]
    #[must_use]
    pub(crate) fn promise_fulfill_reactions(&self) -> &[PromiseReaction] {
        &self.promise_fulfill_reactions
    }

    /// Rejection reactions of a pending promise.
    #[inline]
    #[must_use]
    pub(crate) fn promise_reject_reactions(&self) -> &[PromiseReaction] {
        &self.promise_reject_reactions
    }

    /// Temporal value slot.
    #[inline]
    #[must_use]
    pub(crate) fn temporal(&self) -> Option<&crate::temporal::TemporalSlot> {
        self.temporal.as_deref()
    }

    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            flags: String::new(),
            keys: Vec::new(),
            captured_this_imm: value::undef(),
            captured_this: GcField::null(),
            captured_target_imm: value::undef(),
            captured_target: GcField::null(),
            captured_ctor: GcField::null(),
            entries: Vec::new(),
            entry_index: None,
            regexp_last: Slot::imm(value::float_bits(0.0)),
            promise_result: Slot::undef(),
            promise_fulfill_reactions: Vec::new(),
            promise_reject_reactions: Vec::new(),
            capability_resolve: Slot::undef(),
            capability_reject: Slot::undef(),
            code_units: Vec::new(),
            temporal: None,
            snapshot: None,
        }
    }
}

const INDEX_THRESHOLD: usize = 16;

/// JavaScript object, environment, or primitive box allocated in the cage.
#[derive(Debug)]
pub(crate) struct JsCell {
    /// [`KIND_ORDINARY`] and the other kind tags.
    kind: u8,
    /// `[[Extensible]]`.
    extensible: bool,
    /// Strict function.
    strict: bool,
    /// Arrow function.
    arrow: bool,
    /// `[[Construct]]` is present.
    constructable: bool,
    /// Derived constructor.
    derived: bool,
    /// Class constructor — never callable without `new` (ECMA-262 §15.7.1).
    class_ctor: bool,
    /// `with` environment.
    with_obj: bool,
    /// Iterator exhausted.
    iter_done: bool,
    /// A function's initial virtual `name` own property has been deleted.
    fn_name_deleted: bool,
    /// `JSON.rawJSON` brand — the object serializes as its raw JSON text.
    raw_json: bool,
    /// Immutable backing-store buffers (`transferToImmutable`): writes gate
    /// on this bit exactly as IsImmutableBuffer requires.
    immutable: bool,
    /// Native function id. Zero is a bytecode function.
    native_id: u32,
    /// Bytecode function index.
    func_id: u32,
    /// Boxed BigInt index, or a [`KIND_ITER`] cursor kind (`0`, [`ITER_MAP_KEY`]).
    primitive_id: u32,
    /// Iterator cursor.
    iter_index: u32,
    /// Array length, or `Function.length`.
    length: f64,
    /// Writable attribute of an array length property. Other kinds keep the default.
    length_writable: bool,
    /// RegExp `lastIndex` writability — the value lives in `extra.regexp_last`, so
    /// its attribute mutations need a dedicated bit.
    regexp_li_writable: bool,
    /// Boxed number.
    number: f64,
    /// Function name, error name, or binding name cache.
    name: String,
    /// String contents, error message, or regexp source.
    text: String,
    /// Exact source text of the production that created this function
    /// (`[[SourceText]]`, ECMA-262 §20.2.3.5), shared with the compiled
    /// function and every other closure over it. `None` for built-ins, bound
    /// functions, other engine-made callables, and every non-function cell.
    source_text: Option<SourceText>,
    /// `[[Prototype]]`.
    proto: GcField<JsCell>,
    /// Own string and symbol properties, in insertion order.
    props: Vec<Prop>,
    /// Lazy hash index for [`Self::props`], built once `props.len() >= 16`.
    prop_index: Option<Box<PropIndex>>,
    /// Array-index elements, lazily boxed on first indexed property write.
    elements: Option<Box<ElementTable>>,
    /// Captured environment for a closure.
    env: GcField<JsCell>,
    /// `[[HomeObject]]`.
    home: GcField<JsCell>,
    /// Outer environment.
    parent: GcField<JsCell>,
    /// `with` object, iterator target, or related object.
    target: GcField<JsCell>,
    /// The realm-global object captured at function creation — the
    /// GetFunctionRealm identity for prototype fallback resolution.
    realm: GcField<JsCell>,
    /// Environment bindings (`KIND_ENV` only), lazily boxed on first binding.
    env_bindings: Option<Box<EnvBindings>>,
    /// Rare-kind storage (RegExp, Promise, Map/Set, arrow captures, lone
    /// surrogates, Temporal, iterators, etc.), allocated lazily on demand.
    extra: Option<Box<CellExtra>>,
}

impl JsCell {
    scalar_accessors! {
        /// `[[Extensible]]`.
        extensible, set_extensible: bool;
        /// Strict function, or resizable buffer.
        strict, set_strict: bool;
        /// Arrow function.
        arrow, set_arrow: bool;
        /// `[[Construct]]` is present.
        constructable, set_constructable: bool;
        /// Derived constructor.
        derived, set_derived: bool;
        /// Class constructor, never callable without `new`.
        class_ctor, set_class_ctor: bool;
        /// `with` environment.
        with_obj, set_with_obj: bool;
        /// Iterator exhausted, or a kind-specific latch.
        iter_done, set_iter_done: bool;
        /// The initial virtual `name` property was deleted.
        fn_name_deleted, set_fn_name_deleted: bool;
        /// `JSON.rawJSON` brand.
        raw_json, set_raw_json: bool;
        /// Immutable backing-store buffer.
        immutable, set_immutable: bool;
        /// Native function id. Zero is a bytecode function.
        native_id, set_native_id: u32;
        /// Bytecode function index.
        func_id, set_func_id: u32;
        /// Primitive index or kind-specific id.
        primitive_id, set_primitive_id: u32;
        /// Iterator cursor.
        iter_index, set_iter_index: u32;
        /// Array length, or `Function.length`.
        length, set_length: f64;
        /// `[[Writable]]` of an array `length`.
        length_writable, set_length_writable: bool;
        /// `[[Writable]]` of a RegExp `lastIndex`.
        regexp_li_writable, set_regexp_li_writable: bool;
        /// Boxed number.
        number, set_number: f64;
    }

    edge_accessors! {
        /// `[[Prototype]]`.
        proto: GcField<JsCell>;
        /// Captured closure environment.
        env: GcField<JsCell>;
        /// `[[HomeObject]]`.
        home: GcField<JsCell>;
        /// Outer environment.
        parent: GcField<JsCell>;
        /// `with` object, iterator target, or related object.
        target: GcField<JsCell>;
        /// Realm global captured at function creation.
        realm: GcField<JsCell>;
    }

    setters! {
        /// `[[Prototype]]`.
        proto, set_proto: GcField<JsCell>;
        /// Captured closure environment.
        env, set_env: GcField<JsCell>;
        /// `[[HomeObject]]`.
        home, set_home: GcField<JsCell>;
        /// Outer environment.
        parent, set_parent: GcField<JsCell>;
        /// `with` object, iterator target, or related object.
        target, set_target: GcField<JsCell>;
        /// Realm global captured at function creation.
        realm, set_realm: GcField<JsCell>;
        /// `[[SourceText]]` of a source-defined function.
        source_text, set_source_text: Option<SourceText>;
    }

    edge_mut_accessors! {
        /// Captured closure environment, in place.
        env, env_mut: GcField<JsCell>;
        /// Outer environment, in place.
        parent, parent_mut: GcField<JsCell>;
        /// `with` object, iterator target, or related object, in place.
        target, target_mut: GcField<JsCell>;
    }

    text_accessors! {
        /// Function name, error name, or binding name cache.
        name, set_name, assign_name;
        /// String contents, error message, or regexp source.
        text, set_text, assign_text;
    }

    /// Kind tag, one of the `KIND_*` constants. A cell never changes kind.
    #[inline]
    #[must_use]
    pub(crate) const fn kind(&self) -> u8 {
        self.kind
    }

    /// Own string and symbol properties, in insertion order.
    #[inline]
    #[must_use]
    pub(crate) fn props(&self) -> &[Prop] {
        &self.props
    }

    /// Own properties for in-place edits. Adding, removing, or renaming one goes
    /// through [`Self::push_prop`], [`Self::remove_prop`], or [`Self::retain_props`]
    /// so the lookup index stays correct.
    #[inline]
    pub(crate) fn props_mut(&mut self) -> &mut [Prop] {
        &mut self.props
    }

    /// True once own properties have a hash index.
    #[inline]
    #[must_use]
    pub(crate) const fn has_prop_index(&self) -> bool {
        self.prop_index.is_some()
    }

    /// `[[SourceText]]` of a source-defined function.
    #[inline]
    #[must_use]
    pub(crate) const fn source_text(&self) -> Option<&SourceText> {
        self.source_text.as_ref()
    }

    /// Borrow rare-kind storage mutably without allocating it.
    #[inline]
    pub(crate) fn allocated_extra_mut(&mut self) -> Option<&mut CellExtra> {
        self.extra.as_deref_mut()
    }

    /// Extensible ordinary object with a null prototype.
    #[must_use]
    pub(crate) fn ordinary() -> Self {
        Self::blank(KIND_ORDINARY)
    }

    /// Identity of this cell's own property layout, for the JIT's property
    /// inline caches (SPEC.md §14, Tier 1 property templates).
    ///
    /// The id covers every input the *ordinary* own-property fast path depends
    /// on: the object kind and the ordered own property list with each
    /// property's key and `[[Writable]]` / `[[Enumerable]]` /
    /// `[[Configurable]]` / accessor state. `[[Prototype]]` is not included.
    /// That fast path never walks it (a missing own name bails to Tier 0), and
    /// the prototype's compressed pointer changes when the cage relocates the
    /// object, which would split one layout into a new shape on every move.
    /// Two cells with the same id have the same own slot layout, so a cache
    /// may reuse the slot index it recorded for the other one. Because it
    /// hashes the layout rather than interning it, a collision cannot make a
    /// cache wrong: a cache revalidates the recorded slot's key and attribute
    /// bits before it reads or writes, and treats a disagreement as a fresh
    /// lookup. The only cost of a collision is a spurious hit.
    #[must_use]
    pub(crate) fn layout_id(&self) -> u64 {
        let mut hash = FNV_OFFSET;
        Self::mix(&mut hash, &[self.kind]);
        let count = u32::try_from(self.props.len()).unwrap_or(u32::MAX);
        Self::mix(&mut hash, &count.to_le_bytes());
        for prop in &self.props {
            match &prop.key {
                Key::Str(text) => {
                    Self::mix(&mut hash, &[1]);
                    let length = u32::try_from(text.len()).unwrap_or(u32::MAX);
                    Self::mix(&mut hash, &length.to_le_bytes());
                    Self::mix(&mut hash, text.as_bytes());
                }
                Key::Sym(id) => {
                    Self::mix(&mut hash, &[2]);
                    Self::mix(&mut hash, &id.to_le_bytes());
                }
            }
            let flags = u8::from(prop.accessor)
                | (u8::from(prop.writable) << 1)
                | (u8::from(prop.enumerable) << 2)
                | (u8::from(prop.configurable) << 3);
            Self::mix(&mut hash, &[flags]);
        }
        hash
    }

    /// FNV-1a over `bytes`: cheap, deterministic, and independent of `std`'s
    /// per-process hash keys, so a cache entry's id is stable for a layout.
    fn mix(hash: &mut u64, bytes: &[u8]) {
        for byte in bytes {
            *hash ^= u64::from(*byte);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    /// Blank cell of `kind`.
    #[must_use]
    pub(crate) fn blank(kind: u8) -> Self {
        Self {
            kind,
            extensible: true,
            strict: false,
            arrow: false,
            constructable: false,
            derived: false,
            class_ctor: false,
            with_obj: false,
            iter_done: false,
            fn_name_deleted: false,
            raw_json: false,
            immutable: false,
            native_id: 0,
            func_id: 0,
            primitive_id: 0,
            iter_index: 0,
            length: 0.0,
            length_writable: true,
            regexp_li_writable: true,
            number: 0.0,
            name: String::new(),
            text: String::new(),
            source_text: None,
            proto: GcField::null(),
            props: Vec::new(),
            prop_index: None,
            elements: None,
            env: GcField::null(),
            home: GcField::null(),
            parent: GcField::null(),
            target: GcField::null(),
            realm: GcField::null(),
            env_bindings: None,
            extra: None,
        }
    }

    /// Borrow rare-kind storage if allocated.
    #[inline]
    #[must_use]
    pub(crate) fn extra(&self) -> Option<&CellExtra> {
        self.extra.as_deref()
    }

    /// Borrow rare-kind storage mutably, allocating on first access.
    #[inline]
    pub(crate) fn extra_mut(&mut self) -> &mut CellExtra {
        self.extra.get_or_insert_with(|| Box::new(CellExtra::new()))
    }

    /// Read `flags` without allocating [`CellExtra`].
    #[inline]
    #[must_use]
    pub(crate) fn flags_str(&self) -> &str {
        self.extra.as_deref().map_or("", |e| e.flags.as_str())
    }

    /// Read `keys` without allocating [`CellExtra`].
    #[inline]
    #[must_use]
    pub(crate) fn keys_slice(&self) -> &[String] {
        self.extra.as_deref().map_or(&[], |e| e.keys.as_slice())
    }

    /// Read `entries` without allocating [`CellExtra`].
    #[inline]
    #[must_use]
    pub(crate) fn entries_slice(&self) -> &[MapEntry] {
        self.extra.as_deref().map_or(&[], |e| e.entries.as_slice())
    }

    /// Read `code_units` without allocating [`CellExtra`].
    #[inline]
    #[must_use]
    pub(crate) fn code_units_slice(&self) -> &[u16] {
        self.extra
            .as_deref()
            .map_or(&[], |e| e.code_units.as_slice())
    }

    /// Whether the cell is a primitive String rather than a String wrapper
    /// object (ECMA-262 §6.1.4, §10.4.3).
    #[inline]
    #[must_use]
    pub(crate) fn is_primitive_string(&self) -> bool {
        self.kind == KIND_STRING && !self.derived && !self.extensible
    }

    /// The text of a string cell, unless the text may only approximate the
    /// string's code units.
    ///
    /// A string with unpaired surrogates keeps its units beside a copy of the
    /// text in which each one became U+FFFD. That replacement takes three
    /// bytes, so as many bytes as units means that the text is ASCII and exact.
    #[inline]
    #[must_use]
    pub(crate) fn exact_text(&self) -> Option<&str> {
        let units = self.code_units_slice().len();
        (units == 0 || units == self.text.len()).then_some(self.text.as_str())
    }

    /// Borrow indexed elements table if allocated.
    #[inline]
    #[must_use]
    pub(crate) fn elements_map(&self) -> Option<&ElementTable> {
        self.elements.as_deref()
    }

    /// Borrow indexed elements table mutably without allocating if absent.
    #[inline]
    pub(crate) fn elements_map_mut_opt(&mut self) -> Option<&mut ElementTable> {
        self.elements.as_deref_mut()
    }

    /// Borrow indexed elements table mutably, allocating on first write.
    #[inline]
    pub(crate) fn elements_map_mut(&mut self) -> &mut ElementTable {
        self.elements
            .get_or_insert_with(|| Box::new(ElementTable::default()))
    }

    /// True when no indexed elements are stored.
    #[inline]
    #[must_use]
    pub(crate) fn elements_is_empty(&self) -> bool {
        self.elements.as_deref().is_none_or(ElementTable::is_empty)
    }

    /// Read environment bindings without allocating [`EnvBindings`].
    #[inline]
    #[must_use]
    pub(crate) fn bindings_slice(&self) -> &[Binding] {
        self.env_bindings
            .as_deref()
            .map_or(&[], |b| b.list.as_slice())
    }

    /// Mutable access to existing environment bindings without allocating.
    #[inline]
    pub(crate) fn bindings_slice_mut(&mut self) -> &mut [Binding] {
        self.env_bindings
            .as_deref_mut()
            .map_or(&mut [], |b| b.list.as_mut_slice())
    }

    /// Borrow `extra.captured_this` edge, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn captured_this_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra.as_deref().map_or(&NULL, |e| &e.captured_this)
    }

    /// Borrow `extra.captured_target` edge, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn captured_target_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra.as_deref().map_or(&NULL, |e| &e.captured_target)
    }

    /// Borrow `extra.captured_ctor` edge, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn captured_ctor_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra.as_deref().map_or(&NULL, |e| &e.captured_ctor)
    }

    /// Borrow `extra.regexp_last.edge`, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn regexp_last_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra.as_deref().map_or(&NULL, |e| &e.regexp_last.edge)
    }

    /// Borrow `extra.promise_result.edge`, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn promise_result_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra
            .as_deref()
            .map_or(&NULL, |e| &e.promise_result.edge)
    }

    /// Borrow `extra.capability_resolve.edge`, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn capability_resolve_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra
            .as_deref()
            .map_or(&NULL, |e| &e.capability_resolve.edge)
    }

    /// Borrow `extra.capability_reject.edge`, or a null field when `extra` is absent.
    #[inline]
    #[must_use]
    pub(crate) fn capability_reject_field(&self) -> &GcField<JsCell> {
        static NULL: GcField<JsCell> = GcField::null();
        self.extra
            .as_deref()
            .map_or(&NULL, |e| &e.capability_reject.edge)
    }

    /// Read `extra.captured_this_imm`, defaulting to `undefined`.
    #[inline]
    #[must_use]
    pub(crate) fn captured_this_imm(&self) -> u64 {
        self.extra
            .as_deref()
            .map_or_else(value::undef, |e| e.captured_this_imm)
    }

    /// Read `extra.captured_target_imm`, defaulting to `undefined`.
    #[inline]
    #[must_use]
    pub(crate) fn captured_target_imm(&self) -> u64 {
        self.extra
            .as_deref()
            .map_or_else(value::undef, |e| e.captured_target_imm)
    }

    /// Read `extra.regexp_last.imm`, defaulting to `0.0`.
    #[inline]
    #[must_use]
    pub(crate) fn regexp_last_imm(&self) -> u64 {
        self.extra
            .as_deref()
            .map_or_else(|| value::float_bits(0.0), |e| e.regexp_last.imm)
    }

    /// Read `extra.promise_result.imm`, defaulting to `undefined`.
    #[inline]
    #[must_use]
    pub(crate) fn promise_result_imm(&self) -> u64 {
        self.extra
            .as_deref()
            .map_or_else(value::undef, |e| e.promise_result.imm)
    }

    /// Read `extra.capability_resolve.imm`, defaulting to `undefined`.
    #[inline]
    #[must_use]
    pub(crate) fn capability_resolve_imm(&self) -> u64 {
        self.extra
            .as_deref()
            .map_or_else(value::undef, |e| e.capability_resolve.imm)
    }

    /// Read `extra.capability_reject.imm`, defaulting to `undefined`.
    #[inline]
    #[must_use]
    pub(crate) fn capability_reject_imm(&self) -> u64 {
        self.extra
            .as_deref()
            .map_or_else(value::undef, |e| e.capability_reject.imm)
    }

    /// `O(1)` own string-property slot lookup when indexed, linear scan on small objects.
    #[inline]
    #[must_use]
    pub(crate) fn prop_pos_name(&self, key: &Name) -> Option<usize> {
        if let Some(index) = &self.prop_index {
            return index.str_keys.get(key).copied();
        }
        self.props
            .iter()
            .position(|prop| matches!(&prop.key, Key::Str(found) if found == key))
    }

    /// [`Self::prop_pos_name`] for a key that is not held as a [`Name`].
    #[inline]
    #[must_use]
    pub(crate) fn prop_pos_str(&self, key: &str) -> Option<usize> {
        if let Some(index) = &self.prop_index {
            return index.str_keys.get(key.as_bytes()).copied();
        }
        self.props
            .iter()
            .position(|prop| matches!(&prop.key, Key::Str(found) if found == key))
    }

    /// `O(1)` own symbol-property slot lookup when indexed, linear scan on small objects.
    #[inline]
    #[must_use]
    pub(crate) fn prop_pos_sym(&self, sym: u32) -> Option<usize> {
        if let Some(index) = &self.prop_index {
            return index.sym_keys.get(&sym).copied();
        }
        self.props
            .iter()
            .position(|prop| matches!(&prop.key, Key::Sym(found) if *found == sym))
    }

    /// Appends an own property and keeps [`Self::prop_index`] synchronized.
    pub(crate) fn push_prop(&mut self, prop: Prop) {
        let pos = self.props.len();
        if let Some(index) = &mut self.prop_index {
            match &prop.key {
                Key::Str(name) => {
                    index.str_keys.insert(name.clone(), pos);
                }
                Key::Sym(sym) => {
                    index.sym_keys.insert(*sym, pos);
                }
            }
            self.props.push(prop);
        } else {
            self.props.push(prop);
            if self.props.len() >= INDEX_THRESHOLD {
                self.rebuild_prop_index();
            }
        }
    }

    /// Removes the own property at `index` and keeps [`Self::prop_index`] synchronized.
    pub(crate) fn remove_prop(&mut self, index: usize) -> Prop {
        let removed = self.props.remove(index);
        if self.prop_index.is_some() {
            if self.props.len() < INDEX_THRESHOLD {
                self.prop_index = None;
            } else {
                self.rebuild_prop_index();
            }
        }
        removed
    }

    /// Retains matching own properties and keeps [`Self::prop_index`] synchronized.
    pub(crate) fn retain_props(&mut self, f: impl FnMut(&Prop) -> bool) {
        let before = self.props.len();
        self.props.retain(f);
        if self.props.len() != before && self.prop_index.is_some() {
            if self.props.len() < INDEX_THRESHOLD {
                self.prop_index = None;
            } else {
                self.rebuild_prop_index();
            }
        }
    }

    fn rebuild_prop_index(&mut self) {
        let mut index = PropIndex::default();
        for (pos, prop) in self.props.iter().enumerate() {
            match &prop.key {
                Key::Str(name) => {
                    index.str_keys.insert(name.clone(), pos);
                }
                Key::Sym(sym) => {
                    index.sym_keys.insert(*sym, pos);
                }
            }
        }
        self.prop_index = Some(Box::new(index));
    }

    /// `O(1)` environment binding lookup when indexed, linear scan on small scopes.
    #[inline]
    #[must_use]
    pub(crate) fn binding_pos(&self, name: &str) -> Option<usize> {
        let env = self.env_bindings.as_deref()?;
        if let Some(index) = &env.index {
            return index.names.get(name.as_bytes()).copied();
        }
        env.list.iter().position(|b| b.name == name)
    }

    /// Appends an environment binding and keeps the binding index synchronized.
    pub(crate) fn push_binding(&mut self, binding: Binding) {
        let env = self
            .env_bindings
            .get_or_insert_with(|| Box::new(EnvBindings::default()));
        let pos = env.list.len();
        if let Some(index) = &mut env.index {
            index.names.insert(binding.name.clone(), pos);
            env.list.push(binding);
        } else {
            env.list.push(binding);
            if env.list.len() >= INDEX_THRESHOLD {
                Self::rebuild_binding_index(env);
            }
        }
    }

    /// Removes the environment binding at `index` and keeps the binding index synchronized.
    pub(crate) fn remove_binding(&mut self, index: usize) -> Binding {
        let env = self
            .env_bindings
            .get_or_insert_with(|| Box::new(EnvBindings::default()));
        let removed = env.list.remove(index);
        if env.index.is_some() {
            if env.list.len() < INDEX_THRESHOLD {
                env.index = None;
            } else {
                Self::rebuild_binding_index(env);
            }
        }
        removed
    }

    fn rebuild_binding_index(env: &mut EnvBindings) {
        let mut names = HashMap::with_capacity(env.list.len());
        for (pos, binding) in env.list.iter().enumerate() {
            names.insert(binding.name.clone(), pos);
        }
        env.index = Some(BindingIndex { names });
    }
}

#[inline]
fn mark_field_if_live(field: &GcField<JsCell>, tracer: &mut Tracer<'_>) {
    if !field.raw().is_null() {
        tracer.mark_field(field);
    }
}

#[inline]
fn update_field_if_live(field: &mut GcField<JsCell>, updater: &mut PointerUpdater<'_>) {
    if !field.raw().is_null() {
        updater.update_field(field);
    }
}

#[inline]
fn mark_slot(slot: &Slot, tracer: &mut Tracer<'_>) {
    mark_field_if_live(&slot.edge, tracer);
}

#[inline]
fn update_slot(slot: &mut Slot, updater: &mut PointerUpdater<'_>) {
    update_field_if_live(&mut slot.edge, updater);
}

// SAFETY: Every non-null `GcField` in `JsCell` (inline fields, `props`, optional
// `elements`, optional `env_bindings`, and optional `extra` slots/reactions)
// is visited in both `trace` and `update_pointers`. Null `GcField`s are a no-op
// in both `Tracer::mark_field` and `PointerUpdater::update_field`, and
// non-accessor `Prop`s always keep null `getter`/`setter` fields. The
// `KIND_STRING` early return runs only when `!derived && !extensible &&
// props.is_empty()` and all optional containers are `None`, where only `proto`
// is populated.
#[allow(unsafe_code)]
unsafe impl Trace for JsCell {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        mark_field_if_live(&self.proto, tracer);
        if self.kind == KIND_STRING
            && !self.derived
            && !self.extensible
            && self.props.is_empty()
            && self.elements.is_none()
            && self.env_bindings.is_none()
            && self.extra.is_none()
        {
            return;
        }
        for prop in &self.props {
            mark_slot(&prop.value, tracer);
            if prop.accessor {
                mark_field_if_live(&prop.getter, tracer);
                mark_field_if_live(&prop.setter, tracer);
            }
        }
        if let Some(elements) = &self.elements {
            for element in elements.dense.iter().flatten() {
                mark_slot(&element.slot, tracer);
            }
            for element in elements.sparse.values() {
                mark_slot(&element.slot, tracer);
            }
        }
        mark_field_if_live(&self.env, tracer);
        mark_field_if_live(&self.home, tracer);
        mark_field_if_live(&self.parent, tracer);
        mark_field_if_live(&self.target, tracer);
        mark_field_if_live(&self.realm, tracer);
        if let Some(env_bindings) = &self.env_bindings {
            for binding in &env_bindings.list {
                mark_slot(&binding.slot, tracer);
                mark_field_if_live(&binding.alias_env, tracer);
            }
        }
        if let Some(extra) = &self.extra {
            mark_field_if_live(&extra.captured_this, tracer);
            mark_field_if_live(&extra.captured_target, tracer);
            mark_field_if_live(&extra.captured_ctor, tracer);
            for entry in &extra.entries {
                mark_slot(&entry.key, tracer);
                mark_slot(&entry.value, tracer);
            }
            mark_slot(&extra.regexp_last, tracer);
            mark_slot(&extra.promise_result, tracer);
            for reaction in &extra.promise_fulfill_reactions {
                mark_slot(&reaction.handler, tracer);
                mark_field_if_live(&reaction.capability, tracer);
            }
            for reaction in &extra.promise_reject_reactions {
                mark_slot(&reaction.handler, tracer);
                mark_field_if_live(&reaction.capability, tracer);
            }
            mark_slot(&extra.capability_resolve, tracer);
            mark_slot(&extra.capability_reject, tracer);
        }
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        update_field_if_live(&mut self.proto, updater);
        if self.kind == KIND_STRING
            && !self.derived
            && !self.extensible
            && self.props.is_empty()
            && self.elements.is_none()
            && self.env_bindings.is_none()
            && self.extra.is_none()
        {
            return;
        }
        for prop in &mut self.props {
            update_slot(&mut prop.value, updater);
            if prop.accessor {
                update_field_if_live(&mut prop.getter, updater);
                update_field_if_live(&mut prop.setter, updater);
            }
        }
        if let Some(elements) = &mut self.elements {
            for element in elements.dense.iter_mut().flatten() {
                update_slot(&mut element.slot, updater);
            }
            for element in elements.sparse.values_mut() {
                update_slot(&mut element.slot, updater);
            }
        }
        update_field_if_live(&mut self.env, updater);
        update_field_if_live(&mut self.home, updater);
        update_field_if_live(&mut self.parent, updater);
        update_field_if_live(&mut self.target, updater);
        update_field_if_live(&mut self.realm, updater);
        if let Some(env_bindings) = &mut self.env_bindings {
            for binding in &mut env_bindings.list {
                update_slot(&mut binding.slot, updater);
                update_field_if_live(&mut binding.alias_env, updater);
            }
        }
        if let Some(extra) = &mut self.extra {
            update_field_if_live(&mut extra.captured_this, updater);
            update_field_if_live(&mut extra.captured_target, updater);
            update_field_if_live(&mut extra.captured_ctor, updater);
            for entry in &mut extra.entries {
                update_slot(&mut entry.key, updater);
                update_slot(&mut entry.value, updater);
            }
            update_slot(&mut extra.regexp_last, updater);
            update_slot(&mut extra.promise_result, updater);
            for reaction in &mut extra.promise_fulfill_reactions {
                update_slot(&mut reaction.handler, updater);
                update_field_if_live(&mut reaction.capability, updater);
            }
            for reaction in &mut extra.promise_reject_reactions {
                update_slot(&mut reaction.handler, updater);
                update_field_if_live(&mut reaction.capability, updater);
            }
            update_slot(&mut extra.capability_resolve, updater);
            update_slot(&mut extra.capability_reject, updater);
        }
    }

    // Every edge above is owned directly by the cell, its `Vec`s, or its boxes. None sits in a
    // `Cell`, `RefCell`, or lock, so replacing one takes `&mut JsCell` from the collector.
    const BARRIERED_EDGES: bool = true;

    fn external_bytes(&self) -> usize {
        let mut bytes = self.text.capacity().saturating_add(self.name.capacity());
        if self.kind == KIND_STRING
            && self.props.is_empty()
            && self.elements.is_none()
            && self.env_bindings.is_none()
            && self.extra.is_none()
        {
            return bytes;
        }
        bytes = bytes.saturating_add(self.props.capacity().saturating_mul(size_of::<Prop>()));
        if let Some(elements) = &self.elements {
            bytes = bytes
                .saturating_add(
                    elements
                        .dense
                        .capacity()
                        .saturating_mul(size_of::<Option<Element>>()),
                )
                .saturating_add(elements.sparse.len().saturating_mul(64));
        }
        if let Some(env_bindings) = &self.env_bindings {
            bytes = bytes.saturating_add(
                env_bindings
                    .list
                    .capacity()
                    .saturating_mul(size_of::<Binding>()),
            );
        }
        if let Some(extra) = &self.extra {
            bytes = bytes
                .saturating_add(extra.flags.capacity())
                .saturating_add(extra.code_units.capacity().saturating_mul(size_of::<u16>()))
                .saturating_add(
                    extra
                        .entries
                        .capacity()
                        .saturating_mul(size_of::<MapEntry>()),
                )
                .saturating_add(extra.keys.capacity().saturating_mul(size_of::<String>()));
            if let Some(snapshot) = &extra.snapshot {
                bytes = bytes
                    .saturating_add(snapshot.members.len().saturating_mul(size_of::<u64>()))
                    .saturating_add(
                        snapshot
                            .names
                            .as_ref()
                            .map_or(0, |names| names.external_bytes()),
                    );
            }
        }
        bytes
    }
}

impl SnapshotCodec for JsCell {
    fn encode_snapshot(&self) -> Result<Vec<u8>, SnapshotError> {
        let mut out = Vec::new();
        out.extend_from_slice(b"AEJSCEL4");
        out.push(self.kind);
        out.push(u8::from(self.extensible));
        out.push(u8::from(self.strict));
        out.push(u8::from(self.arrow));
        out.push(u8::from(self.constructable));
        out.push(u8::from(self.derived));
        out.push(u8::from(self.with_obj));
        out.push(u8::from(self.iter_done));
        push_u32(&mut out, self.native_id);
        push_u32(&mut out, self.func_id);
        push_u32(&mut out, self.primitive_id);
        push_u32(&mut out, self.iter_index);
        push_f64(&mut out, self.length);
        push_f64(&mut out, self.number);
        push_str(&mut out, &self.name);
        // A function keeps its source text in the `text` slot of the encoding,
        // which no function cell uses for anything else.
        push_str(
            &mut out,
            self.source_text.as_deref().map_or(&self.text, |text| text),
        );
        push_str(&mut out, self.flags_str());
        let keys = self.keys_slice();
        push_u32(&mut out, u32_len(keys.len())?);
        for key in keys {
            push_str(&mut out, key);
        }
        push_u32(&mut out, u32_len(self.props.len())?);
        for prop in &self.props {
            encode_key(&mut out, &prop.key);
            push_u64(&mut out, prop.value.imm);
            push_u32(&mut out, prop.value.edge.raw().raw());
            push_u32(&mut out, prop.getter.raw().raw());
            push_u32(&mut out, prop.setter.raw().raw());
            out.push(u8::from(prop.writable));
            out.push(u8::from(prop.enumerable));
            out.push(u8::from(prop.configurable));
            out.push(u8::from(prop.accessor));
        }
        if let Some(elements) = &self.elements {
            push_u32(&mut out, u32_len(elements.present_len())?);
            elements.for_each_in_order(|index, element| {
                push_u32(&mut out, index);
                push_u64(&mut out, element.slot.imm);
                push_u32(&mut out, element.slot.edge.raw().raw());
                out.push(u8::from(element.writable));
                out.push(u8::from(element.enumerable));
                out.push(u8::from(element.configurable));
            });
        } else {
            push_u32(&mut out, 0);
        }
        let bindings = self.bindings_slice();
        push_u32(&mut out, u32_len(bindings.len())?);
        for binding in bindings {
            push_str(&mut out, &binding.name);
            out.push(binding.kind);
            out.push(u8::from(binding.mutable));
            out.push(u8::from(binding.initialized));
            out.push(u8::from(binding.deletable));
            push_u64(&mut out, binding.slot.imm);
            push_u32(&mut out, binding.slot.edge.raw().raw());
            push_u32(&mut out, binding.alias_env.raw().raw());
            push_u32(&mut out, binding.alias_index);
        }
        push_u32(&mut out, self.proto.raw().raw());
        push_u32(&mut out, self.env.raw().raw());
        push_u32(&mut out, self.home.raw().raw());
        push_u32(&mut out, self.parent.raw().raw());
        push_u32(&mut out, self.target.raw().raw());
        if let Some(extra) = &self.extra {
            push_u64(&mut out, extra.captured_this_imm);
            push_u32(&mut out, extra.captured_this.raw().raw());
            push_u64(&mut out, extra.captured_target_imm);
            push_u32(&mut out, extra.captured_target.raw().raw());
            push_u32(&mut out, u32_len(extra.entries.len())?);
            for entry in &extra.entries {
                encode_slot(&mut out, &entry.key);
                encode_slot(&mut out, &entry.value);
                out.push(u8::from(entry.empty));
            }
            encode_slot(&mut out, &extra.promise_result);
            encode_slot(&mut out, &extra.capability_resolve);
            encode_slot(&mut out, &extra.capability_reject);
            push_u32(&mut out, u32_len(extra.promise_fulfill_reactions.len())?);
            for reaction in &extra.promise_fulfill_reactions {
                encode_slot(&mut out, &reaction.handler);
                push_u32(&mut out, reaction.capability.raw().raw());
            }
            push_u32(&mut out, u32_len(extra.promise_reject_reactions.len())?);
            for reaction in &extra.promise_reject_reactions {
                encode_slot(&mut out, &reaction.handler);
                push_u32(&mut out, reaction.capability.raw().raw());
            }
        } else {
            push_u64(&mut out, value::undef());
            push_u32(&mut out, 0);
            push_u64(&mut out, value::undef());
            push_u32(&mut out, 0);
            push_u32(&mut out, 0);
            let undef = Slot::undef();
            encode_slot(&mut out, &undef);
            encode_slot(&mut out, &undef);
            encode_slot(&mut out, &undef);
            push_u32(&mut out, 0);
            push_u32(&mut out, 0);
        }
        // Function intrinsic-property state and the array length writable
        // attribute are the newest optional tails.
        out.push(u8::from(self.fn_name_deleted));
        out.push(u8::from(self.length_writable));
        out.push(u8::from(self.regexp_li_writable));
        push_u32(&mut out, self.realm.raw().raw());
        push_u32(
            &mut out,
            self.extra
                .as_deref()
                .map_or(0, |e| e.captured_ctor.raw().raw()),
        );
        // Lone-surrogate strings. Older images end before this tail.
        let code_units = self.code_units_slice();
        push_u32(&mut out, u32_len(code_units.len())?);
        for unit in code_units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        // Temporal internal slots follow the code units: a tag byte (zero for
        // every non-Temporal cell) and the value's canonical text.
        match self.extra.as_deref().and_then(|e| e.temporal.as_deref()) {
            Some(slot) => {
                out.push(slot.tag());
                push_str(&mut out, &slot.encode());
            }
            None => out.push(0),
        }
        // RegExp `lastIndex` keeps its raw value, so it needs a slot of its
        // own. Images written before it end after the Temporal tag.
        if let Some(extra) = &self.extra {
            encode_slot(&mut out, &extra.regexp_last);
        } else {
            let zero = Slot::imm(value::float_bits(0.0));
            encode_slot(&mut out, &zero);
        }
        Ok(out)
    }

    fn decode_snapshot(_bytes: &[u8]) -> Result<Self, SnapshotError> {
        Err(SnapshotError::CodecError(
            "JsCell edges require the snapshot edge builder".to_owned(),
        ))
    }

    fn decode_snapshot_with_edges(
        bytes: &[u8],
        edges: &SnapshotEdgeBuilder,
    ) -> Result<Self, SnapshotError> {
        let mut cur = Cursor { bytes, i: 0 };
        let magic = cur.take(8)?;
        let version = match magic {
            b"AEJSCEL1" => 1,
            b"AEJSCEL2" => 2,
            b"AEJSCEL3" => 3,
            b"AEJSCEL4" => 4,
            _ => return Err(SnapshotError::CodecError("bad JsCell magic".to_owned())),
        };
        let mut cell = Self::blank(cur.u8()?);
        cell.extensible = cur.u8()? == 1;
        cell.strict = cur.u8()? == 1;
        cell.arrow = cur.u8()? == 1;
        cell.constructable = cur.u8()? == 1;
        cell.derived = cur.u8()? == 1;
        cell.with_obj = cur.u8()? == 1;
        cell.iter_done = cur.u8()? == 1;
        cell.native_id = cur.u32()?;
        cell.func_id = cur.u32()?;
        cell.primitive_id = cur.u32()?;
        cell.iter_index = cur.u32()?;
        cell.length = cur.f64()?;
        cell.number = cur.f64()?;
        cell.name = cur.str()?;
        let text = cur.str()?;
        if cell.kind == KIND_FUNCTION && cell.native_id == 0 && !text.is_empty() {
            cell.source_text = Some(SourceText::new(text));
        } else {
            cell.text = text;
        }
        let flags = cur.str()?;
        if !flags.is_empty() {
            cell.extra_mut().flags = flags;
        }
        let key_len = cur.u32()?;
        if key_len > 0 {
            let keys = &mut cell.extra_mut().keys;
            for _ in 0..key_len {
                keys.push(cur.str()?);
            }
        }
        let prop_len = cur.u32()?;
        for _ in 0..prop_len {
            let key = decode_key(&mut cur)?;
            let imm = cur.u64()?;
            let edge = cur.u32()?;
            let getter = cur.u32()?;
            let setter = cur.u32()?;
            cell.push_prop(Prop {
                key,
                value: Slot {
                    imm,
                    edge: edges.field(CompressedPtr::from_raw(edge)),
                },
                getter: edges.field(CompressedPtr::from_raw(getter)),
                setter: edges.field(CompressedPtr::from_raw(setter)),
                writable: cur.u8()? == 1,
                enumerable: cur.u8()? == 1,
                configurable: cur.u8()? == 1,
                accessor: cur.u8()? == 1,
            });
        }
        let elem_len = cur.u32()?;
        if elem_len > 0 {
            let elements = cell.elements_map_mut();
            for _ in 0..elem_len {
                let index = cur.u32()?;
                let imm = cur.u64()?;
                let edge = cur.u32()?;
                let mut element = Element {
                    slot: Slot {
                        imm,
                        edge: edges.field(CompressedPtr::from_raw(edge)),
                    },
                    ..Element::default()
                };
                if version >= 2 {
                    element.writable = cur.u8()? == 1;
                    element.enumerable = cur.u8()? == 1;
                    element.configurable = cur.u8()? == 1;
                }
                elements.insert(index, element);
            }
        }
        let bind_len = cur.u32()?;
        for _ in 0..bind_len {
            let name = cur.str()?;
            let kind = cur.u8()?;
            let mutable = cur.u8()? == 1;
            let initialized = cur.u8()? == 1;
            let deletable = version >= 4 && cur.u8()? == 1;
            let imm = cur.u64()?;
            let edge = cur.u32()?;
            let (alias_env, alias_index) = if version >= 3 {
                (edges.field(CompressedPtr::from_raw(cur.u32()?)), cur.u32()?)
            } else {
                (GcField::null(), 0)
            };
            cell.push_binding(Binding {
                name: name.into(),
                kind,
                mutable,
                initialized,
                deletable,
                slot: Slot {
                    imm,
                    edge: edges.field(CompressedPtr::from_raw(edge)),
                },
                alias_env,
                alias_index,
            });
        }
        cell.proto = edges.field(CompressedPtr::from_raw(cur.u32()?));
        cell.env = edges.field(CompressedPtr::from_raw(cur.u32()?));
        cell.home = edges.field(CompressedPtr::from_raw(cur.u32()?));
        cell.parent = edges.field(CompressedPtr::from_raw(cur.u32()?));
        cell.target = edges.field(CompressedPtr::from_raw(cur.u32()?));
        let cap_this_imm = cur.u64()?;
        let cap_this_raw = cur.u32()?;
        let cap_target_imm = cur.u64()?;
        let cap_target_raw = cur.u32()?;
        if cap_this_imm != value::undef()
            || cap_this_raw != 0
            || cap_target_imm != value::undef()
            || cap_target_raw != 0
        {
            let extra = cell.extra_mut();
            extra.captured_this_imm = cap_this_imm;
            extra.captured_this = edges.field(CompressedPtr::from_raw(cap_this_raw));
            extra.captured_target_imm = cap_target_imm;
            extra.captured_target = edges.field(CompressedPtr::from_raw(cap_target_raw));
        }
        // Map records are a tail. A snapshot that ends here has none.
        if cur.i < cur.bytes.len() {
            let count = cur.u32()?;
            if count > 0 {
                let entries = &mut cell.extra_mut().entries;
                for _ in 0..count {
                    entries.push(MapEntry {
                        key: decode_slot(&mut cur, edges)?,
                        value: decode_slot(&mut cur, edges)?,
                        empty: cur.u8()? == 1,
                    });
                }
            }
        }
        // Promise records are a later tail. A pre-Promise image ends after Map records.
        if cur.i < cur.bytes.len() {
            let pr = decode_slot(&mut cur, edges)?;
            let cr = decode_slot(&mut cur, edges)?;
            let cj = decode_slot(&mut cur, edges)?;
            let fulfill_len = cur.u32()?;
            let mut fulfill = Vec::with_capacity(usize::try_from(fulfill_len).unwrap_or(0));
            for _ in 0..fulfill_len {
                fulfill.push(PromiseReaction {
                    handler: decode_slot(&mut cur, edges)?,
                    capability: edges.field(CompressedPtr::from_raw(cur.u32()?)),
                });
            }
            let reject_len = cur.u32()?;
            let mut reject = Vec::with_capacity(usize::try_from(reject_len).unwrap_or(0));
            for _ in 0..reject_len {
                reject.push(PromiseReaction {
                    handler: decode_slot(&mut cur, edges)?,
                    capability: edges.field(CompressedPtr::from_raw(cur.u32()?)),
                });
            }
            let has_promise = pr.imm != value::undef()
                || !pr.edge.raw().is_null()
                || cr.imm != value::undef()
                || !cr.edge.raw().is_null()
                || cj.imm != value::undef()
                || !cj.edge.raw().is_null()
                || !fulfill.is_empty()
                || !reject.is_empty();
            if has_promise {
                let extra = cell.extra_mut();
                extra.promise_result = pr;
                extra.capability_resolve = cr;
                extra.capability_reject = cj;
                extra.promise_fulfill_reactions = fulfill;
                extra.promise_reject_reactions = reject;
            }
        }
        if cur.i < cur.bytes.len() {
            cell.fn_name_deleted = cur.u8()? == 1;
        }
        if version >= 2 && cur.i < cur.bytes.len() {
            cell.length_writable = cur.u8()? == 1;
            cell.regexp_li_writable = cur.u8()? == 1;
            if cur.i < cur.bytes.len() {
                cell.realm = edges.field(CompressedPtr::from_raw(cur.u32()?));
            }
            if cur.i < cur.bytes.len() {
                let ctor_raw = cur.u32()?;
                if ctor_raw != 0 {
                    cell.extra_mut().captured_ctor = edges.field(CompressedPtr::from_raw(ctor_raw));
                }
            }
        }
        if cur.i < cur.bytes.len() {
            let count = cur.u32()?;
            if count > 0 {
                let mut units = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
                for _ in 0..count {
                    let bytes = cur.take(2)?;
                    units.push(u16::from_le_bytes([bytes[0], bytes[1]]));
                }
                cell.extra_mut().code_units = units;
            }
        }
        if cur.i < cur.bytes.len() {
            let tag = cur.u8()?;
            if tag != 0 {
                let text = cur.str()?;
                let slot = crate::temporal::TemporalSlot::decode(tag, &text)
                    .ok_or_else(|| SnapshotError::CodecError("bad Temporal slot".to_owned()))?;
                cell.extra_mut().temporal = Some(Box::new(slot));
            }
        }
        // RegExp `lastIndex`. A pre-RegExp-slot image ends before it, and its
        // zero-filled default is already the correct initial value.
        if cur.i < cur.bytes.len() {
            let rl = decode_slot(&mut cur, edges)?;
            if rl.imm != value::float_bits(0.0) || !rl.edge.raw().is_null() {
                cell.extra_mut().regexp_last = rl;
            }
        }
        if cur.i != cur.bytes.len() {
            return Err(truncated());
        }
        Ok(cell)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], SnapshotError> {
        let end = self.i.checked_add(n).ok_or_else(truncated)?;
        let slice = self.bytes.get(self.i..end).ok_or_else(truncated)?;
        self.i = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, SnapshotError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, SnapshotError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, SnapshotError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn f64(&mut self) -> Result<f64, SnapshotError> {
        Ok(f64::from_bits(self.u64()?))
    }

    fn str(&mut self) -> Result<String, SnapshotError> {
        let len = usize::try_from(self.u32()?)
            .map_err(|_| SnapshotError::CodecError("string length overflows".to_owned()))?;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| SnapshotError::CodecError("string is not utf-8".to_owned()))
    }
}

fn truncated() -> SnapshotError {
    SnapshotError::CodecError("truncated JsCell snapshot".to_owned())
}

fn u32_len(len: usize) -> Result<u32, SnapshotError> {
    u32::try_from(len).map_err(|_| SnapshotError::CodecError("collection exceeds u32".to_owned()))
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_f64(out: &mut Vec<u8>, value: f64) {
    push_u64(out, value.to_bits());
}

fn push_str(out: &mut Vec<u8>, text: &str) {
    let len = u32::try_from(text.len()).unwrap_or(u32::MAX);
    push_u32(out, len);
    let bytes = text.as_bytes();
    let end = usize::try_from(len).unwrap_or(0).min(bytes.len());
    if let Some(slice) = bytes.get(..end) {
        out.extend_from_slice(slice);
    }
}

fn encode_slot(out: &mut Vec<u8>, slot: &Slot) {
    push_u64(out, slot.imm);
    push_u32(out, slot.edge.raw().raw());
}

fn decode_slot(cur: &mut Cursor<'_>, edges: &SnapshotEdgeBuilder) -> Result<Slot, SnapshotError> {
    let imm = cur.u64()?;
    let raw = cur.u32()?;
    Ok(Slot {
        imm,
        edge: edges.field(CompressedPtr::from_raw(raw)),
    })
}

fn encode_key(out: &mut Vec<u8>, key: &Key) {
    match key {
        Key::Str(text) => {
            out.push(1);
            push_str(out, text);
        }
        Key::Sym(id) => {
            out.push(2);
            push_u32(out, *id);
        }
    }
}

fn decode_key(cur: &mut Cursor<'_>) -> Result<Key, SnapshotError> {
    match cur.u8()? {
        1 => Ok(Key::Str(cur.str()?.into())),
        2 => Ok(Key::Sym(cur.u32()?)),
        _ => Err(SnapshotError::CodecError("bad property key".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::JsCell;

    /// Heap cells are reached only through accessors, so their layout can change
    /// without touching the rest of the VM. A visible field would undo that.
    #[test]
    fn cell_fields_stay_private() {
        let source = include_str!("cell.rs");
        for name in ["JsCell", "CellExtra"] {
            let header = format!("pub(crate) struct {name} {{\n");
            let body = source
                .split_once(&header)
                .and_then(|(_, rest)| rest.split_once("\n}\n"))
                .map_or("", |(body, _)| body);
            assert!(!body.is_empty(), "struct {name} not found in cell.rs");
            for line in body.lines().map(str::trim_start) {
                assert!(
                    !line.starts_with("pub"),
                    "{name} exposes a field directly: {line}"
                );
            }
        }
    }

    #[test]
    fn js_cell_inline_size_stays_compact() {
        let size = std::mem::size_of::<JsCell>();
        assert!(
            size <= 200,
            "JsCell grew to {size} bytes; keep rare fields boxed in CellExtra"
        );
    }
}
